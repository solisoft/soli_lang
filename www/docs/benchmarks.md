# Benchmarks

Seven HTTP workloads — a JSON API response, a rendered HTML page, a database read, a
database-backed HTML page, and one create, update and delete per request — through ten
full stacks and two reference configurations, on one machine, with one load generator and one
protocol. Every server returns a **byte-identical payload** for the JSON and DB rows, and every
stack gets the same **16-thread budget**: 16 workers for the six stacks that fork them, 16
single-threaded processes for Kemal, 16 threads for Soli, 16 Tokio worker threads for Laravel
Rust, 16 BEAM schedulers for Phoenix.

> **Read this first.** Every HTTP and memory figure on this page was measured on
> 2026-09-28 — Kemal's on 2026-09-29 — on one quiet 32-thread machine where each stack, the
> load generator and the databases ran on **cores of their own**. **Soli's rows were
> re-measured on 2026-11-10**, on Soli 2.34.0 and SoliDB 2.9.3, together with Rails on Puma
> and Rails on Shuttlebay, on the same machine with the same pinning and protocol, inside
> control runs that put the box within 2.3% of September (see *How these numbers were
> produced*). **Laravel Rust's rows were measured on 2026-12-01**, the day of its public beta
> (0.1.2), in a session of their own with the same pinning and protocol, between control runs
> that put the box within 5.7% of September. Every sweep opens and closes with a control run that refuses to publish if the
> box drifted by more than 8%, the HTTP status of every response was checked, and every write
> cell counted its table before and after. Where a stack beats Soli or comes within the
> margin, the number is printed exactly as measured — **Soli and Kemal are level on the JSON
> row** (1.2% apart, across sessions), **Express edges Soli on the WebSocket echo by 2% and
> holds half its p99**, and one Laravel cell carries 50 HTTP 500s that are counted, not
> hidden.
>
> This session **replaces** every earlier table. The machine, every runtime and every
> framework version changed, so no figure below is comparable to one quoted from a previous
> revision of this page. Three WebSocket fan-out rows that need Redis are older, and say so.

## How these numbers were produced

Throughput figures mean nothing without the machine and the conditions behind them, so here
they are in full. **Every req/s on this page is what one stack does with 16 hardware threads
of this particular machine, with the load generator on the same box and every connection over
loopback.** They are not what a production deployment behind a network, TLS and a real mix of
queries would see; the CPU/req column is the figure that travels best to other hardware.

### The machine

| | |
|---|---|
| CPU | AMD Ryzen 9 9950X — 16 cores / 32 threads (SMT on), two 8-core CCDs with 32 MB of L3 each, boost up to 5.76 GHz, `performance` governor, boost enabled |
| Memory | 128 GB DDR5-5600 (4 × 32 GB) |
| Storage | 2 × Samsung PM9A3 NVMe in RAID 1 (PostgreSQL's and SoliDB's data both live here) |
| System | Rocky Linux 10.2, kernel 6.12, bare metal (no virtualisation), `somaxconn` 4096 |
| Network | none: client, servers and databases talk over **loopback**, plain HTTP/1.1 with keep-alive, no TLS |

### How the machine was divided

