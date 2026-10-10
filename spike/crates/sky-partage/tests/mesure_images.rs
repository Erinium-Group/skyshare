//! Mesure d'enquête du 03/10/2026 : « 251 images reçues par seconde pour 60
//! produites ». Lancée à la main, jamais dans la suite normale :
//!
//! ```text
//! cargo test -p sky-partage --release --test mesure_images -- --ignored --nocapture
//! ```
//!
//! Réglages par variables d'environnement (lus par le test) :
//! - `SKY_MESURE` : `reelle`, `regroupe`, `fige` (source figée), ou rien pour
//!   les deux passes de référence (réelle puis regroupée) ;
//! - `SKY_SOURCE_HZ` : cadence de la source (défaut `FPS` = 60 ; 165 imite la
//!   branche écran de `diffuser` TELLE QU'ELLE ÉTAIT au 03/10/2026, sans plafond,
//!   sur un écran 165 Hz — depuis le 10/10/2026 la capture est plafonnée à `FPS`,
//!   voir le corps du test) ;
//! - `SKY_SOURCE_SIMPLE=1` : source sans bruit, plus proche d'un bureau.
//!
//! Résultats du 03/10/2026 : `.superpowers/sdd/2026-10-02-toutes-cartes-sj1-reception/enquete-images-report.md`
//! (ignoré par git ; l'essentiel est aussi dans le message du commit qui a
//! ajouté ce fichier).
//!
//! Exige une carte NVIDIA (NVENC) et un accès aux serveurs STUN (la vraie
//! `PeerLink::offrant` découvre son adresse publique). N'ouvre AUCUNE fenêtre et
//! ne capture pas l'écran : la source est une texture animée, le spectateur
//! décode avec le vrai `DecodeurMf` sur un périphérique sans fenêtre, et son
//! « afficheur » ne fait que compter.
//!
//! Le montage, étage par étage :
//!
//! - **Hôte** (un fil) : reproduit fidèlement la branche synthétique de
//!   `hote::diffuser` — `diffuser` elle-même exige une `WgcCapture`, donc une
//!   session de capture de l'écran. Même cadence (`FPS`), même budget tiré du
//!   `Pacer` (plancher 10, plafond 30 Mbps, ceux de `sky-app`), même saut d'image
//!   à découvert sauf image clé due, même service du lien (`poll` + sommeil
//!   d'au plus 1 ms) pendant l'attente, après chaque écriture et à chaque
//!   relance, mêmes en-têtes joints à la première unité, même réponse à
//!   `DemandeImageCle` (`forcer_image_cle`). Encodeur réel : `NvencEncoder`,
//!   `Codec::Hevc420`, 2560×1440, réglé au plafond comme dans `diffuser`.
//! - **Lien** : une vraie paire `PeerLink` en boucle locale, HEVC 4:2:0 négocié.
//! - **Spectateur** (fil principal) : la forme de `spectateur::boucle` — un
//!   `poll` par tour, pause de 1 ms sur `Idle` seulement — et le vrai
//!   `Visionnage`, avec le vrai `DecodeurMf` (compté par une enveloppe).
//!
//! Variante `regrouper` : le spectateur recolle les `LinkEvent::Image` de même
//! horodatage avant de les confier à `Visionnage`. Ce n'est PAS une correction
//! proposée telle quelle : c'est la neutralisation qui dit si les morceaux sont
//! la cause des images écartées.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sky_crypto::Identity;
use sky_decode::{creer_appareil_video, DecodeurMf, ErreurDecodeur, ImageMf};
use sky_encode::NvencEncoder;
use sky_net::{ErreurEnvoi, FormatVideo, LinkEvent, MessageControle, Pacer, PeerLink};
use sky_partage::formats::{codec_de, codec_mf_de};
use sky_partage::spectateur::{Afficheur, Decodage, Suite, Visionnage};
use sky_partage::FPS;
use sky_rendu::{EtatVisionnage, EvenementFenetre, ImageAAfficher};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

