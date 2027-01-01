// SPDX-License-Identifier: Apache-2.0

import type { Row } from '@tanstack/react-table';
import { useCallback, useState } from 'react';
import { Driver } from '@/lib/connection/drivers';
import { buildQualifiedTableName, quoteIdentifier } from '@/lib/ddl/identifiers';
import { exactIntReplacer } from '@/lib/query/exactInt';
import { sqlValueLiteral } from '@/lib/query/sqlValueLiteral';
import type { Namespace, QueryResult, TableSchema } from '@/lib/tauri';
import { formatValue, type RowData } from '../utils/dataGridUtils';

interface UseDataGridCopyProps {
  rows: Row<RowData>[];
  getSelectedRows: () => Row<RowData>[];
  result: QueryResult | null;
  tableName?: string;
  namespace?: Namespace;
  tableSchema?: TableSchema | null;
  driver?: Driver;
}

export function useDataGridCopy({
  rows,
  getSelectedRows,
  result,
  tableName,
  namespace,
  tableSchema,
  driver = Driver.Postgres,
}: UseDataGridCopyProps) {
  const [copied, setCopied] = useState<string | null>(null);

  const copyToClipboard = useCallback(
    async (format: 'csv' | 'json' | 'sql') => {
      const selectedRows = getSelectedRows();
      const rowsToCopy = selectedRows.length > 0 ? selectedRows : rows;

      if (rowsToCopy.length === 0) return;

      let content = '';
      const columnNames = result?.columns.map(c => c.name) || [];

      switch (format) {
        case 'csv': {
          const header = columnNames.join('\t');
          const dataRows = rowsToCopy.map(row =>
            columnNames
              .map(col => {
                const value = row.original[col];
                const formatted = formatValue(value);
                return formatted.replace(/[\t\n]/g, ' ');
              })
              .join('\t')
          );
          content = [header, ...dataRows].join('\n');
          break;
        }
        case 'json': {
          const jsonData = rowsToCopy.map(row => row.original);
          content = JSON.stringify(jsonData, exactIntReplacer, 2);
          break;
        }
        case 'sql': {
          if (!result) return;
          const targetTable =
            tableName && namespace
              ? buildQualifiedTableName(namespace, tableName, driver)
              : quoteIdentifier(tableName || 'table_name', driver);
          // The database computes these, and refuses a value for them.
          const computed = new Set(
            tableSchema?.columns.filter(column => column.generated).map(column => column.name)
          );
          const columns = result.columns.filter(column => !computed.has(column.name));
          const names = columns.map(column => quoteIdentifier(column.name, driver)).join(', ');
          const inserts = rowsToCopy.map(row => {
            const values = columns.map(column =>
              sqlValueLiteral(row.original[column.name], driver, column.data_type)
            );
            return `INSERT INTO ${targetTable} (${names}) VALUES (${values.join(', ')});`;
          });
          content = inserts.join('\n');
          break;
        }
      }

      await navigator.clipboard.writeText(content);
      setCopied(format);
      setTimeout(() => setCopied(null), 2000);
    },
    [rows, getSelectedRows, result, tableName, namespace, tableSchema, driver]
  );

  return { copyToClipboard, copied };
}
