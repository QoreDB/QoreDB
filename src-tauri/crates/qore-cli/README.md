<!-- SPDX-License-Identifier: Apache-2.0 -->

# qore (CLI)

Scriptable command-line access to QoreDB. Queries the database connections you
already saved in the desktop app, reusing the same engine (`qore-service`), vault
and safety gates. Useful for CI/CD, headless servers, and quick terminal checks.

## How it works

- Connections + credentials come from the **same OS keyring and config dir as the
  desktop app** (`VaultStorage`, project `default`). No extra setup.
- Queries go through the existing safety engine (prod-dangerous blocking, rate
  limits, etc.). Connections keep their saved `read_only` flag.
- Output is **JSON on stdout**; errors go to stderr with a non-zero exit code.

## Commands

```bash
qore connections                                   # list usable saved connections
qore query <connection_id> "<sql>"                 # run a query, print rows
qore tables <connection_id> <database> [--schema s] # list tables/collections
qore describe <connection_id> <database> <table> [--schema s]
qore contract list                                 # list workspace Data Contracts
qore contract run <connection_id> [--contract name] [--format json|junit] [--record-history]
qore replay list                                   # list workspace Replay Sets
qore replay run <connection_id> <set_id> [--format json|junit] [--fail-on-slower]
qore migrate status <connection_id> [--database d] [--schema s]
qore migrate plan <connection_id> [--database d] [--schema s]
qore migrate apply <connection_id> [--database d] [--schema s] [--to version]
                   [--allow-out-of-order] [--confirm-production]
```

Contract and replay runs honor `expose_to_agents`, `read_only`, and column masking
from the connection vault and exit with status code `2` when a contract
rule fails, a replay regression is detected, or nothing was checked (no
contract found, every replay entry skipped); `1` on CLI or connection errors.
Slower replay entries are reported but only fail the run with `--fail-on-slower`.

`contract run` and `replay run` execute Premium engines and need a QoreDB Pro
license (or higher). On your machine, the license activated in the desktop app is
used. On a CI runner, which has no OS keyring, store the license key as a secret
and expose it as `QOREDB_LICENSE_KEY`:

```yaml
# GitHub Actions
- run: qore contract run staging --format junit > contracts.xml
  env:
    QOREDB_LICENSE_KEY: ${{ secrets.QOREDB_LICENSE_KEY }}
```

Without a valid license these commands exit with status `1`. `list`, `query`,
`tables` and `describe` stay available without a license.

Contract runs write no history unless `--record-history` is passed, so CI
checkouts stay clean.

`QOREDB_CONFIG_DIR` overrides the config directory (defaults to the desktop app's).

## Migrations

`qore migrate` runs the `.sql` files of the workspace's `migrations/` directory,
with the same engine, guards and history table as the desktop app. It needs a
`.qoredb` workspace and no license.

- `status` lists applied, pending, failed and rolled-back versions, plus the
  versions the database records without a matching file.
- `plan` lists the statements `apply` would run, in order, and what would stop it.
- `apply` runs the pending versions in order and stops at the first failure.

`status` and `plan` open a read-only session and work on a connection exposed to
agents. `apply` needs its own switch, **Settings > AI agents > Command-line
migrations**: exposing a connection to agents never lets it write. The switch is
stored with the connection, so a workspace shared through Git shares it too. A
read-only connection is refused, and a production one needs
`--confirm-production`.

A version older than the last one applied is refused unless
`--allow-out-of-order` is passed. A drifted or partially applied migration, and
rollbacks, are left to the desktop app, where the reason is shown before forcing.

Two runs on the same database exclude each other on PostgreSQL and compatible
engines, SQL Server, MySQL, MariaDB, TiDB and SQLite: the second one is refused,
not queued. The lock belongs to the database session, so an interrupted run
leaves nothing to clean up. Other engines have no such lock.

The exit status is `2` when `plan` finds a problem or `apply` stops early, `1`
when the command could not run.

## Build

```bash
cargo build -p qore-cli --release --features duckdb-bundled  # -> target/release/qore
```

All database drivers are enabled by default. A binary that only needs selected
drivers can omit the others:

```bash
cargo build -p qore-cli --release --no-default-features \
  --features driver-postgres,driver-sqlite
```

Available features are `driver-postgres`, `driver-cockroachdb`,
`driver-motherduck`, `driver-neon`, `driver-supabase`,
`driver-timescaledb`, `driver-mysql`, `driver-mariadb`, `driver-sqlite`,
`driver-mongodb`, `driver-redis`, `driver-sqlserver`, `driver-clickhouse`,
`driver-elasticsearch`, `driver-opensearch`, and `driver-duckdb`. Use
`duckdb-bundled` instead of `driver-duckdb` for a self-contained distributed
binary.
