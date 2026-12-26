// SPDX-License-Identifier: Apache-2.0

import { useMemo, useSyncExternalStore } from 'react';
import type { Namespace } from '@/lib/tauri';
import { getWorkspaceState } from '../stores/workspaceStore';

const STORAGE_KEY_PREFIX = 'qoredb_namespace_preferences';

export interface NamespacePreferences {
  /** Pinned first, opened with the connection, searched first. */
  favorite: Namespace | null;
  hidden: Namespace[];
}

const EMPTY: NamespacePreferences = { favorite: null, hidden: [] };

const listeners = new Set<() => void>();

function getStorageKey(): string {
  const { projectId } = getWorkspaceState();
  return projectId === 'default' ? STORAGE_KEY_PREFIX : `${STORAGE_KEY_PREFIX}_${projectId}`;
}

export function isSameNamespace(a: Namespace, b: Namespace): boolean {
  return a.database === b.database && (a.schema ?? '') === (b.schema ?? '');
}

function parseNamespace(value: unknown): Namespace | null {
  if (typeof value !== 'object' || value === null) return null;
  const { database, schema } = value as Record<string, unknown>;
  if (typeof database !== 'string') return null;
  return typeof schema === 'string' && schema ? { database, schema } : { database };
}

function readRaw(): string | null {
  try {
    return localStorage.getItem(getStorageKey());
  } catch {
    return null;
  }
}

function parse(raw: string | null): Record<string, unknown> {
  if (!raw) return {};
  try {
    const parsed: unknown = JSON.parse(raw);
    return typeof parsed === 'object' && parsed !== null && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : {};
  } catch {
    return {};
  }
}

function select(raw: string | null, connectionId: string | undefined): NamespacePreferences {
  if (!connectionId) return EMPTY;
  const entry = new Map(Object.entries(parse(raw))).get(connectionId);
  if (typeof entry !== 'object' || entry === null) return EMPTY;
  const { favorite, hidden } = entry as Record<string, unknown>;
  return {
    favorite: parseNamespace(favorite),
    hidden: Array.isArray(hidden)
      ? hidden.map(parseNamespace).filter(namespace => namespace !== null)
      : [],
  };
}

export function getNamespacePreferences(connectionId: string | undefined): NamespacePreferences {
  return select(readRaw(), connectionId);
}

function save(connectionId: string, next: NamespacePreferences): void {
  const entries = new Map(Object.entries(parse(readRaw())));
  if (next.favorite || next.hidden.length > 0) entries.set(connectionId, next);
  else entries.delete(connectionId);
  try {
    localStorage.setItem(getStorageKey(), JSON.stringify(Object.fromEntries(entries)));
  } catch {
    // Ignore localStorage write failures (quota/private mode)
  }
  for (const listener of listeners) listener();
}

/** A favorite is always visible: choosing one also shows it again. */
export function setFavoriteNamespace(connectionId: string, namespace: Namespace | null): void {
  const { hidden } = getNamespacePreferences(connectionId);
  save(connectionId, {
    favorite: namespace,
    hidden: namespace ? hidden.filter(ns => !isSameNamespace(ns, namespace)) : hidden,
  });
}

/** Hiding the favorite also clears it, so it cannot reopen by itself. */
export function setNamespaceHidden(
  connectionId: string,
  namespace: Namespace,
  isHidden: boolean
): void {
  const { favorite, hidden } = getNamespacePreferences(connectionId);
  const others = hidden.filter(ns => !isSameNamespace(ns, namespace));
  save(connectionId, {
    favorite: isHidden && favorite && isSameNamespace(favorite, namespace) ? null : favorite,
    hidden: isHidden ? [...others, namespace] : others,
  });
}

export function clearNamespacePreferences(connectionId: string): void {
  save(connectionId, EMPTY);
}

/**
 * Splits a connection's namespaces for display. The favorite comes first,
 * followed by the other schemas of its database so that a database stays grouped.
 * Both lists otherwise keep the server's order.
 */
export function arrangeNamespaces(
  namespaces: Namespace[],
  { favorite, hidden }: NamespacePreferences
): { visible: Namespace[]; hidden: Namespace[] } {
  const isHidden = (namespace: Namespace) => hidden.some(ns => isSameNamespace(ns, namespace));
  const rank = (namespace: Namespace) => {
    if (!favorite) return 0;
    if (isSameNamespace(namespace, favorite)) return 0;
    return namespace.database === favorite.database ? 1 : 2;
  };
  return {
    visible: namespaces.filter(ns => !isHidden(ns)).sort((a, b) => rank(a) - rank(b)),
    hidden: namespaces.filter(isHidden),
  };
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useNamespacePreferences(connectionId: string | undefined): NamespacePreferences {
  // The raw string is the snapshot: it is stable between writes and also follows
  // a workspace change, which switches the storage key.
  const raw = useSyncExternalStore(subscribe, readRaw);
  return useMemo(() => select(raw, connectionId), [raw, connectionId]);
}
