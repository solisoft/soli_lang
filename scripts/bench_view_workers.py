"""Compare two Soli binaries on shared and evicted templates (Linux, SoliDB)."""
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
from http.client import HTTPConnection
import os
from pathlib import Path
import secrets
from statistics import median
import subprocess
import sys
import tempfile
import time

from stability_load import port
from test_transaction_recovery import HOST, database


def fixture(app):
    for folder in ("config", "app/controllers", "app/views", "public"):
        (app / folder).mkdir(parents=True)
    (app / "config/routes.sl").write_text('get("/page", "pages#show")\n')
    (app / "app/controllers/pages_controller.sl").write_text("""
class PagesController extends Controller
  def show
    render("item" + params["n"], {"label": params["user"]}, {"layout": false})
  end
end
""")
    for number in range(510):
        rows = 80 if number < 80 else 8
        source = f"view-{number}-user-<%= label %>\n" + "".join(
            f'<p class="line-{i}">Some text for this page <%= label %></p>\n'
            for i in range(rows)
        )
        (app / f"app/views/item{number}.html.slv").write_text(source)


def measure(pid):
    proc = Path("/proc") / str(pid)
    memory = (proc / "smaps_rollup").read_text()
    cpu = sum(map(int, (proc / "stat").read_text().rsplit(")", 1)[1].split()[11:13]))
    return (int(memory.split("Pss_Anon:")[1].split()[0]) / 1024,
            cpu / os.sysconf("SC_CLK_TCK"))


def run(binary, app, env, workers, views, passes):
    address = port()

    def visit(pair):
        number, user = pair
        conn = HTTPConnection(HOST, address, timeout=10)
        try:
            conn.request("GET", f"/page?n={number}&user={user}")
            response = conn.getresponse()
            body = response.read()
            if response.status != 200 or not body.startswith(f"view-{number}-user-{user}\n".encode()):
                raise RuntimeError((response.status, body[:200]))
            return sha256(body).digest()
        finally:
            conn.close()

    cmd = [binary, "serve", app, "--port", str(address), "--strict-port", "--workers", str(workers)]
    with (app.parent / "server.log").open("w") as log, subprocess.Popen(
        cmd, cwd=app.parent, env=env, stdout=log, stderr=log
    ) as server:
        try:
            for _ in range(150):
                if server.poll() is not None:
                    raise RuntimeError((app.parent / "server.log").read_text()[-500:])
                try:
                    visit((0, 0))
                    break
                except ConnectionRefusedError:
                    time.sleep(.05)
            else:
                raise TimeoutError("Soli did not start")
            digest = sha256()
            _, start = measure(server.pid)
            with ThreadPoolExecutor(2 * workers) as pool:
                for user in range(passes):
                    requests = ((i, user) for i in range(views) for _ in range(workers))
                    for result in pool.map(visit, requests):
                        digest.update(result)
            time.sleep(.25)
            memory, cpu = measure(server.pid)
            return digest.digest(), memory, cpu - start
        finally:
            server.terminate()


def main(old, new):
    with tempfile.TemporaryDirectory() as tmp:
        app = Path(tmp) / "app"
        fixture(app)
        password, db_port = secrets.token_hex(24), port()
        env = dict(PATH=os.environ["PATH"], HOME=tmp, APP_ENV="production", SOLI_HOST=HOST,
                   SOLI_APP_HOSTS=HOST, SOLI_SESSION_SECRET=secrets.token_hex(32),
                   SOLI_JOB_WORKERS="0", SOLI_WS_WORKERS="0", SOLIDB_DATABASE="default",
                   SOLIDB_HOST=f"http://{HOST}:{db_port}", SOLIDB_USERNAME="admin",
                   SOLIDB_PASSWORD=password)
        with database(Path(tmp), password, db_port):
            for case in [(4, 80, 5), (1, 510, 4)]:
                samples = {"old": [], "new": []}
                expected = None
                for name in ("old", "new", "new", "old", "old", "new"):
                    digest, memory, cpu = run(old if name == "old" else new, app, env, *case)
                    if expected is not None and digest != expected:
                        raise RuntimeError(f"Different response bodies for {case}")
                    expected = digest
                    samples[name].append((memory, cpu))
                for name, results in samples.items():
                    memory, cpu = map(median, zip(*results))
                    print(case, name, f"median Pss_Anon {memory:.2f} MiB, CPU {cpu:.2f} s", results)


if __name__ == "__main__":
    main(*(Path(arg).resolve() for arg in sys.argv[1:]))
