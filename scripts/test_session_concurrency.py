"""Exercise concurrent writes to a single cookie on a disposable SoliDB instance."""
import argparse
import base64
from concurrent.futures import ThreadPoolExecutor
from http.client import HTTPConnection
from http.cookies import SimpleCookie
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import time

from stability_load import HOST, database, port


def exercise(binary, rounds, workers, coroutines):
    password = secrets.token_hex(24)
    db_port = port()
    with tempfile.TemporaryDirectory() as tmp, database(Path(tmp), password, db_port):
        root = Path(tmp)
        address = f"http://{HOST}:{db_port}"
        db = HTTPConnection(HOST, db_port, timeout=5)
        auth = base64.b64encode(f"admin:{password}".encode()).decode()
        db.request("POST", "/_api/database", '{"name":"default"}',
                   {"Authorization": f"Basic {auth}", "Content-Type": "application/json"})
        created = db.getresponse()
        created.read()
        if created.status not in (200, 201, 202, 409):
            raise RuntimeError(f"database creation failed ({created.status})")
        db.request("POST", "/_api/database/default/collection", '{"name":"sessions"}',
                   {"Authorization": f"Basic {auth}", "Content-Type": "application/json"})
        response = db.getresponse()
        data = response.read()
        db.close()
        if response.status not in (200, 201, 202):
            raise RuntimeError(f"session collection creation failed ({response.status}) {data[:140]}")
        (root / "app/controllers").mkdir(parents=True)
        (root / "app/models").mkdir()
        (root / "config").mkdir()
        (root / "config/routes.sl").write_text(
            'get("/", "sessions#write")\nget("/part/:id", "sessions#write")\n')
        (root / "app/controllers/sessions_controller.sl").write_text("""
class SessionsController < Controller
  def write
    key = params["id"] ?? "root"
    previous = Session.get(key) ?? 0
    Session.set(key, previous + 1)
    render_text(str(previous))
  end
end
""")
        env = dict(PATH=os.environ["PATH"], HOME=tmp, SOLI_HOST=HOST, SOLIDB_HOST=address,
                   SOLI_SOLIDB_HOST=address, SOLI_SOLIDB_DATABASE="default", SOLIDB_DATABASE="default",
                   SOLIDB_USERNAME="admin", SOLIDB_PASSWORD=password, SOLI_SESSION_DRIVER="solidb",
                   SOLI_SESSION_SECRET=secrets.token_hex(32), SOLI_SESSION_ALLOW_INSECURE_HTTP="1",
                   SOLI_COROUTINES=str(coroutines))
        server_port = port()
        cmd = [binary, "serve", ".", "--strict-port", "--port", str(server_port), "--workers", str(workers)]

        def get(path, cookie="", expected=0):
            conn = HTTPConnection(HOST, server_port, timeout=5)
            try:
                conn.request("GET", path, headers={"Cookie": cookie} if cookie else {})
                r = conn.getresponse()
                body = r.read()
                if r.status != 200 or body != str(expected).encode():
                    raise RuntimeError(f"{path} returned {r.status} {body[:100]!r}, expected count {expected}")
                jar = SimpleCookie()
                for key, value in r.getheaders():
                    if key.lower() == "set-cookie":
                        jar.load(value)
                return "; ".join(f"{k}={v.coded_value}" for k, v in jar.items())
            finally:
                conn.close()

        with subprocess.Popen(cmd, cwd=tmp, env=env, stdout=subprocess.DEVNULL) as server:
            try:
                for _ in range(120):
                    if server.poll() is not None:
                        raise RuntimeError("server exited at startup")
                    try:
                        cookie = get("/")
                        break
                    except ConnectionRefusedError:
                        time.sleep(0.05)
                else:
                    raise TimeoutError("server startup")
                if not cookie:
                    raise RuntimeError("missing session cookie")
                with ThreadPoolExecutor(max_workers=7) as pool:
                    for i in range(rounds):
                        try:
                            get("/", cookie, i + 1)
                            # Each route owns one counter in the shared session.
                            # The next round catches writes lost during this burst.
                            futures = [pool.submit(get, f"/part/{j}", cookie, i) for j in range(7)]
                            for future in futures:
                                future.result()
                        except TimeoutError as e:
                            raise TimeoutError(f"session stalled at round {i + 1}") from e
                print(f"{8 * rounds} same-session requests completed with workers={workers}, coroutines={coroutines}")
            finally:
                server.terminate()
                try:
                    server.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    server.kill()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=lambda p: Path(p).resolve())
    parser.add_argument("--rounds", type=int, default=80)
    parser.add_argument("--workers", type=int, default=4)
    parser.add_argument("--coroutines", type=int, choices=[0, 1], default=1)
    exercise(**vars(parser.parse_args()))
