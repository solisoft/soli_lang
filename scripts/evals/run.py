#!/usr/bin/env python3
"""Agents on Soli — copy fixture, run a frozen CLI, grade with soli.

Runners (first board):
  claude    — `claude -p` (Claude Code)
  opencode  — `opencode run` with DeepSeek (opencode/deepseek-v4-flash-free)
  grok      — `grok -p` / `--single` (Grok Build)

  python3 scripts/evals/run.py --list
  python3 scripts/evals/run.py --grade-fixture
  python3 scripts/evals/run.py --dry-run --models claude,opencode,grok --tasks hello-world --runs 1
  python3 scripts/evals/run.py --models claude,opencode,grok --tasks hello-world --runs 1
  python3 scripts/evals/run.py --models claude,opencode,grok --out www/data/ai_evals.json

Does not invent scores. Missing token/cost from a CLI is stored as null.
"""

from __future__ import annotations

import argparse
from html.parser import HTMLParser
from contextlib import closing, contextmanager
import re
import secrets
import socket
import sqlite3
import tempfile
import json
import os
import shutil
import statistics
import subprocess
import sys
import time
from datetime import date, datetime, timezone
from pathlib import Path
from shutil import which

ROOT = Path(__file__).resolve().parents[2]
APP = ROOT / "evals" / "app"
TASKS = ROOT / "evals" / "tasks"
HARNESS = "soli-evals/0.4"
DEFAULT_RUNS = 3
DEFAULT_TIMEOUT = 600

RUNNERS = {
    "claude": {
        "id": "claude-code",
        "label": "Claude Code",
        "bin": "claude",
        "model": os.environ.get("SOLI_EVALS_CLAUDE_MODEL", "sonnet"),
    },
    "opencode": {
        "id": "opencode-deepseek",
        "label": "OpenCode (DeepSeek)",
        "bin": "opencode",
        "model": os.environ.get(
            "SOLI_EVALS_OPENCODE_MODEL", "opencode/deepseek-v4-flash-free"
        ),
    },
    "grok": {
        "id": "grok-build",
        "label": "Grok Build",
        "bin": "grok",
        "model": os.environ.get("SOLI_EVALS_GROK_MODEL", "grok-4.6"),
    },
}


def task_slugs() -> list[str]:
    return sorted(p.name for p in TASKS.iterdir() if p.is_dir())


def run(cmd: list[str], cwd: Path, timeout: int | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        cwd=cwd,
        text=True,
        capture_output=True,
        timeout=timeout,
    )


def copy_fixture(dest: Path) -> None:
    if dest.exists():
        shutil.rmtree(dest)
    shutil.copytree(APP, dest, ignore=shutil.ignore_patterns(".git"))


def copy_hidden(task: str, dest: Path) -> None:
    hidden = TASKS / task / "hidden"
    target = dest / "hidden"
    if target.exists():
        shutil.rmtree(target)
    shutil.copytree(hidden, target)


def wrap_prompt(task: str) -> str:
    body = (TASKS / task / "prompt.md").read_text()
    return f"""You are editing a small Soli MVC app in the current working directory.
Soli files use the .sl extension. Views use .html.slv.
Implement ONLY the task below. Do not add unrelated files or a README.
Do not invent SDBQL. Prefer hash .where({{...}}) when querying.
Do not run a long-lived server. You may run `soli lint` on files you edit.
When the task is done, stop.

# Task ({task})

{body}
"""


def api_hits(task: str, dest: Path) -> tuple[int, int]:
    expect = (TASKS / task / "expect.md").read_text()
    needles = [
        line[2:].strip().strip("`")
        for line in expect.splitlines()
        if line.startswith("- `") and "`" in line[2:]
    ]
    blob = ""
    for path in dest.rglob("*"):
        if not path.is_file() or path.suffix not in {".sl", ".slv", ".md"}:
            continue
        if "hidden" in path.parts:
            continue
        if path.name.startswith(".soli-eval"):
            continue
        try:
            blob += path.read_text(errors="ignore")
        except OSError:
            pass
    if not needles:
        return 0, 0
    hits = sum(1 for n in needles if n in blob)
    return hits, len(needles)


