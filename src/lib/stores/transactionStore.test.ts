// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it } from 'vitest';
import {
  getTransactionState,
  incrementTransactionStatements,
  setTransactionActive,
} from './transactionStore';

describe('transactionStore', () => {
  it('keeps the transaction of each session', () => {
    setTransactionActive('a', true);
    incrementTransactionStatements('a');
    incrementTransactionStatements('b');
    // Each result says it again.
    setTransactionActive('a', true);
    expect(getTransactionState('a')).toEqual({ active: true, statementCount: 1 });
    expect(getTransactionState('b').active).toBe(false);

    setTransactionActive('b', true);
    setTransactionActive('a', false);
    expect(getTransactionState('a')).toEqual({ active: false, statementCount: 0 });
    expect(getTransactionState('b').active).toBe(true);
  });
});
