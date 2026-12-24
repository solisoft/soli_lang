#!/bin/bash
# Compile the shell into a .app. Needs the Xcode command line tools
# (xcode-select --install).
#
#   ./build.sh                    the window loads SoliStartURL (Info.plist)
#   ./build.sh --server FILE      embeds a `soli desktop build` artifact
#
#   --out DIR       where the .app goes (default: build/)
#   --arch ARCH     arm64 or x86_64 (default: this Mac's)
#   --version V     CFBundleShortVersionString
#   --frameless     no title bar: the page fills the window
#   --dmg           also make a .dmg with a background and an install arrow
#
# CODESIGN_IDENTITY signs with a certificate; the default is an ad hoc signature.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"

server="" out="$here/build" arch="$(uname -m)" version="" dmg="" frameless=""
while [ $# -gt 0 ]; do
  if [ "$1" = --dmg ]; then dmg=1; shift; continue; fi
  if [ "$1" = --frameless ]; then frameless=1; shift; continue; fi
  [ $# -ge 2 ] || { echo "$1 requires a value" >&2; exit 64; }
  case "$1" in
    --server)  server="$2" ;;
    --out)     out="$2" ;;
    --arch)    arch="$2" ;;
    --version) version="$2" ;;
    *) echo "Unknown option '$1'" >&2; exit 64 ;;
  esac
  shift 2
done

command -v swiftc >/dev/null || {
  echo "swiftc not found: run xcode-select --install" >&2
  exit 1
}
[ -z "$server" ] || [ -f "$server" ] || { echo "$server does not exist" >&2; exit 1; }

plist() { /usr/libexec/PlistBuddy -c "$1" "$2"; }
name="$(plist 'Print :CFBundleName' "$here/Info.plist")"
executable="$(plist 'Print :CFBundleExecutable' "$here/Info.plist")"
identity="${CODESIGN_IDENTITY:--}"

work="$(mktemp -d)"
volume=""
cleanup() {
  [ -z "$volume" ] || hdiutil detach -force "$volume" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

mkdir -p "$out"
app="$out/$name.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

swiftc -O -swift-version 5 -target "$arch-apple-macos12.0" \
  -framework Cocoa -framework WebKit \
  "$here/main.swift" -o "$app/Contents/MacOS/$executable"

cp "$here/Info.plist" "$app/Contents/Info.plist"
[ -z "$version" ] || plist "Set :CFBundleShortVersionString $version" "$app/Contents/Info.plist"
[ -z "$frameless" ] || plist "Set :SoliFrameless true" "$app/Contents/Info.plist"

# The icon: AppIcon.icns as it is, or icon.png (1024x1024) converted.
if [ -f "$here/AppIcon.icns" ]; then
  cp "$here/AppIcon.icns" "$app/Contents/Resources/AppIcon.icns"
elif [ -f "$here/icon.png" ]; then
  mkdir "$work/AppIcon.iconset"
  for size in 16 32 128 256 512; do
    sips -z $size $size "$here/icon.png" \
      --out "$work/AppIcon.iconset/icon_${size}x${size}.png" >/dev/null
    sips -z $((size * 2)) $((size * 2)) "$here/icon.png" \
      --out "$work/AppIcon.iconset/icon_${size}x${size}@2x.png" >/dev/null
  done
  iconutil -c icns "$work/AppIcon.iconset" -o "$app/Contents/Resources/AppIcon.icns"
fi

if [ -n "$server" ]; then
  cp "$server" "$app/Contents/Resources/server"
  chmod +x "$app/Contents/Resources/server"
  if [ -f "$here/server.env" ]; then
    cp "$here/server.env" "$app/Contents/Resources/.env"
  else
    echo "note: no $here/server.env. The server needs SOLI_BUNDLE_AUTH_URL or"
    echo "      SOLI_BUNDLE_KEY at launch, and an app opened from the Finder has"
    echo "      no other place to read it from."
  fi
  # Signed on its own, before the bundle around it, and never with --deep: the
  # application travels inside this file's __LINKEDIT segment.
  codesign --force --sign "$identity" "$app/Contents/Resources/server"
fi
codesign --force --sign "$identity" "$app"
codesign --verify "$app"

echo "Built $app"

[ -n "$dmg" ] || exit 0

# ---------------------------------------------------------------------------
# The .dmg: the app, a link to Applications and a background. The picture is
# dmg-background.png when there is one (660x400, or 1320x800 at 144 dpi), else
# it is drawn from SoliInstallText and SoliInstallColor in Info.plist.
# ---------------------------------------------------------------------------
stage="$work/stage"
mkdir -p "$stage/.background"
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
if [ -f "$here/dmg-background.png" ]; then
  cp "$here/dmg-background.png" "$stage/.background/background.png"
else
  swiftc -swift-version 5 "$here/dmg-background.swift" -o "$work/draw"
  "$work/draw" "$name" "$(plist 'Print :SoliInstallText' "$here/Info.plist")" \
    "$(plist 'Print :SoliInstallColor' "$here/Info.plist")" "$stage/.background/background.png"
fi
if [ -f "$app/Contents/Resources/AppIcon.icns" ]; then
  cp "$app/Contents/Resources/AppIcon.icns" "$stage/.VolumeIcon.icns"
fi

# Room to spare: the Finder writes its layout into the image, and the final
# conversion compresses the rest away.
megabytes=$(( $(du -sm "$stage" | cut -f1) + 20 ))
hdiutil create -quiet -volname "$name" -srcfolder "$stage" -fs HFS+ -format UDRW \
  -size "${megabytes}m" "$work/layout.dmg"
volume="$(hdiutil attach -readwrite -noverify -noautoopen "$work/layout.dmg" \
  2> >(grep -v deprecated >&2) |
  sed -n 's|^.*\(/Volumes/.*\)$|\1|p')"
[ -d "$volume" ] || { echo "The disk image could not be mounted" >&2; exit 1; }
if [ -f "$volume/.VolumeIcon.icns" ] && command -v SetFile >/dev/null; then
  SetFile -a C "$volume"
fi

# The mounted name, not $name: a second volume of that name gets a number.
osascript - "$(basename "$volume")" "$name.app" <<'APPLESCRIPT' ||
on run {volumeName, appFile}
  tell application "Finder"
    tell disk volumeName
      open
      set current view of container window to icon view
      set toolbar visible of container window to false
      set statusbar visible of container window to false
      set bounds of container window to {200, 120, 860, 548}
      set viewOptions to the icon view options of container window
      set arrangement of viewOptions to not arranged
      set icon size of viewOptions to 128
      set text size of viewOptions to 13
      set background picture of viewOptions to file ".background:background.png"
      set position of item appFile of container window to {165, 205}
      set position of item "Applications" of container window to {495, 205}
      close
      open
      update without registering applications
      delay 1
      close
    end tell
  end tell
end run
APPLESCRIPT
  echo "note: the Finder did not lay out the window, so the .dmg opens plain. It" \
    "needs a logged-in session and the permission to control the Finder" \
    "(System Settings, Privacy & Security, Automation)." >&2

sync
# The Finder can hold the volume for a moment after its window closed.
for attempt in 1 2 3 4 5; do
  if hdiutil detach -quiet "$volume"; then
    volume=""
    break
  fi
  sleep "$attempt"
done
[ -z "$volume" ] || { echo "$volume is still in use" >&2; exit 1; }

image="$out/$name.dmg"
rm -f "$image"
hdiutil convert -quiet "$work/layout.dmg" -format UDZO -imagekey zlib-level=9 -o "$image"
[ "$identity" = - ] || codesign --force --sign "$identity" "$image"
echo "Built $image"
