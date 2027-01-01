// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it } from 'vitest';
import { statementAt } from './statementSpans';

const sql = 'SELECT 1; -- one\n\n-- two\nSELECT 2;SELECT 3;\n\n';
const spans = ['SELECT 1', 'SELECT 2', 'SELECT 3'].map(text => {
  const from = sql.indexOf(text);
  return { from, to: from + text.length, writes: false };
});
const at = (cursor: number) => {
  const span = statementAt(sql, spans, cursor);
  return span && sql.slice(span.from, span.to);
};

describe('statementAt', () => {
  it.each([
    ['in a statement', sql.indexOf('1'), 'SELECT 1'],
    ['after its semicolon', sql.indexOf(';') + 1, 'SELECT 1'],
    ['in the comment that ends its line', sql.indexOf('one'), 'SELECT 1'],
    ['on the line of the next one', sql.indexOf('two'), 'SELECT 2'],
    ['at the start of a statement', sql.indexOf('SELECT 3'), 'SELECT 3'],
    ['after the last one', sql.length, 'SELECT 3'],
    ['at the start', 0, 'SELECT 1'],
  ])('%s', (_, cursor, expected) => {
    expect(at(cursor)).toBe(expected);
  });

  it('finds nothing in an empty editor', () => {
    expect(statementAt('-- a', [], 2)).toBeUndefined();
  });
});
