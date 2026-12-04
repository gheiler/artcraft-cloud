// Recent, Starred, Trash (with its 30-day window and restore), the storage meter and a WebDAV
// delete, in real Chrome against the real shell.
//
// Needs: artcraftCloud at BASE with an empty drive for USER/PASS (ARTCRAFT_TRASH_DAYS unset).
const puppeteer = require('puppeteer-core');
const fs = require('fs');
const sleep = ms => new Promise(r => setTimeout(r, ms));
const BASE = process.env.BASE || 'http://127.0.0.1:8096';
const OUT = process.env.OUT || '/workspace/artcraft-cloud-shots/files';
const USER = process.env.E2E_USER || 'admin';
const PASS = process.env.E2E_PASS || 'admin-pass-12345';
const fails = [];
const check = (ok, what) => { console.log((ok ? 'ok   ' : 'FAIL ') + what); if (!ok) fails.push(what); };

const api = (page, method, url, body) => page.evaluate(async (method, url, body) => {
  const r = await fetch(url, { method, headers: { 'x-requested-with': 'artcraft', 'content-type': 'application/json' }, body: body === undefined ? undefined : JSON.stringify(body) });
  const text = await r.text();
  let json; try { json = JSON.parse(text); } catch { json = text; }
  return { status: r.status, json };
}, method, url, body);

const upload = (page, dir, name, text) => page.evaluate(async (dir, name, text) => {
  const form = new FormData();
  form.append('file', new File([text], name));
  const r = await fetch('/api/files/upload?parents=1&path=' + encodeURIComponent(dir), { method: 'POST', headers: { 'x-requested-with': 'artcraft' }, body: form });
  return r.status;
}, dir, name, text);

async function until(fn, timeout = 15000, step = 250) {
  const start = Date.now();
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() - start > timeout) return v;
    await sleep(step);
  }
}

