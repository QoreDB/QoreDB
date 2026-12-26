# Plan v0.2.0 — Le changement de base de données, de l'idée à la production

Statut : proposition du 2026-12-26, non démarrée. Établie sur le commit `197b696`
(v0.1.42 publiée le 2026-12-08). Les décisions de la dernière section restent à prendre.

## Idée directrice

QoreDB sait déjà générer une migration, analyser son impact, rejouer des requêtes,
vérifier des contrats de données et comparer deux schémas. Chacune de ces briques vit
dans son propre panneau ; l'utilisateur doit savoir laquelle lancer, dans quel ordre, et
retenir les résultats.

La v0.2.0 les réunit autour d'un seul objet : le changement. Un changement contient une
intention, une ou plusieurs migrations, les vérifications à passer et leurs preuves. Il
vit dans `.qoredb/`, se relit dans Git comme du code, et suit le même parcours qu'il soit
écrit à la main, généré depuis un diff ou proposé par un agent IA.

Promesse en une phrase : aucune modification n'arrive en production sans avoir été
analysée, répétée ailleurs et relue.

### Pourquoi ce thème

- Il s'appuie sur l'existant : Migrations, Blast Radius, Replay, Contracts, schema diff,
  CLI et MCP. L'effort porte sur la cohérence plus que sur de nouvelles surfaces.
- Il répond à l'arrivée des agents. Le serveur `qore-mcp` est en lecture seule : un agent
  peut comprendre une base, mais n'a aucun chemin sûr pour proposer une modification.
- Il donne un contenu produit à l'offre Team, qui ajoute aujourd'hui surtout de la gestion
  de sièges et de la facturation.
