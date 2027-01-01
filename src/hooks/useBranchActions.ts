// SPDX-License-Identifier: Apache-2.0

import { useCallback, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { describeBranchError } from '@/lib/branches';
import { emitUiEvent, UI_EVENT_BRANCHES_CHANGED } from '@/lib/events/uiEvents';
import { notify } from '@/lib/notify';
import { confirmDialog } from '@/lib/stores/confirmStore';
import { createBranchChangesTab } from '@/lib/tabs';
import { type Branch, connectSavedConnection, deleteBranch, resetBranch } from '@/lib/tauri';
import { useSessionContext } from '@/providers/SessionProvider';
import { useTabContext } from '@/providers/TabProvider';
import { useWorkspace } from '@/providers/WorkspaceProvider';

export function useBranchActions() {
  const { t } = useTranslation();
  const { projectId } = useWorkspace();
  const { activeConnection, switchToConnection, disconnectActiveConnection, handleConnected } =
    useSessionContext();
  const { tabs, openTab, closeTab } = useTabContext();
  const [busyId, setBusyId] = useState<string | null>(null);

  const showChanges = useCallback(
    async (branch: Branch) => {
      // Tabs are only shown beside an open session.
      if (await switchToConnection(branch.connection.id)) {
        openTab(createBranchChangesTab(branch, t('branches.changesTitle', { name: branch.name })));
      }
    },
    [openTab, switchToConnection, t]
  );

  const reset = useCallback(
    async (branch: Branch) => {
      const confirmed = await confirmDialog({
        title: t('branches.resetTitle'),
        description: t('branches.resetDescription', { name: branch.name }),
        confirmLabel: t('branches.reset'),
      });
      if (!confirmed) return;
      setBusyId(branch.id);
      try {
        await resetBranch(projectId, branch.id);
        notify.success(t('branches.resetDone', { name: branch.name }));
        emitUiEvent(UI_EVENT_BRANCHES_CHANGED);
        if (activeConnection?.id === branch.connection.id) {
          // The session on the former file is closed.
          const result = await connectSavedConnection(projectId, branch.connection.id);
          if (result.success && result.session_id) {
            handleConnected(result.session_id, branch.connection);
          } else {
            await disconnectActiveConnection();
            notify.error(
              t('sidebar.connectionToFailed', { name: branch.name }),
              describeBranchError(t, result.error ?? '')
            );
          }
        }
      } catch (error) {
        notify.error(t('branches.resetFailed'), describeBranchError(t, error));
      } finally {
        setBusyId(null);
      }
    },
    [activeConnection?.id, disconnectActiveConnection, handleConnected, projectId, t]
  );

  const remove = useCallback(
    async (branch: Branch) => {
      const confirmed = await confirmDialog({
        title: t('branches.deleteTitle'),
        description: t('branches.deleteDescription', { name: branch.name }),
        confirmLabel: t('common.delete'),
      });
      if (!confirmed) return;
      setBusyId(branch.id);
      try {
        for (const tab of tabs.filter(tab => tab.connectionId === branch.connection.id)) {
          if (!(await closeTab(tab.id))) return;
        }
        if (activeConnection?.id === branch.connection.id) await disconnectActiveConnection();
        await deleteBranch(projectId, branch.id);
        notify.success(t('branches.deleteDone', { name: branch.name }));
      } catch (error) {
        notify.error(t('branches.deleteFailed'), describeBranchError(t, error));
      } finally {
        emitUiEvent(UI_EVENT_BRANCHES_CHANGED);
        setBusyId(null);
      }
    },
    [activeConnection?.id, closeTab, disconnectActiveConnection, projectId, t, tabs]
  );

  return { busyId, showChanges, reset, remove };
}