const LARGEUR: u32 = 2560;
const HAUTEUR: u32 = 1440;
const PLANCHER_MBPS: u32 = 10;
const PLAFOND_MBPS: u32 = 30;
const DUREE: Duration = Duration::from_secs(10);
const MARGE: u32 = 64;

// ---------------------------------------------------------------- source ---

/// Texture animée : un atlas téléversé une fois, une fenêtre décalée d'une
/// ligne par image (copie GPU→GPU, comme la source synthétique de
/// `sky-probe`). Le motif est un bruit pseudo-aléatoire sur un tiers de
/// l'image et des aplats ailleurs : assez d'entropie pour que le CBR à 30 Mbps
/// travaille, sans dépendre de l'écran de la machine.
struct Source {
    atlas: ID3D11Texture2D,
    texture: ID3D11Texture2D,
    contexte: ID3D11DeviceContext,
    n: u32,
}

fn desc(hauteur: u32) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: LARGEUR,
        Height: hauteur,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    }
}

impl Source {
    fn nouvelle(appareil: &ID3D11Device) -> Source {
        let h = HAUTEUR + MARGE;
        let mut pixels = vec![0u8; (LARGEUR * h * 4) as usize];
        let mut graine = 0x2545_F491u32;
        // `SKY_SOURCE_SIMPLE=1` : pas de bruit, seulement texte et aplats —
        // plus proche d'un bureau, que le CBR code avec bien moins d'octets.
        let bruit = std::env::var("SKY_SOURCE_SIMPLE").as_deref() != Ok("1");
        for y in 0..h {
            for x in 0..LARGEUR {
                let i = ((y * LARGEUR + x) * 4) as usize;
                let (b, g, r) = if bruit && x < LARGEUR / 3 {
                    graine ^= graine << 13;
                    graine ^= graine >> 17;
                    graine ^= graine << 5;
                    (graine as u8, (graine >> 8) as u8, (graine >> 16) as u8)
                } else if (y / 17) % 2 == 0 && (x / 9) % 3 != 0 {
                    (220, 220, 220)
                } else {
                    (24, 20, 18)
                };
                pixels[i] = b;
                pixels[i + 1] = g;
                pixels[i + 2] = r;
                pixels[i + 3] = 255;
            }
        }
        let donnees = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr().cast(),
            SysMemPitch: LARGEUR * 4,
            SysMemSlicePitch: 0,
        };
        let mut atlas = None;
        unsafe { appareil.CreateTexture2D(&desc(h), Some(&donnees), Some(&mut atlas)) }.unwrap();
        let mut texture = None;
        unsafe { appareil.CreateTexture2D(&desc(HAUTEUR), None, Some(&mut texture)) }.unwrap();
        Source {
            atlas: atlas.unwrap(),
            texture: texture.unwrap(),
            contexte: unsafe { appareil.GetImmediateContext() }.unwrap(),
            n: 0,
        }
    }

    /// `anime` faux : la même fenêtre à chaque image (écran figé).
    fn prochaine(&mut self, anime: bool) -> sky_capture::CapturedFrame {
        let ligne = if anime { self.n % MARGE } else { 0 };
        let fenetre = D3D11_BOX { left: 0, top: ligne, front: 0, right: LARGEUR, bottom: ligne + HAUTEUR, back: 1 };
        unsafe {
            self.contexte
                .CopySubresourceRegion(&self.texture, 0, 0, 0, 0, &self.atlas, 0, Some(&fenetre));
        }
        self.n += 1;
        sky_capture::CapturedFrame {
            texture: self.texture.clone(),
            width: LARGEUR,
            height: HAUTEUR,
            captured_at: Instant::now(),
        }
    }
}

// ---------------------------------------------------------- Annex-B -------

