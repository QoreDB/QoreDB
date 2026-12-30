// SPDX-License-Identifier: Apache-2.0

//! Spawn a backup / restore binary and stream its stdout/stderr to the
//! frontend.
//!
//! Each line emitted by the child is forwarded as a `BackupEvent::Log`.
//! When the process exits we emit `BackupEvent::Completed` with the status
//! code. Active jobs are tracked in `ActiveBackups` so the user can cancel a
//! running job from the UI.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use parking_lot::Mutex;
use serde::Serialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::oneshot;
use uuid::Uuid;

use qore_core::types::ConnectionConfig;
use qore_service::paths::PendingOutput;

use super::args::{
    BackupMode, BackupOptions, ChildStdin, MYSQL_STORED_CODE, RestoreOptions, TlsMode,
    backup_stdin, build_backup_args, build_mysql_part_args, build_restore_args, restore_stdin,
    tls_mode,
};
use super::tools::BackupTool;
use super::{FILE_UNREADABLE, INCOMPLETE, TLS_NOT_OFFERED, TRUNCATED};

/// Registry of currently running jobs. Each entry holds the cancel sender for
/// that job. Calling `cancel(job_id)` triggers the running spawn to kill the
/// child and resolve with `success: false`.
#[derive(Default)]
pub struct ActiveBackups {
    inner: Mutex<HashMap<String, oneshot::Sender<()>>>,
}

impl ActiveBackups {
    pub fn new() -> Self {
        Self::default()
    }

    fn register(&self, job_id: String, sender: oneshot::Sender<()>) {
        self.inner.lock().insert(job_id, sender);
    }

    fn deregister(&self, job_id: &str) {
        self.inner.lock().remove(job_id);
    }

    /// Public registration entry point for the in-process DuckDB runner
    pub fn register_cancel(&self, job_id: String, sender: oneshot::Sender<()>) {
        self.register(job_id, sender);
    }

    pub fn deregister_cancel(&self, job_id: &str) {
        self.deregister(job_id);
    }

