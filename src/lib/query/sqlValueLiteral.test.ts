// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it } from 'vitest';
import { Driver } from '@/lib/connection/drivers';
import { sqlValueLiteral } from './sqlValueLiteral';

describe('sqlValueLiteral', () => {
  it('writes bytes, not their base64', () => {
    const literal = (driver: Driver, type: string) => sqlValueLiteral('AP9B', driver, type);
    expect(literal(Driver.Postgres, 'BYTEA')).toBe("'\\x00ff41'");
    expect(literal(Driver.Mysql, 'varbinary(16)')).toBe("X'00ff41'");
    expect(literal(Driver.SqlServer, 'varbinary')).toBe('0x00ff41');
    expect(literal(Driver.Duckdb, 'BLOB')).toBe("unhex('00ff41')");
    expect(literal(Driver.Postgres, 'text')).toBe("'AP9B'");
  });

  it('writes documents as JSON', () => {
    const document = { a: "it's", id: { $qoreInt: '9007199254740993' } };
    const text = `'{"a":"it''s","id":9007199254740993}'`;
    expect(sqlValueLiteral(document, Driver.Postgres, 'jsonb')).toBe(text);
    expect(sqlValueLiteral(document, Driver.Sqlite)).toBe(text);
    expect(sqlValueLiteral('text', Driver.Postgres, 'jsonb')).toBe(`'"text"'`);
  });

  it('writes arrays the way their engine reads them', () => {
    const tags = ['a"b', null, 'c\\d'];
    expect(sqlValueLiteral(tags, Driver.Postgres, 'TEXT[]')).toBe(`'{"a\\"b",NULL,"c\\\\d"}'`);
    expect(sqlValueLiteral([[1, 2], [3]], Driver.Postgres, 'INT4[]')).toBe(`'{{"1","2"},{"3"}}'`);
    expect(sqlValueLiteral(['AP9B'], Driver.Postgres, 'BYTEA[]')).toBe(`'{"\\\\x00ff41"}'`);
    expect(sqlValueLiteral([], Driver.Postgres, 'TEXT[]')).toBe("'{}'");
    expect(sqlValueLiteral([1, 'a'], Driver.Duckdb, 'INTEGER[]')).toBe("[1, 'a']");
  });

  it('keeps the characters SQL Server would lose', () => {
    expect(sqlValueLiteral('Łódź', Driver.SqlServer, 'nvarchar')).toBe("N'Łódź'");
    expect(sqlValueLiteral('plain', Driver.SqlServer, 'nvarchar')).toBe("'plain'");
    expect(sqlValueLiteral(true, Driver.SqlServer, 'bit')).toBe('1');
  });
});
