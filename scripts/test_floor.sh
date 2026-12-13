#!/usr/bin/env bash
# Fail when a test run executed fewer tests than its floor in tests/floors.txt.
#   scripts/test_floor.sh rust /tmp/rust-tests.log     # `cargo test` output
#   scripts/test_floor.sh specs /tmp/specs.log         # `soli test` output
set -euo pipefail
kind=${1:?usage: test_floor.sh <rust|specs|specs-vm|restricted|www> <log>}
log=${2:?usage: test_floor.sh <rust|specs|specs-vm|restricted|www> <log>}
here=$(cd "$(dirname "$0")/.." && pwd)
floor=$(awk -v kind="$kind" '$1 == kind { print $2 }' "$here/tests/floors.txt")
[[ -n $floor ]] || { echo "tests/floors.txt has no floor for $kind" >&2; exit 2; }
case $kind in
  rust) ran=$(awk '/^test result: / { total += $4 } END { print total + 0 }' "$log") ;;
  # The summary line: `  4993 tests, 131 pending` (or without the second half).
  *) ran=$(sed -nE 's/^ *([0-9]+) tests?(,.*)?$/\1/p' "$log" | tail -1) ;;
esac
[[ -n $ran ]] || { echo "$log holds no test count for $kind" >&2; exit 2; }
if (( ran < floor )); then
  echo "$kind: $ran tests ran, the floor is $floor (tests/floors.txt)" >&2
  exit 1
fi
echo "$kind: $ran tests ran (floor $floor)"
(( ran < floor + 50 )) || echo "  tests/floors.txt can be raised to $ran"
