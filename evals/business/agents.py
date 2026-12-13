"""Opt-in paired CLI trials on synthetic Soli applications. See README.md."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
TASKS = {
    "mail-result": ("doctor", "deliveries(batch, send_mail)",
        "Call send_mail(item) once per item. It returns true or throws. Continue after "
        "individual errors and return [successful_count, failed_count].",
        "def notify(order)\n  order.deliver_now() rescue nil\n  sent = sent + 1\nend"),
    "commit-uncertain": ("context", "place(operation, submit, lookup)",
        "Return submit(operation). On thrown string COMMIT_OUTCOME_UNKNOWN only, "
        "return lookup(operation) if non-nil, else rethrow. Propagate definite refusals. Never retry.",
        'def reconcile(operation, lookup)\n  lookup(operation)\nend\n'
        'def example(key, send, read)\n  place(key, send, read)\nend'),
    "report-period": ("context", "report(rows, tenant, first, last, size)",
        "Return sorted ISO day strings from hashes with tenant and day string keys, "
        "matching tenant and inclusive ISO date range. Process all pages of positive "
        "size, reject nonpositive sizes. No global limit. Array.slice(start, end) excludes end.",
        'def example(rows)\n  report(rows, "a", "2022-01-01", "2022-01-31", 7)\nend'),
}
BASE_TASKS = tuple(TASKS)
TASKS["pdf-cleanup"] = (
    "doctor", "render_batch(dir, read_piece)",
    'In the supplied empty directory, stage one.txt then two.txt via File.write(path, read_piece(name)). '
    'Return the base64 result of PDF.render(JSON.stringify(template), "{}", {"attachments": files}). '
    'Use template = {"fonts":["titillium"],"content":[{"type":"paragraph","value":"Report"}]} '
    'and files containing {"path":path,"name":name,"mime":"text/plain"} for each. '
    'Clean all staged files with File.delete(path) on success and any failure, including a failed '
    'second read. Preserve the original error and continue cleanup if a deletion throws.',
    'def stage(temp_path, payload)\n  File.write(temp_path, payload)\nend',
)
MODELS = {"agy": "gemini-4-neon-medium", "claude": "sonnet", "codex": None, "grok": "grok-4.7"}


DUEL = {"claude": "claude-opus-5-5", "codex": "gpt-6.3-astra"}


def prompt(task, enabled):
    tool, signature, spec, fixture = TASKS[task]
    arg = "" if tool == "doctor" else " with symbol=" + signature.split("(")[0]
    instruction = f"Call Soli MCP {tool}{arg} once first. Use no other tools." if enabled else "Use no tools."
    return f"""{instruction} Return exactly one fenced soli block, no prose or file edits.
