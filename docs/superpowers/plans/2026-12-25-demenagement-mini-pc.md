# Déménagement sur le mini PC : plan d'exécution

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Les tâches 2 et 3 vont à un implémenteur ; les tâches 1, 4 et 5 touchent des secrets et des machines et restent au contrôleur.

**Goal:** servir l'API et les pages de connexion de SkyShare depuis le mini PC, sur `https://skyshare.eriniumlab.com`, à comportement identique.

**Architecture:** le projet Next existant tourne dans un conteneur derrière Caddy, sur la base PostgreSQL 17 du mini PC. Le pilote Neon est remplacé par `pg`. La vidéo reste en pair-à-pair.

**Tech Stack:** Next 16.2.2, `pg`, Vitest 4, Docker, Caddy, PostgreSQL 17.

**Spec:** `docs/superpowers/specs/2026-12-25-demenagement-mini-pc-design.md`

## Global Constraints

- Dépôt du site : `D:/Mods Minecraft/EriniumGroupWebsite`, branche `demenagement-mini-pc`. **Ne jamais pousser ni fusionner `main`.**
- La base Neon n'est **jamais écrite** : ni DDL, ni insertion, ni mise à jour, ni suppression.
- Ne jamais imprimer une chaîne de connexion, un secret ou une adresse IP d'utilisateur.
- Aucun changement du schéma de la base.
- Les signatures de `query` et `transaction` ne changent pas.
- Aucune fonction nouvelle hors `GET /api/sante`. La vitrine n'est pas retravaillée (décision du propriétaire du 25/12/2026 : pas d'abonnement, logiciel pour ses connaissances).
- Français avec accents dans les commentaires et les commits.
- Jamais `git add -A`.
- Les fichiers contenant du JSON, des antislashs ou des expressions régulières s'écrivent avec les outils d'édition, jamais par heredoc.
- Constructions et tests passent par le lanceur `~/.claude/outils/lancer-minecraft.ps1 -Build`.

---

### Task 1: Bases sur le mini PC (contrôleur)

- [ ] Créer les rôles `skyshare` et `skyshare_essais`, et les bases `skyshare`, `skyshare_repetition` (propriétaire `skyshare`) et `skyshare_essais` (propriétaire `skyshare_essais`), avec `REVOKE CONNECT ... FROM PUBLIC`.
- [ ] Mots de passe aléatoires hexadécimaux, rangés dans `D:/serveur minipc/secrets/` (non versionné).
- [ ] Sauvegarder `.env.local` du site dans ce même dossier, puis y faire viser `DATABASE_URL` sur `skyshare_essais`.
- [ ] Vérifier que le PC principal joint la base.

### Task 2: Pilote `pg` et tests (implémenteur)

**Files:**
- Modify: `package.json`, `package-lock.json`, `src/lib/db/index.ts`, `scripts/migrate.ts`, `vitest.config.ts`
- Create: `src/lib/db/__tests__/transaction.test.ts`

**Interfaces:**
- Produces: `query<T>(text, params?): Promise<T[]>` et `transaction(requetes): Promise<any[][]>`, inchangées.

- [ ] **Step 1 : garde des tests.** Dans `vitest.config.ts`, après `chargerEnvLocal();` :

```ts
// Des tests de ce dépôt écrivent dans la base qu'on leur donne. Ils ont visé
// par le passé celle de `.env.local`, quelle qu'elle soit : on refuse
// désormais tout nom qui ne finit pas par « _essais ». Le message ne recopie
// jamais l'adresse, qui contient un mot de passe.
function exigerBaseDEssai(): void {
  const url = process.env.DATABASE_URL || process.env.POSTGRES_URL;
  if (!url) return;
  let base: string;
  try {
    base = new URL(url).pathname.slice(1);
  } catch {
    throw new Error("Adresse de base illisible : tests refusés.");
  }
  if (!base.endsWith("_essais")) {
    throw new Error("La base visée n'est pas une base d'essai (nom en « _essais ») : tests refusés.");
  }
  // Sans ceci, un test qui retire DATABASE_URL retomberait sur POSTGRES_URL.
  process.env.DATABASE_URL = url;
  delete process.env.POSTGRES_URL;
}

exigerBaseDEssai();
```

