#!/usr/bin/env python3
"""THIRD-PARTY-NOTICES for what a Rust build ships (#1109).

Reads `cargo metadata` for the given manifest and target, keeps the crates a
release build links (normal dependencies, transitively, of the given
packages), and writes for each: its name, version, licence and repository,
and the licence files its source carries (LICENSE*, COPYING*, NOTICE*), as
they are — the copyright lines the MIT and Apache licences ask to keep.

  scripts/third-party-notices.py <Cargo.toml> <target> <package>... > NOTICES
"""
import json, subprocess, sys
from pathlib import Path

manifest, target, roots = sys.argv[1], sys.argv[2], sys.argv[3:]
meta = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--manifest-path", manifest, "--format-version", "1", "--filter-platform", target]))
pkgs = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
local = set(meta["workspace_members"])
want = [i for i in pkgs if pkgs[i]["name"] in roots]
seen, todo = set(), list(want)
while todo:
    i = todo.pop()
    if i in seen:
        continue
    seen.add(i)
    for d in nodes[i]["deps"]:
        if any(k["kind"] in (None, "normal") for k in d["dep_kinds"]):
            todo.append(d["pkg"])
out = ["THIRD-PARTY NOTICES", "", f"The Rust crates linked into: {', '.join(roots)}.", ""]
for i in sorted(seen, key=lambda i: (pkgs[i]["name"], pkgs[i]["version"])):
    p = pkgs[i]
    if i in local or p["name"] in roots:
        continue
    out += ["=" * 78, f"{p['name']} {p['version']}", f"Licence: {p.get('license') or p.get('license_file') or 'unknown'}"]
    if p.get("repository"):
        out.append(f"Source: {p['repository']}")
    root = Path(p["manifest_path"]).parent
    files = sorted(f for f in root.iterdir() if f.is_file() and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT")))
    for f in files:
        out += ["", f"--- {f.name} ---", f.read_text(errors="replace").rstrip()]
    if not files:
        out += ["", "(no licence file in the crate's source: see its repository)"]
    out.append("")
sys.stdout.write("\n".join(out) + "\n")
