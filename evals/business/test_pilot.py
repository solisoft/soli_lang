"""Public controls for four proposed tasks. Run only on these trusted fixtures."""
from datetime import date, timedelta
import json
import os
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
        [os.environ.get("SOLI", "soli"), str(script)], cwd=HERE.parents[1],
        env=dict(os.environ, PILOT_DIR=str(tmp)), stdout=subprocess.PIPE,
        text=True, timeout=20, check=True,
    )
    return result.stdout.strip()


class Pilot(unittest.TestCase):
    def compare(self, name, before, after, probe, expected, wrong):
        source = reference(name)
        self.assertEqual(source.count(before), 1)
        with tempfile.TemporaryDirectory() as tmp:
            for candidate, outcome in [(source, expected), (source.replace(before, after), wrong)]:
                self.assertEqual(json.loads(execute(candidate, probe, tmp)), outcome)

    def test_pdf(self):
        source = reference("pdf-cleanup")
        start = source.index("  defer do")
        end = source.index("  files =")
        mutant = source[:start] + source[end:].replace("  PDF.render", "  pdf = PDF.render")
        mutant = mutant.removesuffix("end\n") + "  paths.each { |p| File.delete(p) }\n  pdf\nend\n"
        for candidate, leftovers in [(source, []), (mutant, ["one.txt"])]:
            with tempfile.TemporaryDirectory() as tmp:
                folder = Path(tmp) / "files"
                folder.mkdir()
                output = execute(candidate, """
dir = getenv("PILOT_DIR")
pdf = render_batch(dir + "/files", fn(name) { "payload " + name })
file_write_base64(dir + "/report.pdf", pdf)
print("done")
""", tmp)
                self.assertEqual(output, "done")
                self.assertEqual(list(folder.iterdir()), [])
                subprocess.run(["pdfdetach", "-saveall", "report.pdf"], cwd=tmp, check=True, timeout=5)
                for name in ("one.txt", "two.txt"):
                    self.assertEqual((Path(tmp) / name).read_text(), "payload " + name)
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


if __name__ == "__main__":
    unittest.main()
