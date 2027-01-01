// SPDX-License-Identifier: Apache-2.0

//! Decides which columns a branch masks: those whose name looks sensitive,
//! those that the connection masks, and those that reference them.

use std::collections::{BTreeMap, HashMap, HashSet};

use qore_core::branch::{BranchEngine, BranchTable, ColumnMask, MaskKind, MaskStrategy, TableRef};
use qore_core::masking::ConnectionMasking;
use qore_core::sensitive::is_sensitive_column;
use qore_core::types::TableSchema;
use serde::Serialize;

use super::rules::MaskRule;

/// Why a group is masked, from the weakest reason to the strongest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MaskReason {
    Detected,
    Rule,
    /// The connection masks it: a branch must not be a way around that.
    Connection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MaskProblem {
    /// No substitute exists for its type, and it cannot be empty.
    Unsupported,
    /// Computed from a column that is not masked.
    Computed,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedColumn {
    pub table: TableRef,
    pub column: String,
    pub data_type: String,
}

/// Columns that reference one another: masked together or not at all.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaskGroup {
    pub id: String,
    pub columns: Vec<PlannedColumn>,
    pub reason: MaskReason,
    pub strategy: MaskStrategy,
    /// Left as in the source, at the request of the user.
    pub is_lifted: bool,
    pub problem: Option<MaskProblem>,
    #[serde(skip)]
    limit: Option<u64>,
}

