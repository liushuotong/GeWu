import {test, expect} from '@playwright/test';
import {readFile} from 'node:fs/promises';

async function mount(page, {restore = false, releases, installed, plugins} = {}) {
  await page.route('http://marketplace.test/**', async route => {
    const path = new URL(route.request().url()).pathname;
    if (path === '/') return route.fulfill({contentType:'text/html', body:'<div id="root"></div>'});
    if (!/^\/[a-z-]+\.mjs$/.test(path)) return route.fulfill({status:404});
    await route.fulfill({contentType:'text/javascript', body:await readFile(new URL(`../../assets${path}`, import.meta.url), 'utf8')});
  });
  await page.goto('http://marketplace.test/');
  await page.evaluate(async options => {
    const {panelHost} = await import('/panels.mjs');
    window.reports = [];
    window.installs = [];
    window.finished = false;
    if (options.restore) localStorage.setItem('gewu.marketplace.install.v1:' + JSON.stringify(['w','s','demo','1.0.0','stable']), JSON.stringify({attemptId:'saved-attempt', startedAt:Date.now()}));
    const host = panelHost(document.getElementById('root'), async (_tab, action) => {
      if (action.action === 'list') return {plugins:options.plugins ?? (window.finished ? [{id:'demo',version:'1.0.0',configured:true,enabled:true}] : []), instances:[]};
      if (action.action === 'marketplace_search') return {repository:'test', installed:options.installed ?? {}, releases:options.releases ?? [{plugin:'demo',releaseId:'demo-1.0.0',version:'1.0.0',channel:'stable'}]};
      if (action.action === 'marketplace_install') return new Promise((resolve,reject) => window.installs.push({args:action,resolve,reject}));
      if (action.action === 'marketplace_install_report') return new Promise((resolve,reject) => window.reports.push({resolve,reject,attemptId:action.attemptId}));
      return {};
    });
    await host.switchTab({id:'a', workspace:'w', session_id:'s'});
  }, {restore, releases, installed, plugins});
  await page.getByRole('button', {name:'Marketplace', exact:true}).click();
}

test('a late running report cannot repaint a successful installation', async ({page}) => {
  await mount(page);
  await page.getByRole('button', {name:'Install', exact:true}).click();
  await page.waitForFunction(() => window.reports.length === 1 && window.installs.length === 1);
  await page.evaluate(() => {window.finished = true; window.installs[0].resolve({runtime:{kind:'bundled'}});});
  await expect(page.locator('.plugin-card-status')).toHaveText('Ready to open');
  await page.evaluate(async () => {window.reports[0].resolve({report:{outcome:'running',stage:'runtime_download',progress:{completedBytes:50,totalBytes:100}}}); await new Promise(resolve => setTimeout(resolve,0));});
  await expect(page.locator('progress')).toBeHidden();
  await expect(page.locator('.plugin-card-status')).toHaveText('Ready to open');
});

test('report polling waits for the previous reply', async ({page}) => {
  await page.clock.install();
  await mount(page);
  await page.getByRole('button', {name:'Install', exact:true}).click();
  await page.clock.runFor(2500);
  expect(await page.evaluate(() => window.reports.length)).toBe(1);
});

test('a restored failure keeps its repair controls and attempt identity', async ({page}) => {
  await mount(page, {restore:true});
  await page.waitForFunction(() => window.reports.length === 1);
  await page.evaluate(() => window.reports[0].resolve({report:{outcome:'failed',stage:'runtime_probe',error:'fixture probe failed'},markdown:'Pinned repair summary',detailsMarkdown:'Pinned repair details'}));
  await expect(page.getByRole('button', {name:'Retry', exact:true})).toBeEnabled();
  await page.getByRole('button', {name:'View details', exact:true}).click();
  await expect(page.getByRole('textbox', {name:'Agent repair information'})).toHaveValue('Pinned repair details');
  expect(await page.evaluate(() => Object.keys(localStorage).filter(key => key.startsWith('gewu.marketplace.install.v1:')).length)).toBe(1);
});

