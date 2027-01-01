// SPDX-License-Identifier: Apache-2.0

import {
  Calendar,
  ChevronDown,
  ChevronRight,
  Database,
  Eye,
  EyeOff,
  FunctionSquare,
  Hash,
  Layers,
  Loader2,
  PlayCircle,
  Plus,
  Search,
  Star,
  Table,
  Zap,
} from 'lucide-react';
import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { toast } from 'sonner';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { emitTableChange } from '@/lib/events/tableEvents';
import { openBackupDialog, openImportSqlDialog, openRestoreDialog } from '@/lib/stores/modalStore';
import { DATABASE_NODE_BACKUP_DRIVERS } from '@/lib/tauri/backup';
import { TRUNCATE_ALL_DRIVERS, truncateAll } from '@/lib/tauri/maintenance';
import { cn } from '@/lib/utils';
import { useHypertables } from '../../hooks/useHypertables';
import { useSchemaCache } from '../../hooks/useSchemaCache';
import {
  getSchemaObjectCapabilities,
  getTerminology,
  isDocumentDatabase,
  isMySqlFamily,
} from '../../lib/connection/driverCapabilities';
import { type Driver, getDriverMetadata } from '../../lib/connection/drivers';
import {
  arrangeNamespaces,
  getNamespacePreferences,
  isSameNamespace,
  setFavoriteNamespace,
  setNamespaceHidden,
  useNamespacePreferences,
} from '../../lib/connection/namespacePreferences';
import { supportsVisualDdl } from '../../lib/ddl/typeDefinitions';
import {
  type Collection,
  type DatabaseEvent,
  listCollections,
  listEvents,
  listRoutines,
  listSequences,
  listTriggers,
  type Namespace,
  type RelationFilter,
  type Routine,
  type SavedConnection,
  type Sequence,
  type Trigger,
} from '../../lib/tauri';
import { SchemaExportDialog } from '../Export/SchemaExportDialog';
import { DangerConfirmDialog } from '../Guard/DangerConfirmDialog';
import { CreateTableModal } from '../Table/CreateTableModal';
import { CreateDatabaseModal } from './CreateDatabaseModal';
import { DatabaseContextMenu } from './DatabaseContextMenu';
import { DeleteDatabaseModal } from './DeleteDatabaseModal';
import { EventContextMenu } from './EventContextMenu';
import { HypertableBadge } from './HypertableBadge';
import { RoutineContextMenu } from './RoutineContextMenu';
import { SequenceContextMenu } from './SequenceContextMenu';
import { TableContextMenu } from './TableContextMenu';
import { TriggerContextMenu } from './TriggerContextMenu';

const SearchIndexTreeItem = lazy(() =>
  import('./SearchIndexTreeItem').then(module => ({ default: module.SearchIndexTreeItem }))
);

function getNsKey(ns: Namespace): string {
  return `${ns.database}:${ns.schema || ''}`;
}

interface DBTreeProps {
  connectionId: string;
  driver: string;
  connection?: SavedConnection;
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
  refreshTrigger?: number;
  activeNamespace?: Namespace | null;
}

