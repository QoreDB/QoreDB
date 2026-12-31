// SPDX-License-Identifier: Apache-2.0

import { ChevronUp, Database, Globe, Plus, Search, ShieldCheck, Sparkles } from 'lucide-react';
import { forwardRef, useCallback, useEffect, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { toast } from 'sonner';
import { FounderBadge } from '@/components/License/FounderBadge';
import { LicenseBadge } from '@/components/License/LicenseBadge';
import { ProDiscoveryPanel } from '@/components/License/ProDiscoveryPanel';
import { Button } from '@/components/ui/button';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { useBranchActions } from '@/hooks/useBranchActions';
import { useSavedConnections } from '@/hooks/useSavedConnections';
import { useTheme } from '@/hooks/useTheme';
import { describeBranchError } from '@/lib/branches';
import {
  reconcileFavoriteConnectionIds,
  saveFavoriteConnectionIds,
} from '@/lib/connection/connectionFavorites';
import { errorText } from '@/lib/errorText';
import { UI_EVENT_CONNECTIONS_CHANGED } from '@/lib/events/uiEvents';
import {
  closeBackupDialog,
  closeCreateBranchDialog,
  closeImportSqlDialog,
  closeRestoreDialog,
  setAuditLogOpen,
  setContractsOpen,
  setInstantApiOpen,
  setLogsOpen,
  setPaginationMetricsOpen,
  setProDiscoveryOpen,
  setSettingsOpen,
  useModalStore,
} from '@/lib/stores/modalStore';
import { listen, type UnlistenFn } from '@/lib/transport';
import { useLicense } from '@/providers/LicenseProvider';
import { useSessionContext } from '@/providers/SessionProvider';
import { useWorkspace } from '@/providers/WorkspaceProvider';
import {
  type Branch,
  type Collection,
  connectSavedConnection,
  type DatabaseEvent,
  type Namespace,
  type RelationFilter,
  type Routine,
  type SavedConnection,
  type Sequence,
  type Trigger,
} from '../../lib/tauri';
import { BackupDialog, ImportSqlDialog, RestoreDialog } from '../Backup';
import { BranchItem } from '../Branches/BranchItem';
import { CreateBranchDialog } from '../Branches/CreateBranchDialog';
import { ContractsPanel } from '../Contracts';
import { PaginationMetricsPanel } from '../Diagnostics/PaginationMetricsPanel';
import { InstantApiPanel } from '../InstantApi';
import { AuditLogModal } from '../Interceptor';
import { ErrorLogPanel } from '../Logs/ErrorLogPanel';
import { DBTree } from '../Tree/DBTree';
import { ConnectionItem } from './ConnectionItem';
import { WorkspaceSwitcher } from './WorkspaceSwitcher';

interface SidebarProps {
  onNewConnection: () => void;
  onConnected: (sessionId: string, connection: SavedConnection) => void;
  connectedSessionId: string | null;
  connectedConnectionId?: string | null;
  onTableSelect?: (
    namespace: Namespace,
    tableName: string,
    relationFilter?: RelationFilter
  ) => void;
  onDatabaseSelect?: (namespace: Namespace) => void;
  onCompareTable?: (collection: Collection) => void;
  onSchemaDiff?: (collection: Collection, targetConnectionId: string) => void;
  onAiGenerateForTable?: (collection: Collection) => void;
  onAiExplainTable?: (collection: Collection) => void;
  onAiSummarizeNamespace?: (namespace: Namespace) => void;
  onNewQueryForTable?: (collection: Collection) => void;
  onOpenRoutineSource?: (routine: Routine, namespace: Namespace) => void;
  onCreateRoutine?: (routineType: 'Function' | 'Procedure', namespace: Namespace) => void;
  onOpenTriggerSource?: (trigger: Trigger, namespace: Namespace) => void;
  onCreateTrigger?: (namespace: Namespace) => void;
  onOpenEventSource?: (event: DatabaseEvent, namespace: Namespace) => void;
  onCreateEvent?: (namespace: Namespace) => void;
  onOpenSequenceSource?: (sequence: Sequence, namespace: Namespace) => void;
  onEditConnection: (connection: SavedConnection, password: string) => void;
  onNewQuery?: () => void;
  onNewNotebook?: () => void;
  onDisconnect?: () => void;
  schemaRefreshTrigger?: number;
  activeNamespace?: Namespace | null;
  style?: React.CSSProperties;
  id?: string;
}

export const Sidebar = forwardRef<HTMLElement, SidebarProps>(function Sidebar(
  {
    onNewConnection,
    onConnected,
    connectedSessionId,
    connectedConnectionId,
    onTableSelect,
    onDatabaseSelect,
    onCompareTable,
    onSchemaDiff,
    onAiGenerateForTable,
    onAiExplainTable,
    onAiSummarizeNamespace,
    onNewQueryForTable,
    onOpenRoutineSource,
    onCreateRoutine,
    onOpenTriggerSource,
    onCreateTrigger,
    onOpenEventSource,
    onCreateEvent,
    onOpenSequenceSource,
    onEditConnection,
    onNewQuery,
    onNewNotebook,
    onDisconnect,
    schemaRefreshTrigger,
    activeNamespace,
    style,
    id,
  }: SidebarProps,
  ref
) {
  const {
    connections,
    status: connectionsStatus,
    refresh: loadConnections,
  } = useSavedConnections();
  const { branches } = useSessionContext();
  const branchActions = useBranchActions();
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const [connecting, setConnecting] = useState<string | null>(null);
  const [favoriteConnectionIds, setFavoriteConnectionIds] = useState<string[]>([]);
  const [searchFilter, setSearchFilter] = useState('');

  const { t } = useTranslation();
  const { resolvedTheme } = useTheme();
  const { tier, status } = useLicense();
  const { projectId } = useWorkspace();
  const logsOpen = useModalStore(s => s.logsOpen);
  const paginationMetricsOpen = useModalStore(s => s.paginationMetricsOpen);
  const auditLogOpen = useModalStore(s => s.auditLogOpen);
  const auditLogTab = useModalStore(s => s.auditLogTab);
  const contractsOpen = useModalStore(s => s.contractsOpen);
  const instantApiOpen = useModalStore(s => s.instantApiOpen);
  const proDiscoveryOpen = useModalStore(s => s.proDiscoveryOpen);
  const backupTarget = useModalStore(s => s.backupTarget);
  const restoreTarget = useModalStore(s => s.restoreTarget);
  const importSqlTarget = useModalStore(s => s.importSqlTarget);
  const branchSource = useModalStore(s => s.branchSource);

  useEffect(() => {
    if (connectionsStatus !== 'ready') return;
    setFavoriteConnectionIds(
      reconcileFavoriteConnectionIds(connections.map(connection => connection.id))
    );
  }, [connections, connectionsStatus]);

  useEffect(() => {
    if (connectedConnectionId) {
      setSelectedId(connectedConnectionId);
      setExpandedId(connectedConnectionId);
    }
  }, [connectedConnectionId]);

  useEffect(() => {
    const handler = () => loadConnections();
    window.addEventListener(UI_EVENT_CONNECTIONS_CHANGED, handler);
    return () => window.removeEventListener(UI_EVENT_CONNECTIONS_CHANGED, handler);
  }, [loadConnections]);

  // Reload connections when .qoredb/connections/ changes on disk (file watcher)
  useEffect(() => {
    let unlisten: UnlistenFn | null = null;
    let cancelled = false;

    listen('workspace_fs:connections', () => {
      if (!cancelled) loadConnections();
    }).then(fn => {
      if (cancelled) fn();
      else unlisten = fn;
    });

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [loadConnections]);

  const favoriteConnectionSet = useMemo(
    () => new Set(favoriteConnectionIds),
    [favoriteConnectionIds]
  );

  const connectionsById = useMemo(
    () => new Map(connections.map(connection => [connection.id, connection])),
    [connections]
  );

  const filterLower = searchFilter.toLowerCase();

  const branchesBySource = useMemo(() => {
    const bySource = new Map<string, Branch[]>();
    for (const branch of branches) {
      const id = branch.source.connectionId;
      bySource.set(id, [...(bySource.get(id) ?? []), branch]);
    }
    return bySource;
  }, [branches]);

  /** Branches outlive the connection they come from. */
  const orphanBranches = useMemo(
    () =>
      connectionsStatus === 'ready'
        ? branches.filter(
            branch =>
              !connectionsById.has(branch.source.connectionId) &&
              branch.name.toLowerCase().includes(filterLower)
          )
        : [],
    [branches, connectionsById, connectionsStatus, filterLower]
  );

  const matchesFilter = useCallback(
    (connection: SavedConnection) =>
      connection.name.toLowerCase().includes(filterLower) ||
      (branchesBySource.get(connection.id) ?? []).some(branch =>
        branch.name.toLowerCase().includes(filterLower)
      ),
    [branchesBySource, filterLower]
  );

  const favoriteConnections = useMemo(
    () =>
      favoriteConnectionIds
        .map(connectionId => connectionsById.get(connectionId))
        .filter((connection): connection is SavedConnection => Boolean(connection))
        .filter(matchesFilter),
    [favoriteConnectionIds, connectionsById, matchesFilter]
  );

  const regularConnections = useMemo(
    () =>
      connections
        .filter(connection => !favoriteConnectionSet.has(connection.id))
        .filter(matchesFilter),
    [connections, favoriteConnectionSet, matchesFilter]
  );

  function handleToggleFavorite(connectionId: string) {
    setFavoriteConnectionIds(previous => {
      const next = previous.includes(connectionId)
        ? previous.filter(id => id !== connectionId)
        : [connectionId, ...previous];

      saveFavoriteConnectionIds(next);
      return next;
    });
  }

  async function handleConnect(conn: SavedConnection) {
    setConnecting(conn.id);
    setSelectedId(conn.id);

    try {
      const result = await connectSavedConnection(projectId, conn.id);

      if (result.success && result.session_id) {
        toast.success(t('sidebar.connectedTo', { name: conn.name }));

        onConnected(result.session_id, {
          ...conn,
          environment: conn.environment,
          read_only: conn.read_only,
        });
        setExpandedId(conn.id);
      } else {
        toast.error(t('sidebar.connectionToFailed', { name: conn.name }), {
          description: result.error
            ? describeBranchError(t, result.error)
            : t('common.unknownError'),
        });
      }
    } catch (err) {
      toast.error(t('sidebar.connectError'), {
        description: errorText(err, t('common.unknownError')),
      });
    } finally {
      setConnecting(null);
    }
  }

  function handleSelect(conn: SavedConnection) {
    // Selected is not connected: a failed attempt leaves the connection
    // selected while the session still belongs to the previous one.
    if (connectedSessionId && connectedConnectionId === conn.id) {
      setExpandedId(expandedId === conn.id ? null : conn.id);
    } else {
      handleConnect(conn);
    }
  }

  function renderConnection(connection: SavedConnection) {
    return (
      <div key={connection.id}>
        <ConnectionItem
          connection={connection}
          sessionId={
            connectedConnectionId === connection.id ? (connectedSessionId ?? undefined) : undefined
          }
          isSelected={selectedId === connection.id}
          isExpanded={expandedId === connection.id}
          isConnected={connectedConnectionId === connection.id}
          isConnecting={connecting === connection.id}
          isFavorite={favoriteConnectionSet.has(connection.id)}
          onSelect={() => handleSelect(connection)}
          onToggleFavorite={() => handleToggleFavorite(connection.id)}
          onEdit={onEditConnection}
          onDeleted={loadConnections}
          onNewQuery={connectedConnectionId === connection.id ? onNewQuery : undefined}
          onNewNotebook={connectedConnectionId === connection.id ? onNewNotebook : undefined}
          onDisconnect={connectedConnectionId === connection.id ? onDisconnect : undefined}
        />
        {renderSchema(connection)}
        {branchesBySource.get(connection.id)?.map(renderBranch)}
      </div>
    );
  }

  function renderBranch(branch: Branch) {
    const { connection } = branch;
    const isConnected = connectedConnectionId === connection.id;
    return (
      <div key={branch.id}>
        <BranchItem
          branch={branch}
          isSelected={selectedId === connection.id}
          isExpanded={expandedId === connection.id}
          isConnected={isConnected}
          isBusy={connecting === connection.id || branchActions.busyId === branch.id}
          onSelect={() => handleSelect(connection)}
          onShowChanges={() => void branchActions.showChanges(branch)}
          onReset={() => void branchActions.reset(branch)}
          onDelete={() => void branchActions.remove(branch)}
          onNewQuery={isConnected ? onNewQuery : undefined}
          onDisconnect={isConnected ? onDisconnect : undefined}
        />
        <div className="ml-4">{renderSchema(connection)}</div>
      </div>
    );
  }

  function renderSchema(connection: SavedConnection) {
    return (
      <>
        {connecting === connection.id && (
          <div className="pl-4 border-l-2 border-accent/30 ml-4 mt-1 bg-muted/20 rounded-r-md py-2 px-3 space-y-2">
            <div className="h-3 w-3/4 rounded bg-muted animate-pulse" />
            <div className="h-3 w-1/2 rounded bg-muted animate-pulse" />
            <div className="h-3 w-2/3 rounded bg-muted animate-pulse" />
          </div>
        )}
        {expandedId === connection.id &&
          connectedConnectionId === connection.id &&
          connectedSessionId && (
            <div className="pl-4 border-l-2 border-accent/30 ml-4 mt-1 bg-muted/20 rounded-r-md py-1">
              <DBTree
                connectionId={connectedSessionId}
                driver={connection.driver}
                connection={connection}
                onTableSelect={onTableSelect}
                onDatabaseSelect={onDatabaseSelect}
                onCompareTable={onCompareTable}
                onSchemaDiff={onSchemaDiff}
                onAiGenerateForTable={onAiGenerateForTable}
                onAiExplainTable={onAiExplainTable}
                onAiSummarizeNamespace={onAiSummarizeNamespace}
                onNewQueryForTable={onNewQueryForTable}
                onOpenRoutineSource={onOpenRoutineSource}
                onCreateRoutine={onCreateRoutine}
                onOpenTriggerSource={onOpenTriggerSource}
                onCreateTrigger={onCreateTrigger}
                onOpenEventSource={onOpenEventSource}
                onCreateEvent={onCreateEvent}
                onOpenSequenceSource={onOpenSequenceSource}
                refreshTrigger={schemaRefreshTrigger}
                activeNamespace={activeNamespace}
              />
            </div>
          )}
      </>
    );
  }

  return (
    <aside
      ref={ref}
      id={id}
      className="h-full flex flex-col border-r border-border bg-muted/30"
      style={style}
      data-allow-webview-shortcuts
    >
      <header className="h-12 flex items-center px-4 border-b border-border bg-muted/10">
        <button
          type="button"
          onClick={() => (window.location.href = '/')}
          className="flex items-center gap-2.5 font-medium text-foreground/90 hover:text-foreground transition-colors"
        >
          <img
            src={resolvedTheme === 'dark' ? '/logo-white-48.png' : '/logo-48.png'}
            alt="QoreDB"
            width={22}
            height={22}
            className="opacity-90"
          />
          <span className="text-sm tracking-tight">QoreDB</span>
          <LicenseBadge tier={tier} />
          {status.is_founder && <FounderBadge />}
        </button>
      </header>

      <WorkspaceSwitcher />

      <section
        className="flex-1 overflow-y-auto overflow-x-hidden py-2"
        data-tour="sidebar-connections"
      >
        {connections.length > 3 && (
          <div className="px-3 pb-2">
            <div className="relative">
              <Search
                size={14}
                className="absolute left-2.5 top-1/2 -translate-y-1/2 text-muted-foreground/50"
              />
              <input
                type="text"
                autoComplete="off"
                autoCorrect="off"
                autoCapitalize="off"
                spellCheck={false}
                value={searchFilter}
                onChange={e => setSearchFilter(e.target.value)}
                placeholder={t('sidebar.filterConnections')}
                className="w-full h-7 pl-8 pr-2 text-xs rounded-md border border-border bg-background text-foreground placeholder:text-muted-foreground/50 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-(--q-accent)"
              />
            </div>
          </div>
        )}
        <div className="px-2 space-y-0.5 mt-1">
          {connections.length === 0 && orphanBranches.length === 0 ? (
            <div className="flex flex-col items-center gap-2 px-4 py-8 text-center">
              <Database size={24} className="text-muted-foreground/40" />
              <p className="text-sm text-muted-foreground">{t('sidebar.noConnections')}</p>
              <Button variant="outline" size="sm" onClick={onNewConnection} className="mt-1">
                <Plus size={14} className="mr-1.5" />
                {t('sidebar.newConnection')}
              </Button>
            </div>
          ) : (
            <>
              {favoriteConnections.length > 0 && (
                <>
                  <div className="px-2 pb-1 pt-0.5 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground/80">
                    {t('sidebar.favorites')}
                  </div>
                  {favoriteConnections.map(renderConnection)}
                </>
              )}

              {regularConnections.length > 0 && favoriteConnections.length > 0 && (
                <>
                  <div className="mx-2 my-1.5 h-px bg-border/70" />
                  <div className="px-2 pb-1 pt-0.5 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground/80">
                    {t('sidebar.otherConnections')}
                  </div>
                </>
              )}

              {regularConnections.map(renderConnection)}

              {orphanBranches.length > 0 && (
                <>
                  <div className="px-2 pt-2 pb-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground/80">
                    {t('branches.orphans')}
                  </div>
                  {orphanBranches.map(renderBranch)}
                </>
              )}
            </>
          )}
        </div>
      </section>

      <footer className="p-3 border-t border-border space-y-1">
        {tier !== 'core' && (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button
                className="w-full justify-start text-muted-foreground hover:text-foreground hover:bg-muted"
                variant="ghost"
              >
                <Sparkles size={16} className="mr-2 text-accent" />
                <span className="flex-1 text-left">{t('sidebar.proTools')}</span>
                <ChevronUp size={14} className="ml-auto text-muted-foreground/70" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent
              side="top"
              align="start"
              className="w-(--radix-dropdown-menu-trigger-width)"
            >
              <DropdownMenuItem onClick={() => setContractsOpen(true)}>
                <ShieldCheck size={16} />
                {t('contracts.openPanel')}
              </DropdownMenuItem>
              <DropdownMenuItem onClick={() => setInstantApiOpen(true)}>
                <Globe size={16} />
                {t('instantApi.openPanel')}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        )}
        {tier === 'core' && (
          <Button
            className="w-full justify-start text-muted-foreground hover:text-foreground hover:bg-muted"
            variant="ghost"
            onClick={() => setProDiscoveryOpen(true)}
          >
            <Sparkles size={16} className="mr-2 text-accent" />
            {t('proDiscovery.sidebarEntry', 'Discover Pro')}
          </Button>
        )}
        <Button
          className="w-full justify-start text-muted-foreground hover:text-foreground hover:bg-muted"
          variant="ghost"
          onClick={onNewConnection}
        >
          <Plus size={16} className="mr-2" />
          {t('sidebar.newConnection')}
        </Button>
      </footer>

      <ErrorLogPanel isOpen={logsOpen} onClose={() => setLogsOpen(false)} />
      <PaginationMetricsPanel
        isOpen={paginationMetricsOpen}
        onClose={() => setPaginationMetricsOpen(false)}
      />
      <AuditLogModal
        isOpen={auditLogOpen}
        initialTab={auditLogTab}
        onClose={() => setAuditLogOpen(false)}
      />
      <ContractsPanel
        open={contractsOpen}
        onClose={() => setContractsOpen(false)}
        sessionId={connectedSessionId}
        connectionId={connectedConnectionId}
      />
      <InstantApiPanel open={instantApiOpen} onClose={() => setInstantApiOpen(false)} />
      <BackupDialog
        connection={backupTarget?.connection ?? null}
        database={backupTarget?.database ?? null}
        open={!!backupTarget}
        onClose={closeBackupDialog}
      />
      <RestoreDialog
        connection={restoreTarget?.connection ?? null}
        database={restoreTarget?.database ?? null}
        open={!!restoreTarget}
        onClose={closeRestoreDialog}
      />
      <ImportSqlDialog
        target={importSqlTarget}
        open={!!importSqlTarget}
        onClose={closeImportSqlDialog}
      />
      <CreateBranchDialog connection={branchSource} onClose={closeCreateBranchDialog} />
      <ProDiscoveryPanel
        open={proDiscoveryOpen}
        onClose={() => setProDiscoveryOpen(false)}
        onActivate={() => setSettingsOpen(true)}
      />
    </aside>
  );
});
