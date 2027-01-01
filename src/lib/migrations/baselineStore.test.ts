// SPDX-License-Identifier: BUSL-1.1

import { describe, expect, it, vi } from 'vitest';

vi.mock('@/lib/tauri', () => ({
  wsDeleteBaseline: vi.fn(),
  wsReadBaseline: vi.fn(),
  wsWriteBaseline: vi.fn().mockResolvedValue(true),
}));

const { loadBaselineFile, parseBaselineFile, saveBaseline } = await import('./baselineStore');
const { wsReadBaseline, wsWriteBaseline } = await import('@/lib/tauri');

const snapshot = {
  capturedAt: '2026-01-01T00:00:00Z',
  driver: 'sqlite',
  database: null,
  tables: {},
};
const file = (version: number) => JSON.stringify({ version, baselines: { shop: snapshot } });

describe('baseline files', () => {
  it('reads those of older versions, which stay without a format', () => {
    expect(parseBaselineFile(file(1))?.baselines).toEqual({ shop: snapshot });
  });

  it('never replaces a file it cannot read', async () => {
    expect(parseBaselineFile(file(3))).toBeNull();
    vi.mocked(wsReadBaseline).mockResolvedValue('not json');
    await loadBaselineFile('connection');
    await expect(saveBaseline('connection', null, snapshot)).rejects.toThrow('baseline_unreadable');
    expect(wsWriteBaseline).not.toHaveBeenCalled();
  });

  it('keeps an older snapshot as it was next to a new one', async () => {
    vi.mocked(wsReadBaseline).mockResolvedValue(file(1));
    await loadBaselineFile('connection');
    await saveBaseline('connection', 'staging', { ...snapshot, format: 2 });
    const written = JSON.parse(vi.mocked(wsWriteBaseline).mock.calls[0][1]);
    expect(written.version).toBe(2);
    expect(written.baselines).toEqual({ shop: snapshot, staging: { ...snapshot, format: 2 } });
  });
});
