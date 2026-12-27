// SPDX-License-Identifier: Apache-2.0

import type { DdlScript, TableDefinition } from '@/lib/ddl';
import { invoke } from '@/lib/transport';
import type { Namespace } from './types';

/** The table as the DDL commands take it, read from the database. */
export async function readTableDefinition(
  sessionId: string,
  namespace: Namespace,
  table: string
): Promise<{ success: boolean; definition?: TableDefinition; error?: string }> {
  return invoke('read_table_definition', { sessionId, namespace, table });
}

export interface TableDdlRequest {
  driver: string;
  /** Left out to create the table. */
  before?: TableDefinition;
  after: TableDefinition;
  /** Old name, new name. */
  renames?: { columns: [string, string][] };
}

/** Writes the statements, without running them. */
export async function buildTableDdl(request: TableDdlRequest): Promise<DdlScript> {
  return invoke('build_table_ddl', { ...request });
}
