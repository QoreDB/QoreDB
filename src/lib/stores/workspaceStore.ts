// SPDX-License-Identifier: Apache-2.0

import { useSyncExternalStore } from 'react';
import type { RecentWorkspace, WorkspaceInfo } from '../tauri';

interface WorkspaceState {
  activeWorkspace: WorkspaceInfo | null;
  recentWorkspaces: RecentWorkspace[];
  projectId: string;
  isLoading: boolean;
}

let state: WorkspaceState = {
  activeWorkspace: null,
  recentWorkspaces: [],
  projectId: 'default',
  isLoading: true,
};

const listeners = new Set<() => void>();
let contextGeneration = 0;

function emit() {
  for (const l of listeners) l();
}

function updateState(
  updater: Partial<WorkspaceState> | ((current: WorkspaceState) => Partial<WorkspaceState>)
): boolean {
  const patch = typeof updater === 'function' ? updater(state) : updater;
  const changed = (Object.keys(patch) as Array<keyof WorkspaceState>).some(
    key => !Object.is(state[key], patch[key])
  );
  if (!changed) return false;
  if (
    ('projectId' in patch && patch.projectId !== state.projectId) ||
    ('activeWorkspace' in patch && patch.activeWorkspace !== state.activeWorkspace) ||
    (patch.isLoading === true && !state.isLoading)
  )
    contextGeneration += 1;
  state = { ...state, ...patch };
  emit();
  return true;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

let changeGuard: (() => Promise<boolean>) | null = null;

/** Asked before another workspace closes the open tabs. */
export function setWorkspaceChangeGuard(guard: (() => Promise<boolean>) | null): void {
  changeGuard = guard;
}

export async function mayChangeWorkspace(): Promise<boolean> {
  return changeGuard ? changeGuard() : true;
}

export function getWorkspaceState(): WorkspaceState {
  return state;
}

/** Async work remains bound to one activation, even after an A/B/A round trip. */
export function captureWorkspaceScope(projectId = state.projectId): () => boolean {
  const generation = contextGeneration;
  const available = !state.isLoading && projectId === state.projectId;
  return () =>
    available &&
    !state.isLoading &&
    contextGeneration === generation &&
    state.projectId === projectId;
}

export function setActiveWorkspace(workspace: WorkspaceInfo | null, projectId: string) {
  updateState({ activeWorkspace: workspace, projectId, isLoading: false });
}

export function setRecentWorkspaces(recents: RecentWorkspace[]) {
  updateState({ recentWorkspaces: recents });
}

export function setWorkspaceLoading(loading: boolean) {
  updateState({ isLoading: loading });
}

export function useWorkspaceStore<T>(selector: (state: WorkspaceState) => T): T {
  return useSyncExternalStore(
    subscribe,
    () => selector(state),
    () => selector(state)
  );
}