| Role | Logical CPUs | Physical cores |
|---|---|---|
| The stack under test (16 workers / threads / schedulers) | 0–7, 16–23 | cores 0–7 — the whole first CCD, SMT siblings included |
| `oha`, the load generator | 8–11, 24–27 | 4 cores of the second CCD |
| PostgreSQL 18.6 and SoliDB (2.0.5, then 2.9.3 for Soli's 2026-11 rows) | 12–15, 28–31 | the other 4 cores of the second CCD |

Pinning was set with `taskset` and verified on every process, including the ones that rootless
Podman starts outside the launching shell (php-fpm, nginx, FrankenPHP, PostgreSQL). It means a
fast server cannot steal cycles from its own client, and the databases never compete with the
stack for a core. It also means every query crosses from one CCD to the other, as it would to
a database on another socket — a little slower than sharing a cache, and the same for every
stack. Only one stack was loaded at a time; the others sat idle on the same cores.

The client was checked rather than assumed to be out of the way: giving `oha` eight cores
instead of four moved neither of the two fastest cells (Soli `/template` 496,897 → 493,459,
Express `/json` 313,766 → 314,428 — both inside run-to-run noise). With four cores, `oha`
itself is not the bottleneck anywhere on this page.

### What each request does

* **The same request, over and over.** Each cell sends one route for 30 s. Reads return the
  same 50 rows every time, so every cache in the path — PostgreSQL's buffer cache, SoliDB's
  block cache and, where noted, SoliDB's query-result cache and Soli's response cache — is
  hot. A real app's mix of different queries and pages is slower for every stack.
* **Small payloads.** 2,268 bytes of JSON or about 3 KB of HTML. Larger pages shift time into
  serialisation and the kernel.
* **Concurrency 200**, after an 8 s warm-up at 100. Latency figures are the p99 of the 30 s
  measurement.
* **Writes against a buffered log** on both databases (see Writes): durable to a process crash,
  not to a power cut.

### Soli's settings

The HTTP rows use the **Soli 2.34.0** release (commit `d7c3f046`), built with the shipped
`dist` profile
(fat LTO, one codegen unit), run as
`SOLI_WS_WORKERS=0 SOLI_DB_DRIVER=1 soli serve . --port 5080 --workers 16`:

* `--workers 16` — 16 HTTP worker threads, the same budget as every other stack.
* `SOLI_WS_WORKERS=0` — no worker reserved for the realtime split, so all 16 serve HTTP.
* `SOLI_DB_DRIVER=1` — models reach SoliDB over the native MessagePack driver (pooled TCP). This was opt-in when these numbers were taken and is now the default, so a plain `soli serve` runs the configuration measured here
  rather than its HTTP API.
* SoliDB's **query-result cache is on**, which is its default; the uncached rows set
  `SOLI_DB_NO_QUERY_CACHE=1`. Soli's **response cache is on**, which is its default and cannot
  be switched off (see the Template row).
* SoliDB **2.9.3** (2.0.5 for the September rows quoted in prose) ran as a separate process
  with default settings on its own data directory, pinned to the database cores.
* For the WebSocket section only, the per-address and per-socket abuse limits are off (see
  there).

Every other stack runs in its production mode, with the adjustments listed in Setup — each one
there to make the comparison like for like (a matched pool, a matched serialiser, a matched
durability level), not to favour a stack.

### The protocol

Every published sweep opened and closed with `control.sh`, which re-measures two known cells
(Express `/json`, Soli `/template`) and refuses the run on more than 8% drift. The main sweep
closed at −5.2% and +0.3%; every follow-up pass was bracketed the same way.

**Soli's rows come from a session of their own on 2026-11-10**: the Soli 2.34.0 release on
SoliDB 2.9.3, on this machine and the same cores, with `sweep.sh` and the same 8 s warm-up and
30 s measurement. Rails on Puma and Rails on Shuttlebay were swept in the same session, cell by
cell beside Soli. Each figure is the mean of two runs, which agreed within 2% for Soli. Express
ran alongside so that the session could open and close with both controls: Express `/json` read
+2.3% and +1.5% against its September anchor, Soli `/template` −1.1% and −1.0% against the
546,779 req/s of the previous Soli pass. **The box was within 2.3% of the September sweep**, so
Soli's rows compare to every other row within the protocol's tolerance; they are still from a
different session, and the JSON row, where Soli and Kemal are 1.2% apart, is the only one close
enough for that to decide the order. The WebSocket rows were not re-measured and still describe
the September build.

**Laravel Rust's rows come from a session of their own on 2026-12-01**, on 0.1.2 built with
Rust 1.100.0, on this machine and the same cores, PostgreSQL re-seeded as for every pass.
Before anything was measured, its JSON and DB rows were checked byte-identical to Express's,
and its two HTML pages carry the same 50 rows (they differ from Express's by EJS's blank lines
only). Each figure is the mean of two runs, which agreed within 3% on every row except `/json`
(6.5%) and delete (5.2%). The opening control read Express `/json` +1.0% and Soli `/template`
−2.6% (Soli 2.34.0, the build of the November anchor). The session's own closing control found
both control stacks stopped — the cold restart for the memory reading had stopped every stack
on the box, not only Laravel Rust's — so they were started again at once and the controls
re-run around one more Laravel Rust cell: +1.4% / −2.4%, then `/db-template` at 48,285 req/s
(the two runs read 48,393 and 47,929), then a closing control at −5.7% / −2.3%. **The box was
within 5.7% of the September sweep**, inside the protocol's tolerance; these rows are still from
a different session than the others'.

The two **uncached** reference rows come from a later pass, on 2026-11-11, and the reason is a
finding of its own (see *Database read*). Measured in the session, after the write cells, they
read 184,568 and 184,659 req/s: SoliDB was then holding the 20-million-document write table
next to the 50 rows being read, fresh from millions of deletes. The rows printed are from a
fresh SoliDB data directory holding the 50 rows only, which is what the PostgreSQL stacks' reads
are comparable to — PostgreSQL's `posts` lives in files of its own. That pass ran the same
build, cores and protocol, two runs per row, without control cells.

The September pass below measured Soli and Kemal cell by cell in the same sweeps, on the build
of that day and SoliDB 2.0.5 — so Kemal's rows are from a same-session comparison with a Soli
that this page no longer prints. That pass had to rebase one of its controls, and says so:
that day's build served the Soli control cell itself 15.7% faster than the 495,000 req/s it
was calibrated at (that cell is the response cache's, and this build made the cache cheaper),
so the Soli control was re-anchored at 572,562, measured on that build at the start of the pass,
and only guards against drift *within* it. The check that ties the pass to the other stacks'
main sweep is Express's control, which read between −4.7% and +4.3% across the pass's eight
controls, centred on zero, while the rebased Soli control stayed within ±0.7%. The box did not
drift in one direction, so Kemal's rows are comparable to the stacks measured on 2026-09-28
within about ±5% — the protocol's tolerance. The November Soli passes read that same control cell
(`/template`) at 546,779 req/s on 2.29.3 and 538,751 on 2.34.0, 4.5–5.9% below the September
anchor: different builds, so on its own that says nothing about the box — Express's control
does.

The day before, Soli's control cell read +6.0% to +7.6% on an older build in every follow-up
pass, while Express's stayed within ±5.6%. The cause was never established (the main sweep ran
with five idle orphaned Soli servers on the stack cores, found and removed later — a candidate
and nothing more), and a rebased control cannot settle it now.

## Setup

| | |
|---|---|
| Soli | **2.34.0** (built with fat LTO, one codegen unit — the shipped `dist` profile), `soli serve .`, 16 HTTP workers, `SOLI_WS_WORKERS=0`; SoliDB **2.9.3** over the **native MessagePack driver** (`SOLI_DB_DRIVER=1`, pooled TCP, not HTTP) for the DB and write rows |
| Rails | 8.1.4 + Puma 8.0.2 on **Ruby 4.0.7** — production, eager-loaded, 16 workers × 5 threads, PostgreSQL via ActiveRecord |
| Rails + Shuttlebay | The same application served by **Shuttlebay 0.2.0** behind **Mothership** (guardship 0.3.3): a Rust process accepts and parses HTTP and hands each request to 16 forked Ruby workers × 5 threads over a Unix socket. A **labelled reference row**, measured on 2026-11-10 beside a re-measured Puma; its *vs Rails* figure is against that same-session Puma, not the September row (see *Rails on Shuttlebay*) |
| Laravel | 13.33 on **PHP 8.5.11** (php-fpm, `pm = static`, 16 workers) + nginx (16 workers), in a container with host networking — Eloquent + Blade, OPcache, config/route/view cached, persistent PDO connections, `composer install --no-dev -o` |
| Laravel + Octane | The same application on Octane 2.20 / FrankenPHP 1.12.7, 16 workers, app resident between requests. A **labelled reference row**, not "Laravel": it is a deployment choice that roughly doubles every result |
| Laravel Rust | **0.1.2**, Laravel's own Rust framework (public beta since 2026-12-01: "releases before 1.0 may include breaking changes") on **Rust 1.100.0**, `cargo build --release` — **one process, 16 Tokio worker threads** (`TOKIO_WORKER_THREADS=16`; Axum 0.8.9, Tokio 1.54.1), one pool of 80 PostgreSQL connections (sqlx 0.9.1), MiniJinja 2.24 views, `APP_ENV=production`, request log off. A separate application serving the same seven workloads, not a server for the PHP one. The projected reads go through its query builder (a model query has no column projection; the model form returns the same bytes). Its stock web middleware stays in the request path minus CSRF, as in the PHP Laravel app: encrypted session cookie, security headers, trusted-hosts check |
| Django | 6.1.1 on **Python 3.14.7**, gunicorn 26.2 with 16 workers — Django ORM + Django templates, `DEBUG=False`, persistent connections (`CONN_MAX_AGE`) |
| FastAPI | 0.141.1 on Python 3.14.7 (Starlette 1.7), uvicorn 0.54 with 16 workers on uvloop + httptools — **SQLAlchemy 2.1.1 async + asyncpg 0.31 + Jinja2 3.1.6**: FastAPI ships no ORM and no view layer, so both were added, as for Express. The matched rows return a `Response` directly rather than paying for `jsonable_encoder`, which nothing else here pays for; the default path is a reference row |
| Phoenix | 1.8.15 on **Elixir 1.20.4 / Erlang OTP 29**, Bandit 1.12.5 — **one OS process, 16 BEAM schedulers** (`+S 16:16`), Ecto SQL 3.14 + HEEx, `MIX_ENV=prod`, Phoenix's default `:browser` pipeline on the HTML rows, `force_ssl` removed (left in, every request is a 301 that a load generator counts as success) |
| AdonisJS | **7.5.2** on **Node 26.10**, 16 cluster workers — Lucid 22.4 + Edge 6.5, built to JavaScript and run from `build/`, `NODE_ENV=production`, the same web-kit middleware and providers as its 6.x predecessor (session, shield, static, vite) |
| Kemal | **1.14.0** on **Crystal 1.21.1** (LLVM 20), `shards build --release --production` — **16 single-threaded processes** on one port with `SO_REUSEPORT` (Crystal's multi-threading is still behind `-Dpreview_mt`), each with a pool of 5 PostgreSQL connections — **+ Jennifer 0.13.0** (ORM, on crystal-db 0.14 and crystal-pg 0.30) **+ ECR**: Kemal ships neither an ORM nor a view layer beyond Crystal's compile-time ECR, so Jennifer was added, as Sequelize is for Express. Reads project with `pluck`, Jennifer's query log is set to `error`, and the view calls `HTML.escape` itself because ECR does not escape. **Not comparable feature for feature**: a micro-framework with no sessions, CSRF protection or security headers in the request path |
| Express | 5.2.1 on Node 26.10, 16 cluster workers — **+ EJS 6.0 + Sequelize 6.37.8** (on node-postgres 8.23): Express ships no view layer and no DB layer, so both were added. The DB rows go through the **ORM**, not the raw driver; the driver figures are reference rows |
| Database | PostgreSQL **18.6** (`max_connections=500`, `synchronous_commit=off` — see Writes) for the eight PostgreSQL stacks, same table, same 50 rows; SoliDB 2.9.3 for Soli. Both client-server over loopback, no in-process storage anywhere |
| Load | `oha` 1.16 — 30 s at concurrency 200 per cell, after an 8 s warm-up of that cell at concurrency 100 |
| Machine | See *How these numbers were produced* above |

**CPU/req** is server CPU time per request, summed across every process of the stack (all 17
for Rails, Express, AdonisJS and Django, and for Kemal's 16 processes and their launcher; 18 for FastAPI, whose uvicorn supervisor also spawns a
`multiprocessing` resource tracker; php-fpm plus nginx for Laravel; a single process for Soli,
Phoenix and Laravel Rust, whose threads `/proc` already aggregates; every process in Mothership's
**session** for Shuttlebay — Mothership sits alone in its process group, its Ruby workers in
another). For Soli the figure in parentheses
adds SoliDB's own CPU for the same requests; PostgreSQL's CPU is **not** added to the other
stacks, so the parenthesised figure is the stricter of the two. CPU/req is the most portable
column here — unlike req/s it barely moves with core count or client speed.

> **One trap this measurement has to survive.** uvicorn's 16 workers are
> `multiprocessing.spawn` children, so a worker's command line reads `python3 -c from
> multiprocessing.spawn import spawn_main; ...` — the app's name appears nowhere in it.
> Summing CPU by command-line pattern, the way Django's is summed (`gunicorn.*benchproj`),
> matches the supervisor alone and once published a FastAPI CPU/req roughly ten times too
> good. The workers share the supervisor's process group, so FastAPI is measured by
> **pgid**. A pattern that silently matches a subset always errs in the flattering direction.

## JSON — 50 objects, 2,268 bytes, built in the handler

| Stack | req/s | p99 | CPU/req | vs Rails |
|---|---:|---:|---:|---:|
| **Soli** | 573,411 | 0.87 ms | 22 µs | 13.2x |
| Kemal + Jennifer + ECR | 566,686 | 1.20 ms | 24 µs | 13.1x |
| Express + EJS + Sequelize | 306,503 | 1.25 ms | 47 µs | 7.1x |
| Laravel Rust *(beta)* | 191,717 | 2.13 ms | 75 µs | 4.4x |
| FastAPI + SQLAlchemy + Jinja2 | 176,502 | 2.16 ms | 85 µs | 4.1x |
| Phoenix + Ecto + HEEx | 106,584 | 4.82 ms | 140 µs | 2.5x |
| AdonisJS + Lucid + Edge | 67,484 | 5.87 ms | 228 µs | 1.6x |
| Rails + Puma | 43,369 | 24.28 ms | 326 µs | 1.0x |
| Rails + Shuttlebay *(reference)* | 39,978 | 10.43 ms | 363 µs | 0.98x |
| Django + gunicorn | 21,555 | 22.26 ms | 327 µs | 0.5x |
| Laravel + Octane *(reference)* | 15,322 | 19.00 ms | 1,010 µs | 0.4x |
| Laravel + php-fpm | 8,140 | 25.48 ms | 1,883 µs | 0.2x |

Framework overhead only — no database, no template. **Soli and Kemal are level on this row**:
Soli's 573,411 req/s is 1.2% ahead of Kemal's 566,686 — measured six weeks apart, well inside
the margin two sessions can be compared to — on 22 µs of CPU per request against Kemal's 24;
Soli's p99 is the lower, 0.87 ms against 1.20. The previous Soli pass, on 2.29.3, read 549,131
and put Kemal 3% ahead, so the order on this row is the noise between sessions, not a result.
Kemal is compiled Crystal and does less per request — no session, no CSRF check, no security
headers — so a tie on the bare request path is the honest reading. Behind them Soli serves the
response at **13.2x Rails' throughput on 15x less CPU**, and at 1.9x Express. The CPU column
orders the field the way the throughput does: Soli 22 µs, Kemal 24, Express 47, FastAPI 85,
Phoenix 140.
On a handler this small the differences are the cost of the request path itself — routing, the
response object, the header set, the write — and that is exactly what this row isolates.

## Template — 50-row HTML table + layout, ~3 KB

| Stack | req/s | p99 | CPU/req | vs Rails |
|---|---:|---:|---:|---:|
| **Soli** | 538,751 | 0.92 ms | 24 µs | 16.4x |
| Kemal + Jennifer + ECR | 513,106 | 1.33 ms | 27 µs | 15.6x |
| Express + EJS + Sequelize | 149,354 | 1.76 ms | 101 µs | 4.5x |
| Phoenix + Ecto + HEEx | 93,973 | 2.59 ms | 162 µs | 2.9x |
| Laravel Rust *(beta)* | 75,297 | 5.46 ms | 203 µs | 2.3x |
| FastAPI + SQLAlchemy + Jinja2 | 71,775 | 5.37 ms | 218 µs | 2.2x |
| AdonisJS + Lucid + Edge | 65,695 | 5.42 ms | 234 µs | 2.0x |
| Rails + Puma | 32,909 | 27.29 ms | 433 µs | 1.0x |
| Rails + Shuttlebay *(reference)* | 30,889 | 13.82 ms | 471 µs | 0.97x |
| Laravel + Octane *(reference)* | 13,618 | 19.84 ms | 1,143 µs | 0.4x |
| Django + gunicorn | 13,134 | 16.15 ms | 1,183 µs | 0.4x |
| Laravel + php-fpm | 7,613 | 27.20 ms | 2,017 µs | 0.2x |

Soli serves the page at **16.4x Rails**, **3.6x Express** and 1.05x Kemal — but this row does
not measure Soli's template engine, and it would be misleading to read it that way. Soli keeps a
**response cache** that no other stack here has: a page whose output depends only on the data
passed to `render()` — this one, and the default `soli new` home page — is kept per worker as
the *finished* response (body, injected scripts, ETag), and a request that renders the same
template with the same data gets it back without rendering at all. That is why the row costs
about the same CPU as the JSON row (24 µs against 22). It was checked directly: adding a
2,000-iteration loop to this view left the throughput unchanged.

**Kemal's row is the fastest real render on this page.** ECR compiles the view into the binary
as Crystal code, so Kemal renders the page on every request for 3 µs more than its JSON row
(27 µs against 24) and 513,106 req/s — about 3.4x the next engine that renders every time,
Express's EJS.

The cache is real and on by default, so the row is what a Soli app gets for a page like this.
It does not apply to a request that carries a session, or to a layout that calls
`csrf_meta_tag()`, so pages with per-user content take the uncached path, which this page does
**not** measure. A Soli variant of this route that defeats the cache is the one missing cell;
until it exists, compare template *engines* with the other stacks' rows among themselves.

Soli's page is 3,030 bytes against 2,863–2,916 for the rest: it carries the injected
instant-navigation `<script>` tag. The other size differences are a trailing newline here and
there, noted rather than normalised away.

## Database read — 50 rows, projected columns, 2,268 bytes

| Stack | req/s | p99 | CPU/req | vs Rails |
|---|---:|---:|---:|---:|
| **Soli** | 298,609 | 1.14 ms | 36 µs (45 incl. SoliDB) | 9.7x |
| Soli, SoliDB query cache off *(reference)* | 241,081 | 1.16 ms | 37 µs (64 incl. SoliDB) | 7.8x |
| Kemal + Jennifer + ECR | 193,750 | 1.21 ms | 57 µs | 6.3x |
| Express + EJS + Sequelize | 94,755 | 3.35 ms | 156 µs | 3.1x |
| Laravel Rust *(beta)* | 85,156 | 3.55 ms | 167 µs | 2.8x |
| Phoenix + Ecto + HEEx | 67,843 | 4.86 ms | 220 µs | 2.2x |
| AdonisJS + Lucid + Edge | 44,781 | 7.91 ms | 341 µs | 1.5x |
| Rails + Puma | 30,841 | 13.36 ms | 494 µs | 1.0x |
| Rails + Shuttlebay *(reference)* | 28,007 | 13.31 ms | 517 µs | 0.93x |
| FastAPI + SQLAlchemy + Jinja2 | 23,958 | 21.87 ms | 640 µs | 0.8x |
| Django + gunicorn | 19,060 | 21.73 ms | 525 µs | 0.6x |
| Laravel + Octane *(reference)* | 13,055 | 17.35 ms | 1,126 µs | 0.4x |
| Laravel + php-fpm | 6,537 | 32.23 ms | 2,215 µs | 0.2x |

Two Soli rows, because SoliDB does something no other database here does. It **memoizes
read-only query results** per (database, query, bind variables) and replays a repeat with no
query work at all; this benchmark issues the same query every request and never writes
`posts`, so the hit rate is 100%. PostgreSQL's buffer cache spares the disk but still plans,
executes and serialises every request. The main Soli row is what an app gets by default; the
reference row turns the memoization off with `SOLI_DB_NO_QUERY_CACHE=1` and is the
like-for-like database comparison.

**Without the cache, Soli still leads the row**: 241,081 req/s against Kemal's 193,750 — the
nearest, on PostgreSQL through Jennifer, 1.24x behind — Express's 94,755 and Phoenix's 67,843,
and **7.8x Rails**. It also out-reads Express on the raw `pg` driver with no ORM in the path
(160,230, reference cells below). Soli spends
37 µs per request in its own process and 26–27 µs in SoliDB's; Kemal spends 57 µs in its
processes, with PostgreSQL's CPU not counted.

**The SoliDB version barely moves this row.** SoliDB 2.4.0 read 240,424 on 25 µs of SoliDB CPU
per request; **2.9.3, published here, reads 241,081 on 26–27 µs**, and a same-pass A/B on one
Soli build put 2.4.0 about 2% ahead of it (245,907 against 239,985 and 242,177) — within a hair
of the noise between two runs of the same version.

**What moved this row by 18% was not a version.** In the 2026-11-10 session the uncached read
came out at 184,568 req/s. The same build and the same SoliDB on that session's data directory,
left idle until compaction stopped, read 197,444; on a fresh data directory, 241,081. The
difference is the write table: the session had seeded 20 million documents into `wposts`,
beside the 50 `posts` this row reads, and the write cells had just deleted millions of them.
With that collection in the same SoliDB, an uncached read of 50 documents cost SoliDB 35 µs
instead of 26 — **a large, unrelated collection makes a small collection's uncached reads
about a third more expensive**, and a write burst just before costs a further 7%. PostgreSQL
keeps every table in files of its own, and its stacks' reads were taken with the 20-million-row
table beside them. The printed row is the like-for-like one; an app whose database holds large
collections should expect the 197k figure. The cached row is untouched by any of this: a
replayed result never reaches storage.

> **The two rows are not the same query path, and the cached one is not a like-for-like
> result.** A cached read is a key lookup and a copy; the nearest equivalent for the other
> stacks would be `Rails.cache.fetch` or Django's `cache_page` around the action, which this
> page would rightly refuse to count. Quote the uncached row when comparing databases, and the
> cached row when describing what a Soli app does out of the box on repeated identical reads.

Every stack serves the same self-describing hash rows through its fastest idiom for that
shape: Soli's `Post.pluck(:id, :title, :views).all` builds the hashes **in the database**;
Rails' is `pluck` + `map`; Sequelize uses `raw: true`, Eloquent `toBase()`, Django `.values()`,
SQLAlchemy `select(Post.id, Post.title, Post.views)`, Ecto a `select` map. Projection has to
happen in the database — the hydrating form of the same query costs every ORM but one:

| Instead of projecting | req/s | vs its own projected row |
|---|---:|---:|
| FastAPI, 50 mapped SQLAlchemy objects (`select(Post)`) | 13,732 | 0.57x |
| Django, 50 model objects (`.only()` instead of `.values()`) | 17,901 | 0.94x |
| Phoenix, 50 Ecto structs (`Repo.all(Post)`) | 64,399 | 0.95x |

`Post` has exactly the three columns the projection selects, so each ORM fetches identical
bytes in both forms and the only difference is what it builds from them. Building mapped
SQLAlchemy objects — identity map, instrumented attributes — costs FastAPI **43%** of this
row; a Django model or an Ecto struct costs 5–6%. FastAPI's p99 on the hydrated read is
100 ms.

## Database read + HTML render — 50 rows from the database into a page, ~3 KB

The row a server-rendered framework lives on: query, then render — the `/db` read and the
`/template` render in one request, so the page is the Template row's page and the database is
the only added variable.

| Stack | req/s | p99 | CPU/req | vs Rails |
|---|---:|---:|---:|---:|
| **Soli** | 278,887 | 1.18 ms | 39 µs (48 incl. SoliDB) | 11.1x |
| Soli, SoliDB query cache off *(reference)* | 228,622 | 1.24 ms | 41 µs (67 incl. SoliDB) | 9.1x |
| Kemal + Jennifer + ECR | 192,564 | 1.28 ms | 59 µs | 7.7x |
| Phoenix + Ecto + HEEx | 72,263 | 4.40 ms | 208 µs | 2.9x |
| Express + EJS + Sequelize | 70,143 | 4.04 ms | 214 µs | 2.8x |
| Laravel Rust *(beta)* | 48,161 | 6.28 ms | 305 µs | 1.9x |
| AdonisJS + Lucid + Edge | 42,707 | 8.22 ms | 358 µs | 1.7x |
| Rails + Puma | 25,024 | 15.92 ms | 616 µs | 1.0x |
| Rails + Shuttlebay *(reference)* | 23,443 | 16.35 ms | 624 µs | 0.95x |
| FastAPI + SQLAlchemy + Jinja2 | 19,497 | 27.48 ms | 791 µs | 0.8x |
| Laravel + Octane *(reference)* | 11,759 | 19.04 ms | 1,259 µs | 0.5x |
| Django + gunicorn | 10,896 | 19.72 ms | 1,390 µs | 0.4x |
| Laravel + php-fpm | 6,174 | 34.08 ms | 2,352 µs | 0.2x |

The Template row's caveat applies here too: with the query cache off, Soli runs the query on
every request, but the page rendered from its result can still come out of the response cache,
because the result is the same each time. The uncached row therefore measures the database
path in full and the render path at its best. That holds because `pluck` returns plain hashes:
a page rendered from model records (`Post.all`) is rendered on every request, since its view
can call the records' methods and a relation reads the database behind the cache's back.

Soli takes the row with or without its query cache — **9.1x Rails' throughput uncached**, and
1.19x Kemal (192,564), ahead of Phoenix (72,263) and Express (70,143). What the render costs
once a query is in the request differs sharply by stack: **little for Soli** — its
uncached page reads 5% below its uncached JSON read, 229k against 241k req/s — nothing for Kemal (0.6%), whose ECR
page is compiled code, and nothing for Phoenix, whose page is slightly *faster* than its JSON
read, but **26% for Express** (94,755 → 70,143) and 45% for Django.

## Writes — create, update and delete, one row per request

Each of these measures one write per request against an isolated table, reset to exactly its
seeded state before every cell so no stack inherits a table another stack grew or emptied.
Update and delete address one row by primary key, drawn at random from the whole table in
every stack.

**Durability is matched.** SoliDB's writes go through RocksDB's default path — the WAL reaches
the operating system but is not `fsync`ed before the write returns. PostgreSQL's default
(`synchronous_commit=on`) flushes before commit returns, a stronger and much slower guarantee.
So PostgreSQL runs with `synchronous_commit=off`, the setting that matches what SoliDB
promises: survive a process crash, not a power cut. Neither column is "durable writes".

### Create — one INSERT per request

| Stack | req/s | p99 | CPU/req | vs Rails |
|---|---:|---:|---:|---:|
| **Soli** | 265,965 | 2.36 ms | 27 µs (41 incl. SoliDB) | 8.4x |
| Phoenix + Ecto + HEEx | 124,305 | 3.65 ms | 114 µs | 3.9x |
| Laravel Rust *(beta)* | 115,551 | 2.62 ms | 119 µs | 3.6x |
| Kemal + Jennifer + ECR | 97,679 | 5.15 ms | 27 µs | 3.1x |
| Express + EJS + Sequelize | 91,537 | 3.45 ms | 162 µs | 2.9x |
| AdonisJS + Lucid + Edge | 53,772 | 6.83 ms | 282 µs | 1.7x |
| Rails + Puma | 31,778 | 12.92 ms | 473 µs | 1.0x |
| FastAPI + SQLAlchemy + Jinja2 | 29,035 | 20.69 ms | 526 µs | 0.9x |
| Rails + Shuttlebay *(reference)* | 26,495 | 14.34 ms | 528 µs | 0.85x |
| Django + gunicorn | 19,957 | 22.19 ms | 459 µs | 0.6x |
| Laravel + Octane *(reference)* | 13,175 | 16.88 ms | 1,105 µs | 0.4x |
| Laravel + php-fpm | 6,372 | 33.06 ms | 2,260 µs | 0.2x |

Laravel's php-fpm cell returned **50 HTTP 500s out of 190,961 responses** (0.03%). Neither
php-fpm, nginx nor Laravel logged a cause; the figure is printed with the failures counted
rather than re-run until clean. The delete run on the same stack, later, returned none.

### Update — one row by primary key

| Stack | req/s | p99 | CPU/req | vs Rails |
|---|---:|---:|---:|---:|
| **Soli** | 191,551 | 3.00 ms | 27 µs (56 incl. SoliDB) | 5.1x |
| Phoenix + Ecto + HEEx | 123,792 | 3.57 ms | 114 µs | 3.3x |
| Kemal + Jennifer + ECR | 107,399 | 11.19 ms | 15 µs | 2.9x |
| Express + EJS + Sequelize | 85,882 | 3.83 ms | 173 µs | 2.3x |
| Laravel Rust *(beta)* | 72,114 | 32.30 ms | 106 µs | 1.9x |
| AdonisJS + Lucid + Edge | 58,444 | 6.36 ms | 259 µs | 1.6x |
| Rails + Puma | 37,502 | 12.29 ms | 394 µs | 1.0x |
| Rails + Shuttlebay *(reference)* | 30,633 | 25.01 ms | 429 µs | 0.99x |
| FastAPI + SQLAlchemy + Jinja2 | 27,576 | 20.27 ms | 555 µs | 0.7x |
| Django + gunicorn | 19,475 | 22.47 ms | 481 µs | 0.5x |
| Laravel + Octane *(reference)* | 13,616 | 16.54 ms | 1,049 µs | 0.4x |
| Laravel + php-fpm | 6,538 | 32.15 ms | 2,180 µs | 0.2x |

### Delete — one row by primary key, on a 20-million-row table

| Stack | req/s | p99 | CPU/req | vs Rails | rows removed |
|---|---:|---:|---:|---:|---:|
| **Soli** | 187,715 | 3.02 ms | 30 µs (62 incl. SoliDB) | 4.9x | 87% of requests |
| Laravel Rust *(beta)* | 86,485 | 26.59 ms | 103 µs | 2.2x | 94% of requests |
| Phoenix + Ecto + HEEx | 82,431 | 28.99 ms | 117 µs | 2.1x | 94% of requests |
| Express + EJS + Sequelize | 74,373 | 26.21 ms | 104 µs | 1.9x | 95% of requests |
| Kemal + Jennifer + ECR | 67,995 | 10.23 ms | 14 µs | 1.8x | 95% of requests |
| AdonisJS + Lucid + Edge | 51,683 | 16.50 ms | 274 µs | 1.3x | 96% of requests |
| Rails + Puma | 38,586 | 12.68 ms | 356 µs | 1.0x | 97% of requests |
| Rails + Shuttlebay *(reference)* | 32,999 | 14.81 ms | 412 µs | 0.95x | 98% of requests |
| FastAPI + SQLAlchemy + Jinja2 | 30,031 | 18.84 ms | 501 µs | 0.8x | 98% of requests |
| Django + gunicorn | 18,523 | 22.44 ms | 543 µs | 0.5x | 99% of requests |
| Laravel + Octane *(reference)* | 13,641 | 16.57 ms | 1,034 µs | 0.4x | 99% of requests |
| Laravel + php-fpm | 6,579 | 32.11 ms | 2,154 µs | 0.2x | 100% of requests |

**This row had to be re-measured, and why is the most useful thing on this page.** The first
sweep ran delete, as every earlier session had, against the 800,000-row table the create and
update rows use. Delete is the one operation that consumes its workload: a key already deleted
is a miss, and a miss is far cheaper than a delete. On this faster machine the fast stacks
exhausted that table within seconds. Express posted 144,612 req/s having actually removed a
row on **18%** of its requests, Phoenix 132,241 on 20% — together they had emptied most of the
table and spent the rest of the cell deleting nothing. Published, that row would have ranked
stacks by how quickly they ran out of work.

A key drawn at random from *N* rows reaches *N*·(1 − e^(−k/*N*)) distinct rows after *k*
requests. At the 4.3 million requests Express made in its first delete cell, 800,000 rows gives
an 18% hit rate, which is what it measured. On **20 million rows** the same formula gives 88%
for the 5.5 million requests Soli, the fastest, made in 30 s in September — exactly what it measured — and
every PostgreSQL stack stayed at 94% or above.
The table size is now a harness knob (`WPOOL`, read by every app at boot), and this row was
re-measured on all nine stacks with it (and on Kemal, when it joined); the create and update rows, whose every request does
real work at any table size, were not. The "rows removed" column is still measured, not
assumed, so the remaining few percent of misses stay visible.

**Soli leads all three write rows**, with Phoenix the nearest stack on every one: create
265,965 against 124,305 (8.4x Rails, 2.1x Phoenix), update 191,551 against 123,792 (5.1x Rails,
**1.55x Phoenix — the narrowest of its write leads**), and delete 187,715 against Phoenix's
82,431 (4.9x Rails). Soli's rows-removed figure is the lowest in the table (87%) precisely because it made the most requests, so compare real deletes per second instead — about **163,000 for Soli, 77,000 for Phoenix, 71,000 for Express and 65,000 for Kemal** — and the lead holds at 2.1x Phoenix.

**SoliDB 2.9.3 is where these rows gained.** On 2026-11-03, on SoliDB 2.4.0, Soli wrote
218,618 creates, 146,114 updates and 164,110 deletes per second; on 2.9.3 it writes 22%, 31%
and 14% more. Soli's own CPU per write did not move (26–30 µs in both passes); SoliDB's fell —
**14 µs per create against 27**, 30 per update against 45, 32 per delete against 38. The two
versions were not A/B'd on the write rows, and the Soli builds differ, so read that as where
the time went rather than as a controlled result. Against September's SoliDB 2.0.5 (258,295,
223,931 and 182,445), create and delete are now ahead and update is still 14% behind.
Per write, Soli's
own process spends 26–30 µs and SoliDB 14–32 µs more, against Phoenix's 114–117 µs in its
process alone; PostgreSQL's CPU is not counted for any of the eight PostgreSQL stacks, so
the comparison is, if anything, kind to them.

**Kemal, the fastest reader after Soli, writes slower than Phoenix** — 97,679 creates, 107,399
updates and 67,995 deletes per second — and its CPU column says why: 14–27 µs per write, the
least on the page. Kemal is not busy; it waits on PostgreSQL, through the same 80 connections
every PostgreSQL stack gets, with a p99 of 5–11 ms. Which part of the round trip it waits on —
the driver, Jennifer's statement handling or the server — was not profiled.

Every stack writes more slowly than it reads — Soli's create row is half its template row — because a write has to reach another process and a log, whichever framework issued it.

## Rails on Shuttlebay — the same app, a Rust front end

[Shuttlebay](https://github.com/seuros/shuttlebay) replaces Puma: **Mothership**, a Rust
process, accepts and parses HTTP and hands each request over a Unix socket to forked Ruby
workers that run the Rails app. It is printed as a reference row, like Octane for Laravel —
a deployment choice for the same application, not a different framework. The application,
the 16 workers × 5 threads and the PostgreSQL pool are the ones Puma runs; before the sweep,
the four read routes were checked to return byte-identical bodies from both servers.

Puma was re-measured in the same session, cell by cell beside Shuttlebay, and this table
compares the two from that session only:

| Row | Puma req/s | p99 | CPU/req | Shuttlebay req/s | p99 | CPU/req | Shuttlebay vs Puma |
|---|---:|---:|---:|---:|---:|---:|---:|
| JSON | 40,901 | 25.24 ms | 346 µs | 39,978 | **10.43 ms** | 363 µs | 0.98x |
| Template | 31,988 | 28.34 ms | 449 µs | 30,889 | **13.82 ms** | 471 µs | 0.97x |
| Database read | 30,160 | 14.22 ms | 506 µs | 28,007 | 13.31 ms | 517 µs | 0.93x |
| Database read + HTML | 24,601 | 17.39 ms | 627 µs | 23,443 | 16.35 ms | 624 µs | 0.95x |
| Create | 31,137 | 13.37 ms | 484 µs | 26,495 | 14.34 ms | 528 µs | 0.85x |
| Update | 30,936 | 31.20 ms | 410 µs | 30,633 | 25.01 ms | 429 µs | 0.99x |
| Delete | 34,581 | 16.43 ms | 398 µs | 32,999 | 14.81 ms | 412 µs | 0.95x |
| Memory, idle → under load | 197 → 1,335 MB | | | 172 → 1,120 MB | | | |

**Shuttlebay does not make Rails faster on this page; it makes it steadier.** Throughput is
1–15% below Puma's on every row, and CPU per request 0–9% higher — Mothership's hop is work
added to the request, not taken away. What it buys is the tail: on the two rows with no
database, the p99 is **less than half Puma's** (10.4 ms against 25.2 on JSON, 13.8 against 28.3
on the template), and it holds 215 MB less memory under load. Why the tail shortens was not
profiled.

What does not move is the cost of running the request in Ruby: 363–624 µs of CPU per request
on Shuttlebay, 346–627 on Puma. The server in front was never where Rails' time went. Against
this session's Puma, Soli's rows read 14.0x on JSON, 16.8x on the template, 9.9x on the cached
read, 11.3x on the cached page, and 8.5x, 6.2x and 5.4x on create, update and delete.

Puma's own rows were 2–6% below its September figures on the reads and create, and 18% and 10%
below on update and delete. Express's control put the box 2.3% *above* September, and Puma's
update cell spread by 10% between this session's two runs, so that is Puma's variance on
writes rather than a slower machine. The tables above keep Puma's September rows, which every
other stack was measured against; Shuttlebay's *vs Rails* figures are against this session's
Puma.

## Reference cells

The "what if you wrote it the other way" figures, measured in the same session with the same
protocol, so each is comparable to the matched row it sits beside.

| Cell | req/s | p99 | matched row |
|---|---:|---:|---:|
| Express `/db` on the raw `pg` driver, no Sequelize | 160,230 | 2.12 ms | 94,755 |
| Express `/db-template` on the raw driver | 101,485 | 3.00 ms | 70,143 |
| FastAPI `/json` through the default `jsonable_encoder` path | 53,740 | 7.76 ms | 176,502 |
| FastAPI `/db` through `jsonable_encoder` | 18,110 | 30.17 ms | 23,958 |
| FastAPI `/db`, 50 hydrated SQLAlchemy objects | 13,732 | 100.24 ms | 23,958 |
| Django `/db`, 50 hydrated model objects | 17,901 | 22.08 ms | 19,060 |
| Phoenix `/db`, 50 hydrated Ecto structs | 64,399 | 5.10 ms | 67,843 |

Two of these are worth reading as findings in their own right. **Sequelize costs Express 41% of
its database read** — the raw driver row is 1.7x the ORM row — which is why the ORM row is
the one published: every other stack here pays an ORM too. And **FastAPI's default return
path costs it 70% of its JSON row**: returning the list sends it through `jsonable_encoder`, a
serialisation framework nothing else here runs, so the matched row returns a `Response`
directly — a documented FastAPI idiom — and the default is printed here instead.

## WebSockets — echo and fan-out

`oha` speaks HTTP only, so these use a purpose-built client (`ws_bench.js`), run as **eight
sharded processes** on the client cores (8–15 and 24–31 — all eight free cores, because a
single Node process saturates long before either server). Both servers ran on the same 16
threads as their HTTP rows, from the same processes. The pass was bracketed by the HTTP
control at both ends.

Two stacks are measured here: Soli and Express, whose `ws` handlers live in the same
processes as their HTTP rows. Kemal has WebSocket support but was not measured here. Rails' ActionCable needs Redis and its own JSON subprotocol and
was not re-measured on this machine; Django (Channels) and Laravel (Reverb) would need a
*different server process* from the one serving their HTTP rows, so they are absent rather
than misrepresented.

> **Soli's WebSocket abuse limits were switched off for this section, and they would
> otherwise have decided it.** By default Soli refuses more than **64 sockets from one peer
> address** (`SOLI_WS_MAX_CONNECTIONS_PER_IP`) and closes any socket that sustains more than
> **100 frames per second** beyond a burst of 200 (`SOLI_WS_MAX_MESSAGES_PER_SEC`,
> `SOLI_WS_MESSAGE_BURST`). A benchmark client breaks both at once: every socket comes from
> 127.0.0.1, and an echo client sends as fast as it can. With the defaults, Soli held 64 of
> 1,000 connections and echoed **899 msg/s** — a measure of the limits, not of the server.
> Express enforces neither, so both Soli limits were set to `0` here. In production, behind a
> load balancer that forwards real client addresses, keep them.

### Echo — round trip, one message in flight per connection

| Stack | msg/s | p50 | p99 | connections |
|---|---:|---:|---:|---:|
| Express + ws | **1,159,846** | 0.81 ms | **1.70 ms** | 1,000 |
| **Soli** | 1,139,384 | **0.70 ms** | 3.69 ms | 1,000 |

**Express leads by 2%, and holds half Soli's p99; Soli has the lower median.** (The pass
before this one, on the previous build, read 1,171,628 against 1,137,966: the same order and
the same tail.) Until this
page's revision Soli echoed at 620,447 — Express was 1.9x ahead — and the profile of that
build showed why: about 70% of Soli's samples were on the I/O side of each round trip, the
handler itself about 30%. A handler's reply to its own socket spawned a tokio task per
message, took a lock over every connection in the registry to find that socket's sender again,
and woke the socket's writer task. The reply now goes straight into the socket's own queue,
which is what closed the gap (1.86x on the same box). What is left is the other hand-off —
Soli runs the handler on a worker thread, where Express's `ws` reads, runs and writes on one —
and it shows in the tail: a p99 twice Express's.

Neither number is limited by the client. In an earlier pass — whose closing control failed,
so its figures are not published — the eight shards on four cores instead of eight left Soli
unchanged (621,809) and held Express back (915,586); four client cores are not enough for
Express, eight are.

### Fan-out — one publisher, every connection in the room receives

| Stack | reached per publish | share of the room | deliveries/s |
|---|---:|---:|---:|
| **Soli**, 16 workers | **1,000 of 1,000** | 100% | 46,185 |
| Express + ws, 16 workers, no bus | 63 of 1,000 | **6%** | 2,918 |

The publisher is rate-limited (50 publishes/s), so a complete broadcast reads the same for
every stack — 1,000 connections × 50 × the test's duty cycle — and this row is about
completeness, not speed. **Soli's 16 workers are threads in one process**, so a broadcast
reaches every connection the server holds with nothing configured. Node's `cluster` gives each
worker its own sockets, so the obvious implementation reaches only the ~1/16th the publishing
worker accepted — and it does not error, it silently delivers to 6% of the room.

Measured in an earlier session on a different machine, and not repeated here: Express with a
Redis bus, Express on one worker, and Rails + ActionCable on Redis all reached 1,000 of 1,000
at the same ~45,000 deliveries/s as Soli. Equal throughput, unequal defaults: the naive Soli
implementation is right; the naive clustered-Node one is quietly wrong, and fixing it means
Redis and a hop per publish, or one worker.

### Connections

| Stack | 1,000 connections opened | connect rate | memory held |
|---|---:|---:|---:|
| **Soli** | 1,000 (0 failed) | 644/s cold, 9,009/s warm | 130 → 153 MB (~24 KB per socket) |
| Express + ws | 1,000 (0 failed) | 9,615/s | ~830 MB total, flat |

Once warm, both accept about 9,000–10,000 connections per second. **Soli's first burst of
connections after a start is more than ten times slower** (644/s in this pass, 875/s in the one
before), and a second burst on the same server ran at 9,009/s when it was measured, in the pass
before: a one-time warm-up cost on the WebSocket route, not a steady-state one — but a real one
for a server that has just restarted under load, and still to be fixed. Soli holds 1,000 idle
sockets in about 23 MB of additional memory; Express's 16 workers occupy about 830 MB before
the first socket opens.

> **This section found a bug, now fixed.** Twice, a capacity run hung with 995 of 1,000
> sockets open and one Soli thread at 100% CPU for as long as it lasted. A symbolized build
> under gdb put that thread in `accept4`: the soft open-files limit was 1,024, 1,000 WebSockets
> plus the workers' SoliDB pool sockets crossed it, and the accept loop retried `EMFILE` without
> pause forever. `soli serve` now raises its soft limit to the hard one at startup and backs off
> when `accept` runs out; the figures above are from that build.

## Memory

| Stack | Processes | Idle | Under load |
|---|---:|---:|---:|
| Laravel Rust *(beta)* | **1** (16 Tokio threads) | **24 MB** | **52 MB** |
| Kemal + Jennifer + ECR | 17 (16 processes + launcher) | 44 MB | 247 MB |
| Phoenix + Ecto + HEEx | **1** (16 BEAM schedulers) | 101 MB | 170 MB |
| Laravel + php-fpm | 17 (fpm + nginx) | 104 MB | 146 MB |
| **Soli** | 1 × 16 threads | 105 MB | 135 MB |
| Rails + Shuttlebay *(reference)* | 18 (Mothership + fork + CoW) | 172 MB | 1,120 MB |
| Rails + Puma | 17 (fork + CoW) | 221 MB | 1,157 MB |
| Laravel + Octane *(reference)* | 16 resident workers | 331 MB | 335 MB |
| Django + gunicorn | 17 (fork + CoW) | 624 MB | 704 MB |
| Express + EJS + Sequelize | 17 (fork + CoW) | 668 MB | 1,599 MB |
| AdonisJS + Lucid + Edge | 17 (fork + CoW) | 898 MB | 2,467 MB |
| FastAPI + SQLAlchemy + Jinja2 | 18 (**spawn**, no CoW) | 1,013 MB | 1,044 MB |

Laravel Rust's row comes from a cold restart in its 2026-12-01 session: a compiled binary with
no runtime of its own to load, it holds the least memory on the page, idle and under load.
Soli's row comes from a cold restart in the 2026-11-10 session, on 2.34.0 and SoliDB 2.9.3,
and Shuttlebay's from the same restart, which put Puma at 197 MB idle and 1,335 MB under load;
Kemal's from a cold restart right after the 2026-09-29 pass. Soli's idle figure was 112 MB on
the September build and 97 MB on the one before; what moves it between builds has not been
established. Figures are **PSS** (proportional set size) summed over the whole process group — the honest
measure for multi-process servers, because summing RSS counts every fork-shared page 17
times. Every stack was **restarted immediately before this table**, and the restart was
verified by process id; "under load" is read at the end of a 30 s run on the DB + HTML route.

**Laravel Rust is the smallest stack, at rest and under load** — one compiled Rust process,
24 → 52 MB — the shape of Soli's row (16 threads in one process) without an interpreter or a
VM to hold. Among the others, **Kemal is the smallest at rest** — 16 compiled Crystal processes
and their shell launcher in 44 MB — and grows the most in proportion under load, 5.6x to
247 MB. **Soli is the next smallest under load**, 105 → 135 MB: its 16 workers are threads in
one process, and it grows by 30 MB. Phoenix, one BEAM, grows by 69 MB; php-fpm
keeps almost nothing resident between requests because it rebuilds the framework for each
one. Rails more than quintuples under load (221 → 1,157 MB), Express more than doubles, and
AdonisJS reaches 2.5 GB. FastAPI is the row where the process model, not the libraries, is
the story: uvicorn's workers are **spawned**, so each of 16 imports FastAPI, Pydantic,
SQLAlchemy and Jinja2 into a fresh interpreter with nothing shared — Django carries a
comparable pile of Python and sits 389 MB lower because gunicorn forks and copy-on-write
shares the parent's modules.

> **Two measurement methods.** The native stacks are measured as PSS (Shuttlebay summed over Mothership's session). The two Laravel
> stacks run in containers whose processes belong to another user namespace, so
> `smaps_rollup` is unreadable and a PSS sum would silently skip them — they are measured from
> their **cgroup** (`podman stats`) instead. cgroup usage and PSS are not the same metric;
> read the Laravel rows against each other and only as indicative against the rest.

> **This table was taken twice, and the first one was wrong.** The session's own memory pass
> reported Soli at 151 MB. The harness restarts stacks before measuring memory, but it found
> Soli's process by the binary name `soli` — and the benchmark binary was named something
> else, so the old process survived, the new one lost the port, and the "idle" reading was a
> server that had been under load for hours. It is the same retained-heap trap this section
> warns about for Rails, caught by comparing process ids across the restart. The harness now
> kills every stack by the port it listens on, and the table above is from a verified cold
> restart.

## What these multiples do and don't mean

Trivial handlers measure fixed framework overhead, which is where the gaps are widest: 13x
Rails on JSON, and 16x on the template, where Soli's response cache is also at work. On routes
dominated by real database work the multiple compresses — 7.8x on the uncached read, 4.9–8.4x
on the writes — because the database, the transport to it and the ORM take over the request,
whatever framework issued it. The claim this page supports is: **Soli's framework overhead is
a small fraction of every other full-stack framework's here, it is matched only by Kemal — a
compiled micro-framework doing less per request — it leads every database row even with its
query cache off, Kemal included, and it leads every write row over Phoenix, the nearest
stack — by 2.1x on create and on real deletes, and 1.55x on update.** Changing Rails' server
does not change the picture: Shuttlebay trades a few percent of throughput for half the tail,
and the request still costs what Ruby costs.
Quote it that way — and quote the uncached database row, not the cached one, when the
question is databases.

Pick a stack on the row that looks like your app. The spreads that matter are rarely the
framework's: they are the data layer (Ecto at ~115 µs per write against SQLAlchemy at
~500–550), the template engine (Jinja2 adds ~130 µs over FastAPI's JSON row), the transport to
the database, and the tail under a bounded pool — FastAPI's p99 on every database row is
20–30 ms, where Soli's is 1–2.

## Reproducing

Everything above comes from the harness in `bench/frameworks/` — ten apps, one launcher, one
sweep (Kemal's is started by hand: `kemal/start-bench.sh`, then `STACKS=kemal`). The Rails app
is served twice: by Puma on 5096, and by Shuttlebay on 5106 (`STACKS=shuttlebay`, configured in
`rails/ship-manifest.toml`):

```bash
./seed.sh          # posts (50 rows) + wposts in PostgreSQL and SoliDB
./start.sh         # every stack, pinned to SERVER_CPUS when set
./session.sh       # control -> sweep -> references -> control -> restart -> memory
```

On a box other than the one a session was calibrated on, `lib.sh` holds the knobs:
`SERVER_CPUS` and `CLIENT_CPUS` pin the stacks and `oha`, `SDB_PORT` points at a dedicated
SoliDB, `WPOOL` sizes the write table (20,000,000 for the delete row above), and
`WORKLOADS`/`WRITES` narrow a sweep to the rows being re-measured. Laravel runs under Docker
Compose, or under rootless Podman with the `*.podman.yml` overlays.

Three checks before believing any result, including this one:

* **Verify status codes and payload bytes.** Load generators report a wall of 301s or 500s as
  100% "success", and two stacks returning different payloads are not running the same
  benchmark. This session's seed script produced a SoliDB read table without the `id` field the
  Soli app reads; every Soli `/db` response came back with `"id": null` in string-key order —
  2,377 bytes where every other stack sent 2,268 — and only the byte comparison caught it.
* **Bracket every sweep with a control run.** `control.sh` re-measures two known cells before
  *and after* and refuses a drift of more than 8%. Load average is a lagging indicator; a box
  can degrade mid-run and produce uniformly lower, plausible-looking numbers.
* **Make sure the workload survives the run.** A delete benchmark that empties its own table
  measures misses; a memory reading after a "restart" that did not happen measures retained
  heap. Both happened while this page was being built, and both looked like results.