(async () => {
  fs.mkdirSync(OUT, { recursive: true });
  const browser = await puppeteer.launch({
    executablePath: process.env.CHROME || '/usr/bin/google-chrome',
    headless: 'new',
    args: ['--no-sandbox', '--use-angle=swiftshader', '--enable-unsafe-swiftshader', '--window-size=1440,900', '--lang=en-US'],
  });
  const page = await browser.newPage();
  await page.setViewport({ width: 1440, height: 900 });
  const errors = [];
  page.on('pageerror', e => errors.push('pageerror ' + e.message.slice(0, 200)));
  page.on('dialog', async d => { errors.push('dialog ' + d.message()); await d.dismiss(); });

  await page.goto(BASE + '/', { waitUntil: 'networkidle0' });
  await page.type('input[autocomplete=username]', USER);
  await page.type('input[type=password]', PASS);
  await page.click('button[type=submit]');
  await page.waitForSelector('.sidebar nav');
  await api(page, 'PUT', '/api/preferences', { theme: 'light', language: 'en' });

  const labels = () => page.$$eval('.file-table .row .label', els => els.map(e => e.textContent.trim()));
  const go = async path => { await page.goto(BASE + path, { waitUntil: 'networkidle0' }); await page.waitForSelector('.sidebar nav'); await sleep(500); };
  const click = (scope, text) => page.evaluate((scope, text) => {
    const b = [...document.querySelectorAll(scope + ' button')].find(x => x.textContent.trim() === text);
    if (!b) return false;
    b.click();
    return true;
  }, scope, text);

  // ---- seed: three files in different folders, a second apart so "recent" has an order
  await upload(page, 'Projects/Q4', 'budget.txt', 'budget');
  await sleep(1100);
  await upload(page, 'Photos', 'beach.txt', 'sand and sea');
  await sleep(1100);
  await upload(page, '', 'todo.txt', 'milk');

  // ---- Recent
  await go('/recent');
  const recent = await labels();
  check(recent.join() === 'todo.txt,beach.txt,budget.txt', 'Recent lists files across folders, newest first: ' + recent);
  const where = await page.$$eval('.row .where', els => els.map(e => e.textContent.trim()));
  check(where.join() === 'My files,Photos,Projects/Q4', 'each row says where it lives: ' + where);
  check(await page.$('.sidebar .nav.active') !== null && /Recent/.test(await page.$eval('.sidebar .nav.active', e => e.textContent)), 'the Recent entry is highlighted');
  await page.screenshot({ path: `${OUT}/library-recent-1440-light.png` });
  await page.evaluate(() => [...document.querySelectorAll('.row .where')].find(b => b.textContent.trim() === 'Photos').click());
  await page.waitForFunction(() => location.pathname === '/files/Photos', { timeout: 5000 });
  check(true, 'a row\'s folder button opens that folder');

  // ---- Starred
  await go('/recent');
  await page.click('button[aria-label="Star beach.txt"]');
  await sleep(600);
  await page.click('button[aria-label="Star budget.txt"]');
  await sleep(600);
  await go('/starred');
  const starred = await labels();
  check(starred.join() === 'beach.txt,budget.txt', 'Starred lists what was starred, from any folder: ' + starred);
  await page.screenshot({ path: `${OUT}/library-starred-1440-light.png` });
  await page.click('button[aria-label="Star beach.txt"]');
  check(!!await until(async () => (await labels()).join() === 'budget.txt', 6000), 'unstarring removes the row from Starred');
  await go('/starred');
  check((await labels()).join() === 'budget.txt', 'and it stays gone after a reload');
  // Stars show up on the same item in its folder.
  await go('/files/Projects/Q4');
  check((await page.$$('.row .star-on')).length === 1, 'the star is there in the item\'s own folder');

  // ---- Storage meter
  await go('/');
  const meter = await page.$eval('.sidebar .storage', e => e.textContent).catch(() => '');
  check(/used/.test(meter) && /free on this server/.test(meter), 'the sidebar shows storage used and free: ' + meter.replace(/\s+/g, ' '));
  check(/12 B|22 B|\d+ B used/.test(meter), 'used counts the files');

  // ---- Trash: delete in the UI, see the window, restore
  await go('/');
  await page.click('input.row-check[aria-label="Select todo.txt"]');
  await click('.bulk-bar', 'Delete');
  await page.waitForSelector('.dialog-body');
  await click('.overlay', 'Move to trash');
  check(!!await until(async () => !(await labels()).includes('todo.txt'), 6000), 'todo.txt left My files');
  await sleep(600);
  const usageTrash = await page.$eval('.sidebar .storage', e => e.textContent);
  check(/in the trash/.test(usageTrash), 'the meter now counts the trash: ' + usageTrash.replace(/\s+/g, ' '));
  await go('/trash');
  const note = await page.$eval('.trash-note', e => e.textContent).catch(() => '');
  check(/30 days/.test(note), 'the trash says how long items stay: ' + note);
  const row = await page.$eval('.trash-table .row', e => e.textContent);
  check(/todo\.txt/.test(row) && /Deleted for good in 30 days/.test(row), 'the row says when it goes: ' + row.replace(/\s+/g, ' ').slice(0, 100));
  await page.screenshot({ path: `${OUT}/library-trash-1440-light.png` });

  // The name is taken again before the restore: it comes back beside it.
  await upload(page, '', 'todo.txt', 'a new list');
  await page.click('button[aria-label="Restore todo.txt"]');
  check(!!await until(async () => (await page.$$('.trash-table .row')).length === 0, 6000), 'restore empties the row');
  const toast = await page.$eval('.toast', e => e.textContent).catch(() => '');
  check(/todo \(1\)\.txt/.test(toast), 'the toast names where it went: ' + toast);
  await go('/');
  check((await labels()).filter(n => n.startsWith('todo')).sort().join() === 'todo (1).txt,todo.txt', 'both files are in My files');

  // ---- WebDAV DELETE goes to the trash
  const auth = 'Basic ' + Buffer.from(`${USER}:${PASS}`).toString('base64');
  const dav = (method, p, body) => fetch(BASE + '/dav' + p, { method, headers: { authorization: auth }, body });
  check((await dav('PUT', '/from-dav.txt', 'dav file')).status === 201, 'WebDAV PUT creates a file');
  check((await dav('DELETE', '/from-dav.txt')).status === 204, 'WebDAV DELETE answers 204');
  await go('/trash');
  check((await page.$$eval('.trash-table .label', els => els.map(e => e.textContent.trim()))).includes('from-dav.txt'), 'it is in the trash (restorable) rather than gone');

  // ---- Delete forever and Empty trash
  await page.click('button[aria-label="Delete from-dav.txt forever"]');
  await page.waitForSelector('.dialog-body');
  await click('.overlay', 'Delete forever');
  check(!!await until(async () => (await page.$$('.trash-table .row')).length === 0, 6000), 'Delete forever removes the row');
  await go('/');
  await page.click('input.row-check[aria-label="Select todo (1).txt"]');
  await click('.bulk-bar', 'Delete');
  await page.waitForSelector('.dialog-body');
  await click('.overlay', 'Move to trash');
  await sleep(800);
  await go('/trash');
  await click('.card', 'Empty trash');
  await page.waitForSelector('.dialog-body');
  await click('.overlay', 'Empty trash');
  check(!!await until(async () => (await page.$$('.trash-table .row')).length === 0 && !!(await page.$('.card .empty')), 6000), 'Empty trash empties it');
  check((await api(page, 'GET', '/api/trash')).json.length === 0, 'and the server agrees');

  // ---- phone, dark
  await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
  await api(page, 'PUT', '/api/preferences', { theme: 'dark', language: 'en' });
  await upload(page, 'Photos', 'beach2.txt', 'more sand');
  await api(page, 'POST', '/api/files/bulk', { op: 'star', paths: ['Photos/beach2.txt', 'Projects/Q4/budget.txt'] });
  await go('/recent');
  await page.screenshot({ path: `${OUT}/library-recent-390-dark.png` });
  await go('/starred');
  await page.screenshot({ path: `${OUT}/library-starred-390-dark.png` });
  await api(page, 'POST', '/api/files/bulk', { op: 'trash', paths: ['Photos/beach2.txt'] });
  await go('/trash');
  await page.screenshot({ path: `${OUT}/library-trash-390-dark.png` });
  check(!await page.evaluate(() => document.documentElement.scrollWidth > innerWidth + 1), 'no sideways scroll on a phone');
  check(await page.$('.storage.inline') !== null, 'the storage line shows under the title on a phone');
  await api(page, 'PUT', '/api/preferences', { theme: 'light', language: 'en' });

  await browser.close();
  console.log('errors', JSON.stringify(errors));
  if (fails.length || errors.length) process.exit(1);
})().catch(e => { console.error(e); process.exit(1); });