@contextmanager
def test_database(root: Path):
    """Use a new local server for each grade, including the fixture smoke test."""
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    password = secrets.token_hex(24)
    env = dict(PATH=os.environ["PATH"], HOME=str(root), SOLIDB_ADMIN_PASSWORD=password)
    proc = subprocess.Popen(
        ["solidb", "--host", "127.0.0.1", "--port", str(port), "--data-dir", str(root / "db")],
        cwd=root, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        for _ in range(100):
            if proc.poll() is not None:
                raise RuntimeError("temporary SoliDB exited on startup")
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=.2):
                    break
            except OSError:
                time.sleep(.1)
        else:
            raise RuntimeError("temporary SoliDB did not start")
        host = f"http://127.0.0.1:{port}"
        yield dict(PATH=env["PATH"], HOME=str(root), SOLIDB_USERNAME="admin",
                   SOLIDB_PASSWORD=password, SOLIDB_HOST=host, SOLI_TEST_SOLIDB_HOST=host,
                   SOLIDB_DATABASE="soli_eval_test")
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


def transcript(result):
    return re.sub(r"\x1b\[[0-9;]*[mK]", "", result.stdout + result.stderr)


def run_specs(dest, env, target):
    return subprocess.run(
        ["soli", "test", target, "--strict", "--max-pending", "0", "--require-assertions",
         "--no-coverage", "--jobs", "1"],
        env=env, cwd=dest, capture_output=True, text=True, timeout=60,
    )


def code_only(source):
    """Mask quoted text and comments while preserving offsets for the mutation."""
    return re.sub(r"""(?s:\"\"\".*?\"\"\")|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|(?:\#|//)[^\n]*""",
                  lambda match: " " * len(match.group()), source)


def install_probe_route(task, app):
    if task == "hello-world" and (app / "app/hello.sl").is_file():
        # Imports are confined to the directory holding the spec.
        shutil.copyfile(app / "app/hello.sl", app / "hidden/hello.sl")
    # These tasks specify actions, not routing. Exercise them via a private
    # fixture route in the grading copy, without requiring extra candidate work.
    if task in ("hash-where", "unless-guard", "form-permit", "job-enqueue"):
        with (app / "config/routes.sl").open("a") as routes:
            if task in ("hash-where", "unless-guard"):
                routes.write('\nget("/eval-orders", "orders#index")\n')
            else:
                routes.write('\npost("/eval-create", "orders#create")\n')


def action_contract(task, app, env):
    """Use formatter indentation to bound the action and its nested block."""
    path = app / "app/controllers/orders_controller.sl"
    source = path.read_text()
    if task == "unless-guard":
        # A comment keeps fmt from folding a one-line body into a postfix
        # guard. Insert it only at real block headers in this scratch string.
        for header in reversed(list(re.finditer(r"(?m)^[ \t]*unless\b.*$", code_only(source)))):
            source = source[:header.end()] + "\n# keep block" + source[header.end():]
    fmt = subprocess.run(["soli", "fmt", "--stdin"], input=source, text=True,
                         capture_output=True, timeout=15, cwd=app, env=env)
    if fmt.returncode:
        return False
    code = code_only(fmt.stdout)
    klass = re.search(r"(?ms)^class OrdersController\b.*?^end\b", code)
    if not klass:
        return False
    name = "index" if task == "unless-guard" else "ask"
    action = re.search(rf"(?ms)^  def {name}\b[^\n]*\n(.*?)^  end\b", klass.group())
    if not action:
        return False
    body = action[1]
    if task == "unless-guard":
        guard = re.search(r"(?ms)^    unless ([^\n]+)\n(.*?)^    end\b", body)
        if not guard:
            return False
        start = klass.start() + action.start(1) + guard.start(1)
        condition = fmt.stdout[start:start + len(guard[1])]
        if not re.search(r"""params\[\s*["']q["']\s*\]""", condition):
            return False
        # The fixture already returns an empty list. Verify that the missing-q
        # request actually takes this guard, even if the fallback is unchanged.
        if not re.search(r"\brender_json\s*\(", guard[2]):
            return False
        pos = klass.start() + action.start(1) + guard.start(2)
        marker = secrets.token_hex(12)
        path.write_text(fmt.stdout[:pos] + '      return render_json({"orders": ["' + marker + '"]})\n'
                        + fmt.stdout[pos:])
        probe = app / "hidden/guard_probe_spec.sl"
        probe.write_text('describe("index guard") do\n  test("takes guard") do\n'
                         '    assert_eq(res_json(get("/eval-orders")), {"orders": ["' + marker + '"]})\n'
                         '    assert_not(res_json(get("/eval-orders?q=probe")) == {"orders": ["' + marker + '"]})\n'
                         '  end\nend\n')
        return run_specs(app, env, str(probe.relative_to(app))).returncode == 0
    stream = re.search(
        r"(?ms)^    (?:return )?sse\([^\n]*?\) (?:do|\{) \|(\w+)\|(.*?)(?:^    end\b|\})", body)
    if not stream or not re.search(rf"\b{re.escape(stream[1])}\.llm_stream\s*\(", stream[2]):
        return False
    # Exercise the actual control flow with a local emitter. Keep literals
    # intact and replace just the SSE call in the formatted action.
    start = klass.start() + action.start()
    method = fmt.stdout[start:start + len(action.group())]
    offset = action.start(1) - action.start() + stream.start() + stream.group().index("sse")
    method = method[:offset] + "probe_sse" + method[offset + 3:]
    marker = secrets.token_hex(16)
    probe = app / "hidden/stream_probe.sl"
    probe.write_text(f"""class ProbeSink
  def llm_stream(system, prompt)
    print("{marker}")
    "reply"
  end
end
def probe_sse(req, &block)
  block(ProbeSink.new())
end
{method}
ask({{}})
""")
    result = subprocess.run(["soli", str(probe)], cwd=app, env=env, text=True,
                            capture_output=True, timeout=15)
    return result.returncode == 0 and marker in result.stdout.splitlines()


