//! Configuration et client HTTP synchrone vers l'API du site.

use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::erreur::{corps_sans_en_tete, ErreurCompte};

/// Serveur de production, utilisé quand `SKY_API_URL` est absente.
const BASE_URL_PAR_DEFAUT: &str = "https://skyshare.eriniumlab.com";

/// Délai par requête. Il avait été calé sur le réveil de la base hébergée d'alors
/// (748,8 ms mesurés) ; le serveur maison n'a pas ce réveil, mais une connexion
/// lente reste possible. Ne pas l'abaisser sans mesure.
const DELAI: Duration = Duration::from_secs(5);

/// Configuration du client : seulement l'URL de base de l'API.
#[derive(Debug, Clone)]
pub struct Config {
    pub base_url: String,
}

impl Config {
    /// Lit `SKY_API_URL`, ou retombe sur le serveur de production si la
    /// variable est absente ou invalide.
    pub fn depuis_env() -> Config {
        let base_url = std::env::var("SKY_API_URL").unwrap_or_else(|_| BASE_URL_PAR_DEFAUT.to_string());
        Config { base_url }
    }

    /// Construit une configuration visant `url` explicitement — c'est ce
    /// que les tests des tâches suivantes utilisent pour viser le serveur
    /// double.
    pub fn vers(url: &str) -> Config {
        Config { base_url: url.to_string() }
    }
}

/// Issue d'une requête dont certains statuts, en plus d'un 2xx et de 401,
/// sont des résultats métier attendus (404, 409, ...) plutôt que des
/// erreurs de protocole imprévues.
///
/// Ajoutée pour la tâche 8 (`sky_compte::annuaire`) — `ajouter_ami` et
/// `accepter_ami` doivent distinguer un 404 (« code introuvable » /
/// « amitié introuvable ») d'un 409 (« demande déjà existante »), ce
/// qu'aucune des deux méthodes existantes ne permettait : elles écrasent
/// tout statut hors 401/2xx dans `ErreurCompte::Protocole(String)`, et en
/// extraire le code depuis la chaîne de caractères pour les redistinguer
/// est exactement ce que ce type évite. Réutilisée telle quelle par la
/// tâche 9.
pub enum ReponseHttp<T> {
    /// Statut 2xx, corps décodé en `T`.
    Succes(T),
    /// Tout statut autre que 2xx et 401 : le code d'état et le corps de la
    /// réponse, rédigé par `corps_sans_en_tete` (jamais de jeton, par la
    /// même garantie que `ErreurCompte::Protocole`). C'est à l'appelant de
    /// faire correspondre `statut` à un cas métier connu ; un statut qu'il
    /// ne reconnaît pas reste pour lui une erreur à traiter comme telle.
    Refus { statut: u16, corps: String },
}

/// Issue BRUTE d'une requête — voir `ClientHttp::issue_requete`. Distincte
/// de `ReponseHttp` : `Succes` porte ici la `ureq::Response` non décodée,
/// jamais un `T` déjà désérialisé.
enum IssueRequete {
    // `Box` : `ureq::Response` pèse largement plus que la variante `Refus`
    // (clippy::large_enum_variant) — l'indirection évite que CHAQUE valeur
    // de cet enum, y compris un simple refus, porte la taille du plus gros
    // cas.
    Succes(Box<ureq::Response>),
    Refus { statut: u16, corps: String },
}

/// Client HTTP synchrone vers l'API du site — pas de runtime asynchrone,
/// `ureq` bloque le thread appelant le temps de la requête.
pub struct ClientHttp {
    agent: ureq::Agent,
    base_url: String,
}

impl ClientHttp {
    /// Construit un client dont le délai d'attente est fixé une fois pour
    /// toutes à `DELAI` — voir sa documentation pour la raison de cette
    /// valeur.
    pub fn new(config: &Config) -> ClientHttp {
        let agent = ureq::AgentBuilder::new().timeout(DELAI).build();
        ClientHttp { agent, base_url: config.base_url.clone() }
    }

    fn url(&self, chemin: &str) -> String {
        format!("{}{}", self.base_url, chemin)
    }

