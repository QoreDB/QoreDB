// SPDX-License-Identifier: Apache-2.0

import { expect, it } from 'vitest';
import { confirmationReason } from './environment';

it('only an answer that asks for a confirmation has a reason', () => {
  const asked = 'Dangerous query blocked: confirmation required';
  expect(confirmationReason(asked)).toBe('');
  expect(confirmationReason(`${asked}: DROP TABLE users`)).toBe('DROP TABLE users');
  expect(confirmationReason('Dangerous query blocked by policy')).toBeNull();
  expect(confirmationReason('syntax error')).toBeNull();
  expect(confirmationReason(undefined)).toBeNull();
});
