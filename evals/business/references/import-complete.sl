def publish_parts(state, expected, parts)
  return false if parts.length != expected.length

  rows = []
  for i in 0 .. expected.length - 1
    return false if parts[i].length != expected[i]

    rows = rows + parts[i]
  end
  state["rows"] = rows
  true
end
