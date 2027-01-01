// SPDX-License-Identifier: Apache-2.0

import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';

const { chromium } = await import(process.env.QOREDB_PLAYWRIGHT_MODULE ?? 'playwright');
const browser = await chromium.launch({
  headless: true,
  executablePath: process.env.QOREDB_CHROMIUM_EXECUTABLE,
});
const page = await browser.newPage({
  viewport: { width: 1100, height: 800 },
  deviceScaleFactor: 2,
});
page.setDefaultTimeout(15000);
const errors = [];
page.on('pageerror', error => errors.push(error.stack ?? error.message));

await page.addInitScript(() => {
  window.$RefreshReg$ = () => {};
  window.$RefreshSig$ = () => type => type;
  const column = (name, type, over) => ({
    name,
    type,
    nullable: true,
    isPrimaryKey: false,
    ...over,
  });
  const definition = {
    namespace: { database: 'shop', schema: 'public' },
    tableName: 'orders',
    comment: 'Paid orders',
    primaryKeyName: 'orders_pkey',
    primaryKey: ['id'],
    columns: [
      column('id', 'integer', { nullable: false, isPrimaryKey: true }),
      column('code', 'character varying', { length: 12 }),
      column('total', 'numeric', { precision: 10, scale: 2 }),
      column('taxed', 'numeric', { generated: { expression: 'total * 1.2', stored: true } }),
    ],
    checks: [{ name: 'orders_total_check', expression: 'total >= 0' }],
    indexes: [{ name: 'orders_lower', columns: [], body: '(lower(code))' }],
    foreignKeys: [
      {
        name: 'orders_region_fk',
        columns: ['id', 'code'],
        refSchema: 'public',
        refTable: 'regions',
        refColumns: ['a', 'b'],
      },
    ],
  };
  window.__ipc = { builds: [], executed: [], held: null, isHeld: false };
  window.__TAURI_INTERNALS__ = {
    transformCallback: () => 1,
    invoke: async (command, args) => {
      if (command === 'read_table_definition') return { success: true, definition };
      if (command === 'build_table_ddl') {
        window.__ipc.builds.push(args);
        const script = {
          statements: [`-- build ${window.__ipc.builds.length}`],
          warnings: args.after.columns.some(c => c.name === 'warned')
            ? [{ code: 'column.identityUnsupported', params: { name: 'warned' } }]
            : [],
          unexpressed: [],
        };
        if (!window.__ipc.isHeld) return script;
        return new Promise(resolve => {
          window.__ipc.held = () => resolve(script);
        });
      }
      if (command === 'execute_query') {
        if (window.__ipc.isProduction && !args.confirmationToken)
          return { success: false, error: 'Dangerous query blocked: confirmation required: ALTER TABLE' };
        window.__ipc.executed.push(args.query);
        return { success: true };
      }
      if (command === 'request_confirmation_token') {
        return { token: 'token' };
      }
      if (command === 'list_collections')
        return { success: true, data: { collections: [], total_count: 0 } };
      throw new Error(`Unexpected table fixture IPC: ${command}`);
    },
  };
});

const base = process.env.QOREDB_UI_BASE_URL ?? 'http://127.0.0.1:1430';
const fresh = async query => {
  await page.goto(new URL(`/scripts/fixtures/table-ddl/index.html?${query}`, base).href);
  await page.getByRole('dialog').waitFor();
};
const isShown = value =>
  page.waitForFunction(
    expected => [...document.querySelectorAll('input, textarea')].some(e => e.value === expected),
    value
  );
const lastBuild = () => page.evaluate(() => window.__ipc.builds.at(-1));

try {
  await fresh('dialog=alter&schema=public&lang=en');
  await page.waitForFunction(() => window.__ipc.builds.length > 0);
  const untouched = await lastBuild();
  assert.deepEqual(untouched.after, untouched.before);
  console.log('PASS an opened table is sent back as it was read, down to its checks and comment');

  await page.getByPlaceholder('column_name').nth(1).fill('reference');
  await page.waitForFunction(() => window.__ipc.builds.at(-1).renames.columns.length === 1);
  assert.deepEqual((await lastBuild()).renames.columns, [['code', 'reference']]);
  console.log('PASS a renamed column is told apart from a new one');

  await page.getByRole('button', { name: 'Indexes', exact: true }).click();
  await isShown('(lower(code))');
  await page.getByRole('button', { name: 'Check Constraints' }).click();
  await isShown('total >= 0');
  console.log('PASS checks and expression indexes are shown');

  await page.getByRole('button', { name: 'Columns' }).click();
  await page.evaluate(() => {
    window.__ipc.isHeld = true;
  });
  await page.getByPlaceholder('column_name').nth(1).fill('warned');
  await page.waitForFunction(() => window.__ipc.held);
  const apply = page.getByRole('dialog').getByRole('button', { name: /apply/i });
  assert.equal(await apply.isDisabled(), true);
  await page.evaluate(() => {
    window.__ipc.isHeld = false;
    window.__ipc.held();
  });
  await page.waitForFunction(() => window.__ipc.builds.at(-1).after.columns[1].name === 'warned');
  await page.getByRole('button', { name: 'Diff', exact: true }).click();
  await page.getByText(/cannot become an identity column/).waitFor();
  assert.equal(await apply.isDisabled(), false);
  console.log('PASS statements of an earlier edit cannot be run, and warnings are translated');

  await mkdir('.perf', { recursive: true });
  await page.screenshot({ path: '.perf/table-ddl-alter.png' });
  const builds = await page.evaluate(() => window.__ipc.builds.length);
  await apply.click();
  await page.waitForFunction(() => window.__ipc.executed.length > 0);
  assert.deepEqual(await page.evaluate(() => window.__ipc.executed), [`-- build ${builds}`]);
  console.log('PASS what is run is what is shown');

  await fresh('dialog=alter&schema=public&lang=en');
  await page.evaluate(() => {
    window.__ipc.isProduction = true;
  });
  await page.getByPlaceholder('column_name').nth(1).fill('reference');
  await page.waitForFunction(() => window.__ipc.builds.at(-1)?.renames.columns.length === 1);
  await page.getByRole('dialog').getByRole('button', { name: /apply/i }).click();
  const confirmation = page.getByRole('dialog').filter({ hasText: 'ALTER TABLE' });
  await confirmation.getByRole('textbox').fill('orders');
  assert.deepEqual(await page.evaluate(() => window.__ipc.executed), []);
  await confirmation.getByRole('button', { name: /apply/i }).click();
  await page.waitForFunction(() => window.__ipc.executed.length === 1);
  console.log('PASS a change refused in production can be confirmed');

  await fresh('dialog=create&lang=en');
  await page.locator('#create-table-name, input').first().fill('invoices');
  await page.getByPlaceholder('column_name').first().fill('id');
  await page.waitForFunction(() => window.__ipc.builds.at(-1)?.after.columns[0]?.name === 'id');
  const created = await lastBuild();
  assert.equal(created.before, undefined);
  assert.equal(created.after.tableName, 'invoices');
  assert.deepEqual(errors, []);
  console.log('PASS a new table is built without a previous definition');
  console.log('7 table dialog scenarios passed (simulated IPC).');
} finally {
  await browser.close();
}
