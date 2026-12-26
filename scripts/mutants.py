#!/usr/bin/env python3
"""Would the tests see a bug? One change at a time, with cargo-mutants.

    scripts/mutants.py GROUP [--jobs N] [--shard K/N] [--update]
    scripts/mutants.py GROUP --from DIR...  # read runs already made (mutants.out)
    scripts/mutants.py diff [REF]           # only what changed since REF (HEAD)
    scripts/mutants.py list

A mutant no test sees is listed in tests/mutants/GROUP.txt, without its line
number: `file: what changed`, and after a tab the reason it changes nothing. A
survivor that is not listed fails the run. One that is seen now is reported, and
leaves the list with `--update` (on a whole run, no shard).

A STRICT group (encryption, CSRF, sessions, sign in) lists no survivor without a
reason: `--update` adds none to it.

Building a mutant takes a few seconds in a crate, a minute in the root package:
weekly (.github/workflows/mutants.yml), or by hand on a build machine.
"""
import argparse
import collections
import pathlib
import re
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
LISTS = ROOT / "tests/mutants"
MODEL = "src/interpreter/builtins/model/**"
SESSION = "src/interpreter/builtins/session"
SESSIONS = [
    arg
    for name in ("", "_cookie", "_disk", "_lifetime", "_request_cache", "_solidb", "_solikv")
    for arg in ("-f", f"{SESSION}{name}.rs")
]
BUILTINS = "src/interpreter/builtins"
# The unit tests of the root package, and nothing else: without it each mutant
# links its 160 test binaries.
LIB = "--cargo-arg=--lib"
SEALED = [
    arg
    for name in (
        "src/bundle",
        "src/serve/blob_stream",
        f"{BUILTINS}/attachments",
        f"{BUILTINS}/cookie_jar",
        f"{BUILTINS}/framework_classes",
        f"{BUILTINS}/model/registry",
        f"{BUILTINS}/vapid",
    )
    for arg in ("-f", f"{name}.rs")
]
# What to mutate, and after `--` what runs against each mutant.
GROUPS = {
    "soli-crypto": ["-p", "soli-crypto", "--features", "paseto"],
    "soli-lint": ["-p", "soli-lint"],
    "soli-types": ["-p", "soli-types"],
    "soli-db": ["-p", "soli-db", "--features", "sql"],
    "csrf": ["-f", "src/serve/csrf.rs", LIB],
    "sessions": [*SESSIONS, LIB, "--", "session"],
    # They sign a spec in: the specs see the rest.
    "session-helpers": ["-f", f"{SESSION}_helpers.rs", LIB, "--", "session"],
    # The operator pages, and the sign in by SAML.
    "admin": ["-f", "src/serve/admin_auth.rs", LIB, "--", "admin"],
    "saml": ["-f", f"{BUILTINS}/saml.rs", "-f", f"{BUILTINS}/saml/*.rs", LIB, "--", "saml"],
    # Bundles, cookies, files, columns and pushes: what uses soli-crypto.
    "sealed": [*SEALED, "--re", "cookie_jar|vapid|encrypt|decrypt|seal", LIB],
    "router": ["-f", "src/serve/router.rs", LIB],
    # A sample: the whole directory takes a day, and its specs are in Soli.
    "model": ["-f", MODEL, "--sharding", "round-robin", "--shard", "0/12", LIB, "--", "model"],
}
STRICT = {"soli-crypto", "csrf", "sessions", "admin", "saml", "sealed"}
POSITION = re.compile(r":\d+:\d+: ")


def name_of(line):
    return POSITION.sub(": ", line.strip(), count=1)


def names_in(missed):
    return [name_of(line) for line in missed.read_text().splitlines() if line.strip()]


def cargo_mutants(args, jobs, shard):
    cut = args.index("--") if "--" in args else len(args)
    extra = ["--shard", shard] if shard else []
    with tempfile.TemporaryDirectory() as out:
        command = ["cargo", "mutants", "-o", out, "-j", str(jobs), "--no-shuffle"]
        command += ["--minimum-test-timeout", "60", "--cap-lints=true"]
        code = subprocess.run(command + args[:cut] + extra + args[cut:], cwd=ROOT).returncode
        # 0: all seen; 2: some were not; 3: some ran out of time, which is seen.
        if code not in (0, 2, 3):
            sys.exit(f"cargo mutants failed ({code}): nothing was measured")
        missed = pathlib.Path(out) / "mutants.out/missed.txt"
        return names_in(missed)


def known_of(group):
    path = LISTS / f"{group}.txt"
    rows = [r for r in path.read_text().splitlines() if r and not r.startswith("#")] if path.exists() else []
    return [tuple(row.partition("\t")[::2]) for row in rows]


def verdict(group, missed, known, shard, update):
    """(lines to print, whether the run fails, the new list or None)"""
    strict = group in STRICT
    listed = collections.Counter(name for name, _ in known)
    seen_again = collections.Counter(missed)
    new = sorted((seen_again - listed).elements())
    gone = [] if shard else sorted((listed - seen_again).elements())
    bare = [name for name, reason in known if strict and not reason]
    said = [f"not seen: {name}" for name in new]
    said += [f"listed without a reason: {name}" for name in bare]
    said += [f"seen now: {name}" for name in gone]
    said.append(f"{group}: {len(missed)} survivors, {len(new)} not listed, {len(gone)} seen now")
    if not update or shard:
        return said, bool(new or bare), None
    left = seen_again.copy()
    rows = []
    for name, reason in known:
        if left[name] > 0:
            left[name] -= 1
            rows.append((name, reason))
    if not strict:
        rows += [(name, "") for name in left.elements()]
    return said, bool(strict and (new or bare)), sorted(rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("group", choices=[*GROUPS, "diff", "list"])
    parser.add_argument("ref", nargs="?", default="HEAD")
    parser.add_argument("--jobs", type=int, default=2)
    parser.add_argument("--shard")
    parser.add_argument("--update", action="store_true")
    parser.add_argument("--from", dest="made", nargs="+", type=pathlib.Path)
    args = parser.parse_args()
    if args.group == "list":
        for group in GROUPS:
            print(f"{group:12} {len(known_of(group)):5}{'  strict' if group in STRICT else ''}")
        return
    if args.group == "diff":
        with tempfile.NamedTemporaryFile(suffix=".diff") as diff:
            subprocess.run(["git", "diff", args.ref], cwd=ROOT, stdout=diff, check=True)
            diff.flush()
            missed = cargo_mutants(["--in-diff", diff.name], args.jobs, args.shard)
        everywhere = [row for group in GROUPS for row in known_of(group)]
        said, failed, _ = verdict("diff", missed, everywhere, "diff", False)
    else:
        if args.made:
            missed = [name for out in args.made for name in names_in(out / "missed.txt")]
        else:
            missed = cargo_mutants(GROUPS[args.group], args.jobs, args.shard)
        known = known_of(args.group)
        said, failed, rows = verdict(args.group, missed, known, args.shard, args.update)
        if rows is not None:
            LISTS.mkdir(exist_ok=True)
            text = "".join(f"{n}\t{r}\n" if r else f"{n}\n" for n, r in rows)
            (LISTS / f"{args.group}.txt").write_text(text)
    print("\n".join(said))
    sys.exit(failed)


if __name__ == "__main__":
    main()
