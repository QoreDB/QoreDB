// SPDX-License-Identifier: Apache-2.0

import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

const SOURCES = join(import.meta.dirname);
const LOCALES = join(SOURCES, 'locales');
const PLURAL = /_(zero|one|two|few|many|other)$/;

type Messages = { [key: string]: string | Messages };

/** Plural forms differ between languages: only the key that they share counts. */
function keysOf(messages: Messages, prefix = ''): string[] {
  return Object.entries(messages).flatMap(([key, value]) =>
    typeof value === 'string'
      ? [`${prefix}${key.replace(PLURAL, '')}`]
      : keysOf(value, `${prefix}${key}.`)
  );
}

const locales = new Map(
  readdirSync(LOCALES)
    .filter(file => file.endsWith('.json'))
    .map(file => [
      file,
      new Set(keysOf(JSON.parse(readFileSync(join(LOCALES, file), 'utf8')) as Messages)),
    ])
);
const english = locales.get('en.json') ?? new Set<string>();

describe('translations', () => {
  it.each([...locales])('%s holds the same texts as English', (_, keys) => {
    expect([...english].filter(key => !keys.has(key))).toEqual([]);
    expect([...keys].filter(key => !english.has(key))).toEqual([]);
  });

  it('knows every text that the interface names', () => {
    const missing = readdirSync(SOURCES, { recursive: true, encoding: 'utf8' })
      .filter(file => /\.tsx?$/.test(file) && !file.includes('.test.'))
      .flatMap(file =>
        [...readFileSync(join(SOURCES, file), 'utf8').matchAll(/\bt\(\s*'([\w.-]+)'\s*[,)]/g)]
          .filter(([, key]) => !english.has(key))
          .map(([, key]) => `${file}: ${key}`)
      );
    expect(missing).toEqual([]);
  });
});
