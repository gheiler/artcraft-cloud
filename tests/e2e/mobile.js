const puppeteer = require('puppeteer-core');
const sleep = ms => new Promise(r => setTimeout(r, ms));
// Phone layout (390 dark and light, 768) and desktop (1440): no sideways scroll on any page, the drawer
// menu, one overflow menu per file row, icon-only app chips, + New menu, the add-person form.
// Needs a server with the apps installed, as ui-check.js, an admin (ARTCRAFT_ADMIN_PASSWORD) with a
// few files (a folder, a .docx, a .pdf, a .xlsx) and Meeting-notes.docx, and at least one more person.
const BASE = process.env.BASE || 'http://127.0.0.1:8090';
const OUT = process.env.OUT || 'shots';
let fails = 0;
const check = (ok, msg) => { console.log((ok ? 'ok   ' : 'FAIL ') + msg); if (!ok) fails++; };
(async () => {
  require('fs').mkdirSync(OUT, { recursive: true });
  const browser = await puppeteer.launch({ executablePath: '/usr/bin/google-chrome', headless: 'new', args: ['--no-sandbox', '--use-angle=swiftshader', '--enable-unsafe-swiftshader'] });
  const errors = [];
  async function open(width, height, scheme, mobile) {
    const page = await (await browser.createBrowserContext()).newPage();
    await page.setViewport({ width, height, isMobile: mobile, hasTouch: mobile });
    await page.emulateMediaFeatures([{ name: 'prefers-color-scheme', value: scheme }]);
    page.on('response', r => { const u = r.url().replace(BASE, ''); if (r.status() >= 400 && !(r.status() === 401 && u === '/api/me') && !(r.status() === 409 && u === '/api/mail/domains') && !(r.status() === 404 && u === '/api/apps/sidecraft/icon')) errors.push(`HTTP ${r.status()} ${r.request().method()} ${u}`); });
    page.on('console', m => { if (m.type() === 'error' && !m.text().startsWith('Failed to load resource')) errors.push(`${width}: ${m.text()}`); });
    page.on('pageerror', e => errors.push(`${width}: pageerror ${e.message}`));
    page.on('dialog', async d => { errors.push('NATIVE DIALOG ' + d.type()); await d.dismiss(); });
    await page.goto(BASE + '/', { waitUntil: 'networkidle0' });
    await page.waitForSelector('input[autocomplete=username]');
    await page.type('input[autocomplete=username]', 'admin');
    await page.type('input[type=password]', (process.env.ARTCRAFT_ADMIN_PASSWORD || 'admin-pass-12345'));
    await page.click('button[type=submit]');
    await page.waitForSelector('.file-table .row'); await sleep(800);
    return page;
  }
  const overflow = page => page.evaluate(() => ({ sw: document.documentElement.scrollWidth, iw: window.innerWidth,
    wide: [...document.querySelectorAll('body *')].filter(e => { const r = e.getBoundingClientRect(); return r.width > 0 && r.right > window.innerWidth + 1 && getComputedStyle(e).position !== 'fixed' && !e.closest('.sidebar'); }).slice(0, 4).map(e => e.tagName + '.' + e.className) }));
  const goto = async (page, path) => { await page.evaluate(p => { history.pushState(null, '', p); dispatchEvent(new PopStateEvent('popstate')); }, path); await sleep(900); };
  const pages = [['/', 'files'], ['/shared', 'shared'], ['/trash', 'trash'], ['/settings', 'settings'], ['/people', 'people'], ['/mail', 'mail'], ['/admin/apps', 'apps'], ['/admin/updates', 'updates']];
  for (const [w, h, scheme, mobile] of [[390, 844, 'dark', true], [390, 844, 'light', true], [768, 1024, 'light', false], [1440, 900, 'light', false]]) {
    const page = await open(w, h, scheme, mobile);
    console.log(`--- ${w} ${scheme}`);
    for (const [path, name] of pages) {
      await goto(page, path);
      const o = await overflow(page);
      check(o.sw <= o.iw, `${w} ${name}: no horizontal overflow (${o.sw}/${o.iw}) ${o.sw > o.iw ? JSON.stringify(o.wide) : ''}`);
      if (name === 'apps') {
        const iso = await page.evaluate(() => { const t = document.querySelector('.isolation-compare'); if (!t) return null; const r = t.getBoundingClientRect(); return { l: r.left, r: r.right, w: innerWidth }; });
        check(!!iso && iso.l >= 0 && iso.r <= iso.w + 1, `${w} apps: isolation table inside the window ${JSON.stringify(iso)}`);
        if (w === 390 && scheme === 'dark') { await page.evaluate(() => document.querySelector('.isolation-compare').scrollIntoView({ block: 'center' })); await sleep(200); await page.screenshot({ path: `${OUT}/apps-isolation-390-dark.png` }); }
        if (w === 390 && scheme === 'dark') await page.screenshot({ path: `${OUT}/apps-390-dark.png`, fullPage: true });
      }
    }
    await goto(page, '/');
    const bar = await page.evaluate(() => getComputedStyle(document.querySelector('.mobile-bar')).display);
    const isMobile = w <= 768;
    check((bar !== 'none') === isMobile, `${w}: hamburger bar ${isMobile ? 'shown' : 'hidden'}`);
    const side = await page.evaluate(() => { const r = document.querySelector('.sidebar').getBoundingClientRect(); return { left: r.left, w: r.width, vis: getComputedStyle(document.querySelector('.sidebar')).visibility }; });
    if (isMobile) {
      check(side.vis === 'hidden' || side.left + side.w <= 0, `${w}: drawer closed offscreen`);
      const content = await page.evaluate(() => document.querySelector('.content').getBoundingClientRect().width);
      check(content >= w - 1, `${w}: content uses the full width (${content})`);
      // files table: one action button per row
      const acts = await page.evaluate(() => [...document.querySelectorAll('.files-table tbody tr.row:not(.up)')].map(r => r.querySelectorAll('td.row-actions button').length));
      check(acts.length > 0 && acts.every(n => n === 1), `${w}: one overflow button per row ${acts}`);
      const chips = await page.evaluate(() => [...document.querySelectorAll('.chip')].map(c => ({ t: c.title, a: c.getAttribute('aria-label'), vis: c.querySelector('.chip-label') ? c.querySelector('.chip-label').getBoundingClientRect().width : -1, h: c.getBoundingClientRect().height, w: c.getBoundingClientRect().width })));
      console.log('chips', JSON.stringify(chips));
      check(chips.filter(c => c.vis >= 0).every(c => c.vis <= 1 && c.a && c.a === c.t), `${w}: app chips icon-only with label+tooltip`);
      check(!(await page.$('.new-cards')) && !!(await page.$('.new-button')), `${w}: My files has + New and no app cards`);
      await page.click('.new-button'); await page.waitForSelector('.new-menu'); await sleep(300);
      const menu = await page.evaluate(() => { const m = document.querySelector('.new-menu').getBoundingClientRect(); return { l: Math.round(m.left), r: Math.round(m.right), items: [...document.querySelectorAll('.new-menu-item')].map(i => i.textContent.trim()) }; });
      console.log('new menu', JSON.stringify(menu));
      check(menu.l >= 0 && menu.r <= w && menu.items.length > 0 && !menu.items.some(i => i.includes('MailCraft')), `${w}: + New menu fits and lists file apps only`);
      await page.screenshot({ path: `${OUT}/new-menu-${w}-${scheme}.png` });
      await page.click('.menu-scrim'); await sleep(200);
      if (w === 390 && scheme === 'dark') await page.screenshot({ path: `${OUT}/files-390-dark.png` });
      // row menu
      await page.click('.files-table tbody tr.row:not(.up) td.row-actions button');
      await sleep(300);
      const items = await page.$$eval('.row-menu .menu-item', els => els.map(e => e.textContent.trim()));
      console.log('menu', items.join(' | '));
      check(items.length >= 7, `${w}: menu has all actions`);
      const mr = await page.evaluate(() => { const r = document.querySelector('.row-menu').getBoundingClientRect(); return { l: r.left, r: r.right, t: r.top, b: r.bottom, ih: innerHeight }; });
      check(mr.l >= 0 && mr.r <= w && mr.t >= 0 && mr.b <= mr.ih, `${w}: menu inside the window ${JSON.stringify(mr)}`);
      if (w === 390) await page.screenshot({ path: `${OUT}/row-menu-390-${scheme}.png` });
      await page.keyboard.press('Escape'); await sleep(200);
      check(!(await page.$('.row-menu')), `${w}: Escape closes the menu`);
      await page.evaluate(() => [...document.querySelectorAll('.files-table tbody tr.row')].find(r => r.textContent.includes('Meeting-notes')).querySelector('td.row-actions button').click()); await sleep(250);
      const fitems = await page.$$eval('.row-menu .menu-item', els => els.map(e => e.textContent.trim()));
      check(fitems.length === 8 && fitems.includes('Open with…'), `${w}: file menu has 8 actions: ${fitems.join(' | ')}`);
      await page.keyboard.press('Escape'); await sleep(200);
      // menu action works: Rename opens dialog
      await page.click('.files-table tbody tr.row:not(.up) td.row-actions button'); await sleep(200);
      await page.evaluate(() => [...document.querySelectorAll('.row-menu .menu-item')].find(b => b.textContent.includes('Rename')).click());
      await page.waitForSelector('.dialog', { timeout: 3000 }).then(() => check(true, `${w}: Rename from the menu opens the dialog`), () => check(false, `${w}: Rename dialog`));
      await page.keyboard.press('Escape'); await sleep(200);
      // drawer
      await page.click('.mobile-bar .icon-button'); await sleep(400);
      const open = await page.evaluate(() => { const r = document.querySelector('.sidebar').getBoundingClientRect(); return { l: r.left, w: r.width, exp: document.querySelector('.mobile-bar .icon-button').getAttribute('aria-expanded'), label: document.querySelector('.nav-label') && getComputedStyle(document.querySelector('.nav-label')).display }; });
      check(open.l >= 0 && open.exp === 'true' && open.label !== 'none', `${w}: drawer opens with labels ${JSON.stringify(open)}`);
      if (w === 390 && scheme === 'light') await page.screenshot({ path: `${OUT}/drawer-390-light.png` });
      await page.keyboard.press('Escape'); await sleep(400);
      check(await page.evaluate(() => document.querySelector('.mobile-bar .icon-button').getAttribute('aria-expanded')) === 'false', `${w}: Escape closes the drawer`);
      await page.click('.mobile-bar .icon-button'); await sleep(300);
      await page.mouse.click(w - 10, 400); await sleep(400);
      check(await page.evaluate(() => document.querySelector('.mobile-bar .icon-button').getAttribute('aria-expanded')) === 'false', `${w}: scrim click closes the drawer`);
      await page.click('.mobile-bar .icon-button'); await sleep(300);
      await page.evaluate(() => [...document.querySelectorAll('.sidebar .nav')].find(b => b.textContent.includes('People')).click()); await sleep(900);
      check(await page.evaluate(() => !!document.querySelector('.people') && document.querySelector('.mobile-bar .icon-button').getAttribute('aria-expanded') === 'false'), `${w}: choosing People navigates and closes the drawer`);
      // people form, in the dialog opened from the page header
      await page.click('.people .toolbar .button.primary'); await page.waitForSelector('.dialog .person-form'); await sleep(300);
      const form = await page.evaluate(() => [...document.querySelectorAll('.person-form .field')].map(f => { const r = f.getBoundingClientRect(); return { w: Math.round(r.width), h: Math.round(r.height) }; }));
      const cw = await page.evaluate(() => document.querySelector('.person-form').getBoundingClientRect().width);
      console.log('form', JSON.stringify(form), 'form width', cw);
      check(form.length >= 4 && form.every(f => Math.abs(f.w - cw) <= 1 && f.h >= 44), `${w}: add-person fields full width and tall`);
      const labels = await page.evaluate(() => [...document.querySelectorAll('.dialog .person-form .stack > span')].map(l => l.getBoundingClientRect().height > 8));
      check(labels.length >= 4 && labels.every(Boolean), `${w}: add-person labels visible`);
      await page.keyboard.press('Escape'); await sleep(300);
      check(!(await page.$('.dialog')), `${w}: Escape closes the add-person dialog`);
      check(await page.evaluate(() => [...document.querySelectorAll('.accounts-table td.role-cell')].every(c => c.getBoundingClientRect().height > 0)), `${w}: account role shown`);
      if (w === 390) await page.screenshot({ path: `${OUT}/people-390-${scheme}.png`, fullPage: true });
    } else {
      const acts = await page.evaluate(() => [...document.querySelectorAll('.files-table tbody tr.row:not(.up)')].map(r => r.querySelectorAll('td.row-actions button').length));
      check(acts.every(n => n >= 7), `${w}: inline icon actions on desktop ${acts}`);
      check(!(await page.$('.row-menu-wrap')), `${w}: no overflow menu on desktop`);
      if (w === 1440) await page.screenshot({ path: `${OUT}/files-1440-light.png` });
      await goto(page, '/people');
      if (w === 1440) await page.screenshot({ path: `${OUT}/people-1440-light.png` });
      check(!(await page.$('.people .person-form')), `${w}: no inline add-person form on the People page`);
      await page.click('.people .toolbar .button.primary'); await page.waitForSelector('.dialog .person-form'); await sleep(300);
      if (w === 1440) await page.screenshot({ path: `${OUT}/people-add-1440-light.png` });
      const lbl = await page.evaluate(() => [...document.querySelectorAll('.dialog .person-form .stack > span')].every(l => l.getBoundingClientRect().height > 8));
      check(lbl, `${w}: add-person dialog shows its field labels`);
      await page.keyboard.press('Escape'); await sleep(300);
      check(!(await page.$('.dialog')), `${w}: Escape closes the add-person dialog`);
    }
    await page.close();
  }
  // resize across the breakpoint in one page
  const page = await open(1000, 800, 'light', false);
  await page.setViewport({ width: 600, height: 800 }); await sleep(500);
  check(await page.evaluate(() => getComputedStyle(document.querySelector('.mobile-bar')).display !== 'none' && !!document.querySelector('.row-menu-wrap')), 'resize 1000→600 switches to the phone layout live');
  await page.setViewport({ width: 1000, height: 800 }); await sleep(500);
  check(await page.evaluate(() => !document.querySelector('.row-menu-wrap') && document.querySelectorAll('.files-table tbody tr.row:not(.up) td.row-actions button').length > 4), 'resize 600→1000 switches back');
  console.log('errors', JSON.stringify(errors));
  check(errors.length === 0, 'no console errors');
  await browser.close();
  console.log(fails ? `${fails} FAILED` : 'ALL OK');
})();
