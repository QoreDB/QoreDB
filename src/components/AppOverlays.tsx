// SPDX-License-Identifier: Apache-2.0

import { lazy, memo, Suspense, useEffect, useState } from 'react';
import { ConnectionModal } from '@/components/Connection/ConnectionModal';
import { CrashReportOverlay } from '@/components/Crash/CrashReportOverlay';
import { ProActivationDialog } from '@/components/License/ProActivationDialog';
import { NewsletterPromptModal } from '@/components/Newsletter/NewsletterPromptModal';
import { OnboardingModal } from '@/components/Onboarding/OnboardingModal';
import { DeferredQueryLibraryModal as QueryLibraryModal } from '@/components/Query/DeferredQueryLibraryModal';
import { FulltextSearchPanel } from '@/components/Search/FulltextSearchPanel';
import {
  type CommandItem,
  GlobalSearch,
  type SearchResult,
} from '@/components/Search/GlobalSearch';
import { markVersionSeen, useCurrentChangelog, useWhatsNew } from '@/hooks/useWhatsNew';
import type { Driver } from '@/lib/connection/drivers';
import { shouldShowNewsletterPrompt } from '@/lib/newsletter';
import { isOnboardingCompleted } from '@/lib/onboardingState';
import {
  handleCloseConnectionModal,
  setFulltextSearchOpen,
  setLibraryModalOpen,
  setNewsletterPromptOpen,
  setSearchOpen,
  setShowOnboarding,
  setWhatsNewOpen,
  useModalStore,
} from '@/lib/stores/modalStore';
import type { Branch, Namespace, SavedConnection, SearchFilter } from '@/lib/tauri';
import { getQueryCount } from '@/lib/usageCounter';
import { APP_VERSION } from '@/lib/version';

const CONNECTION_MODAL_EXIT_DELAY_MS = 200;
const WhatsNewModal = lazy(() =>
  import('@/components/WhatsNew/WhatsNewModal').then(module => ({ default: module.WhatsNewModal }))
);

interface AppOverlaysProps {
  onConnected: (sessionId: string, connection: SavedConnection) => void;
  onConnectionSaved: (connection: SavedConnection) => void;
  onSearchSelect: (result: SearchResult) => void | Promise<void>;
  driver?: Driver | string;
  onSelectLibraryQuery: (query: string) => void;
  onNavigateToTable: (namespace: Namespace, tableName: string, searchFilter?: SearchFilter) => void;
  branches: Branch[];
  paletteCommands: CommandItem[];
  paletteFeatures: CommandItem[];
  sessionId: string | null;
  connectionId?: string;
}

export const AppOverlays = memo(function AppOverlays({
  onConnected,
  onConnectionSaved,
  onSearchSelect,
  driver,
  onSelectLibraryQuery,
  onNavigateToTable,
  branches,
  paletteCommands,
  paletteFeatures,
  sessionId,
  connectionId,
}: AppOverlaysProps) {
  const searchOpen = useModalStore(s => s.searchOpen);
  const fulltextSearchOpen = useModalStore(s => s.fulltextSearchOpen);
  const connectionModalOpen = useModalStore(s => s.connectionModalOpen);
  const libraryModalOpen = useModalStore(s => s.libraryModalOpen);
  const showOnboarding = useModalStore(s => s.showOnboarding);
  const whatsNewOpen = useModalStore(s => s.whatsNewOpen);
  const newsletterPromptOpen = useModalStore(s => s.newsletterPromptOpen);
  const editConnection = useModalStore(s => s.editConnection);
  const editPassword = useModalStore(s => s.editPassword);

  useWhatsNew();
  const whatsNewEntry = useCurrentChangelog(whatsNewOpen);

  useEffect(() => {
    if (!isOnboardingCompleted()) return;
    if (shouldShowNewsletterPrompt(getQueryCount())) {
      setNewsletterPromptOpen(true);
    }
  }, []);

  const handleWhatsNewClose = () => {
    markVersionSeen(APP_VERSION);
    setWhatsNewOpen(false);
  };

  const [renderedEditConnection, setRenderedEditConnection] = useState<
    SavedConnection | undefined
  >();
  const [renderedEditPassword, setRenderedEditPassword] = useState<string | undefined>();

  useEffect(() => {
    if (connectionModalOpen) {
      setRenderedEditConnection(editConnection || undefined);
      setRenderedEditPassword(editPassword || undefined);
      return;
    }

    const timeoutId = window.setTimeout(() => {
      setRenderedEditConnection(undefined);
      setRenderedEditPassword(undefined);
    }, CONNECTION_MODAL_EXIT_DELAY_MS);

    return () => window.clearTimeout(timeoutId);
  }, [connectionModalOpen, editConnection, editPassword]);

  return (
    <>
      <ConnectionModal
        isOpen={connectionModalOpen}
        onClose={handleCloseConnectionModal}
        onConnected={onConnected}
        editConnection={renderedEditConnection}
        editPassword={renderedEditPassword}
        onSaved={onConnectionSaved}
      />
      <GlobalSearch
        isOpen={searchOpen}
        onClose={() => setSearchOpen(false)}
        onSelect={onSearchSelect}
        branches={branches}
        commands={paletteCommands}
        features={paletteFeatures}
      />
      <QueryLibraryModal
        isOpen={libraryModalOpen}
        driver={driver}
        onClose={() => setLibraryModalOpen(false)}
        onSelectQuery={onSelectLibraryQuery}
      />
      <FulltextSearchPanel
        isOpen={fulltextSearchOpen}
        onClose={() => setFulltextSearchOpen(false)}
        sessionId={sessionId}
        connectionId={connectionId}
        onNavigateToTable={onNavigateToTable}
      />
      {showOnboarding && <OnboardingModal onComplete={() => setShowOnboarding(false)} />}
      {whatsNewOpen && !showOnboarding && (
        <Suspense fallback={null}>
          <WhatsNewModal open={true} entry={whatsNewEntry} onClose={handleWhatsNewClose} />
        </Suspense>
      )}
      <NewsletterPromptModal
        open={newsletterPromptOpen && !showOnboarding && !whatsNewOpen}
        onClose={() => setNewsletterPromptOpen(false)}
      />
      <ProActivationDialog />
      <CrashReportOverlay held={showOnboarding || whatsNewOpen || newsletterPromptOpen} />
    </>
  );
});
