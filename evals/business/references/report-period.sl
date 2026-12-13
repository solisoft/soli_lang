def report(rows, tenant, first, last, size)
  throw "positive page size required" if size <= 0
  matches = rows.filter { |row| row["tenant"] == tenant && row["day"] >= first && row["day"] <= last }
  days = []
  offset = 0
  while offset < matches.length
    page = matches.slice(offset, offset + size)
    days = days + page.map { |row| row["day"] }
    offset = offset + size
  end
  days.sort()
end
