import {expect,test} from '@playwright/test';
import {startFixture} from './fixtures.mjs';

test('a background command releases the turn, exposes both streams, and stops without a model call', async ({page})=>{
  let calls=0;
  const fixture=await startFixture({respond(turn,res) {
    calls++;
    const intoTool=turn.messages.every(message=>message.role!=='tool');
    const delta=intoTool ? {tool_calls:[{index:0,id:'bg',type:'function',function:{name:'bash',arguments:JSON.stringify({command:'printf stdout-ready; printf stderr-ready >&2; sleep 30',run_in_background:true})}}]} : {content:'Parent can continue'};
    res.writeHead(200,{'content-type':'text/event-stream'});
    for (const [d,reason] of [[delta,null],[{},intoTool?'tool_calls':'stop']]) {
      res.write(`data: ${JSON.stringify({id:'fixture',model:'fixture',object:'chat.completion.chunk',choices:[{index:0,delta:d,finish_reason:reason}]})}\n\n`);
    }
    res.end('data: [DONE]\n\n');
  }});
  try {
    await page.goto(fixture.url);
    await expect(page.locator('#transcript')).toContainText('connected');
    const prompt=page.getByRole('textbox',{name:'Message'});
    await prompt.fill('run fixture in background');
    await prompt.press('Enter');
    await expect(page.getByText('Parent can continue',{exact:true})).toBeVisible();
    await page.getByRole('button',{name:'Bash job output'}).click();
    const dialog=page.getByRole('dialog',{name:'Bash job'});
    await expect(dialog.locator('pre')).toHaveText('stdout-ready');
    await dialog.getByRole('button',{name:'Stderr'}).click();
    await expect(dialog.locator('pre')).toHaveText('stderr-ready');
    await dialog.getByRole('button',{name:'Stop job'}).click();
    await expect(dialog.getByRole('status')).toContainText('canceled');
    await expect(page.locator('[data-bash-completion]')).toContainText('canceled');
    await expect(page.locator('[data-bash-completion]')).not.toHaveClass(/failed/);
    await dialog.getByRole('button',{name:'Close',exact:true}).click();
    await expect(page.locator('[data-job-status]')).toHaveText('canceled');
    expect(calls).toBe(2);
  } finally { await fixture.close(); }
});
