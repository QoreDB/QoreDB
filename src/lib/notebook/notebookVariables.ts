// SPDX-License-Identifier: Apache-2.0

import type { Driver } from '@/lib/connection/drivers';
import { replaceValues } from '@/lib/query/queryParameters';
import { quoteSqlString } from '@/lib/query/sqlStringLiteral';
import type { NotebookVariable } from './notebookTypes';

/**
 * Replace `$name` and `{{name}}` patterns with variable values.
 *
 * Values are formatted per variable type so the substitution cannot break
 * out of the literal it is replacing (cf. audit B9-C1):
 *
 *  - `number`: accepts decimal / exponent literals and preserves their digits.
 *  - `date`: rejected unless it parses as an ISO-8601 date / timestamp;
 *    substituted as a SQL string literal.
 *  - `text` / `select`: substituted as a string literal of `driver`, any
 *    embedded NUL / line terminators stripped.
 *
 * Unresolved patterns (or invalid values) are left as-is. The caller is
 * expected to wrap `{{name}}`/`$name` placeholders in SQL contexts where a
 * literal is allowed — the substitution does NOT inject identifiers.
 */
export function substituteVariables(
  source: string,
  variables: Record<string, NotebookVariable>,
  driver?: Driver | string
): string {
  // A single pass prevents values from introducing another placeholder.
  return replaceValues(
    source,
    /\{\{(\w+)\}\}|(?<!\$)\$(\w+)(\.\w+)?/g,
    // Inter-cell tokens are met whole, so their label cannot become a variable.
    ([, braced, dollar, column]) =>
      column ? null : variableValue(variables, braced ?? dollar, driver),
    driver
  );
}

export function variableValue(
  variables: Record<string, NotebookVariable>,
  name: string,
  driver?: Driver | string
): string | null {
  // biome-ignore lint/suspicious/noPrototypeBuiltins: the TypeScript target predates ES2022
  const v = Object.prototype.hasOwnProperty.call(variables, name) ? variables[name] : undefined;
  const raw = v?.currentValue ?? v?.defaultValue;
  if (!v || raw === undefined || raw === null) return null;
  return formatVariable(v, String(raw), driver);
}

function formatVariable(
  variable: NotebookVariable,
  raw: string,
  driver?: Driver | string
): string | null {
  switch (variable.type) {
    case 'number': {
      const trimmed = raw.trim();
      return /^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?$/.test(trimmed) ? trimmed : null;
    }
    case 'date': {
      // Accept YYYY-MM-DD and ISO-8601 timestamps. We re-emit as a quoted
      // string literal so the SQL site `WHERE ts > {{when}}` becomes
      // `WHERE ts > '2026-05-16'` rather than a bare token the parser may
      // reinterpret.
      const trimmed = raw.trim();
      if (!/^\d{4}-\d{2}-\d{2}([T ][\d:.+\-Z]+)?$/.test(trimmed)) return null;
      return sqlQuote(trimmed, driver);
    }
    case 'text':
    case 'select':
      return sqlQuote(raw, driver);
    default:
      return null;
  }
}

// Characters that can prematurely end a SQL statement on at least one
// supported dialect (NUL byte; LF / CR for some shells; U+2028 / U+2029
// line/paragraph separators for JavaScript-aware tooling). Regular spaces
// are preserved so legitimate "Foo Bar" text values still work.
// biome-ignore lint/suspicious/noControlCharactersInRegex: intentional — strips control characters that could prematurely terminate a SQL statement
const SQL_QUOTE_STRIP_RE = /[\u0000\r\n\u2028\u2029]/g;

function sqlQuote(value: string, driver?: Driver | string): string {
  return quoteSqlString(value.replace(SQL_QUOTE_STRIP_RE, ''), driver);
}

export function extractVariableReferences(source: string): string[] {
  const names = new Set<string>();

  for (const m of source.matchAll(/\{\{(\w+)\}\}/g)) {
    names.add(m[1]);
  }

  for (const m of source.matchAll(/(?<!\$)\$(\w+)(\.\w+)?/g)) {
    if (!m[2]) names.add(m[1]);
  }

  return [...names];
}
