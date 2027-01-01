// SPDX-License-Identifier: Apache-2.0

import {
  type Namespace,
  type QueryResult,
  queryTable,
  type SnapshotRows,
  type TableQueryOptions,
} from '@/lib/tauri';

const PAGE_SIZE = 5000;
/** They all stay in memory. */
export const MAX_ROWS_READ = 100_000;

/** Reads a table page after page, whatever its grid has loaded. */
export async function readWholeTable(
  sessionId: string,
  namespace: Namespace,
  tableName: string,
  options: TableQueryOptions,
  maxOffsetWindow?: number
): Promise<SnapshotRows> {
  let read: QueryResult | undefined;
  let cursor: string | undefined;
  let pageSize = PAGE_SIZE;
  for (let page = 1; ; page++) {
    const response = await queryTable(
      sessionId,
      namespace,
      tableName,
      { ...options, page, page_size: pageSize, cursor, count_mode: 'none' },
      true
    );
    if (!response.success || !response.result) throw new Error(response.error);
    const { result, has_more, next_cursor, page_size, ordering_guarantee } = response.result;
    const isUnordered = ordering_guarantee === 'none' && maxOffsetWindow === undefined;
    if (has_more && isUnordered && pageSize < MAX_ROWS_READ) {
      // Without a total order, rows repeat or go missing across pages.
      pageSize = MAX_ROWS_READ;
      page = 0;
      continue;
    }
    if (read) for (const row of result.rows) read.rows.push(row);
    else read = { ...result, rows: [...result.rows] };
    if (!has_more) return { result: read, isPartial: false };
    cursor = next_cursor ?? undefined;
    const isBeyondWindow =
      !cursor && maxOffsetWindow !== undefined && page * page_size >= maxOffsetWindow;
    if (read.rows.length >= MAX_ROWS_READ || isBeyondWindow) {
      return { result: read, isPartial: true };
    }
  }
}
