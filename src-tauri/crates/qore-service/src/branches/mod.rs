// SPDX-License-Identifier: Apache-2.0

//! Local branches: masked copies of a SQLite or DuckDB database that a user
//! changes freely, then compares with their origin.

mod changes;
mod plan;
mod return_rows;
mod return_script;
mod rules;
mod schema;
mod store;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use qore_core::branch::{
    BranchEngine, BranchTable, CopyObserver, CopyRequest, MaskStrategy, UNTOUCHED_FILE_OPTION,
};
use qore_core::masking::ConnectionMasking;
use qore_core::substitution::Substitution;
use qore_core::types::{ConnectionConfig, TableSchema};
use qore_drivers::session_manager::{FileSession, SessionManager};
use rand_core::{OsRng, RngCore};

use crate::error::ServiceError;
use crate::vault::credentials::{Environment, SavedConnection};

pub use changes::{
    BranchChanges, Conflict, KeylessReason, RowsPage, SourceState, TableChanges, TableStatus,
    list_table_changes, summarize_changes,
};
pub use plan::{BranchPlan, MaskGroup, MaskProblem, MaskReason, PlannedColumn};
pub use return_script::{BranchReturn, ExclusionReason, TableExclusion, write_return};
pub use rules::MaskRule;
pub use schema::compare_branch_schema;
pub use store::{BranchRecord, BranchSource, BranchStore, ColumnRef};

use plan::PlanError;

/// Branches that the free version keeps at once.
pub const FREE_BRANCHES: usize = 1;
const MAX_NAME: usize = 80;
const CONNECTION_PREFIX: &str = "branch_";
/// Kept free on the disk, beyond the branch itself.
const SPARE_SPACE: u64 = 64 * 1024 * 1024;

/// An error that the interface has a message for.
fn code(code: &str) -> ServiceError {
    ServiceError::Message(code.to_string())
}

/// A branch is opened as a connection that no file holds.
pub fn connection_id(branch_id: &str) -> String {
    format!("{CONNECTION_PREFIX}{branch_id}")
}

pub fn branch_of_connection(connection_id: &str) -> Option<&str> {
    connection_id
        .strip_prefix(CONNECTION_PREFIX)
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
}

/// The connection of a branch. Its values are already masked, or were left on
/// purpose: the rules of the source have nothing more to hide.
pub fn as_connection(store: &BranchStore, record: &BranchRecord) -> SavedConnection {
    SavedConnection {
        id: connection_id(&record.id),
        name: record.name.clone(),
        driver: record.driver.clone(),
        environment: Environment::Development,
        read_only: false,
        expose_to_agents: false,
        allow_cli_migrations: false,
        host: store.work_path(record).to_string_lossy().into_owned(),
        port: 0,
        username: String::new(),
        database: None,
        ssl: false,
        ssl_mode: None,
        pool_max_connections: None,
        pool_min_connections: None,
        pool_acquire_timeout_secs: None,
        ssh_tunnel: None,
        proxy: None,
        mssql_auth: None,
        clickhouse_cluster: None,
        search_auth_mode: None,
        ssl_ca_cert: None,
        ssl_client_cert: None,
        ssl_client_key: None,
        options: HashMap::new(),
        masking: ConnectionMasking::default(),
        project_id: record.source.workspace_id.clone(),
    }
}

/// Reads the file of a connection without writing to it.
fn untouched(config: &ConnectionConfig) -> ConnectionConfig {
    let mut config = config.clone();
    config.read_only = true;
    config
        .options
        .insert(UNTOUCHED_FILE_OPTION.to_string(), "1".to_string());
    config
}

fn file_config(driver: &str, path: &Path) -> ConnectionConfig {
    ConnectionConfig {
        driver: driver.to_string(),
        host: path.to_string_lossy().into_owned(),
        ..Default::default()
    }
}

fn engine(file: &FileSession) -> Result<&dyn BranchEngine, ServiceError> {
    file.driver
        .branches()
        .ok_or_else(|| code("branch_unsupported"))
}

pub fn supports_branches(sessions: &SessionManager, driver: &str) -> bool {
    sessions
        .driver(driver)
        .is_some_and(|driver| driver.branches().is_some())
}

