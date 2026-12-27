// SPDX-License-Identifier: Apache-2.0

import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';

const { chromium } = await import(process.env.QOREDB_PLAYWRIGHT_MODULE ?? 'playwright');
const browser = await chromium.launch({
  headless: true,
  executablePath: process.env.QOREDB_CHROMIUM_EXECUTABLE,
});
const page = await browser.newPage({
  viewport: { width: 1200, height: 760 },
  deviceScaleFactor: 2,
});
page.setDefaultTimeout(15000);
const errors = [];
page.on('pageerror', error => errors.push(error.stack ?? error.message));

const connection = (id, driver, flags) => ({
  id,
  name: id,
  driver,
  environment: 'development',
  ...flags,
});
const providers = {
  LicenseProvider:
    'export const useLicense = () => ({isFeatureEnabled:()=>false,tier:"core",status:{tier:"core"},loading:false});',
  WorkspaceProvider:
    'const value = {projectId:"fixture",activeWorkspace:{source:"detected",path:"/repo/.qoredb",name:"repo"}}; export const useWorkspace = () => value;',
  SessionProvider: `const value = {savedConnections:${JSON.stringify([
    connection('shop', 'postgres', { expose_to_agents: true }),
    connection('cache', 'redis', {}),
  ])},refreshSidebar:()=>{}}; export const useSessionContext = () => value;`,
};
for (const [name, body] of Object.entries(providers)) {
  await page.route(`**/src/providers/${name}.tsx*`, route =>
    route.fulfill({ contentType: 'application/javascript', body })
  );
}

await page.addInitScript(() => {
  window.$RefreshReg$ = () => {};
  window.$RefreshSig$ = () => type => type;
  window.__calls = [];
  const entry = (version, name, status) => ({
    version,
    name,
    filename: `${version}_${name}.sql`,
    status,
    applied_at: null,
    failed_direction: null,
    checksum_mismatch: false,
    duplicate_version: false,
    malformed: false,
  });
  const refusal = reason => ({
    success: false,
    execution_ms: 0,
    error: `refused: ${reason}`,
    failed_statement: null,
    blocked_reason: reason,
    overridable: true,
  });
  let token = 0;
  window.__TAURI_INTERNALS__ = {
    transformCallback: () => 1,
    invoke: async (command, args) => {
      window.__calls.push({ command, args });
      switch (command) {
        case 'plugin:event|listen':
          return 1;
        case 'list_namespaces':
          return {
            success: true,
            namespaces: ['public', 'billing'].map(schema => ({ database: 'shop', schema })),
          };
        case 'ws_list_migrations':
          return [
            { filename: '0001_users.sql', version: '0001', name: 'users' },
            { filename: '0002_orders.sql', version: '0002', name: 'orders' },
          ];
        case 'get_migration_status':
          return args.schema === 'billing'
            ? {
                schema: 'billing',
                migrations: [
                  entry('0001', 'users', 'pending'),
                  entry('0002', 'orders', 'applied'),
                ],
                orphans: [
                  { version: '0009', name: 'gone', status: 'applied', applied_at: null },
                ],
              }
            : {
                schema: 'public',
                migrations: [
                  entry('0001', 'users', 'pending'),
                  entry('0002', 'orders', 'pending'),
                ],
                orphans: [],
              };
        case 'request_confirmation_token':
          return { token: `token-${++token}`, expires_in_secs: 60 };
        case 'apply_migration':
          if (!args.allowOutOfOrder) return refusal('out_of_order');
          if (!args.force) return refusal('partially_applied');
          return { ...refusal(null), success: true, error: null, overridable: false };
        case 'set_connection_cli_migrations':
          return { success: true };
        case 'get_safety_policy':
          return { success: false };
        default:
          return null;
      }
    },
  };
});

const url = query =>
  new URL(
    `/scripts/fixtures/migrations/index.html?${query}`,
    process.env.QOREDB_UI_BASE_URL ?? 'http://127.0.0.1:1430'
  ).href;
const calls = command =>
  page.evaluate(
    name => window.__calls.filter(call => call.command === name).map(call => call.args),
    command
  );
const screenshots = process.env.QOREDB_SCREENSHOT_DIR;
if (screenshots) await mkdir(screenshots, { recursive: true });
const shoot = async name => {
  if (screenshots) await page.screenshot({ path: `${screenshots}/${name}.png` });
};
const pass = label => console.log(`PASS ${label}`);

try {
  await page.goto(url('lang=en'));
  const schema = page.getByRole('combobox', { name: 'Target schema' });
  await schema.filter({ hasText: 'public' }).waitFor();
  assert.equal((await calls('get_migration_status')).at(-1).schema, null);
  pass('the default schema is the one the database reports');

  await schema.click();
  await page.getByRole('option', { name: 'billing' }).click();
  await page.getByText('0009 gone').waitFor();
  assert.equal((await calls('get_migration_status')).at(-1).schema, 'billing');
  await shoot('migrations-orphans');
  pass('choosing a schema reloads the status and lists orphans');

  await page.getByRole('button', { name: 'Apply', exact: true }).first().click();
  const dialog = page.getByRole('dialog').or(page.getByRole('alertdialog'));
  await dialog.getByRole('button', { name: 'Apply', exact: true }).click();
  await dialog.getByText('does not come next in version order').waitFor();
  await shoot('migrations-out-of-order');
  await dialog.getByRole('button', { name: 'Force' }).click();
  await dialog.getByText('refused: partially_applied').waitFor();
  await dialog.getByRole('button', { name: 'Force' }).click();
  await dialog.waitFor({ state: 'detached' });
  await page.waitForFunction(
    () => window.__calls.filter(call => call.command === 'apply_migration').length === 3
  );
  const attempts = await calls('apply_migration');
  assert.deepEqual(
    attempts.map(({ schema, force, allowOutOfOrder }) => ({ schema, force, allowOutOfOrder })),
    [
      { schema: 'billing', force: false, allowOutOfOrder: false },
      { schema: 'billing', force: false, allowOutOfOrder: true },
      { schema: 'billing', force: true, allowOutOfOrder: true },
    ]
  );
  assert.equal(new Set(attempts.map(attempt => attempt.confirmationToken)).size, 3);
  pass('each refusal is accepted on its own, with a fresh confirmation');

  await page.goto(url('lang=en&view=settings'));
  const toggle = page.getByRole('switch', { name: 'Allow command-line migrations: shop' });
  assert.equal(await toggle.getAttribute('aria-checked'), 'false');
  assert.equal(await page.getByRole('switch', { name: /migrations: cache/ }).count(), 0);
  await toggle.click();
  await page.waitForFunction(() =>
    window.__calls.some(call => call.command === 'set_connection_cli_migrations')
  );
  assert.deepEqual((await calls('set_connection_cli_migrations'))[0], {
    projectId: 'fixture',
    connectionId: 'shop',
    allowed: true,
  });
  assert.equal((await calls('set_connection_exposed')).length, 0);
  await shoot('migrations-cli-switch');
  pass('command-line migrations have their own switch, off by default');

  assert.deepEqual(errors, []);
} catch (error) {
  console.error(errors.join('\n'));
  throw error;
} finally {
  await browser.close();
}
