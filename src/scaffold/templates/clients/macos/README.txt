# {{APP_NAME}} — macOS shell

AppKit + WKWebView: a window of its own, no browser. One source, two uses.

A window onto the deployed app, `{{START_URL}}`:

```bash
xcode-select --install          # once
./build.sh                      # build/{{APP_NAME}}.app
```

A local app with its server and its database inside, from the app's folder:

```bash
soli desktop build . --app-id {{PACKAGE_ID}}
```

On a Mac that command runs `build.sh` for you. An artifact built elsewhere with
`--target darwin-arm64` is copied to the Mac and embedded there:

```bash
./build.sh --server path/to/artifact
```

## Without a title bar

`./build.sh --frameless` (or `soli desktop build --frameless`) lets the page fill
the window. The page then moves it: mark your header with `data-soli-drag`, and
what must not drag with `data-soli-no-drag`. Links, buttons and fields never do.
Without a mark, the top 28 pixels drag.

The three buttons float over the top left corner. Leave them room:

```css
[data-soli-frameless="macos"] header { padding-left: 80px; }
```

## A .dmg to hand out

```bash
./build.sh --dmg                                          # or
soli desktop build . --app-id {{PACKAGE_ID}} --dmg
```

The .dmg opens on a window with the app, an arrow and the Applications folder.
Change its text and its colour with `SoliInstallText` and `SoliInstallColor` in
`Info.plist`, or put your own picture in `dmg-background.png`: 660x400, or
1320x800 at 144 dpi for a sharp Retina one. The app sits at 165,205 and
Applications at 495,205 from the top left; keep the picture light, the Finder
writes the names in black.

The Finder lays the window out, so the first build asks for the permission to
control it, and a build over ssh makes a plain .dmg.

## The key of an embedded server

The artifact is encrypted and needs its key at each launch. Put
`SOLI_BUNDLE_AUTH_URL=…` (a key server) or `SOLI_BUNDLE_KEY=…` in `server.env`,
next to this file: `build.sh` copies it into the app. A key shipped in the app
can be read by whoever has the app; a key server lets you revoke it.

## Files

- `Info.plist`: name, bundle id, version, start URL, `{{SCHEME}}://` scheme,
  permission texts
- `AppIcon.icns`, or `icon.png` (1024x1024): the icon, both optional
- `main.swift`: the window, the menus and the native bridge

`SoliStartURL` must be the address the app ends up on: the native bridge answers
only that origin, so a redirect from `example.com` to `www.example.com` would
leave the page without it.

## Signing

The signature is ad hoc by default, enough for this Mac. To give the app to
others, set `CODESIGN_IDENTITY="Developer ID Application: …"`. Notarization also
asks for the hardened runtime and its entitlements, which `build.sh` does not
set up.
