// SPDX-License-Identifier: Apache-2.0
import React, { useState } from 'react';
import { createRoot } from 'react-dom/client';
import '/src/index.css';
import '/src/i18n';
import { ConnectionDashboard } from '/src/components/Dashboard/ConnectionDashboard';
import { FulltextSearchPanel } from '/src/components/Search/FulltextSearchPanel';
import { DBTree } from '/src/components/Tree/DBTree';
import { TooltipProvider } from '/src/components/ui/tooltip';

const connection = {
  id: new URLSearchParams(window.location.search).get('connection') ?? 'local',
  name: 'Local MySQL',
  driver: 'mysql',
  environment: 'development',
  read_only: false,
};

function Fixture() {
  const [searching, setSearching] = useState(false);
  return (
    <main style={{ display: 'flex', gap: 24, padding: 16 }}>
      <section id="tree" style={{ width: 280 }}>
        <DBTree connectionId="session" driver="mysql" connection={connection} />
      </section>
      <section id="dashboard" style={{ width: 620 }}>
        <ConnectionDashboard
          sessionId="session"
          driver="mysql"
          connection={connection}
          onOpenQuery={() => {}}
          onOpenDatabase={() => {}}
        />
      </section>
      <button type="button" id="search" onClick={() => setSearching(true)}>
        Search
      </button>
      <FulltextSearchPanel
        isOpen={searching}
        onClose={() => setSearching(false)}
        sessionId="session"
        connectionId={connection.id}
      />
    </main>
  );
}

createRoot(document.getElementById('root')).render(
  <React.StrictMode>
    <TooltipProvider>
      <Fixture />
    </TooltipProvider>
  </React.StrictMode>
);
