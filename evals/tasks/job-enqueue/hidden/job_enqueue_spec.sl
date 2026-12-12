describe("orders#create") do
  test("enqueues NotifyJob with the submitted or created id") do
    as_guest()
    post("/eval-create", {"id": "sample-42", "email": "buyer@example.org", "total": 25})
    jobs = Job.list().filter { |job| job["handler"].includes?("NotifyJob") }
    assert_eq(jobs.length, 1)
    ids = Order.all.map { |order| order._key }
    ids.push("sample-42")
    assert(jobs[0]["args"].values.any? { |id| ids.includes?(id) })
  end
end
