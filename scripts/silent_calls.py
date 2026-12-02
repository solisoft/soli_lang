#!/usr/bin/env python3
"""Which calls say nothing about what they do not read?

Each call of the specs is mutated (an argument too many, an option nobody
defines, an unknown named argument) and its spec run again. A spec that still
passes ran a call that dropped the mutation without a word: `HTTP.get(url,
{"timeuot": 5})`, `Model.delete_all({"stale": true})`. A control mutant, an
assertion that fails where the argument was, sets aside the calls the spec never
reaches.

    scripts/silent_calls.py <soli> [--engine vm] [--update] [--only NAME]

The calls known to be silent are in tests/silent_calls.txt, most of them open by
design (a hash of attributes, of locals, of headers). A silent call that is not
listed fails. A listed one that is no longer silent is reported, and leaves the
list with `--update`.

It needs the SoliDB the specs need (SOLI_TEST_SOLIDB_HOST, SOLIDB_USERNAME,
SOLIDB_PASSWORD), and takes a few minutes: weekly, not per commit.
"""
import argparse
import collections
import concurrent.futures
import os
import pathlib
import random
import re
import shutil
import subprocess
import sys
import tempfile
import threading

ROOT = pathlib.Path(__file__).resolve().parent.parent
BASELINE = ROOT / "tests" / "silent_calls.txt"
# How many calls of a callee are mutated, each way.
PER_CALLEE = 4
# The spec language itself, and keywords that look like calls.
SKIP = set(
    """describe test it context specify before_each after_each before_all
    after_all assert assert_eq assert_ne assert_null assert_not_null
    assert_raises expect assert_contains assert_not assert_gt assert_lt
    assert_match assert_hash_has_key assert_json pending skip xit print println
    puts type str to_equal to_be requires_solidb requires_solikv if while elsif
    return unless and or not match for in fn def class catch throw raise super
    new with_transaction freeze_time""".split()
)
CALL = re.compile(r"(?<![A-Za-z0-9_@$])((?:[A-Z]\w*|\w+)\.|\.)?([a-z_]\w*[?!]?)\(")
OPTIONS_LAST = re.compile(r"(^|,\s*)\{[^{}]*(\{[^{}]*\}[^{}]*)*\}$", re.S)


def closing(src, i):
    """The index of the `)` that closes the `(` at `i`, strings skipped."""
    depth, quote = 0, None
    while i < len(src):
        c = src[i]
        if quote:
            if c == "\\":
                i += 1
            elif c == quote:
                quote = None
        elif c in "\"'":
            quote = c
        elif c in "([{":
            depth += 1
        elif c in ")]}":
            depth -= 1
            if depth == 0:
                return i
        elif c == "#" and src[i - 1 : i] == " ":
            end = src.find("\n", i)
            i = end if end > 0 else len(src)
        i += 1
    return -1


def mutants_of(path):
    src = (ROOT / path).read_text()
    local = set(re.findall(r"\bdef (?:self\.)?(\w+[?!]?)", src))
    local |= set(re.findall(r"\b(\w+) = fn\(", src))
    local |= set(re.findall(r"\blet (\w+) = ", src))
    local |= set(re.findall(r"\bclass (\w+)", src))
    for m in CALL.finditer(src):
        receiver, name = (m.group(1) or "").rstrip("."), m.group(2)
        if name in SKIP or name in local:
            continue
        if receiver in local and receiver[:1].isupper():
            continue
        before = src[src.rfind("\n", 0, m.start()) + 1 : m.start()]
        if before.lstrip().startswith("#") or "def " in before or before.count('"') % 2:
            continue
        opening, end = m.end() - 1, closing(src, m.end() - 1)
        if end < 0:
            continue
        args = src[opening + 1 : end]
        if args[:1] == "&":
            continue
        if receiver[:1].isupper():
            callee = f"{receiver}.{name}"
        else:
            callee = ("." if m.group(1) else "") + name
        comma = ", " if args.strip() else ""
        where = f"{path}:{src.count(chr(10), 0, m.start()) + 1}"

        def mutant(kind, at, text):
            control = src[:end] + comma + '(assert_eq("zz", "control"))' + src[end:]
            return (kind, callee), path, where, src[:at] + text + src[at:], control

        yield mutant("extra argument", end, comma + '"zz_extra"')
        bare = args.rstrip()
        if bare.endswith("}") and OPTIONS_LAST.search(bare):
            start = max(bare.rfind(", {") + 3, bare.find("{") + 1)
            if re.search(r'^\s*"\w+"\s*:', bare[start:]):
                at = opening + 1 + len(bare) - 1
                yield mutant("unknown option", at, ', "zz_bogus": 1')
        elif re.search(r"(^|,\s*)[a-z_]\w*: ", args):
            yield mutant("unknown named argument", end, ", zz_bogus: 1")


