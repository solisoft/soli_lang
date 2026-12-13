"""Small public contracts for the checker and formatter. No database or model."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest


class Contracts(unittest.TestCase):
    def test_parser_seeds_format_twice_or_reject_without_rewriting(self):
        seeds = Path(__file__).resolve().parents[2] / "fuzz/seeds/parse_program"
        # Historical syntax in the parser corpus remains useful negative input.
        rejected = {"duration.sl": 'found: "as"', "solidb_bench.sl": 'found: "end"'}
        files = sorted(seeds.glob("*.sl"))
        self.assertGreaterEqual(len(files), 44)
        with tempfile.TemporaryDirectory() as work:
            for seed in files:
                with self.subTest(seed=seed.name):
                    path = Path(work) / seed.name
                    path.write_bytes(seed.read_bytes())
                    for run in range(2):
                        before = path.read_bytes()
                        result = subprocess.run(
                            ["soli", "fmt", path.name], cwd=work, text=True,
                            capture_output=True, timeout=15,
                        )
                        self.assertEqual(result.returncode, int(seed.name in rejected))
                        if seed.name in rejected:
                            self.assertIn(rejected[seed.name], result.stderr + result.stdout)
                        if run or seed.name in rejected:
                            self.assertEqual(path.read_bytes(), before)

    def test_strict_before_and_after_formatting(self):
        cost = 'def cost(n: Int) -> String\n  "ok"\nend\n'
        arr = "let xs: Array<Int> = [1,2]\n"
        table = 'let h: Hash<String, Int> = {"a": 1}\n'
        named = 'def f(x: Int, y: String) -> Int\n x\nend\n'
        grid = 'let grid: Array<Array<Int>> = [[1]]\n'
        rows = 'let rows: Array<Hash<String, Int>> = [{"a": 1}]\n'
        maybe = 'def f(xs: Array<Int>?) -> Void\n'
        cases = [
            (arr + 'let add = xs.push\nlet ys = [1]\nadd = ys.push\nadd("dynamic")', None, None),
            (arr + 'let add = [1].push\nadd = xs.push\nadd("bad")', "E0401", 4),
            (arr + 'let add = xs.push\nif true\n let add = [1].push\n add("dynamic")\nend\nadd("bad")', "E0401", 7),
            (arr + 'let add = xs.insert\nadd("index", 2)', "E0401", 3),
            (arr + 'let add = xs.push\nlet value: Any = add(3)\nvalue.push("dynamic")', None, None),
            ('const ITEMS: Array<Int> = [1]\nITEMS.push("bad")', "E0401", 2),
            ('const ITEMS: Array<Int> = [1]\nITEMS.push(2)', None, None),
            ('const ITEMS = [1]\nITEMS.push("dynamic")', None, None),
            (table + 'const ALIAS = h\nALIAS["b"] = "bad"', "E0401", 3),
            (table + 'const ALIAS = h\nALIAS["b"] = 2', None, None),
            (arr + 'let add = xs.push\nlet ys = add(3)\nys.push("bad")', "E0401", 4),
            (arr + 'let add = xs.push\nlet ys = add(3)\nys.push(4)', None, None),
            (arr + 'let add = xs.push\nadd(3).push("bad")', "E0401", 3),
            (arr + 'let add = xs.push\nadd(3).push(4)', None, None),
            (arr + 'let add = xs.push\nadd(1, 2)', "E0403", 3),
            (arr + 'let add = xs.push\nadd(value: 2)', "E0405", 3),
            (arr + 'let add = xs.unshift\nadd(2, "bad")', "E0401", 3),
            (arr + 'let add = xs.unshift\nadd(2, 3)', None, None),
            (arr + 'let add = xs.insert\nadd(0, 3, "bad")', "E0401", 3),
            (arr + 'let add = xs.insert\nadd(0, 3, 4)', None, None),
            (arr + 'let add = xs.concat\nlet more = add\nmore([1], ["bad"])', "E0401", 4),
            (arr + 'let add = xs.concat\nlet more = add\nmore([1], [2])', None, None),
            ('let xs = [1]\nlet add = xs.push\nadd(3).push("dynamic")', None, None),
            (arr + 'let add = xs.push\nadd("bad")', "E0401", 3),
            (arr + 'let add = xs.push\nlet r: Array<Int> = add(2)', None, None),
            ('let ys = [1]\nys.push("new").push(2)', None, None),
            (maybe + ' xs&.push("bad")\nend', "E0401", 2),
            (maybe + ' xs&.push(2)\nend', None, None),
            (maybe + ' return if xs.nil?\n xs.push("bad")\nend', "E0401", 3),
            (maybe + ' return if xs.nil?\n xs.push(2)\nend', None, None),
            ('def f(xs: Array<Int>?) -> Array<Int>\n xs&.push(2)\nend', "E0406", 2),
            ('def f(xs: Array<Int>?) -> Array<Int>?\n xs&.push(2)\nend', None, None),
            (grid + 'for row in grid\n row.push("bad")\nend', "E0401", 3),
            (grid + 'for row in grid\n row.push(2)\nend', None, None),
            (grid + 'grid.each { |row| row.push("bad") }', "E0401", 2),
            (grid + 'grid.each { |row| row.push(2) }', None, None),
            (grid + 'grid.each(fn(row: Any) { row.push("dynamic") })', None, None),
            ('let grid = [[1]]\ngrid.each { |row| row.push("dynamic") }', None, None),
            (rows + 'rows.each { |row| row[1] = 3 }', "E0401", 2),
            (rows + 'rows.each { |row| row["x"] = "bad" }', "E0401", 2),
            (rows + 'rows.each { |row| row["x"] = 3 }', None, None),
            (named + 'print(f(y: "yes", x: 1))', None, None),
            (named + 'print(f(y: 1, x: 1))', "E0401", 4),
            (arr + 'let ys = xs\nlet zs = ys\nzs.push("bad")', "E0401", 4),
            (arr + 'let ys = xs\nlet zs = ys\nzs.push(3)', None, None),
            (arr + 'let ys = xs\nys[0] = "bad"', "E0401", 3),
            (arr + 'let ys = xs\nys[0] = 3', None, None),
            (table + 'let alias = h\nalias["b"] = "bad"', "E0401", 3),
            (table + 'let alias = h\nalias[1] = 2', "E0401", 3),
            (table + 'let alias = h\nalias["b"] = 2', None, None),
            ('let xs = [1,2]\nxs.push("dynamic")', None, None),
            ('def f(b: Bool) -> Int\n return 1 if b\nend', "E0401", 2),
            ('def f(b: Bool) -> Int\n return 1 if b\n return 2\nend', None, None),
            ('def f(s: String?) -> String\n s ?? "fallback"\nend', None, None),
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
                    if "n: Any" in source:
                        self.assertIn("n: Any", formatted)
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
