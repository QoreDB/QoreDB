// SPDX-License-Identifier: BUSL-1.1

//! The changes of a branch looked at together: which ones cannot go back
//! without the others, and in what order the rest runs.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use qore_core::branch::{
    Cell, DiffColumn, DiffRequest, RowChange, RowChangeKind, RowLink, TableRef,
};
use qore_core::types::{ForeignKey, TableSchema};

use super::changes::SourceRows;
use super::return_script::ExclusionReason;
use crate::error::ServiceError;

pub(super) enum RowState {
    /// The statement that brings it back.
    Written(String),
    Applied,
    Excluded(ExclusionReason),
}

impl RowState {
    fn is_written(&self) -> bool {
        matches!(self, RowState::Written(_))
    }
}

/// A foreign key, by the ranks of its columns.
struct Link {
    columns: Vec<usize>,
    parent: TableRef,
    parent_columns: Vec<String>,
}

pub(super) struct TableChanges {
    pub request: DiffRequest,
    pub changes: Vec<RowChange>,
    /// One for each change.
    pub states: Vec<RowState>,
    links: Vec<Link>,
    uniques: Vec<Vec<usize>>,
}

/// Names are not case-sensitive in these engines.
fn is_same_table(left: &TableRef, right: &TableRef) -> bool {
    let schema = |table: &TableRef| table.schema.clone().unwrap_or_default();
    left.name.eq_ignore_ascii_case(&right.name) && schema(left).eq_ignore_ascii_case(&schema(right))
}

/// The columns of a schema come one by one, the first of a key at position 0.
fn grouped(keys: &[ForeignKey]) -> Vec<&[ForeignKey]> {
    keys.chunk_by(|_, next| next.position > 0).collect()
}

fn parent_of(child: &TableRef, key: &ForeignKey) -> TableRef {
    TableRef {
        schema: child.schema.clone(),
        name: key.referenced_table.clone(),
    }
}

/// The values of these columns, unless one is empty: it then matches nothing.
fn values_at<'a>(cells: &'a [Cell], ranks: &[usize]) -> Option<Vec<&'a Cell>> {
    let values: Vec<&Cell> = ranks.iter().map(|&rank| &cells[rank]).collect();
    (!values.contains(&&Cell::Null)).then_some(values)
}

/// The values that a change takes away from these columns.
fn leaves<'a>(change: &'a RowChange, ranks: &[usize]) -> Option<Vec<&'a Cell>> {
    let before = values_at(change.before.as_ref()?, ranks)?;
    let stays = change
        .after
        .as_ref()
        .is_some_and(|after| values_at(after, ranks).as_ref() == Some(&before));
    (!stays).then_some(before)
}

/// The values that a change brings to these columns.
fn brings<'a>(change: &'a RowChange, ranks: &[usize]) -> Option<Vec<&'a Cell>> {
    let after = values_at(change.after.as_ref()?, ranks)?;
    let was_there = change
        .before
        .as_ref()
        .is_some_and(|before| values_at(before, ranks).as_ref() == Some(&after));
    (!was_there).then_some(after)
}

impl TableChanges {
    pub fn new(request: DiffRequest, changes: Vec<RowChange>, schema: &TableSchema) -> Self {
        let ranks = |names: Vec<&String>| -> Option<Vec<usize>> {
            let mut columns = names.into_iter().map(|name| {
                let mut known = request.columns.iter();
                known.position(|column| column.name.eq_ignore_ascii_case(name))
            });
            columns.by_ref().collect()
        };
        let links = grouped(&schema.foreign_keys)
            .into_iter()
            .filter_map(|key| {
                Some(Link {
                    columns: ranks(key.iter().map(|part| &part.column).collect())?,
                    parent: parent_of(&request.table, &key[0]),
                    parent_columns: key
                        .iter()
                        .map(|part| part.referenced_column.clone())
                        .collect(),
                })
            })
            .collect();
        let uniques = schema
            .indexes
            .iter()
            .filter(|index| index.is_unique && !index.columns.is_empty())
            // A partial index does not bind every row.
            .filter(|index| index.predicate.is_none())
            .filter_map(|index| ranks(index.columns.iter().collect()))
            .collect();
        Self {
            states: Vec::new(),
            links,
            uniques,
            request,
            changes,
        }
    }

    pub fn is_link(&self, rank: usize) -> bool {
        self.links.iter().any(|link| link.columns.contains(&rank))
    }

    pub fn has_statements(&self) -> bool {
        self.states.iter().any(RowState::is_written)
    }

