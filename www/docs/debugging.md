# Debugging

Breakpoints, an interactive REPL, a per-request query log and flamegraph, a
request inspector, and a mail inbox — all under `soli serve --dev`, all costing
nothing in production — plus a sampling profiler for scripts and test suites
(`--profile`).

## Errors on the command line

Outside the server, an error prints its usual line and a **code frame** under
it — the file, the source line, a caret, the "did you mean" suggestion and a
stable error code that `soli explain` describes:

```text
Error: Type error: Undefined variable 'nme' (did you mean 'name'?) at 2:7
 --> report.sl:2:7
  |
2 | print(nme)
  |       ^^^
  |
  = help: did you mean 'name'?
  = note: error[E0301] undefined-variable — `soli explain E0301`
```

When the error is about something declared in the same file, the frame shows
that place too, under a `:::` line and a `---` underline — the `def` a call
gives the wrong number of arguments to, the class that has no such member:

```text
Error: Type error: Wrong number of arguments: expected 2, got 3 at 11:1
  --> report.sl:11:1
   |
11 | greet("a", "b", "c")
   | ^^^^^
  ::: report.sl:7:1
   |
 7 | def greet(name, greeting = "Hi")
   | --- declared here
   |
   = note: error[E0403] wrong-arity — `soli explain E0403`
```

See [`error-codes.md`](error-codes.md) for how to read a frame, every code,
and the `--format json` output of `soli check` and `soli lint`.

## Running code with the app loaded (`soli runner`)

`soli -e` and `soli script.sl` run in a bare interpreter: no `.env`, no
database, no models. `soli runner` runs a script, or one line of code, with
the app loaded — what `rails runner` does:

```bash
soli runner -e 'print(User.count)'              # one line, from the app's root
soli runner tmp/backfill_slugs.sl               # a script
soli runner tmp/report.sl ~/apps/shop           # the app's folder as an argument
```

It loads `.env` (and `.env.$APP_ENV`), the database configuration, then
the application's classes ([the same as migrations](migrations.md#auto-loaded-models)),
and runs from the app's folder; a script path is read from where you typed it,
else from the app. Controllers, helpers and
routes are not loaded. Output is whatever the code prints; an error prints
`Error: …` and exits non-zero, so it fits in a cron line or a deploy step.

### An interactive session (`soli`)

For an interactive session, `soli` with no arguments in the app's root is a
REPL with `.env` and the models loaded (not the services). The dev server's
REPL (below) runs inside a request, with everything loaded.

A line that starts with a dot is a command of the REPL, not code. `.help` lists
them: `.vars`, `.funcs` and `.classes` show what the session defined (`.classes`
the models too), `.history` what was typed, `.break` cancels the block being
typed, as Ctrl+C does, and `.clear` starts afresh. `exit`, `quit` or Ctrl+D
leaves.

## Breakpoints

`debug()` stops the request where it stands and answers with the interactive
debug page, holding a snapshot of the locals at that line.

```soli
def process_user(user_id: Int) -> Hash
  user = database.find(user_id)
  debug()                       # inspect `user` here

  if user.nil?
    return {"error": "User not found"}
  end

  profile = enrich_profile(user)
  debug()                       # and the enriched data here
  profile
end
```

`debug()` is a stop, not a pause: the request unwinds there and cannot be
resumed or stepped, and the REPL runs against the snapshot, not the live frame.
Only `debug()` on a line of its own is a breakpoint — `x = debug()` just stores
a marker value.

**Remove it before you deploy.** Outside `--dev`, `debug()` is not ignored: the
request fails and the visitor gets the generic production error page with
status `500` (the breakpoint is kept out of the error log). Under `--dev` the
debug page answers `200`.

> The builtin was once named `break()`. It was renamed because `break` is now a
> loop keyword.

The page gives you a REPL running in the breakpoint's context, a clickable stack
trace, a source viewer with the line highlighted, and a request inspector for
params, query, headers and body. It also opens automatically on an error.

## Step debugger (`soli dap`)

