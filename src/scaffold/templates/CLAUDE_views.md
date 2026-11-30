# Views

This directory holds ERB-style templates with the `.html.slv` extension.

**Convention**: a controller action renders `app/views/<controller>/<action>.html.slv`
by default. `PostsController#show` → `app/views/posts/show.html.slv`.
Partials live next to their parent view and start with an underscore:
`_post.html.slv`.

## Template tags

| Tag                  | Behavior                                                       |
|----------------------|----------------------------------------------------------------|
| `<%= expr %>`        | Evaluate and **HTML-escape**. Safe default for user input.      |
| `<%- expr %>`        | Evaluate, output **raw** (no escaping). Trusted HTML only.      |
| `<% stmt %>`         | Evaluate; no output. Used for control flow.                     |
| `<%# comment %>`     | Comment — content is silently dropped, even across lines.       |

`<%== expr %>` was removed (SEC-023). If you need to render pre-escaped HTML
(e.g. a Markdown render), use `<%- html %>` *or* `<%= html_unescape(html) %>`,
not `<%==`.

XSS is the default risk. Default to `<%= %>` for anything that touches user
content; reach for `<%- %>` only when you can prove the value is trusted.

## Locals — three ways to pass data into a template

1. **Implicit via `@`-variables on the controller** (recommended; covers most
   cases). Anything you assign to `@field` inside an action becomes available
   as both `@field` and bare `field` in the template — no need to pass it in
   `render(...)`'s data hash. Underscore-prefixed fields (`@_internal`) are
   private and not exposed.

   ```soli
   # in the controller
   def show
     @post = Post.find(params["id"])
     @title = "Read \"#{@post.title}\""
   end
   ```

   ```erb
   <h1><%= @title %></h1>
   <article><%= @post.body %></article>
   ```

2. **Rendering another template**: set the fields, then name the view.
   Don't pass a data hash — `@fields` are injected automatically, and a
   second channel for the same data only makes the view harder to trace.
   The second argument stays `{}` when you need options:

   ```soli
   @summary_text = build_summary(@post)
   render("posts/show_summary")
   render("posts/edit", {}, { "status": 422 })
   ```

3. **`locals[...]` for collisions**. When a local name shadows a builtin or
   helper, read it through the `locals` hash instead of bare. `locals` is
   always defined (even when no data was passed).

   ```erb
   <%# `partial` is a builtin; locals["partial"] disambiguates %>
   <%= locals["partial"] %>
   ```

## Iteration

```erb
<% for post in @posts %>
  <article>
    <h2><%= post.title %></h2>
    <%= post.body %>
  </article>
<% end %>

<% for post, i in @posts %>
  <p>#<%= i %>: <%= post.title %></p>
<% end %>

<% if @posts.length == 0 %>
  <p>No posts yet.</p>
<% end %>

<% unless @posts.length == 0 %>
  <a href="/posts/new">Write another</a>
<% end %>
```

`unless` is a block too, with `else` but no `elsif` — write the `if` the other
way round for a second condition. Postfix `unless` works in a code tag
(`<% flash = "" unless flash %>`) but not in an output tag: `<%= x unless c %>`
is not an expression.

`<% xs.each do |x| %> ... <% end %>` does **NOT** work inside ERB. The
template engine only recognises `for x in xs` / `for x, i in xs` as the loop
syntax. Use `each` in regular `.sl` code, `for` in templates.

## Escape helpers

Pick the helper that matches the *context* where the value lands. `<%= %>`
calls `h()` automatically, which is right for HTML body text but wrong for
attributes / JS / URLs.

| Helper                   | Use when the value goes into…                                       |
|--------------------------|----------------------------------------------------------------------|
| `h(value)`               | HTML body text (default — auto-applied by `<%= %>`).                 |
| `attr(value)`            | An HTML attribute. Escapes `"`, `'`, `<`, `>`, `&`.                  |
| `j(value)`               | A `<script>` block or inline JS.                                      |
| `url(value)`             | A query-string or path component.                                    |
| `sanitize_html(value)`   | Allow some tags (links, basic formatting), strip the rest.            |
| `strip_html(value)`      | Remove all tags, keep text content.                                  |
| `html_unescape(value)`   | Decode `&amp;` / `&lt;` etc. back to characters.                     |

