# Metaprogramming: respond_to?, send, method_missing, instance variable
# introspection, instance_eval / class_eval, define_method, alias_method and
# the inherited hook.

class MetaFoo
  def greet(name)
    "Hello, " + name + "!"
  end

  def method_missing(name)
    "Method '" + name + "' was called"
  end
end

class MetaRecorder
  def method_missing(name, args)
    "#{name} called with #{args.length} argument(s)"
  end
end

class MetaNamed
  name: String
  value: Int = 10
end

class MetaCounter
  count: Int = 0

  def total
    1
  end
end

class MetaStatic
  static label: String = "FooClass"
  static value: Int = 42
end

class MetaCalculator
end

class MetaBar
end

class MetaGreeter
  def say
    "hello"
  end
end

class MetaAliasFresh
  def say
    "hello"
  end
end

class MetaAliasDefined
end

class MetaAliasAfterUse
  def say
    "hello"
  end
end

class MetaLateParent
  def hello
    "hi"
  end
end

class MetaLateChild < MetaLateParent
end

class MetaLateGrandchild < MetaLateChild
end

inherited_log = []

class MetaParent
  static def inherited(child)
    inherited_log.push(child)
  end
end

class MetaChild < MetaParent
end

describe("respond_to?") do
  test("is true for a defined method") do
    assert_eq(MetaFoo.new().respond_to?("greet"), true)
  end

  test("is false for an undefined method, even with method_missing") do
    assert_eq(MetaFoo.new().respond_to?("nonexistent"), false)
  end

  test("is true for built-in methods") do
    foo = MetaFoo.new()
    assert_eq(foo.respond_to?("inspect"), true)
    assert_eq(foo.respond_to?("class"), true)
  end
end

describe("send") do
  test("calls a method by name with arguments") do
    assert_eq(MetaFoo.new().send("greet", "World"), "Hello, World!")
  end

  test("falls back to method_missing") do
    assert_eq(MetaFoo.new().send("foobar"), "Method 'foobar' was called")
  end
end

describe("method_missing") do
  test("is called for an undefined method") do
    assert_eq(MetaFoo.new().undefined_method(), "Method 'undefined_method' was called")
  end

  test("a last parameter named args collects every argument") do
    recorder = new MetaRecorder()
    assert_eq(recorder.anything(1, 2, 3), "anything called with 3 argument(s)")
    assert_eq(recorder.anything(), "anything called with 0 argument(s)")
  end
end

class MetaDelegate
  def method_missing(name, args)
    if name == "boom"
      throw {"code": 7}
    end

    "#{name}/#{args.length}"
  end

  static def method_missing(name, args)
    if name == "boom"
      throw {"code": 8}
    end

    "#{name}/#{args.length}"
  end
end

describe("method_missing, read and thrown through") do
  test("a bare read calls it, on an instance and on a class") do
    assert_eq(new MetaDelegate().total, "total/0")
    assert_eq(new MetaDelegate()&.total, "total/0")
    assert_eq(MetaDelegate.total, "total/0")
  end

  test("named arguments reach it as one hash") do
    assert_eq(new MetaDelegate().total(a: 1, b: 2), "total/1")
    assert_eq(MetaDelegate.total(a: 1, b: 2), "total/1")
  end

  test("a thrown value reaches the catch as it was thrown") do
    codes = []
    for call in [
      fn(x) { new MetaDelegate().boom() },
      fn(x) { new MetaDelegate().boom },
      fn(x) { MetaDelegate.boom() },
      fn(x) { MetaDelegate.boom },
      fn(x) { new MetaDelegate().send("boom") }
    ]
      try
        call(1)
      catch e
        codes.push(e["code"])
      end
    end
    assert_eq(codes, [7, 7, 8, 8, 7])
  end
end

class MetaSend
  n: Int = 3

  def self.build(a, b = 2)
    "#{a}-#{b}"
  end

  def join(a, b = 2)
    "#{a}+#{b}"
  end

  private def secret(x = 1)
    "secret #{x}"
  end
end

