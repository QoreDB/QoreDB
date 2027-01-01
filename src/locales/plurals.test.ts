// SPDX-License-Identifier: Apache-2.0

import { readdirSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

const DIR = dirname(fileURLToPath(import.meta.url));
const SUFFIX = /_(zero|one|two|few|many|other)$/;
const COUNTS = [0, 1, 2, 3, 5, 11, 21, 22, 25];

function flatten(value: unknown, path = '', out: Record<string, string> = {}) {
  if (typeof value === 'string') out[path] = value;
  else if (value && typeof value === 'object') {
    for (const [key, child] of Object.entries(value)) {
      flatten(child, path ? `${path}.${key}` : key, out);
    }
  }
  return out;
}

const locales = readdirSync(DIR)
  .filter(file => file.endsWith('.json'))
  .map(file => ({
    locale: file.replace('.json', ''),
    texts: flatten(JSON.parse(readFileSync(join(DIR, file), 'utf8'))),
  }));

const plurals = new Set(
  locales.flatMap(({ texts }) =>
    Object.keys(texts)
      .filter(key => SUFFIX.test(key) && texts[key].includes('{{count}}'))
      .map(key => key.replace(SUFFIX, ''))
  )
);

describe('plural forms', () => {
  it.each(locales)('$locale has the form of every count', ({ locale, texts }) => {
    const rules = new Intl.PluralRules(locale);
    const forms = new Set(COUNTS.map(count => rules.select(count)));
    const missing = [...plurals].flatMap(key =>
      [...forms]
        // i18next falls back on the bare key, which holds the singular where
        // the language has one.
        .filter(form => !(`${key}_${form}` in texts))
        .filter(form => !(key in texts && (form === 'one' || forms.size === 1)))
        .map(form => `${key}_${form}`)
    );
    expect(missing).toEqual([]);
  });
});