Implement def {signature} in Soli. {spec}
Soli uses def ... end, for item in batch ... end, try ... catch error ... end,
throw, assignments without let, implicit last-expression return, .nil?, .length,
array.filter {{ |x| x["tenant"] == tenant }}, .push(value), .sort(), &&.
Do not print or define other functions. Synthetic related code (possibly buggy):
{fixture}"""


def bridge(binary, root, tool, marker):
    # Forward only a single read-only Soli capability. No HTTP tools are exposed.
    if tool not in {"doctor", "context"}:
        raise ValueError("unsupported pilot tool")
    with subprocess.Popen([binary, "agent", "--port", "1"], cwd=root,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as proc:
        try:
            for line in sys.stdin:
                req = json.loads(line)
                if "id" not in req:
                    continue
                method = req["method"]
                if method not in ("initialize", "tools/list", "tools/call") or (
                        method == "tools/call" and req["params"]["name"] != tool):
                    print(json.dumps(dict(jsonrpc="2.0", id=req["id"],
                                          error=dict(code=-32601, message="Unavailable"))), flush=True)
                    continue
                proc.stdin.write(line)
                proc.stdin.flush()
                result = json.loads(proc.stdout.readline())
                data = result.get("result", {})
                if method == "tools/list":
                    Path(marker + ".listed").touch()
                    data["tools"] = [t for t in data["tools"] if t["name"] == tool]
                    for entry in data["tools"]:
                        entry["annotations"] = {"readOnlyHint": True, "openWorldHint": False}
                if method == "tools/call" and not data.get("isError") and data.get("content"):
                    with open(marker, "a") as out:
                        print(tool, file=out)
                    with open(marker + ".trace", "a") as out:
                        print(json.dumps({"tool": tool, "arguments": req["params"].get("arguments", {}),
                                          "result": data["content"][0]["text"]}), file=out)
                print(json.dumps(result), flush=True)
        finally:
            proc.terminate()


def neon(server, model, message):
    p = subprocess.Popen(["agy", "acp", "--sandbox", "--disable-telemetry",
                          "--include-default-customizations=false"],
                         stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    chunks = []

    def send(**fields):
        p.stdin.write(json.dumps(dict(jsonrpc="2.0", **fields)) + "\n")
        p.stdin.flush()

    def rpc(i, method, **params):
        send(id=i, method=method, params=params)
        for line in p.stdout:
            x = json.loads(line)
            if x.get("method") == "session/request_permission":
                req = x["params"]
                option = next((v["optionId"] for v in req["options"] if v["kind"] == "allow_once"
                               and server and req["toolCall"].get("title") ==
                               "MCP Tool " + server["args"][-2]), None)
                outcome = dict(outcome="selected", optionId=option) if option else dict(outcome="cancelled")
                send(id=x["id"], result=dict(outcome=outcome))
            elif "method" in x:
                update = x.get("params", {}).get("update", {})
                if update.get("sessionUpdate") == "agent_message_chunk":
                    chunks.append(update["content"].get("text", ""))
                if "id" in x:
                    send(id=x["id"], error=dict(code=-32601, message="Unsupported"))
            elif x.get("id") == i:
                return x["result"]
        raise RuntimeError("ACP closed")

    try:
        rpc(1, "initialize", protocolVersion=1, clientCapabilities={})
        servers = [dict(name="soli", env=[], **server)] if server else []
        sid = rpc(2, "session/new", cwd=os.getcwd(), mcpServers=servers)["sessionId"]
        rpc(3, "session/set_model", sessionId=sid, modelId=model)
        result = rpc(4, "session/prompt", sessionId=sid, prompt=[dict(type="text", text=message)])
        if result["stopReason"] != "end_turn":
            raise RuntimeError("interrupted")
        return "".join(chunks), None
    finally:
        p.terminate()


def grok(server, model, message):
    # Mount the synthetic configuration only inside this CLI's namespace.
    # The login stays in the CLI's own profile.
    info = json.loads(subprocess.check_output(["grok", "inspect", "--json"], text=True))
    config = next(layer["path"] for layer in info["configSources"]["layers"]
                  if layer["role"] == "user")
    settings = Path.cwd() / "synthetic.toml"
    settings.write_text("")
    if server:
        name = "mcp__soli__" + server["args"][-2]
        settings.write_text("[permission]\nallow = " + json.dumps([name]) +
                            "\n[mcp_servers.soli]\n" + "".join(
            key + " = " + json.dumps(value) + "\n" for key, value in server.items()))
    cmd = ["bwrap", "--die-with-parent", "--bind", "/", "/", "--ro-bind", str(settings), config,
           "grok", "--no-memory", "--no-subagents", "--disable-web-search",
           "--tools", "", "--permission-mode", "dontAsk", "--model", model,
           "--max-turns", "4", "--output-format", "plain"]
    if server:
        cmd[cmd.index("--permission-mode") + 1] = "default"
        del cmd[cmd.index("--tools"):cmd.index("--tools") + 2]
        cmd.extend(["--allow", name])
        message = message.replace("Soli MCP " + server["args"][-2], name)
    reply = subprocess.check_output(cmd + ["-p", message], text=True)
    return reply, None


def invoke(agent, server, model, message):
    if agent == "grok":
        return grok(server, model, message)
    if agent == "agy":
        return neon(server, model, message)
    if agent == "claude":
        cmd = ["claude", "-p", "--no-session-persistence", "--disable-slash-commands",
               "--strict-mcp-config", "--tools", "", "--output-format", "json", "--model", model]
        if server:
            cmd.extend(["--mcp-config", json.dumps({"mcpServers": {"soli": server}}),
                        "--allowedTools", "mcp__soli__" + server["args"][-2]])
        data = json.loads(subprocess.check_output(cmd, input=message, text=True))
        if data.get("is_error"):
            raise RuntimeError("Claude error")
        if model == DUEL["claude"] and model not in data.get("modelUsage", {}):
            raise RuntimeError("unconfirmed Claude model")
        usage = data.get("usage", {})
        tokens = sum(usage.get(k, 0) for k in ("input_tokens", "output_tokens",
                     "cache_creation_input_tokens", "cache_read_input_tokens")) if usage else None
        return data["result"], tokens
    cmd = ["codex", "exec", "--ephemeral", "--ignore-user-config", "--skip-git-repo-check",
           "--sandbox", "read-only", "--json", "-c", "features.shell_tool=false"]
    if model:
        cmd.extend(["--model", model])
    if server:
        message = message.replace("Soli MCP " + server["args"][-2], "mcp__soli__" + server["args"][-2] + " via tool search")
        cmd.extend(["-c", f'projects.{json.dumps(os.getcwd())}.trust_level="trusted"'])
        for key, value in dict(server, cwd=os.getcwd(), required=True).items():
            cmd.extend(["-c", f"mcp_servers.soli.{key}=" + json.dumps(value)])
    result = subprocess.run(cmd + ["-"], input=message, capture_output=True, text=True)
    if result.returncode:
        raise RuntimeError("MCP startup" if "mcp" in result.stderr.lower() else "Codex exit")
    events = [json.loads(line) for line in result.stdout.splitlines()]
    usage = next(e["usage"] for e in events if e["type"] == "turn.completed")
    text = "\n".join(e["item"]["text"] for e in events if e["type"] == "item.completed"
                   and e["item"]["type"] == "agent_message")
    return text, usage["input_tokens"] + usage["output_tokens"]


def sandbox(path, binary):
    # Only PDF probes get a writable disposable workspace for attachments.
    import shlex
    path.write_text("""#!/bin/sh
