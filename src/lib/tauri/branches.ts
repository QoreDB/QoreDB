// SPDX-License-Identifier: Apache-2.0

import { Channel } from '@tauri-apps/api/core';
import { invoke, isWeb } from '@/lib/transport';
import { listSavedConnections } from './logs';
import type { GeneratedMigration, SchemaDelta } from './schema-diff';
import type { SavedConnection } from './types';

const CONNECTION_PREFIX = 'branch_';

/** Drivers whose databases are files that can be copied with their values masked. */
const BRANCH_DRIVERS: ReadonlySet<string> = new Set(['sqlite', 'duckdb']);

export interface TableRef {
  schema?: string;
  name: string;
}

export interface BranchColumnRef {
  table: TableRef;
  column: string;
}

export type MaskStrategy = 'substitute' | 'null';

export interface Branch {
  id: string;
  name: string;
  driver: string;
  source: { workspaceId: string; connectionId: string; connectionName: string };
  createdAt: string;
  expiresAt?: string;
  masks: (BranchColumnRef & { strategy: MaskStrategy })[];
  lifted: BranchColumnRef[];
  /** Masked by being emptied, for lack of a substitute. */
  emptied: BranchColumnRef[];
  /** What the copy left out. */
  skipped: { kind: string; name: string; reason: string }[];
  /** The branch as a connection: it opens like any other one. */
  connection: SavedConnection;
  size: number;
  isExpired: boolean;
}

export interface PlannedColumn extends BranchColumnRef {
  dataType: string;
}

/** Columns that reference one another: they are masked together, or not at all. */
export interface MaskGroup {
  id: string;
  columns: PlannedColumn[];
  reason: 'detected' | 'rule' | 'connection';
  strategy: MaskStrategy;
  isLifted: boolean;
  problem: 'unsupported' | 'computed' | null;
}

export interface BranchPlan {
  groups: MaskGroup[];
  clear: PlannedColumn[];
}

export interface MaskRule extends BranchColumnRef {
  strategy: MaskStrategy;
}

export interface MaskChoices {
  /** Groups copied as they are although they look sensitive. */
  lifted: string[];
  /** Pro. */
  rules: MaskRule[];
}

export interface CopyProgress {
  table: string;
  done: number;
  total: number;
}

export interface ChangeCounts {
  inserted: number;
  updated: number;
  deleted: number;
}

export interface BranchTableChanges {
  table: TableRef;
  status: 'added' | 'removed' | 'kept';
  /** Null when rows cannot be told apart. */
  counts: ChangeCounts | null;
  keyless: 'noKey' | 'keyChanged' | 'virtual' | null;
  contentDiffers: boolean | null;
  uncomparedColumns: string[];
}

export interface BranchOverview {
  schema: SchemaDelta;
  data: { tables: BranchTableChanges[]; total: ChangeCounts };
}

export type BranchCell =
  | { kind: 'null' }
  | { kind: 'number' | 'text' | 'blob' | 'rawText'; value: string };

export type RowChangeKind = 'inserted' | 'updated' | 'deleted';

export type RowConflict = 'changedInSource' | 'deletedInSource' | 'keyTaken' | 'alreadyApplied';

export interface BranchRow {
  kind: RowChangeKind;
  before: BranchCell[] | null;
  after: BranchCell[] | null;
  /** Ranks of the columns that an update changed. */
  changed: number[];
  conflict: RowConflict | null;
}

export interface BranchRowsPage {
  columns: {
    name: string;
    dataType: string;
    isKey: boolean;
    isMasked: boolean;
    isAdded: boolean;
  }[];
  rows: BranchRow[];
  source: 'compared' | 'newTable' | 'unreachable' | 'schemaChanged' | 'keyMasked';
}

export interface BranchReturn {
  migration: GeneratedMigration;
  /** To run after the migration. */
  data: string;
  included: ChangeCounts;
  alreadyApplied: number;
  excludedRows: {
    table: TableRef;
    kind: RowChangeKind;
    key: BranchCell[];
    reason:
      | 'changedInSource'
      | 'deletedInSource'
      | 'keyTaken'
      | 'maskedValue'
      | 'unwritable'
      | 'emptyKey'
      | 'keyChanged'
      | 'referenced'
      | 'referenceExcluded';
  }[];
  excludedTables: {
    table: TableRef;
    reason:
      | 'noKey'
      | 'keyChanged'
      | 'keyMasked'
      | 'sourceSchemaChanged'
      | 'maskRenamed'
      | 'virtual';
  }[];
  uncomparedColumns: { table: TableRef; columns: string[] }[];
  /** Tables of the script whose triggers will also run. */
  tablesWithTriggers: TableRef[];
  isSourceSchemaChanged: boolean;
  /** Not every masked value copied by hand can be recognised. */
  hasUnmarkedMasks: boolean;
}

export function supportsBranches(connection: { id: string; driver: string }): boolean {
  return (
    !isWeb &&
    BRANCH_DRIVERS.has(connection.driver.toLowerCase()) &&
    !isBranchConnection(connection.id)
  );
}

export function isBranchConnection(connectionId: string): boolean {
  return connectionId.startsWith(CONNECTION_PREFIX);
}

export async function listBranches(projectId: string): Promise<Branch[]> {
  if (isWeb) return [];
  return invoke('list_branches', { projectId });
}

/** A saved connection, or the one that a branch stands for. */
export async function findConnection(
  projectId: string,
  connectionId: string
): Promise<SavedConnection | undefined> {
  const connections = isBranchConnection(connectionId)
    ? (await listBranches(projectId)).map(branch => branch.connection)
    : await listSavedConnections(projectId);
  return connections.find(connection => connection.id === connectionId);
}

export async function previewBranch(
  projectId: string,
  connectionId: string,
  masks: MaskChoices
): Promise<BranchPlan> {
  return invoke('preview_branch', { projectId, connectionId, masks });
}

export async function createBranch(
  projectId: string,
  input: { connectionId: string; name: string; masks: MaskChoices; days?: number },
  onProgress: (progress: CopyProgress) => void
): Promise<Branch> {
  const channel = new Channel<CopyProgress>();
  channel.onmessage = onProgress;
  return invoke('create_branch', { projectId, input, onProgress: channel });
}

export async function cancelBranchCreation(): Promise<void> {
  return invoke('cancel_branch_creation');
}

export async function resetBranch(projectId: string, branchId: string): Promise<void> {
  return invoke('reset_branch', { projectId, branchId });
}

export async function deleteBranch(projectId: string, branchId: string): Promise<void> {
  return invoke('delete_branch', { projectId, branchId });
}

export async function getBranchChanges(
  projectId: string,
  branchId: string
): Promise<BranchOverview> {
  return invoke('get_branch_changes', { projectId, branchId });
}

export async function getBranchRows(
  projectId: string,
  branchId: string,
  table: TableRef,
  offset: number,
  limit: number
): Promise<BranchRowsPage> {
  return invoke('get_branch_rows', { projectId, branchId, table, offset, limit });
}

export async function writeBranchReturn(
  projectId: string,
  branchId: string
): Promise<BranchReturn> {
  return invoke('write_branch_return', { projectId, branchId });
}
