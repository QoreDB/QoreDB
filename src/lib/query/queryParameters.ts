// SPDX-License-Identifier: Apache-2.0

import {
  isMySqlFamily,
  isSqlServerFamily,
  usesBackslashStringEscapes,
} from '@/lib/connection/driverCapabilities';
import type { Driver } from '@/lib/connection/drivers';
import { quoteSqlString } from './sqlStringLiteral';

export type QueryParameterType = 'auto' | 'text' | 'number' | 'date' | 'null';

export interface QueryParameterValue {
  value: string;
  type: QueryParameterType;
}

interface ParameterMatch {
  key: string;
  start: number;
  end: number;
}

// biome-ignore lint/suspicious/noControlCharactersInRegex: intentional — strips control characters that could prematurely terminate a SQL statement
const SQL_QUOTE_STRIP_RE = /[\u0000\r\n\u2028\u2029]/g;
const NUMBER_LITERAL_RE = /^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?$/;
/** `007`, `01234`: codes and zip codes, not numbers. */
const LEADING_ZERO_RE = /^[+-]?0\d/;
const DATE_LITERAL_RE = /^\d{4}-\d{2}-\d{2}(?:[T ][\d:.+\-Z]+)?$/;

const DOLLAR_TAG_RE = /\$([a-zA-Z_][a-zA-Z0-9_]*)?\$/y;
const BRACED_PARAM_RE = /\{\{(\w+)\}\}/y;
const POSITIONAL_PARAM_RE = /\$(\d+)(?![a-zA-Z0-9_.])/y;
const DOLLAR_NAME_PARAM_RE = /\$([a-zA-Z_][a-zA-Z0-9_]*)(\.\w+)?/y;
const COLON_PARAM_RE = /:([a-zA-Z_][a-zA-Z0-9_]*)/y;
const AT_PARAM_RE = /@([a-zA-Z_][a-zA-Z0-9_]*)/y;

function execAt(re: RegExp, sql: string, index: number): RegExpExecArray | null {
  re.lastIndex = index;
  return re.exec(sql);
}

function isIdentChar(ch: string | undefined): boolean {
  return ch !== undefined && /[a-zA-Z0-9_]/.test(ch);
}

function sqlQuote(value: string, driver?: Driver | string): string {
  return quoteSqlString(value.replace(SQL_QUOTE_STRIP_RE, ''), driver);
}

/** T-SQL and MySQL use `@name` for their own variables, never as a placeholder. */
function hasNativeAtVariables(driver?: Driver | string): boolean {
  return Boolean(driver && (isSqlServerFamily(driver) || isMySqlFamily(driver)));
}

export function formatQueryParameter(
  param: QueryParameterValue,
  driver?: Driver | string
): string | null {
  switch (param.type) {
    case 'null':
      return 'NULL';
    case 'auto': {
      const trimmed = param.value.trim();
      if (trimmed.length === 0) return null;
      if (NUMBER_LITERAL_RE.test(trimmed) && !LEADING_ZERO_RE.test(trimmed)) return trimmed;
      const lower = trimmed.toLowerCase();
      if (lower === 'null') return 'NULL';
      if (lower === 'true' || lower === 'false') {
        if (driver && isSqlServerFamily(driver)) return lower === 'true' ? '1' : '0';
        return lower.toUpperCase();
      }
      return sqlQuote(param.value, driver);
    }
    case 'number': {
      const trimmed = param.value.trim();
      return NUMBER_LITERAL_RE.test(trimmed) ? trimmed : null;
    }
    case 'date': {
      const trimmed = param.value.trim();
      return DATE_LITERAL_RE.test(trimmed) ? sqlQuote(trimmed, driver) : null;
    }
    case 'text':
      return sqlQuote(param.value, driver);
    default:
      return null;
  }
}

/**
 * The end of the literal, quoted identifier or comment that starts at `i`, or
 * `i` when none does.
 */
