# Lot 1 : déménagement du site, de l'API et de la base sur le mini PC

Date : 25/12/2026. Validé en conception par le propriétaire le même jour.

## Contexte

Le propriétaire dispose désormais d'un mini PC serveur et d'une micro-entreprise. Les limites de
requêtes des hébergeurs, qui avaient dicté une partie des choix du projet, disparaissent.
Décisions prises le 25/12/2026 :

- la **vidéo reste en pair-à-pair** ; le mini PC ne la transporte ni ne la relaie ;
- le site, l'API et la base **quittent Vercel et Neon** ;
- adresse : **`skyshare.eriniumlab.com`**.

La suite est découpée en trois lots. Ce document ne couvre que le premier.

1. **Déménagement** (ici), à comportement identique.
2. **Présence** : voir qui partage avant de cliquer sur « Regarder ».
3. **Comptes gratuits et abonnements**, pages légales de la micro-entreprise. Les décisions « pas
   de palier gratuit » et « pas d'entreprise » du `CLAUDE.md` sont rouvertes à ce moment-là.

## Hors périmètre

Toute fonction nouvelle, hors une route de santé. Aucun changement du schéma de la base. Aucun
relais vidéo. La suppression du projet Vercel et de la base Neon : ils restent en place pour le
retour arrière, et ne seront supprimés que sur demande explicite.

## Ce qui a été constaté dans le code (25/12/2026)

- Le pilote Neon n'est importé que par `src/lib/db/index.ts` (`query`, `transaction`) et
  `scripts/migrate.ts`.
- `src/app/[locale]/layout.tsx` importe `@vercel/analytics`.
- Les pages `legal/mentions` et `legal/confidentialite` décrivent l'hébergement actuel.
- L'application écrit `https://eriniumgroup.vercel.app` en dur
  (`spike/crates/sky-compte/src/http.rs`), remplaçable par la variable `SKY_API_URL`.
- 18 fichiers de tests sur 29 visent une vraie base, lue dans `.env.local`.
- Le limiteur de débit (`src/lib/rate-limit.ts`) n'a qu'un appelant : la vérification du code de
  double authentification.
- Le site lit les erreurs de la base par leur code SQLSTATE (`23505`), que `pg` expose aussi.

## Architecture cible

| Élément | Valeur |
|---|---|
| Dossier sur le mini PC | `C:/srv/skyshare-site` |
| Conteneur et service compose | `skyshare-site` (jamais `site` : collision DNS déjà vécue) |
| Réseaux | `caddy_default`, `data_default`, aucun port publié |
| Proxy | bloc Caddy `skyshare.eriniumlab.com`, **sans directive `log`** |
| Base de production | `skyshare`, rôle `skyshare` |
| Base de répétition | `skyshare_repetition`, rôle `skyshare` |
| Base d'essai des tests | `skyshare_essais`, **rôle distinct** `skyshare_essais` |
| Mémoire | `mem_limit` 512 Mo, à confirmer à l'usage |

Le DNS n'exige rien : le joker `*.eriniumlab.com` est déjà en place. La mise en ligne suit la skill
`deployer-minipc`, y compris la mise à jour de `SERVICES.md` et du Caddyfile dans le dépôt
`D:/serveur minipc`.

## Changements de code

### Site (branche `demenagement-mini-pc`)

1. **Pilote.** `@neondatabase/serverless` remplacé par `pg` : un seul `Pool` par processus,
   `transaction` en `BEGIN` / `COMMIT` / `ROLLBACK` sur un même client, rendu au pool dans tous les
   cas. Les signatures de `query` et `transaction` ne changent pas. `scripts/migrate.ts` suit.
   Écarté : ajouter au mini PC un proxy qui imite Neon, pour garder l'ancien pilote ; ce serait un
   service de plus à maintenir.
2. **Statistiques.** `@vercel/analytics` retiré.
3. **Santé.** Route `GET /api/sante` : 200 si la base répond à `SELECT 1`, 503 sinon, sans détail.
4. **Conteneur.** `Dockerfile` (construction Next en mode `standalone`, `HOSTNAME=0.0.0.0`),
   `docker-compose.yml`, `.dockerignore` qui exclut les fichiers `.env`.
5. **Pages légales.** Hébergement : le propriétaire lui-même, avec Cloudflare en intermédiaire (il
   voit passer le trafic, adresses IP comprises) et Cloudflare R2 pour les sauvegardes chiffrées.
   Vercel et Neon retirés.
6. **Commentaires devenus faux** (Vercel, Neon, plusieurs instances) corrigés. Avec une seule
   instance, le limiteur de débit devient réellement effectif sur la double authentification.

### Application (`D:/skyshare`)

