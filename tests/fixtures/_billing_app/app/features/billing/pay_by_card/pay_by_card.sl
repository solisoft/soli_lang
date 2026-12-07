module Billing

  class PayByCard
    static def call(invoice_key: String, token: String, gateway: PaymentGateway = adapter(PaymentGateway)) -> Invoice
      invoice = Invoice.find(invoice_key)
      invoice.ensure_open
      payment_id = gateway.charge(invoice.total, token)
      invoice.mark_paid(payment_id)
      throw StaleRecord.new("invoice #{invoice.number} changed while it was being paid") unless invoice.save
      invoice
    end
  end
end
