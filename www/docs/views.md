# Views

Views handle the presentation layer of your application.

## Template Syntax

SoliLang uses ERB-style templates. Tag types:

| Tag | Output | When to use |
|-----|--------|-------------|
| `<%= expr %>` | HTML-escaped | **Default.** Anything that came from user input, the database, params, etc. |
| `<%- expr %>` | Raw, unescaped | Trusted HTML you've already produced — partials, `Markdown.to_safe_html(...)` output, `partial(...)` results. |
| `<% stmt %>` | No output | Statements, control flow, `let` bindings. |
| `<%= yield %>` | Layout insertion | Only valid inside a layout — marks where rendered content is spliced in. |
| `<%= yield "name" %>` | Named content | Splices content captured by a `content_for "name"` block. Empty when nothing was captured. |
| `<% content_for "name" do %> … <% end %>` | Nothing (captured) | Push a named block from a view/partial into the layout — per-page `<head>` scripts, sidebars, etc. |
| `<%# comment %>` | Nothing (stripped) | Developer comments — never sent to the browser. Single-line and multi-line both work. |

> `<%== expr %>` was removed (SEC-023). It decoded HTML entities and emitted the result raw, which silently re-created `<script>` from `&lt;script&gt;` whenever a value had been round-tripped through escape-encoded storage. Use `<%= html_unescape(expr) %>` for entity-decoded but escaped output, or `<%- expr %>` for trusted raw HTML.

A closing delimiter inside a quoted string stays in the expression. This also works for a string nested inside interpolation. For example, `<%= "100%>" %>` prints the text with normal HTML escaping.

### Output Variables

```erb
<h1><%= title %></h1>
<p>Hello, <%= name %>!</p>
<p>Count: <%= count %></p>
```

```erb
<!-- Raw output: skip escaping (only for HTML you trust) -->
<article><%- rendered_markdown %></article>
<%- partial("shared/nav") %>
```

For user-generated Markdown, render with `Markdown.to_safe_html(...)` before using raw output.

Controller instance fields are exposed as bare locals, but you can also reference them with the same `@` prefix you used in the controller — in a view, `<%= @title %>` falls back to the `title` local, so both forms render the same value. This works through member access and method calls too (`<%= @user.name %>`, `<%= @comments.length %>`). An `@`-name with no matching local renders as empty (`nil`), like any other absent template local.

```erb
<h1><%= @title %></h1>   <!-- mirrors the controller -->
<h1><%= title %></h1>    <!-- bare local, identical result -->
```

### Control Flow

```erb
<% if user_logged_in %>
  <p>Welcome back!</p>
<% else %>
  <p>Please log in.</p>
<% end %>

<% for item in items %>
  <li><%= item.name %></li>
<% end %>

<% if count > 0 %>
  <p>You have <%= count %> items.</p>
<% end %>
```

A hash gives its keys and values to a two-name `.each`, as in a script:

```erb
<% prices.each do |name, price| %>
  <li><%= name %>: <%= price %></li>
<% end %>
```

Over an array, the same two names are the element and its index, as with
`<% for item, i in items %>`. A `for` over a hash gives `[key, value]` pairs,
and its second name is still an index.

`.each_with_index do |item, i|` and `.times do |i|` open a block of markup too:

```erb
<% items.each_with_index do |item, i| %>
  <li><%= i + 1 %>. <%= item.name %></li>
<% end %>

<% 3.times do |i| %><span>★</span><% end %>
```

No other method does (`map`, `select`…): prepare the list first, then loop over
it. A `{ |item| … }` block has to end inside its tag.

`case`, `if`, `unless` and `try` give a value to an output tag when the whole
statement is in the tag:

```erb
<%= case order.status
    when "paid" then "Paid"
    when "sent", "delivered" then "On its way"
    else "Pending"
    end %>
```

A constant declared at the top level of an app file (`const PAGE_SIZE = 20` in
a model or a service) is read by its name in a view, as a class is.

`unless` is a block here too — the guard form, for the branch you want when a
condition is *not* met, without writing `if !(...)`:

```erb
<% unless cart.empty? %>
  <a href="/checkout">Checkout</a>
<% end %>

<% unless user.confirmed %>
  <p>Confirm your address.</p>
<% else %>
  <p>You're all set.</p>
<% end %>
```

`else` follows an `unless`; `elsif` does not — "unless A, else if B" reads as a
puzzle rather than a guard, so the template refuses it and asks for an `if`
written the other way round. Postfix `unless` works inside a code tag
(`<% flash = "" unless flash %>`) but not inside an output tag: `<%= x unless c %>`
is not an expression. Use a block, or `<%= c ? "" : x %>`.

### Helper Functions

Templates have access to several built-in helper functions:

```erb
<%= user_input %>             <!-- already escaped: `<%=` escapes by default -->
<%- raw_html %>               <!-- `<%-` writes markup verbatim -->
```

> **`<%=` already escapes.** Wrapping a value in `h()` there escapes it twice,
> so `<b>` reaches the reader as `&lt;b&gt;`. That broken output is what teaches
> people to reach for `<%-`, which writes markup verbatim and is where XSS
> actually comes from. Use a bare `<%= value %>` for text, and reserve the
> escape helpers below for the contexts `<%=` cannot know about — attribute
> values, script bodies, URLs — or for markup you build inside `<%- ... %>`.
> `soli lint` flags the double-escape form as `idiom/redundant-template-escape`.

## Template Helper Functions

The following helper functions are automatically available in all templates.

### Utility Functions

#### range(start, end)

Creates an array of numbers for iteration.

```erb
<% for i in range(1, 5) %>
  <p>Item <%= i %></p>
<% end %>
```

#### public_path(path)

Returns a versioned public asset path with cache-busting hash.

```erb
<link rel="stylesheet" href="<%= public_path("css/app.css") %>">
<script src="<%= public_path("js/app.js") %>"></script>
```

Output: `/css/app.css?v=a1b2c3d4...`

### HTML Functions

#### html_escape(string) / h(string)

Escapes HTML special characters. **You do not need it inside `<%= %>`** — that
tag escapes already, and applying `h()` there double-escapes (`<b>` renders as
`&lt;b&gt;`). Reach for it when you are assembling markup yourself inside a raw
`<%- %>` block, or in a helper that returns HTML.

```erb
<p><%= user_input %></p>                     <!-- escaped by `<%=` -->
<%- "<p>" + h(user_input) + "</p>" %>        <!-- you built the markup -->
```

#### attr(string)

Use `<%= value %>` or `<%= attr(value) %>` inside a quoted HTML attribute. Both encode quotes, angle brackets and ampersands once. For example, `A & B` becomes `A &amp; B` in the HTML and displays as `A & B`.

Only a direct call to the built-in `attr` gets this treatment. A stored result, a concatenation such as `attr(x) + suffix`, or a custom helper named `attr` still receives normal output escaping. Build the complete value first with `<%= attr(x + suffix) %>`. For compatibility with Soli 3.5.0 and earlier, use `<%= value %>`.

```erb
<a title="<%= post.title %>">Read</a>
<input value="<%= attr(form_value) %>">
<%- "<input value=\"" + attr(v) + "\">" %>  <!-- code-built markup -->
```

#### j(string)

JavaScript-string escape for embedding inside an inline `<script>` block. Escapes backslashes, single/double quotes, and `<`/`>`/`&` so a payload cannot break out of the string literal or close the surrounding `</script>` tag.

```erb
<script>
  const user = "<%= j(current_user.name) %>";
  const next = "<%= j(redirect_url) %>";
</script>
```

#### url(string)

Percent-encodes a string for safe use as a URL query-parameter value or path segment. Only unreserved characters (`A-Z`, `a-z`, `0-9`, `-`, `_`, `.`, `~`) are passed through; everything else is `%`-encoded.

```erb
<a href="/search?q=<%= url(query) %>">Search</a>
<a href="/users/<%= url(user.slug) %>">Profile</a>
```

> **Pick the helper that matches the output context.** `h()` is for element
> bodies you assemble yourself, `attr()` for attribute values, `j()` for JS
> string literals, `url()` for URL query/path parts, and `json_script()` for a
> whole JSON document inside a `<script>`. Using the wrong one leaves XSS gaps:
> `h()` inside a `<script>` corrupts the data without making it safe, and `j()`
> inside a *quoted attribute* (`onclick="…"`) escapes for JavaScript but not for
> the HTML tokenizer, so a `"` in the value still closes the attribute.

