# Zeus in the Soli search box

Open search on this page and type `deplyo`. Leave the last two letters
backwards. With WebAssembly enabled, **Deploy** should come up first.

The code that spots the swap runs in your browser. You can also paste it
into a Soli script and run it as native code. Both versions use
[Zeus](/docs/language/zeus), a typed, compiled language that shares
Soli's syntax. Let's take the search box apart at that one spelling mistake.

<figure style="margin:1.5rem auto;max-width:760px;">
  <img src="/images/blog/zeus-in-the-search-box.svg" width="1200" height="630" style="width:100%;height:auto;border-radius:12px;" alt="Zeus matches deplyo to deploy by swapping the final y and o.">
</figure>

## Where the words disagree

Read `deplyo` and `deploy` from the left. The first four letters match.
Then we see a **y** where we expected an **o**. If we count mismatched
positions, we find two errors. A typist would call that one slip.

Our helper stops at the first difference. It checks whether the next two
letters cross, skips the edit, then insists that the rest match exactly.
It also handles a missing, extra or replaced letter.

With Zeus and Clang on your path, save this as `typo.sl` and run
`soli typo.sl`. This is the helper from
[search.zs](https://github.com/solisoft/soli_lang/blob/main/www/search/search.zs)
inside a Soli block.

```soli
Search = @zeus{
  def one_edit(a: String, b: String) -> Bool
    n = a.bytesize
    m = b.bytesize
    return false if n > m + 1 or m > n + 1
    i = 0
    while i < n and i < m and a.byte(i) == b.byte(i)
      i += 1
    end
    return true if i == n or i == m
    j = i
    if n == m
      if i + 1 < n and a.byte(i) == b.byte(i + 1) and a.byte(i + 1) == b.byte(i)
        i += 1
        j += 1
      end
    end
    i += 1 if n >= m
    j += 1 if m >= n
    while i < n
      return false if a.byte(i) != b.byte(j)
      i += 1
      j += 1
    end
    true
  end
}
print(Search.one_edit("deplyo", "deploy"))
print(Search.one_edit("dplooyy", "deploy"))
```

The two calls print `true` and `false`. Soli compiles the block and makes
its functions available as methods on `Search`. On the next run it can
reuse the compiled code.

There's a catch in that little loop. **It counts bytes.** The search worker
lowercases the text, decomposes accented characters, strips combining marks
and splits on anything outside `a-z`, digits and underscores. That gives
Zeus ASCII words. For example, `café` becomes `cafe`. A search engine for
Japanese text would need a different tokenizer and a different idea of
what counts as one edit.

## How much is a typo worth?

A yes or no answer gets awkward halfway through typing. When you enter
`depl`, you probably intend to keep going. So the ranker gives a prefix
of the final query word a weight of **0.55**, starting at two characters.
An exact match gets **1.0**. A one-edit match gets **0.32** and only
qualifies from four characters onwards. That keeps a short name like
`KV` from matching every two-letter word ending in V.

You can see the effect with a whole search index small enough to fit on
one line. From the repository's `www` directory, run this with Node.

```sh
node --input-type=module <<'JS'
import { rank } from './public/js/zeus/search.js'
for (const q of ['deploy', 'depl', 'deplyo', 'dplooyy']) {
  const [score] = rank('deploy', [0, 2], [0, 1], [1], q)
  console.log(q, score.toFixed(3))
}
JS
```

```text
deploy 14.288
depl 13.258
deplyo 12.732
dplooyy 0.000
```

There's one word in the vocabulary. The offsets `[0, 2]` say to read two
numbers from the next array. Those numbers, `[0, 1]`, mean document zero
contains the word once. The last array says that document is one word long.

Why does a typo still score almost 13 points? Each query word that finds a
match adds 12 points for coverage. The weight applies to the remaining
part of the score, which accounts for word rarity, frequency and document
length. For a query like `deploy aws`, that gives a page mentioning both
words a head start over a page repeating the first one.

One detail matters for prefixes. A page might contain `deploy`, `deploying`
and `deployment`. For `depl`, Zeus keeps just the best of those three
scores per document. Otherwise a page could climb the rankings simply by
using more forms of the same word.

## One call per query

The site builds the browser version from the standalone Zeus file with
Zeus 1.3 and Clang.

```sh
zeus build search/search.zs --wasm -o public/js/zeus/search.js
```

That produces a JavaScript loader and a sibling `search.wasm`. The
[worker](https://github.com/solisoft/soli_lang/blob/main/www/public/js/docs-search.js)
builds the index once for each set of documents. It calls `rank` once per
query with the vocabulary, three numeric arrays and the query string.
Zeus returns a score for every document. JavaScript gives exact titles and
signatures an extra boost and picks up to twelve distinct destinations.

That division also explains a second experiment you can try here.
Search for `??`. The tokenizer drops both question marks, so the Zeus
function has no words to score. JavaScript still has the original input
and can match the operator by name. If the browser blocks WebAssembly
altogether, exact and prefix search still work. The forgiving treatment
of those last two letters in `deplyo` is what you lose.