    /// Returns `true` when the job was found and the cancel signal was sent.
    pub fn cancel(&self, job_id: &str) -> bool {
        let sender = self.inner.lock().remove(job_id);
        match sender {
            Some(tx) => tx.send(()).is_ok(),
            None => false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BackupEvent {
    /// First event emitted before the child produces any output. Lets the
    /// frontend bind a cancel button to the job_id immediately.
    Started { job_id: String },
    /// A line printed by the child process. `stream` is `"stdout"` or `"stderr"`.
    Log { stream: String, line: String },
    /// The job finished. `success` reflects exit code 0; `code` is `None` when
    /// the process was killed by a signal.
    Completed { success: bool, code: Option<i32> },
}

#[derive(Debug)]
pub struct BackupJob {
    pub id: String,
}

#[derive(Debug, Serialize)]
pub struct BackupJobOutcome {
    pub job_id: String,
    pub success: bool,
    pub exit_code: Option<i32>,
    /// What the user may not read, and the backup does not hold.
    pub left_out: Vec<&'static str>,
}

/// Sink that receives each emitted event. The Tauri command wires this to
/// `AppHandle::emit` so the frontend gets a live feed. Required to be
/// `Send + Sync + 'static` so it can be cloned into the streaming tasks.
pub trait EventSink: Send + Sync + 'static {
    fn emit(&self, job_id: &str, event: BackupEvent);
}

/// Writes to a sibling that replaces the destination only once the tool has
/// succeeded: a failed dump must not cost the user the previous one.
pub async fn run_backup(
    binary: PathBuf,
    tool: BackupTool,
    mut opts: BackupOptions,
    sink: Arc<dyn EventSink>,
    active: Arc<ActiveBackups>,
) -> Result<BackupJobOutcome, String> {
    let mariadb_client = prepare_mysql_client(&binary, tool, &opts.config).await?;
    let write_error = |e: std::io::Error| format!("Failed to write the backup file: {e}");

    let destination = if opts.output_path.is_symlink() {
        std::fs::canonicalize(&opts.output_path).map_err(write_error)?
    } else {
        opts.output_path.clone()
    };
    let output = PendingOutput::new(&destination).map_err(write_error)?;
    opts.output_path = output.path().to_path_buf();

    let is_mysql = matches!(tool, BackupTool::MysqlDump | BackupTool::MariaDbDump);
    let mut left_out = Vec::new();
    if is_mysql && opts.mode != BackupMode::DataOnly && opts.tables.is_empty() {
        opts.stored_code = readable_stored_code(&binary, &opts.config, mariadb_client).await?;
        left_out.extend(MYSQL_STORED_CODE);
        left_out.retain(|part| !opts.stored_code.contains(part));
    }
    let (args, env) = build_backup_args(tool, &opts, mariadb_client)?;
    let stdin = backup_stdin(tool, &opts);
    let redirect = (tool == BackupTool::Sqlite3).then(|| opts.output_path.clone());
    let mut outcome = spawn_and_stream(
        binary,
        args,
        env,
        stdin,
        redirect,
        Arc::clone(&sink),
        active,
    )
    .await?;
    // The engines that only speak its protocol have none to lose.
    if matches!(opts.config.driver.as_str(), "mysql" | "mariadb") {
        outcome.left_out = left_out;
    }

    let mut published = Ok(());
    if outcome.success {
        published = async {
            if tool == BackupTool::Sqlite3 && opts.mode == BackupMode::Full {
                ensure_complete_sqlite_dump(output.path()).await?;
            }
            let file = tokio::fs::OpenOptions::new()
                .write(true)
                .open(output.path())
                .await
                .map_err(write_error)?;
            file.sync_all().await.map_err(write_error)?;
            drop(file);
            output.commit().map_err(write_error)
        }
        .await;
    }
    emit_completed(&sink, &outcome, published.is_ok());
    published.map(|()| outcome)
}

pub async fn run_restore(
    binary: PathBuf,
    tool: BackupTool,
    opts: RestoreOptions,
    sink: Arc<dyn EventSink>,
    active: Arc<ActiveBackups>,
) -> Result<BackupJobOutcome, String> {
    ensure_dump(&opts.input_path)?;
    if tool == BackupTool::Sqlite3 {
        ensure_sqlite_dump_can_commit(&opts.input_path).await?;
    }
    let mariadb_client = prepare_mysql_client(&binary, tool, &opts.config).await?;
    let (args, env) = build_restore_args(tool, &opts, mariadb_client)?;
    let stdin = restore_stdin(tool, &opts);
    let outcome =
        spawn_and_stream(binary, args, env, stdin, None, Arc::clone(&sink), active).await?;
    emit_completed(&sink, &outcome, true);
    Ok(outcome)
}

fn emit_completed(sink: &Arc<dyn EventSink>, outcome: &BackupJobOutcome, published: bool) {
    sink.emit(
        &outcome.job_id,
        BackupEvent::Completed {
            success: outcome.success && published,
            code: outcome.exit_code,
        },
    );
}

/// Every tool accepts an empty dump and reports success.
fn ensure_dump(path: &Path) -> Result<(), String> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() > 0 => Ok(()),
        Ok(_) => Err(format!("{FILE_UNREADABLE}: {}", path.display())),
        Err(e) => Err(format!("{FILE_UNREADABLE}: {e}")),
    }
}

/// `sqlite3` exits with 0 when it could not read every row, and says so only at
/// the end of the dump, where it writes `ROLLBACK; -- due to errors`.
async fn ensure_complete_sqlite_dump(path: &Path) -> Result<(), String> {
    let (_, tail) = file_ends(path)
        .await
        .map_err(|e| format!("{INCOMPLETE}: {e}"))?;
    if tail.trim_ascii_end().ends_with(b"COMMIT;") {
        Ok(())
    } else {
        Err(INCOMPLETE.to_string())
    }
}

