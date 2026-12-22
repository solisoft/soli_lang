'use strict';
const byId = id => document.getElementById(id);
function add(parent, tag, text='', cls='') {
  const node = document.createElement(tag);
  node.className = cls;
  node.textContent = text;
  parent.append(node);
  return node;
}
const percent = score => score == null ? '—' : Number(score.toFixed(2))+'%';
function comparison(row) {
  if (row.score_delta_pp == null) return 'First comparable run';
  const delta = (row.score_delta_pp>0?'+':'')+row.score_delta_pp.toFixed(2)+' pp';
  return (row.regression?'Regression · ':'')+delta+' · '+row.new_survivors+' new survivors';
}
function chart(parent,scores) {
  const bars = add(parent,'div','','bars');
  scores.forEach((score,i)=>{
    const bar = add(bars,'span','',score<scores[i-1]?'drop':'');
    bar.style.height = score+'%';
    bar.title = 'Run '+(i+1)+' · '+percent(score);
    bar.setAttribute('role','img');
    bar.setAttribute('aria-label',bar.title);
  });
  add(parent,'small','Oldest to newest · '+scores.length+' comparable runs · Red marks a score decrease');
}
function historyPage(runs) {
  document.title = 'Mutation history · Soli';
  document.querySelector('h1').textContent = 'Mutation history';
  document.querySelector('.layout').remove();
  byId('stats').remove();
  byId('status').remove();
  const panel = byId('trend');
  panel.hidden = false;
  if (!runs.length) {
    add(panel,'p','No recorded runs. Use soli test --mutation --record to start.');
    return;
  }
  const groups = new Map();
  for (const row of runs) {
    if (!groups.has(row.plan)) groups.set(row.plan,[]);
    groups.get(row.plan).push(row);
  }
  byId('meta').textContent = runs.length+' recorded runs · Only matching selections are compared';
  const head = add(panel,'div','','flex');
  add(head,'h2','Score by selection');
  const select = add(head,'select','','right');
  select.setAttribute('aria-label','Mutation selection');
  for (const [plan,group] of groups) {
    select.add(new Option(plan.slice(0,8)+' · '+group[0].selected+' mutations · '+group.length+' runs',plan));
  }
  const body = add(panel,'div');
  select.onchange = () => {
    body.replaceChildren();
    const group = groups.get(select.value);
    chart(body,group.map(row=>row.score).reverse());
    for (const row of group) {
      const item = add(body,'div','','flex historyRow');
      add(item,'time',new Date(row.at).toLocaleString());
      add(item,'span',row.killed+' / '+row.selected+' killed');
      add(item,'b',percent(row.score));
      add(item,'span',comparison(row),row.regression?'dropText':'');
      add(item,'span',row.status,'tag '+row.status);
    }
  };
  select.onchange();
}
let file = '';
function locationOf(test) {
  return test.file+(test.line ? ':'+test.line : ' · test #'+test.number);
}
function show(run) {
  if (run.scope==='mutation_history') return historyPage(run.runs);
  const trend = byId('trend');
  trend.replaceChildren();
  trend.hidden = !run.history && !run.git_baseline;
  if (run.git_baseline) {
    const base = run.git_baseline;
    const head = add(trend,'div','','flex');
    add(head,'h2','Git baseline · '+base.revision.slice(0,12));
    if (base.score != null) {
      add(head,'b',comparison(base),base.regression?'dropText':'');
      add(trend,'p','Reference tests '+percent(base.score)+' · Current tests '+percent(run.score)+' · '+base.new_kills+' newly killed');
      if (run.regression_check) add(trend,'p','Git regression check '+run.regression_check.status);
    } else {
      add(head,'span',(base.reason || base.status).replaceAll('_',' '));
    }
  }
  if (run.history) {
    const latest = run.history.latest;
    const head = add(trend,'div','','flex');
    add(head,'h2','Local score history · '+latest.plan.slice(0,8));
    add(head,'b',comparison(latest),latest.regression?'dropText':'');
    if (run.regression_check && !run.git_baseline) {
      const check = run.regression_check;
      const message = check.status==='no_baseline'
        ? 'Regression check skipped · No comparable score'
        : 'Regression check '+check.status+' · Previous score '+percent(check.baseline_score);
      add(trend,'p',message+(run.history.recorded?' · Recorded':' · History unchanged'));
    }
    chart(trend,run.history.scores);
  }
  if (run.new_survivors_check) {
    const check = run.new_survivors_check;
    const message = check.status==='no_baseline'
      ? 'New survivors check skipped · No comparable run'
      : 'New survivors check '+check.status+' · '+check.new_survivors+' previously killed';
    add(trend,'p',message,check.status==='failed'?'dropText':'');
  }
  const previous = byId('filter').value;
  byId('filter').replaceChildren(new Option('All outcomes',''));
  byId('files').replaceChildren();
  byId('stats').replaceChildren();
  byId('notice').textContent = '';
  byId('status').className = 'right tag';
  const rows = run.mutations;
  const colors = {killed:'#12856e', survived:'#ef943c', inconclusive:'#d94c72', planned:'#c2cadd'};
  const label = key => key[0].toUpperCase()+key.slice(1);
  const counts = {killed:0, survived:0, inconclusive:0, planned:0};
  const files = new Map();
  for (const row of rows) {
    counts[row.status]++;
    if (!files.has(row.file)) files.set(row.file, []);
    files.get(row.file).push(row);
  }
  byId('scope').textContent = run.changed ? 'Changed lines · '+(run.revision?.slice(0,8) || 'Initial tree') : 'Selected sources';
  byId('status').textContent = run.status;
  byId('status').classList.add(run.status);
  const meta = [run.selected+' of '+run.candidates+' selected', files.size+' '+(files.size===1?'file':'files')];
  if (run.run) meta.unshift('Run #'+run.run+' · '+run.elapsed_ms+' ms');
  if (run.minimum != null) meta.push('Minimum '+percent(run.minimum));
  if (run.cache) meta.push(run.cache.hits+' cached');
  if (run.resume) {
    const {verifications,replays,proposals} = run.resume;
    meta.push('Reused '+verifications+' suggestion checks · '+replays+' replay verdicts · '+proposals+' complete proposals');
  }
  if (run.budget) {
    const b = run.budget;
    meta.push('Budget '+b.elapsed_ms+' / '+b.limit_ms+' ms · '+b.completed+' resolved · '+b.pending+' pending');
  }
  if (run.target_score) {
    const goal = run.target_score;
    meta.push('Target '+goal.percent+'% · '+goal.status.replaceAll('_',' ')+' · '+goal.assertions+' selected assertions');
  }
  if (run.optimization) {
    const {before,after,trials} = run.optimization;
    meta.push('Optimization · '+before+' → '+after+' assertions · '+trials+' removal trials');
  }
  if (run.improvement) {
    const check = run.improvement;
    meta.push(check.after == null ? 'Improvement check · '+check.status.replaceAll('_',' ') :
      'With proposed tests '+percent(check.before)+' → '+percent(check.after)+' · '+check.new_kills+' gained · '+check.new_survivors+' lost');
  }
  if (run.suggestion_apply && run.suggestion_apply.status !== 'blocked') {
    const {count,path} = run.suggestion_apply;
    meta.push(path ? 'Added '+count+' tests in '+path+' · Score before changes' : 'No tests added');
  }
  if (run.suggestion_export) {
    const {count,path} = run.suggestion_export;
    meta.push(path ? 'Verified suggestions ('+count+') · '+path : 'No suggestions exported');
  }
  if (run.baseline) meta.push('Baseline '+run.baseline.status);
  byId('meta').textContent = meta.join('  ·  ');
  if (run.reason) byId('notice').textContent = label(run.reason.replaceAll('_',' '));
  const score = add(byId('stats'),'div','Mutation score','stat');
  add(score,'strong',percent(run.score));
  for (const key of ['killed','survived',counts.planned && !counts.inconclusive ? 'planned':'inconclusive']) {
    const stat = add(byId('stats'),'div','','stat');
    add(stat,'span','','dot').style.background = colors[key];
    stat.append(label(key));
    add(stat,'strong',counts[key]);
  }
  const track = add(byId('stats'),'div','','track');
  for (const [key,n] of Object.entries(counts)) {
    if (!n) continue;
    const bar = add(track,'span');
    bar.style.background = colors[key];
    bar.style.flex = n;
    byId('filter').add(new Option(label(key)+' ('+n+')', key));
  }
  const lost = rows.filter(m=>m.new_survivor).length;
  if (lost) byId('filter').add(new Option('New survivors ('+lost+')','new_survivor'));
  if (!files.has(file)) file = '';
  if (counts[previous] || (lost && previous==='new_survivor')) byId('filter').value = previous;
  function fileButton(name, score) {
    const button = add(byId('files'),'button');
    const line = add(button,'div','','flex');
    add(line,'span',name || 'All files');
    add(line,'b',percent(score),'right');
    if (name) {
      const bar = add(add(button,'div','','track'),'span');
      bar.style.background = 'var(--blue)';
      bar.style.width = (score || 0)+'%';
    }
    button.setAttribute('aria-pressed',String(name===file));
    button.onclick = () => {
      file = name;
      for (const other of byId('files').children) other.setAttribute('aria-pressed',String(button===other));
      render();
    };
  }
  fileButton('',run.score);
  for (const [path,group] of files) {
    const complete = group.every(m => m.status==='killed' || m.status==='survived');
    fileButton(path, complete ? 100*group.filter(m=>m.status==='killed').length/group.length : null);
  }
  function render() {
    const query = byId('search').value.toLowerCase().trim();
    const status = byId('filter').value;
    const list = byId('list');
    list.replaceChildren();
    let shown = 0, expanded = false;
    for (const m of rows) {
      const hint = m.suggestion;
      if (file && file!==m.file) continue;
      if (status==='new_survivor' ? !m.new_survivor : status && status!==m.status) continue;
      const evidence = m.explanation;
      const detectors = m.detected_by || [];
      const sites = [...(hint?.test_sites || []),...(evidence?.tests || []),...detectors];
      if (query && ![m.file,hint?.symbol,...sites.map(s=>s.file)].some(s=>s?.toLowerCase().includes(query))) continue;
      shown++;
      const expandable = hint || evidence || detectors.length;
      const entry = add(list,expandable?'details':'div');
      const line = expandable ? add(entry,'summary') : entry;
      if (!expandable) line.className = 'item';
      add(line,'span',m.file+':'+m.line+':'+m.column,'path');
      add(line,'code',m.from);
      line.append('→');
      add(line,'code',m.to);
      add(line,'small',m.cached?'Cached':m.ms==null?'':m.ms+' ms','right');
      add(line,'span',label(m.status),'tag '+m.status);
      if (m.with_suggestions && m.status!==m.with_suggestions) add(line,'small','With proposed tests · '+m.with_suggestions);
      if (m.new_kill) add(line,'small','Previously survived');
      if (m.new_survivor) add(line,'small','Previously killed','dropText');
      if (m.reason) add(line,'small',m.reason.replaceAll('_',' '));
      if (!expandable) continue;
      entry.open = !expanded && m.status==='survived';
      expanded ||= entry.open;
      const detail = add(entry,'div','','detail');
      for (const test of detectors) add(detail,'p','Detected by '+locationOf(test));
      if (evidence) {
        add(detail,'strong',evidence.message);
        for (const test of evidence.tests) {
          add(detail,'p',locationOf(test)+' · '+test.message);
          if (test.current) add(detail,'p','Current '+locationOf(test.current)+' · Assertions '+test.assertions+' → '+test.current.assertions);
        }
      }
      if (!hint) continue;
      add(detail,'strong',hint.symbol?'Test suggestion · '+hint.symbol:'Test suggestion');
      add(detail,'p',hint.message);
      if (hint.assertion) add(detail,'code',hint.assertion);
      if (hint.removed_by_optimization) add(detail,'strong','Removed by optimization');
      if (hint.selected_for_target) add(detail,'strong','Selected for target score');
      if (hint.verification) {
        const {status,reason} = hint.verification;
        add(detail,'p','Suggestion '+status+(reason?' · '+reason.replaceAll('_',' '):''));
      }
      for (const site of hint.test_sites) add(detail,'p','Test call at '+site.file+':'+site.line);
      if (hint.assertion) add(detail,'small','Check the expected result against the intended behavior.');
    }
    byId('count').textContent = shown+' / '+rows.length;
    if (!shown) add(list,'p',rows.length?'No matches. Try another file or filter.':'No mutations selected.','empty');
  }
  byId('filter').onchange = render;
  byId('search').oninput = render;
  render();
}

async function follow() {
  let last = 0;
  const live = add(document.querySelector('header>div'),'small','Connecting…');
  async function get(path) {
    const response = await fetch(path,{cache:'no-store'});
    if (!response.ok) throw Error('unavailable');
    return response.json();
  }
  async function poll() {
    try {
      const state = await get('state');
      const id = state.history[0]?.id;
      if (id && id !== last) {
        show(await get('run/'+id));
        last = id;
      }
      live.textContent = state.running ? 'Running…' : 'Watching';
    } catch {
      live.textContent = 'Disconnected';
    }
    setTimeout(poll, 1000);
  }
  await poll();
}

const data = byId('data');
if (data) show(JSON.parse(data.textContent));
else follow();
