# Session Management

SoliLang provides built-in session management with cookie-based session IDs and in-memory storage.

`Session` is the class: `Session.get`, `Session.set`, `Session.delete`, `Session.has`, `Session.destroy`, `Session.regenerate`, `Session.id`, `Session.driver`, `Session.configure`, `Session.config`. Flash is that object's mailbox: `Session.flash`, `Session.flash_now`, `Session.flashes`. The free functions (`session_get`, `session_set`, `flash`, and the rest) still run, and each warns once per process that it is deprecated. `csrf_token` stays a function.

`Cookie.set` writes a raw cookie and `Cookie.read` reads one. `Cookie.signed(name)` reads a signed cookie; `Cookie.signed(name, value, options?)` writes one. `Cookie.encrypted` is the encrypted pair, and the mode is forced on. `set_cookie` and `read_cookie` still run and warn once. The `cookies` request hash is unchanged, and it is not a place to read a value you need to trust.

## Enabling Sessions

Sessions are automatically available in your controllers. The session cookie is set on all responses.

When a disk session cannot be saved, the response is a server error. Restore access to the original session directory and read the last saved value before retrying. Check any separate database writes before replaying a request.

## Basic Operations

### Reading Session Data

```soli
def profile
  # Check if user is logged in
  if Session.get("authenticated") != true
    return {"status": 401, "body": "Please log in"};
  end

  {
    "status": 200,
    "body": json_stringify({
      "user": Session.get("user"),
      "email": Session.get("email")
    })
  }
end
```

### Writing Session Data

```soli
def login
  data = req["json"];
  username = data["username"];

  # Store user data in session
  Session.set("user", username);
  Session.set("role", "admin");
  Session.set("authenticated", true);

  {
    "status": 200,
    "body": json_stringify({"success": true})
  }
end
```

### Checking Session State

```soli
def is_logged_in() -> Bool
  Session.has("authenticated") && Session.get("authenticated") == true
end
```

### Deleting Session Data

```soli
def remove_item
  removed = Session.delete("temporary_data");
  print("Removed:", removed);
  {"status": 200}
end
```

## Session Security

### Regenerate After Login

Always regenerate the session ID after successful authentication to prevent session fixation:

```soli
def login
  data = req["json"];

  if verify_credentials(data["username"], data["password"])
    # Regenerate session for security
    Session.regenerate;

    # Now set auth data
    Session.set("user_id", get_user_id(data["username"]));
    Session.set("authenticated", true);

    return {"status": 200, "body": "Logged in"};
  end

  {"status": 401, "body": "Invalid credentials"}
end
```

### Destroy Session on Logout

```soli
def logout
  Session.destroy;

  {
    "status": 200,
    "body": json_stringify({"success": true})
  }
end
```

## Session Middleware Example

Create a reusable authentication middleware:

```soli
# app/middleware/auth.sl
def require_auth
  if !Session.has("authenticated") || Session.get("authenticated") != true
    return {
      "status": 401,
      "body": json_stringify({"error": "Authentication required"})
    };
  end
  null  # Allow request to continue
end

def require_role(req, required_role: String)
  result = require_auth(req);
  if result != null
    return result;  # Return auth error
  end

  user_role = Session.get("role");
  if user_role != required_role
    return {
      "status": 403,
      "body": json_stringify({"error": "Insufficient permissions"})
    };
  end

  null
end
```

Use in routes:

```soli
# config/routes.sl
get("/profile", "user#profile", ["auth"]);
get("/admin", "admin#dashboard", ["auth", "role:admin"]);
post("/users", "users#create", ["auth", "role:admin"]);
```

## Flash Messages

A flash is a message that survives exactly one redirect. `Session.flash(type, message)` queues it in the session; `Session.flashes` in the layout takes it out and shows it once.

```soli
# POST /posts
def create(req)
  @post = Post.create(permit(params, {"title": true}))
  return render("posts/new", {}, {"status": 422}) if @post._errors

  Session.flash("success", "Post saved.")
  redirect(post_path(@post))
end
```

```erb
<%# app/views/layouts/application.html.slv %>
<% Session.flashes.each do |f| %>
  <div class="flash flash-<%= f.type %>"><%= f.message %></div>
<% end %>
```

- `Session.flashes` returns an array of `{"type", "message"}` hashes. Its first call in a request takes the queue out of the session; later calls answer the same list, so a layout and a partial can both read it. A page with nothing queued costs one session read and no write.
- `Session.flash_now(type, message)` adds a message to this request's `Session.flashes` only — the form re-rendered with errors. It never touches the session.
- A `flash` set before the request's first `Session.flashes` shows in that render; one set after it waits for the next request.
- The queue lives under the session key `_flashes`. An app that defines its own `def flash` keeps it: the `def` replaces the builtin.