async fn describe(file: &FileSession) -> Result<Vec<(BranchTable, TableSchema)>, ServiceError> {
    let mut described = Vec::new();
    for table in engine(file)?.list_tables(file.session).await? {
        let schema = file
            .driver
            .describe_table(file.session, &table.namespace, &table.table.name)
            .await?;
        described.push((table, schema));
    }
    Ok(described)
}

/// What the user decides about the masks.
#[derive(Debug, Clone, Default)]
pub struct MaskChoices {
    /// Groups left as in the source.
    pub lifted: Vec<String>,
    pub rules: Vec<MaskRule>,
}

pub struct SourceDatabase {
    pub config: ConnectionConfig,
    pub masking: ConnectionMasking,
}

async fn plan_of(
    file: &FileSession,
    source: &SourceDatabase,
    choices: &MaskChoices,
) -> Result<BranchPlan, ServiceError> {
    let tables = describe(file).await?;
    plan::plan(
        engine(file)?,
        &tables,
        &source.masking,
        &choices.lifted,
        &choices.rules,
    )
    .map_err(|error| match error {
        PlanError::UnknownGroup => code("branch_plan_changed"),
        PlanError::Required => code("branch_mask_required"),
    })
}

/// Checks that the connection is a database file, before anything is opened: a
/// missing file would otherwise be created.
fn source_file(source: &SourceDatabase) -> Result<&Path, ServiceError> {
    let path = Path::new(&source.config.host);
    match path.is_file() {
        true => Ok(path),
        false => Err(code("branch_source_missing")),
    }
}

async fn open_source(
    sessions: &SessionManager,
    source: &SourceDatabase,
) -> Result<FileSession, ServiceError> {
    if !supports_branches(sessions, &source.config.driver) {
        return Err(code("branch_unsupported"));
    }
    source_file(source)?;
    Ok(sessions.open_file(&untouched(&source.config)).await?)
}

/// What a branch of that connection would mask.
pub async fn preview(
    sessions: &SessionManager,
    source: &SourceDatabase,
    choices: &MaskChoices,
) -> Result<BranchPlan, ServiceError> {
    let file = open_source(sessions, source).await?;
    let plan = plan_of(&file, source, choices).await;
    file.close().await;
    plan
}

pub struct NewBranch {
    pub name: String,
    pub origin: BranchSource,
    pub source: SourceDatabase,
    pub choices: MaskChoices,
    pub expires_at: Option<DateTime<Utc>>,
    /// Branches that may exist once this one does, `None` for no limit.
    pub limit: Option<usize>,
}

fn checked_name(name: &str) -> Result<String, ServiceError> {
    let name = name.trim();
    let is_valid =
        !name.is_empty() && name.chars().count() <= MAX_NAME && !name.chars().any(char::is_control);
    match is_valid {
        true => Ok(name.to_string()),
        false => Err(code("branch_name_invalid")),
    }
}

