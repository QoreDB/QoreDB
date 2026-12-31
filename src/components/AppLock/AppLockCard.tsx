// SPDX-License-Identifier: Apache-2.0

import { Lock } from 'lucide-react';
import { type FormEvent, useId, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { toast } from 'sonner';
import { SettingsCard } from '@/components/Settings/SettingsCard';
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
import {
  LOCK_DELAYS,
  lockApp,
  passwordProblem,
  removeAppPassword,
  setAppPassword,
  setLockDelay,
  useAppLock,
} from '@/lib/stores/appLockStore';
import { appLockError } from './appLockError';

type Action = 'set' | 'change' | 'remove';

export function AppLockCard({ searchQuery }: { searchQuery?: string }) {
  const { t } = useTranslation();
  const { hasPassword, delay } = useAppLock();
  const [action, setAction] = useState<Action | null>(null);

  return (
    <SettingsCard
      id="app-lock"
      title={t('appLock.title')}
      description={t('appLock.description')}
      isModified={hasPassword}
      searchQuery={searchQuery}
    >
      <div className="space-y-3">
        {hasPassword ? (
          <>
            <div className="space-y-2">
              <Label htmlFor="app-lock-delay" className="text-xs">
                {t('appLock.delay')}
              </Label>
              <Select value={String(delay)} onValueChange={value => setLockDelay(Number(value))}>
                <SelectTrigger id="app-lock-delay" className="h-8 w-72 text-xs">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {LOCK_DELAYS.map(minutes => (
                    <SelectItem key={minutes} value={String(minutes)}>
                      {minutes === 0
                        ? t('appLock.never')
                        : t('appLock.minutes', { count: minutes })}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>
            <div className="flex flex-wrap gap-2">
              <Button size="sm" onClick={() => void lockApp()}>
                <Lock className="mr-1.5 h-3.5 w-3.5" />
                {t('appLock.lockNow')}
              </Button>
              <Button size="sm" variant="outline" onClick={() => setAction('change')}>
                {t('appLock.change')}
              </Button>
              <Button size="sm" variant="outline" onClick={() => setAction('remove')}>
                {t('appLock.remove')}
              </Button>
            </div>
          </>
        ) : (
          <Button size="sm" variant="outline" onClick={() => setAction('set')}>
            {t('appLock.set')}
          </Button>
        )}
        <p className="text-xs text-muted-foreground">{t('appLock.scope')}</p>
      </div>
      {action && <PasswordDialog action={action} onClose={() => setAction(null)} />}
    </SettingsCard>
  );
}

function PasswordDialog({ action, onClose }: { action: Action; onClose: () => void }) {
  const { t } = useTranslation();
  const id = useId();
  const [current, setCurrent] = useState('');
  const [password, setPassword] = useState('');
  const [confirmation, setConfirmation] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const needsCurrent = action !== 'set';
  const needsNew = action !== 'remove';

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (busy) return;
    const problem = needsNew ? passwordProblem(password) : null;
    if (problem) {
      setError(t(problem === 'length' ? 'appLock.tooShort' : 'appLock.tooSimple'));
      return;
    }
    if (needsNew && password !== confirmation) {
      setError(t('appLock.mismatch'));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const result = await (needsNew
        ? setAppPassword(password, needsCurrent ? current : undefined)
        : removeAppPassword(current));
      if (!result.success) {
        setError(appLockError(t, result.error));
        return;
      }
      toast.success(t(`appLock.done.${action}`));
      onClose();
    } catch (err) {
      setError(appLockError(t, err instanceof Error ? err.message : String(err)));
    } finally {
      setBusy(false);
    }
  };

  const field = (
    name: string,
    label: string,
    value: string,
    onChange: (value: string) => void,
    autoComplete: string
  ) => (
    <div>
      <Label htmlFor={`${id}-${name}`}>{label}</Label>
      <Input
        id={`${id}-${name}`}
        type="password"
        value={value}
        onChange={event => onChange(event.target.value)}
        autoComplete={autoComplete}
        disabled={busy}
      />
    </div>
  );

  return (
    <Dialog open onOpenChange={open => !open && !busy && onClose()}>
      <DialogContent className="max-w-md">
        <DialogHeader>
          <DialogTitle>{t(`appLock.${action}`)}</DialogTitle>
          <DialogDescription>
            {t(needsNew ? 'appLock.rules' : 'appLock.removeDescription')}
          </DialogDescription>
        </DialogHeader>
        <form onSubmit={submit} className="space-y-3">
          {needsCurrent &&
            field('current', t('appLock.current'), current, setCurrent, 'current-password')}
          {needsNew && field('new', t('appLock.new'), password, setPassword, 'new-password')}
          {needsNew &&
            field('confirm', t('appLock.confirm'), confirmation, setConfirmation, 'new-password')}
          {error && (
            <p className="text-sm text-destructive" role="alert">
              {error}
            </p>
          )}
          <DialogFooter>
            <Button type="button" variant="outline" onClick={onClose} disabled={busy}>
              {t('common.cancel')}
            </Button>
            <Button
              type="submit"
              variant={action === 'remove' ? 'destructive' : 'default'}
              disabled={busy || (needsCurrent && !current) || (needsNew && !password)}
            >
              {t(
                busy ? 'appLock.checking' : action === 'remove' ? 'appLock.remove' : 'common.save'
              )}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
