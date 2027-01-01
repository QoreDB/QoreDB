<div align="center">
  <img src="public/logo.png" alt="QoreDB logo" width="120" />

# QoreDB

**One app for all your databases.**

The fast, open-source database client built with Rust. Connect to **34 supported databases** from a single, beautiful interface. Local-first: your data stays yours.

[![License](https://img.shields.io/badge/license-Apache--2.0%20%2F%20BUSL--1.1-blue?style=flat-square)](LICENSE)
[![Release](https://img.shields.io/github/v/release/QoreDB/QoreDB?include_prereleases&style=flat-square&color=8b5cf6&cacheSeconds=86400)](https://github.com/QoreDB/QoreDB/releases)
[![Downloads](https://img.shields.io/github/downloads/QoreDB/QoreDB/total?style=flat-square&color=10b981&cacheSeconds=86400)](https://github.com/QoreDB/QoreDB/releases)
[![Stars](https://img.shields.io/github/stars/QoreDB/QoreDB?style=flat-square&color=facc15&cacheSeconds=86400)](https://github.com/QoreDB/QoreDB/stargazers)
[![Issues](https://img.shields.io/github/issues/QoreDB/QoreDB?style=flat-square&cacheSeconds=86400)](https://github.com/QoreDB/QoreDB/issues)
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey?style=flat-square)](#installation)
[![Discord](https://img.shields.io/discord/1464700642030518357?label=Discord&logo=discord&logoColor=white&color=5865F2&style=flat-square)](https://discord.gg/Yr6P3wuZDt)

[**Website**](https://qoredb.com) · [**Download**](https://qoredb.com/download) · [**Docs**](https://qoredb.com/docs) · [**Roadmap**](https://qoredb.com/roadmap) · [**Discord**](https://discord.gg/Yr6P3wuZDt)

<sub>10,000+ downloads · 34 supported databases · Two releases a month · Used in production by indie devs and startups.</sub>

  <img src="doc/screenshots/query-screen.png" alt="QoreDB SQL editor and result grid" width="100%" />

</div>

---

## Why QoreDB?

DBeaver, pgAdmin, phpMyAdmin do the job — but they feel slow, dated, and full of dialogs from another era. QoreDB is what we wished existed: a tool you actually enjoy opening every morning.

| | |
|---|---|
| ⚡ **Native performance** | Rust + Tauri. No Electron tax — small binary, instant startup, low memory. ~25% faster on real workloads than the previous baseline (Apple Silicon). |
| 🔒 **Local-first & secure** | Credentials in your OS keychain, optional app lock with a password (Argon2id). Dev/Staging/Prod guards, dangerous query detection, read-only mode. |
| 🕵️ **Zero telemetry** | No analytics SDK ships in the binary — nothing to opt out of. Your data, queries and credentials never leave your machine. Crash reports stay on disk until *you* choose to share one, and log exports are scrubbed of credentials. The only outbound call is the GitHub update check: it never fires before you've been through onboarding, and you can switch it off. |
| 🧩 **SQL + NoSQL, unified** | One UI for PostgreSQL, MySQL, MariaDB, TiDB, SingleStore, YugabyteDB, SQL Server, Azure SQL, SQLite, DuckDB, StarRocks, Doris, Synapse, Snowflake, BigQuery, CockroachDB, ClickHouse, MongoDB, Redis, Valkey, Dragonfly, KeyDB, Garnet, Cassandra, ScyllaDB, Elasticsearch and OpenSearch — plus first-class support for Supabase, Neon, PlanetScale, Amazon DocumentDB, Amazon Keyspaces, MotherDuck and TimescaleDB. |
| 📓 **Notebooks built-in** | Executable SQL/Mongo + Markdown documents with parameters, charts and Git-diffable `.qnb` files. |
| 🛡️ **Safety-first** | Universal Query Interceptor, audit logging, sandbox mode with migration generation. Production damage is harder to do by accident. |
| 🤝 **Open core** | Apache 2.0 core, readable and auditable. Premium add-ons under BUSL-1.1 — never at the expense of the open-source experience. |

---

## Supported databases

<div align="center">
  <img src="public/databases/postgresql.png" alt="PostgreSQL" height="40" />&nbsp;&nbsp;
  <img src="public/databases/mysql.png" alt="MySQL" height="40" />&nbsp;&nbsp;
  <img src="public/databases/mariadb.png" alt="MariaDB" height="40" />&nbsp;&nbsp;
  <img src="public/databases/planetscale.png" alt="PlanetScale" height="40" />&nbsp;&nbsp;
  <img src="public/databases/tidb.png" alt="TiDB" height="40" />&nbsp;&nbsp;
  <img src="public/databases/singlestore.png" alt="SingleStore" height="40" />&nbsp;&nbsp;
  <img src="public/databases/sqlserver.png" alt="SQL Server" height="40" />&nbsp;&nbsp;
  <img src="public/databases/azuresql.png" alt="Azure SQL" height="40" />&nbsp;&nbsp;
  <img src="public/databases/synapse.png" alt="Azure Synapse" height="40" />&nbsp;&nbsp;
  <img src="public/databases/sqlite.png" alt="SQLite" height="40" />&nbsp;&nbsp;
  <img src="public/databases/duckdb.png" alt="DuckDB" height="40" />&nbsp;&nbsp;
  <img src="public/databases/motherduck.png" alt="MotherDuck" height="40" />&nbsp;&nbsp;
  <img src="public/databases/cockroachdb.png" alt="CockroachDB" height="40" />&nbsp;&nbsp;
  <img src="public/databases/yugabytedb.png" alt="YugabyteDB" height="40" />&nbsp;&nbsp;
  <img src="public/databases/starrocks.png" alt="StarRocks" height="40" />&nbsp;&nbsp;
  <img src="public/databases/doris.png" alt="Apache Doris" height="40" />&nbsp;&nbsp;
  <img src="public/databases/mongodb.png" alt="MongoDB" height="40" />&nbsp;&nbsp;
  <img src="public/databases/documentdb.png" alt="Amazon DocumentDB" height="40" />&nbsp;&nbsp;
  <img src="public/databases/redis.png" alt="Redis" height="40" />&nbsp;&nbsp;
  <img src="public/databases/valkey.png" alt="Valkey" height="40" />&nbsp;&nbsp;
  <img src="public/databases/dragonfly.png" alt="Dragonfly" height="40" />&nbsp;&nbsp;
  <img src="public/databases/keydb.png" alt="KeyDB" height="40" />&nbsp;&nbsp;
  <img src="public/databases/garnet.png" alt="Garnet" height="40" />&nbsp;&nbsp;
  <img src="public/databases/cassandra.png" alt="Cassandra" height="40" />&nbsp;&nbsp;
  <img src="public/databases/scylladb.png" alt="ScyllaDB" height="40" />&nbsp;&nbsp;
  <img src="public/databases/keyspaces.png" alt="Amazon Keyspaces" height="40" />&nbsp;&nbsp;
  <img src="public/databases/snowflake.png" alt="Snowflake" height="40" />&nbsp;&nbsp;
  <img src="public/databases/bigquery.png" alt="BigQuery" height="40" />&nbsp;&nbsp;
  <img src="public/databases/supabase.png" alt="Supabase" height="40" />&nbsp;&nbsp;
  <img src="public/databases/neon.png" alt="Neon" height="40" />&nbsp;&nbsp;
  <img src="public/databases/timescaledb.png" alt="TimescaleDB" height="40" />&nbsp;&nbsp;
  <img src="public/databases/clickhouse.png" alt="ClickHouse" height="40" />&nbsp;&nbsp;
  <img src="public/databases/elasticsearch.png" alt="Elasticsearch" height="40" />&nbsp;&nbsp;
  <img src="public/databases/opensearch.png" alt="OpenSearch" height="40" />
</div>

<div align="center">
  <sub>Driver auto-detection from DSN — paste a connection string and QoreDB picks the right driver.</sub>
</div>

---

## Screenshots

<table>
  <tr>
    <td width="50%"><img src="doc/screenshots/database-screen.png" alt="Database browser" /><br/><sub><b>Database browser</b> — multi-connection sidebar, table preview, breadcrumbs.</sub></td>
    <td width="50%"><img src="doc/screenshots/query-screen.png" alt="SQL editor" /><br/><sub><b>SQL editor</b> — autocomplete, formatting, multi-statement execution, virtualized result grid.</sub></td>
  </tr>
  <tr>
    <td width="50%"><img src="doc/screenshots/er-diagram-screen.png" alt="ER diagram" /><br/><sub><b>ER diagram</b> — interactive schema graph with isolate/focus workflows.</sub></td>
    <td width="50%"><img src="doc/screenshots/table-screen.png" alt="Data grid" /><br/><sub><b>Data grid</b> — virtualization, column pinning, advanced filters, inline editing.</sub></td>
  </tr>
</table>

---

## Features

<details open>
<summary><b>Query &amp; schema</b></summary>

- **SQL editor** — Syntax highlighting, formatting, snippets, multi-statement execution, ad-hoc query parameters (`$1`, `:param`, `@param`, `{{param}}`)
- **MongoDB editor** — Autocomplete (collections, methods, operators), real-time JSON linter, aggregation pipeline validation with stage classification and examples
- **QoreQuery** — Type-safe multi-dialect query builder (JOINs, subqueries, aggregates, CAST, COALESCE, LIKE/ILIKE) targeting PostgreSQL, MySQL, SQLite, DuckDB and SQL Server
- **Query library** — Save, search and rerun your queries, favorites included; folders, tags, typed variables and JSON import/export in Pro
- **ER diagram** — Interactive schema graph with isolate/focus workflows
- **Visual DDL editor** — Full CREATE and ALTER TABLE from the UI: columns, foreign keys, indexes, check constraints with live driver-specific SQL preview
- **Explain Plan visualization** — Interactive execution plan tree with cost highlighting (PostgreSQL, MySQL, SQL Server)
- **Visual data diff** — Unified comparison of table/query results with CSV, JSON, and SQL patch export (`INSERT`/`UPDATE`/`DELETE`) _[Pro]_
- **Global full-text search** — Search values across all tables and columns
- **Foreign key peek + virtual relations** — Navigation even without native FK constraints
- **Routines, procedures, triggers & events** — List, create and edit stored objects with SQL templates
</details>

<details>
<summary><b>Data operations</b></summary>

- **High-performance data grid** — Virtualization, server-side filtering/sorting, pagination, infinite scroll, column pinning
- **Advanced column filters** — `contains`, `regex`, `greater than`, `between` and more across every driver
- **Inline editing** — Edit rows directly in SQL and NoSQL datasets
- **Bulk edit** — Multi-row column updates from the grid with live SQL preview (≤ 5 rows in Core, more in Pro)
- **Time Travel** — History of the rows you change in QoreDB, by table and by row, with their values before and after and the Rollback SQL to review; PostgreSQL, Supabase, Neon, TimescaleDB, YugabyteDB and SQLite _[Pro]_
- **Blob/binary viewer** — Hex / base64 / image preview (PNG, JPEG, GIF, SVG, BMP, ICO) with copy-as-data-URI
- **CSV import** — Automatic separator/encoding detection, column mapping, preview before import
- **Transaction management** — Toggle autocommit, explicit Commit/Rollback, active transaction indicator
- **Export pipeline** — CSV, JSON, SQL, HTML, self-contained HTML (+ XLSX/Parquet in Pro)
- **Cross-database federation** — Query and join across active connections via DuckDB _[Pro]_
- **Sandbox mode** — Stage grid edits locally, review the generated DML, then apply or export it; SQL editor queries are not sandboxed _[Pro]_
- **Local branches** — Copy a SQLite or DuckDB database to your machine with its sensitive columns replaced, change anything in the copy, then see every row and schema change, conflicts with the original included. One branch at a time in Core; unlimited branches, masking column by column, and a generated migration and data script in Pro
- **Query Replay Lab** — Record a set of queries while you work, replay it after a migration or against another connection, and get a report of what broke, what returns a different row count, what changed in content and what got slower; open the baseline ↔ run diff from any report row. Sets are shared through Git and carry expectations, never result rows _[Pro UI; headless CI execution via `qore replay`]_.
- **Migrations Manager** — Versioned `.sql` schema migrations in `.qoredb/migrations/`, shared through Git, applied with per-statement safety checks, transactional rollback when the driver supports it (MySQL/MariaDB DDL is non-transactional), **Migration Blast Radius** (DDL hazard detection, audit traffic & workspace impact analysis, and live data preflight checks), and an applied-state history table (+ schema-diff generation, drift detection and Prod↔Staging schema diff in Pro)
- **Backup &amp; restore** — Visual wrappers around `pg_dump`, `mysqldump`, `mongodump` and `sqlite3 .dump`, and DuckDB exports, with streaming logs, cancel mid-run and tool-path overrides
- **Query result cache** — Recent table navigation served instantly from a local cache, auto-invalidated when you change data through QoreDB
- **Plugin system** — Declarative plugins contribute SQL snippet packs, connection templates, color themes and result viewers; executable plugins run sandboxed WebAssembly (fuel and memory budgets, strict opt-in capability consent, plugin-folder FS scope and HTTP host allow-list, optional sha256 integrity) for query hooks, commands, cell context-menu actions and structured cell previews
</details>

<details>
<summary><b>Data quality &amp; integration</b></summary>

- **Data Contracts** — Declarative YAML assertions (12 rule types: NOT NULL %, regex, range, unique, FK integrity, custom SQL) executed as generated SQL, with a health dashboard, notebook cell and an alert when a change made in the grid breaks a rule _[Pro UI; headless CI execution via `qore contract`]_.
- **Instant Data API** — Expose parameterized SQL queries as read-only REST endpoints on `127.0.0.1` (up to 64 endpoints, configurable `page_size` clamping, 30s query execution timeout), with Bearer auth, rate limiting, OpenAPI 3.1 generation, non-destructive endpoint updates and one-shot token regeneration _[Pro]_
- **Data Generator** — Schema-aware test/seed data (column types, string lengths, single-column uniqueness and foreign keys honored), realistic values, configurable volume, SQL preview then direct execution or `.sql` export _[Pro]_
</details>

<details>
<summary><b>Notebooks</b></summary>

- Executable documents mixing SQL/Mongo and Markdown cells, connected to a live database
- Parameterized variables (`$customer_id`, `{{date_from}}`) with typed inputs
- Run All / Run From Here with stop-on-error
- Inter-cell references (`#label`) and Chart cells (bar, line, pie, scatter)
- AI cells — natural-language prompts that generate an adjacent SQL cell _[Pro]_
- Import from `.sql` / `.md`, export to Markdown or standalone HTML
- `.qnb` file format, Git-diffable
</details>

<details>
<summary><b>MongoDB, Redis &amp; wire-compatible engines</b></summary>

- **MongoDB** — Bulk write/find, aggregation pipeline validation, regex and text search, native index management UI
- **Amazon DocumentDB** — Same driver and same features as MongoDB, with TLS forced on connect; VPC clusters go through the built-in SSH tunnel
- **Redis** — Create, edit and delete keys and values across all Redis types from the UI, with Lua script evaluation
- **Valkey** — Same driver and same features as Redis; connects over `valkey://` / `valkeys://` or the Redis schemes
- **Dragonfly** — Same driver and same features as Redis; connects over the Redis schemes
- **KeyDB and Garnet** — Redis protocol support with their own connection identity and icon
- **PlanetScale** — Same driver and same features as MySQL, with TLS forced on connect
- **TiDB, StarRocks, Apache Doris and SingleStore** — MySQL protocol connections with engine-specific ports, identities and conservative capabilities
- **YugabyteDB** — PostgreSQL protocol support with YugabyteDB's default database and port
- **Azure SQL and Azure Synapse** — SQL Server protocol support with TLS forced on connect; Synapse keeps mutation and visual DDL actions disabled across dedicated and serverless endpoints
- **Cassandra and ScyllaDB** — Wide-column browsing over a CQL client written against the protocol, with native cursor pagination, row editing that requires the full primary key, and guards against ring-wide scans. Amazon Keyspaces runs on the same client with TLS forced on port 9142 and service-specific credentials
- **Snowflake** — Cloud warehouse access over the SQL API with key-pair JWT or access-token authentication, warehouse and role per connection, and real statement cancellation
- **BigQuery** — Service-account access over the REST API across every project the account can see, free previews through table storage reads, and an automatic scan estimate with confirmation before editor queries run
</details>

<details>
<summary><b>Security &amp; reliability</b></summary>

- **Secure vault** — Native OS keychain storage; on a server without one, a file encrypted with XChaCha20-Poly1305
- **App lock** — Optional password asked at startup, after a period of inactivity or on demand
- **SSH tunneling** — Native OpenSSH client with proxy jump support, key file or SSH agent authentication
- **PostgreSQL client certificates** — CA certificate, client certificate and private key for `verify-ca` / `verify-full` and mutual TLS
- **SQL Server Windows authentication** — NTLM (username/password) and SSPI/Kerberos (integrated, no credentials)
- **Environment safety** — Dev/Staging/Prod guards, dangerous query detection with single-use backend confirmation tokens, read-only mode
- **Query rate limiting** — Per-connection guardrail against accidental runaway query loops
- **Universal Query Interceptor** — Central hooks for safety, audit and profiling
- **Audit logging** — Sensitive content redaction in logs, stable SHA-256 query fingerprint per entry, 10,000 rolling entries by default, configurable (+ filters and JSON, JSONL or CSV export in Pro)
- **Connection resilience** — Automatic reconnection, health monitoring, smart keep-alive
</details>

<details>
<summary><b>User experience</b></summary>

- **Workspaces** — Group connections, queries, notebooks and history per project
- **Multi-tab workspace** — Drag-and-drop reorder, pinned tabs, persistent context across connection switches
- **Tab groups** — Tabs grouped by connection, collapsible, per-tab context menu
- **Session restore** — Tabs and their state persist on app restart
- **Global search** — `Cmd/Ctrl + K` across connections, history, commands, library
- **Breadcrumb navigation** — `Connection > Database > Schema > Table` clickable path
- **Dark / light theme**
- **Customizable keyboard shortcuts** — Every binding editable from Settings, click-to-rebind, conflict detection, cross-OS chords, reset per shortcut or globally
- **9 languages** — English, French, Spanish, German, Portuguese (BR), Russian, Japanese, Korean, Chinese (Simplified)
</details>

<details>
<summary><b>Qore AI <i>[Pro]</i></b> — Ask your database.</summary>

- Contextual query generation and error correction
- Schema-aware suggestions
- Inline rewrite (`Cmd+I`) — describe a change in plain language and review it as a diff before it replaces the selection or the query
- Explain a table or summarize a schema straight from the tree
- Natural-language DataGrid filters — describe a filter in plain language, preview the generated `WHERE` clause before applying
- Q, your database agent — ask in natural language; Q explores the schema, runs read-only queries and answers with real data. Writes require explicit approval and are always blocked in production; conversations persist without storing query results
- Bring your own key (OpenAI, Anthropic, …)
</details>

<details>
<summary><b>Performance</b></summary>

- ~25% faster on real workloads (Apple Silicon) thanks to per-column decoders, MessagePack streaming between Rust and the frontend, batch streaming, expanded LRU caches, and the `mimalloc` allocator
- Lazy loading — heavy frontend modules load on demand for faster startup
</details>

---

## How QoreDB compares

| | **QoreDB** | DBeaver | TablePlus | pgAdmin |
|---|---|---|---|---|
| Open source core | ✅ Apache 2.0 | ⚪ Community | ❌ No | ✅ Yes |
| Multi-database (SQL + NoSQL) | ✅ 34 databases | ✅ Yes | ⚪ Limited | ❌ PG only |
| Native performance | ✅ Rust/Tauri | ❌ Java/Swing | ✅ Native | ❌ Web-based |
| Local-first / no cloud | ✅ Yes | ✅ Yes | ✅ Yes | ✅ Yes |
| Encrypted credential vault | ✅ Keychain + app lock | ⚪ Basic | ✅ Keychain | ❌ No |
| Production safety guards | ✅ Yes | ❌ No | ⚪ Partial | ❌ No |
| Sandbox mode + migrations | ✅ Pro | ❌ No | ❌ No | ❌ No |
| Versioned schema migrations | ✅ Yes | ❌ No | ❌ No | ❌ No |
| Full-text search (all tables) | ✅ Yes | ❌ No | ❌ No | ❌ No |
| Interactive ER diagram | ✅ Yes | ✅ Yes | ❌ No | ⚪ Partial |
| Cross-database federation | ✅ Pro | ❌ No | ❌ No | ❌ No |
| AI query assistant | ✅ BYOK | ❌ No | ❌ No | ❌ No |
| Modern, fast UI | ✅ Yes | ❌ Dated | ✅ Yes | ❌ No |
| Maturity / ecosystem | ⚪ New | ✅ 15+ years | ⚪ Established | ✅ 20+ years |
| Price (personal use) | **Free / Pro** | Free / $199 | $89 | Free |

We're young but moving fast — see the [public roadmap](https://qoredb.com/roadmap).

---

## Installation

### Download

Grab the latest release for your platform from the [Releases page](https://github.com/QoreDB/QoreDB/releases) or [qoredb.com/download](https://qoredb.com/download).

| Platform | Format |
|---|---|
| **macOS** | `.dmg` (Apple Silicon &amp; Intel) |
| **Windows** | `.msi` / `.exe` |
| **Linux** | `.deb` / `.AppImage` |

### Arch Linux (AUR)

```bash
yay -S qoredb-bin
```

### Build from source

**Prerequisites:** Node.js 22.12+ (22.x as in CI), the pnpm version pinned in `package.json`, Rust stable, and [Tauri system dependencies](https://v2.tauri.app/start/prerequisites/). See [contributor setup](CONTRIBUTING.md).

```bash
git clone https://github.com/QoreDB/QoreDB.git
cd QoreDB
pnpm install
pnpm tauri dev      # development
pnpm tauri build    # production
```

<details>
<summary>Ubuntu / Debian system packages</summary>

```bash
sudo apt-get update
sudo apt-get install -y \
  pkg-config \
  libglib2.0-dev \
  libgtk-3-dev \
  libwebkit2gtk-4.1-dev \
  libayatana-appindicator3-dev \
  librsvg2-dev
```
</details>

---

## Quick start

1. **Launch QoreDB**
2. **Add a connection** — click `+` in the sidebar, or paste a DSN
3. **Connect** — pick the connection in the sidebar
4. **Explore** — browse databases, tables, run queries or open a notebook

### Keyboard shortcuts

| Shortcut | Action |
|---|---|
| `Cmd/Ctrl + K` | Global search |
| `Cmd/Ctrl + N` | New connection |
| `Cmd/Ctrl + T` | New query tab |
| `Cmd/Ctrl + W` | Close current tab |
| `Cmd/Ctrl + Enter` | Execute query |
| `Cmd/Ctrl + S` | Save |
| `Cmd/Ctrl + ,` | Settings |

## AI agents and MCP

QoreDB ships `qore-mcp`, a [Model Context Protocol](https://modelcontextprotocol.io) server that gives Claude Desktop, Claude Code, Cursor and any other MCP client read-only access to your saved connections. The binary is installed next to the app and can be downloaded on its own from the release assets (`qore-tools-<target>.tar.gz` / `.zip`).

Nothing is exposed by default: switch a connection on under **Settings > AI agents** and it appears to agents. Every agent session is forced read-only, goes through the safety policy (row cap, timeout, rate limit) and is written to the audit log. Sessions idle for ten minutes are closed. With a Pro license, column masking rules set on the connection also apply to agent results, and agents cannot alias, filter or sort a masked column.

```json
{
  "mcpServers": {
    "qoredb": {
      "command": "/path/to/qore-mcp"
    }
  }
}
```

For Claude Code: `claude mcp add qoredb -- /path/to/qore-mcp`. Launched from a project folder that holds a `.qoredb` workspace, the server reads that workspace's connections, like the app does; `--workspace <dir>` selects one explicitly. **Settings > AI agents** shows the detected binary path and ready-to-copy snippets.

Tools: `list_connections`, `list_namespaces`, `list_tables`, `describe_table`, `preview_table`, `search_schema`, `run_query`, `explain_query`, `list_saved_queries` and `run_saved_query` (the query library of the `.qoredb` workspace, variables substituted as literals), and `run_federated_query` (Pro license: joins across exposed connections in an ephemeral DuckDB with no file or network access). Resources `qore://{connection_id}` list a connection's tables and `qore://{connection_id}/{database}/{table}` return a table schema; prompts `audit_table`, `explain_slow_query` and `document_schema` package common workflows. The `qore` CLI applies the same exposure and masking rules and adds headless `qore contract list|run` and `qore replay list|run` (`--format json|junit`) subcommands for CI/CD.

---

## Development

See the [documentation index](doc/README.md), [architecture map](doc/development/ARCHITECTURE.md),
and [testing matrix](doc/development/TESTING.md) for contributor workflows.

**Frontend:** React 19 · TypeScript 6 · Vite 8 · Tailwind CSS 4 · Radix UI · CodeMirror 6 · TanStack Table · i18next
**Backend:** Rust 2024 · Tauri 2 · Tokio · SQLx (PostgreSQL, MySQL, SQLite) · Tiberius + bb8 (SQL Server) · MongoDB &amp; Redis native drivers · DuckDB (embedded analytics + federation)

```bash
pnpm tauri dev              # run app in dev mode (hot reload)
pnpm tauri build            # build production app
pnpm check                  # Biome checks (no file writes)
pnpm typecheck              # TypeScript validation
pnpm docs:check             # documentation and repository conventions
pnpm test                   # TypeScript tests, then desktop Rust tests
docker compose up -d postgres # start the selected test database
```

For project structure, architecture notes and contribution workflow, see [CONTRIBUTING.md](CONTRIBUTING.md) and [`doc/`](doc/).

---

## Roadmap &amp; community

- 🗺️ [Public roadmap](https://qoredb.com/roadmap) — what's shipped, what's next
- 📝 [Changelog](https://github.com/QoreDB/QoreDB/releases) — release notes on GitHub
- 💬 [Discord](https://discord.gg/Yr6P3wuZDt) — get help, share feedback
- 🐛 [Issues](https://github.com/QoreDB/QoreDB/issues) — report bugs or request features
- 💼 [LinkedIn](https://www.linkedin.com/company/qoredb/) — follow project updates

---

## Contributing

Contributions are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a PR. In short:

1. Fork the repo and create a feature branch
2. Run the [checks for the affected surface](doc/development/TESTING.md) before pushing
3. Add the SPDX license header to new files (`Apache-2.0` for core, `BUSL-1.1` for premium)
4. Open a PR — we'll review, suggest changes, and ship it

Security issues should be reported privately — see [SECURITY.md](SECURITY.md).

---

## License

QoreDB is **open core**:

- Core files — [Apache 2.0](LICENSE)
- Premium files (ER diagram, data diff, profiling, time travel, …) — [Business Source License 1.1](LICENSE-BSL)

The boundary is documented in [`CLAUDE.md`](CLAUDE.md) and via SPDX headers in every source file.

---

## Acknowledgments

Built on the shoulders of giants:
[Tauri](https://tauri.app/) ·
[CodeMirror](https://codemirror.net/) ·
[Radix UI](https://www.radix-ui.com/) ·
[Tailwind CSS](https://tailwindcss.com/) ·
[SQLx](https://github.com/launchbadge/sqlx) ·
[DuckDB](https://duckdb.org/) ·
[TanStack Table](https://tanstack.com/table) ·
[i18next](https://www.i18next.com/)

---

<div align="center">
  <sub>Made with ❤️ in France by <a href="https://github.com/raphplt">@raphplt</a> — <a href="mailto:qoredb@gmail.com">qoredb@gmail.com</a> · <a href="https://www.linkedin.com/in/raphaël-plassart">LinkedIn</a></sub>
  <br/>
  <sub>If QoreDB makes your day a little better, a ⭐ on GitHub goes a long way.</sub>
</div>
