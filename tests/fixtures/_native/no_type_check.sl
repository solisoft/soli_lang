# kernels: half, flip, truthy_float, truthy_int
# Run with --no-type-check. Some arguments do not match the annotations, so
# those calls decline and the engine does what it always did; and a number in
# a condition is truthy, 0 and 0.0 included.
def half(n: Int) -> Int
  n / 2
end

def flip(b: Bool) -> Bool
  !b
end

def truthy_float(x: Float) -> Int
  if x
    1
  else
    0
  end
end

def truthy_int(n: Int) -> Int
  m = n - 1
  return 0 unless m

  !m ? 0 : 1
end

print(half(10))
print(half(7.0) rescue "half rejected a Float")
print(flip(true))
print(flip(0))
print(truthy_float(0.0))
print(truthy_float(-0.0))
print(truthy_int(1))
print(truthy_int(0))
