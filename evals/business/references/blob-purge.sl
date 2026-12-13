def schedule_purge(dir, rows, tenant, folder)
  selected = rows.filter { |row| row[0] == tenant && row[1] == folder }
  pending = selected.map { |row| row[2] }
  File.write("#{dir}/pending", JSON.stringify(pending))
  File.write("#{dir}/rows", JSON.stringify(rows.reject(&{ |row|
    selected.includes?(row)
  })))
end

def resume_purge(dir)
  return if !file_exists("#{dir}/pending")

  for key in JSON.parse(File.read("#{dir}/pending"))
    path = "#{dir}/#{key}"
    File.delete(path) if file_exists(path)
  end
  File.delete("#{dir}/pending")
end
