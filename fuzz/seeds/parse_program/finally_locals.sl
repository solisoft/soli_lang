def collect_ids(events)
  try
    return 17
  finally
    for id in ["one", "two"]
      events.push(id)
    end
  end
end

seen = []
print(collect_ids(seen))
print(seen)