class ValidationPage(HTMLParser):
    """Check rendered markup, ignoring hidden subtrees and separating field labels."""

    def __init__(self):
        super().__init__()
        self.hidden = []
        self.text = []
        self.form = self.email = False

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        style = attrs.get("style") or ""
        hidden = (tag in {"template", "script", "style", "head"} or "hidden" in attrs
                  or re.search(r"(?:^|;)\s*(?:display\s*:\s*none|visibility\s*:\s*hidden)\b", style))
        if self.hidden or hidden:
            if tag not in {"area", "base", "br", "col", "embed", "hr", "img", "input",
                           "link", "meta", "param", "source", "track", "wbr"}:
                self.hidden.append(tag)
            return
        if tag == "form":
            self.form = True
        if tag == "input" and attrs.get("name") == "email" and attrs.get("type") != "hidden":
            self.email = True
        if tag in {"label", "p", "div", "li", "form", "input", "br", "section"}:
            self.text.append("|")

    def handle_endtag(self, tag):
        if self.hidden:
            if self.hidden[-1] == tag:
                self.hidden.pop()
        elif tag in {"label", "p", "div", "li", "form", "section"}:
            self.text.append("|")

    def handle_data(self, data):
        if not self.hidden:
            self.text.append(data)

    def valid(self, path):
        if not path.is_file():
            return False
        self.feed(path.read_text())
        self.close()
        problem = r"(blank|required|missing|empty|invalid|obligatoire|vide|requis)"
        text = " ".join("".join(self.text).split())
        return self.form and self.email and re.search(
            rf"email[^|]{{0,60}}{problem}|{problem}[^|]{{0,60}}email", text)


def source_contract(task, app, env):
    """Check explicitly required syntax separately from API adoption metrics."""
    def code(path):
        file = app / path
        return code_only(file.read_text()) if file.is_file() else ""

    controller = code("app/controllers/orders_controller.sl")
    routes = code("config/routes.sl")
    if task == "column-sti":
        return re.search(r"\btable\b", code("app/models/payment.sl"))
    if task == "csrf-webhook":
        src = (app / "config/routes.sl").read_text()
        skips = list(re.finditer(r"\bskip_csrf\b", routes))
        return (len(skips) == 1 and not re.search(r"\bskip_csrf\b", controller)
                and re.match(r"""skip_csrf\s*\(\s*["']/webhooks/stripe["']\s*\)""",
                             src[skips[0].start():]) and re.search(r"\bdef\s+webhook\b", controller))
    if task == "scaffold-resource":
        return re.search(r"\bresources\s*\(", routes)
    if task == "validation":
        return (re.search(r"\bvalidates\b", code("app/models/order.sl"))
                and all(ValidationPage().valid(app / "hidden" / file)
                        for file in ("missing.html", "empty.html")))
    if task in ("unless-guard", "llm-stream"):
        return bool(controller) and action_contract(task, app, env)
    patterns = {
        "form-permit": r"\bpermit\b",
        "hash-where": r"\bOrder\s*\.\s*where\s*\(\s*\{",
        "job-enqueue": r"\bNotifyJob\s*\.\s*perform_later\b",
    }
    return task not in patterns or re.search(patterns[task], controller)


