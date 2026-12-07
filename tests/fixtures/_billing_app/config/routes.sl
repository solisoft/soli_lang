get("/up", "health#up")
post("/invoices", "health#invoice")
post("/invoices/:id/pay_by_card", "billing/pay_by_card#create")
