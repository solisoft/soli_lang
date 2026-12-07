module Billing

  class PayByCardController < Controller

    # POST /invoices/:id/pay_by_card
    def create(req)
      invoice = PayByCard.call(params["id"], params["token"])
      render_json({
        "number": invoice.number,
        "status": invoice.status,
        "payment": invoice.payment_id
      })
    end
  end
end