    fn avec_jeton(requete: ureq::Request, jeton: Option<&str>) -> ureq::Request {
        match jeton {
            Some(j) => requete.set("Authorization", &format!("Bearer {j}")),
            None => requete,
        }
    }

    /// Requête `GET` désérialisée en `T`. `jeton`, s'il est fourni, est posé
    /// dans l'en-tête `Authorization` — jamais dans le chemin ni dans un
    /// message d'erreur.
    pub fn get_json<T: DeserializeOwned>(&self, chemin: &str, jeton: Option<&str>) -> Result<T, ErreurCompte> {
        let requete = Self::avec_jeton(self.agent.get(&self.url(chemin)), jeton);
        Self::traiter_reponse(requete.call())
    }

    /// Requête `POST` avec un corps JSON sérialisé depuis `corps`, réponse
    /// désérialisée en `T`. Même règle que `get_json` pour `jeton`.
    pub fn post_json<B: Serialize, T: DeserializeOwned>(
        &self,
        chemin: &str,
        corps: &B,
        jeton: Option<&str>,
    ) -> Result<T, ErreurCompte> {
        let requete = Self::avec_jeton(self.agent.post(&self.url(chemin)), jeton);
        Self::traiter_reponse(requete.send_json(corps))
    }

    /// Traduit une réponse `ureq` en `Result<T, ErreurCompte>`. Le corps
    /// d'une réponse en erreur peut contenir un message serveur (jamais un
    /// jeton — le jeton ne voyage que dans l'en-tête `Authorization`, que
    /// `ureq` ne renvoie pas dans l'erreur), donc `depuis_statut` peut le
    /// lire sans risque.
    fn traiter_reponse<T: DeserializeOwned>(reponse: Result<ureq::Response, ureq::Error>) -> Result<T, ErreurCompte> {
        match reponse {
            Ok(rep) => rep.into_json::<T>().map_err(|e| ErreurCompte::Protocole(e.to_string())),
            Err(ureq::Error::Status(statut, rep)) => {
                let corps = rep.into_string().unwrap_or_default();
                Err(ErreurCompte::depuis_statut(statut, &corps))
            }
            Err(ureq::Error::Transport(transport)) => Err(ErreurCompte::Reseau(transport.to_string())),
        }
    }

    /// Requête `POST` qui rend les refus métier attendus (404, 409, ...)
    /// comme une valeur plutôt que comme une erreur de protocole — voir
    /// `ReponseHttp`. Même garanties que `post_json` pour `jeton` et pour
    /// l'absence de jeton dans un message d'erreur.
    pub fn post_json_avec_refus<B: Serialize, T: DeserializeOwned>(
        &self,
        chemin: &str,
        corps: &B,
        jeton: Option<&str>,
    ) -> Result<ReponseHttp<T>, ErreurCompte> {
        let requete = Self::avec_jeton(self.agent.post(&self.url(chemin)), jeton);
        Self::traiter_reponse_avec_refus(requete.send_json(corps))
    }

    /// Comme `traiter_reponse`, mais un statut autre que 2xx/401 devient
    /// `Ok(ReponseHttp::Refus { .. })` plutôt que `Err(ErreurCompte::Protocole(_))`.
    /// 401 reste `Err(ErreurCompte::Refuse)` — c'est ce qui permet à
    /// `avec_jeton_valide` de continuer à renouveler dessus sans rien savoir
    /// de `ReponseHttp`.
    fn traiter_reponse_avec_refus<T: DeserializeOwned>(
        reponse: Result<ureq::Response, ureq::Error>,
    ) -> Result<ReponseHttp<T>, ErreurCompte> {
        match Self::issue_requete(reponse)? {
            IssueRequete::Succes(rep) => rep
                .into_json::<T>()
                .map(ReponseHttp::Succes)
                .map_err(|e| ErreurCompte::Protocole(e.to_string())),
            IssueRequete::Refus { statut, corps } => Ok(ReponseHttp::Refus { statut, corps }),
        }
    }

