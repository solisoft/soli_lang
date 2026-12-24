#!/bin/bash
# Install this folder for the current user: menu entry, icon, {{SCHEME}}:// links.
# Run it from the folder build.sh made.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
[ -x "$here/{{SCHEME}}" ] || { echo "Run ./build.sh, then build/{{SCHEME}}-app/install.sh" >&2; exit 1; }

app="$HOME/.local/opt/{{PACKAGE_ID}}"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
if [ "$here" != "$app" ]; then
  rm -rf "$app"
  mkdir -p "$app"
  cp -a "$here/." "$app/"
fi

mkdir -p "$data/applications"
sed "s|@DIR@|$app|" "$here/{{PACKAGE_ID}}.desktop" > "$data/applications/{{PACKAGE_ID}}.desktop"
[ ! -f "$here/icon.png" ] ||
  install -Dm644 "$here/icon.png" "$data/icons/hicolor/512x512/apps/{{PACKAGE_ID}}.png"
xdg-mime default "{{PACKAGE_ID}}.desktop" x-scheme-handler/{{SCHEME}}
echo "Installed in $app"
