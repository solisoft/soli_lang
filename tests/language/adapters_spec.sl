# Ports and adapters: `adapt(Port) { … }` binds a port (an interface of a
# bounded context) to the block that builds its adapter, `adapter(Port)`
# builds it once and checks it implements the port, `with_adapter(Port, fake)`
# stands in for it in a spec.

module Notify

  interface Sender
    def send_text(to: String, body: String) -> String
  end

  interface Unbound
    def nothing -> Int
  end

  class LogSender implements Sender
    def send_text(to: String, body: String) -> String
      "log:#{to}:#{body}"
    end
  end

  class Recorder implements Sender
    def send_text(to: String, body: String) -> String
      "recorded:#{to}"
    end
  end

  class NotASender
    def send_text(to: String, body: String) -> String
      "nope"
    end
  end

  class Welcome
    static def call(to: String) -> String
      adapter(Sender).send_text(to, "welcome")
    end
  end
end

class Builds
  static count: Int = 0
end

adapt(Notify::Sender) do
  Builds.count = Builds.count + 1
  Notify::LogSender.new
end

describe("adapter") do
  test("builds the adapter its block gives, once") do
    first = adapter(Notify::Sender)
    second = adapter(Notify::Sender)
    assert(first.is_a?(Notify::Sender))
    assert_eq(first.send_text("ada", "hi"), "log:ada:hi")
    assert_eq(Builds.count, 1)
    assert(second.is_a?(Notify::LogSender))
  end

  test("a module names its port bare") do
    assert_eq(Notify::Welcome.call("ada"), "log:ada:welcome")
  end

  test("a port without a binding names the file to bind it in") do
    assert_raises("no adapter for Notify::Unbound") do
      adapter(Notify::Unbound)
    end
  end

  test("a class is not a port") do
    assert_raises("is a class, not an interface") do
      adapter(Notify::LogSender)
    end
  end
end

describe("with_adapter") do
  test("stands in for the adapter inside its block only") do
    result = with_adapter(Notify::Sender, Notify::Recorder.new) do
      Notify::Welcome.call("bob")
    end
    assert_eq(result, "recorded:bob")
    assert_eq(Notify::Welcome.call("bob"), "log:bob:welcome")
  end

  test("refuses a stand-in that does not implement the port") do
    assert_raises("does not implement Notify::Sender") do
      with_adapter(Notify::Sender, Notify::NotASender.new) do
        1
      end
    end
  end
end

describe("adapt") do
  test("a block that gives something else than an adapter of the port is refused") do
    adapt(Notify::Unbound) do
      Notify::LogSender.new
    end
    assert_raises("does not implement Notify::Unbound") do
      adapter(Notify::Unbound)
    end
  end
end