export function DBTree({
  connectionId,
  driver,
  connection,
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
  refreshTrigger,
  activeNamespace,
}: DBTreeProps) {
  const { t } = useTranslation();
  const [namespaces, setNamespaces] = useState<Namespace[]>([]);
  const [expandedNs, setExpandedNs] = useState<string | null>(null);
  const [expandedNamespace, setExpandedNamespace] = useState<Namespace | null>(null);
  const [collections, setCollections] = useState<Collection[]>([]);
  const [collectionsTotal, setCollectionsTotal] = useState(0);
  const [collectionsPage, setCollectionsPage] = useState(1);
  const [collectionsLoading, setCollectionsLoading] = useState(false);
  const [routines, setRoutines] = useState<Routine[]>([]);
  const [routinesLoading, setRoutinesLoading] = useState(false);
  const [triggers, setTriggers] = useState<Trigger[]>([]);
  const [triggersLoading, setTriggersLoading] = useState(false);
  const [dbEvents, setDbEvents] = useState<DatabaseEvent[]>([]);
  const [sequences, setSequences] = useState<Sequence[]>([]);
  const [sequencesLoading, setSequencesLoading] = useState(false);
  const [expandedSections, setExpandedSections] = useState<Set<string>>(new Set(['tables']));
  const schemaCache = useSchemaCache(connectionId, connection?.id);
  const [createModalOpen, setCreateModalOpen] = useState(false);
  const [createTableOpen, setCreateTableOpen] = useState(false);
  const [createTableNamespace, setCreateTableNamespace] = useState<Namespace | null>(null);
  const [deleteModalOpen, setDeleteModalOpen] = useState(false);
  const [deleteTargetNamespace, setDeleteTargetNamespace] = useState<Namespace | null>(null);
  const [truncateModalOpen, setTruncateModalOpen] = useState(false);
  const [truncateTargetNamespace, setTruncateTargetNamespace] = useState<Namespace | null>(null);
  const [truncateLoading, setTruncateLoading] = useState(false);
  const [search, setSearch] = useState('');
  const [searchValue, setSearchValue] = useState('');
  const [collapsedActiveNsKey, setCollapsedActiveNsKey] = useState<string | null>(null);
  const [schemaExportOpen, setSchemaExportOpen] = useState(false);
  const [schemaExportNamespace, setSchemaExportNamespace] = useState<Namespace | null>(null);
  const [showHidden, setShowHidden] = useState(false);
  const collectionsPageSize = 50;

  const driverMeta = getDriverMetadata(driver);
  const isMotherDuck = driver.toLowerCase() === 'motherduck';
  const terminology = getTerminology(driver);
  const schemaObjectCapabilities = getSchemaObjectCapabilities(driver);
  const canBackupDatabase = !!connection && DATABASE_NODE_BACKUP_DRIVERS.has(driver.toLowerCase());

  const sessionId = connectionId;
  const { getNamespaces, invalidateNamespaces } = schemaCache;
  const hypertables = useHypertables(sessionId, expandedNamespace, driver, collections);
  const hypertableNames = new Set(hypertables.map(h => h.name));
  const isSearchModel = driverMeta.dataModel === 'search';

  const savedConnectionId = connection?.id;
  const preferences = useNamespacePreferences(savedConnectionId);
  const arranged = useMemo(
    () => arrangeNamespaces(namespaces, preferences),
    [namespaces, preferences]
  );
  const listedNamespaces = showHidden
    ? [...arranged.visible, ...arranged.hidden]
    : arranged.visible;

  // Debounce search
  useEffect(() => {
    const timer = setTimeout(() => {
      setSearch(searchValue);
    }, 300);
    return () => clearTimeout(timer);
  }, [searchValue]);

  const loadNamespaces = useCallback(async () => {
    try {
      const ns = await getNamespaces();
      setNamespaces(ns);
      return ns;
    } catch (err: unknown) {
      if (err instanceof Error) {
        console.error('Failed to load namespaces:', err);
        toast.error(`Failed to load databases: ${err.message}`);
      } else {
        console.error('Failed to load namespaces:', err);
        toast.error(`Failed to load databases: ${err}`);
      }
    }
    return [];
  }, [getNamespaces]);

  const refreshCollections = useCallback(
    async (ns: Namespace, page = 1, append = false) => {
      setCollectionsLoading(true);
      try {
        const cols = await listCollections(connectionId, ns, search, page, collectionsPageSize);
        if (!cols.success || !cols.data) return;

        const data = cols.data;
        setCollectionsTotal(data.total_count);
        setCollectionsPage(page);

        if (!append || (page === 1 && !append)) {
          setCollections(data.collections);
        } else {
          setCollections(prev => [...prev, ...data.collections]);
        }
      } catch (err) {
        console.error('Failed to refresh collections:', err);
      } finally {
        setCollectionsLoading(false);
      }
    },
    [connectionId, search]
  );

  const refreshRoutines = useCallback(
    async (ns: Namespace) => {
      if (!schemaObjectCapabilities.routines) {
        setRoutines([]);
        setRoutinesLoading(false);
        return;
      }
      setRoutinesLoading(true);
      try {
        const result = await listRoutines(connectionId, ns, search);
        if (result.success && result.data) {
          setRoutines(result.data.routines);
        }
      } catch (err) {
        console.error('Failed to refresh routines:', err);
      } finally {
        setRoutinesLoading(false);
      }
    },
    [connectionId, search, schemaObjectCapabilities.routines]
  );

  const refreshTriggers = useCallback(
    async (ns: Namespace) => {
      if (!schemaObjectCapabilities.triggers && !schemaObjectCapabilities.events) {
        setTriggers([]);
        setDbEvents([]);
        setTriggersLoading(false);
        return;
      }

      setTriggersLoading(true);
      try {
        if (schemaObjectCapabilities.triggers) {
          const result = await listTriggers(connectionId, ns, search);
          if (result.success && result.data) {
            setTriggers(result.data.triggers);
          }
        } else {
          setTriggers([]);
        }

        if (schemaObjectCapabilities.events) {
          const eventsResult = await listEvents(connectionId, ns, search);
          if (eventsResult.success && eventsResult.data) {
            setDbEvents(eventsResult.data.events);
          }
        } else {
          setDbEvents([]);
        }
      } catch (err) {
        console.error('Failed to refresh triggers:', err);
      } finally {
        setTriggersLoading(false);
      }
    },
    [connectionId, search, schemaObjectCapabilities.events, schemaObjectCapabilities.triggers]
  );

  const refreshSequences = useCallback(
    async (ns: Namespace) => {
      if (!schemaObjectCapabilities.sequences) {
        setSequences([]);
        setSequencesLoading(false);
        return;
      }
      setSequencesLoading(true);
      try {
        const result = await listSequences(connectionId, ns, search);
        if (result.success && result.data) {
          setSequences(result.data.sequences);
        }
      } catch (err) {
        console.error('Failed to refresh sequences:', err);
      } finally {
        setSequencesLoading(false);
      }
    },
    [connectionId, search, schemaObjectCapabilities.sequences]
  );

  const toggleSection = useCallback((section: string) => {
    setExpandedSections(prev => {
      const next = new Set(prev);
      if (next.has(section)) {
        next.delete(section);
      } else {
        next.add(section);
      }
      return next;
    });
  }, []);

  // Sync expanded state with activeNamespace
  useEffect(() => {
    if (activeNamespace) {
      const key = getNsKey(activeNamespace);
      if (collapsedActiveNsKey === key) {
        return;
      }
      // Don't auto-expand a namespace that no longer exists (e.g. just deleted).
      // Otherwise this fights the refresh effect — which resets expandedNs — and
      // the two loop forever.
      if (!namespaces.some(ns => getNsKey(ns) === key)) {
        return;
      }
      if (collapsedActiveNsKey && collapsedActiveNsKey !== key) {
        setCollapsedActiveNsKey(null);
      }
      if (expandedNs !== key) {
        setExpandedNs(key);
        setExpandedNamespace(activeNamespace);
        refreshCollections(activeNamespace, 1, false);
      }
    }
  }, [activeNamespace, collapsedActiveNsKey, expandedNs, refreshCollections, namespaces]);

  // Open the favorite once per session, so its table search is ready right away.
  // A tab that already points at a namespace keeps the priority.
  const favoriteOpenedForRef = useRef<string | null>(null);
  useEffect(() => {
    if (namespaces.length === 0 || favoriteOpenedForRef.current === sessionId) return;
    favoriteOpenedForRef.current = sessionId;
    const { favorite } = getNamespacePreferences(savedConnectionId);
    const target = favorite && namespaces.find(ns => isSameNamespace(ns, favorite));
    if (!target || activeNamespace || expandedNs) return;
    setExpandedNs(getNsKey(target));
    setExpandedNamespace(target);
  }, [namespaces, sessionId, savedConnectionId, activeNamespace, expandedNs]);

  const canLoadMore = collections.length > 0 && collections.length < collectionsTotal;

  // Reload when search changes
  useEffect(() => {
    if (expandedNamespace) {
      refreshCollections(expandedNamespace, 1, false);
      refreshRoutines(expandedNamespace);
      refreshTriggers(expandedNamespace);
      refreshSequences(expandedNamespace);
    }
  }, [expandedNamespace, refreshCollections, refreshRoutines, refreshTriggers, refreshSequences]);

  const handleLoadMore = useCallback(async () => {
    if (!expandedNamespace || collectionsLoading) return;
    const nextPage = collectionsPage + 1;
    await refreshCollections(expandedNamespace, nextPage, true);
  }, [expandedNamespace, collectionsLoading, collectionsPage, refreshCollections]);

  const refreshExpandedNamespace = useCallback(async () => {
    if (!expandedNamespace) return;
    await Promise.all([
      refreshCollections(expandedNamespace, 1, false),
      refreshRoutines(expandedNamespace),
      refreshTriggers(expandedNamespace),
      refreshSequences(expandedNamespace),
    ]);
  }, [expandedNamespace, refreshCollections, refreshRoutines, refreshTriggers, refreshSequences]);

  useEffect(() => {
    loadNamespaces();
  }, [loadNamespaces]);

  // React only to actual refreshTrigger bumps. Without this guard the effect
  // also re-runs whenever `expandedNs` (which it mutates below) changes, causing
  // repeated invalidate/refetch cycles and an infinite loop.
  const prevRefreshTriggerRef = useRef(refreshTrigger);
  useEffect(() => {
    if (refreshTrigger === undefined) return;
    if (prevRefreshTriggerRef.current === refreshTrigger) return;
    prevRefreshTriggerRef.current = refreshTrigger;
    const refresh = async () => {
      invalidateNamespaces();
      const updated = await loadNamespaces();
      if (expandedNs && !updated.some(ns => getNsKey(ns) === expandedNs)) {
        setExpandedNs(null);
        setExpandedNamespace(null);
        setCollections([]);
        setCollectionsTotal(0);
        return;
      }
      await refreshExpandedNamespace();
    };
    refresh();
  }, [refreshTrigger, invalidateNamespaces, loadNamespaces, refreshExpandedNamespace, expandedNs]);

  async function handleExpandNamespace(ns: Namespace) {
    const key = `${ns.database}:${ns.schema || ''}`;

    if (expandedNs === key) {
      setExpandedNs(null);
      setExpandedNamespace(null);
      setCollections([]);
      setCollectionsTotal(0);
      setRoutines([]);
      setTriggers([]);
      setDbEvents([]);
      setSearch('');
      setSearchValue('');
      if (activeNamespace && getNsKey(activeNamespace) === key) {
        setCollapsedActiveNsKey(key);
      }
      return;
    }

    setExpandedNs(key);
    setExpandedNamespace(ns);
    setCollapsedActiveNsKey(null);
    setSearch('');
    setSearchValue('');
    await Promise.all([
      refreshCollections(ns, 1, false),
      refreshRoutines(ns),
      refreshTriggers(ns),
      refreshSequences(ns),
    ]);
  }

  async function openNamespace(ns: Namespace) {
    const key = getNsKey(ns);
    if (expandedNs !== key) {
      setExpandedNs(key);
      setExpandedNamespace(ns);
      setCollapsedActiveNsKey(null);
      await Promise.all([
        refreshCollections(ns, 1, false),
        refreshRoutines(ns),
        refreshTriggers(ns),
        refreshSequences(ns),
      ]);
    }
    onDatabaseSelect?.(ns);
  }

  function handleTableClick(col: Collection) {
    onTableSelect?.(col.namespace, col.name);
  }

  if (schemaCache.loading && namespaces.length === 0) {
    return (
      <div className="flex items-center gap-2 p-2 text-sm text-muted-foreground animate-pulse">
        <Loader2 size={14} className="animate-spin" /> {t('common.loading')}
      </div>
    );
  }

  return (
    <div className="flex flex-col text-sm" role="tree" aria-label={t('a11y.databaseTree')}>
      <div className="flex items-center justify-between px-2 py-1.5 mb-1.5">
        <span className="text-[11px] font-semibold uppercase tracking-wider text-muted-foreground/80">
          {t(driverMeta.treeRootLabel)}
        </span>
        {arranged.hidden.length > 0 && (
          <Button
            variant="ghost"
            size="sm"
            className={cn(
              'h-5 px-1 ml-auto gap-1 text-[11px]',
              showHidden ? 'text-foreground' : 'text-muted-foreground'
            )}
            aria-pressed={showHidden}
            aria-label={t('dbtree.showHidden', { count: arranged.hidden.length })}
            title={t('dbtree.showHidden', { count: arranged.hidden.length })}
            onClick={() => setShowHidden(value => !value)}
          >
            {showHidden ? <Eye size={12} /> : <EyeOff size={12} />}
            {arranged.hidden.length}
          </Button>
        )}
        {driverMeta.createAction !== 'none' && (
          <Button
            variant="ghost"
            size="icon"
            className="h-5 w-5 ml-2"
            onClick={() => setCreateModalOpen(true)}
            disabled={connection?.read_only}
            title={
              connection?.read_only
                ? t('environment.blocked')
                : t(
                    driverMeta.createAction === 'schema'
                      ? 'database.newSchema'
                      : 'database.newDatabase'
                  )
            }
          >
            <Plus size={12} />
          </Button>
        )}
      </div>

      <CreateDatabaseModal
        isOpen={createModalOpen}
        onClose={() => setCreateModalOpen(false)}
        sessionId={sessionId}
        driver={driver}
        environment={connection?.environment || 'development'}
        readOnly={connection?.read_only || false}
        connectionName={connection?.name}
        connectionDatabase={connection?.database}
        onCreated={() => {
          // Invalidate cache before refresh
          schemaCache.invalidateNamespaces();
          loadNamespaces();
        }}
      />
      {namespaces.length === 0 && !schemaCache.loading && (
        <div className="px-2 py-1 text-sm text-muted-foreground italic">
          {t('dbtree.emptyNamespaces')}
        </div>
      )}
      {namespaces.length > 0 && listedNamespaces.length === 0 && (
        <div className="px-2 py-1 text-sm text-muted-foreground italic">
          {t('dbtree.allHidden')}
        </div>
      )}
      {listedNamespaces.map((ns, index) => {
        const key = getNsKey(ns);
        const isExpanded = expandedNs === key;
        const isFavorite =
          preferences.favorite !== null && isSameNamespace(preferences.favorite, ns);
        const isHidden = index >= arranged.visible.length;
        const startsMotherDuckCatalog =
          isMotherDuck && (index === 0 || listedNamespaces[index - 1]?.database !== ns.database);

        return (
          <div key={key}>
            {startsMotherDuckCatalog && (
              <div className="flex items-center gap-2 px-2 py-1.5 text-muted-foreground">
                <Database size={14} />
                <span className="truncate font-medium">{ns.database}</span>
              </div>
            )}
            <DatabaseContextMenu
              onOpen={() => openNamespace(ns)}
              onRefresh={() => refreshCollections(ns)}
              onAiSummarize={onAiSummarizeNamespace ? () => onAiSummarizeNamespace(ns) : undefined}
              onCreateTable={() => {
                setCreateTableNamespace(ns);
                setCreateTableOpen(true);
              }}
              onDelete={() => {
                setDeleteTargetNamespace(ns);
                setDeleteModalOpen(true);
              }}
              onExportSchema={() => {
                setSchemaExportNamespace(ns);
                setSchemaExportOpen(true);
              }}
              onBackup={connection ? () => openBackupDialog(connection, ns.database) : undefined}
              onRestore={
                connection && !connection.read_only
                  ? () => openRestoreDialog(connection, ns.database)
                  : undefined
              }
              onImportSql={() =>
                openImportSqlDialog({
                  sessionId,
                  database: ns.database,
                  schema: ns.schema ?? null,
                  label: ns.schema ? `${ns.database}.${ns.schema}` : ns.database,
                })
              }
              onTruncateAll={() => {
                setTruncateTargetNamespace(ns);
                setTruncateModalOpen(true);
              }}
              canCreateTable={
                driverMeta.supportsSQL && supportsVisualDdl(driver) && !connection?.read_only
              }
              canDelete={!connection?.read_only}
              canExportSchema={driverMeta.supportsSQL && supportsVisualDdl(driver)}
              canBackup={canBackupDatabase}
              canImportSql={canBackupDatabase && driverMeta.supportsSQL && !connection?.read_only}
              canTruncateAll={
                canBackupDatabase &&
                TRUNCATE_ALL_DRIVERS.has(driver.toLowerCase()) &&
                !connection?.read_only
              }
              isDocument={isDocumentDatabase(driver)}
              isFavorite={isFavorite}
              isHidden={isHidden}
              onToggleFavorite={
                savedConnectionId
                  ? () => setFavoriteNamespace(savedConnectionId, isFavorite ? null : ns)
                  : undefined
              }
              onToggleHidden={
                savedConnectionId
                  ? () => setNamespaceHidden(savedConnectionId, ns, !isHidden)
                  : undefined
              }
            >
              <button
                type="button"
                role="treeitem"
                aria-expanded={isExpanded}
                className={cn(
                  'flex items-center gap-2 w-full px-2 py-1.5 rounded-md hover:bg-accent/10 transition-colors text-left',
                  isExpanded ? 'text-foreground' : 'text-muted-foreground',
                  isMotherDuck && 'pl-5',
                  isHidden && 'opacity-60'
                )}
                onClick={() => {
                  handleExpandNamespace(ns);
                  onDatabaseSelect?.(ns);
                }}
              >
                <span className="shrink-0">
                  {isExpanded ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                </span>
                <span
                  className={cn(
                    'shrink-0',
                    isExpanded ? 'text-accent' : 'text-muted-foreground/70'
                  )}
                >
                  {isMotherDuck ? <Layers size={14} /> : <Database size={14} />}
                </span>
                <span className="truncate">
                  {isMotherDuck && ns.schema
                    ? ns.schema
                    : ns.schema
                      ? `${ns.database}.${ns.schema}`
                      : ns.database}
                </span>
                {isFavorite && (
                  <Star
                    size={12}
                    className="ml-auto shrink-0 fill-current text-muted-foreground"
                    aria-label={t('dbtree.favorite')}
                  />
                )}
              </button>
            </DatabaseContextMenu>

            {isExpanded && (
              <div className="flex flex-col ml-2 pl-2 border-l border-border mt-0.5 space-y-0.5">
                <div className="px-2 mb-2 pb-1.5 border-b border-border/50">
                  <div className="relative">
                    <Search
                      size={12}
                      className="absolute left-2 top-1/2 -translate-y-1/2 text-muted-foreground z-10"
                    />
                    <Input
                      className="h-7 text-xs pl-7 bg-muted/50 border-transparent focus-visible:bg-background shadow-none"
                      placeholder={t('browser.searchPlaceholder', {
                        label: t(terminology.tablePluralLabel).toLowerCase(),
                      })}
                      value={searchValue}
                      onChange={e => setSearchValue(e.target.value)}
                      onClick={e => e.stopPropagation()}
                    />
                  </div>
                </div>

                {(() => {
                  const tables = collections.filter(
                    c => c.collection_type === 'Table' || c.collection_type === 'Collection'
                  );
                  if (tables.length === 0 && !collectionsLoading) return null;
                  return (
                    <div className="space-y-0.5">
                      <button
                        type="button"
                        className="flex items-center gap-1 px-2 py-0.5 text-xs text-muted-foreground hover:text-foreground w-full text-left"
                        onClick={() => toggleSection('tables')}
                      >
                        {expandedSections.has('tables') ? (
                          <ChevronDown size={12} />
                        ) : (
                          <ChevronRight size={12} />
                        )}
                        <Table size={12} />
                        <span>{t('dbtree.tables')}</span>
                        <span className="text-muted-foreground/60 ml-auto">{tables.length}</span>
                      </button>
                      {expandedSections.has('tables') &&
                        tables.map(col => {
                          const item = (
                            <TableContextMenu
                              key={col.name}
                              collection={col}
                              sessionId={sessionId}
                              connectionId={connection?.id}
                              driver={driver as Driver}
                              environment={connection?.environment || 'development'}
                              readOnly={connection?.read_only || false}
                              onRefresh={() => refreshCollections(col.namespace)}
                              onOpen={() => handleTableClick(col)}
                              onCompareWith={onCompareTable}
                              onSchemaDiff={onSchemaDiff}
                              onAiGenerate={onAiGenerateForTable}
                              onAiExplain={onAiExplainTable}
                              onNewQuery={onNewQueryForTable}
                            >
                              <button
                                type="button"
                                className="flex items-center gap-2 w-full px-2 py-1.5 rounded-md hover:bg-muted text-muted-foreground hover:text-foreground text-left group ml-5"
                                onClick={() => handleTableClick(col)}
                              >
                                <span className="shrink-0 group-hover:text-foreground/80 transition-colors">
                                  <Table size={13} />
                                </span>
                                <span className="truncate font-mono text-xs">{col.name}</span>
                                {hypertableNames.has(col.name) && <HypertableBadge />}
                              </button>
                            </TableContextMenu>
                          );
                          return isSearchModel ? (
                            <Suspense key={col.name} fallback={item}>
                              <SearchIndexTreeItem
                                indexName={col.name}
                                loadSchema={() =>
                                  schemaCache.getTableSchema(col.namespace, col.name)
                                }
                              >
                                {item}
                              </SearchIndexTreeItem>
                            </Suspense>
                          ) : (
                            item
                          );
                        })}
                    </div>
                  );
                })()}

                {/* Views Section */}
                {(() => {
                  const views = collections.filter(c => c.collection_type === 'View');
                  if (views.length === 0) return null;
                  return (
                    <div className="space-y-0.5 mt-2">
                      <button
                        type="button"
                        className="flex items-center gap-1 px-2 py-0.5 text-xs text-muted-foreground hover:text-foreground w-full text-left"
                        onClick={() => toggleSection('views')}
                      >
                        {expandedSections.has('views') ? (
                          <ChevronDown size={12} />
                        ) : (
                          <ChevronRight size={12} />
                        )}
                        <Eye size={12} />
                        <span>{t('dbtree.views')}</span>
                        <span className="text-muted-foreground/60 ml-auto">{views.length}</span>
                      </button>
                      {expandedSections.has('views') &&
                        views.map(col => (
                          <TableContextMenu
                            key={col.name}
                            collection={col}
                            sessionId={sessionId}
                            connectionId={connection?.id}
                            driver={driver as Driver}
                            environment={connection?.environment || 'development'}
                            readOnly={connection?.read_only || false}
                            onRefresh={() => refreshCollections(col.namespace)}
                            onOpen={() => handleTableClick(col)}
                            onCompareWith={onCompareTable}
                            onSchemaDiff={onSchemaDiff}
                            onAiGenerate={onAiGenerateForTable}
                            onAiExplain={onAiExplainTable}
                            onNewQuery={onNewQueryForTable}
                          >
                            <button
                              type="button"
                              className="flex items-center gap-2 w-full px-2 py-1.5 rounded-md hover:bg-muted text-muted-foreground hover:text-foreground text-left group ml-5"
                              onClick={() => handleTableClick(col)}
                            >
                              <span className="shrink-0 group-hover:text-foreground/80 transition-colors">
                                <Eye size={13} />
                              </span>
                              <span className="truncate font-mono text-xs">{col.name}</span>
                            </button>
                          </TableContextMenu>
                        ))}
                    </div>
                  );
                })()}

                {/* Materialized Views Section (PostgreSQL) */}
                {(() => {
                  const matViews = collections.filter(
                    c => c.collection_type === 'MaterializedView'
                  );
                  if (matViews.length === 0) return null;
                  return (
                    <div className="space-y-0.5 mt-2">
                      <button
                        type="button"
                        className="flex items-center gap-1 px-2 py-0.5 text-xs text-muted-foreground hover:text-foreground w-full text-left"
                        onClick={() => toggleSection('materializedViews')}
                      >
                        {expandedSections.has('materializedViews') ? (
                          <ChevronDown size={12} />
                        ) : (
                          <ChevronRight size={12} />
                        )}
                        <Layers size={12} />
                        <span>{t('dbtree.materializedViews')}</span>
                        <span className="text-muted-foreground/60 ml-auto">{matViews.length}</span>
                      </button>
                      {expandedSections.has('materializedViews') &&
                        matViews.map(col => (
                          <TableContextMenu
                            key={col.name}
                            collection={col}
                            sessionId={sessionId}
                            connectionId={connection?.id}
                            driver={driver as Driver}
                            environment={connection?.environment || 'development'}
                            readOnly={connection?.read_only || false}
                            onRefresh={() => refreshCollections(col.namespace)}
                            onOpen={() => handleTableClick(col)}
                            onCompareWith={onCompareTable}
                            onSchemaDiff={onSchemaDiff}
                            onAiGenerate={onAiGenerateForTable}
                            onAiExplain={onAiExplainTable}
                            onNewQuery={onNewQueryForTable}
                          >
                            <button
                              type="button"
                              className="flex items-center gap-2 w-full px-2 py-1.5 rounded-md hover:bg-muted text-muted-foreground hover:text-foreground text-left group ml-5"
                              onClick={() => handleTableClick(col)}
                            >
                              <span className="shrink-0 group-hover:text-foreground/80 transition-colors">
                                <Layers size={13} />
                              </span>
                              <span className="truncate font-mono text-xs">{col.name}</span>
                            </button>
                          </TableContextMenu>
                        ))}
                    </div>
                  );
                })()}

                {/* Functions Section */}
                {schemaObjectCapabilities.functions &&
                  (() => {
                    const functions = routines.filter(r => r.routine_type === 'Function');
                    if (functions.length === 0 && !routinesLoading && !onCreateRoutine) return null;
                    return (
                      <div className="space-y-0.5 mt-2">
                        <div className="flex items-center">
                          <button
                            type="button"
                            className="flex items-center gap-1 px-2 py-0.5 text-xs text-muted-foreground hover:text-foreground flex-1 text-left"
                            onClick={() => toggleSection('functions')}
                          >
                            {expandedSections.has('functions') ? (
                              <ChevronDown size={12} />
                            ) : (
                              <ChevronRight size={12} />
                            )}
                            <FunctionSquare size={12} />
                            <span>{t('dbtree.functions')}</span>
                            <span className="text-muted-foreground/60 ml-auto">
                              {functions.length}
                            </span>
                          </button>
                          {onCreateRoutine && expandedNamespace && (
                            <button
                              type="button"
                              className="p-0.5 text-muted-foreground/60 hover:text-foreground mr-1"
                              title={t('routineManager.createFunction')}
                              onClick={() => onCreateRoutine('Function', expandedNamespace)}
                            >
                              <Plus size={12} />
                            </button>
                          )}
                        </div>
                        {expandedSections.has('functions') &&
                          functions.map(routine => (
                            <RoutineContextMenu
                              key={`${routine.name}-${routine.arguments}`}
                              routine={routine}
                              sessionId={sessionId}
                              environment={connection?.environment || 'development'}
                              readOnly={connection?.read_only || false}
                              onViewSource={r =>
                                expandedNamespace && onOpenRoutineSource?.(r, expandedNamespace)
                              }
                              onDrop={() => expandedNamespace && refreshRoutines(expandedNamespace)}
                            >
                              <button
                                type="button"
                                className="flex items-center gap-2 w-full px-2 py-1.5 rounded-md text-muted-foreground hover:bg-muted hover:text-foreground text-left group ml-5 cursor-pointer"
                                title={`${routine.name}(${routine.arguments})${routine.return_type ? ` → ${routine.return_type}` : ''}`}
                                onClick={() =>
                                  expandedNamespace &&
                                  onOpenRoutineSource?.(routine, expandedNamespace)
                                }
                              >
                                <span className="shrink-0 group-hover:text-foreground/80 transition-colors">
                                  <FunctionSquare size={13} />
                                </span>
                                <span className="truncate font-mono text-xs">{routine.name}</span>
                                {routine.language && (
                                  <span className="text-[10px] text-muted-foreground/60 ml-auto">
                                    {routine.language}
                                  </span>
                                )}
                              </button>
                            </RoutineContextMenu>
                          ))}
                      </div>
                    );
                  })()}

                {/* Procedures Section */}
                {schemaObjectCapabilities.procedures &&
                  (() => {
                    const procedures = routines.filter(r => r.routine_type === 'Procedure');
                    if (procedures.length === 0 && !routinesLoading && !onCreateRoutine)
                      return null;
                    return (
                      <div className="space-y-0.5 mt-2">
                        <div className="flex items-center">
                          <button
                            type="button"
                            className="flex items-center gap-1 px-2 py-0.5 text-xs text-muted-foreground hover:text-foreground flex-1 text-left"
                            onClick={() => toggleSection('procedures')}
                          >
                            {expandedSections.has('procedures') ? (
                              <ChevronDown size={12} />
                            ) : (
                              <ChevronRight size={12} />
                            )}
                            <PlayCircle size={12} />
                            <span>{t('dbtree.procedures')}</span>
                            <span className="text-muted-foreground/60 ml-auto">
                              {procedures.length}
                            </span>
                          </button>
                          {onCreateRoutine && expandedNamespace && (
                            <button
                              type="button"
                              className="p-0.5 text-muted-foreground/60 hover:text-foreground mr-1"
                              title={t('routineManager.createProcedure')}
                              onClick={() => onCreateRoutine('Procedure', expandedNamespace)}
                            >
                              <Plus size={12} />
                            </button>
                          )}
                        </div>
                        {expandedSections.has('procedures') &&
                          procedures.map(routine => (
                            <RoutineContextMenu
                              key={`${routine.name}-${routine.arguments}`}
                              routine={routine}
                              sessionId={sessionId}
                              environment={connection?.environment || 'development'}
                              readOnly={connection?.read_only || false}
                              onViewSource={r =>
                                expandedNamespace && onOpenRoutineSource?.(r, expandedNamespace)
                              }
                              onDrop={() => expandedNamespace && refreshRoutines(expandedNamespace)}
                            >
                              <button
                                type="button"
                                className="flex items-center gap-2 w-full px-2 py-1.5 rounded-md text-muted-foreground hover:bg-muted hover:text-foreground text-left group ml-5 cursor-pointer"
                                title={`${routine.name}(${routine.arguments})`}
                                onClick={() =>
                                  expandedNamespace &&
                                  onOpenRoutineSource?.(routine, expandedNamespace)
                                }
                              >
                                <span className="shrink-0 group-hover:text-foreground/80 transition-colors">
                                  <PlayCircle size={13} />
                                </span>
                                <span className="truncate font-mono text-xs">{routine.name}</span>
                                {routine.language && (
                                  <span className="text-[10px] text-muted-foreground/60 ml-auto">
                                    {routine.language}
                                  </span>
                                )}
                              </button>
                            </RoutineContextMenu>
                          ))}
                      </div>
                    );
                  })()}

                {/* Triggers Section */}
                {schemaObjectCapabilities.triggers &&
                  (() => {
                    if (triggers.length === 0 && !triggersLoading && !onCreateTrigger) return null;
                    return (
                      <div className="space-y-0.5 mt-2">
                        <div className="flex items-center">
                          <button
                            type="button"
                            className="flex items-center gap-1 px-2 py-0.5 text-xs text-muted-foreground hover:text-foreground flex-1 text-left"
                            onClick={() => toggleSection('triggers')}
                          >
                            {expandedSections.has('triggers') ? (
                              <ChevronDown size={12} />
                            ) : (
                              <ChevronRight size={12} />
                            )}
                            <Zap size={12} />
                            <span>{t('dbtree.triggers')}</span>
                            <span className="text-muted-foreground/60 ml-auto">
                              {triggers.length}
                            </span>
                          </button>
                          {onCreateTrigger && expandedNamespace && (
                            <button
                              type="button"
                              className="p-0.5 text-muted-foreground/60 hover:text-foreground mr-1"
                              title={t('triggerManager.createTrigger')}
                              onClick={() => onCreateTrigger(expandedNamespace)}
                            >
                              <Plus size={12} />
                            </button>
                          )}
                        </div>
                        {expandedSections.has('triggers') &&
                          triggers.map(trigger => (
                            <TriggerContextMenu
                              key={trigger.name}
                              trigger={trigger}
                              sessionId={connectionId}
                              environment={connection?.environment || 'development'}
                              readOnly={connection?.read_only || false}
                              supportsToggle={!isMySqlFamily(driver) && driver !== 'sqlite'}
                              onViewSource={trig =>
                                expandedNamespace && onOpenTriggerSource?.(trig, expandedNamespace)
                              }
                              onDrop={() => expandedNamespace && refreshTriggers(expandedNamespace)}
                              onToggle={() =>
                                expandedNamespace && refreshTriggers(expandedNamespace)
                              }
                            >
                              <button
                                type="button"
                                className="flex items-center gap-2 w-full px-2 py-1.5 rounded-md hover:bg-accent/50 text-muted-foreground text-left group ml-5"
                                title={`${trigger.timing} ${trigger.events.join(' | ')} ON ${trigger.table_name}`}
                                onClick={() =>
                                  expandedNamespace &&
                                  onOpenTriggerSource?.(trigger, expandedNamespace)
                                }
                              >
                                <span className="shrink-0">
                                  <Zap size={13} className={cn(!trigger.enabled && 'opacity-40')} />
                                </span>
                                <span className="truncate font-mono text-xs">{trigger.name}</span>
                                <span className="text-[10px] text-muted-foreground/60 ml-auto">
                                  {trigger.table_name}
                                </span>
                              </button>
                            </TriggerContextMenu>
                          ))}
                      </div>
                    );
                  })()}

                {/* Events Section (MySQL only) */}
                {schemaObjectCapabilities.events &&
                  (() => {
                    if (dbEvents.length === 0 && !onCreateEvent) return null;
                    return (
                      <div className="space-y-0.5 mt-2">
                        <div className="flex items-center">
                          <button
                            type="button"
                            className="flex items-center gap-1 px-2 py-0.5 text-xs text-muted-foreground hover:text-foreground flex-1 text-left"
                            onClick={() => toggleSection('events')}
                          >
                            {expandedSections.has('events') ? (
                              <ChevronDown size={12} />
                            ) : (
                              <ChevronRight size={12} />
                            )}
                            <Calendar size={12} />
                            <span>{t('dbtree.events')}</span>
                            <span className="text-muted-foreground/60 ml-auto">
                              {dbEvents.length}
                            </span>
                          </button>
                          {onCreateEvent && expandedNamespace && (
                            <button
                              type="button"
                              className="p-0.5 text-muted-foreground/60 hover:text-foreground mr-1"
                              title={t('eventManager.createEvent')}
                              onClick={() => onCreateEvent(expandedNamespace)}
                            >
                              <Plus size={12} />
                            </button>
                          )}
                        </div>
                        {expandedSections.has('events') &&
                          dbEvents.map(evt => (
                            <EventContextMenu
                              key={evt.name}
                              event={evt}
                              sessionId={connectionId}
                              environment={connection?.environment || 'development'}
                              readOnly={connection?.read_only || false}
                              onViewSource={e =>
                                expandedNamespace && onOpenEventSource?.(e, expandedNamespace)
                              }
                              onDrop={() => expandedNamespace && refreshTriggers(expandedNamespace)}
                            >
                              <button
                                type="button"
                                className="flex items-center gap-2 w-full px-2 py-1.5 rounded-md hover:bg-accent/50 text-muted-foreground text-left group ml-5"
                                title={`${evt.event_type}${evt.interval_value ? ` every ${evt.interval_value} ${evt.interval_field}` : ''}`}
                                onClick={() =>
                                  expandedNamespace && onOpenEventSource?.(evt, expandedNamespace)
                                }
                              >
                                <span className="shrink-0">
                                  <Calendar size={13} />
                                </span>
                                <span className="truncate font-mono text-xs">{evt.name}</span>
                                <span
                                  className={cn(
                                    'text-[10px] ml-auto',
                                    evt.status === 'Enabled'
                                      ? 'text-emerald-600'
                                      : 'text-muted-foreground/60'
                                  )}
                                >
                                  {evt.status === 'Enabled' ? '' : evt.status}
                                </span>
                              </button>
                            </EventContextMenu>
                          ))}
                      </div>
                    );
                  })()}

                {/* Sequences Section (MariaDB only) */}
                {schemaObjectCapabilities.sequences &&
                  (() => {
                    if (sequences.length === 0) return null;
                    return (
                      <div className="space-y-0.5 mt-2">
                        <div className="flex items-center">
                          <button
                            type="button"
                            className="flex items-center gap-1 px-2 py-0.5 text-xs text-muted-foreground hover:text-foreground flex-1 text-left"
                            onClick={() => toggleSection('sequences')}
                          >
                            {expandedSections.has('sequences') ? (
                              <ChevronDown size={12} />
                            ) : (
                              <ChevronRight size={12} />
                            )}
                            <Hash size={12} />
                            <span>{t('dbtree.sequences')}</span>
                            <span className="text-muted-foreground/60 ml-auto">
                              {sequences.length}
                            </span>
                          </button>
                        </div>
                        {expandedSections.has('sequences') &&
                          sequences.map(seq => (
                            <SequenceContextMenu
                              key={seq.name}
                              sequence={seq}
                              sessionId={connectionId}
                              environment={connection?.environment || 'development'}
                              readOnly={connection?.read_only || false}
                              onViewSource={s =>
                                expandedNamespace && onOpenSequenceSource?.(s, expandedNamespace)
                              }
                              onDrop={() =>
                                expandedNamespace && refreshSequences(expandedNamespace)
                              }
                            >
                              <button
                                type="button"
                                className="flex items-center gap-2 w-full px-2 py-1.5 rounded-md hover:bg-accent/50 text-muted-foreground text-left group ml-5"
                                title={`${seq.data_type} — start: ${seq.start_value}, increment: ${seq.increment}`}
                                onClick={() =>
                                  expandedNamespace &&
                                  onOpenSequenceSource?.(seq, expandedNamespace)
                                }
                              >
                                <span className="shrink-0">
                                  <Hash size={13} />
                                </span>
                                <span className="truncate font-mono text-xs">{seq.name}</span>
                                <span className="text-[10px] text-muted-foreground/60 ml-auto">
                                  {seq.data_type}
                                </span>
                              </button>
                            </SequenceContextMenu>
                          ))}
                      </div>
                    );
                  })()}

                {/* Load More for collections */}
                {canLoadMore && !collectionsLoading && (
                  <Button
                    variant="ghost"
                    size="sm"
                    className="h-7 justify-start px-2 text-xs text-muted-foreground hover:text-foreground w-full"
                    onClick={handleLoadMore}
                  >
                    {t('dbtree.loadMore')} ({collectionsTotal - collections.length})
                  </Button>
                )}

                {/* Empty state */}
                {collections.length === 0 &&
                  routines.length === 0 &&
                  triggers.length === 0 &&
                  dbEvents.length === 0 &&
                  sequences.length === 0 &&
                  !collectionsLoading &&
                  !routinesLoading &&
                  !triggersLoading &&
                  !sequencesLoading && (
                    <div className="px-2 py-1 text-xs text-muted-foreground italic">
                      {search ? t('common.noResults') : t('common.noResults')}
                    </div>
                  )}
              </div>
            )}
          </div>
        );
      })}

      {createTableNamespace && (
        <CreateTableModal
          isOpen={createTableOpen}
          onClose={() => {
            setCreateTableOpen(false);
            setCreateTableNamespace(null);
          }}
          sessionId={sessionId}
          namespace={createTableNamespace}
          driver={driver as Driver}
          onTableCreated={tableName => {
            if (!createTableNamespace) return;
            // Invalidate cache before refresh
            schemaCache.invalidateCollections(createTableNamespace);
            refreshCollections(createTableNamespace);
            if (tableName) {
              emitTableChange({
                type: 'create',
                namespace: createTableNamespace,
                tableName,
              });
            }
          }}
        />
      )}

      {deleteTargetNamespace && (
        <DeleteDatabaseModal
          isOpen={deleteModalOpen}
          onClose={() => {
            setDeleteModalOpen(false);
            setDeleteTargetNamespace(null);
          }}
          sessionId={sessionId}
          namespace={deleteTargetNamespace}
          environment={connection?.environment || 'development'}
          onDeleted={() => {
            schemaCache.invalidateNamespaces();
            loadNamespaces();
            // Clear expanded state if we deleted the expanded namespace
            if (expandedNs && getNsKey(deleteTargetNamespace) === expandedNs) {
              setExpandedNs(null);
              setExpandedNamespace(null);
              setCollections([]);
              setCollectionsTotal(0);
            }
          }}
        />
      )}

      {truncateTargetNamespace && (
        <DangerConfirmDialog
          open={truncateModalOpen}
          onOpenChange={open => {
            setTruncateModalOpen(open);
            if (!open) setTruncateTargetNamespace(null);
          }}
          title={t(
            isDocumentDatabase(driver) ? 'truncateAll.menuItemDocument' : 'truncateAll.menuItem'
          )}
          description={t(
            isDocumentDatabase(driver)
              ? 'truncateAll.descriptionDocument'
              : 'truncateAll.description',
            { name: truncateTargetNamespace.schema || truncateTargetNamespace.database }
          )}
          confirmationLabel={truncateTargetNamespace.schema || truncateTargetNamespace.database}
          confirmLabel={t('truncateAll.confirm')}
          loading={truncateLoading}
          onConfirm={async () => {
            const target = truncateTargetNamespace;
            setTruncateLoading(true);
            try {
              const result = await truncateAll(sessionId, target.database, target.schema, true);
              if (result.success) {
                toast.success(
                  t('truncateAll.success', { count: result.result?.truncated_tables.length ?? 0 })
                );
                setTruncateModalOpen(false);
                setTruncateTargetNamespace(null);
                if (expandedNamespace && getNsKey(expandedNamespace) === getNsKey(target)) {
                  refreshCollections(target);
                }
              } else {
                toast.error(result.error || t('truncateAll.failed'));
              }
            } catch (err) {
              toast.error(err instanceof Error ? err.message : String(err));
            } finally {
              setTruncateLoading(false);
            }
          }}
        />
      )}

      {schemaExportNamespace && (
        <SchemaExportDialog
          open={schemaExportOpen}
          onOpenChange={open => {
            setSchemaExportOpen(open);
            if (!open) setSchemaExportNamespace(null);
          }}
          sessionId={sessionId}
          namespace={schemaExportNamespace}
          supportsRoutines={schemaObjectCapabilities.routines}
          supportsTriggers={schemaObjectCapabilities.triggers}
          supportsEvents={schemaObjectCapabilities.events}
          supportsSequences={schemaObjectCapabilities.sequences}
        />
      )}
    </div>
  );
}
