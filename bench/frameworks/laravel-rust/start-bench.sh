#!/usr/bin/env bash
# Laravel Rust on port 5107: ONE process, 16 Tokio worker threads.
#
# Laravel Rust serves through Axum on a multi-threaded Tokio runtime, which
# `Application::run` builds with `Runtime::new()`. Tokio sizes that runtime from
# TOKIO_WORKER_THREADS (default: one thread per core), so 16 pins the match with
# every other stack's 16 workers — the shape of Soli's 16 worker threads and
# Phoenix's 16 schedulers, not of the forking stacks.
#
# One process holds one pool: DB_MAX_CONNECTIONS=80 is the 80 connections every
# stack gets (Puma's 16x5, Express's and FastAPI's 5 per worker, Ecto's 80).
#
# The binary is built once, in release mode (see README.md); LR_BIN points at it.
set -u
cd "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"   # resources/views is read from here

LR_BIN="${LR_BIN:-$HOME/bench-lr/bin/laravel-rust-bench}"
PGURL="${PGURL:-postgres://bench:bench@127.0.0.1:5433/bench}"

export APP_ENV=production APP_DEBUG=false
export APP_URL="${APP_URL:-http://localhost:${PORT:-5107}}"
# The web group's EncryptCookies/StartSession need a key; a fresh one per start,
# like the Rails stack's SECRET_KEY_BASE.
export APP_KEY="${APP_KEY:-base64:$(head -c 32 /dev/urandom | base64 | tr -d '\n')}"
export SERVER_HOST=127.0.0.1 SERVER_PORT="${PORT:-5107}"
export TOKIO_WORKER_THREADS="${WORKERS:-16}"
export DB_CONNECTION=postgres DATABASE_URL="$PGURL" DB_MAX_CONNECTIONS="${POOL_SIZE:-80}"
# The default level (info) writes a line per request; every other stack runs
# with its access log off.
export LOG_LEVEL="${LOG_LEVEL:-warn}"

# exec: start.sh stops a stack by killing the process group of whatever listens
# on its port, which is this one process.
exec "$LR_BIN"
