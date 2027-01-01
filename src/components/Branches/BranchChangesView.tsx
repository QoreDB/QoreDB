// SPDX-License-Identifier: Apache-2.0

import { AlertTriangle, GitBranch, Loader2, RefreshCw } from 'lucide-react';
import { type KeyboardEvent, useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { SchemaDeltaView } from '@/components/Migrations/SchemaDeltaView';
import { Button } from '@/components/ui/button';
import { countChanges, describeBranchError } from '@/lib/branches';
import { type BranchOverview, getBranchChanges } from '@/lib/tauri';
import { cn } from '@/lib/utils';
import { useSessionContext } from '@/providers/SessionProvider';
import { useWorkspace } from '@/providers/WorkspaceProvider';
import { BranchReturnPanel } from './BranchReturnPanel';
import { BranchRowsPanel } from './BranchRowsPanel';

const SECTIONS = ['rows', 'schema', 'return'] as const;
type Section = (typeof SECTIONS)[number];

/** What a branch changed since it was created, and how to bring it back. */
export function BranchChangesView({ branchId }: { branchId: string }) {
  const { t, i18n } = useTranslation();
  const { projectId } = useWorkspace();
  const { branches, sessionId } = useSessionContext();
  const branch = branches.find(candidate => candidate.id === branchId);
  const [section, setSection] = useState<Section>('rows');
  const [overview, setOverview] = useState<BranchOverview | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [isLoading, setIsLoading] = useState(true);
  /** Counts the readings: the panels read again with each of them. */
  const [revision, setRevision] = useState(0);
  const request = useRef(0);

  const load = useCallback(async () => {
    request.current += 1;
    const current = request.current;
    setIsLoading(true);
    setError(null);
    try {
      const loaded = await getBranchChanges(projectId, branchId);
      if (request.current !== current) return;
      setOverview(loaded);
      setRevision(value => value + 1);
    } catch (err) {
      if (request.current !== current) return;
      setOverview(null);
      setError(describeBranchError(t, err));
    } finally {
      if (request.current === current) setIsLoading(false);
    }
  }, [branchId, projectId, t]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: a reset opens another session on the branch.
  useEffect(() => {
    void load();
    return () => {
      request.current += 1;
    };
  }, [load, sessionId]);

  const counts: Record<Section, number | null> = {
    rows: overview && countChanges(overview.data.total),
    schema: overview?.schema.changes.length ?? null,
    return: null,
  };

  function handleTabKey(event: KeyboardEvent) {
    const step = { ArrowRight: 1, ArrowLeft: -1 }[event.key];
    if (!step) return;
    event.preventDefault();
    const next = SECTIONS[(SECTIONS.indexOf(section) + step + SECTIONS.length) % SECTIONS.length];
    setSection(next);
    document.getElementById(`branch-tab-${next}`)?.focus();
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden rounded-lg border border-border bg-background">
      <header className="flex items-center gap-3 border-b border-border px-4 py-3">
        <GitBranch size={16} className="shrink-0 text-muted-foreground" aria-hidden />
        <div className="min-w-0 flex-1">
          <h2 className="truncate text-sm font-semibold">{branch?.name}</h2>
          {branch && (
            <p className="truncate text-xs text-muted-foreground">
              {t('branches.changesSince', {
                source: branch.source.connectionName,
                date: new Date(branch.createdAt).toLocaleString(i18n.language, {
                  dateStyle: 'medium',
                  timeStyle: 'short',
                }),
              })}
            </p>
          )}
        </div>
        <Button variant="outline" size="sm" onClick={() => void load()} disabled={isLoading}>
          <RefreshCw className={cn(isLoading && 'animate-spin')} />
          {t('branches.refresh')}
        </Button>
      </header>

      <div
        role="tablist"
        aria-label={t('branches.showChanges')}
        className="flex gap-1 border-b border-border px-3"
      >
        {SECTIONS.map(value => (
          <button
            key={value}
            id={`branch-tab-${value}`}
            type="button"
            role="tab"
            aria-selected={section === value}
            aria-controls="branch-panel"
            tabIndex={section === value ? 0 : -1}
            onKeyDown={handleTabKey}
            onClick={() => setSection(value)}
            className={cn(
              '-mb-px border-b-2 px-3 py-2 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-(--q-accent)',
              section === value
                ? 'border-(--q-accent) text-foreground'
                : 'border-transparent text-muted-foreground hover:text-foreground'
            )}
          >
            {t(`branches.sections.${value}`)}
            {!!counts[value] && (
              <span className="ml-2 rounded-sm bg-muted px-1.5 py-0.5 text-xs tabular-nums">
                {counts[value].toLocaleString()}
              </span>
            )}
          </button>
        ))}
      </div>

      <div
        id="branch-panel"
        role="tabpanel"
        aria-labelledby={`branch-tab-${section}`}
        className="flex min-h-0 flex-1 flex-col"
      >
        {error ? (
          <div
            role="alert"
            className="flex flex-1 flex-col items-center justify-center gap-2 p-8 text-center"
          >
            <AlertTriangle size={24} className="text-warning" aria-hidden />
            <p className="max-w-md text-sm text-muted-foreground wrap-anywhere">{error}</p>
          </div>
        ) : !overview ? (
          <div className="flex flex-1 items-center justify-center gap-2 text-sm text-muted-foreground">
            <Loader2 size={16} className="animate-spin" aria-hidden />
            {t('branches.comparing')}
          </div>
        ) : section === 'rows' ? (
          <BranchRowsPanel key={revision} branchId={branchId} tables={overview.data.tables} />
        ) : section === 'schema' ? (
          <div className="min-h-0 flex-1 overflow-y-auto p-4">
            <SchemaDeltaView delta={overview.schema} emptyMessage={t('branches.noSchemaChange')} />
          </div>
        ) : (
          <BranchReturnPanel key={revision} branchId={branchId} name={branch?.name ?? ''} />
        )}
      </div>
    </div>
  );
}
