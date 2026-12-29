// SPDX-License-Identifier: Apache-2.0

import type { TFunction } from 'i18next';

/** The refusals that the engine names, in the user's language. */
export function knownMutationError(error: string | undefined, t: TFunction): string | undefined {
  if (error === 'ROW_NOT_FOUND') return t('grid.rowNotFound');
  if (error === 'MASKED_FIELD_UPDATE') return t('grid.masking.readOnly');
  return undefined;
}
