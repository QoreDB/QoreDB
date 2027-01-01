// SPDX-License-Identifier: Apache-2.0

import { expect, it } from 'vitest';
import { errorText } from './errorText';

it('keeps what the error says, whatever its form', () => {
  expect(errorText(new Error('from the page'), 'Error')).toBe('from the page');
  expect(errorText('from a native command', 'Error')).toBe('from a native command');
  expect(errorText({ message: 'structured' }, 'Error')).toBe('structured');
  for (const silent of [undefined, null, '', new Error(''), { message: 3 }]) {
    expect(errorText(silent, 'Error')).toBe('Error');
  }
});
