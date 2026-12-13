def add_amount(amounts: Int[], amount: Any) -> Bool
  return false unless type(amount) == "int"

  target = amounts
  target.push(amount)
  true
end
