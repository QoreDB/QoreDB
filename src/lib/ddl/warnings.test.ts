// SPDX-License-Identifier: Apache-2.0

import { readdirSync, readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

const SOURCES = [
  'qore-sql/src/ddl/alter.rs',
  'qore-sql/src/ddl/create.rs',
  'qore-service/src/schema_diff/generate.rs',
].map(path => `src-tauri/crates/${path}`);
const LOCALES = 'src/locales';

/** The codes that the backend can answer, read from what emits them. */
function emittedCodes(): string[] {
  const codes = SOURCES.flatMap(file =>
    Array.from(readFileSync(file, 'utf8').matchAll(/"([a-z]+\.[a-zA-Z]+)"/g), match => match[1])
  );
  return Array.from(new Set(codes)).sort();
}

function lookup(messages: unknown, path: string): unknown {
  return path
    .split('.')
    .reduce<unknown>(
      (node, key) =>
        typeof node === 'object' && node !== null
          ? (node as Record<string, unknown>)[key]
          : undefined,
      messages
    );
}

describe('DDL warnings', () => {
  it('finds the codes in the backend sources', () => {
    expect(emittedCodes()).toContain('sqlite.alterColumnUnsupported');
    expect(emittedCodes()).toContain('schema.notWritten');
    expect(emittedCodes().length).toBeGreaterThan(15);
  });

  it.each(
    readdirSync(LOCALES).filter(file => file.endsWith('.json'))
  )('has a message for every code in %s', file => {
    const messages: unknown = JSON.parse(readFileSync(`${LOCALES}/${file}`, 'utf8'));
    const missing = emittedCodes().filter(
      code => typeof lookup(messages, `ddlWarnings.${code}`) !== 'string'
    );
    expect(missing).toEqual([]);
  });
});
