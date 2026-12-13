"""No accounts needed. SOLI must point to a build with the AI tools."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

import agents
from check_samples import EXTRA, grade, probe, reference


class AgentTests(unittest.TestCase):
    def test_extract(self):
        block = "```soli\ndef f()\nend\n```\n"
        self.assertEqual(agents.extract("Intro\n" + block), "def f()\nend\n")
        for text in ["done", "def fake()", block * 2, "```python\npass\n```"]:
            self.assertEqual(agents.extract(text), "")

    def test_capture_is_the_graded_output(self):
        for task in agents.TASKS:
            with self.subTest(task=task):
                result = {}
                self.assertEqual(grade(task, reference(task), result), 0)
                self.assertEqual(result["expected"], result["actual"])
                self.assertEqual(probe(task, reference(task)), EXTRA[task][1])
        result = {}
        wrong = "def deliveries(batch, send_mail)\n  [0, 0]\nend"
        self.assertEqual(grade("mail-result", wrong, result), 1)
        self.assertEqual(result["actual"], [[0, 0]] * 3)
        self.assertNotEqual(result["actual"], result["expected"])

    def test_plan(self):
        cmd = [sys.executable, agents.__file__, "--soli", sys.executable, "--output", "unused"]
        self.assertIn("16 trials", subprocess.check_output(cmd + ["--duel"], text=True))
        self.assertIn("24 trials", subprocess.check_output(cmd, text=True))
        self.assertIn("1 trials", subprocess.check_output(
            cmd + ["--agent", "grok", "--arm", "plain", "--task", "mail-result"], text=True))

    def test_bridge(self):
        binary = shutil.which(os.environ.get("SOLI", "soli"))
        self.assertTrue(binary)
        for task, (tool, signature, _, fixture) in agents.TASKS.items():
            with self.subTest(task=task), tempfile.TemporaryDirectory() as d:
                root = Path(d)
                (root / "app").mkdir()
                (root / "app/sample.sl").write_text(fixture + "\n")
                marker = root / "calls"
                args = {} if tool == "doctor" else {"symbol": signature.split("(")[0]}
                methods = [("initialize", {"protocolVersion": "2025-03-26"}),
                           ("tools/list", {}), ("tools/call", {"name": "repl"}),
                           ("tools/call", {"name": tool, "arguments": args})]
                lines = [json.dumps(dict(jsonrpc="2.0", method=m, params=p, id=i))
                         for i, (m, p) in enumerate(methods)]
                result = subprocess.run(
                    [sys.executable, agents.__file__, "bridge", binary, d, tool, marker],
                    input="\n".join(lines) + "\n", text=True, capture_output=True,
                    check=True, timeout=10)
                _, listing, refusal, answer = map(json.loads, result.stdout.splitlines())
                tools = listing["result"]["tools"]
                self.assertEqual([x["name"] for x in tools], [tool])
                self.assertTrue(tools[0]["annotations"]["readOnlyHint"])
                self.assertEqual(refusal["error"]["code"], -32601)
                data = json.loads(answer["result"]["content"][0]["text"])
                self.assertTrue(data["findings" if tool == "doctor" else "facts"])
                self.assertEqual(marker.read_text(), tool + "\n")
                trace = json.loads((root / "calls.trace").read_text())
                self.assertEqual(trace["arguments"], args)
                self.assertEqual(json.loads(trace["result"]), data)


if __name__ == "__main__":
    unittest.main()
