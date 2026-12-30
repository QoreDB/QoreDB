// SPDX-License-Identifier: Apache-2.0

import { useRef } from 'react';
import { useTranslation } from 'react-i18next';
import { toast } from 'sonner';
import { type InstalledPlugin, setPluginEnabled } from '@/lib/plugins';
import { ConsentDialog } from './ConsentDialog';

interface InstallConsentDialogProps {
  /** Plugin that just installed and requests capabilities. */
  plugin: InstalledPlugin | null;
  onDone: () => void;
}

/** Chained after an install, so the user makes the trust call up front. */
export function InstallConsentDialog({ plugin, onDone }: InstallConsentDialogProps) {
  const { t } = useTranslation();
  /** Set when the consent dialog closes via an explicit Save/Deny choice, so
   *  a plain dismiss (Escape / click-away) is distinguishable. */
  const decidedRef = useRef(false);

  function finish() {
    decidedRef.current = false;
    onDone();
  }

  return (
    <ConsentDialog
      plugin={plugin}
      open={plugin !== null}
      onOpenChange={open => {
        if (open) return;
        // Dismissed without a Save/Deny choice: don't leave a permission-
        // requesting plugin enabled-but-inert in silence. Disable it so the
        // user makes the trust call deliberately from Settings.
        if (plugin && !decidedRef.current) {
          void setPluginEnabled(plugin.manifest.id, false)
            .then(() => {
              toast.info(t('plugins.toast.disabledPendingConsent', { name: plugin.manifest.name }));
            })
            .finally(finish);
          return;
        }
        finish();
      }}
      onSaved={() => {
        decidedRef.current = true;
        onDone();
      }}
    />
  );
}
