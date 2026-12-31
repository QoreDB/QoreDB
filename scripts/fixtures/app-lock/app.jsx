// SPDX-License-Identifier: Apache-2.0

import { useEffect, useState } from 'react';
import { createRoot } from 'react-dom/client';
import '../../../src/i18n';
import '../../../src/index.css';
import { AppLockCard } from '../../../src/components/AppLock/AppLockCard';
import { AppLockGate } from '../../../src/components/AppLock/AppLockGate';
import { Dialog, DialogContent, DialogTitle } from '../../../src/components/ui/dialog';
import { TooltipProvider } from '../../../src/components/ui/tooltip';
import { lockApp, requestReauthentication } from '../../../src/lib/stores/appLockStore';

window.__lock = lockApp;
window.__reauthenticate = requestReauthentication;

function Workbench() {
  const [draft, setDraft] = useState('');
  const [dialog, setDialog] = useState(false);
  window.__openDialog = () => setDialog(true);

  useEffect(() => {
    window.__mounts = (window.__mounts ?? 0) + 1;
    const onKey = event => window.__shortcuts.push(event.key);
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  return (
    <>
      <p>Secret rows</p>
      <input aria-label="Draft" value={draft} onChange={event => setDraft(event.target.value)} />
      <AppLockCard />
      <Dialog open={dialog} onOpenChange={setDialog}>
        <DialogContent>
          <DialogTitle>Open form</DialogTitle>
          <input aria-label="Form field" />
        </DialogContent>
      </Dialog>
    </>
  );
}

createRoot(document.getElementById('root')).render(
  <TooltipProvider>
    <AppLockGate>
      <Workbench />
    </AppLockGate>
  </TooltipProvider>
);
