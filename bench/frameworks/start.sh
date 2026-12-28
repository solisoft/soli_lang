#!/usr/bin/env bash
# Start all seven stacks from a clean slate. Each listens on its own port and
# every one of them gets the same 16-core budget.
#
#   soli 5080 | rails 5096 | express 5097 | laravel 5098 | django 5099
#   fastapi 5103 | phoenix 5104
#
# AdonisJS (5102) needs a build step, so it stays in adonis/start-bench.sh.
# Phoenix is 16 BEAM schedulers in one OS process rather than 16 workers — see
# phoenix/start-bench.sh for why that is the matched configuration.
# Kemal (5105) is published but launched by hand: start kemal/start-bench.sh and
# add it with STACKS=kemal.
# Octane (5100), Laravel Rust (5107), Cairo (5108, 5109), Gin (5110) and Emery (5111)
# start only when STACKS names them.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$HERE/lib.sh"
export PATH="$HOME/.local/share/gem/ruby/3.4.0/bin:$PATH"

# STACKS narrows the launch to some stacks, as it does for sweep.sh — a pass that
# re-measures two rows need not bring up nine runtimes. Unset, everything starts
# as before (shuttlebay only where the bundle provides `mothership`).
want() { [ -z "${STACKS:-}" ] || [[ " $STACKS " == *" $1 "* ]]; }
declare -A PORT=([soli]=5080 [rails]=5096 [express]=5097 [laravel]=5098 [octane]=5100
                 [django]=5099 [fastapi]=5103 [phoenix]=5104 [shuttlebay]=5106 [lrust]=5107
                 [cairo]=5108 [cairofib]=5109 [gin]=5110 [emery]=5111)

# Only ever kill the benchmark stacks — never a dev fleet sharing this box.
for p in $(pgrep -x soli 2>/dev/null); do
  c=$(tr '\0' ' ' < "/proc/$p/cmdline" 2>/dev/null)
  case "$c" in *"--port 5080"*|*"--port 5081"*) kill -9 "$p" 2>/dev/null;; esac
done
# 5103 (uvicorn) is killed by process group, not by cmdline: its workers are
# multiprocessing-spawn children whose cmdline says nothing about the app, so a
# pattern match would leave 16 orphaned workers holding the port.
# Soli is killed by port as well: the pgrep above matches a binary named exactly
# `soli`, so a SOLI_BIN called anything else survived every restart, the new
# server lost the bind, and "freshly restarted" readings came from the old one.
for port in 5080 5081 5096 5097 5103 5104 5106 5107 5110 5111; do
  lp=$(ss -ltnp 2>/dev/null | grep ":$port " | grep -oP 'pid=\K[0-9]+' | head -1)
  [ -n "$lp" ] && kill -9 -- -"$(ps -o pgid= -p "$lp" | tr -d ' ')" 2>/dev/null
done
for p in $(pgrep -f 'benchproj.wsgi' 2>/dev/null); do kill -9 "$p" 2>/dev/null; done
{ want laravel || want octane; } && ( cd "$HERE/laravel" && compose docker-compose.yml up -d >/dev/null 2>&1 & )
# The PHP app on a resident server: only when named, and always a new container,
# so that a memory reading after it is a cold one. Cairo's image must be built
# first (laravel/README.md).
named() { [[ " ${STACKS:-} " == *" $1 "* ]]; }
named octane && ( cd "$HERE/laravel" && compose docker-compose.octane.yml up -d --force-recreate octane >/tmp/bench-octane.log 2>&1 )
for c in cairo cairofib; do
  named "$c" && ( cd "$HERE/laravel" && compose docker-compose.cairo.yml up -d --force-recreate "$c" >"/tmp/bench-$c.log" 2>&1 )
done
sleep 3

# --strict-port: without it `soli serve` quietly takes the next free port when
# the requested one is busy, so a restart that failed to kill the old server
# left a new one listening on 5081..5086 and the harness measured the old one.
# SOLI_WS_WORKERS=0 keeps all 16 workers on HTTP; the realtime split would
# otherwise reserve one and the stacks would no longer be matched.
# SOLI_DB_DRIVER=1 routes the model layer over SoliDB's native MessagePack
# driver (needs a soli built with --features solidb-driver).
SOLI_BIN="${SOLI_BIN:-soli}"
want soli && ( cd "$HERE/soli"    && SOLI_WS_WORKERS=0 SOLI_DB_DRIVER=1 SOLIDB_HOST="http://localhost:$SDB_PORT" \
                        on_server_cpus setsid nohup "$SOLI_BIN" serve . --port 5080 --strict-port --workers 16 \
                          > /tmp/bench-soli.log 2>&1 </dev/null & )
