#!/usr/bin/env python3
"""Ratchet on errors dropped outside tests.

`let _ = save()`, `save().ok();`, `Err(_) => None`, `if let Ok(row) = query()` and
`map_err(|_| …)` lose an error nobody will read. Each directory of scripts/swallowed_baseline.txt may hold as
many as it does today and no more; dropping one lowers its line. One that is
right says why, on its line or the one above: `// ignored: the peer is gone`.

Usage: scripts/lint_swallowed.py [--update-baseline | --list [DIR]]
"""
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
BASELINE = ROOT / "scripts/swallowed_baseline.txt"
PATTERNS = re.compile(
    r"^\s*let _ = (?!write(?:ln)?!\()"  # writing to a String cannot fail
    r"|\.ok\(\);$"
    r"|\bErr\(_\) => (?!(?:return )?Err\(|\{$|panic!|Some\(Err)"
    r"|\bif let Ok\(.*\b(?:exec\w*|\w*quer(?:y|ies)\w*|\w*save\w*|\w*store\w*|\w*cache_\w+|request\w*|find\w*|delete\w*|insert\w*|update\w*)\("
    r"|\bmap_err\(\|_\|"
)
REASON = re.compile(r"//.*\bignored: \S")
# Nothing to drop: no Result (a name, a tuple), one `?` already raised, or a
# `OnceLock` whose first value stays.
NO_RESULT = re.compile(r"let _ = (?:&?\w+(?:\.\w+)*|\([^()]*\));|\?;$|\b[A-Z_]+\.set\(")


def keeps_the_option(lines, number):
    """`let x = y.ok();`, also written over several lines, reads the value."""
    while number and lines[number].lstrip().startswith("."):
        number -= 1
    return re.search(r"(?<![=!<>])=(?![=>])|\breturn\b|=> ", lines[number]) is not None


def swallowed(path):
    lines = path.read_text(encoding="utf-8").split("\n")
    for number, line in enumerate(lines):
        if line.startswith("#[cfg(test)]") and "mod " in "".join(lines[number : number + 3]):
            return
        if not PATTERNS.search(line) or NO_RESULT.search(line):
            continue
        if line.lstrip().startswith("//"):
            continue
        if line.endswith(".ok();") and "let _" not in line and keeps_the_option(lines, number):
            continue
        if REASON.search(line) or (number and REASON.search(lines[number - 1])):
            continue
        yield number + 1, line.strip()


def sources():
    for top in ["src", *sorted(str(p.relative_to(ROOT)) for p in (ROOT / "crates").glob("*/src"))]:
        for path in sorted((ROOT / top).rglob("*.rs")):
            if re.search(r"(^|_)tests?\.rs$", path.name) or "tests" in path.parts:
                continue
            yield path


def directory(path):
    parts = path.relative_to(ROOT).parts
    if parts[0] == "crates":
        return "/".join(parts[:3])
    if parts[1:3] == ("interpreter", "builtins") and len(parts) > 4:
        return "/".join(parts[:4])
    return "/".join(parts[:2]) if len(parts) > 2 else "src"


def main():
    found = {}
    for path in sources():
        found.setdefault(directory(path), [])
        for number, line in swallowed(path):
            found[directory(path)].append(f"{path.relative_to(ROOT)}:{number}: {line}")
    if sys.argv[1:2] == ["--list"]:
        for name, hits in sorted(found.items()):
            if len(sys.argv) < 3 or name == sys.argv[2]:
                print("\n".join(hits))
        return 0
    if sys.argv[1:2] == ["--update-baseline"]:
        BASELINE.write_text("".join(f"{n} {len(h)}\n" for n, h in sorted(found.items()) if h))
        return 0
    allowed = {}
    for line in BASELINE.read_text().splitlines():
        name, count = line.split()
        allowed[name] = int(count)
        if name not in found:
            print(f"{name}: in the baseline, but not in the tree", file=sys.stderr)
            return 2
    failed = False
    for name, hits in sorted(found.items()):
        limit = allowed.get(name, 0)
        if len(hits) > limit:
            failed = True
            print(f"{name}: {len(hits)} errors dropped, the baseline is {limit}:", file=sys.stderr)
            print("\n".join(f"  {hit}" for hit in hits), file=sys.stderr)
        elif len(hits) < limit:
            print(f"{name}: {len(hits)} < {limit}: lower scripts/swallowed_baseline.txt")
    if failed:
        print("handle it, or say why not: `// ignored: reason`", file=sys.stderr)
    else:
        print("OK: no new dropped error")
    return int(failed)


sys.exit(main())