/// A dump of `sqlite3` that was cut, or that it could not finish, leaves its
/// transaction open or undoes it: nothing is restored, with an exit code of 0.
/// Files written otherwise are taken as they are.
async fn ensure_sqlite_dump_can_commit(path: &Path) -> Result<(), String> {
    let (head, tail) = file_ends(path)
        .await
        .map_err(|e| format!("{FILE_UNREADABLE}: {e}"))?;
    let made_by_sqlite3 = head
        .strip_prefix(b"PRAGMA foreign_keys=OFF;")
        .is_some_and(|rest| rest.trim_ascii_start().starts_with(b"BEGIN TRANSACTION;"));
    if made_by_sqlite3 && !tail.trim_ascii_end().ends_with(b"COMMIT;") {
        return Err(TRUNCATED.to_string());
    }
    Ok(())
}

/// The first and the last bytes of a file.
async fn file_ends(path: &Path) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    let mut file = tokio::fs::File::open(path).await?;
    let length = file.metadata().await?.len();
    let mut head = Vec::new();
    (&mut file).take(64).read_to_end(&mut head).await?;
    file.seek(std::io::SeekFrom::Start(length.saturating_sub(64)))
        .await?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).await?;
    Ok((head, tail))
}

/// The parts of [`MYSQL_STORED_CODE`] that the tool can dump: it stops at the
/// first one that it may not read. One that takes long to tell is asked for.
async fn readable_stored_code(
    binary: &Path,
    config: &ConnectionConfig,
    mariadb_client: bool,
) -> Result<Vec<&'static str>, String> {
    let is_readable = async |part| {
        let (args, env) = build_mysql_part_args(config, mariadb_client, part)?;
        let dump = Command::new(binary)
            .args(args)
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status();
        // The backup itself says why it cannot connect.
        let limit = std::time::Duration::from_secs(20);
        Ok::<_, String>(match tokio::time::timeout(limit, dump).await {
            Ok(status) => status.is_ok_and(|status| status.success()),
            Err(_) => true,
        })
    };
    let [routines, events] = MYSQL_STORED_CODE;
    let (has_routines, has_events) = tokio::try_join!(is_readable(routines), is_readable(events))?;
    let parts = [(routines, has_routines), (events, has_events)];
    Ok(parts
        .into_iter()
        .filter(|(_, readable)| *readable)
        .map(|(part, _)| part)
        .collect())
}

/// Tells MariaDB's client from MySQL's: either can be installed under the same
/// name, and their TLS options are incompatible.
async fn prepare_mysql_client(
    binary: &Path,
    tool: BackupTool,
    config: &ConnectionConfig,
) -> Result<bool, String> {
    if !matches!(
        tool,
        BackupTool::Mysql | BackupTool::MysqlDump | BackupTool::MariaDbDump
    ) {
        return Ok(false);
    }
    let version = Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("Failed to spawn {}: {}", binary.display(), e))?;
    let mariadb_client = String::from_utf8_lossy(&version.stdout).contains("MariaDB");

    // MariaDB's client goes on in plain text when the server has no TLS.
    if mariadb_client
        && tls_mode(config)? == TlsMode::Require
        && !server_offers_tls(&config.host, config.port).await?
    {
        return Err(TLS_NOT_OFFERED.to_string());
    }
    Ok(mariadb_client)
}

/// Reads the greeting a MySQL server sends first and looks for `CLIENT_SSL`.
async fn server_offers_tls(host: &str, port: u16) -> Result<bool, String> {
    const CLIENT_SSL: u16 = 0x0800;
    let greeting = async {
        let mut stream = tokio::net::TcpStream::connect((host, port)).await?;
        let mut header = [0u8; 4];
        stream.read_exact(&mut header).await?;
        let length = u32::from_le_bytes([header[0], header[1], header[2], 0]);
        let mut greeting = vec![0u8; length.min(4096) as usize];
        stream.read_exact(&mut greeting).await?;
        Ok::<_, std::io::Error>(greeting)
    };
    let greeting = tokio::time::timeout(std::time::Duration::from_secs(15), greeting)
        .await
        .map_err(|_| format!("Timed out connecting to {host}:{port}"))?
        .map_err(|e| format!("Failed to connect to {host}:{port}: {e}"))?;

    // Protocol version, zero-terminated server version, thread id (4),
    // scramble (8), filler (1), then the lower half of the capabilities.
    let capabilities = greeting
        .iter()
        .skip(1)
        .position(|byte| *byte == 0)
        .and_then(|end| greeting.get(1 + end + 1 + 13..)?.first_chunk::<2>())
        .map(|bytes| u16::from_le_bytes(*bytes));
    Ok(greeting.first() == Some(&10) && capabilities.is_some_and(|bits| bits & CLIENT_SSL != 0))
}

