// SPDX-License-Identifier: Apache-2.0

import { type ReactNode, useEffect, useState } from 'react';
import { useAutoLock } from '@/hooks/useAutoLock';
import { loadAppLock, useAppLock } from '@/lib/stores/appLockStore';
import { isWeb } from '@/lib/transport';
import { LockScreen } from './LockScreen';
import { ReauthenticationDialog } from './ReauthenticationDialog';

export function AppLockGate({ children }: { children: ReactNode }) {
  if (isWeb) return <>{children}</>;
  return <DesktopLockGate>{children}</DesktopLockGate>;
}

/**
 * Nothing is loaded before the first unlock. Locking again later covers the
 * window without unmounting it, so drafts and running queries survive.
 */
function DesktopLockGate({ children }: { children: ReactNode }) {
  const { status } = useAppLock();
  const [opened, setOpened] = useState(false);
  useAutoLock();

  useEffect(() => {
    void loadAppLock();
  }, []);

  if (status === 'open' && !opened) setOpened(true);

  return (
    <>
      {opened && children}
      <ReauthenticationDialog />
      {(status === 'locked' || status === 'unavailable') && <LockScreen />}
    </>
  );
}
