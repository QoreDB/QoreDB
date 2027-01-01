// SPDX-License-Identifier: Apache-2.0

import { type SyntheticEvent, useEffect, useLayoutEffect, useRef } from 'react';
import { createPortal } from 'react-dom';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { WindowControls } from '@/components/WindowControls';
import { loadAppLock, useAppLock } from '@/lib/stores/appLockStore';
import { UnlockForm } from './UnlockForm';

const stop = (event: SyntheticEvent) => event.stopPropagation();

export function LockScreen() {
  const { t } = useTranslation();
  const { status } = useAppLock();
  const screen = useRef<HTMLDivElement>(null);

  // index.css hides everything else while this attribute is set, dialogs and
  // menus rendered outside the application root included.
  useLayoutEffect(() => {
    document.documentElement.setAttribute('data-app-locked', '');
    return () => document.documentElement.removeAttribute('data-app-locked');
  }, []);

  // The hidden window keeps its listeners: shortcuts must not reach them, nor
  // Escape, which would close the dialog left open underneath.
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const inside = event.target instanceof Node && screen.current?.contains(event.target);
      if (inside && event.key !== 'Escape') return;
      event.preventDefault();
      event.stopImmediatePropagation();
    };
    window.addEventListener('keydown', onKey, { capture: true });
    return () => window.removeEventListener('keydown', onKey, { capture: true });
  }, []);

  return createPortal(
    <div
      ref={screen}
      data-app-lock-screen=""
      role="dialog"
      aria-modal="true"
      aria-label={t('appLock.lockedTitle')}
      className="pointer-events-auto fixed inset-0 z-[1000] flex flex-col bg-background text-foreground"
      onKeyDown={stop}
      onPointerDown={stop}
      onFocus={stop}
      onBlur={stop}
      onPaste={stop}
    >
      <div className="flex h-10 shrink-0 justify-end" data-tauri-drag-region>
        <WindowControls />
      </div>
      <div className="flex flex-1 items-center justify-center p-4 pb-14">
        <div className="w-full max-w-sm">
          <div className="mb-6 flex flex-col items-center gap-3 text-center">
            <img src="/logo.png" alt="QoreDB" width={48} height={48} />
            <h1 className="text-xl font-semibold tracking-tight">{t('appLock.lockedTitle')}</h1>
          </div>
          {status === 'unavailable' ? (
            <div className="flex flex-col gap-3">
              <p className="text-center text-sm text-muted-foreground" role="alert">
                {t('appLock.keychainUnavailable')}
              </p>
              <Button className="w-full" autoFocus onClick={() => void loadAppLock()}>
                {t('appLock.retry')}
              </Button>
            </div>
          ) : (
            <UnlockForm submitLabel={t('appLock.unlock')} className="w-full" />
          )}
        </div>
      </div>
    </div>,
    document.body
  );
}
