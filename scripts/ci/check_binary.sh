#!/usr/bin/env bash
# Run the Soli specs (both engines) and the engine sweeps on a built binary:
#   scripts/ci/check_binary.sh target/x86_64-unknown-linux-gnu/dist/soli
# The `test` job runs them on a debug build; what is published is another
# compilation (profile-guided, fat LTO). Needs start_solidb.sh and start_solikv.sh.
set -euo pipefail
soli=$(realpath "${1:?usage: check_binary.sh <soli binary>}")
cd "$(dirname "$0")/../.."
logs=$(mktemp -d)
export SOLI_REQUIRE_DB=1 SOLI_KV_ALLOW_ADMIN=1
export SOLI_TEST_SOLIDB_HOST=${SOLI_TEST_SOLIDB_HOST:-http://127.0.0.1:16745}
export SOLIDB_USERNAME=${SOLIDB_USERNAME:-admin} SOLIDB_PASSWORD=${SOLIDB_PASSWORD:-admin}
export SOLIKV_RESP_HOST=127.0.0.1 SOLIKV_RESP_PORT=${SOLIKV_RESP_PORT:-6380}
# The specs of System start the soli they find there.
PATH=$(dirname "$soli"):$PATH

"$soli" --version
# A run cut short must not pass. Not the exact floor: some specs wait for tables
# of the SQL servers, which only the `test` job has.
enough() {
  local floor ran
  floor=$(awk -v kind="$1" '$1 == kind { print $2 }' tests/floors.txt)
  ran=$(sed -nE 's/^ *([0-9]+) tests?(,.*)?$/\1/p' "$2" | tail -1)
  echo "$1: ${ran:=0} tests ran (the test job's floor is $floor)"
  (( ran * 100 >= floor * 95 ))
}
"$soli" test --strict --no-coverage 2>&1 | tee "$logs/specs.log"
enough specs "$logs/specs.log"
"$soli" test --strict --no-coverage --engine vm --known-failures tests/vm-known-failures.txt 2>&1 | tee "$logs/specs-vm.log"
enough specs-vm "$logs/specs-vm.log"

export SOLI=$soli
bench/engine-parity/sweep.sh < bench/engine-parity/expressions.txt
bench/engine-parity/panicscan.sh < bench/engine-parity/hostile-inputs.txt
