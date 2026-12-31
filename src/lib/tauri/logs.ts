// SPDX-License-Identifier: Apache-2.0

import { invoke } from '@/lib/transport';
import type {
  ConnectionMasking,
  Environment,
  MssqlAuthMode,
  SavedConnection,
  VaultResponse,
  VaultStatus,
} from './types';

export async function exportLogs(): Promise<{
  success: boolean;
  filename?: string;
  content?: string;
  error?: string;
}> {
  return invoke('export_logs');
}

export async function getLogsDirectory(): Promise<string> {
  return invoke('get_logs_directory');
}

export interface CrashReport {
  filename: string;
  recordedAt: string;
  kind: string;
  content: string;
}

export async function getPendingCrashReports(): Promise<CrashReport[]> {
  return invoke('get_pending_crash_reports');
}

export async function acknowledgeCrashReports(): Promise<number> {
  return invoke('acknowledge_crash_reports');
}

export async function getMetrics(): Promise<{
  success: boolean;
  metrics?: {
    total: number;
    failed: number;
    cancelled: number;
    timeouts: number;
    avg_ms?: number;
    max_ms?: number;
  };
  error?: string;
}> {
  return invoke('get_metrics');
}

export async function getVaultStatus(): Promise<VaultStatus> {
  return invoke('get_vault_status');
}

export async function setupMasterPassword(password: string): Promise<VaultResponse> {
  return invoke('setup_master_password', { password });
}

export async function unlockVault(password: string): Promise<VaultResponse> {
  return invoke('unlock_vault', { password });
}

export async function changeMasterPassword(
  current: string,
  password: string
): Promise<VaultResponse> {
  return invoke('change_master_password', { current, password });
}

export async function removeMasterPassword(password: string): Promise<VaultResponse> {
  return invoke('remove_master_password', { password });
}

export async function lockVault(): Promise<VaultResponse> {
  return invoke('lock_vault');
}

export async function saveConnection(input: {
  id: string;
  name: string;
  driver: string;
  environment: Environment;
  read_only: boolean;
  /** Omitted: the stored value is kept. */
  expose_to_agents?: boolean;
  /** Omitted: the stored rules are kept. */
  masking?: ConnectionMasking;
  host: string;
  port: number;
  username: string;
  password: string;
  database?: string;
  ssl: boolean;
  ssl_mode?: string;
  pool_max_connections?: number;
  pool_min_connections?: number;
  pool_acquire_timeout_secs?: number;
  project_id: string;
  mssql_auth?: MssqlAuthMode;
  /** Distributed cluster name for ClickHouse DDL (`ON CLUSTER`). */
  clickhouse_cluster?: string;
  ssh_tunnel?: {
    host: string;
    port: number;
    username: string;
    auth_type: string;
    password?: string;
    key_path?: string;
    key_passphrase?: string;

    host_key_policy: string;
    proxy_jump?: string;
    connect_timeout_secs: number;
    keepalive_interval_secs: number;
    keepalive_count_max: number;
  };
  proxy?: {
    proxy_type: string;
    host: string;
    port: number;
    username?: string;
    password?: string;
    connect_timeout_secs: number;
  };
}): Promise<VaultResponse> {
  return invoke('save_connection', { input });
}

export async function listSavedConnections(projectId: string): Promise<SavedConnection[]> {
  return invoke('list_saved_connections', { projectId });
}

export async function getConnectionCredentials(
  projectId: string,
  connectionId: string
): Promise<{
  success: boolean;
  password?: string;
  error?: string;
  reauthentication_required?: boolean;
}> {
  return invoke('get_connection_credentials', { projectId, connectionId });
}

export async function deleteSavedConnection(
  projectId: string,
  connectionId: string
): Promise<VaultResponse> {
  return invoke('delete_saved_connection', { projectId, connectionId });
}

export async function duplicateSavedConnection(
  projectId: string,
  connectionId: string
): Promise<{
  success: boolean;
  connection?: SavedConnection;
  error?: string;
}> {
  return invoke('duplicate_saved_connection', { projectId, connectionId });
}

export type LocalDataCategory =
  | 'time_travel'
  | 'replay'
  | 'snapshots'
  | 'audit_logs'
  | 'ai_models'
  | 'branches';

export interface LocalDataCategoryUsage {
  category: LocalDataCategory;
  path: string;
  bytes: number;
  file_count: number;
  encrypted_at_rest: boolean;
}

export interface LocalDataUsageResponse {
  app_data_dir: string;
  total_bytes: number;
  categories: LocalDataCategoryUsage[];
}

export async function getLocalDataUsage(): Promise<LocalDataUsageResponse> {
  return invoke('get_local_data_usage');
}

export async function purgeLocalDataCategory(
  category: LocalDataCategory
): Promise<LocalDataUsageResponse> {
  return invoke('purge_local_data_category', { category });
}
