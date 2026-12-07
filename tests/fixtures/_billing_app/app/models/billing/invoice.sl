module Billing

  class InvoicePaid < DomainEvent
    number: String
    cents: Int
  end

  class InvoiceAlreadyPaid < DomainError
    static http_status: Int = 409
  end

  class Invoice < Model
    optimistic_lock
    value_field(:total, Amount)

    def ensure_open
      throw InvoiceAlreadyPaid.new("invoice #{@number} is already paid") if @status == "paid"
    end

    def mark_paid(payment_id: String)
      @ensure_open
      @status = "paid"
      @payment_id = payment_id
      @record_event(InvoicePaid.new(@number, @total.cents))
    end
  end
end