- [ ] **Step 2 :** vérifier la garde dans les deux sens (nom sans `_essais` : refus ; base d'essai : départ).
- [ ] **Step 3 :** (la migration se fait au Step 9, une fois le pilote remplacé).
- [ ] **Step 4 :** `npm install pg` et `npm install -D @types/pg` ; `npm uninstall @neondatabase/serverless`.
- [ ] **Step 5 :** dans `src/lib/db/index.ts`, remplacer l'import, `sql()`, `query` et `transaction` :

```ts
import { Pool } from "pg";

let pool: Pool | undefined;

function lePool(): Pool {
  if (!pool) {
    const url = process.env.DATABASE_URL || process.env.POSTGRES_URL;
    if (!url) throw new Error("DATABASE_URL absente");
    pool = new Pool({
      connectionString: url,
      max: 5,
      connectionTimeoutMillis: 5000,
      allowExitOnIdle: true,
    });
    // Sans écouteur, la perte d'une connexion au repos (redémarrage de
    // PostgreSQL) arrête le processus. L'erreur n'est pas recopiée : elle peut
    // porter une adresse.
    pool.on("error", () => console.error("base : connexion au repos perdue"));
  }
  return pool;
}

export async function query<T = any>(text: string, params: unknown[] = []): Promise<T[]> {
  const r = await lePool().query(text, params);
  return r.rows as T[];
}

export async function transaction(
  requetes: Array<{ text: string; params?: unknown[] }>,
): Promise<any[][]> {
  const client = await lePool().connect();
  let casse = false;
  try {
    await client.query("BEGIN");
    const resultats: any[][] = [];
    for (const r of requetes) {
      resultats.push((await client.query(r.text, r.params ?? [])).rows);
    }
    await client.query("COMMIT");
    return resultats;
  } catch (erreur) {
    try {
      await client.query("ROLLBACK");
    } catch {
      casse = true;
    }
    throw erreur;
  } finally {
    // Un client dont le ROLLBACK a échoué est détruit, pas rendu au pool.
    client.release(casse);
  }
}
```

Garder les commentaires qui expliquent pourquoi ces fonctions existent ; retirer ceux qui décrivent le pilote Neon.

- [ ] **Step 6 :** `scripts/migrate.ts` : `import { Client } from "pg";`, un `Client` sur la même adresse, `connect()` avant la boucle, `client.query(instruction)`, `end()` dans un `finally`. Le découpage des instructions ne change pas.
- [ ] **Step 7 : le test.** `src/lib/db/__tests__/transaction.test.ts` :

```ts
// @vitest-environment node
import { afterAll, describe, expect, it } from "vitest";
import { query, transaction } from "../index";

const BASE_DISPONIBLE = Boolean(process.env.DATABASE_URL);

describe.skipIf(!BASE_DISPONIBLE)("transaction", () => {
  afterAll(async () => {
    await query("DROP TABLE IF EXISTS essai_transaction");
  });

  it("n'écrit rien quand une instruction échoue, et rend un client sain", async () => {
    await query("CREATE TABLE IF NOT EXISTS essai_transaction (v INTEGER PRIMARY KEY)");
    await query("DELETE FROM essai_transaction");

    await expect(
      transaction([
        { text: "INSERT INTO essai_transaction VALUES ($1)", params: [1] },
        { text: "INSERT INTO essai_transaction VALUES ($1)", params: [1] },
      ]),
    ).rejects.toMatchObject({ code: "23505" });

    expect(await query("SELECT v FROM essai_transaction")).toEqual([]);
  });

  it("rend les lignes de chaque instruction, dans l'ordre", async () => {
    const [a, b] = await transaction([
      { text: "SELECT $1::int AS n", params: [1] },
      { text: "SELECT $1::int AS n", params: [2] },
    ]);
    expect([a, b]).toEqual([[{ n: 1 }], [{ n: 2 }]]);
  });
});
```

- [ ] **Step 8 : neutralisation.** Retirer le `ROLLBACK`, constater que le premier test rougit, le remettre.
- [ ] **Step 9 :** `npm run db:migrate` puis `npx tsc --noEmit` et `npm test`. Chaque échec est analysé : un écart de comportement entre Neon et `pg` se corrige dans le code de validation, pas en affaiblissant le test.
- [ ] **Step 10 :** commit.

### Task 3: Conteneur, santé, textes (implémenteur)

**Files:**
- Create: `src/app/api/sante/route.ts`, `src/app/api/sante/__tests__/route.test.ts`, `Dockerfile`, `docker-compose.yml`, `.dockerignore`
- Modify: `next.config.ts`, `src/app/[locale]/layout.tsx`, `package.json`, `src/i18n/messages/fr.json`, `src/i18n/messages/en.json`, `src/app/[locale]/(site)/legal/mentions/page.tsx`, `src/app/[locale]/(site)/legal/confidentialite/page.tsx`, `src/lib/rate-limit.ts`

- [ ] **Santé** (test d'abord : 200 `{ ok: true }` ; 503 `{ ok: false }` quand `query` échoue, sans détail) :

```ts
import { query } from "@/lib/db";

export const dynamic = "force-dynamic";

export async function GET() {
  try {
    await query("SELECT 1");
    return Response.json({ ok: true });
  } catch {
    return Response.json({ ok: false }, { status: 503 });
  }
}
```

- [ ] **Statistiques :** retirer `<Analytics />`, son import, son commentaire, et `npm uninstall @vercel/analytics`.
- [ ] **`next.config.ts` :** `output: "standalone"`.
- [ ] **`Dockerfile` :**

```dockerfile
FROM node:24-alpine AS deps
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci

FROM node:24-alpine AS build
WORKDIR /app
COPY --from=deps /app/node_modules ./node_modules
COPY . .
ARG SITE_URL
ENV SITE_URL=$SITE_URL NEXT_TELEMETRY_DISABLED=1
RUN npm run build

FROM node:24-alpine
WORKDIR /app
ENV NODE_ENV=production NEXT_TELEMETRY_DISABLED=1 HOSTNAME=0.0.0.0 PORT=3000
COPY --from=build /app/.next/standalone ./
COPY --from=build /app/.next/static ./.next/static
COPY --from=build /app/public ./public
USER node
EXPOSE 3000
CMD ["node", "server.js"]
```

- [ ] **`docker-compose.yml` :**

```yaml
services:
  skyshare-site:
    build:
      context: .
      args:
        SITE_URL: https://skyshare.eriniumlab.com
    container_name: skyshare-site
    restart: unless-stopped
    env_file: .env
    mem_limit: 512m
    networks: [caddy_default, data_default]

networks:
  caddy_default: { external: true }
  data_default: { external: true }
```

- [ ] **`.dockerignore` :** `node_modules`, `.next`, `.git`, `.env`, `.env.*`, `.vercel`, `.superpowers`, `docs`, `design`, `.github`.
- [ ] **Textes légaux (fr et en), le strict nécessaire pour rester vrais :** le site est hébergé par son éditeur sur son propre serveur ; Cloudflare sert d'intermédiaire (il voit passer le trafic, adresses IP comprises) et stocke les sauvegardes chiffrées (R2) ; Discord pour la connexion. Retirer Vercel, Neon et la mesure d'audience. **Ne pas inventer d'adresse postale** : aucune coordonnée personnelle n'est ajoutée.
- [ ] **Commentaires** devenus faux (Vercel, Neon, plusieurs instances) dans les fichiers touchés et `src/lib/rate-limit.ts`.
- [ ] `npx tsc --noEmit`, `npm test`, `npm run build` avec `SITE_URL=https://skyshare.eriniumlab.com`. Commit, puis `git push -u origin demenagement-mini-pc`.

### Task 4: Répétition (contrôleur)

- [ ] Écrire le `.env` de production (secrets repris de `.env.local`, sans les afficher ; `DATABASE_URL` vers `skyshare_repetition` ; `SITE_URL` ; `DISCORD_REDIRECT_URI` ; `OWNER_DISCORD_ID`).
- [ ] Relever la version PostgreSQL de Neon, copier avec `pg_dump` (lecture seule), restaurer dans `skyshare_repetition`, comparer le nombre de lignes par table, supprimer l'export.
- [ ] Déployer (`git archive`, `compose up -d --build`), bloc Caddy sans `log`, recharger.
- [ ] Vérifier : `/api/sante` 200, pages `fr` et `en`, `/api/sky/sync` sans jeton 401, redirection Discord avec la bonne adresse de retour, journaux sans erreur.
- [ ] `SERVICES.md` et Caddyfile commités dans `D:/serveur minipc`.

### Task 5: Application et documents (contrôleur)

- [ ] `spike/crates/sky-compte/src/http.rs` : adresse par défaut et commentaire du délai ; tests de `sky-compte`.
- [ ] `CLAUDE.md`, `AGENTS.md`, `tasks/todo.md` : nouvelle situation et ce qui reste à la main du propriétaire.
- [ ] Revue indépendante de l'ensemble avant de conclure.

## Ce qui reste au propriétaire (bascule)

1. Ajouter `https://skyshare.eriniumlab.com/api/auth/callback` dans le portail développeur Discord.
2. Essayer la connexion sur le site.
3. Couper Vercel et détacher le dépôt. Alors seulement : copie finale dans `skyshare`, application reconstruite, fusion dans `main`.
