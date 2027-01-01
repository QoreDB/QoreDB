// SPDX-License-Identifier: Apache-2.0

//! Native DuckDB backup / restore through the driver.
//!
//! DuckDB ships `EXPORT DATABASE 'dir' (FORMAT PARQUET|CSV)` and
//! `IMPORT DATABASE 'dir'` as first-class SQL statements, so we don't need an
//! external binary. They run on the session already open on the file when there
//! is one: DuckDB accepts a single one per process. The output of a DuckDB
//! export is a **directory** (it contains `schema.sql`, `load.sql`, and one
//! file per table), so the file-picker on the frontend must allow directory
//! selection.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use qore_core::types::{ConnectionConfig, QueryId};
use qore_drivers::SessionManager;
use tokio::sync::oneshot;
use uuid::Uuid;

use super::args::{BackupFormat, BackupMode, BackupOptions, RestoreOptions, database_file};
use super::runner::{ActiveBackups, BackupEvent, BackupJobOutcome, EventSink};
use super::{FILE_UNREADABLE, path_to_string};

fn export_format(opts: &BackupOptions) -> &'static str {
    match opts.format {
        BackupFormat::Sql => "CSV",
        BackupFormat::PostgresCustom | BackupFormat::MongoArchive => "PARQUET",
    }
}

/// Run a DuckDB backup by issuing `EXPORT DATABASE`. Reuses the same event /
/// outcome shape as the external CLI runner so the frontend doesn't need a
/// separate code path.
pub async fn run_duckdb_backup(
    opts: BackupOptions,
    sessions: Arc<SessionManager>,
    sink: Arc<dyn EventSink>,
    active: Arc<ActiveBackups>,
) -> Result<BackupJobOutcome, String> {
    if matches!(opts.mode, BackupMode::DataOnly | BackupMode::SchemaOnly) {
        return Err("DuckDB EXPORT DATABASE always writes schema + data; \
                    schema-only / data-only modes are not supported in v1."
            .into());
    }
    // Opening a missing file would create an empty database and export it.
    let db_path = database_file(&opts.config)?;
    if !Path::new(&db_path).is_file() {
        return Err(format!("{FILE_UNREADABLE}: {db_path}"));
    }

    let output_path = checked_path(&opts.output_path)?;
    let staging = StagingDir::new(&opts.output_path)
        .map_err(|e| format!("Failed to create output directory: {e}"))?;
    let format = export_format(&opts);
    let sql = format!(
        "EXPORT DATABASE '{}' (FORMAT {format})",
        escape_sql_literal(&path_to_string(&staging.0)?),
    );
    let label = format!("EXPORT DATABASE → {output_path} (format={format})");
    run_statement(&opts.config, sql, label, &sessions, &sink, &active, || {
        staging
            .publish(&opts.output_path)
            .map_err(|e| format!("Failed to write the backup: {e}"))
    })
    .await
}

pub async fn run_duckdb_restore(
    opts: RestoreOptions,
    sessions: Arc<SessionManager>,
    sink: Arc<dyn EventSink>,
    active: Arc<ActiveBackups>,
) -> Result<BackupJobOutcome, String> {
    database_file(&opts.config)?;
    let input_path = checked_path(&opts.input_path)?;
    let sql = format!("IMPORT DATABASE '{}'", escape_sql_literal(&input_path));
    let label = format!("IMPORT DATABASE ← {input_path}");
    run_statement(&opts.config, sql, label, &sessions, &sink, &active, || {
        Ok(())
    })
    .await
}

async fn run_statement(
    config: &ConnectionConfig,
    sql: String,
    label: String,
    sessions: &SessionManager,
    sink: &Arc<dyn EventSink>,
    active: &ActiveBackups,
    publish: impl FnOnce() -> Result<(), String>,
) -> Result<BackupJobOutcome, String> {
    let file = sessions
        .open_file(config)
        .await
        .map_err(|e| e.sanitized_message())?;

    let job_id = Uuid::new_v4().to_string();
    let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
    active.register_cancel(job_id.clone(), cancel_tx);
    sink.emit(
        &job_id,
        BackupEvent::Started {
            job_id: job_id.clone(),
        },
    );
    sink.emit(
        &job_id,
        BackupEvent::Log {
            stream: "stdout".into(),
            line: label,
        },
    );

    let query_id = QueryId::new();
    let result = {
        let mut run = file.driver.execute(file.session, &sql, query_id);
        tokio::select! {
            result = &mut run => result,
            _ = cancel_rx => {
                // The statement decides the outcome: it may finish before the
                // interruption reaches it.
                let _ = file.driver.cancel(file.session, Some(query_id)).await;
                run.await
            }
        }
    };
    active.deregister_cancel(&job_id);
    file.close().await;

    let result = result
        .map_err(|e| e.sanitized_message())
        .and_then(|_| publish());
    let success = result.is_ok();
    if let Err(line) = result {
        sink.emit(
            &job_id,
            BackupEvent::Log {
                stream: "stderr".into(),
                line,
            },
        );
    }
    let exit_code = success.then_some(0);
    sink.emit(
        &job_id,
        BackupEvent::Completed {
            success,
            code: exit_code,
        },
    );
    Ok(BackupJobOutcome {
        job_id,
        success,
        exit_code,
        left_out: Vec::new(),
    })
}