impl MaskGroup {
    pub fn is_masked(&self) -> bool {
        !self.is_lifted && self.problem.is_none()
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchPlan {
    pub groups: Vec<MaskGroup>,
    /// Columns that nothing marks as sensitive.
    pub clear: Vec<PlannedColumn>,
}

impl BranchPlan {
    pub fn masks(&self) -> Vec<ColumnMask> {
        self.groups
            .iter()
            .filter(|group| group.is_masked())
            .flat_map(|group| {
                group.columns.iter().map(|column| ColumnMask {
                    table: column.table.clone(),
                    column: column.column.clone(),
                    strategy: group.strategy,
                    group: group.id.clone(),
                    limit: group.limit,
                })
            })
            .collect()
    }

    pub fn is_blocked(&self) -> bool {
        self.groups
            .iter()
            .any(|group| group.problem.is_some() && !group.is_lifted)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum PlanError {
    /// A choice names something that the database no longer has.
    UnknownGroup,
    /// The connection itself masks it.
    Required,
}

struct Column {
    planned: PlannedColumn,
    kind: Option<MaskKind>,
    limit: Option<u64>,
    can_be_empty: bool,
    /// Is a key on its own, or belongs to a foreign one.
    is_linked: bool,
    generated: Option<String>,
}

impl Column {
    /// `address_id`: the row that holds the address, and not the address. `ssn`
    /// is data, even as a key.
    fn is_identifier(&self) -> bool {
        let data_type = self.planned.data_type.to_ascii_uppercase();
        let name = self.planned.column.to_ascii_lowercase();
        let named_for = ["uuid", "guid", "id"]
            .iter()
            .find_map(|suffix| name.strip_suffix(suffix));
        // `tax_id` is no longer sensitive without its end.
        self.is_linked
            && named_for.is_some_and(is_sensitive_column)
            && match self.kind {
                Some(MaskKind::Integer | MaskKind::Uuid) => true,
                Some(MaskKind::Dynamic) => {
                    data_type.contains("INT")
                        || data_type.contains("UUID")
                        || data_type.contains("GUID")
                }
                _ => false,
            }
    }

    fn is_boolean(&self) -> bool {
        self.planned
            .data_type
            .to_ascii_uppercase()
            .starts_with("BOOL")
    }

    fn reason(&self, masking: &ConnectionMasking, rules: &[MaskRule]) -> Option<MaskReason> {
        let PlannedColumn { table, column, .. } = &self.planned;
        let fields = nested_names(&self.planned.data_type);
        let mut names = std::iter::once(column).chain(&fields);
        if names.any(|name| masking.mode_for(Some(&table.name), name).is_some()) {
            return Some(MaskReason::Connection);
        }
        if rules
            .iter()
            .any(|rule| rule.table == *table && rule.column == *column)
        {
            return Some(MaskReason::Rule);
        }
        let is_sensitive =
            is_sensitive_column(column) && !self.is_identifier() && !self.is_boolean();
        (is_sensitive || fields.iter().any(|name| is_sensitive_column(name)))
            .then_some(MaskReason::Detected)
    }
}

/// Names of the fields of a structured type, at every depth:
/// `STRUCT(email VARCHAR, "home town" VARCHAR)[]`.
fn nested_names(data_type: &str) -> Vec<String> {
    let mut names = Vec::new();
    if !data_type.contains("STRUCT(") && !data_type.contains("UNION(") {
        return names;
    }
    let mut chars = data_type.chars().peekable();
    // A name comes first within the parentheses, and before its type.
    let mut is_first = false;
    while let Some(c) = chars.next() {
        match c {
            '(' | ',' => is_first = true,
            ' ' => {}
            '\'' | '"' => {
                let mut name = String::new();
                while let Some(next) = chars.next() {
                    if next == c && chars.next_if_eq(&c).is_none() {
                        break;
                    }
                    name.push(next);
                }
                if c == '"' && is_first {
                    names.push(name);
                }
                is_first = false;
            }
            _ => {
                let mut name = String::from(c);
                while let Some(next) =
                    chars.next_if(|next| !matches!(next, ' ' | '(' | ')' | ',' | '"' | '\''))
                {
                    name.push(next);
                }
                if is_first && chars.peek() == Some(&' ') {
                    names.push(name);
                }
                is_first = false;
            }
        }
    }
    names
}

/// Tables whose columns reference one another, as sets of ranks.
struct Links(Vec<usize>);

impl Links {
    fn root(&mut self, mut rank: usize) -> usize {
        while self.0[rank] != rank {
            self.0[rank] = self.0[self.0[rank]];
            rank = self.0[rank];
        }
        rank
    }

    fn join(&mut self, left: usize, right: usize) {
        let (left, right) = (self.root(left), self.root(right));
        self.0[left.max(right)] = left.min(right);
    }
}

fn group_id(column: &PlannedColumn) -> String {
    let quoted = |name: &str| format!("\"{}\"", name.replace('"', "\"\""));
    column
        .table
        .schema
        .iter()
        .chain([&column.table.name, &column.column])
        .map(|name| quoted(name))
        .collect::<Vec<_>>()
        .join(".")
}

/// Whether an expression names a column, quoted or not.
fn mentions(expression: &str, column: &str) -> bool {
    let (expression, column) = (expression.to_lowercase(), column.to_lowercase());
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    expression.match_indices(&column).any(|(at, found)| {
        !expression[..at].chars().next_back().is_some_and(is_word)
            && !expression[at + found.len()..]
                .chars()
                .next()
                .is_some_and(is_word)
    })
}

pub fn plan(
    engine: &dyn BranchEngine,
    tables: &[(BranchTable, TableSchema)],
    masking: &ConnectionMasking,
    lifted: &[String],
    rules: &[MaskRule],
) -> Result<BranchPlan, PlanError> {
    let mut columns: Vec<Column> = Vec::new();
    // Names are not case-sensitive in these engines.
    let mut ranks: HashMap<(TableRef, String), usize> = HashMap::new();
    let folded = |table: &TableRef| TableRef {
        schema: table.schema.as_ref().map(|schema| schema.to_lowercase()),
        name: table.name.to_lowercase(),
    };
    for (table, schema) in tables {
        for column in &schema.columns {
            let is_key = match &schema.primary_key {
                Some(key) => *key == [column.name.clone()],
                None => column.is_primary_key,
            };
            ranks.insert(
                (folded(&table.table), column.name.to_lowercase()),
                columns.len(),
            );
            columns.push(Column {
                kind: engine.mask_kind(&column.data_type),
                limit: engine.integer_limit(&column.data_type),
                can_be_empty: column.nullable && !column.is_primary_key,
                is_linked: is_key,
                generated: column
                    .generated
                    .as_ref()
                    .map(|generated| generated.expression.clone()),
                planned: PlannedColumn {
                    table: table.table.clone(),
                    column: column.name.clone(),
                    data_type: column.data_type.clone(),
                },
            });
        }
    }

    let mut links = Links((0..columns.len()).collect());
    for (table, schema) in tables {
        for key in &schema.foreign_keys {
            let target = folded(&TableRef {
                schema: table.table.schema.clone(),
                name: key.referenced_table.clone(),
            });
            // `REFERENCES t`: the key of the other table, whatever it is.
            let referenced = match key.referenced_column.as_str() {
                "" => tables
                    .iter()
                    .find(|(other, _)| folded(&other.table) == target)
                    .and_then(|(_, schema)| schema.primary_key.as_ref())
                    .and_then(|key_columns| key_columns.get(key.position as usize))
                    .cloned()
                    .unwrap_or_default(),
                name => name.to_string(),
            };
            let from = ranks.get(&(folded(&table.table), key.column.to_lowercase()));
            let to = ranks.get(&(target, referenced.to_lowercase()));
            if let (Some(&from), Some(&to)) = (from, to) {
                columns[from].is_linked = true;
                columns[to].is_linked = true;
                links.join(from, to);
            }
        }
    }

    let mut sets: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for rank in 0..columns.len() {
        if columns[rank].generated.is_none() {
            sets.entry(links.root(rank)).or_default().push(rank);
        }
    }

    let mut known: HashSet<String> = HashSet::new();
    let mut groups = Vec::new();
    let mut clear = Vec::new();
    let mut masked: HashSet<usize> = HashSet::new();
    let is_lifted = |id: &str, reason: MaskReason| {
        let is_lifted = lifted.iter().any(|lifted| lifted == id);
        if is_lifted && reason == MaskReason::Connection {
            return Err(PlanError::Required);
        }
        Ok(is_lifted)
    };
    for members in sets.into_values() {
        let reason = members
            .iter()
            .filter_map(|&rank| columns[rank].reason(masking, rules))
            .max();
        let Some(reason) = reason else {
            clear.extend(members.iter().map(|&rank| columns[rank].planned.clone()));
            continue;
        };
        let mut planned: Vec<PlannedColumn> = members
            .iter()
            .map(|&rank| columns[rank].planned.clone())
            .collect();
        planned.sort();
        let kinds: HashSet<Option<String>> = members
            .iter()
            .map(|&rank| columns[rank].kind.map(|kind| format!("{kind:?}")))
            .collect();
        let has_substitutes = kinds.len() == 1 && !kinds.contains(&None);
        let wants_empty = rules.iter().any(|rule| {
            rule.strategy == MaskStrategy::Null
                && planned
                    .iter()
                    .any(|column| column.table == rule.table && column.column == rule.column)
        });
        let can_be_empty = members.iter().all(|&rank| columns[rank].can_be_empty);
        let strategy = if wants_empty || !has_substitutes {
            MaskStrategy::Null
        } else {
            MaskStrategy::Substitute
        };
        let id = group_id(&planned[0]);
        known.insert(id.clone());
        let group = MaskGroup {
            is_lifted: is_lifted(&id, reason)?,
            id,
            columns: planned,
            reason,
            strategy,
            problem: (strategy == MaskStrategy::Null && !can_be_empty)
                .then_some(MaskProblem::Unsupported),
            limit: members.iter().filter_map(|&rank| columns[rank].limit).min(),
        };
        if group.is_masked() {
            masked.extend(&members);
        }
        groups.push(group);
    }

    // What a masked column computes is masked with it.
    for column in &columns {
        let Some(expression) = &column.generated else {
            continue;
        };
        let reason = column.reason(masking, rules);
        let exposes = columns.iter().enumerate().any(|(rank, other)| {
            other.planned.table == column.planned.table
                && other.planned.column != column.planned.column
                && !masked.contains(&rank)
                && mentions(expression, &other.planned.column)
        });
        let Some(reason) = reason.filter(|_| exposes) else {
            clear.push(column.planned.clone());
            continue;
        };
        let id = group_id(&column.planned);
        known.insert(id.clone());
        groups.push(MaskGroup {
            is_lifted: is_lifted(&id, reason)?,
            id,
            columns: vec![column.planned.clone()],
            reason,
            strategy: MaskStrategy::Null,
            problem: Some(MaskProblem::Computed),
            limit: None,
        });
    }

    if lifted.iter().any(|id| !known.contains(id)) {
        return Err(PlanError::UnknownGroup);
    }
    for rule in rules {
        let key = (folded(&rule.table), rule.column.to_lowercase());
        if !ranks.contains_key(&key) {
            return Err(PlanError::UnknownGroup);
        }
    }
    groups.sort_by(|left, right| left.columns.cmp(&right.columns));
    clear.sort();
    Ok(BranchPlan { groups, clear })
}
