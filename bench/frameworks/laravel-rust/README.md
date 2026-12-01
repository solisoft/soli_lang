# Laravel Rust benchmark app

The Laravel Rust column: the same seven matched workloads as every other stack, on
port **5107**.

Laravel Rust is Laravel's official Rust framework (public beta, 2026-12-01), built on
Axum and Tokio. This app uses crate `laravel-rust` **0.1.2** (library `laravel`) with
its default features (MiniJinja views, Inertia) plus `database-postgres` (SQLx 0.9).
`Cargo.lock` pins the rest: Tokio 1.54, Axum 0.8, MiniJinja 2.24. Built with Rust
1.100.0, `--release` (Cargo's default release profile, nothing tuned).

The project carries its own empty `[workspace]` table, so it is not a member of the
Soli repository's Cargo workspace.

## Shape

* **One process, 16 Tokio worker threads.** `main` is the stock
  `Application::configure()…run()`. `run` builds its runtime with
  `tokio::runtime::Runtime::new()` (`laravel-rust` `src/foundation/console.rs`),
  a multi-threaded runtime that Tokio sizes from `TOKIO_WORKER_THREADS`;
  `start-bench.sh` sets it to 16. The same shape as Soli's 16 worker threads and
  Phoenix's 16 schedulers, not the forking stacks'.
* **Bind address from the environment**: `SERVER_HOST=127.0.0.1`,
  `SERVER_PORT=5107` (the framework's `server` config section).
* **One pool of 80 connections**: `DATABASE_URL` (from `PGURL`) and
  `DB_MAX_CONNECTIONS=80` configure the default connection's pool, the budget every
  stack gets.
* **Production mode**: `APP_ENV=production`, `APP_DEBUG=false`.
  `LOG_LEVEL=warn`, because the default `info` writes one line per request and every
  other stack runs with its access log off.
* **Routes in the `web` group**, with `PreventRequestForgery` removed and nothing
  else: the load generator carries no CSRF token. `EncryptCookies` and
  `StartSession` (cookie driver) stay, as in the PHP Laravel app, so each response
  carries an encrypted `laravel_session` cookie, which needs an `APP_KEY`.
  `start-bench.sh` makes a fresh one per start. `SecurityHeaders` and `TrustHosts`
  stay too: `APP_URL=http://localhost:5107`, so a request must name the host
  `localhost` (as `oha` and the harness do); `127.0.0.1` gets a 400.

## The workloads

| Route | Form |
|---|---|
| `GET /json` | 50 rows built in the handler, `Json(rows)` |
| `GET /template` | the same rows through MiniJinja: `view("posts.list", data! { title, items })` |
| `GET /db` | `db::table("posts").select(["id", "title", "views"]).get()` into a `FromRow` struct, as JSON |
| `GET /db-template` | the same read through the template |
| `GET /db-hydrated` | reference: `Post::query().get()`, 50 `#[model]` structs |
| `POST /w` | `Wpost::create().title("Post title 0").views(7)` (`INSERT … RETURNING *`), 201 |
| `PATCH /w` | `Wpost::query().filter(Wpost::id.eq(key)).update().views(42)`, 200 |
| `DELETE /w` | `Wpost::query().filter(Wpost::id.eq(key)).delete()`, 200 |

Write keys are drawn uniformly from `1..=WPOOL` (default 800,000, read once at boot).
Update and delete are query-level, one statement each, like Django's
`filter().update()` and Eloquent's `where()->update()`.

`/json` and `/db` are the suite's 2,268 bytes; the two pages are the 2,864 bytes that
Laravel, Django, FastAPI and Kemal render. The views use a layout
(`resources/views/layouts/app.html`, `{% extends "layouts.app" %}`), as the Blade
app does.

## Deviations from a stock app, and why

1. **The read rows use the query builder, not the model.** The suite measures every
   stack's projection that does not build models (Rails and Soli `pluck`, Eloquent
   `toBase()`, Django `.values()`, Sequelize `raw: true`). A Laravel Rust model query
   has no `select` ("a model needs every column") and no `toBase()`, so the
   projection is `db::table("posts").select([...])` mapped into a `#[derive(FromRow)]`
   struct: the framework's own query builder, on the model's table. The model form is
   served at `/db-hydrated` as a reference. Both return the same bytes. Laravel Rust
   models are plain structs, so the gap between the two should be small; measure it
   rather than assume it.
2. **`keep_trailing_newline`** is set on the MiniJinja environment through the
   documented `with_views(|views, _| views.minijinja(...))` hook. MiniJinja, like
   Jinja2, drops a template's last newline, which would make the page one byte
   shorter than the others. FastAPI's app sets the same option for the same reason.
3. **No `.env` file and no `config/` overrides**: everything is set by environment
   variables in `start-bench.sh`, which the framework reads in place of `.env`.

There is no custom `#[tokio::main]`, no custom server, and no hand-written SQL.

## Building and running

Build once, in release mode (`LR_BIN` points at the binary):

```bash
cargo build --release
mkdir -p ~/bench-lr/bin && cp target/release/laravel-rust-bench ~/bench-lr/bin/
```

```bash
./start-bench.sh                                    # 5107, 16 threads, pool of 80
LR_BIN=target/release/laravel-rust-bench ./start-bench.sh
PORT=5207 WORKERS=4 POOL_SIZE=20 ./start-bench.sh   # diagnostics only
```

`start-bench.sh` `cd`s into this directory, because the views are read from
`resources/views` relative to the working directory, then `exec`s the binary, so the
process `start.sh` finds listening on 5107 is the whole stack.