    fn written(&self) -> impl Iterator<Item = (usize, &RowChange)> {
        self.changes
            .iter()
            .enumerate()
            .filter(|(rank, _)| self.states[*rank].is_written())
    }

    fn is_key(&self, rank: usize) -> bool {
        self.request.key.contains(&self.request.columns[rank].name)
    }

    fn ranks_of(&self, names: &[String]) -> Option<Vec<usize>> {
        names
            .iter()
            .map(|name| {
                let mut columns = self.request.columns.iter();
                columns.position(|column| column.name.eq_ignore_ascii_case(name))
            })
            .collect()
    }

    fn key_columns(&self) -> Vec<DiffColumn> {
        let columns = self.request.columns.iter();
        let find = |name: &String| columns.clone().find(|column| column.name == *name);
        self.request.key.iter().filter_map(find).cloned().collect()
    }

    /// What a column receives, where it could come from a mask. A key and a
    /// reference have their own values.
    fn received(&self, column: usize) -> Vec<(usize, String)> {
        if self.is_key(column) || self.is_link(column) {
            return Vec::new();
        }
        self.written()
            .filter_map(|(rank, change)| {
                let cell = &change.after.as_ref()?[column];
                let is_new = change
                    .before
                    .as_ref()
                    .is_none_or(|before| before[column] != *cell);
                Some((rank, cell.telling().filter(|_| is_new)?))
            })
            .collect()
    }
}

/// What a deletion in the source would take with it.
struct Dependents {
    /// The deletion: its table, then its rank.
    parent: (usize, usize),
    /// The change that takes the row away first, `None` when there is none.
    child: Option<(usize, usize)>,
}

pub(super) struct SettledChanges {
    /// Each table after those that it references.
    pub tables: Vec<TableChanges>,
}

/// What the source says of the values that the changes bring to a table.
#[derive(Default)]
struct Lookup {
    /// For each link, the values that no row of its parent holds.
    absent: Vec<HashSet<Vec<Cell>>>,
    /// For each unique key, the values that a row already holds.
    taken: Vec<HashSet<Vec<Cell>>>,
}

impl SettledChanges {
    pub fn telling_contents(&self) -> HashSet<String> {
        self.tables
            .iter()
            .flat_map(|table| {
                (0..table.request.columns.len()).flat_map(|column| table.received(column))
            })
            .map(|(_, content)| content)
            .collect()
    }

    /// Two numbers may be equal by chance. A column that receives substitutes for
    /// half of its values or more did not get them that way.
    pub fn hold_back_copies(&mut self, substitutes: &HashSet<String>) {
        for table in &mut self.tables {
            for column in 0..table.request.columns.len() {
                let received = table.received(column);
                let copied: Vec<usize> = received
                    .iter()
                    .filter(|(_, content)| substitutes.contains(content))
                    .map(|(rank, _)| *rank)
                    .collect();
                if copied.len() * 2 >= received.len() {
                    for rank in copied {
                        table.states[rank] = RowState::Excluded(ExclusionReason::MaskedValue);
                    }
                }
            }
        }
    }

    /// A row whose key changed reads as a deletion and an insertion. With masked
    /// columns, the second cannot give back what the first removes.
    pub fn hold_back_moved_rows(&mut self) {
        for table in &mut self.tables {
            let columns = 0..table.request.columns.len();
            let masked: Vec<usize> = columns
                .clone()
                .filter(|&rank| {
                    let name = &table.request.columns[rank].name;
                    table.request.masked.contains(name)
                })
                .collect();
            if masked.is_empty() {
                continue;
            }
            let others: Vec<usize> = columns.filter(|&rank| !table.is_key(rank)).collect();
            let content = |cells: &[Cell]| -> Option<Vec<Cell>> {
                let cells: Vec<Cell> = others.iter().map(|&rank| cells[rank].clone()).collect();
                cells
                    .iter()
                    .any(|cell| *cell != Cell::Null)
                    .then_some(cells)
            };
            let mut same_mask: HashSet<(usize, String)> = HashSet::new();
            let mut same_content: HashMap<Vec<Cell>, Vec<usize>> = HashMap::new();
            for (rank, change) in table.changes.iter().enumerate() {
                let (RowChangeKind::Inserted, Some(after)) = (change.kind, &change.after) else {
                    continue;
                };
                match &table.states[rank] {
                    RowState::Applied => continue,
                    RowState::Excluded(_) => same_mask.extend(
                        masked
                            .iter()
                            .filter_map(|&column| Some((column, after[column].telling()?))),
                    ),
                    RowState::Written(_) => {}
                }
                if let Some(content) = content(after) {
                    same_content.entry(content).or_default().push(rank);
                }
            }
            let mut held_back = Vec::new();
            for (rank, change) in table.written() {
                let (RowChangeKind::Deleted, Some(before)) = (change.kind, &change.before) else {
                    continue;
                };
                let copies = content(before).and_then(|content| same_content.get(&content));
                let is_moved = copies.is_some()
                    || masked.iter().any(|&column| {
                        let content = before[column].telling();
                        content.is_some_and(|content| same_mask.contains(&(column, content)))
                    });
                if is_moved {
                    held_back.push(rank);
                    held_back.extend(copies.into_iter().flatten());
                }
            }
            for rank in held_back {
                if table.states[rank].is_written() {
                    table.states[rank] = RowState::Excluded(ExclusionReason::KeyChanged);
                }
            }
        }
    }

