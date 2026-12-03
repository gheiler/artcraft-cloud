// My files: drag and drop (files and folders), folder picker, upload progress and cancel,
// multi-select with bulk star / move / delete / download, and folder zip downloads.
//
// Needs: artcraftCloud at BASE (an empty user's drive), USER/PASS, and FIXTURES: a directory with
// tree/ (a.txt, sub/b.txt, sub/deep/c.bin, empty/), big.bin (tens of MB), one.txt and two.txt.
const puppeteer = require('puppeteer-core');
const fs = require('fs');
const path = require('path');
const sleep = ms => new Promise(r => setTimeout(r, ms));
const BASE = process.env.BASE || 'http://127.0.0.1:8097';
const OUT = process.env.OUT || '/workspace/artcraft-cloud-shots/files';
const USER = process.env.E2E_USER || 'admin';
const PASS = process.env.E2E_PASS || 'admin-pass-12345';
const FX = process.env.FIXTURES;
if (!FX) { console.error('Set FIXTURES to a directory with tree/, big.bin, one.txt and two.txt'); process.exit(2); }
const fails = [];
const check = (ok, what) => { console.log((ok ? 'ok   ' : 'FAIL ') + what); if (!ok) fails.push(what); };

const api = (page, method, url, body) => page.evaluate(async (method, url, body) => {
  const r = await fetch(url, { method, headers: { 'x-requested-with': 'artcraft', 'content-type': 'application/json' }, body: body === undefined ? undefined : JSON.stringify(body) });
  const text = await r.text();
  let json; try { json = JSON.parse(text); } catch { json = text; }
  return { status: r.status, json };
}, method, url, body);

const listing = async (page, dir) => {
  const r = await api(page, 'GET', '/api/files?path=' + encodeURIComponent(dir || ''));
  return r.json;
};
const names = l => (l.entries || []).map(e => e.name).sort();

async function until(fn, timeout = 20000, step = 250) {
  const start = Date.now();
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() - start > timeout) return v;
    await sleep(step);
  }
}

// A real drop through the browser's own drag machinery (files and folders by path).
async function dropPaths(page, client, paths, x = 700, y = 400) {
  const data = { items: [], files: paths, dragOperationsMask: 1 };
  await client.send('Input.dispatchDragEvent', { type: 'dragEnter', x, y, data });
  await client.send('Input.dispatchDragEvent', { type: 'dragOver', x: x + 5, y: y + 5, data });
}
const finishDrop = (client, paths, x = 705, y = 405) =>
  client.send('Input.dispatchDragEvent', { type: 'drop', x, y, data: { items: [], files: paths, dragOperationsMask: 1 } });

