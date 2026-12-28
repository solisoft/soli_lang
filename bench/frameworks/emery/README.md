# Emery (Rust)

Axum 0.8 + SeaORM 2 + Askama 0.16, written in [Emery](https://emery-lang.org/) and
translated to Rust. Port **5111**.

Emery is a language with Ruby's syntax and Rust's semantics. A program becomes Rust
source, which `rustc` compiles, and it uses Rust's crates directly. So this row measures
**the crates**: Axum answers, SeaORM is the ORM, Askama renders the page. Emery ships no
web framework of its own. The same app written by hand in Rust would call the same crates;
the two were not compared.

**Emery is not released** (28 December 2026: "Out soon"). There is no compiler to
download. `src/main.rs` was produced from `main.ey` by the compiler that runs in the
browser on the language's home page, and is committed here so that the app builds with
Rust alone. That compiler is not in this repository. When Emery is released, translate
`main.ey` again and measure again.

* **One process, `TOKIO_WORKER_THREADS=16`**, the shape of Soli, Gin, Phoenix and Laravel
  Rust, not of the stacks that fork 16 workers.
* **80 connections** in one pool.
* **Reads project three columns** (`select_only().columns(…)`) into a struct, the type that
  `/json` serialises too. `/json` and `/db` are byte-identical to the other stacks (2,268
  bytes), and the page is the same 2,864 bytes as Gin's, Laravel's, Django's and Kemal's.
* **Askama compiles the templates** into the binary, as ECR does for Kemal.
* **Writes**: `Entity::insert`, and query-level `update_many` / `delete_many` on a key drawn
  from `1..=WPOOL`. SeaORM sends each as one statement, with no transaction around it.
* **Release build**: `opt-level = 3`, no LTO setting, no request log, no middleware.

**Not comparable feature for feature**, like Kemal and Gin: no sessions, CSRF protection
or security headers in the request path. It is not in the default `STACKS`:

```bash
cd emery && cargo build --release
cd .. && STACKS=emery ./start.sh && STACKS=emery ./sweep.sh
```
