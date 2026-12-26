# Classes and modules the context matrix's cases may use. The test pastes this
# file above the script and the spec, and serves it as `app/services/`: every
# context sees the same classes. Names start with `Mx` so they meet nothing of
# the app's.

class MxPoint
  x: Int
  y: Int

  new(x: Int, y: Int)
    @x = x
    @y = y
  end

  def sum
    @x + @y
  end

  def to_s
    "(#{@x}, #{@y})"
  end

  static def origin
    MxPoint.new(0, 0)
  end
end

# --- objects (cases_objects.sl) ------------------------------------------

class MxCounter
  count: Int = 0
  step: Int = 1
  static total: Int = 0
  static made: Int = 0

  new(start: Int = 0, step: Int = 1)
    @count = start
    @step = step
    MxCounter.made += 1
  end

  def bump
    @count += @step
    MxCounter.total += 1
    this
  end

  def bump_by(n: Int)
    @count += n
    this
  end

  def value
    @count
  end

  def doubled
    @value * 2
  end

  def to_s
    "MxCounter(#{@count})"
  end

  static def reset
    MxCounter.total = 0
    MxCounter.made = 0
    nil
  end
end

class MxBag
  a: Int = 1
  b: String = "bee"
  items: Array = []
end

class MxDefaults
  name: String = "anon"
  tags: Array = []
  size: Int = @tags.length
  label: String = "#{@name}:#{@size}"
end

class MxAnimal
  name: String
  legs: Int = 4

  new(name: String)
    @name = name
  end

  def speak
    "..."
  end

  def describe
    "#{@name} says #{@speak}"
  end

  def kind
    "animal"
  end

  def lineage
    "animal"
  end
end

class MxDog < MxAnimal
  breed: String

  new(name: String, breed: String = "mutt")
    super(name)
    @breed = breed
  end

  def speak
    "woof"
  end

  def lineage
    super.lineage() + ">dog"
  end
end

class MxPuppy < MxDog
  new(name: String)
    super(name, "pup")
  end

  def speak
    "yip"
  end

  def lineage
    super.lineage() + ">puppy"
  end

  def loud_parent
    super.speak().upcase
  end
end

class MxBird < MxAnimal
  legs: Int = 2
end

module MxGreetable
  def greet
    "hi #{@name}"
  end

  def shout
    @greet.upcase
  end

  def origin
    "greetable"
  end
end

module MxPolite
  def greet
    "good day #{@name}"
  end

  def bow
    "*bows*"
  end
end

module MxMath
  def double(n)
    n * 2
  end

  def quadruple(n)
    double(double(n))
  end
end

class MxPerson
  include MxGreetable
  name: String

  new(name: String)
    @name = name
  end

  def origin
    "person"
  end
end

class MxGentleman
  include MxGreetable, MxPolite
  name: String

  new(name: String)
    @name = name
  end
end

class MxVault
  secret: Int = 42

  def reveal
    @_code + 1
  end

  def reveal_bare
    _code + 2
  end

  private

  def _code
    @secret
  end
end

class MxAccount
  cents: Int

  new(cents: Int)
    @cents = cents
  end

  def richer_than?(other)
    balance > other.balance
  end

  def withdraw(amount: Int)
    throw MxFundsError.new("short by #{amount - @cents}", {"short": amount - @cents}) if amount > @cents

    @cents -= amount
    @cents
  end

  def fail_plain
    throw "plain failure"
  end

  protected

  def balance
    @cents
  end
end

class MxError < Error
end

class MxFundsError < DomainError
end

# Both modules have a class of the same short name.
module MxLedger
  class Refused < DomainError
  end

  class Desk
    static def from_here
      try
        throw Refused.new("ledger")
      catch Refused e
        "caught #{e.message}"
      end
    end

    static def from_elsewhere
      try
        throw MxTreasury::Refused.new("treasury")
      catch Refused e
        "mistaken for ours"
      catch MxTreasury::Refused e
        "caught #{e.message}"
      end
    end
  end
end

module MxTreasury
  class Refused < DomainError
  end
