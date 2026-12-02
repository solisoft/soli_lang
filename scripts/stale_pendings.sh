#!/usr/bin/env bash
# A `pending("bug…")` whose test would pass is a test nobody runs: list them.
# Every such line is taken out on its own, in a copy of the spec next to it, and
# the file runs again (services required, so a skip is no pass); a run without a failure means the bug is gone.
#   scripts/stale_pendings.sh path/to/soli [tests/…_spec.sl …]
set -uo pipefail
soli=$(realpath "${1:?usage: stale_pendings.sh <soli> [spec…]}"); shift
cd "$(dirname "$0")/.." || exit 2
specs=("$@")
(( ${#specs[@]} )) || mapfile -t specs < <(grep -rlE '^\s*pending\("bug' tests --include=*.sl | sort)
stale=0 checked=0
for spec in "${specs[@]}"; do
  copy=${spec%.sl}.unpended.sl
  for line in $(grep -nE '^\s*pending\("bug' "$spec" | cut -d: -f1); do
    sed "${line}d" "$spec" > "$copy"
    out=$(SOLI_REQUIRE_DB=1 timeout 60 "$soli" test "$copy" --no-coverage 2>&1)
    code=$?
    rm -f "$copy"
    checked=$((checked + 1))
    if (( code == 0 )); then
      echo "passes now: $spec:$line $(sed -n "${line}p" "$spec" | sed 's/^ *//')"
      stale=$((stale + 1))
    elif [[ -n ${VERBOSE:-} ]]; then
      echo "still fails ($code): $spec:$line"
    fi
  done
done
echo "$checked pending bugs checked, $stale pass"
(( stale == 0 ))
