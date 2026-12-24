# Model.transaction: the block form commits when the block returns and rolls
# back (re-raising) when it throws; a string runs one SDBQL statement in a
# transaction; Model.transaction() hands back a handle for manual control.
#
# Reads inside the block (`where`, `all`, `count`, `find_by`) run in the
# transaction and see its own writes, on SoliDB 2.10.2 and later; an older
# server answers them from committed data. Query writes (`update_all`,
# `delete_all`, an `@sdbql{}` INSERT/UPDATE/REMOVE) are staged on it and
# commit or roll back with the block.

class TxAccount < Model
end

class TxFreshAccount < Model
end

class TxLedger < Model
  has_many("tx_entries")
end

class TxEntry < Model
  belongs_to("tx_ledger", {"counter_cache": true})
end

def account_names
  TxAccount.all.map { |account| account.name }.sort()
end

def create_then_throw(name)
  TxAccount.transaction do
    TxAccount.create({"name": name, "balance": 50})
    throw "boom"
  end
end

def save_then_throw(account, balance)
  TxAccount.transaction do
    account.balance = balance
    account.save
    throw "boom"
  end
end

def delete_then_throw(account)
  TxAccount.transaction do
    account.delete
    throw "boom"
  end
end

def update_all_then_throw(balance)
  TxAccount.transaction do
    TxAccount.where({"name": "existing"}).update_all({"balance": balance})
    throw "boom"
  end
end

def delete_all_then_throw
  TxAccount.transaction do
    TxAccount.where({"name": "existing"}).delete_all
    throw "boom"
  end
end

