// SPDX-License-Identifier: Apache-2.0

import assert from 'node:assert/strict';

const { chromium } = await import(process.env.QOREDB_PLAYWRIGHT_MODULE ?? 'playwright');
const browser = await chromium.launch({
  headless: true,
  executablePath: process.env.QOREDB_CHROMIUM_EXECUTABLE,
});
const page = await browser.newPage();
page.setDefaultTimeout(5000);
await page.addInitScript(() => {
  window.$RefreshReg$ = () => {};
  window.$RefreshSig$ = () => type => type;
  localStorage.setItem('qoredb_onboarding_completed', 'true');
  window.__acknowledged = 0;
  window.__asked = 0;
  window.__TAURI_INTERNALS__ = {
    transformCallback: () => 1,
    invoke: async command => {
      if (command === 'acknowledge_crash_reports') return ++window.__acknowledged;
      if (command === 'get_pending_crash_reports') {
        window.__asked++;
        return [{ filename: 'a.log', recordedAt: '2026-01-01', kind: 'Native panic', content: 'x' }];
      }
      return null;
    },
  };
});
const url = new URL(
  '/scripts/fixtures/startup-dialogs/index.html?lang=en',
  process.env.QOREDB_UI_BASE_URL ?? 'http://127.0.0.1:1430'
).href;
const news = page.getByRole('dialog', { name: "What's new" });
const notice = page.locator('[data-sonner-toast]');
const close = notice.getByRole('button', { name: /close/i });

try {
  // What the wait prevents: shown together, the notice cannot be closed.
  await page.goto(`${url}&unheld=1`);
  await news.waitFor();
  await notice.waitFor();
  await assert.rejects(close.click({ timeout: 700 }));
  console.log('PASS a notice under a dialog cannot be closed');

  await page.goto(url);
  await news.waitFor();
  await page.waitForFunction(() => window.__asked > 0);
  await page.waitForTimeout(300);
  assert.equal(await notice.count(), 0);
  await page.keyboard.press('Escape');
  await news.waitFor({ state: 'detached' });
  await notice.waitFor();
  assert.equal(await notice.count(), 1);
  await close.click();
  await notice.waitFor({ state: 'detached' });
  assert.equal(await page.evaluate(() => window.__acknowledged), 1);
  console.log('PASS the crash notice waits for the dialog of the new version, then closes');
  console.log('2 startup dialog scenarios passed (Chromium, mocked native IPC).');
} finally {
  await browser.close();
}
