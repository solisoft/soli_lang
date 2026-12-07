class Amount < ValueObject
  cents: Int
  currency: String = "EUR"

  invariant(:cents, "an amount is never negative") do
    @cents >= 0
  end

  def to_display -> String
    "#{@cents / 100}.#{(@cents % 100).to_s.rjust(2, "0")} #{@currency}"
  end
end
