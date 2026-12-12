"""Small public contracts for the checker and formatter. No database or model."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest


class Contracts(unittest.TestCase):
    def test_strict_before_and_after_formatting(self):
        cost = 'def cost(n: Int) -> String\n  "ok"\nend\n'
        arr = "let xs: Array<Int> = [1,2]\n"
        table = 'let h: Hash<String, Int> = {"a": 1}\n'
        cases = [
            (cost + 'print(cost(n: "x"))', "E0401", 4),
            (cost + "print(cost(nn: 5))", "E0405", 4),
            (cost + "print(cost(n: 5))", None, None),
            ('def cost(n: Any) -> Int\n  return n\nend', None, None),
            (arr + 'xs.push("x")', "E0401", 2),
            (arr + 'let ys = xs\nys.push("x")', "E0401", 3),
            (arr + "xs.push(3)", None, None),
            (arr + 'xs << "x"', "E0401", 2),
            (arr + 'xs += ["x"]', "E0401", 2),
            (arr + 'let ys: Int[] = [...xs, "x"]', "E0401", 2),
            (arr + 'xs.push(value: "x")', "E0405", 2),
            (arr + 'xs.push(1, 2)', "E0403", 2),
            (arr + 'xs.insert(1)', "E0403", 2),
            ('def f(s: String?) -> String\n s&.upcase\nend', "E0406", 2),
            ('def f() -> String?\n nil\nend\nprint(f().upcase)', "E0406", 4),
            ('def f(s: String?) -> Bool\n s != nil && s.upcase == "A"\nend', None, None),
            ('def f(s: String?) -> Bool\n !s.nil? && s.upcase == "A"\nend', None, None),
            ('def f(s: String?) -> String\n if s.nil?\n return ""\n else\n s = nil\n end\n s.upcase\nend', "E0406", 7),
            (table + 'h["b"] = "x"', "E0401", 2),
            (table + "h[1] = 3", "E0401", 2),
            (table + 'h["b"] = 3', None, None),
            ('let h = {"a":1}\nh["b"] = "x"', None, None),
            ('def f(s: String?) -> String\n s.upcase\nend', "E0406", 2),
            ('def f(s: String?) -> String\n return "" if s.nil?\n s.upcase\nend', None, None),
            ('def f(b: Bool) -> Int\n if b\n return 1\n end\nend', "E0401", 2),
        ]
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / "main.sl"
            for source, code, line in cases:
                with self.subTest(source=source):
                    path.write_text(source + "\n")
                    before = self.check(work, code, line)
                    subprocess.run(["soli", "fmt", path.name], cwd=work, check=True, capture_output=True)
                    formatted = path.read_text()
                    self.assertEqual(self.check(work, code, None), before)
                    subprocess.run(["soli", "fmt", path.name], cwd=work, check=True, capture_output=True)
                    self.assertEqual(path.read_text(), formatted)

    def check(self, work, code, line):
        result = subprocess.run(
            ["soli", "check", "--format", "json", "--level", "strict", "main.sl"],
            cwd=work, text=True, capture_output=True, timeout=15,
        )
        self.assertEqual(result.returncode, int(code is not None), result.stdout + result.stderr)
        diagnostics = json.loads(result.stdout)["diagnostics"]
        self.assertEqual([d["code"] for d in diagnostics], [code] if code else [])
        if line:
            self.assertEqual(diagnostics[0]["line"], line)
        return [(d["code"], d["severity"], d["message"]) for d in diagnostics]


if __name__ == "__main__":
    unittest.main()
