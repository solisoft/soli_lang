#!/usr/bin/env bash
# Run the inverse of the normal test configuration without loading .env.test.
set -euo pipefail
soli=$(realpath "${1:?pass the soli executable}")
root=$(cd "$(dirname "$0")/../.." && pwd)
: "${SOLI_TEST_SOLIDB_HOST:?use a disposable test server}"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/tests"
cp "$root"/tests/builtins/{crypto,kv,model_encrypts}_spec.sl "$work/tests/"
cd "$work"
touch .env.test
unset SOLI_KV_ALLOW_ADMIN SOLI_ENCRYPTION_KEY
SOLI_REQUIRE_DB=1 "$soli" test --strict --no-coverage --max-pending 10 2>&1 | tee restricted.log
# Fail if a different combination of skipped tests concealed a regression.
bash "$root/scripts/test_floor.sh" restricted restricted.log
grep -Fq '7 skipped: needs SOLI_ENCRYPTION_KEY in the environment' restricted.log
grep -Fq '2 skipped: needs SOLI_KV_ALLOW_ADMIN=1 when soli starts' restricted.log
grep -Fq '1 skipped: SOLI_ENCRYPTION_KEY is not set' restricted.log
