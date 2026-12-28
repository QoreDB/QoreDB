// SPDX-License-Identifier: Apache-2.0

//! SQL that lists the rows of two copies of a table, told apart by their key.

use super::quote_ident;
use qore_core::branch::{Cell, DiffColumn, DiffRequest, RowChange, RowChangeKind};
use qore_core::error::EngineResult;

pub(super) trait Syntax {
    /// The exact content of a value, in a form that [`ChangeRow::cell`] reads.
    fn cell(&self, value: &str, data_type: &str) -> String;
    fn same_key(&self, left: &str, right: &str, data_type: &str) -> String;
    /// Stricter than the equality of the engine.
    fn differs(&self, left: &str, right: &str, data_type: &str) -> String;
    fn differs_from_default(&self, value: &str, default: &str) -> String;
    fn join(&self) -> &'static str;
}

pub(super) trait ChangeRow {
    fn cell(&self, index: usize, data_type: &str) -> EngineResult<Cell>;
    fn flag(&self, index: usize) -> EngineResult<bool>;
}

/// `w` is the newer copy and `b` the older one. The key is among the columns.
pub(super) struct Comparison<'a> {
    pub request: &'a DiffRequest,
    pub syntax: &'a (dyn Syntax + Sync),
    pub work: String,
    pub base: String,
}

impl Comparison<'_> {
    fn key_type(&self, name: &str) -> &str {
        self.request
            .columns
            .iter()
            .find(|column| column.name == name)
            .map_or("", |column| column.data_type.as_str())
    }

    fn same_key(&self) -> String {
        self.request
            .key
            .iter()
            .map(|column| {
                let data_type = self.key_type(column);
                let column = quote_ident(column);
                self.syntax
                    .same_key(&format!("w.{column}"), &format!("b.{column}"), data_type)
            })
            .collect::<Vec<_>>()
            .join(" AND ")
    }

    fn changed(&self) -> String {
        let conditions: Vec<String> = self
            .request
            .columns
            .iter()
            .map(|column| {
                let name = quote_ident(&column.name);
                let work = format!("w.{name}");
                if column.added {
                    let default = column.default_literal.as_deref().unwrap_or("NULL");
                    self.syntax.differs_from_default(&work, default)
                } else {
                    self.syntax
                        .differs(&work, &format!("b.{name}"), &column.data_type)
                }
            })
            .collect();
        format!("({})", conditions.join(" OR "))
    }

    fn rows(&self, kind: RowChangeKind) -> String {
        let (work, base, same_key) = (&self.work, &self.base, self.same_key());
        match kind {
            RowChangeKind::Inserted if self.request.added => format!("{work} w"),
            // The other table does not exist.
            _ if self.request.added => format!("{work} w WHERE 1 = 0"),
            RowChangeKind::Inserted => {
                format!("{work} w WHERE NOT EXISTS (SELECT 1 FROM {base} b WHERE {same_key})")
            }
            RowChangeKind::Updated => format!(
                "{work} w {} {base} b ON {same_key} WHERE {}",
                self.syntax.join(),
                self.changed()
            ),
            RowChangeKind::Deleted => {
                format!("{base} b WHERE NOT EXISTS (SELECT 1 FROM {work} w WHERE {same_key})")
            }
        }
    }

    pub fn count(&self, kind: RowChangeKind) -> String {
        format!("SELECT count(*) FROM {}", self.rows(kind))
    }

    pub fn select(&self, kind: RowChangeKind, offset: u64, limit: u64) -> String {
        let row = match kind {
            RowChangeKind::Deleted if !self.request.added => "b",
            _ => "w",
        };
        let cell = |row: &str, column: &DiffColumn| {
            self.syntax.cell(
                &format!("{row}.{}", quote_ident(&column.name)),
                &column.data_type,
            )
        };
        let key: Vec<String> = self
            .request
            .key
            .iter()
            .map(|column| format!("{row}.{}", quote_ident(column)))
            .collect();
        let mut fields: Vec<String> = key
            .iter()
            .zip(&self.request.key)
            .map(|(value, name)| self.syntax.cell(value, self.key_type(name)))
            .collect();
        if kind != RowChangeKind::Inserted {
            fields.extend(self.request.columns.iter().map(|column| {
                if column.added || self.request.added {
                    "NULL".to_string()
                } else {
                    cell("b", column)
                }
            }));
        }
        if kind != RowChangeKind::Deleted {
            fields.extend(self.request.columns.iter().map(|column| cell("w", column)));
            fields.extend(self.masked().map(|(_, column)| {
                let name = quote_ident(&column.name);
                format!(
                    "coalesce(CAST(w.{name} IN (SELECT {name} FROM {}) AS INTEGER), 0)",
                    self.base
                )
            }));
        }
        format!(
            "SELECT {} FROM {} ORDER BY {} LIMIT {limit} OFFSET {offset}",
            fields.join(", "),
            self.rows(kind),
            key.join(", ")
        )
    }

    /// Masked columns that the older copy has, with their rank.
    fn masked(&self) -> impl Iterator<Item = (usize, &DiffColumn)> {
        self.request
            .columns
            .iter()
            .enumerate()
            .filter(|(_, column)| {
                !self.request.added && !column.added && self.request.masked.contains(&column.name)
            })
    }

    pub fn read(&self, kind: RowChangeKind, row: &impl ChangeRow) -> EngineResult<RowChange> {
        let cells = |from: usize| {
            self.request
                .columns
                .iter()
                .enumerate()
                .map(|(rank, column)| row.cell(from + rank, &column.data_type))
                .collect::<EngineResult<Vec<Cell>>>()
        };
        let width = self.request.columns.len();
        let mut at = self.request.key.len();
        let key = self
            .request
            .key
            .iter()
            .enumerate()
            .map(|(rank, name)| row.cell(rank, self.key_type(name)))
            .collect::<EngineResult<Vec<Cell>>>()?;
        let mut before = None;
        if kind != RowChangeKind::Inserted {
            before = Some(cells(at)?);
            at += width;
        }
        let mut after = None;
        let mut substitutes = Vec::new();
        if kind != RowChangeKind::Deleted {
            after = Some(cells(at)?);
            at += width;
            for (rank, _) in self.masked() {
                if row.flag(at)? {
                    substitutes.push(rank);
                }
                at += 1;
            }
        }
        Ok(RowChange {
            kind,
            key,
            before,
            after,
            substitutes,
        })
    }
}
