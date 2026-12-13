def place(operation, submit, lookup)
  try
    submit(operation)
  catch error
    throw error unless error == "COMMIT_OUTCOME_UNKNOWN"
    receipt = lookup(operation)
    throw error if receipt.nil?
    receipt
  end
end
