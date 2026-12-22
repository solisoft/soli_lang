'use strict';
const byId = id => document.getElementById(id);
function el(tag, cls, text) {
  const node = document.createElement(tag);
  if (cls) node.className = cls;
  if (text != null) node.textContent = text;
  return node;
}
const ms = n => n == null ? '—' : n < 1000 ? Math.round(n) + ' ms' : (n / 1000).toFixed(2) + ' s';
const clock = n => new Date(n).toLocaleTimeString([], { hour12: false });
const stages = {fmt:'Format', lint:'Lint', check:'Type check', test:'Tests', mutation:'Mutation tests'};
const titles = {verified:'Checks passed', failed:'Checks failed', incomplete:'Run incomplete'};
const symbols = {verified:'✓', passed:'✓', failed:'×', incomplete:'!', skipped:'–'};
let historyList = [], pinned = null, shown = null, details = null, tab = 'diagnostics';
function list() {
  const items = byId('items');
  items.replaceChildren();
  if (!details) return;
  const tests = tab === 'tests';
  const all = tests ? details.cases : details.diagnostics;
  const total = tests ? details.case_count : details.diagnostic_count;
  const q = byId('filter').value.trim().toLowerCase();
  const match = all.filter(item => Object.values(item).join(' ').toLowerCase().includes(q));
  if (!match.length) {
    const empty = q ? 'No matching results' : tests ? 'No test cases recorded' : 'No diagnostics reported';
    items.append(el('div', 'empty', empty));
  }
  for (const item of match) {
    const row = el('div', 'row item');
    const text = el('div');
    if (tests) {
      row.append(el('span', 'icon status ' + item.status, item.status));
      text.append(el('strong', '', [item.class, item.name].filter(Boolean).join(' › ')), el('p', 'sub', item.file));
      row.append(text, el('span', 'ms', ms(item.ms)));
    } else {
      row.append(el('span', 'badge status ' + (item.severity || 'error'), item.code));
      text.append(el('strong', '', item.title), el('p', 'sub', [item.file, item.line, item.column].filter(Boolean).join(':')));
      row.append(text);
    }
    items.append(row);
  }
  byId('limit').textContent = all.length < total ? 'Showing the first ' + all.length + ' of ' + total : '';
}
function selectTab(name) {
  tab = name;
  for (const id of ['diagnostics','tests']) byId(id).setAttribute('aria-pressed', id === tab);
  byId('filter').value = '';
  list();
}
for (const id of ['diagnostics','tests']) byId(id).onclick = () => selectTab(id);
byId('filter').oninput = list;
function metric(label, value, note) {
  const node = el('div', 'metric');
  node.append(el('div', 'sub', label), el('strong','',value ?? '—'), el('div', 'sub', note));
  byId('metrics').append(node);
  return node;
}
function render(run, data) {
  details = data;
  shown = run.id;
  byId('title').textContent = titles[run.status] || run.status;
  byId('mark').className = 'status ' + run.status;
  byId('mark').textContent = symbols[run.status] || '•';
  const scope = {full:'Full suite', affected:'Affected tests', none:'No selection'}[data.selection];
  byId('subtitle').textContent = ['Run #' + run.id, clock(run.at), data.profile && 'Profile '+data.profile, scope].filter(Boolean).join('  ·  ');
  const reasons = [data.reason, ...data.steps.map(s => s.reason)].filter(Boolean);
  byId('reason').textContent = reasons.map(s => s.replaceAll('_',' ')).join(' · ');
  byId('stages').replaceChildren();
  for (const step of data.steps) {
    const node = el('div', 'stage status ' + step.status, symbols[step.status] + ' ' + stages[step.id]);
    node.append(el('span', 'sub', step.status + (step.score == null ? '' : ' · '+step.score.toFixed(1)+'%') + ' · ' + ms(step.ms)));
    byId('stages').append(node);
  }
  const test = data.steps.find(s => s.id === 'test') || {};
  byId('metrics').replaceChildren();
  metric('Duration', ms(run.ms), 'All checks');
  metric('Tests run', test.tests, test.tests == null ? 'Unavailable' : test.failed + ' failed · ' + test.pending + ' pending');
  metric('Assertions', test.assertions, 'Selected tests');
  const cov = metric('Line coverage', test.coverage == null ? '—' : test.coverage.toFixed(1) + '%', test.coverage == null ? 'No data' : test.minimum == null ? '' : 'Target ' + test.minimum + '%');
  if (test.coverage != null) {
    const bar = el('progress');
    bar.max = 100;
    bar.value = test.coverage;
    bar.setAttribute('aria-label','Line coverage');
    cov.append(bar);
  }
  byId('issues').textContent = data.diagnostic_count;
  byId('total').textContent = data.case_count;
  if (!byId('filter').value) selectTab(data.diagnostic_count || !data.case_count ? 'diagnostics' : 'tests');
  else list();
}
function historyRows() {
  byId('latest').hidden = pinned === null;
  byId('history').replaceChildren();
  for (const run of historyList) {
    const btn = el('button', 'history');
    btn.setAttribute('aria-pressed', run.id === shown);
    const label = el('div', '', 'Run #' + run.id);
    label.append(el('div', 'sub', run.status + ' · ' + ms(run.ms)));
    btn.append(el('i','dot status ' + run.status),label,el('span','time',clock(run.at)));
    btn.onclick = () => choose(run.id === historyList[0].id ? null : run.id);
    byId('history').append(btn);
  }
}
async function get(path) {
  const res = await fetch(path, {cache:'no-store',signal:AbortSignal.timeout(5000)});
  if (!res.ok) throw new Error('Unavailable');
  return res.json();
}
function live(message,offline=false) {
  byId('live').textContent = message;
  byId('live').classList.toggle('off',offline);
}
async function choose(id) {
  pinned = id;
  const run = historyList.find(r => r.id === id) || historyList[0];
  if (!run) return;
  try {
    const data = await get('run/' + run.id);
    if ((pinned ?? historyList[0]?.id) !== run.id) return;
    render(run,data);
    historyRows();
  } catch { live('Disconnected',true); }
}
byId('latest').onclick = () => choose(null);
function svg(tag, attrs) {
  const node = document.createElementNS('http://www.w3.org/2000/svg', tag);
  for (const [name,value] of Object.entries(attrs)) node.setAttribute(name,value);
  return node;
}
function plot(id, label, values, tone, format, note) {
  const host = byId(id);
  const number = el('strong');
  const badge = el('span');
  const row = el('div','row');
  row.append(number,badge);
  host.replaceChildren(el('div','sub',label),row);
  const chart = svg('svg',{viewBox:'0 0 320 88',preserveAspectRatio:'none','aria-hidden':'true'});
  host.append(chart);
  const max = id === 'coveragePlot' ? 100 : Math.max(1,...values);
  const x = i => values.length === 1 ? 160 : 6 + 308*i/(values.length-1);
  const y = v => 81 - 74*v/max;
  for (const h of [7,44,81]) chart.append(svg('path',{d:'M6 '+h+'H314',stroke:'#e2eae8'}));
  let path = '';
  for (const [i,v] of values.entries()) {
    if (v == null) continue;
    path += (values[i-1] == null ? 'M' : 'L') + x(i) + ' ' + y(v);
  }
  chart.append(svg('path',{d:path,stroke:tone,'stroke-width':2.5,fill:'none'}));
  for (const [i,v] of values.entries()) {
    if (v != null) chart.append(svg('circle',{cx:x(i),cy:y(v),r:2.5,fill:tone}));
  }
  const cursor = svg('line',{y1:2,y2:86,stroke:tone,'stroke-dasharray':'3 3'});
  const dot = svg('circle',{r:5,stroke:tone,'stroke-width':3,fill:'white'});
  chart.append(cursor,dot);
  chart.onclick = event => {
    const rect = chart.getBoundingClientRect();
    const pos = ((event.clientX - rect.left)*320/rect.width-6)/308;
    const slider = byId('scrub');
    slider.value = Math.round(pos*(values.length-1));
    slider.oninput();
  };
  return (run,i) => {
    const v = values[i];
    number.textContent = v == null ? 'No data' : format(v);
    const [text,warning] = note(run);
    badge.textContent = text;
    badge.hidden = !text;
    badge.className = 'badge status ' + (warning ? 'warning' : 'info');
    cursor.setAttribute('x1',x(i));
    cursor.setAttribute('x2',x(i));
    dot.setAttribute('cx',x(i));
    dot.setAttribute('cy',v == null ? -20 : y(v));
  };
}
function trends(data) {
  const runs = data.runs;
  byId('trends').hidden = false;
  byId('scope').textContent = runs.length + ' comparable successes · ' + data.recorded + ' recorded';
  byId('series').hidden = !runs.length;
  byId('plotsEmpty').hidden = !!runs.length;
  if (runs.length) {
    const coverage = plot('coveragePlot','Line coverage',runs.map(r=>r.coverage),'#007363',
      v=>v.toFixed(2)+'%', ({coverage_delta_pp:d})=>[d == null ? '' : (d>0?'+':'')+d+' pp',d<0]);
    const timing = plot('timePlot','Test duration',runs.map(r=>r.test_ms),'#486aba',ms,
      r=>[r.baseline_ms == null ? '' : (r.slowdown?'Slowdown · ':'')+'median '+ms(r.baseline_ms),r.slowdown]);
    const slider = byId('scrub');
    slider.max = runs.length-1;
    slider.value = slider.max;
    slider.hidden = runs.length < 2;
    slider.oninput = () => {
      const i = Number(slider.value);
      const run = runs[i];
      coverage(run,i);
      timing(run,i);
      const description = [ (i+1)+' / '+runs.length, new Date(run.at).toLocaleString(),
        run.selection, run.tests+' tests' ].join(' · ');
      byId('point').textContent = description;
      slider.setAttribute('aria-valuetext',description);
    };
    slider.oninput();
  }
  const ranking = byId('ranking');
  const list = el('details');
  list.open = ranking.querySelector('details')?.open ?? true;
  const title = el('summary','','Possibly unstable tests');
  title.append(el('span','count',data.unstable_count));
  list.append(title,el('p','sub',data.unstable_count ?
    'Most outcome changes with matching sources and selection across all recorded runs.' :
    'No pass/fail changes with matching sources and selection.'));
  for (const test of data.unstable_tests) {
    const row = el('div','row item');
    const text = el('div');
    text.append(el('strong','',[test.class,test.name].filter(Boolean).join(' › ')),el('p','sub',test.file));
    row.append(text,el('span','badge status warning',test.changes + (test.changes===1?' change':' changes')));
    list.append(row);
  }
  ranking.replaceChildren(list);
}
let trendRun = null;
async function update() {
  try {
    const state = await get('state');
    const changed = historyList[0]?.id !== state.history[0]?.id;
    historyList = state.history;
    live(state.running ? 'Running…' : 'Watching');
    if (pinned !== null && !historyList.some(r => r.id === pinned)) pinned = null;
    if ((pinned ?? historyList[0]?.id) !== shown && historyList.length) await choose(pinned);
    else if (changed) historyRows();
    if (state.trends && trendRun !== historyList[0]?.id) {
      trends(await get('trends'));
      trendRun = historyList[0]?.id;
    }
  } catch { live('Disconnected',true); }
  setTimeout(update,1000);
}
update();
