// SPDX-License-Identifier: Apache-2.0

import type { QueryDialect } from '@/lib/connection/driverCapabilities';
import { type Driver, isKeyValueDriver } from '@/lib/connection/drivers';
import { MONGO_TEMPLATES } from '../Editor/mongo-constants';
import { SEARCH_DEFAULT_QUERY } from '../Editor/search-constants';

export function getDefaultQuery(dialect: QueryDialect): string {
  if (dialect === 'search') return SEARCH_DEFAULT_QUERY;
  if (dialect === 'document') return MONGO_TEMPLATES.find;
  return '';
}

const SHELL_SPACE = /^(?:\s+|\/\/[^\n]*|\/\*[\s\S]*?\*\/)+/;
const SHELL_NAME = /^[\p{L}\p{N}_$]+/u;
const SHELL_TEXT = /^(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)')/;

/**
 * What a document query reads: rows are edited and deleted there. The database
 * is the one it names, which may not be that of the connection. The collection
 * is empty when the query cannot be read.
 */
export function getDocumentTarget(
  query: string,
  defaultDatabase?: string
): { database?: string; collection: string } {
  if (query.trim().startsWith('{')) {
    let named: { database?: unknown; collection?: unknown } = {};
    try {
      named = JSON.parse(query);
    } catch {
      // Not a query that ran.
    }
    const text = (value: unknown) => (typeof value === 'string' ? value : '');
    return {
      database: text(named.database) || defaultDatabase || undefined,
      collection: text(named.collection),
    };
  }
  return getShellTarget(query, defaultDatabase || undefined);
}

/** Follows `mongo_shell.rs`: `db.fs.files.find()` reads the collection `fs.files`. */
function getShellTarget(query: string, defaultDatabase?: string) {
  const unknown = { database: defaultDatabase, collection: '' };
  let database = defaultDatabase;
  let rest = query.replace(SHELL_SPACE, '');
  const take = (pattern: RegExp): RegExpExecArray | null => {
    const found = pattern.exec(rest);
    if (found) rest = rest.slice(found[0].length).replace(SHELL_SPACE, '');
    return found;
  };
  const takeText = (): string | null => {
    const found = take(SHELL_TEXT);
    const text = found?.[1] ?? found?.[2];
    // Rather no collection than the wrong one.
    return text === undefined || text.includes('\\') ? null : text;
  };

  if (take(SHELL_NAME)?.[0] !== 'db') return unknown;
  const path: string[] = [];
  for (;;) {
    if (take(/^\[/)) {
      const name = takeText();
      if (name === null || !take(/^\]/)) return unknown;
      path.push(name);
      continue;
    }
    const name = take(/^\./) && take(SHELL_NAME)?.[0];
    if (!name) return unknown;
    if (!take(/^\(/)) {
      path.push(name);
      continue;
    }
    if (path.length > 0 || (name !== 'getCollection' && name !== 'getSiblingDB')) {
      return { database, collection: path.join('.') };
    }
    const argument = takeText();
    if (argument === null || !take(/^\)/)) return unknown;
    if (name === 'getCollection') path.push(argument);
    else database = argument;
  }
}

/**
 * Extract the target database from a USE statement.
 * Handles: USE db, USE `db`, USE "db", multi-statement queries (returns last USE).
 */
export function extractUseDatabase(query: string): string | null {
  const statements = query
    .split(';')
    .map(s => s.trim())
    .filter(Boolean);
  let lastDb: string | null = null;
  for (const stmt of statements) {
    const match = stmt.match(/^use\s+[`"']?([^`"'\s;]+)[`"']?\s*$/i);
    if (match) lastDb = match[1];
  }
  return lastDb;
}

export function shouldRefreshSchema(
  queryToCheck: string,
  isDocumentBased: boolean,
  driver?: Driver
): boolean {
  if (!queryToCheck.trim()) return false;

  // Redis family: always refresh
  if (driver && isKeyValueDriver(driver)) return true;

  if (isDocumentBased) {
    return (
      /\.createCollection\s*\(/i.test(queryToCheck) ||
      /\.dropDatabase\s*\(/i.test(queryToCheck) ||
      /\.drop\s*\(/i.test(queryToCheck) ||
      /\.renameCollection\s*\(/i.test(queryToCheck) ||
      /"operation"\s*:\s*"(create_collection|drop_collection|drop_database|rename_collection)"/i.test(
        queryToCheck
      )
    );
  }

  return /\b(CREATE|DROP|ALTER|TRUNCATE|RENAME)\b/i.test(queryToCheck);
}