end

class MxCodeError < Error
  code: Int

  new(code: Int)
    super("code #{code}", {"code": code})
    @code = code
  end
end

class MxConfig
  const LIMIT = 3
  KINDS = ["a", "b"]
  static PORT: Int = 8080
  static ready: Bool = false
  static log: Array = []

  static {
    this.ready = true
    this.log = ["booted"]
  }

  def over?(n)
    n > LIMIT
  end

  def limit_field
    @LIMIT
  end

  static def kinds_count
    KINDS.length
  end

  static def port_label
    "port #{this.PORT}"
  end

  static def labels
    [1, 2].map { |i| "#{this.PORT}-#{i}" }
  end

  static def limit_times(xs)
    xs.map { |x| x * LIMIT }
  end

  def self.ruby_style
    "self-dot"
  end

  class << self
    def grouped
      "grouped"
    end
  end
end

class MxShapeBase
  static def build
    this.new()
  end

  static def build_many(n)
    (1..n).map { |i| this.new() }
  end

  def kind
    "base"
  end
end

class MxCircle < MxShapeBase
  def kind
    "circle"
  end
end

interface MxDrawable
  def draw -> String
end

class MxSquare implements MxDrawable
  side: Int = 2

  def draw -> String
    "square #{@side}"
  end
end

abstract class MxFigure
  abstract def area -> Int

  def describe -> String
    "area #{@area}"
  end
end

class MxRect < MxFigure
  w: Int
  h: Int

  new(w: Int, h: Int)
    @w = w
    @h = h
  end

  def area -> Int
    @w * @h
  end
end

enum MxColor
  Red,
  Green,
  Blue
end

enum MxStatus
  Active,
  Pending(reason: String)

  def label -> String
    match self
      MxStatus.Active => "live",
      MxStatus.Pending(r) => "waiting: " + r,
    end
  end
end

class MxList
  items: Array

  new(items: Array)
    @items = items
  end

  def each_item(f)
    @items.each { |x| f(x) }
    @items.length
  end

  def transform(f)
    @items.map { |x| f(x) }
  end

  def adder
    base = @items.length
    return fn(x) { x + base }
  end

  def scaled
    return fn(x) { x * @items.length }
  end

  def total_skipping(skip)
    sum = 0
    @items.each do |x|
      next if x == skip

      sum += x
    end
    sum
  end

  # The `return` leaves the block only: `each` goes on and the method ends in nil.
  def first_over(n)
    @items.each do |x|
      # soli-lint-disable-next-line smell/return-in-block
      return x if x > n
    end
    nil
  end

  def first_over_for(n)
    for x in @items
      return x if x > n
    end
    nil
  end

  def until_big(limit)
    seen = []
    @items.each do |x|
      break if x > limit

      seen.push(x)
    end
    seen
  end

  def positives
    @items.filter { |x| x > 0 }
  end

  def push(x)
    @items.push(x)
    this
  end

  def size
    @items.length
  end
end

class MxOpts
  def configure(host: String = "localhost", port: Int = 80)
    "#{host}:#{port}"
  end

  def greet(name, greeting = "hello")
    "#{greeting} #{name}"
  end
end

class MxNode
  value: Int
  next_node: Any

  new(value: Int, next_node = nil)
    @value = value
    @next_node = next_node
  end
end

class MxGhost
  def method_missing(name, args)
    "#{name}/#{args.length}"
  end
end

class MxMoney < ValueObject
  cents: Int
  currency: String = "EUR"

  def plus(other)
    @with(cents: @cents + other.cents)
  end
end

struct MxPatch
  month: Int(1..12) = 1
  state: String(one_of: ["open", "done"]) = "open"
  tags: Array<String(max_length: 3)>(max_length: 2) = []
end

# `extends`, `public`, a `-> Void` method and a top-level constant: the
# constructs only a declaration spells. No case reads MX_LIMIT yet: a view
# sees it nil (card #1333, which holds the case to put back).
const MX_LIMIT = 3

class MxCat extends MxAnimal
  public def purr -> Void
    nil
  end
end
