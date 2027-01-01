// SPDX-License-Identifier: Apache-2.0

import { base64ToUint8Array, isBinaryType } from '@/lib/binaryUtils';
import {
  isMySqlFamily,
  isPostgresWireFamily,
  isSqlServerFamily,
} from '@/lib/connection/driverCapabilities';
import { Driver } from '@/lib/connection/drivers';
import type { Value } from '@/lib/tauri';
import { exactIntText, exactJsonText, isExactInt } from './exactInt';
import { quoteSqlString } from './sqlStringLiteral';

const CQL = [Driver.Cassandra, Driver.ScyllaDb, Driver.Keyspaces];
const LISTS = [Driver.Duckdb, Driver.Motherduck, Driver.Clickhouse, Driver.BigQuery];

function binaryLiteral(base64: string, driver: Driver): string | null {
  let bytes: Uint8Array;
  try {
    bytes = base64ToUint8Array(base64);
  } catch {
    return null;
  }
  const hex = Array.from(bytes, byte => byte.toString(16).padStart(2, '0')).join('');
  if (isPostgresWireFamily(driver)) return `'\\x${hex}'`;
  if (isSqlServerFamily(driver) || CQL.includes(driver)) return `0x${hex}`;
  if (isMySqlFamily(driver) || driver === Driver.Sqlite) return `X'${hex}'`;
  if (driver === Driver.Snowflake) return `TO_BINARY('${hex}', 'HEX')`;
  if (driver === Driver.BigQuery) return `FROM_HEX('${hex}')`;
  return `unhex('${hex}')`;
}

/** The way PostgreSQL writes an array, whatever the type of its members. */
function postgresArrayText(items: unknown[], memberType: string): string {
  const member = (item: unknown): string => {
    if (item === null || item === undefined) return 'NULL';
    const isDocument = memberType.startsWith('json');
    if (Array.isArray(item) && !isDocument) return postgresArrayText(item, memberType);
    let text = typeof item === 'string' && !isDocument ? item : exactJsonText(item);
    if (typeof item === 'string' && isBinaryType(memberType)) {
      text = binaryLiteral(item, Driver.Postgres)?.slice(1, -1) ?? item;
    }
    return `"${text.replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"`;
  };
  return `{${items.map(member).join(',')}}`;
}

/** The literal that gives a column of type `dataType` the value of a result. */
export function sqlValueLiteral(
  value: Value | undefined,
  driver: Driver,
  dataType?: string
): string {
  if (value === null || value === undefined) return 'NULL';
  const type = dataType?.toLowerCase() ?? '';
  const quoted = (text: string) => quoteSqlString(text, driver);
  const holdsDocuments = isPostgresWireFamily(driver) || isMySqlFamily(driver);

  if (holdsDocuments && /^jsonb?$/.test(type)) return quoted(exactJsonText(value));
  if (typeof value === 'boolean') {
    if (isSqlServerFamily(driver)) return value ? '1' : '0';
    return value ? 'TRUE' : 'FALSE';
  }
  if (typeof value === 'number') return Number.isFinite(value) ? String(value) : 'NULL';
  if (isExactInt(value)) {
    const text = exactIntText(value).trim();
    return /^[+-]?\d+$/.test(text) ? text : quoted(text);
  }
  if (typeof value === 'string') {
    return (isBinaryType(type) ? binaryLiteral(value, driver) : null) ?? quoted(value);
  }
  if (Array.isArray(value)) {
    if (isPostgresWireFamily(driver)) {
      return quoted(postgresArrayText(value, type.replace(/^_|(\[\])+$/g, '')));
    }
    if (LISTS.includes(driver)) {
      return `[${value.map(item => sqlValueLiteral(item as Value, driver)).join(', ')}]`;
    }
  }
  return quoted(exactJsonText(value));
}
