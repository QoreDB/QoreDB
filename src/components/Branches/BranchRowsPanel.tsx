// SPDX-License-Identifier: Apache-2.0

import { EyeOff, KeyRound, Loader2 } from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { cellText, countChanges, describeBranchError, tableLabel } from '@/lib/branches';
import {
  type BranchCell,
  type BranchRow,
  type BranchRowsPage,
  type BranchTableChanges,
  type ChangeCounts,
  getBranchRows,
  type RowChangeKind,
} from '@/lib/tauri';
import { cn } from '@/lib/utils';
import { useWorkspace } from '@/providers/WorkspaceProvider';

const PAGE = 100;

const SYMBOLS: Record<RowChangeKind, string> = { inserted: '+', updated: '~', deleted: '−' };
const TONES: Record<RowChangeKind, string> = {
  inserted: 'text-success',
  updated: 'text-warning',
  deleted: 'text-error',
};

export function BranchRowsPanel({
  branchId,
  tables,
}: {
  branchId: string;
  tables: BranchTableChanges[];
}) {
  const { t } = useTranslation();
  const [selected, setSelected] = useState(0);
  const table = tables[selected];

  if (!table) {
    return (
      <div className="flex flex-1 items-center justify-center p-8 text-sm text-muted-foreground">
        {t('branches.noRowChange')}
      </div>
    );
  }

  return (
    <div className="flex min-h-0 flex-1">
      <nav
        aria-label={t('branches.tables')}
        className="w-60 shrink-0 overflow-y-auto border-r border-border p-2"
      >
        <ul className="space-y-0.5">
          {tables.map((candidate, rank) => (
            <li key={tableLabel(candidate.table)}>
              <button
                type="button"
                aria-current={rank === selected}
                onClick={() => setSelected(rank)}
                className={cn(
                  'flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-(--q-accent)',
                  rank === selected
                    ? 'bg-muted text-foreground'
                    : 'text-muted-foreground hover:bg-muted/50'
                )}
              >
                <span className="min-w-0 flex-1 truncate" title={tableLabel(candidate.table)}>
                  {tableLabel(candidate.table)}
                </span>
                {candidate.counts && <Counts counts={candidate.counts} />}
              </button>
            </li>
          ))}
        </ul>
      </nav>
      <TableRows key={selected} branchId={branchId} changes={table} />
    </div>
  );
}

function Counts({ counts }: { counts: ChangeCounts }) {
  const { t } = useTranslation();
  const kinds: RowChangeKind[] = ['inserted', 'updated', 'deleted'];
  return (
    <span className="flex shrink-0 gap-1.5 font-mono text-xs tabular-nums">
      {kinds.flatMap(kind =>
        counts[kind] > 0
          ? [
              <span key={kind} className={TONES[kind]} title={t(`branches.kind.${kind}`)}>
                {SYMBOLS[kind]}
                {counts[kind].toLocaleString()}
              </span>,
            ]
          : []
      )}
    </span>
  );
}

