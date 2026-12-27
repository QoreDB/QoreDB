// SPDX-License-Identifier: BUSL-1.1

import i18n from '@/i18n';
import type { DdlWarning, TableDefinition } from '@/lib/ddl';
import { invoke } from '@/lib/transport';
import type { SchemaGap } from './schema-browse';

/** Every table of a schema, as the backend reads it and as baselines keep it. */
export interface SchemaSnapshot {
  /** Absent from the baselines of QoreDB 0.1.43 and before. */
  format?: number;
  capturedAt: string;
  driver: string;
  /** Null for the whole connection. */
  database: string | null;
  /** By `database.schema.table`. */
  tables: Record<string, TableDefinition>;
}

export interface CapturedSchema {
  snapshot: SchemaSnapshot;
  /** Tables that could not be read, and that are not in the snapshot. */
  failedTables: string[];
}

export type TableStatus = 'added' | 'removed' | 'modified';

export interface ColumnChange {
  kind:
    | 'added'
    | 'removed'
    | 'type_changed'
    | 'nullability_changed'
    | 'default_changed'
    | 'comment_changed'
    | 'identity_changed'
    | 'expression_changed'
    | 'collation_changed';
  column: string;
  detail?: string;
}

export interface ObjectChange {
  kind: 'added' | 'removed' | 'modified';
  name: string;
}

export interface TableChange {
  key: string;
  table: string;
  schema: string | null;
  status: TableStatus;
  columns: ColumnChange[];
  indexes: ObjectChange[];
  foreignKeys: ObjectChange[];
  checks: ObjectChange[];
  primaryKey: ObjectChange[];
  isCommentChanged: boolean;
}

export interface SchemaDelta {
  changes: TableChange[];
  hasChanges: boolean;
  summary: { added: number; removed: number; modified: number };
  /** What tables have that cannot be described: a difference there is not seen. */
  uncompared: { key: string; gaps: SchemaGap[] }[];
  /** One side comes from a version that read less: what it lacks is taken as unchanged. */
  isLegacy: boolean;
}

export interface GeneratedMigration {
  up: string;
  down: string;
  warnings: DdlWarning[];
  /** `down` has statements that cannot bring the data back, commented out. */
  hasIrreversible: boolean;
  isEmpty: boolean;
  /** What `up` leaves out: the script must not be kept. */
  unexpressed: string[];
}

export async function captureSchemaSnapshot(
  sessionId: string,
  database?: string
): Promise<CapturedSchema> {
  try {
    return await invoke<CapturedSchema>('capture_schema_snapshot', { sessionId, database });
  } catch (error) {
    if (error === 'schema_capture_incomplete') {
      throw new Error(i18n.t('migrations.schemaEnumerationIncomplete'));
    }
    throw error;
  }
}

/** What separates `right`, the current schema, from `left`, the reference. */
export async function compareSchemaSnapshots(
  left: SchemaSnapshot,
  right: SchemaSnapshot,
  options?: { ignoreDatabase?: boolean; ignoreTables?: string[] }
): Promise<SchemaDelta> {
  return invoke('compare_schema_snapshots', { left, right, options });
}

export async function generateSchemaMigration(
  before: SchemaSnapshot,
  after: SchemaSnapshot
): Promise<GeneratedMigration> {
  return invoke('generate_schema_migration', { before, after });
}
