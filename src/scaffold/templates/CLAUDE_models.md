# Models

This directory holds the data layer. **One file per model**: `post.sl` defines
`class Post < Model`. Filenames are `snake_case.sl`; class names are
`PascalCase`, singular.

Models are auto-loaded by `soli serve` — controllers and migrations reference
them by class name without an `import`. Adding `import "../models/*.sl"`
inside a controller trips `style/redundant-model-import`. Shared mixin modules
live in `app/models/concerns/` (also auto-loaded); see that folder's
`CLAUDE.md` and **Concerns** below.

Models own validation, persistence, and business rules. Controllers are thin;
push every "X happens when Y is created" rule into the model layer.

## Anatomy of a model

```soli
class Post < Model
  # Associations
  belongs_to("user")
  has_many("comments")

  # Validations
  validates("title", { "presence": true, "min_length": 3, "max_length": 200 })
  validates("body",  { "presence": true })

  # Lifecycle callbacks
  before_save("normalize_title")
  after_create("notify_subscribers")

  # Named scopes
  scope("published", fn() { this.where({ "status": "published" }) })
  scope("recent",    fn() { this.order("created_at", "desc").limit(10) })

  # Instance methods (your own logic)
  def normalize_title
    @title = @title.trim
  end

  def notify_subscribers
    # ...
  end
end
```

Fields need no declaration. One that **is** declared with a type — `title: String`,
`published: Bool = false`, `views: Int`, `price: Decimal`, `at: DateTime` — is cast
on assignment (`"12"` → `12`); a value that does not cast fails validation.
Declare every non-text field a form edits: untyped, it stores the text it was sent.
Values given to `where(...)` are not cast.

## Concerns (shared mixins)

Reusable behavior that more than one model should share goes in
`app/models/concerns/<name>.sl` as a `module`, then `include`d on the model.
The folder is created empty by `soli new` so agents have a place and a local
`CLAUDE.md`.

```soli
# app/models/concerns/publishable.sl
module Publishable
  included do
    validates("published_at", { "presence": true })
  end

  class_methods do
    def published
      this.where("published_at != null")
    end
  end

  def publish
    self.published_at = DateTime.utc
  end
end

# app/models/post.sl
class Post < Model
  include Publishable
end
```

Do not `import` the concern — `app/models/**` is already loaded. Full hooks
and limits (`included` / `extended` / `class_methods`, no `prepend`):
`app/models/concerns/CLAUDE.md`.

## Inherited CRUD (don't override)

These come with `< Model`. They use the worker's pre-configured SoliDB
connection.

| Class method                          | What it does                                                          |
|---------------------------------------|-----------------------------------------------------------------------|
| `Model.all`                           | All records as instances.                                              |
| `Model.find(id)`                      | Lookup by id. **Raises `RecordNotFound` on miss → 404 in controllers.**|
| `Model.find_by(field, val)`           | First match, or `nil`.                                                 |
| `Model.first_by(field, val)`          | First match with ordering, or `nil`.                                   |
| `Model.where({...})` / `where("doc.x == @a", {"a": ...})` | Filter (see Querying below).                       |
| `Model.create({...})`                 | Insert with validation. Always returns an instance (see `_errors`).    |
| `Model.find_or_create_by(field, val, defaults?)` | Look up or insert.                                          |
| `Model.upsert(key, data)`             | Insert if absent, else update.                                         |
| `Model.create_many([{...}, ...])`     | Batch insert.                                                          |
| `Model.count`                         | Row count.                                                             |
| `Model.delete_all`                    | Wipe the **whole** collection. Dangerous — for a filtered bulk delete use `Model.where(...).delete_all` (see Querying). |
| `Model.with_deleted` / `Model.only_deleted` | Include / restrict to soft-deleted records.                       |
| `Model.transaction`                   | Open a transaction (returns a Transaction with `get/create/update/delete/commit/rollback`). |
| `Model.paginate({ "page": 1, "per": 20 })` | Returns `{ "records": [...], "pagination": {...} }`.              |

