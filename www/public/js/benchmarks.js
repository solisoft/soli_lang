// The benchmarks page: one state (two stacks, a workload, a metric), four views of it.
// The page loads this once; nav.js swaps bodies without running it again, so the inline
// script in the view calls initBenchmarks() on every visit.
window.initBenchmarks = function () {
  var root = document.querySelector('[data-bm]');
  if (!root || root.dataset.ready) return;
  root.dataset.ready = '1';

  var data = JSON.parse(document.getElementById('bm-data').textContent);
  var stacks = {}, tests = {};
  data.stacks.forEach(function (s) { stacks[s.id] = s; });
  data.workloads.forEach(function (w) { tests[w.id] = w; });
  var calm = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  var $ = function (name) { return root.querySelector('[data-bm-' + name + ']'); };
  var all = function (name) { return root.querySelectorAll('[data-bm-' + name + ']'); };
  var count = new Intl.NumberFormat('en-US');
  var METRICS = {
    rps: { label: 'Requests per second', up: true, show: function (v) { return count.format(v); } },
    p99: { label: 'Slowest 1% (p99)', show: function (v) { return v.toFixed(2) + ' ms'; } },
    cpu: { label: 'CPU per request', show: function (v) { return count.format(v) + ' µs'; } }
  };

  var state = { a: 'soli', b: 'rails', test: 'json', metric: 'rps' };
  // A link can carry a comparison: #create/soli/gin
  function readHash() {
    var p = location.hash.slice(1).split('/');
    if (!tests[p[0]]) return false;
    state.test = p[0];
    if (stacks[p[1]] && stacks[p[2]] && p[1] !== p[2]) { state.a = p[1]; state.b = p[2]; }
    return true;
  }

  function el(tag, cls, text) {
    var n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text != null) n.textContent = text;
    return n;
  }
  function slot(id) { return id === state.a ? 'a' : id === state.b ? 'b' : null; }
  function setSlot(node, id) { var s = slot(id); if (s) node.dataset.slot = s; else delete node.dataset.slot; }
  // "Rails" is enough alone; the servers of one app need their second half.
  function fullName(s) { return s.variant_of || s.id === 'soli_uncached' ? s.name + ' ' + (s.variant_of ? s.detail : 'with its ' + s.detail) : s.name; }
  function nameNode(s) { var n = el('span', 'bm-name', s.name); n.append(' ', el('span', '', s.detail)); return n; }
  function result(test, id) {
    var r = tests[test].results[id];
    return r && !r.pending ? r : null;
  }
  function missing(test, id) { return tests[test].results[id] ? 'being measured again' : 'not measured'; }
  function times(x) { return (x >= 9.95 ? x.toFixed(x >= 100 ? 0 : 1) : x.toFixed(x < 1.1 ? 2 : 1)) + '×'; }

  /* ---- the chart ---- */
  var rows = {}, chart = $('chart'), raceFrame = null;
  data.stacks.forEach(function (s) {
    var li = el('li'), row = el('button', 'bm-row'), track = el('span', 'bm-track');
    row.type = 'button';
    row.append(nameNode(s), track);
    track.append(el('span', 'bm-bar'), el('span', 'bm-value'));
    li.append(row);
    row.addEventListener('click', function () { if (s.id !== state.a) { state.b = s.id; update(); } });
    ['mouseenter', 'focus'].forEach(function (e) { row.addEventListener(e, function () { showTip(s.id, row); }); });
    ['mouseleave', 'blur'].forEach(function (e) { row.addEventListener(e, hideTip); });
    rows[s.id] = { li: li, row: row, bar: track.firstChild, value: track.lastChild };
  });

  function drawChart(quick) {
    var m = METRICS[state.metric], res = tests[state.test].results, tops = {};
    Object.keys(rows).forEach(function (id) { if (rows[id].li.isConnected) tops[id] = rows[id].li.getBoundingClientRect().top; });
    var ids = data.stacks.map(function (s) { return s.id; }).filter(function (id) { return res[id]; });
    ids.sort(function (x, y) {
      if (!!res[x].pending !== !!res[y].pending) return res[x].pending ? 1 : -1;
      return (m.up ? -1 : 1) * (res[x][state.metric] - res[y][state.metric]);
    });
    var top = Math.max.apply(null, ids.map(function (id) { return res[id][state.metric] || 0; }));
    var lists = { main: $('main'), variants: $('variants') };
    lists.main.replaceChildren(); lists.variants.replaceChildren();
    ids.forEach(function (id) {
      var r = rows[id], e = res[id];
      lists[stacks[id].variant_of ? 'variants' : 'main'].append(r.li);
      setSlot(r.row, id);
      r.row.setAttribute('aria-pressed', slot(id) ? 'true' : 'false');
      r.bar.style.setProperty('--w', e.pending ? '0%' : (e[state.metric] / top * 100) + '%');
      r.value.textContent = e.pending ? 'being measured again' : m.show(e[state.metric]);
      if (e.preliminary) r.value.append(el('small', '', 'preliminary'));
      if (!quick && !calm && tops[id] != null) {
        var d = tops[id] - r.li.getBoundingClientRect().top;
        if (d) r.li.animate([{ transform: 'translateY(' + d + 'px)' }, { transform: 'none' }], { duration: 420, easing: 'cubic-bezier(.2,.7,.2,1)' });
      }
    });
    var note = tests[state.test].note;
    if (state.metric === 'cpu') {
      var s = res.soli;
      note = 'CPU time of the server’s own processes. ' + (s.cpu_with_db ? 'Databases are left out for every stack; with SoliDB’s work included, Soli is at ' + s.cpu_with_db + ' µs.' : note);
    }
    $('what').textContent = tests[state.test].title + '. ' + (m.up ? 'Longer bars are better.' : 'Shorter bars are better.');
    $('note').textContent = note;
    $('run').hidden = state.metric !== 'rps';
  }

  /* ---- a second of traffic, replayed at the measured rates ----
     It stops when the fastest stack reaches a million, so the last frame is the chart. */
  function race() {
    var res = tests[state.test].results, ids = Object.keys(res).filter(function (id) { return !res[id].pending; });
    var top = Math.max.apply(null, ids.map(function (id) { return res[id].rps; })), whole = 1e6 / top * 1000, start = null;
    stopRace();
    root.classList.add('bm-racing');
    raceFrame = requestAnimationFrame(function step(now) {
      if (start === null) start = now;
      var t = Math.min(now - start, whole);
      ids.forEach(function (id) {
        rows[id].bar.style.setProperty('--w', (res[id].rps / top * t / whole * 100) + '%');
        rows[id].value.textContent = count.format(Math.round(res[id].rps * t / 1000));
      });
      $('run').textContent = (t / 1000).toFixed(2) + ' s';
      if (t < whole) raceFrame = requestAnimationFrame(step);
      else raceFrame = setTimeout(function () { stopRace(); drawChart(true); }, 1600);
    });
  }
  function stopRace() {
    if (raceFrame) { cancelAnimationFrame(raceFrame); clearTimeout(raceFrame); raceFrame = null; }
    root.classList.remove('bm-racing');
    $('run').textContent = 'Replay a million requests';
  }

  /* ---- tooltip ---- */
  var tip = $('tip');
  function showTip(id, row) {
    var r = tests[state.test].results[id];
    if (!r || r.pending) return;
    tip.replaceChildren(el('b', '', fullName(stacks[id])));
    var line = function (k, v) { var d = el('div'); d.append(el('span', '', k), el('span', '', v)); tip.append(d); };
    line('Requests per second', METRICS.rps.show(r.rps));
    line('Slowest 1%', METRICS.p99.show(r.p99));
    line('CPU per request', METRICS.cpu.show(r.cpu));
    if (r.removed != null) line('Requests that removed a row', r.removed + '%');
    var other = id === state.a ? state.b : state.a, o = result(state.test, other);
    if (o && id !== other) line('Requests against ' + stacks[other].name, times(r.rps / o.rps));
    tip.hidden = false;
    var box = chart.getBoundingClientRect(), at = row.getBoundingClientRect();
    var below = at.bottom - box.top + 6, fits = at.bottom + tip.offsetHeight + 12 < window.innerHeight;
    tip.style.top = (fits ? below : at.top - box.top - tip.offsetHeight - 6) + 'px';
    tip.style.left = Math.max(0, box.width - tip.offsetWidth) + 'px';
  }
  function hideTip() { tip.hidden = true; }

  /* ---- the sentence ---- */
  function drawClaim() {
    var a = result(state.test, state.a), b = result(state.test, state.b);
    all('text').forEach(function (n) {
      var k = n.dataset.bmText;
      n.textContent = k === 'test' ? tests[state.test].noun : fullName(stacks[state[k]]);
    });
    all('verb').forEach(function (n) { n.textContent = /create|update|delete/.test(state.test) ? 'handles' : 'serves'; });
    all('select').forEach(function (n) { n.value = state[n.dataset.bmSelect]; });
    $('count').textContent = a && b ? count.format(Math.round(1e6 * b.rps / a.rps)) : 'a number ' + missing(state.test, a ? state.b : state.a);
  }

  /* ---- two stacks, seven tests ---- */
  function drawDuel() {
    var m = METRICS[state.metric], box = $('duel');
    var sameName = stacks[state.a].name === stacks[state.b].name;
    box.replaceChildren();
    data.workloads.forEach(function (w) {
      var pair = [state.a, state.b].map(function (id) { return result(w.id, id); });
      var row = el('button'), bars = el('span', 'bm-pair'), ratio = el('span', 'bm-ratio');
      row.type = 'button';
      row.setAttribute('aria-pressed', w.id === state.test ? 'true' : 'false');
      row.append(el('span', 'bm-test', w.label), bars, ratio);
      var v = pair.map(function (r) { return r ? r[state.metric] : 0; }), top = Math.max(v[0], v[1]);
      pair.forEach(function (r, i) {
        var t = el('span', 'bm-track'), bar = el('span', 'bm-bar');
        bar.dataset.slot = i ? 'b' : 'a';
        bar.hidden = !r;
        bar.style.setProperty('--w', (top ? v[i] / top * 100 : 0) + '%');
        t.append(bar, el('span', 'bm-value', r ? m.show(r[state.metric]) : missing(w.id, i ? state.b : state.a)));
        bars.append(t);
      });
      if (pair[0] && pair[1]) {
        var aWins = m.up ? v[0] >= v[1] : v[0] <= v[1], x = Math.max(v[0], v[1]) / Math.min(v[0], v[1]);
        if (x < 1.05) ratio.append(el('b', '', 'level'), 'within 5%');
        else ratio.append(el('b', '', times(x)), (sameName ? 'the ' + (aWins ? 'first' : 'second') : stacks[aWins ? state.a : state.b].name) + ' ahead');
      }
      row.addEventListener('click', function () { state.test = w.id; update(); });
      box.append(row);
    });
    var setups = $('setups');
    setups.replaceChildren();
    [state.a, state.b].forEach(function (id) {
      var s = stacks[id], p = el('p');
      p.append(el('b', '', fullName(s)), s.setup + (s.caveat ? ' ' + s.caveat : ''));
      setups.append(p);
    });
  }

  /* ---- their code ---- */
  var codeSlot = 'a';
  function drawCode() {
    var tabs = $('code-tabs'), shown = false;
    tabs.replaceChildren();
    ['a', 'b'].forEach(function (k) {
      var b = el('button', '', stacks[state[k]].name + (stacks[state[k]].variant_of ? ' ' + stacks[state[k]].detail : ''));
      b.type = 'button';
      b.setAttribute('aria-pressed', codeSlot === k ? 'true' : 'false');
      b.addEventListener('click', function () { codeSlot = k; drawCode(); });
      tabs.append(b);
    });
    var id = state[codeSlot], source = id === 'soli_uncached' ? 'soli' : stacks[id].variant_of || id;
    root.querySelectorAll('[data-code]').forEach(function (n) {
      n.hidden = n.dataset.code !== state.test || n.dataset.stack !== source;
      if (!n.hidden) {
        shown = true;
        var c = n.querySelector('code');
        if (window.hljs && !c.dataset.highlighted && !c.classList.contains('hljs')) window.hljs.highlightElement(c);
      }
    });
    $('no-code').hidden = shown;
  }

  /* ---- every number ---- */
  function compact(v) {
    if (state.metric === 'p99') return v.toFixed(v < 10 ? 2 : 1);
    if (state.metric === 'cpu') return count.format(v);
    return v >= 9950 ? Math.round(v / 1000) + 'k' : (v / 1000).toFixed(1) + 'k';
  }
  function drawGrid() {
    var m = METRICS[state.metric], head = $('grid').tHead.rows[0], body = $('grid').tBodies[0], tops = {};
    head.replaceChildren(el('th', '', ''));
    data.workloads.forEach(function (w) {
      var th = el('th'), b = el('button', '', w.label);
      b.type = 'button';
      b.setAttribute('aria-pressed', w.id === state.test ? 'true' : 'false');
      if (w.id === state.test) th.setAttribute('aria-sort', m.up ? 'descending' : 'ascending');
      b.addEventListener('click', function () { state.test = w.id; update(); });
      th.append(b); head.append(th);
      tops[w.id] = Math.max.apply(null, Object.keys(w.results).map(function (id) { return w.results[id][state.metric] || 0; }));
    });
    var worst = m.up ? -Infinity : Infinity, key = function (s) { var r = result(state.test, s.id); return r ? r[state.metric] : worst; };
    body.replaceChildren();
    data.stacks.slice().sort(function (x, y) { return (m.up ? -1 : 1) * (key(x) - key(y)); }).forEach(function (s) {
      var tr = el('tr'), first = el('td');
      first.append(nameNode(s)); tr.append(first); setSlot(tr, s.id);
      data.workloads.forEach(function (w) {
        var r = result(w.id, s.id), td = el('td', '', r ? compact(r[state.metric]) : '');
        if (r) { var i = el('i'); i.style.setProperty('--w', (r[state.metric] / tops[w.id] * 100) + '%'); td.append(i); td.title = m.show(r[state.metric]); }
        tr.append(td);
      });
      body.append(tr);
    });
    $('unit').textContent = { rps: 'Thousands of requests per second. ', p99: 'Milliseconds. ', cpu: 'Microseconds. ' }[state.metric];
  }

  /* ---- memory ---- */
  function drawMemory() {
    var list = $('memory'), mem = data.memory;
    var ids = Object.keys(mem).sort(function (x, y) { return mem[x].load - mem[y].load; });
    var top = Math.max.apply(null, ids.map(function (id) { return mem[id].load; }));
    list.replaceChildren();
    ids.forEach(function (id) {
      var li = el('li'), row = el('button', 'bm-row'), track = el('span', 'bm-track'), span = el('span', 'bm-span');
      var x = mem[id].idle / top * 100, y = mem[id].load / top * 100;
      row.type = 'button';
      setSlot(row, id);
      if (id === 'soli' && slot('soli_uncached')) row.dataset.slot = slot('soli_uncached'); // the same server
      var leg = el('i', 'leg'), idle = el('i', 'dot idle'), load = el('i', 'dot');
      leg.style.cssText = 'left:' + x + '%;width:' + (y - x) + '%'; idle.style.left = x + '%'; load.style.left = y + '%';
      span.append(leg, load, idle);
      track.append(span, el('span', 'bm-value', count.format(mem[id].idle) + ' to ' + count.format(mem[id].load) + ' MB'));
      row.append(nameNode(stacks[id]), track);
      row.addEventListener('click', function () { if (id !== state.a) { state.b = id; update(); } });
      li.append(row); list.append(li);
    });
  }

  /* ---- wiring ---- */
  all('metrics').forEach(function (box) {
    Object.keys(METRICS).forEach(function (k) {
      var b = el('button', '', METRICS[k].label);
      b.type = 'button'; b.dataset.metric = k;
      b.addEventListener('click', function () { state.metric = k; update(); });
      box.append(b);
    });
  });
  all('select').forEach(function (n) {
    var k = n.dataset.bmSelect;
    (k === 'test' ? data.workloads : data.stacks).forEach(function (o) { n.append(new Option(k === 'test' ? o.noun : fullName(o), o.id)); });
    n.addEventListener('change', function () {
      var other = k === 'a' ? 'b' : 'a';
      if (k !== 'test' && n.value === state[other]) state[other] = state[k]; // picking the other one swaps them
      state[k] = n.value;
      picked = k !== 'test';
      update();
    });
  });
  var picked = false; // the last change was a stack, not a test
  $('run').addEventListener('click', function () { drawChart(true); race(); });

  function update(first) {
    stopRace(); hideTip();
    // Only the reads were run with the query cache off.
    if ([state.a, state.b].some(function (id) { return !tests[state.test].results[id]; }) && !first && picked) state.test = 'db';
    picked = false;
    drawClaim(); drawChart(first); drawDuel(); drawCode(); drawGrid(); drawMemory();
    root.querySelectorAll('[data-metric]').forEach(function (b) { b.setAttribute('aria-pressed', b.dataset.metric === state.metric ? 'true' : 'false'); });
    if (!first) history.replaceState(history.state, '', '#' + [state.test, state.a, state.b].join('/'));
  }
  window.addEventListener('hashchange', function () { if (root.isConnected && readHash()) update(true); });

  readHash();
  update(true);
  // One run on arrival, once the chart is on screen.
  if (!calm && 'IntersectionObserver' in window) {
    var seen = new IntersectionObserver(function (e) {
      if (e[0].isIntersecting) { seen.disconnect(); if (state.metric === 'rps') race(); }
    }, { threshold: 0.3 });
    seen.observe(chart);
  }
};
