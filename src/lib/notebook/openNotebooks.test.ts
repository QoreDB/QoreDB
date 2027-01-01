// SPDX-License-Identifier: Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { loadCopy, loadDraft, saveCopy, saveDraft } from './notebookIO';
import { createEmptyNotebook } from './notebookTypes';
import { dropCopiesExcept, forgetNotebook } from './openNotebooks';

beforeEach(() => {
  const storage = Object.defineProperties({} as Record<string, string>, {
    getItem: { value: (key: string) => storage[key] ?? null },
    setItem: {
      value: (key: string, value: string) => {
        storage[key] = value;
      },
    },
    removeItem: {
      value: (key: string) => {
        delete storage[key];
      },
    },
  });
  vi.stubGlobal('localStorage', storage);
});
afterEach(() => vi.unstubAllGlobals());

describe('notebook copies', () => {
  it('drops those whose tab cannot come back, and never a draft', () => {
    for (const id of ['kept', 'lost']) {
      saveCopy(id, createEmptyNotebook());
      saveDraft(id, createEmptyNotebook());
    }
    dropCopiesExcept(['kept']);
    expect([loadCopy('kept'), loadCopy('lost')].map(Boolean)).toEqual([true, false]);
    expect(loadDraft('lost')).not.toBeNull();
  });

  it('leaves the room to unsaved work, and nothing of a closed tab', () => {
    const large = createEmptyNotebook();
    saveCopy('large', large);
    large.cells[0].source = 'x'.repeat(400_000);
    saveCopy('large', large);
    expect(loadCopy('large')).toBeNull();

    saveCopy('closed', createEmptyNotebook());
    forgetNotebook('closed');
    saveCopy('closed', createEmptyNotebook());
    expect(loadCopy('closed')).toBeNull();
  });
});