```erb
<a href="<%= post.url %>" title="<%= post.title %>">read</a>

<script>
  window.post = { id: <%= post.id %>, title: <%= j(post.title) %> };
</script>

<a href="/search?q=<%= url(params["q"]) %>">search</a>

<%# user-authored rich text: sanitize, then emit as raw output %>
<%- sanitize_html(post.body_html) %>
```

## Partials

Render a partial with `partial("dir/name", { "local_key": value })`. The
template file **must** be named `_name.html.slv` — the leading underscore is
mandatory. `render_partial(...)` is an alias for the same builtin.

For named, reusable UI pieces (cards, rows, badges, etc.) prefer the dedicated component helper instead:

```erb
<%- component("user_card", { "user": user }) %>
```

Components are looked up in `app/views/components/` (subdirectories allowed); scaffold one with `soli generate component <name>`. Render a list with `component("user_card", { "collection": users, "as": "user" })` (per-item locals: `user`, `user_index`, `user_counter`). For named slots, use the block form with a slot-builder: `component "card" do |c|` … `c.slot("header") do … end`. Declare expected props at the top with `props("title", "value")` (dev warns on a missing one; lint rule `component/props`); memoize an expensive component with `{ "cache": true }`; and in `--dev` browse every component at `/__soli/components` (add a `<%# preview: {json} %>` header for example data). See the full "Components" section in the Views documentation.

Both partials and components inherit the controller's `@instance` variables, so you can read `@current_user` inside them without passing it explicitly (an explicit local of the same name wins).

```erb
<% for post in @posts %>
  <%- partial("posts/post", { "post": post }) %>
<% end %>
```

`partial` returns HTML, so render it with `<%-` (raw output). `<%=` would
HTML-escape the partial's own markup and show tags as text.

> **`<%-` skips escaping — sanitize untrusted HTML first.** `<%-` is safe for
> trusted, framework-produced HTML (like a `partial`). For any HTML that
> originated from a user (rich-text fields, imported content, Markdown
> rendered to HTML), pass it through `sanitize_html(value)` first — it keeps
> safe tags (links, basic formatting) and strips scripts/event handlers/
> `javascript:` URLs. Use `strip_html(value)` instead when you want plain text
> with no tags at all. Never put raw user HTML straight into `<%-`.

`app/views/posts/_post.html.slv`:

```erb
<article>
  <h2><%= post.title %></h2>
  <%= post.body %>
</article>
```

Inside the partial, `post` is read as a bare local. Use `locals["post"]` if
the name collides with anything.

## View helpers

Always available inside templates:

| Helper                                     | What it does                                                       |
|--------------------------------------------|--------------------------------------------------------------------|
| `partial("dir/name", { ... })`             | Render a partial.                                                  |
| `public_path("css/app.css")`               | Cache-busted asset URL (fingerprinted).                            |
| `upload_url(record, "field", opts?)`       | URL for an uploader-managed blob (with optional transforms — see **Rendering uploads**). |
| `t("posts.title")`                         | i18n lookup; respects current locale.                              |
| `time_ago(timestamp)`                      | "3 minutes ago"-style relative time.                                |
| `current_path()`                           | Current request path.                                              |
| `current_method()`                         | Current HTTP method (`"GET"`, `"POST"`, ...).                       |
| `current_path?(path)`                      | Boolean — is the request on this path?                              |
| `range(start, stop)`                       | `[start, ..., stop-1]` for `for i in range(0, 5)`.                  |
| `sanitize_html(html)` / `strip_html(html)` | See "Escape helpers".                                              |
| `dev_queries()`                            | AQL stack for the current request (`--dev` only — `[]` otherwise). |

**Named route helpers** (`posts_path()`, `post_path(post)`, `new_post_path()`,
`edit_post_path(post)`, plus `*_url` variants) come from `resources(...)` in
`config/routes.sl`. Use them in templates — never hand-build URLs.

