"""Keep one HTTP worker alive across a session disk failure and a database restart."""
import http.client
from http.cookies import SimpleCookie
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time

from test_transaction_recovery import database, HOST

CONTROLLER = '''class ChecksController < Controller
  # GET /login
  def login
    session_set("owner", "alpha")
    render_text("stored")
  end

  # GET /change
  def change
    session_set("owner", "beta")
    render_text("updated")
  end

  # GET /session
  def session_value
    render_text(str(session_get("owner")))
  end

  # GET /create
  def create
    Entry.create({"title": "durable"})
    render_text("created")
  end

  # GET /entries
  def entries
    @entries = Entry.all
    render("checks/entries")
  end
end
'''


def prepare(root):
    for directory in ("config", "app/controllers", "app/models", "app/views/checks"):
        (root / directory).mkdir(parents=True)
    (root / "app/controllers/checks_controller.sl").write_text(CONTROLLER)
    (root / "app/models/entry.sl").write_text("class Entry < Model\nend\n")
    (root / "config/routes.sl").write_text('get("/session", "checks#session_value")\n' +
        "".join(f'get("/{action}", "checks#{action}")\n'
                for action in ("login", "change", "create", "entries")))
    (root / "app/views/checks/entries.html.slv").write_text(
        "<% for item in @entries %>[<%= item.title %>]<% end %>")


def check_worker(root, port, db_port, password):
    cookie = SimpleCookie()

    def expect(path, expected, save=False):
        conn = http.client.HTTPConnection(HOST, port, timeout=15)
        try:
            conn.request("GET", "/" + path, headers={"Cookie": cookie.output(header="").strip()})
            reply = conn.getresponse()
            body = reply.read().decode().strip()
            if path == "entries":
                body = body.partition("<!-- __soli_nav_injected -->")[0].strip()
            if expected is None:
                if not 500 <= reply.status < 600:
                    raise RuntimeError(f"{path}: expected 5xx, got {reply.status}")
            elif (reply.status, body) != (200, expected):
                raise RuntimeError((path, reply.status, body[:160]))
            if save:
                for header in reply.headers.get_all("Set-Cookie", []):
                    cookie.load(header)
                if not cookie:
                    raise RuntimeError("no session issued")
        finally:
            conn.close()

    with database(root, password, db_port):
        expect("login", "stored", save=True)
        expect("session", "alpha")
        sessions = root / "sessions"
        saved = root / "saved"
        sessions.rename(saved)
        sessions.write_text("disk unavailable")
        expect("change", None)
        sessions.unlink()
        saved.rename(sessions)
        expect("session", "alpha")
        expect("change", "updated", save=True)
        expect("session", "beta")
        expect("create", "created")
        expect("entries", "[durable]")
    expect("entries", None)
    expect("create", None)
    expect("session", "beta")
    with database(root, password, db_port):
        expect("entries", "[durable]")
        expect("create", "created")
        expect("entries", "[durable][durable]")


def main(binary, root):
    prepare(root)
    with socket.socket() as web, socket.socket() as db:
        web.bind((HOST, 0))
        db.bind((HOST, 0))
        port, db_port = web.getsockname()[1], db.getsockname()[1]
    password = secrets.token_hex(24)
    env = dict(PATH=os.environ["PATH"], HOME=str(root), SOLI_HOST=HOST,
               SOLIDB_HOST=f"http://{HOST}:{db_port}", SOLIDB_USERNAME="admin",
               SOLIDB_PASSWORD=password, SOLIDB_DATABASE="default",
               SOLI_SESSION_DRIVER="disk", SOLI_SESSION_PATH=str(root / "sessions"),
               SOLI_JOB_WORKERS="0", SESSION_SECRET=secrets.token_hex(32))
    args = [binary, "serve", str(root), "--strict-port", "--port", str(port), "--workers", "1"]
    with subprocess.Popen(args, env=env, cwd=root, stdout=subprocess.DEVNULL) as worker:
        try:
            for _ in range(150):
                if worker.poll() is not None:
                    raise RuntimeError("worker exited")
                try:
                    with socket.create_connection((HOST, port), timeout=.2):
                        break
                except OSError:
                    time.sleep(.05)
            else:
                raise TimeoutError("worker did not start")
            check_worker(root, port, db_port, password)
            print("verified disk session, failed writes, rendered rows and recovery")
        finally:
            worker.terminate()
            try:
                worker.wait(timeout=10)
            except subprocess.TimeoutExpired:
                worker.kill()
                raise


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as work:
        main(Path(sys.argv[1]).resolve(), Path(work))