`soli dap` is a [Debug Adapter Protocol](https://microsoft.github.io/debug-adapter-protocol/)
server on stdin/stdout. An editor that speaks DAP launches a script through it
and can then stop, step and look inside it while it runs — a real pause, unlike
the `debug()` page above.

- **Breakpoints** on any line of the script or of a file it imports.
- **Step over, into and out**, continue, and pause a running program.
- **The call stack** shows the line and locals of each frame. **Captured**
  lists the variables a closure reads from enclosing functions, even after
  those functions have returned. **Globals** excludes builtins. The Variables
  view masks names such as `password` and `token`. Editors can request pages
  of stack frames, array elements, hash entries and object fields.
- **Evaluate** from the console, a watch or a hover uses the selected frame.
  Local bindings take precedence over captures and globals. Evaluation uses
  a scratch VM. Reassigning a local changes the copy. Expressions still run
  real code and may have side effects or reveal sensitive values.
- **`debug()` is a breakpoint** while a debugger is attached: the program
  stops there and resumes after it.
- What the program prints arrives in the editor's debug console.

The launch configuration takes `program` (required), `cwd`, `stopOnEntry`,
`engine` and `mode`. Scripts and specs run on the VM. The legacy `"tree"`
setting also selects the VM. Look for script variables in the `<main>` frame.

`mode`:

- `"script"` (the default): `program` is a `.sl` script.
- `"test"`: `program` is a spec file or directory, run by `soli test` with one
  worker and no coverage; `filter` narrows it like `--filter`. The debugger
  stops in the spec and in whatever it calls in-process (models, services,
  helpers); a request a spec sends goes to the test server, a separate
  process the debugger does not reach. The session's exit code is the
  runner's: `1` when a spec fails.

**Conditions, hit counts and logpoints.** Set a condition such as `base + x == 42` inside a closure that captures `base`. Only truthy passes count toward the hit count. Use `N` or `>= N` from the Nth pass, `== N` for exactly that pass, `> N` for later passes or `% N` for every Nth pass. Replacing a file's breakpoints resets its counters. Invalid syntax and zero divisors are reported in the editor. A logpoint such as `base={base}, x={x}` prints values without pausing.

**VS Code, Cursor**: the Soli extension declares the `soli` debug type. Run
and Debug → "create a launch.json" offers "Debug this file", and snippets for
the specs and for attaching to `soli serve`.

**Neovim** ([nvim-dap](https://github.com/mfussenegger/nvim-dap)):

```lua
local dap = require("dap")
dap.adapters.soli = { type = "executable", command = "soli", args = { "dap" } }
dap.configurations.soli = {
  { type = "soli", request = "launch", name = "Debug this file",
    program = "${file}", cwd = "${workspaceFolder}" },
}
```

**Helix** (`languages.toml`):

```toml
[language.debugger]
name = "soli"
transport = "stdio"
command = "soli"
args = ["dap"]

[[language.debugger.templates]]
name = "script"
request = "launch"
completion = [{ name = "script", completion = "filename" }]
args = { program = "{0}" }
```

### Attaching to a running server (`--inspect`)

```bash
SOLI_DEV_REPL_SECRET=my-dev-token soli serve . --dev --inspect     # 127.0.0.1:9229
soli serve . --dev --inspect=127.0.0.1:9339                        # another port
```

The server opens a DAP port next to its HTTP one and prints it with the dev
token, the secret the dev error page's REPL already requires (set
`SOLI_DEV_REPL_SECRET` to keep it the same across restarts). An editor
attaches with `"request": "attach"` and `"token"`; a wrong token closes the
connection. Then a breakpoint in a controller, model, service, middleware or
helper stops the request that reaches it, with everything above: the stack,
locals (`req`, `params`, `this`), evaluate and stepping. `continue` lets the
response go.

- **Development only.** `--inspect` refuses to start without `--dev`, and
  binds a loopback address only: an attached debugger runs code in the
  server.
- One editor at a time. When it disconnects its breakpoints go, a stopped
  request resumes, and the server carries on.
- One request stops at a time; another one reaching a breakpoint waits for
  the first to resume. The handler timeout does not count the time a
  request spends stopped, but a proxy in front of the server, or the
  browser, may give up on it.
- Nothing stops while no editor is attached; `debug()` then shows the dev
  page as usual.

nvim-dap:

```lua
dap.adapters.soli_server = { type = "server", host = "127.0.0.1", port = 9229 }
dap.configurations.soli = vim.list_extend(dap.configurations.soli or {}, {
  { type = "soli_server", request = "attach", name = "Attach to soli serve",
    token = os.getenv("SOLI_DEV_REPL_SECRET") },
})
```

**For now:**

- Native kernels (typed functions compiled to machine code) are off while
  debugging: no debugger stops inside machine code.
- An outer frame's Locals are as they were at its last statement, the call
  it is waiting on.
- On Windows the program's output is not captured, and can disturb the
  protocol.

## The REPL

The debug page's REPL executes any Soli code in the breakpoint's scope.

```soli
req               # the full request
req["params"]     # route parameters
req["query"]      # query string
req["body"]       # POST / PUT body
req["headers"]    # HTTP headers
session           # session data
breakpoint_env    # locals at the breakpoint
```

`@` references the last result, and the arrow keys browse history:

```soli
req["params"]["id"]   # "123"
@ + 100               # 223
```

**Access.** The REPL endpoint is token-protected and accepts loopback clients by
default. If your `*.test` domains point at a trusted local server on another
machine, start dev mode with `SOLI_DEV_REPL_ALLOW_REMOTE=1` and pin the token
yourself with `SOLI_DEV_REPL_SECRET=<long-random-string>`. The server refuses to
start in remote-allowed mode without the secret, so the credential is never
embedded in an HTML error page.

**Local `Host` only.** The REPL token, the dev-bar diagnostics, `/__dev/*`, the
inbox and request replay answer only when the request's `Host` is local —
`localhost`, `*.localhost`, an IP literal, or a host listed in `SOLI_APP_HOSTS`.
This stops a DNS-rebinding page from driving them through your browser. A name
such as `myapp.test` or `mymac.local` must be added to `SOLI_APP_HOSTS`; until it
is, those endpoints 404 and error pages carry no REPL token. The inbox *clear*
and *replay* POSTs also require a same-origin `Origin`/`Referer`, and the jobs
dashboard is credential-free only from a loopback peer with a local `Host`.

**Behind a proxy or a tunnel.** Through one running on your machine, every visitor
arrives from loopback, and many proxies rewrite `Host` to `127.0.0.1`. So a request
whose `X-Forwarded-For`, `X-Real-IP`, `CF-Connecting-IP` or `Forwarded` names any
address but a loopback one is a remote visitor: no REPL token on its error pages,
404 on the dev endpoints, credentials on the operator pages. Your own browser
through a local proxy (`X-Forwarded-For: 127.0.0.1`) stays local.

**From another machine.** When your `*.test` names point at a dev server on another
machine, list your own address, or its network, in `SOLI_DEV_TRUSTED_CLIENTS`:

```bash
SOLI_DEV_TRUSTED_CLIENTS=192.168.1.50,100.64.0.0/10
```

Under `--dev`, the `/__soli/*` pages (the inbox, errors and jobs included) and the dev
bar then answer to those machines as they do to yours. The REPL and the step debugger,
which run code, do not open, and error pages still carry no REPL token. Every address
between the browser and the app must be listed or loopback, so a proxy in front has to
send `X-Forwarded-For`, and the `Host` and same-origin rules above still apply. An entry
that is not an address or a CIDR block, or a `/0` block, closes the whole list and says
so in the server log. Restart the server after changing it.

Whoever uses a listed address reads the mail your app sent, password-reset links
included, and can replay requests, run the project's checks or retry jobs: list your
machines, not an office.

> **Warning.** nginx's bare `proxy_pass` adds none of these headers, so its
> visitors cannot be told from you, and the REPL runs code on your machine. Before
> you publish a `--dev` server, make the proxy send
> `proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;` — or publish one
> started without `--dev`.

## Developer console

Run `SOLI_METRICS=1 soli serve . --dev` and open `/__soli/overview` from the Development sidebar. These seventeen pages require the dev diagnostics peer and Host checks. The operations overview stays at `/__soli/`. Use a trusted checkout and keep the dev server off public proxies.

Use Ctrl K or ⌘ K on any `/__soli/` page, in production too, to find another one, then the arrow keys and Enter to open it. Select a chart legend entry to inspect a file role, a column heading to sort, or Pause to freeze the performance chart.

Start with project health, then select a route in `/__soli/graph` and follow its outgoing links to the handler. Review Git changes and dependents on both sides of HEAD in `/__soli/impact`. Inspect declared middleware and policies in `/__soli/security`. Static analysis cannot establish runtime authorization. Search `/__soli/api` and expand an operation to read its schema from `/openapi.json`.

Preview checks in `/__soli/ci`. Run `soli ci --record` to populate history. For `/__soli/mutations`, run `soli test --mutation --suggest --record --json > soli-mutations.json` in the project root. Refresh to see survivors and suggested assertions. Keep local reports out of version control.

Start `soli serve . --dev --inspect` and open `/__soli/debugger` on localhost. Paste the dev token printed in the terminal. Only one debugger can attach at a time, so disconnect your editor first. Keep the token private. Anyone attached can read source code and inspect request variables.

Select a file and click the line number of an executable statement to set a breakpoint. Enter a local path and choose Send GET, or trigger the request in another tab. Pause stops at the next statement. Select a call frame to see its variables. Use Step over, Step in or Step out to follow execution, then Continue to finish the request. Detach or close the tab to resume and clear breakpoints.

The browser lists up to 4,096 `.sl` files under `app/`, `lib/` and `config/`. The viewer accepts files up to 512 KiB and 10,000 lines. It does not evaluate arbitrary expressions.

Open `/__soli/logs` for the latest 64 HTTP events in this app. Filter by method, path, handler, status or warnings. The feed refreshes every two seconds while visible. Pause to read an event or open it in `/__soli/requests` for timing, database queries, N+1 findings and outbound calls. Replaying a captured request uses its original credentials and may repeat writes. Confirm only on disposable data. Compare status, elapsed time and query count when the replay returns a request ID.

Use `/__soli/playground` to select an operation from `/openapi.json`. Fill in path parameters, query string and an optional JSON body. Requests use the current browser session and application CSRF rules. Enter the session CSRF token for a protected write. The playground does not follow redirects and displays up to 64 KiB of the response as text.

At `/__soli/runner`, confirm Run CI & tests or Run mutations on a trusted checkout. The runner invokes `soli ci --record --json` or `soli test --mutation --suggest --record --json`. It allows one console run at a time, with a five-minute timeout. Mutation suggestions appear in the run result. The separate mutations page reads a saved report. Use `/__soli/tests` to replay an individual scenario.

Start with `SOLI_DEV_COLLECTIONS=orders,products soli serve . --dev` to browse those document collections at `/__soli/database`. No collections are enabled by default. Names start with a letter and contain only ASCII letters, digits and underscores. Each page contains up to 25 documents on the default connection. Filters search the current page. Only enable `SOLI_DEV_DB_WRITE=1` on a disposable development database. Create, merge and delete act directly on stored documents and bypass model validations and callbacks. Do not enable sensitive collections. Console action bodies are limited to 64 KiB.

In `/__soli/zeus`, see which functions are worth writing in [Zeus](zeus.md#find-what-to-write-in-zeus), or only need their types. Use the application first: the page orders them by the time they took in the last requests, and says why the other slow functions stay in Soli.

In `/__soli/performance`, visit application routes and select Set baseline to compare cumulative route means with subsequent three-second intervals in this tab. The screen reads `/_metrics` without supplying a bearer token. For protected metrics use the CLI. Set `SOLI_HTTP_RETENTION=1` for HTTP counters in `/__soli/memory`. Run `soli import.sl --profile=retained` with your own script to inspect cycle paths from `soli-retained.json` in the project root.

Open `/__soli/migrations` and select Verify migrations to read the configured database history with `soli db:migrate verify --json`. This does not apply or roll back migrations. Read-only CLI checks time out after 15 seconds each. CLI output and each local JSON report are limited to 8 MiB. Report files must be regular files.

## Diagnose production latency

Use `soli perf --live 5011` on the server to compare two readings of `http://127.0.0.1:5011/_metrics` five seconds apart. Set `SOLI_METRICS=1` on the server for timings and supply the matching `SOLI_METRICS_TOKEN` in the CLI environment for a protected endpoint. The client ignores proxies and redirects. No dev server or request replay is needed.

```bash
soli perf --live 5011 --seconds 15 --slow-ms 400
soli perf --metrics after.prom --compare before.prom --json --ci
soli perf --metrics - < snapshot.prom
```

Save raw Soli Prometheus text from `/_metrics` for offline analysis (up to 32 MiB per file). A single file shows cumulative counts since process start. For an interval, capture the same running process twice, in order. Soli rejects detectable counter resets, disappeared series and incompatible histogram buckets. Queue occupancy always comes from the last reading. In multi-app mode the queue gauges describe the selected application while the counters and timings cover the process.

The report ranks timings by mean duration. Each row describes a single phase, target, method and outcome. With at least 20 samples and histogram buckets, Soli shows the range containing the 95th percentile. A mean at or above 250 ms or a p95 bucket entirely above that threshold triggers a warning. Set a positive integer with `--slow-ms`. Queue occupancy of at least 80% also triggers a warning.

For example, fast HTTP attempts alongside slow calls can indicate backoff or a slow body download. Compare both for the same dependency. Use `SOLI_HTTP_DEPENDENCIES` to name services. Aggregates cannot tie a specific dependency to one route. Check a trace to confirm the cause.

Use `--json` for all timings and findings, including the evidence and suggested action. With `--ci`, handler panics, queue refusals, worker timeouts, route 5xx responses and final `HTTP.request` failures (5xx, 429, open circuits, deadlines, cancellations or errors) exit with status 1. An individual attempt may recover, so failed attempts and slow timings alone are advisory. Input errors exit with 1 and invalid flags with 64.

## Check instance retention between HTTP requests

Enable `SOLI_HTTP_RETENTION=1` when starting a server for a diagnostic run. It is off by default. Tracking costs CPU and memory on each worker. The counters cover all applications in the process. Health checks and metrics scrapes bypass application workers.

```bash
SOLI_HTTP_RETENTION=1 soli serve . --port 5011
# In another terminal, with application traffic during each interval
soli perf --live 5011 --seconds 30 --windows 4 --max-cycles 0 --ci --json
```

The JSON `retention` object shows how many HTTP requests completed cleanup, how many VM class instances they created and how many remained alive after cleanup. For a streaming response the worker finishes the stream block first. Each request keeps its own weak references while a coroutine is suspended.

After the next HTTP completion on the same worker, Soli checks the previous survivors once more. If 8 instances remained after cleanup and 3 still exist at that next check, the second check adds 8 to `rechecked` and 3 to `survived`. The two checks can fall in different windows. A cache can keep objects alive, so survival alone cannot prove a leak.

`cycles` counts instances in reference cycles within the same request, including paths through other tracked instances, arrays, hash values and closed VM captures. The first request with cycles logs up to five creation sites to server stderr. Metrics omit source paths and class names. Reproduce the issue with `--profile=retained` for a per-site report. References through instances created by earlier requests and native allocations are outside this check. Each request can inspect up to 8,192 graph nodes and 32,768 reference slots.

Each request tracks up to 256 sites and at most 4,096 weak references at a time. If `skipped` is positive the counts are incomplete. Cycles and skipped checks produce warnings by default. With `--max-cycles N --ci`, each window must have at least one completed check, no skipped checks and at most N cyclic instances. For saved snapshots use `soli perf --metrics after.prom --compare before.prom --max-cycles 0 --ci`.

## Monitor CPU and resident memory

Use process limits to check a service under a known workload. The example allows up to one and a half CPU cores on average per interval and 512 MiB of resident memory at each interval’s end. With `--ci`, exceeding either limit or missing a requested measurement fails the check. Both limits are optional positive integers.

```bash
soli perf --live 5011 --seconds 30 --windows 4 --max-cpu-pct 150 --max-rss-mib 512 --ci
soli perf --metrics after.prom --compare before.prom --json
```

In the JSON `process` object, `cpu_seconds` covers user and system time across all threads. For two scrapes, Soli divides the CPU time consumed between them by the server’s monotonic `interval_seconds` and multiplies by 100 to obtain `cpu_pct`. A single snapshot gives cumulative CPU time, so `--max-cpu-pct` requires an interval.

`rss_bytes` is the latest resident set size. A negative `rss_delta_bytes` means the process used less resident memory at the end of the interval. These readings can miss short spikes. Growth alone does not establish a leak. The measurements include all applications in the process and cannot identify individual functions or allocations.

CPU time is available on Unix. Resident memory is available on Linux, macOS and Windows when the OS exposes it. Unavailable fields are null and older servers can omit the entire process object.

## Compare releases under live traffic

Capture a reference while the stable version serves traffic. After deploying the candidate, compare five consecutive minutes against that fixed reference. Keep the workload and environment similar. A change in latency alone cannot identify its cause.

```bash
soli perf --live 5011 --seconds 60 --release v1 --json > stable.json
soli perf --live 5011 --seconds 60 --windows 5 --release v2 --baseline stable.json --ci --json > rollout.jsonl
```

Use `--watch` instead of `--windows 5` to keep sampling. Each interval starts at the preceding interval’s last scrape. With `--json`, each line contains one report with a window number and `captured_unix_ms`. A detected restart within an interval stops collection. These reports measure request latency without sampling CPU stacks.

Pass a single JSON report of up to 32 MiB to `--baseline`. Live reports and offline `--metrics` reports with `--compare` both measure intervals. Compare a cumulative report only with another cumulative report. Use `--release` to label each report with a version or revision.

Soli matches named handlers and HTTP dependencies by phase, target, method and outcome. Calls and attempts are separate. By default, each side needs 30 samples. A regression requires an increase of at least 20% and 10 ms in the mean or p95. For p95 the lower bound of the current bucket must clear both thresholds against the upper bound of the reference bucket. Adjust these limits with `--min-samples`, `--regression-pct` and `--regression-ms` using positive integers.

Check `comparison` for regressions and counts of new, missing and low-volume series. With a baseline, `--ci` also exits with status 1 if a regression occurs or no series qualifies. A finite run finishes all windows and remembers any failure. Continuous `--watch --ci` stops on the first failure.

## The query log

Start `soli serve . --dev`, visit the page, then run `soli perf --route /orders` from the app root. Omit the route for the latest request or specify a handler such as `orders#index`. Soli reads the dev buffer without replaying requests. Phase timings can overlap. Nested views count once. Save a sample with `soli perf --route /orders --json > before.json`. After the next visit use `soli perf --route /orders --compare before.json --ci`. The file must match the HTTP method, path and status. CI fails on HTTP errors, N+1 groups, possible redundant reads or an increased query count. Timing changes are informational. Reports contain the request path and omit statements and binds.

The DB panel numbers queries from 1. `overlapping_reads` in the agent request detail lists these positions for matching `SELECT` or `FOR` reads with equal binds, or plain SoliDB collection scans with different numeric limits. A write or unrecognized statement ends the comparison. Review ordering, connections and freshness before reusing a result. The diagnostic never combines queries or changes the N+1 test gate.

Under `--dev`, every query a request runs through the Model layer is captured
into a per-request stack. `dev_queries()` returns it.

The query, HTTP and KV logs (also kept in production when `SOLI_LOG` asks for
them) hold at most **10 000 entries** per request, WebSocket/LiveView event or
background job — a loop issuing a million queries no longer grows the log
without bound — and are reset at the start of each WebSocket event and each job,
so one does not inherit the previous one's entries.

Every backend is covered. On SoliDB the entries are AQL; on the SQL adapters
they are the SQL actually sent, with binds numbered the way `$1` / `?` appear in
the statement — so the dev bar's DB panel, the N+1 badge,
`assert_no_n_plus_one` and `soli test --fail-on-n1` behave identically on all of
them. Bind values over 200 characters are truncated, with their real length
noted, so a large document cannot flood the panel.

| Key | Type | Meaning |
|---|---|---|
| `query` | `String` | the statement sent |
| `bind_vars` | `Hash \| null` | bind variables, or null |
| `duration_ms` | `Float` | wall-clock milliseconds |
| `replica` | `Bool` | whether it ran on a read replica — only present when a connection has [read replicas](multi-database.md#read-replicas) |

With read replicas configured, the DB panel's header also shows the request's
role (`ROLE READING`, `ROLE WRITING`, or `ROLE READING · PRIMARY AFTER A WRITE`
once a write pinned the request to the primary), and each query is tagged
`replica` or `primary`. An app without replicas shows neither.

```soli
def index
  users = User.where("doc.active == true").all
  posts = Post.includes("author").all

  # [] in production, populated under --dev
  render("users/index", {
    "users":   users,
    "posts":   posts,
    "queries": dev_queries()
  })
end
```

```erb
<% if queries.length > 0 %>
  <div class="dev-bar">
    <h3><%= queries.length %> queries</h3>
    <ol>
      <% for q in queries %>
        <li>
          <code><%= q["query"] %></code>
          <% if q["bind_vars"] != null %>
            <small>binds: <%= json_stringify(q["bind_vars"]) %></small>
          <% end %>
          <span><%= q["duration_ms"] %> ms</span>
        </li>
      <% end %>
    </ol>
  </div>
<% end %>
```

Covered: every Model operation, eager-loaded `includes`, soft-delete scopes,
uniqueness validation lookups, HABTM join-table operations, direct
`Solidb(host, db).query(...)` calls, mocked queries from `register_query_mock`,
and internal session-storage queries.

**Zero production cost.** The executor never calls the logger there — the gate
is a single relaxed atomic load — and `dev_queries()` always returns `[]`, so
the debug-bar partial is safe to leave in your layout unconditionally.

## Diagnose one request from a trace

Use `soli perf --trace dev` from the app root to inspect the newest request captured by `soli serve --dev`. Select a path or a handler with `--route`. The command reads the dev buffer without replaying the request.

```bash
soli perf --trace dev --route orders#index
soli perf --trace trace.json --json
SOLI_HTTP_DEPENDENCIES='billing=https://api.example.com' soli perf --trace spans.json
soli perf --trace - --trace-id 4bf92f3577b34da6a3ce929d0e0e4736 --json --ci < spans.json
```

Pass a Chrome `trace.json` downloaded from the flamegraph, or a Soli OTLP/HTTP JSON export with `resourceSpans`. Files and stdin accept up to 32 MiB. Use `--trace-id` to select one OTLP trace. Each server request has its own report, including downstream requests that share the same trace ID. Unlinked spans are counted separately.

Start with the handler and the groups with the most wall time. Each group shows the number of spans, the time covered, and the length and start offset of the longest span, in microseconds. The terminal lists the top ten groups per request. Use `--json` for all groups and the suggested follow-up.

For example, two 40 ms HTTP calls that overlap by 30 ms cover 50 ms. Soli merges overlaps within each group and again across all groups for `covered_us`. Adding the groups can overcount time. `outside_groups_us` includes application code and uninstrumented waits. It does not measure CPU time.

Look up the hexadecimal part of a `sql:` or `sdbql:` fingerprint at `/__soli/slow_queries`. Older captures may identify only the query verb. Set `SOLI_HTTP_DEPENDENCIES` in the CLI environment to map HTTP origins to aliases. Unmapped destinations share `other`. The report omits raw SQL, URLs, exception text and binds. Treat the original trace files as sensitive.

With `--ci`, a recorded HTTP request status of 400 or above or an OTLP error on a linked span exits with status 1. Downloaded Chrome traces lack the response status. Use `--trace dev` to also read it from the request history. An unsuccessful downstream HTTP response may have no error marker. Check the client metrics for its outcome.

## The flamegraph

Click **flame** in the dev bar for a hierarchical view of every span in the
request: middleware, before/after actions, controller dispatch, view, partials,
every Soli function call, plus DB and HTTP. Hover a rectangle for its duration,
click to zoom, double-click to reset.

| Kind | Colour | Source |
|---|---|---|
| middleware | amber | each scoped or global middleware invocation |
| before/after_action | dim amber | each controller hook fire |
| action | cyan | top-level handler dispatch (`posts#show`) |
| view / partial | green | each `render(...)` / `render_partial(...)` |
| db | purple | each query (name = first 80 chars) |
| http | pink | each outbound `HTTP.*` call |
| fn | slate | every Soli function call |

X is request time in microseconds from request start; Y is stack depth, parents
above children. Reading it:

- a **view** rectangle spanning most of the request → render dominates; check
  the partial breakdown in the render panel;
- **many narrow purple rectangles at one depth** → likely an N+1, and the query
  panel will flag it;
- a **wide cyan action with thin children** → the time is in your own code
  outside the framework hooks; zoom into the `fn` spans.

The panel has a `⬇ trace.json` link that downloads the same data as Chrome Trace
Event Format — drop it into [ui.perfetto.dev](https://ui.perfetto.dev) or
`chrome://tracing` for timeline navigation and aggregation.

**Large requests.** A request that walks a few hundred records produces
thousands of spans, and drawing every one made the panel itself the slowest
thing on the page (3.4 MB of markup on a real dashboard). The chart therefore
draws the **300 heaviest spans** — chosen by duration, not by order, so the
expensive ones are never the ones cut — and the header says so
(`showing 300 heaviest`). The span count in the header stays exact. Set
`SOLI_DEV_FLAME_MAX` to change the bound, or `SOLI_DEV_FLAME_MAX=0` to draw
everything.

`trace.json` is never truncated: it is the artefact you load into a profiler.
Up to 64 KB it is inlined in the link; above that the link points at
`/__solidev/trace/<request-id>`, a dev-only endpoint that serves the complete
trace from the same ring buffer the requests panel reads (404 once the request
has aged out).

`fn` spans show an action's own functions, methods and blocks. A typed numeric
function compiled to a native kernel opens no frame, so its time stays in its
caller's span.

## Profiling scripts and tests

`--profile` runs a script, `-e` code or a test suite under a sampling profiler
and prints the hottest functions when it ends:

```bash
soli report.sl --profile
soli test --profile
soli test tests/models --profile --profile-out models.json
```

```text
Profile: 1840 ms sampled over 1843 ms wall time, every 1000 µs
   self ms  self%   total ms total%  function
    1610.0  87.5%     1620.0  88.0%  score (report.sl:12)
     150.0   8.2%     1790.0  97.3%  rank (report.sl:30)
      60.0   3.3%     1840.0 100.0%  <main>
Profile written to soli-profile.folded
```

| Flag | Meaning |
|---|---|
| `--profile` (or `--profile=cpu`) | turn the profiler on |
| `--profile-out FILE` | where to write the profile (default `soli-profile.folded`); implies `--profile` |
| `--profile-hz N` | samples per second, 1 to 10 000 (default 1000); implies `--profile` |
| `--profile=alloc` | weigh **bytes allocated** instead of time (below) |

The file is **folded stacks** — one `<main>;outer (app.sl:3);inner (app.sl:9) 42`
line per distinct stack — unless its name ends in `.json`, which writes a
**speedscope** profile. Load either into [speedscope.app](https://www.speedscope.app),
or feed the folded file to `flamegraph.pl` or `inferno-flamegraph` for an SVG.
On a script the flags may come before or after its name (`soli app.sl
--profile`), up to the first argument that belongs to the script.

How it works, and what that means for reading it:

- **Wall time.** A sampler thread ticks `--profile-hz` times a
  second; the VM charges the ticks to the Soli stack it is in at its next
  function entry or exit, or loop check. A script
  waiting on the database or the network shows that wait, charged to the
  function that made the call.
- **Safepoint bias.** Time lands where the engine next checks, not at the
  instant the tick fired, so a very short function can absorb the time of the
  native call just before it returns. Totals are right; single-line precision
  is not the point.
- **What has a frame.** Functions, methods, constructors, lambdas and blocks.
  A typed numeric function compiled to a native kernel runs without a frame and
  is charged to its caller. `<main>` is the top level of the script.
- **`soli test`.** Every spec file's top level is its own `<main> (file)` root,
  and the specs' worker threads are added together, so the total can exceed the
  wall time. Request specs run their controllers in a separate test-server
  process, which is not profiled. `--profile` cannot be combined with `--watch`.

### Allocations: `--profile=alloc`

```bash
soli import.sl --profile=alloc
soli test tests/models --profile=alloc --profile-out allocs.json
```

```text
Profile: 15.8 MB allocated by Soli code over 8 ms wall time
   self KB  self%   total KB total%  function
   10803.0  65.1%    10803.0  65.1%  make_rows (import.sl:1)
    5329.2  32.1%    16602.6 100.0%  <main>
     470.4   2.8%      470.4   2.8%  small (import.sl:5)
```

Every byte the program allocates (and every byte a buffer grows by) is
charged to the Soli stack that was running, as of its next call, return or
statement. The same outputs — the table, folded stacks, speedscope (in bytes) —
and the same frames. It counts what was allocated, not what is still alive: a
function that builds and drops a large string each call ranks high even though
it holds nothing. `<main>`'s own bytes include loading the program (parsing,
the builtins). `--profile-hz` does not apply.

To compare two versions, run `soli import.sl --profile=alloc` with the same input and compare `self KB` for the function that runs the loop. For example, the VM passes arguments to `xs.count(8)` and `xs.slice(1, 4)` without building a temporary argument list. The slice still allocates its result. Fewer allocated bytes can reduce CPU time while resident memory stays flat.

With no `--profile`, the hooks cost one relaxed atomic load per call and per
statement, plus one per allocation, and `soli serve` never turns them on.

### Find retained class instances

Run a script that reproduces a suspected leak. After the script finishes, Soli checks weak references to instances constructed on the script thread. It prints the top 15 creation sites with surviving instances to stderr and writes all tracked sites to `soli-retained.json` by default. The script’s stdout stays available for its own results.

```bash
soli import.sl --profile=retained
soli import.sl --profile=retained --profile-out objects.json --profile-max-cycles 0
```

Each site groups instances by class, source file and construction line. Compare `created` and `retained` with the same operation repeated more times. A surviving instance can belong to a cache or another long-lived owner. A rising count helps locate code to inspect.

A field pointing back to its own instance contributes to `direct_cycles`. A field holding a VM closure that captures that instance directly contributes to `closure_cycles`. Each counter counts affected instances once. An instance with both kinds counts just once in `cyclic_instances`. Soli also follows other tracked instances, arrays, hash values and closed VM captures. At each creation site, `indirect_cycles` counts cyclic instances without either of the two short self-links. `downstream` counts noncyclic instances reachable from a cycle. The JSON `cycle_paths` shows up to eight example paths with snapshot-local IDs. Paths longer than 16 nodes end with an ellipsis. Check the constructor and later field assignments. For a stored callback, consider storing a method name or passing the callback per call.

Use `--profile-max-cycles 0` to fail a check when any such cycle survives. A non-negative limit also makes incomplete reports fail. Soli tracks up to 4,096 sites and keeps at most 65,536 weak references, periodically dropping expired references. The script graph is bounded at 131,072 nodes and 524,288 inspected slots. If a limit is reached or a borrow prevents inspection, `skipped` records omissions and cycle counts are lower bounds.

This mode covers scripts and `-e` on the main VM thread. It tracks instances initialized through the VM’s class field setup. The cycle check excludes native allocations, objects on other threads and cycles composed entirely of containers without a tracked instance. The JSON contains source paths and counts and omits field values. Use `--profile=alloc` separately to measure allocation volume.

### Compare function profiles

Use `soli perf --profile run.json` to rank functions from a saved Soli speedscope export. Use `--profile -` to read JSON from stdin. Each file accepts one sampled profile up to 32 MiB. Keep the original exports for comparisons. The terminal shows up to 20 functions, with regressions first. `--json` includes every sampled function.

```bash
soli import.sl --profile=alloc --profile-out before.json
# After changing the code, repeat with identical input
soli import.sl --profile=alloc --profile-out after.json
soli perf --profile after.json --compare before.json --ci --json
```

For time, capture with `--profile --profile-out run.json`. Milliseconds include time spent waiting. Allocation profiles measure bytes allocated, including memory later freed. `self_cost` is the weight of stacks ending in the function. `inclusive` counts all stacks containing it, once per stack even in recursion. Parent and child totals overlap.

Compare captures with the same workload name, units, inputs and runtime settings. Soli matches names by file and line. If a name is unique in that file in both runs, it can move between lines. Unmatched functions have no self delta. Their costs still contribute to the overall total.

With `--compare`, `--ci` exits with status 1 if no functions match or if total cost or any matched function’s own cost rises by both 20% and 10 ms or 65,536 bytes. Set `--regression-pct` and either `--regression-ms` or `--regression-bytes` to change those thresholds. Repeat measurements to check sampling noise.

## The requests panel

Every dev response carries `X-Soli-Route` naming the route that handled it. The
dev bar shows the current page's route beside the URL, and clicking the URL
expands a panel listing every route the page touched — the page itself plus each
XHR, `fetch` or HTMx call it fired afterwards.

The bar patches `fetch` and `XMLHttpRequest` once and reads the header off each
response. **Each row's duration is server-side render time** (from
`X-Soli-Render-Us`) — time actually spent in your app, not the client round-trip
with its queue, network and transfer; hover it to see the round-trip too.

Click a row to retarget the db, http, kv and flame panels to *that* request, so
you can open the flamegraph for one XHR rather than only for the page. Row 0 is
always the page.

**Replay.** Each row has a `↻` button that re-dispatches the captured request —
same method, path, query, headers and body — through the real worker path, so
the handler runs again without re-driving the UI. The panels then retarget to
the replay's fresh request id. Replayed responses are tagged `X-Soli-Replay: 1`.

> **Replaying re-runs side effects.** A replayed `POST` / `PATCH` / `DELETE`
> re-executes its mutation — a second insert, a second charge — exactly as if
> the client had resubmitted. The per-form CSRF check is skipped (the session
> token may have rotated since capture), and multipart uploads are not
> re-parsed: the raw body is re-sent, but file fields arrive empty.

**Scope.** Only same-origin requests that hit a Soli route become rows; static
assets, cross-origin fetches and 404s are ignored. The list resets on a full
page load. Only the most recent requests are kept, so a long-idle row may report
that it has aged out. WebSocket, SSE and `sendBeacon` traffic is not captured,
and a request fired before the bar's script runs may be missed.

**Ajax.** A response fetched by a script lands inside a page that already shows
the bar, so it gets none of its own — a second bar would stack on the first. The
call is listed in the requests panel instead. That covers HTMx (`HX-Request:
true`), jQuery and anything else sending `X-Requested-With: XMLHttpRequest`, and
a plain `fetch` (`Sec-Fetch-Dest: empty`) whose response is a fragment. A `fetch`
that returns a whole document keeps its bar, because Turbo-style navigation swaps
in the `<body>` it fetched. Browsers send `Sec-Fetch-Dest` only on `https` and
`localhost`; on another plain-`http` host, send `X-Requested-With` with a
`fetch` that returns an HTML fragment.

**HTMx.** The header follows HTMx navigations: when HTMx pushes the URL
(`hx-push-url` / `hx-boost`) the header's route and render time update. Widget
requests that do not change the URL are added to the panel but leave the header
alone.

## Attaching a coding agent (`soli agent`)

`soli agent` lets a coding agent (Claude Code, Cursor, Codex CLI, any MCP client)
read what the dev bar shows for the running `soli serve --dev`: the recent
requests, each one's queries with binds and durations, the N+1 alert, and the
open error groups. It can also replay a request, run one spec, and use the dev
REPL. The agent edits files itself; `soli agent` writes nothing in the app.

It is an [MCP](https://modelcontextprotocol.io) server on stdin/stdout: the
client starts it, and it opens no port. Declare it in your client from the app
root — for Claude Code, a `.mcp.json` next to `soli.toml`:

```json
{
  "mcpServers": {
    "soli": { "command": "soli", "args": ["agent"] }
  }
}
```

Start `soli serve . --dev` first. When it binds, the dev server writes
`.soli/dev-server.json` (pid, port, app root and the dev REPL token, mode
`0600`) and removes it on shutdown; `soli new` gitignores it. `soli agent` reads
that file from the current directory and exits with `dev server is not running`
when it is missing or its process is gone — it never scans ports. It then calls
the dev server on `127.0.0.1` through the same `/__solidev/*`, `/__soli/*` and
`/__dev/repl` endpoints the dev bar uses, so the same gates apply: loopback peer, local
`Host`, same-origin POST, REPL token.

| Tool | What it returns |
|---|---|
| `requests` | The last 64 requests, newest first: id, method, path, status, `elapsed_us`, route, query count |
| `request` | One request: phase timings, middleware and template timings, every query (statement, binds, duration), outgoing HTTP and KV calls, `n_plus_one` when the dev bar flags one |
| `replay` | Re-runs a request (see **Replay** above) and returns the new request id and status. Anything but `GET`/`HEAD` needs `confirm: true` |
| `errors` | Open [error groups](observability.md#error-tracking-__solierrors) with their latest sample: message, stack, a `curl` line, locals — redacted when stored |
| `zeus_suggest` | What [`/__soli/zeus`](#developer-console) shows: the functions worth compiling, with the time of the last requests, the types or the signature to write, and how to apply them. `file` keeps one file or folder and says what holds its other functions in Soli; `limit` is 10 by default |
| `graph` | `soli graph query --json` for a question (needs `soli graph build` and SolidB): the code, the collections it reads and writes, the notes earlier sessions left and earlier questions that share its words |
| `graph_note` | `soli graph note`: keeps a finding (`text`, anchored `on` qualified names, optional `question`) so later `graph` calls return it. Writes to the graph's note store only |
| `test` | `soli test <path>` for one spec file or directory, never the whole suite; failures only, 120 s timeout, 20 failures / 8 KB at most |
| `repl` | Runs Soli code inside the dev process — models, config, database. Pass `repl_session_id` back to keep variables |

The JSON behind `requests`, `request` and `errors` is served at
`GET /__solidev/requests`, `GET /__solidev/requests/:id` and
`GET /__solidev/errors`, dev-only like the rest of `/__solidev/`. It carries no
request headers, cookies or bodies: only what the dev bar and the error page
already show.

A typical loop: `requests` shows `GET /orders` at 400 ms with 53 queries;
`request` shows 50 of them are the same `customers` lookup; the agent adds an
`includes(...)`; `replay` of the same id shows 4 queries; `test` on
`tests/controllers/orders_controller_spec.sl` passes.

When the time goes in the code of the app and not in queries, `zeus_suggest` names
the function: the agent writes the types it marks, or a [Zeus](zeus.md) block, runs
the spec, and `replay` shows the gain. Ask the agent to call it with `file` after it
wrote a loop over numbers or texts.

## The mail inbox

Under `--dev`, `/__soli/inbox` — or the **tools** button — reads every email the
app has sent since the server started. A built-in MailCatcher, with no second
process.

Each message opens with its headers, its attachments, and tabs for the HTML body
(in a sandboxed iframe), the text part, and the raw RFC 5322 source, downloadable
as `.eml`. The listing is searchable (`?q=` matches subjects, addresses, bodies
and attachment names) and paginated (`?per=` / `?page=`).

**No local SMTP server required**: a mailer with no configured host captures into
the inbox instead of failing, so a signup flow works on a laptop with no mail
infrastructure. Messages are tagged `sent`, `captured` or `failed` — failures are
captured too, with the error.

The inbox is in-memory (the last 100 messages, cleared on restart) and its routes
exist only under `--dev`. `/__soli/mailers` previews templates with fake data
instead, `/__soli/components` is the component catalog, and `/__soli/tests` lists the
specs' features and replays a scenario ([Acceptance Specs](testing-acceptance.md#in-the-browser-__solitests)).

## Development versus production

```bash
soli serve . --dev

# Allow the debug REPL from another trusted local machine.
# The secret is required — startup refuses without it.
SOLI_DEV_REPL_ALLOW_REMOTE=1 SOLI_DEV_REPL_SECRET=<long-random-string> \
  soli serve . --dev
```

| | Development | Production |
|---|---|---|
| Breakpoints | the debug page (`200`) | the request fails (`500`) |
| Debug page | full, interactive | a simple error page |
| Hot reload | enabled | disabled |
| Stack traces | detailed | minimal |
| `dev_queries()` | populated | always `[]` |
| `dev_mode?()` | `true` | `false` |
| Flamegraph, requests panel, inbox | present | not mounted |

`dev_mode?()` is how the app asks which of the two it is — to serve a screen only
while it is being built, for instance. It reads the `--dev` flag, not an
environment variable, so a `.env` copied to production cannot turn it on, and
`--dev` itself is refused when `APP_ENV` names production. `soli test` runs its
server without `--dev`, so it answers `false` in specs; a route gated on it needs
a second, test-only door if its specs are to reach it.

```soli
def before_action(req)
  return {"status": 404, "body": ""} unless dev_mode?()

  req
end
```

The dev bar is injected into `text/html` responses only, never into JSON, and
never in production — where no `X-Soli-Route` header is sent and no script is
added, so there is nothing to pay for.

## See also

- [`linting.md`](linting.md) — `soli lint` and `soli check`
- [`error-codes.md`](error-codes.md) — code frames, error codes, `soli explain`
- [`mailer.md`](mailer.md) — the full inbox tour
- [`observability.md`](observability.md) — production logs, metrics and traces
- Rendered page: `/docs/development-tools/debugging`
