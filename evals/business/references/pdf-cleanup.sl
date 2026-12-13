def render_batch(dir, read_piece)
  paths = []
  defer do
    for path in paths
      try
        File.delete(path)
      catch cleanup_error
        print(cleanup_error)
      end
    end
  end
  files = []
  for name in ["one.txt", "two.txt"]
    data = read_piece(name)
    path = "#{dir}/#{name}"
    paths.push(path)
    File.write(path, data)
    files.push({
      "path": path,
      "name": name,
      "mime": "text/plain"
    })
  end
  template = {"fonts": ["titillium"], "content": [{
    "type": "paragraph",
    "value": "Report"
  }]}
  PDF.render(JSON.stringify(template), "{}", {"attachments": files})
end
