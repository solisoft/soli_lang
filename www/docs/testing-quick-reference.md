# E2E Testing Quick Reference

Quick lookup for E2E controller testing helpers.

## Request Functions

| Function | Description | Example |
|----------|-------------|---------|
| `get(path)` | GET request | `get("/posts")` |
| `post(path, data)` | POST with body | `post("/posts", {"title": "Test"})` |
| `put(path, data)` | PUT replacement | `put("/posts/1", {...})` |
| `patch(path, data)` | PATCH partial | `patch("/posts/1", {"title": "New"})` |
| `delete(path)` | DELETE resource | `delete("/posts/1")` |
| `head(path)` | HEAD request | `head("/api/status")` |
| `options(path)` | OPTIONS request | `options("/api/methods")` |
| `request(method, path, body?)` | Custom method | `request("TRACE", "/path")` |

## Header Functions

| Function | Description | Example |
|----------|-------------|---------|
| `set_header(name, value)` | Add header | `set_header("X-Id", "123")` |
| `clear_headers()` | Remove headers | `clear_headers()` |
| `set_authorization(token)` | Set Bearer token | `set_authorization("jwt-token")` |
| `clear_authorization()` | Clear auth header | `clear_authorization()` |
| `set_request_cookie(name, value)` | Set request cookie for test | `set_request_cookie("sid", "abc")` |
| `clear_cookies()` | Remove cookies | `clear_cookies()` |

## Response Functions

| Function | Description | Returns |
|----------|-------------|---------|
| `res_status(response)` | Status code | `200` |
| `res_body(response)` | Raw body string | `"hello"` |
| `res_json(response)` | Parsed JSON | `{...}` |
| `res_header(response, name)` | Header value | `"application/json"` |
| `res_headers(response)` | All headers | `{...}` |
| `res_redirect(response)` | Is redirect? | `true/false` |
| `res_location(response)` | Location header | `"/login"` |
| `res_ok(response)` | 2xx status? | `true/false` |
| `res_client_error(response)` | 4xx status? | `true/false` |
| `res_server_error(response)` | 5xx status? | `true/false` |
| `res_not_found(response)` | 404? | `true/false` |
| `res_unauthorized(response)` | 401? | `true/false` |
| `res_forbidden(response)` | 403? | `true/false` |
| `res_unprocessable(response)` | 422? | `true/false` |

## Session Functions

| Function | Description | Example |
|----------|-------------|---------|
| `as_guest()` | Clear auth | `as_guest()` |
| `as_user(user)` | Sign in (Int id, String key or record) | `as_user(42)`, `as_user(ada)` |
| `as_user(user, opts)` | User + session opts | `as_user(42, {"role": "admin"})` |
| `as_role(role)` | First user with role | `as_role("admin")` |
| `sign_in(name, id?)` | Separate-collection auth | `sign_in("admin", 5)` |
| `as_admin()` | Shortcut for `as_user(1)` | `as_admin()` |
| `with_session(hash)` | Set session data | `with_session({...})` |
| `with_token(token)` | Set JWT auth | `with_token("jwt...")` |
| `login(email, password)` | Perform login | `login("user@test.com", "pass")` |
| `logout()` | End session | `logout()` |
| `current_user()` | Get user data | `current_user()` |
| `signed_in()` | Is authenticated? | `signed_in()` |
| `signed_out()` | Not authenticated? | `signed_out()` |
| `create_session(id)` | Create session | `create_session(1)` |
| `destroy_session()` | End session | `destroy_session()` |

## Assigns Functions

| Function | Description | Returns |
|----------|-------------|---------|
| `assigns()` | All view locals (`{}` if none / not rendered) | `{...}` |
| `assign(key)` | One view local | value or `null` |
| `view_path()` | Rendered template path (`""` if none) | `"users/show.html"` |
| `render_template()` | Did the response render a template? | `true/false` |
| `render_template?()` | Alias of `render_template()` | `true/false` |

## Spec Helpers

| Function | Description | Example |
|----------|-------------|---------|
| `assert_raises(fragment?) do … end` | Block must raise (message containing the fragment); returns the message | `assert_raises("not allowed") do … end` |
| `requires_solidb()` | In a `before_each`: skip the test when SoliDB does not answer; fail instead under `SOLI_REQUIRE_DB=1` | `before_each() do requires_solidb() end` |
| `requires_solikv()` | Same for SoliKV | `before_each() do requires_solikv() end` |
| `solidb_available?()` / `solikv_available?()` | The same probe, as a Bool | `solidb_available?()` |
| `skip(reason)` / `pending(reason)` | Stop the test, count it as pending (in a `before_each`: the whole suite) | `skip("needs a printer")` |

Every `assert_*` takes an optional trailing message: `assert_eq(res_status(response), 201, "create")`.

## Complete Example

```soli
describe("PostsController") do
  before_each() do
    as_guest()
  end

  test("creates post") do
    login("user@example.com", "password")

    response = post("/posts", {
      "title": "New Post",
      "body": "Content"
    })

    assert_eq(res_status(response), 201)
    data = res_json(response)
    assert_eq(data["title"], "New Post")
  end
end
```

## Running Tests

```bash
# Run single test file
soli test tests/builtins/controller_integration_spec.sl

# Run all builtins tests
soli test tests/builtins

# Coverage is on by default; skip it for a fast loop
soli test tests/builtins --no-coverage

# Fail any test that makes no assertion
soli test --require-assertions

# Fail a run that passes without checking anything
soli test --strict
```
