// SPDX-License-Identifier: Apache-2.0

import { useEffect } from 'react';
import { lockApp, useAppLock } from '@/lib/stores/appLockStore';

const CHECK_EVERY_MS = 5_000;
const ACTIVITY = ['pointerdown', 'pointermove', 'keydown', 'wheel'] as const;

/** Locks the window once nothing has been typed or moved for the chosen delay. */
export function useAutoLock(): void {
  const { status, hasPassword, delay } = useAppLock();
  const active = status === 'open' && hasPassword && delay > 0;

  useEffect(() => {
    if (!active) return;
    let last = Date.now();

    const lockIfIdle = (): boolean => {
      if (Date.now() - last < delay * 60_000) return false;
      void lockApp();
      return true;
    };
    // Timers stop while the computer sleeps: the first move after waking up
    // must not count as activity before the time spent away is looked at.
    const onActivity = (event: Event) => {
      if (lockIfIdle()) {
        if (event.cancelable) event.preventDefault();
        event.stopImmediatePropagation();
        return;
      }
      last = Date.now();
    };

    const timer = window.setInterval(lockIfIdle, CHECK_EVERY_MS);
    // Only a key press has to be cancelled; scrolling stays free of the check.
    const options = (name: string) => ({ capture: true, passive: name !== 'keydown' });
    for (const name of ACTIVITY) window.addEventListener(name, onActivity, options(name));
    window.addEventListener('focus', lockIfIdle);
    return () => {
      window.clearInterval(timer);
      for (const name of ACTIVITY) window.removeEventListener(name, onActivity, { capture: true });
      window.removeEventListener('focus', lockIfIdle);
    };
  }, [active, delay]);
}
