// SPDX-License-Identifier: Apache-2.0

import { beforeEach, describe, expect, it, vi } from 'vitest';
import { queryTable } from '@/lib/tauri';
import { readWholeTable } from './readWholeTable';

vi.mock('@/lib/tauri', () => ({ queryTable: vi.fn() }));

const namespace = { database: 'test' };

function page(ids: number[], hasMore: boolean, cursor?: string, ordering = 'stable') {
  return {
    success: true,
    result: {
      result: { columns: [], rows: ids.map(id => ({ values: [id] })), execution_time_ms: 1 },
      page: 1,
      page_size: 5000,
      has_more: hasMore,
      next_cursor: cursor,
      ordering_guarantee: ordering,
    },
  } as unknown as Awaited<ReturnType<typeof queryTable>>;
}

describe('readWholeTable', () => {
  beforeEach(() => vi.mocked(queryTable).mockReset());

  it('follows the pages to the last one', async () => {
    vi.mocked(queryTable)
      .mockResolvedValueOnce(page([1, 2], true, 'after-2'))
      .mockResolvedValueOnce(page([3], false));
    const read = await readWholeTable('s', namespace, 't', { search: 'x' });
    expect(read.result.rows.map(row => row.values[0])).toEqual([1, 2, 3]);
    expect(read.isPartial).toBe(false);
    expect(vi.mocked(queryTable).mock.calls[1][3]).toMatchObject({
      search: 'x',
      cursor: 'after-2',
    });
  });

  it('reads all at once what has no total order', async () => {
    vi.mocked(queryTable)
      .mockResolvedValueOnce(page([1, 2], true, undefined, 'none'))
      .mockResolvedValueOnce(page([2, 1, 3], false, undefined, 'none'));
    const read = await readWholeTable('s', namespace, 't', { sort_column: 'v' });
    expect(read.result.rows.map(row => row.values[0])).toEqual([2, 1, 3]);
    const sizes = vi.mocked(queryTable).mock.calls.map(call => [call[3]?.page, call[3]?.page_size]);
    expect(sizes).toEqual([
      [1, 5000],
      [1, 100_000],
    ]);
  });

  it('says when the engine gives no more', async () => {
    vi.mocked(queryTable).mockResolvedValue(page([1], true));
    const read = await readWholeTable('s', namespace, 't', {}, 10_000);
    expect(read.isPartial).toBe(true);
    expect(queryTable).toHaveBeenCalledTimes(2);
  });
});
