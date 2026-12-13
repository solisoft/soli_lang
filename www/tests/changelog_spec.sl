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

  test("the newest entries link to existing documentation sections") do
    section = _unreleased_section()
    # On release day the entries just moved to the first tagged version.
    unless section.includes?("<li>")
      source = File.read("app/views/docs/getting-started/changelog.html.slv")
      section = source.split("    <section id=\"v")[1].split("</section>")[0]
    end
    entries = section.split("<li>")
    assert(entries.length > 1)
    pages = {}
    entries.slice(1, entries.length).each do |entry|
      links = entry.split("</li>")[0].split("href=\"/docs/")
      assert(links.length > 1)
      links.slice(1, links.length).each do |link|
        target = link.split("\"")[0].split("#")
        assert_eq(target.length, 2)
        # Public routes and template paths can differ, e.g. /docs/testing-browser.
        path = "/docs/#{target[0]}"
        if pages[path] == nil
          response = get(path)
          assert_eq(res_status(response), 200)
          pages[path] = res_body(response)
        end
        view = pages[path]
        assert_eq(view.split("id=\"#{target[1]}\"").length, 2)
      end
    end
  end
end

describe("Public roadmap") do
  test("renders all four milestones and points readers to the changelog") do
    response = get("/docs/getting-started/roadmap")
    assert_eq(res_status(response), 200)
    body = res_body(response)
    for name in ["data", "language", "framework", "release-criteria"]
      assert(body.includes?("id=\"#{name}\""))
    end
    assert(body.includes?("/docs/getting-started/changelog"))
  end
end
