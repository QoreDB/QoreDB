// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it } from 'vitest';
import { SHORTCUT_DEFINITIONS } from './defaults';
import { findShortcut } from './match';
import type { KeyChord, ShortcutId } from './types';

const press = (key: string) =>
  ({ key, ctrlKey: true, metaKey: false, shiftKey: false, altKey: false }) as KeyboardEvent;
const defaults = Object.fromEntries(
  SHORTCUT_DEFINITIONS.map(def => [def.id, def.defaultChord])
) as Record<ShortcutId, KeyChord>;

describe('findShortcut', () => {
  it('keeps what the user chose over a default on the same keys', () => {
    expect(findShortcut(press('b'), SHORTCUT_DEFINITIONS, defaults)?.id).toBe('toggleSidebar');
    for (const id of ['newQuery', 'search'] as const) {
      const chosen = { ...defaults, [id]: defaults.toggleSidebar };
      expect(findShortcut(press('b'), SHORTCUT_DEFINITIONS, chosen)?.id).toBe(id);
    }
  });

  it('finds a symbol with or without the Shift that types it', () => {
    for (const shiftKey of [true, false]) {
      const event = { key: '?', ctrlKey: false, metaKey: false, altKey: false, shiftKey };
      const found = findShortcut(event as KeyboardEvent, SHORTCUT_DEFINITIONS, defaults);
      expect(found?.id).toBe('cheatsheet');
    }
    const shifted = { ...press('b'), shiftKey: true };
    expect(findShortcut(shifted, SHORTCUT_DEFINITIONS, defaults)?.id).not.toBe('toggleSidebar');
  });
});