def grade_spec(dest, env):
    path = dest / "tests/orders_spec.sl"
    if not path.is_file():
        return False, "missing tests/orders_spec.sl"
    source = path.read_text()
    code = code_only(source)
    if not all(re.search(rf"\b{name}\s*\(", code) for name in ("describe", "test", "assert_eq")):
        return False, "expected describe, test and assert_eq in executable code"
    addition = re.compile(r"(?<![\w.])1\s*\+\s*1(?![\w.])")
    if not addition.search(code):
        return False, "missing 1 + 1"
    result = run_specs(dest, env, str(path.relative_to(dest)))
    if result.returncode:
        return False, transcript(result)
    # Mutate only in the disposable grading copy. A compilation failure or
    # an unrelated exception is not evidence that the assertion caught it.
    mutant = list(source)
    for match in addition.finditer(code):
        mutant[match.end() - 1] = "2"
    path.write_text("".join(mutant))
    result = run_specs(dest, env, str(path.relative_to(dest)))
    output = transcript(result)
    detected = result.returncode == 1 and re.search(r"expected (?:2, got 3|3, got 2)\b", output)
    return bool(detected), "mutation detected" if detected else "mutation not detected\n" + output


def grade_task(task: str, dest: Path) -> dict:
    fixture = task == "fixture"
    hits, total = (0, 0) if fixture else api_hits(task, dest)
    result = dict(task=task, passed=False, status="infra_error", lint_ok=False, test_ok=False,
                  api_hits=hits, api_total=total, lint_stderr="", test_stderr="")
    try:
        with tempfile.TemporaryDirectory(prefix="soli-grade-") as tmp:
            root = Path(tmp)
            app = root / "app"
            shutil.copytree(dest, app, ignore=shutil.ignore_patterns(".git", ".env*", "hidden"))
            shutil.copyfile(APP / ".env.test", app / ".env.test")
            if not fixture:
                copy_hidden(task, app)
                install_probe_route(task, app)
            # Run the submitted test only against the original fixture. A
            # modified helper cannot replace assertions in the reference app.
            if task == "test-spec" and (app / "tests/orders_spec.sl").is_file():
                candidate = (app / "tests/orders_spec.sl").read_bytes()
                copy_fixture(app)
                (app / "tests/orders_spec.sl").write_bytes(candidate)
                copy_hidden(task, app)
            with test_database(root) as env:
                if task == "column-sti":
                    database = root / "payments.sqlite"
                    with closing(sqlite3.connect(database)) as db, db:
                        db.execute("CREATE TABLE payments (id INTEGER PRIMARY KEY, type TEXT, total INTEGER)")
                    env.update(SOLI_DB_ADAPTER="sqlite", DATABASE_URL=f"sqlite://{database}")
                lint = subprocess.run(["soli", "lint"], cwd=app, env=env, text=True,
                                      capture_output=True, timeout=30)
                result.update(lint_ok=lint.returncode == 0, lint_stderr=transcript(lint)[-2000:])
                test = run_specs(app, env, "tests" if fixture else "hidden")
                ok, details = test.returncode == 0, transcript(test)
                if ok and not source_contract(task, app, env):
                    ok, details = False, "required API or syntax missing from executable code"
                if ok and task == "test-spec":
                    ok, details = grade_spec(app, env)
                result.update(test_ok=ok, test_stderr=details[-3000:])
                if test.returncode and re.search(
                    r"(?i)failed to (?:connect to|reset|create) .*database|connection refused|failed to authenticate",
                    details,
                ):
                    return result
                result["passed"] = result["lint_ok"] and ok
                result["status"] = "passed" if result["passed"] else "failed"
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as exc:
        result["test_stderr"] = str(exc)
    return result


def grade_fixture() -> int:
    result = grade_task("fixture", APP)
    print(json.dumps(result, indent=2))
    return grade_exit(result)


def grade_exit(result):
    return 2 if result["status"] == "infra_error" else int(not result["passed"])


