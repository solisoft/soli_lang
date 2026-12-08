# `tenant_owned("customer_id")`: every query on the model names one tenant,
# or says why it crosses tenants (`across_tenants`). The guard reads the query
# the builder holds, so the refusals below need no database.

module TenantOwned
  included do
    tenant_owned("customer_id")
    validates("customer_id", {"presence": true})
    scope("for_customer", fn(customer_id) { this.where({"customer_id": customer_id}) })
  end
end

class TenantAction < Model
  include TenantOwned
end

class TenantPolicy < Model
  tenant_owned(:customer_id)
end

class TenantAccount < Model
end

def seed_action(customer_id, title, status, perimeter_id, identifier)
  TenantAction.create({
    "customer_id": customer_id,
    "title": title,
    "status": status,
    "perimeter_id": perimeter_id,
    "identifier": identifier
  })
end

def seed_actions
  {
    "a1": seed_action("c1", "a1", "open", "p1", "A-1"),
    "a2": seed_action("c1", "a2", "done", "p2", "A-2"),
    "b1": seed_action("c2", "b1", "open", "p1", "B-1")
  }
end

describe("tenant_owned") do
  describe("refused: a query that does not name one tenant") do
    test("find by key alone") do
      assert_raises("TenantAction.find is not scoped to a tenant") do
        TenantAction.find("a1")
      end
    end

    test("find_by on another field") do
      assert_raises("TenantAction.find_by is not scoped to a tenant") do
        TenantAction.find_by("_key", "a1")
      end
    end

    test("a hash filter without the tenant field") do
      assert_raises("TenantAction.all is not scoped to a tenant") do
        TenantAction.where({"perimeter_id": "p1"}).all
      end
    end

    test("an empty filter, and no filter") do
      assert_raises("TenantAction.all is not scoped") do
        TenantAction.where({}).all
      end
      assert_raises("TenantAction.count is not scoped") do
        TenantAction.count
      end
    end

    test("a nil tenant") do
      assert_raises("TenantAction.first is not scoped") do
        TenantAction.where({"customer_id": nil}).first
      end
    end

    test("an OR does not scope") do
      assert_raises("TenantAction.all is not scoped") do
        TenantAction.where("doc.customer_id == @c OR doc.public == true", {"c": "c1"}).all
      end
    end

    test("bulk writes") do
      assert_raises("TenantAction.delete_all is not scoped") do
        TenantAction.where({"status": "done"}).delete_all
      end
      assert_raises("TenantAction.update_all is not scoped") do
        TenantAction.where({"status": "done"}).update_all({"status": "open"})
      end
    end

    test("the error names the model, the method and the query") do
      assert_raises("TenantAction.each is not scoped to a tenant: TenantAction is tenant_owned(\"customer_id\")") do
        TenantAction.where({"status": "open"}).each { |action| action }
      end
      assert_raises("Query: FOR doc IN tenant_actions FILTER doc.status") do
        TenantAction.where({"status": "open"}).map { |action| action.title }
      end
    end

    test("iterating an unscoped query") do
      assert_raises("not scoped to a tenant") do
        for action in TenantAction.where({"status": "open"})
          print(action)
        end
      end
    end

    test("a model declared in its class body") do
      assert_raises("TenantPolicy.find is not scoped") do
        TenantPolicy.find("p1")
      end
    end

    test("inside grouped") do
      assert_raises("TenantAction.find is not scoped") do
        grouped(fn() { TenantAction.find("a1") })
      end
    end

    test("@sdbql over the collection without the tenant filter") do
      key = "a1"
      assert_raises("@sdbql over TenantAction is not scoped to a tenant") do
        @sdbql{ FOR a IN tenant_actions FILTER a._key == #{key} RETURN a }
      end
    end

    test("@sdbql over the collection given as a model or by name") do
      key = "a1"
      name = "tenant_actions"
      assert_raises("@sdbql over TenantAction is not scoped to a tenant") do
        @sdbql{ FOR a IN #{TenantAction} FILTER a._key == #{key} RETURN a }
      end
      assert_raises("@sdbql over TenantAction is not scoped to a tenant") do
        @sdbql{ FOR a IN @#{name} FILTER a._key == #{key} RETURN a }
      end
    end
  end

  describe("the explicit escape") do
    # The blank reasons are the point here.
    # soli-lint-disable security/tenant-scope
    test("a blank reason is refused") do
      assert_raises("across_tenants(reason) needs the reason") do
        TenantAction.across_tenants("")
      end
      assert_raises("across_tenants(reason) needs the reason") do
        TenantAction.across_tenants("   ")
      end
      assert_raises("across_tenants(reason) needs the reason") do
        across_tenants("") do
          TenantAction.count
        end
      end
    end

    # soli-lint-enable security/tenant-scope

    test("it returns a query chain") do
      assert_eq(TenantAction.across_tenants("support console").class, "query_builder")
    end
  end

  describe("against the database") do
    before_each() do
      requires_solidb()
    end

    after_each() do
      TenantAction.across_tenants("spec cleanup").delete_all
      TenantAccount.delete_all
    end

    test("the scope") do
      r = seed_actions
      titles = TenantAction.for_customer("c1").where({"status": "open"}).all.map { |a| a.title }

      assert_eq(titles, ["a1"])
    end

    test("a hash filter holding the tenant field") do
      r = seed_actions
      found = TenantAction.where({"customer_id": "c1", "perimeter_id": "p2"}).first

      assert_eq(found.title, "a2")
    end

    test("a string filter with the tenant equality under AND") do
      r = seed_actions
      binds = {"customer": "c2", "s": ["open"]}
      rows = TenantAction.where("doc.customer_id == @customer AND doc.status IN @s", binds).all

      assert_eq(rows.map { |a| a.title }, ["b1"])
    end

    test("the scope, then a string filter") do
      r = seed_actions
      rows = TenantAction.for_customer("c1").where("doc.identifier IN @ids", {"ids": ["A-1", "B-1"]}).all

      assert_eq(rows.map { |a| a.title }, ["a1"])
    end

    test("count, pluck and exists on a scoped chain") do
      r = seed_actions
      assert_eq(TenantAction.for_customer("c1").count, 2)
      assert_eq(TenantAction.where({"customer_id": "c1"}).pluck("identifier").all.sort, ["A-1", "A-2"])
      assert(TenantAction.for_customer("c2").exists.first)
    end

    test("bulk writes on a scoped chain") do
      r = seed_actions
      TenantAction.where({"customer_id": "c1"}).update_all({"status": "archived"})
      TenantAction.where({"customer_id": "c1", "_key": [r["a1"]._key]}).delete_all

      assert_eq(TenantAction.for_customer("c1").pluck("status").all, ["archived"])
      assert_eq(TenantAction.find_in("c2", r["b1"]._key).status, "open")
    end

    test("find_by on the tenant field") do
      r = seed_actions
      assert_eq(TenantAction.find_by("customer_id", "c2").title, "b1")
    end

    test("re-reading a record: find_in, find on a scoped chain, reload") do
      r = seed_actions
      assert_eq(TenantAction.find_in("c1", r["a1"]._key).title, "a1")
      assert_eq(TenantAction.for_customer("c1").find(r["a2"]._key).title, "a2")
      assert_eq(r["a1"].reload.title, "a1")
    end

    test("find_in does not cross tenants") do
      r = seed_actions
      assert_raises("not found") do
        TenantAction.find_in("c2", r["a1"]._key)
      end
      assert_raises("not found") do
        TenantAction.for_customer("c2").find(r["a1"]._key)
      end
    end

    test("find_by on a scoped chain") do
      r = seed_actions
      assert_eq(TenantAction.for_customer("c1").find_by("identifier", "A-2").title, "a2")
      assert_null(TenantAction.for_customer("c2").find_by("identifier", "A-2"))
    end

    test("instance writes carry their tenant") do
      r = seed_actions
      action = TenantAction.find_in("c1", r["a1"]._key)
      action.title = "renamed"
      action.save

      assert_eq(TenantAction.find_in("c1", r["a1"]._key).title, "renamed")
      action.delete
      assert_eq(TenantAction.for_customer("c1").count, 1)
    end

    test("across_tenants on one query") do
      r = seed_actions
      assert_eq(TenantAction.across_tenants("support console lists every customer").count, 3)
      reread = TenantAction.across_tenants("job reloads a record its customer created").find(r["b1"]._key)

      assert_eq(reread.title, "b1")
    end

    test("across_tenants as a block, @sdbql included") do
      r = seed_actions
      count = across_tenants("hourly sync of every customer") do
        TenantAction.count
      end
      titles = across_tenants("hourly sync of every customer") do
        @sdbql{ FOR a IN tenant_actions SORT a.title RETURN a.title }
      end

      assert_eq(count, 3)
      assert_eq(titles, ["a1", "a2", "b1"])
    end

    test("@sdbql with the tenant filter") do
      r = seed_actions
      cid = "c2"
      titles = @sdbql{ FOR a IN tenant_actions FILTER a.customer_id == #{cid} RETURN a.title }

      assert_eq(titles, ["b1"])
    end

    test("a model that does not declare it is not touched") do
      r = seed_actions
      TenantAccount.create({"email": "x@example.com"})

      assert_eq(TenantAccount.count, 1)
      assert_eq(TenantAccount.where({"email": "x@example.com"}).first.email, "x@example.com")
    end
  end
end
