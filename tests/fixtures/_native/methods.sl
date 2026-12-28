# kernels: Counter#run, Counter#step, Counter#spin, Counter#bare, Counter#advance, Counter#mixed, Counter#overflow, Counter#total, Counter#deep, Counter#flag, Counter#shared, Counter#own, clamp, Shape#area, Shape#sum_area, Sudoku#solve, Sudoku#taken?, Vault#open, Vault#_turn
# Methods whose class declares typed fields, called on `this`.
def clamp(n: Int) -> Int
  n > 100 ? 100 : n
end

class Counter
  count: Int = 0
  ratio: Float = 0.5
  on: Bool = false
  cells: Int[]
  other: Int[]
  label: String = "counter"

  new(cells: Int[])
    @cells = cells
    @other = cells
  end

  def step(by: Int) -> Int
    @count += by
    @count
  end

  def advance(by: Int) -> Int
    @count = @count + by
  end

  def run(n: Int) -> Int
    for i in 0...n
      @step(i)
      this.step(1)
    end
    clamp(@count)
  end

  def spin(n: Int) -> Float
    n.times do |i|
      @ratio = @ratio * 1.5 + i
      @on = !@on
    end
    @ratio
  end

  # A method called without `@`.
  def bare(n: Int) -> Int
    sum = 0
    for i in 0...n
      sum += advance(1)
    end
    sum
  end

  # Left before right: the field is read, then the method changes it.
  def mixed(n: Int) -> Int
    for i in 0...n
      @count += @step(10)
    end
    @count
  end

  def total -> Int
    sum = 0
    for cell in @cells
      sum += cell
    end
    sum
  end

  # Gives up after it wrote a field and a cell.
  def overflow(big: Int) -> Int
    for i in 0...@cells.length
      @cells[i] += 1
      @count += 1
    end
    big + @count
  end

  def deep(n: Int) -> Int
    return @count if n == 0

    @count += 1
    @deep(n - 1)
  end

  def flag(n: Int) -> Bool
    while n > 0
      n -= 1
      @on = n % 2 == 0
    end
    @on
  end

  # Two fields that hold one array.
  def shared(n: Int) -> Int
    for i in 0...n
      @cells[0] = i
      @other[0] += 100
    end
    @cells[0]
  end

  def own -> Int[]
    for i in 0...@cells.length
      @cells[i] = i
    end
    @cells
  end
end

class Loud < Counter
  def step(by: Int) -> Int
    @count += by * 1000
    @count
  end
end

class Shape
  side: Int = 3

  def area -> Int
    @side * @side
  end

  def sum_area(n: Int) -> Int
    sum = 0
    for i in 0...n
      sum += @area
    end
    sum
  end
end

class Sudoku
  cells: Int[]
  tries: Int = 0

  new(cells: Int[])
    @cells = cells
  end

  def solve -> Bool
    cell = @cells.index_of(0)
    return true if cell == -1

    for digit in 1..9
      next if @taken?(digit, cell)

      @cells[cell] = digit
      @tries += 1
      return true if @solve
    end

    @cells[cell] = 0
    false
  end

  def taken?(digit: Int, cell: Int) -> Bool
    row = cell / 9
    column = cell % 9
    corner = row / 3 * 27 + column / 3 * 3

    (0...9).any? do |n|
      digit == @cells[row * 9 + n] || digit == @cells[n * 9 + column] ||
          digit == @cells[corner + n / 3 * 9 + n % 3]
    end
  end
end

class Vault
  held: Int = 1

  def open(n: Int) -> Int
    @_turn(n) + 1
  end

  private

  def _turn(n: Int) -> Int
    n.times do |i|
      @held += i
    end
    @held
  end
end

def untyped(value)
  value
end

def attempt(label, work)
  outcome = work() rescue "raised"
  print(label, outcome.inspect)
end

BIG = 9223372036854775807

cells = [5, 6, 7]
counter = Counter.new(cells)
print(counter.run(5), counter.count, counter.run(50), counter.count)
print(counter.spin(7), counter.ratio, counter.on, counter.bare(3), counter.mixed(2), counter.total)
print(counter.flag(4), counter.deep(20), counter.count)
attempt("overflow", fn() { counter.overflow(BIG) })
print(counter.count, counter.cells, cells)
attempt("too deep", fn() { counter.deep(300) })
print(counter.count)
print(counter.shared(3), cells, counter.own, cells)

# An override, a field that is not what it was declared, a missing one.
loud = Loud.new([1])
print(loud.run(3), loud.count, loud.total)
counter.count = untyped("many")
attempt("a String in an Int field", fn() { counter.run(1) })
counter.cells = untyped([1, "two"])
counter.count = 0
attempt("a String cell", fn() { counter.total })
counter.cells = untyped(nil)
attempt("no cells", fn() { counter.total })
print(counter.run(2))

shape = Shape.new
print(shape.area, shape.sum_area(4))
shape.side = 5
print(shape.area, shape.sum_area(4))

grid = "530070000600195000098000060800060003400803001700020006060000280000419005000080079"
sudoku = Sudoku.new(grid.chars.map(&:to_i))
print(sudoku.solve, sudoku.tries, sudoku.cells.join)
broken = Sudoku.new(("55" + "0" * 79).chars.map(&:to_i))
print(broken.taken?(5, 2), broken.taken?(4, 2), broken.solve) if false
print(broken.taken?(5, 2), broken.taken?(4, 2))

vault = Vault.new
print(vault.open(4), vault.held)
attempt("a private method", fn() { untyped(vault)._turn(3) })
print(vault.held)
