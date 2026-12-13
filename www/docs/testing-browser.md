# Browser Testing

Soli's request specs test what the server sends. Browser specs test what the
user gets: a real headless Chrome loads the page, runs its JavaScript, and you
drive it with the same kind of helpers you already use for HTTP.

```soli
describe("checkout", fn() {
  test("a customer can place an order", fn() {
    visit("/cart")
    fill_in("Coupon", "SAVE10")
    click_button("Apply")

    assert_text("Discount applied")
    assert_no_page_errors()
  })
})
```

No Node, no npm, no Playwright, no browser download. Soli speaks the Chrome
DevTools protocol from the binary itself — the only requirement is a
Chromium-family browser on the machine.

## Running browser specs

Each browser session starts with a separate profile. Chromium allocates a DevTools port when it opens the socket and reports it to the test runner. Parallel sessions need no manual port configuration.

Browser specs are opt-in, because they need a browser and cost seconds rather
than milliseconds:

```bash
soli test --browser              # run everything, browser specs included
soli test --headed               # same, but watch it happen in a window
```

A spec counts as a browser spec when a directory called `browser` appears
anywhere in its path:

```
tests/
  users_spec.sl              # always runs
  browser/
    checkout_spec.sl         # only with --browser
```

Plain `soli test` sets those aside and says so:

```
Skipping 2 browser spec(s) — add --browser to run them.
```

That is the point of the split: a suite with no browser installed still runs
green, and nobody pays for a browser they did not ask for.

### Choosing a browser

Soli looks for `google-chrome`, `google-chrome-stable`, `chromium`,
`chromium-browser`, `microsoft-edge` and `brave-browser` on `PATH` (and the
usual `/Applications` paths on macOS). To use something else:

```bash
SOLI_CHROME_PATH=/opt/chrome/chrome soli test --browser
```

If nothing is found, `--browser` fails immediately with what it looked for —
rather than thirty seconds later on the first `visit()`.

Being installed is not the same as being launchable, so the first browser found
is not the last word: if it refuses to start, Soli moves on to the next one it
found. A snap-packaged Chromium on a host whose user session has no D-Bus is the
usual case — `snap run` exits before Chromium starts, and the run continues with
Chrome or Edge instead.

When every browser fails, the error names each one and quotes what it printed
before dying:

```
the browser failed to start.
  /snap/bin/chromium: the browser exited during startup (exit status: 1)
    /user.slice/…/session-5337.scope is not a snap cgroup for tag snap.chromium.chromium
Set SOLI_CHROME_PATH to a browser that can run here.
```

Note that `SOLI_CHROME_PATH` pins the browser rather than merely preferring it:
a pinned browser that cannot start fails the run instead of falling through to
another, since silently driving a different browser than the one you asked for
would be worse.

## Navigating

```soli
visit("/posts")                  # relative to this worker's test server
visit("https://example.com")     # absolute URLs work too

page_path()                      # "/posts?page=2"
page_url()                       # "http://127.0.0.1:41731/posts?page=2"
page_title()                     # the <title>
page_text()                      # visible text, as the user sees it
page_html()                      # full markup
```

`visit` returns once the document has finished loading, so any script the page
runs on boot has already run.

## Viewport

Every spec runs at a fixed 1280×800 — not "whatever the browser opens with",
so a responsive layout renders the same on your machine and in CI. Declare a
different one in the spec:

```soli
describe("navigation on a phone", fn() {
  viewport("mobile")                # applies to every test below

  test("the menu collapses", fn() {
    visit("/")
    assert_selector(".menu-toggle")
    assert_no_selector(".sidebar")
  })
})
```

The declaration is part of the suite, like `before_each`: every test in the
`describe` starts in it, and a nested `describe` inherits it unless it declares
its own.

```soli
describe("dashboard", fn() {
  viewport("mobile")

  context("on a wide screen", fn() {
    viewport("wide")                # overrides, for this block only
    test("shows both panes", fn() { ... })
  })

  test("stacks the panes", fn() { ... })   # still the phone
})
```

Sizes can be a preset, a `"WxH"` string, or two numbers:

```soli
viewport("iphone_se")
viewport("1024x768")
viewport(1024, 768)
viewport(1024, 768, {"scale": 2, "mobile": true})
```

| Preset | Size | Pixel ratio | Emulates a device |
|---|---|---|---|
| `mobile`, `iphone` | 390×844 | 3 | yes |
| `iphone_se` | 375×667 | 2 | yes |
| `android` | 412×915 | 2.6 | yes |
| `tablet`, `ipad` | 820×1180 | 2 | yes |
| `laptop` | 1280×800 | 1 | no |
| `desktop` | 1440×900 | 1 | no |
| `wide` | 1920×1080 | 1 | no |

Names are matched loosely, so `"iPhone SE"` and `"iphone-se"` are the same
request.

**Device emulation is more than a narrow window.** The phone and tablet presets
also set the pixel ratio and turn on touch, so `matchMedia("(pointer: coarse)")`
matches and a page that only binds touch handlers is reachable. Pass
`{"mobile": true}` to get the same for an explicit size. A bare size stays a
desktop, so breakpoint tests are not silently given a touch device.

One consequence is worth knowing: with device emulation on, a page *without*
`<meta name="viewport" content="width=device-width">` lays out at 980 CSS
pixels — exactly what a real phone does with it. If a mobile spec sees the
desktop layout, that missing tag is usually why. Soli's generated layout has it.

Resize inside a test when the point of the test is the resize itself:

```soli
test("the sidebar collapses when the window narrows", fn() {
  visit("/dashboard")
  assert_selector(".sidebar")

  viewport("mobile")
  assert_no_selector(".sidebar")
})
```

`viewport()` with no arguments reads back the current one, as
`{"width": 390, "height": 844, "scale": 3, "mobile": true}`.

## Interacting

```soli
click("#save")                   # CSS selector
click_link("Edit")               # a link by its text
click_button("Save")             # a button by its label or value

fill_in("#title", "Hello")       # by selector
fill_in("Full name", "Ada")      # by label text
fill_in("email", "a@b.c")        # by name or placeholder

select_option("#role", "admin")  # by value or visible text
check("#agree")
uncheck("#agree")
choose("#plan_pro")
press("Enter")
press("Alt+d")                   # chords: Alt, Ctrl, Shift, Meta/Cmd
```

Selectors are resolved leniently: a CSS selector first, then a matching
`<label>`, then a field's `name` or `placeholder`. So you can write what you
see on the page rather than what the markup happens to call it.

Clicks are **real input events** dispatched at the element's position, not
`element.click()`. An element covered by an overlay is not clickable in a
browser, and it is not clickable here either — which is the behaviour you want
a test to have.

## Asserting

```soli
assert_text("Saved")             # visible text contains this
assert_no_text("Error")
assert_selector("#toast")        # element is present
assert_no_selector(".error")
assert_page_path("/posts/1")
assert_no_page_errors()          # no uncaught exceptions or console.error
```

**Positive assertions wait.** `assert_text("Saved")` polls until the text
appears or the timeout expires, so a spec does not have to guess how long a
round trip takes. Negative assertions (`assert_no_text`, `assert_no_selector`)
check immediately — waiting for something to *stay* absent would only slow
every passing test down.

Override the wait per call:

```soli
assert_text("Report ready", {"timeout": 30})   # seconds
wait_for("#chart", {"timeout": 30})
```

The default is 10 seconds.

### Waiting explicitly

```soli
wait_for("#toast")               # until the element exists
wait_for_text("Saved")           # until the text appears
```

You need these when the next thing you do is not an assertion — `evaluate`
reads the DOM as it is *right now* and does not wait:

```soli
click("#increment")
wait_for_text("count=1")                                    # wait first…
assert_eq(evaluate("document.title"), "Counter — 1")        # …then read
```

## Escape hatches

```soli
evaluate("window.appVersion")            # any expression, value comes back
evaluate("localStorage.getItem('tok')")
screenshot("/tmp/checkout.png")          # PNG of the current view
page_errors()                            # array of captured JS errors
```