    fn position(&self, table: &TableRef) -> Option<usize> {
        self.tables
            .iter()
            .position(|known| is_same_table(&known.request.table, table))
    }

    /// Rows of the source that reference the ones to delete. The branch only
    /// knows those that existed when it was created.
    async fn dependents(&self, source: &SourceRows) -> Result<Vec<Dependents>, ServiceError> {
        let mut found = Vec::new();
        for (parent, deleted) in self.tables.iter().enumerate() {
            let (ranks, keys): (Vec<usize>, Vec<Vec<Cell>>) = deleted
                .written()
                .filter(|(_, change)| change.kind == RowChangeKind::Deleted)
                .map(|(rank, change)| (rank, change.key.clone()))
                .unzip();
            if keys.is_empty() {
                continue;
            }
            for (child, (_, schema)) in &source.tables {
                for key in grouped(&schema.foreign_keys) {
                    if !is_same_table(&parent_of(child, &key[0]), &deleted.request.table) {
                        continue;
                    }
                    let changed = self.position(child);
                    let link = RowLink {
                        parent: deleted.request.table.clone(),
                        parent_key: deleted.key_columns(),
                        child: child.clone(),
                        child_key: changed
                            .map(|table| self.tables[table].key_columns())
                            .unwrap_or_default(),
                        columns: key
                            .iter()
                            .map(|part| (part.column.clone(), part.referenced_column.clone()))
                            .collect(),
                    };
                    let names: Vec<String> = key.iter().map(|part| part.column.clone()).collect();
                    let removals: HashMap<&[Cell], (usize, usize)> = changed
                        .into_iter()
                        .flat_map(|at| {
                            let table = &self.tables[at];
                            let columns = table.ranks_of(&names).unwrap_or_default();
                            table.written().filter_map(move |(rank, change)| {
                                leaves(change, &columns)
                                    .map(|_| (change.key.as_slice(), (at, rank)))
                            })
                        })
                        .collect();
                    let rows = source
                        .engine()?
                        .referencing_rows(source.file.session, &link, &keys)
                        .await?;
                    found.extend(rows.into_iter().map(|(rank, key)| Dependents {
                        parent: (parent, ranks[rank]),
                        child: removals.get(key.as_slice()).copied(),
                    }));
                }
            }
        }
        Ok(found)
    }

    /// The values that the changes bring to these columns, each with whether a
    /// row of `table` holds it in the source, in `names`.
    async fn brought(
        &self,
        source: &SourceRows,
        changes: &TableChanges,
        ranks: &[usize],
        table: &TableRef,
        names: &[String],
    ) -> Result<Vec<(Vec<Cell>, bool)>, ServiceError> {
        let values: HashSet<Vec<Cell>> = changes
            .written()
            .filter_map(|(_, change)| brings(change, ranks))
            .map(|values| values.into_iter().cloned().collect())
            .collect();
        let values: Vec<Vec<Cell>> = values.into_iter().collect();
        if values.is_empty() {
            return Ok(Vec::new());
        }
        let known = source
            .tables
            .iter()
            .find(|(known, _)| is_same_table(known, table));
        let Some((known, (_, schema))) = known else {
            return Ok(values.into_iter().map(|values| (values, false)).collect());
        };
        let columns: Option<Vec<DiffColumn>> = names
            .iter()
            .map(|name| {
                let mut columns = schema.columns.iter();
                let column = columns.find(|column| column.name.eq_ignore_ascii_case(name))?;
                Some(DiffColumn {
                    name: column.name.clone(),
                    data_type: column.data_type.clone(),
                    added: false,
                    default_literal: None,
                })
            })
            .collect();
        // The migration adds them: no row of the source has a value there yet.
        let Some(columns) = columns else {
            return Ok(values.into_iter().map(|values| (values, false)).collect());
        };
        let key: Vec<String> = columns.iter().map(|column| column.name.clone()).collect();
        let rows = source
            .engine()?
            .read_rows(source.file.session, known, &key, &columns, &values)
            .await?;
        Ok(values
            .into_iter()
            .zip(rows.iter().map(Option::is_some))
            .collect())
    }

