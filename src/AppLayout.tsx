// SPDX-License-Identifier: Apache-2.0

import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Toaster } from 'sonner';
import { ResizeHandle } from '@/components/ui/resize-handle';
import {
  emitUiEvent,
  UI_EVENT_EXPORT_DATA,
  UI_EVENT_OPEN_HISTORY,
  UI_EVENT_OPEN_LOGS,
  UI_EVENT_REFRESH_TABLE,
  UI_EVENT_TOGGLE_SANDBOX,
} from '@/lib/events/uiEvents';
import {
  activateSandbox,
  isSandboxActive,
  keepSandboxOf,
  subscribeSandbox,
} from '@/lib/sandbox/sandboxStore';
import { getShortcut } from '@/utils/platform';
import { AppOverlays } from './components/AppOverlays';
import { DatabaseBrowser, type DatabaseBrowserTab } from './components/Browser/DatabaseBrowser';
import { TableBrowser, type TableBrowserTab } from './components/Browser/TableBrowser';
import { ConnectionUnavailable } from './components/Connection/ConnectionUnavailable';
import { CustomTitlebar } from './components/CustomTitlebar';
import { ConnectionDashboard } from './components/Dashboard/ConnectionDashboard';
import { WelcomeScreen } from './components/Home/WelcomeScreen';
import { LicenseGate } from './components/License/LicenseGate';
import { QueryPanel } from './components/Query/QueryPanel';
import { SandboxBorder, useSandboxExit } from './components/Sandbox';
import type { SearchResult } from './components/Search/GlobalSearch';
import { Sidebar } from './components/Sidebar/Sidebar';
import { useOpenNotebook } from './hooks/useOpenNotebook';

const DataDiffViewer = lazy(() =>
  import('./components/Diff/DataDiffViewer').then(m => ({
    default: m.DataDiffViewer,
  }))
);
const SchemaDiffViewer = lazy(() =>
  import('./components/Migrations/SchemaDiffViewer').then(m => ({
    default: m.SchemaDiffViewer,
  }))
);
const BranchChangesView = lazy(() =>
  import('./components/Branches/BranchChangesView').then(m => ({
    default: m.BranchChangesView,
  }))
);
const TimeTravelViewer = lazy(() =>
  import('./components/TimeTravel/TimeTravelViewer').then(m => ({
    default: m.TimeTravelViewer,
  }))
);
const FederationViewer = lazy(() =>
  import('./components/Federation/FederationViewer').then(m => ({
    default: m.FederationViewer,
  }))
);
const NotebookTab = lazy(() =>
  import('./components/Notebook').then(m => ({ default: m.NotebookTab }))
);
const ReplayTab = lazy(() => import('./components/Replay').then(m => ({ default: m.ReplayTab })));
const SettingsPage = lazy(() =>
  import('./components/Settings/SettingsPage').then(m => ({
    default: m.SettingsPage,
  }))
);
const SchemaExplainDialog = lazy(() =>
  import('./components/AI/SchemaExplainDialog').then(m => ({
    default: m.SchemaExplainDialog,
  }))
);
const SnapshotManager = lazy(() =>
  import('./components/Snapshot/SnapshotManager').then(m => ({
    default: m.SnapshotManager,
  }))
);
const MigrationsPanel = lazy(() =>
  import('./components/Migrations/MigrationsPanel').then(m => ({
    default: m.MigrationsPanel,
  }))
);
const PluginOutputView = lazy(() =>
  import('./components/Plugins/PluginOutputView').then(m => ({
    default: m.PluginOutputView,
  }))
);
const ChatView = lazy(() =>
  import('./components/Chat/ChatView').then(m => ({ default: m.ChatView }))
);

import { StatusBar } from './components/Status/StatusBar';
import { TabBar } from './components/Tabs/TabBar';
import { FeatureTour } from './components/Tour/FeatureTour';
import { ErrorBoundary } from './components/ui/error-boundary';
import { SkipLink } from './components/ui/skip-link';
import { useBranchActions } from './hooks/useBranchActions';
import type { useRecovery } from './hooks/useRecovery';
import { useResizableSidebar } from './hooks/useResizableSidebar';
import { useTheme } from './hooks/useTheme';
import { useTourManager } from './hooks/useTourManager';
import { useWebviewGuards } from './hooks/useWebviewGuards';
import { describeBranchError } from './lib/branches';
import { supportsSandbox } from './lib/connection/driverCapabilities';
import { Driver, getDriverMetadata } from './lib/connection/drivers';
import { buildQualifiedTableName } from './lib/ddl';
import { getDocsUrl, getDriverDocsPath, getSiteUrl } from './lib/externalLinks';
import { notify } from './lib/notify';
import { splitContributionId } from './lib/plugins';
import type { HistoryEntry } from './lib/query/history';
import type { QueryLibraryItem } from './lib/query/queryLibrary';
import { confirmSessionEnd } from './lib/sessionEnd';
import { lockApp, useAppLock } from './lib/stores/appLockStore';
import { confirmDialog } from './lib/stores/confirmStore';
import {
  handleEditConnection,
  openCreateBranchDialog,
  openSettingsSection,
  setConnectionModalOpen,
  setFulltextSearchOpen,
  setLibraryModalOpen,
  setSearchOpen,
  setSettingsOpen,
  toggleCheatsheet,
  toggleSidebar,
  toggleZenMode,
  useModalStore,
} from './lib/stores/modalStore';
import { setWorkspaceChangeGuard } from './lib/stores/workspaceStore';
import {
  belongsToAnotherConnection,
  createChatTab,
  createDatabaseTab,
  createDiffTab,
  createFederationTab,
  createMigrationsTab,
  createNotebookTab,
  createPluginOutputTab,
  createQueryTab,
  createReplayTab,
  createSchemaDiffTab,
  createSnapshotsTab,
  createTableTab,
  createTimeTravelTab,
  type OpenTab,
} from './lib/tabs';
import {
  type Collection,
  connectSavedConnection,
  type DatabaseEvent,
  type DriverCapabilities,
  getEventDefinition,
  getRoutineDefinition,
  getSequenceDefinition,
  getTriggerDefinition,
  type Namespace,
  type RelationFilter,
  type Routine,
  type RoutineType,
  type SavedConnection,
  type SearchFilter,
  type Sequence,
  supportsBranches,
  type Trigger,
} from './lib/tauri';
import { getRoutineTemplate } from './lib/templates/routineTemplates';
import { getEventTemplate, getTriggerTemplate } from './lib/templates/triggerTemplates';
import { openExternal } from './lib/transport';
import { useLicense } from './providers/LicenseProvider';
import { usePluginOutput } from './providers/PluginOutputProvider';
import { usePlugins } from './providers/PluginProvider';
import { useSessionContext } from './providers/SessionProvider';
import { useTabContext } from './providers/TabProvider';
import { useWorkspace } from './providers/WorkspaceProvider';

