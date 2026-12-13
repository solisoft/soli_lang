"""Run a real SoliDB commit through a local proxy, lose its reply, then restart."""

from contextlib import contextmanager
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import threading
import time

HOST = "127.0.0.1"
FIXTURE = Path(__file__).resolve().parent / "fixtures/transaction_recovery.sl"


class Gateway(BaseHTTPRequestHandler):
    def forward(self):
        upstream = HTTPConnection(HOST, self.server.db_port, timeout=10)
        try:
            body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
            headers = {k: v for k, v in self.headers.items()
                       if k.lower() not in ("host", "connection", "accept-encoding")}
            upstream.request(self.command, self.path, body, headers)
            reply = upstream.getresponse()
            data = reply.read()
            status = reply.status
            if "/transaction/" in self.path and self.path.endswith("/commit"):
                self.server.commits.append(status)
                if self.server.lose_reply and len(self.server.commits) == 3 and 200 <= status < 300:
                    status, data = 504, b'{"error":"gateway timeout"}'
                    self.server.lose_reply = False
            self.send_response(status)
            self.send_header("Content-Type", reply.getheader("Content-Type", "application/json"))
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        finally:
            upstream.close()

    do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = forward

    def log_message(self, *args):
        pass


@contextmanager
def database(work, password, port):
    command = ["solidb", "--host", HOST, "--port", str(port), "--data-dir", "data"]
    env = dict(PATH=os.environ["PATH"], HOME=work, SOLIDB_ADMIN_PASSWORD=password)
    with subprocess.Popen(command, cwd=work, env=env, stdout=subprocess.DEVNULL) as db:
        try:
            for _ in range(150):
                if db.poll() is not None:
                    raise RuntimeError("SoliDB exited during startup")
                try:
                    with socket.create_connection((HOST, port), timeout=0.2):
                        break
                except OSError:
                    time.sleep(0.1)
            else:
                raise TimeoutError("SoliDB did not start")
            yield
        finally:
            db.terminate()
            try:
                db.wait(timeout=15)
            except subprocess.TimeoutExpired:
                db.kill()
                raise


def run(soli, work, gateway):
    with socket.socket() as sock:
        sock.bind((HOST, 0))
        gateway.db_port = sock.getsockname()[1]
    password = secrets.token_hex(24)
    env = dict(PATH=os.environ["PATH"], HOME=work, SOLIDB_USERNAME="admin",
               SOLIDB_PASSWORD=password, SOLIDB_DATABASE="default", SOLI_DB_DRIVER="0",
               SOLI_DB_ADAPTER="solidb", SOLIDB_HOST=f"http://{HOST}:{gateway.server_port}")
    for phase in ("write", "recover", "ack"):
        gateway.commits = []
        gateway.lose_reply = phase == "write"
        with database(work, password, gateway.db_port):
            result = subprocess.run([soli, FIXTURE], cwd=work, env=dict(env, SOLI_TEST_RECOVERY_PHASE=phase),
                                    timeout=45, text=True, stdout=subprocess.PIPE, check=True)
            commits = gateway.commits
            print(phase, result.stdout.strip(), commits)
            if result.stdout.strip() != "verified" or gateway.lose_reply:
                raise RuntimeError("fixture or fault injection did not complete")
            if phase == "write":
                if commits[:2] != [409, 409] or len(commits) != 4 or not all(
                        200 <= status < 300 for status in commits[2:]):
                    raise RuntimeError(f"unexpected commit attempts: {commits}")
            elif commits:
                raise RuntimeError("recovery replayed a transaction")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as work, HTTPServer((HOST, 0), Gateway) as gateway:
        thread = threading.Thread(target=gateway.serve_forever)
        thread.start()
        try:
            run(Path(sys.argv[1]).resolve(), work, gateway)
        finally:
            gateway.shutdown()
            thread.join()
