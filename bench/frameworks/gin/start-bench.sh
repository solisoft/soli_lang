#!/usr/bin/env bash
# Gin on port 5110: one process, GOMAXPROCS=16.
#
# Go runs its goroutines on as many threads as GOMAXPROCS says, by default one
# per CPU the process may use. It is set here so that the row keeps the
# 16-thread budget on a box where SERVER_CPUS pins nothing. The garbage
# collector keeps its default (GOGC=100).
#
# The binary is built once: `CGO_ENABLED=0 go build -trimpath -o bin/bench .`
set -u
cd "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
[ -x bin/bench ] || CGO_ENABLED=0 go build -trimpath -o bin/bench .
export PORT="${PORT:-5110}" GOMAXPROCS="${GOMAXPROCS:-16}"
exec ./bin/bench