export function AppLayout() {
  const { t } = useTranslation();
  const { resolvedTheme, toggleTheme } = useTheme();
  const canLock = useAppLock().hasPassword;
  const { isFeatureEnabled } = useLicense();
  useWebviewGuards();
  const {
    width: sidebarWidth,
    minWidth: sidebarMinWidth,
    maxWidth: sidebarMaxWidth,
    sidebarRef,
    handleMouseDown: handleSidebarResizeStart,
    handleKeyDown: handleSidebarResizeKeyDown,
    resetWidth: resetSidebarWidth,
  } = useResizableSidebar();
  const tourManager = useTourManager();

  const {
    tabs,
    activeTabId,
    activeTab,
    queryDrafts,
    tableBrowserTabs,
    databaseBrowserTabs,
    openTab,
    closeTab,
    setActiveTabId,
    updateQueryDraft,
    updateTabNamespace,
    updateTableBrowserTab,
    updateDatabaseBrowserTab,
    updateTab,
    reorderTabs,
    togglePinTab,
    setBeforeCloseTab,
  } = useTabContext();

  const {
    sessionId,
    driver,
    driverCapabilities,
    activeConnection,
    connectionHealth,
    hasConnections,
    savedConnections,
    branches,
    schemaRefreshTrigger,
    recovery,
    handleConnected,
    handleRestoreSession,
    handleConnectionSaved,
    switchToConnection,
    disconnectActiveConnection,
    refreshSidebar,
    triggerSchemaRefresh,
    scheduleRecoverySave,
  } = useSessionContext();

  const { showChanges: showBranchChanges } = useBranchActions();
  const activeBranch = branches.find(branch => branch.connection.id === activeConnection?.id);
  const { projectId } = useWorkspace();
  const [sandboxActive, setSandboxActive] = useState(false);

  useEffect(() => {
    if (!sessionId) {
      setSandboxActive(false);
      return;
    }

    setSandboxActive(isSandboxActive(sessionId));
    return subscribeSandbox(changedSessionId => {
      if (changedSessionId === sessionId) {
        setSandboxActive(isSandboxActive(sessionId));
      }
    });
  }, [sessionId]);
  const { plugins, contributions } = usePlugins();
  const { runCommand: runPluginCommandHistoryAware } = usePluginOutput();
  const settingsOpen = useModalStore(s => s.settingsOpen);
  const sidebarVisible = useModalStore(s => s.sidebarVisible);
  const zenMode = useModalStore(s => s.zenMode);

  useEffect(() => {
    if (zenMode) {
      notify.info(t('zenMode.enabled'), { duration: 2500 });
    }
  }, [zenMode, t]);

  const [unreachableTabId, setUnreachableTabId] = useState<string | null>(null);
  const connectingTabId = useRef<string | null>(null);
  const shownTabId = useRef(activeTabId);
  shownTabId.current = activeTabId;
  const isForeignTab =
    activeTab !== undefined &&
    activeConnection !== null &&
    belongsToAnotherConnection(activeTab, activeConnection.id);

  // That of another connection means nothing to the session.
  const activeNamespace = isForeignTab ? undefined : activeTab?.namespace;

  const connectActiveTab = useCallback(() => {
    if (!activeTab?.connectionId || connectingTabId.current === activeTab.id) return;
    const tabId = activeTab.id;
    connectingTabId.current = tabId;
    setUnreachableTabId(null);
    void switchToConnection(activeTab.connectionId, tabId).then(connected => {
      if (connectingTabId.current === tabId) connectingTabId.current = null;
      if (!connected && shownTabId.current === tabId) setUnreachableTabId(tabId);
    });
  }, [activeTab?.connectionId, activeTab?.id, switchToConnection]);

  // Once: a connection that failed is only tried again on demand.
  useEffect(() => {
    if (!sessionId || !isForeignTab || activeTab?.id === unreachableTabId) return;
    connectActiveTab();
  }, [sessionId, isForeignTab, activeTab?.id, unreachableTabId, connectActiveTab]);

  useEffect(() => {
    setBeforeCloseTab((tabId: string) => {
      const tab = tabs.find(t => t.id === tabId);
      if (tab?.type === 'notebook' && tab.notebookDirty) {
        return confirmDialog({
          title: t('notebook.unsavedChangesTitle'),
          description: t('notebook.unsavedChanges'),
          confirmLabel: t('notebook.unsavedDiscard'),
        });
      }
      return true;
    });
  }, [tabs, setBeforeCloseTab, t]);

  useEffect(() => {
    setWorkspaceChangeGuard(async () => {
      const unsaved = tabs.some(
        tab =>
          (tab.type === 'notebook' && tab.notebookDirty) ||
          (tab.type === 'query' && queryDrafts[tab.id]?.trim())
      );
      if (!unsaved) return true;
      return confirmDialog({
        title: t('workspace.switch'),
        description: t('workspace.switchCloses'),
        confirmLabel: t('workspace.switch'),
      });
    });
    return () => setWorkspaceChangeGuard(null);
  }, [tabs, queryDrafts, t]);

  const handleCloseTab = useCallback(
    async (tabId: string) => {
      const tab = tabs.find(candidate => candidate.id === tabId);
      const isLastOfSession =
        tab?.connectionId !== undefined &&
        tab.connectionId === activeConnection?.id &&
        !tabs.some(
          candidate => candidate.id !== tabId && candidate.connectionId === tab.connectionId
        );
      if (isLastOfSession && !(await confirmSessionEnd(sessionId, t))) return;
      const closed = await closeTab(tabId);
      if (!closed || !isLastOfSession) return;

      const remainingTabs = tabs.filter(candidate => candidate.id !== tabId);
      const closedIndex = tabs.findIndex(candidate => candidate.id === tabId);
      const nextActiveTab = remainingTabs[closedIndex] ?? remainingTabs[closedIndex - 1];
      if (nextActiveTab?.connectionId && nextActiveTab.connectionId !== tab.connectionId) return;

      await disconnectActiveConnection();
    },
    [activeConnection?.id, closeTab, disconnectActiveConnection, sessionId, t, tabs]
  );

  const handleDisconnect = useCallback(async () => {
    if (!(await confirmSessionEnd(sessionId, t))) return;
    if (await disconnectActiveConnection()) notify.info(t('status.disconnected'));
  }, [disconnectActiveConnection, sessionId, t]);

  const handleTableSelect = useCallback(
    (
      ns: Namespace,
      tableName: string,
      rf?: RelationFilter,
      sf?: SearchFilter,
      requestedTab?: TableBrowserTab
    ) => {
      const nextTab = createTableTab(ns, tableName, rf, sf);

      if (requestedTab) {
        const existing = tabs.find(
          tab =>
            tab.type === 'table' &&
            tab.namespace?.database === ns.database &&
            tab.namespace?.schema === ns.schema &&
            tab.tableName === tableName &&
            tab.connectionId === activeConnection?.id
        );
        updateTableBrowserTab(existing?.id ?? nextTab.id, requestedTab);
      }

      openTab(nextTab);
    },
    [activeConnection?.id, driver, openTab, tabs, updateTableBrowserTab]
  );

  const handleDatabaseSelect = useCallback(
    (namespace: Namespace) => {
      openTab(createDatabaseTab(namespace));
    },
    [driver, openTab]
  );

  const handleNewQuery = useCallback(() => {
    if (sessionId) openTab(createQueryTab(undefined, activeNamespace));
  }, [sessionId, openTab, activeNamespace]);

  const handleOpenMigrations = useCallback(() => {
    openTab(createMigrationsTab(activeNamespace));
  }, [activeNamespace, openTab]);

  const canOpenErDiagram = Boolean(
    sessionId && activeNamespace && getDriverMetadata(driver).supportsSQL
  );
  const handleOpenErDiagram = useCallback(() => {
    if (!sessionId || !activeNamespace) return;

    const nextTab = createDatabaseTab(activeNamespace);
    const existing = tabs.find(
      tab =>
        tab.type === 'database' &&
        tab.namespace?.database === activeNamespace?.database &&
        tab.namespace?.schema === activeNamespace?.schema &&
        tab.connectionId === activeConnection?.id
    );
    updateDatabaseBrowserTab(existing?.id ?? nextTab.id, 'schema');
    openTab(nextTab);
  }, [activeConnection?.id, activeNamespace, openTab, sessionId, tabs, updateDatabaseBrowserTab]);

  const handleTabSelect = useCallback(
    (tabId: string) => {
      const target = tabs.find(t => t.id === tabId);
      setActiveTabId(tabId);
      // With a session open, the tab connects by itself, or says why it cannot.
      if (!activeConnection && target?.connectionId) {
        void switchToConnection(target.connectionId, tabId);
      }
    },
    [tabs, activeConnection, switchToConnection, setActiveTabId]
  );

  const handleNewNotebook = useCallback(() => {
    if (sessionId) openTab(createNotebookTab());
  }, [sessionId, openTab]);

  const handleOpenNotebook = useOpenNotebook(sessionId, openTab);

  const handleOpenDiff = useCallback(() => {
    if (sessionId) openTab(createDiffTab(undefined, undefined, t('diff.title'), activeNamespace));
  }, [sessionId, openTab, t, activeNamespace]);

  const handleCompareTable = useCallback(
    (collection: Collection, targetConnectionId?: string) => {
      if (!sessionId) return;
      const leftSource = {
        type: 'table' as const,
        label: collection.name,
        namespace: collection.namespace,
        tableName: collection.name,
        connectionId: activeConnection?.id,
      };
      const rightSource = targetConnectionId
        ? {
            type: 'table' as const,
            label: collection.name,
            namespace: collection.namespace,
            tableName: collection.name,
            connectionId: targetConnectionId,
          }
        : undefined;
      openTab(
        createDiffTab(
          leftSource,
          rightSource,
          `${t('diff.title')}: ${collection.name}`,
          collection.namespace
        )
      );
    },
    [sessionId, openTab, t, activeConnection?.id]
  );

  const handleSchemaDiff = useCallback(
    (collection: Collection, targetConnectionId: string) => {
      if (!activeConnection?.id) return;
      openTab(
        createSchemaDiffTab(
          activeConnection.id,
          targetConnectionId,
          collection.namespace,
          `${t('schemaDiff.title')}: ${collection.name}`
        )
      );
    },
    [openTab, t, activeConnection?.id]
  );

  const [aiExplainTarget, setAiExplainTarget] = useState<{
    namespace?: Namespace;
    table?: string;
  } | null>(null);

  const handleAiExplainTable = useCallback((collection: Collection) => {
    setAiExplainTarget({ namespace: collection.namespace, table: collection.name });
  }, []);

  const handleAiSummarizeNamespace = useCallback((namespace: Namespace) => {
    setAiExplainTarget({ namespace });
  }, []);

  const handleAiGenerateForTable = useCallback(
    (collection: Collection) => {
      if (!sessionId) return;
      const tab = createQueryTab(undefined, collection.namespace);
      tab.showAiPanel = true;
      tab.aiTableContext = collection.name;
      openTab(tab);
    },
    [sessionId, openTab]
  );

  const handleNewQueryForTable = useCallback(
    (collection: Collection) => {
      if (!sessionId) return;
      const d = driver as Driver;
      const tableRef = buildQualifiedTableName(collection.namespace, collection.name, d);
      const sql = [Driver.SqlServer, Driver.AzureSql, Driver.Synapse].includes(d)
        ? `SELECT TOP 100 * FROM ${tableRef};`
        : `SELECT * FROM ${tableRef} LIMIT 100;`;
      openTab(createQueryTab(sql, collection.namespace));
    },
    [sessionId, driver, openTab]
  );

  const handleOpenRoutineSource = useCallback(
    async (routine: Routine, namespace: Namespace) => {
      if (!sessionId) return;
      const result = await getRoutineDefinition(
        sessionId,
        namespace.database,
        namespace.schema,
        routine.name,
        routine.routine_type,
        routine.arguments || undefined
      );
      if (result.success && result.definition) {
        const tab = createQueryTab(result.definition.definition, namespace);
        tab.title = `${routine.routine_type === 'Function' ? 'fn' : 'proc'}: ${routine.name}`;
        openTab(tab);
      } else {
        notify.error(t('routineManager.sourceLoadError'), result.error);
      }
    },
    [sessionId, openTab, t]
  );

  const handleCreateRoutine = useCallback(
    (routineType: RoutineType, namespace: Namespace) => {
      if (!sessionId) return;
      const template = getRoutineTemplate(driver as Driver, routineType, namespace);
      const tab = createQueryTab(template, namespace);
      tab.title =
        routineType === 'Function'
          ? t('routineManager.createFunction')
          : t('routineManager.createProcedure');
      openTab(tab);
    },
    [sessionId, driver, openTab, t]
  );

  const handleOpenTriggerSource = useCallback(
    async (trigger: Trigger, namespace: Namespace) => {
      if (!sessionId) return;
      const result = await getTriggerDefinition(
        sessionId,
        namespace.database,
        namespace.schema,
        trigger.name
      );
      if (result.success && result.definition) {
        const tab = createQueryTab(result.definition.definition, namespace);
        tab.title = `trigger: ${trigger.name}`;
        openTab(tab);
      } else {
        notify.error(t('triggerManager.sourceLoadError'), result.error);
      }
    },
    [sessionId, openTab, t]
  );

  const handleCreateTrigger = useCallback(
    (namespace: Namespace) => {
      if (!sessionId) return;
      const template = getTriggerTemplate(driver as Driver, namespace);
      const tab = createQueryTab(template, namespace);
      tab.title = t('triggerManager.createTrigger');
      openTab(tab);
    },
    [sessionId, driver, openTab, t]
  );

  const handleOpenEventSource = useCallback(
    async (event: DatabaseEvent, namespace: Namespace) => {
      if (!sessionId) return;
      const result = await getEventDefinition(
        sessionId,
        namespace.database,
        namespace.schema,
        event.name
      );
      if (result.success && result.definition) {
        const tab = createQueryTab(result.definition.definition, namespace);
        tab.title = `event: ${event.name}`;
        openTab(tab);
      } else {
        notify.error(t('eventManager.sourceLoadError'), result.error);
      }
    },
    [sessionId, openTab, t]
  );

  const handleOpenSequenceSource = useCallback(
    async (sequence: Sequence, namespace: Namespace) => {
      if (!sessionId) return;
      const result = await getSequenceDefinition(
        sessionId,
        namespace.database,
        namespace.schema,
        sequence.name
      );
      if (result.success && result.definition) {
        const tab = createQueryTab(result.definition.definition, namespace);
        tab.title = `seq: ${sequence.name}`;
        openTab(tab);
      } else {
        notify.error(t('sequenceManager.sourceLoadError'), result.error);
      }
    },
    [sessionId, openTab, t]
  );

  const handleCreateEvent = useCallback(
    (namespace: Namespace) => {
      if (!sessionId) return;
      const template = getEventTemplate(namespace);
      const tab = createQueryTab(template, namespace);
      tab.title = t('eventManager.createEvent');
      openTab(tab);
    },
    [sessionId, openTab, t]
  );

  const handleOpenHistory = useCallback(() => {
    if (!sessionId) {
      notify.error(t('query.noConnectionError'));
      return;
    }
    setSettingsOpen(false);
    if (activeTab?.type !== 'query') {
      openTab(createQueryTab(undefined, activeNamespace));
      window.setTimeout(() => emitUiEvent(UI_EVENT_OPEN_HISTORY), 0);
      return;
    }
    emitUiEvent(UI_EVENT_OPEN_HISTORY);
  }, [activeNamespace, activeTab?.type, openTab, sessionId, t]);

  useEffect(() => {
    if (sessionId && activeConnection?.id) keepSandboxOf(sessionId, activeConnection.id);
  }, [sessionId, activeConnection?.id]);

  const { exitSandbox, exitDialog: sandboxExitDialog } = useSandboxExit(sessionId);
  const canUseSandbox = supportsSandbox(driver);
  const handleToggleSandbox = useCallback(() => {
    if (!sessionId) {
      notify.error(t('query.noConnectionError'));
      return;
    }
    if (isSandboxActive(sessionId)) {
      exitSandbox();
      return;
    }
    if (!canUseSandbox) return;
    if (!isFeatureEnabled('sandbox')) {
      notify.info(t('license.features.sandbox'));
      return;
    }
    activateSandbox(sessionId);
    if (activeConnection?.environment === 'staging') notify.warning(t('sandbox.envWarningStaging'));
    if (activeConnection?.environment === 'production')
      notify.warning(t('sandbox.envWarningProduction'));
  }, [activeConnection?.environment, canUseSandbox, exitSandbox, isFeatureEnabled, sessionId, t]);

  useEffect(() => {
    window.addEventListener(UI_EVENT_TOGGLE_SANDBOX, handleToggleSandbox);
    return () => window.removeEventListener(UI_EVENT_TOGGLE_SANDBOX, handleToggleSandbox);
  }, [handleToggleSandbox]);

  const paletteFeatures = useMemo(
    () =>
      sessionId
        ? [
            {
              id: 'feat_notebook',
              label: t('features.notebooks.name'),
              sublabel: t('features.notebooks.description'),
            },
            ...(canUseSandbox
              ? [
                  {
                    id: 'feat_sandbox',
                    label: t('features.sandbox.name'),
                    sublabel: t('features.sandbox.description'),
                  },
                ]
              : []),
            {
              id: 'feat_federation',
              label: t('features.federation.name'),
              sublabel: t('features.federation.description'),
            },
            {
              id: 'feat_diff',
              label: t('features.diff.name'),
              sublabel: t('features.diff.description'),
            },
            {
              id: 'feat_snapshots',
              label: t('features.snapshots.name'),
              sublabel: t('features.snapshots.description'),
            },
            {
              id: 'feat_fulltext',
              label: t('features.fulltextSearch.name'),
              sublabel: t('features.fulltextSearch.description'),
            },
            {
              id: 'feat_ai',
              label: t('features.aiAssistant.name'),
              sublabel: t('features.aiAssistant.description'),
            },
            ...(canOpenErDiagram
              ? [
                  {
                    id: 'feat_er',
                    label: t('features.erDiagram.name'),
                    sublabel: t('features.erDiagram.description'),
                  },
                ]
              : []),
            {
              id: 'feat_replay',
              label: t('features.queryReplay.name'),
              sublabel: t('features.queryReplay.description'),
            },
          ]
        : [],
    [sessionId, canOpenErDiagram, canUseSandbox, t]
  );

  const paletteCommands = useMemo(
    () => [
      {
        id: 'cmd_new_connection',
        label: t('palette.newConnection'),
        shortcut: getShortcut('N', { symbol: true }),
      },
      {
        id: 'cmd_new_query',
        label: t('palette.newQuery'),
        shortcut: getShortcut('T', { symbol: true }),
      },
      {
        id: 'cmd_open_qore_ai',
        label: t('agentChat.openChat'),
        sublabel: t('agentChat.emptyHint'),
        keywords: [
          'qore ai',
          'qoreia',
          'qore ia',
          'qore',
          'chat ai',
          'chat ia',
          'assistant ai',
          'assistant ia',
          'agent ai',
          'agent ia',
        ],
      },
      { id: 'cmd_open_library', label: t('palette.openLibrary') },
      ...(sessionId
        ? [
            {
              id: 'cmd_fulltext_search',
              label: t('palette.fulltextSearch'),
              shortcut: getShortcut('F', { symbol: true, shift: true }),
            },
          ]
        : []),
      ...(sessionId ? [{ id: 'cmd_open_diff', label: t('diff.openDiff') }] : []),
      ...(sessionId ? [{ id: 'cmd_open_federation', label: t('federation.openFederation') }] : []),
      ...(sessionId ? [{ id: 'cmd_new_notebook', label: t('palette.newNotebook') }] : []),
      ...(sessionId ? [{ id: 'cmd_open_notebook', label: t('palette.openNotebook') }] : []),
      ...(sessionId && activeTab?.type === 'query'
        ? [
            {
              id: 'cmd_convert_to_notebook',
              label: t('palette.convertToNotebook'),
              shortcut: getShortcut('N', { symbol: true, shift: true }),
            },
          ]
        : []),
      { id: 'cmd_open_snapshots', label: t('snapshots.openManager') },
      { id: 'cmd_open_migrations', label: t('migrations.openManager') },
      ...(activeConnection && supportsBranches(activeConnection)
        ? [{ id: 'cmd_new_branch', label: t('branches.menuItem') }]
        : []),
      ...(activeBranch ? [{ id: 'cmd_branch_changes', label: t('branches.showChanges') }] : []),
      ...(sessionId ? [{ id: 'cmd_open_replay', label: t('replay.openLab') }] : []),
      {
        id: 'cmd_open_settings',
        label: t('palette.openSettings'),
        shortcut: getShortcut(',', { symbol: true }),
      },
      ...(canLock ? [{ id: 'cmd_lock_app', label: t('appLock.lockNow') }] : []),
      { id: 'cmd_open_docs', label: t('common.documentation') },
      { id: 'cmd_open_getting_started', label: t('common.gettingStarted') },
      ...(sessionId
        ? [
            {
              id: 'cmd_open_driver_docs',
              label: t('common.driverDocumentation', {
                driver: getDriverMetadata(driver).label,
              }),
            },
          ]
        : []),
      { id: 'cmd_show_keyboard_shortcuts', label: t('cheatsheet.title'), shortcut: '?' },
      { id: 'cmd_open_changelog', label: t('whatsNew.fullChangelog') },
      { id: 'cmd_toggle_theme', label: t('palette.toggleTheme') },
      ...(activeTabId
        ? [
            {
              id: 'cmd_close_tab',
              label: t('palette.closeTab'),
              shortcut: getShortcut('W', { symbol: true }),
            },
          ]
        : []),
      ...contributions.commands.map(cmd => {
        const { pluginId } = splitContributionId(cmd.id);
        const pluginName = plugins.find(p => p.manifest.id === pluginId)?.manifest.name ?? pluginId;
        return { id: cmd.id, label: `${pluginName}: ${cmd.label}` };
      }),
    ],
    [
      activeTabId,
      activeTab?.type,
      sessionId,
      driver,
      t,
      contributions.commands,
      plugins,
      activeConnection,
      activeBranch,
      canLock,
    ]
  );

  const handleRunPluginCommand = useCallback(
    (namespacedId: string) => {
      openTab(createPluginOutputTab(t('pluginOutput.tabTitle')));
      void runPluginCommandHistoryAware(namespacedId);
    },
    [openTab, t, runPluginCommandHistoryAware]
  );

  const handleSearchSelect = useCallback(
    async (result: SearchResult) => {
      setSearchOpen(false);
      if (result.type === 'command') {
        if (result.id.includes('::')) {
          handleRunPluginCommand(result.id);
          return;
        }
        switch (result.id) {
          case 'cmd_new_connection':
            setConnectionModalOpen(true);
            return;
          case 'cmd_new_query':
            if (!sessionId) {
              notify.error(t('query.noConnectionError'));
              return;
            }
            openTab(createQueryTab(undefined, activeNamespace));
            return;
          case 'cmd_open_qore_ai':
            if (!sessionId) {
              notify.error(t('agentChat.noConnection'));
              return;
            }
            openTab(createChatTab());
            return;
          case 'cmd_lock_app':
            void lockApp();
            return;
          case 'cmd_open_library':
            setLibraryModalOpen(true);
            return;
          case 'cmd_fulltext_search':
            if (sessionId) setFulltextSearchOpen(true);
            return;
          case 'cmd_open_diff':
            if (sessionId) handleOpenDiff();
            return;
          case 'cmd_open_snapshots':
            openTab(createSnapshotsTab());
            return;
          case 'cmd_open_migrations':
            openTab(createMigrationsTab(activeNamespace));
            return;
          case 'cmd_new_branch':
            if (activeConnection) openCreateBranchDialog(activeConnection);
            return;
          case 'cmd_branch_changes':
            if (activeBranch) void showBranchChanges(activeBranch);
            return;
          case 'cmd_open_replay':
            if (sessionId) openTab(createReplayTab());
            return;
          case 'cmd_open_federation':
            if (sessionId) openTab(createFederationTab());
            return;
          case 'cmd_new_notebook':
            if (sessionId) openTab(createNotebookTab());
            return;
          case 'cmd_open_notebook':
            await handleOpenNotebook();
            return;
          case 'cmd_convert_to_notebook':
            if (sessionId && activeTab?.type === 'query' && !isForeignTab) {
              const draft = queryDrafts[activeTab.id] ?? '';
              const nbTab = createNotebookTab(undefined, undefined, draft);
              nbTab.namespace = activeNamespace;
              openTab(nbTab);
            }
            return;
          case 'cmd_open_settings':
            setSettingsOpen(true);
            return;
          case 'cmd_open_docs':
            await openExternal(getDocsUrl());
            return;
          case 'cmd_open_getting_started':
            await openExternal(getDocsUrl('getting-started/installation'));
            return;
          case 'cmd_open_driver_docs':
            await openExternal(getDocsUrl(getDriverDocsPath(driver)));
            return;
          case 'cmd_show_keyboard_shortcuts':
            toggleCheatsheet();
            return;
          case 'cmd_open_changelog':
            await openExternal(getSiteUrl('changelog'));
            return;
          case 'cmd_toggle_theme':
            toggleTheme();
            return;
          case 'cmd_close_tab':
            if (activeTabId) void handleCloseTab(activeTabId);
            return;
        }
      }
      if (result.type === 'connection' && result.data) {
        const conn = result.data as SavedConnection;
        try {
          const r = await connectSavedConnection(projectId, conn.id);
          if (r.success && r.session_id) {
            notify.success(t('sidebar.connectedTo', { name: conn.name }));
            handleConnected(r.session_id, {
              ...conn,
              environment: conn.environment,
              read_only: conn.read_only,
            });
            refreshSidebar();
          } else {
            notify.error(
              t('sidebar.connectionToFailed', { name: conn.name }),
              r.error && describeBranchError(t, r.error)
            );
          }
        } catch {
          notify.error(t('sidebar.connectError'));
        }
      } else if (result.type === 'query' || result.type === 'favorite') {
        const entry = result.data as HistoryEntry;
        if (entry?.query && sessionId) {
          openTab(createQueryTab(entry.query));
          setSettingsOpen(false);
        }
      } else if (result.type === 'library') {
        const item = result.data as QueryLibraryItem;
        if (item?.query && sessionId) {
          openTab(createQueryTab(item.query));
          setSettingsOpen(false);
        }
      } else if (result.type === 'feature') {
        switch (result.id) {
          case 'feat_notebook':
            if (sessionId) openTab(createNotebookTab());
            return;
          case 'feat_sandbox':
            if (sessionId) handleToggleSandbox();
            return;
          case 'feat_federation':
            if (sessionId) openTab(createFederationTab());
            return;
          case 'feat_diff':
            if (sessionId) handleOpenDiff();
            return;
          case 'feat_snapshots':
            openTab(createSnapshotsTab());
            return;
          case 'feat_replay':
            if (sessionId) openTab(createReplayTab());
            return;
          case 'feat_fulltext':
            if (sessionId) setFulltextSearchOpen(true);
            return;
          case 'feat_ai':
            setSettingsOpen(true);
            return;
          case 'feat_er':
            handleOpenErDiagram();
            return;
        }
      }
    },
    [
      t,
      sessionId,
      openTab,
      toggleTheme,
      activeTabId,
      handleCloseTab,
      activeNamespace,
      activeTab?.type,
      activeTab?.id,
      queryDrafts,
      handleConnected,
      handleOpenDiff,
      handleOpenErDiagram,
      handleOpenNotebook,
      handleToggleSandbox,
      refreshSidebar,
      projectId,
      handleRunPluginCommand,
      driver,
      activeConnection,
      activeBranch,
      showBranchChanges,
    ]
  );

  const canRefreshData = Boolean(sessionId && activeTab?.type === 'table');
  const canExportData = Boolean(sessionId && activeTab?.type === 'table');

  return (
    <>
      <div className="flex flex-col h-screen w-screen overflow-hidden bg-background text-foreground font-sans">
        <SkipLink />
        {!zenMode && (
          <CustomTitlebar
            onOpenSearch={() => setSearchOpen(true)}
            onNewConnection={() => setConnectionModalOpen(true)}
            onOpenNotebook={sessionId ? handleOpenNotebook : undefined}
            onOpenSettings={() => setSettingsOpen(!settingsOpen)}
            onOpenAbout={() => openSettingsSection('general')}
            settingsOpen={settingsOpen}
            onOpenLogs={() => emitUiEvent(UI_EVENT_OPEN_LOGS)}
            onOpenHistory={sessionId ? handleOpenHistory : undefined}
            onOpenLibrary={() => setLibraryModalOpen(true)}
            onOpenFulltextSearch={sessionId ? () => setFulltextSearchOpen(true) : undefined}
            onOpenDiff={sessionId ? handleOpenDiff : undefined}
            onOpenSnapshots={() => openTab(createSnapshotsTab())}
            onOpenReplay={sessionId ? () => openTab(createReplayTab()) : undefined}
            onOpenFederation={sessionId ? () => openTab(createFederationTab()) : undefined}
            onOpenMigrations={handleOpenMigrations}
            onOpenErDiagram={canOpenErDiagram ? handleOpenErDiagram : undefined}
            onToggleSidebar={toggleSidebar}
            onRefreshData={canRefreshData ? () => emitUiEvent(UI_EVENT_REFRESH_TABLE) : undefined}
            onExportData={
              canExportData ? () => emitUiEvent(UI_EVENT_EXPORT_DATA, { format: 'csv' }) : undefined
            }
            onToggleSandbox={sessionId && canUseSandbox ? handleToggleSandbox : undefined}
            sandboxActive={sandboxActive}
            onToggleZenMode={toggleZenMode}
            readOnly={activeConnection?.read_only || false}
            onRunPluginCommand={handleRunPluginCommand}
          />
        )}

        <div className="flex flex-1 overflow-hidden relative">
          {settingsOpen && (
            <div className="absolute inset-0 z-40 bg-background animate-in fade-in slide-in-from-right-2 duration-200">
              <Suspense fallback={<LazyTabFallback />}>
                <SettingsPage onClose={() => setSettingsOpen(false)} />
              </Suspense>
            </div>
          )}

          {!zenMode && sidebarVisible && (
            <aside aria-label={t('a11y.sidebar')} className="flex h-full shrink-0">
              <Sidebar
                ref={sidebarRef}
                id="app-sidebar"
                onNewConnection={() => setConnectionModalOpen(true)}
                onConnected={handleConnected}
                connectedSessionId={sessionId}
                connectedConnectionId={activeConnection?.id || null}
                onTableSelect={handleTableSelect}
                onDatabaseSelect={handleDatabaseSelect}
                onCompareTable={handleCompareTable}
                onSchemaDiff={handleSchemaDiff}
                onAiGenerateForTable={handleAiGenerateForTable}
                onAiExplainTable={handleAiExplainTable}
                onAiSummarizeNamespace={handleAiSummarizeNamespace}
                onNewQueryForTable={handleNewQueryForTable}
                onOpenRoutineSource={handleOpenRoutineSource}
                onCreateRoutine={handleCreateRoutine}
                onOpenTriggerSource={handleOpenTriggerSource}
                onCreateTrigger={handleCreateTrigger}
                onOpenEventSource={handleOpenEventSource}
                onCreateEvent={handleCreateEvent}
                onOpenSequenceSource={handleOpenSequenceSource}
                onEditConnection={handleEditConnection}
                onNewQuery={handleNewQuery}
                onNewNotebook={handleNewNotebook}
                onDisconnect={handleDisconnect}
                schemaRefreshTrigger={schemaRefreshTrigger}
                activeNamespace={activeNamespace}
                style={{ width: sidebarWidth, minWidth: sidebarWidth }}
              />
              <ResizeHandle
                orientation="vertical"
                label={t('a11y.resizeSidebar')}
                value={sidebarWidth}
                min={sidebarMinWidth}
                max={sidebarMaxWidth}
                controls="app-sidebar"
                onMouseDown={handleSidebarResizeStart}
                onDoubleClick={resetSidebarWidth}
                onKeyDown={handleSidebarResizeKeyDown}
                className="w-1 shrink-0 cursor-col-resize bg-transparent hover:bg-accent/50 focus-visible:bg-accent/60 active:bg-accent transition-colors"
              />
            </aside>
          )}

          <main
            id="main-content"
            className="flex-1 flex flex-col min-w-0 min-h-0 bg-background relative"
          >
            {!zenMode && (
              <header className="flex items-center h-10 z-30 px-2 gap-2">
                <div className="flex items-center gap-2 flex-1 min-w-0">
                  {!settingsOpen && sessionId && (
                    <TabBar
                      tabs={tabs.map(t => ({
                        id: t.id,
                        title: t.title,
                        type: t.type,
                        pinned: t.pinned,
                        connectionId: t.connectionId,
                      }))}
                      activeId={activeTabId || undefined}
                      resolveConnection={id => {
                        const conn =
                          activeConnection?.id === id
                            ? activeConnection
                            : (savedConnections.find(c => c.id === id) ??
                              branches.find(b => b.connection.id === id)?.connection);
                        return conn
                          ? { name: conn.name, environment: conn.environment }
                          : undefined;
                      }}
                      onSelect={handleTabSelect}
                      onClose={handleCloseTab}
                      onNew={handleNewQuery}
                      onNewChat={() => openTab(createChatTab())}
                      onNewReplay={() => openTab(createReplayTab())}
                      onReorder={reordered =>
                        reorderTabs(
                          reordered.flatMap(t => {
                            const full = tabs.find(f => f.id === t.id);
                            return full ? [full] : [];
                          })
                        )
                      }
                      onTogglePin={togglePinTab}
                    />
                  )}
                </div>
              </header>
            )}

            <SandboxBorder
              sessionId={sessionId}
              environment={activeConnection?.environment || 'development'}
              className={`flex flex-1 min-h-0 flex-col overflow-hidden ${zenMode || activeTab?.type === 'chat' ? '' : 'p-4'}`}
            >
              <ErrorBoundary fallbackLabel={t('errorBoundary.panelCrashed')}>
                <Suspense fallback={<LazyTabFallback />}>
                  <AppContent
                    connectionName={
                      savedConnections.find(saved => saved.id === activeTab?.connectionId)?.name
                    }
                    isUnreachable={activeTab?.id === unreachableTabId}
                    onConnectTab={connectActiveTab}
                    sessionId={sessionId}
                    driver={driver}
                    driverCapabilities={driverCapabilities}
                    activeConnection={activeConnection}
                    activeTab={activeTab}
                    queryDrafts={queryDrafts}
                    tableBrowserTabs={tableBrowserTabs}
                    databaseBrowserTabs={databaseBrowserTabs}
                    onUpdateTableBrowserTab={updateTableBrowserTab}
                    onUpdateDatabaseBrowserTab={updateDatabaseBrowserTab}
                    onUpdateTab={updateTab}
                    hasConnections={hasConnections}
                    recovery={recovery}
                    schemaRefreshTrigger={schemaRefreshTrigger}
                    onTableSelect={handleTableSelect}
                    onDatabaseSelect={handleDatabaseSelect}
                    onNewQuery={handleNewQuery}
                    onOpenLibrary={() => setLibraryModalOpen(true)}
                    onOpenFulltextSearch={() => setFulltextSearchOpen(true)}
                    onRestoreSession={handleRestoreSession}
                    onOpenSearch={() => setSearchOpen(true)}
                    onOpenConnectionModal={() => setConnectionModalOpen(true)}
                    onSchemaChange={triggerSchemaRefresh}
                    onCloseTab={handleCloseTab}
                    onOpenTab={openTab}
                    onUpdateQueryDraft={updateQueryDraft}
                    onUpdateTabNamespace={updateTabNamespace}
                    onScheduleRecoverySave={scheduleRecoverySave}
                    onOpenRoutineSource={handleOpenRoutineSource}
                    onCreateRoutine={handleCreateRoutine}
                    onOpenTriggerSource={handleOpenTriggerSource}
                    onCreateTrigger={handleCreateTrigger}
                    onOpenEventSource={handleOpenEventSource}
                    onCreateEvent={handleCreateEvent}
                    onOpenSequenceSource={handleOpenSequenceSource}
                  />
                </Suspense>
              </ErrorBoundary>
            </SandboxBorder>

            {!zenMode && (
              <StatusBar
                sessionId={sessionId}
                connection={activeConnection}
                connectionHealth={connectionHealth}
              />
            )}
          </main>
        </div>
      </div>

      {aiExplainTarget && (
        <Suspense fallback={null}>
          <SchemaExplainDialog
            sessionId={sessionId}
            namespace={aiExplainTarget.namespace}
            table={aiExplainTarget.table}
            onClose={() => setAiExplainTarget(null)}
          />
        </Suspense>
      )}

      {sandboxExitDialog}

      <AppOverlays
        onConnected={handleConnected}
        onConnectionSaved={handleConnectionSaved}
        onSearchSelect={handleSearchSelect}
        driver={driver}
        onSelectLibraryQuery={query => {
          if (sessionId) openTab(createQueryTab(query));
        }}
        onNavigateToTable={(ns, table, filter) => handleTableSelect(ns, table, undefined, filter)}
        branches={branches}
        paletteCommands={paletteCommands}
        paletteFeatures={paletteFeatures}
        sessionId={sessionId}
        connectionId={activeConnection?.id}
      />
      <Toaster
        theme={resolvedTheme}
        closeButton
        position="bottom-right"
        richColors
        toastOptions={{ duration: 4000 }}
      />
      {tourManager.activeTour && tourManager.activeTourSteps && (
        <FeatureTour
          steps={tourManager.activeTourSteps}
          onComplete={() => {
            if (tourManager.activeTour) tourManager.completeTour(tourManager.activeTour);
          }}
          onDismiss={() => tourManager.dismissTour()}
        />
      )}
    </>
  );
}

