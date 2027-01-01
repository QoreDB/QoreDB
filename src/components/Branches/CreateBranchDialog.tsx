// SPDX-License-Identifier: Apache-2.0

import { AlertTriangle, GitBranch, Loader2 } from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { UpgradePrompt } from '@/components/License/UpgradePrompt';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { branchErrorCode, describeBranchError, suggestBranchName } from '@/lib/branches';
import { emitUiEvent, UI_EVENT_BRANCHES_CHANGED } from '@/lib/events/uiEvents';
import { notify } from '@/lib/notify';
import { captureWorkspaceScope } from '@/lib/stores/workspaceStore';
import {
  type BranchPlan,
  type CopyProgress,
  cancelBranchCreation,
  createBranch,
  type MaskChoices,
  previewBranch,
  type SavedConnection,
} from '@/lib/tauri';
import { useLicense } from '@/providers/LicenseProvider';
import { useSessionContext } from '@/providers/SessionProvider';
import { useWorkspace } from '@/providers/WorkspaceProvider';
import { MaskPlanEditor } from './MaskPlanEditor';

const NO_CHOICE: MaskChoices = { lifted: [], rules: [] };
const DURATIONS = ['1', '7', '30'];

interface CreateBranchDialogProps {
  connection: SavedConnection | null;
  onClose: () => void;
}

export function CreateBranchDialog({ connection, onClose }: CreateBranchDialogProps) {
  // Mounted anew each time it opens, so that nothing remains of the last one.
  if (!connection) return null;
  return <OpenDialog key={connection.id} connection={connection} onClose={onClose} />;
}

