// SPDX-License-Identifier: BUSL-1.1

import { save } from '@tauri-apps/plugin-dialog';
import { writeTextFile } from '@tauri-apps/plugin-fs';
import { AlertTriangle, Copy, Download, FileCode, Loader2, Undo2 } from 'lucide-react';
import { type ReactNode, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { LicenseGate } from '@/components/License/LicenseGate';
import { prependWarnings } from '@/components/Table/translateDdlWarning';
import { WarningsBanner } from '@/components/Table/WarningsBanner';
import { Button } from '@/components/ui/button';
import { cellText, countChanges, describeBranchError, tableLabel } from '@/lib/branches';
import { loadMigrations } from '@/lib/migrations/migrationsStore';
import {
  buildMigrationFilename,
  nextVersion,
  serializeMigration,
  slugify,
} from '@/lib/migrations/parse';
import { notify } from '@/lib/notify';
import {
  type BranchReturn,
  writeBranchReturn,
  wsListMigrations,
  wsWriteMigration,
} from '@/lib/tauri';
import { useWorkspace } from '@/providers/WorkspaceProvider';

const LISTED_ROWS = 200;

interface BranchReturnPanelProps {
  branchId: string;
  name: string;
}

export function BranchReturnPanel(props: BranchReturnPanelProps) {
  return (
    <div className="min-h-0 flex-1 overflow-y-auto p-4">
      <LicenseGate feature="branches">
        <ReturnScripts {...props} />
      </LicenseGate>
    </div>
  );
}

/** The scripts to run on the source. Nothing is run from here. */
function ReturnScripts({ branchId, name }: BranchReturnPanelProps) {
  const { t } = useTranslation();
  const { projectId } = useWorkspace();
  const [result, setResult] = useState<BranchReturn | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [isWriting, setIsWriting] = useState(false);

  async function handleWrite() {
    setIsWriting(true);
    setError(null);
    try {
      setResult(await writeBranchReturn(projectId, branchId));
    } catch (err) {
      setResult(null);
      setError(describeBranchError(t, err));
    } finally {
      setIsWriting(false);
    }
  }

  async function handleSaveMigration(migration: BranchReturn['migration']) {
    try {
      const existing = await wsListMigrations();
      if (!existing) {
        notify.error(t('migrations.requiresWorkspace'));
        return;
      }
      const filename = buildMigrationFilename(nextVersion(existing), slugify(name));
      const content = serializeMigration(
        prependWarnings(migration.up, migration.warnings, t),
        migration.down
      );
      if (!(await wsWriteMigration(filename, content))) {
        notify.error(t('migrations.requiresWorkspace'));
        return;
      }
      await loadMigrations();
      notify.success(t('migrations.created'), { description: filename });
    } catch (err) {
      notify.error(t('common.unknownError'), err);
    }
  }

  async function handleSaveData(data: string) {
    try {
      const path = await save({
        defaultPath: `${slugify(name)}-data.sql`,
        filters: [{ name: 'SQL', extensions: ['sql'] }],
      });
      if (!path) return;
      await writeTextFile(path, data);
      notify.success(t('branches.return.saved'), { description: path });
    } catch (err) {
      notify.error(t('common.unknownError'), err);
    }
  }

  const losesMaskedValues = result?.excludedTables.some(({ reason }) => reason === 'maskRenamed');
  const canKeepMigration =
    result &&
    !result.migration.isEmpty &&
    !losesMaskedValues &&
    result.migration.unexpressed.length === 0;

  return (
    <div className="mx-auto max-w-4xl space-y-4">
      <div className="flex items-start gap-4">
        <p className="flex-1 text-sm text-muted-foreground">{t('branches.return.description')}</p>
        <Button onClick={handleWrite} disabled={isWriting}>
          {isWriting ? <Loader2 className="animate-spin" /> : <Undo2 />}
          {t(result ? 'branches.return.rewrite' : 'branches.return.write')}
        </Button>
      </div>

      {error && (
        <p role="alert" className="text-sm text-error wrap-anywhere">
          {error}
        </p>
      )}

      {result && (
        <>
          {result.isSourceSchemaChanged && (
            <Warning>{t('branches.return.sourceSchemaChanged')}</Warning>
          )}
          {result.hasUnmarkedMasks && <Warning>{t('branches.return.unmarkedMasks')}</Warning>}
          {result.tablesWithTriggers.length > 0 && (
            <Warning>
              {t('branches.return.triggers', {
                tables: result.tablesWithTriggers.map(tableLabel).join(', '),
              })}
            </Warning>
          )}

          <Script
            title={t('branches.return.migration')}
            content={result.migration.up}
            emptyMessage={
              losesMaskedValues
                ? t('branches.return.maskedLost')
                : result.migration.unexpressed.length > 0
                  ? t('migrations.generateUnexpressed', {
                      count: result.migration.unexpressed.length,
                    })
                  : t('branches.noSchemaChange')
            }
            isEmpty={!canKeepMigration}
            action={
              <Button
                variant="outline"
                size="sm"
                onClick={() => void handleSaveMigration(result.migration)}
              >
                <FileCode />
                {t('branches.return.saveMigration')}
              </Button>
            }
          >
            <WarningsBanner warnings={result.migration.warnings} defaultOpen />
          </Script>

          <Script
            title={t('branches.return.data')}
            content={result.data}
            emptyMessage={t('branches.return.noData')}
            isEmpty={countChanges(result.included) === 0}
            action={
              <Button variant="outline" size="sm" onClick={() => void handleSaveData(result.data)}>
                <Download />
                {t('branches.return.saveData')}
              </Button>
            }
          >
            <p className="text-xs text-muted-foreground">
              {t('branches.return.included', {
                inserted: result.included.inserted.toLocaleString(),
                updated: result.included.updated.toLocaleString(),
                deleted: result.included.deleted.toLocaleString(),
              })}
              {result.alreadyApplied > 0 &&
                ` ${t('branches.return.alreadyApplied', { count: result.alreadyApplied })}`}
            </p>
          </Script>

          <Exclusions result={result} />
        </>
      )}
    </div>
  );
}

function Warning({ children }: { children: ReactNode }) {
  return (
    <p className="flex items-start gap-2 rounded-md border border-warning/40 bg-warning/10 px-3 py-2 text-sm">
      <AlertTriangle size={15} className="mt-0.5 shrink-0 text-warning" aria-hidden />
      {children}
    </p>
  );
}

function Script({
  title,
  content,
  isEmpty,
  emptyMessage,
  action,
  children,
}: {
  title: string;
  content: string;
  isEmpty: boolean;
  emptyMessage: string;
  action: ReactNode;
  children?: ReactNode;
}) {
  const { t } = useTranslation();

  async function handleCopy() {
    try {
      await navigator.clipboard.writeText(content);
      notify.success(t('common.copied'));
    } catch (err) {
      notify.error(t('common.unknownError'), err);
    }
  }

  return (
    <section aria-label={title} className="space-y-2">
      <div className="flex items-center gap-2">
        <h3 className="flex-1 text-sm font-medium">{title}</h3>
        {!isEmpty && (
          <>
            <Button variant="outline" size="sm" onClick={() => void handleCopy()}>
              <Copy />
              {t('branches.return.copy')}
            </Button>
            {action}
          </>
        )}
      </div>
      {children}
      {isEmpty ? (
        <p className="text-sm text-muted-foreground">{emptyMessage}</p>
      ) : (
        <pre
          // biome-ignore lint/a11y/noNoninteractiveTabindex: scrolled with the keyboard
          tabIndex={0}
          className="max-h-80 overflow-auto rounded-md border border-border bg-muted/40 p-3 font-mono text-xs focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-(--q-accent)"
        >
          {content}
        </pre>
      )}
    </section>
  );
}

function Exclusions({ result }: { result: BranchReturn }) {
  const { t } = useTranslation();
  const { excludedRows, excludedTables, uncomparedColumns } = result;
  if (excludedRows.length + excludedTables.length + uncomparedColumns.length === 0) return null;
  return (
    <section aria-label={t('branches.return.excluded')} className="space-y-2">
      <h3 className="text-sm font-medium">{t('branches.return.excluded')}</h3>
      <ul className="max-h-80 divide-y divide-border overflow-y-auto rounded-md border border-border text-xs">
        {excludedTables.map(({ table, reason }) => (
          <li key={tableLabel(table)} className="flex gap-3 px-3 py-1.5">
            <span className="min-w-0 flex-1 font-mono wrap-anywhere">{tableLabel(table)}</span>
            <span className="text-muted-foreground">{t(`branches.return.table.${reason}`)}</span>
          </li>
        ))}
        {uncomparedColumns.map(({ table, columns }) => (
          <li key={tableLabel(table)} className="flex gap-3 px-3 py-1.5">
            <span className="min-w-0 flex-1 font-mono wrap-anywhere">
              {tableLabel(table)} ({columns.join(', ')})
            </span>
            <span className="text-muted-foreground">{t('branches.return.typeChanged')}</span>
          </li>
        ))}
        {excludedRows.slice(0, LISTED_ROWS).map(({ table, kind, key, reason }) => (
          <li
            key={`${tableLabel(table)}:${kind}:${key.map(cellText).join('\u0000')}`}
            className="flex gap-3 px-3 py-1.5"
          >
            <span className="min-w-0 flex-1 font-mono wrap-anywhere">
              {tableLabel(table)} ({key.map(cellText).join(', ')})
            </span>
            <span className="text-muted-foreground">
              {t(`branches.kind.${kind}`)} · {t(`branches.return.row.${reason}`)}
            </span>
          </li>
        ))}
        {excludedRows.length > LISTED_ROWS && (
          <li className="px-3 py-1.5 text-muted-foreground">
            {t('branches.return.moreRows', { count: excludedRows.length - LISTED_ROWS })}
          </li>
        )}
      </ul>
    </section>
  );
}
