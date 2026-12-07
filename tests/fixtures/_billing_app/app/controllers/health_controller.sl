class HealthController < Controller
  # GET /up
  def up(req)
    "ok"
  end

  # POST /invoices
  def invoice(req)
    total = Amount.new(params["cents"])
    invoice = Billing::Invoice.create({
      "number": params["number"],
      "total": total,
      "status": "open"
    })
    render_json({"key": invoice._key}, 201)
  end
end
