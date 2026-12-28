// SPDX-License-Identifier: Apache-2.0

import { ChevronDown, ChevronRight, EyeOff, Loader2 } from 'lucide-react';
import { useId, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { UpgradePrompt } from '@/components/License/UpgradePrompt';
import { Checkbox } from '@/components/ui/checkbox';
import { Input } from '@/components/ui/input';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { type ColumnTreatment, chooseTreatment, columnLabel } from '@/lib/branches';
import type { BranchPlan, MaskChoices, MaskGroup, PlannedColumn } from '@/lib/tauri';
import { cn } from '@/lib/utils';
import { useLicense } from '@/providers/LicenseProvider';

const TREATMENTS: ColumnTreatment[] = ['substitute', 'null', 'clear'];
const FILTER_FROM = 12;

interface MaskPlanEditorProps {
  plan: BranchPlan | null;
  defaults: BranchPlan | null;
  hasFailed: boolean;
  choices: MaskChoices;
  onChange: (choices: MaskChoices) => void;
  isAcknowledged: boolean;
  onAcknowledge: (value: boolean) => void;
}

/** Which columns the branch replaces, and which ones it copies as they are. */
export function MaskPlanEditor({
  plan,
  defaults,
  hasFailed,
  choices,
  onChange,
  isAcknowledged,
  onAcknowledge,
}: MaskPlanEditorProps) {
  const { t } = useTranslation();
  const { isFeatureEnabled } = useLicense();
  const isPro = isFeatureEnabled('branches');
  const acknowledgeId = useId();
  const [isClearOpen, setIsClearOpen] = useState(false);
  const [filter, setFilter] = useState('');

  const strategies = useMemo(
    () => new Map(defaults?.groups.map(group => [group.id, group.strategy])),
    [defaults]
  );
  const clear = useMemo(() => {
    const wanted = filter.trim().toLowerCase();
    return (plan?.clear ?? []).filter(column => columnLabel(column).toLowerCase().includes(wanted));
  }, [plan, filter]);

  if (!plan) {
    if (hasFailed) return null;
    return (
      <div className="flex items-center gap-2 py-6 text-sm text-muted-foreground">
        <Loader2 size={16} className="animate-spin" aria-hidden />
        {t('branches.analyzing')}
      </div>
    );
  }

  return (
    <div className="min-w-0 space-y-4">
      <section className="space-y-2" aria-label={t('branches.maskedColumns')}>
        <h3 className="flex items-center gap-2 text-sm font-medium">
          <EyeOff size={14} aria-hidden />
          {t('branches.maskedColumns')}
        </h3>
        {plan.groups.length === 0 ? (
          <p className="text-sm text-muted-foreground">{t('branches.nothingDetected')}</p>
        ) : (
          <ul className="max-h-56 divide-y divide-border overflow-y-auto rounded-md border border-border">
            {plan.groups.map(group => (
              <GroupRow
                key={group.id}
                group={group}
                isPro={isPro}
                byDefault={strategies.get(group.id) ?? 'clear'}
                onChange={treatment =>
                  onChange(
                    chooseTreatment(
                      choices,
                      {
                        groupId: group.id,
                        byDefault: strategies.get(group.id) ?? 'clear',
                        columns: group.columns,
                      },
                      treatment
                    )
                  )
                }
              />
            ))}
          </ul>
        )}
      </section>

      <section className="space-y-2">
        <button
          type="button"
          aria-expanded={isClearOpen}
          onClick={() => setIsClearOpen(open => !open)}
          className="flex items-center gap-2 rounded-sm text-sm font-medium focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-(--q-accent)"
        >
          {isClearOpen ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
          {t('branches.clearColumns', { count: plan.clear.length })}
        </button>
        {isClearOpen && (
          <>
            {!isPro && <UpgradePrompt feature="branches" variant="compact" />}
            {plan.clear.length >= FILTER_FROM && (
              <Input
                value={filter}
                onChange={event => setFilter(event.target.value)}
                placeholder={t('branches.filterColumns')}
                aria-label={t('branches.filterColumns')}
                className="h-8"
              />
            )}
            <ul className="max-h-48 divide-y divide-border overflow-y-auto rounded-md border border-border">
              {clear.map(column => (
                <ClearRow
                  key={columnLabel(column)}
                  column={column}
                  isPro={isPro}
                  onChange={treatment =>
                    onChange(
                      chooseTreatment(choices, { byDefault: 'clear', columns: [column] }, treatment)
                    )
                  }
                />
              ))}
            </ul>
          </>
        )}
      </section>

      {choices.lifted.length > 0 && (
        <div className="flex items-start gap-2 rounded-md border border-warning/40 bg-warning/10 px-3 py-2">
          <Checkbox
            id={acknowledgeId}
            className="mt-0.5"
            checked={isAcknowledged}
            onCheckedChange={value => onAcknowledge(value === true)}
          />
          <label htmlFor={acknowledgeId} className="text-sm">
            {t('branches.acknowledgeClear')}
          </label>
        </div>
      )}
    </div>
  );
}

function GroupRow({
  group,
  isPro,
  byDefault,
  onChange,
}: {
  group: MaskGroup;
  isPro: boolean;
  byDefault: ColumnTreatment;
  onChange: (treatment: ColumnTreatment) => void;
}) {
  const { t } = useTranslation();
  const isBlocking = group.problem !== null && !group.isLifted;
  return (
    <li className={cn('flex items-start gap-3 px-3 py-2', isBlocking && 'bg-error/10')}>
      <div className="min-w-0 flex-1">
        {group.columns.map(column => (
          <ColumnName key={columnLabel(column)} column={column} />
        ))}
        <p className="text-xs text-muted-foreground">
          {t(`branches.reason.${group.reason}`)}
          {group.columns.length > 1 && ` · ${t('branches.linkedColumns')}`}
        </p>
        {isBlocking && (
          <p className="text-xs text-error">{t(`branches.problem.${group.problem}`)}</p>
        )}
      </div>
      <TreatmentSelect
        value={group.isLifted ? 'clear' : group.strategy}
        label={group.columns.map(columnLabel).join(', ')}
        isDisabled={group.reason === 'connection'}
        // Copying a detected column as it is takes no rule.
        isAllowed={treatment => isPro || treatment === byDefault || treatment === 'clear'}
        onChange={onChange}
      />
    </li>
  );
}

function ClearRow({
  column,
  isPro,
  onChange,
}: {
  column: PlannedColumn;
  isPro: boolean;
  onChange: (treatment: ColumnTreatment) => void;
}) {
  return (
    <li className="flex items-center gap-3 px-3 py-1">
      <div className="min-w-0 flex-1">
        <ColumnName column={column} />
      </div>
      {isPro && (
        <TreatmentSelect
          value="clear"
          label={columnLabel(column)}
          isAllowed={() => true}
          onChange={onChange}
        />
      )}
    </li>
  );
}

function ColumnName({ column }: { column: PlannedColumn }) {
  return (
    <p className="font-mono text-xs wrap-anywhere">
      {columnLabel(column)}{' '}
      <span className="text-muted-foreground">{column.dataType.toLowerCase()}</span>
    </p>
  );
}

function TreatmentSelect({
  value,
  label,
  isDisabled = false,
  isAllowed,
  onChange,
}: {
  value: ColumnTreatment;
  label: string;
  isDisabled?: boolean;
  isAllowed: (treatment: ColumnTreatment) => boolean;
  onChange: (treatment: ColumnTreatment) => void;
}) {
  const { t } = useTranslation();
  return (
    <Select
      value={value}
      disabled={isDisabled}
      onValueChange={next => onChange(next as ColumnTreatment)}
    >
      <SelectTrigger
        size="sm"
        className="w-40 shrink-0 text-xs"
        aria-label={t('branches.treatmentOf', { column: label })}
      >
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {TREATMENTS.map(treatment => (
          <SelectItem key={treatment} value={treatment} disabled={!isAllowed(treatment)}>
            {t(`branches.treatment.${treatment}`)}
            {!isAllowed(treatment) && ' (Pro)'}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}
