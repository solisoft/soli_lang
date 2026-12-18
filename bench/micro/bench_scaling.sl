# Compare equivalent results as the input doubles. Setup and verification
# stay outside the measured loops. Each sample is in milliseconds per call.
def indexed(text)
  n = text.length
  i = 0
  hits = 0
  while i < n
    if text[i] == "é"
      hits += 1
    end
    i += 1
  end
  return hits
end

def walked(text)
  hits = 0
  for ch in text
    if ch == "é"
      hits += 1
    end
  end
  return hits
end

def scans(rows, lookups)
  total = 0
  i = 0
  while i < lookups
    total += rows.find_by("id", rows.length - 1 - i)["score"]
    i += 1
  end
  return total
end

def indexed_rows(rows, lookups)
  by_id = rows.index_by("id")
  total = 0
  i = 0
  while i < lookups
    total += by_id[rows.length - 1 - i]["score"]
    i += 1
  end
  return total
end

def sort_field(rows)
  return rows.sort_by("score")
end

def sort_block(rows)
  return rows.sort_by(fn(row) row["score"])
end

def measure(work, reps)
  start = clock()
  i = 0
  while i < reps
    work()
    i += 1
  end
  return (clock() - start) * 1000.0 / reps
end

def compare_pair(label, n, reps, first, second)
  if first() != second()
    throw "mismatched results for #{label}"
  end
  a = []
  b = []
  for trial in 1..7
    if trial % 2 == 0
      b.push(measure(second, reps))
      a.push(measure(first, reps))
    else
      a.push(measure(first, reps))
      b.push(measure(second, reps))
    end
  end
  print("#{label}|#{n}|#{a.sort()[3]}|#{b.sort()[3]}")
end

def run_size(n)
  rows = []
  words = []
  x = 12345
  for id in 1..n
    x = (1103515245 * x + 12345) % 2147483648
    rows.push({"id": id - 1, "score": x % 10000})
    words.push("é")
  end
  if n == 16000
    for k in [1, 2, 4, 8, 16, 32]
      compare_pair("find_by/index_by:lookups", k, 2, fn() scans(rows, k), fn() indexed_rows(rows, k))
    end
    ordered = rows.sort_by("score")
    compare_pair("ordered_field/ordered_block", n, 2, fn() sort_field(ordered), fn() sort_block(ordered))
  end
  text = words.join("")
  lookups = (n / 100).to_i
  compare_pair("index_char/iterate", n, 2, fn() indexed(text), fn() walked(text))
  compare_pair("find_by/index_by", n, 1, fn() scans(rows, lookups), fn() indexed_rows(rows, lookups))
  compare_pair("sort_by_field/sort_by_block", n, 2, fn() sort_field(rows), fn() sort_block(rows))
end

for n in [2000, 4000, 8000, 16000]
  run_size(n)
end

# A character cursor must not force a full copy on every append.
def grow_by_reading(n)
  text = "hello world this is a string"
  i = 0
  while i < n
    extra = text[i]
    text += extra
    i += 1
  end
  return text
end

def grow_from_seed(n)
  seed = "hello world this is a string"
  text = seed
  width = seed.length
  i = 0
  while i < n
    extra = seed[i % width]
    text += extra
    i += 1
  end
  return text
end

compare_pair("growing_text/fixed_seed", 8000, 3, fn() grow_by_reading(8000), fn() grow_from_seed(8000))
