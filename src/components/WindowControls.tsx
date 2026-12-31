// SPDX-License-Identifier: Apache-2.0

import { getCurrentWindow } from '@tauri-apps/api/window';
import { Copy, Minus, Square, X } from 'lucide-react';
import { type ReactNode, useEffect, useState } from 'react';
import { isWeb } from '@/lib/transport';
import { cn } from '@/lib/utils';
import { isMacOS } from '@/utils/platform';

const appWindow = isWeb ? null : getCurrentWindow();

/** Minimize, maximize and close; macOS draws its own over the window. */
export function WindowControls({ className }: { className?: string }) {
  const [isMaximized, setIsMaximized] = useState(false);

  useEffect(() => {
    if (!appWindow) return;

    const checkMaximized = async () => {
      const maximized = await appWindow.isMaximized();
      setIsMaximized(maximized);
    };

    checkMaximized();

    const unlisten = appWindow.onResized(() => {
      checkMaximized();
    });

    return () => {
      unlisten.then(fn => fn());
    };
  }, []);

  if (isWeb || isMacOS()) return null;

  return (
    <div className={cn('flex items-center h-10', className)}>
      <WindowButton onClick={() => appWindow?.minimize()}>
        <Minus className="w-4 h-4" />
      </WindowButton>
      <WindowButton onClick={() => appWindow?.toggleMaximize()}>
        {isMaximized ? <Copy className="w-3.5 h-3.5" /> : <Square className="w-3.5 h-3.5" />}
      </WindowButton>
      <WindowButton onClick={() => appWindow?.close()} isClose>
        <X className="w-4 h-4" />
      </WindowButton>
    </div>
  );
}

const WindowButton = ({
  onClick,
  children,
  isClose,
}: {
  onClick: () => void;
  children: ReactNode;
  isClose?: boolean;
}) => (
  <button
    type="button"
    onClick={onClick}
    className={cn(
      'w-12 h-10 flex items-center justify-center transition-colors hover:bg-muted/80',
      isClose && 'hover:bg-red-600 hover:text-white'
    )}
  >
    {children}
  </button>
);
