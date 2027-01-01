// SPDX-License-Identifier: BUSL-1.1

import { describe, expect, it } from 'vitest';
import { Driver } from './drivers';
import { editorAliases, type FederationSource, isFederationQuery } from './federation';

const source = (alias: string, driver: Driver): FederationSource => ({
  alias,
  driver,
  session_id: `session-${alias}`,
  display_name: alias,
});
const known = new Set(['shop', 'crm']);

describe('isFederationQuery', () => {
  it('looks at tables, not at columns that start with a schema', () => {
    expect(isFederationQuery('SELECT shop.orders.id FROM shop.orders', known)).toBe(false);
    expect(
      isFederationQuery(
        'SELECT 1 FROM shop.orders o JOIN shop.items ON shop.items.id = shop.orders.id WHERE shop.items.n > 1',
        known
      )
    ).toBe(false);
  });

  it('recognises a table of another connection wherever it is listed', () => {
    for (const query of [
      'select * from Shop.public.orders',
      'SELECT * FROM users u\nLEFT JOIN crm.public.contacts c ON c.id = u.id',
      'SELECT * FROM users, crm.public.contacts',
      'WITH x AS (SELECT * FROM shop.main.orders) SELECT * FROM x',
      'SELECT * FROM (SELECT id FROM shop.main.orders) o',
    ]) {
      expect(isFederationQuery(query, known), query).toBe(true);
    }
    expect(isFederationQuery('SELECT * FROM other.public.t', known)).toBe(false);
  });
});

describe('editorAliases', () => {
  it('leaves the own tables of the tab to its engine', () => {
    const sources = [source('shop', Driver.SqlServer), source('crm', Driver.Postgres)];
    expect([...editorAliases(sources, 'session-shop', 'master')]).toEqual(['crm']);
    expect([...editorAliases(sources, 'session-crm', 'CRM')]).toEqual(['shop']);
    expect([...editorAliases(sources, 'session-crm', 'postgres')]).toEqual(['shop', 'crm']);
  });
});
