// SPDX-License-Identifier: Apache-2.0

//! QoreDrivers — Database driver implementations for QoreCore.
//!
//! Contains all driver implementations (PostgreSQL, MySQL, SQLite, MongoDB,
//! Redis, DuckDB, SQL Server, CockroachDB, MariaDB), session management,
//! SSH tunneling, and query tracking.

#[cfg(any(feature = "driver-sqlite", feature = "driver-duckdb"))]
mod branch;
#[cfg(any(
    feature = "driver-sqlite",
    feature = "driver-duckdb",
    feature = "driver-sqlserver",
    feature = "sqlx-mysql"
))]
mod bytes;
#[cfg(any(feature = "driver-cassandra", feature = "driver-scylladb"))]
pub mod cassandra_safety;
pub mod clickhouse_safety;
#[cfg(any(
    feature = "driver-sqlite",
    feature = "driver-duckdb",
    feature = "driver-motherduck"
))]
mod create_table_sql;
pub mod drivers;
pub mod fulltext_strategy;
pub mod mongo_pipeline;
pub mod mongo_safety;
pub mod mongo_shell;
#[cfg(any(
    feature = "driver-sqlite",
    feature = "driver-sqlserver",
    feature = "sqlx-mysql",
    feature = "sqlx-postgres"
))]
mod pinned;
pub mod proxy;
pub mod query_manager;
pub mod redis_safety;
pub mod schema_export;
pub mod session_manager;
pub mod ssh_tunnel;

// Re-exports for convenience
pub use query_manager::QueryManager;
pub use session_manager::SessionManager;
