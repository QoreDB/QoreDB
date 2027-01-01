// SPDX-License-Identifier: Apache-2.0

import { estimateByteSizeFromBase64, formatFileSize, isBinaryType } from '@/lib/binaryUtils';
import { exactIntText, exactJsonText, isExactInt } from '@/lib/query/exactInt';
import { compareExactNumbers, isExactNumericType } from '@/lib/query/numericPrecision';
import type { ColumnInfo, QueryResult, Value } from '@/lib/tauri';

export type RowData = Record<string, Value>;

/**
 * Format a Value for display.
 * When dataType is provided and identifies a binary column, displays a
 * human-readable size placeholder instead of the raw base64 string.
 */
export function formatValue(value: Value, dataType?: string): string {
  if (value === null) return 'NULL';
  if (dataType && isBinaryType(dataType) && typeof value === 'string' && value.length > 0) {
    const size = estimateByteSizeFromBase64(value);
    return `<binary ${formatFileSize(size)}>`;
  }
  if (typeof value === 'boolean') return value ? 'true' : 'false';
  if (typeof value === 'number') return String(value);
  if (typeof value === 'string') return value;
  if (isExactInt(value)) return exactIntText(value);
  if (typeof value === 'object') return exactJsonText(value);
  return String(value);
}

/** The order of two cells of a column, those without a value last. */
export function compareCells(a: Value, b: Value, dataType?: string): number {
  if (a === null || b === null) return a === b ? 0 : a === null ? 1 : -1;
  if (typeof a === 'number' && typeof b === 'number') return a - b;
  const isNumber = (value: Value) =>
    typeof value === 'number' ||
    isExactInt(value) ||
    // A decimal arrives as a text, where `9` comes after `10`.
    (typeof value === 'string' && isExactNumericType(dataType));
  if (isNumber(a) && isNumber(b)) {
    const order = compareExactNumbers(formatValue(a), formatValue(b));
    if (!Number.isNaN(order)) return order;
  }
  return formatValue(a).localeCompare(formatValue(b));
}

/**
 * Rows are read by column name: the second `id` of a join becomes `id (2)`.
 * Same names as in the exports (`distinct_names` in qore-core).
 */
export function distinctColumns(columns: ColumnInfo[]): ColumnInfo[] {
  const taken = new Set(columns.map(column => column.name));
  if (taken.size === columns.length) return columns;
  const seen = new Set<string>();
  return columns.map(column => {
    if (!seen.has(column.name)) {
      seen.add(column.name);
      return column;
    }
    let rank = 2;
    while (taken.has(`${column.name} (${rank})`)) rank++;
    const name = `${column.name} (${rank})`;
    taken.add(name);
    return { ...column, name };
  });
}

/**
 * Convert QueryResult rows to RowData format.
 *
 * Uses a lightweight Proxy per row to avoid O(N×M) object creation. Instead
 * of copying every value into a new keyed object, each row is a thin Proxy
 * backed by the original values array. Property access (`row[colName]`) is
 * resolved via a shared column-index map at near-zero cost. Only cells that
 * are actually rendered/accessed incur work — critical for virtualized grids
 * where the vast majority of rows are never touched.
 *
 * The Proxy target is a null-prototype plain object (not the array itself)
 * so that `Array.isArray`, `JSON.stringify`, and TanStack Table all treat
 * each row as a regular record, not an array.
 */
