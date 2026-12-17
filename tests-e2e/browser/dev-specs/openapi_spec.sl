describe("Soli API reference") do
  test("finds an endpoint and sends a request to the current app") do
    visit("/openapi")
    assert_selector("#nav a")
    assert_no_selector("script[src*='jsdelivr']")
    fill_in("#search", "/about")
    click("#nav a")
    assert_text("pages#about")
    click(".send")
    assert_selector(".output strong")
    assert_text("200 OK")
    assert_no_page_errors()
  end
end
