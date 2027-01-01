// SPDX-License-Identifier: Apache-2.0

//! Commands for the local branches of a database file.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{Duration, Utc};
use qore_core::branch::{CopyObserver, CopyProgress, TableRef};
use qore_drivers::session_manager::SessionManager;
use qore_service::branches::{
    self, BranchChanges, BranchPlan, BranchRecord, BranchReturn, BranchSource, BranchStore,
    FREE_BRANCHES, MaskChoices, MaskRule, NewBranch, RowsPage, SourceDatabase,
};
use qore_service::schema_diff::SchemaDelta;
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tauri::{AppHandle, State};
use tokio::sync::OwnedMutexGuard;

use super::connection::resolve_saved_connection;
use super::data_generator::license_allows_pro;
use super::vault::get_workspace_context;
use super::workspace::SharedWorkspaceManager;
use crate::SharedState;
use crate::vault::credentials::SavedConnection;

const PRO_REQUIRED: &str = "branch_pro_required";
const MAX_DAYS: u32 = 3650;

/// The creation that runs, which may be asked to stop.
#[derive(Default)]
pub struct BranchCreation(parking_lot::Mutex<Option<Arc<AtomicBool>>>);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchInfo {
    #[serde(flatten)]
    record: BranchRecord,
    connection: SavedConnection,
    size: u64,
    is_expired: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MaskInput {
    lifted: Vec<String>,
    rules: Vec<MaskRule>,
}

impl From<MaskInput> for MaskChoices {
    fn from(input: MaskInput) -> Self {
        Self {
            lifted: input.lifted,
            rules: input.rules,
        }
    }
}

async fn services(state: &State<'_, SharedState>) -> (Arc<BranchStore>, Arc<SessionManager>) {
    let state = state.lock().await;
    (
        Arc::clone(&state.branches),
        Arc::clone(&state.session_manager),
    )
}

fn info(store: &BranchStore, record: BranchRecord) -> BranchInfo {
    BranchInfo {
        connection: branches::as_connection(store, &record),
        size: store.size(&record.id),
        is_expired: record.expires_at.is_some_and(|at| at <= Utc::now()),
        record,
    }
}

async fn source_of(
    app: &AppHandle,
    state: &State<'_, SharedState>,
    ws_manager: &State<'_, SharedWorkspaceManager>,
    project_id: &str,
    connection_id: &str,
) -> Result<(SourceDatabase, BranchSource), String> {
    if state.lock().await.vault_lock.is_locked() {
        return Err("Vault is locked".to_string());
    }
    if branches::branch_of_connection(connection_id).is_some() {
        return Err("branch_unsupported".to_string());
    }
    let (config, connection_name, masking, workspace_id) =
        resolve_saved_connection(app, ws_manager, project_id, connection_id).await?;
    Ok((
        SourceDatabase { config, masking },
        BranchSource {
            workspace_id,
            connection_id: connection_id.to_string(),
            connection_name,
        },
    ))
}

/// A branch of the active workspace. Its files stay as they are for as long as
/// the guard is held.
async fn branch_of(
    store: &BranchStore,
    ws_manager: &SharedWorkspaceManager,
    project_id: &str,
    branch_id: &str,
) -> Result<(BranchRecord, OwnedMutexGuard<()>), String> {
    let (workspace_id, _) = get_workspace_context(ws_manager, project_id).await?;
    let guard = store.enter(branch_id).await;
    let (record, _) =
        branches::resolve(store, branch_id, &workspace_id).map_err(|error| error.sanitized())?;
    Ok((record, guard))
}

#[tauri::command]
pub async fn list_branches(
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    project_id: String,
) -> Result<Vec<BranchInfo>, String> {
    let (workspace_id, _) = get_workspace_context(&ws_manager, &project_id).await?;
    let (store, _) = services(&state).await;
    tokio::task::spawn_blocking(move || {
        let records = store.list().map_err(|error| error.sanitized())?;
        Ok(records
            .into_iter()
            .filter(|record| record.source.workspace_id == workspace_id)
            .map(|record| info(&store, record))
            .collect())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// What a branch of this connection would mask.
#[tauri::command]
pub async fn preview_branch(
    app: AppHandle,
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    project_id: String,
    connection_id: String,
    masks: Option<MaskInput>,
) -> Result<BranchPlan, String> {
    let (source, _) = source_of(&app, &state, &ws_manager, &project_id, &connection_id).await?;
    let (_, sessions) = services(&state).await;
    branches::preview(&sessions, &source, &masks.unwrap_or_default().into())
        .await
        .map_err(|error| error.sanitized())
}

struct ChannelObserver {
    channel: Channel<CopyProgress>,
    stop: Arc<AtomicBool>,
}

impl CopyObserver for ChannelObserver {
    fn progress(&self, progress: CopyProgress) {
        let _ = self.channel.send(progress);
    }

    fn cancelled(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// Forgets the running creation, however it ends.
struct Running<'a>(&'a BranchCreation);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        *self.0.0.lock() = None;
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewBranchInput {
    connection_id: String,
    name: String,
    #[serde(default)]
    masks: MaskInput,
    /// Days before the branch is reported as expired. It is never deleted.
    #[serde(default)]
    days: Option<u32>,
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn create_branch(
    app: AppHandle,
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    creation: State<'_, BranchCreation>,
    project_id: String,
    input: NewBranchInput,
    on_progress: Channel<CopyProgress>,
) -> Result<BranchInfo, String> {
    let is_pro = license_allows_pro(&state).await;
    if !input.masks.rules.is_empty() && !is_pro {
        return Err(PRO_REQUIRED.to_string());
    }
    let (source, origin) =
        source_of(&app, &state, &ws_manager, &project_id, &input.connection_id).await?;
    let stop = Arc::new(AtomicBool::new(false));
    {
        let mut running = creation.0.lock();
        if running.is_some() {
            return Err("branch_creation_running".to_string());
        }
        *running = Some(Arc::clone(&stop));
    }
    let _running = Running(&creation);
    let (store, sessions) = services(&state).await;
    let new = NewBranch {
        name: input.name,
        origin,
        source,
        choices: input.masks.into(),
        expires_at: input
            .days
            .map(|days| Utc::now() + Duration::days(days.clamp(1, MAX_DAYS).into())),
        limit: (!is_pro).then_some(FREE_BRANCHES),
    };
    let observer = Arc::new(ChannelObserver {
        channel: on_progress,
        stop,
    });
    let record = branches::create(&store, &sessions, new, observer)
        .await
        .map_err(|error| error.sanitized())?;
    Ok(info(&store, record))
}

#[tauri::command]
pub fn cancel_branch_creation(creation: State<'_, BranchCreation>) {
    if let Some(stop) = creation.0.lock().as_ref() {
        stop.store(true, Ordering::Relaxed);
    }
}

/// Puts a branch back as it was created, and closes its sessions.
#[tauri::command]
pub async fn reset_branch(
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    project_id: String,
    branch_id: String,
) -> Result<(), String> {
    let (workspace_id, _) = get_workspace_context(&ws_manager, &project_id).await?;
    let (store, sessions) = services(&state).await;
    branches::reset(&store, &sessions, &branch_id, &workspace_id)
        .await
        .map_err(|error| error.sanitized())
}

#[tauri::command]
pub async fn delete_branch(
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    project_id: String,
    branch_id: String,
) -> Result<(), String> {
    let (workspace_id, _) = get_workspace_context(&ws_manager, &project_id).await?;
    let (store, sessions) = services(&state).await;
    branches::delete(&store, &sessions, &branch_id, &workspace_id)
        .await
        .map_err(|error| error.sanitized())
}

#[derive(Serialize)]
pub struct BranchOverview {
    schema: SchemaDelta,
    data: BranchChanges,
}

/// Everything that changed since the branch was created.
#[tauri::command]
pub async fn get_branch_changes(
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    project_id: String,
    branch_id: String,
) -> Result<BranchOverview, String> {
    let (store, sessions) = services(&state).await;
    let (record, _guard) = branch_of(&store, &ws_manager, &project_id, &branch_id).await?;
    let schema = branches::compare_branch_schema(&store, &sessions, &record)
        .await
        .map_err(|error| error.sanitized())?;
    let data = branches::summarize_changes(&store, &sessions, &record)
        .await
        .map_err(|error| error.sanitized())?;
    Ok(BranchOverview { schema, data })
}

/// A page of changed rows, with their conflicts when the source is reachable.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn get_branch_rows(
    app: AppHandle,
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    project_id: String,
    branch_id: String,
    table: TableRef,
    offset: u64,
    limit: u64,
) -> Result<RowsPage, String> {
    let (store, sessions) = services(&state).await;
    let (record, _guard) = branch_of(&store, &ws_manager, &project_id, &branch_id).await?;
    let origin = &record.source.connection_id;
    // The connection of the source may have been deleted since.
    let source = source_of(&app, &state, &ws_manager, &project_id, origin)
        .await
        .ok()
        .map(|(source, _)| source);
    branches::list_table_changes(
        &store,
        &sessions,
        &record,
        source.as_ref(),
        &table,
        offset,
        limit,
    )
    .await
    .map_err(|error| error.sanitized())
}

/// Writes the scripts that bring a branch back to its source (Pro). Nothing is
/// run.
#[tauri::command]
pub async fn write_branch_return(
    app: AppHandle,
    state: State<'_, SharedState>,
    ws_manager: State<'_, SharedWorkspaceManager>,
    project_id: String,
    branch_id: String,
) -> Result<BranchReturn, String> {
    if !license_allows_pro(&state).await {
        return Err(PRO_REQUIRED.to_string());
    }
    let (store, sessions) = services(&state).await;
    let (record, _guard) = branch_of(&store, &ws_manager, &project_id, &branch_id).await?;
    let origin = &record.source.connection_id;
    let (source, _) = source_of(&app, &state, &ws_manager, &project_id, origin).await?;
    branches::write_return(&store, &sessions, &record, &source)
        .await
        .map_err(|error| error.sanitized())
}