(async () => {
  fs.mkdirSync(OUT, { recursive: true });
  const dl = fs.mkdtempSync('/tmp/acc-dl-');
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
  const client = await page.createCDPSession();
  await client.send('Browser.setDownloadBehavior', { behavior: 'allow', downloadPath: dl, eventsEnabled: true });
  await client.send('Page.setInterceptFileChooserDialog', { enabled: false }).catch(() => {});

  await page.goto(BASE + '/', { waitUntil: 'networkidle0' });
  await page.type('input[autocomplete=username]', USER);
  await page.type('input[type=password]', PASS);
  await page.click('button[type=submit]');
  await page.waitForSelector('.sidebar nav');
  await api(page, 'PUT', '/api/preferences', { theme: 'light', language: 'en' });
  await page.goto(BASE + '/files', { waitUntil: 'networkidle0' });
  await page.waitForSelector('.drive');

  const click = (scope, text) => page.evaluate((scope, text) => {
    const b = [...document.querySelectorAll(scope + ' button, ' + scope + ' label')].find(x => x.textContent.trim() === text);
    if (!b) return false;
    b.click();
    return true;
  }, scope, text);
  const labels = () => page.$$eval('.file-table .row .label', els => els.map(e => e.textContent.trim()));
  const selectedCount = () => page.$$eval('.row.selected', els => els.length);
  const tick = name => page.click(`input.row-check[aria-label="Select ${name}"]`);
  const barText = () => page.$eval('.bulk-bar', e => e.textContent).catch(() => '');
  const reloadFiles = async () => { await page.goto(BASE + '/files', { waitUntil: 'networkidle0' }); await page.waitForSelector('.drive'); };
  const sh = cmd => require('child_process').execSync(cmd, { encoding: 'utf8' });

  // ---- 1. drop a folder anywhere on the window
  await dropPaths(page, client, [path.join(FX, 'tree')], 1100, 120);
  check(!!await page.$('.drop-overlay'), 'the drop overlay shows while dragging');
  await page.screenshot({ path: `${OUT}/files-drop-overlay-1440-light.png` });
  await finishDrop(client, [path.join(FX, 'tree')], 1105, 125);
  check(!!await until(async () => names(await listing(page, 'tree/sub/deep')).includes('c.bin')), 'a dropped folder keeps its structure (tree/sub/deep/c.bin)');
  const top = await listing(page, 'tree');
  check(names(top).join() === 'a.txt,empty,sub', 'the folder has a.txt, empty (kept empty) and sub: ' + names(top));
  check(!await page.$('.drop-overlay'), 'the overlay is gone after the drop');
  await page.waitForSelector('.transfers');
  check(/Uploaded 3 files|3 files/.test(await page.$eval('.transfers', e => e.textContent)), 'the transfers panel reports the upload');
  await sleep(300);
  await page.screenshot({ path: `${OUT}/files-transfers-done-1440-light.png` });

  // ---- 2. drop two plain files on the sidebar (not on the table)
  const two = [path.join(FX, 'one.txt'), path.join(FX, 'two.txt')];
  await dropPaths(page, client, two, 100, 500);
  await finishDrop(client, two, 105, 505);
  check(!!await until(async () => names(await listing(page, '')).includes('two.txt')), 'files dropped on the sidebar upload to the open folder');
  // the same names again are renamed rather than overwritten
  await dropPaths(page, client, two, 100, 500);
  await finishDrop(client, two, 105, 505);
  check(!!await until(async () => names(await listing(page, '')).some(n => /\(1\)/.test(n))), 'a clashing name is renamed: ' + names(await listing(page, '')));

  // ---- 3. the folder picker (a folder chosen in the dialog; webkitRelativePath set the way Chrome does)
  await reloadFiles();
  await page.evaluate(() => {
    const input = document.querySelector('input[webkitdirectory]');
    const dt = new DataTransfer();
    for (const [rel, text] of [['Photos/x.txt', 'x'], ['Photos/trip/y.txt', 'y']]) {
      const f = new File([text], rel.split('/').pop());
      Object.defineProperty(f, 'webkitRelativePath', { value: rel });
      dt.items.add(f);
    }
    input.files = dt.files;
    input.dispatchEvent(new Event('change', { bubbles: true }));
  });
  check(!!await until(async () => names(await listing(page, 'Photos/trip')).includes('y.txt')), 'the Upload folder picker keeps its structure');
  await reloadFiles();

  // ---- 4. upload progress and cancel (the line is slowed down)
  await client.send('Network.enable');
  await client.send('Network.emulateNetworkConditions', { offline: false, latency: 20, downloadThroughput: -1, uploadThroughput: 3 * 1024 * 1024 });
  const big = [path.join(FX, 'big.bin')];
  await dropPaths(page, client, big, 700, 300);
  await finishDrop(client, big, 705, 305);
  await page.waitForSelector('.transfer');
  let pct = await until(async () => {
    const w = await page.$eval('.transfer .progress', e => Number(e.getAttribute('aria-valuenow'))).catch(() => 0);
    return w > 5 ? w : 0;
  }, 15000);
  check(pct > 5 && pct < 100, 'the upload shows progress: ' + pct + '%');
  await page.screenshot({ path: `${OUT}/files-upload-progress-1440-light.png` });
  const running = await page.$eval('.transfers', e => e.textContent);
  check(/big\.bin|MB/.test(running), 'the panel names the file and its sizes: ' + running.slice(0, 120));
  await page.click('.transfer button[aria-label="Cancel"]');
  await sleep(1500);
  check(!names(await listing(page, '')).includes('big.bin'), 'a cancelled upload leaves no file behind');
  check(/Cancelled/.test(await page.$eval('.transfers', e => e.textContent)), 'the panel says Cancelled');
  await client.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await dropPaths(page, client, big, 700, 300);
  await finishDrop(client, big, 705, 305);
  check(!!await until(async () => names(await listing(page, '')).includes('big.bin'), 30000), 'the same upload completes when not cancelled');
  const stat = await listing(page, '');
  check((stat.entries.find(e => e.name === 'big.bin') || {}).size === fs.statSync(path.join(FX, 'big.bin')).size, 'and has the right size');
  await page.click('.transfers button[title="Clear"]').catch(() => {});

  // ---- 5. selection
  await reloadFiles();
  const all = await labels();
  await page.click('th input.row-check');
  check(await selectedCount() === all.length, 'select all ticks every row: ' + all.length);
  check(/selected/.test(await barText()), 'the bulk bar shows: ' + (await barText()).replace(/\s+/g, ' ').slice(0, 80));
  await page.click('.bulk-bar .bulk-clear');
  check(await selectedCount() === 0, 'clear selection');
  await tick('one.txt');
  await page.keyboard.down('Shift');
  await tick('tree');
  await page.keyboard.up('Shift');
  const range = await selectedCount();
  check(range >= 2, 'shift-click ticks a range: ' + range);
  await page.keyboard.press('Escape');
  check(await selectedCount() === 0, 'Escape clears the selection');
  await page.keyboard.down('Control'); await page.keyboard.press('KeyA'); await page.keyboard.up('Control');
  check(await selectedCount() === all.length, 'Ctrl+A selects all');
  await page.keyboard.press('Escape');

  // ---- 6. bulk star, persisted across a reload
  await tick('one.txt'); await tick('Photos');
  await page.screenshot({ path: `${OUT}/files-selection-1440-light.png` });
  await click('.bulk-bar', 'Star');
  check(!!await until(async () => (await page.$$('.row .star-on')).length >= 2, 5000), 'bulk star marks both rows');
  await reloadFiles();
  check((await page.$$('.row .star-on')).length === 2, 'stars survive a reload');

  // ---- 7. download: several items into one zip, a folder as a zip, one file as itself
  await tick('one.txt'); await tick('tree');
  const before = new Set(fs.readdirSync(dl));
  await click('.bulk-bar', 'Download');
  const zipName = await until(() => fs.readdirSync(dl).find(f => !before.has(f) && !f.endsWith('.crdownload') && f.endsWith('.zip')), 20000);
  check(!!zipName, 'a multi-item download arrives as one zip: ' + zipName);
  if (zipName) {
    const list = sh(`unzip -Z1 '${path.join(dl, zipName)}'`).split('\n').filter(Boolean).sort();
    check(list.includes('one.txt') && list.includes('tree/sub/deep/c.bin') && list.includes('tree/empty/'), 'the zip holds the files, the structure and the empty folder: ' + list.join(' '));
    check(sh(`unzip -p '${path.join(dl, zipName)}' tree/sub/deep/c.bin | md5sum`).split(' ')[0] === sh(`md5sum '${path.join(FX, 'tree/sub/deep/c.bin')}'`).split(' ')[0], 'file contents survive the zip');
    check(sh(`unzip -tq '${path.join(dl, zipName)}'`).includes('No errors'), 'unzip -t finds no errors');
  }
  await page.keyboard.press('Escape');
  const before2 = new Set(fs.readdirSync(dl));
  await page.click('button[aria-label="Download Photos"]');
  const photosZip = await until(() => fs.readdirSync(dl).find(f => !before2.has(f) && f === 'Photos.zip'), 20000);
  check(!!photosZip, 'a folder row downloads as <name>.zip');
  const before3 = new Set(fs.readdirSync(dl));
  await page.click('button[aria-label="Download big.bin"]');
  const bigGot = await until(() => fs.readdirSync(dl).find(f => !before3.has(f) && f === 'big.bin' && fs.statSync(path.join(dl, f)).size === fs.statSync(path.join(FX, 'big.bin')).size), 30000);
  check(!!bigGot, 'a single file downloads whole and unchanged');
  await page.screenshot({ path: `${OUT}/files-download-1440-light.png` });

  // ---- 8. bulk move, then bulk delete
  await page.evaluate(() => document.querySelector('.bulk-bar .bulk-clear')?.click());
  await api(page, 'POST', '/api/files/mkdir', { path: 'Archive' });
  await reloadFiles();
  await tick('one.txt'); await tick('two.txt');
  await click('.bulk-bar', 'Move');
  await page.waitForFunction(() => [...document.querySelectorAll('.picker-list .file-name')].some(b => b.textContent.trim() === 'Archive'), { timeout: 8000 });
  await page.evaluate(() => [...document.querySelectorAll('.picker-list .file-name')].find(b => b.textContent.trim() === 'Archive').click());
  await click('body', 'Move here');
  check(!!await until(async () => names(await listing(page, 'Archive')).join().includes('two.txt'), 8000), 'bulk move puts both files in Archive: ' + names(await listing(page, 'Archive')));
  const arch = await listing(page, 'Archive');
  check(!names(await listing(page, '')).includes('two.txt'), 'and takes them out of the folder they were in');
  await tick('Archive'); await tick('tree');
  await click('.bulk-bar', 'Delete');
  await page.waitForSelector('.dialog-body');
  await page.screenshot({ path: `${OUT}/files-bulk-delete-1440-light.png` });
  await click('body', 'Move to trash');
  check(!!await until(async () => !names(await listing(page, '')).includes('tree'), 8000), 'bulk delete trashes the chosen rows');
  const trash = await api(page, 'GET', '/api/trash');
  check(JSON.stringify(trash.json).includes('Archive') && JSON.stringify(trash.json).includes('tree'), 'and they are in the trash');

  // ---- 9. phone, dark
  await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
  await api(page, 'PUT', '/api/preferences', { theme: 'dark', language: 'en' });
  await reloadFiles();
  const toTable = () => page.evaluate(() => document.querySelector('section.files').scrollIntoView());
  await toTable();
  await page.screenshot({ path: `${OUT}/files-list-390-dark.png` });
  await page.click('input.row-check[aria-label^="Select "]');
  await toTable();
  await sleep(300);
  await page.screenshot({ path: `${OUT}/files-selection-390-dark.png` });
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth > innerWidth + 1);
  check(!overflow, 'no sideways scroll on a phone');
  await api(page, 'PUT', '/api/preferences', { theme: 'light', language: 'en' });

  await browser.close();
  console.log('errors', JSON.stringify(errors));
  if (fails.length || errors.length) process.exit(1);
})().catch(e => { console.error(e); process.exit(1); });