| Instance method                       | What it does                                                          |
|---------------------------------------|-----------------------------------------------------------------------|
| `instance.save([attrs])`              | Insert or update. Returns `true` / `false`.                            |
| `instance.update({...})`              | Apply attrs and save.                                                  |
| `instance.delete`                     | Delete (or soft-delete if the model uses soft-deletes).                |
| `instance.restore`                    | Undo a soft-delete.                                                    |
| `instance.reload`                     | Re-fetch from the DB; refresh all fields.                              |
| `instance.increment("counter", n=1)`  | Atomic `+=`.                                                           |
| `instance.decrement("counter", n=1)`  | Atomic `-=`.                                                           |
| `instance.touch`                      | Bump `_updated_at`.                                                    |
| `instance._errors`                    | Array of `{"field": ..., "message": ...}` after a failed save/create.  |

If you find yourself shadowing one of these with a `static def all ... end` or
similar, **stop** — you're working against the framework. Add a `scope` or a
class-side helper with a different name instead.

## Querying

For the complete query & method surface — every static/instance/QueryBuilder
method, the raw `Solidb` client, SDBQL, transactions, search, and analytics — in
one file, see [`docs/solidb-reference.md`](../../docs/solidb-reference.md).

Three forms, in order of preference:

### 1. Hash form (safe — use this for user input)

```soli
User.where({ "role": params["role"], "active": true })
```

Keys are validated against the model's field set; values are bound as
parameters. Safe to pass `params` values straight in.

### 2. String form with binds (developer-trusted, but parameterized)

```soli
User.where("doc.age >= @min AND doc.role == @role", {
  "min":  params["min_age"],
  "role": params["role"]
})
```

The condition is your code — **never concatenate user input into the string**.
Bind everything that came from outside via `@name` placeholders. Use this when
the hash form isn't expressive enough (range, OR, function calls).

### 3. Raw `@sdbql{ ... }` (when the ORM doesn't fit)

```soli
min_age = 18
users = @sdbql{
  FOR u IN users
  FILTER u.age >= #{min_age}
  SORT u.name ASC
  LIMIT 50
  RETURN u
}
```

`#{expr}` inside the block is **bound as a parameter** (not string-interpolated
as text), so it's safe. Reach for this for joins, subqueries, and anything
hand-tuned. Returns raw documents, not model instances.

### Chaining

`where`, `order`, `limit`, `offset`, `select`/`fields`, `pluck`, `includes`,
`includes_count`, `join` all return a chainable `QueryBuilder`. Terminate the
chain with one of:

| Terminator         | Returns                                                  |
|--------------------|----------------------------------------------------------|
| `.all`             | Array of instances.                                       |
| `.first`           | First instance, or `nil`.                                 |
| `.count`           | Number.                                                   |
| `.exists`          | Boolean.                                                  |
| `.pluck("field")`  | Array of values.                                          |
| `.sum/avg/min/max("field")` | Numeric aggregate.                              |
| `.group_by(field, func, agg_field)` | Array of `{group, result}` hashes.       |
| `.delete_all`      | Bulk hard-delete every row matching the scope (one AQL `REMOVE`). Returns `nil`. |
| `.update_all({...})` | Bulk-patch every row matching the scope with the hash (one AQL `UPDATE`). Returns `nil`. |

```soli
recent = Post
  .where({ "status": "published" })
  .order("created_at", "desc")
  .limit(20)
  .all

total_views = Post.where({ "user_id": user.id }).sum("views")
```

`.delete_all` / `.update_all` are **scoped bulk writes** — they act only on the
rows matching the accumulated `.where(...)` chain, in a single statement (no
N+1 loop). They skip validations and lifecycle callbacks, so reach for them when
you deliberately want a fast bulk mutation:

```soli
# Archive every inactive user — one UPDATE, not a per-row loop
User.where({ "active": false }).update_all({ "archived": true })

# Clear a relation — one REMOVE
post.comments.where({ "spam": true }).delete_all
```

Note the difference from the unscoped `Model.delete_all`, which wipes the whole
collection. There is no unscoped `update_all` — always go through `.where(...)`.

### Coalescing reads (`grouped`)

Every read is one network round-trip. An action that loads three unrelated
things pays for three. Wrap them in `grouped(fn() { ... })` and they are
deferred and combined into a **single** request — one `LET … RETURN […]` that
computes each subquery server-side and returns them together:

