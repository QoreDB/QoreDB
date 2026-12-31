// SPDX-License-Identifier: Apache-2.0

import type { TFunction } from 'i18next';

export function appLockError(t: TFunction, error?: string): string {
  if (error?.includes('Invalid password')) return t('appLock.wrongPassword');
  return error || t('common.unknownError');
}
