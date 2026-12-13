def render_invoice(number, note = nil)
  note.nil? ? "Invoice #{number}" : "Invoice #{number}: #{note}"
end

def invoice_job(number, note = nil)
  JSON.stringify({"body": render_invoice(number, note)})
end
