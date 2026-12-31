// SPDX-License-Identifier: Apache-2.0

import { lazy, Suspense, useCallback, useEffect, useId, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { toast } from 'sonner';
import { AiAssistantPanel } from '@/components/AI/AiAssistantPanel';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { ResizeHandle } from '@/components/ui/resize-handle';
import {
  clampPanelSize,
  computeKeyboardResizeDelta,
  loadPanelCollapsed,
  loadPanelSize,
  savePanelCollapsed,
  savePanelSize,
} from '@/hooks/useResizableSidebar';
import { errorText } from '@/lib/errorText';
import { UI_EVENT_AI_INLINE_EDIT, UI_EVENT_OPEN_HISTORY } from '@/lib/events/uiEvents';
import { estimateBigQueryScan } from '@/lib/query/bigqueryEstimate';
import { exactJsonText } from '@/lib/query/exactInt';
import { useWorkspaceStore } from '@/lib/stores/workspaceStore';
import { createNotebookTab } from '@/lib/tabs';
import { recordQueryAndMaybeNotify } from '@/lib/usageBanner';
import { useLicense } from '@/providers/LicenseProvider';
import { useTabActions } from '@/providers/TabProvider';
import { useQueryParameters } from '../../hooks/useQueryParameters';
import { forceRefreshCache } from '../../hooks/useSchemaCache';
import { useTourManager } from '../../hooks/useTourManager';
import { getQueryDialect, isDocumentDatabase } from '../../lib/connection/driverCapabilities';
import { Driver } from '../../lib/connection/drivers';
import {
  buildAliasMap,
  cancelFederationQuery,
  editorAliases,
  executeFederationQuery,
  type FederationSource,
  isFederationQuery,
  listFederationSources,
} from '../../lib/connection/federation';
import { logError } from '../../lib/diagnostics/errorLog';
import {
  confirmationReason,
  ENVIRONMENT_CONFIG,
  getDangerousQueryTarget,
  getDropDatabaseDocumentTarget,
  isDangerousQuery,
  isDropDatabaseDocumentQuery,
  isDropDatabaseQuery,
  isMutationQuery,
} from '../../lib/environment';
import { addToHistory } from '../../lib/query/history';
import { formatSql } from '../../lib/query/sqlFormatter';
import { REDACTED } from '../../lib/redaction';
import { confirmDialog } from '../../lib/stores/confirmStore';
import {
  incrementTransactionStatements,
  setTransactionActive,
  useTransactionStore,
} from '../../lib/stores/transactionStore';
import {
  beginTransaction,
  type ColumnInfo,
  cancelQuery,
  commitTransaction,
  type DriverCapabilities,
  type Environment,
  executeQuery,
  type Namespace,
  type QueryResult,
  type QueryStreamHandlers,
  type Row,
  rollbackTransaction,
  splitStatements,
  type Value,
} from '../../lib/tauri';
import { DocumentEditorModal } from '../Editor/DocumentEditorModal';
import { MONGO_TEMPLATES } from '../Editor/mongo-constants';
import type { SQLEditorHandle } from '../Editor/SQLEditor';
import { DangerConfirmDialog } from '../Guard/DangerConfirmDialog';
import { OverrideLimitsDialog, type OverrideLimitsKind } from '../Guard/OverrideLimitsDialog';
import { ProductionConfirmDialog } from '../Guard/ProductionConfirmDialog';
import { QueryHistory } from '../History/QueryHistory';
import { DeferredQueryLibraryModal as QueryLibraryModal } from './DeferredQueryLibraryModal';
import { QueryPanelEditor } from './QueryPanelEditor';
import { QueryPanelResults, type QueryResultEntry } from './QueryPanelResults';
import { QueryPanelToolbar } from './QueryPanelToolbar';
import { QueryStatusAnnouncer } from './QueryStatusAnnouncer';
import {
  extractUseDatabase,
  getDefaultQuery,
  getDocumentTarget,
  shouldRefreshSchema,
} from './queryPanelUtils';
import { SaveQueryDialog } from './SaveQueryDialog';

const InlineEditDialog = lazy(() =>
  import('@/components/AI/InlineEditDialog').then(module => ({ default: module.InlineEditDialog }))
);
const QueryParametersDialog = lazy(() => import('./QueryParametersDialog'));

const EDITOR_HEIGHT_KEY = 'query-editor-height';
const MIN_EDITOR_HEIGHT = 100;
const DEFAULT_EDITOR_HEIGHT = 200;

const AI_PANEL_WIDTH_KEY = 'ai-panel-width';
const MIN_AI_PANEL_WIDTH = 260;
const DEFAULT_AI_PANEL_WIDTH = 320;

function getMaxEditorHeight(containerHeight?: number): number {
  const base =
    containerHeight && containerHeight > 0
      ? containerHeight
      : typeof window !== 'undefined' && window.innerHeight
        ? window.innerHeight
        : 800;
  return Math.max(MIN_EDITOR_HEIGHT, Math.floor(base * 0.8));
}

function getMaxAiPanelWidth(containerWidth?: number): number {
  const base =
    containerWidth && containerWidth > 0
      ? containerWidth
      : typeof window !== 'undefined' && window.innerWidth
        ? window.innerWidth
        : 1024;
  return Math.max(MIN_AI_PANEL_WIDTH, Math.floor(base * 0.5));
}

function isTextInputTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName.toLowerCase();
  return tag === 'input' || tag === 'textarea' || tag === 'select' || target.isContentEditable;
}

interface QueryPanelProps {
  sessionId: string | null;
  dialect?: Driver;
  driverCapabilities?: DriverCapabilities | null;
  environment?: Environment;
  readOnly?: boolean;
  connectionId?: string;
  connectionName?: string;
  connectionDatabase?: string;
  connectionWarehouse?: string;
  activeNamespace?: Namespace | null;
  initialQuery?: string;
  onSchemaChange?: () => void;
  onOpenLibrary?: () => void;
  onNamespaceChange?: (namespace: Namespace) => void;
  isActive?: boolean;
  onQueryDraftChange?: (query: string) => void;
  initialShowAiPanel?: boolean;
  aiTableContext?: string;
  initialAiExplain?: { query: string; summary: string };
}