test('completed stages remain visible without download byte counts', async ({page}) => {
  await mount(page);
  await page.getByRole('button', {name:'Install', exact:true}).click();
  await page.waitForFunction(() => window.reports.length === 1);
  await page.evaluate(() => window.reports[0].resolve({report:{outcome:'running',stage:'runtime_probe'}}));
  await expect(page.locator('progress')).toHaveAttribute('value', '92');
  await expect(page.locator('progress')).toHaveAttribute('aria-valuetext', /stage.*not.*time/i);
});

test('an older install response cannot clear a newer retry', async ({page}) => {
  await mount(page);
  await page.getByRole('button', {name:'Install', exact:true}).click();
  await page.waitForFunction(() => window.reports.length === 1);
  await page.evaluate(() => window.reports[0].resolve({report:{outcome:'failed',error:'try again'}}));
  await page.getByRole('button', {name:'Retry', exact:true}).click();
  await page.waitForFunction(() => window.installs.length === 2 && window.reports.length === 2);
  await page.evaluate(async () => {window.installs[0].resolve({runtime:{kind:'bundled'}}); await new Promise(resolve => setTimeout(resolve,0));});
  await expect(page.locator('.plugin-badge')).toHaveText('Installing…');
  expect(await page.evaluate(() => JSON.parse(localStorage.getItem(Object.keys(localStorage).find(key => key.startsWith('gewu.marketplace.install.v1:')))).attemptId === window.reports[1].attemptId)).toBe(true);
});

test('an expired missing report leaves an actionable retry', async ({page}) => {
  await page.clock.install();
  await mount(page, {restore:true});
  await page.clock.runFor(31 * 60 * 1000);
  await page.evaluate(() => window.reports[0].reject(Error('install report not found')));
  await expect(page.getByRole('button', {name:'Retry', exact:true})).toBeEnabled();
  await expect(page.getByRole('button', {name:'View details', exact:true})).toBeVisible();
});

test('a slow runtime download shows live bytes, speed and time left', async ({page}) => {
  await page.clock.install();
  await mount(page);
  await page.getByRole('button', {name:'Install', exact:true}).click();
  await page.waitForFunction(() => window.reports.length === 1);
  await page.evaluate(() => window.reports[0].resolve({report:{outcome:'running', stage:'runtime_download',
    startedAt:new Date(Date.now() - 5000).toISOString(),
    progress:{completedBytes:100 * 1024 * 1024, totalBytes:400 * 1024 * 1024},
    activity:'Downloading torch 30%'}}));
  await expect(page.locator('.plugin-card-status')).toContainText('100 MB / 400 MB');
  await expect(page.locator('.plugin-card-status')).toContainText('Downloading torch 30%');
  await expect(page.locator('.plugin-card-status')).toContainText('5s elapsed');
  await expect(page.locator('progress')).toHaveAttribute('aria-valuetext', /100 MB \/ 400 MB/);

  await page.clock.runFor(1600);
  await page.waitForFunction(() => window.reports.length === 2);
  await page.evaluate(() => window.reports[1].resolve({report:{outcome:'running', stage:'runtime_download',
    startedAt:new Date(Date.now() - 6600).toISOString(),
    progress:{completedBytes:200 * 1024 * 1024, totalBytes:400 * 1024 * 1024}}}));
  await expect(page.locator('.plugin-card-status')).toContainText('200 MB / 400 MB');
  await expect(page.locator('.plugin-card-status')).toContainText('MB/s');
  await expect(page.locator('.plugin-card-status')).toContainText('left');
});

test('a managed runtime install names the phase and its slowest step', async ({page}) => {
  await page.clock.install();
  await mount(page);
  await page.getByRole('button', {name:'Install', exact:true}).click();
  await page.waitForFunction(() => window.reports.length === 1);
  await page.evaluate(() => window.reports[0].resolve({report:{outcome:'running', stage:'runtime_acquisition',
    startedAt:new Date(Date.now() - 90_000).toISOString(), activity:'Downloading torch 61%'}}));
  await expect(page.locator('.plugin-card-status')).toContainText('Installing runtime (micromamba / pip)');
  await expect(page.locator('.plugin-card-status')).toContainText('Downloading torch 61%');
  await expect(page.locator('.plugin-card-status')).toContainText('1m 30s elapsed');
  await expect(page.locator('progress')).toHaveAttribute('aria-valuetext', /micromamba/);
});