```erb
<a href="<%= posts_path() %>">All posts</a>
<a href="<%= post_path(post) %>">Read</a>
<a href="<%= edit_post_path(post) %>">Edit</a>
```

There is **no `link_to` helper** in Soli — write the `<a>` tag yourself with
`<%= url %>` around URLs that contain user data: `<%=` already escapes for
attributes, so wrapping it in `attr()` escapes twice.

## Rendering uploads and image transforms

For attachment fields declared with `uploader(...)` on a model (see
`app/models/CLAUDE.md` → **Attachments and uploads**), the auto-generated
`<field>_url` instance method — or the standalone `upload_url(record, "field")`
helper — returns a URL served by the framework's `AttachmentsController`.
The URL hits SoliDB, decodes the blob, and streams it back.

```erb
<% if !@contact.photo_url.nil? %>
  <img src="<%= @contact.photo_url %>" alt="<%= @contact.name %>">
<% end %>
```

For a `multiple: true` field, the per-record getter returns `nil` — iterate
the stored blob ids and ask for each URL:

```erb
<% for blob_id in (@document.attachments_blob_ids ?? []) %>
  <li>
    <a href="<%= @document.attachments_url(blob_id) %>">Download</a>
  </li>
<% end %>
```

### Image transforms via query string

When the stored blob is an image (`Content-Type: image/*`), the URL accepts a
small set of query parameters and the controller pipes the blob through
Soli's `Image` builtin before responding. Browsers cache each (URL,
query-string) combination independently — same params → cache hit, no
re-transformation cost. Failed transforms fall back to streaming the original
bytes.

Pass options as a hash to `upload_url` / `<field>_url`:

```erb
<img src="<%= @contact.photo_url({ "thumb": 120 }) %>">

<img src="<%= @contact.photo_url({ "w": 400, "h": 300, "fit": "cover" }) %>">

<img src="<%= @contact.photo_url({ "square": 64, "fmt": "webp", "q": 80 }) %>">
```

| Key                  | Effect                                                                  |
|----------------------|--------------------------------------------------------------------------|
| `w`, `h`             | Resize to those dimensions (may distort if both set without `fit`).      |
| `thumb`              | Square-fit thumbnail, max edge = value.                                  |
| `square`             | Sugar for `w=N&h=N&fit=cover` — square crop to N×N.                      |
| `fit`                | `"cover"` (fill + center-crop) or `"contain"` (fit inside). Needs `w`+`h`.|
| `crop`               | `"x,y,w,h"` — pick a source region first; runs before sizing.            |
| `flipx`, `flipy`     | Horizontal / vertical flip.                                              |
| `rot`                | `90`, `180`, or `270` — quarter-turn rotation.                            |
| `blur`               | Gaussian blur sigma (float).                                             |
| `bright`             | Brightness delta (signed int).                                           |
| `contrast`           | Contrast factor (float; 1.0 = unchanged).                                |
| `hue`                | Hue rotation in degrees.                                                 |
| `gray`               | Truthy → grayscale.                                                       |
| `invert`             | Truthy → invert colors.                                                   |
| `fmt`                | Re-encode: `"webp"`, `"png"`, `"jpeg"`.                                   |
| `q`                  | Output quality (int, encoder-specific).                                   |

Pipeline order is fixed: `crop` → `flip`/`rot` → resize (`thumb` / `fit` /
`w+h` / `square`) → effects (`blur`, `bright`, `contrast`, `hue`, `invert`,
`gray`) → encode (`fmt`, `q`). Width/height are clamped server-side to 1000 px
so a hand-crafted URL can't drive a multi-GB allocation.

For ad-hoc image processing outside the uploader pipeline (e.g. a job that
generates a derivative and stores it under another field), use the `Image`
builtin directly:

```soli
img = Image.from_buffer(file["data"])
thumb_b64 = img.thumbnail(200).format("webp").quality(80).to_buffer()
```

`Image` is mostly used in models/jobs, not in views — keep templates thin.

