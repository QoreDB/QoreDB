// SPDX-License-Identifier: BUSL-1.1

//! Masking chosen by the user for a branch (Pro), on top of what is detected.
//! The callers check the licence.

use qore_core::branch::{MaskStrategy, TableRef};
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaskRule {
    pub table: TableRef,
    pub column: String,
    pub strategy: MaskStrategy,
}
