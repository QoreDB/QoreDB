// SPDX-License-Identifier: Apache-2.0

import { useSyncExternalStore } from 'react';

interface TransactionState {
  active: boolean;
  statementCount: number;
}

const INACTIVE: TransactionState = { active: false, statementCount: 0 };

// The backend keeps the transaction of a session open whichever tab or
// connection is shown, so it is known by session.
const open = new Map<string, TransactionState>();
const listeners = new Set<() => void>();

function emit() {
  for (const l of listeners) l();
}

export function setTransactionActive(sessionId: string, active: boolean) {
  if (active === open.has(sessionId)) return;
  if (active) open.set(sessionId, { active: true, statementCount: 0 });
  else open.delete(sessionId);
  emit();
}

export function incrementTransactionStatements(sessionId: string) {
  const state = open.get(sessionId);
  if (!state) return;
  open.set(sessionId, { ...state, statementCount: state.statementCount + 1 });
  emit();
}

export function getTransactionState(sessionId: string | null | undefined): TransactionState {
  return (sessionId && open.get(sessionId)) || INACTIVE;
}

export function useTransactionStore(sessionId: string | null | undefined): TransactionState {
  return useSyncExternalStore(
    cb => {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
    () => getTransactionState(sessionId)
  );
}
