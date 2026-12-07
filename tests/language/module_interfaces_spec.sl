# Interfaces as values, and interfaces declared in a module: a port of a
# bounded context (`Billing::PaymentGateway`), named bare inside the module
# and qualified outside it.

interface Named
  def name -> String
end

module Billing

  interface PaymentGateway
    def charge(cents: Int) -> String
  end

  interface RefundingGateway extends PaymentGateway
    def refund(payment: String) -> Bool
  end

  class FakeGateway implements PaymentGateway
    def charge(cents: Int) -> String
      "pay_#{cents}"
    end
  end

  class Payments
    static def gateway -> PaymentGateway
      FakeGateway.new
    end

    static def refunding -> PaymentGateway
      FullGateway.new
    end

    static def wrong -> PaymentGateway
      Person.new
    end

    static def charge_with(gateway: PaymentGateway, cents: Int) -> String
      gateway.charge(cents)
    end
  end

  class FullGateway implements RefundingGateway
    def charge(cents: Int) -> String
      "full_#{cents}"
    end

    def refund(payment: String) -> Bool
      true
    end
  end
end

class OutsideGateway implements Billing::PaymentGateway
  def charge(cents: Int) -> String
    "out_#{cents}"
  end
end

class Person implements Named
  def name -> String
    "Ada"
  end
end

def someone -> Named
  Person.new
end

def qualified_gateway -> Billing::PaymentGateway
  OutsideGateway.new
end

describe("Interfaces as values") do
  test("an interface is a value that prints as one") do
    assert_eq(Named.to_s, "<interface Named>")
    assert_eq(Billing::PaymentGateway.to_s, "<interface Billing::PaymentGateway>")
  end

  test("an interface cannot be instantiated") do
    assert_raises("cannot instantiate interface Billing::PaymentGateway") do
      Billing::PaymentGateway.new
    end
  end

  test("implements? and is_a? take the interface itself") do
    assert(Person.implements?(Named))
    assert(Person.new.is_a?(Named))
    assert(!Person.implements?(Billing::PaymentGateway))
  end
end

describe("Interfaces in a module") do
  test("a class of the module names its interface bare") do
    assert(Billing::FakeGateway.implements?(Billing::PaymentGateway))
    assert(Billing::FakeGateway.implements?("Billing::PaymentGateway"))
    assert(Billing::FakeGateway.new.is_a?(Billing::PaymentGateway))
    assert_eq(Billing::FakeGateway.new.charge(12), "pay_12")
  end

  test("a class outside the module names it qualified") do
    assert(OutsideGateway.implements?(Billing::PaymentGateway))
    assert(OutsideGateway.new.is_a?("Billing::PaymentGateway"))
  end

  test("an interface of the module extends a sibling, named bare") do
    assert(Billing::FullGateway.implements?(Billing::RefundingGateway))
    assert(Billing::FullGateway.implements?(Billing::PaymentGateway))
    assert(!Billing::FakeGateway.implements?(Billing::RefundingGateway))
  end

  test("the bare name does not leak out of the module") do
    assert(!OutsideGateway.implements?("PaymentGateway"))
  end
end

describe("An interface as a type") do
  test("a function returns an instance of a class that implements it") do
    assert_eq(someone.name, "Ada")
    assert_eq(qualified_gateway.charge(3), "out_3")
  end

  test("a module names its interface bare in a signature") do
    assert_eq(Billing::Payments.gateway.charge(5), "pay_5")
    assert_eq(Billing::Payments.charge_with(Billing::FakeGateway.new, 7), "pay_7")
  end

  test("an interface that extends it answers for it") do
    assert_eq(Billing::Payments.refunding.charge(9), "full_9")
  end

  test("a value that does not implement it is refused") do
    assert_raises("expected to return PaymentGateway, got Person") do
      Billing::Payments.wrong
    end
  end
end
