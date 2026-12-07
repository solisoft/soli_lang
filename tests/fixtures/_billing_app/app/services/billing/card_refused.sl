module Billing

  class CardRefused < DomainError
    static http_status: Int = 402
  end
end
