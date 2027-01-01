// SPDX-License-Identifier: Apache-2.0

//! Files of the branches. The directory of a branch is its only record: it
//! appears in one rename once complete, and disappears in one as well.
//!
//! ```text
//! branches/<id>/branch.json
//! branches/<id>/witness/<file>   as created, never written again
//! branches/<id>/work/<file>      the branch itself
//! ```

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use qore_core::branch::{ColumnMask, SkippedObject, TableRef};
use qore_core::substitution::Substitution;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, OwnedMutexGuard};

use super::code;
use crate::error::ServiceError;
use crate::vault::backend::{CredentialError, CredentialProvider};

const FORMAT: u32 = 1;
const RECORD: &str = "branch.json";
const WITNESS: &str = "witness";
const WORK: &str = "work";
const NEXT: &str = "next";
const NEXT_PARTIAL: &str = "next.partial";
const PREVIOUS: &str = "previous";
const LOCK: &str = ".lock";
const CREATING: &str = ".creating-";
const DELETING: &str = ".deleting-";
const KEYRING_SERVICE: &str = "qoredb_branches";
/// An antivirus or a query that ends holds a file for a moment on Windows.
const ATTEMPTS: u32 = 20;
const ATTEMPT_DELAY: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchSource {
    pub workspace_id: String,
    pub connection_id: String,
    pub connection_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnRef {
    pub table: TableRef,
    pub column: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchRecord {
    pub format: u32,
    pub id: String,
    pub name: String,
    pub driver: String,
    pub source: BranchSource,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    /// Same name as the source: some views hold it.
    pub file_name: String,
    #[serde(default)]
    pub masks: Vec<ColumnMask>,
    /// Sensitive columns that the user chose to keep.
    #[serde(default)]
    pub lifted: Vec<ColumnRef>,
    /// Masked columns that are empty because no substitute was accepted.
    #[serde(default)]
    pub emptied: Vec<ColumnRef>,
    #[serde(default)]
    pub skipped: Vec<SkippedObject>,
}

fn io_failed(error: io::Error) -> ServiceError {
    match error.kind() {
        io::ErrorKind::StorageFull => code("branch_disk_full"),
        _ => ServiceError::Message(format!("The files of the branch: {error}")),
    }
}

fn patiently(mut work: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    for _ in 1..ATTEMPTS {
        match work() {
            Err(error)
                if cfg!(windows)
                    && matches!(
                        error.kind(),
                        io::ErrorKind::PermissionDenied | io::ErrorKind::ResourceBusy
                    ) =>
            {
                std::thread::sleep(ATTEMPT_DELAY);
            }
            result => return result,
        }
    }
    work()
}

fn remove_dir(path: &Path) -> io::Result<()> {
    patiently(|| match fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    })
}

/// Its content only.
fn empty_dir(path: &Path, keep: Option<&str>) -> io::Result<()> {
    let entries = match fs::read_dir(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        if keep.is_some_and(|name| entry.file_name() == name) {
            continue;
        }
        if entry.file_type()?.is_dir() {
            remove_dir(&entry.path())?;
        } else {
            patiently(|| fs::remove_file(entry.path()))?;
        }
    }
    Ok(())
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn copy_synced(from: &Path, to: &Path) -> io::Result<()> {
    fs::copy(from, to)?;
    sync(to)
}

fn sync(path: &Path) -> io::Result<()> {
    fs::OpenOptions::new().write(true).open(path)?.sync_all()
}

fn size_of(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.metadata() {
            Ok(metadata) if metadata.is_dir() => size_of(&entry.path()),
            Ok(metadata) => metadata.len(),
            Err(_) => 0,
        })
        .sum()
}

pub struct BranchStore {
    root: PathBuf,
    provider: Box<dyn CredentialProvider>,
    /// Operations on the files of one branch follow one another.
    gates: parking_lot::Mutex<std::collections::HashMap<String, Arc<Mutex<()>>>>,
}

impl BranchStore {
    pub fn new(root: PathBuf, provider: Box<dyn CredentialProvider>) -> Self {
        Self {
            root,
            provider,
            gates: Default::default(),
        }
    }

    /// An identifier comes from the interface, and becomes a path.
    fn dir(&self, id: &str) -> Result<PathBuf, ServiceError> {
        match uuid::Uuid::parse_str(id) {
            Ok(parsed) if parsed.simple().to_string() == id => Ok(self.root.join(id)),
            _ => Err(code("branch_not_found")),
        }
    }

    pub fn witness_path(&self, record: &BranchRecord) -> PathBuf {
        self.root
            .join(&record.id)
            .join(WITNESS)
            .join(&record.file_name)
    }

    pub fn work_path(&self, record: &BranchRecord) -> PathBuf {
        self.root
            .join(&record.id)
            .join(WORK)
            .join(&record.file_name)
    }

    pub fn size(&self, id: &str) -> u64 {
        self.dir(id).map(|dir| size_of(&dir)).unwrap_or_default()
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub async fn enter(&self, id: &str) -> OwnedMutexGuard<()> {
        let gate = {
            let mut gates = self.gates.lock();
            gates.retain(|_, gate| Arc::strong_count(gate) > 1);
            Arc::clone(gates.entry(id.to_string()).or_default())
        };
        gate.lock_owned().await
    }

    /// Held for a whole creation, by this process or another: what lies in a
    /// staging directory while nobody holds it was abandoned.
    fn lock(&self) -> Result<Option<File>, ServiceError> {
        create_private_dir(&self.root).map_err(io_failed)?;
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join(LOCK))
            .map_err(io_failed)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(io_failed(error)),
        }
    }

    fn sweep(&self, _lock: &File) {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name
                .strip_prefix(CREATING)
                .or_else(|| name.strip_prefix(DELETING))
            else {
                continue;
            };
            self.discard(id, &entry.path());
        }
    }

    /// The data goes first, whatever becomes of the key: the keychain may refuse
    /// for good. The directory, empty, remembers a key still to delete.
    fn discard(&self, id: &str, dir: &Path) {
        if let Err(error) = empty_dir(dir, None) {
            tracing::warn!(%error, "The files of a deleted branch remain for now");
        }
        match self.delete_key(id) {
            Ok(()) => {
                if let Err(error) = remove_dir(dir) {
                    tracing::warn!(%error, "The directory of a deleted branch remains for now");
                }
            }
            Err(error) => {
                tracing::warn!(%error, "The key of a deleted branch remains for now");
            }
        }
    }

    fn read(&self, id: &str) -> Result<BranchRecord, ServiceError> {
        let dir = self.dir(id)?;
        let content = match fs::read(dir.join(RECORD)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(code("branch_not_found"));
            }
            content => content.map_err(io_failed)?,
        };
        let record: BranchRecord =
            serde_json::from_slice(&content).map_err(|_| code("branch_unreadable"))?;
        // Its name becomes a path.
        let is_plain = Path::new(&record.file_name)
            .file_name()
            .is_some_and(|name| name == record.file_name.as_str());
        if record.format > FORMAT || record.id != id || !is_plain {
            return Err(code("branch_unreadable"));
        }
        Ok(record)
    }

    /// Once what was abandoned is removed.
    pub fn ids(&self) -> Result<Vec<String>, ServiceError> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        if let Some(lock) = self.lock()? {
            self.sweep(&lock);
        }
        Ok(fs::read_dir(&self.root)
            .map_err(io_failed)?
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| self.dir(name).is_ok())
            .collect())
    }

    /// Every branch, oldest first.
    pub fn list(&self) -> Result<Vec<BranchRecord>, ServiceError> {
        let mut records = Vec::new();
        for id in self.ids()? {
            match self.read(&id) {
                Ok(record) => records.push(record),
                Err(error) => {
                    tracing::warn!(%id, error = %error.sanitized(), "Unreadable branch");
                }
            }
        }
        records
            .sort_by(|left, right| (left.created_at, &left.id).cmp(&(right.created_at, &right.id)));
        Ok(records)
    }

    /// The caller holds [`enter`](Self::enter).
    pub fn get(&self, id: &str) -> Result<BranchRecord, ServiceError> {
        let record = self.read(id)?;
        self.finish_reset(id)?;
        Ok(record)
    }

    pub fn key(&self, id: &str) -> Result<Substitution, ServiceError> {
        let text = self
            .provider
            .get_password(KEYRING_SERVICE, id)
            .map_err(|_| code("branch_key_missing"))?;
        Substitution::from_hex(&text).ok_or_else(|| code("branch_key_missing"))
    }

    fn delete_key(&self, id: &str) -> Result<(), CredentialError> {
        match self.provider.delete_credential(KEYRING_SERVICE, id) {
            Err(CredentialError::NotFound) => Ok(()),
            result => result,
        }
    }

    /// Starts a creation. `None` when another one is running.
    pub fn stage(self: &Arc<Self>, file_name: &str) -> Result<Option<Staging>, ServiceError> {
        // A list that cleans up holds the lock for a moment.
        let mut lock = self.lock()?;
        for _ in 0..5 {
            if lock.is_some() {
                break;
            }
            std::thread::sleep(ATTEMPT_DELAY);
            lock = self.lock()?;
        }
        let Some(lock) = lock else {
            return Ok(None);
        };
        self.sweep(&lock);
        let id = uuid::Uuid::new_v4().simple().to_string();
        let staging = Staging {
            store: Arc::clone(self),
            dir: self.root.join(format!("{CREATING}{id}")),
            id,
            file_name: file_name.to_string(),
            is_published: false,
            _lock: lock,
        };
        create_private_dir(&staging.dir.join(WORK)).map_err(io_failed)?;
        create_private_dir(&staging.dir.join(WITNESS)).map_err(io_failed)?;
        Ok(Some(staging))
    }

    /// Puts the branch back as it was created. No session may be open on it.
    pub fn reset(&self, record: &BranchRecord) -> Result<(), ServiceError> {
        let dir = self.dir(&record.id)?;
        let partial = dir.join(NEXT_PARTIAL);
        let prepared = remove_dir(&partial)
            .and_then(|()| create_private_dir(&partial))
            .and_then(|()| {
                copy_synced(&self.witness_path(record), &partial.join(&record.file_name))
            })
            .and_then(|()| patiently(|| fs::rename(&partial, dir.join(NEXT))));
        if let Err(error) = prepared {
            let _ = remove_dir(&partial);
            return Err(io_failed(error));
        }
        let finished = self.finish_reset(&record.id);
        if finished.is_err() && dir.join(WORK).exists() {
            // Refused: it must not happen on its own later.
            let _ = remove_dir(&dir.join(NEXT));
        }
        finished
    }

    fn finish_reset(&self, id: &str) -> Result<(), ServiceError> {
        let dir = self.dir(id)?;
        let (next, work, previous) = (dir.join(NEXT), dir.join(WORK), dir.join(PREVIOUS));
        if next.exists() {
            remove_dir(&previous).map_err(io_failed)?;
            if work.exists() {
                patiently(|| fs::rename(&work, &previous)).map_err(|_| code("branch_busy"))?;
            }
            patiently(|| fs::rename(&next, &work)).map_err(io_failed)?;
        }
        if previous.exists() {
            let _ = remove_dir(&previous);
        }
        Ok(())
    }

    /// No session may be open on it.
    pub fn delete(&self, id: &str) -> Result<(), ServiceError> {
        let dir = self.dir(id)?;
        if !dir.exists() {
            return Err(code("branch_not_found"));
        }
        let deleting = self.root.join(format!("{DELETING}{id}"));
        patiently(|| fs::rename(&dir, &deleting)).map_err(|_| code("branch_busy"))?;
        // From here it no longer exists; what remains is removed later.
        self.discard(id, &deleting);
        Ok(())
    }
}

