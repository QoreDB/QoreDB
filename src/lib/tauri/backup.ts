// SPDX-License-Identifier: Apache-2.0

/**
 * Backup / Restore Tauri API.
 *
 * The backend spawns the official CLI tools (`pg_dump`, `mysqldump`, …) and
 * streams their stdout/stderr as `backup-progress` events keyed by `job_id`.
 * Use {@link listenBackupProgress} to consume them.
 */

import type { TFunction } from 'i18next';
import { invoke, listen, type UnlistenFn } from '@/lib/transport';
import { dangerousConfirmationToken } from './confirmation';

export type BackupTool =
  | 'pg_dump'
  | 'pg_restore'
  | 'psql'
  | 'mysql_dump'
  | 'maria_db_dump'
  | 'mysql'
  | 'mongo_dump'
  | 'mongo_restore'
  | 'sqlite3';

export type BackupMode = 'full' | 'schema_only' | 'data_only';

export type BackupFormat = 'sql' | 'postgres_custom' | 'mongo_archive';

/**
 * Drivers where a connection maps to a single database (PostgreSQL family +
 * file-based engines). Backup/restore lives on the connection itself: the tree
 * only exposes schemas of that one database, never sibling databases.
 */
export const CONNECTION_BACKUP_DRIVERS = new Set([
  'postgres',
  'postgresql',
  'supabase',
  'neon',
  'timescaledb',
  'cockroachdb',
  'yugabytedb',
  'sqlite',
  'duckdb',
]);

/** Drivers driven by `pg_dump` / `pg_restore`, which alone offer the custom format. */
export const PG_BACKUP_DRIVERS = new Set([
  'postgres',
  'postgresql',
  'supabase',
  'neon',
  'timescaledb',
  'cockroachdb',
  'yugabytedb',
]);

/**
 * Drivers whose tree lists real sibling databases. Backup/restore lives on the
 * database node so each action targets exactly the database it sits under.
 */
export const DATABASE_NODE_BACKUP_DRIVERS = new Set([
  'mysql',
  'mariadb',
  'planetscale',
  'tidb',
  'starrocks',
  'doris',
  'singlestore',
  'mongodb',
  'documentdb',
]);

export interface BackupToolInfo {
  tool: BackupTool;
  binary_name: string;
  path: string | null;
  overridden: boolean;
}

/** Where to connect is resolved by the backend from the saved connection. */
export interface BackupOptions {
  mode: BackupMode;
  format: BackupFormat;
  /** Overrides the saved password. */
  password?: string | null;
  /** Overrides the database of the connection. */
  database?: string | null;
  tables: string[];
  output_path: string;
}

export interface RestoreOptions {
  password?: string | null;
  database?: string | null;
  input_path: string;
  format: BackupFormat;
}

export interface BackupJobOutcome {
  job_id: string;
  success: boolean;
  exit_code: number | null;
  /** What the backup does not hold, for want of a privilege. */
  left_out: ('routines' | 'events')[];
}

export type BackupEvent =
  | { kind: 'started'; job_id: string }
  | { kind: 'log'; stream: 'stdout' | 'stderr'; line: string }
  | { kind: 'completed'; success: boolean; code: number | null };

interface BackupProgressPayload {
  job_id: string;
  event: BackupEvent;
}

export async function detectBackupTools(): Promise<BackupToolInfo[]> {
  const { tools } = await invoke<{ tools: BackupToolInfo[] }>('detect_backup_tools');
  return tools;
}

export async function setBackupToolPath(tool: BackupTool, path: string): Promise<void> {
  await invoke<void>('set_backup_tool_path', { tool, path });
}

export async function startBackup(
  options: BackupOptions,
  connectionId: string,
  projectId: string
): Promise<BackupJobOutcome> {
  return invoke<BackupJobOutcome>('start_backup', { options, connectionId, projectId });
}

/** Call it only once the user has confirmed: it acknowledges the restore as dangerous. */
export async function startRestore(
  options: RestoreOptions,
  connectionId: string,
  projectId: string
): Promise<BackupJobOutcome> {
  // A restore has no session: the backend binds this token to the connection.
  const confirmationToken = await dangerousConfirmationToken(connectionId, true);
  return invoke<BackupJobOutcome>('start_restore', {
    options,
    connectionId,
    projectId,
    acknowledgedDangerous: true,
    confirmationToken,
  });
}

/** Refusals of `src-tauri/src/backup/mod.rs`, translated under `backup.errors`. */
export const BACKUP_ERRORS = [
  'backup_blocked_by_policy',
  'backup_confirmation_required',
  'backup_database_required',
  'backup_file_unreadable',
  'backup_in_memory',
  'backup_incomplete',
  'backup_other_databases',
  'backup_read_only',
  'backup_secret_option',
  'backup_tls_not_offered',
  'backup_tls_unsupported',
  'backup_tool_missing',
  'backup_truncated',
] as const;

/** Any other message is returned as it is. */
export function describeBackupError(t: TFunction, error: unknown): string {
  const message = error instanceof Error ? error.message : String(error);
  const code = BACKUP_ERRORS.find(code => message === code || message.startsWith(`${code}:`));
  if (!code) return message;
  const detail = message.slice(code.length + 1).trim();
  const label = t(`backup.errors.${code}`);
  return detail ? `${label} (${detail})` : label;
}

/**
 * Signal a running backup or restore job to abort. Resolves to `true` when
 * the job was found and the cancel signal was sent.
 */
export async function cancelBackup(jobId: string): Promise<boolean> {
  return invoke<boolean>('cancel_backup', { jobId });
}

/**
 * Subscribe to live progress events for a single job. The listener is invoked
 * for every stdout/stderr line and for the final completion event.
 */
export async function listenBackupProgress(
  jobId: string,
  onEvent: (event: BackupEvent) => void
): Promise<UnlistenFn> {
  return listen<BackupProgressPayload>('backup-progress', payload => {
    if (payload.payload.job_id === jobId) {
      onEvent(payload.payload.event);
    }
  });
}

/**
 * Subscribe to progress events from all jobs. The listener gets `(jobId, event)`.
 * Useful when the UI wants to track multiple concurrent jobs at once.
 */
export async function listenAllBackupProgress(
  onEvent: (jobId: string, event: BackupEvent) => void
): Promise<UnlistenFn> {
  return listen<BackupProgressPayload>('backup-progress', payload => {
    onEvent(payload.payload.job_id, payload.payload.event);
  });
}
