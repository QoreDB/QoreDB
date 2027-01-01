// SPDX-License-Identifier: Apache-2.0
//
// Drives the real desktop application: native WebView, Tauri IPC, OS keyring
// and database engines. Nothing is mocked. Linux and Windows go through
// tauri-driver; it has no macOS backend, so there the check is that the app
// starts, stays up and leaves no crash report.
//
// Usage: node scripts/test-desktop-app.mjs <qoredb binary>

import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { isDeepStrictEqual } from 'node:util';

const app = resolve(process.argv[2] ?? 'src-tauri/target/debug/qoredb');
assert.ok(existsSync(app), `No application at ${app}`);

const work = mkdtempSync(join(tmpdir(), 'qoredb-desktop-'));
const shots = process.env.QOREDB_UI_SCREENSHOTS ?? work;
mkdirSync(shots, { recursive: true });
const env = { ...process.env };
let profile;
if (process.platform === 'linux') {
  for (const [name, dir] of [
    ['XDG_CONFIG_HOME', 'config'],
    ['XDG_DATA_HOME', 'data'],
    ['XDG_CACHE_HOME', 'cache'],
  ]) {
    env[name] = join(work, dir);
    mkdirSync(env[name]);
  }
  profile = join(env.XDG_DATA_HOME, 'com.qoredb.app');
} else {
  // These systems resolve the profile directory without asking the environment.
  assert.ok(process.env.CI, 'Outside CI this would write to your own QoreDB profile');
  profile =
    process.platform === 'darwin'
      ? join(homedir(), 'Library/Application Support/com.qoredb.app')
      : join(process.env.LOCALAPPDATA, 'com.qoredb.app');
}
const crashDir = join(profile, 'logs');

const LEFT = 0;
const RIGHT = 2;
const sleep = ms => new Promise(done => setTimeout(done, ms));
const crashReports = () =>
  existsSync(crashDir) ? readdirSync(crashDir).filter(name => name.startsWith('qoredb-crash')) : [];

async function until(describe, probe, timeout = 20_000) {
  const start = Date.now();
  let last;
  for (;;) {
    try {
      const value = await probe();
      if (value) return value;
    } catch (error) {
      last = error;
    }
    if (Date.now() - start > timeout) {
      throw new Error(`Timed out: ${describe}${last ? ` (${last.message})` : ''}`);
    }
    await sleep(150);
  }
}

async function checkStartup() {
  const child = spawn(app, { env, stdio: 'inherit' });
  let exit;
  child.on('exit', (code, signal) => {
    exit = { code, signal };
  });
  await sleep(25_000);
  assert.equal(exit, undefined, `The application stopped: ${JSON.stringify(exit)}`);
  assert.ok(existsSync(crashDir), `The application never opened its log directory ${crashDir}`);
  assert.deepEqual(crashReports(), []);
  await new Promise(done => {
    spawn('screencapture', ['-x', join(shots, 'started.png')]).on('close', done).on('error', done);
  });
  child.kill();
  console.log('PASS the application starts, stays up and reports no crash');
}

const ELEMENT = 'element-6066-11e4-a52e-4f735466cecf';
const endpoint = 'http://127.0.0.1:4444';