export function skipLiteral(sql: string, i: number, backslashEscapes: boolean): number {
  const len = sql.length;
  const ch = sql[i];
  const prev = i > 0 ? sql[i - 1] : undefined;
  // PostgreSQL's E'...' reads backslashes whatever the driver.
  const isPgEscapeString = (ch === 'E' || ch === 'e') && sql[i + 1] === "'" && !isIdentChar(prev);
  const quote = isPgEscapeString ? "'" : ch;

  if (quote === "'" || quote === '"' || quote === '`') {
    const allowBackslash = quote !== '`' && (backslashEscapes || isPgEscapeString);
    let end = i + (isPgEscapeString ? 2 : 1);
    while (end < len) {
      if (allowBackslash && sql[end] === '\\') {
        end += 2;
      } else if (sql[end] !== quote) {
        end++;
      } else if (sql[end + 1] === quote) {
        end += 2;
      } else {
        return end + 1;
      }
    }
    return len;
  }

  const next = sql[i + 1];
  // MySQL, ClickHouse and BigQuery read `#`, and Snowflake `//`.
  const isOtherComment = backslashEscapes && (ch === '#' || (ch === '/' && next === '/'));
  if ((ch === '-' && next === '-') || isOtherComment) {
    const end = sql.indexOf('\n', i);
    return end === -1 ? len : end;
  }

  // Block comments nest.
  if (ch === '/' && sql[i + 1] === '*') {
    let end = i + 2;
    let depth = 1;
    while (end < len && depth > 0) {
      if (sql[end] === '/' && sql[end + 1] === '*') {
        depth++;
        end += 2;
      } else if (sql[end] === '*' && sql[end + 1] === '/') {
        depth--;
        end += 2;
      } else {
        end++;
      }
    }
    return Math.min(end, len);
  }

  const tag = ch === '$' ? execAt(DOLLAR_TAG_RE, sql, i)?.[0] : undefined;
  if (tag) {
    const close = sql.indexOf(tag, i + tag.length);
    return close === -1 ? len : close + tag.length;
  }
  return i;
}

/**
 * Replaces what `pattern` finds, `replacement` giving the SQL of a value. Inside
 * a literal or a comment a quoted value would end it, so only a number is written.
 */
export function replaceValues(
  sql: string,
  pattern: RegExp,
  replacement: (match: RegExpMatchArray) => string | null,
  driver?: Driver | string
): string {
  const backslashEscapes = Boolean(driver && usesBackslashStringEscapes(driver));
  const literals: Array<[number, number]> = [];
  for (let i = 0; i < sql.length; ) {
    const end = skipLiteral(sql, i, backslashEscapes);
    if (end > i) literals.push([i, end]);
    i = Math.max(end, i + 1);
  }
  let out = '';
  let cursor = 0;
  for (const match of sql.matchAll(pattern)) {
    const value = replacement(match);
    const isInside = literals.some(([start, end]) => start <= match.index && match.index < end);
    if (value === null || (isInside && !NUMBER_LITERAL_RE.test(value))) continue;
    out += sql.slice(cursor, match.index) + value;
    cursor = match.index + match[0].length;
  }
  return out + sql.slice(cursor);
}

