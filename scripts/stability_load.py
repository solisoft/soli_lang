"""Linux release rehearsal. Alternate two binaries against one disposable dataset."""
import http.client
import json
import os
from pathlib import Path
import secrets
from statistics import median
import shutil
import socket
import subprocess
import sys
import tempfile
import time

from test_transaction_recovery import database, HOST


def port():
    with socket.socket() as sock:
        sock.bind((HOST, 0))
        return sock.getsockname()[1]


def resources(pid):
    proc = Path("/proc") / str(pid)
    rss = (proc / "status").read_text().split("VmRSS:")[1].split()[0]
    return int(rss), len(list((proc / "fd").iterdir()))


def request(address, route):
    conn = http.client.HTTPConnection(HOST, address, timeout=5)
    try:
        conn.request("GET", "/bench/" + route)
        response = conn.getresponse()
        data = response.read()
        if response.status != 200 or not data:
            raise RuntimeError((route, response.status, data[:150]))
        return data
    finally:
        conn.close()


def load(address, route, count):
    result = subprocess.check_output([
        "oha", "--no-tui", "--output-format", "json", "-c", "4", "-q", "200",
        "-n", str(count), f"http://{HOST}:{address}/bench/{route}"], timeout=20)
    report = json.loads(result)
    if report["statusCodeDistribution"] != {"200": count} or report["errorDistribution"]:
        raise RuntimeError(report)
    return round(report["latencyPercentiles"]["p95"] * 1000, 3)


def exercise(binary, work, env, previous):
    address = port()
    command = [binary, "serve", "app", "--strict-port", "--port", str(address), "--workers", "1"]
    with (work / "server.log").open("w") as log, subprocess.Popen(
            command, cwd=work, env=env, stdout=log, stderr=log) as server:
        try:
            for _ in range(150):
                if server.poll() is not None:
                    raise RuntimeError((work / "server.log").read_text()[-500:])
                try:
                    request(address, "json")
                    break
                except ConnectionRefusedError:
                    time.sleep(.05)
            else:
                raise TimeoutError("server not ready")
            # Every process must read the exact rows left by the preceding
            # binary, including one extra row written after each timed run.
            def rows():
                data = json.loads(request(address, "db_list?n=150"))
                return sorted(data["items"], key=lambda row: row["id"])

            if not previous:
                request(address, "seed?n=100")
                previous = rows()
                if len(previous) != 100:
                    raise RuntimeError("seed failed")
            elif rows() != previous:
                raise RuntimeError("stored rows changed across a binary switch")
            routes = ["json", "view", "db_list?n=100"]
            for route in routes:
                load(address, route, 200)
            time.sleep(.3)
            before = resources(server.pid)
            p95 = {route: load(address, route, 800) for route in routes}
            time.sleep(.3)
            sample = dict(binary=str(binary), p95_ms=p95, warm=before, end=resources(server.pid))
            print(json.dumps(sample), flush=True)
            request(address, f"seed?n={len(previous) + 1}")
            updated = rows()
            if len(updated) != len(previous) + 1 or any(row not in updated for row in previous):
                raise RuntimeError("write across binary switch failed")
            return updated, sample
        finally:
            server.terminate()
            try:
                server.wait(timeout=10)
            except subprocess.TimeoutExpired:
                server.kill()
                raise


def main(old, new):
    for tool in (old, new):
        print(subprocess.check_output([tool, "--version", "--verbose"], text=True), flush=True)
    for service in ("solidb", "oha"):
        print(subprocess.check_output([service, "--version"], text=True).strip(), flush=True)
    source = Path(__file__).resolve().parents[1] / "bench/load"
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        app = work / "app"
        for folder in ("app", "config", "public", "stdlib"):
            shutil.copytree(source / folder, app / folder)
        shutil.copy(source / "soli.toml", app)
        password = secrets.token_hex(24)
        db_port = port()
        env = dict(PATH=os.environ["PATH"], HOME=tmp, SOLI_HOST=HOST, SOLI_WS_WORKERS="0",
                   SOLIDB_USERNAME="admin", SOLIDB_PASSWORD=password, SOLIDB_DATABASE="default",
                   SOLIDB_HOST=f"http://{HOST}:{db_port}", SESSION_SECRET=secrets.token_hex(32))
        with database(work, password, db_port):
            previous = []
            samples = {old: [], new: []}
            for binary in [old, new] * 3:
                previous, sample = exercise(binary, work, env, previous)
                samples[binary].append(sample)
            for binary, runs in samples.items():
                print(json.dumps(dict(binary=str(binary),
                    median_p95_ms={k: median(r["p95_ms"][k] for r in runs)
                                   for k in runs[0]["p95_ms"]},
                    median_rss_kib=median(r["end"][0] for r in runs),
                    max_fds=max(r["end"][1] for r in runs))))


if __name__ == "__main__":
    main(*(Path(name).absolute() for name in sys.argv[1:]))