## App-level helpers

Anything you put in `app/helpers/*.sl` is auto-loaded and available inside
every template. No `import` needed. Define a helper as a free-standing
function:

```soli
# app/helpers/markdown_helpers.sl

def render_markdown(text)
  # ... call your markdown engine ...
end
```

Then in a view:

```erb
<%- render_markdown(@post.body) %>
```

Group helpers thematically — `application_helper.sl`, `markdown_helpers.sl`,
`form_helpers.sl` — rather than one mega-file.

A helper sees the builtins a script sees, the other helpers and the request
(`req`, `params`, `session`), not the functions only a view has:
`substring(...)`, `t(...)`, `l(...)`, `datetime_format(...)`,
`public_path(...)`, `number_with_delimiter(...)`, `paginate(...)`,
`component(...)`, the form builder, the route helpers. Calling one fails with
"Cannot call non-function value" and the page answers 500. Use string methods
(`text.substring(0, 3)`, `text.upcase`), or compute the value in the view and
pass it in.

## Client interactivity — HTMX + Alpine.js

Every scaffolded app ships with **HTMX** and **Alpine.js** preloaded in
`app/views/layouts/application.html.slv`:

```erb
<script defer src="<%= public_path("js/htmx.min.js") %>"></script>
<script defer src="<%= public_path("js/alpine.min.js") %>"></script>
```

This is Soli's default client stack. Reach for it before introducing React /
Vue / similar — most "make this page interactive" tasks fit it cleanly,
without a build step.

**HTMX** for server-driven partials. Swap a piece of the DOM with the HTML
response of a Soli action — no JSON, no client-side templating:

```erb
<button hx-post="<%= post_path(post) %>/like"
        hx-target="#like-count"
        hx-swap="outerHTML">
  Like
</button>

<span id="like-count"><%= post.likes %></span>
```

Pair with a controller that returns the partial fragment directly:

```soli
def like
  @post = Post.find(params["id"])
  @post.increment("likes")
  render("posts/_like_count")     # tiny partial, no layout
end
```

For HTMX requests, skip the layout by detecting the `HX-Request` header in
the controller (e.g. `if req["headers"]["hx-request"] == "true"`) and pass
`{ "layout": false }` to `render`.

**Alpine.js** for purely-local UI state (open/closed, expanded/collapsed,
in-input validation flash). Keep it scoped — no app-level Alpine stores.

```erb
<div x-data="{ open: false }">
  <button @click="open = !open">Toggle</button>
  <div x-show="open">…content…</div>
</div>
```

Rule of thumb: **server first**. If a piece of state lives on the server
(user data, validations, search results), use HTMX. If it lives only in the
DOM (modals, dropdowns, tabs), use Alpine. Mix freely — they don't conflict.

See `docs/client-interactivity.md` (bundled in every Soli app) for the
deeper end of either library.

## Instant navigation — every link click

The server injects `/__soli/nav.js` into every page: a same-origin link click
fetches the next page and swaps it into the current `<body>` instead of doing
a full page load (Turbo-Drive style). Write views knowing that:

- **Inline `<script>`s run on every visit; external `<script src>` run once
  per tab.** Code in an external file that sets up widgets must re-run on
  `document.addEventListener("soli:load", init)`. `DOMContentLoaded`
  listeners registered by inline scripts are replayed, so they keep working.
- **`init()` must be idempotent and must stop what the previous page
  started.** `requestAnimationFrame` loops, intervals, observers and
  `document` listeners survive the swap. The full pattern is in
  `public/js/CLAUDE.md`.
- **Test with a link click.** A reload always runs your scripts, so it hides
  the bug: open a page without the widget, click through to one with it,
  leave and come back.
- **Opt out** per link or container with `data-no-nav`, per page with
  `<meta name="soli-nav" content="off">`.
- **Keep a live widget** (map, video, editor) across pages with an `id` and
  `data-soli-permanent` on both pages.