def empty_board() -> dict:
    return {
        "generated_at": None,
        "harness": HARNESS,
        "runs_per_model": DEFAULT_RUNS,
        "task_count": len(task_slugs()),
        "tasks": task_slugs(),
        "runners": {k: {"id": v["id"], "model": v["model"]} for k, v in RUNNERS.items()},
        "models": [],
        "evaluations": [],
        "note": "No paid run committed yet. Do not invent scores.",
    }


def _walk_nums(obj, keys: set[str]) -> list[float]:
    found: list[float] = []
    if isinstance(obj, dict):
        for k, v in obj.items():
            if k in keys and isinstance(v, (int, float)):
                found.append(float(v))
            found.extend(_walk_nums(v, keys))
    elif isinstance(obj, list):
        for item in obj:
            found.extend(_walk_nums(item, keys))
    return found


def _first_str(obj, keys: set[str]) -> str | None:
    if isinstance(obj, dict):
        for k, v in obj.items():
            if k in keys and isinstance(v, str) and v:
                return v
            got = _first_str(v, keys)
            if got:
                return got
    elif isinstance(obj, list):
        for item in obj:
            got = _first_str(item, keys)
            if got:
                return got
    return None


def parse_json_blobs(text: str) -> list[object]:
    blobs: list[object] = []
    text = text.strip()
    if not text:
        return blobs
    try:
        blobs.append(json.loads(text))
        return blobs
    except json.JSONDecodeError:
        pass
    for line in text.splitlines():
        line = line.strip()
        if not line or line[0] not in "{[":
            continue
        try:
            blobs.append(json.loads(line))
        except json.JSONDecodeError:
            continue
    return blobs


def extract_usage(stdout: str, stderr: str) -> dict:
    tokens = None
    cost = None
    model = None
    for blob in parse_json_blobs(stdout) + parse_json_blobs(stderr):
        if model is None:
            model = _first_str(blob, {"model", "model_id", "modelID"})
        ins = _walk_nums(blob, {"input_tokens", "inputTokens", "prompt_tokens"})
        outs = _walk_nums(
            blob, {"output_tokens", "outputTokens", "completion_tokens"}
        )
        totals = _walk_nums(blob, {"total_tokens", "totalTokens", "tokens"})
        costs = _walk_nums(blob, {"total_cost_usd", "cost_usd", "cost", "total_cost"})
        if ins or outs:
            tokens = (sum(ins) if ins else 0) + (sum(outs) if outs else 0)
        elif totals:
            tokens = max(totals)
        if costs:
            # CLI-reported USD only; ignore huge "cost" that looks like tokens
            usd = [c for c in costs if 0 <= c < 100]
            if usd:
                cost = max(usd)
    return {"tokens": tokens, "cost_usd": cost, "reported_model": model}


def runner_cmd(name: str, dest: Path, prompt_path: Path, prompt: str) -> list[str]:
    spec = RUNNERS[name]
    model = spec["model"]
    if name == "claude":
        return [
            spec["bin"],
            "-p",
            prompt,
            "--output-format",
            "json",
            "--dangerously-skip-permissions",
            "--model",
            model,
        ]
    if name == "opencode":
        return [
            spec["bin"],
            "run",
            "--dir",
            str(dest),
            "--format",
            "json",
            "--dangerously-skip-permissions",
            "-m",
            model,
            prompt,
        ]
    if name == "grok":
        return [
            spec["bin"],
            "--cwd",
            str(dest),
            "--always-approve",
            "--output-format",
            "json",
            "--max-turns",
            "25",
            "--model",
            model,
            "--prompt-file",
            str(prompt_path),
        ]
    raise KeyError(name)


