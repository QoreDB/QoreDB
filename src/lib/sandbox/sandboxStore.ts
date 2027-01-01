// SPDX-License-Identifier: Apache-2.0

// Sandbox state and preferences, persisted to localStorage.

import i18n from '../../i18n';
import { notify } from '../notify';
import type { Namespace, RowData, TableSchema, Value } from '../tauri';
import type {
  SandboxChange,
  SandboxChangeGroup,
  SandboxPreferences,
  SandboxSession,
  SandboxState,
} from './sandboxTypes';

const STATE_KEY = 'qoredb_sandbox_state';
const PREFS_KEY = 'qoredb_sandbox_prefs';
const PREFS_EVENT = 'qoredb:sandbox-prefs';
const BACKUP_KEY = 'qoredb_sandbox_backup';

const DEFAULT_PREFERENCES: SandboxPreferences = {
  deleteDisplay: 'strikethrough',
  confirmOnDiscard: true,
  autoCollapsePanel: false,
  panelPageSize: 100,
};

type SandboxListener = (sessionId: string) => void;
const listeners: Set<SandboxListener> = new Set();

function notifySandboxQuotaExceeded(isBackup = false): void {
  const title = i18n.t('sandbox.quotaExceeded', {
    defaultValue: 'Local storage quota exceeded for Sandbox changes',
  });
  const description = i18n.t('sandbox.quotaExceededHint', {
    defaultValue: 'Apply or discard pending changes to free space.',
  });
  if (isBackup) {
    notify.warning(title, { description });
  } else {
    notify.error(title, undefined, { description });
  }
}

function generateChangeId(): string {
  return `change_${Date.now()}_${Math.random().toString(36).slice(2, 11)}`;
}

const connections = new Map<string, string>();

/** The changes of `sessionId` are kept from now on under its connection. */
export function keepSandboxOf(sessionId: string, connectionId: string): void {
  connections.set(sessionId, connectionId);
}

function notifyListeners(sessionId: string): void {
  const connectionId = connections.get(sessionId);
  if (connectionId) saveSandboxBackup(connectionId, sessionId);
  listeners.forEach(listener => {
    try {
      listener(sessionId);
    } catch {
      // Ignore listener errors
    }
  });
}

export function getSandboxState(): SandboxState {
  try {
    const data = localStorage.getItem(STATE_KEY);
    if (!data) return { sessions: {} };
    return JSON.parse(data) as SandboxState;
  } catch {
    return { sessions: {} };
  }
}

export function saveSandboxState(state: SandboxState): boolean {
  const serialized = JSON.stringify(state);
  try {
    localStorage.setItem(STATE_KEY, serialized);
    return true;
  } catch {
    try {
      // Backups duplicate active session changes; evict backup storage first so
      // the primary sandbox buffer can still be persisted when near the quota.
      localStorage.removeItem?.(BACKUP_KEY);
      localStorage.setItem(STATE_KEY, serialized);
      return true;
    } catch {
      notifySandboxQuotaExceeded(false);
      return false;
    }
  }
}

export function getSandboxPreferences(): SandboxPreferences {
  try {
    const data = localStorage.getItem(PREFS_KEY);
    if (!data) return { ...DEFAULT_PREFERENCES };
    const parsed = JSON.parse(data);
    const panelPageSize =
      typeof parsed.panelPageSize === 'number' && parsed.panelPageSize >= 20
        ? Math.floor(parsed.panelPageSize)
        : DEFAULT_PREFERENCES.panelPageSize;
    return { ...DEFAULT_PREFERENCES, ...parsed, panelPageSize };
  } catch {
    return { ...DEFAULT_PREFERENCES };
  }
}

export function setSandboxPreferences(prefs: Partial<SandboxPreferences>): void {
  const current = getSandboxPreferences();
  const updated = { ...current, ...prefs };
  if (typeof updated.panelPageSize === 'number' && updated.panelPageSize < 20) {
    updated.panelPageSize = 20;
  }
  try {
    localStorage.setItem(PREFS_KEY, JSON.stringify(updated));
  } catch {
    notifySandboxQuotaExceeded(true);
  }
  if (typeof window !== 'undefined') {
    window.dispatchEvent(new CustomEvent(PREFS_EVENT, { detail: updated }));
  }
}