- **Keep the layout's state** (sidebar scroll, open `<details>`, typed search
  text): put `<meta name="soli-nav" content="morph">` in the layout. Pages
  are then patched instead of swapped, and unchanged nodes survive. Give the
  stable parts of the layout an `id`, so they pair exactly. Alpine
  components (`x-data`) are still replaced whole, so their state resets, and
  pages with `x-teleport` are swapped anyway.

Full reference: `docs/views.md` → "Instant Navigation".

## Forms

Use the built-in form builder — it derives the URL and verb from the record
(new → `POST /posts`, persisted → `PATCH /posts/<key>` via a hidden `_method`
field the server honors) and embeds the CSRF token. Builder calls return
HTML, so output them with `<%-` (raw), never `<%=`:

```erb
<%- form_with(post) do |f| -%>
  <%- f.error_summary() %>
  <%- f.label("title") %>
  <%- f.text_field("title", {"placeholder": "Title"}) %>
  <%- f.errors_for("title") %>
  <%- f.submit("Save") %>
<%- end -%>
```

The `do |f|` block binds the builder and wraps the body in `<form>` +
`_method` + CSRF token (a bare `do` gives an implicit `f`); `-%>` swallows
the newline after a tag.

- Field helpers: `text_field`, `email_field`, `password_field`, `number_field`,
  `date_field`, `datetime_field`, `hidden_field`, `file_field` (+
  `"multipart": true` on the form), `text_area`, `check_box`, `radio_button`,
  `select`, `label`, `submit`. Options become HTML attributes; values prefill
  from the record and are escaped; errored fields get a `field-error` class.
- Top-level names are flat (`name="title"` → `params["title"]`); bracket
  names **nest** (`author[name]` → `params["author"]["name"]`, `tags[]` →
  array). `f.fields_for("author") do |author| ... end` renders them and
  prefills from the nested document. An unchecked `check_box` submits
  nothing; read it as `params["published"] == "true"`.
- Always filter mass-assignment through `permit(params, {"title": true,
  "author": {"name": true}, "tags": []})` — SoliDB is schemaless, so an
  unfiltered `Model.create(params)` persists anything a client posts.
- Delete/logout links: `button_to("Delete", "/posts/" + post["_key"].to_s,
  {"method": "delete", "confirm": "Are you sure?"})` — never a bare `<a>`.
- Hand-written `<form method="POST">`? Add `<%- csrf_field() %>` inside it.
- Partials render in a fresh scope — pass the builder along:
  `<%- partial("posts/form", { "post": post, "f": f }) %>`.

## Layouts

Every render runs inside a layout unless explicitly opted out.

- **Default**: `app/views/layouts/application.html.slv`.
- **Per-controller**: set `this.layout = "X"` in the controller's `static { }`
  block to use `app/views/layouts/X.html.slv` instead.
- **Per-render**: pass `"layout"` in the data hash:
  `render("posts/show", { "layout": "minimal" })`.
- **No layout**: `render("posts/show", { "layout": false })`.

The layout calls `<%= yield %>` (or the equivalent `<%= content %>` local)
where the view's content gets inserted.

```erb
<!-- app/views/layouts/application.html.slv -->
<!doctype html>
<html>
  <head>
    <title><%= @title ?? "MyApp" %></title>
    <link rel="stylesheet" href="<%= public_path("css/app.css") %>">
  </head>
  <body>
    <%= yield %>
  </body>
</html>
```

## Share tags: every layout carries Open Graph data

A link to any page — pasted in Slack, X, LinkedIn, an email — is previewed
from the page's Open Graph and Twitter tags. **Every layout you create or
edit carries them**, in its `<head>`, the way the generated
`layouts/application.html.slv` does:

```erb
<% share_description = description ?? "What this app does, in one sentence." %>
<% share_url = absolute_url(req ? req["path"] : "/") %>
<meta name="description" content="<%= share_description %>">
<link rel="canonical" href="<%= share_url %>">
<meta property="og:type" content="website">
<meta property="og:site_name" content="MyApp">
<meta property="og:title" content="<%= title %> - MyApp">
<meta property="og:description" content="<%= share_description %>">
<meta property="og:url" content="<%= share_url %>">
<meta property="og:image" content="<%= absolute_url(og_image ?? "/images/og.png") %>">
<meta property="og:image:width" content="1200">
<meta property="og:image:height" content="630">
<meta name="twitter:card" content="summary_large_image">
```

