// SPDX-License-Identifier: Apache-2.0

import { expect, it } from 'vitest';
import { Driver } from '@/lib/connection/drivers';
import { quoteSqlString } from './sqlStringLiteral';

it('keeps the line breaks of a text, and drops what no literal can hold', () => {
  expect(quoteSqlString("it's\r\nhere\0", Driver.Postgres)).toBe("'it''s\r\nhere'");
});

it('writes the escapes of BigQuery', () => {
  expect(quoteSqlString("it's\r\n\\' here", Driver.BigQuery)).toBe(
    String.raw`'it\'s\r\n\\\' here'`
  );
});
