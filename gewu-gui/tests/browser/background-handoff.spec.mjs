import {expect,test} from '@playwright/test';
import {createServer,connect} from 'node:net';
import {once} from 'node:events';
import {writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {port,startFixture} from './fixtures.mjs';

test('completion during the result-to-observer handoff is reconciled without reload',async({page})=>{
  const fixture=await startFixture();
  const sockets=new Set();
  let released=false,owner,snapshot,gateError,gui;

  async function request(payload) {
    const socket=connect(fixture.tcp,'127.0.0.1');
    sockets.add(socket);
    try {
      await once(socket,'connect');
      socket.write(JSON.stringify(payload)+'\n');
      let data='';
      for await(const chunk of socket) {
        data+=chunk;
        if(data.includes('\n')) return JSON.parse(data.split('\n')[0]);
      }
      throw Error('probe disconnected before reply');
    } finally {socket.destroy();sockets.delete(socket);}
  }

  const proxy=createServer(downstream=>{
    const upstream=connect(fixture.tcp,'127.0.0.1');
    for(const socket of [upstream,downstream]) {
      sockets.add(socket);
      socket.on('error',()=>{});
      socket.on('close',()=>sockets.delete(socket));
    }
    upstream.on('close',()=>downstream.destroy());
    downstream.on('close',()=>upstream.destroy());
    let incoming='',outgoing='',finished=false;
    downstream.on('data',chunk=>{
      incoming+=chunk;
      while(incoming.includes('\n')) {
        const index=incoming.indexOf('\n'),line=incoming.slice(0,index);
        incoming=incoming.slice(index+1);
        const value=JSON.parse(line);
        if(finished&&value.op==='usage'&&!released) {
          released=true;
          (async()=>{
            await writeFile(join(fixture.root,'handoff-release'),'go');
            await expect.poll(async()=>{
              const reply=await request({id:'jobs',op:'list_bash_jobs',session_id:owner});
              return reply.jobs?.[0]?.status;
            }).toBe('succeeded');
          })().catch(error=>{gateError=error;}).finally(()=>upstream.write(line+'\n'));
        } else upstream.write(line+'\n');
      }
    });
    upstream.on('data',chunk=>{
      outgoing+=chunk;
      while(outgoing.includes('\n')) {
        const index=outgoing.indexOf('\n'),line=outgoing.slice(0,index);
        outgoing=outgoing.slice(index+1);
        const value=JSON.parse(line);
        if(value.type==='result') {finished=true;owner=value.session_id;}
        if(value.type==='session_snapshot') snapshot=value;
        downstream.write(line+'\n');
      }
    });
  });
  try {
    proxy.listen(0,'127.0.0.1');
    await once(proxy,'listening');
    const guiPort=await port();
    gui=fixture.start(['gui','--port',String(guiPort),'--server',`tcp://127.0.0.1:${proxy.address().port}`]);
    await expect.poll(async()=>{
      try {return (await fetch(`http://127.0.0.1:${guiPort}/api/config`,{headers:{Host:`gui.gewu.localhost:${guiPort}`}})).status;}
      catch {return 0;}
    }).toBe(200);
    await page.goto(`http://gui.gewu.localhost:${guiPort}`);
    await expect(page.locator('#transcript')).toContainText('connected');
    const prompt=page.getByRole('textbox',{name:'Message'});
    await prompt.fill('call bash {"command":"printf ready; while [ ! -f handoff-release ]; do sleep .01; done","run_in_background":true}');
    await expect(page.getByRole('button',{name:/^Send/})).toBeEnabled();
    await prompt.press('Enter');
    await expect.poll(()=>snapshot?.bash_jobs?.[0]?.status).toBe('succeeded');
    expect(released).toBe(true);
    expect(gateError).toBeUndefined();
    await expect(page.locator('[data-bash-completion]')).toContainText('succeeded');
    await expect(page.locator('[data-job-status]')).toHaveText('succeeded');
    expect(fixture.requests).toHaveLength(2);
  } finally {
    if(gui&&gui.exitCode===null&&gui.signalCode===null) {
      const exited=once(gui,'exit');
      gui.kill('SIGINT');
      const timer=setTimeout(()=>gui.kill('SIGKILL'),6500);
      await exited;clearTimeout(timer);
    }
    for(const socket of sockets) socket.destroy();
    await new Promise(resolve=>proxy.close(resolve));
    await fixture.close();
  }
});
