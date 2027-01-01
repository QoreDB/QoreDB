# Plan v0.2.0 — Des branches locales pour vos bases

Statut : plan révisé le 2026-12-28. Correctifs et socle publiés ensemble en v0.1.44 le
2026-12-28 ; la v0.1.45 est en cours. Établi à l'origine sur `main` (`352dd34`, v0.1.42).
La première version de ce plan prenait le changement vérifié comme thème ; il devient ici
l'étape de retour vers la base d'origine.

## Idée directrice

Créer une branche de sa base sur sa machine, tout essayer dessus, puis ne renvoyer que ce
que l'on valide.

Une branche locale est une copie de travail d'une base existante : son schéma, et un
extrait cohérent et masqué de ses données. Un développeur ou un agent IA y écrit
librement. QoreDB montre ensuite ce qui a changé et prépare la migration, sans jamais
écrire de lui-même dans la base d'origine.

### Ce que verra l'utilisateur

1. Clic droit sur une base, « Créer une branche ». Il choisit un point de départ, par
   exemple les 500 dernières commandes ; QoreDB ajoute les clients et produits liés.
2. Avant la copie, un résumé affiche les tables, le volume estimé et les colonnes masquées.
3. La branche s'ouvre comme une connexion normale, marquée comme telle.
4. Il demande à son agent : « sépare le nom complet en prénom et nom, et migre les
   données ». L'agent modifie la branche, se trompe, repart de zéro, recommence.
5. L'écran « Changements » montre le schéma et les lignes modifiés. Il en tire une
   migration, rejouée sur une copie neuve avant toute application ailleurs.

### Ce qui existe déjà

Relevé par recherche web le 2026-12-26, non exhaustif ; à refaire avant de communiquer.