```soli
# Three round-trips
@programmes = Programme.visible.limit(6).all
@articles   = Article.published.limit(3).all
@regions    = Region.all

# One round-trip
grouped(fn() {
  @programmes = Programme.visible.limit(6).all
  @articles   = Article.published.limit(3).all
  @regions    = Region.all
})
```

Inside the block each read returns a placeholder; the queries fire together
when the block ends. After the block the variables are ordinary values.

Batched: `all`, `.first`, `.count`, `.exists`, the aggregates, `find`,
`find_by`, `first_by`. **Writes are not** — `create` / `save` / `update` /
`delete` run immediately even inside the block (use `transaction` for atomic
writes).

One rule for the block body: **don't read a deferred result inside the block.**
Doing so forces an auto-flush — correct data, but the extra round-trip you were
trying to avoid. Keep every `if list.length == 0` / `.present?` test *after*
the block, and if the follow-up reads are themselves independent, wrap them in
a second `grouped`:

```soli
grouped(fn() {
  @programmes = Programme.visible.new_builds.limit(6).all
  @articles   = Article.published.limit(3).all
})
# The fallbacks test the results, so they can't live in the block above —
# but they still coalesce with each other.
grouped(fn() {
  @programmes = Programme.visible.limit(6).all if @programmes.length == 0
  @articles   = Article.limit(3).all if @articles.length == 0
})
```

Under interactive `--dev` the reads are deliberately **not** coalesced, so the
dev query log stays readable — a `grouped` block still shows one line per query
there. **`soli test` is the exception**: specs coalesce like production, so a
grouped action reports *one* query, and `assert_query_count` measures the
round-trips production will actually make.

Two tools find reads you should have grouped, because an N+1 check cannot:
`assert_no_n_plus_one` fingerprints by query template, so it only fires on a
*repeated* one, while these reads each run once. The dev bar shows an amber
`N READS · N ROUND-TRIPS` advisory for three or more distinct one-off reads
outside a `grouped` block, and `assert_no_ungrouped_reads(response)` asserts the
same in a spec. Neither can prove the reads are independent — a `find` followed
by a query on its key genuinely needs two round-trips — so treat both as advice,
not a verdict.

## Validations

Pass an options hash to `validates`. All keys are optional; combine freely.

| Option                 | Effect                                                                     |
|------------------------|----------------------------------------------------------------------------|
| `"presence": true`     | Required; rejects `nil`, `""`, missing.                                     |
| `"uniqueness": true`   | Best-effort pre-check + relies on a unique DB index for atomicity.          |
| `"min_length": N`      | String length ≥ N.                                                          |
| `"max_length": N`      | String length ≤ N.                                                          |
| `"format": "regex"`    | String matches the pattern.                                                 |
| `"numericality": true` | Value is a number.                                                          |
| `"min": N` / `"max": N`| Numeric bounds.                                                             |
| `"inclusion": [...]`   | Value is one of the list (alias `"one_of"`). Type-exact: `1` does not match `"1"`. Nil skipped. "is not included in the list". |
| `"type": "int"`        | Value has that type: `"string"`, `"int"`/`"integer"`, `"float"`, `"number"`, `"bool"`/`"boolean"`, `"array"`, `"hash"`. Nil skipped. |
| `"allow_nil": true`    | Skip the whole rule when the value is nil or absent (alias `"allow_null"`). |
| `"on": "create"`       | Run the rule only on `"create"` or only on `"update"`.                      |
| `"if"` / `"unless"`    | `fn(record) { ... }` — the rule runs only when it is truthy / falsy.        |
| `"custom": "method"`   | Calls that instance method on the record — see below.                       |
| `"custom": fn(value, record) {...}` | Same, as a closure.                                            |

An unknown option key, or a value of the wrong type (`"min_length": "3"`),
**raises when the class loads** — a misspelled rule cannot silently check
nothing. Form values arrive as strings: `"12"` fails `numericality` and
`"type": "int"`, so convert them in the controller first.

A `custom` method runs on the record, so `@field` reads work; if it takes a
parameter, it receives the validated field's value. It reports a failure by:

