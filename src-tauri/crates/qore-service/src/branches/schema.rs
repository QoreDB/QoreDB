// SPDX-License-Identifier: BUSL-1.1

//! What a branch changed in the schema. Seeing it is free for a branch, unlike
//! the comparison of two databases; the script that brings it back is not.

use std::sync::Arc;

use qore_drivers::session_manager::SessionManager;

use super::{BranchRecord, BranchStore, code, file_config, untouched};
use crate::error::ServiceError;
use crate::schema_diff::{
    CompareOptions, SchemaDelta, SchemaSnapshot, capture_schema, compare_schemas,
};
use qore_core::types::ConnectionConfig;

pub(super) async fn capture(
    sessions: &SessionManager,
    config: &ConnectionConfig,
) -> Result<SchemaSnapshot, ServiceError> {
    let file = sessions.open_file(config).await?;
    let captured = capture_schema(Arc::clone(&file.driver), file.session, None).await;
    file.close().await;
    let captured = captured?;
    // It would pass for a dropped table.
    match captured.failed_tables.is_empty() {
        true => Ok(captured.snapshot),
        false => Err(code("schema_capture_incomplete")),
    }
}

/// The schema of the branch when it was created, then now.
pub(super) async fn both(
    store: &BranchStore,
    sessions: &SessionManager,
    record: &BranchRecord,
) -> Result<(SchemaSnapshot, SchemaSnapshot), ServiceError> {
    let witness = file_config(&record.driver, &store.witness_path(record));
    let mut work = file_config(&record.driver, &store.work_path(record));
    if record.driver == "sqlite" {
        work = untouched(&work);
    }
    Ok((
        capture(sessions, &untouched(&witness)).await?,
        capture(sessions, &work).await?,
    ))
}

/// The caller holds [`BranchStore::enter`].
pub async fn compare_branch_schema(
    store: &BranchStore,
    sessions: &SessionManager,
    record: &BranchRecord,
) -> Result<SchemaDelta, ServiceError> {
    let (before, after) = both(store, sessions, record).await?;
    compare_schemas(&before, &after, &CompareOptions::default())
}