async fn spawn_and_stream(
    binary: PathBuf,
    args: Vec<String>,
    env: Vec<(String, String)>,
    stdin: ChildStdin,
    redirect_stdout_to: Option<PathBuf>,
    sink: Arc<dyn EventSink>,
    active: Arc<ActiveBackups>,
) -> Result<BackupJobOutcome, String> {
    let job_id = Uuid::new_v4().to_string();

    let mut command = Command::new(&binary);
    // It would win over the host of the connection.
    command.env_remove("PGHOSTADDR");
    command.args(&args);
    command.kill_on_drop(true);

    // They outrank the arguments of the PostgreSQL tools: another server, other
    // TLS settings, or a session that behaves differently.
    for name in ["PGHOSTADDR", "PGSERVICE", "PGOPTIONS"] {
        command.env_remove(name);
    }
    let env_map: HashMap<String, String> = env.into_iter().collect();
    for (key, value) in &env_map {
        command.env(key, value);
    }

    command.stderr(Stdio::piped());

    // Never inherited: a tool that asks for something must fail, not wait.
    command.stdin(match &stdin {
        ChildStdin::Nothing => Stdio::null(),
        ChildStdin::Dump(path) => {
            Stdio::from(std::fs::File::open(path).map_err(|e| format!("{FILE_UNREADABLE}: {e}"))?)
        }
        ChildStdin::Password(_) => Stdio::piped(),
    });

    let stdout_file = match &redirect_stdout_to {
        Some(path) => Some(
            std::fs::File::create(path)
                .map_err(|e| format!("Failed to create output file {:?}: {}", path, e))?,
        ),
        None => None,
    };

    if let Some(file) = stdout_file {
        command.stdout(Stdio::from(file));
    } else {
        command.stdout(Stdio::piped());
    }

    let mut child = command
        .spawn()
        .map_err(|e| format!("Failed to spawn {}: {}", binary.display(), e))?;

    if let (ChildStdin::Password(password), Some(mut pipe)) = (stdin, child.stdin.take()) {
        // A child gone before reading it says why with its exit code.
        let _ = pipe.write_all(format!("{password}\n").as_bytes()).await;
    }

    // Announce the job_id immediately so the frontend can wire a cancel
    // button before any output appears.
    sink.emit(
        &job_id,
        BackupEvent::Started {
            job_id: job_id.clone(),
        },
    );

    let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
    active.register(job_id.clone(), cancel_tx);

    let stdout_handle = if redirect_stdout_to.is_none() {
        child.stdout.take().map(|out| {
            let job_id = job_id.clone();
            let sink = Arc::clone(&sink);
            tokio::spawn(async move {
                stream_pipe(out, &job_id, "stdout", sink.as_ref()).await;
            })
        })
    } else {
        None
    };

    let stderr_handle = child.stderr.take().map(|err| {
        let job_id = job_id.clone();
        let sink = Arc::clone(&sink);
        tokio::spawn(async move {
            stream_pipe(err, &job_id, "stderr", sink.as_ref()).await;
        })
    });

    let cancelled;
    let status = tokio::select! {
        result = child.wait() => {
            cancelled = false;
            result.map_err(|e| format!("Failed to wait on child: {}", e))?
        }
        _ = cancel_rx => {
            cancelled = true;
            // Best-effort kill; if it has already exited we still need to
            // collect its status.
            let _ = child.start_kill();
            child
                .wait()
                .await
                .map_err(|e| format!("Failed to wait on cancelled child: {}", e))?
        }
    };

    active.deregister(&job_id);

    if let Some(handle) = stdout_handle {
        let _ = handle.await;
    }
    if let Some(handle) = stderr_handle {
        let _ = handle.await;
    }

    if cancelled {
        sink.emit(
            &job_id,
            BackupEvent::Log {
                stream: "stderr".to_string(),
                line: "[qoredb] cancelled by user".to_string(),
            },
        );
    }

    let success = !cancelled && status.success();
    let code = status.code();
    Ok(BackupJobOutcome {
        job_id,
        success,
        exit_code: code,
        left_out: Vec::new(),
    })
}