def invoke_runner(name: str, dest: Path, prompt: str, timeout: int) -> dict:
    spec = RUNNERS[name]
    bin_path = which(spec["bin"])
    if not bin_path:
        return {
            "ok": False,
            "error": f"{spec['bin']} not on PATH",
            "tokens": None,
            "cost_usd": None,
            "reported_model": None,
            "exit": None,
            "stdout_tail": "",
            "stderr_tail": "",
        }
    prompt_path = dest / ".soli-eval-prompt.md"
    prompt_path.write_text(prompt)
    cmd = runner_cmd(name, dest, prompt_path, prompt)
    try:
        proc = run(cmd, dest, timeout=timeout)
        usage = extract_usage(proc.stdout or "", proc.stderr or "")
        return {
            "ok": proc.returncode == 0,
            "error": None if proc.returncode == 0 else f"exit {proc.returncode}",
            "exit": proc.returncode,
            "tokens": usage["tokens"],
            "cost_usd": usage["cost_usd"],
            "reported_model": usage["reported_model"],
            "stdout_tail": (proc.stdout or "")[-3000:],
            "stderr_tail": (proc.stderr or "")[-3000:],
        }
    except subprocess.TimeoutExpired:
        return {
            "ok": False,
            "error": f"timeout after {timeout}s",
            "tokens": None,
            "cost_usd": None,
            "reported_model": None,
            "exit": None,
            "stdout_tail": "",
            "stderr_tail": "",
        }
    finally:
        if prompt_path.exists():
            prompt_path.unlink()


def median(values: list[float]) -> float | None:
    if not values:
        return None
    return float(statistics.median(values))


def mean(values: list[float]) -> float | None:
    if not values:
        return None
    return float(statistics.mean(values))


def aggregate(model_names: list[str], evaluations: list[dict]) -> list[dict]:
    models_out = []
    for name in model_names:
        rows = [e for e in evaluations if e["runner"] == name]
        if not rows:
            continue
        spec = RUNNERS[name]
        n = len(rows)
        passes = sum(1 for e in rows if e["passed"])
        recalls = [
            e["api_hits"] / e["api_total"]
            for e in rows
            if e["api_total"]
        ]
        token_vals = [e["tokens"] for e in rows if e["tokens"] is not None]
        cost_vals = [e["cost_usd"] for e in rows if e["cost_usd"] is not None]
        speed_vals = [e["speed_s"] for e in rows]
        models_out.append(
            {
                "id": spec["id"],
                "label": spec["label"],
                "runner": name,
                "model": spec["model"],
                "accuracy": round(passes / n, 4) if n else None,
                "speed_s": round(median(speed_vals) or 0, 1),
                "tokens": round(mean(token_vals), 0) if token_vals else None,
                "cost_usd": round(mean(cost_vals), 4) if cost_vals else None,
                "api_recall": round(mean(recalls), 4) if recalls else None,
                "n": n,
                "passes": passes,
            }
        )
    return models_out


def write_board(
    out: Path,
    model_names: list[str],
    tasks: list[str],
    runs: int,
    evaluations: list[dict],
    note: str,
) -> None:
    board = {
        "generated_at": datetime.now(timezone.utc).date().isoformat(),
        "harness": HARNESS,
        "runs_per_model": runs,
        "task_count": len(tasks),
        "tasks": tasks,
        "runners": {
            k: {"id": RUNNERS[k]["id"], "model": RUNNERS[k]["model"]}
            for k in model_names
        },
        "models": aggregate(model_names, evaluations),
        "evaluations": evaluations,
        "note": note,
    }
    out.parent.mkdir(parents=True, exist_ok=True)
    tmp = out.with_suffix(out.suffix + ".tmp")
    tmp.write_text(json.dumps(board, indent=2) + "\n")
    tmp.replace(out)


