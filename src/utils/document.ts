// SPDX-License-Identifier: Apache-2.0

import type { VirtualItem } from '@tanstack/react-virtual';
import type { UseTranslationOptions } from 'react-i18next';
import type { TableView } from '@/lib/export';
import { exactJsonText } from '@/lib/query/exactInt';
import type {
  CancelSupport,
  Environment,
  Namespace,
  OrderingGuarantee,
  QueryResult,
  TotalRowsSource,
  Value,
} from '@/lib/tauri';

export interface DocumentResultsProps {
  result: QueryResult;
  sessionId?: string;
  database?: string;
  collection?: string;
  environment?: Environment;
  readOnly?: boolean;
  connectionName?: string;
  connectionDatabase?: string;
  onEditDocument?: (doc: Record<string, unknown>, idValue?: Value) => void;
  onRowsDeleted?: () => void;
  exportQuery?: string;
  exportView?: TableView;
  exportNamespace?: Namespace;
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
  serverSearchTerm?: string;
  onServerSearchChange?: (search: string) => void;
}

export interface DocumentRowItemProps {
  virtualRow: VirtualItem;
  doc: DocumentRow;
  measureElement: (element: Element | null) => void;
  readOnly: boolean;
  t: (key: string, options?: UseTranslationOptions<string>) => string;
  onCopy: (row: DocumentRow) => void;
  onEdit: (doc: Record<string, unknown>, idValue?: Value) => void;
  onDelete: (row: DocumentRow) => void;
}

export type DocumentRow = {
  doc: Record<string, unknown> | unknown;
  idValue?: Value;
  idLabel?: string;
  json: string;
  search: string;
};

const DOCUMENT_COLUMN = 'document';

function coerceIdValue(id: unknown): Value | undefined {
  if (id && typeof id === 'object' && !Array.isArray(id)) {
    const oid = (id as Record<string, unknown>).$oid;
    if (typeof oid === 'string') {
      return oid;
    }
  }
  if (
    id === null ||
    typeof id === 'string' ||
    typeof id === 'number' ||
    typeof id === 'boolean' ||
    typeof id === 'object'
  ) {
    return id as Value;
  }
  return undefined;
}

function formatIdLabel(id: unknown): string {
  if (id === undefined) return '-';
  if (typeof id === 'string' || typeof id === 'number' || typeof id === 'boolean') {
    return String(id);
  }
  if (id && typeof id === 'object' && !Array.isArray(id)) {
    const oid = (id as Record<string, unknown>).$oid;
    if (typeof oid === 'string') return oid;
  }
  return exactJsonText(id);
}

function normalizeDocument(
  result: QueryResult,
  rowValues: Value[]
): Record<string, unknown> | unknown {
  if (result.columns.length === 1 && result.columns[0]?.name === DOCUMENT_COLUMN) {
    return rowValues[0] ?? {};
  }

  const data: Record<string, unknown> = {};
  result.columns.forEach((col, idx) => {
    data[col.name] = rowValues[idx];
  });
  return data;
}

export { coerceIdValue, DOCUMENT_COLUMN, formatIdLabel, normalizeDocument };