def sdbql_insert_then_throw(name)
  TxAccount.transaction do
    @sdbql{ INSERT {name: #{name}, balance: 1} INTO tx_accounts }
    throw "boom"
  end
end

def increment_then_throw(account)
  TxAccount.transaction do
    account.increment("balance", 5)
    throw "boom"
  end
end

def entry_then_throw(ledger)
  TxLedger.transaction do
    TxEntry.create({"tx_ledger_id": ledger._key})
    throw "boom"
  end
end

def create_then_divide_by(name, divisor)
  TxAccount.transaction do
    TxAccount.create({"name": name, "balance": 1})
    1 / divisor
  end
end

# Two levels of Model.transaction; the inner one throws when asked to.
def nested_create(inner_throws)
  TxAccount.transaction do
    TxAccount.create({"name": "outer", "balance": 1})
    TxAccount.transaction do
      TxAccount.create({"name": "inner", "balance": 2})
      throw "boom" if inner_throws
    end
  end
end

describe("Model.transaction") do
  before_each() do
    requires_solidb()
    # A committed row, which also creates the collection: a write inside a
    # transaction does not create a missing one (see the pending spec below).
    TxAccount.create({"name": "existing", "balance": 10})
  end

  after_each() do
    TxAccount.delete_all()
    TxFreshAccount.delete_all()
    TxEntry.delete_all()
    TxLedger.delete_all()
  end

  describe("block form") do
    test("detects an external change after a present or missing key read at stronger isolation") do
      other = Solidb(getenv("SOLIDB_HOST") || "http://localhost:6745", db_name())
      username = getenv("SOLIDB_USERNAME")
      other.auth(username, getenv("SOLIDB_PASSWORD")) if username.present?
      for level in ["repeatable_read", "serializable"]
        for mode in ["missing", "existing"]
          key = "#{level}_#{mode}"
          other.insert("tx_accounts", key, {"name": "old"}) if mode == "existing"
          assert_raises("409") do
            TxAccount.transaction(level) do
              if mode == "existing"
                assert_eq(TxAccount.find(key).name, "old")
                other.update("tx_accounts", key, {"name": "changed"})
              else
                missing = TxAccount.find(key) rescue nil
                assert_eq(missing, nil)
                other.insert("tx_accounts", key, {"name": "inserted"})
              end
              TxAccount.create({"name": "marker"})
            end
          end
          assert(!account_names().includes?("marker"))
        end
      end
    end

    test("defaults to read_committed and accepts it explicitly") do
      other = Solidb(getenv("SOLIDB_HOST") || "http://localhost:6745", db_name())
      username = getenv("SOLIDB_USERNAME")
      other.auth(username, getenv("SOLIDB_PASSWORD")) if username.present?
      TxAccount.transaction do
        missing = TxAccount.find("initially_absent") rescue nil
        assert_eq(missing, nil)
        other.insert("tx_accounts", "initially_absent", {"name": "external"})
        TxAccount.create({"name": "marker"})
      end
      result = TxAccount.transaction("read_committed") do
        TxAccount.find("initially_absent").name
      end
      assert_eq(result, "external")
      assert(account_names().includes?("marker"))
    end

    test("rejects invalid and nested isolation before running the block") do
      assert_raises("isolation level") do
        TxAccount.transaction("typo") do
          throw "unexpected block"
        end
      end
      assert_raises("cannot set isolation") do
        TxAccount.transaction do
          TxAccount.transaction("serializable") do
            throw "unexpected block"
          end
        end
      end
    end

    test("commits every write when the block completes normally") do
      TxAccount.transaction do
        TxAccount.create({"name": "alice", "balance": 100})
        TxAccount.create({"name": "bob", "balance": 50})
      end

      assert_eq(account_names(), ["alice", "bob", "existing"])
    end

    test("accepts an inline fn() literal as the block") do
      TxAccount.transaction(fn() { TxAccount.create({"name": "carol", "balance": 1}) })

      assert_eq(account_names(), ["carol", "existing"])
    end

    test("returns the block's value") do
      result = TxAccount.transaction do
        "committed"
      end

      assert_eq(result, "committed")
    end

    test("returns the record created by the block, persisted") do
      record = TxAccount.transaction do
        TxAccount.create({"name": "dave", "balance": 7})
      end

      assert_null(record._errors)
      assert_eq(TxAccount.find(record._key).name, "dave")
    end

    test("commits query writes with the block's other writes") do
      TxAccount.transaction do
        TxAccount.create({"name": "grace", "balance": 1})
        TxAccount.where({"name": "existing"}).update_all({"balance": 20})
        @sdbql{ INSERT {name: "raw", balance: 2} INTO tx_accounts }
      end

      assert_eq(account_names(), ["existing", "grace", "raw"])
      assert_eq(TxAccount.find_by("name", "existing").balance, 20)
    end

    # The bump was a write of its own, outside the transaction: refused for a
    # record the block had created or changed.
    test("increments a record the block created or changed") do
      created = TxAccount.transaction do
        account = TxAccount.create({"name": "ivy", "balance": 1})
        account.increment("balance", 2)
        account.increment("balance")
        account.decrement("balance", 3)
        existing = TxAccount.find_by("name", "existing")
        existing.name = "renamed"
        existing.save
        existing.increment("balance", 5)
        account
      end

      assert_eq(created.balance, 1)
      assert_eq(TxAccount.find(created._key).balance, 1)
      assert_eq(TxAccount.find_by("name", "renamed").balance, 15)
      created.increment("balance")
      assert_eq(TxAccount.find(created._key).balance, 2)
    end

    test("increments what is not a plain number as it does outside a transaction") do
      account = TxAccount.create({"name": "kim", "text": "41", "price": 1.5, "word": "one"})
      TxAccount.transaction do
        account.increment("text")
        account.increment("price")
        account.increment("absent", 3)
      end
      stored = TxAccount.find(account._key)

      assert_eq([stored.text, stored.price, stored.absent], [42, 2.5, 3])
      assert_eq(account.price, 2.5)
      assert_raises("\"word\" of tx_accounts/#{account._key} is not a number") do
        TxAccount.transaction do
          account.increment("word")
        end
      end
      assert_eq(TxAccount.find(account._key).word, "one")
    end

    test("a counter cache counts the records the block created") do
      TxEntry.create({"note": "creates the collection"})
      ledger = TxLedger.create({"name": "main"})
      TxLedger.transaction do
        TxEntry.create({"tx_ledger_id": ledger._key})
        TxEntry.create({"tx_ledger_id": ledger._key})
      end

      assert_eq(TxLedger.find(ledger._key).tx_entries_count, 2)
    end

    test("a read inside the block sees a query write of the block") do
      inside = TxAccount.transaction do
        TxAccount.where({"name": "existing"}).update_all({"balance": 30})
        TxAccount.find_by("name", "existing").balance
      end

      assert_eq(inside, 30)
      assert_eq(TxAccount.find_by("name", "existing").balance, 30)
    end

    test("a count inside the block counts the records the block created") do
      inside_count = TxAccount.transaction do
        TxAccount.create({"name": "erin", "balance": 3})
        TxAccount.count
      end

      assert_eq(inside_count, 2)
      assert_eq(TxAccount.count, 2)
    end

    test("find inside the block sees the transaction's own writes") do
      found_balance = TxAccount.transaction do
        record = TxAccount.create({"name": "frank", "balance": 4})
        TxAccount.find(record._key).balance
      end

      assert_eq(found_balance, 4)
    end

    test("a block held in a variable runs in a transaction") do
      block = fn() {
        TxAccount.create({"name": "held", "balance": 1})
        throw "held boom"
      }

      assert_raises("held boom") do
        TxAccount.transaction(block)
      end
      assert_eq(TxAccount.where({"name": "held"}).count, 0)
    end
  end

  describe("rollback") do
    test("discards a create when the block throws, and re-raises the error") do
      message = assert_raises("boom") do
        create_then_throw("rolled_back")
      end

      assert_eq(message, "boom")
      assert_eq(account_names(), ["existing"])
    end

    test("discards a save to an existing record") do
      account = TxAccount.find_by("name", "existing")
      assert_raises("boom") do
        save_then_throw(account, 99)
      end

      assert_eq(TxAccount.find(account._key).balance, 10)
    end

    test("discards an increment") do
      account = TxAccount.find_by("name", "existing")
      assert_raises("boom") do
        increment_then_throw(account)
      end

      assert_eq(TxAccount.find(account._key).balance, 10)
    end

    test("discards the counter cache of a record it discards") do
      TxEntry.create({"note": "creates the collection"})
      ledger = TxLedger.create({"name": "main"})
      assert_raises("boom") do
        entry_then_throw(ledger)
      end

      assert_eq(TxLedger.find(ledger._key).tx_entries_count ?? 0, 0)
    end

    test("discards a delete") do
      account = TxAccount.find_by("name", "existing")
      assert_raises("boom") do
        delete_then_throw(account)
      end

      assert_eq(TxAccount.find(account._key).name, "existing")
    end

    test("discards an update_all") do
      assert_raises("boom") do
        update_all_then_throw(99)
      end

      assert_eq(TxAccount.find_by("name", "existing").balance, 10)
    end

    test("discards a delete_all") do
      assert_raises("boom") do
        delete_all_then_throw()
      end

      assert_eq(account_names(), ["existing"])
    end

    test("discards an @sdbql write") do
      assert_raises("boom") do
        sdbql_insert_then_throw("raw")
      end

      assert_eq(account_names(), ["existing"])
    end

    test("a runtime error rolls back like a throw") do
      assert_raises("Division by zero") do
        create_then_divide_by("divided", 0)
      end

      assert_eq(account_names(), ["existing"])
    end

    test("nested transactions join the outer one: an inner throw rolls back both") do
      assert_raises("boom") do
        nested_create(true)
      end

      assert_eq(account_names(), ["existing"])
    end

    test("nested transactions commit together when nothing throws") do
      nested_create(false)

      assert_eq(account_names(), ["existing", "inner", "outer"])
    end
  end

  describe("on a collection that does not exist yet") do
    test("a create inside the block creates the collection like a plain create") do
      record = TxFreshAccount.transaction do
        TxFreshAccount.create({"name": "first"})
      end

      assert_null(record._errors)
      assert_eq(TxFreshAccount.count, 1)
    end
  end

  describe("SDBQL string form") do
    test("runs a read and returns its rows") do
      assert_eq(TxAccount.transaction("FOR a IN tx_accounts RETURN a.name"), ["existing"])
    end

    test("commits a write statement") do
      TxAccount.transaction("FOR a IN tx_accounts UPDATE a WITH { balance: 50 } IN tx_accounts")

      assert_eq(TxAccount.find_by("name", "existing").balance, 50)
    end

    test("a malformed statement raises") do
      assert_raises("Query failed") do
        TxAccount.transaction("FOR a IN")
      end
    end

    test("takes bound values") do
      TxAccount.transaction(
        "FOR a IN tx_accounts FILTER a.name == @name UPDATE a WITH { balance: @balance } IN tx_accounts",
        {"name": "existing", "balance": 70}
      )

      assert_eq(TxAccount.find_by("name", "existing").balance, 70)
    end

    test("bound values must be a hash") do
      assert_raises("expects its bound values as a hash") do
        TxAccount.transaction("FOR a IN tx_accounts RETURN a", [1])
      end
    end
  end

  describe("arguments") do
    test("anything but a block, a string or nothing is refused") do
      assert_raises("expects SDBQL string or no arguments, got int") do
        TxAccount.transaction(5)
      end
    end
  end

  describe("transaction handle") do
    test("commit persists the handle's writes") do
      handle = TxAccount.transaction()
      handle.create({"name": "manual", "balance": 1})
      assert_eq(handle.commit(), true)

      assert_eq(account_names(), ["existing", "manual"])
    end

    test("rollback discards the handle's writes") do
      handle = TxAccount.transaction()
      handle.create({"name": "manual", "balance": 1})
      assert_eq(handle.rollback(), true)

      assert_eq(account_names(), ["existing"])
    end

    test("get, update and delete go through the handle") do
      key = TxAccount.find_by("name", "existing")._key
      handle = TxAccount.transaction()
      assert_eq(handle.get(key)["balance"], 10)
      handle.update(key, {"balance": 20})
      handle.commit()
      assert_eq(TxAccount.find(key).balance, 20)

      second = TxAccount.transaction()
      second.delete(key)
      second.commit()
      assert_null(TxAccount.find_by("_key", key))
    end

    test("the model's own writes join an open handle") do
      handle = TxAccount.transaction()
      TxAccount.create({"name": "joined", "balance": 1})
      handle.rollback()

      assert_eq(account_names(), ["existing"])
    end

    test("a handle ends once") do
      handle = TxAccount.transaction()
      handle.commit()

      assert_raises("already committed or rolled back") do
        handle.create({"name": "late"})
      end
      assert_raises("already committed or rolled back") do
        handle.commit()
      end
      assert_eq(account_names(), ["existing"])
    end

    test("a second handle is refused while one is open") do
      handle = TxAccount.transaction()

      assert_raises("a transaction is already open") do
        TxAccount.transaction()
      end
      handle.rollback()
    end

    test("after_commit is refused under a handle, which cannot run it") do
      handle = TxAccount.transaction()
      assert_raises("after_commit needs the block form of a transaction") do
        after_commit do
          nil
        end
      end
      handle.rollback()

      # A block transaction after it takes after_commit again.
      ran = []
      TxAccount.transaction do
        after_commit do
          ran.push("yes")
        end
      end
      assert_eq(ran, ["yes"])
    end
  end
end

describe("transactional rejection") do
  test("a missing required attachment leaves neither a proof nor a changed status") do
    requires_solidb()
    account = TxAccount.create({"name": "pending"})
    try
      assert_raises("attachment required") do
        TxAccount.transaction do
          account.update({"name": "approved"})
          TxAccount.create({"name": "proof"})
          throw "attachment required"
        end
      end
      assert_eq(TxAccount.find(account._key).name, "pending")
      assert_eq(TxAccount.where({"name": "proof"}).count, 0)
    finally
      TxAccount.delete_all()
    end
  end
end
