# ============================================================================
# Links between the pages of the site
# ============================================================================
#
# Follows every link of the site from the home page on. Renaming a page or a
# section leaves the links to it behind, and no other spec sees those outside
# the newest changelog entries: 31 were broken on 2026-12-25.

# What stands between a marker and the next one; "" without a marker.
def text_after(text, marker)
  parts = text.split(marker)
  parts.length > 1 ? parts[1] : ""
end

# The page a link leads to, "?page=2" and "#section" included; nil when it
# leaves the site.
def link_target(href, page)
  target = href.replace("https://soli.solisoft.net/", "/")
  return page + target if target.starts_with?("#")
  return page.split("?")[0] + target if target.starts_with?("?")

  target if target.starts_with?("/") && !target.starts_with?("//")
end

def links_on(body, page)
  tags = body.split("<a ")
  hrefs = tags.slice(1, tags.length).map { |tag| text_after(tag.split(">")[0], "href=\"").split("\"")[0] }
  hrefs.map { |href| link_target(href, page) }.filter { |target| !target.nil? }
end

# The sections of a page: the ids it is served with, and those its script gives
# to the other headings (buildOnThisPage in layouts/docs.html.slv).
def sections_on(body)
  sections = {}
  pieces = body.split(" id=\"")
  pieces.slice(1, pieces.length).each { |piece| sections[piece.split("\"")[0]] = true }

  article = text_after(body, "id=\"doc-article\"")
  headings = Regex.find_all("(?s)<h[23][ >].*?</h[23]>", article).map { |found| found["match"] }
  titles = headings.filter { |heading| heading.starts_with?("<h2") }
  titles = headings if headings.length <= 28 && titles.length <= 14
  titles.each do |heading|
    title = html_unescape(strip_html(heading)).slugify
    sections[title.substring(0, 60)] = true unless heading.split(">")[0].includes?(" id=\"")
  end
  sections
end

# Visits every page: the sections of each (nil when it does not answer), and
# the first page each link was seen on.
def follow_links
  sections = {}
  found_on = {}
  waiting = ["/"]
  at = 0
  while at < waiting.length
    address = waiting[at]
    at += 1
    response = get(address)
    response = get(res_location(response)) if res_redirect(response)
    sections[address] = nil
    next if res_status(response) != 200

    sections[address] = sections_on(res_body(response))
    links_on(res_body(response), address).each do |target|
      found_on[target] ||= address
      page = target.split("#")[0]
      waiting.push(page) unless waiting.includes?(page)
    end
  end
  {"sections": sections, "found_on": found_on}
end

describe("Links between pages") do
  test("lead to a page and a section that exist") do
    visit = follow_links()
    sections = visit["sections"]
    found_on = visit["found_on"]
    assert(sections.keys.length > 300)

    # The changelog opens the page that holds a release, whichever it is.
    changelog = "/docs/getting-started/changelog"
    sections.keys.each do |page|
      sections[changelog] = sections[changelog].merge(sections[page]) if page.starts_with?(changelog + "?")
    end

    broken = found_on.keys.filter do |target|
      known = sections[target.split("#")[0]]
      section = text_after(target, "#")
      known.nil? || (!section.blank? && !known.has_key(section))
    end
    report = broken.map { |target| "#{target} on #{found_on[target]}" }
    assert(broken.empty?, report.join("\n"))
  end
end