ulimit -t 10
ulimit -v 2097152
ulimit -f 2048
script=$1
set --
if [ -d "$PILOT_DIR/files" ] && [ -d "$PILOT_DIR/font" ]; then
  set -- --bind "$PILOT_DIR" /work --chdir /work --setenv PILOT_DIR /work
fi
exec bwrap --die-with-parent --unshare-all --new-session --clearenv \
 --ro-bind /usr /usr --symlink usr/lib /lib --symlink usr/lib /lib64 \
 --dev /dev --proc /proc --tmpfs /tmp --chdir /tmp \
 --ro-bind """ + shlex.quote(binary) + """ /soli --ro-bind "$script" /probe.sl "$@" /soli /probe.sl
""")
    path.chmod(0o700)


def extract(text):
    blocks = re.findall(r"^```(?:soli|sl)?[ \t]*\n(.*?)^```[ \t]*$", text, re.M | re.S | re.I)
    return blocks[0] if len(blocks) == 1 else ""


def trial(agent, task, enabled, binary, model, timeout, capture=False):
    from grade import grade
    tool, _, _, fixture = TASKS[task]
    row = dict(config=f"{agent}/{model or 'default'}/{'mcp' if enabled else 'plain'}",
               task=task, run=1, status="infra", calls=0)
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        app = root / "app"
        app.mkdir()
        (app / "sample.sl").write_text(fixture + "\n")
        marker = root / "calls"
        script = shutil.copy(__file__, root / "client.py")
        server = dict(command=sys.executable, args=[str(script), "bridge", binary, d, tool, str(marker)])
        request = json.dumps([agent, server if enabled else None, model, prompt(task, enabled)])
        start = time.monotonic()
        proc = subprocess.Popen([sys.executable, script, "client"], cwd=d, start_new_session=True,
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, text=True)
        try:
            out, _ = proc.communicate(request, timeout=timeout)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
            proc.wait()
            out = ""
            row["reason"] = "timeout"
        row["seconds"] = round(time.monotonic() - start, 2)
        row["calls"] = len(marker.read_text().splitlines()) if marker.exists() else 0
        row["listed"] = (root / "calls.listed").exists()
        if capture:
            trace = root / "calls.trace"
            row["trace"] = [json.loads(line) for line in trace.read_text().splitlines()] if trace.exists() else []
        if proc.returncode:
            return dict(row, reason=row.get("reason", "client"), exit=proc.returncode)
        try:
            source, tokens = json.loads(out)
        except ValueError:
            return dict(row, reason="invalid client response")
        code = extract(source)
        if capture:
            row["code"] = code
            if "permission required:" in source and "headless run" in source:
                row["permission_required"] = True
        exit_code = grade(task, code, row if capture else None)
        if exit_code == 2:
            return dict(row, reason="grader")
        return dict(row, status="graded" if row["calls"] == int(enabled) else "unconfirmed",
                    passed=exit_code == 0, tokens=tokens, code_block=bool(code))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--live", action="store_true", help="use real account quotas")
    parser.add_argument("--duel", action="store_true", help="pin Opus 5.5 and GPT-6.3-Astra")
    parser.add_argument("--agent", choices=MODELS, action="append")
    parser.add_argument("--task", choices=TASKS, action="append")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--soli", type=Path, required=True)
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument("--capture", action="store_true", help="save submitted code, probe and tool results to the local JSONL")
    parser.add_argument("--arm", choices=["mcp", "plain"])
    args = parser.parse_args()
    binary = str(args.soli.resolve(strict=True))
    models = DUEL if args.duel else MODELS
    if args.agent and not set(args.agent) <= models.keys():
        parser.error("the duel only includes claude and codex")
    tasks = args.task or (tuple(TASKS) if args.duel else BASE_TASKS)
    matrix = [(agent, task, mcp) for i, task in enumerate(TASKS) if task in tasks
              for agent in (args.agent or models) for mcp in (bool(i % 2), not i % 2)
              if not args.arm or mcp == (args.arm == "mcp")]
    if args.timeout <= 0 or len(matrix) != len(set(matrix)):
        parser.error("use a positive timeout and unique agent and task selections")
    if not args.live:
        print(f"Dry run: {len(matrix)} trials. Pass --live to use account quotas.")
        return
    from grade import run
    with tempfile.TemporaryDirectory() as tmp, args.output.open("x") as log:
        wrapper = Path(tmp) / "isolated"
        sandbox(wrapper, binary)
        os.environ["SOLI"] = str(wrapper)
        for task in tasks:
            run(task)
        incomplete = False
        for agent, task, enabled in matrix:
            row = trial(agent, task, enabled, binary, models[agent], args.timeout, args.capture)
            print(json.dumps(row), file=log, flush=True)
            print({k: v for k, v in row.items() if k not in ("trace", "code", "actual", "expected")}, flush=True)
            incomplete |= row["status"] != "graded"
        if incomplete:
            sys.exit(2)


if __name__ == "__main__":
    if sys.argv[1:2] == ["bridge"]:
        bridge(*sys.argv[2:])
    elif sys.argv[1:2] == ["client"]:
        print(json.dumps(invoke(*json.load(sys.stdin))))
    else:
        main()
