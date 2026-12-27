// SPDX-License-Identifier: Apache-2.0
import React from 'react';
import { createRoot } from 'react-dom/client';
import '/src/index.css';
import '/src/i18n';
import { ConfirmHost } from '/src/components/Guard/ConfirmHost';
import { MigrationsPanel } from '/src/components/Migrations/MigrationsPanel';
import { AgentsSection } from '/src/components/Settings/sections/AgentsSection';
import { TooltipProvider } from '/src/components/ui/tooltip';
import { setActiveWorkspace } from '/src/lib/stores/workspaceStore';

// The settings only save while the workspace they were opened for is active.
setActiveWorkspace({ source: 'detected', path: '/repo/.qoredb', name: 'repo' }, 'fixture');

const view = new URLSearchParams(window.location.search).get('view');

createRoot(document.getElementById('root')).render(
  <React.StrictMode>
    <TooltipProvider>
      <main style={{ height: '100vh', padding: view === 'settings' ? 24 : 0 }}>
        {view === 'settings' ? (
          <AgentsSection />
        ) : (
          <MigrationsPanel
            sessionId="session"
            connectionId="pg"
            database="shop"
            driver="postgres"
            environment="development"
          />
        )}
      </main>
      <ConfirmHost />
    </TooltipProvider>
  </React.StrictMode>
);
