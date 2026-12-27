// SPDX-License-Identifier: BUSL-1.1

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use qore_core::traits::DataEngine;
use qore_core::types::{Collection, CollectionListOptions, CollectionType, Namespace, SessionId};
use qore_sql::ddl::TableDefinition;
use serde::Serialize;
use tokio::task::JoinSet;

use super::{SNAPSHOT_FORMAT, SchemaSnapshot, table_key};
use crate::error::ServiceError;
use crate::migrations::HISTORY_TABLE;

const PAGE_SIZE: u32 = 500;
const MAX_PAGES: u32 = 1000;
/// Tables described at once: neither one after the other, nor all together.
const DESCRIBED_AT_ONCE: usize = 8;

/// The interface has a message for it.
const INCOMPLETE: &str = "schema_capture_incomplete";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapturedSchema {
    pub snapshot: SchemaSnapshot,
    /// Tables that exist and could not be read. Left out of the snapshot, they
    /// would pass for dropped ones.
    pub failed_tables: Vec<String>,
}

/// Reads every table. A list that may be partial is an error: what is missing
/// from it would be dropped by the generated migration.
pub async fn capture_schema(
    driver: Arc<dyn DataEngine>,
    session: SessionId,
    database: Option<&str>,
) -> Result<CapturedSchema, ServiceError> {
    let namespaces: Vec<Namespace> = driver
        .list_namespaces(session)
        .await?
        .into_iter()
        .filter(|namespace| database.is_none_or(|database| namespace.database == database))
        .collect();
    if database.is_some() && namespaces.is_empty() {
        return Err(ServiceError::Message(INCOMPLETE.to_string()));
    }

    let mut keys = HashSet::new();
    let mut found = Vec::new();
    for namespace in namespaces {
        for table in list_tables(driver.as_ref(), session, &namespace).await? {
            let key = table_key(&namespace, &table);
            // `a.b` in the schema `c` and `b` in the schema `c.a` share a key.
            if !keys.insert(key.clone()) {
                return Err(ServiceError::Message(INCOMPLETE.to_string()));
            }
            found.push((key, namespace.clone(), table));
        }
    }

    let mut tables = BTreeMap::new();
    let mut failed_tables = Vec::new();
    let mut remaining = found.into_iter();
    let mut running = JoinSet::new();
    loop {
        while running.len() < DESCRIBED_AT_ONCE {
            let Some((key, namespace, table)) = remaining.next() else {
                break;
            };
            let driver = Arc::clone(&driver);
            running.spawn(async move {
                let described = driver.describe_table(session, &namespace, &table).await;
                let definition = described
                    .map(|schema| TableDefinition::from_schema(&schema, &namespace, &table));
                (key, definition)
            });
        }
        let Some(described) = running.join_next().await else {
            break;
        };
        let (key, definition) = described
            .map_err(|error| ServiceError::Message(format!("Schema capture failed: {error}")))?;
        match definition {
            Ok(definition) => {
                tables.insert(key, definition);
            }
            Err(error) => {
                tracing::warn!(error = %error.sanitized_message(), "A table could not be described");
                failed_tables.push(key);
            }
        }
    }
    failed_tables.sort();

    Ok(CapturedSchema {
        snapshot: SchemaSnapshot {
            format: SNAPSHOT_FORMAT,
            captured_at: chrono::Utc::now().to_rfc3339(),
            driver: driver.driver_id().to_string(),
            database: database.map(str::to_string),
            tables,
        },
        failed_tables,
    })
}

async fn list_tables(
    driver: &dyn DataEngine,
    session: SessionId,
    namespace: &Namespace,
) -> Result<Vec<String>, ServiceError> {
    let incomplete = || ServiceError::Message(INCOMPLETE.to_string());
    let mut names = HashSet::new();
    let mut listed: Vec<Collection> = Vec::new();
    let mut expected = None;
    for page in 1..=MAX_PAGES {
        let options = CollectionListOptions {
            search: None,
            page: Some(page),
            page_size: Some(PAGE_SIZE),
        };
        let batch = driver.list_collections(session, namespace, options).await?;
        let total = batch.total_count as usize;
        // A total that moves means that a page may have been missed.
        if *expected.get_or_insert(total) != total {
            return Err(incomplete());
        }
        let is_empty = batch.collections.is_empty();
        for collection in batch.collections {
            if !names.insert(collection.name.clone()) {
                return Err(incomplete());
            }
            listed.push(collection);
        }
        if listed.len() == total {
            return Ok(listed
                .into_iter()
                .filter(|collection| matches!(collection.collection_type, CollectionType::Table))
                // Written by the migrations themselves.
                .filter(|collection| collection.name != HISTORY_TABLE)
                .map(|collection| collection.name)
                .collect());
        }
        if is_empty || listed.len() > total {
            return Err(incomplete());
        }
    }
    Err(incomplete())
}
