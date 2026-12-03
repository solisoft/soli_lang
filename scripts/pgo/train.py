#!/usr/bin/env python3
"""Run the workload the release's profile is made from.

    scripts/pgo/train.py SOLI_BINARY PROFRAW_DIR

Serves the docs site and bench/load with the instrumented binary, requests their
pages, then runs the cross-language scripts on both engines. A fixed number of
requests, so two runs weigh the same code the same way. Any answer that is not a
200, or a process that does not exit cleanly, fails the run: a binary must not be
shaped by its error pages.

Needs a SoliDB: SOLIDB_HOST (http://127.0.0.1:16745), SOLIDB_USERNAME and
SOLIDB_PASSWORD (admin / admin).
"""

import http.client
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CLIENTS = 8
WORKERS = 4

# app, requests made once first, pages and how many times each is requested.
APPS = [
    (
        "www",
        [],
        [
            "/",
            "/docs/language/native-kernels",
            "/docs/development-tools/deploy",
            "/docs/getting-started/changelog",
            "/docs/getting-started/installation",
            "/docs/core-concepts/views",
            "/docs/database/relationships",
            "/docs/security/authentication",
        ],
        1500,
    ),
    (
        "bench/load",
        ["/bench/seed"],
        [
            "/",
            "/bench/json",
            "/bench/json_many",
            "/bench/view",
            "/bench/page",
            "/bench/db_one",
            "/bench/db_list",
        ],
        8000,
    ),
]
SCRIPTS = ROOT / "bench" / "cross-language"


def free_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def environment(raw, port):
    """The whole environment of a server: nothing of the caller's `.env`."""
    return {
        "PATH": os.environ["PATH"],
        "HOME": os.environ.get("HOME", "/"),
        "LLVM_PROFILE_FILE": str(Path(raw).resolve() / "soli-%p-%m.profraw"),
        "APP_ENV": "production",
        "APP_SECRET": "training-only-secret-of-at-least-32-bytes",
        "SOLI_SESSION_SECRET": "training-only-secret-of-at-least-32-bytes",
        "SOLI_HOST": "127.0.0.1",
        "SOLI_APP_HOSTS": f"127.0.0.1:{port}",
        "SOLIDB_HOST": os.environ.get("SOLIDB_HOST", "http://127.0.0.1:16745"),
        "SOLIDB_USERNAME": os.environ.get("SOLIDB_USERNAME", "admin"),
        "SOLIDB_PASSWORD": os.environ.get("SOLIDB_PASSWORD", "admin"),
    }


def get(connection, path):
    connection.request("GET", path)
    answer = connection.getresponse()
    answer.read()
    return answer.status


def wait_until_up(server, port, log):
    for _ in range(240):
        if server.poll() is not None:
            break
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=1):
                return
        except OSError:
            time.sleep(0.25)
    ended = server.poll()
    why = "does not listen" if ended is None else f"exited with {ended}"
    sys.exit(f"the server did not start: it {why}\n{log.read_text()}")


def request_all(port, paths):
    """Request `paths`, shared between the clients. The statuses, by path."""
    todo = list(reversed(paths))
    bad = []
    lock = threading.Lock()

    def client():
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=60)
        while True:
            with lock:
                if not todo or bad:
                    return
                path = todo.pop()
            try:
                status = get(connection, path)
            except (OSError, http.client.HTTPException) as error:
                status = repr(error)
            if status != 200:
                with lock:
                    bad.append(f"{path}: {status}")

    threads = [threading.Thread(target=client) for _ in range(CLIENTS)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    return bad


def train_app(soli, raw, app, once, pages, times):
    port = free_port()
    with tempfile.TemporaryDirectory(prefix="soli-pgo-") as tmp:
        # A copy without the developer's .env, which would win over nothing
        # here but name databases that are not for this.
        work = Path(tmp) / "app"
        shutil.copytree(
            ROOT / app,
            work,
            symlinks=True,
            ignore=shutil.ignore_patterns(".env", ".env.*", "node_modules", "log", "tmp"),
        )
        env = environment(raw, port)
        env["SOLIDB_DATABASE"] = "pgo_" + app.replace("/", "_")
        (work / ".env").write_text("".join(f"{k}={v}\n" for k, v in env.items() if k.startswith(("SOLI", "APP"))))
        log = Path(tmp) / "server.log"
        with log.open("w") as out:
            server = subprocess.Popen(
                [soli, "serve", ".", "--port", str(port), "--workers", str(WORKERS)],
                cwd=work,
                env=env,
                stdout=out,
                stderr=subprocess.STDOUT,
            )
        try:
            wait_until_up(server, port, log)
            started = time.time()
            bad = request_all(port, once) or request_all(port, pages * times)
            if bad:
                sys.exit(f"{app}: {bad}\n{log.read_text()[-4000:]}")
            print(f"{app}: {len(pages) * times} requests, {time.time() - started:.0f} s", flush=True)
            # The counters are written by the exit hooks.
            server.send_signal(signal.SIGTERM)
            if server.wait(timeout=120) != 0:
                sys.exit(f"{app}: the server exited with {server.returncode}\n{log.read_text()[-4000:]}")
        finally:
            if server.poll() is None:
                server.kill()
                server.wait()


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    soli, raw = str(Path(sys.argv[1]).resolve()), sys.argv[2]
    for app, once, pages, times in APPS:
        train_app(soli, raw, app, once, pages, times)
    for flags in ([], ["--tree"]):
        started = time.time()
        subprocess.run(
            [soli, *flags, "bench_all.sl"],
            cwd=SCRIPTS,
            env=environment(raw, 0),
            stdout=subprocess.DEVNULL,
            check=True,
        )
        print(f"scripts {' '.join(flags)}: {time.time() - started:.0f} s", flush=True)
    if not list(Path(raw).glob("*.profraw")):
        sys.exit("the runs wrote no profile: is the binary instrumented?")


if __name__ == "__main__":
    main()
