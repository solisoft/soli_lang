# Benchmarks

The same small app, written for twelve web stacks and run on one machine with 16 threads
each. The [page on the site](https://soli.solisoft.net/docs/getting-started/benchmarks) lets
you compare any two of them and shows their code.

## Requests per second

More is better.

| Stack | JSON | HTML | Database | Database + HTML | Create | Update | Delete |
|---|---:|---:|---:|---:|---:|---:|---:|
| Emery (Rust, unreleased) | 806,826 | 853,731 | 184,995 | 187,526 | 182,698 | 160,388 | 60,095 |
| Soli (with SoliDB) | 679,897 | 642,631 | 330,710 | 317,152 | 382,824 | 337,700 | 226,279 |
| Kemal (Crystal) | 566,686 | 513,106 | 193,750 | 192,564 | 97,679 | 107,399 | 67,995 |
| Gin (Go) | 475,822 | 79,219 | 127,672 | 53,834 | 276,384 | 245,649 | 85,819 |
| Express (Node.js) | 306,503 | 149,354 | 94,755 | 70,143 | 91,537 | 85,882 | 74,373 |
| Soli (query cache off) |  |  | 299,382 | 298,020 |  |  |  |
| Laravel Rust (Rust, beta) | 191,717 | 75,297 | 85,156 | 48,161 | 115,551 | 122,473 | 86,485 |
| FastAPI (Python) | 176,502 | 71,775 | 23,958 | 19,497 | 29,035 | 27,576 | 30,031 |
| Phoenix (Elixir) | 106,584 | 93,973 | 67,843 | 72,263 | 124,305 | 123,792 | 82,431 |
| AdonisJS (Node.js) | 67,484 | 65,695 | 44,781 | 42,707 | 53,772 | 58,444 | 51,683 |
| Rails (Ruby, Puma) | 43,369 | 32,909 | 30,841 | 25,024 | 31,778 | 37,502 | 38,586 |
| Rails on Shuttlebay | 39,978 | 30,889 | 28,007 | 23,443 | 26,495 | 30,633 | 32,999 |
| Laravel on Cairo with fibers | 27,396 | 23,085 | 22,752 | 19,689 | 22,342 | 20,747 | 23,460 |
| Django (Python) | 21,555 | 13,134 | 19,060 | 10,896 | 19,957 | 19,475 | 18,523 |
| Laravel on Cairo | 21,129 | 17,666 | 17,848 | 15,636 | 16,525 | 16,942 | 17,034 |
| Laravel on FrankenPHP | 14,422 | 12,474 | 11,701 | 11,088 | 12,386 | 11,715 | 12,608 |
| Laravel (PHP, php-fpm) | 7,816 | 7,243 | 6,229 | 5,881 | 6,160 | 6,230 | 6,324 |

### What each test does

* **JSON.** 50 objects, 2,268 bytes, no database. This is what each framework costs by itself. Emery’s figure is a minimum: its 16 threads were about 70% busy, and so was the load generator.
* **HTML.** A 50-row table in a layout, about 3 KB, no database. Soli’s figure comes from its response cache, which returns the finished page when the data has not changed. It does not apply to requests with a session. Every other stack renders the page each time.
* **Database.** 50 rows read by an ORM and returned as JSON, 2,268 bytes. Soli runs on SoliDB, the others on PostgreSQL. SoliDB remembers the result of a repeated query, so use the row with the query cache off to compare databases. Emery waits for PostgreSQL, whose cores were 99% busy.
* **Database + HTML.** 50 rows read by an ORM and rendered into a page, about 3 KB. With the query cache off, Soli runs the query every time but can still reuse the finished page, because the rows are the same.
* **Create.** One new row per request. On both databases, a write survives a crash of the process but not a power cut.
* **Update.** One random row per request, by primary key. Laravel on PHP and Rails on Shuttlebay updated a table of 20 million rows, which is harder on PostgreSQL. The others updated one of 800,000.
* **Delete.** One random row per request, by primary key, from a table of 20 million. Some requests ask for a row that is already gone. Counting only rows really removed, Soli deletes about 192,000 per second and Phoenix 77,000.

## Slowest 1% of requests

The p99, in milliseconds. Less is better.

| Stack | JSON | HTML | Database | Database + HTML | Create | Update | Delete |
|---|---:|---:|---:|---:|---:|---:|---:|
| Emery (Rust, unreleased) | 0.51 | 0.76 | 1.41 | 1.43 | 3.65 | 2.70 | 43.33 |
| Kemal (Crystal) | 1.20 | 1.33 | 1.21 | 1.28 | 5.15 | 11.19 | 10.23 |
| Express (Node.js) | 1.25 | 1.76 | 3.35 | 4.04 | 3.45 | 3.83 | 26.21 |
| Soli (query cache off) |  |  | 1.67 | 1.65 |  |  |  |
| Laravel Rust (Rust, beta) | 2.13 | 5.46 | 3.55 | 6.28 | 2.62 | 2.45 | 26.59 |
| FastAPI (Python) | 2.16 | 5.37 | 21.87 | 27.48 | 20.69 | 20.27 | 18.84 |
| Gin (Go) | 2.56 | 27.97 | 4.75 | 14.61 | 2.98 | 2.66 | 29.64 |
| Soli (with SoliDB) | 2.58 | 2.73 | 2.33 | 2.41 | 2.00 | 2.16 | 4.01 |
| Phoenix (Elixir) | 4.82 | 2.59 | 4.86 | 4.40 | 3.65 | 3.57 | 28.99 |
| AdonisJS (Node.js) | 5.87 | 5.42 | 7.91 | 8.22 | 6.83 | 6.36 | 16.50 |
| Rails on Shuttlebay | 10.43 | 13.82 | 13.31 | 16.35 | 14.34 | 25.01 | 14.81 |
| Laravel on Cairo with fibers | 11.15 | 13.03 | 12.78 | 14.42 | 12.82 | 51.64 | 14.32 |
| Laravel on Cairo | 15.24 | 18.32 | 13.34 | 14.89 | 15.72 | 20.12 | 15.43 |
| Laravel on FrankenPHP | 20.49 | 21.89 | 20.45 | 20.49 | 18.29 | 46.23 | 19.21 |
| Django (Python) | 22.26 | 16.15 | 21.73 | 19.72 | 22.19 | 22.47 | 22.44 |
| Rails (Ruby, Puma) | 24.28 | 27.29 | 13.36 | 15.92 | 12.92 | 12.29 | 12.68 |
| Laravel (PHP, php-fpm) | 26.56 | 28.48 | 33.64 | 35.59 | 34.14 | 33.78 | 33.28 |

## CPU per request

In microseconds, for the server's own processes. Less is better.

| Stack | JSON | HTML | Database | Database + HTML | Create | Update | Delete |
|---|---:|---:|---:|---:|---:|---:|---:|
| Emery (Rust, unreleased) | 14 | 12 | 60 | 57 | 27 | 26 | 25 |
| Soli (with SoliDB) | 20 | 21 | 39 | 41 | 30 | 34 | 49 |
| Kemal (Crystal) | 24 | 27 | 57 | 59 | 27 | 15 | 14 |
| Gin (Go) | 27 | 186 | 107 | 268 | 33 | 30 | 25 |
| Soli (query cache off) |  |  | 42 | 44 |  |  |  |
| Express (Node.js) | 47 | 101 | 156 | 214 | 162 | 173 | 104 |
| Laravel Rust (Rust, beta) | 75 | 203 | 167 | 305 | 119 | 112 | 103 |
| FastAPI (Python) | 85 | 218 | 640 | 791 | 526 | 555 | 501 |
| Phoenix (Elixir) | 140 | 162 | 220 | 208 | 114 | 114 | 117 |
| AdonisJS (Node.js) | 228 | 234 | 341 | 358 | 282 | 259 | 274 |
| Rails (Ruby, Puma) | 326 | 433 | 494 | 616 | 473 | 394 | 356 |
| Django (Python) | 327 | 1183 | 525 | 1390 | 459 | 481 | 543 |
| Rails on Shuttlebay | 363 | 471 | 517 | 624 | 528 | 429 | 412 |
| Laravel on Cairo with fibers | 560 | 668 | 674 | 784 | 689 | 638 | 636 |
| Laravel on Cairo | 744 | 890 | 848 | 973 | 906 | 804 | 842 |
| Laravel on FrankenPHP | 1070 | 1247 | 1262 | 1337 | 1176 | 1138 | 1130 |
| Laravel (PHP, php-fpm) | 1958 | 2120 | 2336 | 2486 | 2346 | 2254 | 2241 |

Databases are left out for every stack. With SoliDB's work included, Soli is at 48 (database), 50 (database + HTML), 46 (create), 53 (update), 78 (delete) µs.

## Memory

From a fresh start to the end of a 30-second run on the database page.

| Stack | Processes | At rest | Under load |
|---|---|---:|---:|
| Emery (Rust, unreleased) | 1 (16 Tokio threads) | 4 MB | 23 MB |
| Gin (Go) | 1 (GOMAXPROCS=16) | 22 MB | 51 MB |
| Laravel Rust (Rust, beta) | 1 (16 Tokio threads) | 24 MB | 52 MB |
| Phoenix (Elixir) | 1 (16 BEAM schedulers) | 101 MB | 170 MB |
| Laravel (PHP, php-fpm) | 17 (fpm + nginx) | 189 MB | 194 MB |
| Kemal (Crystal) | 17 (16 processes + launcher) | 44 MB | 247 MB |
| Soli (with SoliDB) | 1 × 16 threads | 92 MB | 345 MB |
| Laravel on Cairo with fibers | 1 (16 threads) | 503 MB | 602 MB |
| Laravel on FrankenPHP | 16 resident workers | 334 MB | 679 MB |
| Django (Python) | 17 (fork + CoW) | 624 MB | 704 MB |
| Laravel on Cairo | 1 (16 threads) | 459 MB | 928 MB |
| FastAPI (Python) | 18 (spawn, no CoW) | 1,013 MB | 1,044 MB |
| Rails on Shuttlebay | 18 (Mothership + fork + CoW) | 172 MB | 1,120 MB |
| Rails (Ruby, Puma) | 17 (fork + CoW) | 221 MB | 1,157 MB |
| Express (Node.js) | 17 (fork + CoW) | 668 MB | 1,599 MB |
| AdonisJS (Node.js) | 17 (fork + CoW) | 898 MB | 2,467 MB |

The four rows for Laravel on PHP run in containers and are measured by another method, so compare them with each other first. The test app also keeps every session in memory, which adds about 750 bytes per request to FrankenPHP and Cairo.

## WebSockets

Only Soli and Express were measured, each on the same 16 threads. Express echoes 7% more messages with less than half the p99. Soli’s broadcasts reach every connection without Redis, because its workers share one process.

|  | Soli | Express + ws |
| --- | --- | --- |
| Messages echoed per second, 1,000 connections | 1,054,035 | 1,123,063 |
| Echo time, median and slowest 1% | 0.69 and 3.98 ms | 0.84 and 1.73 ms |
| Connections reached by one broadcast | 1,000 of 1,000 | 65 of 1,000 |
| Connections opened per second | 7,352 after a start, 8,929 once warm | 8,892 after a start, 10,246 once warm |
| Memory with 1,000 idle connections | 123 MB, 37 MB of it for the connections | about 708 MB |

## How it was measured

One route at a time, 200 connections, 30 seconds. The server, the load generator and the databases each had their own cores, and nothing crossed a real network. A real app is slower than this on every stack.

### The machine

|  |  |
| --- | --- |
| Processor | AMD Ryzen 9 9950X, 16 cores and 32 threads |
| Memory and storage | 128 GB DDR5-5600, two Samsung PM9A3 NVMe drives in RAID 1 |
| System | Rocky Linux 10.2, kernel 6.12, no virtualization |
| Cores for the stack | 0 to 7, which is 16 threads |
| Cores for the load generator | 8 to 11, running `oha` 1.16. Giving it eight cores changed no result. |
| Cores for the databases | 12 to 15, running PostgreSQL 18.6 and SoliDB 3.11.3 |

### Checks on every run

* All stacks return the same bytes for the JSON and database tests, and the same 50 rows in the pages.
* The status of every response is counted, and the write table is reset before each run and counted after it.
* Each run starts with an 8-second warm-up at 100 connections.
* Two known results are measured again before and after each session. If either moved by more than 8%, the session is thrown away.
* The same request is sent over and over, so every cache is warm.

### When each stack was measured

| Date | Stacks | Largest drift of the machine |
| --- | --- | --- |
| 28 September 2026 | Express, FastAPI, Phoenix, AdonisJS, Rails, Django | 5.2% |
| 29 September 2026 | Kemal | 4.7% |
| 10 November 2026 | Rails on Shuttlebay | 2.3% |
| 1 December 2026 | Laravel Rust | 5.7% |
| 24 December 2026 | Laravel on php-fpm, FrankenPHP and Cairo | 2.3% |
| 24 December 2026 | Gin | 4.1% |
| 24 December 2026 | Updates on Gin and Laravel Rust | 3.0% |
| 28 December 2026 | Soli, Emery, WebSockets | 2.3% |

Treat a gap of a few percent between stacks from different dates as a tie.
The figures of Soli and Emery are the mean of two runs, at most 4.3% apart. Emery’s deletes are the median of four, which went from 57,673 to 76,966 requests per second. The WebSocket figures are the mean of three runs, at most 0.7% apart for the messages echoed.
Gin’s figures are the middle one of three runs, except for updates. Its first run was slower on three tests: 16% on JSON, 7% on HTML and 40% on deletes.
The update figures of Gin and Laravel Rust are the mean of two runs, at most 1.2% apart, on 800,000 rows. On 20 million rows, they were 70,505 and 72,114 requests per second.

### Caches and databases

* **Response cache.** Soli keeps a finished page and returns it when the same template gets the same data. It is always on, and is skipped for a request with a session or a layout with `csrf_meta_tag()`.
* **Query cache.** SoliDB replays the result of a repeated read. PostgreSQL runs the query again each time. `SOLI_DB_NO_QUERY_CACHE=1` turns it off.
* **A crowded database.** In November, with Soli 2.34.0, 20 million other documents in the same SoliDB took the uncached read from 241,081 to 197,444 requests per second. PostgreSQL kept its large table beside the small one in every run.
* **Writes.** PostgreSQL runs with `synchronous_commit=off`, which matches what SoliDB guarantees by default.
* **CPU.** The figure covers the server’s processes, not the database.

### Soli’s settings

```bash
SOLI_WS_WORKERS=0 SOLI_DB_DRIVER=1 soli serve . --port 5080 --workers 16
```

16 workers, none of them set aside for WebSockets, and SoliDB’s native driver, which is now the default. Everything else is as shipped. Soli’s slowest 1% was shorter in November, with version 2.34.0: 0.87 ms on JSON. Since 3.10 each worker has a network thread, which answers more requests and makes the slowest ones wait longer. With [`SOLI_NET_RUNTIMES=8`](configuration.md#fewer-network-threads), version 3.11.2 answered as many JSON requests with a p99 of 0.9 ms, but the shortest answers lost about 40% of their throughput. For the WebSocket tests, `SOLI_WS_MAX_CONNECTIONS_PER_IP` and `SOLI_WS_MAX_MESSAGES_PER_SEC` were set to 0, because the load comes from one address. Keep both limits in production.

### Other ways to write the same handler

| Handler | Requests per second | The version in the chart |
| --- | --- | --- |
| Express, database read with the plain `pg` driver | 160,230 | 94,755 |
| Express, database page with the plain `pg` driver | 101,485 | 70,143 |
| FastAPI, JSON through its default encoder | 53,740 | 176,502 |
| FastAPI, database read through its default encoder | 18,110 | 23,958 |
| FastAPI, database read as SQLAlchemy objects | 13,732 | 23,958 |
| Django, database read as model objects | 17,901 | 19,060 |
| Phoenix, database read as Ecto structs | 64,399 | 67,843 |

### Rails on Puma and on Shuttlebay, same day

| Test | Puma | p99 | Shuttlebay | p99 |
| --- | --- | --- | --- | --- |
| JSON | 40,901 | 25.24 ms | 39,978 | 10.43 ms |
| HTML | 31,988 | 28.34 ms | 30,889 | 13.82 ms |
| Database | 30,160 | 14.22 ms | 28,007 | 13.31 ms |
| Database + HTML | 24,601 | 17.39 ms | 23,443 | 16.35 ms |
| Create | 31,137 | 13.37 ms | 26,495 | 14.34 ms |
| Update | 30,936 | 31.20 ms | 30,633 | 25.01 ms |
| Delete | 34,581 | 16.43 ms | 32,999 | 14.81 ms |

### Laravel with and without PHP’s JIT

| Server | JSON, off | JSON, on | Database + HTML, off | Database + HTML, on |
| --- | --- | --- | --- | --- |
| FrankenPHP | 14,422 | 15,731 | 11,088 | 11,966 |
| Cairo | 18,347 | 21,129 | 13,972 | 15,636 |
| Cairo with fibers | 25,166 | 27,396 | 18,147 | 19,689 |

Requests per second. The charts use each server as it is shipped: Cairo with the JIT, FrankenPHP without.

### Memory

Every stack was restarted just before the reading. The figure is the proportional set size summed over all its processes, which counts shared pages once. Containers do not expose it, so the Laravel stacks use the memory of their control group.

## How each stack ran

* **Soli (with SoliDB).** Soli 3.11.3, one process with 16 worker threads, on SoliDB 3.11.3. The query cache and the response cache are on, as they are by default.
* **Soli (query cache off).** The same server with SoliDB’s query cache turned off, so every request runs its query. Compare this row with the PostgreSQL stacks.
* **Kemal (Crystal).** Kemal 1.14.0 on Crystal 1.21.1, 16 single-threaded processes, Jennifer 0.13.0 and ECR views. It has no sessions, CSRF protection or security headers in the request path.
* **Emery (Rust, unreleased).** Emery is a language that is translated to Rust. The app uses Axum 0.8, SeaORM 2.0 and Askama 0.16 on Rust 1.98.1, one process on 16 threads: these libraries do the work, and the figures are theirs. It has no sessions, CSRF protection or security headers in the request path. Emery is not released yet. The code was translated by the compiler that runs on its home page, so this row has to be measured again when the language is out.
* **Express (Node.js).** Express 5.2.1 on Node 26.10, 16 cluster workers, with Sequelize 6.37.8 and EJS 6.0. Express ships neither an ORM nor views.
* **Laravel Rust (Rust, beta).** Laravel Rust 0.1.2, a public beta, on Rust 1.100.0. One process with 16 Tokio threads and MiniJinja views, with its usual web middleware minus CSRF.
* **Gin (Go).** Gin 1.12 on Go 1.27.5, one process on 16 threads, with GORM 1.31 and Go’s own html/template. It has no sessions, CSRF protection or security headers in the request path. GORM’s default transaction around each write is off, as Express, Laravel and Django send none; with it, Gin creates 161,859 rows per second.
* **FastAPI (Python).** FastAPI 0.141.1 on Python 3.14.7, 16 uvicorn workers, with SQLAlchemy 2.1.1, asyncpg and Jinja2. Handlers return a Response directly, which is faster than FastAPI’s default.
* **Phoenix (Elixir).** Phoenix 1.8.15 on Elixir 1.20.4 and OTP 29, one process with 16 schedulers, Bandit, Ecto 3.14 and HEEx.
* **AdonisJS (Node.js).** AdonisJS 7.5.2 on Node 26.10, 16 cluster workers, with Lucid 22.4 and Edge 6.5.
* **Rails (Ruby, Puma).** Rails 8.1.4 on Ruby 4.0.7, Puma 8.0.2 with 16 workers of 5 threads, ActiveRecord and ERB.
* **Django (Python).** Django 6.1.1 on Python 3.14.7, 16 gunicorn workers, the Django ORM and templates, persistent connections.
* **Laravel (PHP, php-fpm).** Laravel 13.33 on PHP 8.5.14, 16 php-fpm workers behind nginx, OPcache on, Eloquent and Blade.
* **Rails on Shuttlebay.** The same Rails app behind Shuttlebay 0.2.0, a front end written in Rust, with 16 Ruby workers of 5 threads. Shuttlebay was measured in November beside its own Puma run. There it was 1 to 15% slower than Puma, with less than half the p99 on JSON and HTML. The Rails row here is from September.
* **Laravel on FrankenPHP.** The same Laravel app on Octane 2.28 and FrankenPHP 1.14.3, 16 workers that stay loaded between requests.
* **Laravel on Cairo.** The same Laravel app on Octane 2.28 and Cairo 0.20, a PHP server written in Rust, with 16 threads handling one request each. Cairo turns PHP’s JIT compiler on by itself; FrankenPHP and php-fpm run as shipped, without it. With the same setting on both, Cairo stays ahead (see How it was measured).
* **Laravel on Cairo with fibers.** The same Laravel app on Octane 2.28 and Cairo 0.20, with 16 threads handling up to five requests each. Cairo turns PHP’s JIT compiler on by itself; FrankenPHP and php-fpm run as shipped, without it. With the same setting on both, Cairo stays ahead (see How it was measured).

## Run it yourself

The apps and scripts are in [bench/frameworks](https://github.com/solisoft/soli_lang/tree/main/bench/frameworks), and the figures on this page are in [one JSON file](https://soli.solisoft.net/data/benchmarks.json).

```bash
./seed.sh      # fills PostgreSQL and SoliDB
./start.sh     # starts every stack on its own cores
./session.sh   # control, tests, control, restart, memory
```

Before trusting a result, check that every response is a 200 with the expected bytes, that the control runs before and after agree, and that a delete test still has rows left to delete.
