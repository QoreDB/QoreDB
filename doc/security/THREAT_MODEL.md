# Threat Model

## Overview

QoreDB is a desktop application (Tauri/Rust) that connects to user databases. The threat model focuses on **protecting credentials**, **preventing accidental misuse**, and **making local persistence behavior explicit**.

## Assets

1.  **Database Credentials**: Usernames, passwords, SSH keys.
2.  **Database Data**: Tables, rows, schema.
3.  **Connection Metadata**: Hostnames, ports, user settings.
4.  **Local App State**: Query history, crash recovery drafts, audit logs, profiling data, share settings.

## Threats & Mitigations

### 1. Local Credential Theft

- **Threat**: Malware on the user's machine stealing saved passwords.
- **Mitigation**:
  - Credentials are stored in the OS Keychain (via `keyring` crate) or, on a server without one, inside `vault.enc` (`XChaCha20-Poly1305`, key derived from `QORE_VAULT_KEY` with Argon2id), never in plain text files.
  - Access to OS Keychain entries is governed by the operating system's unlocked login keychain policy; QoreDB does not enforce a separate biometric/TouchID prompt on every read.
  - **App lock** (optional, Settings > Security): a password is asked at startup, on demand and after a chosen time without activity. Locking covers the window, refuses the commands that read a stored secret, open a connection or start a backup, and stops the Instant Data API. Open sessions, their transactions and the queries that run are kept. Editing a connection more than five minutes after the last unlock asks for the password again.
  - **Limit of the app lock**: it protects an unattended window. Only the Argon2id hash of the password is stored, in the OS keychain; the credentials are not encrypted with it, so someone who controls the unlocked OS session can still read or remove keychain entries. A forgotten password cannot be recovered from the application; removing the entry `qoredb` / `__master_password_hash__` from the keychain and restarting removes the lock. If the keychain does not answer at startup, a window that had a password stays covered until it does.
  - Internal memory uses `Sensitive<String>` to redact passwords in logs/debug output.

### 2. Accidental Data Destruction

- **Threat**: User running `DROP TABLE users` on production instead of staging.
- **Mitigation**:
  - **Environment classification**: Connections marked as `Production` or `Development`.
  - **Read-Only Mode**: Enforced on the main query and mutation paths, from the text of the statements. PostgreSQL, MySQL, MariaDB, CockroachDB, SQLite and DuckDB connections also ask the server or the engine to refuse writes, which covers what the text does not show, such as a function that writes. SQL Server and ClickHouse have no such second barrier: use a database account without write access.
  - **Dangerous Query Blocking**: `DELETE` / `UPDATE` without `WHERE` are blocked or require explicit confirmation in production.
  - **Current limitation**: Read-only and governance protections are not yet applied uniformly to every specialized command path (for example some create/drop helpers and some browser endpoints must still be hardened individually).

### 3. Supply Chain Attacks

- **Threat**: Malicious dependency introducing a backdoor.
- **Mitigation**:
  - Minimal dependency tree.
  - Open Source (users can audit requirements).
  - SBOM CycloneDX publié avec chaque release.
  - `cargo-deny` : advisories, licences et registries vérifiés dans le CI.
  - Builds signés avec checksums SHA-256.

### 4. Data Leaks via Logs

- **Threat**: Application logs containing connection strings or query results.
- **Mitigation**:
  - Structured logging (`tracing`) with credential and secret redaction.
  - Query results are NOT logged by default.
  - Logs and audit trails are stored under `paths::app_data_dir()` (`logs/` and `interceptor/audit.jsonl`).
  - The interceptor audit and slow-query profiling pipelines pass queries through `redact_query` before persistence on disk.

### 5. Sensitive Data Persisted in Local UI State

- **Threat**: Queries containing credentials, tokens, or sensitive business data remain on disk after the app is closed.
- **Mitigation**:
  - Query history and frontend error logs are opt-in and redacted before persistence.
  - Saved connection secrets are not written to disk; only metadata is stored locally.
  - **Current limitation**: Crash recovery stores raw query drafts in `localStorage` so the editor can be restored after an unexpected exit.

