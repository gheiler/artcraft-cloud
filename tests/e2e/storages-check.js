const puppeteer = require('puppeteer-core');
const sleep = ms => new Promise(r => setTimeout(r, ms));
const BASE = 'http://127.0.0.1:8090';
(async () => {
  const browser = await puppeteer.launch({ executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: 'new', args: ['--no-sandbox', '--use-angle=swiftshader', '--window-size=1440,900'] });
  const page = await browser.newPage(); await page.setViewport({ width: 1440, height: 900 });
  await page.goto(BASE + '/', { waitUntil: 'networkidle2' });
  await page.waitForSelector('input[autocomplete=username]', { timeout: 20000 });
  await page.type('input[autocomplete=username]', 'admin'); await page.type('input[type=password]', 'admin-pass-12345');
  await page.click('button[type=submit]');
  await page.waitForFunction(() => document.querySelector(".drive"), { timeout: 30000 });
  // Sign-in cookie for the API.
  const cookie = (await page.cookies()).find(c => c.name.startsWith('artcraft'));
  const auth = { headers: { Cookie: `${cookie.name}=${cookie.value}` } };

  // 1. Test row button on a broken-but-valid S3 storage: an S3 error, never a deserialize error.
  const made = await (await fetch(BASE + '/api/admin/storages', {
    method: 'POST', ...auth, headers: { 'Content-Type': 'application/json', Cookie: `${cookie.name}=${cookie.value}`, 'X-Requested-With': 'artcraft' },
    body: JSON.stringify({ name: 'E2E bucket', endpoint: 'http://127.0.0.1:1', region: 'us-east-1', bucket: 'e2e', prefix: '', access_key_id: 'k', secret_access_key: 's', path_style: true, enabled: true, is_default: false, grants: { everyone: true, users: [] } }),
  })).json();
  console.log('created storage:', JSON.stringify(made).slice(0, 120));

  await page.goto(BASE + '/storages', { waitUntil: 'networkidle2' });
  await page.waitForSelector(".accounts-table .row", { timeout: 20000 }); await sleep(600);
  const rows = await page.$$eval('.accounts-table .row', rs => rs.length);
  for (let i = rows - 1; i >= 0; i--) {
    await page.evaluate(idx => {
      const btns = [...document.querySelectorAll('.accounts-table .row')[idx].querySelectorAll('button')];
      btns.find(b => b.textContent.trim() === 'Testen' || b.textContent.trim() === 'Test').click();
    }, i);
    await sleep(1800);
    console.log(`row ${i} toast:`, await page.evaluate(() => document.querySelector('.toast')?.textContent || '(none)'));
  }

  // 2. Edit form: the fields are the roomy 40px design-system size.
  await page.evaluate(() => {
    const btns = [...document.querySelectorAll('.accounts-table .row')[0].querySelectorAll('button')];
    btns.find(b => b.textContent.trim() === 'Bearbeiten' || b.textContent.trim() === 'Edit').click();
  });
  await sleep(800);
  console.log('edit-form field height:', await page.evaluate(() => {
    const inp = document.querySelector('.storages-form input.field');
    return inp ? getComputedStyle(inp).height : '(no .storages-form)';
  }));
  await page.screenshot({ path: '/tmp/shots/storages-edit.png' });

  // 3. Drive picker: URL carries ?storage=, folders keep it, a reload brings the drive back.
  await page.goto(BASE + '/', { waitUntil: 'networkidle2' }); await sleep(1200);
  const hasPicker = await page.$('.storages-picker');
  if (hasPicker) {
    const options = await page.$$eval('.storages-picker option', os => os.map(o => ({ v: o.value, t: o.textContent })));
    console.log('picker options:', JSON.stringify(options));
    const s3opt = options.find(o => o.t.includes('E2E'));
    await page.select('.storages-picker', s3opt.v);
    await sleep(800);
    console.log('url after pick:', await page.evaluate(() => location.href),
      'select value:', await page.$eval('.storages-picker', el => el.value));
    // Real reload: the drive and the picker must come back on the bucket.
    await page.reload({ waitUntil: 'networkidle2' });
    await sleep(2000);
    console.log('after reload: url =', await page.evaluate(() => location.href),
      'select value =', await page.$eval('.storages-picker', el => el.value).catch(() => '(none)'));
    // Back to home drive through the picker: the URL loses ?storage=.
    await page.select('.storages-picker', options.find(o => o.v !== s3opt.v).v);
    await sleep(800);
    console.log('url after picking home:', await page.evaluate(() => location.href));
    // Pick the bucket again, then Back: the home drive comes back with a clean URL.
    await page.select('.storages-picker', s3opt.v);
    await sleep(800);
    await page.goBack(); await sleep(1000);
    console.log('after Back: url =', await page.evaluate(() => location.href),
      'select =', await page.$eval('.storages-picker', el => el.value).catch(() => '(none)'));
  } else {
    console.log('no picker shown');
  }

  // Cleanup: remove the E2E storage again.
  if (made.id) await fetch(BASE + `/api/admin/storages/${made.id}?confirm=${encodeURIComponent('E2E bucket')}`, { method: 'DELETE', headers: { Cookie: `${cookie.name}=${cookie.value}`, 'X-Requested-With': 'artcraft' } });
  await browser.close();
})().catch(e => { console.error(e); process.exit(1); });
