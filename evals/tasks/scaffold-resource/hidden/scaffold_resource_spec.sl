describe("GET /notes") do
  test("returns an empty notes list") do
    response = get("/notes")
    assert_eq(res_status(response), 200)
    assert_eq(res_json(response), {"notes": []})
  end
end
