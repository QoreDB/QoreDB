// SPDX-License-Identifier: Apache-2.0

//! Connections kept for the statements of a script, by query.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use qore_core::error::{EngineError, EngineResult};
use qore_core::types::QueryId;
use tokio::sync::{Mutex as AsyncMutex, MutexGuard, OwnedMutexGuard};

pub struct PinnedConnections<C> {
    entries: Mutex<HashMap<QueryId, Entry<C>>>,
}

struct Entry<C> {
    connection: Arc<AsyncMutex<C>>,
    is_cancelled: bool,
}

impl<C> Default for PinnedConnections<C> {
    fn default() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }
}

impl<C> PinnedConnections<C> {
    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<QueryId, Entry<C>>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn insert(&self, query_id: QueryId, connection: C) {
        self.entries().insert(
            query_id,
            Entry {
                connection: Arc::new(AsyncMutex::new(connection)),
                is_cancelled: false,
            },
        );
    }

    pub async fn get(&self, query_id: QueryId) -> EngineResult<Option<OwnedMutexGuard<C>>> {
        let connection = match self.entries().get(&query_id) {
            Some(entry) if entry.is_cancelled => {
                return Err(EngineError::execution_error("The script was cancelled"));
            }
            Some(entry) => Arc::clone(&entry.connection),
            None => return Ok(None),
        };
        Ok(Some(connection.lock_owned().await))
    }

    /// Whether a script was there to cancel. It may be between two statements,
    /// and a server may end a cancelled one without an error: what follows must
    /// not run either.
    pub fn cancel(&self, query_id: Option<QueryId>) -> bool {
        let mut is_any = false;
        for (id, entry) in self.entries().iter_mut() {
            if query_id.is_none_or(|wanted| wanted == *id) {
                entry.is_cancelled = true;
                is_any = true;
            }
        }
        is_any
    }

    pub async fn remove(&self, query_id: QueryId) -> Option<OwnedMutexGuard<C>> {
        let entry = self.entries().remove(&query_id)?;
        Some(entry.connection.lock_owned().await)
    }

    pub fn clear(&self) {
        self.entries().clear();
    }
}

/// Whether the transaction of a session is open. When its connection stays taken,
/// it is by one of its statements.
pub async fn is_open<C>(transaction: &AsyncMutex<Option<C>>) -> bool {
    tokio::time::timeout(Duration::from_millis(100), transaction.lock())
        .await
        .map_or(true, |transaction| transaction.is_some())
}

/// The connection a statement runs on.
pub enum StatementConnection<'a, C> {
    /// The one of the session's transaction, held for as long as it runs.
    Transaction(MutexGuard<'a, Option<C>>),
    Pinned(OwnedMutexGuard<C>),
    Pooled(C),
}

impl<C> Deref for StatementConnection<'_, C> {
    type Target = C;

    fn deref(&self) -> &C {
        match self {
            Self::Transaction(connection) => connection
                .as_ref()
                .expect("only built when a transaction is open"),
            Self::Pinned(connection) => connection,
            Self::Pooled(connection) => connection,
        }
    }
}

impl<C> DerefMut for StatementConnection<'_, C> {
    fn deref_mut(&mut self) -> &mut C {
        match self {
            Self::Transaction(connection) => connection
                .as_mut()
                .expect("only built when a transaction is open"),
            Self::Pinned(connection) => connection,
            Self::Pooled(connection) => connection,
        }
    }
}

/// The connection of a statement, within a read-only transaction of its own when
/// the session is read-only: the server then refuses what the analysis of the
/// SQL cannot see, such as a function that writes.
#[cfg(any(feature = "sqlx-postgres", feature = "sqlx-mysql"))]
pub enum GuardedConnection<'a, DB: sqlx::Database> {
    Plain(&'a mut DB::Connection),
    ReadOnly(sqlx::Transaction<'a, DB>),
}

#[cfg(any(feature = "sqlx-postgres", feature = "sqlx-mysql"))]
impl<DB: sqlx::Database> GuardedConnection<'_, DB> {
    /// To call once the statement has succeeded. Otherwise the drop rolls back.
    pub async fn finish(self) -> Result<(), sqlx::Error> {
        match self {
            Self::Plain(_) => Ok(()),
            Self::ReadOnly(transaction) => transaction.commit().await,
        }
    }
}

#[cfg(any(feature = "sqlx-postgres", feature = "sqlx-mysql"))]
impl<DB: sqlx::Database> Deref for GuardedConnection<'_, DB> {
    type Target = DB::Connection;

    fn deref(&self) -> &DB::Connection {
        match self {
            Self::Plain(connection) => connection,
            Self::ReadOnly(transaction) => transaction,
        }
    }
}

#[cfg(any(feature = "sqlx-postgres", feature = "sqlx-mysql"))]
impl<DB: sqlx::Database> DerefMut for GuardedConnection<'_, DB> {
    fn deref_mut(&mut self) -> &mut DB::Connection {
        match self {
            Self::Plain(connection) => connection,
            Self::ReadOnly(transaction) => transaction,
        }
    }
}
