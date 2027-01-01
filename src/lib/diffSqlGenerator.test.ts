// SPDX-License-Identifier: BUSL-1.1

import { describe, expect, it } from 'vitest';
import { Driver } from '@/lib/connection/drivers';
import { generateDiffSqlPatch, getDiffSqlPatchBlocker } from './diffSqlGenerator';
import { compareResults } from './diffUtils';
import type { QueryResult } from './tauri';

function makeResult(columns: string[], rows: Array<Array<unknown>>, maskedIndex = -1): QueryResult {
  return {
    columns: columns.map((name, i) => ({
      name,
      data_type: 'text',
      nullable: true,
      masked: i === maskedIndex,
    })),
    rows: rows.map(values => ({ values: values as QueryResult['rows'][number]['values'] })),
    execution_time_ms: 1,
  };
}

describe('generateDiffSqlPatch', () => {
  it('generates DELETE, UPDATE (changed columns only), and INSERT statements', () => {
    const left = makeResult(
      ['id', 'name', 'role'],
      [
        [1, 'Alice', 'user'],
        [2, "O'Brien", 'admin'],
      ]
    );
    const right = makeResult(
      ['id', 'name', 'role'],
      [
        [1, 'Alice', 'admin'],
        [3, 'Carol', null],
      ]
    );

    const diff = compareResults(left, right, ['id']);
    const patch = generateDiffSqlPatch(diff, {
      tableName: 'users',
      namespace: { database: 'app', schema: 'public' },
      dialect: Driver.Postgres,
      keyColumns: ['id'],
    });

    expect(patch.statementCount).toBe(3);
    expect(patch.sql).toContain('DELETE FROM "public"."users" WHERE "id" = 2;');
    expect(patch.sql).toContain('UPDATE "public"."users" SET "role" = \'admin\' WHERE "id" = 1;');
    expect(patch.sql).toContain(
      'INSERT INTO "public"."users" ("id", "name", "role") VALUES (3, \'Carol\', NULL);'
    );
  });

  it('preserves $qoreInt exact integers and MySQL backtick quoting', () => {
    const left = makeResult(['id', 'label'], [[{ $qoreInt: '9007199254740993' }, 'old']]);
    const right = makeResult(['id', 'label'], [[{ $qoreInt: '9007199254740993' }, 'new']]);
    const diff = compareResults(left, right, ['id']);

    const patch = generateDiffSqlPatch(diff, {
      tableName: 'orders',
      namespace: { database: 'shop' },
      dialect: Driver.Mysql,
      keyColumns: ['id'],
    });

    expect(patch.sql).toBe(
      "-- QoreDB Visual Data Diff SQL Patch (1 statement(s))\nUPDATE `shop`.`orders` SET `label` = 'new' WHERE `id` = 9007199254740993;\n"
    );
  });

  it('refuses when masked columns are present', () => {
    const left = makeResult(['id', 'email'], [[1, '***']], 1);
    const right = makeResult(['id', 'email'], [[1, 'a@b.com']]);
    const diff = compareResults(left, right, ['id']);

    expect(() => generateDiffSqlPatch(diff, { tableName: 'users', keyColumns: ['id'] })).toThrow(
      /maskedColumns/
    );
  });

  it('refuses when keys are ambiguous or missing', () => {
    const left = makeResult(
      ['id', 'name'],
      [
        [1, 'A'],
        [1, 'B'],
      ]
    );
    const right = makeResult(['id', 'name'], [[1, 'A']]);
    const diff = compareResults(left, right, ['id']);

    expect(() => generateDiffSqlPatch(diff, { tableName: 'users', keyColumns: ['id'] })).toThrow(
      /ambiguous/i
    );

    const cleanDiff = compareResults(
      makeResult(['id', 'name'], [[1, 'A']]),
      makeResult(['id', 'name'], [[1, 'B']]),
      ['id']
    );
    expect(() =>
      generateDiffSqlPatch(cleanDiff, {
        tableName: 'users',
        keyColumns: ['id'],
        keyWarning: 'Missing primary key',
      })
    ).toThrow(/ambiguous/i);
  });

  it('writes a backslash for MySQL so that no session reads it as an escape', () => {
    const payload = "x\\'; DROP TABLE orders; -- ";
    const diff = compareResults(
      makeResult(['id', 'label'], []),
      makeResult(['id', 'label'], [[1, payload]]),
      ['id']
    );

    const mysql = generateDiffSqlPatch(diff, {
      tableName: 'orders',
      dialect: Driver.Mysql,
      keyColumns: ['id'],
    });
    expect(mysql.sql).toContain(
      "VALUES (1, _utf8mb4 X'785c273b2044524f50205441424c45206f72646572733b202d2d20');"
    );

    const postgres = generateDiffSqlPatch(diff, {
      tableName: 'orders',
      dialect: Driver.Postgres,
      keyColumns: ['id'],
    });
    expect(postgres.sql).toContain("VALUES (1, 'x\\''; DROP TABLE orders; -- ');");
  });

  it('refuses without explicit key columns instead of matching on every column', () => {
    const diff = compareResults(
      makeResult(['id', 'name'], [[1, 'A']]),
      makeResult(['id', 'name'], [[1, 'B']])
    );
    expect(getDiffSqlPatchBlocker(diff, { tableName: 'users' })).toBe('missingKeys');
    expect(() => generateDiffSqlPatch(diff, { tableName: 'users', keyColumns: [] })).toThrow(
      /missingKeys/
    );
  });

  it('refuses a truncated comparison', () => {
    const diff = compareResults(
      makeResult(['id', 'name'], [[1, 'A']]),
      makeResult(['id', 'name'], [[2, 'B']]),
      ['id'],
      { truncated: true }
    );
    expect(getDiffSqlPatchBlocker(diff, { tableName: 'users', keyColumns: ['id'] })).toBe(
      'truncated'
    );
  });

  it('refuses when the left side is not a table', () => {
    const diff = compareResults(
      makeResult(['id', 'name'], [[1, 'A']]),
      makeResult(['id', 'name'], [[1, 'B']]),
      ['id']
    );
    expect(getDiffSqlPatchBlocker(diff, { tableName: '  ', keyColumns: ['id'] })).toBe(
      'targetNotTable'
    );
  });

  it('wraps statements in a dialect-appropriate transaction when requested', () => {
    const diff = compareResults(
      makeResult(['id', 'name'], [[1, 'A']]),
      makeResult(['id', 'name'], [[1, 'B']]),
      ['id']
    );

    const pg = generateDiffSqlPatch(diff, {
      tableName: 'users',
      dialect: Driver.Postgres,
      keyColumns: ['id'],
      wrapInTransaction: true,
    });
    expect(pg.sql).toContain(
      '\nBEGIN;\nUPDATE "users" SET "name" = \'B\' WHERE "id" = 1;\nCOMMIT;\n'
    );

    const mysql = generateDiffSqlPatch(diff, {
      tableName: 'users',
      dialect: Driver.Mysql,
      keyColumns: ['id'],
      wrapInTransaction: true,
    });
    expect(mysql.sql).toContain('\nSTART TRANSACTION;\n');
    expect(mysql.sql).toContain('\nCOMMIT;\n');

    const mssql = generateDiffSqlPatch(diff, {
      tableName: 'users',
      dialect: Driver.SqlServer,
      keyColumns: ['id'],
      wrapInTransaction: true,
    });
    expect(mssql.sql).toContain('\nBEGIN TRANSACTION;\n');
    expect(mssql.sql).toContain('\nCOMMIT TRANSACTION;\n');
  });
});
