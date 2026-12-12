"""Exercise the CLI gates against the release binary, as CI does."""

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

    def test_empty_corpus(self):
        self.assertEqual(self.check().returncode, 2)

    def test_missing_checker(self):
        (self.examples / "valid.sl").write_text("print(1)")
        self.assertEqual(self.check(self.root / "missing").returncode, 2)

    def test_type_errors_are_outside_the_syntax_gate(self):
        (self.examples / "typed.sl").write_text('let x: Int = "bad"')
        result = self.check()
        self.assertEqual(result.returncode, 0, result)

    def test_whitespace_in_path(self):
        (self.examples / "broken file.sl").write_text("let x = (")
        result = self.check()
        self.assertEqual(result.returncode, 1, result)
        self.assertIn("1 example(s) parsed, 1 broken", result.stdout)


class ArityScan(unittest.TestCase):
    def scan(self, binary, source):
        return subprocess.run(
            ["bash", ROOT / "bench/engine-parity/checkscan.sh"],
            env=dict(os.environ, SOLI=str(binary)), input=source,
            capture_output=True, text=True, timeout=30,
        )

    def test_missing_checker(self):
        with tempfile.TemporaryDirectory() as directory:
            result = self.scan(Path(directory) / "missing", "1\n")
        self.assertEqual(result.returncode, 2, result)

    def test_normal_runtime_error(self):
        result = self.scan(SOLI, "1 / 0\n")
        self.assertEqual(result.returncode, 0, result)


class Corpus(unittest.TestCase):
    def test_binary_path_with_spaces(self):
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "my soli"
            binary.symlink_to(SOLI)
            expected = Path(directory) / "expected"
            expected.write_text("1\n")
            result = subprocess.run(
                ["bash", ROOT / "bench/engine-parity/sweep.sh"],
                env=dict(os.environ, SOLI=str(binary), EXPECTED=str(expected)),
                input="1\n", capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(result.returncode, 0, result)


    def test_final_expression_without_a_newline(self):
        with tempfile.TemporaryDirectory() as directory:
            expected = Path(directory) / "expected"
            expected.write_text("1\nwrong\n")
            for script, status, marker in [
                ("sweep", 1, "1 divergences out of 2"),
                ("checkscan", 0, "out of 2 probed"),
                ("panicscan", 0, "across 2 expressions"),
            ]:
                result = subprocess.run(
                    ["bash", ROOT / "bench/engine-parity" / (script + ".sh")],
                    env=dict(os.environ, SOLI=str(SOLI), EXPECTED=str(expected)),
                    input="1\n2", capture_output=True, text=True, timeout=30,
                )
                self.assertEqual(result.returncode, status, result)
                self.assertIn(marker, result.stdout)


if __name__ == "__main__":
    unittest.main()