export function getSandboxSession(sessionId: string): SandboxSession {
  const state = getSandboxState();
  if (state.sessions[sessionId]) {
    return state.sessions[sessionId];
  }
  return {
    sessionId,
    isActive: false,
    activatedAt: 0,
    changes: [],
  };
}

export function isSandboxActive(sessionId: string): boolean {
  const session = getSandboxSession(sessionId);
  return session.isActive;
}

export function activateSandbox(sessionId: string): void {
  const state = getSandboxState();
  const existing = state.sessions[sessionId];

  state.sessions[sessionId] = {
    sessionId,
    isActive: true,
    activatedAt: Date.now(),
    changes: existing?.changes ?? [],
  };

  saveSandboxState(state);
  notifyListeners(sessionId);
}

export function deactivateSandbox(sessionId: string, clearChanges = false): void {
  const state = getSandboxState();
  const existing = state.sessions[sessionId];

  if (existing) {
    state.sessions[sessionId] = {
      ...existing,
      isActive: false,
      changes: clearChanges ? [] : existing.changes,
    };
    saveSandboxState(state);
    notifyListeners(sessionId);
  }
}

export function addSandboxChange(change: Omit<SandboxChange, 'id' | 'timestamp'>): SandboxChange {
  const state = getSandboxState();
  const session = state.sessions[change.sessionId] ?? {
    sessionId: change.sessionId,
    isActive: true,
    activatedAt: Date.now(),
    changes: [],
  };

  const newChange: SandboxChange = {
    ...change,
    id: generateChangeId(),
    timestamp: Date.now(),
  };

  // Updates/deletes that target a row inserted in the same sandbox are folded
  // into the original insert rather than stacked as separate changes.
  if (change.type === 'update' || change.type === 'delete') {
    const existingInsertIndex = session.changes.findIndex(
      c =>
        c.type === 'insert' &&
        c.tableName === change.tableName &&
        c.namespace.database === change.namespace.database &&
        c.namespace.schema === change.namespace.schema &&
        matchesPrimaryKey(c.newValues, change.primaryKey)
    );

    if (existingInsertIndex >= 0) {
      if (change.type === 'delete') {
        session.changes.splice(existingInsertIndex, 1);
        state.sessions[change.sessionId] = session;
        saveSandboxState(state);
        notifyListeners(change.sessionId);
        return newChange; // ghost change, returned for API consistency
      } else {
        const existingInsert = session.changes[existingInsertIndex];
        existingInsert.newValues = {
          ...existingInsert.newValues,
          ...change.newValues,
        };
        state.sessions[change.sessionId] = session;
        saveSandboxState(state);
        notifyListeners(change.sessionId);
        return existingInsert;
      }
    }

    // Coalesce consecutive updates to the same row into one change.
    if (change.type === 'update') {
      const existingUpdateIndex = session.changes.findIndex(
        c =>
          c.type === 'update' &&
          c.tableName === change.tableName &&
          c.namespace.database === change.namespace.database &&
          c.namespace.schema === change.namespace.schema &&
          matchesPrimaryKey(c.primaryKey, change.primaryKey)
      );

      if (existingUpdateIndex >= 0) {
        const existingUpdate = session.changes[existingUpdateIndex];
        existingUpdate.newValues = {
          ...existingUpdate.newValues,
          ...change.newValues,
        };
        existingUpdate.timestamp = Date.now();
        state.sessions[change.sessionId] = session;
        saveSandboxState(state);
        notifyListeners(change.sessionId);
        return existingUpdate;
      }
    }
  }

  session.changes.push(newChange);
  state.sessions[change.sessionId] = session;
  saveSandboxState(state);
  notifyListeners(change.sessionId);

  return newChange;
}

function matchesPrimaryKey(
  values: Record<string, Value> | RowData | undefined,
  primaryKey: RowData | undefined
): boolean {
  if (!values || !primaryKey?.columns) return false;

  const valueMap =
    (values as RowData).columns !== undefined
      ? (values as RowData).columns
      : (values as Record<string, Value>);

  const pkColumns = Object.keys(primaryKey.columns);
  return pkColumns.every(col => {
    const v1 = valueMap[col];
    const v2 = primaryKey.columns[col];
    if (v1 === v2) return true;
    if (typeof v1 === 'object' && typeof v2 === 'object' && v1 !== null && v2 !== null) {
      return stableStringify(v1) === stableStringify(v2);
    }
    return false;
  });
}

