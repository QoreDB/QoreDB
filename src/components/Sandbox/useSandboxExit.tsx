// SPDX-License-Identifier: Apache-2.0

import { useCallback, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import {
  deactivateSandbox,
  getSandboxPreferences,
  hasPendingChanges,
} from '@/lib/sandbox/sandboxStore';

/** Leaves the sandbox, after asking what becomes of its pending changes. */
export function useSandboxExit(sessionId: string | null, onExit?: () => void) {
  const { t } = useTranslation();
  const [askedFor, setAskedFor] = useState<string | null>(null);

  const leave = (discard: boolean) => {
    setAskedFor(null);
    if (askedFor === null || askedFor !== sessionId) return;
    deactivateSandbox(askedFor, discard);
    onExit?.();
  };

  const exitSandbox = useCallback(() => {
    if (!sessionId) return;
    if (getSandboxPreferences().confirmOnDiscard && hasPendingChanges(sessionId)) {
      setAskedFor(sessionId);
      return;
    }
    deactivateSandbox(sessionId);
    onExit?.();
  }, [sessionId, onExit]);

  const exitDialog = (
    <Dialog
      open={askedFor !== null && askedFor === sessionId}
      onOpenChange={open => {
        if (!open) setAskedFor(null);
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t('sandbox.confirmDeactivate.title')}</DialogTitle>
        </DialogHeader>
        <p className="text-sm text-muted-foreground">{t('sandbox.confirmDeactivate.message')}</p>
        <DialogFooter className="gap-2">
          <Button variant="outline" size="sm" onClick={() => setAskedFor(null)}>
            {t('common.cancel')}
          </Button>
          <Button variant="outline" size="sm" onClick={() => leave(false)}>
            {t('sandbox.confirmDeactivate.keepChanges')}
          </Button>
          <Button variant="destructive" size="sm" onClick={() => leave(true)}>
            {t('sandbox.confirmDeactivate.discardChanges')}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );

  return { exitSandbox, exitDialog };
}