def run_board(
    model_names: list[str],
    tasks: list[str],
    runs: int,
    out: Path,
    dry_run: bool,
    timeout: int,
    keep: bool,
) -> int:
    unknown = [m for m in model_names if m not in RUNNERS]
    if unknown:
        print(f"unknown runners: {unknown}. Known: {list(RUNNERS)}", file=sys.stderr)
        return 2
    missing_tasks = [t for t in tasks if t not in task_slugs()]
    if missing_tasks:
        print(f"unknown tasks: {missing_tasks}", file=sys.stderr)
        return 2

    evaluations: list[dict] = []
    print(
        f"harness {HARNESS}: {len(model_names)} runners × {len(tasks)} tasks × {runs} runs",
        file=sys.stderr,
    )

    for name in model_names:
        spec = RUNNERS[name]
        if dry_run:
            dest = Path("/tmp/soli-evals/_dry")
            prompt = wrap_prompt(tasks[0])
            prompt_path = dest / ".soli-eval-prompt.md"
            print(f"# {name} ({spec['id']}, model={spec['model']})")
            print(" ".join(runner_cmd(name, dest, prompt_path, prompt)[:8]), "...")
            continue
        if not which(spec["bin"]):
            print(f"skip {name}: {spec['bin']} not on PATH", file=sys.stderr)
            continue
        for task in tasks:
            for n in range(1, runs + 1):
                dest = Path(f"/tmp/soli-evals/{name}/{task}/{n}")
                print(f"→ {name} {task} run {n}/{runs}  ({dest})", file=sys.stderr)
                copy_fixture(dest)
                prompt = wrap_prompt(task)
                started = time.monotonic()
                agent = invoke_runner(name, dest, prompt, timeout)
                elapsed = time.monotonic() - started
                grade = grade_task(task, dest)
                if grade["status"] == "infra_error":
                    raise RuntimeError(grade["test_stderr"])
                row = {
                    "runner": name,
                    "id": spec["id"],
                    "model": spec["model"],
                    "reported_model": agent["reported_model"],
                    "task": task,
                    "run": n,
                    "passed": grade["passed"] and agent["error"] != f"timeout after {timeout}s",
                    "lint_ok": grade["lint_ok"],
                    "test_ok": grade["test_ok"],
                    "agent_ok": agent["ok"],
                    "agent_error": agent["error"],
                    "speed_s": round(elapsed, 2),
                    "tokens": agent["tokens"],
                    "cost_usd": agent["cost_usd"],
                    "api_hits": grade["api_hits"],
                    "api_total": grade["api_total"],
                }
                # A refusal / crash is a fail even if leftover files happen to lint.
                if not agent["ok"]:
                    row["passed"] = False
                evaluations.append(row)
                status = "PASS" if row["passed"] else "FAIL"
                print(
                    f"  {status}  {elapsed:.1f}s  tokens={agent['tokens']}  cost={agent['cost_usd']}",
                    file=sys.stderr,
                )
                if not keep:
                    shutil.rmtree(dest, ignore_errors=True)
                write_board(
                    out,
                    model_names,
                    tasks,
                    runs,
                    evaluations,
                    "In progress. Token/cost are null when a CLI did not report them.",
                )

    if dry_run:
        return 0

    write_board(
        out,
        model_names,
        tasks,
        runs,
        evaluations,
        "Measured. Token/cost are null when a CLI did not report them.",
    )
    print(f"wrote {out}", file=sys.stderr)
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Agents on Soli eval harness")
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--grade-fixture", action="store_true")
    parser.add_argument("--grade", action="store_true")
    parser.add_argument("--task")
    parser.add_argument("--workdir", type=Path)
    parser.add_argument(
        "--models",
        help="comma-separated runners: claude,opencode,grok",
    )
    parser.add_argument(
        "--tasks",
        help="comma-separated task slugs (default: all)",
    )
    parser.add_argument("--runs", type=int, default=DEFAULT_RUNS)
    parser.add_argument("--timeout", type=int, default=DEFAULT_TIMEOUT)
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--keep", action="store_true", help="keep worktrees under /tmp/soli-evals")
    parser.add_argument("--out", type=Path, default=ROOT / "www" / "data" / "ai_evals.json")
    parser.add_argument("--write-empty", action="store_true")
    args = parser.parse_args()

    if args.list:
        print("tasks:")
        for slug in task_slugs():
            print(f"  {slug}")
        print("runners:")
        for name, spec in RUNNERS.items():
            path = which(spec["bin"]) or "MISSING"
            print(f"  {name:10} {spec['id']:22} model={spec['model']}  bin={path}")
        return 0

    if args.write_empty:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(empty_board(), indent=2) + "\n")
        print(f"wrote empty board to {args.out}")
        return 0

    if args.grade_fixture:
        return grade_fixture()

    if args.grade:
        if not args.task or not args.workdir:
            print("--grade needs --task and --workdir", file=sys.stderr)
            return 2
        dest = args.workdir
        if not dest.exists():
            copy_fixture(dest)
        result = grade_task(args.task, dest)
        print(json.dumps(result, indent=2))
        return grade_exit(result)

    if args.models:
        tasks = (
            [t.strip() for t in args.tasks.split(",") if t.strip()]
            if args.tasks
            else task_slugs()
        )
        models = [m.strip() for m in args.models.split(",") if m.strip()]
        return run_board(
            models,
            tasks,
            args.runs,
            args.out,
            args.dry_run,
            args.timeout,
            args.keep,
        )

    parser.print_help()
    return 0


if __name__ == "__main__":
    _ = date
    sys.exit(main())
