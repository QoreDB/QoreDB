// SPDX-License-Identifier: Apache-2.0

import {
  AlertCircle,
  Calendar,
  ChevronRight,
  Code2,
  Columns3,
  Database,
  Download,
  Eraser,
  Eye,
  FileCode,
  FunctionSquare,
  HardDrive,
  Hash,
  List,
  Loader2,
  type LucideIcon,
  PlayCircle,
  Plus,
  Search,
  Shield,
  ShieldAlert,
  Table,
  TerminalSquare,
  Trash2,
  X,
  Zap,
} from 'lucide-react';
import {
  lazy,
  type ReactNode,
  Suspense,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { useTranslation } from 'react-i18next';
import { LuaScriptModal } from '@/components/Editor/LuaScriptModal';
import { RedisEditorModal, type RedisEditorMode } from '@/components/Editor/RedisEditorModal';
import { DangerConfirmDialog } from '@/components/Guard/DangerConfirmDialog';

// ERDiagram pulls in heavy graph-rendering dependencies (D3 / GoJS / etc.).
// Lazy-loaded so the chunk is only fetched when the user actually opens
// the schema-overview tab rather than every database browser.
const ERDiagram = lazy(() =>
  import('@/components/Schema/ERDiagram').then(m => ({ default: m.ERDiagram }))
);

import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { invalidateCollectionsCache, invalidateTableSchemaCache } from '@/hooks/useSchemaCache';
import {
  type DriverSchemaObjectCapabilities,
  type DriverTerminology,
  getSchemaObjectCapabilities,
  getTerminology,
  isDocumentDatabase,
  isMySqlFamily,
} from '@/lib/connection/driverCapabilities';
import { buildDropTableSQL, buildTruncateTableSQL } from '@/lib/ddl';
import { supportsVisualDdl } from '@/lib/ddl/typeDefinitions';
import { errorText } from '@/lib/errorText';
import { emitTableChange, onTableChange } from '@/lib/events/tableEvents';
import { notify } from '@/lib/notify';
import {
  getNamespaceTableVisits,
  removeTableVisit,
  type TableVisitInsight,
} from '@/lib/tableInsights';
import { cn } from '@/lib/utils';
import {
  DRIVER_ICONS,
  DRIVER_LABELS,
  type Driver,
  type DriverMetadata,
  getDriverMetadata,
  isKeyValueDriver,
} from '../../lib/connection/drivers';
import {
  type Collection,
  type DatabaseEvent,
  type Environment,
  executeQuery,
  listCollections,
  listEvents,
  listRoutines,
  listSequences,
  listTriggers,
  type Namespace,
  type RelationFilter,
  type Routine,
  type Sequence,
  type Trigger,
} from '../../lib/tauri';
import { SchemaExportDialog } from '../Export/SchemaExportDialog';
import { CreateTableModal } from '../Table/CreateTableModal';
import { EventContextMenu } from '../Tree/EventContextMenu';
import { RoutineContextMenu } from '../Tree/RoutineContextMenu';
import { SequenceContextMenu } from '../Tree/SequenceContextMenu';
import { TriggerContextMenu } from '../Tree/TriggerContextMenu';
import { ContentBreadcrumb } from './ContentBreadcrumb';
import { StatCard } from './StatCard';

const OVERVIEW_COLLECTION_LIMIT = 10;
const TABLES_PAGE_SIZE = 20;
const TAB_BUTTON_CLASS_NAME = 'px-3 py-1.5 text-sm font-medium rounded-md transition-colors';
const LIST_SURFACE_CLASS_NAME =
  'border border-border rounded-md divide-y divide-border flex-1 overflow-auto relative min-h-50';
const SECTION_HEADER_CLASS_NAME = 'p-3 bg-muted/30';

export type DatabaseBrowserTab =
  | 'overview'
  | 'tables'
  | 'routines'
  | 'triggers'
  | 'sequences'
  | 'schema';

interface DatabaseBrowserProps {
  sessionId: string;
  namespace: Namespace;
  driver: Driver;
  environment?: Environment;
  readOnly?: boolean;
  connectionName?: string;
  connectionId?: string;
  onTableSelect: (namespace: Namespace, tableName: string, relationFilter?: RelationFilter) => void;
  onOpenTableTab?: (namespace: Namespace, tableName: string, tab: 'data' | 'structure') => void;
  onOpenTableQuery?: (namespace: Namespace, tableName: string) => void;
  schemaRefreshTrigger?: number;
  onSchemaChange?: () => void;
  onOpenQueryTab?: (namespace: Namespace) => void;
  onOpenFulltextSearch?: () => void;
  onOpenRoutineSource?: (routine: Routine, namespace: Namespace) => void;
  onCreateRoutine?: (routineType: 'Function' | 'Procedure', namespace: Namespace) => void;
  onOpenTriggerSource?: (trigger: Trigger, namespace: Namespace) => void;
  onCreateTrigger?: (namespace: Namespace) => void;
  onOpenEventSource?: (event: DatabaseEvent, namespace: Namespace) => void;
  onCreateEvent?: (namespace: Namespace) => void;
  onOpenSequenceSource?: (sequence: Sequence, namespace: Namespace) => void;
  onClose: () => void;
  initialTab?: DatabaseBrowserTab;
  onActiveTabChange?: (tab: DatabaseBrowserTab) => void;
}

interface DatabaseStats {
  sizeFormatted?: string;
  tableCount: number;
  indexCount?: number;
}

interface OverviewPreviewItem {
  name: string;
  collectionType?: Collection['collection_type'];
  lastVisitedAt?: number;
  recent: boolean;
}

interface BrowserTabDefinition {
  id: DatabaseBrowserTab;
  icon: LucideIcon;
  label: string;
}

interface PendingTableDangerAction {
  action: 'drop' | 'truncate';
  collection: Collection;
}

interface UseDatabaseBrowserDataArgs {
  activeTab: DatabaseBrowserTab;
  driverMeta: DriverMetadata;
  namespace: Namespace;
  schemaObjectCapabilities: DriverSchemaObjectCapabilities;
  search: string;
  sessionId: string;
}

const EMPTY_DATABASE_STATS: DatabaseStats = {
  tableCount: 0,
};

function formatBytes(bytes: number): string {
  if (!bytes || bytes < 1024) return `${bytes || 0} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

function parseFloatValue(value: unknown): number | undefined {
  if (typeof value === 'number' && Number.isFinite(value)) {
    return value;
  }

  const parsed = Number.parseFloat(String(value));
  return Number.isFinite(parsed) ? parsed : undefined;
}

function parseIntegerValue(value: unknown): number | undefined {
  const parsed = parseFloatValue(value);
  return parsed === undefined ? undefined : Math.trunc(parsed);
}

function isSameNamespace(a: Namespace, b: Namespace): boolean {
  return a.database === b.database && (a.schema ?? '') === (b.schema ?? '');
}

function isViewCollection(collectionType?: Collection['collection_type']): boolean {
  return collectionType === 'View';
}

function getCollectionFetchOptions(activeTab: DatabaseBrowserTab, page: number, search: string) {
  const isOverview = activeTab === 'overview';

  return {
    isOverview,
    page: isOverview ? 1 : page,
    limit: isOverview ? OVERVIEW_COLLECTION_LIMIT : TABLES_PAGE_SIZE,
    search: isOverview ? undefined : search || undefined,
  };
}

function buildOverviewPreviewItems(
  collections: Collection[],
  tableVisits: TableVisitInsight[]
): OverviewPreviewItem[] {
  if (tableVisits.length === 0) {
    return collections.slice(0, OVERVIEW_COLLECTION_LIMIT).map(collection => ({
      name: collection.name,
      collectionType: collection.collection_type,
      recent: false,
    }));
  }

  const collectionTypesByName = new Map(
    collections.map(collection => [collection.name, collection.collection_type] as const)
  );

  return tableVisits.map(visit => ({
    name: visit.tableName,
    collectionType: collectionTypesByName.get(visit.tableName),
    lastVisitedAt: visit.lastVisitedAt,
    recent: true,
  }));
}

async function executeSingleValueQuery(sessionId: string, query: string): Promise<unknown> {
  const result = await executeQuery(sessionId, query);
  return result.success ? result.result?.rows[0]?.values[0] : undefined;
}

async function getQueryValue(
  sessionId: string,
  query: string,
  label: string
): Promise<unknown | undefined> {
  try {
    return await executeSingleValueQuery(sessionId, query);
  } catch (err) {
    console.error(`[DatabaseBrowser] ${label} query error:`, err);
    return undefined;
  }
}

async function loadDatabaseStats({
  driverMeta,
  includeSqlStats,
  namespace,
  sessionId,
  tableCount,
}: {
  driverMeta: DriverMetadata;
  includeSqlStats: boolean;
  namespace: Namespace;
  sessionId: string;
  tableCount: number;
}): Promise<DatabaseStats> {
  const nextStats: DatabaseStats = {
    tableCount,
  };

  if (!includeSqlStats) {
    return nextStats;
  }

  const schemaOrDatabase = namespace.schema || namespace.database;
  const { databaseSizeQuery, indexCountQuery } = driverMeta.queries;

  const [sizeValue, indexCountValue] = await Promise.all([
    databaseSizeQuery
      ? getQueryValue(sessionId, databaseSizeQuery(schemaOrDatabase), 'Size')
      : Promise.resolve(undefined),
    indexCountQuery
      ? getQueryValue(sessionId, indexCountQuery(schemaOrDatabase), 'Index count')
      : Promise.resolve(undefined),
  ]);

  if (typeof sizeValue === 'string') {
    nextStats.sizeFormatted = sizeValue;
  } else {
    const sizeBytes = parseFloatValue(sizeValue);
    if (sizeBytes !== undefined && sizeBytes > 0) {
      nextStats.sizeFormatted = formatBytes(sizeBytes);
    }
  }

  const parsedIndexCount = parseIntegerValue(indexCountValue);
  if (parsedIndexCount !== undefined) {
    nextStats.indexCount = parsedIndexCount;
  }

  return nextStats;
}

function useDatabaseBrowserData({
  activeTab,
  driverMeta,
  namespace,
  schemaObjectCapabilities,
  search,
  sessionId,
}: UseDatabaseBrowserDataArgs) {
  const [stats, setStats] = useState<DatabaseStats>(EMPTY_DATABASE_STATS);
  const [collections, setCollections] = useState<Collection[]>([]);
  const [routines, setRoutines] = useState<Routine[]>([]);
  const [routinesLoading, setRoutinesLoading] = useState(false);
  const [triggers, setTriggers] = useState<Trigger[]>([]);
  const [triggersLoading, setTriggersLoading] = useState(false);
  const [dbEvents, setDbEvents] = useState<DatabaseEvent[]>([]);
  const [sequences, setSequences] = useState<Sequence[]>([]);
  const [sequencesLoading, setSequencesLoading] = useState(false);
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [totalCount, setTotalCount] = useState(0);
  const [collectionPage, setCollectionPage] = useState(1);
  const collectionRequestId = useRef(0);
  const loadingMoreInFlight = useRef(false);

  const loadRoutines = useCallback(async () => {
    if (!schemaObjectCapabilities.routines) {
      setRoutines([]);
      setRoutinesLoading(false);
      return;
    }

    setRoutinesLoading(true);
    try {
      const result = await listRoutines(sessionId, namespace);
      if (result.success && result.data) {
        setRoutines(result.data.routines);
      }
    } catch (err) {
      console.error('Failed to load routines:', err);
    } finally {
      setRoutinesLoading(false);
    }
  }, [namespace, schemaObjectCapabilities.routines, sessionId]);

  const loadTriggers = useCallback(async () => {
    if (!schemaObjectCapabilities.triggers && !schemaObjectCapabilities.events) {
      setTriggers([]);
      setDbEvents([]);
      setTriggersLoading(false);
      return;
    }

    setTriggersLoading(true);
    try {
      const [triggerResult, eventsResult] = await Promise.all([
        schemaObjectCapabilities.triggers
          ? listTriggers(sessionId, namespace)
          : Promise.resolve(null),
        schemaObjectCapabilities.events ? listEvents(sessionId, namespace) : Promise.resolve(null),
      ]);

      if (!schemaObjectCapabilities.triggers) {
        setTriggers([]);
      } else if (triggerResult?.success && triggerResult.data) {
        setTriggers(triggerResult.data.triggers);
      }

      if (!schemaObjectCapabilities.events) {
        setDbEvents([]);
      } else if (eventsResult?.success && eventsResult.data) {
        setDbEvents(eventsResult.data.events);
      }
    } catch (err) {
      console.error('Failed to load triggers/events:', err);
    } finally {
      setTriggersLoading(false);
    }
  }, [namespace, schemaObjectCapabilities.events, schemaObjectCapabilities.triggers, sessionId]);

  const loadSequences = useCallback(async () => {
    if (!schemaObjectCapabilities.sequences) {
      setSequences([]);
      setSequencesLoading(false);
      return;
    }

    setSequencesLoading(true);
    try {
      const result = await listSequences(sessionId, namespace);
      if (result.success && result.data) {
        setSequences(result.data.sequences);
      }
    } catch (err) {
      console.error('Failed to load sequences:', err);
    } finally {
      setSequencesLoading(false);
    }
  }, [namespace, schemaObjectCapabilities.sequences, sessionId]);

  const loadCollectionsAndStats = useCallback(
    async (requestedPage = 1, append = false) => {
      const requestId = ++collectionRequestId.current;
      if (append) {
        setLoadingMore(true);
      } else {
        setLoading(true);
      }
      setError(null);

      try {
        const fetchOptions = getCollectionFetchOptions(activeTab, requestedPage, search);
        const collectionsResult = await listCollections(
          sessionId,
          namespace,
          fetchOptions.search,
          fetchOptions.page,
          fetchOptions.limit
        );

        if (requestId !== collectionRequestId.current) return;

        if (collectionsResult.success && collectionsResult.data) {
          setCollections(previous => {
            if (!append) return collectionsResult.data?.collections ?? [];

            const byName = new Map(previous.map(collection => [collection.name, collection]));
            for (const collection of collectionsResult.data?.collections ?? []) {
              byName.set(collection.name, collection);
            }
            return Array.from(byName.values());
          });
          setTotalCount(collectionsResult.data.total_count);
          setCollectionPage(fetchOptions.page);
        }

        const nextStats = await loadDatabaseStats({
          driverMeta,
          includeSqlStats: driverMeta.supportsSQL && fetchOptions.isOverview,
          namespace,
          sessionId,
          tableCount: collectionsResult.data?.total_count ?? 0,
        });

        if (requestId === collectionRequestId.current) {
          setStats(nextStats);
        }
      } catch (err) {
        if (requestId === collectionRequestId.current) {
          setError(errorText(err, 'Failed to load database info'));
        }
      } finally {
        if (requestId === collectionRequestId.current) {
          setLoading(false);
          setLoadingMore(false);
        }
      }
    },
    [activeTab, driverMeta, namespace, search, sessionId]
  );

  const loadMoreCollections = useCallback(async () => {
    if (
      activeTab !== 'tables' ||
      loading ||
      loadingMore ||
      loadingMoreInFlight.current ||
      collections.length >= totalCount
    ) {
      return;
    }

    loadingMoreInFlight.current = true;
    try {
      await loadCollectionsAndStats(collectionPage + 1, true);
    } finally {
      loadingMoreInFlight.current = false;
    }
  }, [
    activeTab,
    collectionPage,
    collections.length,
    loadCollectionsAndStats,
    loading,
    loadingMore,
    totalCount,
  ]);

  const refreshData = useCallback(async () => {
    switch (activeTab) {
      case 'schema':
        setLoading(false);
        return;
      case 'routines':
        setLoading(false);
        await loadRoutines();
        return;
      case 'triggers':
        setLoading(false);
        await loadTriggers();
        return;
      case 'sequences':
        setLoading(false);
        await loadSequences();
        return;
      default:
        await loadCollectionsAndStats();
    }
  }, [activeTab, loadCollectionsAndStats, loadRoutines, loadSequences, loadTriggers]);

  return {
    collections,
    dbEvents,
    error,
    loading,
    loadingMore,
    loadMoreCollections,
    refreshData,
    routines,
    routinesLoading,
    sequences,
    sequencesLoading,
    stats,
    totalCount,
    triggers,
    triggersLoading,
    loadRoutines,
    loadSequences,
    loadTriggers,
  };
}

export function DatabaseBrowser({
  sessionId,
  namespace,
  driver,
  environment = 'development',
  readOnly = false,
  connectionName,
  connectionId,
  onTableSelect,
  onOpenTableTab,
  onOpenTableQuery,
  schemaRefreshTrigger,
  onSchemaChange,
  onOpenQueryTab,
  onOpenFulltextSearch,
  onOpenRoutineSource,
  onCreateRoutine,
  onOpenTriggerSource,
  onCreateTrigger,
  onOpenEventSource,
  onCreateEvent,
  onOpenSequenceSource,
  onClose,
  initialTab,
  onActiveTabChange,
}: DatabaseBrowserProps) {
  const { t } = useTranslation();
  const terminology = getTerminology(driver);
  const driverMeta = getDriverMetadata(driver);
  const schemaObjectCapabilities = getSchemaObjectCapabilities(driver);

  const stableNamespace = useMemo<Namespace>(
    () => ({
      database: namespace.database,
      schema: namespace.schema,
    }),
    [namespace.database, namespace.schema]
  );

  const [activeTab, setActiveTab] = useState<DatabaseBrowserTab>(initialTab ?? 'overview');
  const [createTableOpen, setCreateTableOpen] = useState(false);
  const [redisEditorMode, setRedisEditorMode] = useState<RedisEditorMode | null>(null);
  const [luaModalOpen, setLuaModalOpen] = useState(false);
  const [schemaExportOpen, setSchemaExportOpen] = useState(false);
  const [pendingDangerAction, setPendingDangerAction] = useState<PendingTableDangerAction | null>(
    null
  );
  const [dangerActionLoading, setDangerActionLoading] = useState(false);
  const [search, setSearch] = useState('');
  const [debouncedSearch, setDebouncedSearch] = useState('');

  useEffect(() => {
    const timer = setTimeout(() => setDebouncedSearch(search), 300);
    return () => clearTimeout(timer);
  }, [search]);

  const tableVisits = useMemo(
    () => getNamespaceTableVisits(stableNamespace, connectionId, OVERVIEW_COLLECTION_LIMIT),
    [connectionId, stableNamespace]
  );

  const {
    collections,
    dbEvents,
    error,
    loading,
    loadingMore,
    loadMoreCollections,
    refreshData,
    routines,
    routinesLoading,
    sequences,
    sequencesLoading,
    stats,
    totalCount,
    triggers,
    triggersLoading,
    loadRoutines,
    loadSequences,
    loadTriggers,
  } = useDatabaseBrowserData({
    activeTab,
    driverMeta,
    namespace: stableNamespace,
    schemaObjectCapabilities,
    search: debouncedSearch,
    sessionId,
  });

  const executePendingDangerAction = useCallback(async () => {
    if (!pendingDangerAction) return;
    if (readOnly) {
      notify.error(t('environment.blocked'));
      return;
    }

    const { action, collection } = pendingDangerAction;
    const tableName = collection.name;
    setDangerActionLoading(true);

    try {
      let query: string;
      if (isDocumentDatabase(driver)) {
        query = JSON.stringify(
          action === 'drop'
            ? {
                database: collection.namespace.database,
                collection: tableName,
                operation: 'drop_collection',
              }
            : {
                database: collection.namespace.database,
                collection: tableName,
                operation: 'delete_many',
                filter: {},
              }
        );
      } else {
        query =
          action === 'drop'
            ? buildDropTableSQL(collection.namespace, tableName, driver)
            : buildTruncateTableSQL(collection.namespace, tableName, driver);
      }

      const result = await executeQuery(sessionId, query, { acknowledgedDangerous: true });
      if (!result.success) {
        notify.error(
          action === 'drop' ? t('dropTable.failed') : t('tableMenu.truncateError'),
          result.error
        );
        return;
      }

      invalidateTableSchemaCache(sessionId, collection.namespace, tableName);
      if (action === 'drop') {
        invalidateCollectionsCache(sessionId, collection.namespace);
        removeTableVisit(collection.namespace, tableName, connectionId);
        emitTableChange({ type: 'drop', namespace: collection.namespace, tableName });
        notify.success(t('dropTable.success', { name: tableName }));
      } else {
        emitTableChange({ type: 'truncate', namespace: collection.namespace, tableName });
        notify.success(t('tableMenu.truncateSuccess', { name: tableName }));
      }

      setPendingDangerAction(null);
    } catch (err) {
      notify.error(t('common.error'), err);
    } finally {
      setDangerActionLoading(false);
    }
  }, [connectionId, driver, pendingDangerAction, readOnly, sessionId, t]);

  const overviewPreviewItems = buildOverviewPreviewItems(collections, tableVisits);
  const hasRoutinesTab = driverMeta.supportsSQL && schemaObjectCapabilities.routines;
  const hasTriggersTab =
    driverMeta.supportsSQL &&
    (schemaObjectCapabilities.triggers || schemaObjectCapabilities.events);
  const hasSequencesTab = driverMeta.supportsSQL && schemaObjectCapabilities.sequences;
  const hasSchemaTab = driverMeta.supportsSQL;

  const tabs: BrowserTabDefinition[] = [
    {
      id: 'overview',
      icon: Database,
      label: t('databaseBrowser.overview'),
    },
    {
      id: 'tables',
      icon: Table,
      label: `${t(terminology.tablePluralLabel)} (${totalCount})`,
    },
    ...(hasRoutinesTab
      ? [
          {
            id: 'routines' as const,
            icon: FunctionSquare,
            label: `${t('databaseBrowser.routines')} (${routines.length})`,
          },
        ]
      : []),
    ...(hasTriggersTab
      ? [
          {
            id: 'triggers' as const,
            icon: Zap,
            label: `${t('databaseBrowser.triggers')} (${triggers.length + dbEvents.length})`,
          },
        ]
      : []),
    ...(hasSequencesTab
      ? [
          {
            id: 'sequences' as const,
            icon: Hash,
            label: `${t('databaseBrowser.sequences')} (${sequences.length})`,
          },
        ]
      : []),
    ...(hasSchemaTab
      ? [
          {
            id: 'schema' as const,
            icon: List,
            label: t('databaseBrowser.schema'),
          },
        ]
      : []),
  ];

  const handleTabChange = useCallback(
    (tab: DatabaseBrowserTab) => {
      setActiveTab(tab);
      onActiveTabChange?.(tab);
    },
    [onActiveTabChange]
  );

  const formatVisitTime = (timestamp: number) => {
    const diffMs = Math.max(0, Date.now() - timestamp);
    const diffMins = Math.floor(diffMs / 60_000);
    const diffHours = Math.floor(diffMs / 3_600_000);
    const diffDays = Math.floor(diffMs / 86_400_000);

    if (diffMins < 1) return t('history.time.justNow');
    if (diffMins < 60) return t('history.time.minutesAgo', { count: diffMins });
    if (diffHours < 24) return t('history.time.hoursAgo', { count: diffHours });
    return t('history.time.daysAgo', { count: Math.max(1, diffDays) });
  };

  useEffect(() => {
    if (activeTab === 'routines' && !hasRoutinesTab) {
      handleTabChange('overview');
      return;
    }

    if (activeTab === 'triggers' && !hasTriggersTab) {
      handleTabChange('overview');
      return;
    }

    if (activeTab === 'sequences' && !hasSequencesTab) {
      handleTabChange('overview');
      return;
    }

    if (activeTab === 'schema' && !hasSchemaTab) {
      handleTabChange('overview');
    }
  }, [activeTab, handleTabChange, hasRoutinesTab, hasSchemaTab, hasSequencesTab, hasTriggersTab]);

  useEffect(() => {
    void refreshData();
  }, [refreshData]);

  useEffect(() => {
    return onTableChange(event => {
      if (event.type !== 'create' && event.type !== 'drop') {
        return;
      }

      if (isSameNamespace(event.namespace, stableNamespace)) {
        void refreshData();
      }
    });
  }, [refreshData, stableNamespace]);

  useEffect(() => {
    if (schemaRefreshTrigger === undefined) return;
    void refreshData();
  }, [refreshData, schemaRefreshTrigger]);

  let content: ReactNode;

  switch (activeTab) {
    case 'overview':
      content = (
        <OverviewTabContent
          formatVisitTime={formatVisitTime}
          loading={loading}
          error={error}
          namespace={stableNamespace}
          onCreateTable={
            driverMeta.supportsSQL && supportsVisualDdl(driver) && !readOnly
              ? () => setCreateTableOpen(true)
              : undefined
          }
          onOpenQuery={
            driverMeta.supportsSQL && onOpenQueryTab
              ? () => onOpenQueryTab(stableNamespace)
              : undefined
          }
          onTableSelect={onTableSelect}
          onViewAll={() => handleTabChange('tables')}
          overviewPreviewItems={overviewPreviewItems}
          stats={stats}
          terminology={terminology}
          totalCount={totalCount}
        />
      );
      break;
    case 'tables':
      content = (
        <TablesTabContent
          collections={collections}
          error={error}
          hasMore={collections.length < totalCount}
          loading={loading}
          loadingMore={loadingMore}
          namespace={stableNamespace}
          onLoadMore={loadMoreCollections}
          onOpenTableQuery={driverMeta.supportsSQL ? onOpenTableQuery : undefined}
          onOpenTableTab={onOpenTableTab}
          onRequestDangerAction={(action, collection) =>
            setPendingDangerAction({ action, collection })
          }
          onSearchChange={setSearch}
          onTableSelect={onTableSelect}
          readOnly={readOnly}
          resourceLabel={t(terminology.tableLabel)}
          search={search}
          supportsStructure={driverMeta.supportsSQL}
          supportsTableMutations={driverMeta.supportsSQL || isDocumentDatabase(driver)}
        />
      );
      break;
    case 'routines':
      content = (
        <RoutinesTabContent
          environment={environment}
          loading={routinesLoading}
          namespace={stableNamespace}
          onCreateRoutine={onCreateRoutine}
          onOpenRoutineSource={onOpenRoutineSource}
          onRefresh={loadRoutines}
          readOnly={readOnly}
          routines={routines}
          sessionId={sessionId}
        />
      );
      break;
    case 'triggers':
      content = (
        <TriggersTabContent
          dbEvents={dbEvents}
          driver={driver}
          environment={environment}
          loading={triggersLoading}
          namespace={stableNamespace}
          onCreateEvent={onCreateEvent}
          onCreateTrigger={onCreateTrigger}
          onOpenEventSource={onOpenEventSource}
          onOpenTriggerSource={onOpenTriggerSource}
          onRefresh={loadTriggers}
          readOnly={readOnly}
          sessionId={sessionId}
          supportsEvents={schemaObjectCapabilities.events}
          supportsTriggers={schemaObjectCapabilities.triggers}
          triggers={triggers}
        />
      );
      break;
    case 'sequences':
      content = (
        <SequencesTabContent
          environment={environment}
          loading={sequencesLoading}
          namespace={stableNamespace}
          onOpenSequenceSource={onOpenSequenceSource}
          onRefresh={loadSequences}
          readOnly={readOnly}
          sequences={sequences}
          sessionId={sessionId}
        />
      );
      break;
    default:
      content = (
        <div className="h-full">
          <Suspense
            fallback={
              <div className="flex h-full items-center justify-center p-8">
                <div className="h-2 w-32 animate-pulse rounded-full bg-muted" aria-hidden="true" />
              </div>
            }
          >
            <ERDiagram
              sessionId={sessionId}
              namespace={stableNamespace}
              connectionId={connectionId}
              schemaRefreshTrigger={schemaRefreshTrigger}
              onTableSelect={onTableSelect}
            />
          </Suspense>
        </div>
      );
  }

  return (
    <div className="flex flex-col h-full bg-background rounded-lg border border-border shadow-sm overflow-hidden isolate contain-[paint]">
      <DatabaseBrowserHeader
        connectionName={connectionName}
        driver={driver}
        environment={environment}
        namespace={stableNamespace}
        onClose={onClose}
        onOpenCreateRedisKey={() => setRedisEditorMode({ kind: 'create-key' })}
        onOpenLuaScript={() => setLuaModalOpen(true)}
        onOpenCreateTable={() => setCreateTableOpen(true)}
        onOpenFulltextSearch={onOpenFulltextSearch}
        onOpenQueryTab={onOpenQueryTab}
        onOpenSchemaExport={() => setSchemaExportOpen(true)}
        readOnly={readOnly}
        supportsSql={driverMeta.supportsSQL}
      />

      <DatabaseBrowserTabBar activeTab={activeTab} onChange={handleTabChange} tabs={tabs} />

      <div className="flex-1 overflow-auto p-4">{content}</div>

      <CreateTableModal
        isOpen={createTableOpen}
        onClose={() => setCreateTableOpen(false)}
        sessionId={sessionId}
        namespace={stableNamespace}
        driver={driver}
        onTableCreated={tableName => {
          onSchemaChange?.();

          if (tableName) {
            emitTableChange({ type: 'create', namespace: stableNamespace, tableName });
            return;
          }

          void refreshData();
        }}
      />

      <DangerConfirmDialog
        open={pendingDangerAction?.action === 'truncate'}
        onOpenChange={open => !open && setPendingDangerAction(null)}
        title={t('tableMenu.truncateTitle')}
        description={t('tableMenu.truncateDescription', {
          name: pendingDangerAction?.collection.name ?? '',
        })}
        confirmationLabel={
          environment === 'production' ? pendingDangerAction?.collection.name : undefined
        }
        confirmLabel={t('tableMenu.truncateConfirm')}
        loading={dangerActionLoading}
        onConfirm={executePendingDangerAction}
      />

      <DangerConfirmDialog
        open={pendingDangerAction?.action === 'drop'}
        onOpenChange={open => !open && setPendingDangerAction(null)}
        title={t('dropTable.title')}
        description={t('dropTable.confirm', {
          name: pendingDangerAction?.collection.name ?? '',
        })}
        confirmationLabel={
          environment === 'production' ? pendingDangerAction?.collection.name : undefined
        }
        confirmLabel={t('common.delete')}
        loading={dangerActionLoading}
        onConfirm={executePendingDangerAction}
      />

      <SchemaExportDialog
        open={schemaExportOpen}
        onOpenChange={setSchemaExportOpen}
        sessionId={sessionId}
        namespace={stableNamespace}
        supportsRoutines={schemaObjectCapabilities.routines}
        supportsTriggers={schemaObjectCapabilities.triggers}
        supportsEvents={schemaObjectCapabilities.events}
        supportsSequences={schemaObjectCapabilities.sequences}
      />

      {redisEditorMode && (
        <RedisEditorModal
          isOpen={true}
          onClose={() => setRedisEditorMode(null)}
          mode={redisEditorMode}
          sessionId={sessionId}
          onSuccess={() => {
            void refreshData();
          }}
          readOnly={readOnly}
          environment={environment}
          connectionName={connectionName}
          connectionDatabase={stableNamespace.database}
        />
      )}

      {isKeyValueDriver(driver) && (
        <LuaScriptModal
          isOpen={luaModalOpen}
          onClose={() => setLuaModalOpen(false)}
          sessionId={sessionId}
          environment={environment}
          connectionDatabase={stableNamespace.database}
          onSuccess={() => {
            void refreshData();
          }}
        />
      )}
    </div>
  );
}

interface DatabaseBrowserHeaderProps {
  connectionName?: string;
  driver: Driver;
  environment: Environment;
  namespace: Namespace;
  onClose: () => void;
  onOpenCreateRedisKey: () => void;
  onOpenLuaScript: () => void;
  onOpenCreateTable: () => void;
  onOpenFulltextSearch?: () => void;
  onOpenQueryTab?: (namespace: Namespace) => void;
  onOpenSchemaExport: () => void;
  readOnly: boolean;
  supportsSql: boolean;
}

function DatabaseBrowserHeader({
  connectionName,
  driver,
  environment,
  namespace,
  onClose,
  onOpenCreateRedisKey,
  onOpenLuaScript,
  onOpenCreateTable,
  onOpenFulltextSearch,
  onOpenQueryTab,
  onOpenSchemaExport,
  readOnly,
  supportsSql,
}: DatabaseBrowserHeaderProps) {
  const { t } = useTranslation();
  const displayName = namespace.schema
    ? `${namespace.database}.${namespace.schema}`
    : namespace.database;
  const iconSrc = `/databases/sm/${DRIVER_ICONS[driver]}`;

  return (
    <div className="flex items-center justify-between px-4 py-3 border-b border-border bg-muted/20">
      <div className="flex items-center gap-3">
        <div className="p-2 rounded-md bg-accent/10 text-accent">
          <img src={iconSrc} alt={DRIVER_LABELS[driver]} className="w-4 h-4 object-contain" />
        </div>

        <div>
          <h2 className="font-semibold text-foreground">{displayName}</h2>
          <div className="flex items-center gap-2 text-xs text-muted-foreground">
            <ContentBreadcrumb connectionName={connectionName} namespace={namespace} />
            <span>•</span>
            <span>{DRIVER_LABELS[driver]}</span>
            <span>•</span>
            <span
              className={cn(
                'flex items-center gap-1',
                environment === 'production' && 'text-destructive'
              )}
            >
              {environment === 'production' ? <ShieldAlert size={10} /> : <Shield size={10} />}
              {t(`environment.${environment}`)}
            </span>
            {readOnly && (
              <>
                <span>•</span>
                <span className="text-warning">{t('environment.readOnly')}</span>
              </>
            )}
          </div>
        </div>
      </div>

      <div className="flex items-center gap-1">
        {onOpenFulltextSearch && (
          <Button
            variant="ghost"
            size="icon"
            className="h-8 w-8"
            onClick={onOpenFulltextSearch}
            title={t('fulltextSearch.title')}
          >
            <Search size={16} />
          </Button>
        )}

        {supportsSql && (
          <Button
            variant="outline"
            size="sm"
            className="h-8 gap-1.5 text-xs"
            onClick={() => onOpenQueryTab?.(namespace)}
          >
            <TerminalSquare size={14} />
            {t('databaseBrowser.openEditor')}
          </Button>
        )}

        {supportsSql && !readOnly && (
          <Button
            variant="ghost"
            size="icon"
            onClick={onOpenCreateTable}
            className="h-8 w-8"
            title={t('createTable.title')}
          >
            <Plus size={16} />
          </Button>
        )}

        {isKeyValueDriver(driver) && !readOnly && (
          <>
            <Button
              variant="ghost"
              size="icon"
              onClick={onOpenCreateRedisKey}
              className="h-8 w-8"
              title={t('redis.createKeyTitle')}
            >
              <Plus size={16} />
            </Button>
            <Button
              variant="ghost"
              size="icon"
              onClick={onOpenLuaScript}
              className="h-8 w-8"
              title={t('redisLua.title')}
            >
              <FileCode size={16} />
            </Button>
          </>
        )}

        {supportsSql && (
          <Button
            variant="ghost"
            size="icon"
            className="h-8 w-8"
            onClick={onOpenSchemaExport}
            title={t('schemaExport.menuItem')}
          >
            <Download size={16} />
          </Button>
        )}

        <Button variant="ghost" size="icon" onClick={onClose} className="h-8 w-8">
          <X size={16} />
        </Button>
      </div>
    </div>
  );
}

function DatabaseBrowserTabBar({
  activeTab,
  onChange,
  tabs,
}: {
  activeTab: DatabaseBrowserTab;
  onChange: (tab: DatabaseBrowserTab) => void;
  tabs: BrowserTabDefinition[];
}) {
  return (
    <div className="flex items-center gap-1 px-4 py-2 border-b border-border bg-muted/10">
      {tabs.map(tab => {
        const Icon = tab.icon;

        return (
          <button
            key={tab.id}
            type="button"
            className={cn(
              TAB_BUTTON_CLASS_NAME,
              activeTab === tab.id
                ? 'bg-accent text-accent-foreground'
                : 'text-muted-foreground hover:text-foreground hover:bg-muted'
            )}
            onClick={() => onChange(tab.id)}
          >
            <span className="flex items-center gap-2">
              <Icon size={14} />
              {tab.label}
            </span>
          </button>
        );
      })}
    </div>
  );
}

interface OverviewTabContentProps {
  error: string | null;
  formatVisitTime: (timestamp: number) => string;
  loading: boolean;
  namespace: Namespace;
  onCreateTable?: () => void;
  onOpenQuery?: () => void;
  onTableSelect: DatabaseBrowserProps['onTableSelect'];
  onViewAll: () => void;
  overviewPreviewItems: OverviewPreviewItem[];
  stats: DatabaseStats;
  terminology: DriverTerminology;
  totalCount: number;
}

function OverviewTabContent({
  error,
  formatVisitTime,
  loading,
  namespace,
  onCreateTable,
  onOpenQuery,
  onTableSelect,
  onViewAll,
  overviewPreviewItems,
  stats,
  terminology,
  totalCount,
}: OverviewTabContentProps) {
  const { t } = useTranslation();

  if (loading) {
    return <CenteredLoadingState label={t('common.loading')} />;
  }

  if (error) {
    return <ErrorBanner message={error} />;
  }

  // Column count must match the number of visible cards (size and index are
  // optional) so the row fills the full width and its right edge lines up with
  // the content grid below.
  const visibleStatCount =
    1 + (stats.sizeFormatted ? 1 : 0) + (stats.indexCount !== undefined ? 1 : 0);
  const statGridClass =
    visibleStatCount >= 3
      ? 'md:grid-cols-3'
      : visibleStatCount === 2
        ? 'md:grid-cols-2'
        : 'md:grid-cols-1';

  return (
    <div className="space-y-6">
      <div className={`grid grid-cols-2 ${statGridClass} gap-4`}>
        {stats.sizeFormatted && (
          <StatCard
            icon={<HardDrive size={16} />}
            label={t('databaseBrowser.size')}
            value={stats.sizeFormatted}
          />
        )}

        <StatCard
          icon={<List size={16} />}
          label={t(terminology.tablePluralLabel)}
          value={stats.tableCount.toString()}
        />

        {stats.indexCount !== undefined && (
          <StatCard
            icon={<Hash size={16} />}
            label={t('databaseBrowser.indexCount')}
            value={stats.indexCount.toString()}
          />
        )}
      </div>

      <div className="grid gap-4 lg:grid-cols-[minmax(0,2fr)_minmax(16rem,1fr)] items-start">
        <section className="space-y-2">
          <h3 className="text-sm font-medium text-foreground">
            {overviewPreviewItems.some(item => item.recent)
              ? t('databaseBrowser.recentTables')
              : t(terminology.tablePluralLabel)}
            <span className="ml-1.5 text-muted-foreground font-normal">
              (
              {overviewPreviewItems.some(item => item.recent)
                ? overviewPreviewItems.length
                : totalCount}
              )
            </span>
          </h3>

          {overviewPreviewItems.length === 0 ? (
            <div className="flex min-h-44 flex-col items-center justify-center gap-3 rounded-md border border-dashed border-border p-6 text-center">
              <div className="flex h-9 w-9 items-center justify-center rounded-md bg-muted text-muted-foreground">
                <Table size={17} />
              </div>
              <div>
                <p className="text-sm font-medium text-foreground">
                  {t('databaseBrowser.noTables')}
                </p>
                <p className="mt-1 text-xs text-muted-foreground">
                  {t('databaseBrowser.emptyHint')}
                </p>
              </div>
              {onCreateTable && (
                <Button size="sm" onClick={onCreateTable} className="h-8 gap-1.5 text-xs">
                  <Plus size={14} />
                  {t('databaseBrowser.createFirstTable')}
                </Button>
              )}
            </div>
          ) : (
            <div className="border border-border rounded-md divide-y divide-border overflow-hidden">
              {overviewPreviewItems.map(item => (
                <OverviewPreviewRow
                  key={item.name}
                  formatVisitTime={formatVisitTime}
                  item={item}
                  namespace={namespace}
                  onTableSelect={onTableSelect}
                />
              ))}

              {totalCount > overviewPreviewItems.length && (
                <button
                  type="button"
                  className="w-full px-3 py-2 text-sm text-muted-foreground hover:text-foreground hover:bg-muted/50 transition-colors"
                  onClick={onViewAll}
                >
                  {t('databaseBrowser.viewAll', { count: totalCount })}
                </button>
              )}
            </div>
          )}
        </section>

        <section className="rounded-md border border-border bg-muted/15 p-3">
          <h3 className="mb-2 text-sm font-medium text-foreground">
            {t('databaseBrowser.quickActions')}
          </h3>
          <div className="space-y-1">
            <OverviewAction
              icon={Table}
              label={t('databaseBrowser.browseTables')}
              onClick={onViewAll}
            />
            {onOpenQuery && (
              <OverviewAction
                icon={TerminalSquare}
                label={t('databaseBrowser.openEditor')}
                onClick={onOpenQuery}
              />
            )}
            {onCreateTable && (
              <OverviewAction icon={Plus} label={t('createTable.title')} onClick={onCreateTable} />
            )}
          </div>
        </section>
      </div>
    </div>
  );
}

function OverviewPreviewRow({
  formatVisitTime,
  item,
  namespace,
  onTableSelect,
}: {
  formatVisitTime: (timestamp: number) => string;
  item: OverviewPreviewItem;
  namespace: Namespace;
  onTableSelect: DatabaseBrowserProps['onTableSelect'];
}) {
  return (
    <button
      type="button"
      className="flex items-center justify-between w-full px-3 py-2.5 hover:bg-muted/50 transition-colors text-left"
      onClick={() => onTableSelect(namespace, item.name)}
    >
      <div className="min-w-0 flex flex-1 items-center gap-2.5">
        <CollectionTypeIcon collectionType={item.collectionType} size={14} />
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-1.5">
            <span className="font-mono text-sm truncate">{item.name}</span>
            {isViewCollection(item.collectionType) && (
              <span className="text-xs text-muted-foreground shrink-0">(view)</span>
            )}
          </div>
          {item.recent && item.lastVisitedAt && (
            <p className="text-xs text-muted-foreground mt-0.5 truncate">
              {formatVisitTime(item.lastVisitedAt)}
            </p>
          )}
        </div>
      </div>

      <ChevronRight size={14} className="ml-2 shrink-0 text-muted-foreground" />
    </button>
  );
}

function OverviewAction({
  icon: Icon,
  label,
  onClick,
}: {
  icon: LucideIcon;
  label: string;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      className="flex w-full items-center gap-2 rounded-md px-2.5 py-2 text-left text-sm text-foreground transition-colors hover:bg-muted"
      onClick={onClick}
    >
      <Icon size={14} className="shrink-0 text-muted-foreground" />
      <span>{label}</span>
      <ChevronRight size={13} className="ml-auto shrink-0 opacity-60" />
    </button>
  );
}

interface TablesTabContentProps {
  collections: Collection[];
  error: string | null;
  hasMore: boolean;
  loading: boolean;
  loadingMore: boolean;
  namespace: Namespace;
  onLoadMore: () => Promise<void>;
  onOpenTableQuery?: DatabaseBrowserProps['onOpenTableQuery'];
  onOpenTableTab?: DatabaseBrowserProps['onOpenTableTab'];
  onRequestDangerAction: (
    action: PendingTableDangerAction['action'],
    collection: Collection
  ) => void;
  onSearchChange: (value: string) => void;
  onTableSelect: DatabaseBrowserProps['onTableSelect'];
  readOnly: boolean;
  resourceLabel: string;
  search: string;
  supportsStructure: boolean;
  supportsTableMutations: boolean;
}

function TablesTabContent({
  collections,
  error,
  hasMore,
  loading,
  loadingMore,
  namespace,
  onLoadMore,
  onOpenTableQuery,
  onOpenTableTab,
  onRequestDangerAction,
  onSearchChange,
  onTableSelect,
  readOnly,
  resourceLabel,
  search,
  supportsStructure,
  supportsTableMutations,
}: TablesTabContentProps) {
  const { t } = useTranslation();
  const listSurfaceRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const surface = listSurfaceRef.current;
    if (!surface || collections.length === 0 || !hasMore || loading || loadingMore) return;

    // A large viewport may show the first batch without creating a scrollbar.
    // Keep fetching until the surface becomes scrollable or the list is complete.
    if (surface.scrollHeight - surface.clientHeight <= 160) {
      void onLoadMore();
    }
  }, [collections.length, hasMore, loading, loadingMore, onLoadMore]);

  function handleScroll(event: React.UIEvent<HTMLDivElement>) {
    if (!hasMore || loading || loadingMore) return;

    const surface = event.currentTarget;
    const distanceFromBottom = surface.scrollHeight - surface.scrollTop - surface.clientHeight;
    if (distanceFromBottom <= 160) {
      void onLoadMore();
    }
  }

  return (
    <div className="flex flex-col h-full gap-4">
      <div className="flex items-center gap-2">
        <div className="relative flex-1">
          <Search className="absolute left-2.5 top-2.5 h-4 w-4 text-muted-foreground" />
          <Input
            placeholder={t('databaseBrowser.searchTables')}
            value={search}
            onChange={event => onSearchChange(event.target.value)}
            className="pl-9"
          />
        </div>
      </div>

      <ListSurface containerRef={listSurfaceRef} loading={loading} onScroll={handleScroll}>
        {!loading && error ? (
          <ErrorBanner className="m-4" message={error} />
        ) : collections.length === 0 && !loading ? (
          <ListEmptyState
            message={search ? t('databaseBrowser.noResults') : t('databaseBrowser.noTables')}
          />
        ) : (
          <>
            <div className="sticky top-0 z-10 grid grid-cols-[minmax(12rem,1fr)_auto] gap-4 bg-muted/90 px-4 py-2 text-[11px] font-semibold uppercase tracking-wide text-muted-foreground backdrop-blur-sm">
              <span>{resourceLabel}</span>
              <span>{t('databaseBrowser.actions')}</span>
            </div>

            {collections.map(collection => (
              <div
                key={collection.name}
                className="group flex min-h-12 items-center gap-4 px-4 py-2 transition-colors hover:bg-muted/50"
              >
                <button
                  type="button"
                  className="flex min-w-0 flex-1 items-center gap-3 text-left"
                  onClick={() => onTableSelect(namespace, collection.name)}
                >
                  <CollectionTypeIcon collectionType={collection.collection_type} size={16} />
                  <span className="min-w-0 truncate font-mono text-sm">{collection.name}</span>
                  {isViewCollection(collection.collection_type) && (
                    <span className="shrink-0 text-xs text-muted-foreground">(view)</span>
                  )}
                </button>

                <div className="flex shrink-0 items-center gap-1">
                  <TableQuickAction
                    icon={Eye}
                    label={t('table.data')}
                    onClick={() => {
                      if (onOpenTableTab) {
                        onOpenTableTab(namespace, collection.name, 'data');
                      } else {
                        onTableSelect(namespace, collection.name);
                      }
                    }}
                  />
                  {supportsStructure && onOpenTableTab && (
                    <TableQuickAction
                      icon={Columns3}
                      label={t('table.structure')}
                      onClick={() => onOpenTableTab(namespace, collection.name, 'structure')}
                    />
                  )}
                  {onOpenTableQuery && (
                    <TableQuickAction
                      icon={TerminalSquare}
                      label={t('tableMenu.newQuery')}
                      onClick={() => onOpenTableQuery(namespace, collection.name)}
                    />
                  )}
                  {supportsTableMutations &&
                    (collection.collection_type === 'Table' ||
                      collection.collection_type === 'Collection') && (
                      <>
                        <TableQuickAction
                          icon={Eraser}
                          label={t('tableMenu.truncate')}
                          disabled={readOnly}
                          tone="warning"
                          onClick={() => onRequestDangerAction('truncate', collection)}
                        />
                        <TableQuickAction
                          icon={Trash2}
                          label={t('tableMenu.drop')}
                          disabled={readOnly}
                          tone="danger"
                          onClick={() => onRequestDangerAction('drop', collection)}
                        />
                      </>
                    )}
                </div>
              </div>
            ))}

            {loadingMore && (
              <div className="flex items-center justify-center gap-2 px-4 py-3 text-xs text-muted-foreground">
                <Loader2 size={14} className="animate-spin" />
                {t('common.loading')}
              </div>
            )}
          </>
        )}
      </ListSurface>
    </div>
  );
}

function TableQuickAction({
  disabled = false,
  icon: Icon,
  label,
  onClick,
  tone = 'default',
}: {
  disabled?: boolean;
  icon: LucideIcon;
  label: string;
  onClick: () => void;
  tone?: 'default' | 'warning' | 'danger';
}) {
  return (
    <Button
      type="button"
      variant="ghost"
      size="sm"
      className={cn(
        'h-8 gap-1.5 px-2 text-xs text-muted-foreground hover:text-foreground',
        tone === 'warning' && 'hover:text-warning',
        tone === 'danger' && 'hover:text-destructive'
      )}
      disabled={disabled}
      onClick={onClick}
      title={label}
      aria-label={label}
    >
      <Icon size={14} />
      <span className="hidden xl:inline">{label}</span>
    </Button>
  );
}

interface RoutinesTabContentProps {
  environment: Environment;
  loading: boolean;
  namespace: Namespace;
  onCreateRoutine?: (routineType: 'Function' | 'Procedure', namespace: Namespace) => void;
  onOpenRoutineSource?: (routine: Routine, namespace: Namespace) => void;
  onRefresh: () => Promise<void>;
  readOnly: boolean;
  routines: Routine[];
  sessionId: string;
}

function RoutinesTabContent({
  environment,
  loading,
  namespace,
  onCreateRoutine,
  onOpenRoutineSource,
  onRefresh,
  readOnly,
  routines,
  sessionId,
}: RoutinesTabContentProps) {
  const { t } = useTranslation();
  const functionRoutines = routines.filter(routine => routine.routine_type === 'Function');
  const procedureRoutines = routines.filter(routine => routine.routine_type === 'Procedure');

  return (
    <div className="flex flex-col h-full gap-4">
      {onCreateRoutine && (
        <div className="flex gap-2">
          <Button
            variant="outline"
            size="sm"
            onClick={() => onCreateRoutine('Function', namespace)}
          >
            <Plus size={14} className="mr-1" />
            {t('routineManager.createFunction')}
          </Button>
          <Button
            variant="outline"
            size="sm"
            onClick={() => onCreateRoutine('Procedure', namespace)}
          >
            <Plus size={14} className="mr-1" />
            {t('routineManager.createProcedure')}
          </Button>
        </div>
      )}

      <ListSurface loading={loading}>
        {routines.length === 0 && !loading ? (
          <ListEmptyState message={t('databaseBrowser.noRoutines')} />
        ) : (
          <>
            <RoutineSection
              environment={environment}
              keyPrefix="fn"
              namespace={namespace}
              onOpenRoutineSource={onOpenRoutineSource}
              onRefresh={onRefresh}
              readOnly={readOnly}
              routines={functionRoutines}
              rowIcon={FunctionSquare}
              sessionId={sessionId}
              title={t('dbtree.functions')}
              titleIcon={FunctionSquare}
            />
            <RoutineSection
              environment={environment}
              keyPrefix="proc"
              namespace={namespace}
              onOpenRoutineSource={onOpenRoutineSource}
              onRefresh={onRefresh}
              readOnly={readOnly}
              routines={procedureRoutines}
              rowIcon={PlayCircle}
              sessionId={sessionId}
              title={t('dbtree.procedures')}
              titleIcon={PlayCircle}
            />
          </>
        )}
      </ListSurface>
    </div>
  );
}

interface RoutineSectionProps {
  environment: Environment;
  keyPrefix: string;
  namespace: Namespace;
  onOpenRoutineSource?: (routine: Routine, namespace: Namespace) => void;
  onRefresh: () => Promise<void>;
  readOnly: boolean;
  routines: Routine[];
  rowIcon: LucideIcon;
  sessionId: string;
  title: string;
  titleIcon: LucideIcon;
}

function RoutineSection({
  environment,
  keyPrefix,
  namespace,
  onOpenRoutineSource,
  onRefresh,
  readOnly,
  routines,
  rowIcon,
  sessionId,
  title,
  titleIcon,
}: RoutineSectionProps) {
  const RowIcon = rowIcon;

  if (routines.length === 0) {
    return null;
  }

  return (
    <>
      <ListSectionHeader icon={titleIcon} title={title} count={routines.length} />

      {routines.map(routine => (
        <RoutineContextMenu
          key={`${keyPrefix}-${routine.name}-${routine.arguments}`}
          routine={routine}
          sessionId={sessionId}
          environment={environment}
          readOnly={readOnly}
          onViewSource={targetRoutine => onOpenRoutineSource?.(targetRoutine, namespace)}
          onDrop={onRefresh}
        >
          <button
            type="button"
            className="flex items-center justify-between w-full px-4 py-3 hover:bg-muted/50 transition-colors text-left cursor-pointer"
            onClick={() => onOpenRoutineSource?.(routine, namespace)}
          >
            <div className="flex items-center gap-3">
              <RowIcon size={16} className="text-muted-foreground" />
              <div>
                <span className="font-mono text-sm">{routine.name}</span>
                <span className="text-xs text-muted-foreground ml-1">({routine.arguments})</span>
                {routine.return_type && (
                  <span className="text-xs text-muted-foreground ml-1">
                    &rarr; {routine.return_type}
                  </span>
                )}
              </div>
            </div>

            <div className="flex items-center gap-2">
              {routine.language && (
                <span className="text-xs text-muted-foreground bg-muted px-2 py-0.5 rounded">
                  {routine.language}
                </span>
              )}
              <Code2 size={14} className="text-muted-foreground/50" />
            </div>
          </button>
        </RoutineContextMenu>
      ))}
    </>
  );
}

interface TriggersTabContentProps {
  dbEvents: DatabaseEvent[];
  driver: Driver;
  environment: Environment;
  loading: boolean;
  namespace: Namespace;
  onCreateEvent?: (namespace: Namespace) => void;
  onCreateTrigger?: (namespace: Namespace) => void;
  onOpenEventSource?: (event: DatabaseEvent, namespace: Namespace) => void;
  onOpenTriggerSource?: (trigger: Trigger, namespace: Namespace) => void;
  onRefresh: () => Promise<void>;
  readOnly: boolean;
  sessionId: string;
  supportsEvents: boolean;
  supportsTriggers: boolean;
  triggers: Trigger[];
}

function TriggersTabContent({
  dbEvents,
  driver,
  environment,
  loading,
  namespace,
  onCreateEvent,
  onCreateTrigger,
  onOpenEventSource,
  onOpenTriggerSource,
  onRefresh,
  readOnly,
  sessionId,
  supportsEvents,
  supportsTriggers,
  triggers,
}: TriggersTabContentProps) {
  const { t } = useTranslation();

  return (
    <div className="flex flex-col h-full gap-4">
      {!readOnly && (
        <div className="flex items-center gap-2">
          {supportsTriggers && (
            <Button variant="outline" size="sm" onClick={() => onCreateTrigger?.(namespace)}>
              <Plus size={14} className="mr-1" />
              {t('triggerManager.createTrigger')}
            </Button>
          )}
          {supportsEvents && (
            <Button variant="outline" size="sm" onClick={() => onCreateEvent?.(namespace)}>
              <Plus size={14} className="mr-1" />
              {t('eventManager.createEvent')}
            </Button>
          )}
        </div>
      )}

      <ListSurface loading={loading}>
        {triggers.length === 0 && dbEvents.length === 0 && !loading ? (
          <ListEmptyState message={t('databaseBrowser.noTriggers')} />
        ) : (
          <>
            {supportsTriggers && triggers.length > 0 && (
              <>
                <ListSectionHeader
                  icon={Zap}
                  title={t('databaseBrowser.triggers')}
                  count={triggers.length}
                />
                {triggers.map(trigger => (
                  <TriggerRow
                    key={trigger.name}
                    driver={driver}
                    environment={environment}
                    namespace={namespace}
                    onOpenTriggerSource={onOpenTriggerSource}
                    onRefresh={onRefresh}
                    readOnly={readOnly}
                    sessionId={sessionId}
                    trigger={trigger}
                  />
                ))}
              </>
            )}

            {supportsEvents && dbEvents.length > 0 && (
              <>
                <ListSectionHeader
                  icon={Calendar}
                  title={t('databaseBrowser.events')}
                  count={dbEvents.length}
                />
                {dbEvents.map(event => (
                  <EventRow
                    key={event.name}
                    environment={environment}
                    event={event}
                    namespace={namespace}
                    onOpenEventSource={onOpenEventSource}
                    onRefresh={onRefresh}
                    readOnly={readOnly}
                    sessionId={sessionId}
                  />
                ))}
              </>
            )}
          </>
        )}
      </ListSurface>
    </div>
  );
}

function TriggerRow({
  driver,
  environment,
  namespace,
  onOpenTriggerSource,
  onRefresh,
  readOnly,
  sessionId,
  trigger,
}: {
  driver: Driver;
  environment: Environment;
  namespace: Namespace;
  onOpenTriggerSource?: (trigger: Trigger, namespace: Namespace) => void;
  onRefresh: () => Promise<void>;
  readOnly: boolean;
  sessionId: string;
  trigger: Trigger;
}) {
  return (
    <TriggerContextMenu
      trigger={trigger}
      sessionId={sessionId}
      environment={environment}
      readOnly={readOnly}
      supportsToggle={!isMySqlFamily(driver)}
      onViewSource={targetTrigger => onOpenTriggerSource?.(targetTrigger, namespace)}
      onDrop={onRefresh}
      onToggle={onRefresh}
    >
      <button
        type="button"
        className="flex items-center justify-between w-full px-4 py-3 hover:bg-muted/50 transition-colors text-left"
        onClick={() => onOpenTriggerSource?.(trigger, namespace)}
      >
        <div className="flex items-center gap-3">
          <Zap
            size={16}
            className={cn('text-muted-foreground', !trigger.enabled && 'opacity-40')}
          />
          <div>
            <span className="font-mono text-sm">{trigger.name}</span>
            <span className="text-xs text-muted-foreground ml-2">
              {trigger.timing} {trigger.events.join(' | ')} ON {trigger.table_name}
            </span>
          </div>
        </div>

        <div className="flex items-center gap-2">
          {trigger.function_name && (
            <span className="text-xs text-muted-foreground bg-muted px-2 py-0.5 rounded">
              {trigger.function_name}
            </span>
          )}
          {!trigger.enabled && (
            <span className="text-xs text-orange-500 bg-orange-500/10 px-2 py-0.5 rounded">
              disabled
            </span>
          )}
        </div>
      </button>
    </TriggerContextMenu>
  );
}

function EventRow({
  environment,
  event,
  namespace,
  onOpenEventSource,
  onRefresh,
  readOnly,
  sessionId,
}: {
  environment: Environment;
  event: DatabaseEvent;
  namespace: Namespace;
  onOpenEventSource?: (event: DatabaseEvent, namespace: Namespace) => void;
  onRefresh: () => Promise<void>;
  readOnly: boolean;
  sessionId: string;
}) {
  return (
    <EventContextMenu
      event={event}
      sessionId={sessionId}
      environment={environment}
      readOnly={readOnly}
      onViewSource={targetEvent => onOpenEventSource?.(targetEvent, namespace)}
      onDrop={onRefresh}
    >
      <button
        type="button"
        className="flex items-center justify-between w-full px-4 py-3 hover:bg-muted/50 transition-colors text-left"
        onClick={() => onOpenEventSource?.(event, namespace)}
      >
        <div className="flex items-center gap-3">
          <Calendar size={16} className="text-muted-foreground" />
          <div>
            <span className="font-mono text-sm">{event.name}</span>
            <span className="text-xs text-muted-foreground ml-2">
              {event.event_type}
              {event.interval_value && event.interval_field && (
                <>
                  {' '}
                  every {event.interval_value} {event.interval_field}
                </>
              )}
            </span>
          </div>
        </div>

        <span
          className={cn(
            'text-xs px-2 py-0.5 rounded',
            event.status === 'Enabled'
              ? 'text-emerald-600 bg-emerald-500/10'
              : 'text-orange-500 bg-orange-500/10'
          )}
        >
          {event.status}
        </span>
      </button>
    </EventContextMenu>
  );
}

interface SequencesTabContentProps {
  environment: Environment;
  loading: boolean;
  namespace: Namespace;
  onOpenSequenceSource?: (sequence: Sequence, namespace: Namespace) => void;
  onRefresh: () => Promise<void>;
  readOnly: boolean;
  sequences: Sequence[];
  sessionId: string;
}

function SequencesTabContent({
  environment,
  loading,
  namespace,
  onOpenSequenceSource,
  onRefresh,
  readOnly,
  sequences,
  sessionId,
}: SequencesTabContentProps) {
  const { t } = useTranslation();

  return (
    <div className="flex flex-col h-full gap-4">
      <ListSurface loading={loading}>
        {sequences.length === 0 && !loading ? (
          <ListEmptyState message={t('databaseBrowser.noSequences')} />
        ) : (
          sequences.map(sequence => (
            <SequenceContextMenu
              key={sequence.name}
              sequence={sequence}
              sessionId={sessionId}
              environment={environment}
              readOnly={readOnly}
              onViewSource={targetSequence => onOpenSequenceSource?.(targetSequence, namespace)}
              onDrop={onRefresh}
            >
              <button
                type="button"
                className="flex items-center justify-between w-full px-4 py-3 hover:bg-muted/50 transition-colors text-left"
                onClick={() => onOpenSequenceSource?.(sequence, namespace)}
              >
                <div className="flex items-center gap-3">
                  <Hash size={16} className="text-muted-foreground" />
                  <div>
                    <span className="font-mono text-sm">{sequence.name}</span>
                    <span className="text-xs text-muted-foreground ml-2">
                      {sequence.data_type} — increment: {sequence.increment}
                    </span>
                  </div>
                </div>

                <div className="flex items-center gap-2">
                  <span className="text-xs text-muted-foreground bg-muted px-2 py-0.5 rounded">
                    {sequence.min_value} → {sequence.max_value}
                  </span>
                  {sequence.cycle && (
                    <span className="text-xs text-blue-500 bg-blue-500/10 px-2 py-0.5 rounded">
                      cycle
                    </span>
                  )}
                </div>
              </button>
            </SequenceContextMenu>
          ))
        )}
      </ListSurface>
    </div>
  );
}

function CollectionTypeIcon({
  collectionType,
  className,
  size,
}: {
  collectionType?: Collection['collection_type'];
  className?: string;
  size: number;
}) {
  const Icon = isViewCollection(collectionType) ? Eye : Table;
  return <Icon size={size} className={cn('text-muted-foreground shrink-0', className)} />;
}

function CenteredLoadingState({ label }: { label: string }) {
  return (
    <div className="flex items-center justify-center h-full gap-2 text-muted-foreground">
      <Loader2 size={20} className="animate-spin" />
      <span>{label}</span>
    </div>
  );
}

function ErrorBanner({ className, message }: { className?: string; message: string }) {
  return (
    <div
      className={cn(
        'flex items-center gap-3 p-4 rounded-md bg-error/10 border border-error/20 text-error',
        className
      )}
    >
      <AlertCircle size={18} />
      <pre className="text-sm font-mono whitespace-pre-wrap">{message}</pre>
    </div>
  );
}

function ListSurface({
  children,
  containerRef,
  loading,
  onScroll,
}: {
  children: ReactNode;
  containerRef?: React.RefObject<HTMLDivElement | null>;
  loading?: boolean;
  onScroll?: React.UIEventHandler<HTMLDivElement>;
}) {
  return (
    <div ref={containerRef} className={LIST_SURFACE_CLASS_NAME} onScroll={onScroll}>
      {loading && <LoadingOverlay />}
      {children}
    </div>
  );
}

function LoadingOverlay() {
  return (
    <div className="absolute inset-0 z-10 bg-background/50 flex items-center justify-center backdrop-blur-[1px]">
      <Loader2 size={24} className="animate-spin text-primary" />
    </div>
  );
}

function ListEmptyState({ message }: { message: string }) {
  return <div className="text-sm text-muted-foreground italic p-8 text-center">{message}</div>;
}

function ListSectionHeader({
  count,
  icon,
  title,
}: {
  count: number;
  icon: LucideIcon;
  title: string;
}) {
  const Icon = icon;

  return (
    <div className={SECTION_HEADER_CLASS_NAME}>
      <h4 className="text-xs font-semibold text-muted-foreground uppercase tracking-wider flex items-center gap-2">
        <Icon size={12} />
        {title} ({count})
      </h4>
    </div>
  );
}
