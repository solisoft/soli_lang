// Loaded only on the debugger page. The token is sent once, in the first
// WebSocket frame. No credentials, source or variables go to browser storage.
'use strict';
function mountDebugger(settings,{root,refresh,panel,add,button,field,choice,command,note}) {
  if (!settings.enabled) {
    const box=panel('Start a debug server');
    note('Restart Soli with the inspector enabled, then refresh this page.',box);
    command('soli serve . --dev --inspect',box);
    return;
  }
  refresh.hidden=true;
  const login=panel('Attach to this server');
  note('Enter the dev token printed by soli serve --dev --inspect. Only one debugger can attach at a time.',login);
  const fields=add(login,'div',undefined,'dbg-login');
  const secret=field(fields,'Dev token','Paste the token from your terminal');
  secret.type='password';
  const connect=button(fields,'Attach debugger',attach);
  connect.className='wb-primary';
  secret.onkeydown=e=>{if(e.key==='Enter')connect.click();};
  const alert=add(root,'div',undefined,'notice bad');
  alert.hidden=true;
  alert.setAttribute('role','alert');
  const work=add(root,'div',undefined,'wb-stack');
  let socket,seq=0;
  const pending=new Map();
  function fail(error) {
    alert.hidden=false;
    alert.textContent=error.message || String(error);
  }
  function send(command,args={}) {
    return new Promise((resolve,reject)=>{
      if(socket?.readyState!==WebSocket.OPEN) return reject(Error('Debugger disconnected.'));
      socket.send(JSON.stringify({seq:++seq,command,arguments:args}));
      pending.set(seq,{resolve,reject});
    });
  }
  function attach() {
    if (!secret.value) return fail(Error('A dev token is required.'));
    alert.hidden=true;
    const url=new URL('/__soli/debugger/socket',location.href);
    url.protocol=location.protocol==='https:'?'wss:':'ws:';
    socket=new WebSocket(url);
    connect.disabled=secret.disabled=true;
    connect.textContent='Attaching…';
    let stopped,closing=false;
    const deadline=setTimeout(()=>{fail(Error('Inspector unavailable. Check for an attached editor.'));socket.close();},10000);
    socket.onopen=()=>{
      socket.send(JSON.stringify({token:secret.value}));
      secret.value='';
    };
    socket.onmessage=({data})=>{
      const msg=JSON.parse(data);
      if(msg.error) return fail(Error(msg.error));
      if(msg.event==='ready') {
        clearTimeout(deadline);
        login.hidden=true;
        stopped=workspace(msg,()=>{closing=true;socket.close();});
      } else if(msg.event==='stopped') {
        stopped(msg.body).catch(fail);
      } else if(msg.type==='response') {
        const call=pending.get(msg.request_seq);
        pending.delete(msg.request_seq);
        if(msg.success) call?.resolve(msg.body);
        else call?.reject(Error(msg.message));
      }
    };
    socket.onclose=()=>{
      clearTimeout(deadline);
      for(const call of pending.values())call.reject(Error('Debugger disconnected.'));
      pending.clear();
      secret.value='';
      secret.disabled=login.hidden=connect.disabled=false;
      connect.textContent='Attach debugger';
      work.replaceChildren();
      if(!closing && alert.hidden)fail(Error('Connection closed. Check the inspector and reconnect.'));
    };
  }
  window.addEventListener('pagehide',()=>socket?.close());
  function workspace({files,root:folder},detach) {
    const controls=add(work,'div',undefined,'dbg-toolbar');
    const status=add(controls,'span','Running','wb-tag good');
    status.setAttribute('role','status');
    let revision=0,selection=0,sourceVersion=0,active,paused=false,changing=false;
    const points=new Map(), actions=[];
    for(const [cmd,label] of [['pause','Pause'],['continue','Continue'],['next','Step over'],['stepIn','Step in'],['stepOut','Step out']]) {
      const btn=button(controls,label,async()=>{
        const before=revision;
        changing=true;
        update();
        try {
          await send(cmd);
          // A stopped event can legally overtake the response to a step.
          if(before===revision) {
            if(cmd==='pause') status.textContent='Pause requested';
            else running();
          }
        } catch(e) {fail(e);}
        finally {changing=false;update();}
      });
      btn.dataset.debug=cmd;
      actions.push(btn);
    }
    button(controls,'Detach',detach).classList.add('danger');
    const trigger=add(work,'div',undefined,'dbg-trigger');
    const endpoint=field(trigger,'Local GET request','/orders/42');
    const go=button(trigger,'Send GET',async()=>{
      const path=endpoint.value.trim();
      let url;
      try { url=new URL(path,location.origin); } catch { return fail(Error('Invalid URL.')); }
      if(!path.startsWith('/') || path.startsWith('//') || url.origin!==location.origin || url.pathname.startsWith('/__')) {
        return fail(Error('Enter an application path on this server.'));
      }
      go.disabled=true;
      result.textContent='Waiting for the response…';
      alert.hidden=true;
      try {
        const response=await fetch(url,{mode:'same-origin',cache:'no-store',redirect:'manual'});
        result.textContent=response.type==='opaqueredirect'?'Redirect':`HTTP ${response.status} · ${url.pathname}`;
        await response.body?.cancel();
      } catch(e){result.textContent=e.message;}
      finally {go.disabled=false;}
    });
    const result=add(trigger,'small','Or visit a route in another tab.');
    const layout=add(work,'div',undefined,'dbg-layout');
    const editor=panel('Source',layout);
    const select=choice(editor,'Source file',files.map(f=>[f,f]));
    const lines=add(editor,'div',undefined,'dbg-code');
    const sidebar=add(layout,'div',undefined,'wb-stack');
    const stack=panel('Call stack',sidebar);
    const frames=add(stack,'div',undefined,'dbg-frames');
    const variables=panel('Variables',sidebar);
    const scopes=add(variables,'div',undefined,'dbg-scopes');
    const breaks=panel('Breakpoints',sidebar);
    const locations=add(breaks,'div',undefined,'dbg-frames');
    function update() {
      for(const btn of actions) {
        btn.disabled=changing || (btn.dataset.debug==='pause' ? paused : !paused);
        btn.className=btn.dataset.debug==='continue' && paused?'wb-primary':'ghost';
      }
    }
    function running() {
      revision++;
      paused=false;
      active=null;
      status.textContent='Running';
      status.className='wb-tag good';
      frames.replaceChildren();
      scopes.replaceChildren();
      note('Waiting for a breakpoint.',frames);
      note('Available when paused.',scopes);
      lines.querySelector('.current')?.classList.remove('current');
      update();
    }
    function marks() {
      locations.replaceChildren();
      for(const [file,selected] of points) {
        for(const n of selected) {
          const row=add(locations,'div',undefined,'dbg-break');
          button(row,file.split('/').pop()+':'+n,()=>open(file,n)).title=file;
          button(row,'×',()=>toggle(file,n)).setAttribute('aria-label','Remove '+file+':'+n);
        }
      }
      if(!locations.children.length)note('Select a line number to stop before that statement.',locations);
      for(const btn of lines.querySelectorAll('button')) {
        btn.setAttribute('aria-pressed',String(points.get(select.value)?.includes(+btn.dataset.line) || false));
      }
    }
    let editing=false;
    async function toggle(file,line) {
      if(editing)return;
      const previous=points.get(file)||[];
      const next=previous.includes(line)?previous.filter(n=>n!==line):[...previous,line].sort((a,b)=>a-b);
      if(next.length>256)return fail(Error('Maximum 256 breakpoints per file.'));
      editing=true;
      try {
        const answer=await send('setBreakpoints',{file,lines:next});
        points.set(file,answer.breakpoints.filter(b=>b.verified).map(b=>b.line));
        marks();
      } catch(e){fail(e);}
      finally {editing=false;}
    }
    async function open(file,at) {
      const version=++sourceVersion;
      select.value=file;
      lines.replaceChildren();
      try {
        const {content}=await send('source',{file});
        if(version!==sourceVersion)return;
        const fragment=document.createDocumentFragment();
        const text=content.split(/\r?\n/);
        if(text.length>10000) return note('Use an editor for sources longer than 10,000 lines.',lines);
        text.forEach((source,index)=>{
          const n=index+1;
          const row=add(fragment,'div',undefined,'dbg-line');
          const btn=button(row,n,()=>toggle(file,n));
          btn.dataset.line=n;
          btn.setAttribute('aria-label','Breakpoint line '+n);
          const code=add(row,'span');
          for(const token of source.split(/("(?:[^"\\]|\\.)*"|'[^']*'|#.*|\b(?:class|def|end|if|else|return|do|true|false|nil|new|for|in|while)\b|\b\d+\b)/g)) {
            if(token) add(code,'span',token,token.startsWith('#')?'comment':/^["']/.test(token)?'string':/^\w+$/.test(token)&&/^(class|def|end|if|else|return|do|true|false|nil|new|for|in|while|\d+)$/.test(token)?'keyword':'');
          }
          if(active?.file===file && active.line===n)row.classList.add('current');
        });
        lines.append(fragment);
        marks();
        const line=lines.children[(at||1)-1];
        lines.scrollTop=line ? line.offsetTop-lines.clientHeight/3 : 0;
      } catch(e){fail(e);}
    }
    function group(parent,label,reference,auto=false) {
      const section=add(parent,'details');
      add(section,'summary',label);
      let started=false;
      section.ontoggle=()=>{
        if(!section.open || started || !section.isConnected)return;
        started=true;
        more(0);
      };
      async function more(start) {
        try {
          const data=await send('variables',{variablesReference:reference,start});
          if(!section.isConnected)return;
          for(const v of data.variables) {
            const row=add(section,'div',undefined,'dbg-value');
            if(v.variablesReference) group(row,v.name+' · '+v.type,v.variablesReference);
            else add(row,'b',v.name).title=v.type;
            add(row,'code',v.value);
          }
          if(data.variables.length===50)button(section,'Load more',e=>{e.target.remove();more(start+50);});
          if(!data.variables.length && !start)note('Empty scope.',section);
        } catch(e){if(section.isConnected)fail(e);}
      }
      section.open=auto;
    }
    async function inspect(frame,btn) {
      const version=++selection;
      for(const row of frames.children)row.setAttribute('aria-pressed',String(row===btn));
      const path=frame.source?.path || '';
      const normalized=path.replaceAll('\\','/');
      const base=folder.replaceAll('\\','/')+'/';
      const file=normalized.startsWith(base)?normalized.slice(base.length):normalized;
      active={file,line:frame.line};
      if(files.includes(file))open(file,frame.line);
      else {
        sourceVersion++;
        lines.replaceChildren();
        note('Source unavailable · '+path+':'+frame.line,lines);
      }
      scopes.replaceChildren();
      const answer=await send('scopes',{frameId:frame.id});
      if(!paused || version!==selection)return;
      for(const scope of answer.scopes)group(scopes,scope.name+' · '+scope.namedVariables,scope.variablesReference,scope.name==='Locals');
    }
    select.onchange=()=>open(select.value);
    running();
    marks();
    if(files.length)open(files.find(f=>f.startsWith('app/controllers/')) || files[0]);
    else note('No .sl files in app, config or lib.',lines);
    return async body=>{
      const version=++revision;
      paused=true;
      status.textContent='Paused · '+body.reason;
      status.className='wb-tag neutral';
      update();
      const trace=await send('stackTrace');
      if(version!==revision)return;
      frames.replaceChildren();
      for(const frame of trace.stackFrames) {
        const btn=button(frames,frame.name,()=>inspect(frame,btn).catch(fail));
        add(btn,'small',(frame.source?.name || 'unknown')+':'+frame.line);
      }
      if(trace.stackFrames.length)await inspect(trace.stackFrames[0],frames.firstChild);
    };
  }
}