async fn stream_pipe<R>(reader: R, job_id: &str, stream_name: &str, sink: &dyn EventSink)
where
    R: tokio::io::AsyncRead + Unpin,
{
    // Not always UTF-8: a dump in another encoding, a localized Windows. Giving
    // up on the pipe would kill the tool halfway.
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    while matches!(reader.read_until(b'\n', &mut line).await, Ok(read) if read > 0) {
        let text = String::from_utf8_lossy(&line);
        sink.emit(
            job_id,
            BackupEvent::Log {
                stream: stream_name.to_string(),
                line: text.trim_end_matches(['\r', '\n']).to_string(),
            },
        );
        line.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct VecSink(Mutex<Vec<(String, BackupEvent)>>);

    impl EventSink for VecSink {
        fn emit(&self, job_id: &str, event: BackupEvent) {
            self.0.lock().unwrap().push((job_id.into(), event));
        }
    }

    fn new_active() -> Arc<ActiveBackups> {
        Arc::new(ActiveBackups::new())
    }

    fn shell(script: &str) -> (PathBuf, Vec<String>) {
        let (program, flag) = if cfg!(windows) {
            ("cmd", "/C")
        } else {
            ("/bin/sh", "-c")
        };
        (PathBuf::from(program), vec![flag.into(), script.into()])
    }

    #[tokio::test]
    async fn output_in_another_encoding_is_read_to_the_end() {
        let sink = VecSink(Mutex::new(Vec::new()));
        stream_pipe(&b"caf\xe9\r\nnext\nlast"[..], "job", "stdout", &sink).await;
        let events = sink.0.into_inner().unwrap();
        let lines: Vec<_> = events
            .iter()
            .map(|(_, event)| match event {
                BackupEvent::Log { line, .. } => line.as_str(),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(lines, ["caf\u{fffd}", "next", "last"]);
    }

    #[tokio::test]
    async fn a_cut_sqlite_dump_is_not_restored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dump.sql");
        let start = "PRAGMA foreign_keys=OFF;\nBEGIN TRANSACTION;\nCREATE TABLE t (a);\n";
        for (content, accepted) in [
            (format!("{start}COMMIT;\n"), true),
            (start.to_string(), false),
            (format!("{start}ROLLBACK; -- due to errors\n"), false),
            ("CREATE TABLE t (a);".to_string(), true),
        ] {
            std::fs::write(&path, &content).unwrap();
            let result = ensure_sqlite_dump_can_commit(&path).await;
            assert_eq!(result.is_ok(), accepted, "{content}");
        }
    }

    #[tokio::test]
    async fn nonzero_exit_reported() {
        let (program, args) = shell("exit 7");
        let sink: Arc<dyn EventSink> = Arc::new(VecSink(Mutex::new(Vec::new())));
        let outcome = spawn_and_stream(
            program,
            args,
            Vec::new(),
            ChildStdin::Nothing,
            None,
            sink,
            new_active(),
        )
        .await
        .unwrap();

        assert!(!outcome.success);
        assert_eq!(outcome.exit_code, Some(7));
    }

    #[tokio::test]
    async fn missing_binary_returns_error() {
        let sink: Arc<dyn EventSink> = Arc::new(VecSink(Mutex::new(Vec::new())));
        let err = spawn_and_stream(
            PathBuf::from("/nonexistent/qoredb-fake-binary"),
            Vec::new(),
            Vec::new(),
            ChildStdin::Nothing,
            None,
            sink,
            new_active(),
        )
        .await
        .unwrap_err();
        assert!(err.contains("Failed to spawn"));
    }

    #[tokio::test]
    async fn echo_stdout_emits_lines() {
        let (program, args) = shell(if cfg!(windows) {
            "echo hello&echo world"
        } else {
            "echo hello; echo world"
        });
        let inner = Arc::new(VecSink(Mutex::new(Vec::new())));
        let sink: Arc<dyn EventSink> = inner.clone();
        let outcome = spawn_and_stream(
            program,
            args,
            Vec::new(),
            ChildStdin::Nothing,
            None,
            sink,
            new_active(),
        )
        .await
        .unwrap();

        assert!(outcome.success);
        let events = inner.0.lock().unwrap();
        let logs: Vec<&str> = events
            .iter()
            .filter_map(|(_, e)| match e {
                BackupEvent::Log { line, stream, .. } if stream == "stdout" => Some(line.as_str()),
                _ => None,
            })
            .collect();
        assert!(logs.contains(&"hello"));
        assert!(logs.contains(&"world"));
    }

    #[tokio::test]
    async fn cancel_kills_running_job() {
        let inner = Arc::new(VecSink(Mutex::new(Vec::new())));
        let sink: Arc<dyn EventSink> = inner.clone();
        let active = new_active();

        // Long-running command we'll kill mid-flight.
        // Not through a shell: killing it would leave its child holding the pipes.
        let (program, args) = if cfg!(windows) {
            ("ping", &["-n", "30", "127.0.0.1"][..])
        } else {
            ("sleep", &["30"][..])
        };
        let program = PathBuf::from(program);
        let args = args.iter().map(|arg| arg.to_string()).collect();
        let active_for_cancel = Arc::clone(&active);
        let job = tokio::spawn(async move {
            spawn_and_stream(
                program,
                args,
                Vec::new(),
                ChildStdin::Nothing,
                None,
                sink,
                active_for_cancel,
            )
            .await
        });

        // Wait for the job to register itself.
        for _ in 0..50 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let job_ids: Vec<String> = inner
                .0
                .lock()
                .unwrap()
                .iter()
                .filter_map(|(_, e)| match e {
                    BackupEvent::Started { job_id } => Some(job_id.clone()),
                    _ => None,
                })
                .collect();
            if let Some(id) = job_ids.first() {
                assert!(active.cancel(id));
                break;
            }
        }

        let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), job)
            .await
            .expect("the job outlived its cancellation")
            .unwrap()
            .unwrap();
        assert!(!outcome.success);
    }

    async fn fake_mysql_server(capabilities: u16) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut payload = vec![10];
            payload.extend(b"8.0.46\0");
            payload.extend([1; 13]);
            payload.extend(capabilities.to_le_bytes());
            let mut packet = vec![payload.len() as u8, 0, 0, 0];
            packet.extend(payload);
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = stream.write_all(&packet).await;
            }
        });
        port
    }

    #[tokio::test]
    async fn reads_whether_a_mysql_server_offers_tls() {
        for (capabilities, expected) in [(0x0800, true), (0xffff, true), (0xf7ff, false)] {
            let port = fake_mysql_server(capabilities).await;
            assert_eq!(
                server_offers_tls("127.0.0.1", port).await.unwrap(),
                expected
            );
        }
    }

    #[tokio::test]
    async fn a_sqlite_dump_with_errors_is_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sql");
        std::fs::write(&path, format!("{}\nCOMMIT;\r\n", "x".repeat(100))).unwrap();
        assert!(ensure_complete_sqlite_dump(&path).await.is_ok());
        std::fs::write(&path, "BEGIN TRANSACTION;\nROLLBACK; -- due to errors\n").unwrap();
        assert!(ensure_complete_sqlite_dump(&path).await.is_err());
        std::fs::write(&path, "").unwrap();
        assert!(ensure_complete_sqlite_dump(&path).await.is_err());
    }

    // Stand-ins for the tools: shell scripts, hence Unix only.
    #[cfg(unix)]
    mod fake_tool {
        use super::*;
        use crate::backup::args::BackupFormat;

        fn tool(dir: &Path, body: &str) -> PathBuf {
            let path = dir.join("fake-tool");
            let script = format!(
                "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo 'fake Ver 8.0'; exit 0; }}\n{body}\n"
            );
            // Written by a child: a test forking meanwhile would inherit our
            // writable handle and make the script impossible to run.
            let written = std::process::Command::new("/bin/sh")
                .args(["-c", r#"printf %s "$1" > "$2" && chmod 700 "$2""#, "sh"])
                .arg(script)
                .arg(&path)
                .status();
            assert!(written.unwrap().success());
            path
        }

        fn config(driver: &str) -> ConnectionConfig {
            ConnectionConfig {
                driver: driver.into(),
                host: "db.example".into(),
                password: "hunter2".into(),
                database: Some("shop".into()),
                ..Default::default()
            }
        }

        fn sink() -> Arc<dyn EventSink> {
            Arc::new(VecSink(Mutex::new(Vec::new())))
        }

        async fn restore(binary: PathBuf, input: &Path) -> Result<BackupJobOutcome, String> {
            let opts = RestoreOptions {
                config: config("mysql"),
                input_path: input.to_path_buf(),
                format: BackupFormat::Sql,
            };
            run_restore(binary, BackupTool::Mysql, opts, sink(), new_active()).await
        }

        async fn backup(binary: PathBuf, output: &Path) -> Result<BackupJobOutcome, String> {
            let opts = BackupOptions {
                config: config("mysql"),
                mode: BackupMode::Full,
                format: BackupFormat::Sql,
                tables: Vec::new(),
                stored_code: Vec::new(),
                output_path: output.to_path_buf(),
            };
            run_backup(binary, BackupTool::MysqlDump, opts, sink(), new_active()).await
        }

        #[tokio::test]
        async fn a_mysql_restore_feeds_the_whole_dump_to_the_client() {
            let dir = tempfile::tempdir().unwrap();
            let dump = dir.path().join("dump.sql");
            // Larger than any pipe buffer.
            std::fs::write(&dump, "INSERT INTO t VALUES (1);\n".repeat(40_000)).unwrap();
            let received = dir.path().join("received");
            let binary = tool(dir.path(), &format!("cat > '{}'", received.display()));

            assert!(restore(binary, &dump).await.unwrap().success);
            assert_eq!(
                std::fs::read(&dump).unwrap(),
                std::fs::read(&received).unwrap()
            );
        }

        #[tokio::test]
        async fn a_client_that_leaves_early_reports_its_own_exit_code() {
            let dir = tempfile::tempdir().unwrap();
            let dump = dir.path().join("dump.sql");
            std::fs::write(&dump, "SELECT 1;\n".repeat(100_000)).unwrap();
            let binary = tool(dir.path(), "read line; exit 3");

            let outcome = restore(binary, &dump).await.unwrap();
            assert!(!outcome.success);
            assert_eq!(outcome.exit_code, Some(3));
        }

        #[tokio::test]
        async fn an_empty_dump_is_not_a_successful_restore() {
            let dir = tempfile::tempdir().unwrap();
            let dump = dir.path().join("dump.sql");
            std::fs::write(&dump, "").unwrap();
            let binary = tool(dir.path(), "exit 0");
            assert!(
                restore(binary, &dump)
                    .await
                    .unwrap_err()
                    .starts_with(FILE_UNREADABLE)
            );
        }

        #[tokio::test]
        async fn a_failed_dump_keeps_the_previous_backup() {
            let dir = tempfile::tempdir().unwrap();
            let output = dir.path().join("shop.sql");
            std::fs::write(&output, "previous").unwrap();
            let write = "for a; do case $a in --result-file=*) echo new > \"${a#*=}\";; esac; done";
            let names = || std::fs::read_dir(dir.path()).unwrap().count();

            let binary = tool(dir.path(), &format!("{write}; exit 2"));
            assert!(!backup(binary, &output).await.unwrap().success);
            assert_eq!(std::fs::read_to_string(&output).unwrap(), "previous");
            assert_eq!(names(), 2, "a partial file was left behind");

            let binary = tool(dir.path(), write);
            assert!(backup(binary, &output).await.unwrap().success);
            assert_eq!(std::fs::read_to_string(&output).unwrap(), "new\n");
            assert_eq!(names(), 2, "a partial file was left behind");
        }
    }
}
