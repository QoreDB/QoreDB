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
});
