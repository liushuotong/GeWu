const node=(tag,text='',className='')=>{const e=document.createElement(tag);e.textContent=text;e.className=className;return e;};
const shown=v=>v==null?'Not specified':typeof v==='object'?JSON.stringify(v):String(v);
const duration=ms=>ms==null?'Host default':`${Math.round(ms/1000)}s`;

export function createInspector({workflow,getTarget,getSelected,onTab}){
  const root=document.getElementById('node-details');
  let detail=null,tab='Overview',generation=0;
  const tabs=document.getElementById('inspector-tabs');
  for(const name of ['Overview','Prompt','Inputs','Attempts']){
    const button=node('button',name);button.onclick=()=>{tab=name;draw();onTab(name);};tabs.append(button);
  }
  function block(title,value){const box=node('section','','setting');box.append(node('h3',title),typeof value==='string'?node('p',value):value);return box;}
  function chips(values,empty){const list=node('div','','chips');for(const value of values??[])list.append(node('span',shown(value),'chip'));if(!list.childNodes.length)list.append(node('span',empty,'muted'));return list;}
  function fact(name,value){const row=node('div','','fact');row.append(node('dt',name),node('dd',shown(value)));return row;}
  function draw(){
    generation++;root.replaceChildren();
    for(const b of tabs.children)b.setAttribute('aria-pressed',String(b.textContent===tab));
    if(!detail){root.append(node('p','Select a node to inspect its task and execution.','muted'));return;}
    const s=detail.settings;
    if(tab==='Overview'){
      root.append(node('p',detail.configuration_source==='frozen_run'?'Frozen run · actual execution settings':'Declared revision · resources not frozen','eyebrow'));
      if(detail.purpose){const task=block('Task',detail.purpose);task.classList.add('task-summary');const full=node('button','Full instructions','quiet');full.onclick=()=>{tab='Prompt';draw();onTab(tab);readPrompt('role_prompt');};task.append(full);root.append(task);}
      const facts=node('dl');facts.append(fact('Component',detail.component),fact('Platforms',(detail.platforms??[]).join(', ')));
      if(detail.component.startsWith('@basic_agent'))facts.append(fact('Model',s.model??'Host default at check'),fact('Base',s.base??'build'),fact('Effort',s.effort??'Model default'));
      else facts.append(fact('Script',s.script),fact('Interpreter',s.interpreter),fact('Arguments',Array.isArray(s.args)?s.args.join(' '):s.args??'None'));
      root.append(facts,block('Tools',chips(s.tools,s.tools===null?'Profile defaults · resolved at check':'None configured')),block('Skills',chips(s.skills,'None configured')));
      const policy=node('dl');policy.append(fact('Maximum attempts',detail.policy.max_attempts),fact('Attempt timeout',duration(detail.policy.attempt_timeout_ms)),fact('Total timeout',duration(detail.policy.total_timeout_ms)));
      root.append(block('Delivery policy',policy),node('p','Attempts retry delivery failures. Review loops repeat semantic rounds; attempts and rounds are separate.','muted'));
      if(detail.execution?.activations?.length>1){
        const rounds=node('div','','toolbar compact');
        for(const activation of detail.execution.activations){
          const button=node('button',`Round ${activation.round} · ${activation.status}`);button.dataset.round=String(activation.round);
          button.setAttribute('aria-pressed',String((detail.execution.selected_round??detail.execution.round)===activation.round));
          button.onclick=()=>{const chosen=detail.execution.activations.find(a=>a.round===activation.round);if(!chosen)return;detail.execution={...detail.execution,...chosen,selected_round:activation.round};draw();};
          rounds.append(button);
        }
        root.append(block('Loop rounds',rounds));
      }
      if(detail.execution?.waiting_for?.length)root.append(block('Waiting for',detail.execution.waiting_for.join(', ')));
      if(detail.validation)root.append(block('Validator',`${detail.validation.script} · ${detail.validation.interpreter}`));
      const outputs=node('dl');for(const [name,o] of Object.entries(detail.outputs))outputs.append(fact(name,[o.type,o.path,o.min_bytes?`minimum ${o.min_bytes} bytes`:null].filter(Boolean).join(' · ')));
      root.append(block('Deliverables',outputs));
      const raw=node('details');raw.append(node('summary','Technical configuration'),node('pre',JSON.stringify(detail,null,2)));root.append(raw);
    }else if(tab==='Inputs'){
      root.append(block('Access scope',detail.access_scope.note));
      if(detail.access_scope.work_dir)root.append(node('code',detail.access_scope.work_dir,'path'));
      if(!Object.keys(detail.inputs).length)root.append(node('p','No data inputs bound. Edges alone do not pass output values.','warning'));
      for(const [slot,input] of Object.entries(detail.inputs)){
        const box=block(slot,`← ${input.from}`);
        if(input.origin?.activation_id)box.append(node('p',`Accepted origin · attempt ${input.origin.attempt} · ${input.origin.port}`,'muted'));
        if(input.staged)box.append(node('p','File staged read-only inside this attempt.','muted'));
        if(input.value_preview)box.append(node('pre',input.value_preview));root.append(box);
      }
      if(detail.control_only_predecessors.length)root.append(block('Control-only dependencies',detail.control_only_predecessors.join(', ')));
    }else if(tab==='Attempts')drawAttempts();
    else{
      root.append(node('p','Role instructions, frozen system instructions and the actual submitted attempt are separate.','muted'));
      const controls=node('div','','toolbar compact');
      for(const [label,field] of [['Role prompt','role_prompt'],['System prompt','system_prompt'],['Submitted prompt','submitted_prompt']]){
        const button=node('button',label);button.onclick=()=>readPrompt(field);controls.append(button);
      }
      const pre=node('pre','','prompt');pre.id='prompt-text';root.append(controls,pre);
    }
  }
  function drawAttempts(){
    const execution=detail.execution;
    if(!execution?.attempts?.length){root.append(node('p','No attempts yet.','muted'));return;}
    root.append(node('p',`Execution: ${execution.status}. Delivery acceptance is not a scientific verdict.`,'muted'));
    for(const a of execution.attempts){
      const box=block(`Attempt ${a.number}`,`${a.status} · ${duration((a.ended_ms??Date.now())-a.started_ms)}`);
      if(a.error)box.append(node('p',a.error.message??shown(a.error),'warning'));
      for(const receipt of a.receipts??[]){if(receipt.evidence?.result)box.append(node('pre',JSON.stringify(receipt.evidence.result,null,2)));}
      root.append(box);
    }
  }
  async function readPrompt(field){
    const mine=++generation, target=getTarget(), id=getSelected(),pre=document.getElementById('prompt-text');pre.textContent='Loading…';
    try{
      let cursor=0,content='',hash=null;const decoder=new TextDecoder();
      do{
        const d=await workflow({action:'read_node_text',target,node_id:id,field,...(detail.selected_attempt?.activation_id?detail.selected_attempt:{}),cursor});
        if(mine!==generation)return;
        if(hash&&hash!==d.sha256)throw Error('Prompt identity changed between chunks');hash=d.sha256;
        content+=decoder.decode(Uint8Array.from(atob(d.content_base64),c=>c.charCodeAt(0)),{stream:d.next_cursor!==null});cursor=d.next_cursor;
      }while(cursor!==null);
      pre.textContent=content;
    }catch(e){if(mine===generation)pre.textContent=e.message;}
  }
  return {
    render(next){detail=next;draw();},
    clear(){detail=null;draw();},
    update(execution){if(!detail)return;const changed=JSON.stringify(detail.execution)!==JSON.stringify(execution);detail.execution=execution;if(changed&&tab==='Attempts')draw();},
    setTab(value){if(['Overview','Prompt','Inputs','Attempts'].includes(value)){tab=value;draw();}},
  };
}
