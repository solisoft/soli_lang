# The home page reads the first paragraph and up to three <li><strong>
# titles from Unreleased. A release can temporarily leave only the summary.
def _unreleased_section
  source = File.read("app/views/docs/getting-started/changelog.html.slv")
  source.split("<section id=\"unreleased\"")[1].split("</section>")[0]
end

describe("Unreleased changelog") do
  test("the home page can extract the summary and each entry title") do
    section = _unreleased_section()
    assert_eq(section.split("<p ").length, 2)
    entries = section.split("<li>")
    assert(section.includes?("<h3 ")) if entries.length > 1
    entries.slice(1, entries.length).each do |entry|
      assert(entry.starts_with?("<strong"))
    end
  end

  test("each entry links to an existing documentation section") do
    entries = _unreleased_section().split("<li>")
    entries.slice(1, entries.length).each do |entry|
      links = entry.split("</li>")[0].split("href=\"/docs/")
      assert(links.length > 1)
      links.slice(1, links.length).each do |link|
        target = link.split("\"")[0].split("#")
        assert_eq(target.length, 2)
        view = File.read("app/views/docs/#{target[0]}.html.slv")
        assert_eq(view.split("id=\"#{target[1]}\"").length, 2)
      end
    end
  end
end
