# Gin (Go)

Gin 1.12 + GORM 1.31 (on pgx 5.13) + `html/template`, on Go 1.27.5. Port **5110**.

Gin is a router with middleware: it ships no ORM, and its views are Go's own
`html/template`. GORM is added the way Sequelize is added to Express, and the
column is named after both.

* **One process, `GOMAXPROCS=16`**, the shape of Soli, Phoenix and Laravel Rust,
  not of the stacks that fork 16 workers. `GOGC` keeps its default.
* **80 connections** in one pool.
* **Reads project three columns** (`Select("id", "title", "views")`). GORM has no
  form that skips the struct: rows are scanned into `[]Post`, and the same type is
  what `/json` serialises. `/json` and `/db` are byte-identical to the other stacks
  (2,268 bytes), and the page is the same 2,864 bytes as Laravel's, Django's and
  Kemal's.
* **Writes**: `Create`, and query-level `Update` / `Delete` on a key drawn from
  `1..WPOOL`. `SkipDefaultTransaction` is on: GORM otherwise wraps each write in
  `BEGIN`/`COMMIT`, which Express, Laravel and Django do not. `GORM_TX=1` measures
  GORM's default.
* **Release mode, no request log**, and `gin.Recovery()` as the only middleware.

**Not comparable feature for feature**, like Kemal: no sessions, CSRF protection or
security headers in the request path. It is not in the default `STACKS`:

```bash
cd gin && CGO_ENABLED=0 go build -trimpath -o bin/bench .
cd .. && STACKS=gin ./start.sh && STACKS=gin ./sweep.sh
```