class Runner:
    """One scratch copy of the specs per thread, with its own database: a spec
    reads fixtures by a path relative to the root."""

    def __init__(self, soli, engine, scratch):
        self.soli, self.engine, self.scratch = soli, engine, scratch
        self.mine = threading.local()
        self.lock = threading.Lock()
        self.copies = 0

    def copy(self):
        if hasattr(self.mine, "dir"):
            return self.mine.dir
        with self.lock:
            self.copies += 1
            copy = self.scratch / str(self.copies)
        copy.mkdir()
        ignore = shutil.ignore_patterns("*.rs", "*.snap")
        shutil.copytree(ROOT / "tests", copy / "tests", ignore=ignore)
        for name in (".env.test", "soli.toml"):
            if (ROOT / name).exists():
                shutil.copy(ROOT / name, copy)
        for entry in ROOT.iterdir():
            if entry.is_dir() and entry.name not in ("tests", "target", ".git"):
                (copy / entry.name).symlink_to(entry)
        self.mine.dir = copy
        return copy

    def passes(self, path, src):
        copy = self.copy()
        spec = copy / path.replace("_spec.sl", "_mutzz_spec.sl")
        spec.write_text(src)
        command = [self.soli, "test", str(spec), "--no-coverage", "--engine", self.engine]
        env = dict(os.environ, SOLIDB_DATABASE=f"silent{copy.name}")
        try:
            run = subprocess.run(
                command, cwd=copy, env=env, capture_output=True, timeout=40
            )
            return run.returncode == 0
        except subprocess.TimeoutExpired:
            return False
        finally:
            spec.unlink()

    def silent(self, job):
        """(key, where) of a mutant that went unnoticed."""
        key, path, where, src, control = job
        if self.passes(path, src) and not self.passes(path, control):
            return key, where
        return None


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("soli")
    parser.add_argument("--engine", default="tree", choices=("tree", "vm"))
    parser.add_argument("--update", action="store_true")
    parser.add_argument("--only", help="the callees whose name holds this")
    parser.add_argument("--jobs", type=int, default=os.cpu_count() or 4)
    opts = parser.parse_args()

    by_callee = collections.defaultdict(list)
    for spec in sorted((ROOT / "tests").rglob("*_spec.sl")):
        for mutant in mutants_of(str(spec.relative_to(ROOT))):
            if not opts.only or opts.only in mutant[0][1]:
                by_callee[mutant[0]].append(mutant)
    sample = random.Random(1)
    jobs = []
    for key in sorted(by_callee):
        mutants = by_callee[key]
        sample.shuffle(mutants)
        jobs += mutants[:PER_CALLEE]
    print(f"{len(by_callee)} kinds of call, {len(jobs)} mutants", file=sys.stderr)

    header, known = [], set()
    for line in BASELINE.read_text().splitlines() if BASELINE.exists() else []:
        if line.startswith("#") or not line.strip():
            header.append(line)
        else:
            known.add(tuple(line.split("\t")))

    silent = {}
    with tempfile.TemporaryDirectory(prefix="silent-calls-") as scratch:
        runner = Runner(os.path.abspath(opts.soli), opts.engine, pathlib.Path(scratch))
        with concurrent.futures.ThreadPoolExecutor(opts.jobs) as pool:
            for found in pool.map(runner.silent, jobs):
                if found:
                    silent.setdefault(found[0], found[1])
        # Specs that share a database by name disturb each other: what differs
        # from the list is run again, alone.
        for key in sorted(known ^ set(silent)):
            silent.pop(key, None)
            for job in by_callee.get(key, [])[:PER_CALLEE]:
                found = runner.silent(job)
                if found:
                    silent[key] = found[1]
                    break

    lines = ["\t".join(key) for key in sorted(silent)]
    if opts.update:
        BASELINE.write_text("\n".join(header + lines) + "\n")
        print(f"{BASELINE.relative_to(ROOT)}: {len(lines)} calls")
        return 0
    if not jobs:
        print("no call to mutate", file=sys.stderr)
        return 1
    new = [key for key in sorted(silent) if key not in known]
    for kind, callee in new:
        print(f"SILENT\t{kind}\t{callee}\t{silent[(kind, callee)]}")
    if not opts.only:
        for kind, callee in sorted(known - set(silent)):
            print(f"no longer silent\t{kind}\t{callee}")
    print(f"{len(silent)} silent calls, {len(new)} of them not in {BASELINE.name}")
    return 1 if new else 0


if __name__ == "__main__":
    sys.exit(main())
