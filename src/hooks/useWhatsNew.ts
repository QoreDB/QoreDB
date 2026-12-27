// SPDX-License-Identifier: Apache-2.0

import { useEffect, useSyncExternalStore } from 'react';
import type { ChangelogEntry } from '@/data/changelog';
import { isOnboardingCompleted } from '@/lib/onboardingState';
import { setWhatsNewOpen } from '@/lib/stores/modalStore';
import { APP_VERSION } from '@/lib/version';

const LAST_SEEN_KEY = 'qoredb_last_seen_version';
const listeners = new Set<() => void>();

function notifyListeners(): void {
  listeners.forEach(listener => {
    listener();
  });
}

function compareVersions(a: string, b: string): number {
  const pa = a.split('.').map(n => Number.parseInt(n, 10) || 0);
  const pb = b.split('.').map(n => Number.parseInt(n, 10) || 0);
  for (let i = 0; i < Math.max(pa.length, pb.length); i++) {
    const diff = (pa[i] ?? 0) - (pb[i] ?? 0);
    if (diff !== 0) return diff > 0 ? 1 : -1;
  }
  return 0;
}

/** Loaded when shown: it grows with every version, and the app starts without it. */
let changelog: ChangelogEntry[] | null = null;

async function loadChangelog(): Promise<ChangelogEntry[]> {
  if (!changelog) {
    changelog = (await import('@/data/changelog')).CHANGELOG;
    notifyListeners();
  }
  return changelog;
}

function findEntry(entries: ChangelogEntry[] | null, version: string): ChangelogEntry | null {
  return entries?.find(e => e.version === version) ?? null;
}

export function markVersionSeen(version: string): void {
  try {
    localStorage.setItem(LAST_SEEN_KEY, version);
    notifyListeners();
  } catch {
    // ignore
  }
}

function readLastSeen(): string | null {
  try {
    return localStorage.getItem(LAST_SEEN_KEY);
  } catch {
    return null;
  }
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Null until `wanted`, then until it is loaded. */
export function useChangelog(wanted: boolean): ChangelogEntry[] | null {
  const entries = useSyncExternalStore(
    subscribe,
    () => changelog,
    () => changelog
  );
  useEffect(() => {
    if (wanted) void loadChangelog();
  }, [wanted]);
  return wanted ? entries : null;
}

/** The entry of the running version, when `wanted` and once it is loaded. */
export function useCurrentChangelog(wanted: boolean): ChangelogEntry | null {
  return findEntry(useChangelog(wanted), APP_VERSION);
}

export function useUnseenChangelog(): ChangelogEntry | null {
  const isUnseen = () => readLastSeen() !== APP_VERSION;
  return useCurrentChangelog(useSyncExternalStore(subscribe, isUnseen, isUnseen));
}

export function useHasUnseenChangelog(): boolean {
  return useUnseenChangelog() !== null;
}

/**
 * On mount, opens the What's New modal if the user is on a newer version
 * than what they last saw AND a changelog entry exists for the current version.
 *
 * First-ever launch (no stored version): silently records the current version
 * without showing the modal — the modal is for *upgrades*, not onboarding.
 */
export function useWhatsNew(): void {
  useEffect(() => {
    if (!isOnboardingCompleted()) return;
    const lastSeen = readLastSeen();
    if (!lastSeen) {
      markVersionSeen(APP_VERSION);
      return;
    }
    if (compareVersions(APP_VERSION, lastSeen) <= 0) return;
    // Opened before the entry is known, so that no other prompt takes its place.
    setWhatsNewOpen(true);
    void loadChangelog().then(entries => {
      if (findEntry(entries, APP_VERSION)) return;
      markVersionSeen(APP_VERSION);
      setWhatsNewOpen(false);
    });
  }, []);
}