#### json_script(value)

Serializes a value as JSON that is safe to embed in a `<script>` body. `<`, `>`
and `&` become `\uXXXX` escapes, along with U+2028/U+2029, so a string
containing `</script>` cannot end the element and the JSON still parses back to
exactly the original value.

```erb
<script>
  window.__data = <%- json_script(post) %>;
</script>
```

Plain `json_stringify()` is **not** safe here: a `</script>` in any string value
closes the element and everything after it is parsed as markup.

#### html_unescape(string)

Unescapes HTML entities back to their original characters.

```erb
<%= html_unescape("&lt;p&gt;") %>  <!-- Output: <p> -->
```

#### strip_html(string)

Removes all HTML tags from a string.

> **A naive tag stripper, not a sanitizer.** It removes what looks like a tag
> and nothing else — malformed or nested markup can leave fragments behind, and
> entities are not decoded. Always output it through `<%= %>` (escaped), never
> `<%- %>`. To keep *some* HTML from an untrusted source, use `sanitize_html`.

```erb
<%= strip_html("<p>Hello <b>World</b></p>") %>  <!-- Output: Hello World -->
```

#### sanitize_html(string)

Removes dangerous HTML tags and attributes while preserving safe content.

```erb
<%= sanitize_html(user_content) %>
```

#### qr_svg(text, size?)

A QR code as inline SVG, rendered on the server — no JavaScript, no image
request. `size` is in pixels (default 200). Output it raw; it is black on
white, so keep a light box around it on a dark page.

```erb
<%- qr_svg("https://example.com/invite/42", 220) %>
```

#### substring(string, start, end)

Extracts a portion of a string (useful for truncating content).

```erb
<%= substring(post["content"], 0, 100) %>...
```

`substring(...)` exists in templates only: a helper in `app/helpers` calls the
string method, `text.substring(0, 100)`.

### Request-Context Functions

Read fields off the current request directly — no need to plumb them through the view data hash. Available in every template (views, layouts, partials). They return `null` when called outside an active request (e.g. from a unit test).

| Helper              | Returns                                                              |
|---------------------|----------------------------------------------------------------------|
| `current_path()`    | Request pathname, e.g. `"/users"`. `null` outside a request.         |
| `current_method()`  | HTTP method, e.g. `"GET"`. `null` outside a request.                 |
| `current_path?(p)`  | `true` if the current path equals `p` exactly. Use for active links. |

**Active-link pattern:**

```erb
<nav>
  <a href="/users" class="<%= current_path?("/users") ? "active" : "" %>">Users</a>
  <a href="/posts" class="<%= current_path?("/posts") ? "active" : "" %>">Posts</a>
</nav>

<p>You are viewing <%= current_path() %> (<%= current_method() %>).</p>
```

For prefix matches (e.g. any path under `/users`), compose with `current_path().starts_with("/users")`.

### Hover Preload

Soli auto-injects a small `<script>` tag into every HTML response that listens for `mouseover` on links and adds a `<link rel="prefetch" as="document">` so the browser warms its document-prefetch cache before the user clicks. The script is served at `/__soli/prefetch.js` — an external file, not inline, so apps with strict CSP (no `unsafe-inline`) work out of the box. Browsers send these requests with a `Sec-Purpose: prefetch` header (older browsers `Purpose: prefetch`), so your backend can log or differentiate them.

**What you get for free:**

- Same-origin GET links only; cross-origin, `mailto:`, `tel:`, and in-page `#fragment` links are skipped.
- 65 ms hover debounce so fly-over hovers don't waste bandwidth.
- Skipped on `navigator.connection.saveData` or 2G networks.
- Each URL prefetched at most once per page load.
- Works on touch devices: `touchstart` triggers an immediate prefetch (strong intent).

**Opt out per link:**

```erb
<a href="/heavy-report" data-no-prefetch>Heavy Report</a>

<!-- Or on a container to cover everything inside -->
<section data-no-prefetch>
  <a href="/a">A</a>
  <a href="/b">B</a>
</section>
```

Also skipped: `<a data-method="post">` (Rails-style non-GET link helpers).

**Opt out globally:**

```bash
SOLI_PREFETCH=off soli serve .
```

`off`, `false`, `0`, and `no` all disable. Anything else (or unset) keeps it on.

**Caching defaults:** every HTML response from a controller — whether you call `render(...)` explicitly or let an OOP controller action auto-render its matching view — carries two headers automatically so the prefetch actually delivers instant navigation:

- **`ETag: W/"<16-hex>"`** — a content-derived *weak* validator (FNV-1a over the rendered body, computed after live-reload/prefetch script injection so it reflects the exact bytes on the wire). Weak, not strong, so it survives the content-encoding transforms a CDN applies (Cloudflare and friends strip strong ETags when they re-compress; weak ones pass through).
- **`Cache-Control: private, no-cache`** — the browser may cache, shared caches (CDN, reverse proxy) may not; the entry must be revalidated before reuse.

On the actual click, the browser sends `If-None-Match: W/"<etag>"`. If the rendered body would be identical, the framework short-circuits to **`304 Not Modified`** with just the validator headers — no body re-transmission. Result: the prefetched body is consumed as the navigation response, so the click feels instant.

**Behind a CDN (Cloudflare, etc.):** that `304` round-trip only works if the conditional `GET` reaches the origin. Some edge configurations don't relay it — a "Cache Everything" rule, edge revalidation, or HTML-transform features (Rocket Loader, Email Obfuscation, Mirage) that need the full body — so the click re-downloads the whole page and the prefetch is wasted. To make the feature robust regardless of edge config, Soli detects the `Sec-Purpose: prefetch` request and answers it with **`Cache-Control: private, max-age=30`** instead of `no-cache`. The prefetched HTML is then *fresh* in the browser's own (private) cache for a short window, so the click reuses it directly — **no conditional GET, so the CDN never gets a vote.** Normal navigations are unaffected: they don't carry the prefetch header, so they still get `private, no-cache`. Tune the window with `SOLI_PREFETCH_TTL` (seconds, clamped 1–300; default 30), or set it low if your pages change second-to-second.

