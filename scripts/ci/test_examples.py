"""Exercise the examples gate against the release binary, as CI does."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
SOLI = Path(os.environ.get("SOLI", ROOT / "target/release/soli")).resolve()


class Examples(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.examples = self.root / "examples"
        self.examples.mkdir()

    def check(self, binary=SOLI):
        return subprocess.run(
            ["bash", ROOT / "scripts/check-examples.sh"],
            cwd=self.root, env=dict(os.environ, SOLI=str(binary)),
            capture_output=True, text=True, timeout=30,
        )

    def test_whitespace_in_path(self):
        (self.examples / "broken file.sl").write_text("let x = (")
        result = self.check()
        self.assertEqual(result.returncode, 1, result)
        self.assertIn("1 example(s) parsed, 1 broken", result.stdout)


if __name__ == "__main__":
    unittest.main()
