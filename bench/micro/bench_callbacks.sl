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

def copy_push(values)
  result = []
  for v in values
    result.push(v)
  end
  return result
end

def copy_add(values)
  result = []
  for v in values
    result += [v]
  end
  return result
end

def sum_each(values)
  total = 0
  values.each(fn(x) { total += x })
  return total
end

def run_callbacks(n, threshold)
  ids = []
  rows = []
  parts = []
  for i in 1..n
    ids.push(i)
    parts.push("abcdefgh")
    rows.push({"id": i, "score": i % 100})
  end
  compare_pair("add_array/push", n, 1, fn() copy_add(ids), fn() copy_push(ids))
  compare_pair("reduce_array/push", n, 1, fn() ids.reduce(fn(a, x) a + [x], []), fn() copy_push(ids))
  compare_pair("reduce_text/join", n, 2, fn() parts.reduce(fn(a, x) a + x, ""), fn() parts.join(""))
  compare_pair("reduce/sum", n, 10, fn() ids.reduce(fn(a, x) a + x, 0), fn() ids.sum())
  compare_pair("reduce/each", n, 10, fn() ids.reduce(fn(a, x) a + x, 0), fn() sum_each(ids))
  compare_pair("captured/literal", n, 10, fn() ids.count(fn(x) x > threshold), fn() ids.count(fn(x) x > 10))
  compare_pair("filter_first/find", n, 10, fn() ids.filter(fn(x) x > 10).first(), fn() ids.find(fn(x) x > 10))
  compare_pair("filter_length/count", n, 10, fn() ids.filter(fn(x) x > 10).length, fn() ids.count(fn(x) x > 10))
  compare_pair("map/pluck", n, 5, fn() rows.map(fn(row) row["score"]), fn() rows.pluck("score"))
  compare_pair("map_sum/sum_by", n, 5, fn() rows.map(fn(row) row["score"]).sum(), fn() rows.sum_by("score"))
end

for n in [500, 1000, 2000, 4000]
  run_callbacks(n, 10)
end
