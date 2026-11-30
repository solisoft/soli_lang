#!/usr/bin/env bash
# Make Cargo trust the workspace crates rust-cache restored — and only those
# whose sources did not change.
#
# Cargo decides freshness by mtime: a source newer than its dep-info is dirty.
# A fresh checkout stamps every file "now", so cached workspace artifacts would
# all be rebuilt; stamping every file "old" would be worse, reusing artifacts
# built from different code (a green run on code that was never compiled).
#
# So the cache carries the commit its artifacts were built from
# (~/.cache/ci-source/sha, written below; rust-cache saves only after a
# successful job, so it describes what that job compiled). Here every tracked
# file gets an old mtime, then the files that differ from that commit get
# "now" back. No marker, or a commit we cannot fetch: leave the checkout as
# is, and Cargo rebuilds the workspace crates as it always did.
set -euo pipefail

marker="$HOME/.cache/ci-source/sha"
head=$(git rev-parse HEAD)

if [ -f "$marker" ]; then
    base=$(tr -d '[:space:]' < "$marker")
    if git cat-file -e "$base^{commit}" 2>/dev/null \
        || git fetch --quiet --no-tags --depth=1 origin "$base" 2>/dev/null; then
        changed=$(mktemp)
        # --diff-filter=d: a file deleted since then must not be re-created by touch.
        git diff --name-only --no-renames --diff-filter=d -z "$base" "$head" > "$changed"
        git ls-files -z | xargs -0 touch -h -m -d '2000-01-01T00:00:00Z'
        xargs -0 -r touch -h -m < "$changed"
        echo "cached artifacts built from $base; $(tr -cd '\0' < "$changed" | wc -c) file(s) changed since, kept as new"
        rm -f "$changed"
    else
        echo "cached artifacts built from $base, which cannot be fetched: workspace crates rebuild"
    fi
else
    echo "no source marker in the cache: workspace crates rebuild"
fi

# What this job compiles is HEAD. A failed job saves nothing, so the marker
# only ever reaches the cache next to artifacts that match it.
mkdir -p "$(dirname "$marker")"
echo "$head" > "$marker"
