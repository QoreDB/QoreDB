// SPDX-License-Identifier: Apache-2.0

import type { TFunction } from 'i18next';
import { beforeEach, expect, it, vi } from 'vitest';
import { beginSessionWork } from './sessionActivity';
import { confirmSessionEnd } from './sessionEnd';
import { confirmDialog } from './stores/confirmStore';
import { getTransactionState } from './stores/transactionStore';

vi.mock('./stores/confirmStore', () => ({ confirmDialog: vi.fn(async () => false) }));
vi.mock('./stores/transactionStore', () => ({
  getTransactionState: vi.fn(() => ({ active: false, statementCount: 0 })),
}));

const t = ((key: string) => key) as unknown as TFunction;

beforeEach(() => vi.mocked(confirmDialog).mockClear());

it('asks only when something would be lost', async () => {
  expect(await confirmSessionEnd('a', t)).toBe(true);
  expect(await confirmSessionEnd(null, t)).toBe(true);
  expect(confirmDialog).not.toHaveBeenCalled();

  const endWork = beginSessionWork('a');
  expect(await confirmSessionEnd('a', t)).toBe(false);
  expect(vi.mocked(confirmDialog).mock.lastCall?.[0].description).toBe('status.disconnectWorking');
  endWork();

  vi.mocked(getTransactionState).mockReturnValueOnce({ active: true, statementCount: 1 });
  expect(await confirmSessionEnd('a', t)).toBe(false);
  expect(vi.mocked(confirmDialog).mock.lastCall?.[0].description).toBe(
    'status.disconnectTransaction'
  );
});
