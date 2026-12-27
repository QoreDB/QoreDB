// SPDX-License-Identifier: Apache-2.0

use qore_core::types::Namespace;

/// The engines whose DDL differs, managed offers included with the engine they
/// run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DdlDialect {
    Postgres,
    Cockroach,
    MySql,
    MariaDb,
    SingleStore,
    Sqlite,
    DuckDb,
    SqlServer,
    ClickHouse,
}

impl DdlDialect {
    /// `None` when QoreDB does not write DDL for this driver.
    pub fn from_driver_id(driver_id: &str) -> Option<Self> {
        Some(match driver_id.to_ascii_lowercase().as_str() {
            "postgres" | "postgresql" | "neon" | "supabase" | "timescaledb" | "yugabytedb" => {
                Self::Postgres
            }
            "cockroachdb" | "cockroach" => Self::Cockroach,
            "mysql" | "planetscale" | "tidb" => Self::MySql,
            "mariadb" => Self::MariaDb,
            "singlestore" => Self::SingleStore,
            "sqlite" => Self::Sqlite,
            "duckdb" | "motherduck" => Self::DuckDb,
            "sqlserver" | "mssql" | "azuresql" => Self::SqlServer,
            "clickhouse" => Self::ClickHouse,
            _ => return None,
        })
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Postgres => "PostgreSQL",
            Self::Cockroach => "CockroachDB",
            Self::MySql => "MySQL",
            Self::MariaDb => "MariaDB",
            Self::SingleStore => "SingleStore",
            Self::Sqlite => "SQLite",
            Self::DuckDb => "DuckDB",
            Self::SqlServer => "SQL Server",
            Self::ClickHouse => "ClickHouse",
        }
    }

    pub fn quote(self, name: &str) -> String {
        let (open, close) = match self {
            Self::MySql | Self::MariaDb | Self::SingleStore | Self::ClickHouse => ('`', '`'),
            Self::SqlServer => ('[', ']'),
            _ => ('"', '"'),
        };
        let doubled = [close, close].iter().collect::<String>();
        format!("{open}{}{close}", name.replace(close, &doubled))
    }

    pub(crate) fn quote_list<T: AsRef<str>>(self, names: &[T]) -> String {
        names
            .iter()
            .map(|name| self.quote(name.as_ref()))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// What a table name is relative to: a schema, or a database where there
    /// are none.
    pub fn container(self, namespace: &Namespace) -> Option<&str> {
        let container = match self {
            Self::Sqlite => None,
            _ if self.is_mysql() || self == Self::ClickHouse => Some(namespace.database.as_str()),
            // Its schemas are listed as databases.
            Self::DuckDb => namespace.schema.as_deref().or(Some(&namespace.database)),
            _ => namespace.schema.as_deref(),
        };
        container.filter(|container| !container.is_empty())
    }

    pub fn qualify(self, namespace: &Namespace, name: &str) -> String {
        match self.container(namespace) {
            Some(container) => format!("{}.{}", self.quote(container), self.quote(name)),
            None => self.quote(name),
        }
    }

    pub fn is_mysql(self) -> bool {
        matches!(self, Self::MySql | Self::MariaDb | Self::SingleStore)
    }

    pub(crate) fn is_postgres(self) -> bool {
        matches!(self, Self::Postgres | Self::Cockroach)
    }

    pub fn has_foreign_keys(self) -> bool {
        !matches!(self, Self::SingleStore | Self::ClickHouse)
    }

    pub(crate) fn has_checks(self) -> bool {
        self != Self::SingleStore
    }

    pub(crate) fn has_unique_indexes(self) -> bool {
        !matches!(self, Self::SingleStore | Self::ClickHouse)
    }

    pub(crate) fn has_partial_indexes(self) -> bool {
        self.is_postgres() || matches!(self, Self::Sqlite | Self::SqlServer)
    }

    /// Whether the kind of an index can be chosen.
    pub(crate) fn has_index_methods(self) -> bool {
        self.is_postgres() || self.is_mysql() || self == Self::ClickHouse
    }

    /// Comments that are part of the column and of the table.
    pub(crate) fn has_inline_comments(self) -> bool {
        self.is_mysql() || self == Self::ClickHouse
    }

    /// Comments set by a statement of their own.
    pub(crate) fn has_comment_statements(self) -> bool {
        self.is_postgres() || matches!(self, Self::DuckDb | Self::SqlServer)
    }

    /// Whether every foreign key of a table can be added once the table exists.
    pub fn can_add_foreign_keys(self) -> bool {
        self.has_foreign_keys() && !matches!(self, Self::Sqlite | Self::DuckDb)
    }

    /// Whether a foreign key may name a table that does not exist yet.
    pub fn accepts_missing_references(self) -> bool {
        self == Self::Sqlite
    }
}

/// What an engine uses when an index does not say, whatever the engine calls it.
pub(crate) fn is_default_method(method: &str) -> bool {
    matches!(
        method.to_ascii_lowercase().as_str(),
        "" | "btree" | "art" | "nonclustered"
    )
}

/// Whether the engine made up this name of a constraint. It is another one in
/// every database, so that it identifies nothing.
pub(crate) fn is_generated_name(name: &str, dialect: DdlDialect) -> bool {
    match dialect {
        DdlDialect::Sqlite => name.starts_with("sqlite_autoindex_"),
        DdlDialect::SqlServer => {
            let parts: Vec<&str> = name.split("__").collect();
            parts.len() >= 3
                && matches!(parts[0], "PK" | "UQ" | "CK" | "FK")
                && parts.last().is_some_and(|hash| {
                    hash.len() >= 8 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
        }
        _ => false,
    }
}