# The reference instance for refs.sh: the same app with SoliDB's query-result
# cache on, whatever SOLI_DB_NO_QUERY_CACHE says for the published one.
if want soli && [ "${SOLI_CACHED_REF:-0}" = 1 ]; then
  ( cd "$HERE/soli" && SOLI_WS_WORKERS=0 SOLI_DB_DRIVER=1 SOLIDB_HOST="http://localhost:$SDB_PORT" \
                       SOLI_DB_NO_QUERY_CACHE=0 \
                       on_server_cpus setsid nohup "$SOLI_BIN" serve . --port 5081 --strict-port --workers 16 \
                         > /tmp/bench-soli-cached.log 2>&1 </dev/null & )
fi
want rails && ( cd "$HERE/rails"   && RAILS_ENV=production WEB_CONCURRENCY=16 \
                        SECRET_KEY_BASE="${SECRET_KEY_BASE:-$(head -c 64 /dev/urandom | base64 | tr -d '\n')}" \
                        on_server_cpus setsid nohup bundle exec puma -C config/puma.rb \
                          > /tmp/bench-rails.log 2>&1 </dev/null & )
# Rails + Shuttlebay, the reference row beside Puma (port 5106): Mothership
# reads rails/ship-manifest.toml and forks the same 16 workers x 5 threads.
# Started only where the bundle provides `mothership`, and left out of the
# health wait below, so a box without it still brings up the matched stacks.
if want shuttlebay && ( cd "$HERE/rails" && bundle exec mothership --help >/dev/null 2>&1 ); then
  ( cd "$HERE/rails" && SECRET_KEY_BASE="${SECRET_KEY_BASE:-$(head -c 64 /dev/urandom | base64 | tr -d '\n')}" \
                        on_server_cpus setsid nohup bundle exec mothership \
                          > /tmp/bench-shuttlebay.log 2>&1 </dev/null & )
fi
want express && ( cd "$HERE/express" && on_server_cpus setsid nohup node server.js > /tmp/bench-express.log 2>&1 </dev/null & )
want django && ( cd "$HERE/django"  && on_server_cpus setsid nohup python3 -m gunicorn --workers 16 --bind 127.0.0.1:5099 \
                          --access-logfile /dev/null benchproj.wsgi:application \
                          > /tmp/bench-django.log 2>&1 </dev/null & )
# The flags live in each stack's start-bench.sh so there is one copy of them.
want fastapi && ( on_server_cpus setsid nohup "$HERE/fastapi/start-bench.sh" > /tmp/bench-fastapi.log 2>&1 </dev/null & )
want phoenix && ( on_server_cpus setsid nohup "$HERE/phoenix/start-bench.sh" > /tmp/bench-phoenix.log 2>&1 </dev/null & )
# Laravel Rust needs its binary built first (laravel-rust/README.md), so it starts
# only when named: STACKS="lrust" (or "laravel octane lrust").
[[ " ${STACKS:-} " == *" lrust "* ]] && ( on_server_cpus setsid nohup "$HERE/laravel-rust/start-bench.sh" > /tmp/bench-lrust.log 2>&1 </dev/null & )

# Gin needs its binary built first (gin/README.md), so only when named as well.
named gin && ( on_server_cpus setsid nohup "$HERE/gin/start-bench.sh" > /tmp/bench-gin.log 2>&1 </dev/null & )
# So does Emery (emery/README.md).
named emery && ( on_server_cpus setsid nohup "$HERE/emery/start-bench.sh" > /tmp/bench-emery.log 2>&1 </dev/null & )

# Health: the seven matched stacks by default; with STACKS, exactly those named.
if [ -n "${STACKS:-}" ]; then
  WAIT=""; for n in $STACKS; do [ -n "${PORT[$n]:-}" ] && WAIT="$WAIT ${PORT[$n]}"; done
else
  WAIT="5080 5096 5097 5098 5099 5103 5104"
fi
for _ in $(seq 1 120); do
  ok=1
  for p in $WAIT; do
    curl -sf -o /dev/null "http://localhost:$p/db-template" 2>/dev/null || ok=0
  done
  [ "$ok" = 1 ] && break
  sleep 1
done
# Rootless Podman starts containers outside this process tree, so the affinity
# above does not reach php-fpm or nginx; set it on them directly.
pin_pattern 'php-fpm'
pin_pattern 'nginx'
pin_pattern 'frankenphp'
pin_pattern 'cairo serve|octane:cairo'
echo "up (${STACKS:-all seven}): ${ok:-0}"
[ "${ok:-0}" = 1 ] || echo "check /tmp/bench-*.log"
