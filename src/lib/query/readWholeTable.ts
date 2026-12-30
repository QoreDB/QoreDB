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
  for (let page = 1; ; page++) {
    const response = await queryTable(
      sessionId,
      namespace,
      tableName,
      { ...options, page, page_size: PAGE_SIZE, cursor, count_mode: 'none' },
      true
    );
    if (!response.success || !response.result) throw new Error(response.error);
    const { result, has_more, next_cursor, page_size } = response.result;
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
