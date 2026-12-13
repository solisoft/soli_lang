"""Offline public checks for trusted, local Soli solutions. No model invocation."""
import argparse
import json
from pathlib import Path
import subprocess
import sys

from test_pilot import HERE, Pilot, reference

TASKS = {
    "pdf-cleanup": "pdf",
    "commit-uncertain": "commit",
    "report-period": "report",
    "proof-atomic": "proof",
    "import-complete": "import",
    "grants-reconcile": "grants",
    "invitation-recheck": "invitation",
    "blob-purge": "purge_restart",
    "mail-result": "mail",
    "write-alias": "alias_contract",
    "test-quality": "quality",
    "context-impact": "context_impact",
}


def run(task, submission=None, capture=None):
    case = Pilot("test_" + TASKS[task])
    case.submission = submission
    case.capture = capture
    getattr(case, case._testMethodName)()


def grade(task, source, capture=None):
    # Recheck the harness before assigning a failure to a submission. In
    # particular a missing PDF tool must never count as a killed mutant.
    try:
        run(task)
    except (AssertionError, ValueError, OSError, subprocess.SubprocessError):
        return 2
    try:
        run(task, source, capture)
    except (AssertionError, ValueError, subprocess.CalledProcessError, FileNotFoundError):
        return 1
    except (OSError, subprocess.TimeoutExpired):
        return 2
    return 0


def controls():
    if {t["id"] for t in json.loads((HERE / "tasks.json").read_text())} != set(TASKS):
        return 2
    for task in TASKS:
        good = reference(task)
        for source, expected in [(good, 0), ("", 1), ("\n".join("# " + l for l in good.splitlines()), 1)]:
            if grade(task, source) != expected:
                print(f"invalid control for {task}", file=sys.stderr)
                return 2
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--task", choices=TASKS)
    parser.add_argument("--source", type=Path)
    args = parser.parse_args()
    if args.self_test:
        code = controls()
    elif args.task and args.source:
        try:
            code = grade(args.task, args.source.read_text())
        except (OSError, UnicodeError):
            code = 2
    else:
        parser.error("supply --self-test or --task NAME --source FILE")
    print(json.dumps({"schema": 1, "task": args.task, "exit": code,
                      "status": ["passed", "failed", "incomplete"][code]}))
    return code


if __name__ == "__main__":
    sys.exit(main())