/// The export is written here first: a failed one must not damage the export
/// already in the chosen directory, which may also hold the user's other files.
struct StagingDir(PathBuf);

impl StagingDir {
    fn new(target: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(target)?;
        let staging = target.join(format!(".qoredb-{}.partial", Uuid::new_v4()));
        std::fs::create_dir(&staging)?;
        Ok(Self(staging))
    }

    fn publish(&self, target: &Path) -> std::io::Result<()> {
        // DuckDB writes where it exported to in `load.sql`.
        let load = self.0.join("load.sql");
        let script = std::fs::read_to_string(&load)?;
        let script = relocate(
            &script,
            &self.0.to_string_lossy(),
            &target.to_string_lossy(),
        );
        std::fs::write(&load, script)?;

        let names = std::fs::read_dir(&self.0)?
            .map(|entry| Ok(entry?.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        self.replace(target, &names)
    }

    /// The files of the previous export step aside, and come back if one of the
    /// new ones cannot take its place.
    fn replace(&self, target: &Path, names: &[OsString]) -> std::io::Result<()> {
        let previous = target.join(format!(".qoredb-{}.previous", Uuid::new_v4()));
        std::fs::create_dir(&previous)?;
        let mut moved = Vec::new();
        let result = names.iter().try_for_each(|name| {
            let (new, current) = (self.0.join(name), target.join(name));
            if current.symlink_metadata().is_ok() {
                std::fs::rename(&current, previous.join(name))?;
                moved.push((previous.join(name), current.clone()));
            }
            std::fs::rename(new, current)
        });
        if result.is_err() {
            for (old, current) in moved {
                std::fs::rename(old, current)?;
            }
            // Holds nothing any more, or what could not be put back.
            std::fs::remove_dir(&previous)?;
            return result;
        }
        std::fs::remove_dir_all(&previous)
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn checked_path(path: &Path) -> Result<String, String> {
    let path = path_to_string(path)?;
    if is_safe_export_path(&path) {
        Ok(path)
    } else {
        Err(format!("Unsafe path: {path:?}"))
    }
}

/// DuckDB writes a Windows path with slashes, whatever the one it was given.
fn relocate(script: &str, from: &str, to: &str) -> String {
    let (from, to) = (escape_sql_literal(from), escape_sql_literal(to));
    script
        .replace(&from, &to)
        .replace(&from.replace('\\', "/"), &to.replace('\\', "/"))
}

/// Escapes single quotes for inclusion in a DuckDB SQL string literal.
/// DuckDB doubles single quotes the standard SQL way.
fn escape_sql_literal(s: &str) -> String {
    s.replace('\'', "''")
}

fn is_safe_export_path(s: &str) -> bool {
    !s.chars().any(|c| c.is_control())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn escape_sql_literal_doubles_quotes() {
        assert_eq!(escape_sql_literal("a'b"), "a''b");
        assert_eq!(escape_sql_literal("plain"), "plain");
    }

    #[test]
    fn safe_path_rejects_control_chars() {
        assert!(is_safe_export_path("/tmp/normal/path"));
        assert!(!is_safe_export_path("/tmp/with\nnewline"));
        assert!(!is_safe_export_path("/tmp/with\x00null"));
    }

    #[test]
    fn export_format_maps_sql_to_csv() {
        let mut o = sample_opts();
        o.format = BackupFormat::Sql;
        assert_eq!(export_format(&o), "CSV");
    }

    #[test]
    fn export_format_defaults_to_parquet_otherwise() {
        let mut o = sample_opts();
        o.format = BackupFormat::PostgresCustom;
        assert_eq!(export_format(&o), "PARQUET");
        o.format = BackupFormat::MongoArchive;
        assert_eq!(export_format(&o), "PARQUET");
    }

    fn sample_opts() -> BackupOptions {
        BackupOptions {
            config: ConnectionConfig {
                driver: "duckdb".into(),
                host: "/tmp/test.duckdb".into(),
                ..Default::default()
            },
            mode: BackupMode::Full,
            format: BackupFormat::Sql,
            tables: Vec::new(),
            stored_code: Vec::new(),
            output_path: PathBuf::from("/tmp/out"),
        }
    }

    struct NoSink;
    impl EventSink for NoSink {
        fn emit(&self, _: &str, _: BackupEvent) {}
    }

    fn sessions() -> Arc<SessionManager> {
        let mut registry = qore_core::DriverRegistry::new();
        registry.register(Arc::new(qore_drivers::drivers::duckdb::DuckDbDriver::new()));
        Arc::new(SessionManager::new(Arc::new(registry)))
    }

    async fn run(sessions: &SessionManager, config: &ConnectionConfig, sql: &str) -> String {
        let file = sessions.open_file(config).await.unwrap();
        let result = file.driver.execute(file.session, sql, QueryId::new()).await;
        file.close().await;
        format!("{:?}", result.unwrap().rows)
    }

    #[test]
    fn a_load_script_follows_its_directory() {
        for (from, to, written, expected) in [
            (
                "/a/it's/.p",
                "/a/it's",
                "'/a/it''s/.p/t.csv'",
                "'/a/it''s/t.csv'",
            ),
            (r"C:\a\.p", r"C:\a", "'C:/a/.p/t.csv'", "'C:/a/t.csv'"),
            (r"C:\a\.p", r"C:\a", r"'C:\a\.p\t.csv'", r"'C:\a\t.csv'"),
        ] {
            assert_eq!(relocate(written, from, to), expected);
        }
    }

    #[tokio::test]
    async fn an_export_leaves_other_files_alone_and_can_be_restored() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = sessions();
        let mut o = sample_opts();
        o.config.host = path_to_string(&dir.path().join("a.duckdb")).unwrap();
        o.output_path = dir.path().join("it's out");
        run(&sessions, &o.config, "CREATE TABLE t AS SELECT 42 AS n").await;
        std::fs::create_dir(&o.output_path).unwrap();
        std::fs::write(o.output_path.join("notes.txt"), "mine").unwrap();

        let backup = |o: BackupOptions| {
            run_duckdb_backup(
                o,
                Arc::clone(&sessions),
                Arc::new(NoSink),
                Arc::new(ActiveBackups::new()),
            )
        };
        assert!(backup(o.clone()).await.unwrap().success);
        let files = || {
            let mut names: Vec<_> = std::fs::read_dir(&o.output_path)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        let expected = ["load.sql", "notes.txt", "schema.sql", "t.csv"];
        assert_eq!(files(), expected);
        let load = std::fs::read_to_string(o.output_path.join("load.sql")).unwrap();
        assert!(!load.contains(".partial"), "{load}");

        run(&sessions, &o.config, "DROP TABLE t").await;
        let mut missing = o.clone();
        missing.config.host = path_to_string(&dir.path().join("missing.duckdb")).unwrap();
        assert!(
            backup(missing)
                .await
                .unwrap_err()
                .starts_with(FILE_UNREADABLE)
        );
        assert_eq!(files(), expected);

        let restore = || {
            run_duckdb_restore(
                RestoreOptions {
                    config: o.config.clone(),
                    input_path: o.output_path.clone(),
                    format: BackupFormat::Sql,
                },
                Arc::clone(&sessions),
                Arc::new(NoSink),
                Arc::new(ActiveBackups::new()),
            )
        };
        assert!(restore().await.unwrap().success);
        assert!(
            run(&sessions, &o.config, "SELECT n FROM t")
                .await
                .contains("42")
        );
        // The table is there now: the import fails and says so.
        assert!(!restore().await.unwrap().success);
    }

    #[test]
    fn an_export_that_cannot_be_published_gives_the_previous_one_back() {
        let dir = tempfile::tempdir().unwrap();
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
        for name in ["schema.sql", "load.sql", "notes.txt"] {
            std::fs::write(dir.path().join(name), "previous").unwrap();
        }
        let staging = StagingDir::new(dir.path()).unwrap();
        for name in ["schema.sql", "load.sql", "t.csv"] {
            std::fs::write(staging.0.join(name), "new").unwrap();
        }
        let names = ["schema.sql", "load.sql", "missing", "t.csv"].map(Into::into);
        assert!(staging.replace(dir.path(), &names).is_err());
        assert_eq!(read("schema.sql"), "previous");
        assert_eq!(read("load.sql"), "previous");

        for name in ["schema.sql", "load.sql"] {
            std::fs::write(staging.0.join(name), "new").unwrap();
        }
        staging.publish(dir.path()).unwrap();
        drop(staging);
        assert_eq!(read("schema.sql"), "new");
        assert_eq!(read("t.csv"), "new");
        assert_eq!(read("notes.txt"), "previous");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 4);
    }

    #[test]
    fn an_abandoned_export_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("schema.sql"), "previous").unwrap();
        let staging = StagingDir::new(dir.path()).unwrap();
        std::fs::write(staging.0.join("schema.sql"), "partial").unwrap();
        drop(staging);
        let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(names.len(), 1);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("schema.sql")).unwrap(),
            "previous"
        );
    }
}