    /// Branche commune à `traiter_reponse_avec_refus` et
    /// `post_json_reponse_vide_avec_refus` — RONDE DE CORRECTION 1 (Mineur
    /// 1 de la revue de la tâche 9) : les deux dupliquaient ~10 lignes de
    /// décision 401/statut/transport, identiques mot pour mot. Ce que fait
    /// un SUCCÈS diffère entre les deux (décoder un corps, ou l'ignorer sur
    /// un 204) — c'est la SEULE chose que cette fonction laisse à
    /// l'appelant, en lui rendant la `ureq::Response` brute plutôt qu'un
    /// `T` déjà décodé.
    fn issue_requete(reponse: Result<ureq::Response, ureq::Error>) -> Result<IssueRequete, ErreurCompte> {
        match reponse {
            Ok(rep) => Ok(IssueRequete::Succes(Box::new(rep))),
            Err(ureq::Error::Status(401, _)) => Err(ErreurCompte::Refuse),
            Err(ureq::Error::Status(statut, rep)) => {
                let corps = rep.into_string().unwrap_or_default();
                Ok(IssueRequete::Refus { statut, corps: corps_sans_en_tete(&corps).into_owned() })
            }
            Err(ureq::Error::Transport(transport)) => Err(ErreurCompte::Reseau(transport.to_string())),
        }
    }

    /// Requête `POST` avec un corps JSON, pour une route dont le SUCCÈS ne
    /// porte AUCUN corps de réponse (`204`, `POST /api/sky/envelopes`).
    ///
    /// AJOUTÉE POUR LA TÂCHE 9 : `post_json_avec_refus` (et `post_json`)
    /// appellent `rep.into_json::<T>()` sur TOUT 2xx — sur un 204 dont le
    /// corps est vide, ce décodage échoue toujours et transformerait un
    /// dépôt RÉUSSI en `ErreurCompte::Protocole`, précisément quand tout a
    /// fonctionné. Cette méthode ne décode jamais un succès : tout 2xx
    /// devient `ReponseHttp::Succes(())`, sans lire le corps. Mêmes
    /// garanties que `post_json_avec_refus` par ailleurs : 401 →
    /// `Err(ErreurCompte::Refuse)` (pour que `avec_jeton_valide` continue de
    /// renouveler dessus), échec de transport → `Err(ErreurCompte::Reseau)`,
    /// tout autre statut → `Ok(ReponseHttp::Refus { .. })` avec le corps
    /// rédigé par `corps_sans_en_tete`.
    pub fn post_json_reponse_vide_avec_refus<B: Serialize>(
        &self,
        chemin: &str,
        corps: &B,
        jeton: Option<&str>,
    ) -> Result<ReponseHttp<()>, ErreurCompte> {
        let requete = Self::avec_jeton(self.agent.post(&self.url(chemin)), jeton);
        match Self::issue_requete(requete.send_json(corps))? {
            IssueRequete::Succes(_reponse_2xx) => Ok(ReponseHttp::Succes(())),
            IssueRequete::Refus { statut, corps } => Ok(ReponseHttp::Refus { statut, corps }),
        }
    }

    /// Requête `DELETE` pour une route dont le SUCCÈS ne porte AUCUN corps
    /// (`204`, `DELETE /api/sky/devices/{id}`).
    ///
    /// AJOUTÉE À LA VAGUE DE CORRECTION FINALE (I1) : `rattacher_appareil`
    /// (`annuaire.rs`) révoque l'appareil de l'ancienne session par cette
    /// route. Mêmes garanties que `post_json_reponse_vide_avec_refus` : même
    /// délai (`DELAI`, porté par l'agent), succès 2xx jamais décodé, 401 →
    /// `Err(ErreurCompte::Refuse)` pour que `avec_jeton_valide` renouvelle
    /// dessus, échec de transport → `Err(ErreurCompte::Reseau)`, tout autre
    /// statut → `Ok(ReponseHttp::Refus { .. })` avec le corps rédigé par
    /// `corps_sans_en_tete`. `jeton` voyage dans l'en-tête `Authorization`,
    /// jamais dans le chemin ni dans un message d'erreur.
    pub fn delete_reponse_vide_avec_refus(
        &self,
        chemin: &str,
        jeton: Option<&str>,
    ) -> Result<ReponseHttp<()>, ErreurCompte> {
        let requete = Self::avec_jeton(self.agent.delete(&self.url(chemin)), jeton);
        match Self::issue_requete(requete.call())? {
            IssueRequete::Succes(_reponse_2xx) => Ok(ReponseHttp::Succes(())),
            IssueRequete::Refus { statut, corps } => Ok(ReponseHttp::Refus { statut, corps }),
        }
    }

