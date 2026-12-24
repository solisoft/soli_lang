# Laravel benchmark app

The Laravel column of `www/docs/benchmarks.md`, serving the same matched
workloads as the Soli, Rails and Express apps.

Laravel runs in Docker because this box has no `php-fpm` and no `pgsql` PHP
extension; the container supplies both. It uses **host networking**, so it pays
no NAT overhead the native stacks avoid and reaches the same PostgreSQL on
`127.0.0.1:5433` that Rails and Express use.

## Shape

* **php-fpm 8.4, `pm = static`, `pm.max_children = 16`** — 16 workers, matching
  every other stack.
* **nginx** on port **5098**.
* **OPcache** with `validate_timestamps=0`, and `config:cache` / `route:cache` /
  `view:cache` — production settings, so the framework is not measured
  unoptimised.
* **Eloquent + Blade**, the ORM and template engine a Laravel app actually uses.
* **Persistent PDO connections.** php-fpm holds no connection pool, so without
  them every request pays a fresh PostgreSQL connect — worth ~8ms on loopback,
  and it cost this app two thirds of its database throughput (1,498 -> 4,286
  req/s). They are the php-fpm equivalent of the pool the other three hold.

## Octane

The php-fpm stack above is the default deployment. `docker-compose.octane.yml`
runs the **same application** on Octane 2.28 / FrankenPHP 1.14 with 16 resident
workers, on port **5100**, and it is published as a labelled reference row
rather than as "Laravel" — it roughly doubles every result, so presenting it as
the headline would flatter Laravel the way the raw `pg` driver once flattered
Express.

```bash
docker compose -f docker-compose.octane.yml up -d --build
```

Measured: 1.8x to 2.1x php-fpm across all seven workloads, and **43 MB** resident
against php-fpm's 55 MB idle / 70 MB loaded — 16 warm workers cost less than
rebuilding the framework per request.

Three things it needed, all in the compose file and worth knowing if you rebuild
it: the `pcntl` extension (Octane's signal handling), an explicit `--admin-port`,
and the app mounted at the **same path** as the php-fpm stack, because compiled
Blade views embed absolute paths and a different mount point makes every view
lookup fail. Its runtime state file is moved off the host-owned bind mount.

## Cairo

`docker-compose.cairo.yml` runs the same application on
[Cairo](https://github.com/cairophp/cairo) 0.20, a PHP application server in Go,
through its Octane driver (`cairophp/laravel-octane`). Two services, both reference
rows:

* **`cairo`**, port **5108**: 16 PHP threads, one request at a time in each — the shape
  of FrankenPHP's 16 workers.
* **`cairofib`**, port **5109**: five requests at once in each thread, each in a fiber
  with its own copy of the app's state, so 80 database connections.

```bash
docker compose -f docker-compose.cairo.yml build cairo
STACKS="laravel octane cairo cairofib" ../start.sh
```

What differs from the FrankenPHP row, apart from the server:

* **The JIT.** Cairo turns PHP's JIT on by itself (`opcache.jit=1054`, from 0.20);
  PHP's own default, which php-fpm and FrankenPHP keep, is off. `OCTANE_JIT=on` and
  `CAIRO_JIT=off` before `start.sh` cross the two, with the ini files in `jit/`.
* **Persistent PDO connections are off** (`cairo.Dockerfile` edits `config/database.php`).
  Cairo pools connections itself, and a persistent one would be shared by the requests
  in flight on a thread.
* **The app is in the image**, not mounted: the driver is two more Composer packages,
  which the other two PHP rows must not load. `cairo.Dockerfile` adds them on top of
  `composer.lock`, which keeps every other version.

The driver asks Composer for Octane `^2.5` but calls `Worker::operationReleased()`, which
2.20 does not have: every thread died at its first request. Octane is at 2.28 for that
reason, for the FrankenPHP row too.

## Running

```bash
docker compose build
docker compose up -d
curl -s localhost:5098/db | head -c 80
```

The app expects the `posts` (50 rows) and `wposts` (800,000 rows) tables the
shared harness seeds. First-time setup needs the vendor tree:

```bash
docker run --rm -v "$PWD/app":/app -w /app --user "$(id -u):$(id -g)" \
  -e COMPOSER_HOME=/tmp/composer composer:latest install --no-interaction
cp app/.env.example app/.env   # then set DB_* to the bench database
```

## Endpoints

| Route | Workload |
|---|---|
| `GET /json` | 50 in-memory objects as JSON |
| `GET /template` | the same 50 rows through Blade |
| `GET /db` | 50 rows projected in the database, as JSON |
| `GET /db-template` | the same read, rendered as HTML |
| `GET /db-hydrated` | reference: the canonical Eloquent form that instantiates 50 models |
| `POST/PATCH/DELETE /w` | one create / update / delete per request |
