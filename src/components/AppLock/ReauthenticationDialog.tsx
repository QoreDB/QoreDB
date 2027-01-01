// SPDX-License-Identifier: Apache-2.0

import { useTranslation } from 'react-i18next';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { finishReauthentication, useAppLock } from '@/lib/stores/appLockStore';
import { UnlockForm } from './UnlockForm';

export function ReauthenticationDialog() {
  const { t } = useTranslation();
  const { reauthenticating } = useAppLock();

  return (
    <Dialog open={reauthenticating} onOpenChange={open => !open && finishReauthentication(false)}>
      <DialogContent className="max-w-sm">
        <DialogHeader>
          <DialogTitle>{t('appLock.confirmTitle')}</DialogTitle>
          <DialogDescription>{t('appLock.confirmDescription')}</DialogDescription>
        </DialogHeader>
        <UnlockForm
          submitLabel={t('common.confirm')}
          onUnlocked={() => finishReauthentication(true)}
        />
      </DialogContent>
    </Dialog>
  );
}
