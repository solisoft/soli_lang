describe("Browser contexts") do
  test("stores browser and request state and opens another tab") do
    visit("/")
    evaluate("localStorage.setItem('test', 'set')")
    evaluate("document.cookie = 'browser_state=first; path=/'")
    set_request_cookie("request_state", "first")
    new_tab()
    visit("/about")
    assert_eq(tab_count(), 2)
    assert_text("somewhere to go")
    assert_contains(evaluate("document.cookie"), "request_state=first")
    switch_tab(0)
    assert_page_path("/")
    assert_contains(evaluate("document.cookie"), "browser_state=first")
  end

  test("starts with one fresh tab and an empty cookie jar") do
    visit("/")
    assert_eq(tab_count(), 1)
    assert_eq(evaluate("localStorage.getItem('test')"), null)
    assert_not(evaluate("document.cookie.includes('browser_state=')"))
    assert_not(evaluate("document.cookie.includes('request_state=')"))
  end
end

describe("Browser interactions") do
  test("waits for the field, button and overlay, then for disappearance") do
    visit("/form")
    evaluate("""
      (() => {
        const input = document.querySelector('#name')
        input.readOnly = true
        setTimeout(() => input.readOnly = false, 120)
      })()
    """)
    fill_in(by_role("textbox", "Full name"), "Ada")
    assert_eq(evaluate("document.querySelector('#name').value"), "Ada")
    evaluate("""
      (() => {
        const button = document.querySelector('button')
        button.disabled = true
        button.setAttribute('aria-label','Send')
        const overlay = document.createElement('div')
        overlay.style = 'position:fixed;inset:0;z-index:999999;background:white'
        document.body.append(overlay)
        button.onclick = e => {
          e.preventDefault()
          button.textContent = 'Saving'
          setTimeout(() => button.remove(),150)
        }
        setTimeout(() => button.disabled = false, 80)
        setTimeout(() => overlay.remove(), 220)
      })()
    """)
    click(by_role("button", "Send"))
    assert_no_text("Saving")
    assert_no_selector("button")
  end

  test("reads and clicks inside a frame, then returns to the main page") do
    visit("/")
    evaluate("""
      (() => {
        const frame = document.createElement('iframe')
        frame.id = 'inside'
        frame.srcdoc = '<button onclick="this.textContent=123">Go</button>'
        document.body.append(frame)
        return new Promise(resolve => frame.onload = () => resolve(true))
      })()
    """)
    switch_frame("#inside")
    click_button("Go")
    assert_text("123")
    main_frame()
    assert_text("Welcome to the browser fixture.")
  end

  test("mocks a JSON response by exact URL") do
    mock_response("/about", {"status": 422, "json": {"reason": "declined"}})
    visit("/")
    assert_eq(evaluate("fetch('/about').then(async r => [r.status, (await r.json()).reason])"), [422, "declined"])
    assert_eq(evaluate("fetch('/about?other=1').then(r => r.status)"), 200)
  end

  test("separates form validation responses from JavaScript errors") do
    mock_response("/validate", {"status": 422, "json": {"error": "Name is required"}})
    visit("/form")
    assert_eq(evaluate("fetch('/validate', {method:'POST'}).then(r => r.status)"), 422)
    assert_no_page_errors()
    evaluate("console.error('Failed to load resource: application diagnostic')")
    assert_contains(str(page_errors()), "application diagnostic")
  end

  test("does not keep the previous mock") do
    visit("/about")
    assert_text("somewhere to go")
  end
end
