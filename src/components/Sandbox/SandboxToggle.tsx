// SPDX-License-Identifier: Apache-2.0

import { FlaskConical } from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { toast } from 'sonner';
import { Button } from '@/components/ui/button';
import { TooltipContent, TooltipRoot, TooltipTrigger } from '@/components/ui/tooltip';
import { activateSandbox, isSandboxActive, subscribeSandbox } from '@/lib/sandbox/sandboxStore';
import type { Environment } from '@/lib/tauri';
import { cn } from '@/lib/utils';
import { useLicense } from '@/providers/LicenseProvider';
import { getShortcut } from '@/utils/platform';
import { useSandboxExit } from './useSandboxExit';

interface SandboxToggleProps {
  sessionId: string;
  onToggle?: (active: boolean) => void;
  className?: string;
  disabled?: boolean;
  environment?: Environment;
}

export function SandboxToggle({
  sessionId,
  onToggle,
  className,
  disabled = false,
  environment = 'development',
}: SandboxToggleProps) {
  const { t } = useTranslation();
  const { isFeatureEnabled } = useLicense();
  const sandboxUnlocked = isFeatureEnabled('sandbox');
  const [isActive, setIsActive] = useState(() => isSandboxActive(sessionId));
  const { exitSandbox, exitDialog } = useSandboxExit(sessionId, () => onToggle?.(false));

  // Subscribe to sandbox changes
  useEffect(() => {
    const unsubscribe = subscribeSandbox(changedSessionId => {
      if (changedSessionId === sessionId) {
        setIsActive(isSandboxActive(sessionId));
      }
    });
    return unsubscribe;
  }, [sessionId]);

  const handleToggle = useCallback(() => {
    if (isActive) {
      exitSandbox();
    } else {
      if (!sandboxUnlocked) {
        toast.info(t('license.features.sandbox'));
        return;
      }
      activateSandbox(sessionId);
      onToggle?.(true);
      if (environment === 'staging') {
        toast.warning(t('sandbox.envWarningStaging'));
      }
      if (environment === 'production') {
        toast.warning(t('sandbox.envWarningProduction'));
      }
    }
  }, [isActive, sessionId, onToggle, environment, t, sandboxUnlocked, exitSandbox]);

  return (
    <>
      <TooltipRoot>
        <TooltipTrigger asChild>
          <Button
            variant={isActive ? 'default' : 'outline'}
            size="sm"
            className={cn(
              'h-8 gap-1.5 transition-all',
              isActive && 'bg-sandbox text-sandbox-foreground hover:bg-sandbox/90',
              className
            )}
            onClick={handleToggle}
            disabled={disabled}
          >
            <FlaskConical size={14} className={cn(isActive && 'animate-pulse')} />
            <span className="hidden sm:inline">
              {isActive ? t('sandbox.active') : t('sandbox.activate')}
            </span>
          </Button>
        </TooltipTrigger>
        <TooltipContent side="bottom">
          <p>{isActive ? t('sandbox.deactivateHint') : t('sandbox.activateHint')}</p>
          <p className="text-xs text-muted-foreground mt-1">{getShortcut('S', { shift: true })}</p>
        </TooltipContent>
      </TooltipRoot>

      {exitDialog}
    </>
  );
}
