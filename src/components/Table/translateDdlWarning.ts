// SPDX-License-Identifier: Apache-2.0

import type { TFunction } from 'i18next';
import type { DdlWarning } from '@/lib/ddl';

export function translateDdlWarning(t: TFunction, w: DdlWarning): string {
  return t(`ddlWarnings.${w.code}`, w.params ?? {});
}

/** The script with its warnings on top, as comments. */
export function prependWarnings(up: string, warnings: DdlWarning[], t: TFunction): string {
  if (warnings.length === 0) return up;
  const lines = warnings.map(w => `-- WARNING: ${translateDdlWarning(t, w)}`);
  return `${lines.join('\n')}\n${up}`;
}
