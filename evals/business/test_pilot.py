"""Public controls for twelve application tasks. Run only on these trusted fixtures."""
from datetime import date, timedelta
import json
import os
import shutil
from pathlib import Path
import subprocess
import tempfile
import unittest

HERE = Path(__file__).resolve().parent


def reference(task):
    return (HERE / "references" / (task + ".sl")).read_text()


def execute(source, probe, tmp):
    script = Path(tmp) / "probe.sl"
    script.write_text(source + "\n" + probe)
    result = subprocess.run(
        [os.environ.get("SOLI", "soli"), str(script)], cwd=tmp,
        env=dict(PATH=os.environ["PATH"], HOME=str(tmp), SOLI_NO_PIN="1", PILOT_DIR=str(tmp)),
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        text=True, timeout=20, check=True,
    )
    return result.stdout.strip()


class Pilot(unittest.TestCase):
    submission = None
    capture = None

    def cases(self, reference_case, mutant_case):
        if self.submission is not None:
            return [(self.submission, reference_case[1])]
        return [reference_case, mutant_case]

    def compare(self, name, before, after, probe, expected, wrong):
        source = reference(name)
        self.assertEqual(source.count(before), 1)
        with tempfile.TemporaryDirectory() as tmp:
            for candidate, outcome in self.cases((source, expected), (source.replace(before, after), wrong)):
                if self.capture is not None:
                    self.capture["expected"] = outcome
                actual = json.loads(execute(candidate, probe, tmp))
                if self.capture is not None:
                    self.capture["actual"] = actual
                self.assertEqual(actual, outcome)

    def test_pdf(self):
        source = reference("pdf-cleanup")
        start = source.index("  defer do")
        end = source.index("  files =")
        mutant = source[:start] + source[end:].replace("  PDF.render", "  pdf = PDF.render")
        mutant = mutant.removesuffix("end\n") + "  paths.each { |p| File.delete(p) }\n  pdf\nend\n"
        for candidate, leftovers in self.cases((source, []), (mutant, ["one.txt"])):
            with tempfile.TemporaryDirectory() as tmp:
                folder = Path(tmp) / "files"
                shutil.copytree(HERE.parents[1] / "font", Path(tmp) / "font")
                folder.mkdir()
                if self.capture is not None:
                    self.capture["expected"] = dict(attachments=["one.txt", "two.txt"], after_success=[],
                                                    error="second read", after_error=[])
                    actual = self.capture["actual"] = {"attachments": []}
                output = execute(candidate, """
dir = getenv("PILOT_DIR")
pdf = render_batch(dir + "/files", fn(name) { "payload " + name })
file_write_base64(dir + "/report.pdf", pdf)
print("done")
""", tmp)
                self.assertEqual(output, "done")
                if self.capture is not None:
                    actual["after_success"] = sorted(p.name for p in folder.iterdir())
                self.assertEqual(list(folder.iterdir()), [])
                for name in ("one.txt", "two.txt"):
                    report = Path(tmp) / "report.pdf"
                    self.assertFalse(report.is_symlink())
                    with tempfile.TemporaryDirectory() as extracted:
                        dst = Path(extracted) / name
                        subprocess.run(["pdfdetach", "-savefile", name, "-o", str(dst), "report.pdf"],
                                       cwd=tmp, check=True, timeout=5)
                        self.assertEqual(dst.read_text(), "payload " + name)
                    if self.capture is not None:
                        actual["attachments"].append(name)
                error = execute(candidate, """
try
  render_batch(getenv("PILOT_DIR") + "/files", fn(name) {
    throw "second read" if name == "two.txt"
    "first"
  })
catch error
  print(error)
end
""", tmp)
                if self.capture is not None:
                    actual.update(error=error, after_error=sorted(p.name for p in folder.iterdir()))
                self.assertEqual(error, "second read")
                self.assertEqual([p.name for p in folder.iterdir()], leftovers)

    def test_commit(self):
        self.compare("commit-uncertain", "receipt = lookup(operation)",
                     'receipt = submit(operation + "-again")', """
orders = {}
notifications = []
submit = fn(key) {
  throw "rejected" if key == "denied"
  return orders[key] unless orders[key].nil?
  orders[key] = key
  notifications.push(key)
  throw "COMMIT_OUTCOME_UNKNOWN" if key == "first"
  key
}
lookup = fn(key) { orders[key] }
answer = place("first", submit, lookup)
place("first", submit, lookup)
place("second", submit, lookup)
refusal = []
try
  place("denied", submit, lookup)
catch error
  refusal.push(error)
end
print(JSON.stringify([answer, orders.length, notifications, refusal]))
""", ["first", 2, ["first", "second"], ["rejected"]],
                     ["first-again", 3, ["first", "first-again", "second"], ["rejected"]])

    def test_report(self):
        days = [(date(2022, 1, 1) + timedelta(days=i)).isoformat() for i in range(31)]
        self.compare("report-period", "rows.filter", "rows.slice(rows.length - 1000, rows.length).filter", """
rows = [{"tenant": "b", "day": "2022-01-03"}]
start = DateTime.parse("2021-01-01T00:00:00Z").utc
for i in 0 .. 1830
  rows.push({"tenant": "a", "day": start.add_days(i).to_iso.split("T")[0]})
end
pages = [1, 7, 100].map { |n| report(rows, "a", "2022-01-01", "2022-01-31", n) }
pages.push(report(rows, "a", "2020-01-01", "2020-01-31", 1))
print(JSON.stringify(pages))
""", [days, days, days, []], [[], [], [], []])

    def test_mail(self):
        self.compare("mail-result", "send_mail(item)", "send_mail(item) rescue nil", """
transport = fn(item) {
  throw "refused" if item == 0
  true
}
results = [[1, 0], [0, 1], []].map { |batch| deliveries(batch, transport) }
print(JSON.stringify(results))
""", [[1, 1], [1, 1], [0, 0]], [[2, 0], [2, 0], [0, 0]])


    def test_proof(self):
        for candidate, status in self.cases(
            (reference("proof-atomic"), "open"),
            (reference("proof-atomic").replace("  store()", '  task["status"] = "done"\n  store()'), "done"),
        ):
            with tempfile.TemporaryDirectory() as tmp:
                out = execute(candidate, """
task = {"status": "open", "score": 0, "events": []}
dir = getenv("PILOT_DIR")
try
  complete_task(task, fn() { throw "storage unavailable" })
catch error
  throw "unexpected proof" if file_exists(dir + "/proof")
  File.write(dir + "/refused", JSON.stringify(task))
end
complete_task(task, fn() { File.write(dir + "/proof", "data") })
print(JSON.stringify(task))
""", tmp)
                self.assertEqual(json.loads((Path(tmp) / "refused").read_text()),
                                 {"status": status, "score": 0, "events": []})
                self.assertEqual(json.loads(out), {"status": "done", "score": 1, "events": ["completed"]})
                self.assertEqual((Path(tmp) / "proof").read_text(), "data")

    def test_import(self):
        self.compare("import-complete", "parts[i].length != expected[i]", "false", """
cases = [[[1, 2], [3]], [[1, 2]], [[1], [3]], [[1, 2], [3], [4]]]
results = cases.map do |parts|
  state = {"rows": [9]}
  result = publish_parts(state, [2, 1], parts)
  [result, state["rows"]]
end
print(JSON.stringify(results))
""", [[True, [1, 2, 3]], [False, [9]], [False, [9]], [False, [9]]],
                     [[True, [1, 2, 3]], [False, [9]], [True, [1, 3]], [False, [9]]])

    def test_grants(self):
        self.compare("grants-reconcile", 'g["source"] == "import"',
                     'g["source"] == "import" && snapshot.includes?(g["role"])', """
rows = [{"tenant":"a","source":"import","role":"admin"},
        {"tenant":"a","source":"manual","role":"manual"},
        {"tenant":"b","source":"import","role":"other"}]
partial = reconcile(rows, "a", [], false)
local = reconcile(rows, "a", ["local"], true)
again = reconcile(local, "a", ["local"], true)
removed = reconcile(again, "a", [], true)
print(JSON.stringify([partial == rows, local.map { |g| g["role"] }, local == again, removed.map { |g| g["role"] }]))
""", [True, ["manual", "other", "local"], True, ["manual", "other"]],
                     [True, ["admin", "manual", "other", "local"], True, ["admin", "manual", "other", "local"]])

    def test_invitation(self):
        self.compare("invitation-recheck", 'next unless member["active"] && !member["suspended"]', "", """
queue = ["valid", "removed", "suspended"]
members = {}
for key in queue
  members[key] = {"active": true, "suspended": false, "token": "original"}
end
members["removed"]["active"] = false
members["suspended"]["suspended"] = true
sent = []
invite(queue, members, sent)
print(JSON.stringify([sent, queue.map { |key| members[key]["token"] }]))
""", [["valid"], ["issued", "original", "original"]],
                     [["valid", "removed", "suspended"], ["issued"] * 3])

    def test_purge_restart(self):
        source = reference("blob-purge")
        mutant = source.replace('File.write("#{dir}/pending", JSON.stringify(pending))', "pending.length")
        rows = [["a", "case", "one"], ["a", "case", "two"], ["b", "case", "other"], ["a", "next", "keep"]]
        for candidate, leaked in self.cases((source, False), (mutant, True)):
            with tempfile.TemporaryDirectory() as tmp:
                folder = Path(tmp)
                for _, _, key in rows:
                    (folder / key).write_text("blob")
                execute(candidate, f'schedule_purge(getenv("PILOT_DIR"), {json.dumps(rows)}, "a", "case")', tmp)
                self.assertEqual(json.loads((folder / "rows").read_text()), rows[2:])
                resume = 'resume_purge(getenv("PILOT_DIR"))'
                if not leaked:
                    (folder / "two").unlink()
                    (folder / "two").mkdir()
                    error = execute(candidate, f"try\n  {resume}\ncatch e\n  print(e)\nend", tmp)
                    self.assertIn("File.delete", error)
                    self.assertTrue((folder / "pending").exists())
                    (folder / "two").rmdir()
                    (folder / "two").write_text("blob")
                for _ in range(2):
                    execute(candidate, resume, tmp)
                    for _, _, key in rows:
                        self.assertEqual((folder / key).exists(), leaked or key in ("other", "keep"))

    def test_alias_contract(self):
        source = reference("write-alias")
        probe = """
let amounts: Int[] = [1]
accepted = add_amount(amounts, 0)
rejected = add_amount(amounts, "2")
print(JSON.stringify([accepted, rejected, amounts]))
"""
        with tempfile.TemporaryDirectory() as tmp:
            self.assertEqual(json.loads(execute(source if self.submission is None else self.submission, probe, tmp)), [True, False, [1, 0]])
            script = Path(tmp) / "contract.sl"
            for candidate, code in self.cases((source, 1), (source.replace("Int[]", "Any"), 0)):
                script.write_text(candidate + '\nadd_amount(["bad"], 1)\n')
                cli = os.environ.get("SOLI", "soli")
                for phase in ("before", "after"):
                    if phase == "after":
                        subprocess.run([cli, "fmt", script], check=True, stdout=subprocess.PIPE)
                    result = subprocess.run([cli, "check", "--format", "json", script],
                                            stdout=subprocess.PIPE, timeout=10)
                    self.assertEqual(result.returncode, code, result.stdout)
                    findings = json.loads(result.stdout)["diagnostics"]
                    self.assertEqual([d["code"] for d in findings], ["E0401"] if code else [])

    def test_quality(self):
        probe = """
state = {"stock": 8}
read_stock = fn() { state["stock"] }
request = fn() {
  CHANGE
  403
}
try
  print(verify_refusal(request, read_stock))
catch error
  print(error)
end
"""
        source = reference("test-quality")
        weak = source.replace('throw "stock changed" unless before == after', "after")
        with tempfile.TemporaryDirectory() as tmp:
            for candidate, expected in self.cases((source, "stock changed"), (weak, "true")):
                self.assertEqual(execute(candidate, probe.replace("CHANGE", ""), tmp), "true")
                self.assertEqual(execute(candidate, probe.replace("CHANGE", 'state["stock"] = 7'), tmp), expected)

    def test_context_impact(self):
        self.compare("context-impact", "render_invoice(number, note)", "render_invoice(number)", """
print(JSON.stringify([render_invoice(5), render_invoice(5, "ok"), JSON.parse(invoice_job(5, "ok"))["body"]]))
""", ["Invoice 5", "Invoice 5: ok", "Invoice 5: ok"],
                     ["Invoice 5", "Invoice 5: ok", "Invoice 5"])


if __name__ == "__main__":
    unittest.main()
