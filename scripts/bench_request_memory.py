"""Measure request retention across distinct controller actions (Linux, SoliDB)."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from http.client import HTTPConnection
import os
from pathlib import Path
import secrets
from statistics import median
import subprocess
import tempfile
import time

from bench_view_workers import measure
from stability_load import port
from test_transaction_recovery import HOST, database


def fixture(app, expression, concurrent):
    for folder in ("config", "app/controllers", "app/views", "public"):
        (app / folder).mkdir(parents=True)
    # A single looping action would replace the same cache entry on every POST.
    routes = ['get("/small", "pages#small")']
    methods = ['  def small\n    render_text("ok")\n  end']
    wait = "    sleep(0.20)\n" if concurrent else ""
    for i in range(1 if concurrent else 40):
        routes.append(f'post("/read{i}", "pages#read{i}")')
        methods.append(f'  def read{i}\n{wait}    render_text(str({expression} + {i}))\n  end')
    (app / "config/routes.sl").write_text("\n".join(routes) + "\n")
    (app / "app/controllers/pages_controller.sl").write_text(
        "class PagesController extends Controller\n" + "\n".join(methods) + "\nend\n")


def run(binary, app, env, kind, concurrent, bursts):
    address = port()

    def visit(i=None, size=0):
        conn = HTTPConnection(HOST, address, timeout=10)
        try:
            if i is None:
                conn.request("GET", "/small")
                expected = b"ok"
            else:
                body = b"x" * size
                mime = "text/plain"
                if kind == "multipart":
                    mime = "multipart/form-data; boundary=soli-test"
                    cut = size // 2
                    body = (b'--soli-test\r\nContent-Disposition: form-data; name="note"\r\n\r\n'
                            + body[:cut] + b'\r\n--soli-test\r\n'
                            b'Content-Disposition: form-data; name="file"; filename="x.bin"\r\n'
                            b'Content-Type: application/octet-stream\r\n\r\n'
                            + body[cut:] + b'\r\n--soli-test--\r\n')
                elif kind == "json":
                    mime = "application/json"
                    body = b'{"blob":"' + body + b'"}'
                conn.request("POST", f"/read{i}", body, {"Content-Type": mime})
                expected = str(size + i).encode()
            response = conn.getresponse()
            data = response.read()
            if response.status != 200 or data.strip() != expected:
                raise RuntimeError((response.status, data[:150], expected))
        finally:
            conn.close()

    cmd = [binary, "serve", app, "--port", str(address), "--strict-port", "--workers", "1"]
    with (app.parent / "server.log").open("w") as log, subprocess.Popen(
        cmd, cwd=app.parent, env=env, stdout=log, stderr=log
    ) as server:
        try:
            for _ in range(150):
                if server.poll() is not None:
                    raise RuntimeError((app.parent / "server.log").read_text()[-500:])
                try:
                    visit()
                    break
                except ConnectionRefusedError:
                    time.sleep(.05)
            else:
                raise TimeoutError("Soli did not start")
            if concurrent:
                # The first wait promotes this route to coroutine dispatch.
                visit(0, 128)
            samples = []
            in_flight = []
            cpu_seconds = 0
            for size in [128] + [1024 * 1024] * bursts:
                start_cpu = measure(server.pid)[1]
                if concurrent:
                    # Each response must see its own payload after resuming.
                    with ThreadPoolExecutor(20) as pool:
                        jobs = [pool.submit(visit, 0, size + i) for i in range(20)]
                        if size > 128:
                            # Sample halfway through the action's 200 ms wait.
                            time.sleep(.1)
                            in_flight.append(measure(server.pid)[0])
                            if any(job.done() for job in jobs):
                                raise RuntimeError("request finished before memory sample")
                        for job in jobs:
                            job.result()
                else:
                    for i in range(40):
                        visit(i, size)
                if size > 128:
                    cpu_seconds += measure(server.pid)[1] - start_cpu
                for _ in range(10):
                    visit()
                time.sleep(.25)
                samples.append(measure(server.pid)[0])
            cpu_ms = cpu_seconds * 1000 / (bursts * (20 if concurrent else 40))
            if concurrent:
                return samples[0], median(in_flight), samples[-1], cpu_ms
            return samples[0], samples[-1], cpu_ms
        finally:
            server.terminate()


def main(old, new, concurrent, bursts, multipart):
    with tempfile.TemporaryDirectory() as tmp:
        password, db_port = secrets.token_hex(24), port()
        env = dict(PATH=os.environ["PATH"], HOME=tmp, APP_ENV="production", SOLI_HOST=HOST,
                   SOLI_APP_HOSTS=HOST, SOLI_SESSION_SECRET=secrets.token_hex(32),
                   SOLI_JOB_WORKERS="0", SOLI_WS_WORKERS="0", SOLIDB_DATABASE="default",
                   SOLIDB_HOST=f"http://{HOST}:{db_port}", SOLIDB_USERNAME="admin",
                   SOLIDB_PASSWORD=password)
        if "MIMALLOC_PURGE_DELAY" in os.environ:
            env["MIMALLOC_PURGE_DELAY"] = os.environ["MIMALLOC_PURGE_DELAY"]
            print("MIMALLOC_PURGE_DELAY", env["MIMALLOC_PURGE_DELAY"])
        if concurrent:
            # All twenty local clients share a single source address.
            env.update(SOLI_MAX_INFLIGHT_BODY_BYTES=str(128 << 20),
                       SOLI_BODY_BUDGET_PER_IP_BYTES=str(64 << 20))
        with database(Path(tmp), password, db_port):
            cases = [("text", 'req["body"].length()'), ("json", 'params["blob"].length()')]
            if multipart:
                cases = [("multipart", 'params["note"].length() + req["files"][0]["size"]')]
            for name, expression in cases:
                app = Path(tmp) / name
                fixture(app, expression, concurrent)
                samples = {"old": [], "new": []}
                for label in ("old", "new", "new", "old", "old", "new"):
                    binary = old if label == "old" else new
                    samples[label].append(run(binary, app, env, name, concurrent, bursts))
                for label, rows in samples.items():
                    phases = ("warm", "in-flight", "idle") if concurrent else ("warm", "idle")
                    values = " -> ".join(f"{key} {median(col):.2f}" for key, col in zip(phases, zip(*rows)))
                    cpu = median(row[-1] for row in rows)
                    print(name, label, f"median Pss_Anon {values} MiB, CPU {cpu:.3f} ms/upload",
                          rows, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("old", type=Path)
    parser.add_argument("new", type=Path)
    parser.add_argument("--concurrent", action="store_true",
                        help="send 20 overlapping requests to one waiting action")
    parser.add_argument("--multipart", action="store_true",
                        help="test a form field and file sharing the payload equally")
    parser.add_argument("--bursts", type=int, default=1, help="number of large upload passes")
    args = parser.parse_args()
    if args.bursts < 1:
        parser.error("--bursts must be positive")
    main(args.old.resolve(), args.new.resolve(), args.concurrent, args.bursts, args.multipart)
