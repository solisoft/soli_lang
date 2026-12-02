# A call says what it does not read (#1160): one argument too many, an option
# with a typo, an option of the wrong type. Each of these was accepted and
# ignored.

class SilentBare
  def scale(x, by = 2)
    x * by
  end

  static def twice(x)
    x * 2
  end

  static def whoami
    this
  end
end

class SilentLedger < Model
  name: String
  amount: Int
end

describe("a class without a constructor") do
  test("refuses arguments") do
    assert_raises("SilentBare has no constructor and takes no arguments (got 1)") do
      SilentBare.new(3)
    end
  end

  test("still takes its attributes by name") do
    assert_eq(SilentBare.new(scale_of: 3).scale_of, 3)
  end
end

describe("send") do
  test("checks the arity, as a call by name") do
    assert_raises("expected 2, got 3") do
      SilentBare.new.send("scale", 1, 2, 3)
    end
    assert_raises("expected 1, got 0") do
      SilentBare.new.send("scale")
    end
  end

  test("checks the arity of a static method") do
    assert_raises("expected 1, got 2") do
      SilentBare.send("twice", 1, 2)
    end
  end

  test("fills the defaults") do
    assert_eq(SilentBare.new.send("scale", 4), 8)
    assert_eq(SilentBare.new.send("scale", 4, 3), 12)
  end

  test("binds the class in a static method") do
    assert(SilentBare.send("whoami").respond_to?("twice"))
  end
end

describe("options of builtins") do
  test("a misspelt option is refused, with the name it resembles") do
    assert_raises("did you mean \"timeout\"?") do
      HTTP.get("http://127.0.0.1:1/", {"timeuot": 1})
    end
    assert_raises("JWT.sign() has no option \"expires\"") do
      JWT.sign({"a": 1}, "x" * 32, {"expires": 3})
    end
    assert_raises("CircuitBreaker.configure() has no option \"thresold\"") do
      CircuitBreaker.configure("silent", {"thresold": 1})
    end
    assert_raises("Retry.with_backoff() has no option \"attemps\"") do
      Retry.with_backoff(fn() { 1 }, {"attemps": 1})
    end
    assert_raises("has no option \"idd\"") do
      Xml.c14n_exclusive("<a/>", {"idd": "x"})
    end
    assert_raises("Mailer.configure() has no option \"hots\"") do
      Mailer.configure({"hots": "smtp.example.com"})
    end
    assert_raises("Mailer.deliver() has no option \"bodyy\"") do
      Mailer.deliver({"to": "a@b.c", "from": "d@e.f", "bodyy": "x"})
    end
  end

  test("an option of the wrong type is refused") do
    assert_raises("option \"expires_in\" expects Int, got float") do
      JWT.sign({"a": 1}, "x" * 32, {"expires_in": 3.0})
    end
    assert_raises("render_json() expects an integer status, got string") do
      render_json({"a": 1}, "404")
    end
    assert_raises("render_text() expects an HTTP status, got 70000") do
      render_text("x", 70_000)
    end
    assert_raises("set_hsts() expects a boolean include_subdomains, got string") do
      set_hsts(1, "yes")
    end
    assert_raises("V.array() expects a schema, got string") do
      V.array("int")
    end
  end

  test("an argument too many is refused") do
    assert_raises("expected 1, got 2") do
      DateTime.now.add_days(1, 2)
    end
    assert_raises("Duration.humanize() takes at most 1 argument, got 2") do
      Duration.of_seconds(3).humanize("fr", "en")
    end
  end
end

describe("model calls") do
  test("a query method refuses an argument it does not read") do
    assert_raises("delete_all() takes at most 0 arguments, got 1") do
      SilentLedger.delete_all({"name": "stale"})
    end
    assert_raises("count() takes at most 0 arguments, got 1") do
      SilentLedger.count({"name": "a"})
    end
    assert_raises("all() takes at most 0 arguments, got 1") do
      SilentLedger.all({"name": "a"})
    end
    assert_raises("paginate() takes at most 1 argument, got 2") do
      SilentLedger.paginate({"page": 1}, 20)
    end
    assert_raises("sum() takes at most 1 argument, got 2") do
      SilentLedger.sum("amount", {"name": "a"})
    end
    assert_raises("expected 1, got 2") do
      SilentLedger.where({"name": "a"}).paginate({"page": 1}, 20)
    end
  end

  test("a migration call refuses an option it does not read") do
    db = Solidb("http://127.0.0.1:1", "silent")
    assert_raises("create_index() has no option \"uniqe\", did you mean \"unique\"?") do
      db.create_index("users", "idx", ["email"], {"uniqe": true})
    end
    assert_raises("create_index() option \"unique\" expects Bool, got string") do
      db.create_index("users", "idx", ["email"], {"unique": "yes"})
    end
    assert_raises("create_counter() has no option \"stat\"") do
      db.create_counter("users", "n", {"stat": 4})
    end
    assert_raises("create_foreign_key() has no option \"ondelete\"") do
      db.create_foreign_key("a", "b", "c", {"ondelete": "cascade"})
    end
  end

  test("a relation refuses an option it does not read") do
    assert_raises("did you mean") do
      SilentLedger.has_many("lines", {"dependant": "destroy"})
    end
  end

  test("delete_all with a filter deletes nothing") do
    requires_solidb()
    SilentLedger.delete_all
    SilentLedger.create({"name": "a", "amount": 1})
    assert_raises("takes at most 0 arguments") do
      SilentLedger.delete_all({"name": "other"})
    end
    assert_eq(SilentLedger.count, 1)
  end
end
