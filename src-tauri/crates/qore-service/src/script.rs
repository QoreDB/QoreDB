// SPDX-License-Identifier: Apache-2.0

//! Runs the statements of a script one by one on the same session.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use qore_core::error::{EngineError, EngineResult};
use qore_core::traits::DataEngine;
use qore_core::types::{Namespace, QueryId, QueryResult, SessionId};
use qore_sql::safety::{SqlOperationKind, TransactionControl, analyze_sql, transaction_control};

const COMMIT_MISSING: &str = "The script ends without COMMIT: its transaction was rolled back";

/// The driver keeps one connection for the script when it can, so that its
/// transactions, variables and temporary tables are its own. Otherwise its
/// `BEGIN` and `COMMIT` are those of the session.
pub struct Script {
    driver: Arc<dyn DataEngine>,
    session: SessionId,
    query_id: QueryId,
    is_pinned: AtomicBool,
    /// Whether the script has a transaction open.
    is_open: AtomicBool,
    /// Whether a statement failed in it: PostgreSQL then takes `COMMIT` for a
    /// `ROLLBACK`, without a word.
    has_failed: AtomicBool,
    /// MySQL: every write then belongs to a transaction, without a `BEGIN`.
    is_autocommit_off: AtomicBool,
}

impl Script {
    /// `query_id` is the one its statements run under.
    pub async fn start(
        driver: Arc<dyn DataEngine>,
        session: SessionId,
        namespace: Option<&Namespace>,
        query_id: QueryId,
    ) -> EngineResult<Self> {
        let script = Self::new(driver, session, query_id);
        let is_pinned = script
            .driver
            .pin_connection(session, namespace, query_id)
            .await?;
        script.is_pinned.store(is_pinned, Ordering::SeqCst);
        Ok(script)
    }

    fn new(driver: Arc<dyn DataEngine>, session: SessionId, query_id: QueryId) -> Self {
        Self {
            driver,
            session,
            query_id,
            is_pinned: AtomicBool::new(false),
            is_open: AtomicBool::new(false),
            has_failed: AtomicBool::new(false),
            is_autocommit_off: AtomicBool::new(false),
        }
    }

    pub async fn run(
        &self,
        namespace: Option<Namespace>,
        statement: &str,
    ) -> EngineResult<QueryResult> {
        let control = transaction_control(self.driver.driver_id(), statement);
        if self.is_pinned.load(Ordering::SeqCst) {
            return self.run_pinned(namespace, statement, control).await;
        }
        let Some(control) = control else {
            return self.execute(namespace, statement).await;
        };
        if !self
            .driver
            .supports_transactions_for_session(self.session)
            .await
        {
            return self.execute(namespace, statement).await;
        }
        let result =
            control_session_transaction(self.driver.as_ref(), self.session, control, statement)
                .await;
        let is_open = control == TransactionControl::Begin && result.is_ok();
        self.is_open.store(is_open, Ordering::SeqCst);
        result?;
        Ok(QueryResult::with_affected_rows(0, 0.0))
    }

    async fn run_pinned(
        &self,
        namespace: Option<Namespace>,
        statement: &str,
        control: Option<TransactionControl>,
    ) -> EngineResult<QueryResult> {
        if control == Some(TransactionControl::Commit)
            && self.is_open.load(Ordering::SeqCst)
            && self.has_failed.swap(false, Ordering::SeqCst)
        {
            if let Err(error) = self.execute(None, "SELECT 1").await {
                self.is_open.store(false, Ordering::SeqCst);
                self.execute(None, "ROLLBACK").await?;
                return Err(EngineError::transaction_error(format!(
                    "Transaction cannot be committed, it was rolled back: {error}"
                )));
            }
        }
        let result = self.execute(namespace, statement).await;
        match (&result, control) {
            (Ok(_), Some(TransactionControl::Begin)) => {
                self.has_failed.store(false, Ordering::SeqCst);
                self.is_open.store(true, Ordering::SeqCst);
            }
            (Ok(_), Some(_)) => self.is_open.store(false, Ordering::SeqCst),
            (Ok(_), None) => self.follow_mysql(statement),
            (Err(_), _) => self.has_failed.store(true, Ordering::SeqCst),
        }
        result
    }

