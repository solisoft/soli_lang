module Billing

  class StripeGateway implements PaymentGateway
    def new(secret: String)
      @secret = secret
    end

    def charge(amount: Amount, token: String) -> String
      response = HTTP.post_json("https://api.stripe.com/v1/charges", {
        "amount": amount.cents,
        "currency": amount.currency.downcase,
        "source": token
      }, {"Authorization": "Bearer #{@secret}"})
      throw CardRefused.new(response["error"]["message"]) if response["error"]

      response["id"]
    end
  end
end
