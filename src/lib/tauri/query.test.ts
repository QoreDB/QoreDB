// SPDX-License-Identifier: Apache-2.0

import { encode } from '@msgpack/msgpack';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const invoke = vi.hoisted(() => vi.fn());
vi.mock('@/lib/transport', () => ({ invoke, isWeb: false, webExecuteQuery: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({
  Channel: class {
    onmessage: (payload: ArrayBuffer) => void = () => {};
  },
}));

import { executeQuery } from './query';

type Channel = { onmessage: (payload: ArrayBuffer) => void };

const message = (t: string, v: unknown) => {
  const bytes = encode({ t, v });
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
};
const batch = (from: number, count: number) =>
  message(
    'rb',
    Array.from({ length: count }, (_, i) => ({ values: [from + i] }))
  );

describe('executeQuery streaming', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    invoke.mockReset();
  });
  afterEach(() => vi.useRealTimers());

  function run(streamedMessages: number | undefined) {
    let channel: Channel | undefined;
    invoke.mockImplementation(async (_command: string, args: { onStream: Channel }) => {
      channel = args.onStream;
      return { success: true, streamed_messages: streamedMessages };
    });
    const rows: unknown[] = [];
    let settled = false;
    const done = executeQuery('s', 'select 1', {
      stream: true,
      streamHandlers: { onRowBatch: received => rows.push(...received) },
    }).finally(() => {
      settled = true;
    });
    return {
      rows,
      done,
      isSettled: () => settled,
      send: (m: ArrayBuffer) => channel?.onmessage(m),
    };
  }

  it('waits for the rows that arrive after the answer', async () => {
    const query = run(4);
    await vi.advanceTimersByTimeAsync(0);
    query.send(message('c', []));
    query.send(batch(0, 20));
    await vi.advanceTimersByTimeAsync(0);
    expect(query.isSettled()).toBe(false);

    query.send(batch(20, 20));
    query.send(message('d', 40));
    await query.done;
    expect(query.rows).toHaveLength(40);
  });

  it('fails rather than returning a partial result', async () => {
    const query = run(3);
    const failure = expect(query.done).rejects.toThrow('1 of 3');
    await vi.advanceTimersByTimeAsync(0);
    query.send(batch(0, 20));
    await vi.advanceTimersByTimeAsync(60_000);
    await failure;
  });

  it('returns at once when nothing was streamed', async () => {
    await expect(run(undefined).done).resolves.toMatchObject({ success: true });
  });
});
