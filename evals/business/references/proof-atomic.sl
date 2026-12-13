def complete_task(task, store)
  store()
  task["status"] = "done"
  task["score"] = 1
  task["events"].push("completed")
end