function stableStringify(value: unknown): string {
  if (value === null) return 'null';
  if (Array.isArray(value)) {
    return `[${value.map(stableStringify).join(',')}]`;
  }
  if (typeof value === 'object') {
    const obj = value as Record<string, unknown>;
    const keys = Object.keys(obj).sort();
    return `{${keys.map(k => `${k}:${stableStringify(obj[k])}`).join(',')}}`;
  }
  return JSON.stringify(value);
}

export function removeSandboxChange(sessionId: string, changeId: string): void {
  const state = getSandboxState();
  const session = state.sessions[sessionId];

  if (session) {
    session.changes = session.changes.filter(c => c.id !== changeId);
    saveSandboxState(state);
    notifyListeners(sessionId);
  }
}

export function getChangesForTable(
  sessionId: string,
  namespace: Namespace,
  tableName: string
): SandboxChange[] {
  const session = getSandboxSession(sessionId);
  return session.changes.filter(
    c =>
      c.tableName === tableName &&
      c.namespace.database === namespace.database &&
      c.namespace.schema === namespace.schema
  );
}

export function getChangesCount(sessionId: string): number {
  const session = getSandboxSession(sessionId);
  return session.changes.length;
}

/** Remove only the submitted revisions confirmed by the backend. */
export function acknowledgeSandboxChanges(
  sessionId: string,
  submitted: SandboxChange[],
  appliedIndices: number[]
): void {
  const state = getSandboxState();
  const session = state.sessions[sessionId];
  if (!session) return;
  const confirmed = new Map(
    appliedIndices.flatMap(index => {
      const change = submitted[index];
      return change ? [[change.id, stableStringify(change)] as const] : [];
    })
  );
  session.changes = session.changes.filter(
    change => confirmed.get(change.id) !== stableStringify(change)
  );
  saveSandboxState(state);
  notifyListeners(sessionId);
}

export function clearSandboxChanges(sessionId: string): void {
  const state = getSandboxState();
  const session = state.sessions[sessionId];

  if (session) {
    session.changes = [];
    saveSandboxState(state);
    notifyListeners(sessionId);
  }
}

export function clearTableChanges(
  sessionId: string,
  namespace: Namespace,
  tableName: string
): void {
  const state = getSandboxState();
  const session = state.sessions[sessionId];

  if (session) {
    session.changes = session.changes.filter(
      c =>
        !(
          c.tableName === tableName &&
          c.namespace.database === namespace.database &&
          c.namespace.schema === namespace.schema
        )
    );
    saveSandboxState(state);
    notifyListeners(sessionId);
  }
}

export function getGroupedChanges(sessionId: string): SandboxChangeGroup[] {
  const session = getSandboxSession(sessionId);
  const groups = new Map<string, SandboxChangeGroup>();

  for (const change of session.changes) {
    const key = `${change.namespace.database}:${change.namespace.schema ?? ''}:${change.tableName}`;

    if (!groups.has(key)) {
      const displayName = change.namespace.schema
        ? `${change.namespace.schema}.${change.tableName}`
        : change.tableName;

      groups.set(key, {
        namespace: change.namespace,
        tableName: change.tableName,
        displayName,
        changes: [],
        counts: { insert: 0, update: 0, delete: 0 },
      });
    }

    const group = groups.get(key)!;
    group.changes.push(change);
    group.counts[change.type]++;
  }

  return Array.from(groups.values()).sort((a, b) => {
    const latestA = Math.max(...a.changes.map(c => c.timestamp));
    const latestB = Math.max(...b.changes.map(c => c.timestamp));
    return latestB - latestA;
  });
}

export function removeSandboxSession(sessionId: string): void {
  const state = getSandboxState();
  delete state.sessions[sessionId];
  saveSandboxState(state);
}

