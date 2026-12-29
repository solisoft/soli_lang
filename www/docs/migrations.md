# Database Migrations

Migrations provide a structured way to evolve your database schema over time. Each migration is a versioned file that can be applied or rolled back.

## Overview

Migrations are stored in `db/migrations/` with the naming convention:
```
YYYYMMDDHHMMSS_name.sl
```

Each migration file contains `up()` and `down()` functions:

```soli
def up(db: Any)    db.create_collection("users")
  db.create_index("users", "idx_email", ["email"], { "unique": true })
end

def down(db: Any)    db.drop_index("users", "idx_email")
  db.drop_collection("users")
end
```

## Which backends run migrations

Everything below is written for **SoliDB**, the default backend. Migrations also
run on the SQL adapters (`postgres`, `mysql`, `sqlite`), where they manage
document tables *and* tables with **real columns** — see
[On the SQL adapters](#on-the-sql-adapters).

## Targeting a connection

A migration can name the database it belongs to, so `soli db:migrate up` places
it correctly with no CLI flag:

```soli
# db/migrations/20260813120000_create_events.sl
connection "analytics"

def up(db)
  db.create_table("events", { "id": "pk", "name": "string" })
end

def down(db)
  db.drop_table("events")
end
```

- The declaration must be the **first non-comment statement** in the file
  (blank lines and `#` / `//` comments may precede it). A `connection "…"`
  line inside a string, or after `def up`, is ignored — it cannot pick the
  target. A second declaration is an error, not a silent first-wins.
- The runner reads it before running anything, and it never executes as a
  statement.
- **Each connection tracks its own versions.** A migration applied to
  `analytics` is not marked applied on the default connection.
- Without a declaration, a migration runs on `--connection` if given, else the
  default connection.
- `--connection NAME` acts as a **filter**: a migration that declares a
  different database is held back (reported as skipped) rather than applied to
  the wrong schema.
- `soli db:migrate status` shows a Connection column as soon as one migration
  declares one.
- A connection with one database per tenant (`{tenant}` in its url) is
  migrated site by site: `soli db:migrate up --tenant acme` runs only its
  migrations, on `acme`'s database; a plain run leaves them out and says so.
  See [One database per tenant](multi-database.md#creating-and-migrating-a-sites-database).

## CLI Commands

### Generate a Migration

```bash
soli db:migrate generate create_users_table
```

Versions sort numerically, so version `9` runs before `10`. The same order
applies to rollback and `--to`. Each version must be unique on its resolved
connection. If two files target the same connection after applying
`--connection` or the default, the runner stops and names both files.

Before running any `down` function, the runner reads the applied history on
each configured connection in scope, even if its last migration file is gone.
It checks the connection, version and recorded name of every migration to
revert, including those selected by `--step` and `--to`. If a file is missing
or renamed, restore the original file before retrying. Keep applied files
unchanged. The history does not store a checksum.

Use `--connection NAME` to limit the check to one database. With `--tenant KEY`,
only tenant connections participate. Without it, only shared connections do.
If a required history is unavailable, the rollback stops.

If SoliDB cannot read the migration history, the command stops before replaying
any migrations on that connection.

This creates a timestamped migration file:
```
db/migrations/20260122143052_create_users_table.sl
```

### Run Migrations

```bash
# Apply all pending migrations (action is required)
soli db:migrate up
```

### Rollback

```bash
# Rollback the last migration
soli db:migrate down

# Rollback the last 3 (or set STEP=3)
soli db:migrate down --step 3

# Rollback everything newer than a version (that version stays applied)
soli db:migrate down --to 20240101000000

# Rollback the last migration and run it again
soli db:migrate redo

# Rollback every migration, then migrate up again
soli db:migrate reset
```

`redo` validates the applied history, then runs `down` and `up` for the
last applied migration only. It leaves pending files alone and does nothing
on a fresh database. Use `up` to apply pending files. A `--to` target must
have both a file and an applied record on each connection where it occurs.

SQLite connections pointing to the same file share one history. SQLite
recognizes the history table regardless of ASCII letter case.

On SQLite and native PostgreSQL each migration runs in a transaction with
its history update. The runner rechecks the version, recorded name and available checksum under lock before executing the file. Retry the command if another runner changed that entry. Both halves of `redo` share one transaction. If a
migration fails, earlier completed migrations remain committed. Keep
transaction control out of `db.execute`. Commands that require running outside
a transaction, such as PostgreSQL `CREATE INDEX CONCURRENTLY`, must run
separately. Changes on other connections and external side effects are outside
this transaction. MySQL, SoliDB, D1 and Hyperdrive do not offer this guarantee.

### Check Status

```bash
# Show migration status
soli db:migrate status
```

An applied version with no matching file appears as `up (missing file)`. Restore the original file before rolling it back.

Output:
```
  Database Migrations

  Version         Name                            Status
  --------------  ------------------------------  ----------
  20260122143052  create_users_table                 up
  20260122145201  add_posts_table                    up
  20260122151033  add_user_indexes                  down

  2 applied, 1 pending
```

### Verify migration files

When a migration runs, Soli records a SHA-256 checksum of the exact file bytes in `_migrations`. Comments, line endings and the connection declaration all count. The checksum covers the file itself. Changes to models or services loaded by the migration are outside this check.

If the file changes, `up`, `down`, `redo` and `reset` stop before executing migration code in the selected scope. Restore the original file from the deployed revision and create a new migration for the change. To edit a local migration during development, roll it back before editing.

Use `soli db:migrate verify --json` in CI to audit all selected versions without running migration code. The usual `--connection NAME` and `--tenant KEY` filters apply. Exit 0 allows `verified` and `pending` entries. Exit 1 means at least one entry is `modified`, `renamed`, `missing` or `unverified`. Exit 2 indicates a failure reading the inventory. Check `entries[].integrity` for each version.

Older records without a checksum appear as `up (unverified)` in `status`. They still allow normal migrations. Soli leaves their checksum empty until the migration is applied again. SQL schema dumps preserve recorded checksums. Loading an older dump keeps those versions unverified.

## Auto-loaded models

Migrations run with your application's classes loaded, in the order `soli serve`
loads them: `app/models`, `app/services`, `app/policies`, `app/mailers`,
`app/features`, then `config/adapters.sl`. `db:seed` loads the same. Model classes are available by
name without an `import`, so data migrations can use the Model API:

```soli
# db/migrations/20260301120000_backfill_user_slugs.sl
def up(db)
  for user in User.all()
    next unless user.slug.blank?
    user.slug = user.name.downcase().gsub(" ", "-")
    user.save()
  end
end

def down(db)
  # irreversible backfill
end
```

This works on every backend — SoliDB and the SQL adapters alike.

Schema work still uses the `db` handle (`create_collection` / `create_table`,
`create_index`, `query`, …). Prefer `db.*` for pure schema changes and the Model
API when you need validations, callbacks, or associations during a data
migration.

## Collection Helpers

### create_collection

Create a new collection. The optional second argument selects the collection type — the string is forwarded verbatim to SolidB; the server decides what's valid. Default is a regular document collection.

| `type` | Use for |
|--------|---------|
| (omitted) | Standard JSON document collection (the common case). |
| `"blob"` | Binary attachments; required for `solidb_store_blob` and the [uploader DSL](models#uploaders). |
| `"edge"` | Graph edges (`_from`/`_to` documents); backs the [`edge` model DSL](models#graph-models-edges-and-traversal) and traversal queries. |
| `"timeseries"` | Append-only time-indexed events (metrics, logs, telemetry); SolidB optimizes range queries on the timestamp. Backs the [`timeseries` model DSL](models#timeseries-models). |

> `db.create_collection(name, "columnar")` **raises** — columnar stores are
> not document collections (it used to silently create a mislabeled document
> collection). Use [`db.create_columnar`](#create_columnar) instead.

```soli
def up(db: Any)
  db.create_collection("users")                          # document
  db.create_collection("posts")
  db.create_collection("contact_documents", "blob")      # blob
  db.create_collection("follows", "edge")                # edge (graph)
  db.create_collection("metrics", "timeseries")          # timeseries
end
```

For an edge collection, add hash indexes on the endpoint fields so traversals
stay fast (dev auto-create does both steps for you):

```soli
def up(db: Any)
  db.create_collection("follows", "edge")
  db.create_index("follows", "idx_follows_from", ["_from"], {})
  db.create_index("follows", "idx_follows_to", ["_to"], {})
end
```

### create_columnar

Create a [columnar store](analytics.md#columnar-models) — a separate
column-oriented engine, not a document collection. `columns` is an array of
`{ "name": ..., "type": ..., "nullable"?: bool, "indexed"?: bool }` hashes;
the optional `options` hash accepts `{ "compression": "lz4" | "none" }`
(default `lz4`):

```soli
def up(db: Any)
  db.create_columnar("page_views", [
    { "name": "url", "type": "string" },
    { "name": "visited_at", "type": "timestamp" },
    { "name": "duration_ms", "type": "int", "nullable": true },
    { "name": "country", "type": "string", "indexed": true }
  ], { "compression": "lz4" })
end
```

### drop_columnar

Remove a columnar store:

```soli
def down(db: Any)
  db.drop_columnar("page_views")
end
```

### prune_collection

Delete documents older than an RFC3339 cutoff from a `timeseries` collection —
the migration-side counterpart of [`Model.prune`](models#timeseries-models):

```soli
def up(db: Any)
  db.prune_collection("metrics", "2026-01-01T00:00:00Z")
end
```

### drop_collection

Remove a collection:

```soli
def down(db: Any)    db.drop_collection("comments")
  db.drop_collection("posts")
  db.drop_collection("users")
end
```

### list_collections

List all collections in the database:

```soli
def up(db: Any)    collections = db.list_collections()
  print(collections)
end
```

### collection_stats

Get statistics for a collection:

```soli
def up(db: Any)    stats = db.collection_stats("users")
  print(stats)
end
```

## Index Helpers

### create_index

Create an index on a collection:

```soli
def up(db: Any)    # Simple index on one field
  db.create_index("users", "idx_email", ["email"], {})

  # Unique index
  db.create_index("users", "idx_username", ["username"], { "unique": true })

  # Typed index — "hash" is the default; "persistent" for sorted/range lookups
  db.create_index("users", "idx_age", ["age"], { "type": "persistent" })

  # Fulltext index
  db.create_index("articles", "idx_articles_ft", ["title", "body"], { "type": "fulltext" })

  # Compound index on multiple fields
  db.create_index("users", "idx_name", ["first_name", "last_name"], {})

  # Unique compound index
  db.create_index("posts", "idx_user_slug", ["user_id", "slug"], { "unique": true })
end
```

**Parameters:**
- `collection` - The collection name
- `name` - The index name (must be unique within the collection)
- `fields` - Array of field names to index
- `options` - Hash with optional settings:
  - `unique: true` - Enforce unique values
  - `type: "..."` - Index kind: `"hash"` (default), `"persistent"`,
    `"fulltext"`, `"bloom"`, or `"cuckoo"` (`"skiplist"` / `"btree"` are
    accepted as aliases for `"persistent"`)

> The old `sparse` option was dropped — the server never read it. Remove it
> from existing migrations at your leisure; it changed nothing.

### create_vector_index / drop_vector_index

Create an HNSW vector index for [ANN search](search.md#vector-search-similar).
The last argument is a metric string (`"cosine"`, the default) or a hash with
`metric` and `quantization`:

```soli
def up(db: Any)
  db.create_vector_index("articles", "idx_articles_embedding", "embedding", 1536, "cosine")
end

def down(db: Any)
  db.drop_vector_index("articles", "idx_articles_embedding")
end
```

### Model-declared indexes and `soli db:indexes`

Models can declare indexes in the class body (`index`, `vector_index`,
`fulltext_index`, `geo_index` — see [Search](search.md#index-dsl)). Those
declarations are metadata-only: dev creates them at server boot, and in
production you either mirror them in migrations (the recommended DDL path) or
run the reconciler:

```bash
soli db:indexes [folder]   # create any missing declared indexes
```

Geo indexes currently have no migration helper — `soli db:indexes` (or dev
boot) is the way to create them.

### drop_index

Remove an index:

```soli
def down(db: Any)    db.drop_index("users", "idx_email")
  db.drop_index("users", "idx_username")
  db.drop_index("posts", "idx_user_slug")
end
```

### list_indexes

List all indexes for a collection:

```soli
def up(db: Any)    indexes = db.list_indexes("users")
  print(indexes)
end
```

## Counter Helpers

A counter is a field SoliDB numbers itself on insert: 1, 2, 3…, never the same
number twice and with no gap. SoliDB only (the SQL adapters raise
`create_counter is SoliDB-only.`), and it needs a SoliDB that has counter
fields (after 2.11.0).

### create_counter

```soli
def up(db)
  db.create_collection("invoices")

  # 1, 2, 3…
  db.create_counter("tickets", "seq")

  # INV-2026-11-0041, INV-2026-11-0042, … starting again at 0001 each month
  db.create_counter("invoices", "number", {
    "start": 41,
    "reset": "month",
    "timezone": "Europe/Paris",
    "prefix": "INV-{YYYY}-{MM}-",
    "padding": 4
  })
end

def down(db)
  db.drop_counter("invoices", "number")
  db.drop_collection("invoices")
end
```

**Parameters:**
- `collection` - The collection name; it must exist
- `field` - The top-level field that receives the number
- `options` - Optional hash:
  - `start` - The first number (default 1). Used once: after a reset the count starts at 1
  - `reset` - `"day"`, `"week"`, `"month"` or `"year"`; left out, the counter never starts again
  - `timezone` - The IANA timezone the date is read in (default `"UTC"`)
  - `prefix`, `suffix` - Text around the number; may hold `{YYYY}`, `{YY}`, `{MM}`, `{DD}`, `{WW}`. With `reset` they must name the period
  - `padding` - Left-pad the number with zeros to this many digits
  - `durable` - `true` by default: the insert waits for its write to be on disk

It returns the counter as SoliDB stored it, with its `state` (`next`, the next
number). SoliDB creates a unique index on the field. On a collection that
already holds numbers, give `start` (or call `set_counter_next`): the
declaration is refused when a stored document already holds the first number.

More formats, an existing numbering, and listing:

```soli
# A number per year: 2026/1, 2026/2, … then 2027/1
db.create_counter("orders", "reference", {
  "reset": "year", "prefix": "{YYYY}/"
})

# A ticket number per day, in Paris time: T-20261116-001
db.create_counter("tickets", "code", {
  "reset": "day", "timezone": "Europe/Paris",
  "prefix": "T-{YYYY}{MM}{DD}-", "padding": 3
})

# A suffix: 0001/A
db.create_counter("quotes", "number", { "padding": 4, "suffix": "/A" })

# A collection that already holds invoices up to 1287: go on at 1288
db.create_counter("invoices", "number", {
  "start": 1288, "prefix": "INV-", "padding": 4
})

# Or, on a counter that exists, set the next number
db.set_counter_next("invoices", "number", 1288)

# Where each counter stands
db.list_counters("invoices").each do |counter|
  print(counter["field"] + " -> " + str(counter["state"]["next"]))
end
```

The model needs no declaration. `Invoice.create({...})` and `invoice.save`
leave the field out and take the number from SoliDB's answer:

```soli
# create and save set the number
invoice = Invoice.create({ "total": 120 })
invoice.number                       # "INV-2026-11-0041"

draft = Invoice.new({ "total": 80 })
draft.save
draft.number                         # "INV-2026-11-0042"

# Find a record by its number: the field has a unique index
Invoice.find_by("number", "INV-2026-11-0041")

# In a transaction the number is given at commit: read the record back
key = nil
Invoice.transaction do
  invoice = Invoice.create({ "total": 60 })
  key = invoice._key                 # invoice.number is still nil here
end
Invoice.find(key).number             # "INV-2026-11-0043"
```

Do not set the field yourself: SoliDB refuses an insert that gives it a value,
and an update that changes it. **In a transaction the number is given when
the transaction commits**: a record created inside `Model.transaction do … end`
has no number until it is read back after the block.

### set_counter_next

```soli
def up(db)
  # The next invoice is number 1288.
  db.set_counter_next("invoices", "number", 1288)
end
```

### drop_counter / list_counters

```soli
db.drop_counter("invoices", "number")   # the stored numbers and their index stay
db.list_counters("invoices")            # [{ "field": "number", …, "state": { "next": 1289 } }]
```

## Field Rule Helpers

A field rule says what a collection asks of a top-level field of its
documents: that it is there, its type, its bounds, the values it may take.
SoliDB checks every write against them, whatever writes: the model, a raw
query, another application. SoliDB only (the SQL adapters raise
`set_field_rules is SoliDB-only.`; there, a column's type and `"null": false`
say the same), on a SoliDB that has field rules (2.14.0 or later).

```soli
def up(db: Any)
  db.set_field_rules("products", [
    { "field": "name", "required": true, "type": "string" },
    { "field": "price", "type": "number", "min": 0, "max": 1000 },
    { "field": "status", "in": ["open", "paid"] }
  ])
end

def down(db: Any)
  db.set_field_rules("products", [])   # removes them
end
```

- `set_field_rules` replaces the rules the collection had; `list_field_rules(collection)` reads them.
- A rule: `field`, and any of `required` (present and not null), `type`
  (`"string"`, `"number"`, `"integer"`, `"bool"`, `"object"`, `"array"`),
  `min`, `max`, `in`. A field left out or `nil` passes everything but
  `required`.
- Documents already stored are not checked; their next update is.
- A write that breaks a rule is refused by the server. Declare the same
  thing with `validates` on the model to get `_errors` on the field; the
  rule is what holds for the writers that do not go through the model.

## Foreign Key Helpers

A foreign key says that a field of a collection holds the `_key` of a document
of another collection, or nothing. SoliDB then refuses a document that points
to a parent which is not there, and decides what a delete of the parent does
to its children. SoliDB only (the SQL adapters raise `add_foreign_key is
SoliDB-only.`; there, declare `"references"` on the column in `create_table`),
and it needs a SoliDB that has foreign keys (2.10.0 or later).

### add_foreign_key

```soli
def up(db: Any)
  db.create_collection("customers")
  db.create_collection("orders")
  db.create_collection("notes")

  # An order whose customer does not exist is refused, and a customer
  # that has orders cannot be deleted.
  db.add_foreign_key("orders", "customer_id", "customers")

  # Deleting a customer deletes its notes, in the same write.
  db.add_foreign_key("notes", "customer_id", "customers", {
    "on_delete": "cascade",
    "name": "fk_notes_customer"
  })
end

def down(db: Any)
  db.remove_foreign_key("notes", "fk_notes_customer")
  db.drop_collection("notes")
  db.drop_collection("orders")
  db.drop_collection("customers")
end
```

- `options`:
  - `on_delete` - `"restrict"` (the default: the parent's delete is refused), `"cascade"` (the children are deleted with it) or `"set_null"` (their field is set to null)
  - `name` - the key's name; left out, SoliDB makes one (`db.list_foreign_keys` shows it)
  - `by` - `"key"` (the default) or `"id"` for a field that holds a whole `_id` (`customers/c1`)
- The declaration is refused when stored documents already point to a parent
  that is not there. SoliDB creates an index on the field if it has none.

### remove_foreign_key / list_foreign_keys

```soli
db.remove_foreign_key("notes", "fk_notes_customer")   # the index on the field stays
db.list_foreign_keys("orders")
# { "collection": "orders",
#   "foreign_keys": [{ "name": "…", "field": "customer_id", "references": "customers", "on_delete": "restrict", … }],
#   "referenced_by": [] }
```

A model reports a refusal as a validation error, not an exception: see
[Foreign keys](models.md#foreign-keys) on the models page.

## Raw Queries

For operations not covered by helpers, use raw SDBQL queries:

```soli
def up(db: Any)    # Insert seed data
  db.query("INSERT { name: 'Admin', role: 'admin' } INTO users")

  # Update existing data
  db.query("FOR u IN users FILTER u.role == 'guest' UPDATE u WITH { role: 'user' } IN users")

  # Bind variables (preferred for user data — avoids escaping issues)
  digest = bcrypt_hash("changeme")
  db.query(
    "INSERT { email: @e, name: @n, role: @r, password_digest: @d } INTO users",
    { "e": "admin@example.com", "n": "Admin", "r": "admin", "d": digest }
  )

  # Bind variables work in FILTER / RETURN too
  db.query(
    "FOR doc IN users FILTER doc.status == @status RETURN doc",
    { "status": "active" }
  )
end
```

Raw queries are also the escape hatch for SolidB features the helpers don't
wrap — e.g. continuous aggregates over a timeseries collection via
`db.query("CREATE STREAM ...")`.

## Complete Example

Here's a complete migration for a blog application:

```soli
# db/migrations/20260122143052_create_blog_schema.sl
# Migration: create_blog_schema
# Created: 2026-01-22 14:30:52

def up(db: Any)    # Create collections
  db.create_collection("users")
  db.create_collection("posts")
  db.create_collection("comments")
  db.create_collection("tags")

  # User indexes
  db.create_index("users", "idx_users_email", ["email"], { "unique": true })
  db.create_index("users", "idx_users_username", ["username"], { "unique": true })

  # Post indexes
  db.create_index("posts", "idx_posts_author", ["author_id"], {})
  db.create_index("posts", "idx_posts_slug", ["slug"], { "unique": true })
  db.create_index("posts", "idx_posts_published", ["published_at"], { "type": "persistent" })

  # Comment indexes
  db.create_index("comments", "idx_comments_post", ["post_id"], {})
  db.create_index("comments", "idx_comments_author", ["author_id"], {})

  # Tag indexes
  db.create_index("tags", "idx_tags_name", ["name"], { "unique": true })
end

def down(db: Any)    # Drop indexes first
  db.drop_index("tags", "idx_tags_name")
  db.drop_index("comments", "idx_comments_author")
  db.drop_index("comments", "idx_comments_post")
  db.drop_index("posts", "idx_posts_published")
  db.drop_index("posts", "idx_posts_slug")
  db.drop_index("posts", "idx_posts_author")
  db.drop_index("users", "idx_users_username")
  db.drop_index("users", "idx_users_email")

  # Drop collections
  db.drop_collection("tags")
  db.drop_collection("comments")
  db.drop_collection("posts")
  db.drop_collection("users")
end
```

## On the SQL adapters

On a `postgres`, `mysql`, or `sqlite` connection a migration can build either
kind of table:

- a **document table** (`_key` + `doc`) — `create_table("posts")` with no column
  hash. Document tables are also auto-created on first write, so this is only
  needed when you want the table up front or want an explicit rollback path.
- a **column table** — `create_table("orders", { … })` with a column hash. These
  are the tables [column-aware models](multi-database.md#column-aware-models-existing-databases)
  map onto.

Anything SoliDB-specific raises rather than being silently skipped.

### Column tables

```soli
def up(db)
  db.create_table("orders", {
    "id":         "pk",
    "code":       { "type": "string", "limit": 32, "null": false },
    "amount":     "decimal(10,2)",
    "qty":        "integer",
    "paid":       { "type": "boolean", "default": false },
    "meta":       "json",
    "user_id":    { "type": "bigint", "references": "users" },
    "timestamps": true
  })
  db.add_index("orders", ["code"], { "unique": true })
end

def down(db)
  db.drop_table("orders")
end
```

One migration, three backends: the types below are Soli's, and each adapter
renders its own SQL. The rendered names are chosen so introspection reads the
table back as the same Soli types — a table created this way is always one a
column-aware model can map.

| Soli type | Postgres | MySQL | SQLite |
|---|---|---|---|
| `pk` | `BIGSERIAL PRIMARY KEY` | `BIGINT AUTO_INCREMENT PRIMARY KEY` | `INTEGER PRIMARY KEY AUTOINCREMENT` |
| `uuid_pk` | `UUID PRIMARY KEY` | `CHAR(36) PRIMARY KEY` | `UUID PRIMARY KEY` |
| `string` / `string(n)` | `VARCHAR(255)` / `VARCHAR(n)` | same | same |
| `text` | `TEXT` | `TEXT` | `TEXT` |
| `integer` | `INTEGER` | `INT` | `INTEGER` |
| `bigint` | `BIGINT` | `BIGINT` | `BIGINT` |
| `float` | `DOUBLE PRECISION` | `DOUBLE` | `REAL` |
| `decimal(p,s)` | `NUMERIC(p,s)` | `DECIMAL(p,s)` | `DECIMAL(p,s)` |
| `boolean` | `BOOLEAN` | `TINYINT(1)` | `BOOLEAN` |
| `date` | `DATE` | `DATE` | `DATE` |
| `datetime` | `TIMESTAMPTZ` | `DATETIME` | `DATETIME` |
| `json` | `JSONB` | `JSON` | `JSON` |
| `uuid` | `UUID` | `CHAR(36)` | `UUID` |
| `binary` | `BYTEA` | `BLOB` | `BLOB` |

Column options (the hash form): `type`, `limit` (string only), `null`, `unique`,
`primary_key`, `default`, `references`. Plus the table-level `"timestamps": true`,
which adds `created_at` / `updated_at` as `NOT NULL DEFAULT CURRENT_TIMESTAMP`.

`"references": "users"` points at that table's `id`; write `"users(uuid)"` to
name another column. On MySQL the constraint is emitted at table level, because
MySQL parses an inline `REFERENCES` and then ignores it.

### Schema helpers

| Helper | Notes |
|--------|-------|
| `db.create_table(name)` | Document table (`_key` + `doc`) |
| `db.create_table(name, columns)` | Column table, as above |
| `db.drop_table(name)` | Either kind |
| `db.add_column(table, name, type)` | Type string or options hash |
| `db.drop_column(table, name)` | |
| `db.rename_column(table, old, new)` | MySQL 8+ |
| `db.rename_table(old, new)` | |
| `db.add_index(table, columns, options?)` | `{ "unique": true, "name": "…" }`; the name defaults to `idx_<table>_<columns>` |
| `db.add_index(table, ["doc.status"])` | A `doc.` prefix indexes a **JSON field of a document table** (expression index; a generated column on MySQL) |
| `db.drop_index(table, name)` | |
| `db.create_index(table, name, fields, options?)` | The SoliDB-shaped call, so a shared migration keeps working. On a document table the fields are fields of `doc` (`["email"]` indexes `doc.email`, as `add_index(table, ["doc.email"])` does); on a column table they are columns |
| `db.list_indexes(table)` | `[{"name": …}]`, the primary key's own index left out — so `db.list_indexes(t).each { \|idx\| db.drop_index(t, idx["name"]) }` in a `down` works on SQL as on SoliDB |
| `db.execute(sql)` | Escape hatch — engine-specific by definition. Migration-only (not callable from controllers, jobs, or templates). Runs on a dedicated connection so `SET` / `ATTACH` / `PRAGMA` cannot leak into the request pool. |
| `db.create_collection(name)` / `db.drop_collection(name)` | Aliases for document tables |
| `db.create_collection(name, "edge"/"timeseries"/…)` | ✗ raises — typed collections are SoliDB-only |
| `db.query(sdbql)` | ✗ raises — SDBQL has no meaning on SQL |
| `db.create_columnar`, `db.create_vector_index` | ✗ raise — SoliDB-only |

Two limits worth knowing before you hit them:

- **SQLite's `ALTER TABLE` is narrow.** It cannot add a `UNIQUE` or primary-key
  column to an existing table (add the column, then `add_index`), and it cannot
  add a `NOT NULL` column without a `default`. Both are reported as errors that
  name the way around them.
- **Changing a column's type is not portable**, so there is no
  `change_column`. Use `db.execute` for that, or add-copy-drop.

**Models never issue DDL.** A column-aware model maps to a table it does not
own: no auto-create, no index sync, no implicit `ALTER`. Migrations are the one
place Soli changes a column table, and only where you wrote it.

`_migrations`, `_jobs`, and `_cron_jobs` are reserved. A migration that
creates, drops, or renames them is refused.

## Environment Configuration

Migrations use environment variables for database connection. Create a `.env` file in your app root:

```bash
SOLIDB_HOST=http://localhost:6745
SOLIDB_DATABASE=myapp_development
SOLIDB_USERNAME=root
SOLIDB_PASSWORD=secret
```

On a SQL adapter the target comes from `SOLI_DB_ADAPTER` + `DATABASE_URL`
instead (or from the named connection in `config/database.toml`). Adapter
notes: [PostgreSQL](postgres.md), [MySQL](mysql.md), [SQLite](sqlite.md).

```bash
SOLI_DB_ADAPTER=sqlite
DATABASE_URL=sqlite://db/app.sqlite3
```

**The database itself** is not created by a migration. SoliDB makes its database
on first use, but a SQL server does not, so a fresh target needs one command
first:

```bash
soli db:create              # CREATE DATABASE (or the SQLite file + its directory)
soli db:create -c legacy    # a named connection
soli db:migrate up
soli db:schema:dump         # write db/schema.sql + applied versions
soli db:schema:load         # recreate a fresh database from that dump
soli db:drop                # removes it — WAL sidecars included on SQLite
```

`db:schema:dump` captures the dialect SQL for every user table and index plus
the list of applied migration versions, so a new environment can skip replaying
every file. `db:schema:load` runs that SQL and records the versions in
`_migrations`. Both accept `--connection NAME`. SoliDB has no equivalent — its
schema is the collections themselves.

All four refuse an unknown or value-less flag with exit 64 rather than ignoring
it. That matters most for `db:drop`: `soli db:drop --connection` with the value
forgotten used to fall through with no connection and drop the **default**
database without a word.

An in-file `connection "name"` in a migration is resolved against
`config/database.toml` when the file is loaded, and an unknown name is an error
naming the connections that do exist. Left unchecked, a typo made every step
fall back to SoliDB — printing *Applied* while creating collections in the
default database and recording the version there, leaving the real target
permanently unmigrated.

Or set them directly:

```bash
export SOLIDB_HOST=http://localhost:6745
export SOLIDB_DATABASE=myapp_development
soli db:migrate up
```

## Migration Tracking

Applied migrations are tracked in the `_migrations` collection — a real
`_migrations` table on the SQL adapters — with:

- `version` - The timestamp portion of the filename
- `name` - The descriptive name
- `batch` - The batch number (incremented each time migrations run)
- `executed_at` - When the migration was applied
- `checksum` - SHA-256 of the applied file, when recorded

## Seeding the Database

Migrations build the schema; **seeds** populate it with data — demo accounts, lookup
tables, an initial admin user. Run them with `soli db:seed`.

Unlike migrations, seeds are **not tracked** — every file runs on every invocation. Make
your seeds idempotent (guard with `first_by` / `find_by`) so re-running them doesn't create
duplicates.

### Where seeds live

```
db/seeds.sl          # runs first
db/seeds/*.sl        # then every file here, sorted by name
```

A new app ships with a `db/seeds.sl` starter. For larger or ordered datasets, generate
additional files:

```bash
soli db:seed generate demo_users
# -> db/seeds/20260623161240_demo_users.sl
```

### Running seeds

```bash
# Run db/seeds.sl, then db/seeds/*.sl (in the current project)
soli db:seed

# Run a single seed file (path resolved relative to the project folder)
soli db:seed db/seeds/20260623161240_demo_users.sl

# Point at a different project folder
soli db:seed ./myapp
```

Seeds run with your application's classes loaded (the same as migrations),
so they can use the Model API directly — no imports needed:

```soli
# db/seeds.sl
3.times do |i|
  let email = "user#{i}@example.com"
  User.create({ "name": "User #{i}", "email": email }) if User.first_by("email", email).nil?
end

print("Seeded users")
```

The same `.env` / `SOLIDB_*` configuration used by migrations (see below) supplies the
database connection. A seed that throws stops the run and exits non-zero.

## Best Practices

1. **Keep migrations small** - One logical change per migration
2. **Always write down()** - Enable clean rollbacks
3. **Test rollbacks** - Run `down` then `up` to verify reversibility
4. **Use descriptive names** - `create_users_table` not `migration1`
5. **Order matters in down()** - Drop indexes before collections, children before parents
6. **Don't modify old migrations** - Create new ones for changes
7. **Use unique index names** - Include collection name in index name for clarity

## Helpers Reference

| Method | Description |
|--------|-------------|
| `db.create_collection(name, type?)` | Create a collection. `type` is optional — `"blob"`, `"edge"`, `"timeseries"`, etc.; default is a document collection. `"columnar"` raises — use `create_columnar`. |
| `db.create_columnar(name, columns, options?)` | Create a columnar store. `columns` is an array of `{name, type, nullable?, indexed?}` hashes; `options` accepts `{"compression": "lz4"\|"none"}`. |
| `db.drop_columnar(name)` | Drop a columnar store |
| `db.prune_collection(name, cutoff)` | Delete documents older than an RFC3339 cutoff from a timeseries collection |
| `db.drop_collection(name)` | Drop a collection |
| `db.list_collections()` | List all collections |
| `db.collection_stats(name)` | Get collection statistics |
| `db.create_index(collection, name, fields, options)` | Create an index. `options`: `unique:` and `type:` (`"hash"` default, `"persistent"`, `"fulltext"`, `"bloom"`, `"cuckoo"`) |
| `db.create_vector_index(collection, name, field, dimension, options?)` | Create an HNSW vector index. `options`: metric string or `{metric, quantization}` hash |
| `db.drop_vector_index(collection, name)` | Drop a vector index |
| `db.drop_index(collection, name)` | Drop an index |
| `db.list_indexes(collection)` | List indexes for a collection |
| `db.query(sdbql, bind_vars?, options?)` | Execute a raw SDBQL query. `options` accepts `{ "timeout": secs }`; `db.timeout(secs)` sets it on the client |
