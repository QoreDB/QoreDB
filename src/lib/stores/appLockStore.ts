// SPDX-License-Identifier: Apache-2.0

import { useSyncExternalStore } from 'react';
import {
  changeMasterPassword,
  getVaultStatus,
  lockVault,
  removeMasterPassword,
  setupMasterPassword,
  unlockVault,
} from '../tauri/logs';
import type { VaultResponse } from '../tauri/types';

export const LOCK_DELAYS = [1, 5, 15, 30, 60, 0] as const;
const DEFAULT_DELAY = 15;
const STORAGE_KEY = 'qoredb_app_lock_minutes';
const ENABLED_KEY = 'qoredb_app_lock_enabled';

interface AppLockState {
  /** `unavailable`: a password was set, and the system keychain does not answer. */
  status: 'loading' | 'locked' | 'unavailable' | 'open';
  hasPassword: boolean;
  /** Minutes without activity before locking; 0 never locks by itself. */
  delay: number;
  reauthenticating: boolean;
}

let state: AppLockState = {
  status: 'loading',
  hasPassword: false,
  delay: readDelay(),
  reauthenticating: false,
};
const listeners = new Set<() => void>();
let settleReauthentication: ((unlocked: boolean) => void) | null = null;

function update(patch: Partial<AppLockState>) {
  state = { ...state, ...patch };
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function readDelay(): number {
  try {
    const stored = Number(localStorage.getItem(STORAGE_KEY) ?? DEFAULT_DELAY);
    return (LOCK_DELAYS as readonly number[]).includes(stored) ? stored : DEFAULT_DELAY;
  } catch {
    return DEFAULT_DELAY;
  }
}

export function setLockDelay(delay: number) {
  try {
    localStorage.setItem(STORAGE_KEY, String(delay));
  } catch {
    /* the choice then lasts as long as the window */
  }
  update({ delay });
}

function rememberPassword(hasPassword: boolean) {
  try {
    if (hasPassword) localStorage.setItem(ENABLED_KEY, 'true');
    else localStorage.removeItem(ENABLED_KEY);
  } catch {
    /* only used when the keychain does not answer */
  }
}

function hadPassword(): boolean {
  try {
    return localStorage.getItem(ENABLED_KEY) === 'true';
  } catch {
    return false;
  }
}

export async function loadAppLock(): Promise<void> {
  try {
    const { is_locked, has_master_password } = await getVaultStatus();
    rememberPassword(has_master_password);
    update({
      status: is_locked && has_master_password ? 'locked' : 'open',
      hasPassword: has_master_password,
    });
  } catch {
    // The system keychain does not answer, and it holds the password. Many Linux
    // systems have none: only those who had set a password wait for it.
    update({ status: hadPassword() ? 'unavailable' : 'open' });
  }
}

/** Covers the window first: the backend may take a moment to answer. */
export async function lockApp(): Promise<void> {
  if (!state.hasPassword || state.status !== 'open') return;
  finishReauthentication(false);
  update({ status: 'locked' });
  await lockVault().catch(() => {});
}

export async function unlockApp(password: string): Promise<VaultResponse> {
  const result = await unlockVault(password);
  if (result.success) update({ status: 'open' });
  return result;
}

export async function setAppPassword(password: string, current?: string): Promise<VaultResponse> {
  const result = await (current === undefined
    ? setupMasterPassword(password)
    : changeMasterPassword(current, password));
  if (result.success) {
    rememberPassword(true);
    update({ hasPassword: true });
  }
  return result;
}

export async function removeAppPassword(current: string): Promise<VaultResponse> {
  const result = await removeMasterPassword(current);
  if (result.success) {
    rememberPassword(false);
    update({ hasPassword: false });
  }
  return result;
}

/** Asks for the password again before a stored secret is shown. */
export function requestReauthentication(): Promise<boolean> {
  settleReauthentication?.(false);
  return new Promise(resolve => {
    settleReauthentication = resolve;
    update({ reauthenticating: true });
  });
}

export function finishReauthentication(unlocked: boolean) {
  const settle = settleReauthentication;
  settleReauthentication = null;
  if (state.reauthenticating) update({ reauthenticating: false });
  settle?.(unlocked);
}

export type PasswordProblem = 'length' | 'characters';

/** Same rules as `validate_password_strength` in the backend. */
export function passwordProblem(password: string): PasswordProblem | null {
  if ([...password].length < 12) return 'length';
  if (!/[0-9]/.test(password) || !/[^\p{Alphabetic}\p{N}]/u.test(password)) return 'characters';
  return null;
}

export function getAppLockState(): AppLockState {
  return state;
}

export function useAppLock(): AppLockState {
  return useSyncExternalStore(subscribe, getAppLockState, getAppLockState);
}
