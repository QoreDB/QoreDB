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

/**
 * What a document query reads. The database is the one it names, which may not
 * be that of the connection.
 */
export function getDocumentTarget(
  query: string,
  defaultDatabase?: string
): { database?: string; collection: string } {
  let database = defaultDatabase;
  if (query.trim().startsWith('{')) {
    try {
      const named = JSON.parse(query)?.database;
      if (typeof named === 'string' && named) database = named;
    } catch {
      // Not a query that ran.
    }
  }
  return { database: database || undefined, collection: getCollectionFromQuery(query) };
}

export function getCollectionFromQuery(query: string): string {
  const trimmed = query.trim();
  if (trimmed.startsWith('{')) {
    try {
      const parsed = JSON.parse(trimmed);
      if (parsed && typeof parsed === 'object' && parsed.collection) {
        return String(parsed.collection);
      }
    } catch {
      return '';
    }
  }

  const directMatch = trimmed.match(/^db\.([a-zA-Z0-9_-]+)\./);
  if (directMatch) return directMatch[1];

  const getCollectionMatch = trimmed.match(/db\.getCollection\(['"]([^'"]+)['"]\)/);
  return getCollectionMatch ? getCollectionMatch[1] : '';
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