- **Each action sets `@title` and `@description`** (one plain sentence about
  that page, under ~160 characters). A page with something better to show —
  a product photo, a post's cover — sets `@og_image` to its path.
- **URLs are absolute**: `absolute_url(path)` (in
  `app/helpers/application_helper.sl`) prefixes `APP_URL` from `.env`, else
  the first host of `SOLI_APP_HOSTS` over https. Never build them from
  `req["headers"]["host"]`: the client sets it.
- **The image is a PNG or JPEG, 1200×630.** Platforms ignore SVG here.
  `public/images/og.png` ships as a generic "Built with Soli" card: replace it
  with one for this app (draw an SVG, then
  `rsvg-convert -w 1200 -h 630 og.svg -o public/images/og.png`).
- **`og:url` and the canonical link drop the query string** (`req["path"]`
  has none), so `/posts?page=2` shares as `/posts`.
- **`req` can be `nil`**: a layout rendered outside a request (a job, a PDF)
  has none, and `nil["path"]` raises — hence `req ? req["path"] : "/"`.
- A layout for pages that must not be shared or indexed (an admin area, an
  account page) says so instead: `<meta name="robots" content="noindex">`,
  and no share tags.

Check them: `curl -s localhost:<port>/ | grep -E 'og:|twitter:'`.

## File layout

```
app/views/
├── layouts/
│   └── application.html.slv      # wrap-around for all renders by default
├── posts/
│   ├── index.html.slv
│   ├── show.html.slv
│   ├── new.html.slv
│   ├── edit.html.slv
│   └── _post.html.slv            # partial — underscore prefix is mandatory
└── shared/
    └── _nav.html.slv             # cross-cutting partials live here
```

`render("posts/show")` → `app/views/posts/show.html.slv`.
`partial("posts/post", ...)` → `app/views/posts/_post.html.slv`.

## Style

- **Indent at 2 spaces** in `.slv` files — matches the docs site convention,
  keeps diffs and partials consistent.
- One template per action; pull cross-cutting markup into a partial.
- Keep logic out of templates. If a `<% %>` block grows past a few lines,
  move it to a helper or a controller `@field`.
- Always close your tags. `<% if %>` needs `<% end %>`; so do `<% unless %>`
  and `<% for %>`.

## Do / Don't

| Do                                                       | Don't                                                              |
|----------------------------------------------------------|--------------------------------------------------------------------|
| Use `<%= %>` by default                                  | Use `<%- %>` for values that touched user input                     |
| Use `attr(...)` / `j(...)` / `url(...)` for non-body contexts | Trust `h()` to be safe inside attributes — it's HTML-body-only |
| Set `@field` in the controller and read it in the view   | Re-pass `@field` in the `render(...)` data hash                     |
| Use named route helpers — `post_path(post)`              | Hand-build `"/posts/" + str(post.id)`                               |
| Use `for x in xs` for loops                              | Try `<% xs.each do |x| %>` — that doesn't parse inside ERB         |
| Use `#{expr}` for interpolation in strings inside `.sl` blocks | Use `\(expr)` — the lexer rejects that                       |
| Keep templates thin; push logic into helpers              | Embed business rules in `<% %>` blocks                              |
| Put cross-cutting markup in `_partials.html.slv`         | Copy-paste header/nav across every action's view                    |
| Re-initialize widgets from external JS on `soli:load`    | Assume every page load re-runs your external scripts — with instant nav they run once per tab |

## Before you're done

```bash
soli fmt app/helpers/application_helper.sl   # .sl only — see below
soli lint app/views/
```

`soli fmt` walks `.sl` files, so it formats your helpers and components but
**not** the templates: `.html.slv` files are left alone and stay hand-indented.
Don't read "fmt reported nothing" as "the template is fine" — run it on the
helper you changed, and keep the template tidy yourself.
