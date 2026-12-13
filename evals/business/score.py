"""Offline pilot metrics. No agent, network or credentials required."""
import argparse
import json
import sys
from pathlib import Path
from collections import defaultdict

def summarize(rows, runs=None):
    tasks = {item["id"] for item in json.loads(Path(__file__).with_name("tasks.json").read_text())}
    if runs is not None and not 1 <= runs <= 10000:
        raise ValueError("invalid run count")
    groups = defaultdict(list)
    seen = set()
    for row in rows:
        key = (row["config"], row["task"], row["run"])
        if not all(isinstance(s, str) and s.strip() for s in key[:2]):
            raise ValueError(key)
        if type(key[2]) is not int or key[2] < 1 or key in seen:
            raise ValueError(key)
        if key[1] not in tasks or (runs is not None and key[2] > runs):
            raise ValueError(key)
        seen.add(key)
        if row["status"] not in ("infra", "missing", "graded"):
            raise ValueError(key)
        if row["status"] == "graded":
            flags = ("first", "final", "human", "critical", "visible_ok", "hidden_ok")
            if any(type(row[k]) is not bool for k in flags):
                raise ValueError(key)
            if row["final"] != (row["hidden_ok"] and not row["critical"] and not row["human"]):
                raise ValueError(key)
            n = row["tokens"]
            if n is not None and (type(n) is not int or n < 0):
                raise ValueError(key)
        groups[key[0]].append(row)
    if not groups:
        raise ValueError("empty input")
    result = {}
    for name, trials in groups.items():
        if runs is not None:
            trials.extend({"task": task, "run": trial, "status": "missing"}
                          for task in sorted(tasks) for trial in range(1, runs + 1)
                          if (name, task, trial) not in seen)
        result[name] = metrics(trials)
        result[name]["by_task"] = {
            task: metrics([r for r in trials if r["task"] == task])
            for task in sorted({r["task"] for r in trials})
        }
    return result

def metrics(rows):
    valid = [r for r in rows if r["status"] == "graded"]
    size = len(valid)
    wins = sum(r["final"] for r in valid)
    complete = all(r["tokens"] is not None for r in valid)
    return {
        "graded": size,
        "infra": sum(r["status"] == "infra" for r in rows),
        "missing": sum(r["status"] == "missing" for r in rows),
        **{k + "_rate": sum(r[k] for r in valid) / size if size else None
           for k in ("first", "final", "human")},
        "critical_failures": sum(r["critical"] for r in valid),
        "false_green": sum(r["visible_ok"] and (not r["hidden_ok"] or r["critical"]) for r in valid),
        "tokens_per_success": sum(r["tokens"] for r in valid) / wins if wins and complete else None,
    }

def read(path):
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]

def self_test():
    base = Path(__file__).parent
    tasks = json.loads((base / "tasks.json").read_text())
    assert len({t["id"] for t in tasks}) == len(tasks) == 12
    assert all(t[k].strip() for t in tasks for k in ("prompt","fixture","oracle","mutant"))
    rows = read(base / "example.jsonl")
    planned = summarize(rows, runs=5)["demo"]
    assert planned["missing"] == 57
    assert planned["by_task"]["report-period"]["missing"] == 5
    m = summarize(rows)["demo"]
    assert m["tokens_per_success"] == 180 and m["final_rate"] == .5
    assert m["missing"] == m["infra"] == 1
    assert metrics(rows[2:])["first_rate"] is None
    assert metrics([dict(rows[0], tokens=None)])["tokens_per_success"] is None
    assert metrics([dict(rows[1], human=False)])["false_green"] == 1
    for bad in ([rows[0]]*2, [dict(rows[0],critical=True)], [dict(rows[0],tokens=-1)], []):
        try:
            summarize(bad)
        except ValueError:
            continue
        raise AssertionError(bad)
    print("OK: 12 task specifications and synthetic scoring controls")

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--runs", type=int, help="expected trials per task and observed configuration")
    parser.add_argument("trials", type=Path, nargs="?")
    args = parser.parse_args()
    if args.self_test:
        if not __debug__:
            sys.exit("self-test requires assertions")
        self_test()
    elif args.trials:
        try:
            print(json.dumps(summarize(read(args.trials), args.runs), indent=2))
        except (ValueError, KeyError, TypeError, OSError):
            parser.error("invalid or unreadable trial matrix")
    else:
        parser.error("provide a JSONL file or --self-test")
