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


class AgentTests(unittest.TestCase):
    def test_extract(self):
        block = "```soli\ndef f()\nend\n```\n"
        self.assertEqual(agents.extract("Intro\n" + block), "def f()\nend\n")
        for text in ["done", "def fake()", block * 2, "```python\npass\n```"]:
            self.assertEqual(agents.extract(text), "")

    def test_plan(self):
        cmd = [sys.executable, agents.__file__, "--soli", sys.executable, "--output", "unused"]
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


if __name__ == "__main__":
    unittest.main()
