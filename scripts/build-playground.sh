#!/usr/bin/env bash
# scripts/build-playground.sh — build the sandboxed browser Playground Wasm
# bundle (`playground/` -> `www/public/wasm/`).
#
# Produces in $OUT (default: www/public/wasm):
#   soli_playground_bg.wasm   sandboxed Soli Bytecode VM + check + lint + fmt
#   soli_playground.js        wasm-bindgen ES module glue (--target web)
#   jspi.js                   browser-safe host imports (no network/DB bindings)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="${OUT:-$ROOT/www/public/wasm}"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"

want=$(sed -n 's/^wasm-bindgen = "=\(.*\)"$/\1/p' "$ROOT/playground/Cargo.toml")
have=$(wasm-bindgen --version 2>/dev/null | awk '{print $2}' || true)
if [[ "$have" != "$want" ]]; then
  echo "wasm-bindgen CLI ${have:-missing}, playground/Cargo.toml pins $want:" >&2
  echo "  cargo install wasm-bindgen-cli --version $want --locked" >&2
  exit 1
fi
rustup target list --installed 2>/dev/null | grep -qx wasm32-unknown-unknown || {
  echo "missing target: rustup target add wasm32-unknown-unknown" >&2
  exit 1
}

RUSTFLAGS="${RUSTFLAGS:-} --cfg getrandom_backend=\"wasm_js\"" \
  cargo build --release --locked --target wasm32-unknown-unknown \
  --manifest-path "$ROOT/playground/Cargo.toml" --target-dir "$TARGET_DIR"

mkdir -p "$OUT"
wasm-bindgen --target web --out-dir "$OUT" \
  "$TARGET_DIR/wasm32-unknown-unknown/release/soli_playground.wasm"
rm -f "$OUT"/*.d.ts

# Allow the Web Worker to drop a trapped instance and re-instantiate cleanly.
cat >> "$OUT/soli_playground.js" <<'JS'

export function __soli_reset() {
    wasm = undefined;
}
JS

cp "$ROOT/playground/js/jspi.js" "$OUT/jspi.js"

printf 'playground wasm in %s: %s bytes (%s gzipped)\n' "$OUT" \
  "$(wc -c < "$OUT/soli_playground_bg.wasm")" \
  "$(gzip -9 -c "$OUT/soli_playground_bg.wasm" | wc -c)"