/// Les NAL d'une unité Annex-B : (type, taille sans code de départ).
fn nals(unite: &[u8]) -> Vec<(u8, usize)> {
    let mut debuts = Vec::new();
    let mut i = 0;
    while i + 3 <= unite.len() {
        if unite[i] == 0 && unite[i + 1] == 0 && unite[i + 2] == 1 {
            debuts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    debuts
        .iter()
        .enumerate()
        .map(|(k, &d)| {
            let mut fin = debuts.get(k + 1).map(|&s| s - 3).unwrap_or(unite.len());
            // Code de départ sur 4 octets : le zéro de tête appartient au suivant.
            if k + 1 < debuts.len() && fin > d && unite[fin - 1] == 0 {
                fin -= 1;
            }
            ((unite[d] >> 1) & 0x3F, fin - d)
        })
        .collect()
}

fn nom_nal(t: u8) -> String {
    match t {
        0 => "TRAIL_N".into(),
        1 => "TRAIL_R".into(),
        19 => "IDR_W_RADL".into(),
        20 => "IDR_N_LP".into(),
        21 => "CRA".into(),
        32 => "VPS".into(),
        33 => "SPS".into(),
        34 => "PPS".into(),
        35 => "AUD".into(),
        39 => "SEI_PREFIX".into(),
        40 => "SEI_SUFFIX".into(),
        autre => format!("type{autre}"),
    }
}

// ------------------------------------------------------------- hôte -------

#[derive(Default, Clone, Copy)]
struct SecondeHote {
    encodees: u64,
    octets_encodes: u64,
    cles_encodees: u64,
    sautees: u64,
    ecritures: u64,
    octets_ecrits: u64,
    refus: u64,
    demandes: u64,
    /// Unités écrites selon leur nombre de tranches (NAL VCL, types 0 à 31) :
    /// [1, 2, 3, 4, 5 et plus].
    par_tranches: [u64; 5],
}

/// Nombre de tranches (NAL VCL) d'une unité.
fn tranches(ns: &[(u8, usize)]) -> usize {
    ns.iter().filter(|(t, _)| *t < 32).count()
}

/// Une unité écrite : taille, image clé, NAL (type, taille).
type UniteEcrite = (usize, bool, Vec<(u8, usize)>);

struct BilanHote {
    secondes: BTreeMap<u64, SecondeHote>,
    /// Horodatage → unité écrite.
    unites: BTreeMap<u64, UniteEcrite>,
    tailles_idr: Vec<usize>,
    tailles_p: Vec<usize>,
    /// Datagrammes émis par l'hôte (vidéo, RTCP, SCTP, ICE confondus).
    datagrammes_emis: u64,
}

struct Hote<'a> {
    lien: &'a mut PeerLink,
    enc: NvencEncoder,
    entetes_a_joindre: bool,
    image_cle_due: bool,
    debut: Instant,
    bilan: BilanHote,
}

impl Hote<'_> {
    fn seconde(&mut self) -> &mut SecondeHote {
        let s = self.debut.elapsed().as_secs();
        self.bilan.secondes.entry(s).or_default()
    }

    /// `EnvoiVideo::servir`.
    fn servir(&mut self) {
        match self.lien.poll().expect("poll de l'hôte") {
            LinkEvent::Failed(r) => panic!("lien de l'hôte perdu : {r}"),
            LinkEvent::Controle(MessageControle::DemandeImageCle) => {
                self.enc.forcer_image_cle();
                self.image_cle_due = true;
                self.seconde().demandes += 1;
            }
            _ => {}
        }
    }

    /// `EnvoiVideo::envoyer_image`.
    fn envoyer(&mut self, unite: &[u8], horodatage_ms: u64, cle: bool) {
        let a_ecrire = if self.entetes_a_joindre {
            let mut v = self.enc.entetes_de_sequence().unwrap();
            v.extend_from_slice(unite);
            v
        } else {
            unite.to_vec()
        };
        self.image_cle_due = false;
        let debut = Instant::now();
        loop {
            match self.lien.ecrire_image(&a_ecrire, horodatage_ms) {
                Ok(()) => {
                    self.entetes_a_joindre = false;
                    let ns = nals(&a_ecrire);
                    let n = tranches(&ns);
                    let s = self.seconde();
                    s.ecritures += 1;
                    s.octets_ecrits += a_ecrire.len() as u64;
                    s.par_tranches[n.clamp(1, 5) - 1] += 1;
                    self.bilan.unites.insert(horodatage_ms, (a_ecrire.len(), cle, ns));
                    self.servir();
                    return;
                }
                Err(ErreurEnvoi::TropDImagesEnAttente) => {
                    assert!(debut.elapsed() < Duration::from_millis(300), "file de paquetisation pleine");
                    self.seconde().refus += 1;
                    self.servir();
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(e) => panic!("écriture refusée : {e}"),
            }
        }
    }
}

fn faire_tourner_l_hote(
    lien: &mut PeerLink,
    anime: bool,
    fin_ecriture: &AtomicBool,
    arret: &AtomicBool,
) -> BilanHote {
    let (appareil, _) = creer_appareil_video().expect("périphérique NVIDIA");
    let format = lien.format_negocie().expect("format négocié");
    assert_eq!(format, FormatVideo::Hevc420);
    let enc = NvencEncoder::new(&appareil, codec_de(format), LARGEUR, HAUTEUR, FPS, PLAFOND_MBPS * 1_000_000)
        .expect("NVENC");
    let mut source = Source::nouvelle(&appareil);
    let mut pacer = Pacer::new(PLANCHER_MBPS * 1_000_000, PLAFOND_MBPS * 1_000_000).unwrap();

    let debut = Instant::now();
    let mut h = Hote {
        lien,
        enc,
        entetes_a_joindre: true,
        image_cle_due: false,
        debut,
        bilan: BilanHote { secondes: BTreeMap::new(), unites: BTreeMap::new(), tailles_idr: vec![], tailles_p: vec![], datagrammes_emis: 0 },
    };
    // Cadence de la SOURCE. Par défaut `FPS`, comme la branche synthétique de
    // `diffuser`. `SKY_SOURCE_HZ=165` imite la branche ÉCRAN TELLE QU'ELLE ÉTAIT
    // au 03/10/2026 : `diffuser` ouvrait `WgcCapture::new(moniteur, None)`, sans
    // plafond de cadence, et encodait chaque image neuve — sur un écran 165 Hz
    // qui bouge, jusqu'à 165 par seconde, l'encodeur restant réglé pour `FPS`.
    // Depuis le 10/10/2026, la capture est plafonnée à `FPS`
    // (`hote::plafond_de_capture`) : cette variante ne décrit plus `diffuser`,
    // elle reste comme témoin de ce que coûtait l'absence de plafond.
    let source_hz: u64 = std::env::var("SKY_SOURCE_HZ").ok().and_then(|v| v.parse().ok()).unwrap_or(FPS as u64);
    let periode = Duration::from_micros(1_000_000 / source_hz);
    let mut prochaine = Instant::now();
    let mut budget = 0.0f64;
    let mut dernier_budget = Instant::now();
    let mut dernier_feedback = Instant::now();

    while debut.elapsed() < DUREE {
        let m = Instant::now();
        budget += m.duration_since(dernier_budget).as_secs_f64() * pacer.target_bps() as f64 / 8.0;
        dernier_budget = m;
        budget = budget.min(pacer.target_bps() as f64 / 8.0 * 0.25);

        loop {
            let m = Instant::now();
            if m >= prochaine {
                break;
            }
            h.servir();
            std::thread::sleep(Duration::from_millis(1).min(prochaine.saturating_duration_since(m)));
        }
        prochaine += periode;
        let image = source.prochaine(anime);

        if budget < 0.0 && !h.image_cle_due {
            h.seconde().sautees += 1;
        } else {
            let pkt = h.enc.encode(&image).expect("encodage").expect("une image");
            budget -= pkt.data.len() as f64;
            {
                let s = h.seconde();
                s.encodees += 1;
                s.octets_encodes += pkt.data.len() as u64;
                if pkt.is_keyframe {
                    s.cles_encodees += 1;
                }
            }
            if pkt.is_keyframe {
                h.bilan.tailles_idr.push(pkt.data.len());
            } else {
                h.bilan.tailles_p.push(pkt.data.len());
            }
            let horodatage_ms = debut.elapsed().as_millis() as u64;
            h.envoyer(&pkt.data, horodatage_ms, pkt.is_keyframe);
        }
        h.servir();

        if dernier_feedback.elapsed() >= Duration::from_millis(100) {
            // Comme `diffuser` : perte = refus absorbés (0 attendu), RTT 0 en dur.
            pacer.on_feedback(0.0, 0, dernier_feedback.elapsed());
            dernier_feedback = Instant::now();
        }
    }
    fin_ecriture.store(true, Ordering::SeqCst);
    while !arret.load(Ordering::SeqCst) {
        h.servir();
        std::thread::sleep(Duration::from_millis(1));
    }
    h.bilan.datagrammes_emis = h.lien.trafic().0;
    h.bilan
}

// -------------------------------------------------------- spectateur ------

#[derive(Default, Clone, Copy)]
struct SecondeSpectateur {
    evenements_image: u64,
    octets: u64,
    cles: u64,
    avec_perte: u64,
    horodatages_distincts: u64,
    meme_horodatage_que_le_precedent: u64,
    decodees_avec_image: u64,
    decodees_sans_image: u64,
    refus_decodeur: u64,
    affichees: u64,
    passages_en_attente: u64,
    abandonnees_cumul: u32,
    ips_releve: f32,
    debit_releve_kbps: u32,
}

#[derive(Default)]
struct Compteurs {
    decodees_avec_image: u64,
    decodees_sans_image: u64,
    refus: u64,
    premieres_erreurs: Vec<String>,
    affichees: u64,
    en_attente: u64,
}

struct DecodeurCompte {
    interieur: DecodeurMf,
    c: Arc<std::sync::Mutex<Compteurs>>,
}

impl Decodage for DecodeurCompte {
    type Image = ImageMf;
    fn decoder(&mut self, unite: &[u8], horodatage_ms: u64) -> Result<Option<ImageMf>, ErreurDecodeur> {
        let r = self.interieur.decoder(unite, horodatage_ms);
        let mut c = self.c.lock().unwrap();
        match &r {
            Ok(Some(_)) => c.decodees_avec_image += 1,
            Ok(None) => c.decodees_sans_image += 1,
            Err(e) => {
                c.refus += 1;
                if c.premieres_erreurs.len() < 5 {
                    c.premieres_erreurs.push(format!("{e:?}"));
                }
            }
        }
        r
    }
}

struct AfficheurCompte {
    c: Arc<std::sync::Mutex<Compteurs>>,
}

impl Afficheur for AfficheurCompte {
    fn afficher(&mut self, _image: &dyn ImageAAfficher) -> anyhow::Result<()> {
        self.c.lock().unwrap().affichees += 1;
        Ok(())
    }
    fn afficher_etat(&mut self, etat: EtatVisionnage) -> anyhow::Result<()> {
        if etat == EtatVisionnage::EnAttente {
            self.c.lock().unwrap().en_attente += 1;
        }
        Ok(())
    }
    fn evenements(&mut self) -> Vec<EvenementFenetre> {
        Vec::new()
    }
    fn basculer_plein_ecran(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
}

struct Recue {
    horodatage_ms: u64,
    taille: usize,
    cle: bool,
    sans_perte: bool,
    nals: Vec<(u8, usize)>,
}

fn paire() -> (PeerLink, PeerLink) {
    let (mut s, offre) = PeerLink::offrant(Identity::generate(), &[FormatVideo::Hevc420]).unwrap();
    let (mut h, reponse) = PeerLink::repondant(Identity::generate(), &offre, &[FormatVideo::Hevc420]).unwrap();
    s.accepter_reponse(&reponse).unwrap();
    let limite = Instant::now() + Duration::from_secs(10);
    while Instant::now() < limite {
        let _ = s.poll();
        let _ = h.poll();
        if s.canal_ouvert() && h.canal_ouvert() && h.piste_ouverte() {
            return (h, s);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("la paire ne s'est pas connectée en 10 s");
}

fn mesurer(regrouper: bool, anime: bool) {
    println!(
        "\n================ variante : {}, source {} ================",
        if regrouper { "morceaux de même horodatage RECOLLÉS avant Visionnage" } else { "boucle réelle (aucun regroupement)" },
        if anime { "animée" } else { "figée" }
    );
    let (mut lien_hote, mut lien_spect) = paire();
    let fin_ecriture = Arc::new(AtomicBool::new(false));
    let arret = Arc::new(AtomicBool::new(false));
    let fil_hote = {
        let (f, a) = (Arc::clone(&fin_ecriture), Arc::clone(&arret));
        std::thread::spawn(move || faire_tourner_l_hote(&mut lien_hote, anime, &f, &a))
    };

    let (appareil, _) = creer_appareil_video().expect("périphérique du spectateur");
    let format = lien_spect.format_negocie().expect("format négocié");
    let mf = DecodeurMf::nouveau(codec_mf_de(format).expect("MF"), &appareil, LARGEUR, HAUTEUR).expect("DecodeurMf");
    let c = Arc::new(std::sync::Mutex::new(Compteurs::default()));
    let mut v = Visionnage::nouveau(
        DecodeurCompte { interieur: mf, c: Arc::clone(&c) },
        AfficheurCompte { c: Arc::clone(&c) },
        Instant::now(),
    );
    v.commencer().unwrap();

    let debut = Instant::now();
    let mut secondes: BTreeMap<u64, SecondeSpectateur> = BTreeMap::new();
    let mut recues: Vec<Recue> = Vec::new();
    let mut dernier_horodatage: Option<u64> = None;
    let mut en_cours: Option<LinkEvent> = None;
    let mut dernier_releve = Instant::now();
    let mut avant = Compteurs::default();
    let mut fin_vue: Option<Instant> = None;
    let mut erreur_visionnage = None;

    loop {
        if fin_ecriture.load(Ordering::SeqCst) {
            let f = *fin_vue.get_or_insert_with(Instant::now);
            if f.elapsed() >= Duration::from_secs(1) {
                break;
            }
        }
        let evenement = lien_spect.poll().expect("poll du spectateur");
        let inactif = matches!(evenement, LinkEvent::Idle);
        let sec = debut.elapsed().as_secs();
        let a_traiter: Vec<LinkEvent> = match evenement {
            LinkEvent::Image { donnees, horodatage_ms, cle, sans_perte, format } => {
                let s = secondes.entry(sec).or_default();
                s.evenements_image += 1;
                s.octets += donnees.len() as u64;
                s.cles += cle as u64;
                s.avec_perte += (!sans_perte) as u64;
                if dernier_horodatage == Some(horodatage_ms) {
                    s.meme_horodatage_que_le_precedent += 1;
                } else {
                    s.horodatages_distincts += 1;
                }
                dernier_horodatage = Some(horodatage_ms);
                recues.push(Recue { horodatage_ms, taille: donnees.len(), cle, sans_perte, nals: nals(&donnees) });
                if regrouper {
                    let mut sortie = Vec::new();
                    match en_cours.take() {
                        Some(LinkEvent::Image { donnees: mut d0, horodatage_ms: h0, cle: c0, sans_perte: p0, format: f0 })
                            if h0 == horodatage_ms =>
                        {
                            d0.extend_from_slice(&donnees);
                            en_cours = Some(LinkEvent::Image { donnees: d0, horodatage_ms: h0, cle: c0 || cle, sans_perte: p0 && sans_perte, format: f0 });
                        }
                        precedent => {
                            sortie.extend(precedent);
                            en_cours = Some(LinkEvent::Image { donnees, horodatage_ms, cle, sans_perte, format });
                        }
                    }
                    sortie
                } else {
                    vec![LinkEvent::Image { donnees, horodatage_ms, cle, sans_perte, format }]
                }
            }
            LinkEvent::Failed(r) => panic!("lien du spectateur perdu : {r}"),
            autre => vec![autre],
        };
        for e in a_traiter {
            match v.traiter(&mut lien_spect, e, Instant::now()) {
                Ok(Suite::Continuer) => {}
                Ok(autre) => panic!("fin inattendue : {autre:?}"),
                Err(e) => {
                    erreur_visionnage.get_or_insert(format!("{e:?}"));
                }
            }
        }
        if dernier_releve.elapsed() >= Duration::from_secs(1) {
            dernier_releve = Instant::now();
            let m = v.relever_mesures(Instant::now());
            let cc = c.lock().unwrap();
            let s = secondes.entry(sec).or_default();
            s.abandonnees_cumul = m.images_abandonnees;
            s.ips_releve = m.images_par_seconde;
            s.debit_releve_kbps = m.debit_kbps;
            s.decodees_avec_image = cc.decodees_avec_image - avant.decodees_avec_image;
            s.decodees_sans_image = cc.decodees_sans_image - avant.decodees_sans_image;
            s.refus_decodeur = cc.refus - avant.refus;
            s.affichees = cc.affichees - avant.affichees;
            s.passages_en_attente = cc.en_attente - avant.en_attente;
            avant = Compteurs {
                decodees_avec_image: cc.decodees_avec_image,
                decodees_sans_image: cc.decodees_sans_image,
                refus: cc.refus,
                affichees: cc.affichees,
                en_attente: cc.en_attente,
                premieres_erreurs: vec![],
            };
        }
        if inactif {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    arret.store(true, Ordering::SeqCst);
    let hote = fil_hote.join().expect("fil de l'hôte");

    // ---- Rapport
    println!("\n-- Hôte, par seconde --");
    println!("s | encodées | Mo encodés | clés | sautées | ecrire_image | Mbps écrits | refus | demandes clé | unités à 1/2/3/4/5+ tranches");
    for (s, x) in &hote.secondes {
        println!(
            "{s} | {} | {:.2} | {} | {} | {} | {:.1} | {} | {} | {:?}",
            x.encodees, x.octets_encodes as f64 / 1e6, x.cles_encodees, x.sautees, x.ecritures,
            x.octets_ecrits as f64 * 8.0 / 1e6, x.refus, x.demandes, x.par_tranches
        );
    }
    println!("\n-- Spectateur, par seconde (LinkEvent::Image rendus par str0m) --");
    println!("s | événements Image | Mbps | clé | !sans_perte | horodatages distincts | même horodatage que le précédent | MF image | MF rien | MF refus | affichées | passages EnAttente | écartées (cumul) | relevé im/s");
    for (s, x) in &secondes {
        println!(
            "{s} | {} | {:.1} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {:.0}",
            x.evenements_image, x.octets as f64 * 8.0 / 1e6, x.cles, x.avec_perte, x.horodatages_distincts,
            x.meme_horodatage_que_le_precedent, x.decodees_avec_image, x.decodees_sans_image, x.refus_decodeur,
            x.affichees, x.passages_en_attente, x.abandonnees_cumul, x.ips_releve
        );
    }

    // Morceaux par unité écrite.
    let mut par_horodatage: BTreeMap<u64, Vec<&Recue>> = BTreeMap::new();
    for r in &recues {
        par_horodatage.entry(r.horodatage_ms).or_default().push(r);
    }
    let mut histo: BTreeMap<usize, u64> = BTreeMap::new();
    let mut tailles_egales = 0u64;
    let mut tailles_differentes = 0u64;
    for (h, morceaux) in &par_horodatage {
        *histo.entry(morceaux.len()).or_default() += 1;
        if let Some((taille, _, _)) = hote.unites.get(h) {
            // Les morceaux ré-émis par le dépaquetiseur portent des codes de
            // départ sur 4 octets : on compare les NAL, pas les octets.
            let somme: usize = morceaux.iter().map(|m| m.taille).sum();
            if somme.abs_diff(*taille) <= 4 * morceaux.iter().map(|m| m.nals.len()).sum::<usize>() {
                tailles_egales += 1;
            } else {
                tailles_differentes += 1;
            }
        }
    }
    println!("\nUnités écrites : {}, horodatages reçus : {}, événements Image : {}", hote.unites.len(), par_horodatage.len(), recues.len());
    println!("Morceaux par horodatage (nombre de morceaux -> nombre d'unités) : {histo:?}");
    println!("Somme des morceaux ≈ taille écrite : {tailles_egales} ; différente : {tailles_differentes}");
    println!("Morceaux marqués clé : {} ; marqués avec perte : {}", recues.iter().filter(|r| r.cle).count(), recues.iter().filter(|r| !r.sans_perte).count());

    // Structure NAL d'unités écrites, et ce que str0m en a rendu.
    let mut montrees = 0;
    for (h, (taille, cle, ns)) in &hote.unites {
        // Les trois premières, puis les images clés et les unités à plusieurs
        // tranches.
        if montrees >= 3 && !cle && tranches(ns) < 2 {
            continue;
        }
        montrees += 1;
        let l: Vec<String> = ns.iter().map(|(t, n)| format!("{}:{}", nom_nal(*t), n)).collect();
        println!("\nécrite t={h} ms, {taille} o, clé={cle}, {} NAL : {}", ns.len(), l.join(" "));
        for m in par_horodatage.get(h).into_iter().flatten() {
            let l: Vec<String> = m.nals.iter().map(|(t, n)| format!("{}:{}", nom_nal(*t), n)).collect();
            println!("   reçue {} o, clé={}, sans_perte={} : {}", m.taille, m.cle, m.sans_perte, l.join(" "));
        }
        if montrees >= 10 {
            break;
        }
    }
    let q = |v: &mut Vec<usize>| -> String {
        if v.is_empty() {
            return "aucune".into();
        }
        v.sort_unstable();
        format!("n={} min={} médiane={} max={}", v.len(), v[0], v[v.len() / 2], v[v.len() - 1])
    };
    let mut idr = hote.tailles_idr.clone();
    let mut p = hote.tailles_p.clone();
    println!("\nTailles NVENC — images clés : {} ; autres : {}", q(&mut idr), q(&mut p));
    println!("Erreurs du décodeur (5 premières) : {:?}", c.lock().unwrap().premieres_erreurs);
    println!("Erreur de visionnage : {erreur_visionnage:?}");
    println!(
        "Datagrammes émis par l'hôte : {} ; datagrammes du pair lus par le spectateur : {}",
        hote.datagrammes_emis,
        lien_spect.trafic().1
    );
}

#[test]
#[ignore = "mesure d'enquête du 03/10/2026 (NVENC, STUN), lancée à la main avec --nocapture"]
fn mesure_images_recues_contre_images_produites() {
    // Variante choisie par `SKY_MESURE` : `regroupe`, `fige`, ou les deux
    // passes de référence (réelle puis regroupée, source animée) par défaut.
    match std::env::var("SKY_MESURE").as_deref() {
        Ok("regroupe") => mesurer(true, true),
        Ok("fige") => mesurer(false, false),
        Ok("reelle") => mesurer(false, true),
        _ => {
            mesurer(false, true);
            mesurer(true, true);
        }
    }
}
