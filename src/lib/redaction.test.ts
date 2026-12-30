// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it } from 'vitest';
import { redactQuery, redactText } from './redaction';

describe('redactQuery', () => {
  it.each([
    ['mysql', 'ALTER USER a IDENTIFIED BY "hunter2"', 'ALTER USER a IDENTIFIED BY "[REDACTED]"'],
    ['mysql', "SELECT 'it\\'s hunter2', `it's`, 'x'", "SELECT '[REDACTED]', `it's`, '[REDACTED]'"],
    [
      'postgres',
      "SELECT 'C:\\', E'it\\'s hunter2', 'x'",
      "SELECT '[REDACTED]', E'[REDACTED]', '[REDACTED]'",
    ],
    ['postgres', "SET password = 'hunter2 and more'", 'SET password=[REDACTED]'],
    ['postgres', `SELECT "it's", 'hunter2' -- don't`, `SELECT "it's", '[REDACTED]' -- don't`],
    [
      'postgres',
      'ALTER ROLE a PASSWORD $$hunter2$$; SELECT $1',
      'ALTER ROLE a PASSWORD $$[REDACTED]$$; SELECT $1',
    ],
    [
      'postgres',
      "DO $x$ BEGIN PERFORM f('hunter2'); END $x$",
      "DO $x$ BEGIN PERFORM f('[REDACTED]'); END $x$",
    ],
    ['postgres', '-- postgresql://me:p@hunter2@host/db', '-- postgresql://[REDACTED]@host/db'],
    [
      'elasticsearch',
      '{"doc":{"password":"hunter2","age":3}}',
      '{"doc":{"password":"[REDACTED]","age":3}}',
    ],
    ['redis', 'AUTH hunter2\nGET a', 'AUTH ***\nGET a'],
    ['redis', 'HELLO 3 AUTH me hunter2', 'HELLO 3 AUTH ***'],
    ['redis', 'CONFIG SET requirepass hunter2', 'CONFIG SET requirepass ***'],
  ])('removes what a %s query holds: %s', (driver, query, expected) => {
    expect(redactQuery(query, driver)).toBe(expected);
  });

  it('reads the values of a document without knowing the driver', () => {
    expect(redactQuery('db.users.insertOne({pwd: "hunter2"})')).not.toContain('hunter2');
  });
});

it('keeps the text of an error readable', () => {
  expect(redactText("can't reach postgres://me:hunter2@host")).toBe(
    "can't reach postgres://[REDACTED]@host"
  );
});
