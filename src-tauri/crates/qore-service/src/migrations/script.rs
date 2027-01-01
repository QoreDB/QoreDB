// SPDX-License-Identifier: Apache-2.0

//! What the runner makes of a script before it runs: its statements, without
//! those that would end the transaction the runner owns.

use qore_sql::migration_split::{MigrationStatement, split_migration_statements};
use qore_sql::safety;

use super::drivers::is_mysql_family;

#[derive(Debug)]
pub(crate) struct Script<'a> {
    pub statements: Vec<MigrationStatement<'a>>,
    /// SQLite only: the script turns the foreign keys off, as the documented way
    /// to rebuild a table does.
    pub without_foreign_keys: bool,
}

pub(crate) fn read_script<'a>(driver_id: &str, sql: &'a str) -> Result<Script<'a>, String> {
    let mut statements =
        split_migration_statements(driver_id, sql).map_err(|error| error.to_string())?;
    let mut without_foreign_keys = false;
    if driver_id == "sqlite" {
        without_foreign_keys = take_foreign_key_pragmas(&mut statements)?;
    }
    if !is_mysql_family(driver_id) {
        unwrap_transaction(driver_id, &mut statements);
    }
    let texts: Vec<&str> = statements.iter().map(|s| s.text).collect();
    // MySQL commits by itself around a change of schema, so a script may too. An
    // undone history is another matter.
    let conflict = if is_mysql_family(driver_id) {
        texts.iter().position(|text| {
            safety::transaction_control(driver_id, text)
                == Some(safety::TransactionControl::Rollback)
        })
    } else {
        safety::ends_outer_transaction(driver_id, &texts)
    };
    if let Some(position) = conflict {
        return Err(format!(
            "statement {} controls the transaction. QoreDB runs a migration in a transaction of \
             its own, together with its history: remove BEGIN, COMMIT and ROLLBACK from the \
             script.",
            statements[position].index
        ));
    }
    Ok(Script {
        statements,
        without_foreign_keys,
    })
}

/// `BEGIN … COMMIT` around the whole script asks for what the runner does.
fn unwrap_transaction(driver_id: &str, statements: &mut Vec<MigrationStatement<'_>>) {
    use safety::TransactionControl::{Begin, Commit};
    let [first, .., last] = statements.as_slice() else {
        return;
    };
    let control =
        |statement: &MigrationStatement<'_>| safety::transaction_control(driver_id, statement.text);
    // Options, such as an isolation level, would be lost.
    let begin = safety::strip_leading_sql_noise(first.text);
    let is_plain = begin.split_whitespace().count() <= 2;
    if is_plain && control(first) == Some(Begin) && control(last) == Some(Commit) {
        statements.pop();
        statements.remove(0);
    }
}

/// The setting does nothing inside a transaction, so it holds for the whole run.
/// That must not change what the statements outside of it do.
fn take_foreign_key_pragmas(statements: &mut Vec<MigrationStatement<'_>>) -> Result<bool, String> {
    let settings: Vec<Option<bool>> = statements
        .iter()
        .map(|s| safety::sqlite_foreign_keys_setting(s.text))
        .collect();
    if !settings.contains(&Some(false)) {
        return Ok(false);
    }
    let mut are_enforced = true;
    for (statement, setting) in statements.iter().zip(&settings) {
        match setting {
            Some(setting) => are_enforced = *setting,
            None if are_enforced && safety::sqlite_may_cascade(statement.text) => {
                return Err(format!(
                    "statement {} relies on the foreign keys, which this script turns off \
                     elsewhere. Move it to a migration of its own.",
                    statement.index
                ));
            }
            None => {}
        }
    }
    let mut settings = settings.into_iter();
    statements.retain(|_| settings.next().flatten().is_none());
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts<'a>(driver: &str, sql: &'a str) -> Result<Vec<&'a str>, String> {
        read_script(driver, sql).map(|s| s.statements.iter().map(|s| s.text).collect())
    }

    #[test]
    fn a_transaction_around_the_script_is_the_one_of_the_run() {
        for sql in [
            "BEGIN;\nCREATE TABLE t (id int);\nCOMMIT;",
            "-- schema\nbegin transaction; CREATE TABLE t (id int); end;",
        ] {
            for driver in ["postgres", "sqlite", "duckdb"] {
                assert_eq!(texts(driver, sql), Ok(vec!["CREATE TABLE t (id int)"]));
            }
        }
    }

    #[test]
    fn a_script_cannot_end_the_transaction_of_the_run() {
        for (driver, sql) in [
            ("postgres", "CREATE TABLE a (id int); COMMIT; SELECT 1/0"),
            (
                "postgres",
                "BEGIN; SELECT 1; COMMIT; BEGIN; SELECT 2; COMMIT",
            ),
            (
                "postgres",
                "BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT 1; COMMIT",
            ),
            ("sqlite", "SELECT 1; ROLLBACK"),
            ("mysql", "INSERT INTO t VALUES (1); ROLLBACK"),
            ("sqlserver", "SELECT 1\nGO\nROLLBACK"),
            (
                "sqlserver",
                "BEGIN TRAN\nGO\nSELECT 1\nGO\nCOMMIT\nGO\nCOMMIT",
            ),
            ("sqlserver", "PRINT 'BEGIN TRAN'\nGO\nCOMMIT"),
            ("sqlserver", "BEGIN TRAN\nGO\nSELECT 1"),
        ] {
            let error = texts(driver, sql).unwrap_err();
            assert!(
                error.contains("controls the transaction"),
                "{driver}: {sql}"
            );
        }
    }

    #[test]
    fn what_leaves_the_transaction_open_runs() {
        for (driver, sql) in [
            (
                "mysql",
                "START TRANSACTION; INSERT INTO t VALUES (1); COMMIT",
            ),
            (
                "sqlserver",
                "BEGIN TRAN\nGO\nSELECT 1\nGO\nCOMMIT TRAN\nGO\nSELECT 2",
            ),
            (
                "sqlserver",
                "CREATE PROCEDURE p AS BEGIN TRAN; ROLLBACK\nGO\nSELECT 1",
            ),
            ("postgres", "DO $$ BEGIN PERFORM 1; END $$; SELECT 'COMMIT'"),
            (
                "sqlserver",
                "CREATE TABLE d (id INT, [commit] INT) -- rollback\nGO\nPRINT 'rollback'",
            ),
        ] {
            assert!(texts(driver, sql).is_ok(), "{driver}: {sql}");
        }
    }

    #[test]
    fn foreign_keys_are_off_for_a_rebuild() {
        let rebuild = "PRAGMA foreign_keys=OFF;\nBEGIN TRANSACTION;\n\
                       CREATE TABLE n (id INT);\nDROP TABLE t;\nALTER TABLE n RENAME TO t;\n\
                       COMMIT;\nPRAGMA foreign_keys=ON;";
        let script = read_script("sqlite", rebuild).unwrap();
        assert!(script.without_foreign_keys);
        assert_eq!(script.statements.len(), 3);

        let plain = read_script("sqlite", "PRAGMA foreign_keys = ON; SELECT 1").unwrap();
        assert!(!plain.without_foreign_keys);

        let mixed = "PRAGMA foreign_keys=OFF; DROP TABLE t; PRAGMA foreign_keys=ON; DELETE FROM p";
        let error = read_script("sqlite", mixed).unwrap_err();
        assert!(error.starts_with("statement 4 relies"), "{error}");
    }
}