## API Reference

| Function | Description |
|----------|-------------|
| `Session.id` | Returns current session ID or `null` |
| `Session.get(key)` | Get value from session |
| `Session.set(key, value)` | Store value in session |
| `Session.has(key)` | Check if key exists |
| `Session.delete(key)` | Remove key and return value |
| `Session.regenerate` | Create new session ID |
| `Session.destroy` | Destroy entire session |
| `Session.flash(type, message)` | Queue a message for the next request |
| `Session.flash_now(type, message)` | A message for this request's render only |
| `Session.flashes` | Take and return the messages to show now |

## Storage

Sessions are stored in-memory by default: fast, but lost on restart and not
shared between hosts. For production, pick a driver via `SOLI_SESSION_DRIVER`
(or `Session.configure`):

| Driver | Description | Requires |
|--------|-------------|----------|
| `in_memory` | Default. Fast, lost on restart. Expired sessions are swept every 1000 creations or 30 s, and the store is capped at `SOLI_SESSION_MAX_IN_MEMORY` (default `100000`, `0` = unlimited): past the cap the least-recently-used sessions are evicted, which logs those users out. | — |
| `cookie` | Encrypted client-side sessions — the whole payload travels in the cookie. Survives restarts, works across hosts, zero infrastructure. | `SOLI_SESSION_SECRET` |
| `disk` | JSON files on disk. | `SOLI_SESSION_PATH` |
| `solidb` | SolidB HTTP database. | `SOLI_SOLIDB_*` |
| `solikv` | SoliKV/Redis with TTL. | `SOLI_SOLIKV_*` |

### Encrypted cookie sessions

The `cookie` driver stores the session on the client, Rails-style: the whole
payload is sealed with AES-256-GCM and shipped in the session cookie. Nothing
is persisted server-side, so sessions survive restarts and work across
load-balanced hosts with no session database.

```bash
export SOLI_SESSION_DRIVER=cookie
export SOLI_SESSION_SECRET=$(openssl rand -hex 32)   # 32+ characters, keep stable
```

Or at runtime:

```soli
Session.configure({"driver": "cookie", "secret": getenv("SOLI_SESSION_SECRET")})
```

How it works:

- The cookie value is `v1.<base64url(...)>` — an encrypted, authenticated
  blob. The AES key is derived (HKDF-SHA256) from `SOLI_SESSION_SECRET`.
- Clients can neither read nor forge session contents. A tampered, expired,
  or foreign-key blob is silently replaced by a fresh empty session, exactly
  like an unknown session ID on the server-side drivers.
- `Session.id` still returns a stable internal UUID (carried inside the
  payload), not the blob.
- The cookie is only re-emitted when the session actually changed, so
  read-only requests stay cacheable.

Trade-offs to be aware of:

- **~4KB ceiling.** Browsers cap cookies at 4096 bytes. An oversized session
  refuses to seal — the write is dropped with a loud log line and the
  client keeps its previous cookie. Store identifiers (`user_id`), not
  records.
- **No server-side revocation.** `Session.destroy` overwrites the client's
  copy, but a stolen cookie stays valid until its TTL passes. Rotating
  `SOLI_SESSION_SECRET` is the kill switch — it invalidates every
  outstanding session at once.
- **TTL counts from the last write.** Expiry uses a timestamp sealed inside
  the payload, refreshed each time the session is written.
- **Absolute lifetime.** A session that keeps being written would otherwise
  never expire, and neither would a stolen copy of it. `SOLI_SESSION_MAX_LIFETIME`
  (seconds, default `2592000` — 30 days; `0` disables) caps a session's age
  counted from when it was issued, however active it is. `Session.regenerate`
  restarts the clock — call it at login. A cookie issued before this existed
  counts from its `iat`.

If you need instant logout-everywhere or sessions bigger than a cookie,
use a server-side driver (`solidb`, `solikv`, `disk`) instead.

## Lifetime and logout, every driver

- **The TTL counts from the last use.** `SOLI_SESSION_TTL` is idle time: a
  write refreshes the session, and so does a read once a quarter of the TTL
  has passed (through 2.39.0 the server-side drivers refreshed on writes only,
  so a user who only read pages was signed out mid-visit).
- **An absolute lifetime.** `SOLI_SESSION_MAX_LIFETIME` (seconds, default 30
  days, `0` = none) caps a session's age counted from its creation, on every
  driver (through 2.39.0, only on the cookie driver: a server-side session
  kept busy, or a stolen id kept busy, never expired). `Session.regenerate`
  starts a new session, with a new lifetime.
