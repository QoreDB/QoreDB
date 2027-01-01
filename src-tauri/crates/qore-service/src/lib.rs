// SPDX-License-Identifier: Apache-2.0

//! QoreService — Tauri-free service layer shared by every QorePlatform surface
//! (desktop, CLI, MCP, server).

pub mod agent_access;
pub mod agent_tools;
pub mod branches;
pub mod cache;
pub mod ci_runner;
pub mod connection;
pub mod context;
pub mod contracts;
pub mod error;
#[cfg(feature = "federation")]
pub mod federation;
pub mod governance;
pub mod interceptor;
pub mod license;
pub mod local_files;
pub mod masking_guard;
pub mod metrics;
pub mod migrations;
pub mod mutation;
pub mod paths;
pub mod policy;
pub mod query;
pub mod ratelimit;
pub mod replay;
pub mod schema_diff;
pub mod schema_search;
pub mod script;
pub mod sensitive;
pub mod table_ddl;
pub mod vault;
pub mod virtual_relations;
pub mod workspace;

pub use context::ServiceContext;
pub use error::ServiceError;
