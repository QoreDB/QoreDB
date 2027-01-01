// SPDX-License-Identifier: Apache-2.0

import assert from 'node:assert/strict';

const { chromium } = await import(process.env.QOREDB_PLAYWRIGHT_MODULE ?? 'playwright');
const browser = await chromium.launch({
  headless: true,
  executablePath: process.env.QOREDB_CHROMIUM_EXECUTABLE,
});
const context = await browser.newContext();
const page = await context.newPage();
page.setDefaultTimeout(5000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
await page.clock.install({ time: new Date('2026-01-01T09:00:00Z') });
await page.addInitScript(() => {
  window.$RefreshReg$ = () => {};
  window.$RefreshSig$ = () => type => type;
  if (!new URL(location.href).searchParams.has('kept')) localStorage.clear();
  window.__shortcuts = [];
  window.__calls = [];
  const start = new URL(location.href).searchParams;
  const vault = { password: start.get('password'), locked: start.get('password') !== null };
  window.__vault = vault;
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} };
  window.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main' } },
    transformCallback: () => 1,
    invoke: async (command, args) => {
      if (command.startsWith('plugin:')) return false;
      window.__calls.push(command);
      const refused = { success: false, error: 'Invalid password' };
      switch (command) {
        case 'get_vault_status':
          if (start.has('broken') && !window.__repaired) throw new Error('keychain unavailable');
          return { is_locked: vault.locked, has_master_password: vault.password !== null };
        case 'lock_vault':
          vault.locked = true;
          return { success: true };
        case 'unlock_vault':
          if (args.password !== vault.password) return refused;
          vault.locked = false;
          return { success: true };
        case 'setup_master_password':
          vault.password = args.password;
          return { success: true };
        case 'change_master_password':
          if (args.current !== vault.password) return refused;
          vault.password = args.password;
          return { success: true };
        case 'remove_master_password':
          if (args.password !== vault.password) return refused;
          vault.password = null;
          return { success: true };
      }
      throw new Error('Unexpected IPC: ' + command);
    },
  };
});

const base = new URL(
  '/scripts/fixtures/app-lock/index.html?lang=en',
  process.env.QOREDB_UI_BASE_URL ?? 'http://127.0.0.1:1430'
).href;
const PASSWORD = 'Correct-horse-1';
const locked = page.getByRole('dialog', { name: 'QoreDB is locked' });
const content = page.getByText('Secret rows');
let passed = 0;

async function check(name, query, scenario) {
  await page.goto(base + query);
  await scenario();
  passed++;
  console.log('PASS ' + name);
}
async function unlock(password = PASSWORD) {
  await locked.getByLabel('Password').fill(password);
  await locked.getByRole('button', { name: 'Unlock' }).click();
}
const withPassword = `&password=${PASSWORD}`;

