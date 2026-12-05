import {expect,test} from '@playwright/test';
import {writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {startFixture} from './fixtures.mjs';

function respond(command, extra={}) {
  return (turn,res)=>{
    const user=turn.messages.findLastIndex(message=>message.role==='user');
    const asked=JSON.stringify(turn.messages[user]?.content);
    const ran=turn.messages.slice(user+1).some(message=>message.role==='tool');
    const tool=asked.includes('start job')&&!ran;
    const delta=tool ? {tool_calls:[{index:0,id:'job',type:'function',function:{name:'bash',arguments:JSON.stringify({command,run_in_background:true,...extra})}}]} : {content:'Parent is free'};
    res.writeHead(200,{'content-type':'text/event-stream'});
    for (const [d,reason] of [[delta,null],[{},tool?'tool_calls':'stop']]) res.write(`data: ${JSON.stringify({id:'fixture',model:'fixture',object:'chat.completion.chunk',choices:[{index:0,delta:d,finish_reason:reason}]})}\n\n`);
    res.end('data: [DONE]\n\n');
  };
}
async function start(page,fixture) {
  await page.goto(fixture.url);
  await expect(page.locator('#transcript')).toContainText('connected');
  const prompt=page.getByRole('textbox',{name:'Message'});
  await expect(prompt).toBeEnabled();
  await prompt.fill('start job');
  await expect(page.getByRole('button',{name:/^Send/})).toBeEnabled();await prompt.press('Enter');
  await expect(page.getByText('Parent is free',{exact:true})).toBeVisible();
}
const gated='printf before; while [ ! -f release ]; do sleep .02; done; printf after';

test('two read-only observers both see the same completion',async({page,context})=>{
  const fixture=await startFixture({respond:respond(gated)});
  const other=await context.newPage();
  try {
    await start(page,fixture);
    await other.goto(fixture.url);
    await expect(other.getByText('Parent is free',{exact:true})).toBeVisible();
    await writeFile(join(fixture.root,'release'),'go');
    await expect(page.locator('[data-bash-completion]')).toContainText('succeeded');
    await expect(other.locator('[data-bash-completion]')).toContainText('succeeded');
    expect(fixture.requests).toHaveLength(2);
  } finally {await other.close();await fixture.close();}
});

test('completion reaches another open conversation and clicking it opens the original output',async({page})=>{
  const fixture=await startFixture({respond:respond(gated)});
  try {
    await start(page,fixture);
    await page.getByRole('button',{name:'New session in other',exact:true}).click();
    await expect(page.locator('[data-session-workspace-group="other"] .session-row.active')).toHaveCount(1);
    await writeFile(join(fixture.root,'release'),'go');
    const notice=page.locator('[data-bash-completion]');
    await expect(notice).toContainText('succeeded');
    expect(fixture.requests).toHaveLength(2);
    await notice.click();
    await expect(page.getByRole('dialog',{name:'Bash job'}).locator('pre')).toHaveText('beforeafter');
    await expect(page.locator('[data-session-workspace-group="cwd"] .session-row.active')).toHaveCount(1);
    expect(fixture.requests).toHaveLength(2);
  } finally {await fixture.close();}
});

test('completion while disconnected is replayed and reload does not repeat a rendered notice',async({page})=>{
  const fixture=await startFixture({respond:respond(gated)});
  try {
    await start(page,fixture);
    await page.goto('about:blank');
    await writeFile(join(fixture.root,'release'),'go');
    await page.goto(fixture.url);
    await expect(page.locator('[data-bash-completion]')).toContainText('succeeded');
    await page.reload();
    await expect(page.locator('[data-job-status]')).toHaveText('succeeded');
    await expect(page.locator('[data-bash-completion]')).toHaveCount(0);
    expect(fixture.requests).toHaveLength(2);
  } finally {await fixture.close();}
});

test('a closed owner reconciles on reopening and a notification can reopen it again',async({page})=>{
  const fixture=await startFixture({respond:respond(gated)});
  try {
    await start(page,fixture);
    const tab=await page.locator('[data-session-tab]').first().getAttribute('data-session-tab');
    await page.locator(`[data-session-close="${tab}"]`).click();
    await writeFile(join(fixture.root,'release'),'go');
    await page.getByRole('button',{name:'Session history',exact:true}).click();
    await page.locator('[data-session-reopen]').first().click();
    const notice=page.locator('[data-bash-completion]');
    await expect(notice).toContainText('succeeded');
    const reopened=await page.locator('.session-row.active [data-session-tab]').getAttribute('data-session-tab');
    await page.locator(`[data-session-close="${reopened}"]`).click();
    await notice.click();
    await expect(page.getByRole('dialog',{name:'Bash job'}).locator('pre')).toHaveText('beforeafter');
    expect(fixture.requests).toHaveLength(2);
  } finally {await fixture.close();}
});

for (const [status,command,extra] of [['failed','printf failure; exit 7',{}],['timed_out','printf deadline; sleep 60',{timeout:150}]]) {
  test(`${status} completion is visible without another provider call`,async({page})=>{
    const fixture=await startFixture({respond:respond(command,extra)});
    try {
      await start(page,fixture);
      await expect(page.locator('[data-bash-completion]')).toContainText(status);
      await page.locator('[data-bash-completion]').click();
      await expect(page.getByRole('dialog',{name:'Bash job'}).getByRole('status')).toContainText(status);
      expect(fixture.requests).toHaveLength(2);
    } finally {await fixture.close();}
  });
}
