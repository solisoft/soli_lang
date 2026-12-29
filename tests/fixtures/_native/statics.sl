# kernels: Price.with_tax, Price.total, Price.rounded, Price.each_of, Price.largest, Price.down, Price.again, Price._hidden, Price.open, Price.fill, Tools.gcd, Tools.lcm, Order.weigh, Order.due, basket, Sale.rounded, Meter#read
# `static def`s: called on their class, on a subclass, as `@other`, and bare.
class Price
  static label: String = "price"

  static def with_tax(cents: Int, rate: Int) -> Int
    cents + Price.rounded(cents * rate, 100)
  end

  static def rounded(value: Int, by: Int) -> Int
    (value + by / 2) / by
  end

  static def total(cents: Int[], rate: Int) -> Int
    sum = 0
    cents.each { |c| sum += Price.with_tax(c, rate) }
    sum
  end

  # `@rounded` and `rounded` are the ones of the class it is called on.
  static def each_of(n: Int) -> Int
    @rounded(n, 10) + rounded(n, 3)
  end

  static def largest(cents: Int[]) -> Int
    best = cents[0]
    for c in cents
      best = c if c > best
    end
    best
  end

  static def down(n: Int) -> Int
    return 0 if n == 0

    Price.down(n - 1) + 1
  end

  static def again(n: Int) -> Int
    return 0 if n == 0

    @again(n - 1) + 1
  end

  static def open(n: Int) -> Int
    Price._hidden(n) * 2
  end

  # Gives up after it wrote.
  static def fill(cells: Int[], big: Int) -> Int
    for i in 0...cells.length
      cells[i] = i
    end
    big + 1
  end

  static def said(cents: Int) -> String
    "#{@label}: #{cents}"
  end

  private

  static def _hidden(n: Int) -> Int
    n + 1
  end
end

class Sale < Price
  static def rounded(value: Int, by: Int) -> Int
    value / by * 1000
  end
end

module Tools
  static def gcd(a: Int, b: Int) -> Int
    while b != 0
      rest = a % b
      a = b
      b = rest
    end
    a
  end

  static def lcm(a: Int, b: Int) -> Int
    a / Tools.gcd(a, b) * b
  end
end

class Base
  def id
    7
  end
end

# With a parent, instances may hold anything: only its statics are compiled.
class Order < Base
  weight: Int = 2

  static def weigh(n: Int) -> Int
    n * 3
  end

  static def due(n: Int) -> Int
    Price.with_tax(Order.weigh(n), 20)
  end

  def heavy(n: Int) -> Int
    @weight * n
  end
end

class Meter
  count: Int = 0

  def read(n: Int) -> Int
    for i in 0...n
      @count += Tools.gcd(i, 6)
    end
    @count
  end
end

def basket(n: Int) -> Int
  sum = 0
  for i in 1..n
    sum += Price.with_tax(i, 20) + Tools.lcm(i, 4)
  end
  sum
end

def untyped(value)
  value
end

def attempt(label, work)
  outcome = work() rescue "raised"
  print(label, outcome.inspect)
end

BIG = 9223372036854775807

print(Price.with_tax(1000, 20), Price.total([100, 250, 333], 7), Price.rounded(7, 2))
print(Price.largest([3, 9, 4]), Price.down(20), Price.again(20), Price.open(4), Price.said(5))
print(Price.each_of(47), Sale.each_of(47), Sale.with_tax(1000, 20), Sale.rounded(7, 2))
print(Sale.again(5), Sale.total([10, 20], 50))
print(Tools.gcd(84, 36), Tools.lcm(21, 6), Order.weigh(4), Order.due(50), Order.new.heavy(6))
print(basket(30), Meter.new.read(20))

# As a value, and through `send`.
of = Price.rounded
print(of(9, 2), Price.send("rounded", 9, 2))

cells = [4, 5, 6]
attempt("overflow", fn() { Price.fill(cells, BIG) })
print(cells, Price.fill(cells, 1), cells)
attempt("too deep", fn() { Price.down(300) })
attempt("a String", fn() { Price.rounded(untyped("7"), 2) })
attempt("a missing argument", fn() { untyped(Price).rounded(7) })
attempt("division by zero", fn() { Price.rounded(7, 0) })

# The name now holds another class.
Tools = untyped(Sale)
attempt("another class", fn() { basket(3) })
