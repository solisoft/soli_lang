# Scaffold Generator

SoliLang includes a scaffold generator that quickly creates a complete MVC resource including models, controllers, views, tests, and migrations.

## Native / mobile generators

| Command | Creates |
|---------|---------|
| `soli generate devices` | Device model, `POST /devices`, prune helpers — [docs](/docs/native/devices) |
| `soli generate client <platform>` | WebView shells (android, ios, linux, macos, windows; `--fcm` for Android); build and distribute them with `soli mobile build` / `publish` — [docs](/docs/native/clients) |
| `soli generate app_links` | Well-known deep-link proof routes — [docs](/docs/native/deep-links) |
| `soli generate offline` | Outbox sync push/pull + `soli_outbox.js` — [docs](/docs/native/offline) |

## Authentication generators

| Command | Creates |
|---------|---------|
| `soli generate auth` | User model, sign-in/sign-up/reset/confirmation flows, policies — [docs](/docs/security/authorization) |
| `soli generate auth --passkeys` | The same plus passkey (WebAuthn) registration and sign-in; on an app that already has auth, only the passkey files — [docs](/docs/security/authentication#passkeys) |
| `soli generate auth --two-factor` | The same plus an authenticator-app second factor (TOTP, backup codes); on an app that already has auth, only the two-factor files — [docs](/docs/security/authentication#two-factor) |
| `soli generate auth --magic-link` | Sign-in by a link sent by email: one use, fifteen minutes, only in the browser that asked — [docs](/docs/security/authentication#magic-link) |
| `soli generate auth --api-tokens` | Personal access tokens (`Authorization: Bearer`), with scopes and expiry — [docs](/docs/security/authentication#api-tokens) |
| `soli generate auth --impersonation` | An administrator acts as a user, under a banner, logged — [docs](/docs/security/authentication#impersonation) |
| `soli generate saml` | SAML 2.0 single sign-on with an identity provider (Okta, Entra ID…) — [docs](/docs/security/saml) |
| `soli generate scim` | A SCIM 2.0 server: the organisation's directory creates, updates and deactivates users — [docs](/docs/security/scim) |
| `soli generate privacy` | Export and erasure of a user's personal data: a register of the models that hold some, and a page to download or erase — [docs](/docs/security/privacy) |
| `soli generate audit [--chain]` | An audit log: the `Audited` concern and the `Audit` model; `--chain` makes it tamper-evident — [docs](/docs/database/models#audit-log) |
| `soli generate oauth <provider>` | Sign in with Apple, GitHub, Google, GitLab, Discord, LinkedIn or Microsoft, and a connected-accounts page — [docs](/docs/security/oauth-client) |
| `soli generate oidc_provider` | An OpenID Connect provider — [docs](/docs/security/oidc-provider) |

Also: `mailer`, `component`, and `soli desktop build` for local desktop products.

## Basic Usage

Pass the resource name, singular or plural (`post` and `posts` give the same
result): the model is singular (`Post`), and the collection, controller, view
directory and routes are plural (`posts`).

```bash
soli generate scaffold <singular-name>
```

Example:

```bash
soli generate scaffold post
```

This creates:
- Model: `app/models/post_model.sl` (`class Post < Model`)
- Controller: `app/controllers/posts_controller.sl` (`class PostsController`)
- Views: `app/views/posts/` (index, show, new, edit, `_form` partial)
- Spec: `tests/controllers/posts_controller_spec.sl` (controller E2E only — no model test file)
- Migration: `db/migrations/<YYYYmmddHHMMSS>_create_posts.sl`
- Routes: CRUD paths appended to `config/routes.sl`

## Generate with Fields

Specify fields with `name:type` syntax:

```bash
soli generate scaffold post title:string body:text author:string
```

### Supported Field Types

| Type | Description |
|------|-------------|
| `string` | Short text field |
| `text` | Long text field |
| `email` | Email address (creates unique index) |
| `password` | Password field (creates unique index). Typed blind in the form and **not displayed** by the generated index and show pages; stored as typed — for sign-in use `soli generate auth`, for another secret `encrypts` it |
| `integer` | Whole number |
| `float` | Number with a fraction |
| `decimal` | Exact decimal number (amounts) |
| `boolean` | True/false value, `false` by default |
| `date` | Date field |
| `datetime` | Date and time field |
| `url` | URL field |

### Automatic Validations

Fields with types `string`, `text`, `email`, `password`, and `url` automatically get `presence: true` validation.

## Generated Files

### Model

The model includes:
- [Typed fields](models.md#typed-fields), which cast what a form sends
- Auto-generated validations for string-based fields
- Before save callback hooks

```soli
# Post model - auto-generated scaffold
# Collection: posts

class Post < Model
  # Fields — assigning one casts it to its type ("true" → true); a value that
  # does not cast fails validation
  title: String
  body: String

  # Validations
  validates("title", { "presence": true })
  validates("body", { "presence": true })

  # Callbacks — name a method defined below, e.g.
  #   before_save("normalize")
  #   def normalize
  #     @title = @title.trim unless @title.blank?
  #   end
end
```

### Controller

Standard CRUD actions (abbreviated — generated code also has `new` / `edit`
and a `permit()`-based `_permit_params`):

```soli
class PostsController < Controller
  static {
    this.layout = "application"
  }

  # @fields reach the view and layout; posts/<action> renders by itself
  def index
    page = Post.paginate({"page": params["page"], "per": 25})
    @posts = page["records"]
    @pagination = page["pagination"]
    @title = "PostsController"
  end

  def show
    @post = Post.find(params["id"])
    @title = "View Post"
  end

  def create
    @post = Post.create(this._permit_params(params))
    if @post._errors
      @title = "New Post"
      return render("new", {}, { "status": 422 })
    end

    redirect("/posts")
  end

  def _permit_params(params)
    return permit(params, {
      "title": true,
      "body": true
    })
  end
end
```

| Action | Method | Path | Description |
|--------|--------|------|-------------|
| index | GET | /posts | List the records, 25 a page (`?page=2`) |
| show | GET | /posts/:id | Show single record |
| new | GET | /posts/new | Show create form |
| create | POST | /posts | Create new record |
| edit | GET | /posts/:id/edit | Show edit form |
| update | PUT, PATCH | /posts/:id | Update record |
| delete | DELETE | /posts/:id | Delete record |

### Views

Located in `app/views/<resource>/`:

| File | Purpose |
|------|---------|
| `index.html.slv` | Table of one page of records, with its page links |
| `show.html.slv` | Detail view of single record |
| `new.html.slv` | Create form |
| `edit.html.slv` | Edit form |
| `_form.html.slv` | Shared partial used by new/edit |

### Tests

Scaffold writes **one** controller E2E spec at
`tests/controllers/<name>_controller_spec.sl`. It covers index / new / show /
edit status codes, create, update and delete, and passes on a fresh app: it
creates the records it reads from a sample value for each scaffolded field, and
checks the 422 on a blank form when a field is validated. It also submits the
form as a browser does — every value as text, the boxes unchecked — and checks
that the record holds each field's own type. There is no separate
model test file — add `tests/<name>_model_spec.sl` (or similar) yourself if you
want model-level coverage.

### Migration

Migrations create the collection and indexes (email/password fields get a
unique index automatically):

```soli
def up(db)
  db.create_collection("posts")
  # No indexes defined  # unless an email/password field was passed
end

def down(db)
  db.drop_collection("posts")
end
```

## Generating in a Project

Generate scaffolds in your project directory:

```bash
cd my_project
soli generate scaffold post title:string content:text author:string
```

## Field Input Types

The generated form automatically uses appropriate HTML input types:

| Field Type | HTML Input |
|------------|------------|
| string | text |
| text | textarea |
| email | email |
| password | password |
| integer | number |
| float | number |
| boolean | checkbox |
| date | date |
| datetime | datetime-local |

## Next Steps

After generating a scaffold:

1. Review and customize the model validations
2. Modify the controller logic as needed
3. Style the views to match your application
4. Run migrations with `soli db:migrate up`
5. Populate sample data in `db/seeds.sl` and run `soli db:seed`
6. Start the server and test the CRUD operations
