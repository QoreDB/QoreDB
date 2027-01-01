// SPDX-License-Identifier: Apache-2.0

import { decode as msgpackDecode } from '@msgpack/msgpack';
import { Channel } from '@tauri-apps/api/core';
import type { Driver } from '@/lib/connection/drivers';
import { beginSessionWork } from '@/lib/sessionActivity';
import { invoke, isWeb, webExecuteQuery } from '@/lib/transport';
import { dangerousConfirmationToken } from './confirmation';
import type { ForeignKey } from './schema-browse';
import type { CollectionList, ColumnInfo, Namespace, QueryResult, Row, Value } from './types';

/**
 * Handlers for streaming query events. When provided to `executeQuery` with
 * `stream: true`, the wrapper creates a Tauri Channel, receives MessagePack-
 * encoded events from the backend, and invokes the handlers directly. This
 * bypasses JSON entirely for large row batches.
 */
export interface QueryStreamHandlers {
  onColumns?: (cols: ColumnInfo[]) => void;
  onRow?: (row: Row) => void;
  onRowBatch?: (rows: Row[]) => void;
  onError?: (message: string) => void;
  onDone?: (affectedRows: number) => void;
}

interface StreamMsgEnvelope {
  t: 'c' | 'r' | 'rb' | 'e' | 'd';
  v: unknown;
}

const STREAM_STALL_MS = 30_000;

export interface QueryStream {
  channel: Channel<ArrayBuffer>;
  /**
   * Resolves once `expected` messages were handled. The webview fetches a large
   * message with a second request, so a command's answer can overtake the rows
   * sent before it: read the rows only after this.
   */
  received: (expected: number | undefined) => Promise<void>;
}

export function createQueryStream(handlers: QueryStreamHandlers): QueryStream {
  const channel = new Channel<ArrayBuffer>();
  let count = 0;
  let onProgress: (() => void) | undefined;

  channel.onmessage = payload => {
    try {
      dispatchStreamMessage(payload, handlers);
    } finally {
      count += 1;
      onProgress?.();
    }
  };

  return {
    channel,
    received: expected =>
      new Promise((resolve, reject) => {
        if (expected === undefined || count >= expected) {
          resolve();
          return;
        }
        let timer: ReturnType<typeof setTimeout>;
        const watch = () => {
          clearTimeout(timer);
          timer = setTimeout(() => {
            onProgress = undefined;
            reject(new Error(`Result incomplete: ${count} of ${expected} messages received`));
          }, STREAM_STALL_MS);
        };
        onProgress = () => {
          if (count < expected) {
            watch();
            return;
          }
          clearTimeout(timer);
          onProgress = undefined;
          resolve();
        };
        watch();
      }),
  };
}

function dispatchStreamMessage(payload: ArrayBuffer, handlers: QueryStreamHandlers): void {
  // Backend sent InvokeResponseBody::Raw(bytes); payload is an ArrayBuffer
  // (or similar BufferSource depending on the runtime).
  let msg: StreamMsgEnvelope;
  try {
    msg = msgpackDecode(payload) as StreamMsgEnvelope;
  } catch (err) {
    console.warn('failed to decode stream message', err);
    return;
  }
  switch (msg.t) {
    case 'c':
      handlers.onColumns?.(msg.v as ColumnInfo[]);
      break;
    case 'rb':
      handlers.onRowBatch?.(msg.v as Row[]);
      break;
    case 'r':
      handlers.onRow?.(msg.v as Row);
      break;
    case 'e':
      handlers.onError?.(msg.v as string);
      break;
    case 'd':
      handlers.onDone?.(msg.v as number);
      break;
  }
}

export interface ExecuteQueryResponse {
  success: boolean;
  result?: QueryResult;
  extra_results?: QueryResult[];
  error?: string;
  query_id?: string;
  truncated?: boolean;
  truncated_total?: number;
  /** Messages sent on the stream channel, possibly still on their way. */
  streamed_messages?: number;
  /** Set when the query opened or ended the transaction of the session. */
  transaction_active?: boolean;
}

export async function executeQuery(
  sessionId: string,
  query: string,
  options?: {
    acknowledgedDangerous?: boolean;
    confirmationToken?: string;
    timeoutMs?: number;
    stream?: boolean;
    queryId?: string;
    namespace?: Namespace;
    streamHandlers?: QueryStreamHandlers;
    bypassLimits?: boolean;
    /**
     * Whether this execution belongs in a Query Replay Lab recording.
     * Off by default: `execute_query` also serves DDL modals, browser stats,
     * the data generator and diff sources, none of which belong in a set.
     * Only the editor, notebooks and the query library opt in.
     */
    recordable?: boolean;
  }
): Promise<ExecuteQueryResponse> {
  if (isWeb) {
    return webExecuteQuery(sessionId, query, options);
  }
  const confirmationToken =
    options?.confirmationToken ??
    (await dangerousConfirmationToken(sessionId, options?.acknowledgedDangerous));
  // The Rust command always expects an `on_stream` Channel — even for
  // non-streaming calls the arg is required. Create one with the caller's
  // handlers (empty object if none).
  const stream = createQueryStream(options?.streamHandlers ?? {});
  const endWork = beginSessionWork(sessionId);
  try {
    const response = await invoke<ExecuteQueryResponse>('execute_query', {
      sessionId,
      query,
      namespace: options?.namespace,
      acknowledgedDangerous: options?.acknowledgedDangerous,
      confirmationToken,
      queryId: options?.queryId,
      timeoutMs: options?.timeoutMs,
      stream: options?.stream,
      bypassLimits: options?.bypassLimits,
      recordable: options?.recordable,
      onStream: stream.channel,
    });
    await stream.received(response.streamed_messages);
    return response;
  } finally {
    endWork();
  }
}