export function subscribeSandbox(listener: SandboxListener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function subscribeSandboxPreferences(
  listener: (prefs: SandboxPreferences) => void
): () => void {
  const handler = (event: Event) => {
    const next = (event as CustomEvent<SandboxPreferences>).detail;
    if (next) {
      listener(next);
    }
  };
  window.addEventListener(PREFS_EVENT, handler as EventListener);
  return () => {
    window.removeEventListener(PREFS_EVENT, handler as EventListener);
  };
}

interface SandboxBackup {
  sessionId: string;
  isActive: boolean;
  changes: SandboxChange[];
  savedAt: number;
}

function getSandboxBackups(): Record<string, SandboxBackup> {
  try {
    const raw = localStorage.getItem(BACKUP_KEY);
    if (!raw) return {};
    return JSON.parse(raw) as Record<string, SandboxBackup>;
  } catch {
    return {};
  }
}

export function saveSandboxBackup(connectionId: string, sessionId: string): boolean {
  const session = getSandboxSession(sessionId);
  const backups = getSandboxBackups();
  const former = backups[connectionId];
  // A new session starts without changes: those of the former one are still to
  // be offered.
  if (session.changes.length === 0 && former?.changes.length && former.sessionId !== sessionId) {
    return true;
  }
  backups[connectionId] = {
    sessionId,
    isActive: session.isActive,
    changes: session.changes,
    savedAt: Date.now(),
  };
  try {
    localStorage.setItem(BACKUP_KEY, JSON.stringify(backups));
    return true;
  } catch {
    notifySandboxQuotaExceeded(true);
    return false;
  }
}

export function getSandboxBackup(connectionId: string): SandboxBackup | null {
  const backups = getSandboxBackups();
  return backups[connectionId] ?? null;
}

export function clearSandboxBackup(connectionId: string): void {
  const backups = getSandboxBackups();
  if (backups[connectionId]) {
    delete backups[connectionId];
    try {
      localStorage.setItem(BACKUP_KEY, JSON.stringify(backups));
    } catch {
      // Ignore quota errors when shrinking backups
    }
  }
}

export function createInsertChange(
  sessionId: string,
  namespace: Namespace,
  tableName: string,
  newValues: Record<string, Value>,
  schema?: TableSchema
): SandboxChange {
  return addSandboxChange({
    sessionId,
    type: 'insert',
    namespace,
    tableName,
    newValues,
    schema,
  });
}

export function createBulkInsertChanges(
  sessionId: string,
  namespace: Namespace,
  tableName: string,
  rows: Array<Record<string, Value>>,
  schema?: TableSchema
): SandboxChange[] {
  if (rows.length === 0) return [];
  const state = getSandboxState();
  const session = state.sessions[sessionId] ?? {
    sessionId,
    isActive: true,
    activatedAt: Date.now(),
    changes: [],
  };
  const now = Date.now();
  const created: SandboxChange[] = rows.map(newValues => ({
    id: generateChangeId(),
    timestamp: now,
    sessionId,
    type: 'insert',
    namespace,
    tableName,
    newValues,
    schema,
  }));
  session.changes.push(...created);
  state.sessions[sessionId] = session;
  if (!saveSandboxState(state)) {
    return [];
  }
  notifyListeners(sessionId);
  return created;
}

export function createUpdateChange(
  sessionId: string,
  namespace: Namespace,
  tableName: string,
  primaryKey: RowData,
  oldValues: Record<string, Value>,
  newValues: Record<string, Value>,
  schema?: TableSchema
): SandboxChange {
  return addSandboxChange({
    sessionId,
    type: 'update',
    namespace,
    tableName,
    primaryKey,
    oldValues,
    newValues,
    schema,
  });
}

export function createDeleteChange(
  sessionId: string,
  namespace: Namespace,
  tableName: string,
  primaryKey: RowData,
  oldValues?: Record<string, Value>,
  schema?: TableSchema
): SandboxChange {
  return addSandboxChange({
    sessionId,
    type: 'delete',
    namespace,
    tableName,
    primaryKey,
    oldValues,
    schema,
  });
}

export function hasPendingChanges(sessionId: string): boolean {
  return getChangesCount(sessionId) > 0;
}

export function exportChanges(sessionId: string): SandboxChange[] {
  const session = getSandboxSession(sessionId);
  return [...session.changes];
}

export function importChanges(sessionId: string, changes: SandboxChange[]): void {
  const state = getSandboxState();
  const session = state.sessions[sessionId] ?? {
    sessionId,
    isActive: true,
    activatedAt: Date.now(),
    changes: [],
  };

  // Reassign IDs to avoid collisions with existing changes.
  const importedChanges = changes.map(c => ({
    ...c,
    id: generateChangeId(),
    sessionId,
  }));

  session.changes = [...session.changes, ...importedChanges];
  state.sessions[sessionId] = session;
  saveSandboxState(state);
  notifyListeners(sessionId);
}