function scanQueryParameters(sql: string, driver?: Driver | string): ParameterMatch[] {
  const matches: ParameterMatch[] = [];
  const len = sql.length;
  const backslashEscapes = Boolean(driver && usesBackslashStringEscapes(driver));
  const atParameters = !hasNativeAtVariables(driver);
  let i = 0;

  while (i < len) {
    const ch = sql[i];

    const prev = i > 0 ? sql[i - 1] : undefined;

    const end = skipLiteral(sql, i, backslashEscapes);
    if (end > i) {
      i = end;
      continue;
    }

    // {{name}}
    if (ch === '{' && sql[i + 1] === '{') {
      const m = execAt(BRACED_PARAM_RE, sql, i);
      if (m) {
        matches.push({ key: m[1], start: i, end: i + m[0].length });
        i += m[0].length;
        continue;
      }
    }

    // $1 / $name
    if (ch === '$' && !isIdentChar(prev)) {
      const posMatch = execAt(POSITIONAL_PARAM_RE, sql, i);
      if (posMatch) {
        matches.push({ key: posMatch[0], start: i, end: i + posMatch[0].length });
        i += posMatch[0].length;
        continue;
      }

      const nameMatch = execAt(DOLLAR_NAME_PARAM_RE, sql, i);
      if (nameMatch) {
        if (!nameMatch[2]) {
          matches.push({ key: nameMatch[1], start: i, end: i + nameMatch[0].length });
        }
        i += nameMatch[0].length;
        continue;
      }
    }

    // :name (skip ::type casts)
    if (ch === ':') {
      if (sql[i + 1] === ':') {
        while (i < len && sql[i] === ':') i++;
        continue;
      }
      if (!isIdentChar(prev)) {
        const colonMatch = execAt(COLON_PARAM_RE, sql, i);
        if (colonMatch) {
          matches.push({ key: colonMatch[0], start: i, end: i + colonMatch[0].length });
          i += colonMatch[0].length;
          continue;
        }
      }
    }

    // @name (skip @@sysvar)
    if (ch === '@') {
      if (sql[i + 1] === '@') {
        while (i < len && sql[i] === '@') i++;
        continue;
      }
      if (atParameters && !isIdentChar(prev)) {
        const atMatch = execAt(AT_PARAM_RE, sql, i);
        if (atMatch) {
          matches.push({ key: atMatch[0], start: i, end: i + atMatch[0].length });
          i += atMatch[0].length;
          continue;
        }
      }
    }

    i++;
  }

  return matches;
}

/**
 * Extract SQL parameters (`{{name}}`, `$1`, `$name`, `:name`, `@name`) in order
 * of first appearance, ignoring string literals, quoted identifiers, comments,
 * PostgreSQL casts (`::type`), dollar-quoted blocks (`$$...$$`), MySQL system
 * variables (`@@var`), and notebook inter-cell references (`$label.col`).
 * With a SQL Server or MySQL-family `driver`, `@name` is a native variable.
 */
export function extractQueryParameters(sql: string, driver?: Driver | string): string[] {
  const seen = new Set<string>();
  const ordered: string[] = [];
  for (const match of scanQueryParameters(sql, driver)) {
    if (!seen.has(match.key)) {
      seen.add(match.key);
      ordered.push(match.key);
    }
  }
  return ordered;
}

export function areAllQueryParametersFilled(
  sql: string,
  params: Record<string, QueryParameterValue>,
  driver?: Driver | string
): boolean {
  const keys = extractQueryParameters(sql, driver);
  if (keys.length === 0) return true;
  return keys.every(key => {
    // biome-ignore lint/suspicious/noPrototypeBuiltins: the TypeScript target predates ES2022
    if (!Object.prototype.hasOwnProperty.call(params, key)) return false;
    return formatQueryParameter(params[key], driver) !== null;
  });
}

/**
 * Substitute filled SQL parameters in a single pass so substituted values are
 * never re-scanned as placeholders. Unfilled or invalid parameters remain intact.
 */
export function substituteQueryParameters(
  sql: string,
  params: Record<string, QueryParameterValue>,
  driver?: Driver | string
): string {
  const matches = scanQueryParameters(sql, driver);
  if (matches.length === 0) return sql;

  let out = '';
  let cursor = 0;
  for (const match of matches) {
    out += sql.slice(cursor, match.start);
    // biome-ignore lint/suspicious/noPrototypeBuiltins: the TypeScript target predates ES2022
    const hasParam = Object.prototype.hasOwnProperty.call(params, match.key);
    const formatted = hasParam ? formatQueryParameter(params[match.key], driver) : null;
    out += formatted ?? sql.slice(match.start, match.end);
    cursor = match.end;
  }
  out += sql.slice(cursor);
  return out;
}