// --- AppContent: main content area based on active tab ---

interface AppContentProps {
  /** Of the connection of the tab, which may not be the active one. */
  connectionName?: string;
  isUnreachable: boolean;
  onConnectTab: () => void;
  sessionId: string | null;
  driver: Driver;
  driverCapabilities: DriverCapabilities | null;
  activeConnection: SavedConnection | null;
  activeTab: OpenTab | undefined;
  queryDrafts: Record<string, string>;
  tableBrowserTabs: Record<string, TableBrowserTab>;
  databaseBrowserTabs: Record<string, DatabaseBrowserTab>;
  hasConnections: boolean;
  recovery: ReturnType<typeof useRecovery>;
  schemaRefreshTrigger: number;
  onTableSelect: (
    ns: Namespace,
    table: string,
    rf?: RelationFilter,
    sf?: SearchFilter,
    requestedTab?: TableBrowserTab
  ) => void;
  onDatabaseSelect: (ns: Namespace) => void;
  onNewQuery: () => void;
  onOpenLibrary: () => void;
  onOpenFulltextSearch: () => void;
  onRestoreSession: () => Promise<void>;
  onOpenSearch: () => void;
  onOpenConnectionModal: () => void;
  onSchemaChange: () => void;
  onCloseTab: (id: string) => void;
  onOpenTab: (tab: OpenTab) => void;
  onUpdateQueryDraft: (tabId: string, value: string) => void;
  onUpdateTabNamespace: (tabId: string, namespace: Namespace) => void;
  onUpdateTableBrowserTab: (tabId: string, tab: TableBrowserTab) => void;
  onUpdateDatabaseBrowserTab: (tabId: string, tab: DatabaseBrowserTab) => void;
  onUpdateTab: (tabId: string, updates: Partial<OpenTab>) => void;
  onScheduleRecoverySave: () => void;
  onOpenRoutineSource: (routine: Routine, namespace: Namespace) => void;
  onCreateRoutine: (routineType: RoutineType, namespace: Namespace) => void;
  onOpenTriggerSource: (trigger: Trigger, namespace: Namespace) => void;
  onCreateTrigger: (namespace: Namespace) => void;
  onOpenEventSource: (event: DatabaseEvent, namespace: Namespace) => void;
  onCreateEvent: (namespace: Namespace) => void;
  onOpenSequenceSource: (sequence: Sequence, namespace: Namespace) => void;
}

