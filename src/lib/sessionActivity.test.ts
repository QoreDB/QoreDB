// SPDX-License-Identifier: Apache-2.0

import { expect, it } from 'vitest';
import { beginSessionWork, isSessionWorking } from './sessionActivity';

it('a session works until all that it runs has ended', () => {
  const endQuery = beginSessionWork('a');
  const endExport = beginSessionWork('a');
  endQuery();
  endQuery();
  expect(isSessionWorking('a')).toBe(true);
  expect(isSessionWorking('b')).toBe(false);
  endExport();
  expect(isSessionWorking('a')).toBe(false);
});
