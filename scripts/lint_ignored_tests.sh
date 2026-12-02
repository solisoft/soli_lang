#!/usr/bin/env bash
# An ignored test is a test nobody runs: each says why and names its card,
# `#[ignore = "… (#1234)"]`. A service that is missing is no reason — the test
# skips through `platform::test_skip`, which CI turns into a failure.
set -euo pipefail
cd "$(dirname "$0")/.."
# `cfg_attr(<feature>, ignore = "…")` is a test of another build: the reason is
# enough.
bad=$(grep -rnE '^ *#\[ignore' --include=*.rs src crates tests pdf yaml codegraph \
  | grep -vE 'ignore *= *"[^"]*\(#[0-9]+\)"' || true)
bad+=$(grep -rnE '^ *#\[cfg_attr\(.*ignore *\)' --include=*.rs src crates tests pdf yaml codegraph || true)
if [[ -n $bad ]]; then
  echo "ignored tests without a reason and a card number:" >&2
  echo "$bad" >&2
  exit 1
fi
echo "OK: every ignored test names its card"
