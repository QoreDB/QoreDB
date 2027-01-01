// SPDX-License-Identifier: Apache-2.0

import { type ReactNode, useEffect, useEffectEvent } from 'react';
import { KeyboardCheatsheet } from '@/components/KeyboardCheatsheet';
import { useShortcutBindings } from '@/hooks/useKeyboardShortcuts';
import {
  emitUiEvent,
  UI_EVENT_AI_INLINE_EDIT,
  UI_EVENT_REFRESH_TABLE,
  UI_EVENT_TOGGLE_SANDBOX,
} from '@/lib/events/uiEvents';
import { findShortcut, SHORTCUT_DEFINITIONS, type ShortcutId } from '@/lib/shortcuts';
import {
  getModalState,
  setCheatsheetOpen,
  setConnectionModalOpen,
  setFulltextSearchOpen,
  setLibraryModalOpen,
  setSearchOpen,
  setSettingsOpen,
  setZenMode,
  toggleCheatsheet,
  toggleSidebar,
  useModalStore,
} from '@/lib/stores/modalStore';
import { belongsToAnotherConnection, createNotebookTab, createQueryTab } from '@/lib/tabs';
import { useSessionContext } from './SessionProvider';
import { useTabContext } from './TabProvider';

function isTextInputTarget(target: EventTarget | null): boolean {
  return (
    target instanceof HTMLElement &&
    (target.matches('input,textarea,select') || target.isContentEditable)
  );
}

export function ShortcutProvider({ children }: { children: ReactNode }) {
  const { activeTabId, activeTab, closeTab, openTab, queryDrafts } = useTabContext();
  const { sessionId, activeConnection } = useSessionContext();
  // That of another connection means nothing to the session.
  const isForeignTab =
    activeTab !== undefined && belongsToAnotherConnection(activeTab, activeConnection?.id);
  const cheatsheetOpen = useModalStore(s => s.cheatsheetOpen);
  const bindings = useShortcutBindings();

  const handleKeyDown = useEffectEvent((e: KeyboardEvent) => {
    const modal = getModalState();
    const isOverlayOpen =
      modal.searchOpen ||
      modal.fulltextSearchOpen ||
      modal.connectionModalOpen ||
      modal.libraryModalOpen ||
      modal.logsOpen ||
      modal.auditLogOpen ||
      modal.cheatsheetOpen;

    // Editors and dialogs consume Escape/Enter before the event reaches window.
    if (e.defaultPrevented || e.isComposing || isOverlayOpen) return;

    const inTextInput = isTextInputTarget(e.target);

    const triggered = findShortcut(e, SHORTCUT_DEFINITIONS, bindings);
    if (!triggered) return;

    if (inTextInput && !triggered.worksInTextInput && triggered.id !== 'escape') {
      return;
    }

    e.preventDefault();
    dispatch(triggered.id);
  });

  function dispatch(id: ShortcutId) {
    const modal = getModalState();
    switch (id) {
      case 'search':
        setSearchOpen(true);
        break;
      case 'settings':
        setSettingsOpen(true);
        break;
      case 'cheatsheet':
        toggleCheatsheet();
        break;
      case 'escape':
        if (modal.zenMode) {
          setZenMode(false);
        } else if (modal.settingsOpen) {
          setSettingsOpen(false);
        }
        break;
      case 'newQuery':
        if (sessionId) {
          openTab(createQueryTab(undefined, isForeignTab ? undefined : activeTab?.namespace));
        }
        break;
      case 'closeTab':
        if (activeTabId) closeTab(activeTabId);
        break;
      case 'newConnection':
        setConnectionModalOpen(true);
        break;
      case 'convertToNotebook':
        if (sessionId && activeTab?.type === 'query' && !isForeignTab) {
          const draft = queryDrafts[activeTab.id] ?? '';
          const tab = createNotebookTab(undefined, undefined, draft);
          tab.namespace = activeTab.namespace;
          openTab(tab);
        }
        break;
      case 'openLibrary':
        setLibraryModalOpen(true);
        break;
      case 'fulltextSearch':
        if (sessionId) setFulltextSearchOpen(true);
        break;
      case 'refreshData':
        if (activeTab?.type === 'table') emitUiEvent(UI_EVENT_REFRESH_TABLE);
        break;
      case 'toggleSidebar':
        toggleSidebar();
        break;
      case 'toggleSandbox':
        if (sessionId) emitUiEvent(UI_EVENT_TOGGLE_SANDBOX);
        break;
      case 'aiInlineEdit':
        if (sessionId && activeTab?.type === 'query') emitUiEvent(UI_EVENT_AI_INLINE_EDIT);
        break;
    }
  }

  useEffect(() => {
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, []);

  return (
    <>
      {children}
      <KeyboardCheatsheet open={cheatsheetOpen} onClose={() => setCheatsheetOpen(false)} />
    </>
  );
}
