# Multi-tenant (row-level)

Many SaaS apps keep every customer in the same collections and tell them apart
by a field on each row — `customer_id`, `account_id`, `organisation_id`. The
isolation then rests on every query remembering that field. One forgotten
`where` and a page, a job or an API endpoint reads or writes another customer's
data: nothing fails, no test notices, and the leak is found by a customer.

Soli checks it for you. A model declared **tenant-owned** refuses, at runtime,
any query that is not limited to one tenant. A query that has to cross tenants
says so, with a reason, and the reason is traced.

This is not the same thing as [one database per tenant](multi-database.md#one-database-per-tenant)
(`switch_tenant` / `with_tenant`), where each tenant has a database of its own
and the connection does the isolating. The two are independent and combine: a
site's own database can still hold several customers isolated by row.

## Declaring a tenant-owned model

`tenant_owned("customer_id")` (or `tenant_owned(:customer_id)`) in the class
body names the field that holds the tenant:

```soli
# app/models/action.sl
class Action < Model
  tenant_owned("customer_id")
  belongs_to("plan")
end
```

Most apps have many such models. Declare it once in a concern, with the
validation and the scope that go with it:

```soli
# app/models/concerns/tenant_owned.sl
module TenantOwned
  included do
    tenant_owned("customer_id")
    validates("customer_id", {"presence": true})
    scope("for_customer", fn(customer_id) { this.where({"customer_id": customer_id}) })
  end
end

# app/models/plan.sl
class Plan < Model
  include TenantOwned
  has_many("actions")
end
```

- STI subclasses inherit the declaration from their parent.
- A model that does not declare it is untouched: global models such as `User`,
  `Customer` or a settings table work as before.
- An app that declares no tenant-owned model sees no change at all.

## What is checked

On a tenant-owned model, every operation that runs a query on the collection:

- **Class methods:** `find`, `find_by`, `first_by`, `find_or_create_by`, `all`,
  `all_json`, `count`, `paginate`, `delete_all`, `update(key, …)`,
  `delete(key)`, `search`, `hybrid`, `near`, `within`, `rag`, `graph_rag`,
  `prune`, `query`, `find_by_sql`. For a write by key, load the record in its
  tenant first (`Action.find_in(customer_id, key).update({…})`), or use
  `where({"customer_id": …, "_key": key}).update_all({…})`.
- **Every terminal of a query chain:** `.all`, `.first`, `.count`, `.exists`,
  `.pluck`, `.paginate`, `.update_all`, `.delete_all`, `.sum` / `.avg` / `.min` /
  `.max` and the other aggregates, `.aggregate`, `.group_by`, `.find_each` /
  `.in_batches`, `.find(key)`, `.find_by(field, value)`, and the array-style
  methods that run the query (`.each`, `.map`, `.length`, …).
- **Reads coalesced in `grouped`**: each one is checked like the same query
  outside the block.
- **`@sdbql{ … }` blocks** — see [below](#sdbql-blocks).

The check reads the query Soli has already built; it makes no database
round-trip. An app that declares no tenant-owned model pays one atomic load
per query.

## Scoped and refused queries

A query is **scoped** when its filter requires the tenant field to **equal** one
value, as a condition joined by AND anywhere in the `.where` chain.

Accepted:

```soli
# a tenant key in a hash filter, with a single non-nil value
Action.where({"customer_id": customer_id, "perimeter_id": perimeter_key}).first
Action.where({"customer_id": customer_id, "_key": keys}).delete_all
Action.where({"customer_id": customer_id}).update_all({"archived": true})
Action.where({"customer_id": customer_id}).pluck("identifier").all

# an equality in a string filter, joined by AND, bound to a non-nil value
Action.where("doc.customer_id == @customer AND doc.plan_id IN @ids", {"customer": customer_id, "ids": plan_keys}).all

# the concern's scope, then anything
Action.for_customer(customer_id).where({"status": "open"}).all
Action.for_customer(customer_id).where("doc.action_ids ANY IN @keys", {"keys": keys}).all

# a finder on the tenant field
Action.find_by("customer_id", customer_id)
```

Refused:

| Query | Why |
|---|---|
| `Action.find(key)` | A key alone does not name the tenant |
| `Action.find_by("_key", key)` | Same |
| `Action.where({"perimeter_id": perimeter_key}).all` | No tenant condition |
| `Action.where({}).all`, `Action.all`, `Action.count` | Every tenant's rows |
| `Action.where({"customer_id": nil}).all` | A nil tenant is no tenant |
| `Action.where({"customer_id": [first_id, second_id]}).all` | Several tenants |
| `Action.where("doc.customer_id == @c OR doc.public == true", {"c": customer_id}).all` | The OR lets other tenants' rows through |

A query that really means several tenants (the OR above, an admin report) is
not rewritten to slip past the check: it is marked with
[`across_tenants`](#crossing-tenants-on-purpose).

### The error

In the default mode a refused query raises before it runs. The message names the
model, the operation and the query, and says how to fix it:

```text
Action.find is not scoped to a tenant: Action is tenant_owned("customer_id") and this query has no customer_id == … condition (one under an OR does not count). Query: FOR doc IN actions FILTER doc._key == @key LIMIT 1 RETURN doc. Scope it (Action.where({"customer_id": …}), Action.find_in(customer_id, key)) or say why it crosses tenants: Action.across_tenants("why").find(…)
```

## Reading a record by its key

The most common query on a tenant-owned model is a lookup by key from a URL. Name
the tenant along with the key:

```soli
class ActionsController < Controller
  # GET /actions/:id
  def show
    @action = Action.find_in(current_user().customer_id, params["id"])
  end
end
```

`Model.find_in(tenant, key)` is `Model.where({"customer_id": tenant}).find(key)`:
it raises not-found (a 404 in a request) like `find`, also when the key exists
under another tenant.

Query chains take two finders for this:

| Call | Returns |
|---|---|
| `.find(key)` | The record with that key among the chain's matches; raises not-found otherwise |
| `.find_by(field, value)` | The first match with `field == value`, or `nil` |

```soli
plan = Plan.for_customer(customer_id).find(params["plan_id"])
action = Action.for_customer(customer_id).find_by("identifier", params["identifier"])
```

To read again a record you already loaded — and so already checked — use
`record.reload`, or `Model.find_in(record.customer_id, key)`.

## Crossing tenants on purpose

Some code legitimately reads several tenants: a job handed the key of a
campaign, a nightly sync over every customer, an admin screen. It says so with
`across_tenants`, and gives the reason.

On one query, `Model.across_tenants(reason)` returns a query chain that skips the
check; anything chains after it (`.where`, `.all`, `.count`, `.find`,
`.find_by`, `.update_all`, …):

```soli
# app/jobs/campaign_send_job.sl
class CampaignSendJob
  static def perform(args: Hash)
    campaign = Campaign.across_tenants("the job gets the key of a campaign its customer scheduled").find(args["campaign_key"])
    campaign.send_now
  end
end
```

On a block, `across_tenants(reason) do … end` lets every query inside skip the
check, `@sdbql` blocks included:

```soli
across_tenants("hourly connector sync for every customer") do
  Connector.where({"enabled": true}).each do |connector|
    connector.sync
  end
end
```

- **The reason is mandatory.** A missing or blank reason is an error.
- **The reason is traced.** Under `--dev` the server prints
  `[tenant-guard] across_tenants: <reason> — Action.find` on stderr (once per
  reason and operation), and the dev bar's queries panel tags those queries with the
  reason; in `dev_queries()` they carry it under the `"tenant_bypass"` key.
- It replaces the `# tenant:` comments some apps used to mark such queries: the
  reason now sits in the code that runs, and shows wherever the query does.

## `@sdbql` blocks

An `@sdbql{ … }` block is checked too. Each `FOR v IN <collection>` over a
tenant-owned model's collection needs a `FILTER` with `v.customer_id == …` as an
AND condition:

```soli
# accepted
actions = @sdbql{
  FOR a IN actions
    FILTER a.customer_id == #{customer_id} AND a.status == "open"
    RETURN a
}

# refused: no customer_id condition on `a`
actions = @sdbql{ FOR a IN actions FILTER a.status == "open" RETURN a }
```

The value may be a bind (`#{customer_id}`), a literal, or a field of an outer
loop that is itself scoped (`FILTER a.customer_id == p.customer_id`). A block
that has to cross tenants goes inside `across_tenants(reason) do … end`.
Calls made directly on the `Solidb` client are not checked.

## What is not checked

The guard covers the queries that select rows. These carry their tenant already:

- **Instance writes and reads** — `record.save`, `record.update`,
  `record.delete`, `record.reload`: the record was loaded or built with its
  tenant.
- **`Model.create`** — the tenant is in the attributes; the concern's
  `validates("customer_id", {"presence": true})` makes sure it is there.
- **Relations of a loaded record** — `plan.actions`, `includes`, `dependent:`
  cascades: the loaded owner is the anchor.

## Modes

`SOLI_TENANT_GUARD` chooses what a refused query does:

| Value | Behaviour |
|---|---|
| `raise` (default) | The query raises. Dev, test, and production unless set otherwise. |
| `log` | The query runs; a `[tenant-guard]` line with the model, the operation, the query and the current `controller#action` goes to stderr. |
| `off` | No check. |

### Turning it on in an existing app

1. Declare `tenant_owned` (or include the concern) on the tenant-owned models.
2. Run the specs and click through the app under `soli serve . --dev`: both
   raise on every unscoped query. Scope each one, or mark it with
   `across_tenants(reason)`. `soli lint` helps here: its `security/tenant-scope` rule
   flags `find` / `find_by` / `where` without the tenant field on a model the app
   declares tenant-owned, and `across_tenants` without a reason.
3. Deploy with `SOLI_TENANT_GUARD=log`. Paths no spec reaches keep working; each
   unscoped query they run leaves a `[tenant-guard]` line naming the action.
4. Fix what the log reports, until it stays quiet.
5. Remove `SOLI_TENANT_GUARD` (or set it to `raise`).

## See also

- [One database per tenant](multi-database.md#one-database-per-tenant) — a
  database per tenant, chosen per request with `switch_tenant`.
- [Models](models.md) — scopes, concerns, query chains.
- [Linting](linting.md) — `soli lint`.
