// SPDX-License-Identifier: Apache-2.0

import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { dirname } from 'node:path';

const { chromium } = await import(process.env.QOREDB_PLAYWRIGHT_MODULE ?? 'playwright');
const browser = await chromium.launch({
  headless: true,
  executablePath: process.env.QOREDB_CHROMIUM_EXECUTABLE,
});
const page = await browser.newPage({
  viewport: { width: 1200, height: 700 },
  deviceScaleFactor: 2,
});
page.setDefaultTimeout(15000);
const errors = [];
page.on('pageerror', error => errors.push(error.stack ?? error.message));
await page.route('**/src/providers/LicenseProvider.tsx*', route =>
  route.fulfill({
    contentType: 'application/javascript',
    body: 'export const useLicense = () => ({isFeatureEnabled:()=>false,tier:"core",status:{tier:"core"},loading:false});',
  })
);
await page.addInitScript(() => {
  window.$RefreshReg$ = () => {};
  window.$RefreshSig$ = () => type => type;
  window.__calls = [];
  const databases = ['archive', 'foo', 'foo_test1', 'foo_test2'];
  window.__TAURI_INTERNALS__ = {
    transformCallback: () => 1,
    invoke: async (command, args) => {
      window.__calls.push({ command, args });
      if (command === 'plugin:event|listen') return 1;
      if (command === 'plugin:event|unlisten') return;
      if (command === 'list_namespaces')
        return { success: true, namespaces: databases.map(database => ({ database })) };
      if (command === 'list_collections')
        return {
          success: true,
          data: {
            collections: ['customers', 'orders'].map(name => ({
              namespace: args.namespace,
              name: `${args.namespace.database}_${name}`,
              collection_type: 'Table',
            })),
            total_count: 2,
          },
        };
      if (command === 'fulltext_search')
        return {
          success: true,
          matches: [],
          total_matches: 0,
          tables_searched: 0,
          search_time_ms: 1,
          truncated: false,
          stats: {},
        };
      return { success: true, data: { routines: [], triggers: [], events: [], sequences: [] } };
    },
  };
});

const url = connection =>
  new URL(
    `/scripts/fixtures/namespace-preferences/index.html?lang=en&connection=${connection}`,
    process.env.QOREDB_UI_BASE_URL ?? 'http://127.0.0.1:1430'
  ).href;
const tree = page.locator('#tree');
const names = () => tree.getByRole('treeitem').allInnerTexts();
// The favorite's star is part of its accessible name.
const item = name =>
  tree.getByRole('treeitem', { name: new RegExp(`^${name}( Favorite)?$`) });
const choose = async (name, action) => {
  await item(name).click({ button: 'right' });
  await page.getByRole('menuitem', { name: action, exact: true }).click();
  await page.getByRole('menu').waitFor({ state: 'detached' });
};
const search = async term => {
  await page.locator('#search').click();
  await page.getByPlaceholder(/search/i).last().fill(term);
  await page.waitForFunction(
    value => window.__calls.some(c => c.command === 'fulltext_search' && c.args.searchTerm === value),
    term
  );
  const call = await page.evaluate(
    value => window.__calls.find(c => c.command === 'fulltext_search' && c.args.searchTerm === value),
    term
  );
  await page.keyboard.press('Escape');
  await page.getByRole('dialog').waitFor({ state: 'detached' });
  return call.args.options.namespaces;
};

try {
  await page.goto(url('local'));
  await item('foo').waitFor();
  assert.deepEqual(await names(), ['archive', 'foo', 'foo_test1', 'foo_test2']);
  assert.equal(await search('untouched'), undefined);
  console.log('PASS nothing changes until a preference is set');

  await choose('foo_test1', 'Hide');
  await choose('foo_test2', 'Hide');
  assert.deepEqual(await names(), ['archive', 'foo']);
  assert.equal(await page.locator('#dashboard').getByText('foo_test1').count(), 0);
  await choose('foo', 'Set as favorite');
  assert.deepEqual(await names(), ['foo', 'archive']);
  assert.deepEqual(await search('scoped'), [{ database: 'foo' }, { database: 'archive' }]);
  console.log('PASS hidden databases leave the tree, the dashboard and the search');

  await page.reload();
  await tree.getByText('foo_customers', { exact: true }).waitFor();
  assert.deepEqual(await names(), ['foo', 'archive']);
  await tree.getByPlaceholder(/search/i).fill('ord');
  await page.waitForFunction(() =>
    window.__calls.some(
      c =>
        c.command === 'list_collections' &&
        c.args.namespace.database === 'foo' &&
        JSON.stringify(c.args).includes('"ord"')
    )
  );
  console.log('PASS the favorite opens with the connection and its tables are searchable at once');

  await item('foo').click();
  await tree.getByText('foo_customers', { exact: true }).waitFor({ state: 'detached' });
  await tree.getByRole('button', { name: 'Show hidden (2)', exact: true }).click();
  assert.deepEqual(await names(), ['foo', 'archive', 'foo_test1', 'foo_test2']);
  const screenshot = process.env.QOREDB_UI_SCREENSHOT ?? '.perf/namespace-preferences-ui.png';
  await mkdir(dirname(screenshot), { recursive: true });
  await page.screenshot({ path: screenshot });
  await choose('foo_test1', 'Show again');
  await choose('foo_test2', 'Show again');
  assert.equal(await tree.getByRole('button', { name: /Show hidden/ }).count(), 0);
  console.log('PASS the favorite can be collapsed and hidden databases can be brought back');

  for (const name of ['archive', 'foo', 'foo_test1', 'foo_test2']) await choose(name, 'Hide');
  if (await tree.getByRole('button', { name: /Show hidden/ }).getAttribute('aria-pressed') === 'true')
    await tree.getByRole('button', { name: /Show hidden/ }).click();
  await tree.getByText('Everything here is hidden', { exact: true }).waitFor();
  assert.deepEqual(await search('nothing'), []);

  await page.goto(url('other'));
  await item('foo_test1').waitFor();
  assert.deepEqual(await names(), ['archive', 'foo', 'foo_test1', 'foo_test2']);
  console.log('PASS preferences belong to one connection');
  assert.deepEqual(errors, []);
} catch (error) {
  console.log('UI errors:', errors);
  console.log((await page.locator('body').innerText()).slice(0, 1200));
  throw error;
} finally {
  await browser.close();
}
