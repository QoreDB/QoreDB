// SPDX-License-Identifier: Apache-2.0

//! Bytes are shown, exported and edited in base64, and come back as text.
//! Compared with a binary column, that text matches nothing; written to it, it
//! is stored as its own characters.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use qore_core::{ColumnFilter, EngineError, EngineResult, FilterOperator, RowData, Value};

/// What `text` stands for in a binary column: base64, or hexadecimal after `\x`.
pub(crate) fn from_text(text: &str) -> Option<Vec<u8>> {
    let Some(digits) = text.strip_prefix("\\x") else {
        return STANDARD.decode(text).ok();
    };
    if digits.len() % 2 != 0 || !digits.is_ascii() {
        return None;
    }
    (0..digits.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&digits[at..at + 2], 16).ok())
        .collect()
}

pub(crate) fn has_text(row: &RowData) -> bool {
    row.columns
        .values()
        .any(|value| matches!(value, Value::Text(_)))
}

/// `row` with the bytes of its `binary` columns. Text that is not bytes is refused.
pub(crate) fn restore<'a>(
    row: &'a RowData,
    binary: &HashSet<String>,
) -> EngineResult<Cow<'a, RowData>> {
    let mut restored = Cow::Borrowed(row);
    for (column, value) in &row.columns {
        let Value::Text(text) = value else { continue };
        if !binary.contains(column) {
            continue;
        }
        let bytes = from_text(text).ok_or_else(|| {
            EngineError::validation(format!(
                "Column \"{column}\" holds bytes: write them in base64, or in hexadecimal after \\x"
            ))
        })?;
        restored
            .to_mut()
            .columns
            .insert(column.clone(), Value::Bytes(bytes));
    }
    Ok(restored)
}

/// Whether `filter` compares a whole value, which may then be that of a binary column.
fn compares_text(filter: &ColumnFilter) -> bool {
    use FilterOperator::{Eq, Gt, Gte, Lt, Lte, Neq};
    matches!(filter.operator, Eq | Neq | Gt | Gte | Lt | Lte)
        && matches!(filter.value, Value::Text(_))
}

pub(crate) fn may_filter(filters: &Option<Vec<ColumnFilter>>) -> bool {
    filters.iter().flatten().any(compares_text)
}

/// Text that is not bytes stays: a filter may be on its way to being typed.
pub(crate) fn restore_filters(filters: &mut Option<Vec<ColumnFilter>>, binary: &HashSet<String>) {
    for filter in filters.iter_mut().flatten() {
        if !compares_text(filter) || !binary.contains(&filter.column) {
            continue;
        }
        if let Some(bytes) = filter.value.as_text().and_then(from_text) {
            filter.value = Value::Bytes(bytes);
        }
    }
}

/// The value to look for in `column`, which the caller read somewhere else.
pub(crate) fn restore_key(value: &Value, column: &str, binary: &HashSet<String>) -> Value {
    match value.as_text().filter(|_| binary.contains(column)) {
        Some(text) => from_text(text).map_or_else(|| value.clone(), Value::Bytes),
        None => value.clone(),
    }
}

/// Binary columns of the tables that a session writes to. Kept for a moment:
/// an import inserts its rows one at a time.
#[derive(Default)]
pub(crate) struct BinaryColumns(Mutex<HashMap<(String, String), (Instant, Arc<HashSet<String>>)>>);

impl BinaryColumns {
    const KEPT_FOR: Duration = Duration::from_secs(20);

    pub(crate) fn get(&self, scope: &str, table: &str) -> Option<Arc<HashSet<String>>> {
        let known = self.0.lock().ok()?;
        let (since, columns) = known.get(&(scope.to_string(), table.to_string()))?;
        (since.elapsed() < Self::KEPT_FOR).then(|| Arc::clone(columns))
    }

    pub(crate) fn set(
        &self,
        scope: &str,
        table: &str,
        columns: HashSet<String>,
    ) -> Arc<HashSet<String>> {
        let columns = Arc::new(columns);
        if let Ok(mut known) = self.0.lock() {
            known.retain(|_, (since, _)| since.elapsed() < Self::KEPT_FOR);
            known.insert(
                (scope.to_string(), table.to_string()),
                (Instant::now(), Arc::clone(&columns)),
            );
        }
        columns
    }

    /// A statement may have changed a table.
    pub(crate) fn forget(&self) {
        if let Ok(mut known) = self.0.lock() {
            known.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_come_back_from_what_was_shown() {
        let shown = Value::Bytes(vec![0, 255, 16]).to_json();
        assert_eq!(from_text(shown.as_str().unwrap()), Some(vec![0, 255, 16]));
        assert_eq!(from_text("\\x00fF10"), Some(vec![0, 255, 16]));
        assert_eq!(from_text(""), Some(vec![]));
        for text in ["hello", "\\x1", "\\xzz", "\\xéa"] {
            assert_eq!(from_text(text), None, "{text}");
        }
    }

    #[test]
    fn only_binary_columns_are_read_as_bytes() {
        let binary = HashSet::from(["id".to_string()]);
        let mut row = RowData::new();
        row.columns.insert("id".into(), Value::Text("AP8Q".into()));
        row.columns
            .insert("name".into(), Value::Text("AP8Q".into()));
        let restored = restore(&row, &binary).unwrap();
        assert!(matches!(&restored.columns["id"], Value::Bytes(b) if b == &[0, 255, 16]));
        assert!(matches!(&restored.columns["name"], Value::Text(_)));

        row.columns
            .insert("id".into(), Value::Text("not bytes".into()));
        assert!(restore(&row, &binary).is_err());
    }
}