    async fn look_up(&self, source: &SourceRows) -> Result<Vec<Lookup>, ServiceError> {
        let mut found = Vec::with_capacity(self.tables.len());
        for table in &self.tables {
            let mut lookup = Lookup::default();
            for link in &table.links {
                let brought = self
                    .brought(
                        source,
                        table,
                        &link.columns,
                        &link.parent,
                        &link.parent_columns,
                    )
                    .await?;
                let absent = brought.into_iter().filter(|(_, is_there)| !is_there);
                lookup
                    .absent
                    .push(absent.map(|(values, _)| values).collect());
            }
            for unique in &table.uniques {
                let columns = &table.request.columns;
                let names: Vec<String> = unique
                    .iter()
                    .map(|&rank| columns[rank].name.clone())
                    .collect();
                let brought = self
                    .brought(source, table, unique, &table.request.table, &names)
                    .await?;
                let taken = brought.into_iter().filter(|(_, is_there)| *is_there);
                lookup.taken.push(taken.map(|(values, _)| values).collect());
            }
            found.push(lookup);
        }
        Ok(found)
    }

    /// The referenced values that the script itself gives to the source.
    fn values_given(&self, link: &Link) -> HashSet<Vec<&Cell>> {
        let Some(parent) = self.position(&link.parent).map(|at| &self.tables[at]) else {
            return HashSet::new();
        };
        let Some(columns) = parent.ranks_of(&link.parent_columns) else {
            return HashSet::new();
        };
        parent
            .written()
            .filter_map(|(_, change)| brings(change, &columns))
            .collect()
    }

    /// Holds back what the source, or the changes already held back, make
    /// impossible, or destructive: a deletion in the source may cascade.
    pub async fn hold_back_references(&mut self, source: &SourceRows) -> Result<(), ServiceError> {
        let dependents = self.dependents(source).await?;
        let lookups = self.look_up(source).await?;
        loop {
            let mut held_back: Vec<(usize, usize, ExclusionReason)> = Vec::new();
            for Dependents { parent, child } in &dependents {
                let is_written = |(table, rank): (usize, usize)| {
                    let table: &TableChanges = &self.tables[table];
                    table.states[rank].is_written()
                };
                if is_written(*parent) && !child.is_some_and(is_written) {
                    held_back.push((parent.0, parent.1, ExclusionReason::Referenced));
                }
            }
            for (at, (table, lookup)) in self.tables.iter().zip(&lookups).enumerate() {
                for (unique, taken) in table.uniques.iter().zip(&lookup.taken) {
                    let mut taken: HashSet<Vec<&Cell>> =
                        taken.iter().map(|values| values.iter().collect()).collect();
                    for (_, change) in table.written() {
                        if let Some(freed) = leaves(change, unique) {
                            taken.remove(&freed);
                        }
                    }
                    held_back.extend(
                        table
                            .written()
                            .filter(|(_, change)| {
                                brings(change, unique).is_some_and(|values| taken.contains(&values))
                            })
                            .map(|(rank, _)| (at, rank, ExclusionReason::KeyTaken)),
                    );
                }
                for (link, absent) in table.links.iter().zip(&lookup.absent) {
                    let mut missing = self.values_held_back(link);
                    if !absent.is_empty() {
                        let given = self.values_given(link);
                        let absent = absent.iter().map(|values| values.iter().collect());
                        missing.extend(absent.filter(|values| !given.contains(values)));
                    }
                    if missing.is_empty() {
                        continue;
                    }
                    held_back.extend(
                        table
                            .written()
                            .filter(|(_, change)| {
                                brings(change, &link.columns)
                                    .is_some_and(|values| missing.contains(&values))
                            })
                            .map(|(rank, _)| (at, rank, ExclusionReason::ReferenceExcluded)),
                    );
                }
            }
            if held_back.is_empty() {
                return Ok(());
            }
            for (table, rank, reason) in held_back {
                self.tables[table].states[rank] = RowState::Excluded(reason);
            }
        }
    }

