// SPDX-License-Identifier: Apache-2.0

import {
  AlertCircle,
  Clock,
  Columns3,
  HardDrive,
  Hash,
  History,
  Info,
  Key,
  List,
  Loader2,
  Plus,
  RefreshCw,
  Table,
  Trash2,
  X,
} from 'lucide-react';
import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { toast } from 'sonner';
import { ChangesPanel, MigrationPreview, SandboxToggle } from '@/components/Sandbox';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { useHypertables } from '@/hooks/useHypertables';
import { useTourManager } from '@/hooks/useTourManager';
import { buildCreateIndexSQL, buildQualifiedTableName } from '@/lib/ddl';
import { onTableChange } from '@/lib/events/tableEvents';
import { UI_EVENT_REFRESH_TABLE } from '@/lib/events/uiEvents';
import { exactJsonText } from '@/lib/query/exactInt';
import { type SearchMode, searchCost } from '@/lib/query/indexCost';
import { readWholeTable } from '@/lib/query/readWholeTable';
import { defaultSearchColumns } from '@/lib/query/searchScope';
import {
  acknowledgeSandboxChanges,
  activateSandbox,
  clearSandboxBackup,
  createDeleteChange,
  createInsertChange,
  createUpdateChange,
  deactivateSandbox,
  getChangesForTable,
  getSandboxBackup,
  getSandboxPreferences,
  getSandboxSession,
  importChanges,
  isSandboxActive,
  subscribeSandbox,
  subscribeSandboxPreferences,
} from '@/lib/sandbox/sandboxStore';
import type { MigrationScript, SandboxChange } from '@/lib/sandbox/sandboxTypes';
import { recordTableVisit } from '@/lib/tableInsights';
import { cn } from '@/lib/utils';
import { useInfiniteTableData } from '../../hooks/useInfiniteTableData';
import { useSchemaCache } from '../../hooks/useSchemaCache';
import {
  isDocumentDatabase,
  isMySqlFamily,
  supportsSandbox,
} from '../../lib/connection/driverCapabilities';
import { Driver, getDriverMetadata } from '../../lib/connection/drivers';
import {
  applySandboxChanges,
  type ColumnFilter,
  type DriverCapabilities,
  type Environment,
  executeQuery,
  generateMigrationSql,
  type Namespace,
  queryTable,
  type RelationFilter,
  type SandboxChangeDto,
  type SearchFilter,
  type SortDirection,
  type TableQueryOptions,
  type TableSchema,
  type TotalRowsSource,
  type Value,
} from '../../lib/tauri';
import { DocumentEditorModal } from '../Editor/DocumentEditorModal';
import { DangerConfirmDialog } from '../Guard/DangerConfirmDialog';
import { ResultsViewer } from '../Results/ResultsViewer';
import { IndexDialog } from '../Schema/IndexDialog';
import { CacheBadge } from './CacheBadge';
import { ContentBreadcrumb } from './ContentBreadcrumb';

const RowModal = lazy(() => import('./RowModal').then(module => ({ default: module.RowModal })));
const HypertableInfoSection = lazy(() =>
  import('./HypertableInfoSection').then(module => ({ default: module.HypertableInfoSection }))
);

function formatTableName(namespace: Namespace, tableName: string): string {
  return namespace.schema ? `${namespace.schema}.${tableName}` : tableName;
}

function buildStreamingExportQuery(
  driver: Driver,
  namespace: Namespace,
  tableName: string
): string {
  const metadata = getDriverMetadata(driver);

  if (metadata.isDocumentBased) {
    return JSON.stringify({
      database: namespace.database,
      collection: tableName,
      query: {},
    });
  }

  const qualified = buildQualifiedTableName(namespace, tableName, driver);
  return `SELECT * FROM ${qualified};`;
}

