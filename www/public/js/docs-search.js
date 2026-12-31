// The same module runs in a worker, in a page without workers, and under Node.
function normalize(text) {
  return text.toLowerCase().normalize('NFKD').replace(/[\u0300-\u036f]/g, '')
    .replace(/[^a-z0-9_]+/g, ' ').trim();
}

function group(type) {
  if (type === 'post') return 'Blog';
  if (['section', 'page', 'guide', 'feature'].includes(type)) return 'Documentation';
  if (['operator', 'keyword', 'type'].includes(type)) return 'Language';
  return 'API & commands';
}

// Build the posting lists once. The engine receives only packed numeric arrays
// and one vocabulary, never HTML or the entire corpus on each keystroke.
export function createSearch(entries, sections, rank) {
  const rows = [];
  const lists = new Map();
  function add(item, body) {
    if (!item.path.startsWith('/docs/') && item.path !== '/docs') return;
    const counts = new Map();
    function index(text, weight) {
      if (!text) return;
      for (const word of text.split(' ')) {
        if (word && word.length <= 80) counts.set(word, (counts.get(word) || 0) + weight);
      }
    }
    const title = normalize(item.title);
    const signature = normalize((item.signature || '').split('(')[0]);
    const keywords = (item.keywords || []).map(normalize);
    index(title, 8);
    index(signature, 5);
    index(keywords.join(' '), 4);
    index(normalize(item.category || ''), 2);
    index(normalize(body || item.description || ''), 1);
    let length = 0;
    for (const [word, frequency] of counts) {
      if (!lists.has(word)) lists.set(word, []);
      lists.get(word).push(rows.length, frequency);
      length += frequency;
    }
    rows.push({ item, title, signature, keywords, length, body });
  }
  for (const entry of entries) add(entry);
  for (const [path, page, title, text] of sections) {
    add({ title, path, category: page, type: 'section' }, text);
  }
  const lengths = Int32Array.from(rows, r => r.length);
  const words = [...lists.keys()];
  const vocabulary = words.join('\n');
  const offsets = new Int32Array(words.length + 1);
  words.forEach((word, i) => { offsets[i + 1] = offsets[i] + lists.get(word).length; });
  const postings = new Int32Array(offsets[words.length]);
  words.forEach((word, i) => postings.set(lists.get(word), offsets[i]));
  lists.clear();

  // Preserve exact and prefix matches even when WebAssembly is disabled.
  function fallback(terms) {
    const scores = new Float64Array(rows.length);
    for (const term of terms) {
      const best = new Uint8Array(rows.length);
      words.forEach((word, i) => {
        const points = word === term ? 18 : term.length >= 2 && word.startsWith(term) ? 13 : 0;
        if (!points) return;
        for (let p = offsets[i]; p < offsets[i + 1]; p += 2) {
          const id = postings[p];
          best[id] = Math.max(best[id], points);
        }
      });
      best.forEach((v, i) => { scores[i] += v; });
    }
    return scores;
  }

  return function search(input) {
    const raw = input.trim().toLowerCase().slice(0, 160);
    if (!raw) return [];
    const query = normalize(raw);
    const terms = [...new Set(query.split(' ').filter(Boolean))].slice(0, 10);
    let scores;
    if (rank && terms.length) {
      try { scores = rank(vocabulary, offsets, postings, lengths, terms.join(' ')); }
      catch (error) {
        console.warn('Using basic documentation search', error);
        rank = null;
      }
    }
    scores ??= fallback(terms);
    const hits = [];
    rows.forEach(({item, title, signature, keywords, body}, i) => {
      const name = item.title.toLowerCase();
      let boost = 0;
      if (name === raw) boost = 150;
      else if (!query) {
        if (!name.startsWith(raw)) return;
        boost = 30;
      } else if (title === query || signature === query) boost = 100;
      else if (item.type === 'method' && name.split('.').pop().split('(')[0] === raw) boost = 65;
      else if (title.startsWith(query + ' ')) boost = 45;
      else if (title.startsWith(query) || signature.startsWith(query)) boost = 27;
      else if (keywords.includes(query)) boost = 22;
      else if (title.includes(' ' + query)) boost = 14;
      if (!scores[i] && !boost) return;
      const penalty = item.path.includes('/changelog#') ? 9 : item.type === 'section' ? 3 : 0;
      hits.push({item, body, score: scores[i] + boost - penalty});
    });
    hits.sort((a, b) => b.score - a.score);
    const seen = new Set();
    const results = [];
    for (const {item, body} of hits) {
      if (seen.has(item.path)) continue;
      seen.add(item.path);
      const result = {...item, group: group(item.type)};
      if (body) {
        const at = body.toLowerCase().indexOf(raw);
        const start = Math.max(0, at - 45);
        result.description = (start ? '…' : '') + body.slice(start, start + 155) +
          (body.length > start + 155 ? '…' : '');
      }
      results.push(result);
      if (results.length === 12) break;
    }
    return results;
  };
}

async function download(url) {
  const response = await fetch(url, {signal: AbortSignal.timeout?.(12000)});
  if (!response.ok) throw new Error('Search index: ' + response.status);
  return response;
}

async function readSections(url) {
  const bytes = new Uint8Array(await (await download(url)).arrayBuffer());
  // A server or proxy may have already decoded the gzip file.
  if (bytes[0] !== 0x1f) return JSON.parse(new TextDecoder().decode(bytes));
  const stream = new Blob([bytes]).stream().pipeThrough(new DecompressionStream('gzip'));
  return new Response(stream).json();
}

// The small curated index is usable while the full text is downloading.
export function connect(send) {
  let search, latest;
  function show() {
    if (search && latest) send({query: latest, results: search(latest)});
  }
  async function load(urls) {
    const wasm = import(urls.zeus).then(m => m.rank).catch(() => null);
    const sections = readSections(urls.sections).catch(() => []);
    let blog;
    const posts = download('/docs/blog/search-index')
      .then(r => r.json()).then(data => data.entries || []).catch(() => [])
      .then(entries => { blog = entries; });
    const data = await (await download(urls.index)).json();
    const moduleRank = await wasm;
    search = createSearch(data.entries, [], moduleRank);
    show();
    const fullText = await sections;
    // Search all documentation even if the dynamic blog endpoint is slow.
    if (!blog && fullText.length) {
      search = createSearch(data.entries, fullText, moduleRank);
      show();
    }
    await posts;
    search = createSearch(data.entries.concat(blog), fullText, moduleRank);
    show();
  }
  return message => {
    if (message.urls) load(message.urls).catch(() => send({error: true}));
    else {
      latest = message.query;
      show();
    }
  };
}

if (typeof WorkerGlobalScope !== 'undefined' && self instanceof WorkerGlobalScope) {
  const receive = connect(message => self.postMessage(message));
  self.onmessage = event => receive(event.data);
}