    /// Requête à méthode explicite (`PATCH`, `PUT`) avec un corps JSON, pour une
    /// route dont le SUCCÈS ne porte aucun corps (`204`) — AJOUTÉE AU JALON 1
    /// pour les listes (`PATCH /api/sky/lists/{id}`, `PUT
    /// /api/sky/lists/{id}/members`). Mêmes garanties que
    /// `post_json_reponse_vide_avec_refus` : délai de l'agent, succès jamais
    /// décodé, 401 → `Err(Refuse)` pour que `avec_jeton_valide` renouvelle,
    /// transport → `Err(Reseau)`, autre statut → `Ok(Refus)` au corps rédigé.
    pub fn envoyer_json_reponse_vide_avec_refus<B: Serialize>(
        &self,
        methode: &str,
        chemin: &str,
        corps: &B,
        jeton: Option<&str>,
    ) -> Result<ReponseHttp<()>, ErreurCompte> {
        let requete = Self::avec_jeton(self.agent.request(methode, &self.url(chemin)), jeton);
        match Self::issue_requete(requete.send_json(corps))? {
            IssueRequete::Succes(_reponse_2xx) => Ok(ReponseHttp::Succes(())),
            IssueRequete::Refus { statut, corps } => Ok(ReponseHttp::Refus { statut, corps }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn aucun_jeton_dans_lechec_reseau_reel_dun_delete() {
        // Même preuve que le test suivant, sur la méthode `DELETE` ajoutée
        // pour I1 : rougirait si elle glissait `jeton` dans le message.
        let client = ClientHttp::new(&Config::vers("http://127.0.0.1:1"));
        let r = client.delete_reponse_vide_avec_refus("/api/sky/devices/1", Some("SENTINEL-JETON"));
        let erreur = match r {
            Err(e) => e,
            Ok(_) => panic!("attendu un échec de transport vers le port 1"),
        };
        assert!(matches!(erreur, ErreurCompte::Reseau(_)));
        assert!(!erreur.to_string().contains("SENTINEL-JETON"));
    }

    #[test]
    fn aucun_jeton_dans_lechec_reseau_reel_d_un_envoi_sans_corps_de_reponse() {
        // Même preuve que pour `DELETE` : rougirait si la méthode ajoutée au
        // jalon 1 glissait `jeton` dans le message d'erreur.
        let client = ClientHttp::new(&Config::vers("http://127.0.0.1:1"));
        let r = client.envoyer_json_reponse_vide_avec_refus(
            "PATCH",
            "/api/sky/lists/1",
            &serde_json::json!({ "nom": "x" }),
            Some("SENTINEL-JETON"),
        );
        let erreur = match r {
            Err(e) => e,
            Ok(_) => panic!("attendu un échec de transport vers le port 1"),
        };
        assert!(matches!(erreur, ErreurCompte::Reseau(_)));
        assert!(!erreur.to_string().contains("SENTINEL-JETON"));
    }

    #[test]
    fn aucun_jeton_dans_lechec_reseau_reel() {
        // Passe par le vrai chemin ClientHttp -> traiter_reponse, contrairement au
        // test manuel d'erreur.rs. Le port 1 en local refuse la connexion tout de
        // suite (échec de transport réel, pas de délai de 5 s à attendre) : ce test
        // rougirait si get_json se mettait un jour à glisser `jeton` dans le message
        // d'erreur — voir ronde de correction 1.
        let client = ClientHttp::new(&Config::vers("http://127.0.0.1:1"));
        let r: Result<Value, ErreurCompte> = client.get_json("/x", Some("SENTINEL-JETON"));
        assert!(!r.unwrap_err().to_string().contains("SENTINEL-JETON"));
    }
}
