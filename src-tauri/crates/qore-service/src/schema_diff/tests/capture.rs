// SPDX-License-Identifier: BUSL-1.1

use std::sync::Arc;

use async_trait::async_trait;
use qore_core::error::{EngineError, EngineResult};
use qore_core::traits::DataEngine;
use qore_core::types::*;

use super::*;

/// Lists what it is told to, page by page.
#[derive(Default)]
struct Listing {
    schemas: Vec<&'static str>,
    pages: Vec<(Vec<String>, u32)>,
    views: Vec<&'static str>,
    refused: Vec<&'static str>,
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

#[async_trait]
impl DataEngine for Listing {
    fn driver_id(&self) -> &'static str {
        "postgres"
    }
    fn driver_name(&self) -> &'static str {
        "Listing"
    }
    async fn test_connection(&self, _: &ConnectionConfig) -> EngineResult<()> {
        Ok(())
    }
    async fn connect(&self, _: &ConnectionConfig) -> EngineResult<SessionId> {
        Ok(SessionId::new())
    }
    async fn disconnect(&self, _: SessionId) -> EngineResult<()> {
        Ok(())
    }
    async fn ping(&self, _: SessionId) -> EngineResult<()> {
        Ok(())
    }
    async fn list_namespaces(&self, _: SessionId) -> EngineResult<Vec<Namespace>> {
        if self.schemas.is_empty() {
            return Err(EngineError::internal("refused"));
        }
        Ok(self
            .schemas
            .iter()
            .map(|schema| Namespace {
                database: "shop".into(),
                schema: Some(schema.to_string()),
            })
            .collect())
    }
    async fn list_collections(
        &self,
        _: SessionId,
        namespace: &Namespace,
        options: CollectionListOptions,
    ) -> EngineResult<CollectionList> {
        let index = options.page.unwrap() as usize - 1;
        let (tables, total_count) = self.pages.get(index).cloned().unwrap_or_default();
        Ok(CollectionList {
            collections: tables
                .into_iter()
                .map(|name| Collection {
                    namespace: namespace.clone(),
                    collection_type: match self.views.contains(&name.as_str()) {
                        true => CollectionType::View,
                        false => CollectionType::Table,
                    },
                    name,
                })
                .collect(),
            total_count,
        })
    }
    async fn create_database(
        &self,
        _: SessionId,
        _: &str,
        _: Option<qore_core::types::Value>,
    ) -> EngineResult<()> {
        Ok(())
    }
    async fn drop_database(&self, _: SessionId, _: &str) -> EngineResult<()> {
        Ok(())
    }
    async fn execute(&self, _: SessionId, _: &str, _: QueryId) -> EngineResult<QueryResult> {
        Err(EngineError::internal("nothing is executed"))
    }
    async fn describe_table(
        &self,
        _: SessionId,
        _: &Namespace,
        table: &str,
    ) -> EngineResult<TableSchema> {
        match self.refused.contains(&table) {
            true => Err(EngineError::internal("permission denied")),
            false => Ok(TableSchema::default()),
        }
    }
    async fn preview_table(
        &self,
        _: SessionId,
        _: &Namespace,
        _: &str,
        _: u32,
    ) -> EngineResult<QueryResult> {
        Err(EngineError::internal("nothing is read"))
    }
    async fn get_creation_options(&self, _: SessionId) -> EngineResult<CreationOptions> {
        Ok(CreationOptions {
            charsets: Vec::new(),
        })
    }
}

async fn capture(listing: Listing, database: Option<&str>) -> Result<CapturedSchema, String> {
    capture_schema(Arc::new(listing), SessionId::new(), database)
        .await
        .map_err(|error| error.sanitized())
}

fn listing(pages: Vec<(Vec<String>, u32)>) -> Listing {
    Listing {
        schemas: vec!["public"],
        pages,
        ..Default::default()
    }
}

#[tokio::test]
async fn reads_every_page() {
    let pages = vec![(names(&["users"]), 2), (names(&["orders"]), 2)];
    let captured = capture(listing(pages), Some("shop")).await.unwrap();
    let keys: Vec<_> = captured.snapshot.tables.keys().collect();
    assert_eq!(keys, ["shop.public.orders", "shop.public.users"]);
    assert!(!captured.snapshot.is_legacy());
}

#[tokio::test]
async fn an_empty_schema_is_a_valid_one() {
    let captured = capture(listing(vec![(Vec::new(), 0)]), None).await.unwrap();
    assert!(captured.snapshot.tables.is_empty());
    assert!(captured.failed_tables.is_empty());
}

#[tokio::test]
async fn a_list_that_may_be_partial_is_an_error() {
    let refused = [
        ("no namespace", Listing::default()),
        ("an empty page too early", listing(vec![(Vec::new(), 1)])),
        (
            "a table twice",
            listing(vec![(names(&["a"]), 2), (names(&["a"]), 2)]),
        ),
        (
            "a total that moves",
            listing(vec![(names(&["a"]), 2), (names(&["b"]), 3)]),
        ),
        (
            "more than announced",
            listing(vec![(names(&["a", "b"]), 1)]),
        ),
    ];
    for (reason, listing) in refused {
        assert!(capture(listing, None).await.is_err(), "{reason}");
    }
}

#[tokio::test]
async fn a_database_that_is_not_there_is_an_error() {
    let pages = vec![(names(&["users"]), 1)];
    assert!(capture(listing(pages), Some("other")).await.is_err());
}

#[tokio::test]
async fn two_tables_never_share_a_key() {
    let listing = Listing {
        schemas: vec!["a", "a"],
        ..listing(vec![(names(&["b"]), 1)])
    };
    assert!(capture(listing, None).await.is_err());
}

#[tokio::test]
async fn views_and_the_history_of_migrations_are_left_out() {
    let listing = Listing {
        views: vec!["totals"],
        ..listing(vec![(names(&["totals", "users", "qoredb_migrations"]), 3)])
    };
    let captured = capture(listing, None).await.unwrap();
    let keys: Vec<_> = captured.snapshot.tables.keys().collect();
    assert_eq!(keys, ["shop.public.users"]);
}

#[tokio::test]
async fn a_table_that_cannot_be_read_is_named() {
    let listing = Listing {
        refused: vec!["secret"],
        ..listing(vec![(names(&["secret", "users"]), 2)])
    };
    let captured = capture(listing, None).await.unwrap();
    assert_eq!(captured.failed_tables, ["shop.public.secret"]);
    assert_eq!(captured.snapshot.tables.len(), 1);
}