- Adresse par défaut : `https://skyshare.eriniumlab.com`. Le délai de 5 s reste ; son commentaire,
  qui parle du réveil de Neon, est réécrit.
- Les deux `CLAUDE.md` (et les `AGENTS.md`) sont mis à jour.

## Tests

- La configuration Vitest **refuse de démarrer** si le nom de la base visée ne finit pas par
  `_essais`. Le rôle distinct double cette garde côté serveur.
- `npx tsc --noEmit`, `npm test`, `npm run build` : les trois.
- `transaction` est éprouvée par neutralisation : sans le `ROLLBACK`, un test doit rougir.
- Cas limites : certains ont été établis avec le pilote Neon. Supposé, à vérifier : `pg`
  remplacerait un substitut Unicode isolé par U+FFFD là où Neon levait une erreur. Les validations
  d'entrée doivent le refuser avant la base.

## Données

La base Neon n'est **jamais écrite** par ce lot.

1. Relever la version de PostgreSQL chez Neon ; `pg_dump` doit être au moins aussi récent.
2. `pg_dump` sans propriétaires ni droits, par la connexion non mutualisée, depuis un conteneur
   jetable sur le mini PC. La chaîne de connexion passe par un fichier d'environnement supprimé
   ensuite, et n'est jamais affichée.
3. Restauration, puis comparaison du **nombre de lignes par table** (des comptes, jamais de
   contenu).
4. Le fichier d'export contient des données personnelles : supprimé après vérification.

La répétition va dans `skyshare_repetition`, la copie finale dans `skyshare` : aucune base n'est à
vider.

## Secrets

`JWT_SECRET`, `TOTP_ENCRYPTION_KEY`, `DISCORD_CLIENT_ID`, `DISCORD_CLIENT_SECRET` doivent être ceux
de la production. Sans la bonne clé TOTP, les comptes à double authentification ne peuvent plus se
connecter. Ils vont dans `D:/serveur minipc/secrets/skyshare.env` (non versionné) et dans le `.env`
du mini PC, jamais dans le chat ni dans git.

`OWNER_DISCORD_ID` est renseigné dès la première mise en ligne. Le repli écrit dans le code ne sera
retiré qu'ensuite, dans un changement à part.

## Déroulé

1. **Préparation.** Code, tests sur `skyshare_essais`.
2. **Répétition.** Copie dans `skyshare_repetition`, mise en ligne. Essais : connexion Discord sur
   le site, double authentification, connexion de l'application avec
   `SKY_API_URL=https://skyshare.eriniumlab.com`.
3. **Bascule**, sur accord du propriétaire :
   a. il coupe Vercel et détache le dépôt, pour que les deux bases ne divergent pas ;
   b. copie finale dans `skyshare`, le conteneur la vise, contrôle ;
   c. application reconstruite avec la nouvelle adresse ;
   d. la branche du site est fusionnée dans `main` — jamais avant a, sinon Vercel la déploie.

## Retour arrière

Rallumer Vercel : Neon est intacte. Ce qui aurait été créé sur le mini PC après la bascule serait à
recopier.

## Critères de fin

- [ ] Les trois vérifications du site au vert sur `skyshare_essais`.
- [ ] Nombre de lignes par table identique entre Neon et `skyshare`.
- [ ] `/api/sante` répond 200 ; une sonde Uptime Kuma la surveille.
- [ ] Connexion Discord sur le site, code de double authentification accepté.
- [ ] Partage réel entre les deux machines avec l'application reconstruite.
- [ ] L'export nocturne liste la base `skyshare`.
- [ ] Les pages légales décrivent le nouvel hébergement.

## Conséquences à connaître

- Le nouveau domaine invalide les cookies du navigateur : chacun se reconnecte une fois sur le site.
  Que l'application garde sa session n'est pas vérifié.
- Le mini PC devient un point de panne : éteint, plus aucune nouvelle connexion ne s'établit.
- S'auto-héberger désigne le propriétaire comme hébergeur dans les mentions légales. Les
  informations à publier avec une micro-entreprise sont à vérifier auprès d'une source officielle.

## Non vérifié à ce stade

- Que les valeurs de `.env.local` sont celles de la production, et quelle base Neon elle vise.
- Que la protection de Cloudflare laisse passer le client HTTP de l'application.
- Les variables nécessaires au moment de la construction Next.
- Que pousser une branche du site ne crée qu'une préversion Vercel.

## Actions du propriétaire

- Ajouter `https://skyshare.eriniumlab.com/api/auth/callback` dans le portail développeur Discord.
- Déposer les secrets de production dans le fichier indiqué.
- Couper Vercel à la bascule.
- Créer la sonde Uptime Kuma.