function schemasCompatible(a: TableSchema, b: TableSchema): boolean {
  const mapA = new Map(a.columns.map(col => [col.name, col]));
  const mapB = new Map(b.columns.map(col => [col.name, col]));

  if (mapA.size !== mapB.size) return false;
  for (const [name, colA] of mapA) {
    const colB = mapB.get(name);
    if (!colB) return false;
    if (colA.data_type.toLowerCase() !== colB.data_type.toLowerCase()) return false;
    if (colA.nullable !== colB.nullable) return false;
  }

  const pkA = new Set(a.primary_key ?? []);
  const pkB = new Set(b.primary_key ?? []);
  if (pkA.size !== pkB.size) return false;
  for (const col of pkA) {
    if (!pkB.has(col)) return false;
  }

  return true;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

export type TableBrowserTab = 'structure' | 'data' | 'info';

interface TableBrowserProps {
  sessionId: string;
  namespace: Namespace;
  tableName: string;
  driver?: Driver;
  driverCapabilities?: DriverCapabilities | null;
  environment?: Environment;
  readOnly?: boolean;
  connectionName?: string;
  connectionDatabase?: string;
  connectionId?: string;
  onClose: () => void;
  onOpenTimeTravel?: (namespace: Namespace, tableName: string) => void;
  onOpenRelatedTable?: (namespace: Namespace, tableName: string) => void;
  /** Opens a query tab pre-filled with `sql`. */
  onOpenQuery?: (sql: string, namespace: Namespace) => void;
  relationFilter?: RelationFilter;
  searchFilter?: SearchFilter;
  initialTab?: TableBrowserTab;
  onActiveTabChange?: (tab: TableBrowserTab) => void;
}

export function TableBrowser({
  sessionId,
  namespace,
  tableName,
  driver = Driver.Postgres,
  driverCapabilities = null,
  environment = 'development',
  readOnly = false,
  connectionName,
  connectionDatabase,
  connectionId,
  onClose,
  onOpenTimeTravel,
  onOpenRelatedTable,
  onOpenQuery,
  relationFilter,
  searchFilter,
  initialTab,
  onActiveTabChange,
}: TableBrowserProps) {
  const { t } = useTranslation();
  const lastTrackedViewKeyRef = useRef<string | null>(null);
  const { shouldShowTour, startTour } = useTourManager();
  const currentViewKey = `${connectionId ?? ''}::${namespace.database}::${namespace.schema ?? ''}::${tableName}`;

  useEffect(() => {
    if (sessionId && shouldShowTour('first-table')) {
      const timer = setTimeout(() => startTour('first-table'), 800);
      return () => clearTimeout(timer);
    }
  }, [sessionId, shouldShowTour, startTour]);
  const [activeTab, setActiveTab] = useState<TableBrowserTab>(initialTab ?? 'data');
  const [schema, setSchema] = useState<TableSchema | null>(null);
  const [schemaSettled, setSchemaSettled] = useState(false);

  // The database overview can reopen an existing table directly on a specific
  // tab (for example Structure). Keep the mounted browser in sync with that
  // explicit navigation request.
  useEffect(() => {
    if (initialTab) {
      setActiveTab(initialTab);
    }
  }, [initialTab]);

  // Sort state
  const [sortColumn, setSortColumn] = useState<string | undefined>(undefined);
  const [sortDirection, setSortDirection] = useState<SortDirection | undefined>(undefined);

  // Search state
  const [searchTerm, setSearchTerm] = useState(searchFilter?.value ?? '');
  const [debouncedSearchTerm, setDebouncedSearchTerm] = useState(searchFilter?.value ?? '');

  // Debounce search term
  useEffect(() => {
    const timer = setTimeout(() => {
      setDebouncedSearchTerm(searchTerm);
    }, 500);
    return () => clearTimeout(timer);
  }, [searchTerm]);

  // Column filters
  const [serverColumnFilters, setServerColumnFilters] = useState<ColumnFilter[]>([]);

  const handleServerColumnFiltersChange = useCallback((filters: ColumnFilter[]) => {
    setServerColumnFilters(filters);
  }, []);

  // Build filters: merge relation filter + column filters
  const infiniteScrollFilters = useMemo<ColumnFilter[] | undefined>(() => {
    const filters: ColumnFilter[] = [];

    if (relationFilter) {
      filters.push({
        column: relationFilter.foreignKey.referenced_column,
        operator: 'eq' as const,
        value: relationFilter.value,
      });
    }

    if (serverColumnFilters.length > 0) {
      filters.push(...serverColumnFilters);
    }

    return filters.length > 0 ? filters : undefined;
  }, [relationFilter, serverColumnFilters]);

  const handleServerSearchChange = useCallback((term: string) => {
    setSearchTerm(prev => (prev !== term ? term : prev));
  }, []);

  const handleServerSortChange = useCallback((column?: string, direction?: SortDirection) => {
    setSortColumn(prev => (prev !== column ? column : prev));
    setSortDirection(prev => (prev !== direction ? direction : prev));
  }, []);

  useEffect(() => {
    if (searchFilter?.value) {
      setSearchTerm(prev => (prev !== searchFilter.value ? searchFilter.value : prev));
      setDebouncedSearchTerm(prev => (prev !== searchFilter.value ? searchFilter.value : prev));
    }
  }, [searchFilter]);

  // Modal state
  const [isModalOpen, setIsModalOpen] = useState(false);
  const [rowModalRequested, setRowModalRequested] = useState(false);
  const [modalMode, setModalMode] = useState<'insert' | 'update'>('insert');
  const [selectedRow, setSelectedRow] = useState<Record<string, Value> | undefined>(undefined);
  const mutationsSupported = driverCapabilities?.mutations ?? true;

  // Document editor state
  const isDocument = isDocumentDatabase(driver);

  const streamingExportQuery = useMemo(() => {
    if (!namespace || !tableName) return undefined;
    return buildStreamingExportQuery(driver, namespace, tableName);
  }, [driver, namespace, tableName]);

  const [docEditorOpen, setDocEditorOpen] = useState(false);
  const [docEditorMode, setDocEditorMode] = useState<'insert' | 'edit'>('insert');
  const [docEditorData, setDocEditorData] = useState<string>('{}');
  const [docOriginalId, setDocOriginalId] = useState<Value | undefined>(undefined);

  // Sandbox state
  const [sandboxActive, setSandboxActive] = useState(() => isSandboxActive(sessionId));
  const [sandboxChanges, setSandboxChanges] = useState<SandboxChange[]>([]);
  const [changesPanelOpen, setChangesPanelOpen] = useState(false);
  const [migrationPreviewOpen, setMigrationPreviewOpen] = useState(false);
  const [migrationChanges, setMigrationChanges] = useState<SandboxChange[]>([]);
  const [migrationScript, setMigrationScript] = useState<MigrationScript | null>(null);
  const [migrationLoading, setMigrationLoading] = useState(false);
  const [migrationError, setMigrationError] = useState<string | null>(null);

  const handleTabChange = useCallback(
    (tab: TableBrowserTab) => {
      setActiveTab(tab);
      onActiveTabChange?.(tab);
    },
    [onActiveTabChange]
  );
  const [sandboxPrefs, setSandboxPrefs] = useState(() => getSandboxPreferences());
  const [restoreBackupOpen, setRestoreBackupOpen] = useState(false);
  const [pendingBackup, setPendingBackup] = useState<{
    changes: SandboxChange[];
    savedAt: number;
  } | null>(null);

  const schemaCache = useSchemaCache(sessionId, connectionId);

  // The schema is already loaded for this table, so the driver never has to
  // rediscover the columns on every page and every debounced keystroke.
  const [searchMode, setSearchMode] = useState<SearchMode>('contains');
  const [scopeOverride, setScopeOverride] = useState<string[] | null>(null);

  // A manual scope belongs to the table it was chosen on. Reset during render
  // rather than in an effect, so the first render of the new table already uses
  // the default scope instead of briefly searching the previous one.
  const scopeTableKey = `${namespace.database}\u0000${namespace.schema ?? ''}\u0000${tableName}`;
  const [lastScopeTableKey, setLastScopeTableKey] = useState(scopeTableKey);
  if (lastScopeTableKey !== scopeTableKey) {
    setLastScopeTableKey(scopeTableKey);
    setScopeOverride(null);
    setSearchMode('contains');
  }

  const searchColumns = useMemo(() => {
    const columns = scopeOverride ?? defaultSearchColumns(schema?.columns);
    return columns.length > 0 ? columns : undefined;
  }, [schema, scopeOverride]);

  // The index is proposed, never created here: DDL belongs to the query tab,
  // where the statement is visible and the usual guards apply.
  const handleCreateIndex = useCallback(
    (column: string) => {
      if (!onOpenQuery) return;
      const qualified = buildQualifiedTableName(namespace, tableName, driver);
      const sql = buildCreateIndexSQL(qualified, column, driver);
      if (!sql) {
        toast.error(t('grid.createIndexUnsupported'));
        return;
      }
      onOpenQuery(sql, namespace);
    },
    [driver, namespace, onOpenQuery, t, tableName]
  );

  // Keyset needs a total order. Only a primary key qualifies here: it is unique
  // and NOT NULL by definition, where a "unique" index may still be nullable and
  // would drop rows from the comparison.
  const keysetColumns = useMemo(() => {
    if (!driverCapabilities?.pagination?.keyset) return undefined;
    const pk = schema?.primary_key;
    return pk && pk.length > 0 ? pk : undefined;
  }, [driverCapabilities, schema]);

  const searchScope = useMemo(
    () => ({
      columns: schema?.columns ?? [],
      selected: searchColumns ?? [],
      mode: searchMode,
      cost: searchCost(schema, searchColumns, searchMode),
      onSelectedChange: setScopeOverride,
      onModeChange: setSearchMode,
    }),
    [schema, searchColumns, searchMode]
  );

  const {
    data,
    totalRows,
    totalRowsSource,
    totalRowsAsOf,
    loadedRows: infiniteLoadedRows,
    isLoading: loading,
    isFetchingMore,
    isCountingTotal,
    isComplete,
    windowExhausted,
    budgetExhausted,
    orderingGuarantee,
    error,
    cached,
    cachedAgeMs,
    fetchNextChunk,
    calculateExactTotal,
    cancelExactTotal,
    reload,
    refresh,
    updateCell,
    rowAnchors,
    insertRowLocally,
  } = useInfiniteTableData({
    sessionId,
    namespace,
    tableName,
    chunkSize: 100,
    sortColumn,
    sortDirection,
    searchTerm: debouncedSearchTerm,
    searchColumns,
    searchMode,
    maxOffsetWindow: driverCapabilities?.pagination?.max_offset_window,
    keysetColumns,
    primaryKey: schema?.primary_key ?? undefined,
    filters: infiniteScrollFilters,
    // The first page decides the ordering for the whole walk, and the unique
    // key it needs comes from the schema. Fetching before it resolves means
    // fetching that page twice and showing the second one in another order.
    enabled: schemaSettled,
  });

  const isNarrowed = Boolean(infiniteScrollFilters || debouncedSearchTerm);
  const viewOptions = useMemo<TableQueryOptions>(
    () => ({
      sort_column: sortColumn,
      sort_direction: sortDirection,
      search: debouncedSearchTerm || undefined,
      search_columns: searchColumns,
      search_mode: searchMode,
      keyset_columns: keysetColumns,
      filters: infiniteScrollFilters,
    }),
    [
      sortColumn,
      sortDirection,
      debouncedSearchTerm,
      searchColumns,
      searchMode,
      keysetColumns,
      infiniteScrollFilters,
    ]
  );
  // Without any of them, the query reads the same rows in one go.
  const exportView = useMemo(
    () => (isNarrowed || sortColumn ? { table: tableName, options: viewOptions } : undefined),
    [isNarrowed, sortColumn, tableName, viewOptions]
  );
  const maxOffsetWindow = driverCapabilities?.pagination?.max_offset_window ?? undefined;
  const readAllRows = useCallback(async () => {
    const rows = await readWholeTable(
      sessionId,
      namespace,
      tableName,
      viewOptions,
      maxOffsetWindow
    );
    return { ...rows, isPartial: rows.isPartial || isNarrowed };
  }, [sessionId, namespace, tableName, viewOptions, maxOffsetWindow, isNarrowed]);

  useEffect(() => {
    let cancelled = false;
    setSchema(null);
    setSchemaSettled(false);
    schemaCache
      .getTableSchema(namespace, tableName)
      .then(cachedSchema => {
        if (!cancelled && cachedSchema) setSchema(cachedSchema);
      })
      .catch(() => {})
      .finally(() => {
        // Settled, not successful: a table whose schema cannot be read still
        // has to open, without a stable order.
        if (!cancelled) setSchemaSettled(true);
      });
    return () => {
      cancelled = true;
    };
  }, [schemaCache, namespace, tableName]);

  // Analytics tracking
  useEffect(() => {
    if (data && lastTrackedViewKeyRef.current !== currentViewKey) {
      lastTrackedViewKeyRef.current = currentViewKey;
      recordTableVisit({ connectionId, namespace, tableName });
    }
  }, [connectionId, currentViewKey, data, driver, namespace, tableName]);

  useEffect(() => {
    const unsubscribe = subscribeSandboxPreferences(prefs => {
      setSandboxPrefs(prefs);
    });
    return unsubscribe;
  }, []);

  const validateSandboxChanges = useCallback(
    async (changes: SandboxChange[]) => {
      const warnings: string[] = [];
      const errors: string[] = [];

      const tableMap = new Map<
        string,
        { namespace: Namespace; tableName: string; schema?: TableSchema; changes: SandboxChange[] }
      >();

      for (const change of changes) {
        const key = `${change.namespace.database}:${change.namespace.schema ?? ''}:${change.tableName}`;
        const entry = tableMap.get(key);
        if (entry) {
          entry.changes.push(change);
          if (!entry.schema && change.schema) {
            entry.schema = change.schema;
          }
        } else {
          tableMap.set(key, {
            namespace: change.namespace,
            tableName: change.tableName,
            schema: change.schema,
            changes: [change],
          });
        }
      }

      for (const entry of tableMap.values()) {
        const currentSchema = await schemaCache.getTableSchema(entry.namespace, entry.tableName);
        const displayName = formatTableName(entry.namespace, entry.tableName);

        if (!currentSchema) {
          warnings.push(t('sandbox.validation.schemaMissing', { table: displayName }));
          continue;
        }

        if (entry.schema && !schemasCompatible(entry.schema, currentSchema)) {
          errors.push(t('sandbox.validation.schemaMismatch', { table: displayName }));
        }

        const hasWriteChanges = entry.changes.some(
          change => change.type === 'update' || change.type === 'delete'
        );

        if (
          hasWriteChanges &&
          (!currentSchema.primary_key || currentSchema.primary_key.length === 0)
        ) {
          warnings.push(t('sandbox.validation.noPrimaryKey', { table: displayName }));
        }

        for (const change of entry.changes) {
          if ((change.type === 'update' || change.type === 'delete') && !change.primaryKey) {
            errors.push(t('sandbox.validation.missingPrimaryKey', { table: displayName }));
            break;
          }
        }
      }

      return { warnings, errors };
    },
    [schemaCache, t]
  );

  const handleRefreshData = useCallback(() => {
    schemaCache.forceRefresh();
    refresh();
  }, [schemaCache, refresh]);

  useEffect(() => {
    window.addEventListener(UI_EVENT_REFRESH_TABLE, handleRefreshData);
    return () => window.removeEventListener(UI_EVENT_REFRESH_TABLE, handleRefreshData);
  }, [handleRefreshData]);

  useEffect(() => {
    return onTableChange(event => {
      if (
        event.tableName === tableName &&
        event.namespace.database === namespace.database &&
        (event.namespace.schema || '') === (namespace.schema || '')
      ) {
        reload();
      }
    });
  }, [reload, namespace.database, namespace.schema, tableName]);

  // Sandbox subscription
  useEffect(() => {
    const loadSandboxState = () => {
      setSandboxActive(isSandboxActive(sessionId));
      const changes = getChangesForTable(sessionId, namespace, tableName);
      setSandboxChanges(changes);
      if (sandboxPrefs.autoCollapsePanel && changes.length === 0) {
        setChangesPanelOpen(false);
      }
    };

    loadSandboxState();

    const unsubscribe = subscribeSandbox(changedSessionId => {
      if (changedSessionId === sessionId) {
        loadSandboxState();
      }
    });

    return unsubscribe;
  }, [sessionId, namespace, tableName, sandboxPrefs.autoCollapsePanel]);

  useEffect(() => {
    return () => {
      window.setTimeout(() => {
        const session = getSandboxSession(sessionId);
        if (session.isActive && session.changes.length === 0) {
          deactivateSandbox(sessionId);
        }
      }, 0);
    };
  }, [sessionId]);

  useEffect(() => {
    if (!connectionId) return;
    const backup = getSandboxBackup(connectionId);
    if (!backup || backup.changes.length === 0) return;
    const current = getSandboxSession(sessionId);
    if (current.changes.length > 0) return;
    setPendingBackup({ changes: backup.changes, savedAt: backup.savedAt });
    setRestoreBackupOpen(true);
  }, [connectionId, sessionId]);

  const canAddSandboxChange = useCallback(() => {
    return true;
  }, []);

  const handleSandboxInsert = useCallback(
    (newValues: Record<string, Value>) => {
      if (!canAddSandboxChange()) return;
      createInsertChange(sessionId, namespace, tableName, newValues, schema ?? undefined);
    },
    [sessionId, namespace, tableName, schema, canAddSandboxChange]
  );

  const handleSandboxUpdate = useCallback(
    (
      primaryKey: Record<string, Value>,
      oldValues: Record<string, Value>,
      newValues: Record<string, Value>
    ) => {
      if (!canAddSandboxChange()) return;
      createUpdateChange(
        sessionId,
        namespace,
        tableName,
        { columns: primaryKey },
        oldValues,
        newValues,
        schema ?? undefined
      );
    },
    [sessionId, namespace, tableName, schema, canAddSandboxChange]
  );

  const handleSandboxDelete = useCallback(
    (primaryKey: Record<string, Value>, oldValues: Record<string, Value>) => {
      if (!canAddSandboxChange()) return;
      createDeleteChange(
        sessionId,
        namespace,
        tableName,
        { columns: primaryKey },
        oldValues,
        schema ?? undefined
      );
    },
    [sessionId, namespace, tableName, schema, canAddSandboxChange]
  );

  const handleGenerateSQL = useCallback(async () => {
    setMigrationLoading(true);
    setMigrationError(null);

    try {
      const session = getSandboxSession(sessionId);
      const validation = await validateSandboxChanges(session.changes);

      if (validation.errors.length > 0) {
        setMigrationError(validation.errors.join('\n'));
        setMigrationLoading(false);
        return;
      }

      const changes: SandboxChangeDto[] = session.changes.map(c => ({
        change_type: c.type,
        namespace: c.namespace,
        table_name: c.tableName,
        primary_key: c.primaryKey,
        old_values: c.oldValues,
        new_values: c.newValues,
      }));

      const result = await generateMigrationSql(sessionId, changes);
      if (result.success && result.script) {
        const mergedWarnings = [...validation.warnings, ...(result.script.warnings ?? [])];
        setMigrationScript({
          ...result.script,
          warnings: mergedWarnings,
        });
        setMigrationChanges(session.changes);
        setMigrationPreviewOpen(true);
      } else {
        setMigrationError(result.error || 'Failed to generate SQL');
      }
    } catch (err) {
      setMigrationError(err instanceof Error ? err.message : 'Failed to generate SQL');
    } finally {
      setMigrationLoading(false);
    }
  }, [sessionId, validateSandboxChanges]);

  const handleApplySandbox = useCallback(
    async (acknowledged: boolean) => {
      const session = getSandboxSession(sessionId);
      if (JSON.stringify(session.changes) !== JSON.stringify(migrationChanges)) {
        return {
          success: false,
          applied_count: 0,
          applied_indices: [],
          outcome_unknown: false,
          error: t('sandbox.migration.previewChanged'),
          failed_changes: [],
        };
      }
      const validation = await validateSandboxChanges(migrationChanges);
      if (validation.errors.length > 0) {
        const error = validation.errors.join('\n');
        return {
          success: false,
          applied_count: 0,
          applied_indices: [],
          outcome_unknown: false,
          error,
          failed_changes: [],
        };
      }

      const changes: SandboxChangeDto[] = session.changes.map(c => ({
        change_type: c.type,
        namespace: c.namespace,
        table_name: c.tableName,
        primary_key: c.primaryKey,
        old_values: c.oldValues,
        new_values: c.newValues,
      }));

      const result = await applySandboxChanges(sessionId, changes, true, acknowledged);
      acknowledgeSandboxChanges(sessionId, session.changes, result.applied_indices);
      if (result.success && getSandboxSession(sessionId).changes.length === 0) {
        deactivateSandbox(sessionId);
        if (sandboxPrefs.autoCollapsePanel) setChangesPanelOpen(false);
      }
      if (result.applied_count > 0 || result.outcome_unknown) reload();

      return result;
    },
    [sessionId, migrationChanges, reload, sandboxPrefs.autoCollapsePanel, validateSandboxChanges, t]
  );

  const displayName = namespace.schema ? `${namespace.schema}.${tableName}` : tableName;

  const handleInsertClick = useCallback(() => {
    if (readOnly) {
      toast.error(t('environment.blocked'));
      return;
    }
    if (!mutationsSupported) {
      toast.error(t('grid.mutationsNotSupported'));
      return;
    }
    if (isDocument) {
      setDocEditorMode('insert');
      setDocEditorData('{}');
      setDocOriginalId(undefined);
      setDocEditorOpen(true);
      return;
    }

    setModalMode('insert');
    setSelectedRow(undefined);
    setRowModalRequested(true);
    setIsModalOpen(true);
  }, [isDocument, mutationsSupported, readOnly, t]);

  const handleResultsRowClick = useCallback(
    (row: Record<string, Value>) => {
      if (readOnly) {
        toast.error(t('environment.blocked'));
        return;
      }
      if (!mutationsSupported) {
        toast.error(t('grid.mutationsNotSupported'));
        return;
      }
      setModalMode('update');
      setSelectedRow(row);
      setRowModalRequested(true);
      setIsModalOpen(true);
    },
    [mutationsSupported, readOnly, t]
  );

  const handleEditDocument = useCallback(
    (doc: Record<string, unknown>, idValue?: Value) => {
      if (readOnly) {
        toast.error(t('environment.blocked'));
        return;
      }
      setDocEditorMode('edit');
      setDocEditorData(exactJsonText(doc, 2));
      setDocOriginalId(idValue);
      setDocEditorOpen(true);
    },
    [readOnly, t]
  );

  return (
    <div className="flex flex-col h-full bg-background rounded-lg border border-border shadow-sm overflow-hidden isolate [contain:paint]">
      <div className="flex items-center justify-between px-4 py-3 border-b border-border bg-muted/20">
        <div className="flex items-center gap-3">
          <div className="p-2 rounded-md bg-(--q-accent-soft) text-(--q-accent)">
            <Table size={18} />
          </div>
          <div>
            <h2 className="font-semibold text-foreground">{displayName}</h2>
            <div className="flex items-center gap-2 text-xs text-muted-foreground">
              <ContentBreadcrumb
                connectionName={connectionName}
                namespace={namespace}
                tableName={tableName}
              />
              {typeof schema?.row_count_estimate === 'number' && (
                <>
                  <span>•</span>
                  <span>
                    ~{schema.row_count_estimate.toLocaleString()} {t('table.rows')}
                  </span>
                </>
              )}
            </div>
          </div>
        </div>
        <div className="flex items-center gap-2">
          {supportsSandbox(driver) && (
            <SandboxToggle
              sessionId={sessionId}
              environment={environment}
              onToggle={active => {
                setSandboxActive(active);
                if (active) {
                  setChangesPanelOpen(true);
                }
              }}
            />
          )}

          {sandboxActive && sandboxChanges.length > 0 && (
            <Button
              variant="outline"
              size="sm"
              className="h-8"
              onClick={() => setChangesPanelOpen(true)}
            >
              {t('sandbox.changes.count', { count: sandboxChanges.length })}
            </Button>
          )}

          <Button
            variant="outline"
            size="sm"
            className="h-8 gap-1.5"
            disabled={readOnly || !mutationsSupported}
            title={
              readOnly
                ? t('environment.blocked')
                : !mutationsSupported
                  ? t('grid.mutationsNotSupported')
                  : undefined
            }
            onClick={handleInsertClick}
          >
            <Plus size={14} />
            {t('common.insert')}
          </Button>
          {onOpenTimeTravel && driverCapabilities?.row_history !== false && (
            <Button
              variant="ghost"
              size="sm"
              className="h-8 gap-1.5"
              onClick={() => onOpenTimeTravel(namespace, tableName)}
              title={t('timeTravel.viewHistory')}
            >
              <History size={14} />
            </Button>
          )}
          <Button variant="ghost" size="icon" onClick={onClose} className="h-8 w-8">
            <X size={16} />
          </Button>
        </div>
      </div>

      {/* Tabs */}
      <div
        data-tour="table-tabs"
        className="flex items-center gap-1 px-4 py-2 border-b border-border bg-muted/10"
      >
        <button
          type="button"
          className={cn(
            'px-3 py-1.5 text-sm font-medium rounded-md transition-colors',
            activeTab === 'data'
              ? 'bg-accent text-accent-foreground'
              : 'text-muted-foreground hover:text-foreground hover:bg-muted'
          )}
          onClick={() => handleTabChange('data')}
        >
          <span className="flex items-center gap-2">
            <Columns3 size={14} />
            {t('table.data')}
          </span>
        </button>
        {!isDocument && (
          <button
            type="button"
            className={cn(
              'px-3 py-1.5 text-sm font-medium rounded-md transition-colors',
              activeTab === 'structure'
                ? 'bg-accent text-accent-foreground'
                : 'text-muted-foreground hover:text-foreground hover:bg-muted'
            )}
            onClick={() => handleTabChange('structure')}
          >
            <span className="flex items-center gap-2">
              <Key size={14} />
              {t('table.structure')}
            </span>
          </button>
        )}
        <button
          type="button"
          className={cn(
            'px-3 py-1.5 text-sm font-medium rounded-md transition-colors',
            activeTab === 'info'
              ? 'bg-accent text-accent-foreground'
              : 'text-muted-foreground hover:text-foreground hover:bg-muted'
          )}
          onClick={() => handleTabChange('info')}
        >
          <span className="flex items-center gap-2">
            <Info size={14} />
            {t('table.info')}
          </span>
        </button>
        <div className="ml-auto flex items-center gap-1">
          {activeTab === 'data' && cached ? (
            <CacheBadge ageMs={cachedAgeMs ?? 0} onRefresh={handleRefreshData} />
          ) : (
            <button
              type="button"
              onClick={handleRefreshData}
              aria-label={t('titlebar.menu.data.refresh')}
              title={t('titlebar.menu.data.refresh')}
              className="flex items-center justify-center rounded-md p-1.5 text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"
            >
              <RefreshCw size={14} className={cn(loading && 'animate-spin')} />
            </button>
          )}
        </div>
      </div>

      {/* Content */}
      <div data-tour="table-data" className="flex-1 overflow-auto p-4">
        {loading && !data ? (
          <div className="flex items-center justify-center h-full gap-2 text-muted-foreground">
            <Loader2 size={20} className="animate-spin" />
            <span>{t('table.loading')}</span>
          </div>
        ) : error ? (
          <div className="flex items-center gap-3 p-4 rounded-md bg-error/10 border border-error/20 text-error">
            <AlertCircle size={18} />
            <pre className="text-sm font-mono whitespace-pre-wrap">{error}</pre>
          </div>
        ) : activeTab === 'data' ? (
          <ResultsViewer
            result={data}
            driver={driver}
            sessionId={sessionId}
            connectionId={connectionId}
            environment={environment}
            readOnly={readOnly}
            connectionName={connectionName}
            connectionDatabase={connectionDatabase}
            onRowsDeleted={reload}
            namespace={namespace}
            tableName={tableName}
            tableSchema={schema}
            primaryKey={schema?.primary_key ?? undefined}
            mutationsSupported={mutationsSupported}
            initialFilter={searchFilter?.value}
            onRowsUpdated={reload}
            onUpdateCell={updateCell}
            rowAnchors={rowAnchors}
            onOpenRelatedTable={onOpenRelatedTable}
            sandboxMode={sandboxActive}
            pendingChanges={sandboxChanges}
            sandboxDeleteDisplay={sandboxPrefs.deleteDisplay}
            onSandboxUpdate={handleSandboxUpdate}
            onSandboxDelete={handleSandboxDelete}
            exportQuery={streamingExportQuery}
            exportView={exportView}
            onReadAll={readAllRows}
            exportNamespace={namespace}
            infiniteScrollTotalRows={totalRows}
            infiniteScrollTotalRowsSource={totalRowsSource}
            infiniteScrollTotalRowsAsOf={totalRowsAsOf}
            infiniteScrollLoadedRows={infiniteLoadedRows}
            infiniteScrollIsFetchingMore={isFetchingMore}
            infiniteScrollIsCountingTotal={isCountingTotal}
            infiniteScrollIsComplete={isComplete}
            infiniteScrollWindowExhausted={windowExhausted}
            infiniteScrollBudgetExhausted={budgetExhausted}
            infiniteScrollOrderingGuarantee={orderingGuarantee}
            onFetchMore={fetchNextChunk}
            onCalculateExactTotal={calculateExactTotal}
            onCancelExactTotal={cancelExactTotal}
            infiniteScrollCancelSupport={driverCapabilities?.cancel}
            searchScope={searchScope}
            onCreateIndex={onOpenQuery ? handleCreateIndex : undefined}
            serverSortColumn={sortColumn}
            serverSortDirection={sortDirection}
            onServerSortChange={handleServerSortChange}
            serverSearchTerm={searchTerm}
            onServerSearchChange={handleServerSearchChange}
            onServerColumnFiltersChange={handleServerColumnFiltersChange}
            onRowClick={handleResultsRowClick}
            database={namespace.database}
            collection={tableName}
            onEditDocument={handleEditDocument}
          />
        ) : activeTab === 'structure' ? (
          <StructureTable schema={schema} />
        ) : (
          <TableInfoPanel
            sessionId={sessionId}
            namespace={namespace}
            tableName={tableName}
            driver={driver}
            schema={schema}
            environment={environment}
            readOnly={readOnly}
            onRefreshSchema={async () => {
              schemaCache.invalidateTable(namespace, tableName);
              const refreshed = await schemaCache.getTableSchema(namespace, tableName);
              if (refreshed) setSchema(refreshed);
            }}
          />
        )}
      </div>

      {schema && !isDocument && rowModalRequested && (
        <Suspense fallback={null}>
          <RowModal
            isOpen={isModalOpen}
            onClose={() => setIsModalOpen(false)}
            mode={modalMode}
            sessionId={sessionId}
            namespace={namespace}
            tableName={tableName}
            schema={schema}
            driver={driver}
            environment={environment}
            connectionName={connectionName}
            connectionDatabase={connectionDatabase}
            readOnly={readOnly}
            initialData={selectedRow}
            maskedColumns={
              new Set(data?.columns.filter(column => column.masked).map(column => column.name))
            }
            onSuccess={reload}
            onInsertSuccess={insertRowLocally}
            sandboxMode={sandboxActive}
            onSandboxInsert={handleSandboxInsert}
            onSandboxUpdate={handleSandboxUpdate}
          />
        </Suspense>
      )}

      {isDocument && (
        <DocumentEditorModal
          isOpen={docEditorOpen}
          onClose={() => setDocEditorOpen(false)}
          mode={docEditorMode}
          sessionId={sessionId}
          database={namespace.database}
          collection={tableName}
          initialData={docEditorData}
          originalId={docOriginalId}
          onSuccess={reload}
          readOnly={readOnly}
          environment={environment}
          connectionName={connectionName}
          connectionDatabase={connectionDatabase}
        />
      )}

      {connectionId && (
        <Dialog
          open={restoreBackupOpen}
          onOpenChange={open => {
            setRestoreBackupOpen(open);
            if (!open) {
              setPendingBackup(null);
            }
          }}
        >
          {/* The next change would replace them: the user has to choose. */}
          <DialogContent
            className="max-w-md [&>button]:hidden"
            onEscapeKeyDown={event => event.preventDefault()}
            onInteractOutside={event => event.preventDefault()}
          >
            <DialogHeader>
              <DialogTitle>{t('sandbox.restore.title')}</DialogTitle>
            </DialogHeader>
            <div className="text-sm text-muted-foreground space-y-2">
              <p>
                {t('sandbox.restore.message', {
                  count: pendingBackup?.changes.length ?? 0,
                })}
              </p>
              {pendingBackup?.savedAt && (
                <p>
                  {t('sandbox.restore.savedAt', {
                    date: new Date(pendingBackup.savedAt).toLocaleString(),
                  })}
                </p>
              )}
            </div>
            <DialogFooter className="gap-2">
              <Button
                variant="outline"
                onClick={() => {
                  clearSandboxBackup(connectionId);
                  setRestoreBackupOpen(false);
                }}
              >
                {t('sandbox.restore.discard')}
              </Button>
              <Button
                onClick={() => {
                  if (pendingBackup?.changes?.length) {
                    importChanges(sessionId, pendingBackup.changes);
                    activateSandbox(sessionId);
                  }
                  setRestoreBackupOpen(false);
                }}
              >
                {t('sandbox.restore.restore')}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}

      {/* Sandbox Changes Panel */}
      <ChangesPanel
        sessionId={sessionId}
        isOpen={changesPanelOpen}
        onClose={() => setChangesPanelOpen(false)}
        onGenerateSQL={handleGenerateSQL}
        environment={environment}
      />

      {/* Migration Preview Modal */}
      <MigrationPreview
        isOpen={migrationPreviewOpen}
        onClose={() => setMigrationPreviewOpen(false)}
        script={migrationScript}
        loading={migrationLoading}
        error={migrationError}
        environment={environment}
        dialect={driver}
        onApply={handleApplySandbox}
      />
    </div>
  );
}

interface StructureTableProps {
  schema: TableSchema | null;
}

function StructureTable({ schema }: StructureTableProps) {
  const { t } = useTranslation();

  if (!schema || schema.columns.length === 0) {
    return (
      <div className="flex items-center justify-center h-40 text-muted-foreground text-sm">
        {t('table.noSchema')}
      </div>
    );
  }

  return (
    <div className="border border-border rounded-md overflow-hidden">
      {/* Header */}
      <div className="flex items-center bg-muted/50 border-b border-border text-xs font-semibold text-muted-foreground uppercase tracking-wider">
        <div className="w-8 p-2 text-center">#</div>
        <div className="flex-1 p-2">{t('table.column')}</div>
        <div className="w-40 p-2">{t('table.type')}</div>
        <div className="w-24 p-2 text-center">{t('table.nullable')}</div>
        <div className="w-48 p-2">{t('table.default')}</div>
      </div>

      {/* Rows */}
      {schema.columns.map((col, idx) => (
        <div
          key={col.name}
          className="flex items-center border-b border-border last:border-b-0 hover:bg-muted/30 transition-colors text-sm"
        >
          <div className="w-8 p-2 text-center text-muted-foreground text-xs">{idx + 1}</div>
          <div className="flex-1 p-2 font-mono flex items-center gap-2">
            {col.is_primary_key && <Key size={12} className="text-warning shrink-0" />}
            <span className={cn(col.is_primary_key && 'font-semibold')}>{col.name}</span>
          </div>
          <div className="w-40 p-2 font-mono text-xs text-accent truncate" title={col.data_type}>
            {col.data_type}
          </div>
          <div className="w-24 p-2 text-center">
            {col.nullable ? (
              <span className="text-muted-foreground">NULL</span>
            ) : (
              <span className="text-foreground font-medium">NOT NULL</span>
            )}
          </div>
          <div className="w-48 p-2 font-mono text-xs text-muted-foreground truncate">
            {col.default_value || '—'}
          </div>
        </div>
      ))}

      {/* Primary Key Info */}
      {schema.primary_key && schema.primary_key.length > 0 && (
        <div className="flex items-center gap-2 p-3 bg-warning/10 border-t border-warning/20 text-sm">
          <Hash size={14} className="text-warning" />
          <span className="text-muted-foreground">{t('table.primaryKey')}:</span>
          <span className="font-mono font-medium">{schema.primary_key.join(', ')}</span>
        </div>
      )}
    </div>
  );
}

interface TableStats {
  sizeBytes?: number;
  sizeFormatted?: string;
  rowCount?: number;
  rowCountSource?: TotalRowsSource;
  indexCount?: number;
  indexes?: Array<{
    name: string;
    columns: string;
    size?: string;
  }>;
  lastVacuum?: string;
  lastAnalyze?: string;
}

interface TableInfoPanelProps {
  sessionId: string;
  namespace: Namespace;
  tableName: string;
  driver: string;
  schema: TableSchema | null;
  environment?: Environment;
  readOnly?: boolean;
  onRefreshSchema?: () => void | Promise<void>;
}

function TableInfoPanel({
  sessionId,
  namespace,
  tableName,
  driver,
  schema,
  environment = 'development',
  readOnly = false,
  onRefreshSchema,
}: TableInfoPanelProps) {
  const { t } = useTranslation();
  const [stats, setStats] = useState<TableStats>({});
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [indexDialogOpen, setIndexDialogOpen] = useState(false);
  const [dropTarget, setDropTarget] = useState<string | null>(null);
  const [dropLoading, setDropLoading] = useState(false);

  const driverMeta = getDriverMetadata(driver);
  const hypertable = useHypertables(sessionId, namespace, driver).find(h => h.name === tableName);
  const loadStats = useCallback(async () => {
    setLoading(true);
    setError(null);

    try {
      const schemaName = namespace.schema || 'public';
      const newStats: TableStats = {};

      // One cheap, labelled count for every driver. Opening the tab must not
      // fire an unbounded COUNT(*), and the engine estimates that MySQL and
      // MongoDB used to surface here were presented as exact totals.
      const countResult = await queryTable(sessionId, namespace, tableName, {
        page: 1,
        page_size: 1,
        count_mode: 'estimated',
      });
      if (countResult.success && countResult.result?.total_rows != null) {
        newStats.rowCount = countResult.result.total_rows;
        newStats.rowCountSource = countResult.result.total_rows_source ?? undefined;
      }

      if (driverMeta.supportsSQL) {
        // PostgreSQL stats query
        if (driver === Driver.Postgres || driver === Driver.YugabyteDb) {
          //TODO : à passer en backend ?
          const sizeQuery = `
            SELECT pg_total_relation_size('"${schemaName}"."${tableName}"') as total_bytes,
                   pg_size_pretty(pg_total_relation_size('"${schemaName}"."${tableName}"')) as size_pretty
          `;
          const sizeResult = await executeQuery(sessionId, sizeQuery);
          if (sizeResult.success && sizeResult.result?.rows[0]) {
            const row = sizeResult.result.rows[0].values;
            newStats.sizeBytes = row[0] as number;
            newStats.sizeFormatted = row[1] as string;
          }

          // Indexes
          const indexQuery = `
            SELECT indexname, indexdef
            FROM pg_indexes
            WHERE schemaname = '${schemaName}' AND tablename = '${tableName}'
            ORDER BY indexname
          `;
          const indexResult = await executeQuery(sessionId, indexQuery);
          if (indexResult.success && indexResult.result) {
            newStats.indexes = indexResult.result.rows.map(row => ({
              name: row.values[0] as string,
              columns: (row.values[1] as string).replace(/.*\((.*?)\).*/, '$1'),
            }));
            newStats.indexCount = newStats.indexes.length;
          }

          // Last vacuum/analyze
          const maintenanceQuery = `
            SELECT last_vacuum, last_analyze
            FROM pg_stat_user_tables
            WHERE schemaname = '${schemaName}' AND relname = '${tableName}'
          `;
          const maintenanceResult = await executeQuery(sessionId, maintenanceQuery);
          if (maintenanceResult.success && maintenanceResult.result?.rows[0]) {
            const row = maintenanceResult.result.rows[0].values;
            newStats.lastVacuum = (row[0] as string) || undefined;
            newStats.lastAnalyze = (row[1] as string) || undefined;
          }
        }
        // MySQL/MariaDB
        else if (isMySqlFamily(driver)) {
          const statsQuery = `
            SELECT data_length + index_length as total_bytes
            FROM information_schema.tables 
            WHERE table_schema = '${namespace.database}' AND table_name = '${tableName}'
          `;
          const statsResult = await executeQuery(sessionId, statsQuery);
          if (statsResult.success && statsResult.result?.rows[0]) {
            const row = statsResult.result.rows[0].values;
            newStats.sizeBytes = row[0] as number;
            newStats.sizeFormatted = formatBytes(row[0] as number);
          }

          // Indexes
          const indexQuery = `SHOW INDEX FROM \`${tableName}\``;
          const indexResult = await executeQuery(sessionId, indexQuery);
          if (indexResult.success && indexResult.result) {
            const indexMap = new Map<string, string[]>();
            for (const row of indexResult.result.rows) {
              const name = row.values[2] as string;
              const col = row.values[4] as string;
              if (!indexMap.has(name)) indexMap.set(name, []);
              indexMap.get(name)?.push(col);
            }
            newStats.indexes = Array.from(indexMap.entries()).map(([name, cols]) => ({
              name,
              columns: cols.join(', '),
            }));
            newStats.indexCount = newStats.indexes.length;
          }
        }
      } else if (isDocumentDatabase(driver) && schema) {
        newStats.indexes = schema.indexes.map(idx => ({
          name: idx.name,
          columns: idx.columns.join(', '),
        }));
        newStats.indexCount = schema.indexes.length;
      }

      setStats(newStats);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to load stats');
    } finally {
      setLoading(false);
    }
  }, [sessionId, namespace, tableName, driver, driverMeta, schema]);

  useEffect(() => {
    loadStats();
  }, [loadStats]);

  if (loading) {
    return (
      <div className="flex items-center justify-center h-40 gap-2 text-muted-foreground">
        <Loader2 size={20} className="animate-spin" />
        <span>{t('common.loading')}</span>
      </div>
    );
  }

  if (error) {
    return (
      <div className="flex items-center gap-3 p-4 rounded-md bg-error/10 border border-error/20 text-error">
        <AlertCircle size={18} />
        <span className="text-sm">{error}</span>
      </div>
    );
  }

  return (
    <div className="space-y-4">
      {/* Overview Stats */}
      <div className="grid grid-cols-2 md:grid-cols-4 gap-4">
        <StatCard
          icon={<HardDrive size={16} />}
          label={t('tableInfo.size')}
          value={stats.sizeFormatted || '—'}
        />
        <StatCard
          icon={<List size={16} />}
          label={t('tableInfo.rowCount')}
          value={
            stats.rowCount === undefined
              ? '—'
              : stats.rowCountSource === 'estimated'
                ? `~${stats.rowCount.toLocaleString()}`
                : stats.rowCount.toLocaleString()
          }
          hint={
            stats.rowCountSource === 'estimated' ? t('grid.infiniteScroll.estimateHint') : undefined
          }
        />
        <StatCard
          icon={<Key size={16} />}
          label={t('tableInfo.columnCount')}
          value={schema?.columns.length?.toString() || '—'}
        />
        <StatCard
          icon={<Hash size={16} />}
          label={t('tableInfo.indexCount')}
          value={stats.indexCount?.toString() || '—'}
        />
      </div>

      {/* Indexes */}
      {(stats.indexes && stats.indexes.length > 0) || isDocumentDatabase(driver) ? (
        <div className="border border-border rounded-md overflow-hidden">
          <div className="px-3 py-2 bg-muted/50 border-b border-border flex items-center justify-between">
            <span className="text-xs font-semibold text-muted-foreground uppercase">
              {t('tableInfo.indexes')}
            </span>
            {isDocumentDatabase(driver) && !readOnly && (
              <Button
                variant="ghost"
                size="sm"
                className="h-7 px-2 text-xs"
                onClick={() => setIndexDialogOpen(true)}
              >
                <Plus size={14} className="mr-1" />
                {t('mongoIndex.new')}
              </Button>
            )}
          </div>
          <div className="divide-y divide-border">
            {stats.indexes?.map(idx => (
              <div key={idx.name} className="flex items-center justify-between px-3 py-2 text-sm">
                <span className="font-mono font-medium">{idx.name}</span>
                <div className="flex items-center gap-3">
                  <span className="text-muted-foreground font-mono text-xs">{idx.columns}</span>
                  {isDocumentDatabase(driver) && !readOnly && idx.name !== '_id_' && (
                    <Button
                      variant="ghost"
                      size="sm"
                      className="h-6 w-6 p-0 text-muted-foreground hover:text-error"
                      onClick={() => setDropTarget(idx.name)}
                      aria-label={t('mongoIndex.drop')}
                    >
                      <Trash2 size={14} />
                    </Button>
                  )}
                </div>
              </div>
            ))}
            {isDocumentDatabase(driver) && (!stats.indexes || stats.indexes.length === 0) && (
              <div className="px-3 py-3 text-sm text-muted-foreground italic">
                {t('mongoIndex.emptyState')}
              </div>
            )}
          </div>
        </div>
      ) : null}

      {hypertable && (
        <Suspense fallback={null}>
          <HypertableInfoSection hypertable={hypertable} />
        </Suspense>
      )}

      {/* Maintenance Info (PostgreSQL) */}
      {(stats.lastVacuum || stats.lastAnalyze) && (
        <div className="border border-border rounded-md overflow-hidden">
          <div className="px-3 py-2 bg-muted/50 border-b border-border text-xs font-semibold text-muted-foreground uppercase">
            {t('tableInfo.maintenance')}
          </div>
          <div className="px-3 py-2 space-y-1 text-sm">
            {stats.lastVacuum && (
              <div className="flex items-center gap-2">
                <Clock size={14} className="text-muted-foreground" />
                <span className="text-muted-foreground">{t('tableInfo.lastVacuum')}:</span>
                <span className="font-mono text-xs">{stats.lastVacuum}</span>
              </div>
            )}
            {stats.lastAnalyze && (
              <div className="flex items-center gap-2">
                <Clock size={14} className="text-muted-foreground" />
                <span className="text-muted-foreground">{t('tableInfo.lastAnalyze')}:</span>
                <span className="font-mono text-xs">{stats.lastAnalyze}</span>
              </div>
            )}
          </div>
        </div>
      )}

      {isDocumentDatabase(driver) && (
        <>
          <IndexDialog
            isOpen={indexDialogOpen}
            onClose={() => setIndexDialogOpen(false)}
            onSuccess={() => {
              void onRefreshSchema?.();
            }}
            sessionId={sessionId}
            database={namespace.database}
            collection={tableName}
            fieldSuggestions={schema?.columns.map(c => c.name).filter(n => n !== '_id') ?? []}
            environment={environment}
          />
          <DangerConfirmDialog
            open={dropTarget !== null}
            onOpenChange={open => !open && setDropTarget(null)}
            title={t('mongoIndex.dropTitle')}
            description={t('mongoIndex.dropDesc', {
              name: dropTarget ?? '',
              collection: tableName,
            })}
            confirmLabel={t('mongoIndex.drop')}
            confirmationLabel={environment === 'production' ? (dropTarget ?? undefined) : undefined}
            loading={dropLoading}
            onConfirm={async () => {
              if (!dropTarget) return;
              setDropLoading(true);
              try {
                const res = await executeQuery(
                  sessionId,
                  JSON.stringify({
                    operation: 'dropIndex',
                    database: namespace.database,
                    collection: tableName,
                    name: dropTarget,
                  }),
                  { acknowledgedDangerous: environment !== 'development' }
                );
                if (res.success) {
                  toast.success(t('mongoIndex.dropped'));
                  setDropTarget(null);
                  await onRefreshSchema?.();
                } else {
                  toast.error(res.error ?? t('common.unknownError'));
                }
              } catch (e) {
                toast.error(e instanceof Error ? e.message : t('common.unknownError'));
              } finally {
                setDropLoading(false);
              }
            }}
          />
        </>
      )}
    </div>
  );
}

interface StatCardProps {
  icon: React.ReactNode;
  label: string;
  value: string;
  hint?: string;
}

function StatCard({ icon, label, value, hint }: StatCardProps) {
  return (
    <div
      title={hint}
      className="flex items-center gap-3 p-3 rounded-md border border-border bg-muted/20"
    >
      <div className="text-muted-foreground">{icon}</div>
      <div>
        <div className="text-xs text-muted-foreground">{label}</div>
        <div className="text-sm font-semibold">{value}</div>
      </div>
    </div>
  );
}
