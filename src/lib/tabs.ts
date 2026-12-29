// SPDX-License-Identifier: Apache-2.0

import i18n from '../i18n';
import type { Branch, Namespace, QueryResult, RelationFilter, SearchFilter } from './tauri';

export type TabType =
  | 'query'
  | 'table'
  | 'database'
  | 'diff'
  | 'schema-diff'
  | 'federation'
  | 'snapshots'
  | 'notebook'
  | 'time-travel'
  | 'migrations'
  | 'plugin-output'
  | 'chat'
  | 'replay'
  | 'branch-changes';

export interface DiffSource {
  type: 'query' | 'table' | 'snapshot';
  label: string;
  namespace?: Namespace;
  connectionId?: string;
  tableName?: string;
  query?: string;
  snapshotId?: string;
  result?: QueryResult;
  truncated?: boolean;
}

export interface OpenTab {
  id: string;
  type: TabType;
  title: string;
  pinned?: boolean;
  initialQuery?: string;
  /** Connection this tab belongs to. Used by Tab Groups by Connection. */
  connectionId?: string;
  // Table-specific
  namespace?: Namespace;
  tableName?: string;
  relationFilter?: RelationFilter;
  searchFilter?: SearchFilter;
  // Diff-specific
  diffLeftSource?: DiffSource;
  diffRightSource?: DiffSource;
  // Schema-diff-specific (two connections compared structurally)
  schemaDiffLeftConnectionId?: string;
  schemaDiffRightConnectionId?: string;
  // AI-specific
  showAiPanel?: boolean;
  aiTableContext?: string;
  aiPendingExplain?: { query: string; summary: string };
  // Branch-specific
  branchId?: string;
  // Notebook-specific
  notebookPath?: string;
  notebookDirty?: boolean;
  // Time-Travel-specific
  timeTravelNamespace?: Namespace;
  timeTravelTableName?: string;
}

const WITHOUT_SESSION: ReadonlySet<TabType> = new Set([
  'plugin-output',
  'branch-changes',
  'schema-diff',
  'federation',
  'snapshots',
]);

/** Whether `tab` must not be shown with the session of `connectionId`. */
export function belongsToAnotherConnection(tab: OpenTab, connectionId?: string): boolean {
  return (
    tab.connectionId !== undefined &&
    tab.connectionId !== connectionId &&
    !WITHOUT_SESSION.has(tab.type)
  );
}

/** Whether opening `tab` only has to show `open`, which already has its content. */
export function showsSameContent(open: OpenTab, tab: OpenTab): boolean {
  if (
    open.type !== tab.type ||
    open.connectionId !== tab.connectionId ||
    open.namespace?.database !== tab.namespace?.database ||
    open.namespace?.schema !== tab.namespace?.schema ||
    open.tableName !== tab.tableName
  ) {
    return false;
  }
  switch (tab.type) {
    case 'query':
      return false;
    case 'notebook':
      return tab.notebookPath !== undefined && open.notebookPath === tab.notebookPath;
    case 'diff':
      return [open, tab].every(({ diffLeftSource, diffRightSource }) => {
        return !diffLeftSource && !diffRightSource;
      });
    case 'time-travel':
      return (
        open.timeTravelTableName === tab.timeTravelTableName &&
        open.timeTravelNamespace?.database === tab.timeTravelNamespace?.database &&
        open.timeTravelNamespace?.schema === tab.timeTravelNamespace?.schema
      );
    case 'schema-diff':
      return (
        open.schemaDiffLeftConnectionId === tab.schemaDiffLeftConnectionId &&
        open.schemaDiffRightConnectionId === tab.schemaDiffRightConnectionId
      );
    default:
      return true;
  }
}

export function generateTabId(): string {
  return `tab-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
}

export function createTableTab(
  namespace: Namespace,
  tableName: string,
  relationFilter?: RelationFilter,
  searchFilter?: SearchFilter
): OpenTab {
  return {
    id: generateTabId(),
    type: 'table',
    title: tableName,
    namespace,
    tableName,
    relationFilter,
    searchFilter,
  };
}

export function createDatabaseTab(namespace: Namespace): OpenTab {
  const title = namespace.schema ? `${namespace.database}.${namespace.schema}` : namespace.database;
  return {
    id: generateTabId(),
    type: 'database',
    title,
    namespace,
  };
}

export function createQueryTab(initialQuery?: string, namespace?: Namespace): OpenTab {
  return {
    id: generateTabId(),
    type: 'query',
    title: 'Query',
    initialQuery,
    namespace,
  };
}

export function createDiffTab(
  leftSource?: DiffSource,
  rightSource?: DiffSource,
  title?: string,
  namespace?: Namespace
): OpenTab {
  return {
    id: generateTabId(),
    type: 'diff',
    title: title ?? 'Data Diff',
    namespace: namespace ?? leftSource?.namespace ?? rightSource?.namespace,
    diffLeftSource: leftSource,
    diffRightSource: rightSource,
  };
}

export function createSchemaDiffTab(
  leftConnectionId: string,
  rightConnectionId: string,
  namespace?: Namespace,
  title?: string
): OpenTab {
  return {
    id: generateTabId(),
    type: 'schema-diff',
    title: title ?? 'Schema Diff',
    namespace,
    connectionId: leftConnectionId,
    schemaDiffLeftConnectionId: leftConnectionId,
    schemaDiffRightConnectionId: rightConnectionId,
  };
}

export function createFederationTab(initialQuery?: string): OpenTab {
  return {
    id: generateTabId(),
    type: 'federation',
    title: 'Federation',
    initialQuery,
  };
}

export function createSnapshotsTab(): OpenTab {
  return {
    id: generateTabId(),
    type: 'snapshots',
    title: 'Snapshots',
  };
}

export function createNotebookTab(title?: string, path?: string, initialQuery?: string): OpenTab {
  return {
    id: generateTabId(),
    type: 'notebook',
    title: title || 'Untitled Notebook',
    notebookPath: path,
    initialQuery,
  };
}

/** Create the singleton plugin-output tab. The `useTabs` dedup logic (matches
 *  on type + namespace + tableName + connectionId) folds repeat opens onto
 *  the same tab, so callers can call this freely. */
export function createPluginOutputTab(title: string): OpenTab {
  return {
    id: generateTabId(),
    type: 'plugin-output',
    title,
  };
}

export function createMigrationsTab(namespace?: Namespace): OpenTab {
  return {
    id: generateTabId(),
    type: 'migrations',
    title: 'Migrations',
    namespace,
  };
}

export function createChatTab(): OpenTab {
  return {
    id: generateTabId(),
    type: 'chat',
    title: 'Qore AI',
  };
}

export function createBranchChangesTab(branch: Branch, title: string): OpenTab {
  return {
    id: generateTabId(),
    type: 'branch-changes',
    title,
    connectionId: branch.connection.id,
    branchId: branch.id,
  };
}

export function createReplayTab(): OpenTab {
  return {
    id: generateTabId(),
    type: 'replay',
    title: i18n.t('replay.title'),
  };
}

export function createTimeTravelTab(namespace: Namespace, tableName: string): OpenTab {
  return {
    id: generateTabId(),
    type: 'time-travel',
    title: `History: ${tableName}`,
    namespace,
    timeTravelNamespace: namespace,
    timeTravelTableName: tableName,
  };
}
