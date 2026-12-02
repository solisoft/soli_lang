#!/usr/bin/env python3
"""Would the specs of form_builder.sl see a bug in it?

cargo-mutants does not read Soli. The spec imports a copy of the builder
(tests/builtins/_fixtures/form_builder_fixture.sl): each mutant is that copy
with one change (a condition turned, a comparison, a text emptied, a statement
taken out), and the spec runs again. A spec that still passes did not see it.

    scripts/mutate_sl.py <soli> [--jobs N] [--only LINE]

The mutants nobody sees are in tests/mutants_sl.txt, each with the reason it
changes nothing. Any other fails, and so does a listed one that is now seen.
"""
import argparse
import concurrent.futures
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
BUILTINS = ROOT / "tests/builtins"
FIXTURE = "_fixtures/form_builder_fixture.sl"
SPEC = "form_builder_spec.sl"
KNOWN = ROOT / "tests/mutants_sl.txt"
SWAPS = [
    (r" == ", " != "),
    (r" != ", " == "),
    (r" && ", " || "),
    (r" \|\| ", " && "),
    (r" < ", " <= "),
    (r" >= ", " > "),
    (r" <= ", " < "),
    (r"\btrue\b", "false"),
    (r"\bfalse\b", "true"),
    (r"\bunless\b", "if"),
    (r"(?<!else )\bif\b", "unless"),
    (r" \?\? ", " && "),
    (r" - ", " + "),
    (r"\bh\(", "str("),
    (r"\battr\(", "str("),
    (r"!(?=[\[(\w])", ""),
]
TEXT = re.compile(r'"(?:[^"\\#]|\\.)+"')


def mutants(lines):
    """(line index, what changed, new line)."""
    for i, line in enumerate(lines):
        code = line.strip()
        if not code or code.startswith("#"):
            continue
        for pattern, new in SWAPS:
            for hit in re.finditer(pattern, line):
                changed = line[: hit.start()] + new + line[hit.end() :]
                yield i, f"{hit.group().strip()} -> {new.strip() or 'nothing'} (column {hit.start() + 1})", changed
        for hit in TEXT.finditer(line):
            changed = line[: hit.start()] + '""' + line[hit.end() :]
            yield i, f"{hit.group()} -> \"\" (column {hit.start() + 1})", changed
        # A statement on its own: an assignment is replaced by nothing only
        # when the name exists already, or the mutant is a name error.
        if re.match(r"(return|throw|messages\.push|html = html|next)\b", code):
            yield i, "line taken out", "nil"


def seen(soli, lines, i, line):
    with tempfile.TemporaryDirectory() as tmp:
        work = pathlib.Path(tmp)
        (work / "_fixtures").mkdir()
        spec = (BUILTINS / SPEC).read_text()
        # The test that the copy is the source is the one thing a mutant breaks
        # by being one.
        spec, n = re.subn(r'\n  test\("the fixture matches.*?\n  end\n', "\n", spec, flags=re.S)
        assert n == 1, "the copy's own test moved: mutate_sl.py must leave it out"
        (work / SPEC).write_text(spec)
        new = lines[:i] + [line] + lines[i + 1 :]
        (work / FIXTURE).write_text("\n".join(new) + "\n")
        shutil.copy(ROOT / ".env.test", work)
        try:
            run = subprocess.run(
                [soli, "test", SPEC, "--no-coverage"],
                cwd=work,
                capture_output=True,
                timeout=60,
            )
        except subprocess.TimeoutExpired:
            return True
        return run.returncode != 0


def main():
    args = argparse.ArgumentParser()
    args.add_argument("soli")
    args.add_argument("--jobs", type=int, default=8)
    args.add_argument("--only", type=int, help="a line of the fixture")
    args = args.parse_args()
    soli = str(pathlib.Path(args.soli).resolve())
    lines = (BUILTINS / FIXTURE).read_text().splitlines()
    if seen(soli, lines, 0, lines[0]):
        sys.exit("the specs fail without any mutant")
    todo = [m for m in mutants(lines) if args.only in (None, m[0] + 1)]
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        verdicts = list(pool.map(lambda m: seen(soli, lines, m[0], m[2]), todo))
    known = {}
    if KNOWN.exists():
        for row in KNOWN.read_text().splitlines():
            if row and not row.startswith("#"):
                name, _, reason = row.partition("\t")
                known[name] = reason
    # By the text of the line, not its number: editing above moves nothing.
    missed = {f"{lines[i].strip()} | {what}" for (i, what, _), ok in zip(todo, verdicts) if not ok}
    new = sorted(missed - set(known))
    gone = [] if args.only else sorted(set(known) - missed)
    unexplained = [name for name, reason in known.items() if not reason]
    for name in new:
        print(f"not seen: {name}")
    for name in gone:
        print(f"seen now, take it out of {KNOWN.name}: {name}")
    for name in unexplained:
        print(f"listed without a reason: {name}")
    print(f"{len(todo)} mutants, {len(missed)} not seen ({len(new)} unlisted)")
    sys.exit(bool(new or gone or unexplained))


if __name__ == "__main__":
    main()
