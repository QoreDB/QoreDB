// SPDX-License-Identifier: Apache-2.0

export interface RecoveryTab {
  id: string;
  type:
    | 'query'
    | 'table'
    | 'database'
    | 'diff'
    | 'federation'
    | 'snapshots'
    | 'notebook'
    | 'time-travel'
    | 'migrations'
    | 'chat'
    | 'replay';
  title: string;
  namespace?: {
    database: string;
    schema?: string;
  };
  tableName?: string;
  notebookPath?: string;
  /** Missing from the snapshots of earlier versions. */
  connectionId?: string;
}

export interface CrashRecoverySnapshot {
  updatedAt: number;
  projectId: string;
  connectionId: string;
  activeTabId: string | null;
  tabs: RecoveryTab[];
  queryDrafts: Record<string, string>;
  tableBrowserTabs: Record<string, string>;
  databaseBrowserTabs: Record<string, string>;
}

import { getCrashRecoverySettings } from './crashRecoverySettings';

const STORAGE_KEY = 'qoredb_crash_recovery';
const LEGACY_KEYS = ['qoredb_crash_recovery_v2', 'qoredb_crash_recovery_v1'];

function normalizeSnapshot(raw: string): CrashRecoverySnapshot | null {
  try {
    const parsed = JSON.parse(raw) as Partial<CrashRecoverySnapshot>;
    if (!parsed.connectionId || !parsed.projectId) return null;

    const updatedAt = typeof parsed.updatedAt === 'number' ? parsed.updatedAt : Date.now();

    // Enforce TTL: discard snapshots older than configured ttlHours
    const { ttlHours } = getCrashRecoverySettings();
    const ttlMs = ttlHours * 60 * 60 * 1000;
    if (Date.now() - updatedAt > ttlMs) {
      localStorage.removeItem(STORAGE_KEY);
      return null;
    }

    return {
      updatedAt,
      projectId: parsed.projectId,
      connectionId: parsed.connectionId,
      activeTabId: parsed.activeTabId ?? null,
      tabs: Array.isArray(parsed.tabs) ? parsed.tabs : [],
      queryDrafts: parsed.queryDrafts ?? {},
      tableBrowserTabs: parsed.tableBrowserTabs ?? {},
      databaseBrowserTabs: parsed.databaseBrowserTabs ?? {},
    };
  } catch {
    return null;
  }
}

export function getCrashRecoverySnapshot(): CrashRecoverySnapshot | null {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (raw) {
      return normalizeSnapshot(raw);
    }

    for (const key of LEGACY_KEYS) {
      const legacy = localStorage.getItem(key);
      if (!legacy) continue;
      const normalized = normalizeSnapshot(legacy);
      if (normalized) {
        localStorage.setItem(STORAGE_KEY, JSON.stringify(normalized));
        localStorage.removeItem(key);
        return normalized;
      }
    }

    return null;
  } catch {
    return null;
  }
}

export function saveCrashRecoverySnapshot(snapshot: CrashRecoverySnapshot): void {
  localStorage.setItem(STORAGE_KEY, JSON.stringify(snapshot));
}

export function clearCrashRecoverySnapshot(): void {
  localStorage.removeItem(STORAGE_KEY);
  for (const key of LEGACY_KEYS) {
    localStorage.removeItem(key);
  }
}
