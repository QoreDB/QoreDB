// SPDX-License-Identifier: Apache-2.0

import { invoke } from '@/lib/transport';
import { dangerousConfirmationToken } from './confirmation';
import type { Namespace, QueryResult, Value } from './types';

export interface CollationInfo {
  name: string;
  is_default: boolean;
}

export interface CharsetInfo {
  name: string;
  description: string;
  default_collation: string;
  collations: CollationInfo[];
}

export interface CreationOptions {
  charsets: CharsetInfo[];
}

export async function getCreationOptions(sessionId: string): Promise<{
  success: boolean;
  options?: CreationOptions;
  error?: string;
}> {
  return invoke('get_creation_options', { sessionId });
}

export async function createDatabase(
  sessionId: string,
  name: string,
  options?: Record<string, unknown>,
  acknowledgedDangerous?: boolean
): Promise<{
  success: boolean;
  error?: string;
}> {
  const confirmationToken = await dangerousConfirmationToken(sessionId, acknowledgedDangerous);
  return invoke('create_database', {
    sessionId,
    name,
    options,
    acknowledgedDangerous,
    confirmationToken,
  });
}

export async function dropDatabase(
  sessionId: string,
  name: string,
  acknowledgedDangerous?: boolean
): Promise<{
  success: boolean;
  error?: string;
}> {
  const confirmationToken = await dangerousConfirmationToken(sessionId, acknowledgedDangerous);
  return invoke('drop_database', {
    sessionId,
    name,
    acknowledgedDangerous,
    confirmationToken,
  });
}

/** One column of a foreign key: a composite key is a run of `position` 0, 1… */
export interface ForeignKey {
  column: string;
  referenced_table: string;
  referenced_column: string;
  referenced_schema?: string;
  referenced_database?: string;
  constraint_name?: string;
  is_virtual?: boolean;
  position?: number;
  /** Referential actions, absent when they are the default `NO ACTION`. */
  on_delete?: string;
  on_update?: string;
}

export interface RelationFilter {
  foreignKey: ForeignKey;
  value: Value;
}

export interface TableIndex {
  name: string;
  columns: string[];
  is_unique: boolean;
  is_primary: boolean;
  /**
   * Engine-specific index type (e.g. "btree", "hash", "gin", "gist",
   * "fulltext", "text", "2dsphere"). Absent or `null` when not reported
   * by the driver.
   */
  index_type?: string | null;
  /** Condition of a partial index. */
  predicate?: string;
  /** The statement that creates it, when the other fields do not say it all. */
  definition?: string;
  /** Exists through a constraint, which is what has to be dropped. */
  is_constraint?: boolean;
}

export interface CheckConstraint {
  name?: string | null;
  expression: string;
}

export type SchemaGapKind =
  | 'trigger'
  | 'row_security'
  | 'partitioning'
  | 'inheritance'
  | 'constraint'
  | 'constraint_option'
  | 'storage_option'
  | 'type'
  | 'identity_option'
  | 'unavailable';

/** Something a table has that its description leaves out. */
export interface SchemaGap {
  kind: SchemaGapKind;
  name: string;
  /** What it says, when it is read all the same. */
  detail?: string;
}

export interface TableSchema {
  columns: TableColumn[];
  primary_key?: string[];
  foreign_keys: ForeignKey[];
  row_count_estimate?: number | null;
  indexes: TableIndex[];
  checks?: CheckConstraint[];
  comment?: string;
  /** Absent when the driver never says what it leaves out. */
  gaps?: SchemaGap[];
}

export interface TableColumn {
  name: string;
  data_type: string;
  nullable: boolean;
  default_value?: string;
  is_primary_key: boolean;
  is_auto_increment?: boolean;
  /** Computed by the database, which refuses any value for it. */
  generated?: GeneratedColumn;
  /** `ALWAYS` or `BY DEFAULT` for an SQL identity, `AUTOINCREMENT` on SQLite. */
  identity?: string;
  /** When it is not the default of its type or table. */
  collation?: string;
  comment?: string;
}

export interface GeneratedColumn {
  expression: string;
  stored: boolean;
}

export type CancelSupport = 'none' | 'best_effort' | 'driver';

export type SnapshotSupport = 'none' | 'pit' | 'transaction';

/** What a driver can promise about walking a result set. */
export interface PaginationCapability {
  keyset: boolean;
  requires_unique_key: boolean;
  supports_backward: boolean;
  snapshot: SnapshotSupport;
  /** Highest `offset + limit` the engine serves, when it caps it at all. */
  max_offset_window: number | null;
}

export interface DriverCapabilities {
  transactions: boolean;
  mutations: boolean;
  cancel: CancelSupport;
  supports_ssh: boolean;
  schema: boolean;
  streaming: boolean;
  explain: boolean;
  /** Prefix that yields an execution plan in the engine's dialect; absent when unsupported. */
  explain_prefix?: string | null;
  maintenance: boolean;
  /** Changes made in the grid are recorded with the values before and after. */
  row_history?: boolean;
  pagination: PaginationCapability;
}

export interface DriverInfo {
  id: string;
  name: string;
  capabilities: DriverCapabilities;
}

export async function describeTable(
  sessionId: string,
  namespace: Namespace,
  table: string,
  connectionId?: string
): Promise<{
  success: boolean;
  schema?: TableSchema;
  error?: string;
}> {
  return invoke('describe_table', { sessionId, namespace, table, connectionId });
}

export async function previewTable(
  sessionId: string,
  namespace: Namespace,
  table: string,
  limit: number = 100,
  bypassCache: boolean = false
): Promise<{
  success: boolean;
  result?: QueryResult;
  error?: string;
}> {
  return invoke('preview_table', { sessionId, namespace, table, limit, bypassCache });
}

export interface VirtualRelation {
  id: string;
  source_database: string;
  source_schema?: string;
  source_table: string;
  source_column: string;
  referenced_table: string;
  referenced_column: string;
  referenced_schema?: string;
  referenced_database?: string;
  label?: string;
}

export async function listVirtualRelations(connectionId: string): Promise<{
  success: boolean;
  relations?: VirtualRelation[];
  error?: string;
}> {
  return invoke('list_virtual_relations', { connectionId });
}

export async function addVirtualRelation(
  connectionId: string,
  relation: VirtualRelation
): Promise<{ success: boolean; error?: string }> {
  return invoke('add_virtual_relation', { connectionId, relation });
}

export async function updateVirtualRelation(
  connectionId: string,
  relation: VirtualRelation
): Promise<{ success: boolean; error?: string }> {
  return invoke('update_virtual_relation', { connectionId, relation });
}

export async function deleteVirtualRelation(
  connectionId: string,
  relationId: string
): Promise<{ success: boolean; error?: string }> {
  return invoke('delete_virtual_relation', { connectionId, relationId });
}

export async function getDriverInfo(sessionId: string): Promise<{
  success: boolean;
  driver?: DriverInfo;
  error?: string;
}> {
  return invoke('get_driver_info', { sessionId });
}

export async function listDrivers(): Promise<{
  success: boolean;
  drivers: DriverInfo[];
  error?: string;
}> {
  return invoke('list_drivers');
}
