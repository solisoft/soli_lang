# kernels: up_to, below, backwards, skip_even, first_over, nested, reused_name, assigned_variable, counted_by_while, times_sum, each_sum, all_small, any_equal, block_scope, at_the_top, past_the_top, in_range, named_like_a_builtin, long_block, depth_in_blocks, value_of_block
# `for` over a range, `next`, `break`, and the blocks that are loops.
def up_to(n: Int) -> Int
  total = 0
  for i in 1..n
    total += i
  end
  total
end

def below(from: Int, to: Int) -> Int
  count = 0
  for i in from...to
    count += 1
  end
  count
end

def backwards(n: Int) -> Int
  count = 0
  for i in n..1
    count += 1
  end
  count
end

def skip_even(n: Int) -> Int
  total = 0
  for i in 0...n
    next if i % 2 == 0

    total += i
  end
  total
end

def first_over(limit: Int) -> Int
  square = 0
  for i in 0..1000
    square = i * i
    break if square > limit
  end
  square
end

def nested(n: Int) -> Int
  total = 0
  for i in 0...n
    for j in i...n
      next if j == 2
      break if j == 4

      total += i * 10 + j
    end
  end
  total
end

# The loop's variable is its own, whatever the function calls something else.
def reused_name(n: Int) -> Int
  i = 100
  for i in 0...n
    i
  end
  i
end

def assigned_variable(n: Int) -> Int
  count = 0
  for i in 0...n
    count += 1
    i = i + 5
  end
  count
end

def counted_by_while(n: Int) -> Int
  i = 0
  total = 0
  while i < n
    i += 1
    next if i == 3

    total += i
  end
  total
end

def times_sum(n: Int) -> Int
  total = 0
  n.times do |i|
    total += i
  end
  total
end

def each_sum(n: Int) -> Int
  total = 0
  (1..n).each do |i|
    next if i == 2
    break if i == 5

    twice = i * 2
    total += twice
  end
  total
end

def all_small(n: Int) -> Bool
  (0...n).all? { |i| i < 10 }
end

def any_equal(n: Int, wanted: Int) -> Bool
  (1..n).any? do |i|
    square = i * i
    square == wanted
  end
end

def block_scope(n: Int) -> Int
  x = 7
  (0...n).each do |x|
    x = x + 1
  end
  x
end

def at_the_top(n: Int) -> Int
  count = 0
  for i in n...9223372036854775807
    count += 1
  end
  count
end

# `..` cannot include the largest Int, even when the range is empty.
def past_the_top(from: Int, to: Int) -> Int
  count = 0
  for i in from..to
    count += 1
  end
  count
end

def in_range(n: Int) -> Bool
  found = false
  for i in 0..3
    found = true if i == n
  end
  found
end

def named_like_a_builtin(n: Int) -> Int
  column = n * 2
  print = column + 1
  for len in 0...n
    print += len
  end
  print
end

# A block's range has a length limit; `for` has none.
def long_block(n: Int) -> Bool
  (0...n).any? { |i| i == 3 }
end

# A block runs a frame deeper than the function around it.
def depth_in_blocks(n: Int) -> Int
  deepest = 0
  (0...1).each do |i|
    deepest = depth_in_blocks(n - 1) + 1 if n > 0
  end
  deepest
end

# Every number is true to a condition, 0 included.
def value_of_block(n: Int) -> Bool
  (0...n).any? { |i| i }
end

for n in [-1, 0, 1, 5, 12]
  print(n, up_to(n), below(-3, n), backwards(n), skip_even(n), nested(n))
  print(reused_name(n), assigned_variable(n), counted_by_while(n), times_sum(n), each_sum(n))
  print(all_small(n), any_equal(n, 16), block_scope(n), in_range(n), named_like_a_builtin(n))
  print(value_of_block(n))
end
print(first_over(50), first_over(-1), first_over(100000000))
print(at_the_top(9223372036854775807), at_the_top(9223372036854775800))
BIG = 9223372036854775807
print(past_the_top(BIG - 3, BIG - 1), past_the_top(BIG, BIG - 1))
print(past_the_top(BIG - 3, BIG)) rescue print("up to the largest")
print(past_the_top(BIG, BIG)) rescue print("only the largest")
print(long_block(20000000)) rescue print("too long for a block")
print(up_to(3) == 6, column.nil?)
for n in [100, 120, 126, 127, 128, 200, 255, 256, 300]
  deep = depth_in_blocks(n) rescue "too deep"
  print(n, deep)
end