### 6. Outbound Data Transfer

- **Threat**: Shared exports or AI/network integrations sending data to unintended or weakly protected endpoints.
- **Mitigation**:
  - Share-provider tokens are stored in the OS keyring.
  - No telemetry is collected; the app ships no analytics SDK.
  - Crash reports are written to disk only. Sharing one opens a prefilled GitHub
    issue in the user's browser, after credentials and home paths are scrubbed.
  - Every log egress path is scrubbed, not just crash reports: the diagnostic
    log export runs through the same filter, since an export exists to be sent
    to someone. Files on disk stay raw for the user's own debugging.
  - CSP restricts network origins for the webview itself.
  - **Current limitation**: Custom share providers currently accept both `http` and `https`; deployments should prefer HTTPS-only endpoints.

### 7. Shared Workspaces

- **Threat**: The connection files of a `.qoredb` workspace are versioned with the project. Whoever can edit them could point a connection at their own server, and receive the password a teammate saved for it.
- **Mitigation**: The keyring entry records where its secrets may be sent (driver, host, port, TLS, tunnel, proxy and driver options). When the file no longer matches, every surface refuses to use them until the user enters the password again. Entries of older versions are recorded at their first use.
- **Current limitation**: The other fields (read-only, environment, masking, agent exposure) are followed as they stand in the file: review them like any other change.

### 8. Agent Surfaces (MCP Server and CLI)

- **Threat**: An AI agent, or any local process able to launch `qore-mcp` or `qore`, reads data it should not, or is steered by hostile data into damaging queries.
- **Mitigation**:
  - **Opt-in per connection**: nothing is visible to agents until the user switches the connection on under Settings > AI agents. The flag is stored with the connection and checked before any secret is read, even when the caller already knows the connection id.
  - **Read-only by construction**: agent sessions are opened with `read_only` forced on, then every statement goes through the same preflight as the editor (SQL, Mongo, Redis and search classification), the safety policy (row cap, duration, rate limit) and the audit log with source `mcp` or `cli`.
  - **Migrations**: `qore migrate apply` is the only headless command that writes. It checks a separate per-connection switch that agent exposure does not imply, refuses connections saved read-only, requires `--confirm-production` on production and is absent from the MCP server. `status` and `plan` open read-only sessions. In a `.qoredb` workspace the switch is a field of a versioned file: whoever can edit that file can turn it on, so review it like any other change. Secrets stay in the local keyring.
  - **Agent previews**: native `preview_table` calls consume the same per-session query budget as `run_query` and pass through the safety interceptor. Successful previews (including cache hits) and execution errors are audited with their agent source.
  - **Local transport only**: the MCP server speaks stdio to the client that spawned it; it opens no network listener.
  - **Bounded lifetime**: sessions idle for ten minutes are closed; the safety policy and the vault are reread on every call so a change in the app applies to the next agent query.
  - **Store scoping**: the server reads the default vault, or the `.qoredb` workspace it was pointed at or detected from its working directory, never both.
  - **Federation (Pro)**: `run_federated_query` checks the license on every call and only joins exposed connections. The join runs in an in-memory DuckDB whose external access (files, URLs, extensions) is switched off and locked once the source rows are loaded, so a query cannot read `read_csv('/etc/passwd')`. The call is audited under the strictest environment of its sources and truncated to the policy row cap.
  - **Saved queries**: `run_saved_query` reads the library of the selected workspace only. Declared variables are substituted as literals (numbers and dates validated, text quoted) and the statement goes through the same read-only preflight as `run_query`.
  - **DuckDB files**: a `SELECT` in DuckDB can read local files and URLs. An agent query (MCP or in-app) that does is refused, by the text of the query; the views of the database keep reading theirs. On qore-server, a connection granted for reading only is opened with external access switched off, views included.
  - **Column masking (Pro)**: masking rules are bound to the session when a saved connection opens it and applied before rows leave QoreDB (streamed and buffered results, table pages, exports, federated sources before DuckDB, Data API, mutations, AI and contract samples, full-text hits, MCP and CLI). MCP refreshes the rules before reusing a cached session and closes it if exposure is revoked or its saved connection disappears. On a connection with masking, an agent query may only name a masked column as a bare projection: aliases, expressions, filters, sorts (by position too), join conditions, set operations and whole rows used as a value are refused, as is `*` where the names of the columns are lost (set operation, subquery used as a value, write). So are column alias lists on CTEs and table references, functions that run SQL given as text, and planner statistics. A query that cannot be parsed is refused. A view, or a function of the database, that renames a masked column is not detected.
  - Time Travel captures apply the connection's current masking rules and the changelog's sensitive-column list to keys and nested JSON before storage. Every historical read/export applies the current rules again; key searches and counts operate on protected values. Redacted keys cannot identify rows or generate rollback SQL. Rollback also refuses nested unavailable values. Existing plaintext journal files and backups are not retroactively scrubbed; this is masking, not encryption. See the [dated validation and limits](../tests/V0_1_40_TIME_TRAVEL_PRIVACY_2026-10-03.md).
  - **Masked edits and exports**: row/document editors submit only changed fields. Desktop structured updates reject masked fields and masked primary keys in the backend, including nested document keys and dotted paths. Replacing a whole object containing masked children is refused; editing a different top-level field remains possible. Parquet represents masked columns as text while preserving nulls.
