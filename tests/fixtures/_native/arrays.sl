# kernels: total, mean, at, last, position, holds, count_true, size_of, longest_run, doubled, swap, sort, fill, bump, scale, flip, prefix, two_names, same_array, late_overflow, late_bounds, big_undo, first_of, positions, sieve, dot, is_empty
# Arrays of Int, Float and Bool are read and written in place. A kernel that
# gives up halfway leaves them as it found them.
def total(xs: Int[]) -> Int
  sum = 0
  for x in xs
    sum += x
  end
  sum
end

def mean(xs: Float[]) -> Float
  sum = 0.0
  xs.each do |x|
    sum += x
  end
  sum / xs.length
end

def at(xs: Int[], i: Int) -> Int
  xs[i]
end

def last(xs: Float[]) -> Float
  xs[-1]
end

def position(xs: Int[], wanted: Int) -> Int
  xs.index_of(wanted)
end

def holds(xs: Bool[], wanted: Bool) -> Bool
  xs.includes?(wanted)
end

def count_true(flags: Bool[]) -> Int
  count = 0
  for flag in flags
    count += 1 if flag
  end
  count
end

def size_of(xs: Int[]) -> Int
  xs.length + xs.size() + xs.len
end

def is_empty(xs: Int[]) -> Bool
  xs.empty?
end

def longest_run(xs: Int[]) -> Int
  best = 0
  run = 0
  for x, i in xs
    if i > 0 && xs[i - 1] == x
      run += 1
    else
      run = 1
    end
    best = run if run > best
  end
  best
end

def doubled(xs: Int[]) -> Int[]
  for i in 0...xs.length
    xs[i] *= 2
  end
  xs
end

def swap(xs: Int[], i: Int, j: Int) -> Int
  held = xs[i]
  xs[i] = xs[j]
  xs[j] = held
end

def sort(xs: Int[]) -> Int[]
  for i in 0...xs.length
    for j in 0...(xs.length - 1 - i)
      swap(xs, j, j + 1) if xs[j] > xs[j + 1]
    end
  end
  xs
end

def fill(xs: Int[], value: Int) -> Int
  i = 0
  while i < xs.length
    xs[i] = value
    i += 1
  end
  value
end

def bump(xs: Int[], i: Int) -> Int
  xs[0] = 50
  xs[i] += 1
end

def scale(xs: Float[], by: Float) -> Float
  for i in 0...xs.length
    xs[i] *= by
    xs[i] += 1
  end
  xs[0]
end

def flip(flags: Bool[]) -> Bool[]
  for i in 0...flags.length
    flags[i] = !flags[i]
  end
  flags
end

def prefix(xs: Int[]) -> Int
  for i in 1...xs.length
    xs[i] = xs[i] + xs[i - 1]
  end
  xs[-1]
end

# One array under two names.
def two_names(xs: Int[], ys: Int[]) -> Int
  xs[0] = 5
  ys[0] += 1
  xs[0]
end

def same_array(xs: Int[]) -> Int
  other = xs
  other[0] = 9
  xs[0]
end

def late_overflow(xs: Int[], big: Int) -> Int
  for i in 0...xs.length
    xs[i] = xs[i] + 1
  end
  big + 1
end

def late_bounds(xs: Int[], i: Int) -> Int
  xs[0] = -1
  xs[1] = -2
  xs[0] = -3
  xs[i] = 7
end

# Enough writes that the journal turns into a copy.
def big_undo(xs: Int[], big: Int) -> Int
  for turn in 0..3
    for i in 0...xs.length
      xs[i] += turn
    end
  end
  big * 2
end

def first_of(xs: Int[], ys: Int[], pick: Bool) -> Int[]
  pick ? xs : ys
end

def positions(xs: Int[], out: Int[]) -> Int
  found = 0
  xs.each_with_index do |x, i|
    next unless x > 2

    out[found] = i
    found += 1
  end
  found
end

def sieve(marks: Bool[]) -> Int
  count = 0
  for n in 2...marks.length
    next if marks[n]

    count += 1
    multiple = n * n
    while multiple < marks.length
      marks[multiple] = true
      multiple += n
    end
  end
  count
end

def dot(xs: Float[], ys: Float[]) -> Float
  sum = 0.0
  for x, i in xs
    sum += x * ys[i]
  end
  sum
end

# What the type checker cannot see through.
def untyped(value)
  value
end

def attempt(label, work)
  outcome = work() rescue "raised"
  print(label, outcome.inspect)
end

BIG = 9223372036854775807
xs = [3, 1, 2, 2, 2, 7]
print(total(xs), total([]), mean([1.5, 2.5]), last([1.0, -0.5]), size_of(xs), longest_run(xs))
print(at(xs, 0), at(xs, -1), at(xs, -6), position(xs, 7), position(xs, 70), position([], 1))
print(holds([true], false), holds([true, false], false), count_true([true, false, true]))
print(is_empty([]), is_empty(xs))
attempt("outside", fn() { at(xs, 6) })
attempt("outside, from the end", fn() { at(xs, -7) })
attempt("empty", fn() { at([], 0) })
attempt("mean of none", fn() { mean([]) })

print(doubled(xs), xs, sort(xs), xs)
print(fill([1, 2, 3], 4), swap(xs, 0, -1), xs, prefix(xs), xs)
print(flip([true, false]), scale([1.0, 2.0], 0.5))
print(two_names(xs, xs), xs[0], same_array(xs), xs)

ys = [1, 2, 3]
print(first_of(xs, ys, false) == ys, first_of(xs, ys, true) == xs)
first_of(xs, ys, false)[0] = 100
print(ys)
out = [0, 0, 0]
print(positions(ys, out), out)
marks = (0...100).map { |i| false }
print(sieve(marks), marks[91], marks[97])
print(dot([1.0, 2.0], [3.0, 4.0]))

# Giving up leaves nothing behind: the bytecode then does the writes, once.
ones = (0...40).map { |i| 1 }
attempt("late overflow", fn() { late_overflow(ones, BIG) })
print(ones)
attempt("late bounds", fn() { late_bounds(ys, 3) })
print(ys)
many = (0...200).map { |i| i }
attempt("big undo", fn() { big_undo(many, BIG) })
print(total(many), many[199])
few = (0...5).map { |i| i }
attempt("few undo", fn() { big_undo(few, BIG) })
print(few)

# Annotations are not checked: whatever the cells hold, the answer is the
# bytecode's.
mixed = untyped([1, 2.5, 3])
attempt("a Float among Ints", fn() { total(mixed) })
attempt("a String among Ints", fn() { total(untyped([1, "two"])) })
attempt("a nil", fn() { at(untyped([nil, 1]), 0) })
attempt("a nil not read", fn() { at(untyped([nil, 1]), 1) })
attempt("not an array", fn() { total(untyped(nil)) })
attempt("a write over a String", fn() { fill(untyped([1, "two", 3]), 0) })
words = untyped([1, "two", 3])
attempt("a bump before a String", fn() { bump(words, 1) })
print(words)
attempt("a found Float", fn() { position(untyped([1.0, 2]), 1) })
nested = untyped([[1], [2]])
attempt("arrays in it", fn() { total(nested) })
print(nested)
