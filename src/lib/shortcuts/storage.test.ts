// SPDX-License-Identifier: Apache-2.0

import { afterEach, expect, it, vi } from 'vitest';

afterEach(() => {
  vi.unstubAllGlobals();
  vi.resetModules();
});

it.each(['null', '3', '{'])('unreadable shortcuts (%s) leave the defaults', async stored => {
  vi.stubGlobal('window', { localStorage: { getItem: () => stored } });
  const { getOverrides, resolveBindings } = await import('./storage');
  expect(getOverrides()).toEqual({});
  expect(Object.values(resolveBindings()).every(chord => chord.key)).toBe(true);
});
