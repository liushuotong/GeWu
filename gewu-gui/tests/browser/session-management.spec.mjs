import {expect, test} from '@playwright/test';
import {DatabaseSync} from 'node:sqlite';
import {join} from 'node:path';
import {once} from 'node:events';
import {startFixture, reply} from './fixtures.mjs';

function saved(home) {
  const db = new DatabaseSync(join(home, 'test.db'), {readOnly:true});
  try { return db.prepare('SELECT session_id,content,created_at FROM memory_messages ORDER BY id').all(); }
  finally { db.close(); }
}

async function ask(page, text) {
  const prompt = page.getByRole('textbox', {name:'Message', exact:true});
  await expect(prompt).toBeEnabled();
  await prompt.fill(text);
  await prompt.press('Enter');
  await expect(page.locator('#transcript')).toContainText('Normal answer');
  await expect(page.locator('.session-row.active')).not.toHaveClass(/\bbusy\b/);
}

async function serverBusy(page, id) {
  const endpoint = await page.evaluate(async () => (await (await fetch('/api/config')).json()).server);
  const socket = new WebSocket(endpoint);
  try {
    await once(socket, 'open', {signal:AbortSignal.timeout(5000)});
    const response = once(socket, 'message', {signal:AbortSignal.timeout(5000)});
    socket.send(JSON.stringify({id:1, op:'usage', session_id:id}));
    const [event] = await response;
    const frame = JSON.parse(event.data);
    expect(frame.type).toBe('usage');
    return frame.busy;
  } finally { socket.close(); }
}

test('Close survives reload without deleting history and reopens the same workspace', async ({page}) => {
  const fixture = await startFixture({disabled:true, titleModel:'off', respond:(_turn,res) => reply(res,'Normal answer')});
  try {
    await page.goto(fixture.url);
    await expect(page.getByRole('textbox', {name:'Message', exact:true})).toBeEnabled();
    await page.locator('[data-session-new-workspace="other"]').click();
    await expect(page.locator('[data-session-workspace-group="other"] .session-row.active')).toHaveCount(1);
    await ask(page, 'Keep this conversation');
    const before = saved(fixture.home);
    await page.locator('.session-row.active [data-session-close]').click();
    await expect(page.locator('[data-session-workspace-group="other"] .session-row')).toHaveCount(0);
    expect(saved(fixture.home)).toEqual(before);
    await page.reload();
    await expect(page.getByRole('textbox', {name:'Message', exact:true})).toBeEnabled();
    await expect(page.locator('[data-session-workspace-group="other"] .session-row')).toHaveCount(0);
    await page.getByRole('button', {name:'Session history', exact:true}).click();
    await page.locator(`[data-session-reopen="${before[0].session_id}"]`).click();
    await expect(page.locator('#transcript')).toContainText('Keep this conversation');
    await expect(page.locator('[data-session-workspace-group="other"] .session-row.active')).toHaveCount(1);
    await page.getByRole('button', {name:'Session history', exact:true}).click();
    await expect(page.getByRole('dialog', {name:'Session history', exact:true})).toBeVisible();
    await expect(page.locator(`[data-session-reopen="${before[0].session_id}"]`)).toHaveCount(0);
    await page.keyboard.press('Escape');
    await page.reload();
    await expect(page.locator('#transcript')).toContainText('Keep this conversation');
    expect(saved(fixture.home)).toEqual(before);
  } finally { await fixture.close(); }
});

test('reload remembers the active view while a new browser tab starts with one recent view', async ({page, context}) => {
  const fixture = await startFixture({disabled:true, titleModel:'off', respond:(_turn,res) => reply(res,'Normal answer')});
  try {
    await page.goto(fixture.url);
    await ask(page, 'First conversation');
    await page.locator('[data-session-new-workspace="other"]').click();
    await expect(page.locator('[data-session-workspace-group="other"] .session-row.active')).toHaveCount(1);
    await ask(page, 'Second conversation');
    await page.locator('[data-session-workspace-group="cwd"] [data-session-tab]').click();
    await expect(page.locator('#transcript')).toContainText('First conversation');
    await page.reload();
    await expect(page.locator('#transcript')).toContainText('First conversation');
    await expect(page.locator('[data-session-tab]')).toHaveCount(2);
    const other = await context.newPage();
    try {
      await other.goto(fixture.url);
      await expect(other.getByRole('textbox', {name:'Message', exact:true})).toBeEnabled();
      await expect(other.locator('[data-session-tab]')).toHaveCount(1);
      await other.getByRole('button', {name:'Session history', exact:true}).click();
      const dialog = other.getByRole('dialog', {name:'Session history', exact:true});
      await expect(dialog).toBeVisible();
      await expect(dialog.locator('[data-session-reopen]')).toHaveCount(1);
      const activeLabel = await other.locator('.session-row.active .session-label').innerText();
      const entry = dialog.locator('[data-session-reopen]');
      await expect(entry.locator('.session-history-workspace')).toHaveText(/^(cwd|other)$/);
      await expect(dialog).not.toContainText(activeLabel);
    } finally { await other.close(); }
  } finally { await fixture.close(); }
});

