"""Measure Soli VM process CPU time per preview on single-space inputs.

Run python3 bench/micro/bench_truncate_words.py path/to/soli on Unix.
The slope between short and long loops removes fixed startup and setup costs.
"""
import resource
import statistics
import subprocess
import sys


def child_cpu():
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def run(binary, expression, text, iterations):
    source = f'''
def preview(text, n)
  i = 0
  result = ""
  while i < n
    result = {expression}
    i += 1
  end
  return result
end
print(preview("{text}", {iterations}))
'''
    start = child_cpu()
    result = subprocess.check_output([binary, "--vm", "-e", source], text=True)
    elapsed = child_cpu() - start
    expected = " ".join(text.split(" ")[:20]) + "…"
    if result.rstrip("\n") != expected:
        raise ValueError(f"unexpected preview: {result!r}")
    return elapsed


def compare(binary, size):
    text = " ".join(f"word{i}" for i in range(size))
    expressions = {
        "native": "text.truncate_words(20)",
        "split": 'text.split(" ").slice(0, 20).join(" ") + "…"',
    }
    samples = {key: [] for key in expressions}
    short, long = 5000, 45000
    for trial in range(7):
        order = list(expressions)
        if trial % 2:
            order.reverse()
        for key in order:
            times = {n: run(binary, expressions[key], text, n)
                     for n in ((short, long) if trial % 2 else (long, short))}
            samples[key].append((times[long] - times[short]) * 1e6 / (long - short))
    native, split = (statistics.median(samples[k]) for k in ("native", "split"))
    print(f"{size} words: native {native:.3f} us, split/slice/join {split:.3f} us, "
          f"{split / native:.2f}x", flush=True)


if __name__ == "__main__":
    for size in (40, 400):
        compare(sys.argv[1], size)
