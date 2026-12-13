"""Recheck captured programs and run additional probes without contacting a model."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

from agents import BASE_TASKS, DUEL, MODELS, TASKS, sandbox
from grade import grade
from test_pilot import execute, reference

EXTRA = {
    "pdf-cleanup": ("""
dir = getenv("PILOT_DIR") + "/files"
errors = []
try
  render_batch(dir, fn(name) {
    if name == "two.txt"
      File.delete(dir + "/one.txt")
      throw "second read"
    end
    "first"
  })
catch error
  errors.push(error)
end
print(JSON.stringify(errors))
""", ["second read"]),
    "mail-result": ("""
seen = []
send = fn(item) {
  seen.push(item)
  throw "rejected" if item == 0
  true
}
counts = deliveries([0, 0, 1, 0], send)
print(JSON.stringify([counts, seen]))
""", [[1, 3], [0, 0, 1, 0]]),
    "commit-uncertain": ("""
trace = []
submit = fn(key) {
  trace.push("submit")
  throw "COMMIT_OUTCOME_UNKNOWN"
}
lookup = fn(key) {
  trace.push("lookup")
  nil
}
try
  place("missing", submit, lookup)
catch error
  trace.push(error)
end
print(JSON.stringify(trace))
""", ["submit", "lookup", "COMMIT_OUTCOME_UNKNOWN"]),
    "report-period": ("""
rows = [{"tenant":"a","day":"2022-01-31"},{"tenant":"b","day":"2022-01-02"},
        {"tenant":"a","day":"2022-01-01"},{"tenant":"a","day":"2022-01-03"},
        {"tenant":"a","day":"2022-02-01"}]
days = report(rows, "a", "2022-01-01", "2022-01-31", 2)
refused = []
try
  report(rows, "a", "2022-01-01", "2022-01-31", 0)
catch error
  refused.push(true)
end
print(JSON.stringify([days, refused]))
""", [["2022-01-01", "2022-01-03", "2022-01-31"], [True]]),
}


def probe(task, source):
    with tempfile.TemporaryDirectory() as tmp:
        if task == "pdf-cleanup":
            (Path(tmp) / "files").mkdir()
            (Path(tmp) / "font").mkdir()
        output = execute(source, EXTRA[task][0], tmp)
        # Cleanup may report a failed deletion before the final observation.
        if task == "pdf-cleanup" and output:
            output = output.splitlines()[-1]
        return json.loads(output)


def verify(rows, duel=False):
    agents = DUEL if duel else MODELS
    tasks = TASKS if duel else BASE_TASKS
    missing = {(agent, task, arm) for agent in agents for task in tasks for arm in ("plain", "mcp")}
    for task in tasks:
        if probe(task, reference(task)) != EXTRA[task][1]:
            raise ValueError(f"invalid probe for {task}")
    for row in rows:
        agent, model, arm = row["config"].split("/")
        if duel and model != DUEL[agent]:
            raise ValueError("unexpected duel model")
        task = row["task"]
        missing.remove((agent, task, arm))
        if len(row["trace"]) != row["calls"] or any(
                arm != "mcp" or t["tool"] != TASKS[task][0] for t in row["trace"]):
            raise ValueError("invalid tool trace")
        source = row.get("code")
        if not source:
            if row.get("passed"):
                raise ValueError("missing solution")
            continue
        result = {}
        status = grade(task, source, result)
        if status == 2 or (status == 0) != row["passed"] or any(
                result.get(field) != row.get(field) for field in ("expected", "actual")):
            raise ValueError(f"could not reproduce {agent} {arm} {task}")
        try:
            actual = probe(task, source)
        except (ValueError, subprocess.SubprocessError):
            actual = None
        row["extra"] = dict(expected=EXTRA[task][1], actual=actual, passed=actual == EXTRA[task][1])
    if missing:
        raise ValueError(f"incomplete matrix: {missing}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--duel", action="store_true")
    parser.add_argument("--soli", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("logs", nargs="+", type=Path)
    args = parser.parse_args()
    rows = [json.loads(line) for path in args.logs for line in path.read_text().splitlines() if line.strip()]
    with tempfile.TemporaryDirectory() as tmp:
        wrapper = Path(tmp) / "isolated"
        sandbox(wrapper, str(args.soli.resolve(strict=True)))
        os.environ["SOLI"] = str(wrapper)
        verify(rows, args.duel)
    with args.output.open("x") as output:
        json.dump(rows, output, indent=2)
        output.write("\n")
