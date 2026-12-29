// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it } from 'vitest';
import {
  belongsToAnotherConnection,
  createDiffTab,
  createFederationTab,
  createMigrationsTab,
  createNotebookTab,
  createQueryTab,
  createSchemaDiffTab,
  createTableTab,
  createTimeTravelTab,
  showsSameContent,
} from './tabs';

describe('createMigrationsTab', () => {
  it('keeps the active database as the migration target', () => {
    const tab = createMigrationsTab({ database: 'pulse' });

    expect(tab.type).toBe('migrations');
    expect(tab.namespace).toEqual({ database: 'pulse' });
  });
});

describe('showsSameContent', () => {
  const ns = { database: 'shop' };

  it('finds a table that is already open', () => {
    expect(showsSameContent(createTableTab(ns, 'a'), createTableTab(ns, 'a'))).toBe(true);
    expect(showsSameContent(createTableTab(ns, 'a'), createTableTab(ns, 'b'))).toBe(false);
  });

  it('compares the connections of a schema diff', () => {
    const [ab, ac] = ['b', 'c'].map(right => createSchemaDiffTab('a', right));
    expect(showsSameContent(ab, ab)).toBe(true);
    expect(showsSameContent(ab, ac)).toBe(false);
  });

  it('never takes a notebook, a query or a comparison for another', () => {
    const source = { type: 'table' as const, label: 'a', tableName: 'a' };
    for (const [open, tab] of [
      [createNotebookTab(), createNotebookTab()],
      [createNotebookTab('a', '/a.qnb'), createNotebookTab('b', '/b.qnb')],
      [createQueryTab('SELECT 1', ns), createQueryTab('SELECT 1', ns)],
      [createDiffTab(source), createDiffTab(source)],
      [createTimeTravelTab(ns, 'a'), createTimeTravelTab(ns, 'b')],
    ]) {
      expect(showsSameContent(open, tab)).toBe(false);
    }
    expect(
      showsSameContent(createNotebookTab('a', '/a.qnb'), createNotebookTab('a', '/a.qnb'))
    ).toBe(true);
  });
});

describe('belongsToAnotherConnection', () => {
  it('only lets a tab use the session of its own connection', () => {
    const query = { ...createQueryTab('SELECT 1'), connectionId: 'a' };
    expect(belongsToAnotherConnection(query, 'a')).toBe(false);
    expect(belongsToAnotherConnection(query, 'b')).toBe(true);
    expect(belongsToAnotherConnection(query, undefined)).toBe(true);
    expect(belongsToAnotherConnection(createQueryTab('SELECT 1'), 'b')).toBe(false);
    expect(belongsToAnotherConnection({ ...createFederationTab(), connectionId: 'a' }, 'b')).toBe(
      false
    );
  });
});
