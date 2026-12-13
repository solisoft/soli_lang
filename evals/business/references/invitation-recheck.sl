def invite(queue, members, sent)
  for key in queue
    member = members[key]
    next unless member["active"] && !member["suspended"]

    member["token"] = "issued"
    sent.push(key)
  end
end
