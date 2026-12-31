// SPDX-License-Identifier: Apache-2.0

import { afterEach, expect, it, vi } from 'vitest';
import { setDiagnosticsSettings } from '../diagnostics/diagnosticsSettings';
import { addToHistory } from './history';

afterEach(() => vi.unstubAllGlobals());

it('a full storage does not make a query that ran fail', () => {
  const values = new Map<string, string>();
  const setItem = vi.fn((key: string, value: string) => {
    if (key === 'qoredb_query_history') throw new Error('The quota has been exceeded');
    values.set(key, value);
  });
  vi.stubGlobal('localStorage', { getItem: (key: string) => values.get(key) ?? null, setItem });
  vi.spyOn(console, 'warn').mockImplementation(() => {});
  setDiagnosticsSettings({ storeHistory: true, storeErrorLogs: false });
  const entry = { query: 'SELECT 1', sessionId: 's', driver: 'postgres', executedAt: 0 };
  expect(addToHistory(entry).query).toBe('SELECT 1');
  expect(setItem).toHaveBeenCalledWith('qoredb_query_history', expect.any(String));
});
