// SPDX-License-Identifier: Apache-2.0

/** What stands for a value that was not kept. */
export const REDACTED = '[REDACTED]';

import { usesBackslashStringEscapes } from './connection/driverCapabilities';
import { skipLiteral } from './query/queryParameters';

const SECRET_NAMES =
  'password|passwd|pwd|secret|token|api[_-]?key|access[_-]?key|credentials|authorization';

const URI_PASSWORD_PATTERN =
  /(\b(?:postgres(?:ql)?|mysql|mariadb|mongodb(?:\+srv)?|rediss?|mssql|sqlserver|clickhouse|oracle|https?):\/\/)[^\s/'"]*@/gi;
const SECRET_ASSIGNMENT_PATTERN = new RegExp(
  `\\b(${SECRET_NAMES})\\b\\s*=\\s*(?:"[^"]*"|'[^']*'|[^\\s,;)]+)`,
  'gi'
);
const SQL_SINGLE_QUOTED_PATTERN = /'(?:''|[^'])*'/g;
const JSON_DOUBLE_QUOTED_VALUE_PATTERN = /:\s*"([^"\\]*(?:\\.[^"\\]*)*)"/g;
const JSON_SINGLE_QUOTED_VALUE_PATTERN = /:\s*'([^'\\]*(?:\\.[^'\\]*)*)'/g;

const REDIS_SECRET_PATTERNS: Array<[RegExp, string]> = [
  [/^(\s*AUTH)\s.*$/gim, '$1 ***'],
  [/^(\s*(?:HELLO|MIGRATE)\b.*?\sAUTH2?)\s.*$/gim, '$1 ***'],
  [
    /^(\s*CONFIG\s+SET\b.*?\b(?:requirepass|masterauth|masteruser|\S*key-file-pass)["']?)\s.*$/gim,
    '$1 ***',
  ],
  [/^(\s*ACL\s+SETUSER\s+\S+)\s.*$/gim, '$1 ***'],
];
const REDIS_DRIVERS = new Set(['redis', 'valkey', 'dragonfly', 'keydb', 'garnet']);
const DOCUMENT_DRIVERS = new Set(['mongodb', 'documentdb', 'elasticsearch', 'opensearch']);
/** Where a double-quoted text is a string, and not the name of a column. */
const DOUBLE_QUOTED_STRING_DRIVERS = new Set([
  'mysql',
  'mariadb',
  'planetscale',
  'tidb',
  'starrocks',
  'doris',
  'singlestore',
  'bigquery',
  'databricks',
]);

function redactLiterals(sql: string, driver?: string): string {
  const backslashEscapes = Boolean(driver && usesBackslashStringEscapes(driver));
  const doubleQuotedStrings = Boolean(driver && DOUBLE_QUOTED_STRING_DRIVERS.has(driver));
  let out = '';
  for (let i = 0; i < sql.length; ) {
    const end = skipLiteral(sql, i, backslashEscapes);
    const literal = sql.slice(i, end);
    const tag = /^\$\w*\$/.exec(literal)?.[0];
    if (end === i) {
      out += sql[i];
    } else if (literal.startsWith('--') || literal.startsWith('/*')) {
      out += literal.replace(SQL_SINGLE_QUOTED_PATTERN, "'[REDACTED]'");
    } else if (tag) {
      // The body of a function or of a DO block is code, not a value.
      const isCode = /\b(?:AS|DO|LANGUAGE\s+\w+)\s*$/i.test(sql.slice(0, i));
      const body = literal.slice(tag.length, -tag.length);
      out += tag + (isCode ? redactLiterals(body, driver) : '[REDACTED]') + tag;
    } else if (literal.startsWith('`') || (literal.startsWith('"') && !doubleQuotedStrings)) {
      out += literal;
    } else {
      const quote = literal.startsWith('"') ? '"' : "'";
      const prefix = /^e/i.test(literal) ? literal[0] : '';
      out += `${prefix}${quote}[REDACTED]${quote}`;
    }
    i = Math.max(end, i + 1);
  }
  return out;
}

export function redactQuery(query: string, driver?: string): string {
  const id = driver?.toLowerCase();
  if (id && REDIS_DRIVERS.has(id)) {
    return REDIS_SECRET_PATTERNS.reduce(
      (text, [pattern, replacement]) => text.replace(pattern, replacement),
      query
    );
  }
  const isDocument = id ? DOCUMENT_DRIVERS.has(id) : /^\s*(?:[{[]|db\.)/.test(query);
  return isDocument ? redactText(query) : redactSecrets(redactLiterals(query, id));
}

function redactSecrets(text: string): string {
  return text
    .replace(URI_PASSWORD_PATTERN, '$1[REDACTED]@')
    .replace(SECRET_ASSIGNMENT_PATTERN, (_, key) => `${key}=[REDACTED]`);
}

/** For a text that is not a query, such as an error: an apostrophe opens nothing there. */
export function redactText(text: string): string {
  return redactSecrets(text)
    .replace(SQL_SINGLE_QUOTED_PATTERN, "'[REDACTED]'")
    .replace(JSON_DOUBLE_QUOTED_VALUE_PATTERN, ':"[REDACTED]"')
    .replace(JSON_SINGLE_QUOTED_VALUE_PATTERN, ":'[REDACTED]'");
}
