#!/usr/bin/env bash
# Build the shipped soli with profile-guided optimisation:
#   scripts/pgo/build.sh x86_64-unknown-linux-gnu
# 1. an instrumented build, in target/pgo;  2. the training (train.py), which
# needs the SoliDB of scripts/ci/start_solidb.sh;  3. the `dist` build that uses
# the profile, in target/<target>/dist, where a plain one would be.
# The host must run the target's binaries. --target is what keeps the flags off
# build scripts and proc macros.
set -euo pipefail
target=${1:?usage: build.sh <target triple>}
cd "$(dirname "$0")/../.."
work=$PWD/target/pgo
# The compiler's own: another LLVM's may not read its profiles.
profdata=${LLVM_PROFDATA:-$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-profdata}
[[ -x $profdata ]] || { echo "no llvm-profdata: rustup component add llvm-tools" >&2; exit 2; }

# Said now, not after the long build.
solidb=${SOLIDB_HOST:-http://127.0.0.1:16745}
curl -sf -o /dev/null "$solidb/_api/health" || { echo "no SoliDB at $solidb: scripts/ci/start_solidb.sh" >&2; exit 2; }

rm -rf "$work/raw" && mkdir -p "$work/raw"
# The build's verbose output goes to a log; what is printed is its progress.
# No colour: CI asks for it (CARGO_TERM_COLOR), and no line then starts with a
# space, so that `grep` found none and the build read as failed.
build() {
  local log=$1
  shift
  if ! cargo build -v --color never --profile dist --locked --target "$target" "$@" 2>&1 | tee "$log" | grep -E '^ +(Compiling|Finished)'; then
    grep -vE '^ +(Running|Fresh|Compiling|Dirty)' "$log" | tail -60 >&2
    return 1
  fi
}
# What rustc names soli-core's symbols after (empty when it was not rebuilt).
symbol_id() {
  grep -o -- '--crate-name soli_core .*' "$1" | grep -oE -- '-C metadata=[0-9a-f]+' | head -1 || true
}

echo "::group::instrumented build"
# No link-time optimisation here, which makes it much shorter: the counters are
# placed before it. Through RUSTFLAGS and never CARGO_PROFILE_DIST_*: cargo hashes
# the profile's settings into every symbol's name, and a profile whose names are
# not the final build's is ignored without a word. Measured: no gain at all.
# CC and CXX named: the `cc` crate picks clang when RUSTFLAGS contain the words
# "linker-plugin-lto", even "=no", and then instruments the C (mimalloc, SQLite)
# with the system clang's profile format. Against rustc 1.100's runtime (LLVM 23)
# that format crashed the binary at its first allocation; gcc, as in the final
# build, leaves the C uninstrumented.
CC=${CC:-cc} CXX=${CXX:-c++} \
RUSTFLAGS="-Cprofile-generate=$work/raw -Clto=off -Clinker-plugin-lto=no" CARGO_TARGET_DIR=$work/target \
  build "$work/generate.log" --bin soli
echo "::endgroup::"

echo "::group::training"
python3 scripts/pgo/train.py "$work/target/$target/dist/soli" "$work/raw"
"$profdata" merge -o "$work/merged" "$work"/raw/*.profraw
"$profdata" show "$work/merged"
# Cargo rebuilds when the flags change, not when the file they name does.
profile=$work/$(sha256sum "$work/merged" | cut -c1-16).profdata
mv "$work/merged" "$profile"
echo "::endgroup::"

echo "::group::optimised build"
RUSTFLAGS="-Cprofile-use=$profile" build "$work/use.log"
echo "::endgroup::"

generated=$(symbol_id "$work/generate.log")
used=$(symbol_id "$work/use.log")
if [[ -n $generated && -n $used && $generated != "$used" ]]; then
  echo "the profile is of other symbols ($generated, $used): it was not used" >&2
  exit 1
fi