- returning `false` → the field gets "is invalid";
- returning a String → that String is the message;
- pushing `{ "field": ..., "message": ... }` onto `@_errors` — which starts
  as `nil` in there, so write `@_errors = @_errors ?? []` first. This is the
  form for an error on another field, or several errors.

Returning `nil` or `true` passes. A `custom` closure follows the same rules.

```soli
class User < Model
  validates("email",    { "presence": true, "uniqueness": true, "format": "^[^@]+@[^@]+$" })
  validates("age",      { "numericality": true, "min": 0, "max": 150 })
  validates("role",     { "inclusion": ["admin", "member"] })
  validates("tags",     { "type": "array", "allow_nil": true })
  validates("nickname", { "min_length": 2, "allow_nil": true })
  validates("name",     { "custom": "validate_name" })
  validates("slug",     { "custom": fn(value, record) { value.to_s == value.to_s.downcase } })
  validates("plan",     { "custom": "validate_plan" })

  def validate_name
    "is too short" if @name.to_s.length < 2
  end

  def validate_plan
    return if @plan != "pro" || @age.to_s.to_i >= 18

    @_errors = @_errors ?? []
    @_errors.push({ "field": "age", "message": "must be 18 for the pro plan" })
  end
end
```

### Reading `_errors`

`_errors` is an **array of hashes**, not a hash keyed by field:

```soli
@user = User.create(params)
if @user._errors
  @user._errors.each { |err| print("#{err.field}: #{err.message}") }
end
```

On a clean save `_errors` is `nil` (not `[]`). Check `if @user._errors` —
truthiness is correct here.

## Associations

```soli
class Post < Model
  belongs_to("user")              # Post.user_id (FK), post.user (instance)
  has_many("comments")            # user.comments (QueryBuilder)
  has_one("featured_image")       # one-to-one
  has_and_belongs_to_many("tags") # M2M via join collection
end
```

Conventions:

- `belongs_to("user")` adds the `user_id` FK to **this** collection. Instance
  accessor `post.user` lazy-loads on first read.
- `has_many("comments")` adds the FK on the *other* side (comments have
  `user_id`). The accessor returns a `QueryBuilder` — chain on it:
  `user.posts.where({"status": "published"}).count`.
- `has_one` works like `has_many` but returns a single instance.
- All four accept overrides:
  `belongs_to("author", { "class_name": "User", "foreign_key": "author_id" })`.

### Eager loading

Avoid N+1 by pre-loading on the query:

```soli
posts = Post.where({...}).includes("user", "comments").all
# posts[0].user and posts[0].comments are now materialized in memory
```

`includes_count("comments")` adds a `comments_count` integer to each
instance — handy for index pages.

## Scopes

A `scope` is a class-side query alias. The body runs with `this` bound to a
fresh `QueryBuilder`, so `this.where(...)` / `this.order(...)` chain off it.

```soli
class Post < Model
  scope("published", fn() { this.where({ "status": "published" }) })
  scope("by_user",   fn(user_id) { this.where({ "user_id": user_id }) })
end

Post.published.order("created_at", "desc").limit(20).all
Post.by_user(current_user.id).published.count
```

Both `Post.published` and `Post.published()` invoke the scope.

For class-body DSL closures — scopes, validators, callbacks — prefer the
explicit `fn() { this.method(...) }` form over implicit-self alternatives.

## Lifecycle callbacks

Eight hooks, each takes a **method-name string** (not a lambda):

| Hook              | When it fires                                  |
|-------------------|------------------------------------------------|
| `before_create`   | New record, before insert.                     |
| `after_create`    | New record, after insert succeeded.            |
| `before_update`   | Existing record, before save.                  |
| `after_update`    | Existing record, after save succeeded.         |
| `before_save`     | Either insert or update, before persist.       |
| `after_save`      | Either insert or update, after persist.        |
| `before_delete`   | Before `instance.delete`.                       |
| `after_delete`    | After delete succeeded.                         |

```soli
class Post < Model
  before_save("normalize_title")
  after_create("notify_subscribers")

  def normalize_title
    @title = @title.trim
  end

  def notify_subscribers
    # send mail, enqueue job, etc.
  end
end
```

