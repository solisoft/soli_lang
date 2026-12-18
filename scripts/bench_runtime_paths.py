"""Compare two optimized Soli binaries over HTTP on a disposable local app."""
from collections import defaultdict
import argparse
import json
import os
from pathlib import Path
from statistics import median
import tempfile

from bench_request_performance import HOST, fetch, measure, serve

HEADER = '''class PathsController < Controller
  def empty
    render_text("OK")
  end

'''

CONTROLLER = HEADER + '''  def ranking
    rows = []
    x = 12345
    for i in 1..2000
      x = (1103515245 * x + 12345) % 2147483648
      rows.push({"id": i, "score": x % 10000})
    end
    render_json(rows.sort_by("score").take(20))
  end

  def unicode
    text = "éあa😄" * 1000
    count = 0
    i = 0
    n = text.length
    while i < n
      if text[i] == "é"
        count += 1
      end
      i += 1
    end
    render_text(count.to_s)
  end

  def reduction
    values = []
    x = 12345
    for i in 1..20000
      x = (1103515245 * x + 12345) % 2147483648
      values.push(x % 100000)
    end
    render_text(values.reduce(fn(a, x) a + x, 0).to_s)
  end

  def records
    rows = []
    for i in 1..1000
      rows.push({"id": i % 500, "label": "item"})
    end
    render_json(rows.uniq().pluck("id"))
  end

  def preview
    text = "éあa😄" * 32000
    render_text(text.substring(0, 20))
  end

  def prepend
    text = "éあa😄" * 32000
    render_text(text.insert(0, "X").bytesize.to_s)
  end

  def dates
    t = DateTime.parse("2024-01-15T12:30:00+02:00")
    results = []
    for i in 1..1000
      results.push(t.format("%Y-%m-%d"))
    end
    render_text(results.last)
  end
end
'''


def runtime_results():
    ranking = []
    x = 12345
    for i in range(1, 2001):
        x = (1103515245 * x + 12345) % 2147483648
        ranking.append({"id": i, "score": x % 10000})
    x = 12345
    total = 0
    for _ in range(20000):
        x = (1103515245 * x + 12345) % 2147483648
        total += x % 100000
    return {
        "empty": b"OK",
        "ranking": sorted(ranking, key=lambda row: row["score"])[:20],
        "unicode": b"1000",
        "dates": b"2024-01-15",
        "records": list(range(1, 500)) + [0],
        "preview": ("éあa😄" * 5).encode(),
        "prepend": b"320001",
        "reduction": str(total).encode(),
    }


def callback_cases():
    # Keep the loop and the response identical within each pair.
    methods = []
    expected = {"empty": b"OK"}
    for name, step in [("append", "items += [i]"), ("copy", "items.push(i)")]:
        methods.append(f"""  def {name}
    items = []
    for i in 1..1000
      {step}
    end
    render_json(items)
  end""")
        expected[name] = list(range(1, 1001))
    for name, expr, result in [
        ("captured", "items.count(fn(x) x > threshold)", 19990),
        ("literal", "items.count(fn(x) x > 10)", 19990),
        ("folded", "items.reduce(fn(a, x) a + x, 0)", 200010000),
        ("summed", "items.sum()", 200010000),
        ("filtered", "items.filter(fn(x) x > 10).first()", 11),
        ("found", "items.find(fn(x) x > 10)", 11),
    ]:
        methods.append(f"""  def {name}
    items = []
    threshold = 10
    for i in 1..20000
      items.push(i)
    end
    render_json({expr})
  end""")
        expected[name] = result
    for name, expr in [("concatenated", 'parts.reduce(fn(a, x) a + x, "")'),
                       ("joined", 'parts.join("")')]:
        methods.append(f"""  def {name}
    parts = []
    for i in 1..4000
      parts.push("abcdefgh")
    end
    render_text({expr})
  end""")
        expected[name] = b"abcdefgh" * 4000
    return HEADER + "\n".join(methods) + "\nend\n", expected


