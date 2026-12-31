// SPDX-License-Identifier: Apache-2.0

import { useCallback, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { DatabaseBrowserTab } from '@/components/Browser/DatabaseBrowser';
import type { TableBrowserTab } from '@/components/Browser/TableBrowser';
import {
  type CrashRecoverySnapshot,
  clearCrashRecoverySnapshot,
  getCrashRecoverySnapshot,
  saveCrashRecoverySnapshot,
} from '@/lib/diagnostics/crashRecovery';
import { errorText } from '@/lib/errorText';
import { loadCopy, loadDraft, readNotebook, saveDraft } from '@/lib/notebook/notebookIO';
import { dropCopiesExcept, getOpenNotebook, keepNotebook } from '@/lib/notebook/openNotebooks';
import { notify } from '@/lib/notify';
import type { OpenTab } from '@/lib/tabs';
import { connectSavedConnection, findConnection, type SavedConnection } from '@/lib/tauri';
import { useWorkspace } from '@/providers/WorkspaceProvider';

function sanitizeTableBrowserTabs(input?: Record<string, string>): Record<string, TableBrowserTab> {
  const result: Record<string, TableBrowserTab> = {};
  if (!input) return result;
  for (const [id, tab] of Object.entries(input)) {
    if (tab === 'data' || tab === 'structure' || tab === 'info') {
      result[id] = tab;
    }
  }
  return result;
}

function sanitizeDatabaseBrowserTabs(
  input?: Record<string, string>
): Record<string, DatabaseBrowserTab> {
  const result: Record<string, DatabaseBrowserTab> = {};
  if (!input) return result;
  for (const [id, tab] of Object.entries(input)) {
    if (tab === 'overview' || tab === 'tables' || tab === 'schema') {
      result[id] = tab;
    }
  }
  return result;
}

export interface RecoveryState {
  snapshot: CrashRecoverySnapshot | null;
  connectionName: string | null;
  isMissing: boolean;
  isLoading: boolean;
  error: string | null;
}

export interface RestoredSession {
  sessionId: string;
  connection: SavedConnection;
  tabs: OpenTab[];
  activeTabId: string | null;
  queryDrafts: Record<string, string>;
  tableBrowserTabs: Record<string, TableBrowserTab>;
  databaseBrowserTabs: Record<string, DatabaseBrowserTab>;
}

export function useRecovery() {
  const { t } = useTranslation();
  const { projectId } = useWorkspace();
  const [state, setState] = useState<RecoveryState>({
    snapshot: null,
    connectionName: null,
    isMissing: false,
    isLoading: false,
    error: null,
  });

  useEffect(() => {
    dropCopiesExcept(getCrashRecoverySnapshot()?.tabs.map(tab => tab.id) ?? []);
  }, []);

  // Load recovery snapshot on mount
  useEffect(() => {
    const snapshot = getCrashRecoverySnapshot();
    if (!snapshot) return;

    setState(prev => ({ ...prev, snapshot }));

    const isOtherWorkspace = snapshot.projectId !== projectId;

    findConnection(projectId, snapshot.connectionId)
      .then(match => {
        setState(prev => ({
          ...prev,
          connectionName: match?.name ?? null,
          isMissing: !match,
          error: !match && isOtherWorkspace ? t('recovery.differentWorkspace') : null,
        }));
      })
      .catch(() => {
        setState(prev => ({
          ...prev,
          connectionName: null,
          isMissing: true,
        }));
      });
  }, [projectId]);

  const restore = useCallback(async (): Promise<RestoredSession | null> => {
    if (!state.snapshot) return null;

    setState(prev => ({ ...prev, isLoading: true, error: null }));

    try {
      const match = await findConnection(projectId, state.snapshot.connectionId);

      if (!match) {
        const isOtherWorkspace = state.snapshot?.projectId !== projectId;
        setState(prev => ({
          ...prev,
          isMissing: true,
          error: isOtherWorkspace
            ? t('recovery.differentWorkspace')
            : t('recovery.missingConnection'),
          isLoading: false,
        }));
        return null;
      }

      const result = await connectSavedConnection(projectId, match.id);
      if (!result.success || !result.session_id) {
        setState(prev => ({
          ...prev,
          error: result.error || t('recovery.restoreFailed'),
          isLoading: false,
        }));
        return null;
      }

      const lostTabs = new Set<string>();
      for (const { id, type, title, notebookPath: path } of state.snapshot.tabs) {
        if (type !== 'notebook' || loadDraft(id)) continue;
        const notebook = path && (await readNotebook(path).catch(() => null));
        // A file picked before the restart is usually no longer readable: what the
        // tab showed comes back as changes to save again.
        const copy = notebook ? null : loadCopy(id);
        if (notebook) keepNotebook(id, { notebook, path, isDirty: false });
        else if (copy) {
          keepNotebook(id, { notebook: copy, path: null, isDirty: Boolean(path) });
          if (path) saveDraft(id, copy);
        } else if (path) {
          lostTabs.add(id);
          notify.warning(t('recovery.notebookToReopen', { name: title }), { description: path });
        }
      }

      const snapshotConnectionId = state.snapshot.connectionId;
      const keptTabs = state.snapshot.tabs.filter(tab => !lostTabs.has(tab.id));
      const restoredTabs: OpenTab[] = keptTabs.map(tab => {
        const restored: OpenTab = {
          id: tab.id,
          type: tab.type,
          title: tab.title,
          namespace: tab.namespace,
          tableName: tab.tableName,
          connectionId: tab.connectionId ?? snapshotConnectionId,
        };

        if (tab.type === 'query') {
          const query = state.snapshot?.queryDrafts[tab.id];
          if (query) {
            restored.initialQuery = query;
          }
        }

        if (tab.type === 'notebook') {
          const open = getOpenNotebook(tab.id);
          restored.notebookPath = open?.path ?? undefined;
          restored.notebookDirty = open ? open.isDirty : loadDraft(tab.id) !== null;
        }

        return restored;
      });

      // Clear recovery after successful restore
      clearCrashRecoverySnapshot();
      setState({
        snapshot: null,
        connectionName: null,
        isMissing: false,
        isLoading: false,
        error: null,
      });

      return {
        sessionId: result.session_id,
        connection: {
          ...match,
          environment: match.environment,
          read_only: match.read_only,
        },
        tabs: restoredTabs,
        activeTabId: lostTabs.has(state.snapshot.activeTabId ?? '')
          ? null
          : state.snapshot.activeTabId,
        queryDrafts: state.snapshot?.queryDrafts,
        tableBrowserTabs: sanitizeTableBrowserTabs(state.snapshot?.tableBrowserTabs),
        databaseBrowserTabs: sanitizeDatabaseBrowserTabs(state.snapshot?.databaseBrowserTabs),
      };
    } catch (err) {
      setState(prev => ({
        ...prev,
        error: errorText(err, t('common.unknownError')),
        isLoading: false,
      }));
      return null;
    }
  }, [state.snapshot, projectId, t]);

  const discard = useCallback(() => {
    clearCrashRecoverySnapshot();
    setState({
      snapshot: null,
      connectionName: null,
      isMissing: false,
      isLoading: false,
      error: null,
    });
  }, []);

  return {
    state,
    restore,
    discard,
    saveSnapshot: saveCrashRecoverySnapshot,
  };
}