    /// The transactions that MySQL opens and commits of its own accord.
    fn follow_mysql(&self, statement: &str) {
        let driver_id = self.driver.driver_id();
        if !matches!(driver_id, "mysql" | "mariadb" | "planetscale" | "tidb") {
            return;
        }
        let compact: String = statement
            .split_whitespace()
            .collect::<String>()
            .to_ascii_uppercase();
        let setting = [
            "SETAUTOCOMMIT=",
            "SETSESSIONAUTOCOMMIT=",
            "SET@@AUTOCOMMIT=",
        ]
        .iter()
        .find_map(|prefix| compact.strip_prefix(prefix));
        if let Some(value) = setting {
            let is_off = matches!(value, "0" | "OFF" | "FALSE");
            self.is_autocommit_off.store(is_off, Ordering::SeqCst);
            if !is_off {
                self.is_open.store(false, Ordering::SeqCst);
            }
            return;
        }
        let Ok(analysis) = analyze_sql(driver_id, statement) else {
            return;
        };
        let commits = matches!(
            analysis.operation,
            SqlOperationKind::Create
                | SqlOperationKind::Alter
                | SqlOperationKind::Drop
                | SqlOperationKind::Truncate
        ) && !compact.contains("TEMPORARY");
        if commits {
            self.is_open.store(false, Ordering::SeqCst);
        } else if analysis.is_mutation && self.is_autocommit_off.load(Ordering::SeqCst) {
            self.is_open.store(true, Ordering::SeqCst);
        }
    }

    async fn execute(
        &self,
        namespace: Option<Namespace>,
        statement: &str,
    ) -> EngineResult<QueryResult> {
        self.driver
            .execute_in_namespace(self.session, namespace, statement, self.query_id)
            .await
    }

    pub fn is_in_transaction(&self) -> bool {
        self.is_open.load(Ordering::SeqCst)
    }

    /// Cancels the transaction that the script left open, if any.
    pub async fn abandon(&self) -> bool {
        let was_open = self.is_open.swap(false, Ordering::SeqCst);
        if self.is_pinned.swap(false, Ordering::SeqCst) {
            let released = self
                .driver
                .release_connection(self.session, self.query_id)
                .await;
            return was_open || released.unwrap_or(false);
        }
        if was_open {
            if let Err(error) = self.driver.rollback(self.session).await {
                tracing::warn!(error = %error.sanitized_message(), "The transaction of a script was not rolled back");
            }
        }
        was_open
    }

    /// To call once every statement has run.
    pub async fn finish(&self) -> EngineResult<()> {
        match self.abandon().await {
            true => Err(EngineError::transaction_error(COMMIT_MISSING)),
            false => Ok(()),
        }
    }
}

/// A caller that goes away, as a closed window does, drops its script midway.
impl Drop for Script {
    fn drop(&mut self) {
        if !self.is_pinned.swap(false, Ordering::SeqCst) {
            return;
        }
        let (driver, session, query_id) = (Arc::clone(&self.driver), self.session, self.query_id);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = driver.release_connection(session, query_id).await;
            });
        }
    }
}

/// `BEGIN` goes through the driver, which gives the transaction a connection.
pub(crate) async fn control_session_transaction(
    driver: &dyn DataEngine,
    session: SessionId,
    control: TransactionControl,
    statement: &str,
) -> EngineResult<()> {
    match control {
        TransactionControl::Commit => driver.commit(session).await,
        TransactionControl::Rollback => driver.rollback(session).await,
        TransactionControl::Begin => {
            // Without options, the driver knows its own way.
            let has_options = statement.split_whitespace().nth(2).is_some()
                || statement
                    .trim_end_matches(';')
                    .split_whitespace()
                    .nth(1)
                    .is_some_and(|word| {
                        !["TRANSACTION", "TRAN", "WORK"]
                            .iter()
                            .any(|known| word.eq_ignore_ascii_case(known))
                    });
            if has_options {
                driver.begin_transaction_with(session, statement).await
            } else {
                driver.begin_transaction(session).await
            }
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
        let driver: Arc<dyn DataEngine> = Arc::new(SqliteDriver::new());
        let config = ConnectionConfig {
            driver: "sqlite".into(),
            host: dir.path().join("script.db").display().to_string(),
            ..Default::default()
        };
        std::fs::File::create(&config.host).unwrap();
        let session = driver.connect(&config).await.unwrap();
        let play = async |statements: &[&str]| -> EngineResult<()> {
            let script = Script::start(driver.clone(), session, None, QueryId::new()).await?;
            for statement in statements {
                if let Err(error) = script.run(None, statement).await {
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
