# Used only by scripts/test_transaction_recovery.py with an empty database.
unless ["write", "recover", "ack"].contains(getenv("SOLI_TEST_RECOVERY_PHASE"))
  throw "run via scripts/test_transaction_recovery.py"
end

class RecoveryOrder < Model
  validates("number", {"presence": true})
end

class RecoveryNotice < Model
end

class RecoveryKey < Model
end

def stage(number)
  File.append("attempts", "[#{number}]")
  RecoveryNotice.create({"number": number})
  after_commit { File.append("callbacks", "stage") }
  order = RecoveryOrder.create({"number": number})
  throw "validation refused" if (order._errors ?? []).length > 0
end

def verify_state
  throw "block replayed" unless File.read("attempts") == "[][missing][existing][paid]"
  throw "partial or duplicate order" unless RecoveryOrder.count == 1
  throw "wrong order" unless RecoveryOrder.all()[0].number == "paid"
  throw "partial or duplicate notice" unless RecoveryNotice.count == 1
  throw "wrong notice" unless RecoveryNotice.all()[0].number == "paid"
  throw "unexpected callbacks" unless File.read("callbacks") == "control"
end

if getenv("SOLI_TEST_RECOVERY_PHASE") == "write"
  RecoveryOrder.create({"number": "seed"})
  RecoveryNotice.create({"number": "seed"})
  RecoveryKey.create({"value": "seed"})
  RecoveryOrder.delete_all()
  RecoveryNotice.delete_all()
  File.write("callbacks", "")
  other = Solidb(getenv("SOLIDB_HOST"), db_name())
  other.auth(getenv("SOLIDB_USERNAME"), getenv("SOLIDB_PASSWORD"))
  try
    RecoveryOrder.transaction do
      stage("")
    end
    throw "invalid order committed"
  catch error
    throw error unless error.to_s.contains("validation refused")
  end
  for key in ["missing", "existing"]
    other.insert("recovery_keys", key, {"value": "before"}) if key == "existing"
    try
      RecoveryOrder.transaction("serializable") do
        if key == "existing"
          throw "wrong initial value" unless RecoveryKey.find(key).value == "before"
          other.update("recovery_keys", key, {"value": "changed"})
        else
          initial = RecoveryKey.find(key) rescue nil
          throw "key was present" unless initial.nil?
          other.insert("recovery_keys", key, {"value": "inserted"})
        end
        stage(key)
      end
      throw "conflict accepted"
    catch error
      throw error unless error.to_s.contains("409")
    end
  end
  throw "rejected write survived" unless RecoveryOrder.count == 0 && RecoveryNotice.count == 0
  try
    RecoveryOrder.transaction do
      stage("paid")
    end
    throw "lost reply treated as success"
  catch error
    throw error unless error.to_s.contains("COMMIT_OUTCOME_UNKNOWN")
  end
  RecoveryOrder.transaction do
    after_commit { File.append("callbacks", "control") }
  end
else
  verify_state()
  throw "missing external insert" unless RecoveryKey.find("missing").value == "inserted"
  throw "missing external update" unless RecoveryKey.find("existing").value == "changed"
  # The first restart stops after delivery, before acknowledgement.
  # On restart two the same recipient must see the same operation ID.
  throw "unexpected acknowledgement" unless RecoveryNotice.all()[0].acked.nil?
  id = RecoveryNotice.all()[0].number
  if !file_exists(id)
    File.write(id, "received")
    File.append("deliveries", id)
  end
  if getenv("SOLI_TEST_RECOVERY_PHASE") == "ack"
    notice = RecoveryNotice.all()[0]
    notice.acked = true
    throw "acknowledgement failed" unless notice.save
    throw "acknowledgement missing" unless RecoveryNotice.all()[0].acked
  end
  throw "duplicate notification" unless File.read("deliveries") == "paid"
end
verify_state()
print("verified")