> If your CDN rewrites `Cache-Control` for the browser (Cloudflare's **Browser Cache TTL** set to anything other than *Respect Existing Headers*), it can override this `max-age`. Leave Browser Cache TTL on *Respect Existing Headers* for the app hostname.

**Override per response** when the defaults don't fit. Set your own `Cache-Control` (and optionally `ETag`) in the response headers and the framework defaults step aside:

```soli
def downloads
  # One-shot download — never reuse; always re-fetch.
  return {
    "status": 200,
    "headers": {"Cache-Control": "no-store", "Content-Type": "text/csv"},
    "body": csv_bytes
  }
end
```

**Gotchas:**

- **`Cache-Control: no-store`** (explicit, in your response) disables the cache entirely — prefetch still fires but the browser re-fetches on click. Use for sensitive one-shot pages.
- **POST/PUT/DELETE responses** aren't cached regardless, so nothing special is needed there.
- Per-request **`Set-Cookie`** headers (flash messages, CSRF token rotation) can cause some browsers to ignore the cache entry even with good `Cache-Control`. In that case the prefetch still warms the TCP/TLS connection and any server-side caches, so the click is at least faster.

### Instant Navigation

On top of hover preloading, Soli auto-injects an instant-navigation script (served at `/__soli/nav.js`) into every HTML response. It intercepts same-origin link clicks, fetches the target page in the background, and **swaps `<body>` in place** — merging the new page's `<title>`, stylesheets, and `meta` tags — while managing the URL bar with `pushState`. The result is Turbo-Drive-style navigation: your CSS and JS stay loaded, Alpine and htmx stay booted, and clicks render near-instantly, all while the app remains plain server-rendered HTML.

When instant navigation is on, it **takes over hover prefetching**: a JavaScript `fetch()` can't consume `<link rel="prefetch">` entries (browser cache partitioning), so `nav.js` prefetches hovered links into its own in-memory cache with the same ergonomics (65 ms debounce, `touchstart`, `data-no-prefetch`, save-data/2G skip). Its prefetch requests carry `Purpose: prefetch`, so all the [Hover Preload](#hover-preload) caching machinery — `SOLI_PREFETCH_TTL`, the ETag/304 revalidation, the CDN notes — applies unchanged. `SOLI_PREFETCH=off` disables the hover warming without disabling click swapping.

**Which clicks are intercepted?** Only plain left-clicks on same-origin GET links. Everything else falls through to the browser:

- Modifier keys (`Cmd`/`Ctrl`/`Shift`/`Alt` — open-in-new-tab intent), middle/right clicks.
- Cross-origin links, `mailto:`/`tel:`/`javascript:`, `target="_blank"` (any target ≠ `_self`), `download` links.
- `<a data-method="post">` and friends (non-GET link helpers).
- Links carrying any `hx-*`/`data-hx-*` attribute or inside `[hx-boost]` — htmx owns those.
- Anything that already called `preventDefault()` (Alpine `@click.prevent`, your own handlers).
- Same-page `#fragment` links (native anchor scroll).

**Opt out:**

```erb
<!-- Per link, or per container -->
<a href="/legacy-page" data-no-nav>Legacy page</a>
<section data-no-nav> ... </section>

<!-- Per page (both the current page and any page navigated to) -->
<meta name="soli-nav" content="off">
```

```bash
# Globally — restores plain hover preloading (prefetch.js)
SOLI_NAV=off soli serve .
```

**Lifecycle events** fire on `document` so you can hook in:

| Event | Cancelable | When |
|-------|-----------|------|
| `soli:visit` | yes — cancel to force a full navigation | Before a visit starts; `detail.url` |
| `soli:before-render` | yes — cancel to force a full navigation | After fetch, before the swap; `detail.newDocument` |
| `soli:load` | no | After every swap — the re-initialization hook |

**`DOMContentLoaded` keeps working.** The event itself fires once per document and never again after a swap — but inline scripts re-executed by a visit routinely register `DOMContentLoaded`/`load` listeners, so the framework *replays* them: once the event has already fired, registering a listener for it invokes the listener immediately (the same semantics as jQuery's `.ready()`). Your existing init code — sliders, lightboxes, anything wrapped in `DOMContentLoaded` — works after swaps without changes. The same replay covers `alpine:init`/`alpine:initialized`: a page-specific bundle first executed by a swap that registers components with `document.addEventListener("alpine:init", () => Alpine.data(...))` works unchanged. For code in **external** scripts (which execute once per tab, not per visit), hook `soli:load` to re-initialize per navigation:

```html
<script>
  function initWidgets() { /* ... */ }
  document.addEventListener("soli:load", initWidgets);  // fires after every swap
  initWidgets();                                        // first full load
</script>
```

Two rules make that hook safe:

- **Make `init` idempotent.** Mark what you set up (`el.dataset.ready = ""`) and skip marked elements, so a second call never doubles a copy button or a listener.
- **Stop what the previous page started.** A swap removes the old body, but not the `requestAnimationFrame` loops, `setInterval`s, `IntersectionObserver`s or `document`/`window` listeners your script created for it: they keep running on detached nodes and pile up with every visit. Keep a `stop()` for each long-lived piece, call it at the start of the next `init`, and have animation loops bail out when `!element.isConnected`.

Test this by **clicking a link** to the page, not by reloading it: a reload always runs every script, so it can never show the bug. Open a page without the widget, click through to one with it, navigate away and come back, and try the back button.

**Script semantics after a swap:** inline `<script>` tags in the new body re-execute on every visit (that's what page-specific init wants). External `<script src>` tags execute **once per URL** for the lifetime of the browser tab — so `alpine.min.js` and `htmx.min.js` in your layout never double-evaluate. Scripts run **sequentially in document order**, each external awaited before the next script executes — the same guarantee the parser gives on a full load, so an inline `tailwind.config = {...}` right after the Tailwind CDN script still finds `tailwind` defined. Only after the whole chain settles does the framework call `Alpine.initTree(document.body)` and `htmx.process(document.body)` — so Alpine components whose `x-data` scope is registered by a page-specific bundle initialize correctly, and `hx-*` attributes in the new body just work.

**Persistent elements (`data-soli-permanent`):** the body swap tears down the old DOM and builds the new page fresh — fine for server-rendered content, but it destroys live client-side widgets that aren't reflected in the server HTML (a map with its rendered tiles, a playing `<video>`, a rich-text editor with unsaved state). Tag such an element with `data-soli-permanent` and an `id`, and the framework lifts the **live** element out of the old body and grafts it over the matching placeholder in the new one — untouched, never reparsed — so the widget keeps running across the navigation with no teardown, no re-initialization, no flicker:

```erb
<div id="gather-map" data-soli-permanent></div>
```

The element persists only between pages that **both** declare it (same `id` + `data-soli-permanent`); navigate to a page without the matching placeholder and it's discarded with the old body. Any inline `<script>` *inside* a permanent element is carried over live and is **not** re-executed on the swap (it already ran). This is the right tool when re-initializing on `soli:load` would mean an expensive rebuild — prefer it over the re-init hook for maps and media players.

**Morph instead of swap (opt-in).** A swap rebuilds the whole body, so everything the layout shares between pages is rebuilt too: a scrolled sidebar jumps back to the top, an open `<details>` closes, text typed in a search box is gone. Ask for a *morph* and the framework patches the live body into the new page instead — nodes that did not change stay the **same DOM nodes**, and only what differs is touched:

```erb
<!-- In the layout: every page rendered with it morphs -->
<meta name="soli-nav" content="morph">
```

```bash
# Or for every page — a page can still ask for content="swap"
SOLI_NAV=morph soli serve .
```

The incoming page's meta decides. Elements are paired by `id` first, then by tag in document order, so giving the stable parts of a layout an `id` (`<aside id="sidebar">`, `<nav id="menu">`) makes the pairing exact. What a morph keeps that a swap loses: the scroll position of kept elements, an open `<details>`/`<dialog>`, what the reader typed into a kept `<input>`/`<textarea>` (unless the server sent a different `value`), focus, running CSS transitions, and loaded `<iframe>`/`<video>` elements that did not change.

The rules that differ from a swap:

- **Scripts:** a `<script>` that is identical on both pages has already run and is **not** run again; a new or changed one runs, in document order, with the same external-script and `DOMContentLoaded` handling as a swap.
- **Alpine:** a component (`x-data`) is **replaced whole**, not patched — Alpine rewrites what it renders, so there is no server HTML left to compare against. Its state resets exactly as with a swap; use `data-soli-permanent` for a component that must keep its state. Components the morph brings in are initialized after the scripts have run; the ones it removes are destroyed.
- **Fallbacks:** a page with an Alpine `x-teleport` on either side is swapped, not morphed. `data-soli-permanent` works in both modes.

**History and scrolling:** back/forward are handled via `popstate` with a refetch — which the ETag machinery answers with a cheap `304`, served from the browser's HTTP cache. Scroll position is restored on back-navigation; forward visits scroll to the top (or to the `#fragment` target if the link had one).

**View Transitions (opt-in):** add the same meta tag Turbo uses and swaps animate with the [View Transition API](https://developer.mozilla.org/en-US/docs/Web/API/View_Transition_API) in supporting browsers:

```html
<meta name="view-transition" content="same-origin">
```

**Graceful degradation:** non-HTML responses (downloads, JSON), fetch failures, and redirects that leave the origin all fall back to a normal full navigation automatically. (Alpine `x-teleport` pages swap fine — the swap destroys the old Alpine tree, which runs each teleport's cleanup, before replacing the body and re-initializing.) Error pages (404/500) that render HTML are swapped in like any other page, with the URL updated to the final response URL.

### DateTime Functions

These functions help you work with dates and times in templates.

#### datetime_now()

Returns the current Unix timestamp (UTC).

```erb
<p>Current timestamp: <%= datetime_now() %></p>
```

#### datetime_format(timestamp, format)

Formats a Unix timestamp using strftime format specifiers.

**Parameters:**
- `timestamp` (Int|String) - Unix timestamp or date string
- `format` (String) - strftime format string

Common format specifiers:
- `%Y` - 4-digit year (2024)
- `%m` - 2-digit month (01-12)
- `%d` - 2-digit day (01-31)
- `%H` - 24-hour hour (00-23)
- `%M` - Minute (00-59)
- `%S` - Second (00-59)
- `%B` - Full month name (January)
- `%b` - Abbreviated month name (Jan)
- `%A` - Full weekday name (Monday)
- `%a` - Abbreviated weekday name (Mon)

```erb
<p>Created: <%= datetime_format(item["created_at"], "%Y-%m-%d") %></p>
<p>Date: <%= datetime_format(item["created_at"], "%B %d, %Y") %></p>
<p>Time: <%= datetime_format(item["created_at"], "%H:%M:%S") %></p>
<p>Today: <%= datetime_format(datetime_now(), "%A, %B %d, %Y") %></p>
```

#### datetime_parse(string)

Parses a date string to a Unix timestamp.

Supported formats:
- RFC 3339: `"2024-01-15T10:30:00Z"`
- ISO datetime: `"2024-01-15T10:30:00"` or `"2024-01-15 10:30:00"`
- ISO date: `"2024-01-15"`

```erb
<% let ts = datetime_parse("2024-01-15") %>
<p>Parsed: <%= datetime_format(ts, "%B %d, %Y") %></p>
```

Returns `null` if parsing fails.

#### datetime_add_days(timestamp, days)

Adds (or subtracts) days from a timestamp.

```erb
<% let tomorrow = datetime_add_days(datetime_now(), 1) %>
<p>Tomorrow: <%= datetime_format(tomorrow, "%Y-%m-%d") %></p>

<% let last_week = datetime_add_days(datetime_now(), -7) %>
<p>Last week: <%= datetime_format(last_week, "%Y-%m-%d") %></p>
```

#### datetime_add_hours(timestamp, hours)

Adds (or subtracts) hours from a timestamp.

```erb
<% let in_two_hours = datetime_add_hours(datetime_now(), 2) %>
<p>In 2 hours: <%= datetime_format(in_two_hours, "%H:%M") %></p>
```

#### datetime_diff(timestamp1, timestamp2)

Returns the difference between two timestamps in seconds.

```erb
<% let diff = datetime_diff(item["created_at"], datetime_now()) %>
<p>Age in seconds: <%= diff %></p>
```

#### time_ago(timestamp)

Returns a human-readable relative time string.

**Parameters:**
- `timestamp` (Int|String) - Unix timestamp or date string

```erb
<p>Updated: <%= time_ago(item["updated_at"]) %></p>
<p>Posted: <%= time_ago(post["created_at"]) %></p>
```

Output examples:
- "5 seconds ago"
- "2 minutes ago"
- "1 hour ago"
- "3 days ago"
- "2 weeks ago"
- "1 month ago"
- "2 years ago"

### Complete DateTime Example

```erb
<article>
  <h1><%= post["title"] %></h1>

  <div class="meta">
    <span>Published: <%= datetime_format(post["created_at"], "%B %d, %Y") %></span>
    <span>(<%= time_ago(post["created_at"]) %>)</span>
  </div>

  <% if post["updated_at"] != post["created_at"] %>
    <div class="updated">
      Last updated: <%= time_ago(post["updated_at"]) %>
    </div>
  <% end %>

  <div class="content">
    <%= post["content"] %>
  </div>

  <footer>
    <p>Copyright <%= datetime_format(datetime_now(), "%Y") %></p>
  </footer>
</article>
```

### Internationalization (I18n) Functions

These functions help you build multilingual applications.

#### locale()

Returns the current locale code.

```erb
<p>Current language: <%= locale() %></p>
```

#### set_locale(code)

Overrides the locale for the rest of this request.

```erb
<% set_locale("fr") %>
<p>Now using French: <%= locale() %></p>
```

You rarely need it: a request already starts with a locale of its own — a
`locale` value in the session, else a `locale` cookie, else the best match for
`Accept-Language` among the locales you ship, else `SOLI_DEFAULT_LOCALE`. It is
restored when the request ends, so it never carries over to the next visitor
served by that worker.

#### t(key, params)

Translates a key using the current locale. Supports interpolation with parameters.
A key with no translation renders as itself, so an untranslated string is
visible on the page rather than silently blank.

```erb
<h1><%= t("welcome.title") %></h1>
<p><%= t("welcome.greeting", {"name": user["name"]}) %></p>
```

Translation files are stored in `config/locales/`:

```yaml
# config/locales/en.yml
en:
 welcome:
  title: "Welcome"
  greeting: "Hello, %{name}!"

# config/locales/fr.yml
fr:
 welcome:
  title: "Bienvenue"
  greeting: "Bonjour, %{name}!"
```

#### l(timestamp, format)

Localizes a date/time according to the current locale.

**Parameters:**
- `timestamp` (Int) - Unix timestamp in seconds
- `format` (String) - Format name or strftime string

**Named formats:**
- `"short"` - Short date (e.g., "01/15/2024" or "15/01/2024")
- `"long"` - Long date (e.g., "January 15, 2024" or "15 janvier 2024")
- `"full"` - Full date with weekday (e.g., "Monday, January 15, 2024")
- `"time"` - Time only (e.g., "10:30" or "10h30")
- `"datetime"` - Date and time combined
- Or any strftime format string (e.g., "%d %B %Y")

```erb
<p>Date: <%= l(timestamp, "short") %></p>       <!-- en: 01/15/2024 | fr: 15/01/2024 -->
<p>Date: <%= l(timestamp, "long") %></p>        <!-- en: January 15, 2024 | fr: 15 janvier 2024 -->
<p>Date: <%= l(timestamp, "full") %></p>        <!-- en: Monday, January 15, 2024 | fr: lundi 15 janvier 2024 -->
<p>Time: <%= l(timestamp, "time") %></p>        <!-- en: 10:30 AM | fr: 10h30 -->
<p>Custom: <%= l(timestamp, "%d %b %Y") %></p>  <!-- en: 15 Jan 2024 | fr: 15 janv. 2024 -->
```

### Complete I18n Example

```erb
<% set_locale(user["preferred_locale"]) %>

<html lang="<%= locale() %>">
<head>
  <title><%= t("site.title") %></title>
</head>
<body>
  <h1><%= t("products.header") %></h1>

  <% for product in products %>
    <div class="product">
      <h2><%= product["name"] %></h2>
      <p class="price"><%= currency(product["price"]) %></p>
      <p class="stock"><%= t("products.in_stock", {"count": product["quantity"]}) %></p>
      <p class="updated"><%= t("products.last_updated") %>: <%= l(product["updated_at"], "long") %></p>
    </div>
  <% end %>

  <footer>
    <p><%= t("footer.copyright", {"year": datetime_format(datetime_now(), "%Y")}) %></p>
  </footer>
</body>
</html>
```

---

## Application Helpers

When you create a new application with `soli new`, a starter helper file is generated at `app/helpers/application_helper.sl`. These helpers complement the built-in functions and are automatically available in all templates.

### truncate_text(text, length, suffix)

Shortens text longer than `length` characters to `length` characters, the
suffix included: it keeps the first `length - len(suffix)` characters and
appends the suffix. Text that already fits comes back unchanged, and a suffix
longer than `length` comes back alone. It counts characters, not bytes, so
accented text is cut where you expect.

**Parameters:**
- `text` (String) - The text to truncate
- `length` (Int) - The most characters the result may have, suffix included
  (a suffix longer than `length` comes back alone)
- `suffix` (String) - What marks the cut: `"..."`, `"…"`, `" [more]"`

```erb
<p><%= truncate_text(post["content"], 100, "...") %></p>
<!-- "This is a very long article that continues..." -->

<p><%= truncate_text(title, 50, " [more]") %></p>
<!-- "This is a long title that gets cut [more]" -->

<p><%= truncate_text("héllo wörld", 8, "…") %></p>
<!-- "héllo w…" -->
```

### number_with_delimiter(number, delimiter)

Formats a number with thousands separators for display. The integer part is
grouped in threes; a leading sign and any fractional part are preserved.

**Parameters:**
- `number` (Int|Float|String) - The number to format
- `delimiter` (String, optional) - The separator inserted between groups (default `","`)

```erb
<p>Views: <%= number_with_delimiter(1234567) %></p>
<!-- "1,234,567" -->

<p>Population: <%= number_with_delimiter(population) %></p>

<!-- Override with a specific delimiter -->
<p>Custom: <%= number_with_delimiter(1234567, "'") %></p>
<!-- "1'234'567" -->
```

### currency(amount, symbol)

Formats a number as currency. Locale-aware by default - automatically uses the correct symbol, delimiter, and symbol position for the current locale.

**Parameters:**
- `amount` (Int|Float) - The amount to format
- `symbol` (String, optional) - Currency symbol (auto-detected from locale if not specified)

```erb
<p>Price: <%= currency(1000) %></p>
<!-- en: "$1,000" | fr: "1 000 €" | de: "1.000 €" | ja: "¥1,000" -->

<p>Total: <%= currency(order["total"]) %></p>

<!-- Override with specific symbol -->
<p>Pounds: <%= currency(1234, "£") %></p>
<!-- "£1,234" -->
```

**Supported locales:**
| Locale | Symbol | Format |
|--------|--------|--------|
| en (default) | $ | $1,234 |
| fr | € | 1 234 € |
| de, es, it, pt | € | 1.234 € |
| ja, zh | ¥ | ¥1,234 |
| ru | ₽ | 1 234 ₽ |

### pluralize(count, singular, plural)

Returns a pluralized string based on count.

**Parameters:**
- `count` (Int) - The count to check
- `singular` (String) - Singular form of the word
- `plural` (String, optional) - Plural form (default: singular + "s")

```erb
<p><%= pluralize(1, "item") %></p>
<!-- "1 item" -->

<p><%= pluralize(5, "item") %></p>
<!-- "5 items" -->

<p><%= pluralize(cart_count, "item", "items") %></p>

<p><%= pluralize(person_count, "person", "people") %></p>
<!-- "1 person" or "3 people" -->

<p><%= pluralize(comment_count, "comment") %> on this post</p>
<!-- "12 comments on this post" -->
```

### capitalize(text)

Upper-cases the first letter of a string and leaves the rest as it is. The
`capitalize` string method lowercases the rest: `"hello WORLD".capitalize` gives
`"Hello world"`.

**Parameters:**
- `text` (String) - The text to capitalize

```erb
<p><%= capitalize("hello world") %></p>
<!-- "Hello world" -->

<p><%= capitalize("hello WORLD") %></p>
<!-- "Hello WORLD" -->

<p><%= capitalize(user["status"]) %></p>
<!-- "Active" (if status was "active") -->
```

### link_to(text, url, css_class)

Generates an HTML anchor tag with proper escaping to prevent XSS attacks.

**Parameters:**
- `text` (String) - Link text (will be HTML escaped)
- `url` (String) - Link URL (will be HTML escaped)
- `css_class` (String, optional) - CSS class(es) to add

```erb
<%= link_to("Home", "/") %>
<!-- <a href="/">Home</a> -->

<%= link_to("View Profile", "/users/" + user["id"]) %>
<!-- <a href="/users/123">View Profile</a> -->

<%= link_to("Edit", "/posts/" + post["id"] + "/edit", "btn btn-primary") %>
<!-- <a href="/posts/456/edit" class="btn btn-primary">Edit</a> -->

<nav>
  <%= link_to("Dashboard", "/dashboard", "nav-link") %>
  <%= link_to("Settings", "/settings", "nav-link") %>
  <%= link_to("Logout", "/logout", "nav-link text-danger") %>
</nav>
```

### slugify(text)

Converts text to a URL-friendly slug by lowercasing, replacing spaces and special characters with hyphens.

**Parameters:**
- `text` (String) - The text to convert to a slug

```erb
<%= slugify("Hello World!") %>
<!-- "hello-world" -->

<%= slugify("My Blog Post Title") %>
<!-- "my-blog-post-title" -->

<%= slugify("Café & Restaurant") %>
<!-- "cafe-restaurant" -->

<a href="/posts/<%= slugify(post["title"]) %>">
  <%= post["title"] %>
</a>
<!-- <a href="/posts/my-awesome-post">My Awesome Post</a> -->
```

### paginate(pagination, options)

Renders a pagination navigation control from the result of `Model.paginate(...)` (or the inner `pagination` hash).

**Parameters:**
- `pagination` (Hash) — the pagination metadata (`{page, per, total, total_pages}`)
- `options` (Hash, optional)
  - `"path"`: base URL/path for links (falls back to current request path)
  - `"param"`: query parameter name (default `"page"`)
  - `"window"`: how many page numbers to show around the current page (default `2`)
  - `"class"`: extra CSS class(es) on the `<nav>`

Returns raw HTML (use `<%- %>`).

```erb
<%- paginate(@pagination, {"path": users_path()}) %>
```

Generates semantic `<nav class="pagination">` with Previous/Next and page links. Preserves other query parameters when possible.

### component(name, data)

See the full [Components](#components) section for the dedicated `component()` helper and recommended file layout.

### Complete Application Helpers Example

```erb
<div class="product-card">
  <h2><%= capitalize(product["name"]) %></h2>

  <p class="description">
    <%= truncate_text(product["description"], 150, "...") %>
  </p>

  <div class="pricing">
    <span class="price"><%= currency(product["price"]) %></span>
    <span class="stock"><%= pluralize(product["stock"], "unit") %> available</span>
  </div>

  <div class="stats">
    <span><%= number_with_delimiter(product["views"]) %> views</span>
    <span><%= pluralize(product["review_count"], "review") %></span>
  </div>

  <div class="actions">
    <%= link_to("View Details", "/products/" + product["id"], "btn btn-secondary") %>
    <%= link_to("Add to Cart", "/cart/add/" + product["id"], "btn btn-primary") %>
  </div>
</div>
```

### Customizing Application Helpers

You can add your own helpers by editing `app/helpers/application_helper.sl`:

```soli
# app/helpers/application_helper.sl

# ... existing helpers ...

# Custom helper: format a 10-digit phone number as (555) 123-4567
def format_phone(number)
  digits = Regex.replace_all("[^0-9]", number, "")
  return number unless len(digits) == 10

  "(" + digits.substring(0, 3) + ") " + digits.substring(3, 6) + "-" + digits.substring(6, 10)
end

# Custom helper: a mailto link; output it raw, <%- mail_to(user.email, "Write to us") %>
def mail_to(email, text)
  "<a href=\"mailto:" + html_escape(email) + "\">" + html_escape(text) + "</a>"
end
```

A top-level `const` in a helper file is visible to that file's helpers (and
to the other helpers), so a lookup table can sit next to the helper that reads
it. Constants are evaluated once, when helpers load, after every helper is
defined — an initializer may call one:

```soli
# app/helpers/status_helper.sl
const STATUS_LABELS = ["up", "late", "overdue"]

def status_label(i)
  STATUS_LABELS[i]
end
```

A helper you define wins over a framework function of the same name — a
route helper (`posts_path`), the form builder's `form_with`, `button_to` or
`csrf_field`, `Retry`, a builtin — in every view, partial and component,
`<%= render "x" %>` partials included. A local, or a controller `@ivar`, of
the same name wins over the helper. Helpers are looked up where the view
looks names up; nothing copies them into a partial's data. The framework's
own code keeps its own: a `csrf_field` helper of yours changes what
`<%- csrf_field() %>` prints, not the token `form_with` and `button_to` embed.

A helper runs in the helpers' own scope, not the view's. It sees the builtins a
script sees (`len`, `html_escape`, `h`, `time_ago`, `partial`, …), the other
helpers and the request (`req`, `params`, `session`, `cookies`, `headers`). It
does not see the functions only a view has: `substring(...)`, `t(...)`,
`l(...)`, `datetime_format(...)`, `public_path(...)`,
`number_with_delimiter(...)`, `paginate(...)`, `component(...)`, the form
builder and the route helpers. A helper called from a view reads such a name
as nil, so calling it fails with "Cannot call non-function value" and the page
answers 500. Call the string methods instead (`text.substring(0, 3)`,
`text.upcase`), or compute the value in the view and pass it to the helper.

---

## Layouts

Wrap views in a common layout:

```erb
<!-- app/views/layouts/application.html.slv -->
<!DOCTYPE html>
<html>
<head>
  <title><%= title %></title>
</head>
<body>
  <nav>
    <a href="/">Home</a>
    <a href="/about">About</a>
  </nav>

  <main>
    <%= yield %>
  </main>

  <footer>
    &copy; 2024 My App
  </footer>
</body>
</html>
```

Use layout with render:

```soli
def index
  render("home/index", {
    "title": "Welcome"
  }, "layouts/application")
end
```

### Share Tags (Open Graph)

A link to a page is previewed — in Slack, X, LinkedIn, an email — from the
page's Open Graph and Twitter tags. `soli new` writes them into
`layouts/application.html.slv`, and the app's `CLAUDE.md` asks every layout
added later to carry them:

```erb
<% share_description = description ?? "A web app built with Soli." %>
<% share_url = absolute_url(req ? req["path"] : "/") %>
<meta name="description" content="<%= share_description %>">
<link rel="canonical" href="<%= share_url %>">
<meta property="og:type" content="website">
<meta property="og:title" content="<%= title %> - Soli App">
<meta property="og:description" content="<%= share_description %>">
<meta property="og:url" content="<%= share_url %>">
<meta property="og:image" content="<%= absolute_url(og_image ?? "/images/og.png") %>">
<meta property="og:image:width" content="1200">
<meta property="og:image:height" content="630">
<meta name="twitter:card" content="summary_large_image">
```

- An action sets `@title` and `@description`; `@og_image` replaces the image
  for one page.
- `absolute_url(path)` is a helper in the generated
  `app/helpers/application_helper.sl`. It prefixes `APP_URL` from `.env`
  (`https://myapp.example.com`), else the first host of `SOLI_APP_HOSTS` over
  https, and leaves the path relative when neither is set. It never reads the
  request's `Host` header, which the client controls.
- The image is `public/images/og.png`, a generic 1200×630 "Built with Soli"
  card: replace it with the app's own. Platforms ignore SVG images here.
- `req["path"]` has no query string, so `/posts?page=2` is shared as `/posts`.

## Named Content with `content_for`

A plain `<%= yield %>` gives the layout exactly one insertion point. When a
page needs to inject content *elsewhere* in the layout — a page-specific
`<script>` in the `<head>`, a sidebar, extra meta tags — capture it in the
view with `content_for` and read it back in the layout with a named `yield`:

```erb
<!-- app/views/reports/show.html.slv -->
<% content_for "head" do %>
  <script src="/js/chart.js"></script>
<% end %>

<h1><%= report.title %></h1>
```

```erb
<!-- app/views/layouts/application.html.slv -->
<html>
<head>
  <title><%= title %></title>
  <%= yield "head" %>
</head>
<body>
  <%= yield %>
</body>
</html>
```

Semantics:

- **Views and partials can capture.** A `content_for` block inside a partial
  registers into the same store as the view that rendered it.
- **Repeated captures append.** Two `content_for "head"` blocks concatenate
  in document order (Rails semantics).
- **Missing names render empty.** `<%= yield "head" %>` emits nothing when no
  view captured `"head"` — no guard needed, no error.
- **No double-escaping.** The captured fragment is already-rendered template
  output: interpolations inside the block were escaped at capture time, and
  the named `yield` splices the result raw — exactly like the main `yield`.
- **Names are string literals** (`"head"` or `'head'`), so the layout's
  insertion points are known at parse time.

`content_for("name")` also works as a read-form in the layout, equivalent to
`yield "name"`:

```erb
<%= content_for("head") %>
```

To wrap a section in markup only when something was captured, use the
`content_for?` predicate:

```erb
<% if content_for?("sidebar") %>
  <aside class="sidebar">
    <%= yield "sidebar" %>
  </aside>
<% end %>
```

`content_for?("name")` returns `true` only when a non-empty capture exists
for that name.

## Partials

Reuse template fragments:

```erb
<!-- app/views/partials/user_card.html.slv -->
<div class="user-card">
  <h3><%= user.name %></h3>
  <p><%= user.email %></p>
</div>
```

Include partials — use `partial(...)` as the short alias for `render_partial(...)`:

```erb
<%= partial("partials/user_card", {"user": current_user}) %>

<% for user in users %>
  <%= partial("partials/user_card", {"user": user}) %>
<% end %>

<!-- render_partial(...) still works and is identical -->
<%= render_partial("partials/user_card", {"user": current_user}) %>
```

### Inherited instance variables

Partials **and** components inherit the current controller's `@instance`
variables, just like the main view — so a partial can read `@current_user` or
`@posts` without threading them through the locals hash:

```erb
<%# controller: @current_user = User.find(id) %>
<%= partial("shared/avatar") %>   <%# the partial reads @current_user directly %>
```

A partial reads them as names in its scope, after its own locals: nothing is
copied into the hash you pass, and `partial()` / `component()` leave that hash
as it was. An explicit local always wins over an inherited ivar of the same
name, an inherited ivar wins over a helper of the same name (as it does in the
view), and the framework internals (`req`, `params`, `session`, `headers`) are
not inherited.

Called from a helper, a service or an action rather than from a view,
`partial()` / `render_partial()` also gives the partial `req`, `params` and
`cookies`. Those go into a copy, so your hash keeps only your keys there too:
a `json_script(opts)` after the call shows no request.

### The `locals` hash

Partials expose their entire context hash as a `locals` variable, mirroring
Rails' `local_assigns`. You don't need this for everyday partials — bare
identifiers work and read better:

```erb
<!-- Caller -->
<%= partial("user_card", {"user": current_user, "size": "lg"}) %>

<!-- Inside the partial -->
<div class="user-card user-card--<%= size %>">
  <h3><%= user.name %></h3>
</div>
```

Reach for `locals[...]` when a key would collide with a reserved word or a
builtin function. For example, `class` is reserved and bare `class` fails to
parse; `type` is a global builtin, so bare `type` resolves to the function
and auto-calls with zero args. In both cases, bracket access returns the
string the caller passed:

```erb
<!-- Caller -->
<%= partial("shared/icon", {"name": "bell", "class": "h-6 w-6"}) %>

<!-- Inside shared/_icon.html.slv -->
<svg class="<%= locals["class"] %>" data-icon="<%= name %>">…</svg>
```

Missing keys return `null`, so the usual `.nil?` pattern applies without
guards:

```erb
<% let css = locals["class"].nil? ? "h-5 w-5" : locals["class"] %>
```

`locals` is always defined, even when the partial is rendered without a
data hash — in that case it's an empty hash, so `locals[anything]` is safe
and returns `null`.

Besides the keys you passed, `locals` holds the controller's inherited
`@ivars` (your keys win over them), so `locals["current_user_id"]` reads an
`@current_user_id` the caller did not pass. View helpers are not in it.

## Components

A bare component name such as `stat_card` resolves under `components/`. Soli caches the template lookup and the derived name `StatCardComponent` per worker. It still looks up the current class for each render. This lookup cache does not store rendered HTML.

Soli ships a lightweight component system for reusable UI primitives. The `component()` helper gives you a dedicated convention that is clearer than scattering everything under `partials/`.

While `partial()` is great for one-off extracted fragments, `component()` signals that you're rendering a designed, named building block (cards, rows, badges, empty states, stat blocks, etc.).

### The `component()` helper

```erb
<%- component("stats_card", {
  "label": "Active Users",
  "value": 1243,
  "trend": "+18%"
}) %>
```

Resolution rules:

- If the name contains `/` or `.`, it is treated as a relative path from `app/views/`.
- Otherwise Soli looks for `components/<name>.html.slv`.

Data works exactly like partials: values are exposed as bare variables. Use `locals["key"]` only when the key collides with a builtin or reserved word. Components also inherit the controller's `@instance` variables (see [Inherited instance variables](#inherited-instance-variables)).

The function-call form passes only a data hash — it has no captured body, so a `<%= yield %>` inside the component writes the `"content"` key, escaped like any `<%= %>`, and nothing when the hash has none. It never writes the controller's `@content`. To pass markup into the default slot, use the [block form](#block-syntax-and-slots). A partial's `<%= yield %>` follows the same rules.

### Component files

Component files live under `app/views/components/`. They do **not** need a leading underscore (unlike partials), and may have one: `component("stats_card")` and `partial("components/stats_card")` both render `components/stats_card.html.slv`, else `components/_stats_card.html.slv`. A file under `components/` is found the same way whichever helper asks for it; when neither exists, the error names both files.

```erb
<!-- app/views/components/stats_card.html.slv -->
<div class="stats-card">
  <div class="label"><%= label %></div>
  <div class="value"><%= number_with_delimiter(value) %></div>
  <% if trend %>
    <div class="trend"><%= trend %></div>
  <% end %>
</div>
```

### Component classes

A component can have a class for the logic its template should not carry. Put it in `app/components/` (a flat directory) and name it after the template: `components/stats_card.html.slv` pairs with `StatsCardComponent`. `soli generate component --class` emits `class StatsCardComponent < Component`. The empty `Component` base is optional for a class you write by hand; a template with no class still renders.

```soli
# app/components/stats_card_component.sl
class StatsCardComponent < Component
  label: String
  value: Int
  trend: String

  def before_render
    @trend = "+0%" if @trend.blank?
  end

  def tone
    @value > 1000 ? "text-green-500" : "text-gray-400"
  end
end
```

```erb
<!-- app/views/components/stats_card.html.slv -->
<div class="stats-card <%= this.tone() %>"><%= label %>: <%= value %> (<%= this.trend %>)</div>
```

- The props passed to `component(...)` become the instance's **fields** (a declared field that was not passed is `nil`), and the instance is bound in the template as **`this`**. The props are still bare locals, exactly as for a class-less component.
- `before_render`, if defined, runs first. Use it to derive fields; raising there fails the render with the class named in the message.
- The class is found by the last segment of the template name (`cards/stat` → `StatComponent`), so class files are flat. A component with no class renders as before.
- Class files load with the app (and on hot reload) into the same environment as view helpers, so their methods can call helpers and builtins.
- `soli generate component stats_card --class` writes the template and a starter class.

### Subdirectories

Group related components naturally:

```
app/views/components/
├── card.html.slv
├── badge.html.slv
├── table/
│   ├── header.html.slv
│   └── row.html.slv
└── form/
    └── field.html.slv
```

```erb
<%= component("table/row", {"record": post}) %>
<%= component("form/field", {"name": "email", "type": "email"}) %>
```

### Block syntax and slots

To pass body content, use the block form — the block body is captured and
exposed to the component as the default slot. Props come from **named
arguments** (`title: "…"`) or an explicit **parenthesized hash**; a paren-less
`component "card", { … } do` does *not* pass the hash (`{` isn't a command
argument), so reach for named args or parentheses. Only a call of
`component` opens the block — `component(…) do` or `component "card"… do`; a
variable that happens to be called `component`
(`<% component["items"].each do |x| %>`) is an ordinary block:

```erb
<%- component "card", title: "Important Notice" do %>
  <p>This is the default slot body.</p>
<%- end %>

<%# equivalent, with an explicit hash %>
<%- component("card", { "title": "Important Notice" }) do %>
  <p>This is the default slot body.</p>
<%- end %>
```

Inside the component template, use `<%= yield %>` for the default slot. The body is markup
already, so `yield` writes it as it is; as a variable it is `content`, which you write with
`<%- content %>`:

```erb
<div class="card">
  <h3><%= title %></h3>
  <div class="body">
    <%= yield %>
  </div>
</div>
```

For named slots, use `content_for` inside the block and `yield "name"` (or `content_for "name"`) in the template. This works because component bodies participate in the content capture system:

```erb
<%- component "card", title: "With header" do %>
  <% content_for "header" do %>
    <strong>Header content</strong>
  <% end %>
  Body
<%- end %>
```

Or, more ergonomically, bind a **slot-builder** with `do |c|` and call
`c.slot("name")` — it desugars to the same `content_for` capture, so it's just
a clearer way to spell named slots (call `c.slot(...)` at the top level of the
block):

```erb
<%- component "card", title: "With header" do |c| %>
  <%- c.slot("header") do %>
    <strong>Header content</strong>
  <%- end %>
  Body
<%- end %>
```

Either form feeds the same named `yield` in the component template:

```erb
<div class="card">
  <header><%= yield "header" %></header>
  <div class="body"><%= yield %></div>
</div>
```

A named slot belongs to the component whose block fills it: the next component on the page
does not see it. A slot the block left out is empty, and `content_for?("header")` says
whether it was filled. What a block captures and its component does not `yield` goes on to
the page, so a `content_for "head"` inside a component body still reaches the layout.

Blocks nest freely: a component inside `form_with`, `content_for` or another component's
slot, in a view, a partial or a layout. `next` or `break` inside a component block drops
that component and goes on with the loop around it.

### Rendering a collection

Pass a `"collection"` to render the component once per item. Each item is bound
to a local named after the component (override with `"as"`), and you also get
`<as>_index` (0-based) and `<as>_counter` (1-based). Any other keys pass through
to every item:

```erb
<%- component("post_card", { "collection": posts }) %>

<%# custom local name + a shared prop for every item %>
<%- component("post_card", { "collection": posts, "as": "post", "compact": true }) %>
```

```erb
<!-- app/views/components/post_card.html.slv -->
<article class="post" data-n="<%= post_counter %>">
  <h2><%= post["title"] %></h2>
</article>
```

### Declaring props

Declare the props a component expects with `props(...)` at the top of the
template. In `--dev`, the renderer warns (in the dev bar's Warnings panel and the
server console) about any declared prop the caller didn't provide — a quick way
to catch a forgotten local. It's a no-op in production, and `soli lint` also
checks the declaration is well-formed (`component/props`):

```erb
<%# app/views/components/stat_card.html.slv %>
<% props("label", "value") %>
<div class="stat">
  <span class="label"><%= label %></span>
  <span class="value"><%= number_with_delimiter(value) %></span>
</div>
```

Optional props just aren't declared. Inherited `@ivars` count as provided, so a
prop your controller sets as `@value` won't warn.

### Caching a component

Pass a `"cache"` option to memoize a component's rendered HTML in the KV cache —
handy for expensive, rarely-changing pieces. `"cache": true` derives the key from
the data; a string sets an explicit key. `"cache_ttl"` sets the lifetime in
seconds. Renders that set a cookie/session or read the clock/random are never
cached, and a cache-backend outage falls back to a normal render:

```erb
<%- component("pricing_table", { "plan": plan, "cache": true }) %>
<%- component("footer", { "cache": "site-footer", "cache_ttl": 3600 }) %>
```

A derived key follows the values in the data, and a record (any object) by its class and
its fields: edit the plan and its table gets a new key. What the record's methods read is
not part of the key: a relation (`plan.features`) queries the database, and the cached
table keeps the features it was rendered with until `cache_ttl` runs out. Pass the related
data in the hash when it should count. Data the key cannot be derived from, such as a
query not run yet (`Plan.where(...)`), renders the component uncached.

A derived key also follows the controller's `@ivars` the component reads. Every key, derived
or named, includes the tenant.
A component that reads the visitor's request (the session, a cookie, `req`, `params`, a
slot of the page) is not kept, and neither is one where a partial or component it includes
reads an `@ivar` or a prop it was not given: pass what it needs in the hash.

A named key (`"cache": "site-footer"`) says that the HTML is the same for everybody: put in
the name whatever makes it differ (`"cart-#{current_user.id}"`).

Every key, derived or named, includes the active locale: a component that calls `t()`
is kept once per language.

### Component catalog (dev)

With `soli serve --dev`, browse every component at **`/__soli/components`** — a
Lookbook-style gallery with a live preview of each component and the inputs it
documents. Give a component example data with a leading `<%# preview: {json} %>`
header, and describe it in the `<%# … %>` comments that follow:

```erb
<%# preview: { "label": "Active", "value": 1243 } %>
<%# A figure with its caption, for dashboards. %>
<% props("label", "value") %>
<div class="stat"><%= label %>: <%= number_with_delimiter(value) %></div>
```

Each preview uses the stylesheets, `<style>` blocks, `<script src>` tags and
static `<html>` and `<body>` classes from `layouts/application.html.slv`.
If the layout calls `partial("shared/head", …)` inside `<head>`, Soli also
reads the assets in `shared/_head.html.slv` and its nested partials in order.
The partial name must be a literal string. Soli skips asset tags that use
expressions other than `public_path("…")` or `asset_path("…")`.

The component renders with the built-in helpers, the app's view helpers
(`app/helpers`) and the `preview` data. Request context isn't available.

Each component's page (`/__soli/components/<name>`) is its technical sheet:

- **Inputs** — the names from `props(...)` (marked, since `--dev` warns when a
  caller leaves one out), the fields of its class with their type, and the
  `preview` keys with their example value (the type is then inferred).
- **Controller variables** — the `@ivars` the template reads. A preview cannot
  set them, so a component that needs them fails to render there.
- **Slots** — the default slot (`yield` / `content`) and each named one
  (`yield "header"`).
- **Usage** — the `component(...)` call filled with the example values, and the
  block form when there are slots.
- **Files** — the template, the component class if there is one, and the
  template source.

An app with its own `ComponentsController` keeps that controller's views in
`app/views/components/` too: a view named after one of its actions (`edit`,
`show`) is a page, not a component, and the catalog leaves it out, saying so.

### Components vs partials

| Situation                              | Recommended helper                  |
|----------------------------------------|-------------------------------------|
| One-off extracted fragment             | `partial("thing", ...)`             |
| Named, reusable UI primitive           | `component("thing", ...)`           |
| Design-system pieces (cards, rows...)  | `component("job_row", ...)`         |
| Internal shared layout helper          | `partial("shared/...", ...)`        |

Both ultimately call the same rendering machinery. The difference is intent and file organization.

### Best practices

- Keep components small and purely presentational.
- Start the file with a `#` comment listing the expected keys (Soli comments inside templates are `#`).
- Let `<%= %>` do the escaping — no `h()` wrapper for user data.
- Choose descriptive names: `user_avatar`, `empty_state`, `job_row`, `stat_block`.
- Use subdirectories when you have more than a handful of components.
- Prefer `component()` over `partial()` for anything that feels like a reusable widget.

### Example: realistic admin component

```erb
<!-- app/views/components/job_row.html.slv -->
# Expected locals:
#   job: Hash with id, script, webhook_url, status, priority
#   status_class: optional extra class

<tr class="job-row <%= status_class || "" %>">
  <td class="font-mono"><%= job["id"] %></td>
  <td><%= job["script"] || job["webhook_url"] %></td>
  <td><span class="status-pill"><%= job["status"] %></span></td>
  <td class="text-right"><%= job["priority"] %></td>
  <td>
    <% if job["status"] == "pending" %>
      <button
        class="btn-xs"
        hx-post="<%= some_action_path(job) %>"
        hx-target="closest tr"
      >
        Run now
      </button>
    <% end %>
  </td>
</tr>
```

Used from a queues view:

```erb
<% for job in @jobs %>
  <%- component("job_row", {
    "job": job,
    "status_class": job["status"] == "failed" ? "is-failed" : ""
  }) %>
<% end %>
```

## Passing Data

Controllers pass data to views:

```soli
def show
  render("posts/show", {
    "title": "My Post",
    "post": post,
    "comments": comments,
    "author": author
  })
end
```

Access in template:

```erb
<h1><%= post.title %></h1>
<div class="content"><%= post.content %></div>

<h2>Comments</h2>
<% for comment in comments %>
  <div class="comment">
    <strong><%= comment.author %></strong>
    <p><%= comment.text %></p>
  </div>
<% end %>
```

## Which Engine Renders a View

In production, workers share the bytecode of each cached view and layout. Each worker renders with its own data and helpers on the same VM engine that runs actions. Components that depend on a local class compile separately on each worker. Its text and its `<%= %>` / `<%- %>` output are written straight into the page, so a list page spends less time in its template. What it renders is the same; nothing in the view changes.

A view compiles when it is made of text, output, `if` / `elsif` / `else`, `unless`, `for` loops (including `xs.each do |x|`), `<% %>` code, component blocks (named slots included), `content_for`, `form_with` / `fields_for` blocks and `<%= render "partial" %>` (with or without a context). `partial(...)`, `component(...)` and every other helper are ordinary calls and compile too, as are `<%- render %>` and `render(...)`. `yield` in a partial or component (its `content` slot, or a named slot) compiles too. A layout compiles too. The partials and components a view renders are compiled the same way, as is one rendered on its own (a controller's `render_partial`).

However small, a template compiles: a two-line partial or layout renders on the VM too. A component a compiled view renders is called inside that render and writes straight into its page; it stays a render of its own when it has a component class, is Markdown, or when the view log, the metrics or the dev prop warnings watch includes. (Before, a template with no loop and fewer than eight dynamic parts stayed on the interpreter: a component rendered on the VM took a render of its own, which cost more than it saved. A page of 50 small components now serves 12 % more requests per second.)

The rules:

- A name a view reads is its data first (the `render` hash and the controller's `@ivars`), then a helper or a builtin (a helper wins over a builtin of the same name), and nil when it is neither. In a partial or component it is the locals passed, then the controller's `@ivars`, then a helper or a builtin. `@title` reads `title`.
- A bare `clock` is the time, as `clock()` is: `<%= ((clock - @started) * 1000).round(2) %>` stays on the VM. A render whose data has a `clock` of its own (a controller's `@clock`), or an app that defines `clock` itself (a helper or a top-level function), fails with an error that names the template: rename one of the two.
- A variable a view assigns (`<% heading = "Posts" %>`) is still there for its layout, and only for that render: one that reuses a builtin's or a helper's name (`<% url = … %>`, `<% h = … %>`) no longer replaces it for the renders that follow on the worker. A bare assignment in a helper body is a local of that call in the same way.
- A zero-argument helper or builtin read without `()` is called where the view reads it — `<% if signed_in? %>`, `<%= current_user %>`. A lambda written bare (`<%= callback %>`) is called too, and its result written. Before 2.29.4 a compiled view read the function itself, which is always truthy.
- A layout compiles as a view does. It reads what its view assigned, then its data.
- `defined("title")` answers for what the view is given and what it assigns: a name the data leaves out, or sets to nil, is not defined. A computed name (`defined("ti" + "tle")`, or one passed to `const_get`) does not compile: the render fails and says so.
- A `for` over a hash yields `[key, value]` pairs; `prices.each do |name, price|` gives the key and the value.
- `<%= settings %>` writes a hash as it prints, `{theme => dark}`, escaped.
- A helper from `app/helpers` runs on the VM, whatever calls it. The names it reads from its closure — builtins, the other helpers, component classes, `req`, `params`, `session`, `cookies`, `headers` — are read from that closure on every call, so a helper still sees the current request (`req` is nil before a request binds it). A name its closure does not hold (a model class, an app function) is read from the app's globals. A name it assigns, even one its closure holds (`req = …`), is a local of that call. A zero-argument function it reads without parentheses — a helper, a builtin, a parameter given one, a `def` inside it — is called (`site_name` as `site_name()`); a lambda read bare is not. A helper the VM cannot compile fails where it is called, and the error names it.
- A function the view calls that returns a value its declared return type does not admit (`def label(n) -> String` returning nil) raises, as anywhere else.

If a view fails while it renders, nothing it wrote is sent: the error is the request's, and the error page names the template. What it captured with `content_for` is taken back, but not a side effect it already had, such as a session value it deleted. Every template renders on the VM, under `--dev` too.

## View Best Practices

1. Keep views simple and focused on presentation
2. Use `component()` for named, reusable UI primitives (cards, rows, badges, etc.)
3. Use `partial()` for one-off fragments or internal helpers
4. Never put business logic in views
5. Use helper functions for complex formatting
6. Escape user-generated content with `h()`

## File Organization

```
app/views/
├── home/
│   ├── index.html.slv
│   └── show.html.slv
├── users/
│   ├── _form.html.slv
│   ├── edit.html.slv
│   └── show.html.slv
├── components/
│   ├── card.html.slv
│   ├── job_row.html.slv
│   └── table/
│       └── row.html.slv
├── partials/
│   ├── _header.html.slv
│   └── _footer.html.slv
└── layouts/
    ├── application.html.slv
    └── docs.html.slv
```