/// A branch being created: dropped before its publication, it leaves nothing.
pub struct Staging {
    store: Arc<BranchStore>,
    dir: PathBuf,
    pub id: String,
    file_name: String,
    is_published: bool,
    _lock: File,
}

impl Staging {
    /// Where the copy goes. The file does not exist.
    pub fn target(&self) -> PathBuf {
        self.dir.join(WORK).join(&self.file_name)
    }

    pub fn available_space(&self) -> Result<u64, ServiceError> {
        fs4::available_space(&self.dir).map_err(io_failed)
    }

    pub fn set_key(&self, substitution: &Substitution) -> Result<(), ServiceError> {
        self.store
            .provider
            .set_password(KEYRING_SERVICE, &self.id, &substitution.to_hex())
            .map_err(|error| {
                tracing::warn!(error = %error.sanitized_message(), "Keyring refused a branch key");
                code("branch_keyring")
            })
    }

    pub fn publish(mut self, mut record: BranchRecord) -> Result<BranchRecord, ServiceError> {
        record.format = FORMAT;
        record.id = self.id.clone();
        record.file_name = self.file_name.clone();
        let work = self.target();
        empty_dir(&self.dir.join(WORK), Some(&self.file_name))
            .and_then(|()| sync(&work))
            .and_then(|()| copy_synced(&work, &self.dir.join(WITNESS).join(&self.file_name)))
            .map_err(io_failed)?;
        let content = serde_json::to_vec_pretty(&record)
            .map_err(|error| ServiceError::Message(error.to_string()))?;
        crate::paths::atomic_write(&self.dir.join(RECORD), &content).map_err(io_failed)?;
        patiently(|| fs::rename(&self.dir, self.store.root.join(&self.id))).map_err(io_failed)?;
        self.is_published = true;
        Ok(record)
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if self.is_published {
            return;
        }
        // The next sweep does what remains.
        self.store.discard(&self.id, &self.dir);
    }
}