test('transfer estimates do not mix phases, restarted offsets or different artifact totals', async ({page}) => {
  await page.clock.install();
  await mount(page);
  await page.getByRole('button', {name:'Install', exact:true}).click();
  const cases = [
    {stage:'package_download', completed:50, total:100, rate:false},
    {stage:'runtime_download', completed:100, total:400, rate:false},
    {stage:'runtime_download', completed:200, total:400, rate:true},
    {stage:'runtime_download', completed:20, total:400, rate:false},
    {stage:'runtime_download', completed:40, total:800, rate:false},
  ];
  for (const [index, fixture] of cases.entries()) {
    if (index) await page.clock.runFor(1600);
    await page.waitForFunction(count => window.reports.length === count, index + 1);
    await page.evaluate(({index, fixture}) => window.reports[index].resolve({report:{outcome:'running',
      stage:fixture.stage, progress:{completedBytes:fixture.completed * 1024 * 1024, totalBytes:fixture.total * 1024 * 1024}}}), {index, fixture});
    await expect(page.locator('.plugin-card-status')).toContainText(`${fixture.completed} MB / ${fixture.total} MB`);
    if (fixture.rate) await expect(page.locator('.plugin-card-status')).toContainText('MB/s');
    else await expect(page.locator('.plugin-card-status')).not.toContainText('MB/s');
  }
});

test('an installed plugin offers the update it can install', async ({page}) => {
  await mount(page, {
    releases: [
      {plugin:'demo', releaseId:'demo-1.0.0', version:'1.0.0', channel:'stable'},
      {plugin:'demo', releaseId:'demo-1.1.0', version:'1.1.0', channel:'stable'},
    ],
    installed: {demo:{state:'installed', activeGeneration:'demo-1.0.0', runtime:{kind:'managed'}}},
    plugins: [{id:'demo', version:'1.0.0', configured:true, enabled:true}],
  });
  await expect(page.locator('.plugin-badge')).toHaveText('Update available · 1.0.0 → 1.1.0');
  const update = page.getByRole('button', {name:'Update to 1.1.0', exact:true});
  await expect(update).toBeVisible();
  await update.click();
  await page.waitForFunction(() => window.installs.length === 1);
  expect(await page.evaluate(() => window.installs[0].args.version)).toBe('1.1.0');
  expect(await page.evaluate(() => window.installs[0].args.runtime)).toBe('auto');
});

test('a newer local generation labels the older catalog action as a downgrade', async ({page}) => {
  await mount(page, {
    installed: {demo:{state:'installed', activeGeneration:'local-build', runtime:{kind:'managed'}}},
    plugins: [{id:'demo', version:'1.1.0', configured:true, enabled:true}],
  });
  await expect(page.locator('.plugin-badge')).toHaveText('Newer locally · 1.1.0');
  const downgrade = page.getByRole('button', {name:'Downgrade to 1.0.0', exact:true});
  await expect(downgrade).toHaveAttribute('title', /Rollback/);
  await downgrade.click();
  await page.waitForFunction(() => window.installs.length === 1);
  expect(await page.evaluate(() => window.installs[0].args.version)).toBe('1.0.0');
});

test('an available update cannot bypass the target Host compatibility blocker', async ({page}) => {
  await mount(page, {
    releases: [{plugin:'demo', releaseId:'demo-1.1.0', version:'1.1.0', channel:'stable',
      installCompatible:false, installBlocker:{message:'GeWu 0.1.7 does not meet this release Host requirement'}}],
    installed: {demo:{state:'installed', activeGeneration:'local-build', runtime:{kind:'managed'}}},
    plugins: [{id:'demo', version:'1.0.0', configured:true, enabled:true}],
  });
  await expect(page.getByRole('button', {name:'Update to 1.1.0', exact:true})).toBeDisabled();
  await expect(page.locator('.plugin-card-status')).toContainText('GeWu 0.1.7');
  expect(await page.evaluate(() => window.installs.length)).toBe(0);
});
