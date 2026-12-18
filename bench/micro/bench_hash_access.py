"""Compare verified hash loops in two Soli VMs and, optionally, Ruby."""
import argparse
from collections import defaultdict
from pathlib import Path
from statistics import median
import subprocess
import tempfile

# Both languages execute this body. Time repeated calls for small maps to
# stay well above clock resolution. Verify the last result outside timing.
SOURCE = """
def run_access(keys, source, mode)
  result = {}
  total = 0
  value = 1
  if mode == "read"
    for k in keys
      total += source[k]
    end
    return total
  end
  if mode == "identity"
    for k in keys
      result[k] = k
    end
    return result
  end
  if mode == "write"
    for k in keys
      result[k] = value
    end
  else
    for k in keys
      result[k] = source[k] + 1
    end
  end
  return result
end

def bench_access(n, kind, reps)
  keys = []
  for i in 1..n
    k = i
    if kind == "short"
      k = "k#{i}"
    end
    if kind == "long"
      k = "example_record_attribute_#{i}"
    end
    keys.push(k)
  end
  source = {}
  writes = {}
  changed = {}
  identity = {}
  expected_sum = 0
  for i in 1..n
    k = keys[i - 1]
    value = 1
    if REVERSED
      value = i
    end
    source[k] = value
    writes[k] = 1
    changed[k] = value + 1
    identity[k] = k
    expected_sum += value
  end
  if REVERSED
    keys = keys.reverse()
  end
  for mode in ["write", "identity", "read", "transform"]
    expected = writes
    if mode == "identity"
      expected = identity
    end
    if mode == "read"
      expected = expected_sum
    end
    if mode == "transform"
      expected = changed
    end
    samples = []
    for trial in 1..61
      actual = nil
      start = clock()
      for rep in 1..reps
        actual = run_access(keys, source, mode)
      end
      elapsed = (clock() - start) * 1000000.0 / reps
      if actual != expected || (mode != "read" && actual.keys() != keys)
        throw "incorrect #{kind} #{mode}"
      end
      if trial > 10
        samples.push(elapsed)
      end
    end
    print("#{kind}|#{n}|#{mode}|#{samples.sort()[25]}")
  end
end

for kind in ["int", "short", "long"]
  bench_access(6, kind, 250)
  bench_access(4000, kind, 1)
end
"""


def compare(before, after, ruby=False, reverse=False):
    with tempfile.TemporaryDirectory() as tmp:
        sl = Path(tmp, "access.sl")
        rb = Path(tmp, "access.rb")
        source = SOURCE.replace("REVERSED", "true" if reverse else "false")
        sl.write_text(source)
        rb.write_text(source.replace("clock()", "Process.clock_gettime(Process::CLOCK_MONOTONIC)")
                      .replace("throw ", "raise ").replace("print(", "puts("))
        programs = {"before": [before, "--vm", sl], "after": [after, "--vm", sl]}
        if ruby:
            programs["ruby"] = ["ruby", "--disable-yjit", rb]
            programs["yjit"] = ["ruby", "--yjit", "-e", "abort unless RubyVM::YJIT.enabled?; load ARGV.first", rb]
        samples = defaultdict(lambda: defaultdict(list))
        for trial in range(3):
            for name in list(programs)[::1 if trial % 2 == 0 else -1]:
                lines = subprocess.check_output(programs[name], text=True).splitlines()
                if len(lines) != 24:
                    raise ValueError(f"{name} returned incomplete results")
                for line in lines:
                    case, elapsed = line.rsplit("|", 1)
                    samples[case][name].append(float(elapsed))
        print("key|size|operation|" + "|".join(programs) + " (microseconds)")
        for case, results in samples.items():
            print(case, *(f"{median(results[name]):.3f}" for name in programs), sep="|")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before")
    parser.add_argument("after")
    parser.add_argument("--ruby", action="store_true", help="also measure Ruby with and without YJIT")
    parser.add_argument("--reverse", action="store_true", help="read distinct values in reverse insertion order")
    compare(**vars(parser.parse_args()))
