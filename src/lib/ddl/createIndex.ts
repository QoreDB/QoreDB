// SPDX-License-Identifier: Apache-2.0

import type { Driver } from '../connection/drivers';
import { getDdlCapabilities } from './driverCapabilities';
import { quoteIdentifier } from './identifiers';

/**
 * `CREATE INDEX` for one column of an existing table. Null when the driver has
 * no index support. Tables themselves are written by the backend, see
 * `buildTableDdl`.
 */
export function buildCreateIndexSQL(
  qualifiedTable: string,
  column: string,
  driver: Driver
): string | null {
  if (!getDdlCapabilities(driver).supportsIndexes) return null;
  const name = `idx_${qualifiedTable}_${column}`
    .replace(/[^A-Za-z0-9_]/g, '_')
    .replace(/_+/g, '_')
    .replace(/^_|_$/g, '')
    .slice(0, 60);
  return `CREATE INDEX ${quoteIdentifier(name, driver)} ON ${qualifiedTable} (${quoteIdentifier(column, driver)});`;
}
