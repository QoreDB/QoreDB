// SPDX-License-Identifier: Apache-2.0

//! Per-driver argument builders for the backup CLIs.
//!
//! Identifier-style fields (database / table names) go through
//! [`safe_identifier`] before reaching `Command::arg`. Output paths come
//! from a file picker so we treat them as user intent, not as untrusted input.
//! Passwords never become an argument: other users of the machine can list them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use mongodb::bson::Document;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use qore_core::types::{ConnectionConfig, host_for_url};
use serde::{Deserialize, Serialize};

use super::tools::BackupTool;
use super::{
    DATABASE_REQUIRED, FILE_UNREADABLE, IN_MEMORY_DATABASE, OTHER_DATABASES, SECRET_OPTION,
    TLS_UNSUPPORTED, path_to_string,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupMode {
    /// Full dump — schema + data.
    Full,
    /// `--schema-only` style.
    SchemaOnly,
    /// `--data-only` style.
    DataOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupFormat {
    /// Plain SQL text (default for SQL drivers).
    Sql,
    /// `pg_dump --format=custom` — only valid for PostgreSQL.
    PostgresCustom,
    /// `mongodump` BSON archive.
    MongoArchive,
}

#[derive(Debug, Clone)]
pub struct BackupOptions {
    /// Resolved by the backend from the saved connection; host and port are
    /// already those of the tunnel or proxy when there is one.
    pub config: ConnectionConfig,
    pub mode: BackupMode,
    pub format: BackupFormat,
    /// Empty = dump everything. Each entry must be a bare identifier.
    pub tables: Vec<String>,
    /// Those of [`MYSQL_STORED_CODE`] to add to the dump.
    pub stored_code: Vec<&'static str>,
    pub output_path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct RestoreOptions {
    /// See [`BackupOptions::config`].
    pub config: ConnectionConfig,
    pub input_path: PathBuf,
    pub format: BackupFormat,
}

/// What the child reads on its standard input.
#[derive(Clone, PartialEq, Eq)]
pub enum ChildStdin {
    Nothing,
    /// The dump, handed over as an open file: the child reads it at its own
    /// pace, and leaving early is its exit code rather than a broken pipe here.
    Dump(PathBuf),
    /// The MongoDB tools have no password variable; they read it here.
    Password(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsMode {
    Disable,
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

/// The TLS mode the driver of `config` applies: an explicit mode outranks the
/// `ssl` flag. A mode no tool can be asked for is refused.
pub fn tls_mode(config: &ConnectionConfig) -> Result<TlsMode, String> {
    let explicit = config
        .ssl_mode
        .as_deref()
        .map(|mode| mode.trim().to_ascii_lowercase().replace('_', "-"))
        .filter(|mode| !mode.is_empty());
    let mode = match explicit.as_deref() {
        None if config.ssl => TlsMode::Require,
        None => TlsMode::Disable,
        Some("disable" | "disabled") => TlsMode::Disable,
        Some("allow" | "prefer" | "preferred") => TlsMode::Prefer,
        Some("require" | "required") => TlsMode::Require,
        Some("verify-ca") => TlsMode::VerifyCa,
        Some("verify-full" | "verify-identity") => TlsMode::VerifyFull,
        Some(other) => return Err(format!("{TLS_UNSUPPORTED}: {other}")),
    };
    // PlanetScale refuses plain text, and its driver raises these modes too.
    if config.driver == "planetscale" && matches!(mode, TlsMode::Disable | TlsMode::Prefer) {
        return Ok(TlsMode::Require);
    }
    Ok(mode)
}

/// Build the CLI args for a backup, in the order they should be passed to
/// `Command::arg`. Returns the args plus any environment variables to set
/// on the child (e.g. `PGPASSWORD`). `mariadb_client` tells which of the two
/// incompatible MySQL client families the binary belongs to.
pub fn build_backup_args(
    tool: BackupTool,
    opts: &BackupOptions,
    mariadb_client: bool,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    match tool {
        BackupTool::PgDump => build_pg_dump_args(opts),
        BackupTool::MysqlDump | BackupTool::MariaDbDump => {
            build_mysql_dump_args(opts, mariadb_client)
        }
        BackupTool::MongoDump => build_mongo_dump_args(opts),
        BackupTool::Sqlite3 => build_sqlite_dump_args(opts),
        other => Err(format!("Tool {:?} is not a backup binary", other)),
    }
}

pub fn build_restore_args(
    tool: BackupTool,
    opts: &RestoreOptions,
    mariadb_client: bool,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    match tool {
        BackupTool::PgRestore => build_pg_restore_args(opts),
        BackupTool::Psql => build_psql_restore_args(opts),
        BackupTool::Mysql => build_mysql_restore_args(opts, mariadb_client),
        BackupTool::MongoRestore => build_mongo_restore_args(opts),
        BackupTool::Sqlite3 => build_sqlite_restore_args(opts),
        other => Err(format!("Tool {:?} is not a restore binary", other)),
    }
}

pub fn backup_stdin(tool: BackupTool, opts: &BackupOptions) -> ChildStdin {
    match tool {
        BackupTool::MongoDump => mongo_password(&opts.config),
        _ => ChildStdin::Nothing,
    }
}

pub fn restore_stdin(tool: BackupTool, opts: &RestoreOptions) -> ChildStdin {
    match tool {
        BackupTool::Mysql | BackupTool::Sqlite3 => ChildStdin::Dump(opts.input_path.clone()),
        BackupTool::MongoRestore => mongo_password(&opts.config),
        _ => ChildStdin::Nothing,
    }
}

fn mongo_password(config: &ConnectionConfig) -> ChildStdin {
    if config.username.is_empty() || config.password.is_empty() {
        ChildStdin::Nothing
    } else {
        ChildStdin::Password(config.password.clone())
    }
}

fn required_database(config: &ConnectionConfig) -> Result<String, String> {
    match config.database.as_deref().filter(|d| !d.is_empty()) {
        Some(database) => safe_identifier(database),
        None => Err(DATABASE_REQUIRED.to_string()),
    }
}

/// The file of a SQLite or DuckDB connection, which the connection keeps in `host`.
pub fn database_file(config: &ConnectionConfig) -> Result<String, String> {
    let path = config.host.trim();
    if path.is_empty() {
        return Err(DATABASE_REQUIRED.to_string());
    }
    if path.ends_with(":memory:") {
        return Err(IN_MEMORY_DATABASE.to_string());
    }
    safe_arg_value(path, "Database file")
}

fn pg_connection_args(config: &ConnectionConfig) -> Result<Vec<String>, String> {
    let mut args = vec![
        "--host".into(),
        safe_arg_value(&config.host, "Host")?,
        "--port".into(),
        config.port.to_string(),
        "--no-password".into(), // password supplied via env
    ];
    if !config.username.is_empty() {
        args.push("--username".into());
        args.push(safe_arg_value(&config.username, "Username")?);
    }
    Ok(args)
}

fn pg_env(config: &ConnectionConfig) -> Result<Vec<(String, String)>, String> {
    let mut env: Vec<(String, String)> = Vec::new();
    if !config.password.is_empty() {
        env.push(("PGPASSWORD".into(), config.password.clone()));
    }

    let ca = non_empty(&config.ssl_ca_cert);
    let mode = match tls_mode(config)? {
        TlsMode::Disable => "disable",
        TlsMode::Prefer => "prefer",
        TlsMode::Require => "require",
        TlsMode::VerifyCa if ca.is_some() => "verify-ca",
        // libpq accepts the system trust store with a host name check only.
        TlsMode::VerifyCa | TlsMode::VerifyFull => "verify-full",
    };
    env.push(("PGSSLMODE".into(), mode.into()));
    if mode == "disable" {
        return Ok(env);
    }
    if let Some(ca) = ca {
        env.push(("PGSSLROOTCERT".into(), ca));
    } else if mode == "verify-full" {
        env.push(("PGSSLROOTCERT".into(), "system".into()));
    }
    for (key, path) in [
        ("PGSSLCERT", &config.ssl_client_cert),
        ("PGSSLKEY", &config.ssl_client_key),
    ] {
        if let Some(path) = non_empty(path) {
            env.push((key.into(), path));
        }
    }
    Ok(env)
}

fn non_empty(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn build_pg_dump_args(
    opts: &BackupOptions,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    let mut args = pg_connection_args(&opts.config)?;

    match opts.mode {
        BackupMode::Full => {}
        BackupMode::SchemaOnly => args.push("--schema-only".into()),
        BackupMode::DataOnly => args.push("--data-only".into()),
    }

    if matches!(opts.format, BackupFormat::PostgresCustom) {
        args.push("--format=custom".into());
    }

    for table in &opts.tables {
        // Unquoted, pg_dump folds the name to lower case; and a name it does not
        // find goes unnoticed as long as another one matches.
        let quoted = safe_identifier(table)?
            .split('.')
            .map(|part| format!("\"{part}\""))
            .collect::<Vec<_>>();
        args.push(format!("--table={}", quoted.join(".")));
    }
    if !opts.tables.is_empty() {
        args.push("--strict-names".into());
    }

    args.push("--file".into());
    args.push(path_to_string(&opts.output_path)?);
    args.push(required_database(&opts.config)?);

    Ok((args, pg_env(&opts.config)?))
}

fn mysql_connection_args(
    config: &ConnectionConfig,
    mariadb_client: bool,
) -> Result<Vec<String>, String> {
    let mut args = vec![
        // Must come first. A `.my.cnf` can hold another password, `force`, which
        // carries on after an error, or `no-data`, which empties the backup.
        "--no-defaults".into(),
        format!("--host={}", safe_arg_value(&config.host, "Host")?),
        format!("--port={}", config.port),
        // Without it `localhost` means the default socket, whatever the port:
        // possibly another server than the one the connection names.
        "--protocol=TCP".into(),
    ];
    if !config.username.is_empty() {
        let user = safe_arg_value(&config.username, "Username")?;
        args.push(format!("--user={}", user));
    }

    let mode = tls_mode(config)?;
    let verify = matches!(mode, TlsMode::VerifyCa | TlsMode::VerifyFull);
    if mariadb_client {
        // MariaDB's client has no `--ssl-mode`. It cannot require TLS without
        // checking the certificate (see `server_offers_tls`), nor promise the
        // chain check alone: `verify-ca` also checks the host name here.
        match mode {
            TlsMode::Disable => args.push("--skip-ssl".into()),
            TlsMode::Prefer | TlsMode::Require => {
                args.push("--ssl".into());
                args.push("--skip-ssl-verify-server-cert".into());
            }
            TlsMode::VerifyCa | TlsMode::VerifyFull => {
                args.push("--ssl".into());
                args.push("--ssl-verify-server-cert".into());
            }
        }
    } else {
        let value = match mode {
            TlsMode::Disable => "DISABLED",
            TlsMode::Prefer => "PREFERRED",
            TlsMode::Require => "REQUIRED",
            TlsMode::VerifyCa => "VERIFY_CA",
            TlsMode::VerifyFull => "VERIFY_IDENTITY",
        };
        args.push(format!("--ssl-mode={value}"));
        if matches!(mode, TlsMode::Disable | TlsMode::Prefer) {
            // Without TLS, MySQL 8 accounts need the server's RSA key; the
            // driver asks for it by itself, as MariaDB's client does.
            // Clients before 5.7.23 do not know the option.
            args.push("--loose-get-server-public-key".into());
        }
    }
    if mode != TlsMode::Disable {
        for (flag, path) in [
            // Some clients verify as soon as they are given a CA.
            ("--ssl-ca", verify.then_some(&config.ssl_ca_cert)),
            ("--ssl-cert", Some(&config.ssl_client_cert)),
            ("--ssl-key", Some(&config.ssl_client_key)),
        ] {
            if let Some(path) = path.and_then(non_empty) {
                args.push(format!("{flag}={path}"));
            }
        }
    }
    Ok(args)
}

fn mysql_env(config: &ConnectionConfig) -> Vec<(String, String)> {
    // `--no-defaults` still reads the login file, which outranks `MYSQL_PWD`.
    let mut env = vec![(
        "MYSQL_TEST_LOGIN_FILE".to_string(),
        "qoredb-no-login-file".to_string(),
    )];
    if !config.password.is_empty() {
        env.push(("MYSQL_PWD".to_string(), config.password.clone()));
    }
    env
}

/// What `mysqldump` leaves out of a complete dump unless it is asked, and then
/// fails without when the user may not read it.
pub const MYSQL_STORED_CODE: [&str; 2] = ["routines", "events"];

/// The dump of `part` alone, on the standard output.
pub fn build_mysql_part_args(
    config: &ConnectionConfig,
    mariadb_client: bool,
    part: &str,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    let mut args = mysql_connection_args(config, mariadb_client)?;
    for flag in [
        "no-data",
        "no-create-info",
        "skip-triggers",
        "skip-lock-tables",
        part,
    ] {
        args.push(format!("--{flag}"));
    }
    args.push(required_database(config)?);
    Ok((args, mysql_env(config)))
}

fn build_mysql_dump_args(
    opts: &BackupOptions,
    mariadb_client: bool,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    let mut args = mysql_connection_args(&opts.config, mariadb_client)?;

    match opts.mode {
        BackupMode::Full => {}
        BackupMode::SchemaOnly => args.push("--no-data".into()),
        BackupMode::DataOnly => {
            args.push("--no-create-info".into());
            args.push("--skip-triggers".into());
        }
    }
    args.extend(opts.stored_code.iter().map(|part| format!("--{part}")));

    args.push(format!(
        "--result-file={}",
        path_to_string(&opts.output_path)?
    ));

    args.push(required_database(&opts.config)?);

    for table in &opts.tables {
        args.push(safe_identifier(table)?);
    }

    Ok((args, mysql_env(&opts.config)))
}

/// The URI the driver would connect with, minus the password: the tools take
/// every option from it (`authSource`, `replicaSet`, `srv`, …).
fn mongo_uri(config: &ConnectionConfig) -> Result<String, String> {
    let documentdb = config.driver == "documentdb";
    let forwarded = config.ssh_tunnel.is_some() || config.proxy.is_some();
    // Set by the user, or by the DocumentDB driver behind a tunnel.
    let skips_host_name = config
        .options
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("tlsAllowInvalidHostnames"))
        .map_or(documentdb && forwarded, |(_, value)| {
            value.eq_ignore_ascii_case("true")
        });
    if skips_host_name {
        // The tools can only drop the whole certificate check with it.
        return Err(format!("{TLS_UNSUPPORTED}: tlsAllowInvalidHostnames"));
    }

    // The URI is an argument, which every process of the machine can read.
    const SECRETS: [&str; 4] = [
        "tlsCertificateKeyFilePassword",
        "sslClientCertificateKeyPassword",
        "authMechanismProperties",
        "proxyPassword",
    ];
    if let Some(key) = config.options.keys().find(|key| {
        SECRETS
            .iter()
            .any(|secret| key.eq_ignore_ascii_case(secret))
    }) {
        return Err(format!("{SECRET_OPTION}: {key}"));
    }

    let srv = config
        .options
        .get("srv")
        .is_some_and(|value| value.eq_ignore_ascii_case("true"));
    let mut params: BTreeMap<&str, &str> = BTreeMap::new();
    for (key, value) in &config.options {
        let tls_flag = key.eq_ignore_ascii_case("tls") || key.eq_ignore_ascii_case("ssl");
        if key == "srv" || (tls_flag && !srv) {
            continue;
        }
        if key.eq_ignore_ascii_case("authSource") {
            if !config.username.is_empty() {
                params.insert("authSource", value);
            }
        } else if !(documentdb && key.eq_ignore_ascii_case("retryWrites")) {
            params.insert(key, value);
        }
    }
    if !config.username.is_empty() {
        params.entry("authSource").or_insert("admin");
    }
    if !srv {
        let tls = config.ssl || documentdb;
        params.insert("tls", if tls { "true" } else { "false" });
    }
    if documentdb {
        params.insert("retryWrites", "false");
    }
    let ca = non_empty(&config.ssl_ca_cert);
    if let Some(ca) = ca.as_deref() {
        params.insert("tlsCAFile", ca);
    }

    let user = if config.username.is_empty() {
        String::new()
    } else {
        format!(
            "{}@",
            utf8_percent_encode(&config.username, NON_ALPHANUMERIC)
        )
    };
    let host = host_for_url(&config.host);
    let authority = if srv {
        format!("mongodb+srv://{user}{host}")
    } else {
        format!("mongodb://{user}{host}:{}", config.port)
    };
    let query = params
        .iter()
        .map(|(key, value)| format!("{key}={}", utf8_percent_encode(value, NON_ALPHANUMERIC)))
        .collect::<Vec<_>>()
        .join("&");
    Ok(format!("{authority}/?{query}"))
}

fn build_mongo_dump_args(
    opts: &BackupOptions,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    let mut args = vec![
        format!("--uri={}", mongo_uri(&opts.config)?),
        format!("--archive={}", path_to_string(&opts.output_path)?),
    ];
    if let Some(db) = opts.config.database.as_ref().filter(|d| !d.is_empty()) {
        args.push(format!("--db={}", safe_identifier(db)?));
    }
    Ok((args, Vec::new()))
}

/// The databases an archive of `mongodump` holds, from its table of contents.
fn archive_databases(path: &std::path::Path) -> std::io::Result<BTreeSet<String>> {
    use std::io::{Error, ErrorKind, Read};
    let mut reader = std::io::BufReader::new(std::fs::File::open(path)?);
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic)?;
    if u32::from_le_bytes(magic) != 0x8199_e26d {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "not a mongodump archive",
        ));
    }
    let invalid = |e: mongodb::bson::de::Error| Error::new(ErrorKind::InvalidData, e);
    // A header, then one document for each collection, then a terminator.
    Document::from_reader(&mut reader).map_err(invalid)?;
    let mut databases = BTreeSet::new();
    loop {
        let mut length = [0u8; 4];
        reader.read_exact(&mut length)?;
        if length == [0xff; 4] {
            break;
        }
        let document = (&length[..]).chain(&mut reader);
        let collection = Document::from_reader(document).map_err(invalid)?;
        if let Ok(database) = collection.get_str("db") {
            databases.insert(database.to_string());
        }
    }
    Ok(databases)
}

/// Replaces the user's `.sqliterc`, whose output would land in the dump and
/// which can turn `-bail` off.
const NO_SQLITERC: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

fn build_sqlite_dump_args(
    opts: &BackupOptions,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    let dump_cmd = match opts.mode {
        BackupMode::Full => ".dump",
        BackupMode::SchemaOnly => ".schema",
        BackupMode::DataOnly => {
            return Err("SQLite does not support --data-only dumps".into());
        }
    };

    // Read-only, or a wrong path would create an empty database and dump it.
    let args = vec![
        "-init".into(),
        NO_SQLITERC.into(),
        "-readonly".into(),
        database_file(&opts.config)?,
        dump_cmd.to_string(),
    ];
    Ok((args, Vec::new()))
}

fn build_pg_restore_args(
    opts: &RestoreOptions,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    let mut args = pg_connection_args(&opts.config)?;
    args.push("--exit-on-error".into());
    // Required: without it pg_restore prints the script and reports success.
    args.push("--dbname".into());
    args.push(required_database(&opts.config)?);
    args.push(path_to_string(&opts.input_path)?);

    Ok((args, pg_env(&opts.config)?))
}

fn build_psql_restore_args(
    opts: &RestoreOptions,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    let mut args = pg_connection_args(&opts.config)?;
    // `--single-transaction` is left out on purpose: valid files hold statements
    // it forbids (CREATE DATABASE, CREATE INDEX CONCURRENTLY) or end it early
    // (`\connect`, their own COMMIT). A failure stops at its statement instead.
    // A `.psqlrc` could turn autocommit off and lose the whole restore.
    args.push("--no-psqlrc".into());
    args.push("--set=ON_ERROR_STOP=1".into());
    args.push("--dbname".into());
    args.push(required_database(&opts.config)?);
    args.push("--file".into());
    args.push(path_to_string(&opts.input_path)?);

    Ok((args, pg_env(&opts.config)?))
}

fn build_mysql_restore_args(
    opts: &RestoreOptions,
    mariadb_client: bool,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    let mut args = mysql_connection_args(&opts.config, mariadb_client)?;

    if let Some(db) = opts.config.database.as_ref().filter(|d| !d.is_empty()) {
        args.push(safe_identifier(db)?);
    }

    Ok((args, mysql_env(&opts.config)))
}

fn build_mongo_restore_args(
    opts: &RestoreOptions,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    let mut args = vec![
        format!("--uri={}", mongo_uri(&opts.config)?),
        format!("--archive={}", path_to_string(&opts.input_path)?),
        // Without it, refused documents are only counted in the output.
        "--stopOnError".into(),
    ];
    if let Some(db) = opts.config.database.as_ref().filter(|d| !d.is_empty()) {
        let target = safe_identifier(db)?;
        let sources =
            archive_databases(&opts.input_path).map_err(|e| format!("{FILE_UNREADABLE}: {e}"))?;
        args.push(format!("--nsInclude={target}.*"));
        // The archive names its databases: one made from another database would
        // be left out entirely, and reported as a success.
        if !sources.contains(&target) {
            let mut names = sources.iter();
            let (Some(source), None) = (names.next(), names.next()) else {
                let names = sources.into_iter().collect::<Vec<_>>();
                return Err(format!("{OTHER_DATABASES}: {}", names.join(", ")));
            };
            args.pop();
            args.push(format!("--nsFrom={source}.*"));
            args.push(format!("--nsTo={target}.*"));
        }
    }
    Ok((args, Vec::new()))
}

fn build_sqlite_restore_args(
    opts: &RestoreOptions,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    // The dump is one transaction: stopping at the first error undoes it.
    Ok((
        vec![
            "-init".into(),
            NO_SQLITERC.into(),
            "-bail".into(),
            database_file(&opts.config)?,
        ],
        Vec::new(),
    ))
}

/// Reject values that would be parsed as a CLI flag by the backup binaries.
/// Used for `host` and `username` which are passed verbatim to `Command::arg`.
/// We still accept dots, hyphens, underscores so things like
/// `db.internal-corp.local` or `service-account-1` keep working — we only
/// guard against `--flag` injection.
fn safe_arg_value(value: &str, field: &str) -> Result<String, String> {
    if value.starts_with('-') {
        return Err(format!("{} '{}' starts with a dash", field, value));
    }
    if value.contains('\0') {
        return Err(format!("{} contains a null byte", field));
    }
    Ok(value.to_string())
}

/// Allow only ASCII identifier characters plus dot (qualified names) and
/// hyphen (some DBs accept those when quoted, but here we want the bare
/// identifier passed as a single arg). This stops `--something` style
/// injection masquerading as a database name.
pub fn safe_identifier(value: &str) -> Result<String, String> {
    if value.is_empty() {
        return Err("Identifier cannot be empty".into());
    }
    if value.starts_with('-') {
        return Err(format!("Identifier '{}' starts with a dash", value));
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
    {
        return Err(format!(
            "Identifier '{}' contains unsupported characters",
            value
        ));
    }
    Ok(value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::doc;

    /// The length of a document starts with its lowest byte.
    #[test]
    fn a_document_whose_length_starts_like_the_end_is_read() {
        let collection = |length: usize| {
            let sized = |pad: usize| {
                let document = doc! { "db": "shop", "metadata": "x".repeat(pad) };
                mongodb::bson::to_vec(&document).unwrap()
            };
            let document = sized(length - sized(0).len());
            assert_eq!(document.len(), length);
            document
        };
        let mut archive = 0x8199_e26du32.to_le_bytes().to_vec();
        archive.extend(mongodb::bson::to_vec(&doc! { "version": "0.1" }).unwrap());
        archive.extend(collection(255));
        archive.extend(collection(511));
        archive.extend(mongodb::bson::to_vec(&doc! { "db": "other", "collection": "c" }).unwrap());
        archive.extend([0xff; 4]);
        archive.extend([1, 2, 3]);
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), archive).unwrap();
        let databases = archive_databases(file.path()).unwrap();
        assert_eq!(Vec::from_iter(databases), ["other", "shop"]);
    }

    fn config(driver: &str) -> ConnectionConfig {
        ConnectionConfig {
            driver: driver.into(),
            host: "localhost".into(),
            port: 5432,
            username: "admin".into(),
            password: "hunter2".into(),
            database: Some("orders".into()),
            ..Default::default()
        }
    }

    fn opts() -> BackupOptions {
        BackupOptions {
            config: config("postgres"),
            mode: BackupMode::Full,
            format: BackupFormat::Sql,
            tables: Vec::new(),
            stored_code: Vec::new(),
            output_path: PathBuf::from("/tmp/orders.sql"),
        }
    }

    fn restore(driver: &str) -> RestoreOptions {
        RestoreOptions {
            config: config(driver),
            input_path: PathBuf::from("/tmp/orders.sql"),
            format: BackupFormat::Sql,
        }
    }

    fn with_tls(driver: &str, mode: &str) -> ConnectionConfig {
        ConnectionConfig {
            ssl: true,
            ssl_mode: Some(mode.into()),
            ..config(driver)
        }
    }

    #[test]
    fn pg_dump_builds_args_and_env() {
        let (args, env) = build_pg_dump_args(&opts()).unwrap();
        assert!(args.iter().any(|a| a == "--host"));
        assert!(args.iter().any(|a| a == "localhost"));
        assert!(args.iter().any(|a| a == "--username"));
        assert!(args.iter().any(|a| a == "--no-password"));
        assert!(args.iter().any(|a| a == "--file"));
        assert!(args.iter().any(|a| a == "/tmp/orders.sql"));
        assert!(args.iter().any(|a| a == "orders"));
        assert!(env.contains(&("PGPASSWORD".to_string(), "hunter2".to_string())));
        assert!(!args.iter().any(|a| a.contains("hunter2")));
    }

    #[test]
    fn pg_dump_schema_only_flag() {
        let mut o = opts();
        o.mode = BackupMode::SchemaOnly;
        let (args, _) = build_pg_dump_args(&o).unwrap();
        assert!(args.iter().any(|a| a == "--schema-only"));
    }

    #[test]
    fn pg_dump_table_filter_validates_identifier() {
        let mut o = opts();
        o.tables = vec!["valid_table".into(), "--bad".into()];
        let err = build_pg_dump_args(&o).unwrap_err();
        assert!(err.contains("starts with a dash"));
    }

    #[test]
    fn mysql_dump_uses_env_password() {
        let mut o = opts();
        o.config.driver = "mysql".into();
        let (args, env) = build_mysql_dump_args(&o, false).unwrap();
        assert!(args.iter().any(|a| a == "--host=localhost"));
        assert!(args.iter().any(|a| a == "--user=admin"));
        assert_eq!(args[0], "--no-defaults");
        assert!(env.contains(&("MYSQL_PWD".to_string(), "hunter2".to_string())));
    }

    #[test]
    fn pg_dump_rejects_dash_prefixed_host() {
        let mut o = opts();
        o.config.host = "--malicious".into();
        let err = build_pg_dump_args(&o).unwrap_err();
        assert!(err.contains("Host"));
        assert!(err.contains("starts with a dash"));
    }

    #[test]
    fn pg_dump_rejects_dash_prefixed_username() {
        let mut o = opts();
        o.config.username = "--evil".into();
        let err = build_pg_dump_args(&o).unwrap_err();
        assert!(err.contains("Username"));
    }

    #[test]
    fn mysql_dump_rejects_dash_prefixed_username() {
        let mut o = opts();
        o.config.driver = "mysql".into();
        o.config.username = "--evil".into();
        let err = build_mysql_dump_args(&o, false).unwrap_err();
        assert!(err.contains("Username"));
    }

    #[test]
    fn safe_arg_value_accepts_realistic_hostnames() {
        // hostnames with dots and hyphens must still pass
        assert!(safe_arg_value("db.internal-corp.local", "Host").is_ok());
        assert!(safe_arg_value("service-account-1", "Username").is_ok());
    }

    #[test]
    fn safe_identifier_rejects_injection() {
        assert!(safe_identifier("--drop-table").is_err());
        assert!(safe_identifier("a;b").is_err());
        assert!(safe_identifier("$(rm)").is_err());
        assert!(safe_identifier("schema.table").is_ok());
        assert!(safe_identifier("orders_2024").is_ok());
    }

    #[test]
    fn sqlite_data_only_is_rejected() {
        let mut o = opts();
        o.config.driver = "sqlite".into();
        o.mode = BackupMode::DataOnly;
        o.config.host = "/tmp/foo.db".into();
        let err = build_sqlite_dump_args(&o).unwrap_err();
        assert!(err.contains("data-only"));
    }

    #[test]
    fn sqlite_uses_the_file_the_connection_keeps_in_host() {
        let mut o = opts();
        o.config = ConnectionConfig {
            driver: "sqlite".into(),
            host: "/tmp/foo.db".into(),
            ..Default::default()
        };
        let (args, _) = build_sqlite_dump_args(&o).unwrap();
        assert_eq!(
            args,
            ["-init", NO_SQLITERC, "-readonly", "/tmp/foo.db", ".dump"]
        );

        let mut r = restore("sqlite");
        r.config = o.config.clone();
        let (args, _) = build_sqlite_restore_args(&r).unwrap();
        assert_eq!(args, ["-init", NO_SQLITERC, "-bail", "/tmp/foo.db"]);

        r.config.host = ":memory:".into();
        assert_eq!(
            build_sqlite_restore_args(&r).unwrap_err(),
            IN_MEMORY_DATABASE
        );
    }

    #[test]
    fn a_restore_stops_at_the_first_error() {
        let (args, _) = build_psql_restore_args(&restore("postgres")).unwrap();
        assert!(args.iter().any(|a| a == "--set=ON_ERROR_STOP=1"));
        assert!(args.iter().any(|a| a == "--no-psqlrc"));
        let (args, _) = build_pg_restore_args(&restore("postgres")).unwrap();
        assert!(args.iter().any(|a| a == "--exit-on-error"));
    }

    #[test]
    fn postgres_needs_a_database() {
        let mut r = restore("postgres");
        r.config.database = None;
        assert_eq!(build_pg_restore_args(&r).unwrap_err(), DATABASE_REQUIRED);
        assert_eq!(build_psql_restore_args(&r).unwrap_err(), DATABASE_REQUIRED);
    }

    #[test]
    fn only_the_tools_that_read_it_receive_the_dump_on_stdin() {
        let o = restore("mysql");
        for tool in [BackupTool::Mysql, BackupTool::Sqlite3] {
            assert!(restore_stdin(tool, &o) == ChildStdin::Dump(o.input_path.clone()));
        }
        for tool in [BackupTool::Psql, BackupTool::PgRestore] {
            assert!(restore_stdin(tool, &o) == ChildStdin::Nothing);
        }
    }

    #[test]
    fn tls_mode_follows_the_drivers() {
        let mut c = config("postgres");
        assert_eq!(tls_mode(&c), Ok(TlsMode::Disable));
        c.ssl = true;
        assert_eq!(tls_mode(&c), Ok(TlsMode::Require));
        c.ssl_mode = Some("VERIFY_IDENTITY".into());
        assert_eq!(tls_mode(&c), Ok(TlsMode::VerifyFull));
        c.ssl_mode = Some("insecure".into());
        assert!(tls_mode(&c).unwrap_err().starts_with(TLS_UNSUPPORTED));
        assert_eq!(
            tls_mode(&with_tls("planetscale", "disable")),
            Ok(TlsMode::Require)
        );
    }

    #[test]
    fn postgres_tls_reaches_libpq() {
        let var = |c: &ConnectionConfig, key: &str| {
            pg_env(c)
                .unwrap()
                .into_iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v)
        };
        let plain = config("postgres");
        assert_eq!(var(&plain, "PGSSLMODE").as_deref(), Some("disable"));

        let mut c = with_tls("postgres", "verify-ca");
        // Never weaker than asked: the system store comes with a host name check.
        assert_eq!(var(&c, "PGSSLMODE").as_deref(), Some("verify-full"));
        assert_eq!(var(&c, "PGSSLROOTCERT").as_deref(), Some("system"));
        c.ssl_ca_cert = Some("/ca.pem".into());
        c.ssl_client_cert = Some("/cert.pem".into());
        c.ssl_client_key = Some("/key.pem".into());
        assert_eq!(var(&c, "PGSSLMODE").as_deref(), Some("verify-ca"));
        assert_eq!(var(&c, "PGSSLROOTCERT").as_deref(), Some("/ca.pem"));
        assert_eq!(var(&c, "PGSSLCERT").as_deref(), Some("/cert.pem"));
        assert_eq!(var(&c, "PGSSLKEY").as_deref(), Some("/key.pem"));
    }

    #[test]
    fn mysql_tls_speaks_the_dialect_of_the_client() {
        let args = |mode: &str, mariadb: bool| {
            let mut c = with_tls("mysql", mode);
            c.ssl_ca_cert = Some("/ca.pem".into());
            mysql_connection_args(&c, mariadb).unwrap().join(" ")
        };
        assert!(args("require", false).ends_with("--ssl-mode=REQUIRED"));
        assert!(args("verify-ca", false).ends_with("--ssl-mode=VERIFY_CA --ssl-ca=/ca.pem"));
        assert!(
            args("disable", false).ends_with("--ssl-mode=DISABLED --loose-get-server-public-key")
        );
        assert!(args("disable", true).ends_with("--skip-ssl"));
        assert!(args("require", true).ends_with("--ssl --skip-ssl-verify-server-cert"));
        assert!(
            args("verify-full", true).ends_with("--ssl --ssl-verify-server-cert --ssl-ca=/ca.pem")
        );
        assert!(!args("require", true).contains("--ssl-mode"));
    }

    #[test]
    fn mysql_never_falls_back_to_a_local_socket() {
        let args = mysql_connection_args(&config("mysql"), false).unwrap();
        assert!(args.iter().any(|a| a == "--protocol=TCP"));
    }

    #[test]
    fn mongo_password_goes_through_stdin_not_the_command_line() {
        let mut o = opts();
        o.config = config("mongodb");
        o.config.port = 27017;
        o.format = BackupFormat::MongoArchive;
        o.output_path = PathBuf::from("/tmp/dump.archive");
        let archive = mongo_archive(&["orders"]);
        let mut r = restore("mongodb");
        r.config = o.config.clone();
        r.input_path = archive.path().to_path_buf();

        let dump = build_mongo_dump_args(&o).unwrap();
        let restore = build_mongo_restore_args(&r).unwrap();
        for (args, env) in [dump, restore] {
            assert_eq!(
                args[0],
                "--uri=mongodb://admin@localhost:27017/?authSource=admin&tls=false"
            );
            assert!(
                args.iter()
                    .any(|a| a == "--db=orders" || a == "--nsInclude=orders.*")
            );
            assert!(!args.iter().any(|a| a.contains("hunter2")));
            assert!(env.is_empty());
        }
        let expected = ChildStdin::Password("hunter2".into());
        assert!(backup_stdin(BackupTool::MongoDump, &o) == expected);
        assert!(restore_stdin(BackupTool::MongoRestore, &r) == expected);
    }

    fn mongo_archive(databases: &[&str]) -> tempfile::NamedTempFile {
        let mut bytes = 0x8199_e26d_u32.to_le_bytes().to_vec();
        doc! { "version": "0.1", "concurrent_collections": 4 }
            .to_writer(&mut bytes)
            .unwrap();
        for db in databases {
            doc! { "db": *db, "collection": "people", "size": 2 }
                .to_writer(&mut bytes)
                .unwrap();
        }
        bytes.extend([0xff; 4]);
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), bytes).unwrap();
        file
    }

    #[test]
    fn a_mongo_archive_goes_where_it_is_asked_to() {
        let args = |databases: &[&str]| {
            let archive = mongo_archive(databases);
            let mut r = restore("mongodb");
            r.input_path = archive.path().to_path_buf();
            build_mongo_restore_args(&r).map(|(args, _)| args[3..].join(" "))
        };
        assert_eq!(args(&["orders", "x"]).unwrap(), "--nsInclude=orders.*");
        assert_eq!(args(&["x", "x"]).unwrap(), "--nsFrom=x.* --nsTo=orders.*");
        assert_eq!(
            args(&["x", "y"]).unwrap_err(),
            format!("{OTHER_DATABASES}: x, y")
        );
        assert!(args(&[]).unwrap_err().starts_with(OTHER_DATABASES));

        let text = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(text.path(), "CREATE TABLE t (id INT);").unwrap();
        let mut r = restore("mongodb");
        r.input_path = text.path().to_path_buf();
        let error = build_mongo_restore_args(&r).unwrap_err();
        assert!(error.starts_with(FILE_UNREADABLE));
    }

    #[test]
    fn a_secret_option_never_becomes_an_argument() {
        let mut c = config("mongodb");
        c.options
            .insert("tlscertificatekeyfilepassword".into(), "hunter3".into());
        let error = mongo_uri(&c).unwrap_err();
        assert!(error.starts_with(SECRET_OPTION) && !error.contains("hunter3"));
    }

    #[test]
    fn pg_dump_keeps_the_case_of_the_tables() {
        let mut o = opts();
        o.tables = vec!["public.Users".into(), "orders".into()];
        let (args, _) = build_pg_dump_args(&o).unwrap();
        assert!(args.contains(&"--table=\"public\".\"Users\"".to_string()));
        assert!(args.contains(&"--strict-names".to_string()));
    }

    #[test]
    fn mongo_options_and_tls_are_kept() {
        let mut c = config("mongodb");
        c.host = "cluster0.example.net".into();
        c.ssl_ca_cert = Some("/ca.pem".into());
        c.options.insert("srv".into(), "true".into());
        c.options.insert("authsource".into(), "app".into());
        c.options.insert("replicaSet".into(), "rs0".into());
        assert_eq!(
            mongo_uri(&c).unwrap(),
            "mongodb+srv://admin@cluster0.example.net/\
             ?authSource=app&replicaSet=rs0&tlsCAFile=%2Fca%2Epem"
        );
    }

    #[test]
    fn documentdb_forces_tls_and_refuses_what_the_tools_cannot_do() {
        let mut c = config("documentdb");
        let uri = mongo_uri(&c).unwrap();
        assert!(uri.contains("tls=true") && uri.contains("retryWrites=false"));
        c.options
            .insert("tlsAllowInvalidHostnames".into(), "true".into());
        assert!(mongo_uri(&c).unwrap_err().starts_with(TLS_UNSUPPORTED));
    }
}
