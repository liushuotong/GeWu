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
