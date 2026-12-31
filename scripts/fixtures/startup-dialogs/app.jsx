// SPDX-License-Identifier: Apache-2.0

import { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { Toaster } from 'sonner';
import '../../../src/i18n';
import '../../../src/index.css';
import { CrashReportOverlay } from '../../../src/components/Crash/CrashReportOverlay';
import { Dialog, DialogContent, DialogTitle } from '../../../src/components/ui/dialog';

const unheld = new URLSearchParams(location.search).has('unheld');

function Startup() {
  const [news, setNews] = useState(true);
  return (
    <>
      <Toaster closeButton position="bottom-right" />
      <Dialog open={news} onOpenChange={setNews}>
        <DialogContent>
          <DialogTitle>What's new</DialogTitle>
        </DialogContent>
      </Dialog>
      <CrashReportOverlay held={news && !unheld} />
    </>
  );
}

createRoot(document.getElementById('root')).render(<Startup />);
