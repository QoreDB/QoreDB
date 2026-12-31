// SPDX-License-Identifier: Apache-2.0

import { type SetStateAction, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { toast } from 'sonner';
import {
  openPaginationScope,
  recordPaginationError,
  recordPaginationExactCount,
  recordPaginationPage,
} from '@/lib/diagnostics/paginationMetrics';
import { errorText } from '@/lib/errorText';
import { estimatePayloadBytes, TAB_PAYLOAD_BUDGET_BYTES } from '@/lib/query/payloadSize';
import {
  type RowAnchorReason,
  readInsertedRow,
  reconcileTableRowInsert,
  type TableCellUpdateHandler,
} from '@/lib/query/tableRowUpdate';
import type {
  ColumnFilter,
  ColumnInfo,
  Namespace,
  OrderingGuarantee,
  PaginationStrategy,
  QueryResult,
  Row,
  SearchMode,
  SortDirection,
  TotalRowsSource,
  Value,
} from '@/lib/tauri';
import { cancelQuery, queryTable } from '@/lib/tauri';

interface UseInfiniteTableDataOptions {
  sessionId: string;
  namespace: Namespace;
  tableName: string;
  chunkSize?: number;
  sortColumn?: string;
  sortDirection?: SortDirection;
  searchTerm?: string;
  /** Columns the search covers; omitted lets the driver discover them. */
  searchColumns?: string[];
  /** Highest `offset + limit` the engine serves, when it caps it at all. */
  maxOffsetWindow?: number | null;
  /** Unique key the driver may use as a keyset tie-breaker. */
  keysetColumns?: string[];
  primaryKey?: string[];
  searchMode?: SearchMode;
  filters?: ColumnFilter[];
  enabled?: boolean;
}

interface UseInfiniteTableDataReturn {
  data: QueryResult | null;
  /** Null while the total is unknown; never a lower bound. */
  totalRows: number | null;
  /** How `totalRows` was obtained. Null whenever `totalRows` is. */
  totalRowsSource: TotalRowsSource | null;
  /** Unix ms of the statistics behind an estimate, when the engine exposes it. */
  totalRowsAsOf: number | null;
  loadedRows: number;
  isLoading: boolean;
  isFetchingMore: boolean;
  isCountingTotal: boolean;
  isComplete: boolean;
  /** True when scrolling stopped at the engine's deep-window limit, not at the
   *  end of the data. */
  windowExhausted: boolean;
  /** True when scrolling stopped at the tab's memory budget, not at the end of
   *  the data. */
  budgetExhausted: boolean;
  /** How the last page was walked, as reported by the driver. */
  paginationStrategy: PaginationStrategy;
  /** Whether rows can be relied on to appear exactly once across pages. */
  orderingGuarantee: OrderingGuarantee;
  error: string | null;
  cached: boolean;
  cachedAgeMs: number | undefined;
  fetchNextChunk: () => void;
  calculateExactTotal: () => void;
  /** Interrupts a running exact count. No-op when none is running. */
  cancelExactTotal: () => void;
  reload: () => void;
  /** Like reload(), but forces fresh data even when a valid cache entry exists. */
  refresh: () => void;
  updateCell: TableCellUpdateHandler;
  /** Locally anchored row states keyed by row index in `data.rows`, cleared on reload. */
  rowAnchors: ReadonlyMap<number, RowAnchorReason>;
  /** Anchors a newly inserted row locally at the head of loaded pages until reload. */
  insertRowLocally: (insertedValues: Record<string, Value>) => void;
}

export function useInfiniteTableData({
  sessionId,
  namespace,
  tableName,
  chunkSize = 100,
  sortColumn,
  sortDirection,
  searchTerm,
  searchColumns,
  searchMode,
  maxOffsetWindow,
  keysetColumns,
  primaryKey,
  filters,
  enabled = true,
}: UseInfiniteTableDataOptions): UseInfiniteTableDataReturn {
  const { t } = useTranslation();
  const [allRows, setRows] = useState<Row[]>([]);
  const allRowsRef = useRef<Row[]>([]);
  const setAllRows = useCallback((update: SetStateAction<Row[]>) => {
    const next = typeof update === 'function' ? update(allRowsRef.current) : update;
    allRowsRef.current = next;
    setRows(next);
  }, []);
  const [rowAnchors, setRowAnchors] = useState<ReadonlyMap<number, RowAnchorReason>>(
    () => new Map()
  );
  const [columns, setColumns] = useState<ColumnInfo[]>([]);
  const [totalRows, setTotalRows] = useState<number | null>(null);
  const [totalRowsSource, setTotalRowsSource] = useState<TotalRowsSource | null>(null);
  const [totalRowsAsOf, setTotalRowsAsOf] = useState<number | null>(null);
  const [isLoading, setIsLoading] = useState(true);
  const [isFetchingMore, setIsFetchingMore] = useState(false);
  const [isCountingTotal, setIsCountingTotal] = useState(false);
  const [isComplete, setIsComplete] = useState(false);
  const [windowExhausted, setWindowExhausted] = useState(false);
  const [budgetExhausted, setBudgetExhausted] = useState(false);
  const [paginationStrategy, setPaginationStrategy] = useState<PaginationStrategy>('offset');
  const [orderingGuarantee, setOrderingGuarantee] = useState<OrderingGuarantee>('none');
  const [error, setError] = useState<string | null>(null);

  // Timing: captured from the first chunk only
  const [executionTimeMs, setExecutionTimeMs] = useState(0);
  const [totalTimeMs, setTotalTimeMs] = useState<number | undefined>(undefined);

  // Cache status: captured from the first chunk only
  const [cached, setCached] = useState(false);
  const [cachedAgeMs, setCachedAgeMs] = useState<number | undefined>(undefined);

  const currentPageRef = useRef(1);
  const nextCursorRef = useRef<string | null>(null);
  // Pinned for the whole walk. The table schema arrives after the first page,
  // so reading the live value would start on offset and switch to keyset at
  // page 2 — which drops the offset and serves the first page again.
  const keysetColumnsRef = useRef<string[] | undefined>(undefined);
  const keysetPinnedRef = useRef(false);
  const generationRef = useRef(0);
  const fetchingRef = useRef(false);
  const countingTotalRef = useRef(false);
  const knownTotalRef = useRef<number | null>(null);
  const payloadBytesRef = useRef(0);
  // A restart that kept its rows has to replace them when its first page lands,
  // instead of appending a second copy of them.
  const silentRestartRef = useRef(false);
  const [silentRestartNonce, setSilentRestartNonce] = useState(0);
  const countQueryIdRef = useRef<string | null>(null);
  const countCancelledRef = useRef(false);
  // Created on the first page rather than on mount, so a scope never exists
  // without a measurement in it.
  const scopeRef = useRef<string | null>(null);
  const scope = useCallback(() => (scopeRef.current ??= openPaginationScope()), []);
  // Set by refresh() to make the next reload bypass the query cache.
  const bypassCacheRef = useRef(false);
  const mountedRef = useRef(true);
  const tableIdentity = JSON.stringify([
    sessionId,
    namespace.database,
    namespace.schema,
    tableName,
  ]);
  const viewIdentity = JSON.stringify([
    tableIdentity,
    sortColumn,
    sortDirection,
    searchTerm,
    searchColumns,
    searchMode,
    filters,
    keysetColumns,
    primaryKey,
    chunkSize,
    enabled,
  ]);
  const viewIdentityRef = useRef(viewIdentity);
  viewIdentityRef.current = viewIdentity;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      generationRef.current += 1;
      fetchingRef.current = false;
      countingTotalRef.current = false;
    };
  }, []);

  // Fired after the first page, never before it: an order of magnitude is
  // worth having, but not at the cost of delaying the rows.
  const fetchEstimate = useCallback(
    async (generation: number) => {
      if (knownTotalRef.current !== null) return;
      try {
        const result = await queryTable(sessionId, namespace, tableName, {
          page: 1,
          page_size: 1,
          search: searchTerm,
          search_columns: searchColumns,
          search_mode: searchMode,
          filters,
          count_mode: 'estimated',
        });

        if (generationRef.current !== generation) return;
        // An exact total may have landed while the estimate was in flight.
        if (knownTotalRef.current !== null) return;

        const total = result.result?.total_rows;
        const source = result.result?.total_rows_source;
        if (!result.success || typeof total !== 'number' || !source) return;

        if (source === 'exact') knownTotalRef.current = total;
        setTotalRows(total);
        setTotalRowsSource(source);
        setTotalRowsAsOf(result.result?.total_rows_as_of ?? null);
      } catch {
        // A missing estimate is not a failure the user needs to hear about.
      }
    },
    [filters, namespace, searchColumns, searchMode, searchTerm, sessionId, tableName]
  );

  const fetchNextChunk = useCallback(async () => {
    if (fetchingRef.current || isComplete || !enabled) return;
    fetchingRef.current = true;
    setIsFetchingMore(true);
    setError(null);

    const generation = generationRef.current;
    const page = currentPageRef.current;
    const isFirstChunk = page === 1;

    // Stop at the engine's deep-window limit rather than walk into its error:
    // the driver declares the ceiling, so it does not have to be discovered by
    // failing.
    const offset = (page - 1) * chunkSize;
    if (nextCursorRef.current === null && maxOffsetWindow != null && offset >= maxOffsetWindow) {
      fetchingRef.current = false;
      setIsFetchingMore(false);
      setIsLoading(false);
      setWindowExhausted(true);
      setIsComplete(true);
      return;
    }

    if (isFirstChunk) {
      keysetColumnsRef.current = keysetColumns;
      keysetPinnedRef.current = true;
    }

    try {
      const startTime = performance.now();

      const result = await queryTable(
        sessionId,
        namespace,
        tableName,
        {
          page,
          page_size: chunkSize,
          sort_column: sortColumn,
          sort_direction: sortDirection,
          search: searchTerm,
          search_columns: searchColumns,
          search_mode: searchMode,
          keyset_columns: keysetPinnedRef.current ? keysetColumnsRef.current : keysetColumns,
          cursor: nextCursorRef.current ?? undefined,
          filters,
          count_mode: 'none',
        },
        bypassCacheRef.current
      );

      if (generationRef.current !== generation) return;

      if (result.success && result.result) {
        const paginated = result.result;
        const elapsedMs = performance.now() - startTime;
        recordPaginationPage(scope(), elapsedMs, paginated.result.rows.length, Boolean(searchTerm));

        if (isFirstChunk) {
          setExecutionTimeMs(paginated.result.execution_time_ms);
          setTotalTimeMs(elapsedMs);
          setCached(result.cached ?? false);
          setCachedAgeMs(result.cached_age_ms);
          void fetchEstimate(generation);
        }

        setColumns(prev => {
          const newCols = paginated.result.columns;
          if (newCols.length > 0) return isFirstChunk || prev.length === 0 ? newCols : prev;
          return prev;
        });
        if (isFirstChunk && silentRestartRef.current) {
          silentRestartRef.current = false;
          setAllRows(paginated.result.rows);
        } else {
          setAllRows(prev => prev.concat(paginated.result.rows));
        }
        // Measured per page rather than extrapolated from the first one: a
        // single wide document or blob weighs more than the thousand rows
        // around it, and that page is exactly the one worth stopping on.
        payloadBytesRef.current += estimatePayloadBytes(paginated.result.rows);
        const overBudget = payloadBytesRef.current >= TAB_PAYLOAD_BUDGET_BYTES;
        if (overBudget) setBudgetExhausted(true);
        setIsComplete(!paginated.has_more || paginated.result.rows.length === 0 || overBudget);
        if (paginated.total_rows !== null) {
          knownTotalRef.current = paginated.total_rows;
          setTotalRows(paginated.total_rows);
          setTotalRowsSource(paginated.total_rows_source);
          setTotalRowsAsOf(paginated.total_rows_as_of);
        }
        nextCursorRef.current = paginated.next_cursor;
        setPaginationStrategy(paginated.pagination_strategy);
        setOrderingGuarantee(paginated.ordering_guarantee);
        currentPageRef.current = page + 1;
      } else if (result.success && !result.result) {
        setColumns([]);
        setAllRows([]);
        setTotalRows(null);
        setTotalRowsSource(null);
        setIsComplete(true);
      } else if (result.error) {
        recordPaginationError(scope());
        setError(result.error);
      }
    } catch (err) {
      if (generationRef.current !== generation) return;
      recordPaginationError(scope());
      setError(errorText(err, 'Failed to load data'));
    } finally {
      if (generationRef.current === generation) {
        fetchingRef.current = false;
        setIsFetchingMore(false);
        setIsLoading(false);
      }
    }
  }, [
    isComplete,
    enabled,
    sessionId,
    namespace,
    tableName,
    chunkSize,
    sortColumn,
    sortDirection,
    searchTerm,
    searchColumns,
    searchMode,
    maxOffsetWindow,
    keysetColumns,
    filters,
    scope,
    fetchEstimate,
    setAllRows,
  ]);

  const calculateExactTotal = useCallback(async () => {
    if (!enabled || countingTotalRef.current || knownTotalRef.current !== null) return;
    countingTotalRef.current = true;
    setIsCountingTotal(true);
    const generation = generationRef.current;
    const queryId = crypto.randomUUID();
    countQueryIdRef.current = queryId;
    countCancelledRef.current = false;

    try {
      const result = await queryTable(
        sessionId,
        namespace,
        tableName,
        {
          page: 1,
          page_size: 1,
          search: searchTerm,
          search_columns: searchColumns,
          search_mode: searchMode,
          filters,
          count_mode: 'exact',
          query_id: queryId,
        },
        true
      );

      if (generationRef.current !== generation) return;

      recordPaginationExactCount(scope(), countCancelledRef.current);
      const total = result.result?.total_rows;
      if (result.success && typeof total === 'number') {
        knownTotalRef.current = total;
        setTotalRows(total);
        setTotalRowsSource('exact');
        setTotalRowsAsOf(null);
      } else if (!countCancelledRef.current) {
        toast.error(t('grid.infiniteScroll.countTotalError'), {
          description: result.error,
        });
      }
    } catch (err) {
      if (generationRef.current !== generation) return;
      if (!countCancelledRef.current) {
        toast.error(t('grid.infiniteScroll.countTotalError'), {
          description: errorText(err, '') || undefined,
        });
      }
    } finally {
      if (generationRef.current === generation) {
        countingTotalRef.current = false;
        countQueryIdRef.current = null;
        setIsCountingTotal(false);
      }
    }
  }, [
    enabled,
    filters,
    namespace,
    scope,
    searchColumns,
    searchMode,
    searchTerm,
    sessionId,
    t,
    tableName,
  ]);

  const cancelExactTotal = useCallback(() => {
    const queryId = countQueryIdRef.current;
    if (!queryId) return;
    // Marked before the round-trip so the count's own rejection is not
    // reported to the user as a failure.
    countCancelledRef.current = true;
    cancelQuery(sessionId, queryId).catch(() => {});
  }, [sessionId]);

  // `keepRows` restarts the walk without emptying the grid. The table and its
  // filters have not changed — only the way the next pages will be fetched — so
  // the rows and the total on screen are still the right ones, and blanking
  // them would be a flash with nothing behind it.
  const reset = useCallback(
    (keepRows = false) => {
      generationRef.current += 1;
      currentPageRef.current = 1;
      nextCursorRef.current = null;
      keysetColumnsRef.current = undefined;
      keysetPinnedRef.current = false;
      fetchingRef.current = false;
      countingTotalRef.current = false;
      payloadBytesRef.current = 0;
      if (keepRows) {
        silentRestartRef.current = true;
        setSilentRestartNonce(nonce => nonce + 1);
      } else {
        // Cleared with the rows: an exact total kept alone would let the estimate
        // that follows overwrite a number the user paid a scan for.
        knownTotalRef.current = null;
        setAllRows([]);
        setRowAnchors(new Map());
        setTotalRows(null);
        setTotalRowsSource(null);
        setTotalRowsAsOf(null);
      }
      setIsLoading(!keepRows);
      setIsFetchingMore(false);
      setIsCountingTotal(false);
      setIsComplete(false);
      setWindowExhausted(false);
      setBudgetExhausted(false);
      setPaginationStrategy('offset');
      setOrderingGuarantee('none');
      setError(null);
      setExecutionTimeMs(0);
      setTotalTimeMs(undefined);
      setCached(false);
      setCachedAgeMs(undefined);
    },
    [setAllRows]
  );

  // Reset when sort/search/filters change
  const tableIdentityRef = useRef(tableIdentity);
  const sortColumnRef = useRef(sortColumn);
  const sortDirectionRef = useRef(sortDirection);
  const searchTermRef = useRef(searchTerm);
  const searchColumnsRef = useRef(searchColumns);
  const searchModeRef = useRef(searchMode);
  const filtersRef = useRef(filters);

  useEffect(() => {
    const tableChanged = tableIdentityRef.current !== tableIdentity;
    const sortChanged =
      sortColumnRef.current !== sortColumn || sortDirectionRef.current !== sortDirection;
    const searchChanged = searchTermRef.current !== searchTerm;
    const filtersChanged = filtersRef.current !== filters;
    // The scope arrives with the table schema, after the first page. Reloading
    // for it only matters while a search is actually narrowing the results.
    const scopeChanged =
      (searchColumnsRef.current !== searchColumns || searchModeRef.current !== searchMode) &&
      Boolean(searchTerm);
    // The schema lands after the first page. Restarting once, while only the
    // first page is loaded, buys a stable order for the rest of the walk.
    const keysetBecameAvailable =
      keysetColumnsRef.current === undefined &&
      keysetColumns !== undefined &&
      currentPageRef.current <= 2;

    sortColumnRef.current = sortColumn;
    sortDirectionRef.current = sortDirection;
    searchTermRef.current = searchTerm;
    searchColumnsRef.current = searchColumns;
    searchModeRef.current = searchMode;
    filtersRef.current = filters;
    tableIdentityRef.current = tableIdentity;

    if (tableChanged) setColumns([]);
    if (tableChanged || sortChanged || searchChanged || filtersChanged || scopeChanged) {
      bypassCacheRef.current = false;
      reset();
    } else if (keysetBecameAvailable) {
      bypassCacheRef.current = false;
      reset(true);
    }
  }, [
    sortColumn,
    sortDirection,
    searchTerm,
    searchColumns,
    searchMode,
    keysetColumns,
    filters,
    reset,
    tableIdentity,
  ]);

  // Auto-fetch first chunk on mount or after reset
  useEffect(() => {
    if (!enabled) return;
    const restarted = silentRestartNonce > 0 && silentRestartRef.current;
    if ((allRows.length === 0 || restarted) && !fetchingRef.current && !isComplete) {
      fetchNextChunk();
    }
  }, [enabled, allRows.length, isComplete, silentRestartNonce, fetchNextChunk]);

  const reload = useCallback(() => {
    bypassCacheRef.current = false;
    reset();
  }, [reset]);

  const refresh = useCallback(() => {
    bypassCacheRef.current = true;
    reset();
  }, [reset]);

  const updateCell = useCallback<TableCellUpdateHandler>(
    async (update, acknowledgedDangerous) => {
      const generation = generationRef.current;
      const snapshot = {
        rows: allRowsRef.current,
        columns,
        primaryKey,
        sortColumn,
        filters,
        searchTerm,
        orderingGuarantee,
      };
      const isCurrent = () =>
        mountedRef.current &&
        generationRef.current === generation &&
        viewIdentityRef.current === viewIdentity;
      const { prepareTableRowUpdate, reconcileTableRowUpdate, updateTableRow } = await import(
        '@/lib/query/tableRowUpdate'
      );
      if (!isCurrent()) return { success: false };

      // An older page request can repopulate the backend cache after mutation
      // invalidation. Keep this walk fresh, including the fallback's first page.
      bypassCacheRef.current = true;
      setCached(false);
      setCachedAgeMs(undefined);
      return updateTableRow(
        sessionId,
        namespace,
        tableName,
        update,
        prepareTableRowUpdate(snapshot, update),
        {
          isCurrent,
          replace: (target, result) => {
            const replacement = reconcileTableRowUpdate(
              allRowsRef.current,
              target,
              result,
              payloadBytesRef.current
            );
            if (!replacement) return false;
            payloadBytesRef.current = replacement.payloadBytes;
            setAllRows(replacement.rows);
            setRowAnchors(prev => {
              const previousReason = prev.get(replacement.rowIndex);
              const nextReason =
                replacement.anchorReason ??
                (previousReason === 'inserted' || previousReason === 'order_changed'
                  ? previousReason
                  : undefined);
              if (nextReason === previousReason) return prev;
              const next = new Map(prev);
              if (nextReason) {
                next.set(replacement.rowIndex, nextReason);
              } else {
                next.delete(replacement.rowIndex);
              }
              return next;
            });
            return true;
          },
          reload: () => {
            refresh();
            toast.info(t('grid.updateReloaded'));
          },
        },
        acknowledgedDangerous
      );
    },
    [
      columns,
      primaryKey,
      sortColumn,
      filters,
      searchTerm,
      orderingGuarantee,
      viewIdentity,
      sessionId,
      namespace,
      tableName,
      refresh,
      setAllRows,
      t,
    ]
  );

  const insertRowLocally = useCallback(
    async (insertedValues: Record<string, Value>) => {
      const generation = generationRef.current;
      const row = await readInsertedRow(
        sessionId,
        namespace,
        tableName,
        columns,
        primaryKey,
        insertedValues
      );
      if (
        !mountedRef.current ||
        generationRef.current !== generation ||
        viewIdentityRef.current !== viewIdentity
      ) {
        return;
      }
      const inserted =
        row && reconcileTableRowInsert(allRowsRef.current, row, payloadBytesRef.current);
      if (!inserted) {
        refresh();
        return;
      }
      bypassCacheRef.current = true;
      setCached(false);
      setCachedAgeMs(undefined);
      payloadBytesRef.current = inserted.payloadBytes;
      setAllRows(inserted.rows);
      setRowAnchors(prev => {
        const next = new Map<number, RowAnchorReason>();
        next.set(0, 'inserted');
        for (const [idx, reason] of prev) {
          next.set(idx + 1, reason);
        }
        return next;
      });
      setTotalRows(prev => (typeof prev === 'number' ? prev + 1 : prev));
    },
    [columns, sessionId, namespace, tableName, primaryKey, viewIdentity, refresh, setAllRows]
  );

  const data = useMemo<QueryResult | null>(() => {
    if (columns.length === 0 && allRows.length === 0) return null;
    return {
      columns,
      rows: allRows,
      affected_rows: undefined,
      execution_time_ms: executionTimeMs,
      total_time_ms: totalTimeMs,
    };
  }, [columns, allRows, executionTimeMs, totalTimeMs]);

  return {
    data,
    totalRows,
    totalRowsSource,
    totalRowsAsOf,
    loadedRows: allRows.length,
    isLoading,
    isFetchingMore,
    isCountingTotal,
    isComplete,
    windowExhausted,
    budgetExhausted,
    paginationStrategy,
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
  };
}
