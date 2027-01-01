// SPDX-License-Identifier: Apache-2.0

import { useCallback, useEffect, useState } from 'react';
import { UI_EVENT_BRANCHES_CHANGED } from '../lib/events/uiEvents';
import { captureWorkspaceScope, useWorkspaceStore } from '../lib/stores/workspaceStore';
import { type Branch, listBranches } from '../lib/tauri';

const EMPTY: Branch[] = [];

/** The branches of the workspace, never those of the one that was left. */
export function useBranches(): Branch[] {
  const workspace = useWorkspaceStore(state => state);
  const [revision, setRevision] = useState(0);
  const [snapshot, setSnapshot] = useState<{
    isCurrent: () => boolean;
    branches: Branch[];
  } | null>(null);
  const refresh = useCallback(() => setRevision(value => value + 1), []);

  useEffect(() => {
    window.addEventListener(UI_EVENT_BRANCHES_CHANGED, refresh);
    return () => window.removeEventListener(UI_EVENT_BRANCHES_CHANGED, refresh);
  }, [refresh]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: The counter explicitly requests a fresh read.
  useEffect(() => {
    if (workspace.isLoading) return;
    const isCurrent = captureWorkspaceScope(workspace.projectId);
    let active = true;
    listBranches(workspace.projectId).then(
      branches => {
        if (active && isCurrent()) setSnapshot({ isCurrent, branches });
      },
      error => console.warn('Failed to list the branches:', error)
    );
    return () => {
      active = false;
    };
  }, [workspace, revision]);

  return snapshot?.isCurrent() ? snapshot.branches : EMPTY;
}