function OpenDialog({ connection, onClose }: { connection: SavedConnection; onClose: () => void }) {
  const { t } = useTranslation();
  const { projectId } = useWorkspace();
  const { isFeatureEnabled } = useLicense();
  const { branches, switchToConnection } = useSessionContext();
  const isPro = isFeatureEnabled('branches');

  const [step, setStep] = useState<'settings' | 'data'>('settings');
  const [name, setName] = useState(() =>
    suggestBranchName(
      connection.name,
      branches.filter(b => b.source.connectionId === connection.id).map(b => b.name)
    )
  );
  const [days, setDays] = useState('never');
  const [choices, setChoices] = useState(NO_CHOICE);
  const [plan, setPlan] = useState<BranchPlan | null>(null);
  /** What happens to each group when nothing is chosen. */
  const [defaults, setDefaults] = useState<BranchPlan | null>(null);
  const [isLoadingPlan, setIsLoadingPlan] = useState(false);
  const [isAcknowledged, setIsAcknowledged] = useState(false);
  const [progress, setProgress] = useState<CopyProgress | null>(null);
  const [isCreating, setIsCreating] = useState(false);
  const [isStopping, setIsStopping] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [isLimitReached, setIsLimitReached] = useState(!isPro && branches.length > 0);
  const request = useRef(0);

  const loadPlan = useCallback(
    async (next: MaskChoices) => {
      request.current += 1;
      const current = request.current;
      // The former plan stays in sight meanwhile.
      setIsLoadingPlan(true);
      setError(null);
      try {
        const loaded = await previewBranch(projectId, connection.id, next);
        if (request.current !== current) return;
        setPlan(loaded);
        if (next === NO_CHOICE) setDefaults(loaded);
      } catch (err) {
        if (request.current !== current) return;
        setPlan(null);
        setError(describeBranchError(t, err));
      } finally {
        if (request.current === current) setIsLoadingPlan(false);
      }
    },
    [connection.id, projectId, t]
  );

  useEffect(() => {
    if (!isLimitReached) void loadPlan(NO_CHOICE);
    return () => {
      request.current += 1;
    };
  }, [isLimitReached, loadPlan]);

  const isLifting = choices.lifted.length > 0;
  const isBlocked = useMemo(
    () => plan?.groups.some(group => group.problem && !group.isLifted) ?? false,
    [plan]
  );
  const canCreate =
    !!plan &&
    !isLoadingPlan &&
    !isBlocked &&
    !!name.trim() &&
    !isCreating &&
    (!isLifting || isAcknowledged);

  function handleChoices(next: MaskChoices) {
    // Each column to be copied as it is has to be agreed to.
    if (next.lifted.some(id => !choices.lifted.includes(id))) setIsAcknowledged(false);
    setChoices(next);
    void loadPlan(next);
  }

  async function handleCreate() {
    const inWorkspace = captureWorkspaceScope(projectId);
    setIsCreating(true);
    setIsStopping(false);
    setProgress(null);
    setError(null);
    try {
      const branch = await createBranch(
        projectId,
        {
          connectionId: connection.id,
          name: name.trim(),
          masks: choices,
          days: days === 'never' ? undefined : Number(days),
        },
        setProgress
      );
      emitUiEvent(UI_EVENT_BRANCHES_CHANGED);
      if (branch.skipped.length > 0) {
        notify.warning(t('branches.createdPartially', { name: branch.name }), {
          description: branch.skipped.map(item => `${item.name}: ${item.reason}`).join('\n'),
        });
      }
      onClose();
      if (inWorkspace()) await switchToConnection(branch.connection.id);
    } catch (err) {
      const code = branchErrorCode(err);
      if (code === 'branch_limit_reached') {
        setIsLimitReached(true);
      } else if (code === 'branch_name_invalid' || code === 'branch_name_taken') {
        setStep('settings');
        setError(describeBranchError(t, err));
      } else if (code === 'branch_plan_changed') {
        setChoices(NO_CHOICE);
        await loadPlan(NO_CHOICE);
        setError(describeBranchError(t, err));
      } else if (code !== 'branch_cancelled') {
        setError(describeBranchError(t, err));
      }
    } finally {
      setIsCreating(false);
    }
  }

  async function handleStop() {
    setIsStopping(true);
    try {
      await cancelBranchCreation();
    } catch (err) {
      setIsStopping(false);
      setError(describeBranchError(t, err));
    }
  }

  return (
    <Dialog open onOpenChange={open => !open && !isCreating && onClose()}>
      <DialogContent className="max-w-2xl">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <GitBranch size={18} aria-hidden />
            {t('branches.createTitle', { name: connection.name })}
          </DialogTitle>
          <DialogDescription>
            {t(step === 'settings' ? 'branches.createDescription' : 'branches.dataDescription')}
          </DialogDescription>
        </DialogHeader>

        {isLimitReached ? (
          <>
            <p className="text-sm">{t('branches.errors.branch_limit_reached')}</p>
            <UpgradePrompt feature="branches" />
          </>
        ) : isCreating ? (
          <CreationProgress progress={progress} />
        ) : step === 'settings' ? (
          <form
            id="branch-settings"
            className="space-y-4"
            onSubmit={event => {
              event.preventDefault();
              if (name.trim()) setStep('data');
            }}
          >
            <div className="space-y-1.5">
              <Label htmlFor="branch-name">{t('branches.name')}</Label>
              <Input
                id="branch-name"
                value={name}
                maxLength={80}
                autoComplete="off"
                spellCheck={false}
                onChange={event => setName(event.target.value)}
              />
            </div>
            <div className="space-y-1.5">
              <Label htmlFor="branch-duration">{t('branches.duration')}</Label>
              <Select value={days} onValueChange={setDays}>
                <SelectTrigger id="branch-duration" className="w-full">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="never">{t('branches.durationNever')}</SelectItem>
                  {DURATIONS.map(value => (
                    <SelectItem key={value} value={value}>
                      {t('branches.durationDays', { count: Number(value) })}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              <p className="text-xs text-muted-foreground">{t('branches.durationHint')}</p>
            </div>
          </form>
        ) : (
          <MaskPlanEditor
            plan={plan}
            defaults={defaults}
            hasFailed={error !== null}
            choices={choices}
            onChange={handleChoices}
            isAcknowledged={isAcknowledged}
            onAcknowledge={setIsAcknowledged}
          />
        )}

        {error && (
          <p
            role="alert"
            className="flex items-start gap-2 rounded-md border border-error/40 bg-error/10 px-3 py-2 text-sm text-error wrap-anywhere"
          >
            <AlertTriangle size={15} className="mt-0.5 shrink-0" aria-hidden />
            {error}
          </p>
        )}

        <DialogFooter>
          {isCreating ? (
            <Button variant="outline" onClick={handleStop} disabled={isStopping}>
              {isStopping && <Loader2 className="animate-spin" />}
              {t('common.cancel')}
            </Button>
          ) : isLimitReached ? (
            <Button variant="outline" onClick={onClose}>
              {t('common.close')}
            </Button>
          ) : step === 'settings' ? (
            <>
              <Button variant="outline" onClick={onClose}>
                {t('common.cancel')}
              </Button>
              <Button type="submit" form="branch-settings" disabled={!name.trim()}>
                {t('branches.next')}
              </Button>
            </>
          ) : (
            <>
              <Button
                variant="outline"
                onClick={() => {
                  setError(null);
                  setStep('settings');
                }}
              >
                {t('common.back')}
              </Button>
              {error && !plan && (
                <Button variant="outline" onClick={() => void loadPlan(choices)}>
                  {t('branches.retry')}
                </Button>
              )}
              <Button onClick={handleCreate} disabled={!canCreate}>
                {t('branches.create')}
              </Button>
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function CreationProgress({ progress }: { progress: CopyProgress | null }) {
  const { t } = useTranslation();
  const ratio = progress && progress.total > 0 ? progress.done / progress.total : 0;
  return (
    <div className="space-y-2 py-2">
      <div
        role="progressbar"
        aria-label={t('branches.creating')}
        aria-valuemin={0}
        aria-valuemax={progress?.total ?? 1}
        aria-valuenow={progress?.done ?? 0}
        className="h-1.5 overflow-hidden rounded-sm bg-muted"
      >
        <div
          className="h-full bg-(--q-accent) transition-[width]"
          style={{ width: `${ratio * 100}%` }}
        />
      </div>
      <p className="text-sm text-muted-foreground">
        {progress
          ? t('branches.copying', {
              table: progress.table,
              done: progress.done,
              total: progress.total,
            })
          : t('branches.creating')}
      </p>
    </div>
  );
}
