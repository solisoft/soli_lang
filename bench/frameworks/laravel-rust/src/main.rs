//! Laravel Rust + its model layer + MiniJinja + PostgreSQL — the seven matched
//! workloads, on port 5107.
//!
//! Everything a Laravel Rust app configures from the environment is configured
//! from the environment, in `start-bench.sh`: the bind address (`SERVER_HOST`,
//! `SERVER_PORT`), the pool (`DATABASE_URL`, `DB_MAX_CONNECTIONS`), production
//! mode (`APP_ENV`, `APP_DEBUG`) and the 16 Tokio worker threads
//! (`TOKIO_WORKER_THREADS`, read by the runtime that `Application::run` builds).
//! `main` is the stock one.

use std::process::ExitCode;

use laravel::Application;
use laravel::http::middleware::PreventRequestForgery;

mod controllers;
mod models;
mod routes;

fn main() -> ExitCode {
    Application::configure()
        .with_routing(|routing, _| {
            routing.web(routes::web::routes);
        })
        .with_middleware(|middleware, _| {
            // The load generator carries no session or CSRF token; the write
            // routes are a benchmark fixture, not a form endpoint. Only forgery
            // protection is dropped — the rest of the default `web` group
            // (EncryptCookies, StartSession) stays, as in the PHP Laravel app.
            middleware.remove::<PreventRequestForgery>();
        })
        .with_views(|views, _| {
            // MiniJinja, like Jinja2, strips a template's single trailing
            // newline; FastAPI's app keeps it for the same reason. Without it the
            // page is one byte shorter than Laravel's, Django's and FastAPI's.
            views.minijinja(|environment| environment.set_keep_trailing_newline(true));
        })
        .run()
}
