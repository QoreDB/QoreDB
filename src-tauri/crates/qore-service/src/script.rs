// SPDX-License-Identifier: Apache-2.0

//! Runs the statements of a script one by one on the same session.

use std::sync::atomic::{AtomicBool, Ordering};

use qore_core::error::{EngineError, EngineResult};
use qore_core::traits::DataEngine;
use qore_core::types::{Namespace, QueryId, QueryResult, SessionId};
use qore_sql::safety::{TransactionControl, transaction_control};

/// A session may have several connections: a `BEGIN` sent as it is would open a
/// transaction on one of them, and what follows could run on another.
pub struct Script<'a> {
    driver: &'a dyn DataEngine,
    session: SessionId,
    is_open: AtomicBool,
}

impl<'a> Script<'a> {
    pub fn new(driver: &'a dyn DataEngine, session: SessionId) -> Self {
        Self {
            driver,
            session,
            is_open: AtomicBool::new(false),
        }
    }

    pub async fn run(
        &self,
        namespace: Option<Namespace>,
        statement: &str,
        query_id: QueryId,
    ) -> EngineResult<QueryResult> {
        let (driver, session) = (self.driver, self.session);
        let is_open = self.is_open.load(Ordering::SeqCst);
        // DuckDB has a single connection for a session.
        let has_one_connection = matches!(driver.driver_id(), "duckdb" | "motherduck");
        let control = transaction_control(driver.driver_id(), statement);
        match control {
            Some(TransactionControl::Begin)
                if !has_one_connection
                    && driver.supports_transactions_for_session(session).await =>
            {
                driver.begin_transaction(session).await?;
                self.is_open.store(true, Ordering::SeqCst);
            }
            Some(TransactionControl::Commit) if is_open => {
                self.is_open.store(false, Ordering::SeqCst);
                driver.commit(session).await?;
            }
            Some(TransactionControl::Rollback) if is_open => {
                self.is_open.store(false, Ordering::SeqCst);
                driver.rollback(session).await?;
            }
            _ => {
                return driver
                    .execute_in_namespace(session, namespace, statement, query_id)
                    .await;
            }
        }
        Ok(QueryResult::with_affected_rows(0, 0.0))
    }

    /// Cancels the transaction that the script left open, if any.
    pub async fn abandon(&self) -> bool {
        if !self.is_open.swap(false, Ordering::SeqCst) {
            return false;
        }
        if let Err(error) = self.driver.rollback(self.session).await {
            tracing::warn!(error = %error.sanitized_message(), "The transaction of a script was not rolled back");
        }
        true
    }

    /// To call once every statement has run.
    pub async fn finish(&self) -> EngineResult<()> {
        match self.abandon().await {
            true => Err(EngineError::transaction_error(
                "The script ends without COMMIT: its transaction was rolled back",
            )),
            false => Ok(()),
        }
    }
}

#[cfg(all(test, feature = "driver-sqlite"))]
mod tests {
    use super::*;
    use qore_core::types::{ConnectionConfig, Value};
    use qore_drivers::drivers::sqlite::SqliteDriver;

    #[tokio::test]
    async fn a_script_has_its_own_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let driver = SqliteDriver::new();
        let config = ConnectionConfig {
            driver: "sqlite".into(),
            host: dir.path().join("script.db").display().to_string(),
            ..Default::default()
        };
        std::fs::File::create(&config.host).unwrap();
        let session = driver.connect(&config).await.unwrap();
        let play = async |statements: &[&str]| -> EngineResult<()> {
            let script = Script::new(&driver, session);
            for statement in statements {
                if let Err(error) = script.run(None, statement, QueryId::new()).await {
                    assert!(script.abandon().await);
                    return Err(error);
                }
            }
            script.finish().await
        };
        let count = async || {
            let sql = "SELECT count(*) FROM t";
            let result = driver.execute(session, sql, QueryId::new()).await.unwrap();
            match result.rows[0].values[0] {
                Value::Int(count) => count,
                ref other => panic!("{other:?}"),
            }
        };
        driver
            .execute(
                session,
                "CREATE TABLE t(id INTEGER PRIMARY KEY)",
                QueryId::new(),
            )
            .await
            .unwrap();

        let (one, two) = ("INSERT INTO t VALUES (1)", "INSERT INTO t VALUES (2)");
        play(&["BEGIN", one, two, "COMMIT"]).await.unwrap();
        assert_eq!(count().await, 2);
        play(&["BEGIN", "DELETE FROM t", one, one, "COMMIT"])
            .await
            .unwrap_err();
        assert_eq!(count().await, 2);
        play(&["BEGIN", "DELETE FROM t"]).await.unwrap_err();
        assert_eq!(count().await, 2);
        play(&["BEGIN", "DELETE FROM t", "ROLLBACK"]).await.unwrap();
        assert_eq!(count().await, 2);
        // Nothing holds the file any more.
        play(&["DELETE FROM t", one]).await.unwrap();
        assert_eq!(count().await, 1);
        driver.disconnect(session).await.unwrap();
    }
}
