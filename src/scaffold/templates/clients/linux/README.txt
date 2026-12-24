# {{APP_NAME}} — Linux shell

GTK 3 + WebKitGTK: a window of its own, no browser. One source, two uses.

A window onto the deployed app, `{{START_URL}}`:

```bash
# Debian/Ubuntu: sudo apt install libwebkit2gtk-4.1-dev
./build.sh                          # build/{{SCHEME}}-app/
./build/{{SCHEME}}-app/{{SCHEME}}      # run it
./build/{{SCHEME}}-app/install.sh     # menu entry, icon, {{SCHEME}}:// links
```

A local app with its server and its database inside, from the app's folder:

```bash
soli desktop build . --app-id {{PACKAGE_ID}}
```

That command runs `build.sh --server` for you.

The machine that runs the app needs the WebKitGTK 4.1 library
(`libwebkit2gtk-4.1-0` on Debian and Ubuntu).

## Without a title bar

`./build.sh --frameless` (or `soli desktop build --frameless`) lets the page fill
the window. The page then moves it: mark your header with `data-soli-drag`, and
what must not drag with `data-soli-no-drag`. Links, buttons and fields never do.
Without a mark, the top 28 pixels drag.

The window has no buttons: Ctrl+Q, or your window manager, closes it.

## The key of an embedded server

The artifact is encrypted and needs its key at each launch. Put
`SOLI_BUNDLE_AUTH_URL=…` (a key server) or `SOLI_BUNDLE_KEY=…` in `server.env`,
next to this file: `build.sh` copies it into the app. A key shipped in the app
can be read by whoever has the app; a key server lets you revoke it.

## Files

- `icon.png` (512x512), optional: the icon
- `{{PACKAGE_ID}}.desktop`: the menu entry
- `src/main.rs`: the window and the native bridge

The bridge answers only the origin of the start URL.
