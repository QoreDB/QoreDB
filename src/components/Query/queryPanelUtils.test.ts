// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it } from 'vitest';
import { getDocumentTarget } from './queryPanelUtils';

describe('getDocumentTarget', () => {
  it('prefers the database that the query names', () => {
    const query = '{"database": "shop", "collection": "orders", "query": {}}';
    expect(getDocumentTarget(query, 'other')).toEqual({ database: 'shop', collection: 'orders' });
  });

  it('names the collection that the shell reads', () => {
    for (const [query, database, collection] of [
      ['db.orders.archive.find({})', 'app', 'orders.archive'],
      ["db['my-logs'].find()", 'app', 'my-logs'],
      ['db.getSiblingDB("shop").getCollection("a.b").find()', 'shop', 'a.b'],
      ['// db.no.find()\n/* db.no */ db . orders\n  .find()', 'app', 'orders'],
      ['db.getCollectionInfos()', 'app', ''],
      ['db["a\\x62"].find()', 'app', ''],
    ]) {
      expect(getDocumentTarget(query, 'app'), query).toEqual({ database, collection });
    }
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
