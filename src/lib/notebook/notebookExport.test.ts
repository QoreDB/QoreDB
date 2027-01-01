// SPDX-License-Identifier: Apache-2.0

import { expect, it } from 'vitest';
import { exportToHtml, exportToMarkdown } from './notebookExport';
import type { QoreNotebook } from './notebookTypes';

it('writes every value of a result as it is shown', () => {
  const values = [{ $qoreInt: '9007199254740993' }, { a: [1] }, 'x|y\nz', null, false];
  const notebook = {
    metadata: { title: 'Notes' },
    cells: [
      {
        type: 'sql',
        source: 'SELECT 1',
        lastResult: {
          type: 'table',
          columns: values.map((_, i) => ({ name: `c${i}`, data_type: '', nullable: true })),
          rows: [{ values }],
        },
      },
    ],
  } as unknown as QoreNotebook;
  expect(exportToMarkdown(notebook, true)).toContain(
    '| 9007199254740993 | {"a":[1]} | x\\|y<br>z |  | false |'
  );
  expect(exportToHtml(notebook, true)).toContain(
    '<td>9007199254740993</td><td>{&quot;a&quot;:[1]}</td>'
  );
});
