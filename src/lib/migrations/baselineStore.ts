// SPDX-License-Identifier: BUSL-1.1

//! Disk-backed schema baselines, one file per connection in `.qoredb/baselines/`.
//! A baseline is the reference schema used for drift detection and migration
//! generation. Files are keyed by the workspace-stable connection id and hold a
//! map of database -> snapshot, so a single connection used against several
//! databases keeps a baseline per database.

import { useSyncExternalStore } from 'react';
import {
  type SchemaSnapshot,
  wsDeleteBaseline,
  wsReadBaseline,
  wsWriteBaseline,
} from '@/lib/tauri';

/**
 * Version 1 held what the interface read of a table, less than the backend
 * does now. Those snapshots are still read, and compared as such. A version of
 * QoreDB that only knows them must not take the new ones for its own: it would
 * see a change in every table.
 */
const FILE_VERSION = 2;
const READABLE_VERSIONS = [1, FILE_VERSION];

interface BaselineFile {
  version: number;
  baselines: Record<string, SchemaSnapshot>;
}

/**
 * Parsed baseline file per connection id. Absent = not yet loaded from disk, or
 * not readable: taken for empty, it would be replaced by the next capture.
 */
const cache = new Map<string, BaselineFile>();
const listeners = new Set<() => void>();

function emit() {
  for (const l of listeners) l();
}

function emptyFile(): BaselineFile {
  return { version: FILE_VERSION, baselines: {} };
}

function dbKey(database?: string | null): string {
  return database ?? '';
}

function isSnapshot(value: unknown): value is SchemaSnapshot {
  return (
    typeof value === 'object' &&
    value !== null &&
    'tables' in value &&
    typeof (value as SchemaSnapshot).tables === 'object'
  );
}

/** `null` for a file that this version cannot read. */
export function parseBaselineFile(raw: string): BaselineFile | null {
  try {
    const parsed = JSON.parse(raw) as Partial<BaselineFile>;
    if (!READABLE_VERSIONS.includes(parsed?.version ?? 0) || typeof parsed.baselines !== 'object') {
      return null;
    }
    // Drop malformed entries rather than trusting the whole file blindly.
    const baselines: Record<string, SchemaSnapshot> = {};
    for (const [key, snapshot] of Object.entries(parsed.baselines ?? {})) {
      if (isSnapshot(snapshot)) baselines[key] = snapshot;
    }
    return { version: FILE_VERSION, baselines };
  } catch {
    return null;
  }
}

function serialize(file: BaselineFile): string {
  return JSON.stringify(file, null, 2);
}

/** Loads a connection's baseline file from disk into the cache (idempotent). */
export async function loadBaselineFile(connectionId: string): Promise<void> {
  cache.delete(connectionId);
  try {
    const raw = await wsReadBaseline(connectionId);
    const file = raw ? parseBaselineFile(raw) : emptyFile();
    if (file) cache.set(connectionId, file);
  } catch (err) {
    console.warn('Failed to load baseline file:', err);
  }
  emit();
}

function getBaseline(connectionId: string, database?: string | null): SchemaSnapshot | null {
  return cache.get(connectionId)?.baselines[dbKey(database)] ?? null;
}

/** Persists a snapshot as the baseline for (connection, database). Throws on write failure. */
export async function saveBaseline(
  connectionId: string,
  database: string | null | undefined,
  snapshot: SchemaSnapshot
): Promise<void> {
  if (!cache.has(connectionId)) await loadBaselineFile(connectionId);
  const current = cache.get(connectionId);
  if (!current) throw new Error('baseline_unreadable');
  const next: BaselineFile = {
    version: FILE_VERSION,
    baselines: { ...current.baselines, [dbKey(database)]: snapshot },
  };
  const ok = await wsWriteBaseline(connectionId, serialize(next));
  if (!ok) throw new Error('workspace_required');
  cache.set(connectionId, next);
  emit();
}

/** Removes the baseline for (connection, database), deleting the file if it becomes empty. */
export async function clearBaseline(
  connectionId: string,
  database: string | null | undefined
): Promise<void> {
  const current = cache.get(connectionId);
  if (!current || !(dbKey(database) in current.baselines)) return;
  const baselines = { ...current.baselines };
  delete baselines[dbKey(database)];
  const next: BaselineFile = { version: FILE_VERSION, baselines };
  if (Object.keys(baselines).length === 0) {
    await wsDeleteBaseline(connectionId);
  } else {
    await wsWriteBaseline(connectionId, serialize(next));
  }
  cache.set(connectionId, next);
  emit();
}

export function useBaseline(
  connectionId: string | null,
  database?: string | null
): SchemaSnapshot | null {
  const read = () => (connectionId ? getBaseline(connectionId, database) : null);
  return useSyncExternalStore(
    listener => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    read,
    read
  );
}