test('closing an unread restored view still stops its running turn', async ({page}) => {
  let release;
  const fixture = await startFixture({disabled:true, titleModel:'off', respond(turn,res) {
    if (JSON.stringify(turn.messages).includes('Slow pending turn')) {
      return new Promise(resolve => { release = () => { release=undefined; reply(res,'Late answer'); resolve(); }; });
    }
    reply(res,'Normal answer');
  }});
  try {
    await page.goto(fixture.url);
    const prompt = page.getByRole('textbox', {name:'Message', exact:true});
    await expect(prompt).toBeEnabled();
    await prompt.fill('Slow pending turn');
    await prompt.press('Enter');
    await expect.poll(() => Boolean(release)).toBe(true);
    const id = saved(fixture.home)[0].session_id;
    await page.locator('[data-session-new-workspace="other"]').click();
    await expect(page.locator('[data-session-workspace-group="other"] .session-row.active')).toHaveCount(1);
    await ask(page, 'Keep the alternate view');
    await page.reload();
    await expect(prompt).toBeEnabled();
    await expect(page.locator('[data-session-workspace-group="other"] .session-row.active')).toHaveCount(1);
    expect(await serverBusy(page, id)).toBe(true);
    await page.locator('[data-session-workspace-group="cwd"] [data-session-close]').click();
    await expect(page.locator('[data-session-workspace-group="cwd"] .session-row')).toHaveCount(0);
    expect(await serverBusy(page, id)).toBe(false);
    await page.getByRole('button', {name:'Session history', exact:true}).click();
    await page.locator(`[data-session-reopen="${id}"]`).click();
    await expect(page.locator('.session-row.active')).not.toHaveClass(/\bbusy\b/);
  } finally { release?.(); await fixture.close(); }
});

test('header creation, incremental reveal and reclick-to-compact share one group state', async ({page}) => {
  const fixture = await startFixture({disabled:true, titleModel:'off', respond:(_turn,res) => reply(res,'Normal answer')});
  try {
    await page.goto(fixture.url);
    const group = page.locator('[data-session-workspace-group="cwd"]');
    await expect(group.locator('.session-workspace-header [data-session-new-workspace]')).toBeVisible();
    for (let i=0; i<16; i++) {
      if (i) await group.locator('[data-session-new-workspace]').click();
      await expect(group.locator('[data-session-tab]')).toHaveCount(i+1);
      await ask(page, `Conversation ${i}`);
    }
    await expect(group.locator('.session-row:visible')).toHaveCount(5);
    await group.locator('[data-session-more]').click();
    await expect(group.locator('.session-row:visible')).toHaveCount(10);
    await group.locator('[data-session-more]').click();
    await expect(group.locator('.session-row:visible')).toHaveCount(15);
    await group.locator('[data-session-more]').click();
    await expect(group.locator('.session-row:visible')).toHaveCount(16);
    const oldest = group.locator('[data-session-tab]').last();
    await oldest.click();
    await expect(page.locator('#transcript')).toContainText('Conversation 0');
    await group.locator('.session-row.active [data-session-tab]').click();
    await expect(group.locator('.session-row:visible')).toHaveCount(6);
    await expect(group.locator('.session-row.active')).toBeVisible();
    await page.reload();
    await expect(group.locator('.session-row:visible')).toHaveCount(6);
  } finally { await fixture.close(); }
});

async function rename(page, target, name, keyboard = false) {
  if (keyboard) {
    await target.focus();
    await page.keyboard.press('Shift+F10');
  } else await target.click({button:'right'});
  await page.getByRole('menuitem', {name:'Rename', exact:true}).click();
  const dialog = page.getByRole('dialog', {name:/Rename/});
  await dialog.getByRole('textbox', {name:'Name', exact:true}).fill(name);
  await dialog.getByRole('button', {name:'Save', exact:true}).click();
  await expect(dialog).toBeHidden();
}

