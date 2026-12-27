# Prototype PostgreSQL local pour la v0.2.0

Date : 26 décembre 2026. Machine : Ubuntu 24.04 x86-64, 4 cœurs, conteneur sans droits
particuliers pour l'utilisateur PostgreSQL. Code jetable, hors du dépôt. Ce document
répond aux trois questions posées par le [plan v0.2.0](../todo/V0_2_0_PLAN.md) ; il ne
valide aucune fonctionnalité livrée.

## Résultat

| Question | Réponse | Limite |
| --- | --- | --- |
| PostgreSQL démarre sans installation préalable | Oui sous Linux | macOS et Windows : archives inspectées, jamais exécutées |
| L'extraction est cohérente et raisonnable | Oui, avec une règle pour les FK nullables | Schéma synthétique, source locale |
| Le masquage laisse une base utilisable | Oui | Deux types de colonnes texte seulement |

La branche PostgreSQL reste donc envisageable avec un serveur fourni par QoreDB, à trois
conditions détaillées plus bas : choisir les archives zonky, couper les FK nullables, et
annoncer que PostGIS et pgvector ne sont pas fournis.

## Binaires

Deux distributions sont prises en charge par la crate `postgresql_embedded`.

| | theseus 18.1.0 | zonky 17.7.0 et 18.1.0 |
| --- | --- | --- |
| Archive Linux x86-64 | 12 Mo, 38 Mo décompressée | 15 Mo, 60 Mo décompressée |
| Archive macOS | 11 Mo par architecture | 30 Mo, binaire universel |
| Archive Windows | 53 Mo | 23 Mo |
| Bibliothèques requises sur la machine | OpenSSL 3, libxml2.so.2, GSSAPI, LZ4, zstd, glibc 2.34 | glibc 2.25 ; le reste est fourni |
| Collations ICU | Absentes (`--without-icu`) | Présentes |
| `psql`, `pg_dump` | Présents | Absents |
| Extensions | contrib uniquement | contrib uniquement |

L'archive theseus GNU dépend de la distribution : elle ne démarrera pas là où libxml2 a
changé de version binaire. Sa variante musl n'est pas statique et n'a pas pu démarrer ici.
Un schéma qui utilise une collation ICU échouerait aussi. Les archives zonky n'ont pas ces
défauts et conviennent mieux à un poste d'utilisateur. Celle de Linux embarque OpenSSL 1.1,
qui n'est plus maintenu : TLS doit rester désactivé sur un serveur limité à `127.0.0.1`.

PostGIS et pgvector sont absents des deux. Une source qui les utilise doit déclencher le
refus expliqué prévu par le plan, ou un serveur fourni par l'utilisateur.

## Cycle de vie

Mesuré avec l'archive zonky 17.7.0, sans droits administrateur, sur `127.0.0.1` et sans
socket Unix.

| Étape | Durée |
| --- | --- |
| `initdb` | 0,56 s |
| Démarrage | 0,11 s |
| Arrêt propre | 0,11 s |
| Redémarrage après `SIGKILL` | 0,12 s |

Aucun processus ne reste après l'arrêt, et tous les processus enfants disparaissent après
un `SIGKILL` du processus principal. Un cluster vide occupe 39 Mo. `initdb` refuse de
s'exécuter en tant que root : le message doit être traduit pour les utilisateurs de
conteneurs.

## Extraction

Source PostgreSQL 16 de 4,7 millions de lignes : organisations et utilisateurs en cycle,
hiérarchie d'utilisateurs, FK composite et FK vers une clé unique non primaire. Graine de
17 000 commandes, leurs lignes et leurs expéditions, puis fermeture sur les parents, dans
une seule transaction `REPEATABLE READ READ ONLY`.

| | Toutes les FK suivies | FK nullables coupées |
| --- | --- | --- |
| Lignes copiées | 309 008 | 126 500 |
| Utilisateurs copiés, sur 200 000 | 199 508 | 17 000 |
| Requêtes sur la source | 222 | 37 |
| Extraction | 2,96 s | 1,11 s |
| Chargement et création des FK | 2,34 s | 0,61 s |
| FK valides | 8 sur 8 | 8 sur 8 |

La hiérarchie `manager_id` suffit à aspirer presque toute la table. Une limite de lignes
fixée par l'utilisateur ne peut donc pas être tenue par la seule fermeture. La règle à
retenir : suivre toujours les FK obligatoires, suivre les FK nullables dans la limite du
budget, puis remplacer les références restantes par `NULL` et en afficher le nombre
(20 136 ici). Si les FK obligatoires dépassent seules le budget, il faut refuser avec le
détail des tables en cause.

## Masquage

Substitution par HMAC avec une clé propre à la branche, avant l'écriture locale, sur
`users.email`, `users.full_name` et `orders.buyer_email`. Les contraintes d'unicité et la FK
entre les deux adresses passent ; la jointure retrouve les 17 000 commandes ; aucune valeur
d'origine n'est présente dans la branche.

Cela n'est vrai que parce que les deux colonnes d'adresse partagent leur masque. Le produit
doit imposer le même masque aux deux extrémités d'une FK, au lieu de l'attendre de
l'utilisateur.

## Reste à vérifier avant la v0.2.0

- Exécution réelle sous macOS (signature, quarantaine) et Windows (antivirus, compte
  administrateur).
- Débit et charge à travers un réseau, avec une source de production.
- Types autres que texte pour le masquage, triggers, séquences, colonnes générées.
- Origine, empreintes et licences des archives dans un manifeste signé par QoreDB.
