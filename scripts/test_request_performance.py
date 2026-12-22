"""Contract tests against a simulated SoliDB 3.9 cursor. No installed DB needed."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading

from bench_request_performance import HOST, fetch, serve

FIRST = b'{"result":[{"active":true}],"has_more":true,"id":"next","stats":{"documents_scanned":17}}'
SECOND = b'{"result":[{"active":true},{"active":false}],"has_more":false}'
COUNT = b'{"result":[3],"cached":false,"executionTimeMs":12.5,"stats":{"documents_scanned":400000,"plan":{"nodes":[{"type":"FullScan","value":"private"},{"type":"Aggregate"}]}}}'


class Cursor(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def send(self, body):
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        data = self.rfile.read(int(self.headers.get("content-length", 0)))
        if self.path.endswith("/cursor") and json.loads(data).get("profile") == "counters":
            self.send(COUNT if b"COLLECT" in data else FIRST)
        else:
            self.send(b'{"result":true}')

    def do_PUT(self):
        self.send(SECOND if self.path.endswith("/cursor/next") else b'{"result":true}')

    def do_GET(self):
        self.send(b'{"result":[]}')


def verify(binary, work, env):
    app = work / "app"
    shutil.copytree(Path(__file__).resolve().parents[1] / "tests/fixtures/_performance", app)
    with serve(binary, work, env, True) as addr:
        for path, instances in [("/scores/abc", 3), ("/client", 0)]:
            data, r = fetch(addr, path)
            assert data == (b"2" if instances else b"3"), data
            assert r["documents_instantiated"] == instances, r
            assert r["query_count"] == 1 and r["documents_loaded"] == 3, r
            assert r["db_bytes"] == len(FIRST) + len(SECOND), r
            assert r["documents_scanned"] == 17, r
        for path, code in [("/ordered", "in-memory-sort"), ("/take", "in-memory-pagination")]:
            _, r = fetch(addr, path)
            assert code in {w["code"] for w in r["performance_warnings"]}, r
        data, r = fetch(addr, "/text")
        assert data == b"OK" and r["documents_loaded"] == 1, r
        assert r["documents_scanned"] == 400000 and r["db_bytes"] == len(COUNT)
        data, r = fetch(addr, "/raw")
        assert data == b"1" and r["documents_loaded"] == 1, r
        assert r["documents_scanned"] == 400000, r
        assert r["db_bytes"] == len(COUNT)
        assert r["queries"][0]["plan"] == ["FullScan", "Aggregate"]
        assert r["queries"][0]["execution_time_ms"] == 12.5
        assert r["performance_warnings"][0]["code"] == "scan-amplification"
        assert "private" not in json.dumps(r)
    with serve(binary, work, env, False, dev=True) as addr:
        html, r = fetch(addr, "/html")
        assert r is None
        for expected in [b"__solidev_pb", b"__solidev_performance", b"vscode://file",
                         b"metrics_controller.sl", b"Scanned", b"samples"]:
            assert expected in html, (expected, html[:200])

    (app / ".env.test").write_text("APP_ENV=test\n")
    (app / "tests").mkdir()
    spec = app / "tests/metrics_spec.sl"
    spec.write_text('''describe("performance") do
test("raw") do
  r = get("/raw?password=hidden")
  assert_eq(r["status"], 200)
  assert_no_n_plus_one(r)
  assert_query_count_under(r, 2)
  assert_documents_loaded_under(r, 2)
  assert_documents_instantiated_under(r, 1)
  assert_documents_scanned_under(r, 400001)
  assert_db_bytes_under(r, 1000)
  assert_db_time_under(r, 10000)
end
end
''')

    def test(*args, failure=None):
        proc = subprocess.run([binary, "test", "--no-coverage", "--performance-report=json", *args],
                              cwd=app, env=dict(env, SOLI_TEST_SOLIDB_HOST=env["SOLIDB_HOST"]),
                              timeout=30, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        assert proc.returncode == int(failure is not None), proc.stdout
        if failure:
            assert failure in proc.stdout, proc.stdout
        data = (app / "performance-report.json").read_text()
        assert "hidden" not in data and "private" not in data and "COLLECT" not in data
        assert json.loads(data)["requests"][0]["documents_scanned"] == 400000

    test("--fail-on-n1", "--performance")
    test("--fail-on-overfetch", failure="scan-amplification")
    spec.write_text(spec.read_text().replace("400001", "1000"))
    test(failure="400,000 scanned   samples")
    print("OK  Multi-batch ORM, raw client, aggregate, dev bar, assertions, CI gates and redaction")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer((HOST, 0), Cursor) as db:
        threading.Thread(target=db.serve_forever, daemon=True).start()
        try:
            verify(Path(sys.argv[1]).resolve(), Path(tmp),
                   dict(PATH=os.environ["PATH"], HOME=tmp, SOLI_HOST=HOST, SOLI_DB_DRIVER="0",
                        SOLIDB_DATABASE="default", SOLIDB_HOST=f"http://{HOST}:{db.server_port}"))
        finally:
            db.shutdown()
