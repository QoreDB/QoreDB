// SPDX-License-Identifier: BUSL-1.1

import { useState } from 'react';
import { flushSync } from 'react-dom';
import { createRoot } from 'react-dom/client';
import '/src/i18n';
import '/src/index.css';
import { SchemaDiffViewer } from '/src/components/Migrations/SchemaDiffViewer';

function Fixture() {
  const [mounted, setMounted] = useState(true);
  // The test answers right after: the viewer must know by then that it is closed.
  window.__closeSchema = () => flushSync(() => setMounted(false));
  return (
    <main style={{ height: 600 }}>
      {mounted ? (
        <SchemaDiffViewer leftConnectionId="left" rightConnectionId="right" />
      ) : (
        <p>Closed</p>
      )}
    </main>
  );
}
createRoot(document.getElementById('root')).render(<Fixture />);