try {
  await check('without a password the application opens as before', '', async () => {
    await content.waitFor();
    assert.equal(await locked.count(), 0);
    await page.evaluate(() => window.__lock());
    assert.equal(await locked.count(), 0);
  });

  await check('an unavailable keychain does not keep the application closed', '&broken=1', async () => {
    await content.waitFor();
    assert.equal(await locked.count(), 0);
  });

  await check('a password that cannot be read keeps the window covered', withPassword, async () => {
    await locked.waitFor();
    await page.goto(`${base}${withPassword}&broken=1&kept=1`);
    const retry = locked.getByRole('button', { name: 'Retry' });
    await retry.click();
    await retry.waitFor();
    assert.equal(await locked.getByLabel('Password').count(), 0);
    assert.equal(await content.count(), 0);
    await page.evaluate(() => {
      window.__repaired = true;
    });
    await retry.click();
    await unlock();
    await content.waitFor();
  });

  await check('nothing is loaded before the first unlock', withPassword, async () => {
    await locked.waitFor();
    assert.equal(await content.count(), 0);
    assert.equal(await page.evaluate(() => window.__mounts), undefined);
    await unlock('wrong');
    await page.getByText('Wrong password.').waitFor();
    assert.equal(await content.count(), 0);
    assert.equal(await locked.getByLabel('Password').inputValue(), '');
    await unlock();
    await content.waitFor();
    assert.equal(await locked.count(), 0);
  });

  await check('locking hides the window, keeps the work and mutes the keyboard', withPassword, async () => {
    await unlock();
    await page.getByLabel('Draft').fill('SELECT 1');
    await page.evaluate(() => window.__openDialog());
    await page.getByLabel('Form field').fill('typed before locking');
    await page.evaluate(() => {
      window.__shortcuts = [];
      return window.__lock();
    });
    await locked.waitFor();
    assert.equal(await content.isVisible(), false);
    assert.equal(await page.getByText('Open form').isVisible(), false);
    assert.equal(await locked.getByLabel('Password').evaluate(e => e === document.activeElement), true);
    await page.keyboard.press('Control+w');
    await page.keyboard.press('Escape');
    for (let i = 0; i < 6; i++) await page.keyboard.press('Tab');
    await page.keyboard.press('x');
    assert.deepEqual(await page.evaluate(() => window.__shortcuts), []);
    await unlock();
    await locked.waitFor({ state: 'detached' });
    assert.equal(await page.getByLabel('Form field').inputValue(), 'typed before locking');
    assert.equal(await page.evaluate(() => window.__mounts), 1);
    await page.keyboard.press('Escape');
    assert.equal(await page.getByLabel('Draft').inputValue(), 'SELECT 1');
  });

  await check('the window locks after the chosen delay, activity starts it over', withPassword, async () => {
    await unlock();
    await page.getByLabel('Lock after inactivity').click();
    await page.getByRole('option', { name: '5 minutes', exact: true }).click();
    await page.clock.runFor('04:30');
    await page.mouse.move(30, 40);
    await page.clock.runFor('04:30');
    assert.equal(await locked.count(), 0);
    await page.clock.runFor('00:40');
    await locked.waitFor();
    assert.equal(await page.evaluate(() => window.__vault.locked), true);
  });

  await check('waking up after a long sleep locks before the first key is taken', withPassword, async () => {
    await unlock();
    await page.getByLabel('Draft').fill('a');
    await page.clock.setSystemTime(new Date('2026-01-01T12:00:00Z'));
    await page.keyboard.press('b');
    await locked.waitFor();
    await unlock();
    await locked.waitFor({ state: 'detached' });
    assert.equal(await page.getByLabel('Draft').inputValue(), 'a');
  });

  await check('a password is set, changed and removed from the settings', '', async () => {
    await page.getByRole('button', { name: 'Set a password' }).click();
    const save = page.getByRole('button', { name: 'Save', exact: true });
    const fresh = page.getByLabel('New password', { exact: true });
    const again = page.getByLabel('Confirm new password');
    await fresh.fill('short');
    await save.click();
    await page.getByText('The password must have at least 12 characters.').waitFor();
    await fresh.fill('onlylettershere');
    await save.click();
    await page.getByText('The password needs at least one digit and one symbol.').waitFor();
    await fresh.fill(PASSWORD);
    await again.fill('something else');
    await save.click();
    await page.getByText('The passwords do not match.').waitFor();
    assert.equal(await page.evaluate(() => window.__vault.password), null);
    await again.fill(PASSWORD);
    await save.click();
    await page.getByRole('button', { name: 'Lock now' }).waitFor();

    await page.getByRole('button', { name: 'Change password' }).click();
    await page.getByLabel('Current password').fill('nope');
    await fresh.fill('Another-horse-2');
    await again.fill('Another-horse-2');
    await save.click();
    await page.getByText('Wrong password.').waitFor();
    await page.getByLabel('Current password').fill(PASSWORD);
    await save.click();
    await page.getByRole('dialog').waitFor({ state: 'detached' });

    await page.getByRole('button', { name: 'Lock now' }).click();
    await unlock();
    await page.getByText('Wrong password.').waitFor();
    await unlock('Another-horse-2');
    await locked.waitFor({ state: 'detached' });

    await page.getByRole('button', { name: 'Remove password' }).click();
    await page.getByLabel('Current password').fill('Another-horse-2');
    await page.getByRole('dialog').getByRole('button', { name: 'Remove password' }).click();
    await page.getByRole('button', { name: 'Set a password' }).waitFor();
  });

  await check('a stored secret asks for the password again', withPassword, async () => {
    await unlock();
    await page.evaluate(() => {
      window.__answer = window.__reauthenticate();
    });
    const confirm = page.getByRole('dialog', { name: 'Confirm your password' });
    await confirm.getByLabel('Password').fill(PASSWORD);
    await confirm.getByRole('button', { name: 'Confirm' }).click();
    assert.equal(await page.evaluate(() => window.__answer), true);
    await page.evaluate(() => {
      window.__answer = window.__reauthenticate();
    });
    await confirm.waitFor();
    await page.keyboard.press('Escape');
    assert.equal(await page.evaluate(() => window.__answer), false);
  });

  if (process.env.QOREDB_UI_SCREENSHOTS) {
    await page.goto(base + withPassword);
    await locked.waitFor();
    await page.screenshot({ path: `${process.env.QOREDB_UI_SCREENSHOTS}/app-lock.png` });
  }
  assert.deepEqual(errors, []);
  console.log(`${passed} app lock scenarios passed (Chromium, mocked native IPC).`);
} finally {
  await browser.close();
}