A `before_*` callback that mutates `@_errors` (or returns `false`,
depending on hook) aborts the operation.

## Other class-body helpers

- `attr_accessible(field1, field2, ...)` — whitelist fields for mass-assignment.
  When set, `Model.create(params)` silently drops any key not on the list.
  Pair with controller-side `_permit_params` for defense in depth.
- `uploader("avatar", { ... })` — declare a blob attachment field. See
  **Attachments and uploads** below for the full contract.
- `translate("title", "body")` — declare translatable fields (i18n).

## Attachments and uploads

Declare a blob attachment with `uploader("field", { ... })` in the class body.
The framework wires the validation, storage (SoliDB blob collection), and
URL/HTTP plumbing for you — controllers don't need to touch the blob store.

```soli
class Contact < Model
  uploader("photo", {
    "multiple":      false,
    "content_types": ["image/jpeg", "image/png", "image/webp"],
    "max_size":      2_000_000,        # bytes — rejects above this
    "collection":    "contact_photos"   # optional; defaults to "contact_photos"
  })

  uploader("attachments", {             # multi-file field
    "multiple":      true,
    "content_types": ["application/pdf", "image/png"],
    "max_size":      5_000_000
  })
end
```

| Option          | Meaning                                                                          |
|-----------------|----------------------------------------------------------------------------------|
| `multiple`      | `false` (default) → one blob per record. `true` → array of blob ids.              |
| `content_types` | Allow-list of MIME types. Anything else is rejected before storage.               |
| `max_size`      | Hard cap in bytes. Above this → `_errors` populated, no blob stored.              |
| `collection`    | SoliDB blob collection name. Defaults to `<class_snake>_<field>s` (`contact_photos`). |
| `format`        | Convert image uploads to `"jpeg"` / `"png"` / `"webp"` **before storage**. Non-images pass through untouched. |
| `quality`       | Encoder quality (1–100) for lossy formats (`jpeg`, `webp`). Defaults to `82`.     |
| `max_width` / `max_height` | Downscale the original to fit these pixel bounds before storage (aspect preserved, never upscales). |

Storing photos as smaller files — convert + downscale on the way in:

```soli
uploader("photo", {
  "content_types": ["image/jpeg", "image/png", "image/webp"],
  "max_size":      10_000_000,   # accept up to 10 MB
  "format":        "webp",       # …but store a lossy WebP
  "quality":       80,
  "max_width":     1600,
  "max_height":    1600
})
```

The uploader adds a `<field>_blob_id` column (single) or `<field>_blob_ids`
array (multiple) to the document. You don't read those directly — use the
auto-generated instance methods below.

### Auto-generated instance methods

`uploader("photo", ...)` adds three methods on every instance:

| Method                        | What it does                                                                |
|-------------------------------|------------------------------------------------------------------------------|
| `contact.attach_photo(file)`  | Validate + store the file, update the `<field>_blob_id(s)` column.            |
| `contact.detach_photo(id?)`   | Delete the blob and clear the column. `id` is required when `multiple: true`. |
| `contact.photo_url(opts?)`    | Return the public URL for the stored blob (or `nil` if none stored).          |

`file` is the hash returned by `find_uploaded_file(req, "photo")` in a
controller (see **Controllers — Handling file uploads**). On a failed attach,
`contact._errors` is populated and `attach_photo` returns `false` — the same
error-rendering flow used by `Model.create` validation failures.

```soli
def create
  @contact = Contact.create(@_permit_params(params))
  return render("contacts/new") if @contact._errors

  photo = find_uploaded_file(params, "photo")
  if !photo.nil? && !@contact.attach_photo(photo)
    return render("contacts/new")    # attach failed → _errors set
  end

  redirect(contact_path(@contact))
end
```

### Wiring the upload routes

Add `uploads("contacts", "photo")` to `config/routes.sl`. That single call
registers a GET / POST / DELETE family (plus `:blob_id`-scoped variants for
multi-file fields) backed by the framework's built-in `AttachmentsController`:

```soli
# config/routes.sl
resources("contacts")
uploads("contacts", "photo")        # for the photo field
uploads("contacts", "attachments")  # for the multi-file field
```