pub async fn create(
    store: &Arc<BranchStore>,
    sessions: &SessionManager,
    new: NewBranch,
    observer: Arc<dyn CopyObserver>,
) -> Result<BranchRecord, ServiceError> {
    let name = checked_name(&new.name)?;
    let path = source_file(&new.source)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| code("branch_source_missing"))?
        .to_string();
    // The log of a database holds what its file does not have yet.
    let size: u64 = [String::new(), "-wal".into(), ".wal".into()]
        .iter()
        .filter_map(|suffix| std::fs::metadata(format!("{}{suffix}", path.display())).ok())
        .map(|metadata| metadata.len())
        .sum();

    let staging = store
        .stage(&file_name)?
        .ok_or_else(|| code("branch_creation_running"))?;
    // Nobody else creates one until `staging` is gone.
    let existing = store.list()?;
    if new.limit.is_some_and(|limit| existing.len() >= limit) {
        return Err(code("branch_limit_reached"));
    }
    if existing.iter().any(|branch| {
        branch.source.connection_id == new.origin.connection_id
            && branch.name.to_lowercase() == name.to_lowercase()
    }) {
        return Err(code("branch_name_taken"));
    }
    if staging.available_space()? < size.saturating_mul(2).saturating_add(SPARE_SPACE) {
        return Err(code("branch_disk_full"));
    }

    let file = open_source(sessions, &new.source).await?;
    let copied = async {
        let plan = plan_of(&file, &new.source, &new.choices).await?;
        if plan.is_blocked() {
            return Err(code("branch_plan_blocked"));
        }
        let masks = plan.masks();
        let mut key = [0u8; 32];
        OsRng.fill_bytes(&mut key);
        let substitution = Substitution::new(key);
        if masks
            .iter()
            .any(|mask| mask.strategy == MaskStrategy::Substitute)
        {
            staging.set_key(&substitution)?;
        }
        let request = CopyRequest {
            target: staging.target(),
            masks: masks.clone(),
            substitution,
        };
        let report = engine(&file)?
            .copy_database(file.session, request, observer)
            .await?;
        Ok((plan, masks, report))
    }
    .await;
    file.close().await;
    let (plan, masks, report) = copied?;

    let record = BranchRecord {
        format: 0,
        id: String::new(),
        name,
        driver: new.source.config.driver.clone(),
        source: new.origin,
        created_at: Utc::now(),
        expires_at: new.expires_at,
        file_name: String::new(),
        masks,
        lifted: plan
            .groups
            .into_iter()
            .filter(|group| group.is_lifted)
            .flat_map(|group| group.columns)
            .map(|column| ColumnRef {
                table: column.table,
                column: column.column,
            })
            .collect(),
        emptied: report
            .nulled
            .into_iter()
            .map(|(table, column)| ColumnRef { table, column })
            .collect(),
        skipped: report.skipped,
    };
    tokio::task::spawn_blocking(move || staging.publish(record))
        .await
        .map_err(|error| ServiceError::Message(error.to_string()))?
}

/// The configuration that opens a branch, for as long as the guard of
/// [`BranchStore::enter`] is held.
pub fn resolve(
    store: &BranchStore,
    id: &str,
    workspace_id: &str,
) -> Result<(BranchRecord, ConnectionConfig), ServiceError> {
    let record = store.get(id)?;
    if record.source.workspace_id != workspace_id {
        return Err(code("branch_not_found"));
    }
    let config = file_config(&record.driver, &store.work_path(&record));
    if !Path::new(&config.host).is_file() {
        return Err(code("branch_unreadable"));
    }
    Ok((record, config))
}

/// Puts a branch back as it was created. Its sessions are closed.
pub async fn reset(
    store: &Arc<BranchStore>,
    sessions: &SessionManager,
    id: &str,
    workspace_id: &str,
) -> Result<(), ServiceError> {
    let _guard = store.enter(id).await;
    let (record, _) = resolve(store, id, workspace_id)?;
    close_sessions(sessions, id).await?;
    let store = Arc::clone(store);
    tokio::task::spawn_blocking(move || store.reset(&record))
        .await
        .map_err(|error| ServiceError::Message(error.to_string()))?
}

/// Its sessions are closed.
pub async fn delete(
    store: &Arc<BranchStore>,
    sessions: &SessionManager,
    id: &str,
    workspace_id: &str,
) -> Result<(), ServiceError> {
    let _guard = store.enter(id).await;
    let record = store.get(id)?;
    if record.source.workspace_id != workspace_id {
        return Err(code("branch_not_found"));
    }
    close_sessions(sessions, id).await?;
    let store = Arc::clone(store);
    tokio::task::spawn_blocking(move || store.delete(&record.id))
        .await
        .map_err(|error| ServiceError::Message(error.to_string()))?
}

/// Deletes every branch, whatever its workspace, even unreadable ones.
pub async fn delete_all(
    store: &Arc<BranchStore>,
    sessions: &SessionManager,
) -> Result<(), ServiceError> {
    for id in store.ids()? {
        let _guard = store.enter(&id).await;
        close_sessions(sessions, &id).await?;
        let store = Arc::clone(store);
        tokio::task::spawn_blocking(move || store.delete(&id))
            .await
            .map_err(|error| ServiceError::Message(error.to_string()))??;
    }
    Ok(())
}

async fn close_sessions(sessions: &SessionManager, id: &str) -> Result<(), ServiceError> {
    for session in sessions.sessions_of_connection(&connection_id(id)).await {
        sessions.disconnect(session).await?;
    }
    Ok(())
}

#[cfg(all(test, feature = "driver-sqlite", feature = "driver-duckdb"))]
mod tests;