function TableRows({ branchId, changes }: { branchId: string; changes: BranchTableChanges }) {
  const { t } = useTranslation();
  const { projectId } = useWorkspace();
  const [page, setPage] = useState<BranchRowsPage | null>(null);
  const [isLoading, setIsLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const isMounted = useRef(true);
  const total = changes.counts ? countChanges(changes.counts) : 0;
  const { table } = changes;

  const loadMore = useCallback(
    async (offset: number) => {
      setIsLoading(true);
      setError(null);
      try {
        const next = await getBranchRows(projectId, branchId, table, offset, PAGE);
        if (!isMounted.current) return;
        setPage(previous =>
          previous && offset > 0 ? { ...next, rows: [...previous.rows, ...next.rows] } : next
        );
      } catch (err) {
        if (isMounted.current) setError(describeBranchError(t, err));
      } finally {
        if (isMounted.current) setIsLoading(false);
      }
    },
    [branchId, projectId, t, table]
  );

  useEffect(() => {
    isMounted.current = true;
    if (total > 0) void loadMore(0);
    return () => {
      isMounted.current = false;
    };
  }, [loadMore, total]);

  const notes = [
    changes.status === 'removed' && t('branches.tableRemoved'),
    changes.keyless && t(`branches.keyless.${changes.keyless}`),
    changes.contentDiffers && t('branches.contentDiffers'),
    changes.uncomparedColumns.length > 0 &&
      t('branches.uncomparedColumns', { columns: changes.uncomparedColumns.join(', ') }),
    page && page.source !== 'compared' && t(`branches.source.${page.source}`),
  ].filter(Boolean);

  return (
    <div className="flex min-w-0 flex-1 flex-col">
      {notes.length > 0 && (
        <div className="space-y-1 border-b border-border bg-muted/40 px-4 py-2 text-xs text-muted-foreground">
          {notes.map(note => (
            <p key={String(note)}>{note}</p>
          ))}
        </div>
      )}
      <div className="min-h-0 flex-1 overflow-auto">
        {page && page.rows.length > 0 && <RowsTable page={page} />}
        {error && (
          <p role="alert" className="p-4 text-sm text-error wrap-anywhere">
            {error}
          </p>
        )}
        {isLoading && (
          <p className="flex items-center gap-2 p-4 text-sm text-muted-foreground">
            <Loader2 size={14} className="animate-spin" aria-hidden />
            {t('common.loading')}
          </p>
        )}
      </div>
      {page && total > 0 && (
        <footer className="flex items-center gap-3 border-t border-border px-4 py-2 text-xs text-muted-foreground">
          {t('branches.shownRows', {
            shown: page.rows.length.toLocaleString(),
            total: total.toLocaleString(),
          })}
          {page.rows.length < total && (
            <Button
              variant="outline"
              size="sm"
              disabled={isLoading}
              onClick={() => void loadMore(page.rows.length)}
            >
              {t('branches.loadMore')}
            </Button>
          )}
        </footer>
      )}
    </div>
  );
}

function RowsTable({ page }: { page: BranchRowsPage }) {
  const { t } = useTranslation();
  return (
    <table className="min-w-full border-separate border-spacing-0 text-left font-mono text-xs">
      <thead>
        <tr>
          <th
            scope="col"
            className="sticky top-0 left-0 z-20 border-r border-b border-border bg-muted px-3 py-1.5 font-sans font-medium"
          >
            {t('branches.change')}
          </th>
          {page.columns.map(column => (
            <th
              key={column.name}
              scope="col"
              title={column.dataType}
              className="sticky top-0 z-10 border-b border-border bg-muted px-3 py-1.5 font-medium whitespace-nowrap"
            >
              <span className="inline-flex items-center gap-1.5">
                {column.isKey && <KeyRound size={11} aria-label={t('branches.keyColumn')} />}
                {column.isMasked && <EyeOff size={11} aria-label={t('branches.maskedColumn')} />}
                {column.name}
              </span>
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        {page.rows.map((row, rank) => (
          // biome-ignore lint/suspicious/noArrayIndexKey: rows are only ever appended
          <RowLine key={rank} row={row} />
        ))}
      </tbody>
    </table>
  );
}

function RowLine({ row }: { row: BranchRow }) {
  const { t } = useTranslation();
  const cells = row.after ?? row.before ?? [];
  const changed = new Set(row.changed);
  return (
    <tr className="group">
      <th
        scope="row"
        className="sticky left-0 z-10 border-r border-b border-border bg-background px-3 py-1 text-left font-sans font-normal whitespace-nowrap group-hover:bg-muted"
      >
        <span className={cn('font-mono', TONES[row.kind])}>{SYMBOLS[row.kind]}</span>{' '}
        {t(`branches.kind.${row.kind}`)}
        {row.conflict && (
          <span
            className={cn(
              'ml-2 rounded-sm px-1.5 py-0.5',
              row.conflict === 'alreadyApplied'
                ? 'bg-muted text-muted-foreground'
                : 'bg-error/10 text-error'
            )}
          >
            {t(`branches.conflict.${row.conflict}`)}
          </span>
        )}
      </th>
      {cells.map((cell, rank) => (
        <td
          // biome-ignore lint/suspicious/noArrayIndexKey: cells follow the order of the columns
          key={rank}
          className={cn(
            'max-w-96 border-b border-border px-3 py-1 align-top',
            row.kind === 'deleted' && 'line-through opacity-70',
            changed.has(rank) && 'bg-warning/10'
          )}
        >
          {changed.has(rank) && row.before && (
            <>
              <CellText cell={row.before[rank]} className="text-muted-foreground line-through" />
              <span className="px-1 text-muted-foreground" aria-hidden>
                →
              </span>
            </>
          )}
          <CellText cell={cell} />
        </td>
      ))}
    </tr>
  );
}

function CellText({ cell, className }: { cell: BranchCell; className?: string }) {
  const text = cellText(cell);
  return (
    <span
      title={text}
      className={cn(
        'inline-block max-w-80 truncate align-bottom whitespace-pre',
        cell.kind === 'null' && 'text-muted-foreground italic',
        className
      )}
    >
      {text}
    </span>
  );
}