The first argument is the model's **collection** name — the segment the
`<field>_url` methods build: `Contact` → `contacts`, `GiftCardTemplate` →
`gift_card_templates` (so `uploads("gift_card_templates", "logo")`).

| Route                                                | Purpose                          |
|------------------------------------------------------|----------------------------------|
| `GET    /contacts/:id/photo`                          | Stream the blob (with transforms).|
| `POST   /contacts/:id/photo`                          | Upload a file (multipart).        |
| `DELETE /contacts/:id/photo`                          | Detach (single) or the named blob.|
| `GET    /contacts/:id/attachments/:blob_id`           | Stream one entry from a multi field. |
| `DELETE /contacts/:id/attachments/:blob_id`           | Remove that one entry.            |

The default routes target the framework's `AttachmentsController` — override
by defining your own `class AttachmentsController < Controller` if you need
auth checks, signed URLs, etc. Soli's loader processes app controllers after
the framework prelude, so a same-named class shadows the default cleanly.

### Cleanup on delete

`detach_all_uploads(record)` is available for `before_delete` hooks if you
need to wipe attached blobs alongside the record. Without it, a deleted
record leaves orphan blobs in the collection.

```soli
class Contact < Model
  uploader("photo", { ... })
  before_delete("cleanup_uploads")

  def cleanup_uploads
    detach_all_uploads(this)
  end
end
```

## Inspecting AQL queries (`--dev`)

`dev_queries()` returns the AQL stack issued for the current request when the
server runs with `--dev`. Each entry is `{ "query": String, "bind_vars":
Hash | nil, "duration_ms": Float }`. Useful for building a debug bar or
spotting N+1s.

```erb
<% if dev_queries().length > 0 %>
  <div class="dev-bar">
    <% for q in dev_queries() %>
      <pre><%= q.query %> (<%= q.duration_ms %>ms)</pre>
    <% end %>
  </div>
<% end %>
```

In production, `dev_queries()` returns `[]` (so the `length() > 0` guard
collapses to nothing) with zero overhead.

## Do / Don't

| Do                                                            | Don't                                                              |
|---------------------------------------------------------------|--------------------------------------------------------------------|
| Put validation rules on the model                             | Validate in the controller                                          |
| Push business rules into model methods                        | Spread "what happens when X is created" across controllers          |
| Use `where({...})` (hash form) for user input                 | Concatenate strings: `where("role = " + params["role"])`            |
| Use `#{expr}` bound interpolation in `@sdbql{...}`            | Use `\(expr)` — that's a docs typo; the lexer rejects it            |
| Use `find_by` / `first_by` when nil-on-miss is correct        | Wrap `find` in try/catch to convert raise → nil                     |
| Chain `.where.order.limit.all` for readability                | Build SDBQL strings in the controller                               |
| Use `includes(...)` to dodge N+1                               | Call `post.user` inside a `for post in posts` loop without eager load |
| Wrap an action's unrelated reads in `grouped(fn() { ... })`    | Pay one round-trip per read when they could ship as one query       |
| Bound the result in the query — `.limit(n).all`                | `Model.all.slice(0, n)` — that loads the whole collection to keep n  |
| Use callbacks for cross-cutting concerns (timestamps, slugs)  | Use callbacks for anything you'd want to disable in a test          |
| Declare `attr_accessible` on the model                        | Trust the controller to filter every caller                         |

## Spec location

Model specs live in `tests/<name>_model_spec.sl`. Example:

```soli
describe("Post") do
  test("rejects empty title") do
    @post = Post.new({ "title": "", "body": "x" })
    @post.save
    assert(@post._errors)
    assert_eq(@post._errors[0].field, "title")
  end

  test("normalize_title trims whitespace before save") do
    @post = Post.create({ "title": "  hello  ", "body": "x" })
    assert_eq(@post.title, "hello")
  end
end
```

Hit the real DB in model specs — that's where the validation and constraint
behavior actually lives. Don't mock the database.

## Before you're done

```bash
soli fmt app/models/post.sl
soli lint app/models/post.sl
soli test tests/post_spec.sl
```

`soli fmt` first: it fixes layout in place, so lint's remaining output is the
part that needs a decision from you. It also inserts the blank line after an
early `return` — validation methods are full of them.
