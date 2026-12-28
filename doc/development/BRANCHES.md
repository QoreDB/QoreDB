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
- The expiry date is an indication. Nothing deletes a branch but the user.

## Comparison

Three states are compared by primary key: the witness, the branch and the source.
The witness and the branch give the changes. The source, masked with the key of the
branch, tells which of them conflict: a row that also changed there, a row deleted
there, or a key taken since.

A table without a primary key only reports whether its content differs. A renamed
table or column reads as a removal and an addition.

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
