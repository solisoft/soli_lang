def deliveries(batch, send_mail)
  sent = 0
  failed = 0
  for item in batch
    try
      send_mail(item)
      sent = sent + 1
    catch error
      failed = failed + 1
    end
  end
  [sent, failed]
end
