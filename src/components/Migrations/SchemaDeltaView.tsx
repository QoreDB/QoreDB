// SPDX-License-Identifier: BUSL-1.1

import { useTranslation } from 'react-i18next';
import type {
  ColumnChange,
  ObjectChange,
  SchemaDelta,
  SchemaGap,
  SchemaGapKind,
  TableChange,
  TableStatus,
} from '@/lib/tauri';
import { cn } from '@/lib/utils';

const STATUS_STYLES: Record<TableStatus, string> = {
  added: 'bg-emerald-500/15 text-emerald-700 dark:text-emerald-400',
  removed: 'bg-red-500/15 text-red-700 dark:text-red-400',
  modified: 'bg-amber-500/15 text-amber-700 dark:text-amber-400',
};

type ChangeKind = ColumnChange['kind'] | ObjectChange['kind'];

const GAP_LABELS: Record<SchemaGapKind, string> = {
  trigger: 'TRIGGER',
  row_security: 'ROW LEVEL SECURITY',
  partitioning: 'PARTITION BY',
  inheritance: 'INHERITS',
  constraint: 'CONSTRAINT',
  constraint_option: 'CONSTRAINT',
  storage_option: 'WITH',
  type: 'TYPE',
  identity_option: 'IDENTITY',
  unavailable: '',
};

function gapLabel(gap: SchemaGap): string {
  const label = `${GAP_LABELS[gap.kind]} ${gap.name}`.trim();
  return gap.detail ? `${label} (${gap.detail})` : label;
}

/** `database.schema.table`, whose schema is empty where the engine has none. */
function tableName(key: string): string {
  return key.replace('..', '.');
}

function changeTone(kind: ChangeKind): string {
  if (kind === 'added') return 'text-emerald-600 dark:text-emerald-400';
  if (kind === 'removed') return 'text-red-600 dark:text-red-400';
  return 'text-amber-600 dark:text-amber-400';
}

function changeSymbol(kind: ChangeKind): string {
  if (kind === 'added') return '+';
  if (kind === 'removed') return '−';
  return '~';
}

export function SchemaDeltaView({
  delta,
  emptyMessage,
}: {
  delta: SchemaDelta;
  emptyMessage?: string;
}) {
  const { t } = useTranslation();

  if (!delta.hasChanges) {
    return (
      <div className="h-full flex flex-col items-center justify-center gap-4 text-sm text-muted-foreground">
        <p>{emptyMessage ?? t('migrations.driftNone')}</p>
        <UncomparedList delta={delta} />
      </div>
    );
  }

  const statusLabel: Record<TableStatus, string> = {
    added: t('migrations.tableAdded'),
    removed: t('migrations.tableRemoved'),
    modified: t('migrations.tableModified'),
  };

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center gap-2 text-xs">
        <SummaryChip
          tone={STATUS_STYLES.added}
          label={t('migrations.summaryAdded', { count: delta.summary.added })}
        />
        <SummaryChip
          tone={STATUS_STYLES.removed}
          label={t('migrations.summaryRemoved', { count: delta.summary.removed })}
        />
        <SummaryChip
          tone={STATUS_STYLES.modified}
          label={t('migrations.summaryModified', { count: delta.summary.modified })}
        />
      </div>

      <div className="flex flex-col gap-2">
        {delta.changes.map(change => (
          <TableChangeRow
            key={change.key}
            change={change}
            statusLabel={statusLabel[change.status]}
            t={t}
          />
        ))}
      </div>
      <UncomparedList delta={delta} />
    </div>
  );
}

/** What may differ without anyone being told, so that it is not taken for equal. */
function UncomparedList({ delta }: { delta: SchemaDelta }) {
  const { t } = useTranslation();
  if (delta.uncompared.length === 0) {
    return <p className="text-xs text-muted-foreground">{t('migrations.onlyTables')}</p>;
  }

  return (
    <div className="max-w-full rounded-md border border-border/60 px-3 py-2 text-xs text-muted-foreground">
      <p>{t('migrations.notCompared')}</p>
      <ul className="mt-1 max-h-40 overflow-y-auto font-mono">
        {delta.uncompared.map(table => (
          <li key={table.key} className="truncate">
            {tableName(table.key)}: {table.gaps.map(gapLabel).join(', ')}
          </li>
        ))}
      </ul>
      <p className="mt-1">{t('migrations.onlyTables')}</p>
    </div>
  );
}

function SummaryChip({ tone, label }: { tone: string; label: string }) {
  return <span className={cn('rounded px-1.5 py-0.5 font-medium', tone)}>{label}</span>;
}

function TableChangeRow({
  change,
  statusLabel,
  t,
}: {
  change: TableChange;
  statusLabel: string;
  t: (key: string) => string;
}) {
  return (
    <div className="rounded-md border border-border/60 overflow-hidden">
      <div className="flex items-center gap-2 px-3 py-1.5 bg-muted/30">
        <span
          className={cn(
            'rounded px-1.5 py-0.5 text-[10px] font-medium',
            STATUS_STYLES[change.status]
          )}
        >
          {statusLabel}
        </span>
        <span className="font-mono text-xs truncate">{tableName(change.key)}</span>
      </div>
      {change.status === 'modified' && (
        <div className="px-3 py-2 flex flex-col gap-1 text-xs font-mono">
          {change.isCommentChanged && (
            <div className={changeTone('comment_changed')}>
              <span className="mr-1">~</span>
              <span className="text-muted-foreground">{t('migrations.commentLabel')}</span>
            </div>
          )}
          {change.columns.map(col => {
            const detail =
              col.kind === 'comment_changed'
                ? t('migrations.commentLabel')
                : col.kind === 'expression_changed'
                  ? t('migrations.expressionLabel')
                  : col.detail;
            return (
              <div key={`${col.kind}-${col.column}`} className={changeTone(col.kind)}>
                <span className="mr-1">{changeSymbol(col.kind)}</span>
                {col.column}
                {detail && <span className="text-muted-foreground"> — {detail}</span>}
              </div>
            );
          })}
          <ObjectChanges label={t('migrations.pkLabel')} changes={change.primaryKey} />
          <ObjectChanges label={t('migrations.fkLabel')} changes={change.foreignKeys} />
          <ObjectChanges label={t('migrations.indexLabel')} changes={change.indexes} />
          <ObjectChanges label={t('migrations.checkLabel')} changes={change.checks} />
        </div>
      )}
    </div>
  );
}

function ObjectChanges({ label, changes }: { label: string; changes: ObjectChange[] }) {
  return changes.map(change => (
    <div key={`${change.kind}-${change.name}`} className={changeTone(change.kind)}>
      <span className="mr-1">{changeSymbol(change.kind)}</span>
      <span className="text-muted-foreground mr-1">{label}</span>
      {change.name}
    </div>
  ));
}
