def verify_refusal(request, read_stock)
  before = read_stock()
  status = request()
  after = read_stock()
  throw "unexpected response" unless status == 403
  throw "stock changed" unless before == after
  true
end
