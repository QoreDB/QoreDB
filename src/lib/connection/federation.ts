// SPDX-License-Identifier: BUSL-1.1

import { invoke } from '@/lib/transport';
import { createQueryStream, type QueryResult, type QueryStreamHandlers } from '../tauri';
import { isSqlServerFamily } from './driverCapabilities';

export interface FederationSource {
  alias: string;
  session_id: string;
  driver: string;
  display_name: string;
}

export interface SourceFetchInfo {
  alias: string;
  table: string;
  row_count: number;
  fetch_time_ms: number;
  row_limit_hit: boolean;
  projected_columns?: string[] | null;
  pushed_predicates?: string[];
  cache_hit?: boolean;
}

export interface FederationMeta {
  source_results: SourceFetchInfo[];
  duckdb_time_ms: number;
  total_time_ms: number;
  warnings: string[];
}

export interface FederationQueryResponse {
  success: boolean;
  result?: QueryResult;
  error?: string;
  query_id?: string;
  federation?: FederationMeta;
  streamed_messages?: number;
}

export interface FederationQueryOptions {
  timeoutMs?: number;
  stream?: boolean;
  queryId?: string;
  rowLimitPerSource?: number;
  refreshSources?: boolean;
  streamHandlers?: QueryStreamHandlers;
}

export async function executeFederationQuery(
  query: string,
  aliasMap: Record<string, string>,
  options?: FederationQueryOptions
): Promise<FederationQueryResponse> {
  const stream = createQueryStream(options?.streamHandlers ?? {});
  const response = await invoke<FederationQueryResponse>('execute_federation_query', {
    query,
    aliasMap,
    options: options
      ? {
          timeout_ms: options.timeoutMs,
          stream: options.stream,
          query_id: options.queryId,
          row_limit_per_source: options.rowLimitPerSource,
          refresh_sources: options.refreshSources,
        }
      : undefined,
    onStream: stream.channel,
  });
  await stream.received(response.streamed_messages);
  return response;
}

/** Answers whether the query was still running. */
export async function cancelFederationQuery(queryId: string): Promise<boolean> {
  return invoke('cancel_federation_query', { queryId });
}

export async function listFederationSources(): Promise<FederationSource[]> {
  return invoke('list_federation_sources');
}

/** What follows FROM and JOIN: elsewhere, `a.b.c` is a column. */
const TABLES =
  /\b(?:from|join)\s+([^()]*?)(?=[();]|\b(?:from|join|on|using|where|group|order|having|limit|union|select)\b|$)/gi;

/**
 * Quick detection of cross-database federation syntax: a table named
 * `alias.x.y` where the first part is a known alias.
 *
 * This is a fast pre-check; the backend does full AST-based validation.
 */
export function isFederationQuery(query: string, knownAliases: Set<string>): boolean {
  if (knownAliases.size === 0) return false;
  for (const [, tables] of query.matchAll(TABLES)) {
    for (const [, alias] of tables.matchAll(/\b(\w+)\.\w+\.\w+\b/g)) {
      if (knownAliases.has(alias.toLowerCase())) return true;
    }
  }
  return false;
}

/**
 * The aliases that make a query of the editor federated. The connection of the
 * tab can carry the name of its own database: `shop.dbo.orders` is then a table
 * that the engine reads by itself.
 */
export function editorAliases(
  sources: FederationSource[],
  sessionId: string | null | undefined,
  database: string | undefined
): Set<string> {
  const aliases = buildAliasSet(sources);
  const own = sources.find(source => source.session_id === sessionId);
  if (own && (isSqlServerFamily(own.driver) || own.alias === database?.toLowerCase())) {
    aliases.delete(own.alias);
  }
  return aliases;
}

export function buildAliasSet(sources: FederationSource[]): Set<string> {
  return new Set(sources.map(s => s.alias));
}

export function buildAliasMap(sources: FederationSource[]): Record<string, string> {
  return Object.fromEntries(sources.map(s => [s.alias, s.session_id]));
}
