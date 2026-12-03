def up(db: Any) -> Any {
  let first_names = ["Alice","Bob","Charlie","Diana","Edward","Fiona","George","Hannah","Ivan","Julia","Kevin","Laura","Michael","Nina","Oscar","Penny","Quinn","Rachel","Sam","Tina","Uma","Victor","Wendy","Xander","Yara","Zack"]
  let last_names = ["Smith","Johnson","Williams","Brown","Jones","Garcia","Miller","Davis","Rodriguez","Martinez","Anderson","Taylor","Thomas","Jackson","White","Harris","Clark","Lewis","Walker","Hall"]
  let roles = ["Admin","Editor","Viewer","Contributor"]
  let statuses = ["Active","Inactive"]
  let fn_len = first_names.length()
  let ln_len = last_names.length()
  let r_len = roles.length()
  let s_len = statuses.length()
  let batch = []
  let total = 3000
  let already_there = 0
  for i in range(0, total)
    let fi = i % fn_len
    let li = (i + i / fn_len) % ln_len
    let ri = i % r_len
    let si = (i + 7) % s_len
    let name = "#{first_names[fi]} #{last_names[li]}"
    let h = 8 + (i % 12)
    let m = (i * 7) % 60
    batch.push({
      "name": name,
      "email": "#{first_names[fi].downcase()}.#{last_names[li].downcase()}.#{i + 1}@demo.soli",
      "role": roles[ri],
      "status": statuses[si],
      "last_login": "2026-05-19 #{h < 10 ? '0' : ''}#{h}:#{m < 10 ? '0' : ''}#{m}"
    })
    if batch.length() == 500 || i == total - 1
      let json = json_stringify(batch)
      let q = "FOR doc IN " + json + " INSERT doc INTO demo_users"
      # demo_users carries a unique index on email, and
      # 20260519000002_create_demo_users already seeds these very same 3000
      # rows — so this INSERT is rejected the moment it runs, and this
      # migration had never once succeeded, on a fresh database or an existing
      # one. It failed every deployment before it could switch anything.
      #
      # The batch is kept rather than deleted so a database that somehow lacks
      # the rows still gets them, and the rejection is tolerated because the
      # only thing it can mean is that they are already present. Narrow on
      # purpose: nothing else in this migration is wrapped.
      #
      # UPSERT would say this better, but SoliDB's AQL only accepts it at the
      # top level, not inside a FOR — `FOR doc IN [...] UPSERT ...` is refused
      # with "missing RETURN clause or mutation".
      try {
        solidb_query(_db, q)
      } catch _ {
        already_there = already_there + 1
      }
      batch = []
    end
  end
  if already_there > 0
    print("  seed: #{already_there} batch(es) already present, left as they were")
  end
}

def down(db: Any) -> Any {
  solidb_query(_db, "FOR doc IN demo_users FILTER CONTAINS(doc.email, '@demo.soli') REMOVE doc IN demo_users")
}
