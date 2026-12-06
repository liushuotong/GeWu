import {expect,test} from '@playwright/test';
import {startFixture} from './fixtures.mjs';

test('closing a session keeps its transcript and reopens its original workspace', async ({page})=>{
  const fixture=await startFixture();
  try {
    await page.goto(fixture.url);
    await expect(page.getByRole('textbox',{name:'Message'})).toBeEnabled();
    await page.locator('[data-session-new-workspace="other"]').click();
    await expect(page.locator('[data-session-workspace-group="other"] .session-row.active')).toHaveCount(1);
    await expect(page.getByRole('textbox',{name:'Message'})).toBeEnabled();
    const prompt=page.getByRole('textbox',{name:'Message'});
    await prompt.fill('Remember this conversation');
    await expect(page.getByRole('button',{name:/^Send/})).toBeEnabled();
    await prompt.press('Enter');
    await expect(page.locator('#transcript')).toContainText('No plugin tool selected.');
    const tabId=await page.locator('[data-session-workspace-group="other"] [data-session-tab]').getAttribute('data-session-tab');
    await page.locator(`[data-session-close="${tabId}"]`).click();
    await expect(page.locator('[data-session-workspace-group="other"] [data-session-tab]')).toHaveCount(0);
    await page.reload();
    await expect(page.getByRole('textbox',{name:'Message'})).toBeEnabled();
    await expect(page.locator('[data-session-workspace-group="other"] [data-session-tab]')).toHaveCount(0);
    await page.locator('[data-session-history]').click();
    const dialog=page.getByRole('dialog',{name:'Session history'});
    await expect(dialog).toBeVisible();
    await dialog.locator('[data-session-reopen]').first().click();
    await expect(dialog).toBeHidden();
    await expect(page.locator('#transcript')).toContainText('Remember this conversation');
    await expect(page.locator('[data-session-workspace-group="other"] .session-row.active')).toHaveCount(1);
    await page.reload();
    await expect(page.locator('#transcript')).toContainText('Remember this conversation');
  } catch (error) {throw new Error(`${error}\n${fixture.log()}`);} finally {await fixture.close();}
});

test('Escape and Close dismiss session history', async ({page})=>{
  const fixture=await startFixture();
  try {
    await page.goto(fixture.url);
    await expect(page.getByRole('textbox',{name:'Message'})).toBeEnabled();
    await page.locator('[data-session-history]').click();
    await expect(page.locator('#session-history')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(page.locator('#session-history')).toBeHidden();
    await page.locator('[data-session-history]').click();
    await page.locator('[data-session-history-close]').click();
    await expect(page.locator('#session-history')).toBeHidden();
  } finally {await fixture.close();}
});

test('reload restores only open views and their active conversation',async({page,context})=>{
  const fixture=await startFixture();
  try {
    await page.goto(fixture.url);
    await expect(page.locator('#transcript')).toContainText('connected');
    for(const prompt of ['Older conversation','Latest conversation']) {
      if(prompt.startsWith('Latest')) {
        await page.getByRole('button',{name:'New session in other',exact:true}).click();
        await expect(page.locator('[data-session-workspace-group="other"] .session-row.active')).toHaveCount(1);
      }
      await expect(page.getByRole('textbox',{name:'Message'})).toBeEnabled();
      await page.getByRole('textbox',{name:'Message'}).fill(prompt);
      await expect(page.getByRole('button',{name:/^Send/})).toBeEnabled();
      await page.getByRole('textbox',{name:'Message'}).press('Enter');
      await expect(page.locator('#transcript')).toContainText(prompt);
      await expect(page.locator('#transcript')).toContainText('No plugin tool selected.');
    }
    await page.locator('[data-session-workspace-group="cwd"] [data-session-tab]').click();
    await expect(page.locator('#transcript')).toContainText('Older conversation');
    await page.reload();
    await expect(page.locator('#transcript')).toContainText('Older conversation');
    await expect(page.locator('[data-session-tab]')).toHaveCount(2);
    const firstVisit=await context.newPage();
    try {
      await firstVisit.goto(fixture.url);
      await expect(firstVisit.locator('#transcript')).toContainText('No plugin tool selected.');
      await expect(firstVisit.locator('[data-session-tab]')).toHaveCount(1);
      await firstVisit.getByRole('button',{name:'Session history',exact:true}).click();
      await expect(firstVisit.locator('[data-session-reopen]')).toHaveCount(2);
      await expect(firstVisit.locator('[data-session-reopen][data-session-open]')).toHaveCount(1);
      await firstVisit.locator('[data-session-reopen]:not([data-session-open])').click();
      await expect(firstVisit.locator('[data-session-tab]')).toHaveCount(2);
      expect(fixture.requests).toHaveLength(2);
    } finally {await firstVisit.close();}
  } finally {await fixture.close();}
});
