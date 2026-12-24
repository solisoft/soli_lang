#!/bin/bash
# Compile the shell into a folder that runs in place or installs itself. Needs
# cargo and the WebKitGTK 4.1 development files:
#   Debian/Ubuntu  sudo apt install libwebkit2gtk-4.1-dev
#   Fedora         sudo dnf install webkit2gtk4.1-devel
#   Arch           sudo pacman -S webkit2gtk-4.1
#
#   ./build.sh                    the window loads the deployed app
#   ./build.sh --server FILE      embeds a `soli desktop build` artifact
#
#   --frameless     no title bar: the page fills the window
#   --out DIR       where the folder goes (default: build/)
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"

server="" out="$here/build"
while [ $# -gt 0 ]; do
  if [ "$1" = --frameless ]; then export SOLI_FRAMELESS=1; shift; continue; fi
  [ $# -ge 2 ] || { echo "$1 requires a value" >&2; exit 64; }
  case "$1" in
    --server) server="$2" ;;
    --out)    out="$2" ;;
    *) echo "Unknown option '$1'" >&2; exit 64 ;;
  esac
  shift 2
done

[ -z "$server" ] || [ -f "$server" ] || { echo "$server does not exist" >&2; exit 1; }
pkg-config --exists webkit2gtk-4.1 || {
  echo "WebKitGTK 4.1 development files not found (see the top of $0)" >&2
  exit 1
}

cargo build --release --manifest-path "$here/Cargo.toml" --target-dir "$here/target"

app="$out/{{SCHEME}}-app"
rm -rf "$app"
mkdir -p "$app"
install -m755 "$here/target/release/{{SCHEME}}-shell" "$app/{{SCHEME}}"
install -m755 "$here/install.sh" "$app/install.sh"
install -m644 "$here/{{PACKAGE_ID}}.desktop" "$app/{{PACKAGE_ID}}.desktop"
[ ! -f "$here/icon.png" ] || install -m644 "$here/icon.png" "$app/icon.png"

if [ -n "$server" ]; then
  install -m755 "$server" "$app/server"
  if [ -f "$here/server.env" ]; then
    install -m600 "$here/server.env" "$app/.env"
  else
    echo "note: no $here/server.env. The server needs SOLI_BUNDLE_AUTH_URL or"
    echo "      SOLI_BUNDLE_KEY at launch, and an app opened from a menu has no"
    echo "      other place to read it from."
  fi
fi

echo "Built $app"
