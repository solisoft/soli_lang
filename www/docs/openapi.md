# OpenAPI & API Reference

Soli describes your app as an [OpenAPI 3](https://spec.openapis.org/oas/v3.1.0)
document, built from its routes, and serves a browsable API reference over it.
Add a route and it is in the spec; add a doc comment above the action and it is
described — parameters, request body, responses.

| URL | What it serves |
|-----|----------------|
| `GET /openapi.json` | The OpenAPI 3.1.0 document, generated from the route table |
| `GET /openapi` | The built-in Soli API reference over that document |
| `GET /openapi/<name>.json`, `GET /openapi/<name>` | One [document](#several-documents) the routes declare, and its reference |

## Quick start

```bash
soli serve . --dev
# then open http://localhost:<port>/openapi
```

Under `--dev` both endpoints are on by default, and the dev bar's **tools**
panel links the reference ("api").

## Turning it on and off

| Situation | Result |
|-----------|--------|
| `soli serve . --dev` | on |
| `SOLI_OPENAPI=0 soli serve . --dev` | off (404) |
| `soli serve` (production) | off (404) |
| `SOLI_OPENAPI=1 soli serve` | on, in every environment |

`SOLI_OPENAPI` wins when it is set: `1` or `true` turns the endpoints on,
anything else turns them off. Without it, `--dev` decides. `SOLI_OPENAPI_TITLE`
sets the document title (default `Soli API`).

A [document](#several-documents) declared with `"public": true` is the
exception: it is served everywhere, including production without
`SOLI_OPENAPI`.

## Several documents

One spec for the whole route table mixes things that have different readers: the
public API, the back-office API, the HTML pages, the health check. Declare a
document per API in `config/routes.sl` instead. `openapi(name, options, -> { … })`
puts every route declared inside the block in that document:

```soli
# config/routes.sl
openapi("v1", {"title": "API v1", "version": "1.0", "public": true}, -> {
  namespace("api/v1", -> {
    get("/posts", "api/v1/posts#index")
    get("/posts/:id", "api/v1/posts#show")
    post("/posts", "api/v1/posts#create")
  })
})

openapi("admin", {"title": "Admin API"}, -> {
  namespace("admin", -> {
    get("/merchants", "admin/merchants#index")
  })
})

get("/", "home#index")      # in no document
get("/about", "home#about")
```

| URL | What it serves |
|-----|----------------|
| `/openapi/v1.json`, `/openapi/admin.json` | each document: its routes only, its title, version and description |
| `/openapi/v1`, `/openapi/admin` | a reference over one document |
| `/openapi` | one reference over every document that may be served, with a selector to switch between them |
| `/openapi.json` | every document's routes together |

Once an app declares a document, **routes outside every document are left out** of
all of them, `/openapi.json` included: `/` and `/about` above appear nowhere. An app
that declares none keeps the single spec of every route.

| Option | Default | |
|--------|---------|---|
| `"title"` | the name | `info.title` |
| `"version"` | `"1.0.0"` | `info.version` |
| `"description"` | none | `info.description`, shown at the top of the reference |
| `"public"` | `false` | served in production without `SOLI_OPENAPI` |
| `"servers"` | none | the top-level `servers` array: the base URLs advertised to clients |

`"servers"` takes a URL, a list of URLs, or a list of
`{"url": …, "description": …}` hashes, and is written as
`[{"url": …, "description": …}]`. A blank URL is skipped; without the option the
document has no `servers` key, and clients fall back to the host that served it.
`/openapi.json` takes the servers of the first document that declares some.

```soli
openapi("v1", {"public": true, "servers": "https://api.example.com"}, -> { … })
openapi("v1", {"servers": ["https://api.example.com", "https://staging.example.com"]}, -> { … })
openapi("v1", {"servers": [{"url": "https://api.example.com", "description": "Production"}]}, -> { … })
```

`openapi("v1", -> { … })` takes no options. The block holds anything a routes file
does (`namespace`, `resources`, `middleware`, plain `get`/`post`), and
`@hidden` still drops one action. The name is a URL segment: letters, digits, `-`
and `_`. An unknown option, or an `openapi` block inside another, stops the routes
file with an error naming it.

**What `public` serves.** In production, with `SOLI_OPENAPI` unset, `/openapi/v1.json`
and `/openapi/v1` answer for the public `v1`, `/openapi` offers `v1` alone, and the
admin document and `/openapi.json` are `404`. Under `--dev`, or with
`SOLI_OPENAPI=1`, everything is served. The endpoints are answered before your
middleware (see [In production](#in-production)), so a public document is readable
by anyone who can reach the server: make public what you would publish.

## What the spec contains

Every route in `config/routes.sl` becomes an operation. Without a doc comment
([Documenting an action](#documenting-an-action)), this is all it has:

| From the route | In the spec |
|----------------|-------------|
| path `/posts/:id` | path `/posts/{id}` |
| wildcard `/files/*path` | path `/files/{path}` |
| each `:param` / `*param` | a path parameter: `in: path`, `required: true`, `type: string` |
| method (`get`, `post`, `put`, `patch`, `delete`, `head`, `options`) | the operation's method |
| `posts#show` | `summary: posts#show`, `operationId: get_posts_show` |
| the controller (`posts`) | the tag, so the reference groups operations by controller |
| — | one generic response, `200 OK` |

Routes sharing a path collapse into one path item with several methods.
Framework paths (anything starting with `/_`, including `/__soli/*`) and
WebSocket routes are left out.

A scaffolded `posts` resource gives, for `/posts/{id}`:

```json
{
  "openapi": "3.1.0",
  "info": { "title": "Soli API", "version": "1.0.0" },
  "paths": {
    "/posts/{id}": {
      "get": {
        "operationId": "get_posts_show",
        "summary": "posts#show",
        "tags": ["posts"],
        "parameters": [
          { "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }
        ],
        "responses": { "200": { "description": "OK" } }
      },
      "put":    { "operationId": "put_posts_update",    "summary": "posts#update", "...": "..." },
      "delete": { "operationId": "delete_posts_delete", "summary": "posts#delete", "...": "..." }
    }
  }
}
```

## Struct contracts

Use the name of a top-level struct loaded from `app/models` in `@body` or `@response`. Use `Array<Customer>` or `Customer[]` for lists. Each document includes only the referenced schemas and their dependencies under `components.schemas`. A nullable struct uses `anyOf`. Required fields, typed maps and arrays follow `Customer.schema()`. Constraints such as `Int(1..12)` appear as `minimum` and `maximum`: see [Constrained fields](linting.md#constrained-fields).

```soli
# app/models/customer.sl
struct Address
  # @description City of residence
  # @example "Lyon"
  city: String
end

struct Customer
  name: String
  address: Address?
  contacts: Array<Address> = []
end

# app/controllers/customers_controller.sl
class CustomersController < Controller
  # @body Customer
  # @response 201 Customer
  # @response 422 Validation failed
  def create
    # Validate the request and return a customer.
  end

  # @response 200 Array<Customer>
  def index
    render_json([])
  end
end
```

Put `# @description` and `# @example` directly above a field. Examples must be JSON. Source comments are unavailable in protected model bundles, which retain the field types. Documentation tags describe the action. Call `Customer.from_json` in the action to validate incoming data.

Run `soli lint .` at the project root to find unknown contract names. Write multiword prose for descriptions to distinguish them from type names. Standard HTTP status descriptions such as `Created` remain valid. After reviewing the contracts, run `soli quality --baseline` and commit `soli-contracts.json`. Subsequent quality runs check both fields and the types attached to each documented action and status.

With the server running in development mode, save a document and generate a TypeScript fetch client. For CI, commit a reviewed snapshot as `baseline.json` and compare it with a fresh export.

```bash
curl -fsS localhost:5099/openapi.json > current.json
soli openapi --typescript current.json > client.ts
soli openapi --check baseline.json current.json
```

The client exports `Schemas` and `SoliClient`. Call `new SoliClient(baseUrl).get_customers_index()` for the index route. Methods use the operation ID and accept an object with `path`, `query`, `header` and `body` when declared. Non-success responses throw the HTTP Response. The client targets JSON endpoints.

The comparison exits with an error for removed operations or responses, changed operation IDs, parameters, request or response shapes and changes to existing component schemas. It permits new operations and ignores documentation edits. This is a conservative check for Soli documents. Even an optional field added to an existing struct requires review.

In a request spec, pass a parsed document, the HTTP method, the OpenAPI path template (for example `/customers/{id}`) and the HTTP response. The assertion checks the status and JSON body using the schema subset generated by Soli. It fails if the selected response has no JSON schema.

```soli
spec = JSON.parse(File.read("current.json"))
assert_openapi_response(spec, "GET", "/customers", get("/customers"))
```

### Call an external API from Soli

Generate a Soli client from a local OpenAPI 3 JSON document. The generator runs offline. Supply the service base URL and any default headers when constructing the client. The example assumes an operation named `get_customer` with a path parameter named `id`.

```bash
soli openapi --soli current.json > client.sl
```

```soli
import { SoliClient } from "./client"

client = SoliClient.new("https://api.example.com/v1")
customer = client.get_customer({"path": {"id": 42}})
print(customer["name"])
```

Each operation needs a unique `operationId`. For IDs such as `get-customer` that cannot be used as Soli method names, call `client.invoke("get-customer", args)`. The same form works for IDs reserved by the client. Pass `path`, `query`, `header` and `body` in the argument hash. Use `client.prepare(operation_id, args)` to inspect the request without sending it. The prepared headers can contain credentials.

Methods decode successful JSON responses and return `null` for empty responses. HTTP errors raise with the status and operation ID. Use `client.raw(operation_id, args)` to inspect the status, headers and body yourself. Requests use the normal `HTTP.request` network policy.

The Soli generator supports scalar path and header parameters, form-style query parameters, query arrays and JSON request bodies. Arrays use repeated query keys by default and comma-separated values with `explode: false`. It checks required arguments and leaves schema validation to the service. Cookie parameters, multipart uploads and external references are outside this subset.

Both generators and `--check` inherit path-level parameters. An operation overrides the matching name and location. Local JSON pointers can reference path items, parameters, request bodies and responses.

## Documenting an action

Write a comment block directly above the action. It becomes the operation's
documentation **when it contains at least one `@tag` line** — an ordinary comment
(`# GET /posts — lists them`) stays out of the spec.

```soli
class PostsController < Controller
  # List posts.
  # Newest first, 20 per page.
  # @query page Int  Page number, from 1
  # @query q String  Full-text filter
  # @response 200 [{"_key": "42", "title": "Hello", "views": 3}]
  def index
    @posts = Post.all
  end

  # Show one post.
  # @param id String  The post's key
  # @response 200 {"_key": "42", "title": "Hello",
  #                "tags": ["soli", "openapi"]}
  # @response 404 No post with that key
  def show
    @post = Post.find(params["id"])
  end

  # Create a post.
  # @header X-Request-Id String! Idempotency key
  # @body {"title": "Hello", "tags": ["soli"]}
  # @response 201 {"_key": "42", "title": "Hello"}
  # @response 422 Validation failed
  def create
    ...
  end

  # @hidden
  def delete
    ...
  end
end
```

| Line | In the spec |
|------|-------------|
| first text line | `summary` (without one, the summary stays `controller#action`) |
| further text lines | `description` |
| `@param <name> <Type> <text>` | describes the `:name` path parameter — always required |
| `@query <name> <Type> <text>` | a query parameter, optional |
| `@header <name> <Type> <text>` | a header parameter, optional |
| `Type!` (`String!`, `Int!`) | marks a `@query` / `@header` required |
| `@body <JSON>` | the request body: the JSON is the example, its schema is inferred |
| `@body <text>` | a request body described in words |
| `@response <code> <JSON>` | a response with that example and its inferred schema |
| `@response <code> <text>` | a response described in words |
| `@tag <Name>` | the group in the reference, instead of the controller name |
| `@deprecated` | `deprecated: true` |
| `@hidden` | the operation is left out of the spec |

- **Types** — `String`, `Int`, `Float`, `Bool`, `Array`, `Hash`; the type may be
  omitted (`String`).
- **JSON on several lines** — a `#` line that does not start with `@` continues the tag
  above it, as in `show` above.
- **Schemas from examples** — `"views": 3` becomes `integer`, `1.5` `number`,
  `"x"` `string`, `true` `boolean`; arrays take their first item's schema; objects
  nest.
- **Responses** — once an action declares one, its `@response` lines replace the
  default `200 OK`; a code without text is described by its standard reason
  (`201` → `Created`).
- Docs are read when the app boots and again on every `--dev` reload, so an edited
  comment shows up on the next request to `/openapi.json`. `soli build --protect`
  bundles keep them.

### The request body from `permit()`

An action with no `@body` gets its request body from its `permit(...)` whitelist —
in the action itself or in the `_permit_params` helper it calls, which is what
`soli generate scaffold` writes:

```soli
def create
  @post = Post.create(permit(params, {"title": true, "tags": [], "author": {"name": true}}))
  ...
end
```

gives a JSON body with `title`, `tags` (an array) and `author` (an object
with `name`). A value gets the type the controller's model declares for the field
([typed fields](models.md#typed-fields): `published: Bool` gives `boolean`), and is any
value otherwise. This applies to `POST`, `PUT` and `PATCH` routes, with or without a doc
block — so a scaffolded resource documents its create and update bodies with no
comment at all. A `@body` line wins over the whitelist.

### Checking doc comments

`soli lint` reports mistakes in a controller's doc comments under the
`docs/openapi` rule: an unknown tag (`@returns`), a `@response` without a status
code, a `@param` without a name, and a `@body` / `@response` that starts like JSON
but does not parse. The spec itself never fails on them — the bad part is dropped or
used as text — which is why the lint rule exists.

```text
app/controllers/posts_controller.sl:61:1 - [docs/openapi] unknown doc tag `@hiden` (known: @param, @query, @header, @body, @response, @tag, @deprecated, @hidden)
```

## Browsing it

Open /openapi while the app is running. Soli serves the entire reference, including its styles and scripts, without a CDN. Select a document, press / to search by method, path, controller or summary, and press Enter to open the first match. Use Link to bookmark an endpoint. Expand Fields to explore nested and recursive schemas.

Try request sends real requests using your current session. Enter path, query and header parameters, edit the sample JSON and optionally set a bearer token. Only same-origin servers are selectable. Other declared server URLs appear in API details. The console asks for confirmation before sending POST, PUT, PATCH or DELETE. Cancel stops waiting for a response and cannot undo a server update.

Copy cURL masks the bearer token and custom headers. Review the URL and body for sensitive data before sharing. The JSON link opens the original document.

Any OpenAPI viewer can load the same URL — Swagger UI, Redoc, or your API
client's import.

## Using the spec

**TypeScript types for a frontend:**

```bash
npx openapi-typescript http://localhost:<port>/openapi.json -o src/api.d.ts
```

This produces a `paths` interface with one entry per route and the path
parameters typed.

**An API client** (Postman, Insomnia, Bruno, Hoppscotch): import from the URL
`http://localhost:<port>/openapi.json`. Clients that group by tag show one
group per controller.

**A route-change check in CI:** commit a snapshot and diff it, so a pull request
shows the routes it adds or removes:

```bash
SOLI_OPENAPI=1 soli serve . --port 5099 --strict-port &
sleep 2
curl -s localhost:5099/openapi.json > openapi.json
git diff --exit-code openapi.json
```

## In production

Once `SOLI_OPENAPI=1` is set, the endpoints answer in every environment, like
`/_metrics`. They are answered **before the application runs** — before
middleware, sessions and controllers — so a `before_action` or an
authentication middleware does **not** protect them. Anyone who can reach the
server can read the full route table.

Keep them off in production (the default), or put them behind your reverse
proxy's access rules if you need the reference there. To publish one API's
reference and keep the rest private, declare it as a `"public": true`
[document](#several-documents) instead of turning everything on.

## Limits

- The spec knows what the doc comments and `permit()` say, nothing more: an
  undocumented action has path parameters, a `controller#action` summary and a
  generic `200`.
- Example and whitelist inference supplies types. Use structs for required fields and closed objects.
- Path parameters without a `@param` line are `string`s.
- Without documents, HTML routes (`/posts/new`, `/posts/{id}/edit`) are listed
  alongside JSON ones — declare your APIs as [documents](#several-documents), or
  hide single actions with `@hidden`.

## See also

- [Routing](routing.md) — the routes the spec is built from
- [Configuration](configuration.md) — `SOLI_OPENAPI`, `SOLI_OPENAPI_TITLE`
- [Debugging](debugging.md) — the dev bar and its tools panel
