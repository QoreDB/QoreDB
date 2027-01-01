// SPDX-License-Identifier: Apache-2.0

import type { TFunction } from 'i18next';
import { isSessionWorking } from './sessionActivity';
import { confirmDialog } from './stores/confirmStore';
import { getTransactionState } from './stores/transactionStore';

/** Asks first when a disconnection would undo, or interrupt, something. */
export async function confirmSessionEnd(
  sessionId: string | null | undefined,
  t: TFunction
): Promise<boolean> {
  if (!sessionId) return true;
  const isTransactionOpen = getTransactionState(sessionId).active;
  if (!isTransactionOpen && !isSessionWorking(sessionId)) return true;
  return confirmDialog({
    title: t('status.disconnectTitle'),
    description: t(isTransactionOpen ? 'status.disconnectTransaction' : 'status.disconnectWorking'),
    confirmLabel: t('status.disconnectConfirm'),
  });
}
