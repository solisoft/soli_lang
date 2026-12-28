#!/usr/bin/env bash
# Emery (Axum + SeaORM + Askama) on port 5111: one process, 16 Tokio threads.
#
# `@tokio::main` starts one worker thread per core; TOKIO_WORKER_THREADS keeps
# the row on the 16-thread budget on a box where SERVER_CPUS pins nothing.
#
# The binary is built once: `cargo build --release` (see README.md for how
# src/main.rs comes out of main.ey).
set -u
cd "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
[ -x target/release/emery-bench ] || cargo build --release
export PORT="${PORT:-5111}" TOKIO_WORKER_THREADS="${TOKIO_WORKER_THREADS:-16}"
exec ./target/release/emery-bench
