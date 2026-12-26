// SPDX-License-Identifier: Apache-2.0

// Data Engine Module — Facade
//
// This module re-exports everything for backwards compatibility so that existing
// `use crate::engine::*` imports continue to work without changes.

pub mod error {
    pub use qore_core::error::*;
}
pub mod traits {
    pub use qore_core::traits::*;
}
pub mod types {
    pub use qore_core::types::*;
}
pub mod registry {
    pub use qore_core::registry::*;
}
pub mod sql_safety {
    pub use qore_sql::safety::*;
}
pub mod sql_generator {
    pub use qore_sql::generator::*;
}
pub mod connection_url {
    pub use qore_sql::connection_url::*;
}
pub mod drivers {
    pub use qore_drivers::drivers::*;
}
pub mod fulltext_strategy {
    pub use qore_drivers::fulltext_strategy::*;
}
pub mod mongo_safety {
    pub use qore_drivers::mongo_safety::*;
}
pub mod proxy {
    pub use qore_drivers::proxy::*;
}
pub mod query_manager {
    pub use qore_drivers::query_manager::*;
}
pub mod redis_safety {
    pub use qore_drivers::redis_safety::*;
}
pub mod clickhouse_safety {
    pub use qore_drivers::clickhouse_safety::*;
}
pub mod schema_export {
    pub use qore_drivers::schema_export::*;
}
pub mod session_manager {
    pub use qore_drivers::session_manager::*;
}
pub mod ssh_tunnel {
    pub use qore_drivers::ssh_tunnel::*;
}
#[cfg(test)]
pub mod testing {
    pub use qore_core::testing::*;
}

pub use qore_core::error::EngineError;
pub use qore_core::registry::DriverRegistry;
pub use qore_core::traits::DataEngine;
pub use qore_core::types::*;
pub use qore_drivers::query_manager::QueryManager;
pub use qore_drivers::session_manager::SessionManager;
