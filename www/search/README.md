# Documentation search

From `lang/www`, rebuild the static corpus with Python 3 and the engine with
Zeus 1.3 and clang. The site serves the generated files directly. The deployment
workflow regenerates the corpus before syncing the site.

```sh
python3 search/sections.py
zeus build search/search.zs --wasm -o public/js/zeus/search.js
npm ci
node test/docs_search_test.js
```

The test uses Node 22.13+ and jsdom. Ship the generated JS and Wasm together.
The module loader copies the JS version query to its sibling Wasm URL.
Browsers that block WebAssembly use exact and prefix matching in JavaScript.

## Reusing the engine

Copy `search.zs` and `public/js/docs-search.js`, compile the Zeus module and
pass `createSearch(entries, sections, rank)` the exported `rank` function.
It returns a function that takes a query and returns up to twelve distinct
destinations. The adapter accepts site-local paths under `/docs`.

- Each entry has a title, type and path. Optional fields are category,
  signature, description and a list of keywords.
- Each section is an array of path, page name, heading and body text.
  The Soli generator extracts static content from routed documentation views.
  Its heading rules mirror `buildOnThisPage` in the docs layout. It does
  not execute template expressions or include scheduled blog content.
- The worker starts when the search dialog opens. The curated index can
  answer while the compressed sections load. Published posts are supplied
  separately by the blog controller.

The portable Zeus function takes a newline-separated vocabulary, offsets into
a flat list of (document ID, weighted frequency) pairs, document lengths and
a space-separated query. Offsets and lengths use Int32 arrays. The final
offset is the posting array length. The result is a Float64 score per document.
The adapter normalizes accents and folds case before tokenization. A prefix
needs two characters and a typo needs four. An exact name or signature gets a
separate boost, including symbolic operators such as `??`.
