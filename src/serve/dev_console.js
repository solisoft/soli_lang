// Project data is untrusted. Keep it in text nodes, including code and file names.
(() => {
  'use strict';
  const root = document.querySelector('#workbench');
  const page = location.pathname.split('/').pop();
  const refresh = document.querySelector('#refresh');
  const list = value => Array.isArray(value) ? value : [];
  const show = value => value == null ? '—' :
    typeof value === 'object' ? JSON.stringify(value) : String(value);
  const number = value => Number.isFinite(value) ? +value.toFixed(2) : '—';
  const date = value => Number.isFinite(Date.parse(value)) ? new Date(value).toLocaleString() : show(value);
  const percent = value => Number.isFinite(value) ? number(value) + '%' : '—';
  const node = (tag, text, cls) => {
    const el = document.createElement(tag);
    if (text !== undefined) el.textContent = show(text);
    if (cls) el.className = cls;
    return el;
  };
  function add(parent, tag, text, cls) {
    const el = node(tag, text, cls);
    parent.append(el);
    return el;
  }
  function button(parent, label, action) {
    const el = add(parent, 'button', label, 'ghost');
    el.onclick = action;
    return el;
  }
  function panel(title, parent = root) {
    const block = add(parent, 'section', undefined, 'wb-panel');
    add(block, 'h2', title);
    return block;
  }
  function note(message, parent = root) {
    add(parent, 'p', message, 'wb-note');
  }
  // A shared set of outline icons keeps navigation and charts usable offline.
  const paths = {
    debugger:'M7 8h10v8a5 5 0 0 1-10 0zM9 8V5a3 3 0 0 1 6 0v3M3 9l4 2m10 0 4-2M3 15h4m10 0h4M4 21l4-3m8 0 4 3M12 12v8',
    requests:'M10 5h11l-4-4M21 5l-4 4M14 19H3l4 4M3 19l4-4M3 5h2M19 19h2',
    logs:'M3 5h18M3 12h13M3 19h8',
    runner:'M6 3l15 9-15 9z',
    playground:'M3 3l19 9-19 9 4-9zM7 12h15',
    database:'M3 6a9 4 0 1 0 18 0 9 4 0 1 0-18 0M3 6v12a9 4 0 0 0 18 0V6M3 12a9 4 0 0 0 18 0',
    overview:'M3 3h7v7H3z M14 3h7v7h-7z M3 14h7v7H3z M14 14h7v7h-7z',
    graph:'M9 2h6v6H9z M2 16h6v6H2z M16 16h6v6h-6z M12 8v4M5 16v-4h14v4',
    impact:'M6 3v12m0 0a3 3 0 1 0 .01 0M18 3a3 3 0 1 0 .01 0M18 9q0 8-9 9',
    ci:'M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0M7 12l3 3 7-7',
    mutations:'M8 3h8M10 3v6L3 20q0 1 2 1h14q2 0 2-1L14 9V3M7 14h10',
    performance:'M2 12h5l3-9 4 18 3-9h5',
    memory:'M5 5h14v14H5z M9 9h6v6H9z M9 2v3m6-3v3M9 19v3m6-3v3M2 9h3m-3 6h3M19 9h3m-3 6h3',
    security:'M12 2l9 4v5q0 7-9 11-9-4-9-11V6z M8 12l3 3 5-6',
    api:'M7 6l-5 6 5 6M17 6l5 6-5 6M14 3l-4 18',
    migrations:'M3 6a9 4 0 1 0 18 0 9 4 0 1 0-18 0M3 6v12a9 4 0 0 0 18 0V6M3 12a9 4 0 0 0 18 0',
    home:'M2 11l10-9 10 9M5 9v12h14V9M10 21v-7h4v7',
    errors:'M12 3L1 21h22zM12 10v4m0 3v.2',
    slow_queries:'M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0M12 7v5l4 2',
    spam:'M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0M6 6l12 12',
    jobs:'M3 7h18v14H3zM8 7V3h8v4M3 12h18m-9-1v3',
    mobile:'M6 2h12v20H6zM11 18h2',
    inbox:'M6 4h12l4 10v6H2v-6zM2 14h6l2 3h4l2-3h6',
    mailers:'M2 5h20v14H2zM2 5l10 8L22 5',
    components:'M12 2l10 5v10l-10 5-10-5V7zM2 7l10 5 10-5M12 12v10',
    tests:'M9 6h12M9 12h12M9 18h12M2 5l2 2 2-3M2 11l2 2 2-3M2 17l2 2 2-3',
    file:'M5 2h9l5 5v15H5z M14 2v6h5M9 12h6m-6 4h4',
    search:'M18 10a8 8 0 1 1-16 0 8 8 0 1 1 16 0M16 16l6 6',
    copy:'M8 8h13v13H8zM4 16H3V3h13v1',
    refresh:'M21 11a9 9 0 1 0-3 8M21 4v7h-7',
    arrow:'M6 18L18 6M6 6h12v12',
    back:'M20 12H4m7-7-7 7 7 7',
    gauge:'M2 17a10 10 0 1 1 20 0M12 15l5-6M6 17h12',
    bars:'M4 20v-6m8 6V4m8 16V9',
    layers:'M2 7l10-5 10 5-10 5zM2 12l10 5 10-5M2 17l10 5 10-5',
    terminal:'M4 5l7 7-7 7m9 0h8',
  };
  function svg(tag, attrs) {
    const el = document.createElementNS('http://www.w3.org/2000/svg',tag);
    for (const [k,v] of Object.entries(attrs)) el.setAttribute(k,v);
    return el;
  }
  function icon(key) {
    const el = svg('svg',{viewBox:'0 0 24 24',class:'wb-icon','aria-hidden':true,
      fill:'none',stroke:'currentColor','stroke-width':1.7,'stroke-linecap':'round','stroke-linejoin':'round'});
    el.append(svg('path',{d:paths[key] || paths.layers}));
    return el;
  }
  function navigation() {
    const nav = document.querySelector('.sections');
    const operations = document.querySelector('.sidebar > .nav-group');
    operations.removeAttribute('style');
    nav.prepend(operations);
    const development = nav.querySelector('a[href="/__soli/overview"]')?.previousElementSibling;
    const items = [...nav.children];
    if (development) nav.prepend(...items.slice(items.indexOf(development)));
    const links = [...nav.querySelectorAll('a')];
    for (const link of links) link.prepend(icon(link.pathname.split('/').pop() || 'home'));
    const dialog = add(document.body,'dialog',undefined,'wb-palette');
    dialog.setAttribute('aria-label','Go to a console page');
    const field = add(dialog,'input');
    field.placeholder = 'Find a tool or page…';
    field.setAttribute('aria-label','Find a tool or page');
    const results = add(dialog,'div');
    let index = 0;
    function highlight(i) {
      const n = results.querySelectorAll('a').length;
      if (!n) return;
      index = (i+n)%n;
      [...results.children].forEach((el,j) => el.classList.toggle('chosen',index === j));
      results.children[index].scrollIntoView({block:'nearest'});
    }
    function search() {
      results.replaceChildren();
      for (const link of links) {
        if (!(link.textContent+' '+link.pathname).toLowerCase().includes(field.value.trim().toLowerCase())) continue;
        const result = link.cloneNode(true);
        result.removeAttribute('aria-current');
        add(result,'small',link.pathname);
        results.append(result);
      }
      if (!results.childElementCount) note('No matching pages.',results);
      highlight(0);
    }
    field.oninput = search;
    field.onkeydown = e => {
      if (e.key === 'Enter') results.querySelector('.chosen')?.click();
      if (['ArrowDown','ArrowUp'].includes(e.key)) {
        e.preventDefault();
        highlight(index + (e.key === 'ArrowDown' ? 1 : -1));
      }
    };
    dialog.onclick = e => { if (e.target === dialog) dialog.close(); };
    function open() {
      field.value = '';
      dialog.showModal();
      search();
      field.focus();
    }
    const trigger = button(document.querySelector('.top-right'),'Find tool',open);
    trigger.parentNode.prepend(trigger);
    trigger.classList.add('wb-find');
    trigger.setAttribute('aria-label','Find tool');
    trigger.prepend(icon('search'));
    add(trigger,'kbd',navigator.platform.includes('Mac') ? '⌘ K' : 'Ctrl K');
    document.addEventListener('keydown',e => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        if (dialog.open) dialog.close(); else open();
      }
    });
  }
  function copyButton(parent, text) {
    const btn = button(parent,'Copy',async () => {
      try {
        await navigator.clipboard.writeText(text);
        btn.textContent = 'Copied';
      } catch {
        btn.textContent = 'Select text to copy';
      }
      setTimeout(() => { btn.textContent = 'Copy'; btn.prepend(icon('copy')); },1600);
    });
    btn.prepend(icon('copy'));
  }
  function command(text, parent = root) {
    const row = add(parent,'div',undefined,'wb-command');
    row.append(icon('terminal'));
    add(row,'pre',text);
    copyButton(row,text);
  }
  function cards(entries, parent = root) {
    const grid = add(parent,'div',undefined,'wb-cards');
    const icons = {Files:'file','Symbols & files':'layers',Dependencies:'graph',Routes:'api',
      'Failed tests':'errors',Coverage:'gauge',CI:'ci','Unstable tests':'tests',Requests:'performance',
      'CPU · 1 core':'memory','RSS · MiB':'layers',Queue:'jobs','Mean · ms':'slow_queries',
      Score:'gauge',Killed:'ci',Survived:'mutations',Inconclusive:'errors'};
    for (const [label,value,target] of entries) {
      const card = add(grid,target ? 'a' : 'div');
      if (target) { card.href = '/__soli/'+target; card.append(icon('arrow')); }
      const badge = add(card,'i');
      badge.append(icon(icons[label] || ['overview','bars','layers','graph'][grid.childElementCount%4]));
      add(card,'span',label);
      const metric = add(card,'strong',show(value));
      if (value === 'failed' || (label === 'Failed tests' && value > 0)) metric.style.color = 'var(--bad)';
      if (value === 'verified') metric.style.color = 'var(--ok)';
    }
  }
  function filter(parent, placeholder, update) {
    const input = add(parent, 'input');
    input.type = 'search';
    input.placeholder = placeholder;
    input.setAttribute('aria-label', placeholder);
    input.oninput = () => update(input.value.trim().toLowerCase());
    return input;
  }
  function table(title, labels, rows, empty = 'No entries.', parent = root) {
    const box = panel(title, parent);
    add(box.firstChild,'span',rows.length,'wb-count');
    if (!rows.length) return note(empty, box);
    if (rows.length > 8) filter(box, 'Filter ' + rows.length + ' rows', query => draw(query));
    const area = add(box, 'div', undefined, 'wb-scroll');
    let col = -1, direction = 1;
    const collator = new Intl.Collator(undefined,{numeric:true,sensitivity:'base'});
    function draw(query) {
      area.replaceChildren();
      let matches = query ? rows.filter(row => row.map(show).join(' ').toLowerCase().includes(query)) : rows;
      if (!matches.length) return note('No matches.', area);
      const grid = add(area, 'table');
      grid.classList.toggle('wb-single',matches.length === 1);
      const head = add(add(grid, 'thead'), 'tr');
      if (col >= 0) {
        matches = matches.slice().sort((a,b) => {
          const left = show(a[col]), right = show(b[col]);
          const diff = Number(left.replace(/%$/,'')) - Number(right.replace(/%$/,''));
          return direction * (Number.isNaN(diff) ? collator.compare(left,right) : diff);
        });
      }
      labels.forEach((label,i) => {
        const th = add(head,'th');
        if (i === col) th.setAttribute('aria-sort',direction === 1 ? 'ascending' : 'descending');
        const sort = button(th,label,() => {
          direction = i === col ? -direction : 1;
          col = i;
          draw(query);
          area.querySelectorAll('th button')[i].focus({preventScroll:true});
        });
        add(sort,'span',i === col ? direction === 1 ? '↑' : '↓' : '↕');
      });
      const body = add(grid, 'tbody');
      let offset = 0;
      function more() {
        for (const row of matches.slice(offset, offset + 100)) {
          const tr = add(body, 'tr');
          row.forEach((cell,i) => {
            const td = add(tr,'td');
            td.dataset.label = labels[i];
            const val = Array.isArray(cell) ? cell.map(show).join(', ') || '—' :
              typeof cell === 'boolean' ? (cell ? 'Yes' : 'No') : show(cell);
            const status = /^(Status|Integrity|Resolved|Required)$/.test(labels[i]);
            if (status) {
              const color = /^(Yes|passed|verified|completed|ok)$/.test(val) ? 'good'
                : /^(failed|missing|modified|renamed|error)$/.test(val) ? 'bad' : 'neutral';
              add(td,'span',val,'wb-tag '+color);
            } else if (labels[i] === 'Assertion' && cell) {
              add(td,'code',val);
              copyButton(td,val);
            } else td.textContent = labels[i] === 'Date' ? date(cell) : val;
          });
        }
        offset += 100;
        if (offset < matches.length) button(area, 'Show more', e => { e.target.remove(); more(); });
      }
      more();
    }
    draw('');
  }
  function bars(title, entries, parent = root, ceiling = 0) {
    if (!entries.length) return;
    const box = panel(title, parent);
    const max = entries.reduce((m, [,v]) => Math.max(m, v), ceiling) || 1;
    for (const [label, value] of entries) {
      const row = add(box, 'div', undefined, 'wb-bar');
      add(row, 'span', label.replaceAll('_',' '));
      const bar = add(row, 'meter');
      bar.max = max;
      bar.value = value;
      bar.setAttribute('aria-label', label);
      add(row, 'b', number(value));
    }
  }
  function problem(data) {
    const error = data?.error || data?.reason || (data?.status === 'error' && 'Analysis unavailable');
    if (error) add(root, 'p', error, 'notice bad');
    return !!error;
  }
  function gaps(data) {
    const failures = list(data.parse_failures), skips = list(data.skipped_links);
    if (failures.length || skips.length || data.unresolved_calls) {
      note(`Partial analysis · ${failures.length} parse failures · ${skips.length} skipped links · ${data.unresolved_calls || 0} unresolved calls`);
      if (failures.length || skips.length) table('Analysis gaps', ['Issue','Source'], [
        ...failures.map(f => ['Parse failure',f]), ...skips.map(f => ['Skipped link',f])
      ]);
    }
  }
  function distribution(s, parent) {
    const box = panel('Source files by role',parent);
    const entries = Object.entries(s.files_by_role || {}).sort((a,b) => b[1]-a[1]);
    const total = s.files || 0;
    const remainder = total - entries.reduce((sum,[,n]) => sum+n,0);
    if (remainder > 0) entries.push(['Other',remainder]);
    if (!total) return note('No indexed files.',box);
    const layout = add(box,'div',undefined,'wb-ring-layout');
    const dial = add(layout,'div',undefined,'wb-ring');
    const chart = svg('svg',{viewBox:'0 0 120 120','aria-hidden':true});
    dial.append(chart);
    const amount = add(dial,'strong',total);
    const unit = add(dial,'span','files');
    const legend = add(layout,'div',undefined,'wb-legend');
    let offset = 0;
    entries.forEach(([label,n],i) => {
      const percent = n/total*100;
      const length = Math.max(percent*.8,percent-(entries.length > 1 ? .75 : 0));
      const color = 'var(--plot'+i%6+')';
      const arc = svg('circle',{cx:60,cy:60,r:48,fill:'none',stroke:color,'stroke-width':13,
        pathLength:100,'stroke-dasharray':length+' '+(100-length),'stroke-dashoffset':-offset});
      offset += percent;
      chart.append(arc);
      const row = button(legend,label,() => select(row.getAttribute('aria-pressed') !== 'true'));
      row.style.setProperty('--swatch',color);
      add(row,'b',n);
      function select(active) {
        for (const item of legend.children) item.setAttribute('aria-pressed','false');
        for (const item of chart.children) item.style.opacity = !active || item === arc ? 1 : .22;
        row.setAttribute('aria-pressed',active);
        amount.textContent = active ? number(percent)+'%' : total;
        unit.textContent = active ? label : 'files';
      }
      arc.onclick = () => row.click();
    });
  }
  function chartLines(map) {
    const layer = svg('svg',{class:'wb-lines','aria-hidden':true});
    map.prepend(layer);
    const center = map.querySelector('.wb-focus');
    const area = map.getBoundingClientRect();
    const c = center.getBoundingClientRect();
    const vertical = matchMedia('(max-width:720px)').matches;
    map.querySelectorAll('.wb-side').forEach((side,i) => {
      const clip = side.getBoundingClientRect();
      for (const entry of side.querySelectorAll('button')) {
        const b = entry.getBoundingClientRect();
        const mid = b.top+b.height/2;
        if (mid < clip.top || mid > clip.bottom) continue;
        const x = (vertical ? c.left+c.width/2 : i ? c.right : c.left)-area.left;
        const y = (vertical ? i ? c.bottom : c.top : c.top+c.height/2)-area.top;
        const xx = (vertical ? b.left+b.width/2 : i ? b.left : b.right)-area.left;
        const yy = (vertical ? i ? b.top : b.bottom : mid)-area.top;
        const hx = (x+xx)/2, hy = (y+yy)/2;
        const controls = vertical ? [x,hy,xx,hy] : [hx,y,hx,yy];
        layer.append(svg('path',{d:`M${x} ${y} C${controls.join(' ')} ${xx} ${yy}`,
          stroke:'currentColor',fill:'none','stroke-width':1.6}));
        for (const [cx,cy] of [[x,y],[xx,yy]]) layer.append(svg('circle',{cx,cy,r:3,fill:'currentColor'}));
        if (vertical) break;
      }
    });
  }
  let graphObserver;
  function wireGraph(map) {
    graphObserver?.disconnect();
    let frame;
    function draw() {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => {
        if (!map.querySelector('.wb-focus')) return;
        map.querySelector('.wb-lines')?.remove();
        chartLines(map);
      });
    }
    graphObserver = new ResizeObserver(draw);
    graphObserver.observe(map);
    map.querySelectorAll('.wb-side').forEach(side => { side.onscroll = draw; });
    draw();
  }
  function trendPlot(chart, samples, metric) {
    chart.replaceChildren();
    const points = samples.map(s => s[metric]);
    if (!points.some(Number.isFinite)) {
      return note(samples.length ? 'Waiting for measurements. Visit an app route to record latency.' : 'Collecting a second sample…',chart);
    }
    const peak = Math.max(...points.filter(Number.isFinite));
    const max = peak || 1;
    const plot = svg('svg',{viewBox:'0 0 900 144',preserveAspectRatio:'none','aria-hidden':true});
    chart.append(plot);
    const gradient = svg('linearGradient',{id:'wb-fill',gradientUnits:'userSpaceOnUse',x1:0,x2:0,y1:0,y2:144});
    for (const [offset,opacity] of [[0,.32],[1,0]]) {
      gradient.append(svg('stop',{offset,'stop-color':'currentColor','stop-opacity':opacity}));
    }
    plot.append(gradient);
    const readout = add(chart,'output');
    const overlay = add(chart,'div',undefined,'wb-scrub');
    const x = i => (i+.5)*900/points.length;
    const y = n => 136-n/max*126;
    const read = i => { readout.textContent = samples[i][0]+'   ·   '+number(points[i]); };
    read(points.length-1);
    points.forEach((v,i) => {
      const hit = button(overlay,'',() => read(i));
      hit.setAttribute('aria-label',samples[i][0]+' · '+number(v));
      hit.onmouseenter = hit.onfocus = () => read(i);
      if (!Number.isFinite(v)) return;
      if (Number.isFinite(points[i-1])) {
        const line = `M${x(i-1)} ${y(points[i-1])} L${x(i)} ${y(v)}`;
        plot.append(svg('path',{d:line+` V144 H${x(i-1)} Z`,fill:'url(#wb-fill)'}));
        plot.append(svg('path',{d:line,stroke:'currentColor','stroke-width':2.5,'vector-effect':'non-scaling-stroke'}));
      }
      hit.style.setProperty('--y',y(v)/144*100+'%');
      hit.classList.add('sample');
    });
    add(chart,'small','Peak   '+number(peak));
  }
  function overview(data) {
    if (problem(data)) return;
    const s = data.summary || {}, runs = list(data.history?.runs), last = runs[0];
    cards([['Files',s.files,'graph'],['Symbols & files',s.nodes,'graph'],['Dependencies',s.edges,'graph'],
      ['Routes',s.nodes_by_kind?.route || 0,'api']]);
    gaps(data);
    const split = add(root,'div',undefined,'wb-split');
    distribution(s,split);
    bars('Dependencies by kind',Object.entries(s.edges_by_kind || {}),split);
    problem(data.history);
    const box = panel('Latest recorded checks');
    const link = add(box.firstChild,'a','CI history ↗');
    link.href = '/__soli/ci';
    if (!last) { note('Record a CI run to see coverage and test results.',box); command('soli ci --record',box); }
    else {
      add(box.firstChild,'small',date(last.at));
      cards([['CI',last.status,'ci'],['Failed tests',last.failed,'tests'],['Coverage',percent(last.coverage),'ci'],
        ['Unstable tests',list(data.history.unstable_tests).length,'ci']],box);
    }
  }
  function graph(data) {
    if (problem(data)) return;
    const nodes = list(data.nodes), edges = list(data.edges);
    const byKey = new Map(nodes.map(n => [n.key,n]));
    if (!nodes.length) return note('No indexed sources.');
    gaps(data);
    const box = panel(`Dependency explorer · ${nodes.length} nodes · ${edges.length} edges`);
    const choices = add(box,'div',undefined,'wb-choices');
    const select = add(choices,'select');
    select.setAttribute('aria-label','Focused symbol');
    const name = n => n.kind === 'route' ? n.name : n.qualified_name || n.name;
    const input = filter(choices,'Find a route, file or symbol',query => populate(query));
    choices.prepend(input);
    const trail = [];
    const back = button(choices,'Back',() => focus(trail.pop(),false));
    back.prepend(icon('back'));
    const map = add(box,'div',undefined,'wb-map');
    let active;
    const details = add(box,'div');
    function focus(key, remember = true) {
      if (remember && active && active !== key && byKey.has(key)) {
        trail.push(active);
        if (trail.length > 100) trail.shift();
      }
      back.disabled = !trail.length;
      active = key;
      const current = byKey.get(key);
      map.replaceChildren();
      details.replaceChildren();
      if (!current) return note('No matching symbol.',details);
      if (select.value !== key) {
        select.prepend(new Option(name(current),key));
        select.value = key;
      }
      const incoming = edges.filter(e => e.to === key), outgoing = edges.filter(e => e.from === key);
      function side(title, links, prop) {
        const col = add(map,'div',undefined,'wb-side');
        add(col,'span',title + ' · ' + links.length);
        for (const edge of links.slice(0,40)) {
          const next = byKey.get(edge[prop]);
          if (next) {
            const b = button(col,name(next),() => focus(next.key));
            b.prepend(icon(next.kind === 'file' ? 'file' : 'api'));
            add(b,'small',edge.edge_kind.replaceAll('_',' '));
          }
        }
        if (!links.length) add(col,'small','No links');
        if (links.length > 40) add(col,'small','First 40 shown. Search all links below.');
      }
      side('Incoming',incoming,'from');
      const center = add(map,'div',undefined,'wb-focus');
      center.append(icon('graph'));
      add(center,'small',current.kind);
      add(center,'strong',name(current));
      add(center,'small',(current.file || 'External') + (current.line ? ':'+current.line : ''));
      side('Outgoing',outgoing,'to');
      wireGraph(map);
      table('Direct links',['From','Relationship','To','Source'],[...new Set([...incoming,...outgoing])].map(e =>
        [e.from,e.edge_kind,e.to,e.file + (e.line ? ':'+e.line : '')]),'Isolated symbol.',details);
    }
    function populate(query) {
      const matches = nodes.filter(n => [n.name,n.qualified_name,n.file,n.kind].join(' ').toLowerCase().includes(query));
      select.replaceChildren();
      for (const n of matches.slice(0,500)) select.add(new Option(n.kind+' · '+name(n),n.key));
      if (matches.length > 500) select.add(new Option('Refine search for more…',''));
      focus((matches.find(n => n.kind === 'route') || matches[0])?.key);
    }
    select.onchange = () => focus(select.value);
    populate('');
  }
  function impact(data) {
    command('soli impact --changed --json');
    if (problem(data)) return;
    const changes = list(data.changes);
    cards([['Changed files',changes.length],['Routes now',list(data.current?.routes).length],
      ['Routes at HEAD',list(data.previous?.routes).length],['Unindexed',list(data.unindexed).length]]);
    table('Working tree',['Area','Change','File'],changes.map(c => [c.area,c.kind,c.file]),'No changes detected.');
    for (const [title,part] of [['Working tree dependents',data.current],['HEAD dependents',data.previous]]) {
      if (!part) continue;
      gaps(part);
      table(title,['Depth','Kind','Name','Source','Via'],list(part.dependents).map(d => [d.depth,d.kind,d.name,d.file,d.via?.symbol]));
    }
    if (data.unindexed?.length) table('Outside the index',['Entry'],data.unindexed.map(x => [x]));
  }
  function history(data, mutation = false) {
    if (problem(data)) return;
    const runs = list(data?.runs);
    const metric = mutation ? 'score' : 'coverage';
    bars(mutation ? 'Score (%) · newest first' : 'Coverage (%) · newest first',
      runs.slice(0,10).filter(r => Number.isFinite(r[metric])).map(r => [date(r.at),r[metric]]),root,100);
    if (mutation) {
      table('Recorded runs',['Date','Status','Killed','Selected','Score','New survivors'],
        runs.map(r => [r.at,r.status,r.killed,r.selected,percent(r.score),r.new_survivors]),'No mutation runs recorded.');
    } else {
      table('Recorded runs',['Date','Status','Scope','Tests','Failed','Coverage','Δ pp','Time (ms)'],
        runs.map(r => [r.at,r.status,r.selection,r.tests,r.failed,percent(r.coverage),number(r.coverage_delta_pp),r.elapsed_ms]),
        'No CI runs recorded.');
      if (runs.length) table('Unstable tests',['Test','File','Status changes'],
        list(data.unstable_tests).map(t => [t.name,t.file,t.changes]),'No recorded status changes.');
    }
  }
  function ci({plan,history: runs}) {
    if (!problem(plan)) {
      const summary = plan.test_plan?.summary;
      cards([['Profile',plan.profile],['Selection',plan.selection],['Selected files',summary?.selected_files],['Eligible files',summary?.eligible_files]]);
      table('Check plan',['Step','Scope','Required','Status'],list(plan.steps).map(s => [s.id,s.scope,s.required,s.status]));
      if (plan.test_plan?.fallback_reason) note('Full suite fallback · '+plan.test_plan.fallback_reason);
      if (plan.diagnostics?.length) table('Diagnostics',['Message'],plan.diagnostics.map(d => [d]));
    }
    add(root,'a','Open test runner').href='/__soli/runner';
    history(runs);
    command('soli ci --record');
  }
  function mutations({report,history: runs}) {
    command('soli test --mutation --suggest --record --json > soli-mutations.json');
    if (!report) note('Save a report in the project root to see individual survivors.');
    else if (!problem(report)) {
      if (!Array.isArray(report.mutations)) note('Expected a mutation report in soli-mutations.json.');
      else {
        cards([['Score',percent(report.score)],['Killed',report.killed],['Survived',report.survived],['Inconclusive',report.inconclusive]]);
        table('Survivors · soli-mutations.json',['File','Line','Change','Suggestion','Assertion'],
          report.mutations.filter(m => m.status === 'survived').map(m => [m.file,m.line,
            show(m.from)+' → '+show(m.to),m.suggestion?.message,m.suggestion?.assertion]),'No reported survivors.');
      }
    }
    history(runs,true);
  }
  function security(data) {
    if (problem(data)) return;
    const s = data.summary || {};
    cards([['Routes',s.routes],['Middleware',s.middleware],['Before actions',s.before_actions],['Policies',s.policies]]);
    gaps(data);
    table('Route inventory',['Route','Handler','Resolved','Scoped middleware','Helper calls'],
      list(data.routes).map(r => [r.route,r.handler,r.action_resolved,r.scoped_middleware,r.helper_calls]));
    for (const [label,rows] of [['Middleware',data.middleware],['Before actions',data.before_actions],
      ['Policies',data.policies],['Ambiguous routes',data.ambiguous_routes],['Dynamic middleware lines',data.dynamic_middleware_lines]]) {
      if (rows?.length) table(label,['Declaration'],rows.map(r => [r]));
    }
    table('Model protections',['Model','Declarations'],Object.entries(data.model_protections || {}));
  }
  function api(spec) {
    if (problem(spec)) return;
    const ops = Object.entries(spec.paths || {}).flatMap(([path,items]) =>
      Object.entries(items).filter(([method]) => /^(get|put|post|patch|delete|head|options|trace)$/.test(method))
        .map(([method,op]) => [method.toUpperCase(),path,op,items.parameters]));
    const box = panel((spec.info?.title || 'OpenAPI')+' · '+ops.length+' operations');
    add(box.firstChild,'a','Open playground').href='/__soli/playground';
    add(box,'a','Open full reference ↗').href = '/openapi';
    const input = filter(box,'Filter by method, path, tag or operation',query => draw(query));
    const methods = add(box,'div',undefined,'wb-tabs');
    let selected = 'All';
    for (const verb of new Set(['All',...ops.map(row => row[0])])) {
      const tab = button(methods,verb,() => {
        selected = verb;
        for (const el of methods.children) el.setAttribute('aria-pressed',el === tab);
        draw(input.value.trim().toLowerCase());
      });
      tab.setAttribute('aria-pressed',verb === selected);
    }
    const rows = add(box,'div');
    function draw(query) {
      rows.replaceChildren();
      for (const [method,path,op,shared] of ops) {
        if (selected !== 'All' && method !== selected) continue;
        if (![method,path,op.summary,op.operationId,op.tags].join(' ').toLowerCase().includes(query)) continue;
        const item = add(rows,'details');
        const summary = add(item,'summary');
        add(summary,'b',method).dataset.verb = method;
        add(summary,'code',path);
        add(summary,'span',op.summary || op.operationId);
        item.ontoggle = () => {
          if (item.open && item.children.length === 1) {
            const source = JSON.stringify({pathParameters:shared,...op},null,2);
            copyButton(item,source);
            add(item,'pre',source);
          }
        };
      }
      if (!rows.children.length) note('No matching operations.',rows);
    }
    draw('');
  }
  function migrations(data) {
    command('soli db:migrate verify --json');
    if (!data) {
      note('Verification reads the configured database. It does not apply or roll back migrations.');
      return;
    }
    if (problem(data)) return note('Check your database connection and migration history. Run the command above for details.');
    const rows = list(data.entries);
    cards([['Status',data.status],['Files & records',rows.length],
      ['Pending',rows.filter(r => r.integrity === 'pending').length],['Issues',data.failures]]);
    table('Migration ledger',['Connection','Version','Name','Integrity'],rows.map(r => [r.connection,r.version,r.name,r.integrity]));
  }
  async function metrics() {
    const res = await fetch('/_metrics',{cache:'no-store',redirect:'error'});
    if (!res.ok) throw Error('Metrics unavailable. Check SOLI_METRICS and /_metrics access. For a protected endpoint use soli perf --live with your credentials.');
    const values = {}, routes = new Map();
    for (const line of (await res.text()).split('\n')) {
      const match = /^(soli_[a-z0-9_]+)(?:\{(.*)\})?\s+(\S+)$/.exec(line);
      if (!match || !Number.isFinite(+match[3])) continue;
      const [,key,labels,value] = match;
      if (!labels) values[key.slice(5)] = +value;
      else if (/^soli_http_request_duration_seconds_(count|sum)$/.test(key)) {
        const method = /method="([^"]*)"/.exec(labels)?.[1];
        const route = /route="([^"]*)"/.exec(labels)?.[1];
        const id = method+' '+route;
        const row = routes.get(id) || {count:0,sum:0};
        row[key.endsWith('count') ? 'count' : 'sum'] += +value;
        routes.set(id,row);
      }
    }
    return {values,routes};
  }
  async function memory(data) {
    const box = panel('HTTP retention · since startup');
    try {
      const {values:v} = await metrics();
      if (v.http_retention_requests_total == null) note('Start with SOLI_HTTP_RETENTION=1 to collect HTTP retention counters.',box);
      else cards(['requests','created','retained','cycles','skipped','rechecked','survived'].map(k => [k,v['http_retention_'+k+'_total']]),box);
    } catch (error) { note(error.message,box); }
    command('soli import.sl --profile=retained');
    if (!data) return note('Replace import.sl with your script. Save soli-retained.json at the project root, then refresh.');
    if (problem(data)) return;
    if (!Array.isArray(data.sites)) return note('Expected a retained profile in soli-retained.json.');
    const profile = panel('Script profile · soli-retained.json');
    cards([['Created',data.created],['Retained',data.retained],['In cycles',data.cyclic_instances],
      ['Downstream',data.downstream],['Skipped',data.skipped]],profile);
    const cycles = list(data.cycle_paths);
    if (cycles.length) {
      const box = panel('Cycle paths');
      for (const path of cycles) {
        const row = add(box,'div',undefined,'wb-cycle');
        for (const label of list(path)) {
          if (row.children.length) add(row,'b','→');
          button(row,label,() => { search.value = label.split('#')[0]; search.dispatchEvent(new Event('input')); });
        }
      }
    }
    const search = filter(profile,'Filter sites by class or file',draw);
    const sites = add(profile,'div');
    function draw(query) {
      sites.replaceChildren();
      table('Allocation sites',['Class','Source','Created','Retained','Direct','Closure','Indirect','Downstream'],
        data.sites.filter(s => [s.class,s.file,s.class+'@'+s.file+':'+s.line].join(' ').toLowerCase().includes(query)).map(s =>
          [s.class,s.file+':'+s.line,s.created,s.retained,s.direct_cycles,s.closure_cycles,s.indirect_cycles,s.downstream]),
        'No matching sites.',sites);
    }
    draw('');
  }
  let prior, baseline;
  const samples = [];
  async function performancePage() {
    const {values:v,routes} = await metrics();
    const previous = prior?.values;
    if (previous && previous.metrics_start_time_seconds !== v.metrics_start_time_seconds) {
      prior = baseline = undefined;
      samples.length = 0;
    }
    const dt = v.metrics_elapsed_seconds - prior?.values.metrics_elapsed_seconds;
    const cpu = dt > 0 ? (v.process_cpu_seconds_total - previous.process_cpu_seconds_total) * 100 / dt : null;
    const rows = [...routes].filter(([,r]) => r.count).map(([name,r]) => {
      const old = prior?.routes.get(name);
      const n = r.count - (old?.count || 0);
      const avg = n > 0 ? 1000 * (r.sum - (old?.sum || 0)) / n : null;
      const base = baseline?.get(name);
      return {name,count:r.count,n,avg,total:r.sum*1000/r.count,base,delta:base && avg != null ? (avg/base-1)*100 : null};
    }).sort((a,b) => b.total-a.total);
    const count = rows.reduce((acc,r) => acc + r.n,0);
    const latency = count ? rows.reduce((acc,r) => acc + r.avg*r.n,0) / count : null;
    const rss = v.process_resident_memory_bytes/1048576;
    if (prior) {
      samples.push([new Date().toLocaleTimeString(),latency,cpu,rss]);
      if (samples.length > 30) samples.shift();
    }
    prior = {values:v,routes};
    root.replaceChildren();
    cards([['Requests',v.http_requests_total],['CPU · 1 core',percent(cpu)],['RSS · MiB',number(rss)],
      ['Queue',show(v.http_queue_depth)+' / '+show(v.http_queue_capacity)],['Mean · ms',number(latency)]]);
    const box = panel('Recent samples');
    const select = add(box.firstChild,'select');
    select.setAttribute('aria-label','Trend metric');
    for (const [i,label] of ['Mean latency (ms)','CPU (%)','RSS (MiB)'].entries()) select.add(new Option(label,i+1));
    select.value = trend;
    select.onchange = () => { trend = select.value; draw(); select.blur(); };
    const chart = add(box,'div',undefined,'wb-chart');
    function draw() { trendPlot(chart,samples,trend); }
    draw();
    const controls = add(box,'div',undefined,'wb-baseline');
    button(controls,baseline ? 'Reset baseline' : 'Set baseline',() => {
      baseline = new Map(rows.map(r => [r.name,r.total]));
      load();
    }).disabled = !rows.length;
    note(baseline ? 'Change compares the latest interval with the saved per-route mean. Positive values indicate slower responses.' :
      'Save cumulative route means for this tab to compare later intervals.',controls);
    table('Route timings',['Route','Requests','Mean (ms)','Interval (ms)','Baseline (ms)','Change'],
      rows.map(r => [r.name,r.count,number(r.total),number(r.avg),number(r.base),percent(r.delta)]),
      'No timed routes. Set SOLI_METRICS=1 and visit your application.');
  }
  function choice(parent, label, options) {
    const select = add(parent,'select');
    select.setAttribute('aria-label',label);
    for (const [value,text] of options) select.add(new Option(text,value));
    return select;
  }
  function field(parent,label,placeholder,multi=false) {
    const container = add(parent,'label',label,'wb-field');
    const el = add(container,multi ? 'textarea' : 'input');
    el.placeholder = placeholder;
    el.autocomplete = 'off';
    el.spellcheck = false;
    return el;
  }
  async function jsonFetch(url, body) {
    const headers = {'X-Soli-Console':'1'};
    const opts = {headers,redirect:'error',cache:'no-store',mode:'same-origin'};
    if (body) {
      headers['Content-Type']='application/json';
      opts.method='POST';
      opts.body=JSON.stringify(body);
    }
    const response = await fetch(url,opts);
    if (response.status === 413) throw Error('Action exceeds 64 KiB.');
    const data = await response.json();
    if (!response.ok || data?.error) throw Error(data?.error || 'Request failed · '+response.status);
    return data;
  }
  async function action(parent,task) {
    if (parent.getAttribute('aria-busy') === 'true') return;
    parent.setAttribute('aria-busy','true');
    const controls = [...parent.querySelectorAll('button,input,textarea,select')].filter(el=>!el.disabled);
    controls.push(refresh);
    controls.forEach(el => {el.disabled=true;});
    parent.querySelector('.wb-failure')?.remove();
    try { await task(); }
    catch (error) { add(parent,'p',error.message,'notice bad wb-failure'); }
    finally {
      controls.forEach(el => {el.disabled=false;});
      parent.setAttribute('aria-busy','false');
    }
  }
  function statusBadge(parent,status) {
    add(parent,'b',status,'wb-tag '+(status >= 400 ? 'bad' : status >= 300 ? 'neutral' : 'good'));
  }
  const ms = us => number(us/1000);
  function traffic(data) {
    const live = page === 'logs';
    let events = list(data.requests), stopped=false, polling=false, current;
    const bar = panel(live ? 'HTTP stream' : 'Recent requests');
    const filters = add(bar,'div',undefined,'wb-filters');
    const search = filter(filters,'Filter method, path or handler',render);
    const status = choice(filters,'Status range',[['','All statuses'],['2','2xx'],['3','3xx'],['4','4xx'],['5','5xx'],['warn','Warnings']]);
    status.onchange=render;
    const area = add(bar,'div',undefined,'wb-feed');
    const summary = add(bar,'small');
    const details = add(root,'div',undefined,'wb-stack');
    function render() {
      const match = search.value.toLowerCase();
      const shown = events.filter(row => [row.method,row.path,row.route].join(' ').toLowerCase().includes(match)
        && (status.value === 'warn' ? row.warnings : String(row.status).startsWith(status.value)));
      summary.textContent = `${shown.length} shown · last ${data.capacity} requests · newest first`;
      const scroll = area.scrollTop;
      area.replaceChildren();
      if (!shown.length) note(events.length ? 'No matching requests.' : 'Visit an application route to capture traffic.',area);
      for (const row of shown) {
        const link=add(area,'a',undefined,'wb-event');
        link.href='/__soli/requests#'+encodeURIComponent(row.id);
        link.setAttribute('aria-current',String(current===row.id));
        if (!live) link.onclick = e => {e.preventDefault(); window.history.replaceState(null,'',link.href); inspectRequest(row.id,true);};
        add(link,'time',new Date(row.at).toLocaleTimeString());
        statusBadge(link,row.status);
        add(link,'b',row.method);
        const info=add(link,'div',row.path);
        add(info,'small',show(row.route)+(row.warnings ? ' · '+row.warnings+' warning(s)' : ''));
        add(link,'small',row.query_count+' DB · '+row.outgoing+' HTTP');
        add(link,'code',ms(row.elapsed_us)+' ms');
      }
      area.scrollTop=scroll;
    }
    const detailUrl=id=>'/__solidev/requests/'+encodeURIComponent(id);
    async function inspectRequest(id,scroll) {
      current=id;
      render();
      details.replaceChildren();
      try {
        const req=await jsonFetch(detailUrl(id));
        if (id!==current) return;
        const box=panel(req.method+' '+req.path,details);
        if (scroll) box.scrollIntoView({block:'start'});
        cards([['HTTP status',req.status],['Duration · ms',ms(req.elapsed_us)],['Queries',req.query_count],
          ['N+1 groups',req.performance?.n_plus_one_groups]],box);
        const result=add(box,'div',undefined,'wb-stack');
        button(box,'Replay request',() => {
          if (!confirm('Replay '+req.method+' '+req.path+' with captured credentials? This can change application data.')) return;
          action(box,async()=>{
            result.replaceChildren();
            note('Replaying…',result);
            try {
              const res=await fetch('/__solidev/replay/'+encodeURIComponent(id),{
                method:'POST',redirect:'manual',mode:'same-origin',credentials:'omit',signal:AbortSignal.timeout(30000)});
              const next=res.headers.get('X-Soli-Request-Id');
              await res.body?.cancel();
              if (!next) throw Error('No replay snapshot returned. Check the live log for redirects or an expired request.');
              const after=await jsonFetch(detailUrl(next));
              result.replaceChildren();
              table('Replay comparison',['Measure','Original','Replay','Difference'],[
                ['Status',req.status,after.status,'—'],
                ['Time (ms)',ms(req.elapsed_us),ms(after.elapsed_us),ms(after.elapsed_us-req.elapsed_us)],
                ['Queries',req.query_count,after.query_count,after.query_count-req.query_count]
              ],'',result);
              add(result,'a','Inspect replay').href='/__soli/requests#'+encodeURIComponent(next);
              result.lastChild.onclick=e=>{e.preventDefault();location.hash=encodeURIComponent(next);load();};
            } catch (e) { result.replaceChildren(); throw e; }
          });
        }).className='wb-primary';
        bars('Timing breakdown · ms',list(req.phases).map(p=>[p.name,ms(p.us)]),details);
        for (const warning of list(req.warnings)) note(warning,details);
        table('Database queries',['Statement','Time (ms)','Loaded'],list(req.queries).map(q=>[q.statement,number(q.duration_ms),q.documents_instantiated]),'No queries.',details);
        if (req.http?.length) table('Outbound calls',['Method','URL','Status','Time (ms)'],req.http.map(h=>[h.method,h.url,h.status,number(h.duration_ms)]),'',details);
      } catch (error) { if (id===current) note(error.message,details); }
    }
    render();
    if (!live) {
      const id=location.hash.slice(1) || events[0]?.id;
      if (id) return inspectRequest(id,false);
      return;
    }
    const toggle=button(filters,'Pause',()=>{
      stopped=!stopped;
      toggle.textContent=stopped?'Resume':'Pause';
      toggle.setAttribute('aria-pressed',String(stopped));
      if (!stopped) poll();
    });
    toggle.classList.add('wb-live');
    async function poll() {
      if (document.hidden || stopped || polling || !bar.isConnected) return;
      polling=true;
      try {
        const next=await jsonFetch(location.pathname+'?data');
        if (!stopped && !area.contains(document.activeElement)) {
          events=list(next.requests);
          render();
        }
      } catch {summary.textContent='Connection lost · retrying';}
      finally {polling=false;}
    }
    clearInterval(feedTimer);
    feedTimer=setInterval(poll,2000);
  }
  let feedTimer;

  async function readPreview(response) {
    if (!response.body) return '';
    const reader=response.body.getReader(), decoder=new TextDecoder();
    let remaining=65536, text='';
    try {
      while (remaining>0) {
        const {value,done}=await reader.read();
        if (done) return text+decoder.decode();
        text+=decoder.decode(value.subarray(0,remaining),{stream:true});
        remaining-=value.length;
      }
      return text+decoder.decode()+'\n… Preview limited to 64 KiB';
    } finally {await reader.cancel();}
  }
  function playground(spec) {
    const operations=Object.entries(spec.paths || {}).flatMap(([path,items])=>
      Object.entries(items).filter(([method])=>/^(get|post|put|patch|delete|head|options)$/.test(method))
        .map(([method,op])=>({path,method:method.toUpperCase(),op})));
    if (!operations.length) return note('No documented operations available.');
    const box=panel('Request');
    const select=choice(box,'Operation',operations.map(({method,path},i)=>[i,method+'  '+path]));
    const form=add(box,'div',undefined,'wb-stack');
    const output=add(root,'div',undefined,'wb-stack');
    add(box.firstChild,'a','API reference').href='/__soli/api';
    function configure() {
      form.replaceChildren();
      output.replaceChildren();
      const {path,method,op}=operations[select.value];
      if (op.summary) note(op.summary,form);
      const params=new Map();
      for (const [,name] of path.matchAll(/\{([^{}]+)\}/g)) {
        if (!params.has(name)) params.set(name,field(form,'Path · '+name,name));
      }
      const query=field(form,'Query string','page=1&limit=10');
      const body=['POST','PUT','PATCH','DELETE'].includes(method) ? field(form,'JSON body','{}',true) : null;
      const csrf=body ? field(form,'X-CSRF-Token (optional)','Current session token') : null;
      if (csrf) csrf.type='password';
      button(form,'Send '+method,()=>action(box,async()=>{
        output.replaceChildren();
        const target=path.replace(/\{([^{}]+)\}/g,(_,name)=>{
          const val=params.get(name).value.trim();
          if (!val || val==='.' || val==='..') throw Error('Provide a valid '+name+'.');
          return encodeURIComponent(val);
        });
        const url=new URL(target,location.origin);
        if (url.origin!==location.origin || !target.startsWith('/') || target.startsWith('//') ||
          target.includes('\\') || url.pathname!==target || /^\/__/.test(decodeURIComponent(url.pathname))) throw Error('Only local application routes are allowed.');
        url.search=new URLSearchParams(query.value.replace(/^\?/,'')).toString();
        const opts={method,mode:'same-origin',credentials:'same-origin',redirect:'manual',
          headers:{Accept:'application/json'},cache:'no-store',signal:AbortSignal.timeout(30000)};
        if (body?.value.trim()) {
          JSON.parse(body.value);
          opts.body=body.value;
          opts.headers['Content-Type']='application/json';
        }
        if (csrf?.value) opts.headers['X-CSRF-Token']=csrf.value;
        if (body && !confirm('Send '+method+' '+url.pathname+' using your current session? This can change data.')) return;
        const start=performance.now();
        const res=await fetch(url,opts);
        const result=panel('Response',output);
        if (res.type==='opaqueredirect') return note('Redirect received. The destination was not followed.',result);
        statusBadge(result.firstChild,res.status);
        add(result.firstChild,'small',number(performance.now()-start)+' ms');
        const id=res.headers.get('X-Soli-Request-Id');
        if (id) add(result,'a','Inspect request').href='/__soli/requests#'+encodeURIComponent(id);
        const raw=await readPreview(res);
        let text=raw;
        try {text=JSON.stringify(JSON.parse(raw),null,2);} catch { /* plain text or truncated */ }
        add(result,'pre',text || 'Empty response');
        if (raw) copyButton(result,raw);
      })).className='wb-primary';
    }
    select.onchange=configure;
    configure();
  }
  async function database(settings) {
    if (!settings.collections.length) {
      const help=panel('Enable document access');
      note('Set a comma-separated list of development collections before starting the server. Writes are disabled by default.',help);
      command('SOLI_DEV_COLLECTIONS=orders,products soli serve . --dev',help);
      return;
    }
    const box=panel(settings.adapter);
    add(box.firstChild,'span',settings.writable?'Write access':'Read only','wb-tag neutral');
    const tools=add(box,'div',undefined,'wb-filters');
    const collection=choice(tools,'Collection',settings.collections.map(c=>[c,c]));
    const view=add(box,'div',undefined,'wb-stack');
    const editor=add(box,'div',undefined,'wb-stack');
    const notice=add(box,'div',undefined,'wb-note');
    let offset=0;
    const execute=(op,args)=>jsonFetch(location.pathname,{op,collection:collection.value,...args});
    function edit(row) {
      editor.replaceChildren();
      const create=!row;
      const form=panel(create?'New document':'Document · '+row._key,editor);
      const key=field(form,'Key','e.g. order-42');
      key.value=row?._key || '';
      key.disabled=!create;
      const doc=field(form,create?'Fields · JSON':'Fields to merge · JSON','{}',true);
      const fields=Object.entries(row || {}).filter(([k])=>!k.startsWith('_'));
      doc.value=JSON.stringify(Object.fromEntries(fields),null,2);
      doc.readOnly=!settings.writable;
      const actions=add(form,'div',undefined,'wb-tabs');
      if (settings.writable) {
        note('Direct database writes bypass model validations and callbacks. Omitted fields are preserved on update.',form);
        function save(op) {
          action(box,async()=>{
            const payload={key:key.value};
            if (op!=='delete') payload.fields=JSON.parse(doc.value);
            const target=collection.value+'/'+key.value;
            if (!confirm(op.toUpperCase()+' '+target+'?')) return;
            await execute(op,payload);
            notice.textContent=op==='delete'?'Deleted '+target:'Saved '+target;
            await read();
          });
        }
        button(actions,create?'Create':'Save changes',()=>save(create?'create':'patch')).className='wb-primary';
        if (!create) button(actions,'Delete',()=>save('delete')).classList.add('danger');
      }
      button(actions,'Close',()=>editor.replaceChildren());
      form.scrollIntoView({block:'nearest'});
    }
    if (settings.writable) button(tools,'New document',()=>edit()).className='wb-primary';
    else note('Enable SOLI_DEV_DB_WRITE=1 only on disposable development data.',box);
    async function read() {
      editor.replaceChildren();
      view.replaceChildren();
      const data=await execute('list',{offset});
      const rows=list(data.rows);
      const pager=add(view,'div',undefined,'wb-tabs');
      button(pager,'Previous',()=>change(offset-25)).disabled=offset===0;
      add(pager,'span',rows.length ? `${offset+1}–${offset+rows.length}` : 'No documents');
      button(pager,'Next',()=>change(offset+25)).disabled=!data.more;
      if (!rows.length) return;
      const search=filter(view,'Search this page',render);
      const shelf=add(view,'div',undefined,'wb-documents');
      function render() {
        shelf.replaceChildren();
        for (const row of rows.filter(r=>show(r).toLowerCase().includes(search.value.toLowerCase()))) {
          const btn=button(shelf,show(row._key),()=>edit(row));
          btn.prepend(icon('file'));
          add(btn,'small',Object.keys(row).filter(k=>!k.startsWith('_')).join(' · '));
        }
        if (!shelf.childElementCount) note('No matching documents.',shelf);
      }
      render();
    }
    function change(next) {
      offset=next;
      notice.textContent='';
      return action(box,read);
    }
    collection.onchange=()=>change(0);
    await change(0);
  }
  function runner(data) {
    const box=panel('Run checks');
    note('These actions execute code from this checkout and save a local history entry. Run only trusted projects.',box);
    const buttons=add(box,'div',undefined,'wb-tabs');
    const result=add(root,'div',undefined,'wb-stack');
    const recent=add(root,'div',undefined,'wb-stack');
    function past(runs) {
      recent.replaceChildren();
      table('Recent CI runs',['Date','Status','Tests','Failed','Coverage'],
        list(runs).slice(0,8).map(r=>[r.at,r.status,r.tests,r.failed,percent(r.coverage)]),'No CI runs yet.',recent);
    }
    past(data.runs);
    for (const [job,label] of [['ci','Run CI & tests'],['mutations','Run mutations']]) {
      button(buttons,label,()=> {
        if (!confirm(label+' in this project? This executes project code.')) return;
        action(box,async()=>{
          result.replaceChildren();
          const progress=add(result,'p','Running checks…','wb-note');
          progress.setAttribute('role','status');
          const start=performance.now();
          const clock=setInterval(()=>{ progress.textContent=label+' · '+Math.floor((performance.now()-start)/1000)+' s'; },1000);
          let report;
          try { report=await jsonFetch(location.pathname,{job}); }
          finally {clearInterval(clock);progress.remove();}
          const summary=panel(label+' · '+show(report.status),result);
          if (job==='ci') {
            const steps=list(report.steps), counts=steps.find(s=>s.id==='test')?.counts;
            cards([['Tests',counts?.tests],['Failures',counts?.failed],['Coverage',percent(counts?.coverage)],['Time · ms',report.elapsed_ms]],summary);
            table('Checks',['Step','Status','Time (ms)','Reason'],steps.map(s=>[s.id,s.status,s.elapsed_ms,s.reason]),'No steps reported.',result);
            if (report.diagnostics?.length) table('Diagnostics',['Finding'],report.diagnostics.map(d=>[d]),'',result);
            past((await jsonFetch(location.pathname+'?data')).runs);
          } else {
            cards([['Score',percent(report.score)],['Killed',report.killed],['Survived',report.survived],['Inconclusive',report.inconclusive]],summary);
            table('Mutations',['File','Line','Change','Status','Assertion'],list(report.mutations).map(m=>
              [m.file,m.line,show(m.from)+' → '+show(m.to),m.status,m.suggestion?.assertion]),'No mutations reported.',result);
          }
          const detail=add(result,'details');
          add(detail,'summary','JSON report');
          add(detail,'pre',JSON.stringify(report,null,2));
        });
      }).className=job==='ci'?'wb-primary':'ghost';
    }
    add(buttons,'a','Individual scenarios').href='/__soli/tests';
    add(buttons,'a','Mutation history').href='/__soli/mutations';
  }
  let trend = '1', busy = false, paused = false;
  async function load() {
    if (busy) return;
    busy = refresh.disabled = true;
    root.setAttribute('aria-busy','true');
    try {
      if (page === 'performance') return await performancePage();
      const spec = page === 'api' || page === 'playground';
      const response = await fetch(spec ? '/openapi.json' : location.pathname+'?data',
        {cache:'no-store',redirect:'error',headers:{'X-Soli-Console':'1'}});
      if (!response.ok) throw Error(spec ? 'OpenAPI unavailable. Check SOLI_OPENAPI.' : 'Unable to load project data.');
      const data = await response.json();
      root.replaceChildren();
      if (page === 'debugger') return mountDebugger(data,{root,refresh,panel,add,button,field,choice,command,note});
      await ({database,runner,requests:traffic,logs:traffic,playground,overview,graph,impact,ci,mutations,memory,security,api,migrations})[page](data);
    } catch (error) {
      root.replaceChildren();
      add(root,'p',error.message,'notice bad');
    } finally {
      root.setAttribute('aria-busy','false');
      busy = refresh.disabled = false;
    }
  }
  navigation();
  refresh.onclick = load;
  if (page === 'migrations') {
    refresh.classList.add('wb-verify');
    refresh.textContent = 'Verify migrations';
    root.replaceChildren();
    migrations();
    root.setAttribute('aria-busy','false');
  } else { refresh.prepend(icon('refresh')); load(); }
  if (page === 'performance') {
    const live = button(refresh.parentElement,'Pause',() => {
      paused = !paused;
      live.textContent = paused ? 'Resume' : 'Pause';
      live.setAttribute('aria-pressed',String(paused));
      if (!paused) load();
    });
    live.classList.add('wb-live');
    setInterval(() => {
      if (!document.hidden && !paused && !root.querySelector('input:focus,select:focus,.wb-scroll:focus-within,.wb-chart:focus-within')) load();
    },3000);
  }
})();
