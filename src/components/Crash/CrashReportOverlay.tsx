// SPDX-License-Identifier: Apache-2.0

import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { toast } from 'sonner';
import { isOnboardingCompleted } from '@/lib/onboardingState';
import { acknowledgeCrashReports, type CrashReport, getPendingCrashReports } from '@/lib/tauri';
import { CrashReportDialog } from './CrashReportDialog';

/**
 * The notice waits for the dialogs shown at startup: under one of them it can be
 * neither opened nor closed.
 */
export function CrashReportOverlay({ held }: { held: boolean }) {
  const { t } = useTranslation();
  const [reports, setReports] = useState<CrashReport[]>([]);
  const [open, setOpen] = useState(false);
  const announced = useRef(false);

  useEffect(() => {
    if (!isOnboardingCompleted()) return;

    let cancelled = false;
    getPendingCrashReports()
      .then(pending => {
        if (cancelled || pending.length === 0) return;
        setReports(pending);
      })
      .catch(() => {});

    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    if (held || reports.length === 0 || announced.current) return;
    announced.current = true;
    toast.error(t('crashReport.toastTitle'), {
      description: t('crashReport.toastDescription'),
      duration: Number.POSITIVE_INFINITY,
      // Dismissing without opening still counts as acknowledged; leaving it
      // pending would nag on every launch.
      onDismiss: () => acknowledge(),
      action: {
        label: t('crashReport.toastAction'),
        onClick: () => setOpen(true),
      },
    });
  }, [held, reports, t]);

  function acknowledge() {
    acknowledgeCrashReports().catch(() => {});
  }

  const handleDismiss = () => {
    setOpen(false);
    acknowledge();
  };

  if (reports.length === 0) return null;

  return (
    <CrashReportDialog
      open={open}
      report={reports[0]}
      otherCount={reports.length - 1}
      onDismiss={handleDismiss}
    />
  );
}
