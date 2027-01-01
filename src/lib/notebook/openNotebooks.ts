// SPDX-License-Identifier: Apache-2.0

import type { QoreNotebook } from './notebookTypes';

export interface OpenNotebook {
  notebook: QoreNotebook;
  path: string | null;
  isDirty: boolean;
}

// Only the active tab is mounted: the others would come back empty, with the
// path of the file to overwrite.
const openNotebooks = new Map<string, OpenNotebook>();
const closedTabs = new Set<string>();

export const draftKey = (tabId: string) => `qnb_draft_${tabId}`;
/** What the tab shows without any change: its file may not be readable later. */
export const copyKey = (tabId: string) => `qnb_copy_${tabId}`;

export function keepNotebook(tabId: string, state: OpenNotebook): void {
  if (!closedTabs.has(tabId)) openNotebooks.set(tabId, state);
}

export function getOpenNotebook(tabId: string): OpenNotebook | undefined {
  return openNotebooks.get(tabId);
}

/** Its tab is closed. The view unmounts afterwards, and must not keep it again. */
export function forgetNotebook(tabId: string): void {
  closedTabs.add(tabId);
  openNotebooks.delete(tabId);
  localStorage.removeItem(draftKey(tabId));
  localStorage.removeItem(copyKey(tabId));
}

/** Removes the copies whose tab can no longer come back. */
export function dropCopiesExcept(tabIds: string[]): void {
  const kept = new Set(tabIds.map(copyKey));
  for (const key of Object.keys(localStorage)) {
    if (key.startsWith(copyKey('')) && !kept.has(key)) localStorage.removeItem(key);
  }
}

export function isNotebookClosed(tabId: string): boolean {
  return closedTabs.has(tabId);
}