/** A statement of an editor, as offsets into its text. */
export interface StatementSpan {
  from: number;
  to: number;
  /** Whether running it again may write again. */
  writes: boolean;
}

/** Cuts SQL where the engine cuts it. */
export async function splitStatements(driver: Driver, sql: string): Promise<StatementSpan[]> {
  return invoke('split_statements', { driver, sql });
}

export async function listNamespaces(sessionId: string): Promise<{
  success: boolean;
  namespaces?: Namespace[];
  error?: string;
}> {
  return invoke('list_namespaces', { sessionId });
}

export async function listCollections(
  sessionId: string,
  namespace: Namespace,
  search?: string,
  page?: number,
  page_size?: number
): Promise<{
  success: boolean;
  data?: CollectionList;
  error?: string;
}> {
  return invoke('list_collections', { sessionId, namespace, search, page, page_size });
}

export type SortDirection = 'asc' | 'desc';

export type FilterOperator =
  | 'eq'
  | 'neq'
  | 'gt'
  | 'gte'
  | 'lt'
  | 'lte'
  | 'like'
  | 'is_null'
  | 'is_not_null'
  | 'regex'
  | 'text';

export interface FilterOptions {
  /** Regex flags string for `regex` operator (subset of `imxs`). */
  regex_flags?: string;
  /** Language tag for `text` operator (e.g. "english", "french"). */
  text_language?: string;
}

export interface ColumnFilter {
  column: string;
  operator: FilterOperator;
  value: Value;
  options?: FilterOptions;
}

export interface TableQueryOptions {
  page?: number;
  page_size?: number;
  sort_column?: string;
  sort_direction?: SortDirection;
  filters?: ColumnFilter[];
  search?: string;
  /** Columns the search covers. Omitted, the driver reads the catalog itself. */
  search_columns?: string[];
  search_mode?: SearchMode;
  /** Unique key the driver may use as a keyset tie-breaker. */
  keyset_columns?: string[];
  /** Opaque cursor from a previous page; makes the driver ignore `page`. */
  cursor?: string;
  count_mode?: 'none' | 'estimated' | 'exact';
  /** Handle to pass to `cancelQuery` to interrupt an exact count. */
  query_id?: string;
}

export type SearchMode = 'contains' | 'starts_with';

export type PaginationStrategy = 'offset' | 'keyset';

export type OrderingGuarantee = 'none' | 'stable';

export type TotalRowsSource = 'exact' | 'estimated';

export interface PaginatedQueryResult {
  result: QueryResult;
  /** Null when the total is unknown. Never a lower bound. */
  total_rows: number | null;
  total_rows_source: TotalRowsSource | null;
  /** Unix ms of the statistics behind an estimate, when the engine exposes it. */
  total_rows_as_of: number | null;
  page: number;
  page_size: number;
  has_more: boolean;
  /** Cursor for the next page. Null when paging by offset or on the last page. */
  next_cursor: string | null;
  pagination_strategy: PaginationStrategy;
  ordering_guarantee: OrderingGuarantee;
}

export async function queryTable(
  sessionId: string,
  namespace: Namespace,
  table: string,
  options: TableQueryOptions = {},
  bypassCache: boolean = false
): Promise<{
  success: boolean;
  result?: PaginatedQueryResult;
  error?: string;
  /** True when the result was served from the query cache. */
  cached?: boolean;
  /** Age of the cached entry in milliseconds, when served from cache. */
  cached_age_ms?: number;
}> {
  return invoke('query_table', { sessionId, namespace, table, options, bypassCache });
}

export interface CacheConfig {
  enabled: boolean;
  ttlSecs: number;
  maxEntries: number;
}

export interface CacheStats {
  entries: number;
  hits: number;
  misses: number;
}

export async function getCacheConfig(): Promise<CacheConfig> {
  return invoke('get_cache_config');
}

export async function setCacheConfig(config: CacheConfig): Promise<CacheConfig> {
  return invoke('set_cache_config', { config });
}

export async function clearQueryCache(): Promise<void> {
  return invoke('clear_query_cache');
}

export async function getCacheStats(): Promise<CacheStats> {
  return invoke('get_cache_stats');
}

export async function peekForeignKey(
  sessionId: string,
  namespace: Namespace,
  foreignKey: ForeignKey,
  value: Value,
  limit: number = 3
): Promise<{
  success: boolean;
  result?: QueryResult;
  error?: string;
}> {
  return invoke('peek_foreign_key', { sessionId, namespace, foreignKey, value, limit });
}