- **`Session.destroy` starts an empty session.** The old one is deleted,
  the request carries on with a fresh id, and the response sets the cookie to
  it — a `flash` after the destroy lands in the new session. Through 2.39.0
  the request kept the dead id and no cookie was sent.
- **A logout stays a logout.** On the `disk`, `solidb` and `solikv` drivers a
  write loads the session, changes it and saves it back; a write in flight
  during `Session.destroy` or `Session.regenerate` could save it back
  after the delete, `user_id` included. Each step now holds the session id's
  lock and a write whose session is gone does nothing.
- **Several processes share the sessions of `solidb` and `solikv`.** Two
  instances behind a balancer, or the old and the new one during a deploy, may
  write the same session at once. A write replaces the session it has read and
  no other: when another process wrote it in between, it starts again from what
  that one wrote, so both changes are kept, and a session destroyed there stays
  destroyed. `solikv` does it with a script (`EVAL`), which any SoliKV or Redis
  runs. The `disk` driver is for one process: two of them on one directory
  can still overwrite each other.
- **Expired sessions are swept.** The `disk` and `solidb` drivers sweep at
  most once a minute, from session creation (through 2.39.0 the sweep never
  ran on a server, and a public page that writes the session let anyone fill
  the disk or the collection). `solikv` keys expire on the server.
- **Session files are private.** The `disk` driver writes each session to a
  temporary file and renames it (`0600`, in a `0700` directory), so a reader
  never sees half a file and other local users read nothing.
- **A store that does not answer is an error.** A request that uses its session raises (a 500, in the log): `session_get`, `session_set`, `session_destroy`, `session_regenerate`, the flash, `csrf_token()` and the check of a CSRF token. A page that does not use the session is served. Through 2.46.0 the visitor was served as signed out, and what was written was lost. `session_regenerate` keeps the old session until the new one is written.

## Readiness and zero-downtime deploys

When a network-backed session driver (`solidb` or `solikv`) is configured, a
freshly-booted process must open its first connection to the session store
before it can serve a request that touches the session. To keep that
cold-start off the request path, Soli warms the connection at boot and exposes
a built-in readiness endpoint:

| Endpoint | Behavior |
|----------|----------|
| `GET /up` | Returns `503 warming` until the session store's connection has been warmed, then `200 ready`. For in-memory/disk/cookie drivers it is ready immediately. |

The warm-up retries with backoff until the session store is reachable, so a
session DB that is briefly unavailable at boot does not leave the process
permanently un-ready.

Point your load balancer's health check at `/up` so traffic is only routed to
an instance that can actually serve session-backed requests. Under
[soli-proxy](https://www.solisoft.net), auto-detected Soli apps already use
`/up` as the blue/green promotion gate — the previous slot keeps serving until
the new slot reports ready, eliminating the post-deploy window where the first
requests would otherwise stall on a cold session connection. `/up` is a
built-in route; defining your own `/up` in `config/routes.sl` has no effect.

## Cookie Settings

Session cookies are automatically configured with:
- `HttpOnly`: Prevents JavaScript access
- `SameSite=Lax`: CSRF protection (override with `SOLI_SESSION_SAMESITE=Strict|None`). When set to `None`, Soli automatically forces `Secure` on the cookie regardless of the detected request scheme — browsers reject `SameSite=None` without `Secure`, so the pairing is non-optional.
- `Path=/`: Available on all paths
- `Max-Age`: tracks `SOLI_SESSION_TTL` (default `86400` — 24h)
- `Secure`: set when serving over HTTPS (`enable_trust_proxy()` and
  `X-Forwarded-Proto: https`), with `SOLI_FORCE_SECURE_COOKIES=1`, or when
  `APP_BASE_URL` is an `https://` URL (`SOLI_FORCE_SECURE_COOKIES=0` turns that
  off)

Two cookies with the same name (a sibling subdomain can plant one) are read
the way Rack reads them: the **first** wins, which is the one with the most
specific path, then the oldest. Through 2.39.0 the last one won, so a planted
`session_id` could force a session on the user.

### Hardening with `__Host-` prefix

Set `SOLI_SESSION_HOST_PREFIX=1` to emit the cookie as `__Host-session_id`. Browsers only accept `__Host-` cookies when they are `Secure`, scoped to `Path=/`, and carry no `Domain` attribute — this prevents a subdomain or stripped-down HTTP origin from setting an attacker-controlled session cookie that would otherwise be replayed to the secure origin. The prefix is applied only when `Secure` is also active; over plain HTTP the plain `session_id` name is used so dev still works.

```bash
# Production session hardening
export SOLI_SESSION_SAMESITE=Strict
export SOLI_SESSION_HOST_PREFIX=1
```
