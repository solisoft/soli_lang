'use strict';

const { test, before } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { gunzipSync } = require('node:zlib');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const read = file => fs.readFileSync(path.join(__dirname, '..', file));
const entries = JSON.parse(read('public/js/search-index.json')).entries;
const sections = JSON.parse(gunzipSync(read('public/js/search-sections.json.gz')));
let engine, rank, search;

before(async () => {
  engine = await import('../public/js/docs-search.js');
  ({rank} = await import('../public/js/zeus/search.js'));
  search = engine.createSearch(entries, sections, rank);
});

test('Zeus matches prefixes and one edit and preserves exact short names', () => {
  const score = term => rank('deploy', [0, 2], [0, 1], [1], term)[0];
  for (const word of ['deplyo', 'deplox', 'deply', 'deplooy', 'depl']) {
    assert.ok(score(word) > 0 && score(word) < score('deploy'), word);
  }
  assert.equal(score('dplooyy'), 0);
  assert.equal(score('kv'), 0);
  const [once, twice] = rank('test', [0, 4], [0, 1, 1, 2], [10, 10], 'test');
  assert.ok(twice > once);
  const [short, long] = rank('test', [0, 4], [0, 1, 1, 1], [10, 50], 'test');
  assert.ok(short > long);
  assert.equal(rank('', [0], [], [], 'test').length, 0);
});

test('actual docs rank titles, methods, operators and qualified signatures', () => {
  for (const [query, expected] of [
    ['deplyo', 'Deploy'], ['depl', 'Deploy'], ['deploy aws', 'Deploy'],
    ['soli deploy', 'Deploy'], ['MODEL transaction', 'Model.transaction'], ['transaction', 'Model.transaction'],
    ['??', '??'], ['KV', 'KV'], ['array liter', 'Array Literals']
  ]) assert.equal(search(query)[0].title, expected, query);
  assert.equal(search('array.map')[0].path, '/docs/language/arrays#method-map');
  assert.equal(search('hash.map')[0].path, '/docs/language/hashes#method-map-filter-each');
  assert.equal(search('  ').length, 0);
  const hits = search('deploy');
  assert.equal(hits.length, new Set(hits.map(item => item.path)).size);
  assert.ok(hits.length <= 12);
});

test('public section text reaches a real anchor, including when wasm is unavailable', () => {
  const path = '/docs/development-tools/deploy#soli-one';
  const content = sections.find(row => row[0] === path);
  assert.match(content[3], /ONE_REPO_BASE/);
  assert.ok(!entries.some(item => item.path === path));
  for (const find of [search, engine.createSearch(entries, sections, null)]) {
    assert.match(find('ONE_REPO_BASE').find(hit => hit.path === path).description, /ONE_REPO_BASE/);
    assert.equal(find('transactional outbox')[0].group, 'Documentation');
  }
  assert.ok(sections.every(row => !row[0].startsWith('/docs/blog/')));
});

test('loads the compressed corpus, adds live blog posts, and tolerates a missing module', async t => {
  t.mock.method(globalThis, 'fetch', async url => {
    if (url === '/docs/blog/search-index') return Response.json({entries: [
      {type: 'post', title: 'SpecialBlogTitle', path: '/docs/blog/live'}
    ]});
    return new Response(read('public/js/' + url));
  });
  for (const name of ['search.js', 'absent.js']) {
    const ready = Promise.withResolvers();
    const receive = engine.connect(message => {
      if (message.error) ready.reject(new Error('load failed'));
      if (message.results?.[0]?.group === 'Blog') ready.resolve(message.results);
    });
    receive({urls: {index: 'search-index.json', sections: 'search-sections.json.gz',
      zeus: pathToFileURL(path.resolve(__dirname, '../public/js/zeus', name)).href}});
    receive({query: 'SpecialBlogTitle'});
    assert.equal((await ready.promise)[0].path, '/docs/blog/live');
  }
});

test('modal keeps one keyboard handler across swaps and ignores stale worker results', () => {
  const {JSDOM} = require('jsdom');
  const template = read('app/views/layouts/_search_modal.html.slv').toString();
  const dom = new JSDOM(template, {runScripts: 'outside-only', url: 'https://docs.test/'});
  const {window} = dom;
  const {document} = window;
  let worker;
  window.Worker = class {
    constructor() { worker = this; }
    postMessage(data) { this.last = data; }
    answer(query, results) { this.onmessage({data: {query, results}}); }
  };
  window.HTMLElement.prototype.scrollIntoView = () => {};
  const run = () => window.eval(document.querySelector('script').textContent);
  const key = (key, mods) => document.dispatchEvent(new window.KeyboardEvent('keydown', {key, ...mods}));
  run();
  assert.equal(worker, undefined);
  for (const mod of ['metaKey', 'ctrlKey']) {
    key('k', {[mod]: true});
    const input = document.getElementById('searchInput');
    assert.equal(document.activeElement, input);
    input.value = 'deplyo';
    window.handleSearch(input.value);
    assert.equal(worker.last.query, input.value);
    worker.answer('old', search('kv'));
    assert.equal(document.querySelectorAll('.search-result-item').length, 0);
    worker.answer(input.value, [...search(input.value), {group: 'Blog', type: 'post',
      title: '<img src=x>', path: '/docs/blog/example'}]);
    assert.equal(document.querySelector('.is-active').textContent.includes('Deploy'), true);
    assert.equal(document.querySelectorAll('#searchResults img').length, 0);
    assert.ok(document.querySelectorAll('.search-group').length >= 2);
    key('ArrowDown');
    assert.equal(document.querySelectorAll('.search-result-item')[1].classList.contains('is-active'), true);
    let clicked = false;
    document.querySelector('.is-active').addEventListener('click', event => {
      event.preventDefault();
      clicked = true;
    });
    key('Enter');
    assert.ok(clicked);
    assert.equal(document.body.classList.contains('overflow-hidden'), false);
    key('k', {[mod]: true});
    key('Escape');
    assert.equal(document.body.classList.contains('overflow-hidden'), false);
    document.body.innerHTML = template;
    run();
  }
  dom.window.close();
});