| Outil | Ce qu'il couvre | Ce qui manque par rapport à ce plan |
| --- | --- | --- |
| [Neon](https://neon.com/faqs/let-ai-agent-change-database-schema-safely) | Branches complètes, migration testée par un agent | Réservé aux bases hébergées chez Neon |
| [Dolt et Doltgres](https://agentscamp.com/guides/comparisons/best-branching-databases-for-ai-agents-2026) | Branches et fusion à trois voies | Demande de changer de moteur |
| [BranchKit](https://github.com/jvandenaardweg/branchkit) | Branches d'un PostgreSQL déjà local | Pas de fusion trouvée ; application de bureau en bêta |
| [Greenmask](https://rubyinsights.blog/en/blog/shrinking-a-130-gb-postgres-to-a-local-copy-with-greenmask-what-worked-and-what-broke) | Extrait cohérent et masqué, en CLI | Pas de retour vers la base d'origine |
| [Atlas](https://atlasgo.io/use-cases/ai-safe-migrations), [Bytebase](https://docs.bytebase.com/change-database/change-workflow.md) | Vérification et relecture des migrations | Partent de la migration, pas d'une copie de travail |

Aucun client de bureau couvrant toute la boucle, de la copie au retour, n'a été trouvé.
L'apport de QoreDB est cette boucle complète, sur une base que l'utilisateur possède déjà,
sans hébergeur imposé. Copier ou masquer seul ne suffit pas à se distinguer.

## État de départ vérifié

| Brique | État dans le code | Travail restant |
| --- | --- | --- |
| Masquage | `qore-core/src/masking.rs` remplace les valeurs par du texte à l'affichage | Des substituts qui respectent type, longueur et unicité |
| Sel du hachage | L'identifiant de connexion, qui n'est pas un secret | Une clé aléatoire : une valeur courte serait sinon retrouvable |
| Relations | FK mono-colonne dans `TableSchema`, relations virtuelles | FK composites, CHECK, actions de FK, colonnes générées |
| Diff de données | TypeScript, 1 000 lignes par défaut et 25 000 au maximum | Un diff par clé côté Rust, sans plafond silencieux |
| Diff de schéma et DDL | TypeScript, `src/lib/migrations/` et `src/lib/ddl/` | Portage en Rust pour la CLI et le contrôle de licence (audit C3) |
| Runner de migrations | Commande Tauri, sans verrou en base ni garde d'ordre (audit D4) | Déplacement dans `qore-service` et durcissement |
| Accès des agents | `qore-mcp` ouvre toutes les connexions en lecture seule | Une écriture autorisée sur les branches seulement |
| Téléchargement vérifié | Manifeste signé et SHA-256 pour Qore AI Local | Réutilisation pour les binaires PostgreSQL |

## Invariants

Ils priment sur le calendrier. Un lot qui ne les respecte pas n'est pas publié.

1. Lecture seule à l'origine : créer une branche n'écrit rien dans la source.
2. Pas de copie de production non masquée par défaut : les colonnes détectées comme
   sensibles sont masquées, et lever un masque demande une confirmation nominative.
3. Une valeur masquée ne revient jamais vers la source. Une insertion qui en dépend est
   bloquée avec son motif.
4. QoreDB ne fusionne jamais seul. Le retour produit une migration et un script relus par
   l'utilisateur, appliqués par les chemins existants et leurs confirmations.
5. Une branche se reconnaît à un registre tenu par le backend, jamais à un libellé fourni
   par l'interface ou par un agent.
6. L'écriture sur une branche ne donne pas accès à la machine. Le rôle PostgreSQL utilisé
   n'est pas superutilisateur (`COPY ... TO PROGRAM`, lecture de fichiers) ; `ATTACH`,
   extensions et accès aux fichiers sont fermés aux agents sur SQLite et DuckDB.
7. Une branche est une copie de données : emplacement et taille visibles dans le centre des
   données locales, date d'expiration et suppression complète.

## Fonctionnement retenu

Chaque branche garde deux copies locales : une base témoin, figée à la création, et la
copie de travail. Trois comparaisons suffisent alors :

- témoin et travail : ce que la branche a changé ;
- témoin et source : ce qui a bougé à l'origine depuis la création ;
- l'intersection des deux : les conflits à trancher.

Revenir à zéro consiste à recopier le témoin. Celui-ci n'est jamais exposé aux agents.

Le plan de copie (point de départ, filtres, plafonds, règles de masquage) est une recette
versionnée dans `.qoredb/branches/`. Elle ne contient aucune donnée : un collègue recrée
une branche équivalente avec ses propres accès.

## Prototype préalable

À mener en parallèle de la v0.1.43, dans du code jetable. Il porte sur l'inconnue
principale : faire tourner PostgreSQL chez l'utilisateur.

| Question | Critère de réussite |
| --- | --- |
| PostgreSQL démarre-t-il sans installation préalable ? | Installation, arrêt et redémarrage sur macOS, Windows et Linux, sans droits administrateur ni processus oublié |
| L'extraction reste-t-elle cohérente et raisonnable ? | Extrait de 100 000 lignes sur un schéma avec cycles, toutes FK valides, durée et charge source mesurées |
| Le masquage garde-t-il une base utilisable ? | Contraintes, unicité et jointures passent après substitution |

Un [premier essai sous Linux](../tests/V0_2_0_POSTGRES_PROTOTYPE_2026-12-26.md) répond
favorablement aux trois questions. Il reste à exécuter le serveur sur macOS et Windows.
Ce qu'il fixe pour la suite :

- Archives zonky plutôt que theseus : elles embarquent leurs bibliothèques et les
  collations ICU. QoreDB épingle version et empreinte dans son propre manifeste, comme pour
  l'IA locale. La licence PostgreSQL est à ajouter à `deny.toml` si la crate
  [postgresql_embedded](https://github.com/theseus-rs/postgresql-embedded) est retenue.
- PostGIS et pgvector ne sont pas fournis : refus expliqué, ou serveur de l'utilisateur.
- Les FK nullables sont coupées au-delà du budget de lignes, avec le nombre de références
  retirées ; sinon une simple hiérarchie copie toute la table.
- Les deux extrémités d'une FK partagent toujours le même masque.

`pglite-oxide` est écarté comme choix par défaut : une seule connexion à la fois.

Si le prototype échoue, la branche PostgreSQL s'appuie sur un serveur local ou Docker
fourni par l'utilisateur. La v0.1.45 ne dépend pas de ce résultat.

## Livraisons

Quatre versions, chacune utile seule. Tailles relatives : S, M, L.

### v0.1.43 — Correctifs

Publiés avec la v0.1.44, sans version séparée.

| Sujet | Taille | Critère d'acceptation |
| --- | --- | --- |
| [#89](https://github.com/QoreDB/QoreDB/issues/89) : crash SIGILL au lancement | S | Les binaires Linux et Windows x86-64, `qore` et `qore-mcp` compris, démarrent en CI sous un CPU émulé x86-64-v2 |
| [#84](https://github.com/QoreDB/QoreDB/issues/84) : colonnes `_status` et `_key` écrasées dans l'export JSON | S | Un test couvre des colonnes portant ces noms ; métadonnées et valeurs restent distinctes |
| [#85](https://github.com/QoreDB/QoreDB/issues/85) : défilement horizontal perdu au tri | S | Tri, filtre et rafraîchissement gardent la position horizontale |
| [#86](https://github.com/QoreDB/QoreDB/issues/86) : masquer une base ou en choisir une par défaut | M | Choix conservé par connexion ; la recherche cible d'abord les tables de la base favorite |

Le SIGILL vient de `target-cpu=x86-64-v3` dans `src-tauri/.cargo/config.toml`, qui exige
AVX2. Passer à `x86-64-v2` et mesurer le coût avant publication. Pour #84, la nouvelle
forme du JSON doit figurer dans les notes de version.

### v0.1.44 — Socle

Publié le 2026-12-28, vérifié en CI sur Linux, macOS et Windows. PostgreSQL y gagne aussi un correctif de corruption : une cellule
`numeric` modifiée pouvait recevoir une valeur fausse. Deux écarts avec le plan ci-dessous :
les tests TypeScript n'ont pas servi de fixtures communes, chaque moteur rejouant
directement le DDL produit ; et le correctif de `vendor/sqlx-mysql` a disparu, sqlx 0.9 le
contient.

- Schéma fidèle (L) : lire FK composites, actions de FK, CHECK et colonnes générées sur
  PostgreSQL, SQLite et DuckDB. Ce qui n'est pas lu est déclaré, jamais ignoré en silence.
- Diff de schéma et DDL en Rust (L) : les tests TypeScript deviennent des fixtures
  communes, vertes des deux côtés avant suppression de l'ancien code. Le DDL reste
  Apache-2.0, le diff BUSL-1.1 avec contrôle de licence côté backend.
- Runner partagé (M) : déplacement dans `qore-service`, verrou en base, garde d'ordre,
  schéma cible explicite et `qore migrate status|plan|apply`. Les historiques créés par la
  v0.1.42 sont repris sans perte. L'écriture depuis la CLI a sa propre autorisation,
  distincte de `expose_to_agents`.
- sqlx 0.9 (M) : corrige [#88](https://github.com/QoreDB/QoreDB/issues/88). `end of year`
  date de SQLite 3.54.0 ; sqlx 0.8 embarque la 3.46.0, sqlx 0.9.1 accepte la 3.54.1. Le
  correctif local de `vendor/sqlx-mysql` est à reporter.

### v0.1.45 — Branches SQLite et DuckDB, en préversion

Toute la boucle sur des bases fichier, où la copie est simple. On valide l'expérience avant
d'ajouter la difficulté PostgreSQL.

- Registre, cycle de vie, espace disque et expiration (M).
- Masquage de substitution (L) : valeurs du bon type, stables au sein d'une branche, clé
  aléatoire conservée dans le trousseau. Une colonne masquée référencée par une FK reste
  joignable.
- Diff de données en Rust (L) : par clé, en flux, conflits compris. Une table sans clé
  stable est signalée et exclue du retour des données.
- Écran « Changements » (L) : schéma, lignes, conflits et actions dans une seule vue, au
  clavier dès le départ. Réutiliser `SchemaDeltaView` et `DiffResultsGrid`.

Accepté si : deux branches d'une même base évoluent séparément ; une ligne modifiée des
deux côtés apparaît en conflit ; une valeur masquée ne figure dans aucun script de retour ;
un arrêt brutal pendant la création ne laisse ni branche inutilisable ni fichier orphelin.

État au 2026-12-28 : la boucle est écrite, essayée dans l'application sous Linux et couverte
par les tests sur macOS et Windows. Guide : [branches locales](../development/BRANCHES.md).

Choix de réalisation :

- La copie reconstruit la base table par table, en lecture seule sur la source, et masque
  chaque valeur avant qu'elle ne soit écrite. Une copie du fichier suivie d'une mise à jour
  laisserait les valeurs d'origine dans les pages libérées, les statistiques et les index.
  Pour DuckDB, `COPY FROM DATABASE` ne convient pas : il échoue dès qu'une FK ne suit pas
  l'ordre des tables.
- Une substitution est une fonction de la clé de la branche et de la valeur. Les nombres et
  les dates passent par une permutation : deux valeurs distinctes le restent. Les textes
  portent une marque reconnaissable, ce qui permet de les bloquer au retour même recopiés
  dans une autre colonne.
- Un entier ou un UUID qui sert de clé ou de FK n'est pas masqué sur son seul nom :
  `address_id` désigne une ligne, pas une personne.
- Lever le masque d'une colonne détectée reste gratuit, avec confirmation nominative. Sans
  cela, un faux positif rendrait la branche impossible à créer hors Pro.
- Une branche expirée est signalée, jamais supprimée seule : elle peut contenir du travail.
- Les recettes partagées et l'accès des agents restent en v0.2.0.

### v0.2.0 — PostgreSQL et agents

- Extraction cohérente (L) : lecture dans une même transaction, parents toujours inclus,
  enfants selon des plafonds choisis, relations virtuelles respectées, cycles gérés.
  Estimation avant copie, annulation à tout moment.
- Serveur local (L) : issu du prototype, même version majeure que la source, écoute sur
  `127.0.0.1`. Une extension absente bloque la création avec une explication, ou exclut les
  tables concernées si l'utilisateur l'accepte.
- Retour vérifié (M) : la migration est rejouée sur une copie neuve du témoin, puis Blast
  Radius, contrats et Replay donnent un verdict. Une vérification non exécutée n'est pas
  une réussite. Si la source a changé de schéma depuis, le verdict est périmé.
- Agents (M) : `qore-mcp` et l'agent Q peuvent lister les branches exposées, y écrire, lire
  leur diff et les remettre à zéro. L'utilisateur garde la création et le retour. Désactivé
  par défaut, branche par branche.
- Recettes partagées (S) : création depuis `.qoredb/branches/`, dans l'application et par
  `qore branch create`.
- Refonte visuelle et conception de l'interface (L) : voir ci-dessous.

Accepté si, sur une base PostgreSQL d'exemple publique, un agent MCP réussit la séparation
nom et prénom après au moins un échec, sans qu'aucune écriture n'atteigne la source, et si
la migration obtenue passe ensuite sur une base de préproduction.

### Refonte de l'interface en v0.2.0

Demandée le 2026-12-28, à cadrer avant de coder. Deux chantiers distincts, livrables
séparément pour ne pas retarder les branches PostgreSQL.

| Chantier | Contenu | Accepté si |
| --- | --- | --- |
| Conception de l'application | Découper les composants devenus trop gros (`AppLayout.tsx`, `DBTree.tsx`), unifier l'état des onglets et des connexions, réduire ce qui passe de parent en parent | Comportement identique, tests d'interface verts, aucun écran perdu |
| Refonte visuelle | Hiérarchie de la barre latérale, densité, états vides, dialogues, thème clair et sombre revus ensemble | Maquettes validées avant développement, contrastes et navigation au clavier vérifiés sur chaque écran |

Ordre proposé : captures de référence de tous les écrans, maquettes sur trois écrans
représentatifs, validation, puis application écran par écran derrière les mêmes composants
`src/components/ui/`. Les branches de la v0.1.45 servent de premier écran témoin.

## Limites assumées en v0.2.0

- Une branche partielle ne prédit ni les temps de réponse ni les verrous en production.
- Le retour des lignes est optionnel et secondaire ; le schéma est le cas principal. Une
  clé auto-incrémentée déjà prise à l'origine est un conflit, pas une renumérotation.
- Rôles, politiques RLS, réplication et tâches planifiées ne sont pas copiés. Triggers et
  fonctions sont listés comme repris ou non.
- Les fichiers d'une branche ne sont pas chiffrés par QoreDB ; la documentation renvoie au
  chiffrement du disque.

## Répartition des offres

Décidée le 2026-12-28.

| Offre | Contenu |
| --- | --- |
| Core | Une branche à la fois, SQLite, DuckDB et PostgreSQL, masquage par défaut compris ; accès agent ; diff visible ; `qore migrate` |
| Pro | Branches illimitées, règles de masquage personnalisées, génération de la migration, retour des données et verdict |
| Team | Recettes imposées à l'équipe : masques obligatoires, durée de vie, sources interdites |

La protection des données de production ne doit pas être payante. Pro vend le retour
automatisé, Team la garantie que tout le monde applique les mêmes règles.

## Candidats à étudier

Ces fonctions étaient annoncées dans les textes de l'application sans exister. Les textes
ont été corrigés en v0.1.45 ; aucune n'est engagée.

| Idée | Première question |
| --- | --- |
| Export du diagramme ER en PNG ou SVG | Le rendu actuel est-il exportable sans le redessiner ? |
| Suggestion de relations virtuelles à partir des noms et des valeurs | Combien de propositions fausses sur des schémas réels ? |
| Historique sur MySQL, MariaDB et SQL Server | Peut-on lire la ligne avant et après sans gêner l'écriture ? |
| Diff d'une ligne entre deux dates de l'historique | L'historique capturé suffit-il, ou faut-il des images complètes ? |
| Contrats vérifiés à l'ouverture d'une connexion | Quel coût sur une base distante ? |
| Compression choisie à l'export Parquet, plusieurs feuilles en Excel | Qui en a besoin ? |

## Hors périmètre

| Sujet | Raison |
| --- | --- |
| Branches MySQL, SQL Server, MongoDB | Première suite logique : MySQL, une fois le modèle éprouvé |
| Action GitHub et commentaires de pull request | Le socle CLI suffit pour cette version |
| Branches partagées ou hébergées | Partager la recette évite de faire circuler les données |
| Nouveaux moteurs | 34 sont couverts ; [Turso](https://github.com/QoreDB/QoreDB/issues/70), déjà attribué, reste intégrable à tout moment |
| Synchronisation et collaboration temps réel | Annoncées sur la feuille de route publique, à y repositionner |

## Risques

| Risque | Réponse |
| --- | --- |
| Des données sensibles échappent à la détection | Montrer aussi les colonnes non masquées avant la copie ; schéma seul ou données générées en alternative |
| L'extraction charge la production | Plafonds par défaut, estimation, connexion à un réplica conseillée |
| PostgreSQL local est fragile sur certains postes | Prototype sur les trois systèmes, serveur fourni par l'utilisateur en repli |
| Le portage du diff change le SQL produit | Fixtures communes et exécution sur moteurs réels |
| Le concept paraît complexe | Un seul mot nouveau, « branche », et une création par défaut en deux écrans |

## Rythme et coupes

Les trois dernières versions sont espacées de 25 à 33 jours. En comptant un cycle pour la
v0.1.44, un pour la v0.1.45 et deux pour la v0.2.0, celle-ci viserait fin avril ou début
mai 2027. C'est une hypothèse, à réviser après le prototype.

En cas de retard, couper dans cet ordre : `qore branch create`, le retour des lignes sur
PostgreSQL, DuckDB en v0.1.45. Ne couper ni les invariants, ni l'écriture des agents, qui
porte la démonstration.

Sans télémétrie, le retour d'usage vient de quelques pilotes recrutés sur Discord et dans
les issues dès la v0.1.45. Question à leur poser : ont-ils recréé une branche d'eux-mêmes
la semaine suivante ? Si la réponse est non, revoir le périmètre avant la v0.2.0.

## Décisions

| Sujet | Décision |
| --- | --- |
| Offres | Prise le 2026-12-28 : une branche gratuite avec masquage par défaut et vue des changements ; branches illimitées, règles de masquage et retour en Pro |
| Socle CPU | Prise : `x86-64-v2` pour tous, publié en v0.1.44 |
| PostgreSQL local | À prendre : binaires téléchargés par QoreDB si le prototype réussit sur macOS et Windows (recommandé), ou serveur de l'utilisateur seulement |
| Nom public | À prendre : « branches locales » (recommandé), ou un terme sans référence à Git |
| Refonte visuelle | À prendre : direction graphique, sur maquettes |
