// SPDX-License-Identifier: Apache-2.0

import type {
  MigrationBlockReason,
  MigrationDirection,
  MigrationOverrides,
  MigrationStatusEntry,
} from '@/lib/tauri/migrations';

/** Chooses the safe continuation for the history state shown in the list. */
export function nextMigrationDirection(
  status: Pick<MigrationStatusEntry, 'status' | 'failed_direction'> | undefined
): MigrationDirection {
  if (status?.status === 'applied') return 'down';
  if (status?.status === 'failed' && status.failed_direction === 'down') return 'down';
  return 'up';
}

/**
 * What accepting a refusal unlocks. The two overrides stay apart: agreeing to a
 * gap in the order says nothing about a file that changed after it was applied.
 * Null when accepting again would only loop on the same refusal.
 */
export function acceptRefusal(
  reason: MigrationBlockReason | null,
  current: MigrationOverrides
): MigrationOverrides | null {
  if (reason === 'out_of_order') {
    return current.allowOutOfOrder ? null : { ...current, allowOutOfOrder: true };
  }
  return current.force ? null : { ...current, force: true };
}
