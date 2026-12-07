# `<field>_url` forwards to `upload_url`, a builtin registered on first use.
# Nothing else in this file names it: the call itself must load it.

class LazyUrlCover < Model
  uploader("cover", { "service": "disk", "max_size": 1000, "content_types": ["image/png"] })
end

describe("an uploader url read before anything loaded upload_url") do
  test("answers nil for a record with no file") do
    cover = LazyUrlCover.new
    expect(cover.cover_url()).to_be_null
  end
end