- Le besoin est validé ailleurs, sous une autre forme :
  [Bytebase](https://docs.bytebase.com/change-database/change-workflow.md) propose ce type
  de workflow autour d'un serveur central. QoreDB peut le proposer sans serveur, dans
  l'outil où le développeur travaille déjà, avec Git comme support de relecture.

### Ce que verra l'utilisateur

1. Il modifie une table dans l'éditeur visuel, ou demande à un agent de le faire.
2. QoreDB crée un changement avec le SQL `up` et `down`.
3. Il lance une répétition sur une base de test et obtient un verdict unique : impact,
   requêtes cassées ou ralenties, contrats violés, retour arrière vérifié.
4. Il pousse la branche ; la CI rejoue les vérifications et commente la pull request.
5. Après relecture, il applique en staging puis en production. QoreDB refuse si le SQL ou
   le schéma cible a changé depuis la vérification.

## État de départ vérifié

| Constat | Source | Conséquence |
| --- | --- | --- |
| Le runner de migrations est dans le shell desktop | `src-tauri/src/commands/migrations.rs` | Ni la CLI ni la CI ne peuvent l'utiliser |
| Le diff de schéma et les générateurs DDL sont en TypeScript | `src/lib/migrations/`, `src/lib/ddl/` | Même limite, et licence vérifiée côté interface seulement (audit C3) |
| Aucun verrou en base ni garde d'ordre à l'application | audit D4 ; `MigrationBlockReason` | `0003` peut passer avant `0001` ; deux postes ne se coordonnent que par la ligne d'historique |
| Le schéma cible n'est pas transmis (`schema: None`) | `migration_namespace` | PostgreSQL utilise le `search_path` de la session |
| `TableSchema` ignore CHECK, actions de FK, FK composites et colonnes générées | `qore-core/src/types.rs` | Un diff peut être incomplet sans le signaler |
| Le Sandbox détecte un conflit seulement si zéro ligne est touchée | `qore-service/src/mutation/batch.rs`, audit C4 | Une modification concurrente peut être écrasée |
| Les baselines sont ignorées par Git | `src-tauri/src/workspace/manager.rs` | Deux développeurs peuvent avoir des références divergentes |

Les constats de l'audit sont détaillés dans [Claims vs Code](../audits/CLAIMS_VS_CODE.md).

## Trois livraisons

Chaque étape est publiable et utile seule. Les tailles sont relatives : S, M, L.

### Étape 1 — v0.1.43 : correctifs à sortir sans attendre

| Sujet | Taille | Critère d'acceptation |
| --- | --- | --- |
| [#89](https://github.com/QoreDB/QoreDB/issues/89) : crash SIGILL au lancement | S | Les binaires Linux et Windows x86-64, y compris `qore` et `qore-mcp`, démarrent sous un CPU émulé x86-64-v2 en CI |
| [#84](https://github.com/QoreDB/QoreDB/issues/84) : colonnes `_status` et `_key` écrasées dans l'export JSON | S | Un test couvre des colonnes portant ces noms ; métadonnées et valeurs restent lisibles séparément |
| [#85](https://github.com/QoreDB/QoreDB/issues/85) : défilement horizontal perdu au tri | S | Tri, filtre et rafraîchissement gardent la position horizontale ; la verticale revient en haut |
| [#86](https://github.com/QoreDB/QoreDB/issues/86) : masquer une base ou en choisir une par défaut | M | Le choix persiste par connexion ; la base favorite s'ouvre seule et la recherche y cible d'abord les tables |

Le SIGILL vient du réglage `target-cpu=x86-64-v3` dans `src-tauri/.cargo/config.toml` : il
exige AVX2 et exclut les processeurs plus anciens. Passer à `x86-64-v2` et mesurer le coût
sur le chemin de décodage avant publication. Pour #84, le changement de forme du JSON doit
figurer dans les notes de version ; l'auteur de l'issue propose une pull request.

### Étape 2 — v0.1.44 : un socle commun à l'application, la CLI et la CI

Lot 2.1, runner de migrations partagé (L). Déplacer le runner vers `qore-service` en
conservant sa licence Apache-2.0. La commande Tauri devient un adaptateur.

- Verrou en base là où le moteur le permet (PostgreSQL, MySQL, SQL Server), avec un
  message clair ailleurs.
- Refus d'appliquer une version hors ordre, levable explicitement.
- Schéma cible explicite, historique indexé sur la version numérique avec reprise des
  historiques existants, lignes orphelines affichées.
- Accepté si les scénarios actuels passent sans régression sur SQLite, PostgreSQL et
  MySQL, et si deux processus concurrents n'appliquent une migration qu'une seule fois.

Lot 2.2, schéma fidèle et diff côté Rust (L). Enrichir l'introspection, puis porter le diff
et les générateurs DDL.

- Couvrir CHECK, actions de FK, FK composites et colonnes générées pour PostgreSQL,
  MySQL/MariaDB, SQLite et SQL Server. Ailleurs, déclarer ce qui n'est pas lu plutôt que
  de conclure à une absence de différence.
- Convertir les tests TypeScript en fixtures partagées, exécutées contre les deux
  implémentations, avant de supprimer l'ancienne.
- Garder Apache-2.0 pour les générateurs DDL et BUSL-1.1 pour le diff, avec contrôle de
  licence côté backend.
- Définir une empreinte de schéma stable : deux lectures d'une base inchangée donnent la
  même valeur.

Lot 2.3, `qore migrate status|plan|apply` (M). Sorties JSON et JUnit, codes retour alignés
sur `qore contract` et `qore replay`. `AgentVault` force aujourd'hui la lecture seule
(`qore-service/src/agent_access.rs`) : l'écriture demande donc une autorisation distincte,
connexion par connexion, que `expose_to_agents` n'accorde pas. La répétition en CI (3.2 et
3.5) dépend de cette même autorisation.

Lot 2.4, passage à sqlx 0.9 (M). Il corrige aussi
[#88](https://github.com/QoreDB/QoreDB/issues/88) : `end of year` date de SQLite 3.54.0,
alors que sqlx 0.8 impose une version qui embarque SQLite 3.46.0. sqlx 0.9.1 accepte
`libsqlite3-sys` 0.40.0, qui embarque 3.54.1. Il faut reporter le correctif local de
`vendor/sqlx-mysql` ; ce lot reste donc séparé de la v0.1.43.

### Étape 3 — v0.2.0 : les changements

Lot 3.1, modèle et invariants (M). Un changement est un manifeste sous
`.qoredb/changes/` : intention, auteur, origine (humain ou agent), migrations, contrats et
jeux Replay à passer. Les preuves sont des fichiers séparés, sans valeur de ligne.

- Une preuve est liée au checksum du SQL et à l'empreinte du schéma cible. Si l'un des
  deux change, elle est périmée et l'application est refusée.
- L'état appliqué reste dans la base cible ; le manifeste ne prétend jamais le contraire.
- Une migration sans changement associé continue de fonctionner comme aujourd'hui.

Lot 3.2, répétition et verdict (L). Sur une connexion hors production choisie par
l'utilisateur, ou une copie de fichier pour SQLite et DuckDB :

1. analyser l'impact et mesurer l'état initial avec Replay ;
2. appliquer `up`, puis relancer Replay et les contrats ;
3. appliquer `down`, vérifier que l'empreinte revient à sa valeur initiale, puis
   réappliquer `up`.

Le verdict est « prêt », « à relire » ou « bloqué », avec une raison par point. Une
vérification non exécutée apparaît comme telle et ne compte jamais comme réussie. Un
`down` à perte de données est signalé même si la structure revient à l'identique.

Lot 3.3, vue de relecture (L). Un onglet unique : intention, diff de schéma, SQL, verdict,
état par environnement et action suivante. Il réutilise `BlastRadiusPanel`,
`SchemaDeltaView` et `ReplayReportView`. Découper `MigrationsPanel.tsx` (926 lignes) dans
le même mouvement, et prévoir clavier et lecteur d'écran dès le départ.

Lot 3.4, toutes les sources mènent à un changement (M).

- Éditeur DDL, diff de schéma et Sandbox proposent « Ajouter à un changement ».
- Le Sandbox capture les valeurs d'origine et refuse d'écraser une ligne modifiée entre
  temps (audit C4).
- L'agent Q et `qore-mcp` gagnent un outil `propose_change`. Il écrit un brouillon dans le
  workspace, n'exécute rien et reste désactivé par défaut. `get_change_report` permet à
  l'agent de lire le verdict et de corriger sa proposition.

Lot 3.5, CI et pull requests (M). `qore change check` produit JSON, JUnit et un résumé
Markdown. Une action GitHub l'exécute et tient à jour un seul commentaire. Accepté si un
dépôt d'exemple public bloque une migration qui casse une requête enregistrée.

Lot 3.6, règles d'équipe (M). Un fichier versionné déclare, par environnement, les
vérifications obligatoires et l'interdiction du DDL hors changement. QoreDB et la CLI
l'appliquent. L'approbation reste celle de la pull request, protégée par l'hébergeur Git :
un fichier local ne prouve pas l'identité d'un relecteur, et la documentation doit le dire.

## Répartition proposée des offres

| Offre | Contenu |
| --- | --- |
| Core | Créer, relire et appliquer un changement ; Blast Radius ; `qore migrate` ; brouillons d'agents |
| Pro | Génération par diff ; répétition avec Replay et contrats ; preuves ; `qore change check` |
| Team | Règles par environnement ; baselines partagées |

Un développeur seul garde ainsi un parcours complet et gratuit. Pro automatise la
vérification, Team la rend obligatoire pour tous.

## Hors périmètre

| Sujet | Raison |
| --- | --- |
| Synchronisation auto-hébergée, collaboration temps réel | Git couvre le partage pour cette version ; à réévaluer selon l'usage |
| Oracle, Neo4j, SurrealDB et autres nouveaux moteurs | 34 moteurs sont déjà couverts ; chaque ajout élargit la matrice de tests |
| Turso ([#70](https://github.com/QoreDB/QoreDB/issues/70)) | Attribué à un contributeur ; intégrable à tout moment, sans bloquer la version |
| Schema-as-code avec Prisma ou Drizzle | Le manifeste et le diff Rust en sont des prérequis ; bon candidat pour la suite |
| Changements sur MongoDB, Redis, Elasticsearch | Le runner actuel exécute du SQL |
| Time Travel sur d'autres moteurs, audit WCAG complet | Chantiers indépendants, à garder dans leurs plans |

## Risques

| Risque | Réponse |
| --- | --- |
| Le portage du diff produit un SQL différent | Fixtures communes et exécution sur moteurs réels avant bascule |
| La reprise des historiques de migration échoue | Test depuis des historiques créés par la v0.1.42 ; lecture seule tant que la reprise n'est pas validée |
| La répétition donne une fausse confiance | Afficher la cible, son volume et les vérifications non exécutées |
| MySQL ne sait pas annuler le DDL | Répétition fortement recommandée et reprise manuelle expliquée, jamais « annulable » |
| Le parcours devient lourd pour un développeur seul | Mesurer le trajet minimal : créer et appliquer en développement sans étape obligatoire de plus qu'aujourd'hui |

## Ordre, rythme et coupes

L'ordre critique est 2.1 et 2.2, puis 3.1, 3.2 et 3.3. Les lots 2.4 et 3.4 peuvent
avancer en parallèle de leurs voisins.

Les trois dernières versions sont espacées de 25 à 33 jours. En comptant une version pour
l'étape 2 et deux pour l'étape 3, la v0.2.0 viserait la fin mars ou le début avril 2027.
C'est une hypothèse, à réviser à la fin de l'étape 2, qui porte le plus d'inconnues.

En cas de retard, couper dans cet ordre : 3.6, puis l'action GitHub de 3.5, puis SQL Server
dans 2.2. Ne pas couper les invariants de 3.1 ni le retour arrière vérifié de 3.2 : ils
portent la promesse.

## Prêt à publier

- Le parcours complet passe sur PostgreSQL, MySQL et SQLite, dans l'application et en CI.
- Un agent MCP propose un changement, lit un échec, corrige, et n'a rien exécuté.
- Modifier le SQL ou le schéma après vérification bloque l'application.
- Un workspace v0.1.42 s'ouvre sans perte, historique de migrations compris.
- Les nouveaux textes existent dans les neuf langues ; `FEATURES.csv`, README, guide CLI
  et feuille de route publique décrivent le comportement livré, limites incluses.

QoreDB n'ayant pas de télémétrie, le retour d'usage passe par quelques utilisateurs pilotes
recrutés sur Discord et dans les issues, avant la fin du lot 3.3.

## Décisions à prendre

1. Le thème : confirmer le changement comme fil conducteur de la v0.2.0.
2. Le partage des offres, en particulier les règles d'environnement réservées à Team.
3. Le socle CPU : `x86-64-v2` pour tous (recommandé), ou deux binaires par plateforme.
4. Les baselines : les versionner dans Git (recommandé avec l'empreinte de schéma), ou les
   garder locales.
