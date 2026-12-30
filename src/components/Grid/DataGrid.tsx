// SPDX-License-Identifier: Apache-2.0

import {
  type ColumnDef,
  type ColumnFiltersState,
  type ColumnPinningState,
  createColumnHelper,
  type FilterFn,
  getCoreRowModel,
  getFilteredRowModel,
  getPaginationRowModel,
  getSortedRowModel,
  type PaginationState,
  type RowSelectionState,
  type SortingState,
  useReactTable,
  type VisibilityState,
} from '@tanstack/react-table';
import { useVirtualizer } from '@tanstack/react-virtual';
import { CheckCircle2, Pencil } from 'lucide-react';
import {
  lazy,
  Suspense,
  useCallback,
  useDeferredValue,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { useTranslation } from 'react-i18next';
import { StreamingExportDialog } from '@/components/Export/StreamingExportDialog';
import { DangerConfirmDialog } from '@/components/Guard/DangerConfirmDialog';
import {
  ShareExportDialog,
  type ShareExportDialogRequest,
} from '@/components/Share/ShareExportDialog';
import { Checkbox } from '@/components/ui/checkbox';
import { useShareLinks } from '@/hooks/useShareLinks';
import { useStreamingExport } from '@/hooks/useStreamingExport';
import { BULK_EDIT_CORE_LIMIT } from '@/lib/bulkEdit';
import { type Driver, getDriverMetadata } from '@/lib/connection/drivers';
import { type ExportDataDetail, UI_EVENT_EXPORT_DATA } from '@/lib/events/uiEvents';
import type { ExportConfig, TableView } from '@/lib/export';
import { indexedLeadingColumns } from '@/lib/query/indexCost';
import type { RowAnchorReason, TableCellUpdateHandler } from '@/lib/query/tableRowUpdate';
import { applyOverlay, emptyOverlayResult, type OverlayResult } from '@/lib/sandbox/sandboxOverlay';
import type { SandboxChange, SandboxDeleteDisplay } from '@/lib/sandbox/sandboxTypes';
import { createQueryTab } from '@/lib/tabs';
import type {
  CancelSupport,
  ColumnFilter,
  Environment,
  Namespace,
  OrderingGuarantee,
  QueryResult,
  RelationFilter,
  SnapshotRows,
  SortDirection,
  TableSchema,
  TotalRowsSource,
  Value,
} from '@/lib/tauri';
import { useAiPreferences } from '@/providers/AiPreferencesProvider';
import { useLicense } from '@/providers/LicenseProvider';
import { useTabActions } from '@/providers/TabProvider';
import { DataGridColumnHeader } from './DataGridColumnHeader';
import { DataGridHeader } from './DataGridHeader';
import { DataGridPagination } from './DataGridPagination';
import { DataGridStatusBar } from './DataGridStatusBar';
import { DataGridTableBody } from './DataGridTableBody';
import { DataGridTableHeader } from './DataGridTableHeader';
import { DataGridToolbar } from './DataGridToolbar';
import { DeleteConfirmDialog } from './DeleteConfirmDialog';
import { EditableDataCell } from './EditableDataCell';
import type { GridColumnFilterValue } from './GridColumnFilter';
import { useColumnMasking } from './hooks/useColumnMasking';
import { useDataGridCopy } from './hooks/useDataGridCopy';
import { useDataGridDelete } from './hooks/useDataGridDelete';
import { useDataGridExport } from './hooks/useDataGridExport';
import { useForeignKeyPeek } from './hooks/useForeignKeyPeek';
import { useInlineEdit } from './hooks/useInlineEdit';
import { NaturalLanguageFilterBar } from './NaturalLanguageFilterBar';
import type { SearchScopeState } from './SearchScopeControl';
import {
  compareCells,
  convertToRowDataIncremental,
  distinctColumns,
  formatValue,
  type RowData,
  type RowDataCache,
  stableRowId,
} from './utils/dataGridUtils';

const BulkEditDialog = lazy(() =>
  import('./BulkEditDialog').then(module => ({ default: module.BulkEditDialog }))
);
const DataGeneratorDialog = lazy(() =>
  import('./DataGeneratorDialog').then(module => ({ default: module.DataGeneratorDialog }))
);
const SaveSnapshotDialog = lazy(() =>
  import('@/components/Snapshot/SaveSnapshotDialog').then(module => ({
    default: module.SaveSnapshotDialog,
  }))
);

const EMPTY_OVERLAY_RESULT: OverlayResult = {
  result: {
    columns: [],
    rows: [],
    affected_rows: undefined,
    execution_time_ms: 0,
  },
  rowMetadata: new Map(),
  stats: {
    insertedRows: 0,
    modifiedRows: 0,
    deletedRows: 0,
    hiddenRows: 0,
  },
};

const columnFilterFn: FilterFn<RowData> = (row, columnId, raw) => {
  const fv = raw as GridColumnFilterValue | undefined;
  if (!fv || !fv.value) return true;
  const cellStr = formatValue(row.getValue(columnId) as Value);
  const needle = fv.value;
  switch (fv.operator) {
    case 'eq':
      return cellStr.toLowerCase() === needle.toLowerCase();
    case 'neq':
      return cellStr.toLowerCase() !== needle.toLowerCase();
    case 'regex':
      try {
        return new RegExp(needle, fv.regex_flags ?? '').test(cellStr);
      } catch {
        return true;
      }
    default:
      return cellStr.toLowerCase().includes(needle.toLowerCase());
  }
};

interface DataGridProps {
  result: QueryResult | null;
  height?: number;
  sessionId?: string;
  namespace?: Namespace;
  tableName?: string;
  tableSchema?: TableSchema | null;
  primaryKey?: string[];
  environment?: Environment;
  readOnly?: boolean;
  mutationsSupported?: boolean;
  connectionName?: string;
  connectionDatabase?: string;
  initialFilter?: string;
  onRowsDeleted?: () => void;
  onRowClick?: (row: RowData) => void;
  onRowsUpdated?: () => void;
  onUpdateCell?: TableCellUpdateHandler;
  rowAnchors?: ReadonlyMap<number, RowAnchorReason>;
  onOpenRelatedTable?: (
    namespace: Namespace,
    tableName: string,
    relationFilter?: RelationFilter
  ) => void;
  sandboxMode?: boolean;
  pendingChanges?: SandboxChange[];
  sandboxDeleteDisplay?: SandboxDeleteDisplay;
  onSandboxUpdate?: (
    primaryKey: Record<string, Value>,
    oldValues: Record<string, Value>,
    newValues: Record<string, Value>
  ) => void;
  onSandboxDelete?: (primaryKey: Record<string, Value>, oldValues: Record<string, Value>) => void;
  infiniteScrollTotalRows?: number | null;
  infiniteScrollTotalRowsSource?: TotalRowsSource | null;
  infiniteScrollTotalRowsAsOf?: number | null;
  infiniteScrollLoadedRows?: number;
  infiniteScrollIsFetchingMore?: boolean;
  infiniteScrollIsCountingTotal?: boolean;
  infiniteScrollIsComplete?: boolean;
  infiniteScrollWindowExhausted?: boolean;
  infiniteScrollBudgetExhausted?: boolean;
  infiniteScrollOrderingGuarantee?: OrderingGuarantee;
  onFetchMore?: () => void;
  onCalculateExactTotal?: () => void;
  onCancelExactTotal?: () => void;
  infiniteScrollCancelSupport?: CancelSupport;
  searchScope?: SearchScopeState;
  onCreateIndex?: (column: string) => void;
  serverSortColumn?: string;
  serverSortDirection?: SortDirection;
  onServerSortChange?: (column?: string, direction?: SortDirection) => void;
  serverSearchTerm?: string;
  onServerSearchChange?: (term: string) => void;
  onServerColumnFiltersChange?: (filters: ColumnFilter[]) => void;
  exportQuery?: string;
  exportView?: TableView;
  /** Reads the rows that the grid has not loaded yet, for a snapshot. */
  onReadAll?: () => Promise<SnapshotRows>;
  /** The result holds only a part of the rows. */
  isPartial?: boolean;
  onExplainResultWithAi?: (query: string, summary: string) => void;
  footerMode?: 'auto' | 'pagination' | 'infinite' | 'none';
  /** SQL dialect for embedded previews (Bulk Edit, etc.). Defaults to Postgres. */
  driver?: Driver;
  /** Saved connection behind the result, for masking rules. */
  connectionId?: string;
}

export function DataGrid({
  result: givenResult,
  sessionId,
  namespace,
  tableName,
  tableSchema,
  primaryKey,
  environment = 'development',
  readOnly = false,
  mutationsSupported = true,
  connectionName,
  connectionDatabase,
  initialFilter,
  onRowsDeleted,
  onRowClick,
  onRowsUpdated,
  onUpdateCell,
  rowAnchors,
  onOpenRelatedTable,
  sandboxMode = false,
  pendingChanges = [],
  sandboxDeleteDisplay = 'strikethrough',
  onSandboxUpdate,
  onSandboxDelete,
  infiniteScrollTotalRows,
  infiniteScrollTotalRowsSource,
  infiniteScrollTotalRowsAsOf,
  infiniteScrollLoadedRows,
  infiniteScrollIsFetchingMore,
  infiniteScrollIsCountingTotal,
  infiniteScrollIsComplete,
  infiniteScrollWindowExhausted,
  infiniteScrollBudgetExhausted,
  infiniteScrollOrderingGuarantee,
  onFetchMore,
  onCalculateExactTotal,
  onCancelExactTotal,
  infiniteScrollCancelSupport,
  searchScope,
  onCreateIndex,
  serverSortColumn,
  serverSortDirection,
  onServerSortChange,
  serverSearchTerm,
  onServerSearchChange,
  onServerColumnFiltersChange,
  exportQuery,
  exportView,
  onReadAll,
  isPartial = false,
  onExplainResultWithAi,
  footerMode = 'auto',
  driver,
  connectionId,
}: DataGridProps) {
  const { t } = useTranslation();

  const [sorting, setSorting] = useState<SortingState>([]);
  const [rowSelection, setRowSelection] = useState<RowSelectionState>({});
  const selectionScope = JSON.stringify([
    sessionId,
    namespace?.database,
    namespace?.schema,
    tableName,
  ]);
  const selectionScopeRef = useRef(selectionScope);
  useEffect(() => {
    if (selectionScopeRef.current !== selectionScope) {
      selectionScopeRef.current = selectionScope;
      setRowSelection({});
    }
  }, [selectionScope]);
  const [pagination, setPagination] = useState<PaginationState>({
    pageIndex: 0,
    pageSize: 50,
  });
  const [internalGlobalFilter, setInternalGlobalFilter] = useState(initialFilter ?? '');
  const initialFilterRef = useRef<string | undefined>(undefined);
  // Keyed on the loaded count, not the total: a count-free page has no total.
  const isInfiniteScrollMode = infiniteScrollLoadedRows !== undefined;
  const isServerSideMode = isInfiniteScrollMode;
  const resolvedFooterMode =
    footerMode === 'auto' ? (isInfiniteScrollMode ? 'infinite' : 'pagination') : footerMode;
  // Pages without a pager would hide every row past the first one.
  const isPaginated = resolvedFooterMode === 'pagination';
  const noopServerSearchChange = useCallback((_term: string) => {}, []);
  const globalFilter = isServerSideMode ? (serverSearchTerm ?? '') : internalGlobalFilter;
  const setGlobalFilter = isServerSideMode
    ? (onServerSearchChange ?? noopServerSearchChange)
    : setInternalGlobalFilter;
  // Filtering the full in-memory result runs on the deferred value so typing in
  // the filter box stays responsive on large result sets; the input itself is
  // still controlled by the immediate `globalFilter`.
  const deferredGlobalFilter = useDeferredValue(globalFilter);

  const [columnVisibility, setColumnVisibility] = useState<VisibilityState>({});
  const [columnPinning, setColumnPinning] = useState<ColumnPinningState>({
    left: [],
    right: [],
  });
  const [columnFilters, setColumnFilters] = useState<ColumnFiltersState>([]);
  const [showFilters, setShowFilters] = useState(false);
  const [bulkEditDialogOpen, setBulkEditDialogOpen] = useState(false);
  const [dataGenDialogOpen, setDataGenDialogOpen] = useState(false);
  const [dataGenRequested, setDataGenRequested] = useState(false);
  const isServerSideSorting = isServerSideMode;

  useEffect(() => {
    if (!isServerSideSorting) return;

    if (!serverSortColumn || !serverSortDirection) {
      setSorting([]);
      return;
    }

    setSorting([
      {
        id: serverSortColumn,
        desc: serverSortDirection === 'desc',
      },
    ]);
  }, [isServerSideSorting, serverSortColumn, serverSortDirection]);

  const handleSortingChange = useCallback(
    (updater: SortingState | ((old: SortingState) => SortingState)) => {
      const nextSorting = typeof updater === 'function' ? updater(sorting) : updater;

      setSorting(nextSorting);
      if (!isServerSideSorting) return;

      const primarySort = nextSorting[0];
      if (!primarySort) {
        onServerSortChange?.(undefined, undefined);
        return;
      }

      onServerSortChange?.(primarySort.id, primarySort.desc ? 'desc' : 'asc');
    },
    [sorting, isServerSideSorting, onServerSortChange]
  );

  const handleColumnFiltersChange = useCallback(
    (updater: ColumnFiltersState | ((old: ColumnFiltersState) => ColumnFiltersState)) => {
      const nextFilters = typeof updater === 'function' ? updater(columnFilters) : updater;
      setColumnFilters(nextFilters);

      if (!isServerSideMode || !onServerColumnFiltersChange) return;

      const backendFilters: ColumnFilter[] = nextFilters
        .filter(f => f.value !== '' && f.value != null)
        .map(f => {
          const raw = f.value;
          if (raw && typeof raw === 'object' && 'operator' in raw) {
            const cell = raw as {
              operator: ColumnFilter['operator'];
              value: string;
              regex_flags?: string;
              text_language?: string;
            };
            const backend: ColumnFilter = {
              column: f.id,
              operator: cell.operator,
              value: cell.operator === 'like' ? `%${cell.value}%` : cell.value,
            };
            if (cell.regex_flags || cell.text_language) {
              backend.options = {
                ...(cell.regex_flags ? { regex_flags: cell.regex_flags } : {}),
                ...(cell.text_language ? { text_language: cell.text_language } : {}),
              };
            }
            return backend;
          }
          return {
            column: f.id,
            operator: 'like' as const,
            value: `%${String(raw)}%`,
          };
        });

      onServerColumnFiltersChange(backendFilters);
    },
    [columnFilters, isServerSideMode, onServerColumnFiltersChange]
  );

  useEffect(() => {
    if (initialFilter === undefined) return;

    const previousInitial = initialFilterRef.current;
    if (previousInitial === undefined) {
      initialFilterRef.current = initialFilter;
      if (initialFilter !== globalFilter) {
        setGlobalFilter(initialFilter);
      }
      return;
    }

    if (previousInitial !== initialFilter) {
      if (globalFilter === previousInitial) {
        setGlobalFilter(initialFilter);
      }
      initialFilterRef.current = initialFilter;
    }
  }, [initialFilter, globalFilter, setGlobalFilter]);

  const givenColumns = givenResult?.columns;
  const resultColumns = useMemo(() => distinctColumns(givenColumns ?? []), [givenColumns]);
  const result = useMemo(
    () =>
      givenResult && givenResult.columns !== resultColumns
        ? { ...givenResult, columns: resultColumns }
        : givenResult,
    [givenResult, resultColumns]
  );
  const searchInputRef = useRef<HTMLInputElement>(null);
  const parentRef = useRef<HTMLDivElement>(null);
  const confirmationLabel = (connectionDatabase || connectionName || 'PROD').trim() || 'PROD';
  const maskedColumns = useMemo(
    () => new Set((result?.columns ?? []).filter(col => col.masked).map(col => col.name)),
    [result?.columns]
  );
  const { columnMask, removalDialog } = useColumnMasking({
    connectionId,
    tableName,
    environment,
    confirmationLabel,
    maskedColumns,
    onChanged: onRowsUpdated,
  });

  const totalRows = result?.rows.length ?? 0;

  const overlayResult: OverlayResult = useMemo(() => {
    if (!result || !sandboxMode || pendingChanges.length === 0 || !namespace || !tableName) {
      return result ? emptyOverlayResult(result) : EMPTY_OVERLAY_RESULT;
    }
    return applyOverlay(result, pendingChanges, tableSchema ?? null, namespace, tableName, {
      deleteDisplay: sandboxDeleteDisplay,
      primaryKey,
    });
  }, [
    result,
    sandboxMode,
    pendingChanges,
    namespace,
    tableName,
    tableSchema,
    sandboxDeleteDisplay,
    primaryKey,
  ]);

  const rowDataCacheRef = useRef<RowDataCache | null>(null);
  const data = useMemo(() => {
    const effectiveResult = sandboxMode ? overlayResult.result : result;
    if (!effectiveResult) {
      rowDataCacheRef.current = null;
      return [];
    }
    rowDataCacheRef.current = convertToRowDataIncremental(effectiveResult, rowDataCacheRef.current);
    return rowDataCacheRef.current.converted;
  }, [result, overlayResult.result, sandboxMode]);

  const columnTypeMap = useMemo(() => {
    const map = new Map<string, string>();
    result?.columns.forEach(col => {
      map.set(col.name, col.data_type);
    });
    return map;
  }, [result]);

  const primaryKeySet = useMemo(() => {
    return new Set(primaryKey ?? []);
  }, [primaryKey]);

  const getRowId = useMemo(() => {
    if (!primaryKey || primaryKey.length === 0) return undefined;
    return (row: RowData, index: number) => stableRowId(row, primaryKey, index);
  }, [primaryKey]);

  // Server-side sorting hits the engine, so a column with no index to follow
  // means sorting the whole table. Client-side sorting works on loaded rows and
  // costs nothing worth warning about.
  const sortableWithIndex = useMemo(
    () => indexedLeadingColumns(tableSchema?.indexes),
    [tableSchema?.indexes]
  );

  const { indexedColumns, uniqueColumns, indexInfoMap } = useMemo(() => {
    const indexedColumns = new Set<string>();
    const uniqueColumns = new Set<string>();
    const indexInfoMap = new Map<string, { name: string; isComposite: boolean }>();

    if (tableSchema?.indexes) {
      for (const index of tableSchema.indexes) {
        if (index.is_primary) continue;

        const isComposite = index.columns.length > 1;

        for (const col of index.columns) {
          indexedColumns.add(col);

          if (index.is_unique) {
            uniqueColumns.add(col);
          }
          if (!indexInfoMap.has(col)) {
            indexInfoMap.set(col, { name: index.name, isComposite });
          }
        }
      }
    }

    return { indexedColumns, uniqueColumns, indexInfoMap };
  }, [tableSchema?.indexes]);

  const {
    peekCache,
    foreignKeyMap,
    buildPeekKey,
    ensurePeekLoaded,
    resolveReferencedNamespace,
    getRelationLabel,
  } = useForeignKeyPeek({
    sessionId,
    namespace,
    tableSchema,
  });

  const {
    setEditingValue,
    editInputRef,
    isUpdating,
    startInlineEdit,
    commitInlineEdit,
    cancelInlineEdit,
    inlineEditAvailable,
    editingCellRef,
    editingValueRef,
    updateConfirmOpen,
    setUpdateConfirmOpen,
    pendingUpdate,
    setPendingUpdate,
    performInlineUpdate,
  } = useInlineEdit({
    sessionId,
    namespace,
    tableName,
    primaryKey,
    environment,
    readOnly,
    mutationsSupported,
    sandboxMode,
    columnTypeMap,
    maskedColumns,
    onSandboxUpdate,
    onRowsUpdated,
    onUpdateCell,
  });

  useEffect(() => {
    cancelInlineEdit();
  }, [cancelInlineEdit]);

  const peekCacheRef = useRef(peekCache);
  peekCacheRef.current = peekCache;
  const buildPeekKeyRef = useRef(buildPeekKey);
  buildPeekKeyRef.current = buildPeekKey;
  const ensurePeekLoadedRef = useRef(ensurePeekLoaded);
  ensurePeekLoadedRef.current = ensurePeekLoaded;
  const getRelationLabelRef = useRef(getRelationLabel);
  getRelationLabelRef.current = getRelationLabel;
  const resolveReferencedNamespaceRef = useRef(resolveReferencedNamespace);
  resolveReferencedNamespaceRef.current = resolveReferencedNamespace;
  const startInlineEditRef = useRef(startInlineEdit);
  startInlineEditRef.current = startInlineEdit;
  const commitInlineEditRef = useRef(commitInlineEdit);
  commitInlineEditRef.current = commitInlineEdit;
  const cancelInlineEditRef = useRef(cancelInlineEdit);
  cancelInlineEditRef.current = cancelInlineEdit;
  const setEditingValueRef = useRef(setEditingValue);
  setEditingValueRef.current = setEditingValue;
  const inlineEditAvailableRef = useRef(inlineEditAvailable);
  inlineEditAvailableRef.current = inlineEditAvailable;
  const onOpenRelatedTableRef = useRef(onOpenRelatedTable);
  onOpenRelatedTableRef.current = onOpenRelatedTable;
  const sessionIdRef = useRef(sessionId);
  sessionIdRef.current = sessionId;
  const namespaceRef = useRef(namespace);
  namespaceRef.current = namespace;
  const tableNameRef = useRef(tableName);
  tableNameRef.current = tableName;

  // biome-ignore lint/correctness/useExhaustiveDependencies: deliberately depend on `result?.columns` (not full `result`) so streaming row batches don't rebuild every ColumnDef. *Ref objects are stable; their `.current` is read at render time inside cells.
  const columns = useMemo<ColumnDef<RowData, Value>[]>(() => {
    if (!result || result.columns.length === 0) return [];

    const columnHelper = createColumnHelper<RowData>();

    const actionColumn = onRowClick
      ? columnHelper.display({
          id: 'actions',
          header: () => <span className="sr-only">{t('grid.openRow')}</span>,
          cell: ({ row }) => (
            <div className="flex justify-center">
              <button
                type="button"
                className="h-6 w-6 inline-flex items-center justify-center rounded text-muted-foreground hover:text-foreground hover:bg-muted/80 transition-colors"
                onClick={event => {
                  event.stopPropagation();
                  onRowClick(row.original);
                }}
                aria-label={t('grid.openRow')}
                title={t('grid.openRow')}
              >
                <Pencil size={13} />
              </button>
            </div>
          ),
          size: 36,
        })
      : null;

    const selectColumn = columnHelper.display({
      id: 'select',
      header: ({ table }) => (
        <Checkbox
          checked={
            table.getIsAllRowsSelected()
              ? true
              : table.getIsSomeRowsSelected()
                ? 'indeterminate'
                : false
          }
          onCheckedChange={checked => table.toggleAllRowsSelected(checked === true)}
          onClick={event => event.stopPropagation()}
          aria-label={t('grid.selectAllRows')}
          title={t('grid.selectAllRows')}
          className="h-4 w-4 rounded border-border cursor-pointer"
        />
      ),
      cell: ({ row }) => (
        <Checkbox
          checked={row.getIsSelected()}
          onCheckedChange={checked => row.toggleSelected(checked === true)}
          onClick={event => event.stopPropagation()}
          aria-label={t('grid.selectRow')}
          className="h-4 w-4 rounded border-border cursor-pointer"
        />
      ),
      size: 40,
    });

    const dataColumns = result.columns.map(col => {
      const isPrimaryKey = primaryKeySet.has(col.name);
      const columnForeignKeys = foreignKeyMap.get(col.name);
      const isForeignKey = Boolean(columnForeignKeys?.length);
      const fkTable = columnForeignKeys?.[0]?.referenced_table;
      const isVirtualFk = columnForeignKeys?.some(fk => fk.is_virtual) ?? false;

      return columnHelper.accessor(row => row[col.name], {
        id: col.name,
        header: ({ column }) => (
          <DataGridColumnHeader
            column={column}
            columnName={col.name}
            isPrimaryKey={isPrimaryKey}
            isForeignKey={isForeignKey}
            isVirtualFk={isVirtualFk}
            fkTable={fkTable}
            isIndexed={indexedColumns.has(col.name)}
            isUnique={uniqueColumns.has(col.name)}
            indexName={indexInfoMap.get(col.name)?.name}
            isCompositeIndex={indexInfoMap.get(col.name)?.isComposite}
            sortScansTable={isServerSideSorting && !sortableWithIndex.has(col.name)}
            isMasked={Boolean(col.masked)}
          />
        ),
        cell: info => {
          const value = info.getValue();
          const isEditing =
            editingCellRef.current?.rowId === info.row.id &&
            editingCellRef.current.columnId === info.column.id;
          const foreignKeys = foreignKeyMap.get(info.column.id);
          const foreignKey = foreignKeys?.[0];
          const canPeek =
            Boolean(foreignKey) &&
            !isEditing &&
            value !== null &&
            Boolean(sessionIdRef.current && namespaceRef.current && tableNameRef.current);
          const peekKey =
            canPeek && foreignKey ? buildPeekKeyRef.current(foreignKey, value) : undefined;
          const peekState = peekKey ? peekCacheRef.current.get(peekKey) : undefined;
          const relationLabel = foreignKey ? getRelationLabelRef.current(foreignKey) : '';
          const referencedNamespace = foreignKey
            ? resolveReferencedNamespaceRef.current(foreignKey)
            : null;
          const hasMultipleRelations = Boolean(foreignKeys && foreignKeys.length > 1);

          return (
            <EditableDataCell
              value={value}
              columnId={info.column.id}
              rowId={info.row.id}
              row={info.row.original}
              dataType={col.data_type}
              isEditing={isEditing}
              editingValue={editingValueRef.current}
              editInputRef={editInputRef}
              onStartEdit={() =>
                startInlineEditRef.current(info.row.original, info.row.id, info.column.id, value)
              }
              onCommitEdit={() => void commitInlineEditRef.current()}
              onCancelEdit={() => cancelInlineEditRef.current()}
              onEditValueChange={v => setEditingValueRef.current(v)}
              inlineEditAvailable={inlineEditAvailableRef.current}
              foreignKey={foreignKey}
              peekKey={peekKey}
              peekState={peekState}
              canPeek={canPeek}
              onEnsurePeekLoaded={() =>
                foreignKey && ensurePeekLoadedRef.current(foreignKey, value)
              }
              relationLabel={relationLabel}
              referencedNamespace={referencedNamespace}
              hasMultipleRelations={hasMultipleRelations}
              onOpenRelatedTable={onOpenRelatedTableRef.current}
            />
          );
        },
        sortingFn: (rowA, rowB, columnId) =>
          compareCells(rowA.getValue(columnId), rowB.getValue(columnId), col.data_type),
        filterFn: columnFilterFn,
      });
    });

    const leadingColumns = actionColumn ? [selectColumn, actionColumn] : [selectColumn];
    return [...leadingColumns, ...dataColumns];
  }, [
    onRowClick,
    result?.columns,
    t,
    foreignKeyMap,
    primaryKeySet,
    indexedColumns,
    uniqueColumns,
    indexInfoMap,
  ]);

  const table = useReactTable({
    data,
    columns,
    state: {
      sorting,
      rowSelection,
      ...(isPaginated ? { pagination } : {}),
      globalFilter: deferredGlobalFilter,
      columnVisibility,
      columnPinning,
      columnFilters,
    },
    onSortingChange: handleSortingChange,
    onRowSelectionChange: setRowSelection,
    ...(isPaginated ? { onPaginationChange: setPagination } : {}),
    onGlobalFilterChange: setGlobalFilter,
    onColumnVisibilityChange: setColumnVisibility,
    onColumnPinningChange: setColumnPinning,
    onColumnFiltersChange: handleColumnFiltersChange,
    getCoreRowModel: getCoreRowModel(),
    getSortedRowModel: getSortedRowModel(),
    ...(isPaginated ? { getPaginationRowModel: getPaginationRowModel() } : {}),
    getFilteredRowModel: getFilteredRowModel(),
    ...(getRowId ? { getRowId } : {}),
    enableRowSelection: true,
    globalFilterFn: 'includesString',
    enableColumnResizing: true,
    columnResizeMode: 'onChange',
    manualPagination: !isPaginated,
    manualSorting: isServerSideSorting,
    manualFiltering: isServerSideMode,
  });

  const { rows } = table.getRowModel();

  const {
    isDeleting,
    deleteDialogOpen,
    setDeleteDialogOpen,
    deleteConfirmValue,
    setDeleteConfirmValue,
    handleDelete,
    performDelete,
    canDelete,
    deleteDisabled,
    deleteRequiresConfirm,
    previewRows,
  } = useDataGridDelete({
    table,
    sessionId,
    namespace,
    tableName,
    primaryKey,
    environment,
    readOnly,
    mutationsSupported,
    sandboxMode,
    onSandboxDelete,
    onRowsDeleted,
  });

  const rowVirtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => parentRef.current,
    estimateSize: () => 32,
    overscan: 10,
  });

  // Infinite scroll: fetch more data when near bottom
  useEffect(() => {
    if (!isInfiniteScrollMode || !onFetchMore) return;

    const scrollEl = parentRef.current;
    if (!scrollEl) return;

    const handleScroll = () => {
      const { scrollTop, scrollHeight, clientHeight } = scrollEl;
      const distanceFromBottom = scrollHeight - scrollTop - clientHeight;

      if (distanceFromBottom < 500 && !infiniteScrollIsFetchingMore && !infiniteScrollIsComplete) {
        onFetchMore();
      }
    };

    scrollEl.addEventListener('scroll', handleScroll, { passive: true });
    return () => scrollEl.removeEventListener('scroll', handleScroll);
  }, [isInfiniteScrollMode, onFetchMore, infiniteScrollIsFetchingMore, infiniteScrollIsComplete]);

  // Scroll to top when data resets (sort/search change). The horizontal position
  // stays: the user is still looking at the column they just sorted or filtered.
  const prevLoadedRows = useRef(infiniteScrollLoadedRows);
  useEffect(() => {
    if (
      isInfiniteScrollMode &&
      prevLoadedRows.current !== undefined &&
      prevLoadedRows.current > 0 &&
      (infiniteScrollLoadedRows === 0 || infiniteScrollLoadedRows === undefined)
    ) {
      parentRef.current?.scrollTo({ top: 0 });
    }
    prevLoadedRows.current = infiniteScrollLoadedRows;
  }, [isInfiniteScrollMode, infiniteScrollLoadedRows]);

  const getSelectedRows = useCallback(() => table.getSelectedRowModel().rows, [table]);

  const { copyToClipboard, copied } = useDataGridCopy({
    rows,
    getSelectedRows,
    result,
    tableName,
    namespace,
    tableSchema,
    driver,
  });

  const { exportToFile } = useDataGridExport({
    rows,
    getSelectedRows,
    result,
    tableName,
  });

  const { startStreamingExport } = useStreamingExport(sessionId);
  const [streamingDialogOpen, setStreamingDialogOpen] = useState(false);
  const [shareDialogOpen, setShareDialogOpen] = useState(false);
  const [snapshotDialogOpen, setSnapshotDialogOpen] = useState(false);
  const [snapshotRequested, setSnapshotRequested] = useState(false);
  const canStreamExport = Boolean(sessionId && exportQuery);
  const { startShareExport } = useShareLinks(sessionId);

  const handleStreamingExportConfirm = useCallback(
    async (config: ExportConfig) => {
      const exportId = await startStreamingExport({ ...config, table_view: exportView });
      if (exportId) {
        setStreamingDialogOpen(false);
      }
    },
    [startStreamingExport, exportView]
  );

  const handleShareExportConfirm = useCallback(
    async (config: ShareExportDialogRequest) => {
      if (!exportQuery) return;

      const shareUrl = await startShareExport({
        query: exportQuery,
        namespace,
        file_name: config.file_name,
        format: config.format,
        include_headers: config.include_headers,
        table_name: config.table_name,
        batch_size: config.batch_size,
        limit: config.limit,
        table_view: exportView,
      });

      if (shareUrl) {
        setShareDialogOpen(false);
      }
    },
    [exportQuery, exportView, namespace, startShareExport]
  );

  const { isFeatureEnabled } = useLicense();
  const { isReady: aiReady } = useAiPreferences();
  const { openTab } = useTabActions();
  const canExplainWithAi = isFeatureEnabled('ai') && Boolean(sessionId) && aiReady;
  const canNlFilter =
    isFeatureEnabled('ai') &&
    Boolean(sessionId) &&
    aiReady &&
    Boolean(tableName) &&
    Boolean(onServerColumnFiltersChange);
  const canGenerateData =
    isFeatureEnabled('data_generator') &&
    !readOnly &&
    mutationsSupported &&
    // The generator emits SQL INSERTs, so a document or key-value driver can
    // only ever fail after the click.
    (!driver || getDriverMetadata(driver).supportsSQL) &&
    Boolean(sessionId) &&
    Boolean(tableName) &&
    Boolean(namespace);

  const handleExplainWithAi = useCallback(() => {
    if (!sessionId || !result) return;
    const summary = `${result.rows.length} rows, ${result.columns.length} columns (${result.columns.map(c => c.name).join(', ')})`;
    const queryUsed = exportQuery || (tableName ? `SELECT * FROM ${tableName}` : '');
    if (onExplainResultWithAi) {
      onExplainResultWithAi(queryUsed, summary);
      return;
    }
    const tab = createQueryTab(queryUsed || undefined, namespace);
    tab.showAiPanel = true;
    tab.aiTableContext = tableName;
    tab.aiPendingExplain = { query: queryUsed, summary };
    openTab(tab);
  }, [sessionId, result, exportQuery, tableName, onExplainResultWithAi, namespace, openTab]);

  useEffect(() => {
    function handleKeyDown(e: KeyboardEvent) {
      const target = e.target as HTMLElement | null;
      const tag = target?.tagName.toLowerCase();
      if (tag === 'input' || tag === 'textarea' || target?.isContentEditable) {
        return;
      }
      if ((e.metaKey || e.ctrlKey) && e.key === 'f') {
        if (document.activeElement?.closest('[data-datagrid]')) {
          e.preventDefault();
          searchInputRef.current?.focus();
        }
      }
      if ((e.metaKey || e.ctrlKey) && e.key === 'c') {
        if (document.activeElement?.closest('[data-datagrid]')) {
          e.preventDefault();
          copyToClipboard('csv');
        }
      }
      if ((e.metaKey || e.ctrlKey) && e.key === 'a') {
        if (document.activeElement?.closest('[data-datagrid]')) {
          e.preventDefault();
          table.toggleAllRowsSelected(true);
        }
      }
    }

    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [copyToClipboard, table]);

  useEffect(() => {
    const handler = (event: Event) => {
      const detail = (event as CustomEvent<ExportDataDetail>).detail;
      const format = detail?.format ?? 'csv';
      // Without a selection, exporting means the whole result, and the grid
      // only holds the rows scrolled so far. The streaming path re-reads the
      // source with the same filters and sort rather than writing the window.
      if (getSelectedRows().length === 0 && canStreamExport) {
        setStreamingDialogOpen(true);
        return;
      }
      exportToFile(format);
    };
    window.addEventListener(UI_EVENT_EXPORT_DATA, handler);
    return () => window.removeEventListener(UI_EVENT_EXPORT_DATA, handler);
  }, [exportToFile, getSelectedRows, canStreamExport]);

  // Early return for empty state (but never when a search filter is active)
  if ((!result || result.columns.length === 0) && !globalFilter) {
    if (result && typeof result.affected_rows === 'number') {
      const time = Math.round(result.execution_time_ms ?? 0);
      const message =
        result.affected_rows > 0
          ? t('results.affectedRows', { count: result.affected_rows, time })
          : t('results.commandOk', { time });

      return (
        <div className="flex flex-col items-center justify-center h-40 text-muted-foreground text-sm gap-2">
          <CheckCircle2 size={22} className="text-muted-foreground/60" />
          <span>{message}</span>
        </div>
      );
    }
    return (
      <div className="flex items-center justify-center h-40 text-muted-foreground text-sm">
        {t('grid.noData')}
      </div>
    );
  }

  const selectedCount = Object.keys(rowSelection).length;
  const selectedRows = table.getSelectedRowModel().rows;

  const hasBulkEditUnlimited = isFeatureEnabled('bulk_edit_unlimited');
  const canBulkEdit = Boolean(
    sessionId &&
      namespace &&
      tableName &&
      primaryKey &&
      primaryKey.length > 0 &&
      tableSchema &&
      selectedCount >= 2
  );
  const bulkEditRequiresPro = !hasBulkEditUnlimited && selectedCount > BULK_EDIT_CORE_LIMIT;
  const bulkEditDisabled =
    selectedCount < 2 || readOnly || !mutationsSupported || bulkEditRequiresPro;

  return (
    <div
      className="isolate flex h-full min-h-0 min-w-0 flex-col gap-2 contain-[paint]"
      data-datagrid
    >
      <div className="flex min-w-0 shrink-0 items-center justify-between gap-3 px-1">
        <DataGridHeader
          selectedCount={selectedCount}
          totalRows={totalRows}
          canDelete={canDelete}
          deleteDisabled={deleteDisabled}
          isDeleting={isDeleting}
          onDelete={handleDelete}
          readOnly={readOnly}
          mutationsSupported={mutationsSupported}
          canBulkEdit={canBulkEdit}
          bulkEditDisabled={bulkEditDisabled}
          bulkEditRequiresPro={bulkEditRequiresPro}
          onBulkEdit={() => setBulkEditDialogOpen(true)}
          execTimeMs={result?.execution_time_ms}
          totalTimeMs={result?.total_time_ms}
        />

        <DataGridToolbar
          table={table}
          globalFilter={globalFilter}
          setGlobalFilter={setGlobalFilter}
          searchInputRef={searchInputRef}
          copyToClipboard={copyToClipboard}
          onStreamingExport={canStreamExport ? () => setStreamingDialogOpen(true) : undefined}
          onShareExport={canStreamExport ? () => setShareDialogOpen(true) : undefined}
          copied={!!copied}
          showFilters={showFilters}
          setShowFilters={setShowFilters}
          onSaveSnapshot={
            result
              ? () => {
                  setSnapshotRequested(true);
                  setSnapshotDialogOpen(true);
                }
              : undefined
          }
          onExplainWithAi={canExplainWithAi ? handleExplainWithAi : undefined}
          onGenerateData={
            canGenerateData
              ? () => {
                  setDataGenRequested(true);
                  setDataGenDialogOpen(true);
                }
              : undefined
          }
          searchScope={isServerSideMode ? searchScope : undefined}
        />
      </div>

      {canNlFilter && sessionId && tableName && (
        <NaturalLanguageFilterBar
          sessionId={sessionId}
          tableName={tableName}
          namespace={namespace}
          onApply={filters => onServerColumnFiltersChange?.(filters)}
        />
      )}

      <div
        ref={parentRef}
        className="relative min-h-0 min-w-0 flex-1 overflow-x-auto overflow-y-auto rounded-md border border-border [contain:layout_paint]"
      >
        <table
          className="relative min-w-full border-collapse text-sm"
          style={{
            tableLayout: 'fixed',
            width: `max(100%, ${table.getTotalSize()}px)`,
          }}
        >
          <DataGridTableHeader
            table={table}
            showFilters={showFilters}
            sortScansTable={
              isServerSideSorting ? column => !sortableWithIndex.has(column) : undefined
            }
            onCreateIndex={onCreateIndex}
            columnMask={columnMask}
          />
          <DataGridTableBody
            rows={rows}
            rowVirtualizer={rowVirtualizer}
            rowMetadataMap={overlayResult.rowMetadata}
            rowAnchors={rowAnchors}
            sandboxMode={sandboxMode}
            columnsCount={columns.length}
          />
        </table>
      </div>

      {resolvedFooterMode === 'infinite' ? (
        <DataGridStatusBar
          loadedRows={infiniteScrollLoadedRows ?? 0}
          totalRows={infiniteScrollTotalRows ?? null}
          totalRowsSource={infiniteScrollTotalRowsSource}
          totalRowsAsOf={infiniteScrollTotalRowsAsOf}
          isFetchingMore={infiniteScrollIsFetchingMore ?? false}
          isCountingTotal={infiniteScrollIsCountingTotal ?? false}
          isComplete={infiniteScrollIsComplete ?? false}
          windowExhausted={infiniteScrollWindowExhausted}
          budgetExhausted={infiniteScrollBudgetExhausted}
          orderingGuarantee={infiniteScrollOrderingGuarantee}
          onCalculateExactTotal={onCalculateExactTotal}
          onCancelExactTotal={onCancelExactTotal}
          cancelSupport={infiniteScrollCancelSupport}
        />
      ) : resolvedFooterMode === 'pagination' ? (
        <DataGridPagination table={table} pagination={pagination} />
      ) : null}

      {canStreamExport && exportQuery && (
        <StreamingExportDialog
          open={streamingDialogOpen}
          onOpenChange={setStreamingDialogOpen}
          query={exportQuery}
          namespace={namespace}
          tableName={tableName}
          onConfirm={handleStreamingExportConfirm}
        />
      )}

      {canStreamExport && exportQuery && (
        <ShareExportDialog
          open={shareDialogOpen}
          onOpenChange={setShareDialogOpen}
          defaultFileName={tableName || 'query-results'}
          defaultTableName={tableName}
          onConfirm={handleShareExportConfirm}
        />
      )}

      <DeleteConfirmDialog
        open={deleteDialogOpen}
        onOpenChange={setDeleteDialogOpen}
        selectedCount={selectedCount}
        previewRows={previewRows}
        totalSelectedRows={selectedRows.length}
        requiresConfirm={deleteRequiresConfirm}
        confirmLabel={confirmationLabel}
        confirmValue={deleteConfirmValue}
        onConfirmValueChange={setDeleteConfirmValue}
        onConfirm={async () => {
          await performDelete(true);
          setDeleteDialogOpen(false);
        }}
        isDeleting={isDeleting}
      />

      {bulkEditDialogOpen && (
        <Suspense fallback={null}>
          <BulkEditDialog
            open={bulkEditDialogOpen}
            onOpenChange={setBulkEditDialogOpen}
            selectedRows={selectedRows.map(r => r.original)}
            tableSchema={tableSchema ?? null}
            primaryKey={primaryKey}
            namespace={namespace}
            tableName={tableName}
            sessionId={sessionId}
            dialect={driver}
            environment={environment}
            sandboxMode={sandboxMode}
            onSandboxUpdate={onSandboxUpdate}
            maskedColumns={maskedColumns}
            onApplied={() => {
              table.resetRowSelection();
              onRowsUpdated?.();
            }}
          />
        </Suspense>
      )}

      {dataGenRequested && canGenerateData && sessionId && tableName && namespace && (
        <Suspense fallback={null}>
          <DataGeneratorDialog
            open={dataGenDialogOpen}
            onOpenChange={setDataGenDialogOpen}
            sessionId={sessionId}
            namespace={namespace}
            tableName={tableName}
            driver={driver}
            tableSchema={tableSchema ?? null}
            sandboxMode={sandboxMode}
            onSandboxUpdate={onSandboxUpdate}
            onExecuted={() => onRowsUpdated?.()}
          />
        </Suspense>
      )}

      {snapshotRequested && result && (
        <Suspense fallback={null}>
          <SaveSnapshotDialog
            open={snapshotDialogOpen}
            onOpenChange={setSnapshotDialogOpen}
            result={result}
            isPartial={isPartial}
            onReadAll={onReadAll}
            source={exportQuery || tableName || 'query'}
            sourceType={tableName ? 'table' : 'query'}
            connectionName={connectionName}
            driver={undefined}
            namespace={namespace}
            defaultName={
              tableName
                ? `${tableName} - ${new Date().toLocaleDateString()}`
                : `Query - ${new Date().toLocaleDateString()}`
            }
          />
        </Suspense>
      )}

      <DangerConfirmDialog
        open={updateConfirmOpen}
        onOpenChange={open => {
          setUpdateConfirmOpen(open);
          if (!open) {
            setPendingUpdate(null);
          }
        }}
        title={t('grid.updateConfirmTitle')}
        description={t('grid.updateConfirmDescription', {
          table: tableName || '',
          column: pendingUpdate?.columnId || '',
        })}
        warningInfo={
          pendingUpdate && primaryKey?.length
            ? primaryKey
                .map(pk => `${pk}=${formatValue(pendingUpdate.row[pk] ?? null)}`)
                .join(' | ')
            : undefined
        }
        confirmationLabel={environment === 'production' ? confirmationLabel : undefined}
        confirmLabel={t('grid.updateConfirmLabel')}
        loading={isUpdating}
        onConfirm={async () => {
          if (!pendingUpdate) return;
          await performInlineUpdate(pendingUpdate, true);
          setUpdateConfirmOpen(false);
          setPendingUpdate(null);
        }}
      />

      {removalDialog}
    </div>
  );
}
