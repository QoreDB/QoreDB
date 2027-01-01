// SPDX-License-Identifier: Apache-2.0

import type { TFunction } from 'i18next';
import type { BranchCell, BranchColumnRef, ChangeCounts, MaskChoices, TableRef } from './tauri';

/** Codes that the backend returns, followed by `: detail` for some of them. */
export const BRANCH_ERRORS = [
  'branch_busy',
  'branch_cancelled',
  'branch_creation_running',
  'branch_disk_full',
  'branch_key_missing',
  'branch_keyring',
  'branch_limit_reached',
  'branch_mask_refused',
  'branch_mask_required',
  'branch_name_invalid',
  'branch_name_taken',
  'branch_not_found',
  'branch_other_databases',
  'branch_plan_blocked',
  'branch_plan_changed',
  'branch_pro_required',
  'branch_return_masked',
  'branch_return_too_large',
  'branch_source_missing',
  'branch_table_keyless',
  'branch_table_missing',
  'branch_transaction_open',
  'branch_unreadable',
  'branch_unsupported',
  'schema_capture_incomplete',
] as const;

export type BranchErrorCode = (typeof BRANCH_ERRORS)[number];

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function branchErrorCode(error: unknown): BranchErrorCode | null {
  const [head] = messageOf(error).split(':', 1);
  return BRANCH_ERRORS.find(code => code === head) ?? null;
}

/** Any other message is returned as it is. */
export function describeBranchError(t: TFunction, error: unknown): string {
  const code = branchErrorCode(error);
  const message = messageOf(error);
  if (!code) return message;
  const detail = message.slice(code.length + 1).trim();
  const label = t(`branches.errors.${code}`);
  return detail ? `${label} (${detail})` : label;
}

export function tableLabel(table: TableRef): string {
  return table.schema && table.schema !== 'main' ? `${table.schema}.${table.name}` : table.name;
}

export function columnLabel(column: BranchColumnRef): string {
  return `${tableLabel(column.table)}.${column.column}`;
}

export function countChanges(counts: ChangeCounts): number {
  return counts.inserted + counts.updated + counts.deleted;
}

export function cellText(cell: BranchCell): string {
  if (cell.kind === 'null') return 'NULL';
  if (cell.kind === 'blob' || cell.kind === 'rawText') return `0x${cell.value}`;
  return cell.value;
}

export type ColumnTreatment = 'clear' | 'substitute' | 'null';

function isSame(left: BranchColumnRef, right: BranchColumnRef): boolean {
  return (
    left.column === right.column &&
    left.table.name === right.table.name &&
    left.table.schema === right.table.schema
  );
}

/**
 * What becomes of the choices when a column, or the group it belongs to, is
 * treated otherwise. `byDefault` is what happens to it without any choice.
 */
export function chooseTreatment(
  choices: MaskChoices,
  target: { groupId?: string; byDefault: ColumnTreatment; columns: BranchColumnRef[] },
  treatment: ColumnTreatment
): MaskChoices {
  const { groupId, byDefault, columns } = target;
  const rules = choices.rules.filter(rule => !columns.some(column => isSame(rule, column)));
  const lifted = choices.lifted.filter(id => id !== groupId);
  if (treatment === byDefault) return { rules, lifted };
  if (treatment === 'clear') return { rules, lifted: groupId ? [...lifted, groupId] : lifted };
  const [{ table, column }] = columns;
  return { rules: [...rules, { table, column, strategy: treatment }], lifted };
}

/** A name that no branch of the list has, after the one of the connection. */
export function suggestBranchName(connectionName: string, taken: string[]): string {
  const names = new Set(taken.map(name => name.toLowerCase()));
  const base = connectionName.trim().slice(0, 40);
  for (let rank = 1; ; rank += 1) {
    const name = `${base}-${rank}`;
    if (!names.has(name.toLowerCase())) return name;
  }
}
