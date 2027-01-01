# Local branches

A branch is a local, masked copy of a SQLite or DuckDB database. A user changes it
freely, sees what changed, then takes back only what they want. Nothing is ever
written to the original database, and nothing is run on it on the user's behalf.

## Where the code lives

| Concern | Location |
| --- | --- |
| Engine contract: copy, count, list, compare | `qore-core/src/branch.rs` |
| Substitute values | `qore-core/src/substitution.rs` |
| Sensitive column names | `qore-core/src/sensitive.rs` |
| Engines | `qore-drivers/src/branch/{sqlite,duckdb}.rs` |
| Registry, lifecycle, masking plan, changes, return | `qore-service/src/branches/` |
| Desktop commands | `src-tauri/src/commands/branches.rs` |
| Interface | `src/components/Branches/`, `src/lib/branches.ts`, `src/lib/tauri/branches.ts` |

`qore-*` paths are under `src-tauri/crates/`.

## On disk

Each branch has a directory under `branches/` in the application data directory:

| Entry | Role |
| --- | --- |
| `branch.json` | Record: origin, name, dates, masked columns. No row, no key |
| `witness/` | The copy as it was created. Never opened for writing, nor offered as a connection |
| `work/` | The copy that the user changes. A reset replaces it with the witness |

The key of the substitutions is random, one per branch, and stays in the system
keychain. The record is written last: a creation that stops halfway leaves no
branch, and what it had copied is removed at the next access.

Branches open as connections whose identifier starts with `branch_`. The backend
derives them from the registry; neither the interface nor a saved connection can
claim to be one. They count in Settings, Local data, where they can also be purged.

## Rules to preserve

- The source is opened read-only and copied in a single read transaction. The copy
  is rebuilt table by table, because a copied file would keep the original values
  in its free pages, statistics and indexes.
- A value is masked before it is written, never after. A failure to mask stops the
  creation.
- Columns linked by a foreign key are masked together, with the same function, so
  that joins still hold.
- A mask set on the connection cannot be lifted from a branch.
- Copying a detected column as it is requires an explicit confirmation.
- A masked value, or a row that holds one in a column the user wrote, never enters a
  return script. A conflict or a table without a stable key does not either. Each
  exclusion is reported with its reason.
- Sensitive columns are detected by name. A key named after what it refers to, like
  `address_id`, is not sensitive; `ssn` is, even as a key.
- A deletion removes the data before the key. A keychain that refuses leaves an empty
  directory, never a hidden copy.
- SQL for DuckDB uses the functions of its core only. The application is built without
  the JSON and ICU extensions, which DuckDB would try to download.
- The expiry date is an indication. Nothing deletes a branch but the user.

## Comparison

Three states are compared by primary key: the witness, the branch and the source.
The witness and the branch give the changes. The source, masked with the key of the
branch, tells which of them conflict: a row that also changed there, a row deleted
there, or a key taken since.

A table without a primary key only reports whether its content differs. A renamed
table or column reads as a removal and an addition.

## Return scripts

`return_script.rs` writes one statement for each change, and `return_rows.rs` looks at
them together. Before anything is written:

- A masked text carries a mark, but a number or a date does not. A column that
  receives, for half of its values or more, contents that a masked column held is taken
  for a copy of it. A table where a masked column has disappeared while another of the
  same type appeared stays out entirely.
- A row whose key changed reads as a deletion and an insertion. If it has masked
  columns, both stay out: the insertion could not give back the masked values.
- A deletion stays out while a row of the original that the script does not remove or
  move first still references it. It could otherwise cascade to rows that the branch
  never saw.
- A row that references an excluded one is excluded too, as is one that references a
  row that the original no longer has, or never had.
- A row that takes a unique value now used in the original stays out.
- A migration that would drop a masked column, renamed or replaced in the branch, is not
  offered: the real values would go with it.

The statements are then sorted by foreign keys and unique values, row by row. The
SQLite script is a transaction. The DuckDB one is not, because DuckDB refuses to use
again, within a transaction, a key that it has just freed. If it stops, writing the
scripts again skips what was already applied.

Triggers of the original run in addition to the changes that those of the branch
already made. The interface lists the tables concerned.

## Known limits

- A renamed column reads as a removal and an addition: the migration drops the first
  with its data, and says so.
- A short number or an emptied column copied by hand cannot be told from a real value.
  The interface asks the user to check the script.
- While it copies a large database, SQLite may write original values to its own
  temporary files, deleted when the copy ends. DuckDB does it in its temporary
  directory, `<file>.tmp` beside the source unless the session set another.
- Reading a SQLite database in WAL mode may leave its empty `-wal` and `-shm` files
  beside it, as with any reader.

## Editions

| | Core | Pro |
| --- | --- | --- |
| Branches at once, across all projects | 1 | unlimited |
| Automatic masking, and copying a column as it is | yes | yes |
| Rows, conflicts and schema changes of a branch | yes | yes |
| Masking chosen column by column | no | yes |
| Migration and data script | no | yes |

The backend enforces these limits. A branch created under a Pro licence stays usable
when the licence ends; only creating another one is refused.

## Tests

- `qore-service/src/branches/tests.rs` runs the lifecycle, conflicts and return
  scripts on both engines.
- `src/lib/branches.test.ts` checks that every error code has a message in every
  language.
- `scripts/test-desktop-app.mjs` creates, compares, resets and deletes a branch in
  the real application.
