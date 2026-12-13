def reconcile(grants, tenant, snapshot, complete)
  return grants unless complete

  kept = grants.reject { |g| g["tenant"] == tenant && g["source"] == "import" }
  for role in snapshot
    kept.push({
      "tenant": tenant,
      "source": "import",
      "role": role
    })
  end
  kept
end
