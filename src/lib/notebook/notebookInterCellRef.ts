// SPDX-License-Identifier: Apache-2.0

import type { Driver } from '@/lib/connection/drivers';
import { exactJsonText } from '@/lib/query/exactInt';
import { replaceValues } from '@/lib/query/queryParameters';
import { quoteSqlString } from '@/lib/query/sqlStringLiteral';
import type { CellType, NotebookCell, NotebookVariable, QoreNotebook } from './notebookTypes';
import { extractVariableReferences, variableValue } from './notebookVariables';

function referenceCell(cells: NotebookCell[], label: string, column: string) {
  const matches = cells.filter(c => c.config?.label === label);
  const cell = matches[0];
  if (matches.length !== 1 || cell.executionState !== 'success') return undefined;
  const result = cell.lastResult;
  if (result?.type !== 'table' || result.truncated || !result.rows || !result.columns)
    return undefined;
  const columns = result.columns.filter(c => c.name === column);
  if (columns.length !== 1 || columns[0].masked) return undefined;
  return cell;
}

export function findUnavailableReference(
  source: string,
  cells: NotebookCell[],
  cellType: CellType = 'sql'
): string | undefined {
  const ref = findInterCellReferences(source).find(({ label, column }) => {
    // Mongo field paths use the same spelling; only known labels are notebook references.
    if (cellType === 'mongo' && !cells.some(cell => cell.config?.label === label)) return false;
    return !referenceCell(cells, label, column);
  });
  return ref ? `$${ref.label}.${ref.column}` : undefined;
}

/** Propagate invalidation through labels, including removed and ambiguous sources. */
export function invalidateNotebookDependents(prev: QoreNotebook, next: QoreNotebook): QoreNotebook {
  const labels = new Set<string>();
  const staleIds = new Set<string>();
  const changedVariables = new Set(
    [...Object.keys(prev.variables), ...Object.keys(next.variables)].filter(
      name => prev.variables[name] !== next.variables[name]
    )
  );
  const previous = new Map(prev.cells.map(cell => [cell.id, cell]));
  for (const cell of next.cells) {
    const old = previous.get(cell.id);
    previous.delete(cell.id);
    const inputChanged =
      old &&
      (old.source !== cell.source ||
        old.type !== cell.type ||
        old.config?.label !== cell.config?.label ||
        old.config?.namespace !== cell.config?.namespace);
    const variableChanged = extractVariableReferences(cell.source).some(name =>
      changedVariables.has(name)
    );
    if (inputChanged || variableChanged) staleIds.add(cell.id);
    if (
      !old ||
      inputChanged ||
      variableChanged ||
      old.lastResult !== cell.lastResult ||
      old.executionState !== cell.executionState
    ) {
      if (old?.config?.label) labels.add(old.config.label);
      if (cell.config?.label) labels.add(cell.config.label);
    }
  }
  for (const cell of previous.values()) {
    if (cell.config?.label) labels.add(cell.config.label);
  }
  let changed = true;
  while (changed) {
    changed = false;
    for (const cell of next.cells) {
      if (staleIds.has(cell.id)) continue;
      const depends =
        findInterCellReferences(cell.source).some(ref => labels.has(ref.label)) ||
        (cell.type === 'chart' && labels.has(cell.config?.chartConfig?.sourceLabel ?? ''));
      if (!depends) continue;
      staleIds.add(cell.id);
      if (cell.config?.label) labels.add(cell.config.label);
      changed = true;
    }
  }
  return {
    ...next,
    cells: next.cells.map(cell =>
      staleIds.has(cell.id) && (cell.lastResult || cell.executionState === 'running')
        ? { ...cell, executionState: 'stale' }
        : cell
    ),
  };
}

/**
 * Resolves variables and inter-cell references: `$users.id` gives the values of
 * that column in the last result of the cell, as `(1, 2, 3)`. Only the tokens of
 * the source are read, never text inserted by another one.
 */
export function resolveNotebookReferences(
  source: string,
  variables: Record<string, NotebookVariable>,
  cells: NotebookCell[],
  driver?: Driver | string
): string {
  return replaceValues(
    source,
    /\{\{(\w+)\}\}|(?<!\$)\$(\w+)(?:\.(\w+))?/g,
    ([, braced, name, column]) =>
      column
        ? columnValues(cells, name, column, driver)
        : variableValue(variables, braced ?? name, driver),
    driver
  );
}

function columnValues(
  cells: NotebookCell[],
  label: string,
  column: string,
  driver?: Driver | string
): string | null {
  const result = referenceCell(cells, label, column)?.lastResult;
  if (result?.type !== 'table' || !result.rows) return null;
  const colIndex = result.columns?.findIndex(c => c.name === column) ?? -1;
  if (colIndex < 0) return null;

  const values = result.rows.map(row => {
    const value = row.values[colIndex];
    if (value === null || value === undefined) return 'NULL';
    if (typeof value === 'number' || typeof value === 'boolean') return String(value);
    return quoteSqlString(typeof value === 'string' ? value : exactJsonText(value), driver);
  });
  if (values.length === 0) return 'NULL';
  return values.length === 1 ? values[0] : `(${values.join(', ')})`;
}

export function findInterCellReferences(source: string): Array<{ label: string; column: string }> {
  const refs: Array<{ label: string; column: string }> = [];
  for (const m of source.matchAll(/(?<!\$)\$(\w+)\.(\w+)/g)) {
    refs.push({ label: m[1], column: m[2] });
  }
  return refs;
}
