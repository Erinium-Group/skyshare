//! MESURE D'ENQUÊTE (10/10/2026) — la retransmission répare-t-elle les pertes ?
//!
//! Symptôme de l'essai réel du 10/10/2026 (hôte NVIDIA → portable AMD en Wi-Fi,
//! HEVC 4:2:0) : toutes les 10 à 15 s, le spectateur reçoit une image marquée
//! `sans_perte == false`, cesse d'afficher et redemande une image clé. Cet outil
//! reproduit le transport SANS réseau, avec de la perte simulée, pour dire quel
//! étage de la réparation (NACK du spectateur, renvoi RTX de l'hôte, attente du
//! dépaquetiseur) répare ou ne répare pas.
//!
//! Lancement, à la main (aucune fenêtre, aucune capture) :
//!
//! ```text
//! cargo test -p sky-net --release --test mesure_retransmission -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Variables d'environnement, toutes facultatives :
//! - `SKY_VARIANTE` : ne lancer que les variantes dont le nom contient ce texte ;
//! - `SKY_DUREE_S` : durée d'écriture de chaque variante (10 s par défaut) ;
//! - `SKY_PAR_SECONDE=1` : imprimer aussi le tableau seconde par seconde.
//!
//! # Montage
//!
//! Une vraie paire `PeerLink` (vrai `str0m`, vrai SRTP), en boucle locale, mais
//! **par un relais UDP de test** : les candidats des deux SDP sont réécrits pour
//! pointer sur les deux ports du relais, qui fait suivre chaque datagramme à
//! l'autre bord. Rien n'est changé dans `PeerLink` : l'injection de perte ne
//! vit que dans ce fichier, qui ne compile qu'avec les tests.
//!
//! Le relais lit l'en-tête RTP — en clair sous SRTP — pour classer chaque
//! datagramme : média (type de charge du format), renvoi RTX (type de charge de
//! retransmission), RTCP (octet 1 dans 192..=223, RFC 5761), autre (STUN, DTLS,
//! canal de données). Il ne peut pas lire l'intérieur d'un RTCP (chiffré) : les
//! NACK ne se comptent donc pas directement. Ils se DÉDUISENT de deux
//! observations : le nombre de paquets RTCP émis par le spectateur (comparé à la
//! variante sans perte) et le nombre de renvois RTX émis par l'hôte — `str0m`
//! n'émet de RTX qu'en réponse à un NACK tant que l'estimation de débit est
//! éteinte (aucun bourrage : lu dans `str0m-0.23.1/src/streams/send.rs`,
//! `poll_packet_padding`, et `link.rs` n'active pas `enable_bwe`).
//!
//! Perte simulée, sur le seul sens hôte → spectateur, et sur les seuls paquets
//! média (les RTX passent, sauf variante contraire) :
//! - `Taux(p)` : chaque paquet média est jeté avec la probabilité p (tirage
//!   pseudo-aléatoire à graine fixe, donc reproductible) ;
//! - `Rafale { paquets, periode }` : `paquets` paquets média consécutifs jetés
//!   toutes les `periode`.
//!
//! Délai : chaque datagramme est retenu `delai_aller` dans chaque sens (RTT =
//! deux fois). `lot` imite l'agrégation Wi-Fi : les datagrammes vers le
//! spectateur sont relâchés par paquets, au prochain multiple de `lot`.
//! `occupation` imite un spectateur qui décode et affiche : il dort autant après
//! chaque image rendue, sans lire son socket.
//!
//! Flux : 60 images/s, unités HEVC synthétiques d'une seule tranche (~31 Ko,
//! ≈ 15 Mbps), et la vraie unité clé du jalon 0 (63 Ko) toutes les 5 s. La
//! boucle de l'hôte imite `sky-partage/src/hote.rs` (service du lien entre deux
//! images, `poll` après chaque écriture, relance sur `TropDImagesEnAttente`) ;
//! celle du spectateur imite `sky-partage/src/spectateur.rs::boucle` (un `poll`
//! par tour, sommeil de 1 ms sur `Idle` seulement).
//!
//! Confidentialité : aucune adresse n'est imprimée. Les adresses du relais sont
//! celles de la machine de test ; seul le SDP filtré (lignes de codec) l'est par
//! `sdp_reel_lignes_de_retour`.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sky_crypto::Identity;
use sky_net::handshake::{self, Blob};
use sky_net::{ErreurEnvoi, FormatVideo, LinkEvent, PeerLink};

/// Le format de l'essai réel du 10/10/2026.
const FORMAT: FormatVideo = FormatVideo::Hevc420;

