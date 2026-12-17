"""Loopback A/B of the same Soli binary, production vs test instrumentation.

python3 -B scripts/bench_request_performance.py path/to/soli
Use --check instead of the sample count to run only the deterministic checks.
Requires solidb on PATH. Only a disposable database and fixture are used.
"""
import base64
import collections
import concurrent.futures
import contextlib
import http.client
import json
import os
from pathlib import Path
import secrets
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
import uuid

from stability_load import database, port, HOST


@contextlib.contextmanager
def serve(binary, work, env, instrumented, workers=1, dev=False):
    address = port()
    args = [binary, "serve", "app", "--strict-port", "--port", str(address),
            "--workers", str(workers)]
    if dev:
        args.append("--dev")
    if instrumented:
        env = dict(env, SOLI_INTERNAL_TEST_RUNNER=str(uuid.uuid4()))
    with (work / "server.log").open("w") as log, subprocess.Popen(
            args, cwd=work, env=env, stdout=log, stderr=log) as proc:
        try:
            for _ in range(150):
                if proc.poll() is not None:
                    raise RuntimeError((work / "server.log").read_text()[-500:])
                try:
                    fetch(address, "/empty")
                    break
                except ConnectionRefusedError:
                    time.sleep(.05)
            else:
                raise TimeoutError("Soli did not start")
            yield address
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                raise


def fetch(address, path, method="GET"):
    conn = http.client.HTTPConnection(HOST, address, timeout=10)
    try:
        conn.request(method, path)
        response = conn.getresponse()
        data = response.read()
        if response.status != 200:
            raise RuntimeError((path, response.status, data[:120]))
        header = response.getheader("x-soli-test-performance")
        return data, json.loads(base64.b64decode(header)) if header else None
    finally:
        conn.close()


def verify(address, path, native=False):
    data, r = fetch(address, path)
    expected = {"/empty": (b"OK", 0, 0), "/page": (b"20", 20, 20),
                "/scores/private?token=hidden": (b"2", 40, 40), "/raw": (b"1", 1, 0)}
    assert (data, r["documents_loaded"], r["documents_instantiated"]) == expected[path], r
    assert r["query_count"] == int(path != "/empty"), r
    if path == "/empty":
        assert r["db_bytes"] == 0 and r["documents_scanned"] == 0
    else:
        if not native:
            assert r["db_bytes"] > 0
        assert r["queries"][0]["collection"] == "samples"
    if path.startswith("/scores"):
        assert "app/services/score_reader.sl:3" in r["queries"][0]["source"], r
        assert r["overfetch_count"] == 1
        assert "in-memory-filter" in {w["code"] for w in r["performance_warnings"]}
        assert not any(key in json.dumps(r) for key in ["private", "hidden"])
    else:
        assert not r["budget_violations"], r


def measure(address, path, count):
    conn = http.client.HTTPConnection(HOST, address, timeout=10)
    try:
        durations = []
        for i in range(count + 50):
            start = time.perf_counter_ns()
            conn.request("GET", path)
            response = conn.getresponse()
            body = response.read()
            elapsed = time.perf_counter_ns() - start
            if response.status != 200 or not body:
                raise RuntimeError((path, response.status))
            if i >= 50:
                durations.append(elapsed / 1000)
        return durations
    finally:
        conn.close()


def check_growth(address):
    """Keep 88 requested requirements fixed and grow the number of unrelated scopes."""
    for scope in range(1, 101):
        body, _ = fetch(address, f"/scale/seed/{scope}", "POST")
        assert json.loads(body)["created"] == 88, body[:100]
        if scope not in (1, 10, 100):
            continue
        for variant in ["broad", "scoped"]:
            body, report = fetch(address, f"/scale/{variant}")
            assert sorted(json.loads(body)) == list(range(1, 89)), body[:100]
            expected = 88 * scope if variant == "broad" else 88
            assert report["query_count"] == 1 and report["n_plus_one_count"] == 0, report
            assert report["documents_loaded"] == report["documents_instantiated"] == expected, report
            violations = [v["metric"] for v in report["budget_violations"]]
            assert violations == (["documents_loaded"] if expected > 88 else []), violations
            print(json.dumps(dict(scopes=scope, variant=variant, **{
                key: report[key] for key in ("query_count", "documents_loaded", "documents_instantiated",
                                              "documents_scanned", "db_bytes", "n_plus_one_count")
            })))


def compare_modes(binary, work, env, routes, count):
    samples = collections.defaultdict(list)
    for enabled in [False, True, True, False]:
        with serve(binary, work, env, enabled) as address:
            for path in routes:
                assert (fetch(address, path)[1] is not None) == enabled
                samples[path, enabled].extend(measure(address, path, count))
    for path in routes:
        off, on = (statistics.median(samples[path, state]) for state in [False, True])
        print(json.dumps(dict(path=path.split("?")[0], requests_per_mode=count*2,
                              off_us=round(off, 2), on_us=round(on, 2),
                              delta_us=round(on-off, 2),
                              delta_percent=round(100*(on-off)/off, 2))))


def main(binary, count=500):
    binary = Path(binary).resolve()
    password = secrets.token_hex(24)
    db_port = port()
    routes = ["/empty", "/raw", "/page", "/scores/private?token=hidden"]
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        app = work / "app"
        shutil.copytree(Path(__file__).resolve().parents[1] / "tests/fixtures/_performance", app)
        env = dict(PATH=os.environ["PATH"], HOME=tmp, SOLI_HOST=HOST,
                   SOLIDB_HOST=f"http://{HOST}:{db_port}", SOLIDB_DATABASE="default",
                   SOLIDB_USERNAME="admin", SOLIDB_PASSWORD=password, SOLI_DB_DRIVER="0")
        with database(work, password, db_port):
            with serve(binary, work, env, False) as address:
                assert fetch(address, "/seed") == (b"OK", None)
            for native in [False, True]:
                with serve(binary, work, dict(env, SOLI_DB_DRIVER=str(int(native))), True, 2) as address:
                    with concurrent.futures.ThreadPoolExecutor(8) as pool:
                        list(pool.map(lambda p: verify(address, p, native), routes * 12))
            if count is not None:
                compare_modes(binary, work, env, routes, count)
            with serve(binary, work, env, True) as address:
                check_growth(address)


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary")
    parser.add_argument("samples", type=int, nargs="?", default=500)
    parser.add_argument("--check", action="store_true", help="skip wall-clock measurements")
    args = parser.parse_args()
    main(args.binary, None if args.check else args.samples)
