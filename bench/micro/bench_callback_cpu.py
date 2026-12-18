"""Measure CPU per callback workload for two Soli binaries on Unix."""
import resource
import subprocess
import sys
import tempfile
from pathlib import Path
from statistics import median

# Expression and expected result for one pass over 1..2000.
CASES = {
    "reduce": ("ids.reduce(fn(a, x) a + x, 0)", 2001000),
    "sum": ("ids.sum()", 2001000),
    "captured": ("ids.count(fn(x) x > threshold)", 1990),
    "literal": ("ids.count(fn(x) x > 10)", 1990),
    "projection": ('rows.map(fn(r) r["score"]).sum()', 2001000),
    "sum_by": ('rows.sum_by("score")', 2001000),
    "field_threshold": ('rows.count(fn(r) r["score"] > threshold)', 1990),
    "field_literal": ('rows.count(fn(r) r["score"] > 10)', 1990),
    "even": ("ids.count(fn(x) x % 2 == 0)", 1000),
    "weighted_reduce": ("ids.reduce(fn(a, x) a + x * 2, 0)", 4002000),
    "mapped_sum": ("ids.map(fn(x) x * 2).sum()", 4002000),
    "field_reduce": ('rows.reduce(fn(a, r) a + r["score"], 0)', 2001000),
}
SOURCE = """
def run(reps, threshold)
  ids = []
  rows = []
  for i in 1..2000
    ids.push(i)
    rows.push({"score": i})
  end
  total = 0
  for i in 1..reps
    total += EXPRESSION
  end
  return total
end
print(run(REPS, 10))
"""


def cpu():
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def compare(before, after):
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "case.sl"
        for name, (expr, expected) in CASES.items():
            samples = [[], []]
            # Keep the shortest kernels above process startup noise.
            extra = {"sum": 100000, "literal": 10000, "reduce": 3000}.get(name, 1000)
            for index in (0, 1, 1, 0, 0, 1):
                times = []
                for reps in (100, 100 + extra):
                    path.write_text(SOURCE.replace("EXPRESSION", expr).replace("REPS", str(reps)))
                    start = cpu()
                    output = subprocess.check_output([(before, after)[index], "--vm", path])
                    times.append(cpu() - start)
                    if int(output) != reps * expected:
                        raise ValueError(f"Incorrect result for {name}")
                samples[index].append((times[1] - times[0]) * 1_000_000 / extra)
            a, b = map(median, samples)
            print(f"{name}: {a:.2f} -> {b:.2f} us per call", flush=True)


if __name__ == "__main__":
    compare(*sys.argv[1:])
