// SPDX-License-Identifier: Apache-2.0

import { isSqlServerFamily, usesBackslashStringEscapes } from '@/lib/connection/driverCapabilities';
import type { Driver } from '@/lib/connection/drivers';

/** Whether `\` is an escape depends on the session: not in the ones of QoreDB. */
const SESSION_DECIDES = ['mysql', 'mariadb', 'planetscale', 'tidb'];

/**
 * Quotes `value` as a single-quoted SQL string literal for `driver`. NUL bytes
 * are dropped; dialects that read `\` as an escape get it doubled, otherwise
 * `x\'; DROP …` would close the literal early.
 */
export function quoteSqlString(value: string, driver?: Driver | string): string {
  let escaped = value.replace(/\0/g, '');
  if (driver && SESSION_DECIDES.includes(driver) && escaped.includes('\\')) {
    const bytes = Array.from(new TextEncoder().encode(escaped));
    // The introducer, unlike CONVERT, leaves its collation to the column.
    return `_utf8mb4 X'${bytes.map(byte => byte.toString(16).padStart(2, '0')).join('')}'`;
  }
  if (driver && usesBackslashStringEscapes(driver)) {
    escaped = escaped.replace(/\\/g, '\\\\');
  }
  // Neither a doubled quote nor a line break can stand in its literals.
  if (driver === 'bigquery') {
    escaped = escaped.replace(/'/g, "\\'").replace(/\n/g, '\\n').replace(/\r/g, '\\r');
    return `'${escaped}'`;
  }
  const literal = `'${escaped.replace(/'/g, "''")}'`;
  // Without the prefix, SQL Server reads the text in the code page of the database.
  const needsUnicode = driver && isSqlServerFamily(driver) && /[^\x20-\x7e\s]/.test(escaped);
  return needsUnicode ? `N${literal}` : literal;
}