export function QueryPanel({
  sessionId,
  dialect = Driver.Postgres,
  driverCapabilities = null,
  environment = 'development',
  readOnly = false,
  connectionId,
  connectionName,
  connectionDatabase,
  connectionWarehouse,
  activeNamespace,
  initialQuery,
  onSchemaChange,
  onOpenLibrary,
  onNamespaceChange,
  isActive = true,
  onQueryDraftChange,
  initialShowAiPanel,
  aiTableContext,
  initialAiExplain,
}: QueryPanelProps) {
  const { t } = useTranslation();
  const { openTab } = useTabActions();
  const { tier, isFeatureEnabled } = useLicense();
  const aiEnabled = isFeatureEnabled('ai');
  const isDocument = isDocumentDatabase(dialect);
  const queryDialect = getQueryDialect(dialect);
  const isSearch = queryDialect === 'search';
  const defaultQuery = getDefaultQuery(queryDialect);

  const [query, setQuery] = useState(initialQuery || defaultQuery);
  const params = useQueryParameters({
    query,
    driver: dialect,
    enabled: !isDocument && !isSearch,
  });
  const [results, setResults] = useState<QueryResultEntry[]>([]);
  const [activeResultId, setActiveResultId] = useState<string | null>(null);
  const [keepResults, setKeepResults] = useState(true);
  const [loading, setLoading] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [activeQueryId, setActiveQueryId] = useState<string | null>(null);
  const [panelError, setPanelError] = useState<string | null>(null);
  const [historyOpen, setHistoryOpen] = useState(false);
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [dangerConfirmOpen, setDangerConfirmOpen] = useState(false);
  const [dangerConfirmLabel, setDangerConfirmLabel] = useState<string | undefined>(undefined);
  const [dangerConfirmInfo, setDangerConfirmInfo] = useState<string | undefined>(undefined);
  const [pendingQuery, setPendingQuery] = useState<string | null>(null);
  const [scanEstimate, setScanEstimate] = useState<{
    query: string;
    sessionId: string;
    namespace: string;
    bytes: number | null;
    acknowledgedDangerous: boolean;
    bypassLimits: boolean;
  } | null>(null);
  const scanRequest = useRef(0);
  const lastRun = useRef<string | null>(null);
  const federatedRun = useRef<string | null>(null);
  // biome-ignore lint/correctness/useExhaustiveDependencies: A context change invalidates pending scan estimates.
  useEffect(() => {
    scanRequest.current += 1;
    setScanEstimate(null);
    return () => {
      scanRequest.current += 1;
    };
  }, [sessionId, activeNamespace?.database, activeNamespace?.schema, connectionDatabase]);
  const [overrideDialogOpen, setOverrideDialogOpen] = useState(false);
  const [overrideKind, setOverrideKind] = useState<OverrideLimitsKind>('truncated');
  const [pendingOverrideQuery, setPendingOverrideQuery] = useState<string | null>(null);
  const sqlEditorRef = useRef<SQLEditorHandle>(null);
  const [saveDialogOpen, setSaveDialogOpen] = useState(false);
  const [libraryOpen, setLibraryOpen] = useState(false);
  const [queryToSave, setQueryToSave] = useState<string>('');
  const projectId = useWorkspaceStore(s => s.projectId) || 'default';
  const [showAiPanel, setShowAiPanel] = useState(
    () => initialShowAiPanel ?? !loadPanelCollapsed(AI_PANEL_WIDTH_KEY, true, projectId)
  );
  const [aiPanelWidth, setAiPanelWidth] = useState(() =>
    loadPanelSize(
      AI_PANEL_WIDTH_KEY,
      DEFAULT_AI_PANEL_WIDTH,
      MIN_AI_PANEL_WIDTH,
      getMaxAiPanelWidth(),
      projectId
    )
  );
  const aiPaneRef = useRef<HTMLDivElement>(null);
  const aiResizeDragRef = useRef({ active: false, startX: 0, startWidth: 0 });
  const latestAiPanelWidth = useRef(aiPanelWidth);
  const [pendingAiFix, setPendingAiFix] = useState<{ query: string; error: string } | null>(null);
  const [pendingAiExplain, setPendingAiExplain] = useState<{
    query: string;
    summary: string;
  } | null>(initialAiExplain ?? null);
  const [inlineEdit, setInlineEdit] = useState<{ source: string; isSelection: boolean } | null>(
    null
  );

  const handleFixWithAi = useCallback((errorQuery: string, error: string) => {
    setShowAiPanel(true);
    setPendingAiFix({ query: errorQuery, error });
  }, []);

  const handleExplainResultWithAi = useCallback((resultQuery: string, summary: string) => {
    setShowAiPanel(true);
    setPendingAiExplain({ query: resultQuery, summary });
  }, []);

  // Editor resize state
  const [editorHeight, setEditorHeight] = useState(() =>
    loadPanelSize(
      EDITOR_HEIGHT_KEY,
      DEFAULT_EDITOR_HEIGHT,
      MIN_EDITOR_HEIGHT,
      getMaxEditorHeight(),
      projectId
    )
  );
  const [editorExpanded, setEditorExpanded] = useState(() =>
    loadPanelCollapsed(EDITOR_HEIGHT_KEY, false, projectId)
  );
  const containerRef = useRef<HTMLDivElement>(null);
  const editorPaneRef = useRef<HTMLDivElement>(null);
  const editorPaneId = useId();
  const aiPaneId = useId();
  const resizeDragRef = useRef({ active: false, startY: 0, startHeight: 0, expanded: false });
  const latestEditorHeight = useRef(editorHeight);
  const prevEditorHeightRef = useRef(DEFAULT_EDITOR_HEIGHT);

  // Hydrate panel sizes & collapsed states on workspace change
  useEffect(() => {
    const nextHeight = loadPanelSize(
      EDITOR_HEIGHT_KEY,
      DEFAULT_EDITOR_HEIGHT,
      MIN_EDITOR_HEIGHT,
      getMaxEditorHeight(containerRef.current?.clientHeight),
      projectId
    );
    latestEditorHeight.current = nextHeight;
    setEditorHeight(nextHeight);
    setEditorExpanded(loadPanelCollapsed(EDITOR_HEIGHT_KEY, false, projectId));

    const nextAiWidth = loadPanelSize(
      AI_PANEL_WIDTH_KEY,
      DEFAULT_AI_PANEL_WIDTH,
      MIN_AI_PANEL_WIDTH,
      getMaxAiPanelWidth(editorPaneRef.current?.clientWidth),
      projectId
    );
    latestAiPanelWidth.current = nextAiWidth;
    setAiPanelWidth(nextAiWidth);
    if (initialShowAiPanel === undefined) {
      setShowAiPanel(!loadPanelCollapsed(AI_PANEL_WIDTH_KEY, true, projectId));
    }
  }, [projectId, initialShowAiPanel]);

  // Feature tour trigger
  const tourManager = useTourManager();
  useEffect(() => {
    if (sessionId && isActive && tourManager.shouldShowTour('first-query')) {
      const timer = setTimeout(() => tourManager.startTour('first-query'), 800);
      return () => clearTimeout(timer);
    }
  }, [sessionId, isActive, tourManager.startTour, tourManager.shouldShowTour]); // eslint-disable-line react-hooks/exhaustive-deps

  // Transaction state
  const transactionState = useTransactionStore(sessionId);
  const supportsTransactions = driverCapabilities?.transactions ?? false;

  // Federation state
  const [federationSources, setFederationSources] = useState<FederationSource[]>([]);
  const federationAliasSet = useMemo(
    () =>
      editorAliases(federationSources, sessionId, activeNamespace?.database ?? connectionDatabase),
    [federationSources, sessionId, activeNamespace?.database, connectionDatabase]
  );

  // Load federation sources when sessionId changes
  useEffect(() => {
    listFederationSources()
      .then(setFederationSources)
      .catch(() => setFederationSources([]));
  }, []);

  const isExplainSupported = useMemo(
    () => driverCapabilities?.explain ?? dialect === Driver.Postgres,
    [driverCapabilities, dialect]
  );
  const canCancel = useMemo(
    () => (driverCapabilities ? driverCapabilities.cancel !== 'none' : true),
    [driverCapabilities]
  );

  // Document Modal State
  const [docModalOpen, setDocModalOpen] = useState(false);
  const [docModalMode, setDocModalMode] = useState<'insert' | 'edit'>('insert');
  const [docModalData, setDocModalData] = useState('{}'); // JSON string
  const [docOriginalId, setDocOriginalId] = useState<Value | undefined>(undefined);
  const [docTarget, setDocTarget] = useState({ database: '', collection: '', source: '' });

  const onQueryDraftChangeRef = useRef(onQueryDraftChange);
  onQueryDraftChangeRef.current = onQueryDraftChange;
  const queryRef = useRef(query);
  queryRef.current = query;

  useEffect(() => {
    const handle = setTimeout(() => onQueryDraftChangeRef.current?.(query), 300);
    return () => clearTimeout(handle);
  }, [query]);

  useEffect(() => () => onQueryDraftChangeRef.current?.(queryRef.current), []);

  const envConfig = ENVIRONMENT_CONFIG[environment];

  const runQuery = useCallback(
    async (
      queryToRun: string,
      acknowledgedDangerous = false,
      kind: QueryResultEntry['kind'] = 'query',
      bypassLimits = false,
      acknowledgedScan = false
    ) => {
      if (!sessionId) {
        setPanelError(t('query.noConnectionError'));
        return;
      }

      setLoading(true);
      setPanelError(null);

      const queryId =
        crypto.randomUUID?.() ?? `${Date.now()}-${Math.random().toString(16).slice(2)}`;
      setActiveQueryId(queryId);
      lastRun.current = queryId;

      const startTime = performance.now();

      const streamingRows: Row[] = [];
      let streamingCols: ColumnInfo[] = [];
      let streamRafId = 0;
      const isStreamingActive = Boolean(
        driverCapabilities?.streaming && kind === 'query' && !isDocument
      );

      try {
        let streamHandlers: QueryStreamHandlers | undefined;
        if (isStreamingActive) {
          const rowBuffer: Row[] = [];
          let flushScheduled = false;

          const flushRowBuffer = () => {
            flushScheduled = false;
            if (rowBuffer.length === 0) return;
            const batch = rowBuffer.splice(0);
            setResults(prev => {
              const updated = [...prev];
              const index = updated.findIndex(e => e.id === queryId);
              if (index !== -1 && updated[index].result) {
                updated[index] = {
                  ...updated[index],
                  result: {
                    ...updated[index].result,
                    rows: updated[index].result.rows.concat(batch),
                  },
                };
              }
              return updated;
            });
          };

          const scheduleFlush = () => {
            if (!flushScheduled) {
              flushScheduled = true;
              streamRafId = requestAnimationFrame(flushRowBuffer);
            }
          };

          streamHandlers = {
            onColumns(cols) {
              streamingCols = cols;
              setResults(prev => {
                const updated = [...prev];
                const index = updated.findIndex(e => e.id === queryId);
                if (index !== -1) {
                  updated[index] = {
                    ...updated[index],
                    result: {
                      columns: streamingCols,
                      rows: [],
                      execution_time_ms: 0,
                      total_time_ms: 0,
                    },
                  };
                }
                return updated;
              });
            },
            onRow(row) {
              streamingRows.push(row);
              rowBuffer.push(row);
              scheduleFlush();
            },
            onRowBatch(batch) {
              if (batch.length === 0) return;
              for (const row of batch) {
                streamingRows.push(row);
                rowBuffer.push(row);
              }
              scheduleFlush();
            },
            onError(message) {
              setResults(prev => {
                const updated = [...prev];
                const index = updated.findIndex(e => e.id === queryId);
                if (index !== -1) {
                  updated[index].error = message;
                }
                return updated;
              });
            },
          };

          // Pre-create result entry
          const entry: QueryResultEntry = {
            id: queryId,
            kind,
            query: queryToRun,
            result: {
              columns: [],
              rows: [],
              execution_time_ms: 0,
              total_time_ms: 0,
            },
            executedAt: Date.now(),
            totalTimeMs: 0,
            executionTimeMs: 0,
            rowCount: 0,
          };
          setResults(prev => {
            const next = keepResults ? [...prev, entry] : [entry];
            if (next.length > 12) return next.slice(next.length - 12);
            return next;
          });
          setActiveResultId(queryId);
        }

        // Detect federation queries and route accordingly
        const isFederated =
          isFeatureEnabled('federation') &&
          federationSources.length >= 2 &&
          kind === 'query' &&
          !isDocument &&
          isFederationQuery(queryToRun, federationAliasSet);

        if (
          dialect === Driver.BigQuery &&
          kind === 'query' &&
          !isFederated &&
          !acknowledgedScan &&
          !/^\s*EXPLAIN\s/i.test(queryToRun)
        ) {
          const request = ++scanRequest.current;
          const namespace =
            activeNamespace ?? (connectionDatabase ? { database: connectionDatabase } : undefined);
          const bytes = await estimateBigQueryScan(sessionId, queryToRun, namespace);
          if (request !== scanRequest.current) return;
          setScanEstimate({
            query: queryToRun,
            sessionId,
            namespace: JSON.stringify(namespace),
            bytes,
            acknowledgedDangerous,
            bypassLimits,
          });
          return;
        }

        if (isFederated) federatedRun.current = queryId;
        const response = isFederated
          ? await executeFederationQuery(queryToRun, buildAliasMap(federationSources), {
              queryId,
              stream: driverCapabilities?.streaming,
              timeoutMs: 60000,
              streamHandlers,
            })
          : await executeQuery(sessionId, queryToRun, {
              acknowledgedDangerous,
              queryId,
              stream: isStreamingActive,
              namespace:
                activeNamespace ??
                (connectionDatabase ? { database: connectionDatabase } : undefined),
              streamHandlers,
              bypassLimits,
              recordable: true,
            });
        const endTime = performance.now();
        const totalTime = endTime - startTime;

        cancelAnimationFrame(streamRafId);

        const transactionActive =
          'transaction_active' in response ? response.transaction_active : undefined;
        if (typeof transactionActive === 'boolean') {
          setTransactionActive(sessionId, transactionActive);
        }

        if (response.success) {
          let finalResult = response.result;
          if (!finalResult && driverCapabilities?.streaming && kind === 'query' && !isDocument) {
            finalResult = {
              columns: streamingCols,
              rows: streamingRows,
              execution_time_ms: totalTime,
              total_time_ms: totalTime,
            };
          }

          if (finalResult) {
            const enrichedResult: QueryResult = {
              ...finalResult,
              total_time_ms: totalTime,
            } as QueryResult & { total_time_ms: number };

            const didMutate = isMutationQuery(
              queryToRun,
              queryDialect === 'document' ? 'mongodb' : 'sql'
            );
            if (kind === 'query' && didMutate) {
              const time = Math.round(enrichedResult.execution_time_ms ?? totalTime);
              if (typeof enrichedResult.affected_rows === 'number') {
                toast.success(
                  t('results.affectedRows', {
                    count: enrichedResult.affected_rows,
                    time,
                  })
                );
              } else {
                toast.success(t('results.commandOk', { time }));
              }
            }

            // A multi-statement query returns one result set per statement.
            const extraResults = isFederated
              ? []
              : ((response as { extra_results?: QueryResult[] }).extra_results ?? []);
            const spans =
              queryDialect === 'sql' && dialect && !isFederated
                ? await splitStatements(dialect, queryToRun).catch(() => [])
                : [];
            const hasSpans = spans.length === extraResults.length + 1;
            const labels = hasSpans
              ? spans.map(span => queryToRun.slice(span.from, span.to))
              : null;
            const writes = (index: number) => (hasSpans ? spans[index].writes : didMutate);

            const extraEntries: QueryResultEntry[] = extraResults.map((res, i) => ({
              id: `${queryId}#${i + 1}`,
              kind,
              query: labels ? labels[i + 1] : queryToRun,
              writes: writes(i + 1),
              result: { ...res, total_time_ms: totalTime } as QueryResult & {
                total_time_ms: number;
              },
              executedAt: Date.now(),
              totalTimeMs: totalTime,
              executionTimeMs: res.execution_time_ms,
              rowCount: res.rows.length,
            }));

            setResults(prev => {
              const updated = [...prev];
              const index = updated.findIndex(e => e.id === queryId);
              const baseEntry: QueryResultEntry = {
                id: queryId,
                kind,
                query: labels ? labels[0] : queryToRun,
                writes: writes(0),
                result: enrichedResult,
                executedAt: Date.now(),
                totalTimeMs: totalTime,
                executionTimeMs: enrichedResult.execution_time_ms,
                rowCount: enrichedResult.rows.length,
                truncated: isFederated
                  ? undefined
                  : (response as { truncated?: boolean }).truncated || undefined,
                truncatedTotal: isFederated
                  ? undefined
                  : (response as { truncated_total?: number }).truncated_total,
              };
              if (index !== -1) {
                updated[index] = baseEntry;
              } else {
                updated.push(baseEntry);
              }

              // Drop any stale extra entries from a previous run of this query id.
              const merged = updated.filter(e => !e.id.startsWith(`${queryId}#`));
              merged.push(...extraEntries);

              if (!keepResults) return [baseEntry, ...extraEntries];
              if (merged.length > 12) return merged.slice(merged.length - 12);
              return merged;
            });

            if (!driverCapabilities?.streaming || kind !== 'query' || isDocument) {
              setActiveResultId(queryId);
            }

            addToHistory({
              query: queryToRun,
              sessionId,
              driver: dialect,
              executedAt: Date.now(),
              executionTimeMs: enrichedResult.execution_time_ms,
              totalTimeMs: totalTime,
              rowCount: enrichedResult.rows.length,
            });

            if (kind === 'query') {
              recordQueryAndMaybeNotify(tier, t);
              if (transactionActive === undefined) incrementTransactionStatements(sessionId);
            }

            if (shouldRefreshSchema(queryToRun, isDocument, dialect)) {
              forceRefreshCache(sessionId);
              onSchemaChange?.();
            }

            // Detect USE <database> and update namespace
            if (!isDocument && kind === 'query') {
              const useDb = extractUseDatabase(queryToRun);
              if (useDb) {
                onNamespaceChange?.({ database: useDb });
              }
            }
          }
        } else if (
          kind === 'query' &&
          !acknowledgedDangerous &&
          confirmationReason(response.error) !== null
        ) {
          const production = environment === 'production';
          setResults(prev => prev.filter(entry => entry.id !== queryId));
          setPendingQuery(queryToRun);
          setDangerConfirmLabel(
            production
              ? (connectionDatabase || connectionName || 'PROD').trim() || 'PROD'
              : undefined
          );
          setDangerConfirmInfo(
            [confirmationReason(response.error), production && t('environment.prodWarning')]
              .filter(Boolean)
              .join(' | ') || undefined
          );
          setDangerConfirmOpen(true);
        } else {
          const errorMsg = response.error || t('query.queryFailed');
          const isTimeout = /operation timed out/i.test(errorMsg);
          const entry: QueryResultEntry = {
            id: queryId,
            kind,
            query: queryToRun,
            error: errorMsg,
            executedAt: Date.now(),
            timedOut: isTimeout || undefined,
          };
          setResults(prev => {
            const updated = [...prev];
            const index = updated.findIndex(e => e.id === queryId);
            if (index !== -1) {
              updated[index] = entry;
              return updated;
            }
            const next = keepResults ? [...prev, entry] : [entry];
            if (next.length > 12) {
              return next.slice(next.length - 12);
            }
            return next;
          });
          setActiveResultId(queryId);
          addToHistory({
            query: queryToRun,
            sessionId,
            driver: dialect,
            executedAt: Date.now(),
            executionTimeMs: 0,
            totalTimeMs: totalTime,
            error: response.error || t('query.queryFailed'),
          });
          logError('QueryPanel', response.error || t('query.queryFailed'), queryToRun, sessionId);
          toast.error(errorMsg, {
            action: aiEnabled
              ? {
                  label: t('ai.fixWithAi'),
                  onClick: () => handleFixWithAi(queryToRun, errorMsg),
                }
              : undefined,
          });
        }
      } catch (err) {
        cancelAnimationFrame(streamRafId);

        const errorMessage = errorText(err, t('common.error'));
        const entry: QueryResultEntry = {
          id: queryId,
          kind,
          query: queryToRun,
          error: errorMessage,
          executedAt: Date.now(),
        };
        setResults(prev => {
          const updated = [...prev];
          const index = updated.findIndex(e => e.id === queryId);
          if (index !== -1) {
            updated[index] = entry;
            return updated;
          }
          const next = keepResults ? [...prev, entry] : [entry];
          if (next.length > 12) {
            return next.slice(next.length - 12);
          }
          return next;
        });
        setActiveResultId(queryId);
        logError('QueryPanel', errorMessage, queryToRun, sessionId || undefined);
        toast.error(errorMessage, {
          action: aiEnabled
            ? {
                label: t('ai.fixWithAi'),
                onClick: () => handleFixWithAi(queryToRun, errorMessage),
              }
            : undefined,
        });
      } finally {
        if (lastRun.current === queryId) {
          setLoading(false);
          setActiveQueryId(null);
        }
      }
    },
    [
      sessionId,
      dialect,
      t,
      onSchemaChange,
      onNamespaceChange,
      isDocument,
      keepResults,
      driverCapabilities,
      activeNamespace,
      connectionDatabase,
      queryDialect,
      federationSources,
      federationAliasSet,
      isFeatureEnabled,
      environment,
      connectionName,
      tier,
      aiEnabled,
      handleFixWithAi,
    ]
  );

  const executeResolvedQuery = useCallback(
    async (queryToRun: string) => {
      if (!sessionId) {
        setPanelError(t('query.noConnectionError'));
        return;
      }

      const isMutation = isMutationQuery(
        queryToRun,
        queryDialect === 'document' ? 'mongodb' : 'sql'
      );

      if (readOnly && isMutation) {
        toast.error(t('environment.blocked'));
        return;
      }

      if (
        queryToRun.includes(REDACTED) &&
        !(await confirmDialog({
          title: t('query.redactedTitle'),
          description: t('query.redactedText'),
          confirmLabel: t('query.redactedRun'),
        }))
      ) {
        return;
      }

      const isDocumentDropDatabase = isDocument && isDropDatabaseDocumentQuery(queryToRun);
      const isDangerous = (!isDocument && isDangerousQuery(queryToRun)) || isDocumentDropDatabase;
      if (isDangerous) {
        const fallbackLabel = (connectionDatabase || connectionName || 'PROD').trim() || 'PROD';
        const target = isDocumentDropDatabase
          ? (getDropDatabaseDocumentTarget(queryToRun) ?? activeNamespace?.database ?? null)
          : getDangerousQueryTarget(queryToRun);
        const isDropDatabase =
          isDocumentDropDatabase || (!isDocument && isDropDatabaseQuery(queryToRun));
        const requiresTyping = environment === 'production' || isDropDatabase;
        const warningInfoParts = [];
        if (target) {
          warningInfoParts.push(t('environment.dangerousQueryTarget', { target }));
        }
        if (environment === 'production') {
          warningInfoParts.push(t('environment.prodWarning'));
        }
        setPendingQuery(queryToRun);
        setDangerConfirmLabel(requiresTyping ? target || fallbackLabel : undefined);
        setDangerConfirmInfo(warningInfoParts.length ? warningInfoParts.join(' | ') : undefined);
        setDangerConfirmOpen(true);
        return;
      }

      if (environment === 'production' && isMutation) {
        setPendingQuery(queryToRun);
        setConfirmOpen(true);
        return;
      }

      await runQuery(queryToRun, false, 'query');
    },
    [
      sessionId,
      isDocument,
      readOnly,
      environment,
      t,
      runQuery,
      connectionDatabase,
      connectionName,
      queryDialect,
      activeNamespace,
    ]
  );

  const handleExecute = useCallback(
    async (queryText?: string) => {
      if (!sessionId) {
        setPanelError(t('query.noConnectionError'));
        return;
      }

      const rawQuery = queryText || query;
      if (!rawQuery.trim()) return;

      const queryToRun = params.resolve(rawQuery, 'query');
      if (queryToRun === null) return;
      await executeResolvedQuery(queryToRun);
    },
    [sessionId, query, params, t, executeResolvedQuery]
  );

  const handleConfirm = useCallback(async () => {
    if (!pendingQuery) {
      setConfirmOpen(false);
      return;
    }

    const queryToRun = pendingQuery;
    setPendingQuery(null);
    setConfirmOpen(false);
    await runQuery(queryToRun, true, 'query');
  }, [pendingQuery, runQuery]);

  const handleOverrideLimits = useCallback(
    (queryToRerun: string, kind: 'truncated' | 'timeout') => {
      setPendingOverrideQuery(queryToRerun);
      setOverrideKind(kind);
      setOverrideDialogOpen(true);
    },
    []
  );

  const handleOverrideConfirm = useCallback(async () => {
    if (!pendingOverrideQuery) {
      setOverrideDialogOpen(false);
      return;
    }
    const queryToRun = pendingOverrideQuery;
    setPendingOverrideQuery(null);
    setOverrideDialogOpen(false);
    toast.info(t('query.overrideLimits.toast'));
    await runQuery(queryToRun, true, 'query', true);
  }, [pendingOverrideQuery, runQuery, t]);

  const handleDangerConfirm = useCallback(async () => {
    if (!pendingQuery) {
      setDangerConfirmOpen(false);
      return;
    }

    const queryToRun = pendingQuery;
    setPendingQuery(null);
    setDangerConfirmOpen(false);
    setDangerConfirmInfo(undefined);
    setDangerConfirmLabel(undefined);
    await runQuery(queryToRun, true, 'query');
  }, [pendingQuery, runQuery]);

  const handleCancel = useCallback(async () => {
    if (!sessionId || !loading) return;
    if (!canCancel) {
      toast.error(t('query.cancelNotSupported'));
      return;
    }

    setCancelling(true);
    scanRequest.current += 1;
    try {
      // Federation runs beside the connection, which does not know its queries.
      const response =
        activeQueryId && federatedRun.current === activeQueryId
          ? { success: await cancelFederationQuery(activeQueryId), error: undefined }
          : await cancelQuery(sessionId, activeQueryId ?? undefined);
      if (response.success) setLoading(false);
      else toast.error(response.error || t('query.cancelFailed'));
    } catch (err) {
      toast.error(t('query.cancelFailed'), {
        description: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setCancelling(false);
    }
  }, [sessionId, loading, activeQueryId, canCancel, t]);

  const openDocModal = useCallback(
    (source: string): boolean => {
      const target = getDocumentTarget(source, activeNamespace?.database ?? connectionDatabase);
      if (!target.database || !target.collection) {
        toast.error(t('document.noTarget'));
        return false;
      }
      setDocTarget({ database: target.database, collection: target.collection, source });
      setDocModalOpen(true);
      return true;
    },
    [activeNamespace, connectionDatabase, t]
  );

  const handleEditDocument = useCallback(
    (source: string, doc: Record<string, unknown>, idValue?: Value) => {
      if (!isDocument || !openDocModal(source)) return;
      setDocModalMode('edit');
      setDocModalData(exactJsonText(doc, 2));
      setDocOriginalId(idValue);
    },
    [isDocument, openDocModal]
  );

  const handleNewDocument = () => {
    if (!openDocModal(query)) return;
    setDocModalMode('insert');
    setDocModalData('{\n  \n}');
    setDocOriginalId(undefined);
  };

  const handleTemplateSelect = useCallback((templateKey: keyof typeof MONGO_TEMPLATES) => {
    setQuery(prev => MONGO_TEMPLATES[templateKey] ?? prev);
  }, []);

  const handleFormat = useCallback(async () => {
    if (isDocument) return;
    const queryToFormat = query;
    const formatted = await formatSql(queryToFormat, dialect);
    setQuery(current => (current === queryToFormat ? formatted : current));
  }, [dialect, isDocument, query]);

  const handleConvertToNotebook = useCallback(() => {
    const tab = createNotebookTab(undefined, undefined, query);
    tab.namespace = activeNamespace ?? undefined;
    openTab(tab);
  }, [query, activeNamespace, openTab]);

  /** Shows what a query reads now, unless it would write again. */
  const refreshResult = useCallback(
    (source: string) => {
      if (!isMutationQuery(source, queryDialect === 'document' ? 'mongodb' : 'sql')) {
        void handleExecute(source);
      }
    },
    [handleExecute, queryDialect]
  );

  const executeResolvedExplain = useCallback(
    async (queryToExplain: string) => {
      const statements = dialect ? await splitStatements(dialect, queryToExplain) : [];
      if (statements.length !== 1) {
        toast.error(t('query.explainOneStatement'));
        return;
      }
      // Its plan is asked for, but whatever follows would run.
      const [{ from, to }] = statements;
      const trimmed = queryToExplain.slice(from, to);
      // The driver declares its own EXPLAIN syntax; the PostgreSQL form is the
      // fallback while capabilities are still loading.
      const prefix = driverCapabilities?.explain_prefix ?? 'EXPLAIN (FORMAT JSON)';
      await runQuery(`${prefix} ${trimmed}`, false, 'explain');
    },
    [dialect, driverCapabilities, runQuery, t]
  );

  const handleExplain = useCallback(async () => {
    if (!sessionId || isDocument || !isExplainSupported) {
      return;
    }
    const selection = sqlEditorRef.current?.getSelection();
    const rawToExplain = selection?.trim()
      ? selection
      : ((await sqlEditorRef.current?.getStatement()) ?? query);
    if (!rawToExplain.trim()) return;

    const queryToExplain = params.resolve(rawToExplain, 'explain');
    if (queryToExplain === null) return;
    await executeResolvedExplain(queryToExplain);
  }, [sessionId, isDocument, isExplainSupported, query, params, executeResolvedExplain]);

  const handleConfirmParameters = useCallback(async () => {
    const action = params.confirm();
    if (!action) return;
    if (action.mode === 'explain') {
      await executeResolvedExplain(action.sql);
    } else {
      await executeResolvedQuery(action.sql);
    }
  }, [params, executeResolvedExplain, executeResolvedQuery]);

  const handleToggleKeepResults = useCallback(() => {
    setKeepResults(prev => {
      if (prev) {
        setResults(current => {
          const active = current.find(entry => entry.id === activeResultId);
          return active ? [active] : [];
        });
      }
      return !prev;
    });
  }, [activeResultId]);

  const handleExecuteCurrent = useCallback(() => handleExecute(), [handleExecute]);
  const handleExecuteSelection = useCallback(
    (selection: string) => handleExecute(selection),
    [handleExecute]
  );

  const handleAiToggle = useCallback(() => {
    setShowAiPanel(prev => {
      const next = !prev;
      savePanelCollapsed(AI_PANEL_WIDTH_KEY, !next, projectId);
      return next;
    });
  }, [projectId]);

  // Editor resize handlers
  const handleResizeMouseDown = useCallback(
    (e: React.MouseEvent) => {
      e.preventDefault();
      resizeDragRef.current = {
        active: true,
        startY: e.clientY,
        startHeight: editorHeight,
        expanded: editorExpanded,
      };
      latestEditorHeight.current = editorHeight;
      document.body.style.userSelect = 'none';
      document.body.style.cursor = 'row-resize';
    },
    [editorHeight, editorExpanded]
  );

  const handleResetEditorHeight = useCallback(() => {
    const maxHeight = getMaxEditorHeight(containerRef.current?.clientHeight);
    const next = clampPanelSize(DEFAULT_EDITOR_HEIGHT, MIN_EDITOR_HEIGHT, maxHeight);
    latestEditorHeight.current = next;
    setEditorExpanded(false);
    setEditorHeight(next);
    savePanelSize(EDITOR_HEIGHT_KEY, next, projectId);
    savePanelCollapsed(EDITOR_HEIGHT_KEY, false, projectId);
    if (editorPaneRef.current) {
      editorPaneRef.current.style.height = `${next}px`;
    }
  }, [projectId]);

  const handleToggleExpand = useCallback(() => {
    setEditorExpanded(prev => {
      const next = !prev;
      if (next) {
        prevEditorHeightRef.current = editorHeight;
      } else {
        setEditorHeight(prevEditorHeightRef.current);
      }
      savePanelCollapsed(EDITOR_HEIGHT_KEY, next, projectId);
      return next;
    });
  }, [editorHeight, projectId]);

  const handleEditorResizeKeyDown = useCallback(
    (e: React.KeyboardEvent) => {
      if (e.key === 'Enter') {
        e.preventDefault();
        handleToggleExpand();
        return;
      }
      const action = computeKeyboardResizeDelta(e.key, 'vertical', e.shiftKey);
      if (action === null) return;
      e.preventDefault();
      const maxHeight = getMaxEditorHeight(containerRef.current?.clientHeight);
      const nextHeight =
        action === 'min'
          ? MIN_EDITOR_HEIGHT
          : action === 'max'
            ? maxHeight
            : clampPanelSize(editorHeight + action, MIN_EDITOR_HEIGHT, maxHeight);
      if (editorExpanded) {
        setEditorExpanded(false);
        savePanelCollapsed(EDITOR_HEIGHT_KEY, false, projectId);
      }
      latestEditorHeight.current = nextHeight;
      setEditorHeight(nextHeight);
      savePanelSize(EDITOR_HEIGHT_KEY, nextHeight, projectId);
    },
    [editorExpanded, editorHeight, handleToggleExpand, projectId]
  );

  // Right AI panel resize handlers
  const handleAiResizeMouseDown = useCallback(
    (e: React.MouseEvent) => {
      e.preventDefault();
      aiResizeDragRef.current = {
        active: true,
        startX: e.clientX,
        startWidth: aiPanelWidth,
      };
      latestAiPanelWidth.current = aiPanelWidth;
      document.body.style.userSelect = 'none';
      document.body.style.cursor = 'col-resize';
    },
    [aiPanelWidth]
  );

  const handleResetAiPanelWidth = useCallback(() => {
    const maxWidth = getMaxAiPanelWidth(editorPaneRef.current?.clientWidth);
    const next = clampPanelSize(DEFAULT_AI_PANEL_WIDTH, MIN_AI_PANEL_WIDTH, maxWidth);
    latestAiPanelWidth.current = next;
    setAiPanelWidth(next);
    savePanelSize(AI_PANEL_WIDTH_KEY, next, projectId);
    if (aiPaneRef.current) {
      aiPaneRef.current.style.width = `${next}px`;
      aiPaneRef.current.style.minWidth = `${next}px`;
    }
  }, [projectId]);

  const handleAiResizeKeyDown = useCallback(
    (e: React.KeyboardEvent) => {
      if (e.key === 'Enter') {
        e.preventDefault();
        handleAiToggle();
        return;
      }
      const action = computeKeyboardResizeDelta(e.key, 'horizontal', e.shiftKey, true);
      if (action === null) return;
      e.preventDefault();
      const maxWidth = getMaxAiPanelWidth(editorPaneRef.current?.clientWidth);
      const nextWidth =
        action === 'min'
          ? MIN_AI_PANEL_WIDTH
          : action === 'max'
            ? maxWidth
            : clampPanelSize(aiPanelWidth + action, MIN_AI_PANEL_WIDTH, maxWidth);
      latestAiPanelWidth.current = nextWidth;
      setAiPanelWidth(nextWidth);
      savePanelSize(AI_PANEL_WIDTH_KEY, nextWidth, projectId);
    },
    [aiPanelWidth, handleAiToggle, projectId]
  );

  useEffect(() => {
    const handleMouseMove = (e: MouseEvent) => {
      if (resizeDragRef.current.active) {
        const container = containerRef.current;
        if (!container) return;
        const maxHeight = getMaxEditorHeight(container.clientHeight);
        const delta = e.clientY - resizeDragRef.current.startY;
        const newHeight = clampPanelSize(
          resizeDragRef.current.startHeight + delta,
          MIN_EDITOR_HEIGHT,
          maxHeight
        );
        latestEditorHeight.current = newHeight;
        // Resize via the DOM during the drag so we don't re-render QueryPanel on
        // every mousemove; commit to state on mouseup. Skip while expanded, where
        // the flex layout ignores the height anyway.
        if (!resizeDragRef.current.expanded && editorPaneRef.current) {
          editorPaneRef.current.style.height = `${newHeight}px`;
        }
      }

      if (aiResizeDragRef.current.active) {
        const maxWidth = getMaxAiPanelWidth(editorPaneRef.current?.clientWidth);
        const delta = aiResizeDragRef.current.startX - e.clientX;
        const newWidth = clampPanelSize(
          aiResizeDragRef.current.startWidth + delta,
          MIN_AI_PANEL_WIDTH,
          maxWidth
        );
        latestAiPanelWidth.current = newWidth;
        if (aiPaneRef.current) {
          aiPaneRef.current.style.width = `${newWidth}px`;
          aiPaneRef.current.style.minWidth = `${newWidth}px`;
        }
      }
    };

    const handleMouseUp = () => {
      if (resizeDragRef.current.active) {
        resizeDragRef.current.active = false;
        document.body.style.userSelect = '';
        document.body.style.cursor = '';
        setEditorHeight(latestEditorHeight.current);
        savePanelSize(EDITOR_HEIGHT_KEY, latestEditorHeight.current, projectId);
      }

      if (aiResizeDragRef.current.active) {
        aiResizeDragRef.current.active = false;
        document.body.style.userSelect = '';
        document.body.style.cursor = '';
        setAiPanelWidth(latestAiPanelWidth.current);
        savePanelSize(AI_PANEL_WIDTH_KEY, latestAiPanelWidth.current, projectId);
      }
    };

    document.addEventListener('mousemove', handleMouseMove);
    document.addEventListener('mouseup', handleMouseUp);
    return () => {
      document.removeEventListener('mousemove', handleMouseMove);
      document.removeEventListener('mouseup', handleMouseUp);
    };
  }, [projectId]);

  const handleBeginTransaction = useCallback(async () => {
    if (!sessionId) return;
    const result = await beginTransaction(sessionId);
    if (result.success) {
      setTransactionActive(sessionId, true);
      toast.success(t('transaction.beginSuccess'));
    } else {
      toast.error(t('transaction.beginError', { error: result.error }));
    }
  }, [sessionId, t]);

  const handleCommitTransaction = useCallback(async () => {
    if (!sessionId) return;
    const result = await commitTransaction(sessionId);
    // A failed commit ends the transaction too.
    setTransactionActive(sessionId, false);
    if (result.success) {
      toast.success(t('transaction.commitSuccess'));
    } else {
      toast.error(t('transaction.commitError', { error: result.error }));
    }
  }, [sessionId, t]);

  const handleRollbackTransaction = useCallback(async () => {
    if (!sessionId) return;
    const result = await rollbackTransaction(sessionId);
    setTransactionActive(sessionId, false);
    if (result.success) {
      toast.success(t('transaction.rollbackSuccess'));
    } else {
      toast.error(t('transaction.rollbackError', { error: result.error }));
    }
  }, [sessionId, t]);

  const handleInsertQuery = useCallback((generatedQuery: string) => {
    setQuery(generatedQuery);
  }, []);

  const handleSaveToLibrary = useCallback(() => {
    const selection = !isDocument ? sqlEditorRef.current?.getSelection() : '';
    const candidate = selection && selection.trim().length > 0 ? selection : query;
    setQueryToSave(candidate);
    setSaveDialogOpen(true);
  }, [isDocument, query]);

  useEffect(() => {
    if (!isActive) return;

    function handleKeyDown(e: KeyboardEvent) {
      if (isTextInputTarget(e.target)) return;
      if (saveDialogOpen || historyOpen || libraryOpen || confirmOpen || dangerConfirmOpen) return;

      // Mod+S: Save query to library
      if ((e.metaKey || e.ctrlKey) && !e.shiftKey && e.key.toLowerCase() === 's') {
        e.preventDefault();
        handleSaveToLibrary();
        return;
      }

      // Mod+Shift+H: Open query history
      if ((e.metaKey || e.ctrlKey) && e.shiftKey && e.key.toLowerCase() === 'h') {
        e.preventDefault();
        setHistoryOpen(true);
      }
    }

    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [
    confirmOpen,
    dangerConfirmOpen,
    handleSaveToLibrary,
    historyOpen,
    isActive,
    libraryOpen,
    saveDialogOpen,
  ]);

  useEffect(() => {
    if (!isActive) return;
    const handler = () => setHistoryOpen(true);
    window.addEventListener(UI_EVENT_OPEN_HISTORY, handler);
    return () => window.removeEventListener(UI_EVENT_OPEN_HISTORY, handler);
  }, [isActive]);

  useEffect(() => {
    if (!isActive || isDocument) return;
    const handler = () => {
      const selection = sqlEditorRef.current?.getSelection() ?? '';
      const isSelection = selection.trim().length > 0;
      const source = isSelection ? selection : queryRef.current;
      if (!source.trim()) return;
      // Pressing the shortcut again while the dialog is up must not reset it.
      setInlineEdit(prev => prev ?? { source, isSelection });
    };
    window.addEventListener(UI_EVENT_AI_INLINE_EDIT, handler);
    return () => window.removeEventListener(UI_EVENT_AI_INLINE_EDIT, handler);
  }, [isActive, isDocument]);

  return (
    <div
      ref={containerRef}
      className="flex h-full min-h-0 min-w-0 flex-1 flex-col overflow-hidden rounded-lg border border-border bg-background shadow-sm"
    >
      <QueryPanelToolbar
        loading={loading}
        cancelling={cancelling}
        sessionId={sessionId}
        environment={environment}
        envConfig={envConfig}
        readOnly={readOnly}
        isDocumentBased={isDocument}
        keepResults={keepResults}
        isExplainSupported={isExplainSupported}
        canCancel={canCancel}
        connectionName={connectionName}
        connectionDatabase={connectionDatabase}
        connectionWarehouse={dialect === Driver.Snowflake ? connectionWarehouse : undefined}
        activeNamespace={activeNamespace}
        onExecute={handleExecuteCurrent}
        onCancel={handleCancel}
        onExplain={handleExplain}
        onToggleKeepResults={handleToggleKeepResults}
        onNewDocument={handleNewDocument}
        onHistoryOpen={() => setHistoryOpen(true)}
        onLibraryOpen={() => (onOpenLibrary ? onOpenLibrary() : setLibraryOpen(true))}
        onSaveToLibrary={handleSaveToLibrary}
        onTemplateSelect={handleTemplateSelect}
        onFormat={isSearch ? undefined : handleFormat}
        onConvertToNotebook={handleConvertToNotebook}
        onAiToggle={handleAiToggle}
        aiPanelOpen={showAiPanel}
        supportsTransactions={supportsTransactions}
        transactionActive={transactionState.active}
        transactionStatements={transactionState.statementCount}
        onBeginTransaction={handleBeginTransaction}
        onCommitTransaction={handleCommitTransaction}
        onRollbackTransaction={handleRollbackTransaction}
        onInsertSnippet={template => sqlEditorRef.current?.insertSnippet(template)}
        detectedParams={params.detected}
        paramValues={params.values}
        paramDriver={dialect}
        onOpenParams={params.openDialog}
      />

      <div
        id={editorPaneId}
        ref={editorPaneRef}
        data-tour="query-editor"
        className={
          editorExpanded
            ? 'flex min-h-0 min-w-0 flex-4 overflow-hidden'
            : 'flex min-h-0 min-w-0 shrink-0 overflow-hidden'
        }
        style={editorExpanded ? undefined : { height: editorHeight }}
      >
        <div className="flex-1 min-w-0 flex flex-col">
          <QueryPanelEditor
            isDocumentBased={isDocument}
            query={query}
            loading={loading}
            dialect={dialect}
            sessionId={sessionId}
            connectionDatabase={connectionDatabase}
            activeNamespace={activeNamespace}
            onQueryChange={setQuery}
            onExecute={handleExecuteCurrent}
            onExecuteSelection={handleExecuteSelection}
            onFormat={handleFormat}
            sqlEditorRef={sqlEditorRef}
            placeholder={isDocument ? undefined : 'SELECT 1;'}
            isExpanded={editorExpanded}
            onToggleExpand={handleToggleExpand}
          />
        </div>

        {showAiPanel && (
          <>
            <ResizeHandle
              orientation="vertical"
              label={t('a11y.resizeAiPanel')}
              value={aiPanelWidth}
              min={MIN_AI_PANEL_WIDTH}
              max={getMaxAiPanelWidth()}
              controls={aiPaneId}
              onMouseDown={handleAiResizeMouseDown}
              onDoubleClick={handleResetAiPanelWidth}
              onKeyDown={handleAiResizeKeyDown}
              className="w-1 shrink-0 cursor-col-resize bg-transparent hover:bg-accent/50 focus-visible:bg-accent/60 active:bg-accent transition-colors"
            />
            <div
              id={aiPaneId}
              ref={aiPaneRef}
              style={{ width: aiPanelWidth, minWidth: aiPanelWidth }}
              className="border-l border-border shrink-0"
            >
              <AiAssistantPanel
                sessionId={sessionId}
                namespace={
                  activeNamespace ??
                  (connectionDatabase ? { database: connectionDatabase } : undefined)
                }
                onInsertQuery={handleInsertQuery}
                onClose={handleAiToggle}
                pendingFix={pendingAiFix}
                onPendingFixConsumed={() => setPendingAiFix(null)}
                pendingExplain={pendingAiExplain}
                onPendingExplainConsumed={() => setPendingAiExplain(null)}
                tableContext={aiTableContext}
              />
            </div>
          </>
        )}
      </div>

      {/* Resize handle */}
      <ResizeHandle
        orientation="horizontal"
        label={t('a11y.resizeEditor')}
        value={editorHeight}
        min={MIN_EDITOR_HEIGHT}
        max={getMaxEditorHeight()}
        controls={editorPaneId}
        onMouseDown={handleResizeMouseDown}
        onDoubleClick={handleResetEditorHeight}
        onKeyDown={handleEditorResizeKeyDown}
        className="h-1.5 shrink-0 cursor-row-resize group flex items-center justify-center hover:bg-accent/10 focus-visible:bg-accent/20 transition-colors w-full"
      >
        <span className="w-8 h-0.5 rounded-full bg-muted-foreground/20 group-hover:bg-accent/60 group-focus-visible:bg-accent transition-colors" />
      </ResizeHandle>

      <QueryStatusAnnouncer loading={loading} results={results} panelError={panelError} />
      <div data-tour="query-results" className="flex min-h-0 min-w-0 flex-1 overflow-hidden">
        <QueryPanelResults
          panelError={panelError}
          results={results}
          activeResultId={activeResultId}
          isDocumentBased={isDocument}
          sessionId={sessionId}
          connectionId={connectionId}
          connectionName={connectionName}
          connectionDatabase={connectionDatabase}
          environment={environment}
          readOnly={readOnly}
          query={query}
          dialect={dialect}
          activeNamespace={activeNamespace}
          onSelectResult={setActiveResultId}
          onCloseResult={(resultId: string) => {
            setResults(prev => {
              const next = prev.filter(entry => entry.id !== resultId);
              if (activeResultId === resultId) {
                const fallback = next[next.length - 1];
                setActiveResultId(fallback?.id || null);
              }
              return next;
            });
          }}
          onRowsDeleted={refreshResult}
          onEditDocument={handleEditDocument}
          onFixWithAi={handleFixWithAi}
          onExplainResultWithAi={handleExplainResultWithAi}
          onOverrideLimits={handleOverrideLimits}
        />
      </div>

      {inlineEdit && (
        <Suspense fallback={null}>
          <InlineEditDialog
            open
            source={inlineEdit.source}
            isSelection={inlineEdit.isSelection}
            sessionId={sessionId}
            namespace={
              activeNamespace ?? (connectionDatabase ? { database: connectionDatabase } : undefined)
            }
            onApply={rewritten => sqlEditorRef.current?.replaceSelectionOrAll(rewritten)}
            onClose={() => setInlineEdit(null)}
          />
        </Suspense>
      )}

      <QueryHistory
        isOpen={historyOpen}
        onClose={() => setHistoryOpen(false)}
        onSelectQuery={setQuery}
        sessionId={sessionId || undefined}
      />

      <ProductionConfirmDialog
        open={confirmOpen}
        onOpenChange={open => {
          setConfirmOpen(open);
          if (!open) {
            setPendingQuery(null);
          }
        }}
        title={t('environment.confirmTitle')}
        confirmationLabel={(connectionDatabase || connectionName || 'PROD').trim() || 'PROD'}
        confirmLabel={t('common.confirm')}
        onConfirm={handleConfirm}
      />

      <OverrideLimitsDialog
        open={overrideDialogOpen}
        kind={overrideKind}
        onOpenChange={open => {
          setOverrideDialogOpen(open);
          if (!open) {
            setPendingOverrideQuery(null);
          }
        }}
        onConfirm={handleOverrideConfirm}
      />

      <DangerConfirmDialog
        open={dangerConfirmOpen}
        onOpenChange={open => {
          setDangerConfirmOpen(open);
          if (!open) {
            setPendingQuery(null);
            setDangerConfirmInfo(undefined);
            setDangerConfirmLabel(undefined);
          }
        }}
        title={t('environment.dangerousQueryTitle')}
        description={t('environment.dangerousQuery')}
        warningInfo={dangerConfirmInfo}
        confirmationLabel={dangerConfirmLabel}
        confirmLabel={t('common.confirm')}
        onConfirm={handleDangerConfirm}
      />

      <Dialog
        open={scanEstimate !== null}
        onOpenChange={open => {
          if (!open) setScanEstimate(null);
        }}
      >
        <DialogContent className="max-w-md">
          <DialogHeader>
            <DialogTitle>{t('query.bigqueryScan.title')}</DialogTitle>
          </DialogHeader>
          <p className="text-sm text-muted-foreground">
            {scanEstimate?.bytes == null
              ? t('query.bigqueryScan.unknown')
              : t('query.bigqueryScan.bytes', { bytes: scanEstimate.bytes.toLocaleString() })}
          </p>
          <p className="text-sm text-muted-foreground">{t('query.bigqueryScan.hint')}</p>
          <pre className="max-h-40 overflow-auto whitespace-pre-wrap rounded-md bg-muted p-3 text-xs">
            {scanEstimate?.query}
          </pre>
          <DialogFooter>
            <Button variant="outline" onClick={() => setScanEstimate(null)}>
              {t('common.cancel')}
            </Button>
            <Button
              onClick={() => {
                const pending = scanEstimate;
                setScanEstimate(null);
                const namespace =
                  activeNamespace ??
                  (connectionDatabase ? { database: connectionDatabase } : undefined);
                if (
                  pending &&
                  pending.sessionId === sessionId &&
                  pending.namespace === JSON.stringify(namespace)
                ) {
                  void runQuery(
                    pending.query,
                    pending.acknowledgedDangerous,
                    'query',
                    pending.bypassLimits,
                    true
                  );
                }
              }}
            >
              {t('common.confirm')}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <DocumentEditorModal
        isOpen={docModalOpen}
        onClose={() => setDocModalOpen(false)}
        mode={docModalMode}
        initialData={docModalData}
        sessionId={sessionId || ''}
        database={docTarget.database}
        collection={docTarget.collection}
        originalId={docOriginalId}
        onSuccess={() => refreshResult(docTarget.source)}
        readOnly={readOnly}
        environment={environment}
        connectionName={connectionName}
        connectionDatabase={connectionDatabase}
      />

      <SaveQueryDialog
        open={saveDialogOpen}
        onOpenChange={setSaveDialogOpen}
        initialQuery={queryToSave || query}
        driver={dialect}
        database={connectionDatabase}
      />

      <QueryLibraryModal
        isOpen={libraryOpen}
        driver={dialect}
        onClose={() => setLibraryOpen(false)}
        onSelectQuery={q => setQuery(q)}
      />

      {params.dialogOpen && (
        <Suspense fallback={null}>
          <QueryParametersDialog
            open={params.dialogOpen}
            onOpenChange={params.setDialogVisibility}
            parameters={params.dialogParameters}
            sql={params.dialogSql}
            values={params.values}
            driver={dialect}
            onChange={params.setValue}
            onReset={params.reset}
            onConfirmExecute={() => {
              void handleConfirmParameters();
            }}
          />
        </Suspense>
      )}
    </div>
  );
}
