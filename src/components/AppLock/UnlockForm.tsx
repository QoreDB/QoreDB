// SPDX-License-Identifier: Apache-2.0

import { type FormEvent, useEffect, useId, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { unlockApp } from '@/lib/stores/appLockStore';
import { appLockError } from './appLockError';

interface UnlockFormProps {
  submitLabel: string;
  className?: string;
  onUnlocked?: () => void;
}

export function UnlockForm({ submitLabel, className, onUnlocked }: UnlockFormProps) {
  const { t } = useTranslation();
  const id = useId();
  const input = useRef<HTMLInputElement>(null);
  const [password, setPassword] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!busy) input.current?.focus();
  }, [busy]);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (busy || !password) return;
    setBusy(true);
    setError(null);
    try {
      const result = await unlockApp(password);
      if (result.success) {
        onUnlocked?.();
        return;
      }
      setPassword('');
      setError(appLockError(t, result.error));
    } catch (err) {
      setError(appLockError(t, err instanceof Error ? err.message : String(err)));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form onSubmit={submit} className="flex flex-col gap-3">
      <div>
        <Label htmlFor={id}>{t('appLock.password')}</Label>
        <Input
          ref={input}
          id={id}
          type="password"
          value={password}
          onChange={event => setPassword(event.target.value)}
          autoComplete="current-password"
          disabled={busy}
          aria-invalid={error !== null}
          aria-describedby={error ? `${id}-error` : undefined}
        />
      </div>
      {error && (
        <p id={`${id}-error`} className="text-sm text-destructive" role="alert">
          {error}
        </p>
      )}
      <Button type="submit" disabled={busy || !password} className={className}>
        {busy ? t('appLock.checking') : submitLabel}
      </Button>
    </form>
  );
}