export function convertToRowData(result: QueryResult): RowData[] {
  if (result.rows.length === 0) return [];

  const colNames = result.columns.map(c => c.name);
  const colIndices = new Map<string, number>();
  for (let i = 0; i < colNames.length; i++) {
    colIndices.set(colNames[i], i);
  }

  // Store each row's values in a WeakMap keyed by its unique target object.
  // This lets us share a single handler across all rows while each Proxy
  // still resolves to its own values array.
  const valuesStore = new WeakMap<object, Value[]>();

  const handler: ProxyHandler<RowData> = {
    get(target, prop) {
      if (typeof prop === 'string') {
        const idx = colIndices.get(prop);
        if (idx !== undefined) return valuesStore.get(target)![idx];
      }
      return undefined;
    },
    has(_, prop) {
      return typeof prop === 'string' && colIndices.has(prop);
    },
    ownKeys() {
      return colNames;
    },
    getOwnPropertyDescriptor(target, prop) {
      if (typeof prop === 'string') {
        const idx = colIndices.get(prop);
        if (idx !== undefined) {
          return {
            configurable: true,
            enumerable: true,
            value: valuesStore.get(target)![idx],
            writable: false,
          };
        }
      }
      return undefined;
    },
  };

  return result.rows.map(row => {
    const target = Object.create(null) as RowData;
    valuesStore.set(target, row.values);
    return new Proxy(target, handler);
  });
}

/**
 * Characters a cell shows before it becomes an excerpt. Wide enough that no
 * ordinary column is ever cut, narrow enough that a document or a long text
 * cannot put megabytes into the DOM for the handful of characters the column
 * is wide.
 */
export const CELL_PREVIEW_LIMIT = 512;

export interface CellPreview {
  text: string;
  /** True when the cell holds more than `text` shows. */
  truncated: boolean;
}

/**
 * What a grid cell displays.
 *
 * Deliberately separate from `formatValue`, which stays exact because copy,
 * export and filters read it. Only the preview is cut, never the value: the
 * full content stays one click away in the row, and everything that leaves the
 * grid still carries it whole.
 */
export function formatCellPreview(value: Value, dataType?: string): CellPreview {
  const formatted = formatValue(value, dataType);
  if (formatted.length <= CELL_PREVIEW_LIMIT) return { text: formatted, truncated: false };
  return { text: formatted.slice(0, CELL_PREVIEW_LIMIT), truncated: true };
}

export interface RowDataCache {
  source: QueryResult;
  converted: RowData[];
}

/**
 * An infinite scroll appends: the result object is new on every page, but the
 * rows already converted are the same objects. Rebuilding them costs one Proxy
 * per loaded row per page, so the allocation grows with the scroll depth — a
 * hundred pages of a hundred rows means a million proxies instead of ten
 * thousand. Reuse unchanged row objects, including when a confirmed edit
 * replaces a row in the middle of the loaded pages.
 */
export function convertToRowDataIncremental(
  result: QueryResult,
  cache: RowDataCache | null
): RowDataCache {
  const previous = cache?.source;
  const done = previous?.rows.length ?? 0;
  const compatible =
    cache !== null &&
    previous !== undefined &&
    previous.columns === result.columns &&
    result.rows.length >= done;

  if (!compatible) {
    return { source: result, converted: convertToRowData(result) };
  }

  const changed: number[] = [];
  for (let i = 0; i < result.rows.length; i++) {
    if (result.rows[i] !== previous.rows[i]) changed.push(i);
  }
  if (changed.length === 0) {
    return { source: result, converted: cache.converted };
  }
  const replacements = convertToRowData({ ...result, rows: changed.map(i => result.rows[i]) });
  const converted = cache.converted.slice();
  changed.forEach((index, i) => {
    converted[index] = replacements[i];
  });
  return { source: result, converted };
}

export function stableRowId(row: RowData, primaryKey: string[], index: number): string {
  const values = primaryKey.map(key => row[key]);
  if (values.some(value => value === null || value === undefined)) return `__idx_${index}`;
  // A tuple preserves types and boundaries: joining with "::" conflates
  // composite keys such as ["a::b", "c"] and ["a", "b::c"].
  return JSON.stringify(values);
}

export function escapeCSV(value: string): string {
  if (value.includes(',') || value.includes('"') || value.includes('\n')) {
    return `"${value.replace(/"/g, '""')}"`;
  }
  return value;
}
