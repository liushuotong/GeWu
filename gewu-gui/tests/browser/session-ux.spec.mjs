import {expect, test} from '@playwright/test';
import {DatabaseSync} from 'node:sqlite';
import {join} from 'node:path';
import {startFixture} from './fixtures.mjs';

function reply(response, text) {
  response.writeHead(200, {'content-type':'text/event-stream'});
  response.write(`data: ${JSON.stringify({id:'fixture',choices:[{index:0,delta:{role:'assistant',content:text},finish_reason:null}]})}\n\n`);
  response.end(`data: ${JSON.stringify({id:'fixture',choices:[{index:0,delta:{},finish_reason:'stop'}]})}\n\ndata: [DONE]\n\n`);
}

function savedMessages(home) {
  const db = new DatabaseSync(join(home, 'test.db'), {readOnly:true});
  try { return db.prepare('SELECT id,session_id,content,created_at FROM memory_messages ORDER BY id').all(); }
  finally { db.close(); }
}

test('a late title survives a newer turn without replacing the transcript or draft', async ({page}) => {
  let releaseTitle;
  const fixture = await startFixture({
    disabled:true, titleModel:true,
    respond(turn, response) {
      if (turn.model === 'title') return new Promise(resolve => {
        releaseTitle = () => { releaseTitle = undefined; reply(response, '**Session navigation**'); resolve(); };
      });
      reply(response, 'Normal answer');
    },
  });
  try {
    await page.setViewportSize({width:1440,height:900});
    await page.goto(fixture.url);
    await expect(page.locator('#transcript')).toContainText('connected');
    const prompt = page.getByRole('textbox', {name:'Message', exact:true});
    await expect(prompt).toBeEnabled();
    await prompt.fill('Improve my daily conversation navigation');
    await prompt.press('Enter');
    await expect(page.locator('#transcript')).toContainText('Normal answer');
    await expect.poll(() => fixture.requests.filter(turn => turn.model === 'title').length).toBe(1);
    await expect(prompt).toBeEnabled();
    await prompt.fill('Continue with a second request');
    await prompt.press('Enter');
    await expect(page.locator('#transcript .block.assistant')).toHaveCount(2);
    await expect(page.locator('.session-row.active')).not.toHaveClass(/\bbusy\b/);
    await expect(prompt).toBeEnabled();
    await prompt.fill('An unfinished draft must stay here');
    const before = savedMessages(fixture.home);
    const selected = await page.locator('.session-row.active [data-session-tab]').getAttribute('data-session-tab');
    await page.locator('#transcript').evaluate(node => {
      const marker = document.createElement('span'); marker.id='transcript-preservation-marker'; node.append(marker);
    });
    releaseTitle();
    await expect(page.locator('.session-row.active .session-label')).toHaveText('Session navigation');
    await expect(page.locator('#transcript-preservation-marker')).toBeAttached();
    await expect(prompt).toHaveValue('An unfinished draft must stay here');
    await expect(page.locator('.session-row.active [data-session-tab]')).toHaveAttribute('data-session-tab', selected);
    expect(savedMessages(fixture.home)).toEqual(before);
    expect(fixture.requests.filter(turn => turn.model === 'title')).toHaveLength(1);
    await page.screenshot({path:test.info().outputPath('session-ux-1440.png')});
    await page.reload();
    await expect(page.locator('.session-row.active .session-label')).toHaveText('Session navigation');
    expect(savedMessages(fixture.home)).toEqual(before);
    // Main's existing Close deletes the conversation; this port does not change it.
    await page.locator('.session-row.active [data-session-close]').click();
    await expect(page.locator('.session-row.active .session-label')).toHaveText('new');
    expect(savedMessages(fixture.home)).toEqual([]);
    await page.reload();
    await expect(page.locator('.session-row.active .session-label')).toHaveText('new');
    expect(fixture.requests).toHaveLength(3);
  } finally { releaseTitle?.(); await fixture.close(); }
});

test('off keeps prompt labels and never calls the configured title alias', async ({page}) => {
  const fixture = await startFixture({disabled:true, titleModel:'off'});
  try {
    await page.goto(fixture.url);
    await expect(page.locator('#transcript')).toContainText('connected');
    const prompt = page.getByRole('textbox', {name:'Message', exact:true});
    await expect(prompt).toBeEnabled();
    await prompt.fill('Keep the existing prompt label');
    await prompt.press('Enter');
    await expect(page.locator('#transcript')).toContainText('No plugin tool selected.');
    await expect(page.locator('.session-row.active')).not.toHaveClass(/\bbusy\b/);
    await page.reload();
    await expect(page.locator('.session-row.active .session-label')).toHaveText('Keep the existing prompt label');
    expect(fixture.requests.filter(turn => turn.model === 'title')).toHaveLength(0);
  } finally { await fixture.close(); }
});