`evaluate` preserves JavaScript's types: a string stays a string even when it
looks like a number, so `evaluate("el.textContent")` on `<span>0</span>` gives
you `"0"`, not `0`.

## Passkeys: a virtual authenticator

A passkey flow needs an authenticator, and a headless browser has none.
`virtual_authenticator()` adds one through Chrome's DevTools `WebAuthn` domain:
the page's `navigator.credentials.create()` and `.get()` are answered by it,
user presence (and by default user verification) granted without a prompt.

```soli
test("a passkey registers, then signs in", fn() {
  # WebAuthn refuses an IP address as the relying party: use localhost.
  visit("/passkeys")
  visit(page_url().replace("127.0.0.1", "localhost"))

  authenticator = virtual_authenticator()
  click_button("Add a passkey")
  wait_for_text("Passkey added")

  credentials = virtual_credentials(authenticator)
  assert_eq(credentials.length, 1)
  assert_eq(credentials[0]["rp_id"], "localhost")
})
```

| Call | |
|---|---|
| `virtual_authenticator(opts?)` | adds one, returns its id. `transport` (`"internal"` — a platform authenticator — or `"usb"`, `"nfc"`, `"ble"`, `"hybrid"`), `user_verification` (default `true`; `false` proves presence only), `resident_key` (default `true`: discoverable credentials) |
| `virtual_credentials(id)` | the passkeys it holds: `credential_id` (base64url, as `WebAuthn.*` reports it), `rp_id`, `user_handle` (the `user_id` given at registration), `sign_count`, `resident` |
| `remove_virtual_authenticator(id)` | removes it now |

Every authenticator a test adds is removed before the next test. Chrome's
virtual authenticator counts its registration as one use, so the first
sign-in reports `sign_count` 2: compare with `virtual_credentials`, not a
literal. Chrome itself refuses to create a discoverable credential on a
`"usb"` key without user verification.

## Signing in

The browser shares the request helpers' cookie jar, so the sign-in you already
have keeps working:

```soli
before_each(fn() {
  login("ada@example.com", "secret")     # a real POST /login
})

test("the dashboard greets the user", fn() {
  visit("/dashboard")                     # arrives already signed in
  assert_text("Welcome back, Ada")
})
```

Cookies flow both ways: a sign-in performed *in the browser* is visible to a
later `get()` and to `signed_in()`.

> `as_user(user)` writes the test server's session store and sets the cookie,
> so it carries into the browser too — with or without the options hash
> (`as_user(7, {"role": "admin"})`).

## What resets between tests

Each test starts with a clean page-error list, empty `sessionStorage` and
`localStorage`, no virtual authenticator, and the viewport its suite
declared. Without that, a panel one
test collapsed — or a resize one test performed — would carry into the rest of
the suite and results would depend on test order.

Cookies are **not** cleared automatically, matching the existing convention for
request specs: sign out explicitly when a test needs a guest.

```soli
before_each(fn() {
  logout()
})
```

The browser itself is reused for the whole worker rather than relaunched per
test, which is why the reset exists at all — and why a suite of thirty browser
specs takes seconds rather than a minute.

## In CI

```yaml
- uses: browser-actions/setup-chrome@v1
  with:
    chrome-version: stable

- run: soli test tests/browser --browser --no-coverage
```

Browser specs parallelise like any other: each test worker gets its own server
*and* its own browser, so `--jobs 3` means three browsers.

## Troubleshooting

**"Browser helpers need a browser: run this spec with `soli test --browser`."**
The spec called `visit()` without the flag. Either add it, or move the spec out
of a `browser/` directory if it does not need one.

**A click fails with "found nothing matching".** The helper waited the full
timeout and never saw the element. Check it is actually rendered (`page_html()`)
and not hidden — a zero-size element has no position to click.

**Flaky-looking failures.** Almost always a missing wait around `evaluate`.
Assertions wait; raw `evaluate` does not.

**Errors from a page you expected to be clean.** `page_errors()` shows what was
captured. Note that `assert_no_page_errors()` covers uncaught exceptions and
`console.error`, not warnings.