/// La vraie unité d'accès clé du jalon 0 (VPS SPS PPS IDR, une tranche).
const UNITE_CLE: &str = "tests/donnees/premiere-unite-hevc-444.h265";

/// Taille des unités synthétiques : ≈ 15 Mbps à 60 images/s.
const TAILLE_UNITE: usize = 31_000;

/// Une image clé toutes les 300 images (5 s).
const PERIODE_CLE: u64 = 300;

#[derive(Clone, Copy, Debug)]
enum Perte {
    Aucune,
    /// Probabilité de jeter chaque paquet média.
    Taux(f64),
    /// `paquets` paquets média consécutifs jetés toutes les `periode`.
    Rafale { paquets: u32, periode: Duration },
}

#[derive(Clone, Copy, Debug)]
struct Variante {
    nom: &'static str,
    delai_aller: Duration,
    perte: Perte,
    /// Appliquer aussi la perte aux renvois RTX.
    perdre_rtx: bool,
    lot: Option<Duration>,
    occupation: Option<Duration>,
}

impl Variante {
    const fn base(nom: &'static str) -> Self {
        Variante {
            nom,
            delai_aller: Duration::ZERO,
            perte: Perte::Aucune,
            perdre_rtx: false,
            lot: None,
            occupation: None,
        }
    }
}

/// Ce que le relais a vu, par seconde depuis son départ.
#[derive(Clone, Copy, Default, Debug)]
struct Seconde {
    /// Paquets média reçus de l'hôte (avant perte simulée).
    media: u32,
    media_jetes: u32,
    /// Renvois RTX reçus de l'hôte (avant perte simulée).
    rtx: u32,
    rtx_jetes: u32,
    rtcp_hote: u32,
    autres_hote: u32,
    /// Paquets RTCP émis par le spectateur (rapports et NACK confondus).
    rtcp_spectateur: u32,
    autres_spectateur: u32,
    /// Datagrammes effectivement remis au spectateur.
    remis_spectateur: u32,
}

#[derive(Default, Debug)]
struct BilanRelais {
    secondes: Vec<Seconde>,
    recus_de_l_hote: u64,
    recus_du_spectateur: u64,
    remis_au_spectateur: u64,
    remis_a_l_hote: u64,
    erreurs: u64,
    /// Paquets média manquants dans la suite des numéros reçus de l'hôte :
    /// perdus AVANT le relais (sa propre file). Doit rester nul, sinon
    /// l'instrument perd lui-même.
    trous_avant_relais: u64,
    /// Horodatage RTP (90 kHz) de chaque paquet média jeté par la perte simulée.
    jetes_ts: Vec<u32>,
}

