# Build an ordered hash from one-entry patches or delete its first half.
# Output is operation, input size and median milliseconds over seven trials.
def apply_patches(patches, mode)
  result = {}
  for patch in patches
    if mode == "merge"
      result = result.merge(patch)
    elsif mode == "update"
      result = result.update(patch)
    else
      patch.each(fn(k, v) { result[k] = v })
    end
  end
  return result
end

def remove_keys(source, keys)
  result = source.merge({})
  for k in keys
    result.delete(k)
  end
  return result
end

def run_hashes(n)
  patches = []
  source = {}
  for i in 1..n
    patch = {}
    patch[i] = i
    patches.push(patch)
    source[i] = i
  end
  keys = source.keys().take((n / 2).to_i)
  survivors = source.except(keys)
  timings = {"merge": [], "update": [], "set": [], "delete": [], "except": []}
  modes = timings.keys()
  for trial in 0..7
    modes = modes.reverse()
    for mode in modes
      expected = source
      if mode == "delete" || mode == "except"
        expected = survivors
      end
      actual = {}
      start = clock()
      if mode == "delete"
        actual = remove_keys(source, keys)
      elsif mode == "except"
        actual = source.except(keys)
      else
        actual = apply_patches(patches, mode)
      end
      elapsed = (clock() - start) * 1000.0
      if actual != expected || actual.keys() != expected.keys()
        throw "wrong values or order for #{mode}"
      end
      if trial > 0
        timings[mode].push(elapsed)
      end
    end
  end
  for mode in modes
    print("#{mode}|#{n}|#{timings[mode].sort()[3]}")
  end
end

for n in [250, 500, 1000, 2000, 4000]
  run_hashes(n)
end
