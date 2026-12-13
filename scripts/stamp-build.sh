#!/usr/bin/env bash
# Run in the source checkout immediately before copying a Git-less build tree.
# Redirect stdout to .soli-build-info at the root of the copy.
set -euo pipefail
revision=$(git rev-parse --verify HEAD)
changes=$(git --no-optional-locks status --porcelain --untracked-files=no)
dirty=false
if [[ -n "$changes" ]]; then dirty=true; fi
printf '%s %s\n' "$revision" "$dirty"