- **Current limitation**:
  - **Backups are not masked**: the database's own tools write them (`pg_dump`, `mysqldump`, …), outside the masking layer, so the file holds the real values. The dialog warns when the connection has masking rules.
  - Masking is hygiene against accidental exposure, not an access control for someone writing SQL in the editor: free queries match rules by column name only, so `SELECT email AS e` shows the value to the user. Database grants and views remain the boundary. Keyset pagination cursors carry the values of their ordering columns, a masked primary key included.
  - Source fetches of a federated query run the planner's generated `SELECT` directly on each session: the audit log holds one entry for the federated query, not one per source.
  - The app lock is not shared: the server reads secrets from the OS keyring directly, so a vault locked in the app stays readable by an agent as long as the keyring is unlocked. The exposure flag is the effective gate.
  - Query results are returned to the agent and may be sent to a remote model by the client; only columns covered by masking rules are hidden.

## Local Data Directory (`app_data_dir`) Governance

All persistent application files live under `paths::app_data_dir()` (`com.qoredb.app` in the OS data directory). Users can inspect disk usage per category and trigger confirmed granular purges from **Settings > Security / Data (`Local Data & Disk Storage`)**.

| Subpath | Purpose | Encrypted at rest | Redaction & Retention Guarantees |
| --- | --- | --- | --- |
| `vault.enc` | Credentials, only when `QORE_VAULT_KEY` replaces the OS keychain (server, headless) | Yes (`XChaCha20-Poly1305` + `Argon2id`) | Otherwise secrets are stored in the OS keychain |
| `share/` | Temporary prepared exports | No | Cleaned up after upload or cancellation |
| `time-travel/` | Local before/after mutation changelog (`*.jsonl`) | No | Sensitive & masked columns redacted prior to capture; bounded by retention days, max entries, and max file size; purgeable from Settings |
| `replays/` | Query Replay Lab captures and run reports | No | Scoped per workspace (`project_id`); configurable secret redaction policy (`redact` / `strip` / `raw`); purgeable from Settings |
| `snapshots/` | Manually saved result-set snapshots (`*.json`) | No | Explicit user-initiated saves; purgeable individually or in bulk from Settings |
| `interceptor/` & `logs/` | Interceptor audit trail (`audit.jsonl`) and rotating app logs | No | Automatic secret redaction (`redact_query` and log scrubber); bounded rotation; purgeable from Settings without resetting `interceptor/config.json` |
| `ai-local/` | Qore AI Local runtime binary and GGUF model weights | No | Verified against SHA-256 manifest hashes on install; runtime stopped and directory removable from Settings |
