// SPDX-License-Identifier: Apache-2.0

import { Copy, Loader2, Unplug } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';

interface ConnectionUnavailableProps {
  connectionName?: string;
  isConnecting: boolean;
  /** What the tab was editing, which its connection hides. */
  query?: string;
  onRetry: () => void;
}

/** Stands for a tab whose connection is not the open one. */
export function ConnectionUnavailable({
  connectionName,
  isConnecting,
  query,
  onRetry,
}: ConnectionUnavailableProps) {
  const { t } = useTranslation();
  const name = connectionName ?? t('connection.unavailable.unknown');

  return (
    <div
      role="status"
      className="flex h-full flex-col items-center justify-center gap-3 p-8 text-center"
    >
      {isConnecting ? (
        <>
          <Loader2 size={24} className="animate-spin text-muted-foreground" />
          <p className="text-sm text-muted-foreground">
            {t('connection.unavailable.connecting', { name })}
          </p>
        </>
      ) : (
        <>
          <Unplug size={24} className="text-muted-foreground" />
          <p className="text-sm font-medium">{t('connection.unavailable.title', { name })}</p>
          <p className="max-w-md text-xs text-muted-foreground">
            {t('connection.unavailable.description')}
          </p>
          <div className="flex gap-2">
            <Button size="sm" onClick={onRetry}>
              {t('connection.unavailable.retry')}
            </Button>
            {query && (
              <Button
                variant="outline"
                size="sm"
                className="gap-1.5"
                onClick={() => void navigator.clipboard.writeText(query)}
              >
                <Copy size={14} />
                {t('connection.unavailable.copyQuery')}
              </Button>
            )}
          </div>
        </>
      )}
    </div>
  );
}
