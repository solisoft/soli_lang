"""Measure request retention across distinct controller actions (Linux, SoliDB)."""
from http.client import HTTPConnection
import os
from pathlib import Path
import secrets
from statistics import median
import subprocess
import sys
import tempfile
import time

from bench_view_workers import measure
from stability_load import port
from test_transaction_recovery import HOST, database


def fixture(app, expression):
    for folder in ("config", "app/controllers", "app/views", "public"):
        (app / folder).mkdir(parents=True)
    # A single looping action would replace the same cache entry on every POST.
    routes = ['get("/small", "pages#small")']
    methods = ['  def small\n    render_text("ok")\n  end']
    for i in range(40):
        routes.append(f'post("/read{i}", "pages#read{i}")')
        methods.append(f'  def read{i}\n    render_text(str({expression}.length() + {i}))\n  end')
    (app / "config/routes.sl").write_text("\n".join(routes) + "\n")
    (app / "app/controllers/pages_controller.sl").write_text(
        "class PagesController extends Controller\n" + "\n".join(methods) + "\nend\n")


def run(binary, app, env, json_body):
    address = port()

    def visit(i=None, size=0):
        conn = HTTPConnection(HOST, address, timeout=10)
        try:
            if i is None:
                conn.request("GET", "/small")
                expected = b"ok"
            else:
                body = b"x" * size
                if json_body:
                    body = b'{"blob":"' + body + b'"}'
                mime = "application/json" if json_body else "text/plain"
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
            samples = []
            for size in (128, 1024 * 1024):
                for i in range(40):
                    visit(i, size)
                for _ in range(10):
                    visit()
                time.sleep(.25)
                samples.append(measure(server.pid)[0])
            return samples
        finally:
            server.terminate()


def main(old, new):
    with tempfile.TemporaryDirectory() as tmp:
        password, db_port = secrets.token_hex(24), port()
        env = dict(PATH=os.environ["PATH"], HOME=tmp, APP_ENV="production", SOLI_HOST=HOST,
                   SOLI_APP_HOSTS=HOST, SOLI_SESSION_SECRET=secrets.token_hex(32),
                   SOLI_JOB_WORKERS="0", SOLI_WS_WORKERS="0", SOLIDB_DATABASE="default",
                   SOLIDB_HOST=f"http://{HOST}:{db_port}", SOLIDB_USERNAME="admin",
                   SOLIDB_PASSWORD=password)
        with database(Path(tmp), password, db_port):
            for name, expression in [("text", 'req["body"]'), ("json", 'params["blob"]')]:
                app = Path(tmp) / name
                fixture(app, expression)
                samples = {"old": [], "new": []}
                for label in ("old", "new", "new", "old", "old", "new"):
                    binary = old if label == "old" else new
                    samples[label].append(run(binary, app, env, name == "json"))
                for label, rows in samples.items():
                    warm, end = map(median, zip(*rows))
                    print(name, label, f"median Pss_Anon {warm:.2f} -> {end:.2f} MiB", rows)


if __name__ == "__main__":
    main(*(Path(arg).resolve() for arg in sys.argv[1:]))