impl BilanRelais {
    fn seconde(&mut self, t0: Instant, maintenant: Instant) -> &mut Seconde {
        let i = maintenant.saturating_duration_since(t0).as_secs() as usize;
        if self.secondes.len() <= i {
            self.secondes.resize(i + 1, Seconde::default());
        }
        &mut self.secondes[i]
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Nature {
    Media,
    Rtx,
    Rtcp,
    Autre,
}

/// Classe un datagramme par son en-tête RTP/RTCP, en clair sous SRTP/SRTCP.
fn nature(d: &[u8]) -> Nature {
    if d.len() < 12 || !(128..=191).contains(&d[0]) {
        return Nature::Autre;
    }
    if (192..=223).contains(&d[1]) {
        return Nature::Rtcp;
    }
    let pt = d[1] & 0x7F;
    if pt == FORMAT.type_de_charge() {
        Nature::Media
    } else if pt == FORMAT.retransmission() {
        Nature::Rtx
    } else {
        Nature::Autre
    }
}

/// Tirage pseudo-aléatoire à graine fixe (xorshift64) : une variante rejouée
/// jette les mêmes rangs de paquets.
struct Hasard(u64);

impl Hasard {
    fn suivant(&mut self) -> f64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Décide de la perte des paquets média (et RTX si demandé).
struct Perteur {
    perte: Perte,
    hasard: Hasard,
    prochaine_rafale: Option<Instant>,
    a_jeter: u32,
}

impl Perteur {
    fn nouveau(perte: Perte, t0: Instant) -> Self {
        let prochaine_rafale = match perte {
            Perte::Rafale { periode, .. } => Some(t0 + periode),
            _ => None,
        };
        Perteur {
            perte,
            hasard: Hasard(0x9E37_79B9_7F4A_7C15),
            prochaine_rafale,
            a_jeter: 0,
        }
    }

    fn jeter(&mut self, maintenant: Instant) -> bool {
        match self.perte {
            Perte::Aucune => false,
            Perte::Taux(p) => self.hasard.suivant() < p,
            Perte::Rafale { paquets, periode } => {
                if let Some(t) = self.prochaine_rafale {
                    if maintenant >= t {
                        self.a_jeter = paquets;
                        self.prochaine_rafale = Some(t + periode);
                    }
                }
                if self.a_jeter > 0 {
                    self.a_jeter -= 1;
                    true
                } else {
                    false
                }
            }
        }
    }
}

/// Le relais : `face_hote` est l'adresse que l'hôte croit être celle du
/// spectateur, `face_spectateur` celle que le spectateur croit être l'hôte.
struct Relais {
    arret: Arc<AtomicBool>,
    fil: Option<std::thread::JoinHandle<BilanRelais>>,
}

impl Relais {
    #[allow(clippy::too_many_arguments)]
    fn demarrer(
        face_hote: UdpSocket,
        face_spectateur: UdpSocket,
        hote_reel: SocketAddr,
        spectateur_reel: SocketAddr,
        variante: Variante,
        t0: Instant,
        mesure_depuis: Arc<std::sync::OnceLock<Instant>>,
    ) -> Self {
        let arret = Arc::new(AtomicBool::new(false));
        let drapeau = Arc::clone(&arret);
        // 8 Mo : la file par défaut (64 Ko) faisait perdre l'instrument lui-même.
        for s in [&face_hote, &face_spectateur] {
            socket2::SockRef::from(s)
                .set_recv_buffer_size(8 << 20)
                .expect("file de réception du relais");
        }
        face_hote.set_nonblocking(true).expect("relais non bloquant");
        face_spectateur
            .set_nonblocking(true)
            .expect("relais non bloquant");
        let fil = std::thread::spawn(move || {
            let mut bilan = BilanRelais::default();
            // (échéance, octets) par sens ; le délai étant constant, l'ordre
            // d'arrivée est l'ordre d'échéance.
            let mut vers_spectateur: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
            let mut vers_hote: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
            let mut perteur: Option<Perteur> = None;
            let mut dernier_seq: Option<u16> = None;
            let mut buf = [0u8; 2048];
            while !drapeau.load(Ordering::Relaxed) {
                let mut actif = false;
                let maintenant = Instant::now();
                // La perte ne commence qu'avec le flux : la négociation passe.
                if perteur.is_none() {
                    if let Some(&debut) = mesure_depuis.get() {
                        perteur = Some(Perteur::nouveau(variante.perte, debut));
                    }
                }
                // Hôte → spectateur.
                for _ in 0..64 {
                    match face_hote.recv_from(&mut buf) {
                        Ok((n, source)) => {
                            actif = true;
                            if source != hote_reel {
                                continue;
                            }
                            bilan.recus_de_l_hote += 1;
                            let d = &buf[..n];
                            let genre = nature(d);
                            let s = bilan.seconde(t0, maintenant);
                            let jete = match genre {
                                Nature::Media => {
                                    s.media += 1;
                                    let seq = u16::from_be_bytes([d[2], d[3]]);
                                    let ts = u32::from_be_bytes([d[4], d[5], d[6], d[7]]);
                                    if let Some(p) = dernier_seq {
                                        let ecart = seq.wrapping_sub(p);
                                        if (2..1000).contains(&ecart) {
                                            bilan.trous_avant_relais += u64::from(ecart - 1);
                                        }
                                    }
                                    dernier_seq = Some(seq);
                                    let j = perteur.as_mut().is_some_and(|p| p.jeter(maintenant));
                                    if j {
                                        bilan.seconde(t0, maintenant).media_jetes += 1;
                                        bilan.jetes_ts.push(ts);
                                    }
                                    j
                                }
                                Nature::Rtx => {
                                    s.rtx += 1;
                                    let j = variante.perdre_rtx
                                        && perteur.as_mut().is_some_and(|p| p.jeter(maintenant));
                                    if j {
                                        bilan.seconde(t0, maintenant).rtx_jetes += 1;
                                    }
                                    j
                                }
                                Nature::Rtcp => {
                                    s.rtcp_hote += 1;
                                    false
                                }
                                Nature::Autre => {
                                    s.autres_hote += 1;
                                    false
                                }
                            };
                            if !jete {
                                let mut echeance = maintenant + variante.delai_aller;
                                if let Some(lot) = variante.lot {
                                    let depuis = echeance.saturating_duration_since(t0);
                                    let n_lot = depuis.as_nanos() / lot.as_nanos() + 1;
                                    echeance = t0 + lot * n_lot as u32;
                                }
                                vers_spectateur.push_back((echeance, d.to_vec()));
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(_) => {
                            bilan.erreurs += 1;
                            break;
                        }
                    }
                }
                // Spectateur → hôte.
                for _ in 0..64 {
                    match face_spectateur.recv_from(&mut buf) {
                        Ok((n, source)) => {
                            actif = true;
                            if source != spectateur_reel {
                                continue;
                            }
                            bilan.recus_du_spectateur += 1;
                            let d = &buf[..n];
                            let s = bilan.seconde(t0, maintenant);
                            if nature(d) == Nature::Rtcp {
                                s.rtcp_spectateur += 1;
                            } else {
                                s.autres_spectateur += 1;
                            }
                            vers_hote.push_back((maintenant + variante.delai_aller, d.to_vec()));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(_) => {
                            bilan.erreurs += 1;
                            break;
                        }
                    }
                }
                // Remises échues.
                let maintenant = Instant::now();
                while vers_spectateur.front().is_some_and(|(t, _)| *t <= maintenant) {
                    let (_, d) = vers_spectateur.pop_front().expect("tête présente");
                    if face_spectateur.send_to(&d, spectateur_reel).is_ok() {
                        bilan.remis_au_spectateur += 1;
                        bilan.seconde(t0, maintenant).remis_spectateur += 1;
                    } else {
                        bilan.erreurs += 1;
                    }
                    actif = true;
                }
                while vers_hote.front().is_some_and(|(t, _)| *t <= maintenant) {
                    let (_, d) = vers_hote.pop_front().expect("tête présente");
                    if face_hote.send_to(&d, hote_reel).is_ok() {
                        bilan.remis_a_l_hote += 1;
                    } else {
                        bilan.erreurs += 1;
                    }
                    actif = true;
                }
                if !actif {
                    std::thread::yield_now();
                }
            }
            bilan
        });
        Relais {
            arret,
            fil: Some(fil),
        }
    }

    fn arreter(mut self) -> BilanRelais {
        self.arret.store(true, Ordering::Relaxed);
        self.fil
            .take()
            .expect("fil du relais")
            .join()
            .expect("fil du relais")
    }
}

/// L'adresse du candidat hôte d'un SDP (la seule que `PeerLink` annonce en
/// boucle locale, en plus d'un éventuel candidat réfléchi).
fn candidat_hote(sdp: &str) -> SocketAddr {
    for ligne in sdp.lines() {
        let Some(reste) = ligne.strip_prefix("a=candidate:") else {
            continue;
        };
        let champs: Vec<&str> = reste.split_whitespace().collect();
        if champs.len() > 7 && champs[6] == "typ" && champs[7] == "host" {
            let ip: IpAddr = champs[4].parse().expect("adresse de candidat");
            let port: u16 = champs[5].parse().expect("port de candidat");
            return SocketAddr::new(ip, port);
        }
    }
    panic!("aucun candidat hôte dans le SDP");
}

/// Réécrit le candidat hôte vers `vers` et retire tout autre candidat (le
/// réfléchi découvert par STUN contournerait le relais).
fn reecrire_candidats(sdp: &str, vers: SocketAddr) -> String {
    let mut sortie = String::with_capacity(sdp.len());
    for ligne in sdp.split_inclusive('\n') {
        let corps = ligne.trim_end_matches(['\r', '\n']);
        let fin = &ligne[corps.len()..];
        if let Some(reste) = corps.strip_prefix("a=candidate:") {
            let mut champs: Vec<String> = reste.split(' ').map(str::to_string).collect();
            if champs.len() > 7 && champs[6] == "typ" && champs[7] == "host" {
                champs[4] = vers.ip().to_string();
                champs[5] = vers.port().to_string();
                sortie.push_str("a=candidate:");
                sortie.push_str(&champs.join(" "));
                sortie.push_str(fin);
            }
            continue;
        }
        sortie.push_str(ligne);
    }
    sortie
}

/// Une paire connectée PAR LE RELAIS, piste négociée.
fn paire_par_relais(
    variante: Variante,
    t0: Instant,
    mesure_depuis: Arc<std::sync::OnceLock<Instant>>,
) -> (PeerLink, PeerLink, Relais) {
    let secret_spectateur = Identity::generate().en_octets();
    let secret_hote = Identity::generate().en_octets();
    let cle_spectateur = Identity::depuis_octets(&secret_spectateur).public_key();

    let face_hote = UdpSocket::bind("0.0.0.0:0").expect("port du relais");
    let face_spectateur = UdpSocket::bind("0.0.0.0:0").expect("port du relais");

    // Offre : le candidat du spectateur devient le port du relais face à l'hôte.
    let (mut spectateur, offre) =
        PeerLink::offrant(Identity::depuis_octets(&secret_spectateur), &[FORMAT]).expect("offre");
    let bloc = Blob::from_text(&offre).expect("bloc d'offre");
    let sdp = handshake::decomprimer(&bloc.sealed_sdp).expect("offre décompressée");
    let spectateur_reel = candidat_hote(&sdp);
    let port_face_hote = face_hote.local_addr().expect("port").port();
    let sdp = reecrire_candidats(&sdp, SocketAddr::new(spectateur_reel.ip(), port_face_hote));
    let offre = Blob {
        session: bloc.session,
        public_key: bloc.public_key,
        sealed_sdp: handshake::comprimer(&sdp),
    }
    .to_text();

    // Réponse : descellée avec la clé du spectateur, réécrite, rescellée par
    // l'hôte — exactement ce que `repondant` aurait produit avec ces adresses.
    let (mut hote, reponse) =
        PeerLink::repondant(Identity::depuis_octets(&secret_hote), &offre, &[FORMAT])
            .expect("réponse");
    let bloc = Blob::from_text(&reponse).expect("bloc de réponse");
    let ouvert = Identity::depuis_octets(&secret_spectateur)
        .open(&bloc.sealed_sdp)
        .expect("réponse descellée");
    let sdp = handshake::decomprimer(&ouvert).expect("réponse décompressée");
    let hote_reel = candidat_hote(&sdp);
    let port_face_spectateur = face_spectateur.local_addr().expect("port").port();
    let sdp = reecrire_candidats(&sdp, SocketAddr::new(hote_reel.ip(), port_face_spectateur));
    let reponse = Blob {
        session: bloc.session,
        public_key: bloc.public_key,
        sealed_sdp: Identity::depuis_octets(&secret_hote)
            .seal(&cle_spectateur, &handshake::comprimer(&sdp)),
    }
    .to_text();

    let relais = Relais::demarrer(
        face_hote,
        face_spectateur,
        hote_reel,
        spectateur_reel,
        variante,
        t0,
        mesure_depuis,
    );
    spectateur.accepter_reponse(&reponse).expect("réponse acceptée");

    let limite = Instant::now() + Duration::from_secs(15);
    while Instant::now() < limite {
        let _ = spectateur.poll();
        let _ = hote.poll();
        if spectateur.canal_ouvert()
            && hote.canal_ouvert()
            && hote.piste_ouverte()
            && hote.format_negocie() == Some(FORMAT)
            && spectateur.format_negocie() == Some(FORMAT)
        {
            return (hote, spectateur, relais);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("la paire ne s'est pas établie par le relais en 15 s");
}

/// Une unité HEVC synthétique d'UNE tranche : TRAIL_R, charge sans octet nul.
fn unite_synthetique(taille: usize, graine: u8) -> Vec<u8> {
    let mut unite = vec![0x00, 0x00, 0x00, 0x01, 0x02, 0x01];
    unite.extend((0..taille.saturating_sub(6)).map(|i| (i as u8 ^ graine) | 0x01));
    unite
}

struct Recue {
    seconde: usize,
    horodatage: u64,
    donnees: Vec<u8>,
    sans_perte: bool,
}

struct Bilan {
    relais: BilanRelais,
    /// Seconde du relais où le flux a commencé.
    seconde_debut: usize,
    ecrites: HashMap<u64, Vec<u8>>,
    recues: Vec<Recue>,
    hote_emis: u64,
    spectateur_lus: u64,
    /// Datagrammes lus par le spectateur, cumulés, relevés à chaque seconde du
    /// relais (indice = seconde depuis `t0`).
    lus_cumules: Vec<u64>,
}

fn faire_couler(variante: Variante, duree: Duration) -> Bilan {
    let t0 = Instant::now();
    let mesure_depuis = Arc::new(std::sync::OnceLock::new());
    let (mut hote, mut spectateur, relais) =
        paire_par_relais(variante, t0, Arc::clone(&mesure_depuis));
    let cle = std::fs::read(UNITE_CLE).expect("unité clé du jalon 0");
    let debut = Instant::now();
    let _ = mesure_depuis.set(debut);

    let fin_ecriture = Arc::new(AtomicBool::new(false));
    let arret_hote = Arc::new(AtomicBool::new(false));
    let fil_hote = {
        let fin_ecriture = Arc::clone(&fin_ecriture);
        let arret_hote = Arc::clone(&arret_hote);
        std::thread::spawn(move || {
            let periode = Duration::from_micros(16_667);
            let mut prochaine = debut;
            let mut ecrites: HashMap<u64, Vec<u8>> = HashMap::new();
            let mut n = 0u64;
            while debut.elapsed() < duree {
                loop {
                    let m = Instant::now();
                    if m >= prochaine {
                        break;
                    }
                    let _ = hote.poll();
                    std::thread::sleep(
                        Duration::from_millis(1).min(prochaine.saturating_duration_since(m)),
                    );
                }
                prochaine += periode;
                let unite = if n.is_multiple_of(PERIODE_CLE) {
                    cle.clone()
                } else {
                    unite_synthetique(TAILLE_UNITE, n as u8)
                };
                let horodatage = n * 1000 / 60;
                loop {
                    match hote.ecrire_image(&unite, horodatage) {
                        Ok(()) => break,
                        Err(ErreurEnvoi::TropDImagesEnAttente) => {
                            let _ = hote.poll();
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        Err(e) => panic!("écriture refusée : {e}"),
                    }
                }
                let _ = hote.poll();
                ecrites.insert(horodatage, unite);
                n += 1;
            }
            fin_ecriture.store(true, Ordering::SeqCst);
            while !arret_hote.load(Ordering::SeqCst) {
                let _ = hote.poll();
                std::thread::sleep(Duration::from_millis(1));
            }
            let (emis, _, _) = hote.trafic();
            (ecrites, emis)
        })
    };

    let mut recues = Vec::new();
    let mut lus_cumules: Vec<u64> = Vec::new();
    let mut fin_vue: Option<Instant> = None;
    loop {
        let s = t0.elapsed().as_secs() as usize;
        while lus_cumules.len() <= s {
            lus_cumules.push(spectateur.trafic().1);
        }
        if fin_ecriture.load(Ordering::SeqCst) {
            let f = *fin_vue.get_or_insert_with(Instant::now);
            if f.elapsed() >= Duration::from_millis(1500) {
                break;
            }
        }
        let evenement = spectateur.poll().expect("poll du spectateur");
        match evenement {
            LinkEvent::Idle => std::thread::sleep(Duration::from_millis(1)),
            LinkEvent::Image {
                donnees,
                horodatage_ms,
                sans_perte,
                ..
            } => {
                recues.push(Recue {
                    seconde: t0.elapsed().as_secs() as usize,
                    horodatage: horodatage_ms,
                    donnees,
                    sans_perte,
                });
                if let Some(o) = variante.occupation {
                    std::thread::sleep(o);
                }
            }
            LinkEvent::Failed(raison) => panic!("lien perdu : {raison}"),
            _ => {}
        }
    }
    arret_hote.store(true, Ordering::SeqCst);
    let (ecrites, hote_emis) = fil_hote.join().expect("fil de l'hôte");
    let (_, spectateur_lus, _) = spectateur.trafic();
    let relais = relais.arreter();
    Bilan {
        relais,
        seconde_debut: debut.saturating_duration_since(t0).as_secs() as usize,
        ecrites,
        recues,
        hote_emis,
        spectateur_lus,
        lus_cumules,
    }
}

fn imprimer(variante: &Variante, b: &Bilan, par_seconde: bool) {
    let intacte = |r: &Recue| b.ecrites.get(&r.horodatage).is_some_and(|u| *u == r.donnees);
    let distinctes: std::collections::HashSet<u64> = b.recues.iter().map(|r| r.horodatage).collect();
    let jamais = b.ecrites.keys().filter(|h| !distinctes.contains(h)).count();
    let intactes = b.recues.iter().filter(|r| intacte(r)).count();
    let avec_perte = b.recues.iter().filter(|r| !r.sans_perte).count();
    let total = |f: fn(&Seconde) -> u32| b.relais.secondes.iter().map(f).sum::<u32>();

    println!(
        "\n== {} — délai aller {} ms, perte {:?}{}{}{} ==",
        variante.nom,
        variante.delai_aller.as_millis(),
        variante.perte,
        if variante.perdre_rtx { ", RTX aussi" } else { "" },
        variante
            .lot
            .map(|l| format!(", lots de {} ms", l.as_millis()))
            .unwrap_or_default(),
        variante
            .occupation
            .map(|o| format!(", spectateur occupé {} ms par image", o.as_millis()))
            .unwrap_or_default(),
    );
    if par_seconde {
        println!(
            "  s | média | jetés | RTX | RTX jetés | RTCP spect. | remis spect. | lus spect. | images | !sans_perte | intactes"
        );
        for (i, s) in b.relais.secondes.iter().enumerate().skip(b.seconde_debut) {
            let images: Vec<&Recue> = b.recues.iter().filter(|r| r.seconde == i).collect();
            let lus = match (b.lus_cumules.get(i), b.lus_cumules.get(i + 1)) {
                (Some(a), Some(z)) => format!("{}", z - a),
                _ => "-".to_string(),
            };
            println!(
                " {:>2} | {:>5} | {:>5} | {:>3} | {:>9} | {:>11} | {:>12} | {:>10} | {:>6} | {:>11} | {:>8}",
                i - b.seconde_debut,
                s.media,
                s.media_jetes,
                s.rtx,
                s.rtx_jetes,
                s.rtcp_spectateur,
                s.remis_spectateur,
                lus,
                images.len(),
                images.iter().filter(|r| !r.sans_perte).count(),
                images.iter().filter(|r| intacte(r)).count(),
            );
        }
    }
    // Pour chaque image rendue avec `sans_perte == false` : les images écrites
    // jamais rendues juste avant elle, et combien de paquets la perte simulée
    // y a jetés. Zéro paquet jeté dans un trou = perte AILLEURS (file du
    // socket du spectateur, ou renvoi lui-même perdu).
    let mut rendues: Vec<u64> = distinctes.iter().copied().collect();
    rendues.sort_unstable();
    let mut ecrites: Vec<u64> = b.ecrites.keys().copied().collect();
    ecrites.sort_unstable();
    for r in b.recues.iter().filter(|r| !r.sans_perte) {
        let precedente = rendues
            .iter()
            .copied()
            .filter(|h| *h < r.horodatage)
            .max()
            .unwrap_or(0);
        let trou: Vec<u64> = ecrites
            .iter()
            .copied()
            .filter(|h| *h > precedente && *h < r.horodatage && !distinctes.contains(h))
            .collect();
        let jetes_dans_le_trou = b
            .relais
            .jetes_ts
            .iter()
            .filter(|ts| trou.contains(&(u64::from(**ts) / 90)))
            .count();
        println!(
            "  trou avant l'image {} ms (rendue à s {}) : {} image(s) jamais rendue(s) {:?}, {} paquet(s) jeté(s) par la perte simulée dedans",
            r.horodatage,
            r.seconde.saturating_sub(b.seconde_debut),
            trou.len(),
            trou,
            jetes_dans_le_trou
        );
    }
    println!(
        "  images : {} écrites, {} rendues ({} intactes, {} avec sans_perte == false), {} jamais rendues",
        b.ecrites.len(),
        b.recues.len(),
        intactes,
        avec_perte,
        jamais
    );
    println!(
        "  relais : média {} reçus de l'hôte, {} jetés ; RTX {} reçus, {} jetés ; RTCP du spectateur {} ; RTCP de l'hôte {}",
        total(|s| s.media),
        total(|s| s.media_jetes),
        total(|s| s.rtx),
        total(|s| s.rtx_jetes),
        total(|s| s.rtcp_spectateur),
        total(|s| s.rtcp_hote),
    );
    println!(
        "  datagrammes : hôte émis {} / relais reçus de l'hôte {} (trous de numéros avant le relais : {}) ; relais remis au spectateur {} / spectateur lus {} (écart = perte locale du socket spectateur) ; erreurs relais {}",
        b.hote_emis,
        b.relais.recus_de_l_hote,
        b.relais.trous_avant_relais,
        b.relais.remis_au_spectateur,
        b.spectateur_lus,
        b.relais.erreurs
    );
}

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

const VARIANTES: &[Variante] = &[
    Variante::base("témoin"),
    Variante {
        perte: Perte::Taux(0.001),
        ..Variante::base("taux 0,1 %, RTT 0")
    },
    Variante {
        perte: Perte::Taux(0.01),
        ..Variante::base("taux 1 %, RTT 0")
    },
    Variante {
        delai_aller: ms(10),
        ..Variante::base("témoin RTT 20")
    },
    Variante {
        delai_aller: ms(10),
        perte: Perte::Taux(0.001),
        ..Variante::base("taux 0,1 %, RTT 20")
    },
    Variante {
        delai_aller: ms(10),
        perte: Perte::Taux(0.01),
        ..Variante::base("taux 1 %, RTT 20")
    },
    Variante {
        delai_aller: ms(10),
        perte: Perte::Taux(0.01),
        perdre_rtx: true,
        ..Variante::base("taux 1 % RTX compris, RTT 20")
    },
    Variante {
        delai_aller: ms(10),
        perte: Perte::Rafale {
            paquets: 20,
            periode: ms(2000),
        },
        ..Variante::base("rafale 20, RTT 20")
    },
    Variante {
        delai_aller: ms(10),
        perte: Perte::Rafale {
            paquets: 90,
            periode: ms(2000),
        },
        ..Variante::base("rafale 90, RTT 20")
    },
    Variante {
        delai_aller: ms(10),
        perte: Perte::Rafale {
            paquets: 110,
            periode: ms(2000),
        },
        ..Variante::base("rafale 110, RTT 20")
    },
    Variante {
        delai_aller: ms(10),
        perte: Perte::Rafale {
            paquets: 200,
            periode: ms(2000),
        },
        ..Variante::base("rafale 200, RTT 20")
    },
    Variante {
        delai_aller: ms(30),
        perte: Perte::Taux(0.01),
        ..Variante::base("taux 1 %, RTT 60")
    },
    Variante {
        delai_aller: ms(10),
        lot: Some(ms(20)),
        occupation: Some(ms(4)),
        ..Variante::base("H2 lots 20 ms, occupé 4 ms, RTT 20")
    },
    Variante {
        delai_aller: ms(10),
        lot: Some(ms(30)),
        occupation: Some(ms(4)),
        ..Variante::base("H2 lots 30 ms, occupé 4 ms, RTT 20")
    },
    Variante {
        delai_aller: ms(10),
        lot: Some(ms(30)),
        occupation: Some(ms(8)),
        ..Variante::base("H2 lots 30 ms, occupé 8 ms, RTT 20")
    },
    Variante {
        delai_aller: ms(10),
        lot: Some(ms(60)),
        occupation: Some(ms(15)),
        ..Variante::base("H2 lots 60 ms, occupé 15 ms, RTT 20")
    },
];

#[test]
#[ignore = "mesure d'enquête du 10/10/2026, lancée à la main avec --nocapture --test-threads=1"]
fn mesure_retransmission_sous_perte_simulee() {
    let filtre = std::env::var("SKY_VARIANTE").ok();
    let duree = Duration::from_secs(
        std::env::var("SKY_DUREE_S")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(10),
    );
    let par_seconde = std::env::var("SKY_PAR_SECONDE").is_ok_and(|v| v == "1");
    for variante in VARIANTES {
        if filtre.as_deref().is_some_and(|f| !variante.nom.contains(f)) {
            continue;
        }
        let b = faire_couler(*variante, duree);
        imprimer(variante, &b, par_seconde);
    }
}

/// Les lignes de codec et de retour (`rtcp-fb`) du SDP RÉEL de l'offre et de la
/// réponse. Aucune ligne d'adresse n'est imprimée : seules `m=`, `a=rtpmap`,
/// `a=fmtp`, `a=rtcp-fb` et `a=ssrc-group` passent le filtre.
#[test]
#[ignore = "mesure d'enquête du 10/10/2026, lancée à la main avec --nocapture"]
fn sdp_reel_lignes_de_retour() {
    let secret = Identity::generate().en_octets();
    let (_s, offre) =
        PeerLink::offrant(Identity::depuis_octets(&secret), &FormatVideo::PREFERENCE).expect("offre");
    let (_h, reponse) =
        PeerLink::repondant(Identity::generate(), &offre, &FormatVideo::PREFERENCE).expect("réponse");
    let offre_sdp =
        handshake::decomprimer(&Blob::from_text(&offre).expect("offre").sealed_sdp).expect("offre");
    let ouvert = Identity::depuis_octets(&secret)
        .open(&Blob::from_text(&reponse).expect("réponse").sealed_sdp)
        .expect("réponse descellée");
    let reponse_sdp = handshake::decomprimer(&ouvert).expect("réponse");
    for (nom, sdp) in [("OFFRE (spectateur)", offre_sdp), ("RÉPONSE (hôte)", reponse_sdp)] {
        println!("--- {nom} ---");
        for l in sdp.lines().filter(|l| {
            l.starts_with("m=")
                || l.starts_with("a=rtpmap")
                || l.starts_with("a=fmtp")
                || l.starts_with("a=rtcp-fb")
                || l.starts_with("a=ssrc-group")
                || l.starts_with("a=sendonly")
                || l.starts_with("a=recvonly")
        }) {
            println!("{l}");
        }
    }
}
