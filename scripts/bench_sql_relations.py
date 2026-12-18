"""Time fresh many-to-many reads on a disposable SQLite database."""
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

SOURCE = """
class Article < Model
  has_and_belongs_to_many("tags")
end
class Tag < Model
  has_and_belongs_to_many("articles")
end

def read_result(mode)
  if mode == "count"
    return Article.includes_count("tags").all.first.tags_count
  end
  if mode == "direct"
    return Article.all.first.tags.map(fn(t) t.name)
  end
  if mode == "includes"
    return Article.includes("tags").all.first.tags.map(fn(t) t.name)
  end
  return Tag.all.map(fn(t) t.name)
end

def sample(n, width)
  expected = []
  for i in 1..n
    expected.push(i)
  end
  timings = {"count": [], "direct": [], "includes": [], "all": []}
  for trial in 0..7
    modes = ["direct", "includes", "count", "all"]
    if trial % 2 == 1
      modes = modes.reverse()
    end
    for mode in modes
      start = clock()
      result = read_result(mode)
      elapsed = (clock() - start) * 1000.0
      if mode == "count"
        if result != n
          throw "wrong count"
        end
      elsif result.sort() != expected
        throw "wrong targets for #{mode}"
      end
      if trial > 0
        timings[mode].push(elapsed)
      end
    end
  end
  for mode in ["direct", "includes", "count", "all"]
    print("#{mode}|#{n}|#{width}|#{timings[mode].sort()[3]}")
  end
end
"""


def seed(db, size, width):
    with sqlite3.connect(db) as conn:
        for table in ("articles", "tags", "articles_tags"):
            conn.execute(f'CREATE TABLE "{table}" (_key TEXT PRIMARY KEY, doc TEXT NOT NULL)')
        conn.execute("INSERT INTO articles VALUES (?, ?)", ("owner", '{"_key":"owner"}'))
        for i in range(1, size + 1):
            key = f"tag-{i:08d}"
            doc = {"_key": key, "name": i, "extra": "x" * width}
            conn.execute("INSERT INTO tags VALUES (?, ?)", (key, json.dumps(doc)))
            link = {"_key": key, "article_id": "owner", "tag_id": key}
            conn.execute("INSERT INTO articles_tags VALUES (?, ?)", (key, json.dumps(link)))


def run(binary):
    binary = Path(binary).resolve()
    cases = [(n, 0) for n in (250, 500, 1000, 2000, 4000)]
    for size, width in [*cases, (1000, 8192)]:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            db = root / "app.sqlite3"
            seed(db, size, width)
            (root / "bench.sl").write_text(SOURCE + f"sample({size}, {width})\n")
            env = dict(PATH=os.environ["PATH"], HOME=tmp, SOLI_DB_ADAPTER="sqlite",
                       DATABASE_URL=f"sqlite://{db}")
            subprocess.run([binary, "--vm", "bench.sl"], cwd=root, env=env, check=True)


if __name__ == "__main__":
    run(sys.argv[1])