describe("send, in full") do
  test("takes default and named arguments") do
    assert_eq(new MetaSend().send("join", 1), "1+2")
    assert_eq(new MetaSend().send(:join, 1, b: 5), "1+5")
    assert_eq(MetaSend.send("build", 1, b: 4), "1-4")
    assert_eq(MetaSend.send(:build, 1), "1-2")
  end

  test("reaches a private method") do
    assert_eq(new MetaSend().send("secret", 4), "secret 4")
  end

  test("reads a field") do
    assert_eq(new MetaSend().send("n"), 3)
  end

  test("a name nothing answers raises") do
    assert_raises("Cannot access property 'nope' on MetaSend") do
      new MetaSend().send("nope")
    end
    assert_raises("Cannot access property 'nope' on MetaSend") do
      MetaSend.send("nope")
    end
    assert_raises("send expects a method name as first argument") do
      MetaSend.send(4)
    end
  end
end

describe("a class's reflection") do
  test("methods lists its static methods") do
    assert_eq(MetaSend.methods, ["build"])
  end

  test("respond_to? is about static methods") do
    assert(MetaSend.respond_to?("build"))
    assert_not(MetaSend.respond_to?("join"))
  end

  test("to_s and inspect name it") do
    assert_eq(MetaSend.to_s, "<class MetaSend>")
    assert_eq(MetaSend.inspect, "<class MetaSend>")
  end
end

describe("instance_variables") do
  test("is empty for a fresh instance") do
    assert_eq(MetaFoo.new().instance_variables, [])
  end

  test("lists the variables set on the instance, with @") do
    foo = MetaFoo.new()
    foo._name = "test"
    foo._count = 42
    assert_eq(foo.instance_variables.sort(), ["@_count", "@_name"])
  end
end

describe("instance_variable_get") do
  test("reads an existing variable") do
    foo = MetaFoo.new()
    foo._name = "test_value"
    assert_eq(foo.instance_variable_get("@_name"), "test_value")
  end

  test("returns nil for a missing variable") do
    assert_null(MetaFoo.new().instance_variable_get("@_nonexistent"))
  end

  test("accepts a name without @") do
    foo = MetaFoo.new()
    foo._name = "test_value"
    assert_eq(foo.instance_variable_get("_name"), "test_value")
  end
end

describe("instance_variable_set") do
  test("sets a variable and returns the value") do
    foo = MetaFoo.new()
    assert_eq(foo.instance_variable_set("@_name", "set_value"), "set_value")
    assert_eq(foo.instance_variable_get("@_name"), "set_value")
    assert_eq(foo._name, "set_value")
  end

  test("accepts a name without @") do
    foo = MetaFoo.new()
    foo.instance_variable_set("_count", 42)
    assert_eq(foo.instance_variable_get("@_count"), 42)
  end
end

describe("methods") do
  test("lists user methods first, then the built-in ones") do
    methods = MetaFoo.new().methods
    assert_eq(methods.take(2).sort(), ["greet", "method_missing"])
    assert_contains(methods, "respond_to?")
    assert_contains(methods, "send")
    assert_contains(methods, "inspect")
  end
end

describe("instance_eval") do
  test("binds this, self and @ to the instance") do
    named = new MetaNamed()
    named.name = "Test"
    assert_eq(named.instance_eval { this.name }, "Test")
    assert_eq(named.instance_eval { self.name }, "Test")
    assert_eq(named.instance_eval { @name }, "Test")
  end

  test("reads a field default") do
    assert_eq(new MetaNamed().instance_eval { self.value }, 10)
  end

  test("a block inside the block has the same this") do
    assert_eq(new MetaNamed().instance_eval { [1, 2].map { |x| @value + x } }, [11, 12])
  end

  test("calls private methods, and a value it throws is kept") do
    assert_eq(new MetaSend().instance_eval { secret(9) }, "secret 9")
    thrown = nil
    try
      new MetaSend().instance_eval { throw {"a": 1} }
    catch e
      thrown = e
    end
    assert_eq(thrown, {"a": 1})
  end

  test("can modify instance state") do
    counter = new MetaCounter()
    counter.instance_eval do
      @count = 42
    end
    assert_eq(counter.count, 42)
  end
end

describe("class_eval") do
  test("binds self to the class") do
    assert_eq(MetaStatic.class_eval { self.label }, "FooClass")
  end

  test("binds this to the class") do
    assert_eq(MetaStatic.class_eval { this.value }, 42)
  end
end