async function request(method, path, body) {
  const response = await fetch(endpoint + path, {
    method,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const { value } = await response.json();
  if (value?.error) throw new Error(`${path.split('/').pop()}: ${value.message}`);
  return value;
}

async function launch() {
  const { sessionId } = await request('POST', '/session', {
    capabilities: { alwaysMatch: { 'tauri:options': { application: app } } },
  });
  const path = `/session/${sessionId}`;
  await request('POST', `${path}/timeouts`, { script: 60_000 });
  const find = async xpath =>
    (await request('POST', `${path}/element`, { using: 'xpath', value: xpath }))[ELEMENT];
  const wait = xpath => until(xpath, () => find(xpath));
  const run = (fn, ...args) =>
    request('POST', `${path}/execute/sync`, {
      script: `return (${fn}).apply(null, arguments)`,
      args,
    });
  const ipc = async (command, args = {}) => {
    const outcome = await request('POST', `${path}/execute/async`, {
      script: `const [command, args, done] = arguments;
        const tauri = window.__TAURI_INTERNALS__;
        const channel = { execute_query: 'onStream', create_branch: 'onProgress' }[command];
        if (channel) args[channel] = '__CHANNEL__:' + tauri.transformCallback(() => {});
        tauri.invoke(command, args).then(ok => done({ ok }), error => done({ failure: String(error) }));`,
      args: [command, args],
    });
    if (outcome.failure !== undefined) throw new Error(`${command}: ${outcome.failure}`);
    if (outcome.ok?.success === false) throw new Error(`${command}: ${outcome.ok.error}`);
    return outcome.ok;
  };
  await until('the interface', () => run(() => document.body.innerText.includes('QoreDB')));
  return {
    run,
    ipc,
    wait,
    text: () => run(() => document.body.innerText),
    reload: () => request('POST', `${path}/refresh`, {}),
    click: async xpath => request('POST', `${path}/element/${await wait(xpath)}/click`, {}),
    type: async (xpath, text) =>
      request('POST', `${path}/element/${await wait(xpath)}/value`, { text }),
    press: async (xpath, ...buttons) => {
      const press = buttons.flatMap(button => [
        { type: 'pointerDown', button },
        { type: 'pointerUp', button },
      ]);
      const origin = { [ELEMENT]: await wait(xpath) };
      await request('POST', `${path}/actions`, {
        actions: [
          {
            type: 'pointer',
            id: 'mouse',
            actions: [
              { type: 'pointerMove', duration: 0, origin, x: 0, y: 0 },
              ...press,
            ],
          },
        ],
      });
    },
    screenshot: async name =>
      writeFileSync(
        join(shots, `${name}.png`),
        Buffer.from(await request('GET', `${path}/screenshot`), 'base64')
      ),
    // The way a user leaves: through the window, so the exit is a clean one.
    close: async () => {
      await ipc('plugin:window|close', { label: 'main' }).catch(() => {});
      await sleep(1500);
      await request('DELETE', path).catch(() => {});
    },
  };
}

async function drive() {
  const driver = spawn(process.env.TAURI_DRIVER ?? 'tauri-driver', process.argv.slice(3), {
    env,
    stdio: ['ignore', 'inherit', 'inherit'],
  });
  driver.on('error', error => {
    console.error(`tauri-driver did not start: ${error.message}`);
    process.exit(1);
  });
  let page;
  try {
    await until('tauri-driver', async () => (await fetch(`${endpoint}/status`)).ok);
    page = await launch();
    await page.run(() => {
      localStorage.setItem('qoredb_onboarding_completed', 'true');
      localStorage.setItem('i18nextLng', 'en');
    });

    const files = { sqlite: join(work, 'shop.sqlite'), duckdb: join(work, 'shop.duckdb') };
    for (const [driver, host] of Object.entries(files)) {
      const input = { id: `desktop-${driver}`, name: `Shop ${driver}`, driver, host };
      Object.assign(input, { environment: 'development', read_only: false, port: 0 });
      Object.assign(input, { username: '', password: '', ssl: false, project_id: 'default' });
      if (driver === 'sqlite') writeFileSync(host, '');
      await page.ipc('save_connection', { input });
    }
    const connect = async driver =>
      (
        await page.ipc('connect_saved_connection', {
          projectId: 'default',
          connectionId: `desktop-${driver}`,
        })
      ).session_id;
    const query = async (sessionId, sql) =>
      (await page.ipc('execute_query', { sessionId, query: sql })).result?.rows.map(
        row => row.values
      );

    let session = await connect('sqlite');
    const columns = Array.from({ length: 12 }, (_, i) => `note_${i + 1} text default 'note'`);
    await query(
      session,
      `create table products (id integer primary key, name text not null, ${columns.join(', ')})`
    );
    await query(
      session,
      `insert into products (name) with recursive n(i) as (select 1 union all select i + 1 from n where i < 250) select 'product ' || i from n`
    );
    // https://github.com/QoreDB/QoreDB/issues/88
    assert.deepEqual(await query(session, `select date('2026-03-05', 'end of year')`), [
      ['2026-12-31'],
    ]);
    const duck = await connect('duckdb');
    assert.deepEqual(await query(duck, `select 'duck' || 'db'`), [['duckdb']]);
    console.log('PASS connections are saved and both embedded engines answer');

    await page.reload();
    await page.click(`//*[normalize-space(text())='Shop sqlite']`);
    await page.click(`(//*[normalize-space(text())='shop'])[last()]`);
    await page.click(`(//*[normalize-space(text())='products'])[last()]`);
    const cell = `(//tbody//tr[td])[1]/td[4]`;
    await page.wait(`${cell}//*[normalize-space(text())='product 1']`);
    // First visit only: a guided tour covers the grid.
    await page.click(`//button[normalize-space()='Skip tour']`);
    await sleep(500);
    await page.screenshot('table');
    console.log('PASS a table opens in the grid');

    await page.press(`${cell}/*`, LEFT, LEFT);
    await page.type(`//tbody//textarea`, ' renamed\uE007');
    session = await connect('sqlite');
    const stored = await until('the edited value on disk', async () => {
      const [[name]] = await query(session, 'select name from products where id = 1');
      return name !== 'product 1' && name;
    });
    assert.match(stored, /renamed/);
    console.log('PASS a cell edited in the grid is written to the database');

    const runLedger = last =>
      query(
        session,
        `begin; create table ledger (id integer primary key); insert into ledger values (1); insert into ledger values (${last}); commit;`
      );
    await assert.rejects(runLedger(1), /rolled back/);
    await runLedger(2);
    assert.deepEqual(await query(session, 'select count(*) from ledger'), [[2]]);
    console.log('PASS a script is one transaction, rolled back when it fails');

    // https://github.com/QoreDB/QoreDB/issues/85
    const scroll = action =>
      page.run(action => {
        const grid = [...document.querySelectorAll('div')].find(
          node =>
            node.querySelector(':scope table') &&
            node.scrollWidth > node.clientWidth + 5 &&
            getComputedStyle(node).overflowX !== 'visible'
        );
        if (action === 'move') grid.scrollLeft = 500;
        if (action === 'sort') {
          const view = grid.getBoundingClientRect();
          [...grid.querySelectorAll('th')]
            .find(header => {
              const box = header.getBoundingClientRect();
              return box.left > view.left + 150 && box.right < view.right;
            })
            .querySelector('button')
            .click();
        }
        return grid.scrollLeft;
      }, action);
    const before = await scroll('move');
    assert.ok(before > 0);
    await scroll('sort');
    await sleep(1500);
    assert.equal(await scroll(), before);
    console.log('PASS sorting keeps the horizontal position');

    await query(
      session,
      'create table customers (id integer primary key, email text not null, city text)'
    );
    await query(
      session,
      `insert into customers values (1, 'ada@example.com', 'Paris'), (2, 'alan@example.com', 'Lyon')`
    );
    const originals = await query(session, 'select * from customers order by id');
    const menu = async (item, action) => {
      // A dialog that fades out still covers the interface, and takes the click.
      await until('the end of the dialog', () =>
        page.run(() => !document.querySelector('[data-slot="dialog-overlay"]'))
      );
      // Disabled while the interface reconnects, without a menu.
      await page.press(`//button[not(@disabled)][.//span[normalize-space()='${item}']]`, RIGHT);
      await page.click(`//*[@role='menuitem'][starts-with(normalize-space(), '${action}')]`);
    };
    await menu('Shop sqlite', 'Create a branch');
    await page.click(`//button[normalize-space()='Next']`);
    await page.wait(`//p[starts-with(normalize-space(), 'customers.email')]`);
    await page.screenshot('branch-masks');
    await page.click(`//button[normalize-space()='Create the branch' and not(@disabled)]`);
    await page.wait(`//button[@aria-expanded='true'][.//span[normalize-space()='Shop sqlite-1']]`);

    const [branch] = await page.ipc('list_branches', { projectId: 'default' });
    const inBranch = async sql => {
      const { session_id } = await page.ipc('connect_saved_connection', {
        projectId: 'default',
        connectionId: branch.connection.id,
      });
      const rows = await query(session_id, sql);
      await page.ipc('disconnect', { sessionId: session_id });
      return rows;
    };
    const masked = await inBranch('select * from customers order by id');
    assert.deepEqual(
      masked.map(row => [row[0], row[2]]),
      originals.map(row => [row[0], row[2]])
    );
    masked.forEach((row, rank) => {
      assert.notEqual(row[1], originals[rank][1]);
    });
    await inBranch(`update customers set city = 'Nice' where id = 1`);
    await inBranch('delete from customers where id = 2');
    await inBranch('create table notes (id integer primary key, body text)');
    assert.deepEqual(await query(session, 'select * from customers order by id'), originals);

    await menu('Shop sqlite-1', 'Show changes');
    await page.wait(`//td[contains(., 'Paris') and contains(., 'Nice')]`);
    await page.wait(`//th[@scope='row'][contains(., 'Deleted')]`);
    await page.screenshot('branch-rows');
    await page.click(`//button[@role='tab'][starts-with(normalize-space(), 'Schema')]`);
    await page.wait(`//*[contains(text(), 'notes')]`);
    await page.screenshot('branch-schema');
    await assert.rejects(
      page.ipc('create_branch', {
        projectId: 'default',
        input: { connectionId: 'desktop-duckdb', name: 'second' },
      }),
      /branch_limit_reached/
    );
    await assert.rejects(
      page.ipc('write_branch_return', { projectId: 'default', branchId: branch.id }),
      /branch_pro_required/
    );

    await menu('Shop sqlite-1', 'Reset');
    await page.click(`//button[normalize-space()='Reset…']`);
    await until('the reset', async () =>
      isDeepStrictEqual(await inBranch('select * from customers order by id'), masked)
    );
    await menu('Shop sqlite-1', 'Delete');
    await page.click(`//button[normalize-space()='Delete']`);
    await until(
      'the deletion',
      async () => (await page.ipc('list_branches', { projectId: 'default' })).length === 0
    );
    assert.deepEqual(readdirSync(join(profile, 'branches')), ['.lock']);

    const { id: duckBranch } = await page.ipc('create_branch', {
      projectId: 'default',
      input: { connectionId: 'desktop-duckdb', name: 'duck' },
    });
    await page.ipc('delete_branch', { projectId: 'default', branchId: duckBranch });
    console.log('PASS a branch masks, shows its changes, resets and leaves nothing behind');

    const project = join(work, 'project');
    mkdirSync(project);
    const created = await page.ipc('create_workspace', { projectDir: project, name: 'Shop' });
    const migrations = join(created.workspace.path, 'migrations');
    mkdirSync(migrations, { recursive: true });
    const file = join(migrations, '0001_add_stock.sql');
    const script =
      '-- migrate:up\nCREATE TABLE stock (id integer);\n-- migrate:down\nDROP TABLE stock;\n';
    writeFileSync(file, script);
    const target = { sessionId: session, database: 'main', schema: null };
    const run = { filename: '0001_add_stock.sql', direction: 'up' };
    await page.ipc('apply_migration', { ...target, ...run, force: false, allowOutOfOrder: false });
    assert.deepEqual(await query(session, 'select count(*) from stock'), [[0]]);
    // What a Git checkout on the other system would hold.
    writeFileSync(file, script.replaceAll('\n', '\r\n'));
    const status = await page.ipc('get_migration_status', target);
    assert.deepEqual(
      status.migrations.map(entry => [entry.status, entry.checksum_mismatch]),
      [['applied', false]]
    );
    await page.ipc('switch_to_default_workspace');
    console.log('PASS a migration applies, and other line endings are not an edit');

    await page.close();
    page = await launch();
    assert.ok(existsSync(crashDir), `The application never opened its log directory ${crashDir}`);
    assert.deepEqual(crashReports(), []);
    await page.wait(`//*[normalize-space(text())='Shop duckdb']`);
    session = await connect('sqlite');
    assert.deepEqual(await query(session, 'select name from products where id = 1'), [[stored]]);
    await page.screenshot('restarted');
    console.log('PASS a restart finds the connections and reports no crash');
  } catch (error) {
    await page?.screenshot('failure').catch(() => {});
    console.error((await page?.text().catch(() => ''))?.slice(0, 1500));
    throw error;
  } finally {
    await page?.close();
    driver.kill();
  }
}

await (process.platform === 'darwin' ? checkStartup() : drive());
process.exit(0);
