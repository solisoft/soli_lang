# Compare current APIs on fixtures where the results are equivalent.
# Each output row gives the operation pair, size and median ms per call.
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

def drain(values)
  total = 0
  while values.length > 0
    total += values[0]
    values = values.shift()
  end
  return total
end

def visit(values)
  total = 0
  for v in values
    total += v
  end
  return total
end

def run(n)
  rows = []
  ids = []
  selected = []
  for i in 1..n
    # Every occurrence of an ID carries the same payload.
    id = i % (n / 2).to_i
    rows.push({"id": id, "label": "item"})
    ids.push(i)
    if i % 2 == 0
      selected.push(i)
    end
  end
  compare_pair("uniq/uniq_by", n, 1, fn() rows.uniq(), fn() rows.uniq_by("id"))
  # The left side is already unique and ordered.
  compare_pair("filter_contains/intersection", n, 1, fn() ids.filter(fn(i) selected.contains(i)),
    fn() ids.intersection(selected))
  compare_pair("shift_loop/for", n, 1, fn() drain(ids), fn() visit(ids))
  compare_pair("sort_first/min_by", n, 4, fn() rows.sort_by("id").first(), fn() rows.min_by("id"))
end

for n in [500, 1000, 2000, 4000]
  run(n)
end

for n in [2000, 8000, 32000, 128000]
  text = "éあa😄" * (n / 4).to_i
  compare_pair("substring/truncate", n, 100, fn() text.substring(0, 20), fn() text.truncate(20, ""))
  compare_pair("insert_zero/concat", n, 50, fn() text.insert(0, "X"), fn() "X" + text)
end

# Vary the number of distinct rows independently of the array length.
def run_distinct(distinct)
  rows = []
  for i in 1..4000
    rows.push({"id": i % distinct, "name": "item"})
  end
  compare_pair("uniq/uniq_by:distinct", distinct, 1, fn() rows.uniq(), fn() rows.uniq_by("id"))
end

for distinct in [1, 4, 16, 4000]
  run_distinct(distinct)
end
