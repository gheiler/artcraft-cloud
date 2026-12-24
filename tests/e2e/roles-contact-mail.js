// People: role descriptions (#33); Settings: contact and feedback (#34); Mail: adding a mail
// server after installation (#35). Usage: BASE=http://127.0.0.1:8091 OUT=shots node roles-contact-mail.js
// Needs the super admin (admin / $ARTCRAFT_ADMIN_PASSWORD), an admin (boss, $BOSS_PASS) and a user
// (jonas, $JONAS_PASS), and no mail server connected. Screenshots go to $OUT; "ALL OK" ends a passing run.
const puppeteer = require('puppeteer-core');
const sleep = ms => new Promise(r => setTimeout(r, ms));
const BASE = process.env.BASE || 'http://127.0.0.1:8091';
const OUT = process.env.OUT || 'shots';
let failures = 0;
const check = (name, ok, detail = '') => { console.log((ok ? 'ok   ' : 'FAIL ') + name + (detail ? ' :: ' + detail : '')); if (!ok) failures++; };

async function login(browser, user, pass, width) {
  const context = await browser.createBrowserContext();
  const page = await context.newPage();
  await page.setViewport({ width, height: width < 500 ? 844 : 900 });
  page.on('pageerror', e => check('no page error', false, e.message));
  await page.goto(BASE + '/', { waitUntil: 'networkidle0' });
  await page.waitForSelector('input[autocomplete=username]');
  await page.type('input[autocomplete=username]', user);
  await page.type('input[type=password]', pass);
  await page.click('button[type=submit]');
  await sleep(2500);
  return { page, context };
}
async function go(page, label, width) {
  if (width < 800) {
    const toggle = await page.$('button[aria-label="Open menu"], .menu-toggle');
    if (toggle) { await toggle.click(); await sleep(400); }
  }
  await page.evaluate(l => {
    const b = [...document.querySelectorAll('.nav, nav button, nav a')].find(b => b.textContent.trim() === l);
    if (!b) throw new Error('no nav ' + l);
    b.click();
  }, label);
  await sleep(1500);
}
const noSidewaysScroll = page => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth + 1);

(async () => {
  const browser = await puppeteer.launch({ executablePath: process.env.CHROME || '/usr/bin/google-chrome', headless: 'new', args: ['--no-sandbox', '--use-angle=swiftshader', '--enable-unsafe-swiftshader'] });
  const accounts = [
    ['admin', process.env.ARTCRAFT_ADMIN_PASSWORD || 'admin-pass-12345', 'super'],
    ['boss', process.env.BOSS_PASS || '', 'admin'],
    ['jonas', process.env.JONAS_PASS || '', 'user'],
  ];
  for (const width of [1440, 390]) {
    for (const [user, pass, kind] of accounts) {
      if (!pass) continue;
      const tag = kind + '-' + width;
      const { page, context } = await login(browser, user, pass, width);
      if (kind !== 'user') {
        await go(page, 'People', width);
        const roles = await page.evaluate(() => document.querySelector('.roles-card')?.innerText || '');
        check(tag + ' People shows the role descriptions', /Roles/.test(roles) && /Super admin/.test(roles) && /Admin/.test(roles) && /User/.test(roles), roles.replace(/\s+/g, ' ').slice(0, 120));
        check(tag + ' People has no sideways scroll', await noSidewaysScroll(page));
        await page.screenshot({ path: OUT + '/people-roles-' + tag + '.png', fullPage: true });
      }
      await go(page, 'Settings', width);
      const contact = await page.evaluate(() => {
        const card = document.querySelector('.contact-card');
        return card ? [...card.querySelectorAll('a')].map(a => a.textContent.trim() + ' -> ' + a.href + (a.target === '_blank' ? ' (new tab)' : '')) : null;
      });
      check(tag + ' Settings shows Contact and feedback with 4 links', !!contact && contact.length === 4 && contact.every(l => l.includes('(new tab)')), (contact || []).join(' | '));
      check(tag + ' contact links point at artcraftCloud issues and Buy me a coffee', !!contact && contact.filter(l => l.includes('github.com/gheiler/artcraft-cloud/issues/new')).length === 3 && contact.some(l => l.includes('buymeacoffee.com/gheiler')));
      check(tag + ' Settings has no sideways scroll', await noSidewaysScroll(page));
      await page.evaluate(() => document.querySelector('.contact-card')?.scrollIntoView());
      await page.screenshot({ path: OUT + '/settings-contact-' + tag + '.png', fullPage: true });
      if (kind === 'super') {
        await go(page, 'Mail', width);
        const later = await page.evaluate(() => document.querySelector('.mail-later')?.innerText || '');
        check(tag + ' Mail explains how to add mail later', /Add mail to this server/.test(later) && /ARTCRAFT_MAIL=1/.test(later) && /docker compose --profile mail up -d/.test(later), later.replace(/\s+/g, ' ').slice(0, 120));
        check(tag + ' Mail has no sideways scroll', await noSidewaysScroll(page));
        await page.screenshot({ path: OUT + '/mail-later-' + tag + '.png', fullPage: true });
      }
      await page.close(); await context.close();
    }
  }
  await browser.close();
  console.log(failures ? failures + ' FAILED' : 'ALL OK');
  process.exit(failures ? 1 : 0);
})().catch(e => { console.error(e); process.exit(1); });
