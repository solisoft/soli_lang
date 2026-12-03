#!/usr/bin/env bash
# Start the SoliDB the CI jobs test against, on 127.0.0.1:PORT (16745), and wait
# until it answers. The binary stays in /tmp/solidb.
#
# A release binary, not a service container: the published image puts a binary
# built for glibc 2.39 on a bookworm base (2.36) and exits on start.
# `--host` is explicit because SoliDB reads a `.env` from any parent directory,
# and a `SOLIDB_HOST` URL meant for its clients would become its listen address.
set -euo pipefail
port=${1:-16745}
version=v2.14.0
sha256=ae53a619867e94f50ca2186d7886eb4e6aab2196412248a32df01348eb8b38a1

curl -fsSL -o /tmp/solidb.tgz "https://github.com/solisoft/solidb/releases/download/$version/solidb-linux-amd64.tar.gz"
echo "$sha256  /tmp/solidb.tgz" | sha256sum -c -
mkdir -p /tmp/solidb
tar -xzf /tmp/solidb.tgz -C /tmp/solidb
SOLIDB_ADMIN_PASSWORD=admin JWT_SECRET=ci-only-jwt-secret-for-the-test-server \
  nohup /tmp/solidb/solidb --host 127.0.0.1 --port "$port" --data-dir /tmp/solidb/data > /tmp/solidb/server.log 2>&1 &
for _ in $(seq 1 60); do
  curl -sf -o /dev/null "http://127.0.0.1:$port/_api/health" && exit 0
  sleep 1
done
cat /tmp/solidb/server.log
exit 1