describe("define_method") do
  test("defines a method on the instance's class") do
    foo = MetaFoo.new()
    foo.define_method("greet2", fn() { "Hello!" })
    assert_eq(foo.respond_to?("greet2"), true)
    assert_eq(foo.greet2(), "Hello!")
  end

  test("the defined method takes arguments") do
    calculator = MetaCalculator.new()
    calculator.define_method("add", fn(a, b) { a + b })
    assert_eq(calculator.add(1, 2), 3)
  end

  test("the method reaches every instance of the class") do
    first = MetaBar.new()
    second = MetaBar.new()
    first.define_method("hello", fn() { "Hi!" })
    assert_eq(second.hello(), "Hi!")
  end

  test("the body sees the locals around it, and its blocks see this") do
    extra = 10
    named = new MetaNamed()
    named.define_method("shifted", fn(xs) { xs.map { |x| @value + x + extra } })
    assert_eq(named.shifted([1, 2]), [21, 22])
  end

  test("inside class_eval, on self") do
    MetaNamed.class_eval { self.define_method("twice", fn() { @value * 2 }) }
    assert_eq(new MetaNamed().twice, 20)
  end

  test("on a class, a zero-argument method auto-invokes") do
    MetaGreeter.define_method("shout", fn() { "HELLO!" })
    greeter = MetaGreeter.new()
    assert_eq(greeter.shout, "HELLO!")
    assert_eq(greeter.say, "hello")
  end

  test("on a class, the method reaches instances whose methods already ran") do
    greeter = MetaGreeter.new()
    assert_eq(greeter.say, "hello")
    MetaGreeter.define_method("whisper", fn() { "psst" })
    assert_eq(greeter.whisper, "psst")
  end

  test("on a parent, the method reaches subclasses that already looked one up") do
    child = MetaLateChild.new()
    grandchild = MetaLateGrandchild.new()
    assert_eq(child.hello, "hi")
    assert_eq(grandchild.respond_to?("late"), false)
    MetaLateParent.define_method("late", fn() { "late!" })
    assert_eq(child.respond_to?("late"), true)
    assert_eq(child.late, "late!")
    assert_eq(grandchild.late, "late!")
    MetaLateParent.alias_method("hello_again", "hello")
    assert_eq(grandchild.hello_again, "hi")
  end

  test("on a primitive type, this is the receiver") do
    Int.define_method("meta_spec_doubled", fn() { this * 2 })
    assert_eq(3.meta_spec_doubled, 6)
  end
end

describe("alias_method") do
  test("creates an alias for an existing method") do
    foo = MetaFoo.new()
    foo.alias_method("say_hello", "greet")
    assert_eq(foo.respond_to?("say_hello"), true)
    assert_eq(foo.say_hello("World"), "Hello, World!")
  end

  test("the original keeps working beside the alias") do
    counter = MetaCounter.new()
    counter.alias_method("counter", "total")
    assert_eq(counter.counter(), 1)
    assert_eq(counter.total, 1)
  end

  test("on a class, the alias reaches its instances") do
    assert_null(MetaAliasFresh.alias_method("greeting", "say"))
    assert_eq(MetaAliasFresh.new().greeting, "hello")
  end

  test("on a class, a method added by define_method can be aliased") do
    MetaAliasDefined.define_method("shout", fn() { "HELLO!" })
    MetaAliasDefined.alias_method("yell", "shout")
    assert_eq(MetaAliasDefined.new().yell, "HELLO!")
  end

  test("on a class, an alias added after its methods ran reaches new instances") do
    assert_eq(MetaAliasAfterUse.new().say, "hello")
    MetaAliasAfterUse.alias_method("greeting", "say")
    assert_eq(MetaAliasAfterUse.new().greeting, "hello")
  end

  test("aliasing a missing method raises and defines nothing") do
    foo = MetaFoo.new()
    assert_raises("alias_method: method 'nonexistent' not found") do
      foo.alias_method("fake", "nonexistent")
    end
    assert_raises("alias_method: method 'nonexistent' not found") do
      MetaFoo.alias_method("fake", "nonexistent")
    end
    assert_eq(foo.respond_to?("fake"), false)
  end
end

describe("inherited") do
  test("runs once when a class inherits, receiving the child class") do
    assert_eq(inherited_log.length, 1)
    assert_eq(inherited_log[0], MetaChild)
  end
end

describe("Class.new") do
  test("with parentheses builds an instance") do
    assert_eq(MetaGreeter.new().say, "hello")
  end

  test("without parentheses builds an instance") do
    greeter = MetaGreeter.new
    assert_eq(greeter.say, "hello")
  end
end