function LazyTabFallback() {
  return (
    <div className="flex h-full w-full items-center justify-center p-8">
      <div className="h-2 w-32 animate-pulse rounded-full bg-muted" aria-hidden="true" />
      <span className="sr-only">Loading…</span>
    </div>
  );
}

function AppContent({
  connectionName,
  isUnreachable,
  onConnectTab,
  sessionId,
  driver,
  driverCapabilities,
  activeConnection,
  activeTab,
  queryDrafts,
  tableBrowserTabs,
  databaseBrowserTabs,
  hasConnections,
  recovery,
  schemaRefreshTrigger,
  onTableSelect,
  onDatabaseSelect,
  onNewQuery,
  onOpenLibrary,
  onOpenFulltextSearch,
  onRestoreSession,
  onOpenSearch,
  onOpenConnectionModal,
  onSchemaChange,
  onCloseTab,
  onOpenTab,
  onUpdateQueryDraft,
  onUpdateTabNamespace,
  onUpdateTableBrowserTab,
  onUpdateDatabaseBrowserTab,
  onUpdateTab,
  onScheduleRecoverySave,
  onOpenRoutineSource,
  onCreateRoutine,
  onOpenTriggerSource,
  onCreateTrigger,
  onOpenEventSource,
  onCreateEvent,
  onOpenSequenceSource,
}: AppContentProps) {
  const { projectId } = useWorkspace();
  if (!sessionId) {
    return (
      <WelcomeScreen
        hasConnections={hasConnections}
        recovery={{
          snapshot: recovery.state.snapshot,
          connectionName: recovery.state.connectionName,
          isMissing: recovery.state.isMissing,
          isLoading: recovery.state.isLoading,
          error: recovery.state.error,
        }}
        onNewConnection={onOpenConnectionModal}
        onRestoreSession={onRestoreSession}
        onDiscardRecovery={recovery.discard}
        onOpenSearch={onOpenSearch}
      />
    );
  }

  if (activeTab && belongsToAnotherConnection(activeTab, activeConnection?.id)) {
    return (
      <ConnectionUnavailable
        connectionName={connectionName}
        isConnecting={!isUnreachable}
        query={queryDrafts[activeTab.id]}
        onRetry={onConnectTab}
      />
    );
  }

  if (activeTab?.type === 'table' && activeTab.namespace && activeTab.tableName) {
    return (
      <TableBrowser
        key={activeTab.id}
        sessionId={sessionId}
        namespace={activeTab.namespace}
        tableName={activeTab.tableName}
        driver={driver}
        driverCapabilities={driverCapabilities}
        environment={activeConnection?.environment || 'development'}
        readOnly={activeConnection?.read_only || false}
        connectionName={activeConnection?.name}
        connectionDatabase={activeConnection?.database}
        connectionId={activeConnection?.id}
        onOpenRelatedTable={onTableSelect}
        onOpenTimeTravel={(ns, table) => onOpenTab(createTimeTravelTab(ns, table))}
        onOpenQuery={(sql, ns) => onOpenTab(createQueryTab(sql, ns))}
        relationFilter={activeTab.relationFilter}
        searchFilter={activeTab.searchFilter}
        initialTab={tableBrowserTabs[activeTab.id]}
        onActiveTabChange={tab => {
          onUpdateTableBrowserTab(activeTab.id, tab);
          onScheduleRecoverySave();
        }}
        onClose={() => onCloseTab(activeTab.id)}
      />
    );
  }

  if (activeTab?.type === 'database' && activeTab.namespace) {
    return (
      <DatabaseBrowser
        key={activeTab.id}
        sessionId={sessionId}
        namespace={activeTab.namespace}
        driver={driver}
        environment={activeConnection?.environment || 'development'}
        readOnly={activeConnection?.read_only || false}
        connectionName={activeConnection?.name}
        connectionId={activeConnection?.id}
        onTableSelect={onTableSelect}
        onOpenTableTab={(ns, table, tab) => onTableSelect(ns, table, undefined, undefined, tab)}
        onOpenTableQuery={(ns, table) =>
          onOpenTab(
            createQueryTab(`SELECT * FROM ${buildQualifiedTableName(ns, table, driver)};`, ns)
          )
        }
        schemaRefreshTrigger={schemaRefreshTrigger}
        onSchemaChange={onSchemaChange}
        initialTab={databaseBrowserTabs[activeTab.id]}
        onActiveTabChange={tab => {
          onUpdateDatabaseBrowserTab(activeTab.id, tab);
          onScheduleRecoverySave();
        }}
        onOpenQueryTab={ns => onOpenTab(createQueryTab(undefined, ns))}
        onOpenFulltextSearch={onOpenFulltextSearch}
        onOpenRoutineSource={onOpenRoutineSource}
        onCreateRoutine={onCreateRoutine}
        onOpenTriggerSource={onOpenTriggerSource}
        onCreateTrigger={onCreateTrigger}
        onOpenEventSource={onOpenEventSource}
        onCreateEvent={onCreateEvent}
        onOpenSequenceSource={onOpenSequenceSource}
        onClose={() => onCloseTab(activeTab.id)}
      />
    );
  }

  if (activeTab?.type === 'plugin-output') {
    return (
      <div className="flex-1 min-h-0 flex flex-col">
        <PluginOutputView key={activeTab.id} />
      </div>
    );
  }

  if (activeTab?.type === 'branch-changes' && activeTab.branchId) {
    return <BranchChangesView key={activeTab.branchId} branchId={activeTab.branchId} />;
  }

  if (activeTab?.type === 'migrations') {
    return (
      <div className="flex h-full min-h-0 flex-col overflow-hidden">
        <MigrationsPanel
          key={activeTab.id}
          sessionId={sessionId ?? undefined}
          connectionId={activeConnection?.id}
          database={activeTab.namespace?.database ?? activeConnection?.database}
          driver={driver}
          environment={activeConnection?.environment}
          readOnly={activeConnection?.read_only}
        />
      </div>
    );
  }

  if (activeTab?.type === 'snapshots') {
    return (
      <div className="flex-1 min-h-0 flex flex-col">
        <SnapshotManager
          key={activeTab.id}
          onCompareInDiff={(snapshotId, meta) => {
            const source = {
              type: 'snapshot' as const,
              label: meta.name,
              snapshotId,
              namespace: meta.namespace,
            };
            onOpenTab(createDiffTab(source, undefined, `Data Diff: ${meta.name}`));
          }}
        />
      </div>
    );
  }

  if (activeTab?.type === 'notebook') {
    return (
      <div className="h-full">
        <NotebookTab
          key={activeTab.id}
          tabId={activeTab.id}
          sessionId={sessionId}
          dialect={driver}
          driverCapabilities={driverCapabilities}
          environment={activeConnection?.environment || 'development'}
          readOnly={activeConnection?.read_only || false}
          connectionName={activeConnection?.name}
          connectionDatabase={activeConnection?.database}
          activeNamespace={activeTab.namespace}
          initialQuery={queryDrafts[activeTab.id] ?? activeTab.initialQuery}
          onSchemaChange={onSchemaChange}
          onDirtyChange={dirty => onUpdateTab(activeTab.id, { notebookDirty: dirty })}
          onPathChange={path => onUpdateTab(activeTab.id, { notebookPath: path ?? undefined })}
        />
      </div>
    );
  }

  if (activeTab?.type === 'replay') {
    return (
      <div className="flex-1 min-h-0 flex flex-col">
        <LicenseGate feature="query_replay">
          <ReplayTab
            key={`${projectId}:${sessionId}:${activeTab.id}`}
            sessionId={sessionId}
            environment={activeConnection?.environment}
            connectionName={activeConnection?.name}
            database={activeConnection?.database}
            onOpenDiff={(left, right, title) => onOpenTab(createDiffTab(left, right, title))}
          />
        </LicenseGate>
      </div>
    );
  }

  if (activeTab?.type === 'federation') {
    return (
      <div className="flex-1 min-h-0 flex flex-col">
        <LicenseGate feature="federation">
          <FederationViewer
            key={activeTab.id}
            initialQuery={queryDrafts[activeTab.id] ?? activeTab.initialQuery}
          />
        </LicenseGate>
      </div>
    );
  }

  if (activeTab?.type === 'chat') {
    return (
      <div className="flex h-full min-h-0 min-w-0 flex-col overflow-hidden">
        <ChatView
          key={activeTab.id}
          sessionId={sessionId}
          connectionId={activeConnection?.id}
          connectionName={activeConnection?.name}
          environment={activeConnection?.environment || 'development'}
        />
      </div>
    );
  }

  if (activeTab?.type === 'query') {
    return (
      <ErrorBoundary>
        <div className="flex h-full min-h-0 min-w-0 flex-col overflow-hidden">
          <QueryPanel
            key={activeTab.id}
            sessionId={sessionId}
            dialect={driver}
            driverCapabilities={driverCapabilities}
            environment={activeConnection?.environment || 'development'}
            readOnly={activeConnection?.read_only || false}
            connectionId={activeConnection?.id}
            connectionName={activeConnection?.name}
            connectionDatabase={activeConnection?.database}
            connectionWarehouse={activeConnection?.options?.warehouse}
            activeNamespace={activeTab.namespace}
            initialQuery={queryDrafts[activeTab.id] ?? activeTab.initialQuery}
            onSchemaChange={onSchemaChange}
            onOpenLibrary={onOpenLibrary}
            onNamespaceChange={ns => onUpdateTabNamespace(activeTab.id, ns)}
            isActive
            onQueryDraftChange={value => onUpdateQueryDraft(activeTab.id, value)}
            initialShowAiPanel={activeTab.showAiPanel}
            aiTableContext={activeTab.aiTableContext}
            initialAiExplain={activeTab.aiPendingExplain}
          />
        </div>
      </ErrorBoundary>
    );
  }

  if (activeTab?.type === 'diff') {
    return (
      <div className="flex-1 min-h-0 flex flex-col">
        <LicenseGate feature="visual_diff">
          <DataDiffViewer
            key={activeTab.id}
            activeConnection={activeConnection}
            namespace={activeTab.namespace}
            leftSource={activeTab.diffLeftSource}
            rightSource={activeTab.diffRightSource}
          />
        </LicenseGate>
      </div>
    );
  }

  if (
    activeTab?.type === 'schema-diff' &&
    activeTab.schemaDiffLeftConnectionId &&
    activeTab.schemaDiffRightConnectionId
  ) {
    return (
      <div className="flex-1 min-h-0 flex flex-col">
        <LicenseGate feature="schema_diff">
          <SchemaDiffViewer
            key={activeTab.id}
            leftConnectionId={activeTab.schemaDiffLeftConnectionId}
            rightConnectionId={activeTab.schemaDiffRightConnectionId}
            namespace={activeTab.namespace}
          />
        </LicenseGate>
      </div>
    );
  }

  if (
    activeTab?.type === 'time-travel' &&
    activeTab.timeTravelNamespace &&
    activeTab.timeTravelTableName
  ) {
    return (
      <div className="flex-1 min-h-0 flex flex-col">
        <LicenseGate feature="data_time_travel">
          <TimeTravelViewer
            key={activeTab.id}
            sessionId={sessionId}
            namespace={activeTab.timeTravelNamespace}
            tableName={activeTab.timeTravelTableName}
            driverId={driver}
            onOpenTab={onOpenTab}
          />
        </LicenseGate>
      </div>
    );
  }

  if (activeConnection) {
    return (
      <ConnectionDashboard
        sessionId={sessionId}
        driver={driver}
        connection={activeConnection}
        schemaRefreshTrigger={schemaRefreshTrigger}
        onSchemaChange={onSchemaChange}
        onOpenQuery={onNewQuery}
        onOpenDatabase={onDatabaseSelect}
      />
    );
  }

  return null;
}