test('workspace and empty-session names persist without changing identity or adding messages', async ({page}) => {
  const fixture = await startFixture({disabled:true, titleModel:'off'});
  try {
    await page.goto(fixture.url);
    await expect(page.getByRole('textbox', {name:'Message', exact:true})).toBeEnabled();
    const group = page.locator('[data-session-workspace-group="cwd"]');
    const path = await group.locator('[data-session-new-path]').getAttribute('data-session-new-path');
    await rename(page, group.locator('[data-session-workspace-toggle]'), '研究 <workspace> & 🧬', true);
    await expect(group.locator('strong')).toHaveText('研究 <workspace> & 🧬');
    await rename(page, group.locator('.session-row.active [data-session-tab]'), 'Empty <session> 🧬');
    await expect(group.locator('.session-label')).toHaveText('Empty <session> 🧬');
    expect(saved(fixture.home)).toEqual([]);
    await fixture.restart();
    await page.reload();
    await expect(group.locator('strong')).toHaveText('研究 <workspace> & 🧬');
    await expect(group.locator('.session-label')).toHaveText('Empty <session> 🧬');
    expect(await group.locator('[data-session-new-path]').getAttribute('data-session-new-path')).toBe(path);
    expect(saved(fixture.home)).toEqual([]);
  } finally { await fixture.close(); }
});

test('default-model titles do not override manual rename or touch transcript and draft', async ({page}) => {
  let release;
  const fixture = await startFixture({disabled:true, titleModel:null, respond(turn,res) {
    if (turn.messages.some(m => m.role==='system' && String(m.content).startsWith('Name this conversation'))) {
      return new Promise(resolve => { release = () => { release=undefined; reply(res,'Automatic title'); resolve(); }; });
    }
    reply(res,'Normal answer');
  }});
  try {
    await page.goto(fixture.url);
    await ask(page, 'Opening prompt for automatic naming');
    await expect.poll(() => Boolean(release)).toBe(true);
    expect(fixture.requests.map(x => x.model)).toEqual(['fixture','fixture']);
    const before = saved(fixture.home);
    const prompt = page.getByRole('textbox', {name:'Message', exact:true});
    await prompt.fill('Preserve this draft');
    await rename(page, page.locator('.session-row.active [data-session-tab]'), 'My manual title');
    release();
    await expect(page.locator('.session-row.active .session-label')).toHaveText('My manual title');
    await expect(prompt).toHaveValue('Preserve this draft');
    expect(saved(fixture.home)).toEqual(before);
    await page.reload();
    await expect(page.locator('.session-row.active .session-label')).toHaveText('My manual title');
    expect(saved(fixture.home)).toEqual(before);
  } finally { release?.(); await fixture.close(); }
});

test('shared menus support keyboard dismissal and rename validation without losing focus', async ({page}) => {
  const fixture = await startFixture({disabled:true});
  try {
    await page.goto(fixture.url);
    await expect(page.getByRole('textbox', {name:'Message', exact:true})).toBeEnabled();
    const row = page.locator('.session-row.active [data-session-tab]');
    await page.locator('.session-row.active [data-session-menu]').click();
    const menu = page.getByRole('menu', {name:'Session actions', exact:true});
    await expect(menu).toBeVisible();
    await expect(menu.getByRole('menuitem', {name:'Rename', exact:true})).toBeFocused();
    await page.keyboard.press('Enter');
    const dialog = page.getByRole('dialog', {name:'Rename session', exact:true});
    await dialog.getByRole('textbox', {name:'Name', exact:true}).fill('界'.repeat(81));
    await dialog.getByRole('button', {name:'Save', exact:true}).click();
    await expect(dialog.getByRole('alert')).toContainText('1–80');
    await expect(dialog).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(dialog).toBeHidden();
    await expect(row).toBeFocused();
    await row.click({button:'right'});
    await expect(menu).toBeVisible();
    await page.keyboard.press('ArrowDown');
    await expect(menu.getByRole('menuitem', {name:'Close', exact:true})).toBeFocused();
    await page.keyboard.press('Escape');
    await expect(menu).toBeHidden();
    await expect(row).toBeFocused();
  } finally { await fixture.close(); }
});

test('an unavailable default title provider keeps the opening prompt and is not retried', async ({page}) => {
  const fixture = await startFixture({disabled:true, titleModel:null, respond(turn,res) {
    if (turn.messages.some(m => m.role==='system' && String(m.content).startsWith('Name this conversation'))) {
      res.writeHead(400, {'content-type':'application/json'}).end(JSON.stringify({error:{message:'Title unavailable'}}));
    } else reply(res,'Normal answer');
  }});
  try {
    await page.goto(fixture.url);
    await ask(page, 'Keep the opening prompt as fallback');
    await expect.poll(() => fixture.requests.length).toBe(2);
    await ask(page, 'Second request');
    await page.reload();
    await expect(page.locator('.session-row.active .session-label')).toHaveText('Keep the opening prompt as fallback');
    expect(fixture.requests).toHaveLength(3);
  } finally { await fixture.close(); }
});