def collection_cases():
    methods = []
    expected = {"empty": b"OK"}
    for method in ["merge", "update"]:
        methods.append(f"""  def {method}patches
    result = {{}}
    for i in 1..500
      patch = {{}}
      patch[i] = i
      result = result.{method}(patch)
    end
    render_json(result.values().sum())
  end""")
        expected[method + "patches"] = 125250
    methods.append("""  def prune
    values = {}
    for i in 1..2000
      values[i] = i
    end
    keys = values.keys().take(1000)
    for k in keys
      values.delete(k)
    end
    render_json(values.values().sum())
  end""")
    expected["prune"] = 1500500
    for name, item, expr, result in [
        ("sum", "i", "items.sum()", 50005000),
        ("above", "i", "items.count(fn(x) x > threshold)", 9990),
        ("weighted", "i", "items.reduce(fn(a, x) a + x * 2, 0)", 100010000),
        ("even", "i", "items.count(fn(x) x % 2 == 0)", 5000),
        ("scores", '{"score": i}', 'items.count(fn(r) r["score"] > threshold)', 9990),
        ("total", '{"score": i}', 'items.reduce(fn(a, r) a + r["score"], 0)', 50005000),
    ]:
        methods.append(f"""  def {name}
    threshold = 10
    items = []
    for i in 1..10000
      items.push({item})
    end
    render_json({expr})
  end""")
        expected[name] = result
    return HEADER + "\n".join(methods) + "\nend\n", expected


def hash_cases():
    methods = []
    expected = {"empty": b"OK"}
    for kind, key in [("int", "i"), ("text", '"column_#{i}"')]:
        for op, body, result in [
            ("write", "dest[k] = value", "dest.length"),
            ("read", "total += source[k]", "total"),
            ("transform", "dest[k] = source[k] + 1", "dest.values().sum()"),
        ]:
            name = kind + op
            setup = "" if op == "write" else "source[key] = 1"
            methods.append(f"""  def {name}
    keys = []
    source = {{}}
    dest = {{}}
    value = 1
    total = 0
    for i in 1..4000
      key = {key}
      keys.push(key)
      {setup}
    end
    for k in keys
      {body}
    end
    render_json({result})
  end""")
            expected[name] = 8000 if op == "transform" else 4000
    return HEADER + "\n".join(methods) + "\nend\n", expected


def compare(before, after, *, callbacks=False, collections=False, hashes=False):
    if hashes:
        controller, expected = hash_cases()
    elif collections:
        controller, expected = collection_cases()
    elif callbacks:
        controller, expected = callback_cases()
    else:
        controller, expected = CONTROLLER, runtime_results()
    paths = list(expected)
    timings = defaultdict(list)
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        app = work / "app"
        (app / "config").mkdir(parents=True)
        (app / "app/controllers").mkdir(parents=True)
        (app / "app/controllers/paths_controller.sl").write_text(controller)
        (app / "config/routes.sl").write_text("".join(
            f'get("/{name}", "paths#{name}")\n' for name in paths))
        env = dict(PATH=os.environ["PATH"], HOME=tmp, SOLI_HOST=HOST)
        for label, binary in [("before", before), ("after", after)] * 2:
            with serve(Path(binary).resolve(), work, env, False) as address:
                for name in paths:
                    path = "/" + name
                    data, _ = fetch(address, path)
                    actual = data if isinstance(expected[name], bytes) else json.loads(data)
                    if actual != expected[name]:
                        raise RuntimeError(f"Unexpected response on {path}: {data[:120]}")
                    elapsed = measure(address, path, 250)
                    timings[name, label].extend(elapsed)
                    print(label, name, round(median(elapsed), 2), "us", flush=True)
    for name in paths:
        a, b = [median(timings[name, label]) for label in ("before", "after")]
        print(f"{name}: {a:.2f} -> {b:.2f} us ({a / b:.2f}x)")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before")
    parser.add_argument("after")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--hashes", action="store_true", help="compare dynamic hash access")
    modes.add_argument("--collections", action="store_true", help="compare hashes and compound callbacks")
    modes.add_argument("--callbacks", action="store_true", help="compare callback and collection routes")
    compare(**vars(parser.parse_args()))
