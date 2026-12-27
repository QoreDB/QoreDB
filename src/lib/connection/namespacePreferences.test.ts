// SPDX-License-Identifier: Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { setActiveWorkspace } from '../stores/workspaceStore';
import {
  arrangeNamespaces,
  clearNamespacePreferences,
  getNamespacePreferences,
  setFavoriteNamespace,
  setNamespaceHidden,
} from './namespacePreferences';

const store = new Map<string, string>();
const db = (database: string, schema?: string) => (schema ? { database, schema } : { database });

beforeEach(() => {
  store.clear();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => store.get(key) ?? null,
    setItem: (key: string, value: string) => store.set(key, value),
  });
  setActiveWorkspace(null, 'default');
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('namespace preferences', () => {
  it('stores choices per connection', () => {
    setFavoriteNamespace('a', db('foo'));
    setNamespaceHidden('a', db('foo_test1'), true);
    setNamespaceHidden('b', db('foo'), true);

    expect(getNamespacePreferences('a')).toEqual({
      favorite: db('foo'),
      hidden: [db('foo_test1')],
    });
    expect(getNamespacePreferences('b')).toEqual({ favorite: null, hidden: [db('foo')] });
    expect(getNamespacePreferences(undefined)).toEqual({ favorite: null, hidden: [] });
  });

  it('keeps workspaces separate', () => {
    setFavoriteNamespace('a', db('foo'));
    setActiveWorkspace(null, 'other');
    expect(getNamespacePreferences('a').favorite).toBeNull();
  });

  it('never leaves a favorite hidden', () => {
    setFavoriteNamespace('a', db('foo'));
    setNamespaceHidden('a', db('foo'), true);
    expect(getNamespacePreferences('a')).toEqual({ favorite: null, hidden: [db('foo')] });

    setFavoriteNamespace('a', db('foo'));
    expect(getNamespacePreferences('a')).toEqual({ favorite: db('foo'), hidden: [] });
  });

  it('tells schemas of one database apart, and names that contain separators', () => {
    setNamespaceHidden('a', db('app', 'audit'), true);
    setNamespaceHidden('a', db('app:x'), true);
    const { visible } = arrangeNamespaces(
      [db('app', 'audit'), db('app', 'public'), db('app:x'), db('app', 'x')],
      getNamespacePreferences('a')
    );
    expect(visible).toEqual([db('app', 'public'), db('app', 'x')]);
  });

  it('hides once, shows again, and forgets a deleted connection', () => {
    setNamespaceHidden('a', db('foo'), true);
    setNamespaceHidden('a', db('foo'), true);
    expect(getNamespacePreferences('a').hidden).toHaveLength(1);
    setNamespaceHidden('a', db('foo'), false);
    expect(getNamespacePreferences('a').hidden).toEqual([]);

    setFavoriteNamespace('a', db('foo'));
    clearNamespacePreferences('a');
    expect([...store.values()]).toEqual(['{}']);
  });

  it('ignores malformed storage', () => {
    for (const raw of ['nope', '[]', 'null', '{"a":1}', '{"a":{"favorite":3,"hidden":[1,{}]}}']) {
      store.set('qoredb_namespace_preferences', raw);
      expect(getNamespacePreferences('a')).toEqual({ favorite: null, hidden: [] });
    }
  });

  it('puts the favorite first, then its database, without reordering the rest', () => {
    const namespaces = [db('b', '1'), db('a', '1'), db('c'), db('a', '2')];
    const arranged = arrangeNamespaces(namespaces, { favorite: db('a', '2'), hidden: [db('c')] });
    expect(arranged.visible).toEqual([db('a', '2'), db('a', '1'), db('b', '1')]);
    expect(arranged.hidden).toEqual([db('c')]);
  });

  it('ignores preferences for namespaces the server no longer has', () => {
    const arranged = arrangeNamespaces([db('a')], { favorite: db('gone'), hidden: [db('old')] });
    expect(arranged).toEqual({ visible: [db('a')], hidden: [] });
  });
});