    /// The referenced values that the source will not receive.
    fn values_held_back(&self, link: &Link) -> HashSet<Vec<&Cell>> {
        let Some(parent) = self.position(&link.parent).map(|at| &self.tables[at]) else {
            return HashSet::new();
        };
        let Some(columns) = parent.ranks_of(&link.parent_columns) else {
            return HashSet::new();
        };
        parent
            .changes
            .iter()
            .zip(&parent.states)
            .filter(|(_, state)| matches!(state, RowState::Excluded(_)))
            .filter_map(|(change, _)| brings(change, &columns))
            .collect()
    }

    /// The statements, each after those that make room for it. Without such a
    /// need, deletions come first, then insertions and updates.
    pub fn ordered(&self) -> Vec<&str> {
        let mut nodes: Vec<(usize, usize, usize, usize)> = Vec::new();
        for (at, table) in self.tables.iter().enumerate() {
            nodes.extend(table.written().map(|(rank, change)| match change.kind {
                RowChangeKind::Deleted => (0, self.tables.len() - at, at, rank),
                RowChangeKind::Inserted => (1, at, at, rank),
                RowChangeKind::Updated => (2, at, at, rank),
            }));
        }
        nodes.sort_unstable();
        let mut of_table: Vec<Vec<usize>> = vec![Vec::new(); self.tables.len()];
        for (node, &(_, _, table, _)) in nodes.iter().enumerate() {
            of_table[table].push(node);
        }
        let change = |node: usize| -> &RowChange {
            let (_, _, table, rank) = nodes[node];
            &self.tables[table].changes[rank]
        };

        let mut next: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
        let mut waits_for = vec![0usize; nodes.len()];
        let mut add = |first: usize, second: usize| {
            if first != second {
                next[first].push(second);
                waits_for[second] += 1;
            }
        };
        for (at, table) in self.tables.iter().enumerate() {
            for link in &table.links {
                let Some(parent) = self.position(&link.parent) else {
                    continue;
                };
                let Some(columns) = self.tables[parent].ranks_of(&link.parent_columns) else {
                    continue;
                };
                let mut brought: HashMap<Vec<&Cell>, usize> = HashMap::new();
                let mut removed: HashMap<Vec<&Cell>, usize> = HashMap::new();
                for &node in &of_table[parent] {
                    if let Some(values) = brings(change(node), &columns) {
                        brought.insert(values, node);
                    }
                    if let Some(values) = leaves(change(node), &columns) {
                        removed.insert(values, node);
                    }
                }
                for &node in &of_table[at] {
                    let needed = brings(change(node), &link.columns);
                    if let Some(&first) = needed.and_then(|values| brought.get(&values)) {
                        add(first, node);
                    }
                    let freed = leaves(change(node), &link.columns);
                    if let Some(&then) = freed.and_then(|values| removed.get(&values)) {
                        add(node, then);
                    }
                }
            }
            for unique in &table.uniques {
                let freed: HashMap<Vec<&Cell>, usize> = of_table[at]
                    .iter()
                    .filter_map(|&node| Some((leaves(change(node), unique)?, node)))
                    .collect();
                for &node in &of_table[at] {
                    let taken = brings(change(node), unique);
                    if let Some(&first) = taken.and_then(|values| freed.get(&values)) {
                        add(first, node);
                    }
                }
            }
        }

        let mut ready: BinaryHeap<Reverse<usize>> = (0..nodes.len())
            .filter(|&node| waits_for[node] == 0)
            .map(Reverse)
            .collect();
        let mut is_placed = vec![false; nodes.len()];
        let mut first_left = 0;
        let mut ordered = Vec::with_capacity(nodes.len());
        while ordered.len() < nodes.len() {
            let node = match ready.pop() {
                Some(Reverse(node)) => node,
                // Rows that wait for one another: no order suits them all.
                None => {
                    while is_placed[first_left] {
                        first_left += 1;
                    }
                    first_left
                }
            };
            if std::mem::replace(&mut is_placed[node], true) {
                continue;
            }
            ordered.push(node);
            for &then in &next[node] {
                waits_for[then] -= 1;
                if waits_for[then] == 0 && !is_placed[then] {
                    ready.push(Reverse(then));
                }
            }
        }
        ordered
            .into_iter()
            .filter_map(|node| {
                let (_, _, table, rank) = nodes[node];
                match &self.tables[table].states[rank] {
                    RowState::Written(sql) => Some(sql.as_str()),
                    _ => None,
                }
            })
            .collect()
    }
}
