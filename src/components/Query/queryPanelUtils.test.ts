// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it } from 'vitest';
import { getDocumentTarget } from './queryPanelUtils';

describe('getDocumentTarget', () => {
  it('prefers the database that the query names', () => {
    const query = '{"database": "shop", "collection": "orders", "query": {}}';
    expect(getDocumentTarget(query, 'other')).toEqual({ database: 'shop', collection: 'orders' });
  });

  it('never makes up a database', () => {
    expect(getDocumentTarget('db.orders.find({})', 'shop').database).toBe('shop');
    expect(getDocumentTarget('db.orders.find({})').database).toBeUndefined();
    expect(getDocumentTarget('{"collection": "orders"')).toEqual({
      database: undefined,
      collection: '',
    });
  });
});
