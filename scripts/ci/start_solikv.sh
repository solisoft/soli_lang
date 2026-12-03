#!/usr/bin/env bash
# Start the SoliKV the KV and Cache specs need, on 127.0.0.1:6380 (the client's
# default), and wait until it answers.
set -euo pipefail
version=v0.4.3
sha256=80f366c26c007458b83d116f50b39ddd44a5b368960e82dbf44abbfb97837870

curl -fsSL -o /tmp/solikv.tgz "https://github.com/solisoft/kv/releases/download/$version/solikv-linux-amd64.tar.gz"
echo "$sha256  /tmp/solikv.tgz" | sha256sum -c -
mkdir -p /tmp/solikv
tar -xzf /tmp/solikv.tgz -C /tmp/solikv
nohup "$(find /tmp/solikv -type f -name solikv | head -1)" --bind 127.0.0.1 --port 6380 \
  --rest-port 15021 --appendonly false --dir /tmp/solikv > /tmp/solikv/server.log 2>&1 &
for _ in $(seq 1 30); do
  (exec 3<>/dev/tcp/127.0.0.1/6380) 2>/dev/null && exit 0
  sleep 1
done
cat /tmp/solikv/server.log
exit 1
