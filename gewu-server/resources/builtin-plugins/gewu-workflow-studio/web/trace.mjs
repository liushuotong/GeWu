const el=(tag,text='',className='')=>{const e=document.createElement(tag);e.textContent=text;e.className=className;return e;};
export function createTrace({workflow,onLocate}){
  const $=id=>document.getElementById(id);
  let runId=null,run=null,graph=null,epoch=0,scope='',attempt=0,cursor=0,rows=[],paused=false,history=false,done=false,earlier=false,legacyBefore=null,legacyLoaded=false;
  let displayed=new Map(),lastSync=null;
  const label=()=>run?.progress?.trace_source==='saved_transcript'?'Saved transcript':paused?`Paused · execution ${run.status==='running'?'continues':'complete'}`:history?'History':done?'Complete':'Live';
  function scopeArgs(){return {...(scope?{activation_id:scope}:{}),...(attempt?{attempt}: {})};}
  function reset(){epoch++;cursor=0;rows=[];done=false;history=false;earlier=false;legacyBefore=null;legacyLoaded=false;displayed.clear();$('trace-list').replaceChildren();$('trace-state').textContent=label();}
  function filters(){
    const items=run?.nodes??[],old=$('trace-scope').value;
    const key=JSON.stringify(items.map(n=>[n.id,n.activation_id,n.attempts?.map(a=>a.number)]));
    if($('trace-scope').dataset.key!==key){
      $('trace-scope').dataset.key=key;$('trace-scope').replaceChildren(new Option('All nodes',''),...items.filter(n=>n.activation_id).map(n=>new Option(n.id,n.activation_id)));
      $('trace-scope').value=old;
    }
    const active=items.find(n=>n.activation_id===scope);
    $('trace-attempt').replaceChildren(new Option(run?.progress?.trace_source==='saved_transcript'?'Latest attempt':'All attempts','0'),...(active?.attempts??[]).map(a=>new Option(`Attempt ${a.number}`,String(a.number))));
    $('trace-attempt').value=String(attempt);$('trace-attempt').disabled=!scope;
  }
  $('trace-scope').onchange=()=>{scope=$('trace-scope').value;attempt=0;reset();filters();};
  $('trace-attempt').onchange=()=>{attempt=Number($('trace-attempt').value);reset();};
  $('trace-pause').onclick=()=>{paused=!paused;$('trace-pause').textContent=paused?'Resume updates':'Pause updates';$('trace-state').textContent=label();};
  $('trace-latest').onclick=()=>{reset();paused=false;$('trace-pause').textContent='Pause updates';};
  $('trace-earlier').onclick=async()=>{
    if(!runId||!rows.length)return;
    const mine=epoch;try{
      if(run.progress.trace_source==='saved_transcript'){
        if(!scope)return;
        const n=run.nodes.find(n=>n.activation_id===scope),a=attempt||n.attempts.at(-1)?.number;
        const page=await workflow({action:'transcript',run_id:runId,activation_id:scope,attempt:a,before:legacyBefore});if(mine!==epoch)return;
        rows=page.items.map(r=>({...r,activation_id:scope,attempt:a,node:n.id,legacy:true}));legacyBefore=page.next_cursor;earlier=legacyBefore!==null;
      }else{
        const page=await workflow({action:'events',run_id:runId,...scopeArgs(),before:rows[0].seq});if(mine!==epoch)return;rows=page.items;earlier=page.has_more;
      }
      history=true;draw();$('trace-list').scrollTop=0;
    }catch(e){if(mine===epoch)$('trace-connectivity').textContent=e.message;}
  };
  function detailButton(title,event,reference){
    const holder=el('div'),button=el('button',title),out=el('pre','','trace-output');out.hidden=true;
    let offset=0,reader=new TextDecoder(),hash=null;
    button.onclick=async()=>{
      const mine=epoch;button.disabled=true;
      try{
        const result=await workflow({action:'read_trace_output',run_id:runId,activation_id:event.activation_id,attempt:event.attempt,reference,cursor:offset});if(mine!==epoch)return;
        if(hash&&hash!==result.sha256)throw Error('Trace identity changed');hash=result.sha256;
        out.hidden=false;out.textContent+=reader.decode(Uint8Array.from(atob(result.content_base64),c=>c.charCodeAt(0)),{stream:result.next_cursor!==null});
        offset=result.next_cursor;button.textContent=offset===null?'Hide details':'Read next chunk';
        if(offset===null){if(result.truncated)out.append('\n[Recorded excerpt: original tool payload exceeded the capture limit.]');button.onclick=()=>{out.hidden=!out.hidden;button.textContent=out.hidden?title:'Hide details';};}
      }catch(e){out.hidden=false;out.textContent=e.message;}finally{button.disabled=false;}
    };holder.append(button,out);return holder;
  }
  function draw(){
    const list=$('trace-list'),scroll=list.scrollTop,follow=list.scrollHeight-list.clientHeight-scroll<60;
    const merged=[],calls=new Map();
    for(const event of rows){
      const d=event.data??{},type=d.type??event.kind;
      if(event.legacy){merged.push({event,type:'saved_message'});continue;}
      if(type==='tool_finish'&&d.invocation_id){const key=JSON.stringify([event.activation_id,event.attempt,d.invocation_id]);if(calls.has(key)){calls.get(key).result=event;continue;}}
      const row={event,type};if(type==='tool_start'&&d.invocation_id)calls.set(JSON.stringify([event.activation_id,event.attempt,d.invocation_id]),row);
      if(['tool_start','tool_finish','tool_progress','content_delta','error','status','retrying','usage','ask_started','ask_finished','attempt_started','accepted','failed','canceled','saved_message'].includes(type))merged.push(row);
    }
    const next=new Map(),nodes=[];
    for(const row of merged){
      const e=row.event,d=e.data??{},r=row.result?.data,key=e.legacy?`m${e.message_id}`:`e${e.seq}`,signature=JSON.stringify(row);
      const cached=displayed.get(key);if(cached?.signature===signature){next.set(key,cached);nodes.push(cached.node);continue;}
      const card=el('li','','trace-row');card.dataset.eventId=key;
      if(d.status==='error'||r?.status==='error'||row.type==='error')card.classList.add('trace-error');
      const title=el('div','','trace-title');title.append(el('strong',d.tool??({'content_delta':'Assistant text','saved_message':e.role==='tool'?`Tool result · ${e.tool??'tool'}`:'Saved assistant message'}[row.type]??row.type.replaceAll('_',' '))));
      title.append(el('span',`${e.node??'Run'} · attempt ${e.attempt}`,'muted'),el('time',e.at_ms?new Date(e.at_ms).toLocaleTimeString():''));card.append(title);
      if(r?.status||d.status)card.append(el('span',r?.status??d.status,'chip'));
      const text=e.legacy?e.text:(d.text??r?.message??d.message);if(text)card.append(el('p',text,'trace-text'));
      if(row.type==='usage')card.append(el('p',`Context ${d.used_tokens??'?'} / ${d.context_limit??'?'} tokens · provider input ${d.provider?.input_tokens??'unknown'}, output ${d.provider?.output_tokens??'unknown'}`,'muted'));
      if(d.reference)card.append(detailButton(row.type==='tool_start'?'Input':'Result',e,d.reference));
      if(r?.reference)card.append(detailButton('Result',row.result,r.reference));
      if(e.legacy&&e.reference)card.append(detailButton('Full saved message',e,e.reference));
      const locate=el('button',`Locate node ${e.node??''}`,'quiet');locate.onclick=()=>onLocate(e.node);card.append(locate);
      next.set(key,{node:card,signature});nodes.push(card);
    }
    if(!nodes.length)nodes.push(el('li',runId?'Waiting for public activity…':'Run a workflow to see agent activity.','empty'));
    list.replaceChildren(...nodes);displayed=next;
    if(follow&&!history)list.scrollTop=list.scrollHeight;else list.scrollTop=scroll;
    $('trace-state').textContent=label();$('trace-earlier').hidden=!earlier;$('trace-latest').hidden=!history;
  }
  async function legacy(mine){
    if(legacyLoaded)return;
    const agents=(run.nodes??[]).filter(n=>n.attempts?.length&&graph.nodes.find(g=>g.id===n.id)?.agent.startsWith('@basic_agent'));
    const selected=scope?agents.filter(n=>n.activation_id===scope):agents;
    // Two histories per tick keep old teams from flooding the bridge.
    const start=scope?0:new Set(rows.map(r=>r.activation_id)).size;
    for(const n of selected.slice(start,start+2)){
      const a=attempt||n.attempts.at(-1).number;
      const page=await workflow({action:'transcript',run_id:runId,activation_id:n.activation_id,attempt:a,limit:50});if(mine!==epoch)return;
      rows.push(...page.items.map(r=>({...r,activation_id:n.activation_id,attempt:a,node:n.id,legacy:true})));legacyBefore=scope?page.next_cursor:null;
      if(!page.items.length)rows.push({activation_id:n.activation_id,attempt:a,node:n.id,legacy:true,message_id:`empty-${n.id}`,role:'assistant',text:'No public messages recorded.'});
    }
    rows.sort((a,b)=>(a.at_ms??0)-(b.at_ms??0));rows=rows.slice(-500);
    legacyLoaded=scope||start+2>=selected.length;earlier=legacyBefore!==null;done=legacyLoaded;
  }
  return {
    open(id,nextRun,nextGraph){runId=id;run=nextRun;graph=nextGraph;scope='';attempt=0;paused=false;lastSync=null;reset();filters();},
    select(id){const a=run?.nodes.find(n=>n.id===id)?.activation_id;if(a&&scope!==a){scope=a;attempt=0;reset();filters();$('trace-scope').value=scope;}},
    async refresh(nextRun){
      const sourceChanged=run?.progress?.trace_source!==nextRun.progress.trace_source;
      run=nextRun;if(sourceChanged)reset();filters();if(!runId||paused||history||done)return;
      const mine=epoch;
      try{
        if(run.progress.trace_source==='saved_transcript')await legacy(mine);
        else for(let i=0;i<2;i++){
          const page=await workflow({action:'events',run_id:runId,...scopeArgs(),after:cursor,limit:100});if(mine!==epoch)return;
          for(const e of page.items){if(e.seq>cursor){rows.push(e);cursor=e.seq;}}
          if(rows.length>500){rows=rows.slice(-500);earlier=true;}
          if(!page.has_more){done=run.status!=='running';break;}
        }
        if(mine!==epoch)return;lastSync=new Date().toLocaleTimeString();$('trace-connectivity').textContent=done?'Reached the end of saved activity.':`Last synced ${lastSync}`;draw();
      }catch(e){if(mine===epoch){$('trace-state').textContent='Disconnected';$('trace-connectivity').textContent=`${e.message} · ${lastSync?`last sync ${lastSync}`:'not yet synced'} · reconnecting`;throw e;}}
    },
    clear(){runId=null;run=null;reset();draw();},
  };
}
