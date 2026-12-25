# Formatting (`soli fmt`)

`soli fmt` rewrites `.sl` source files into Soli's canonical style. It parses
the file, then re-emits the AST with normalized indent, spacing, and keywords —
so the output is guaranteed to be syntactically identical to the input, just
re-formatted.

## Usage

```bash
soli fmt                          # Format every .sl file under the cwd, in place
soli fmt path/to/file.sl          # Format a single file
soli fmt app/ lib/                # Format every .sl file under one or more paths
soli fmt --check                  # Don't rewrite — exit non-zero if any file would change
soli fmt --stdin < in.sl > out.sl # Filter mode for editor integration
```

A few details worth knowing:

- With no path argument, the current working directory is walked recursively.
- Without `--check`, every changed file is written back in place. Already-formatted
  files are left untouched (no spurious mtime bump).
- `--check` prints `would reformat: <path>` for each file that would change and
  exits with status `1` if any file is unformatted. Use this in CI to enforce
  style.
- `--stdin` reads from stdin and writes to stdout — no file is touched. This is
  the mode editor integrations should use to run a "format on save" or
  "format selection" command.

`soli fmt` stages changes in the target directory, then replaces the file. The directory must be writable. A symbolic link keeps pointing to the formatted target. On Unix, the formatter refuses to split hard links or change ownership. Use `--stdin` to obtain the output separately.

## Style

| Rule | Detail |
|------|--------|
| Indent | 2 spaces, never tabs |
| Functions | `def name() ... end` (parens kept even when empty) |
| Classes | `class X < Y ... end` |
| Control flow | `if cond ... end`, `while cond ... end`, etc. |
| Operators | Normalized spacing — `a + b`, `a == b`, `a && b` |
| Comments | Preserved at their original line positions. A comment between the items of an array, a hash or an argument list keeps the list on several lines, one item per line |
| Comment marker | `//` line comments are normalized to `#` |
| Blank lines | Multiple consecutive blank lines collapse to one |
| Guard clauses | `if cond return … end` with no `else` gets a trailing blank line |
| Postfix guards | A one-statement `if`/`unless` block with no `else` is folded to `return x if cond` — only when the folded line fits in 120 columns, the limit `style/line-length` enforces |
| Long lines | A statement over 120 characters is written over several lines. See [Long lines](#long-lines) |
| Blocks | A block written on one line as `{ |x| … }` with a single expression stays that way, spaced as `xs.map { |x| x * 2 }`, while it fits in 120 columns; a `do … end` block, a brace block over several lines or with several statements, and one that still overflows on a line of its own become `do |x| … end` |
| Early returns | A `return` is followed by a blank line, unless the next statement is another `return` or the block's `end` follows |
| Raw strings | `""" … """` and `r"…"` are copied from source verbatim — never re-escaped |
| Escapes | A `"…"` literal written with `\u`, `\e` or `\0` is kept as written; elsewhere, control and invisible characters (NBSP, zero-width, bidi) are written as `\e`, `\0` or `\u{…}`, never as raw bytes |
| `begin`/`rescue` | As a statement, canonicalized to the `try`/`catch` synonym; used as a value (`x = begin … end`), kept as written |
| Parameter annotations | Explicit `: Any` is preserved. An unannotated parameter stays unannotated. |
| Nil comparisons | Comparisons with `nil` or `null` keep their operator. A hash can define its own `nil?` key, so `h.nil?` can differ from `h == nil`. |

An early return gets breathing room from the body below it, while a run of
guards stays grouped as one paragraph:

```soli
def publish(post)
  return error("missing") if post.nil?
  return error("draft") unless post.published?

  post.notify_subscribers()
  redirect("/posts/#{post._key}")
end
```

A raw literal keeps the form you wrote it in. Re-escaping one is
semantics-preserving but defeats its purpose — a multi-line `""" … """` SDBQL
query would collapse into a single line of `\n` escapes long enough to trip
`style/line-length`:

```soli
db.query("""
  FOR post IN posts
    FILTER post.published == true
    RETURN post
""")
```

### Long lines

A statement longer than 120 characters, the limit of `style/line-length`, is
written over several lines. The formatter breaks before the calls of a chain, at
the `?` and `:` of a ternary, inside the last brackets, or puts a value under its
name:

```soli
@comments = Comment.where({"commentable_type": "report", "commentable_id": @report._key})
  .includes("author").recent.all

@address = Settings.mode() == "production"
  ? "https://payments.example.com/api/v2"
  : "https://payments.example.com/api/v2/sandbox"

render_json({
  "ok": false,
  "message": "This is not the expected export: it has to hold a table of all the customers."
})
```

A postfix `if` that is too long becomes a block. Three things stay as they are: a
string, a comment or an `@sdbql{ … }` block too long on its own, a line that fits,
and a statement under `# soli-lint-disable-next-line`. `soli lint` still reports
the first.

### Migrating `[[ … ]]` strings

`[[ … ]]` was a raw string until it was removed; `[[` is a nested array now.
`soli fmt --migrate-raw-strings [paths]` rewrites the old strings as
`""" … """` (applying the old rule: a `[[` outside strings and comments, not
followed by a digit, `-` or `[`), then formats. Run it **once**, on code
written before the change — on newer code it would read `[["a", 1]]` as a
string. A string whose content holds `"""` is reported and left for you.

The formatter never changes program semantics, and checks it: the formatted text
is parsed again and compared with your source. If the two are not the same
program, `soli fmt` prints `not formatted: …` with the line, leaves the file as it
was and exits with status `1`. That is a formatter bug — please report it.

## Generated code is already formatted

`soli new` and every `soli generate` run their `.sl` output through the
formatter, so a freshly generated app passes `soli fmt --check` from its first
commit and your first `fmt` run produces no diff of files you never touched.

## Editor integration

Hook `soli fmt --stdin` into your editor's "format document" command. The
filter mode is the same shape as `gofmt`, `rustfmt --emit=stdout`, or
`black -`, so most LSP/format-tool wrappers can drive it with no extra config.

For LSPs that prefer a project command, point at:

```bash
soli fmt --stdin
```

See [Editor Integration](/docs/development-tools/editor-integration) for
language-server setup.

## CI usage

The recommended CI check:

```bash
soli fmt --check
```

This exits non-zero on the first unformatted file it sees, listing each one as
`would reformat: <path>`. Pair it with `soli lint` for a complete style gate.

## Coverage and the fallback

Soli's grammar has a handful of advanced forms the formatter does not yet
canonicalize: `@sdbql{ … }` query blocks, list/hash comprehensions, and some
complex match patterns. For these nodes the formatter copies the original
source bytes verbatim via the AST span — semantics are preserved, and the
surrounding code is still formatted, but the body of the un-modeled node is
left untouched.

You can mix formatted and un-modeled code freely; running `soli fmt` repeatedly
is safe (the output is a fixed point).

## See also

- [Linting](/docs/language/linting) — style and smell rules enforced by `soli lint`.
- [Editor Integration](/docs/development-tools/editor-integration) — wiring `soli fmt` and the LSP into your editor.
