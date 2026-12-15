//! OpenAPI 3 generator.
//!
//! `GET /openapi.json` returns a spec built from the app's registered routes;
//! `GET /openapi` serves a Scalar API-reference UI over it. Both are on under
//! `--dev` and off otherwise, so a production route table isn't exposed unless
//! the app opts in with `SOLI_OPENAPI=1` — then they're available in
//! production too, like `/_metrics`. An explicit `SOLI_OPENAPI=0` turns them
//! off in dev as well.
//!
//! Structure comes from the routes: every route becomes a path + method with
//! its handler as the operationId, path params (`:id`) as required string
//! parameters, and a generic `200`. Doc comments on the action (see
//! `controller::api_docs`) add a summary, description, typed path/query/header
//! parameters, a request body, responses, a tag, `deprecated` or `hidden`; a
//! `permit(params, {…})` whitelist describes the body when no `@body` does.
//!
//! Documents: `openapi("v1", {"title": …}, -> …)` in `config/routes.sl`
//! declares one, holding the routes registered inside the block, served at
//! `/openapi/v1.json` and `/openapi/v1`. Once an app declares any, routes
//! outside every document are left out, `/openapi.json` merges the
//! documents, and `/openapi` offers them in one reference. A document with
//! `"public": true` is served even where the endpoints are off.

pub mod contracts;
pub mod validation;
use std::sync::OnceLock;

use crate::interpreter::builtins::controller::api_docs::{
    openapi_type, schema_from_example, ActionDoc, DocParam, DocPayload,
};
use crate::interpreter::builtins::server::{get_routes, OpenApiDoc, Route};

/// Whether the OpenAPI endpoints are enabled: `SOLI_OPENAPI` when it is set
/// (`1`/`true` on, anything else off), otherwise whether the server runs with
/// `--dev`. The variable is read once, process-wide — mirrors
/// `metrics_enabled()`; dev mode is a process-global set at startup.
pub fn openapi_enabled() -> bool {
    static EXPLICIT: OnceLock<Option<bool>> = OnceLock::new();
    let explicit = *EXPLICIT.get_or_init(|| {
        crate::platform::env::var("SOLI_OPENAPI")
            .ok()
            .map(|v| parse_flag(&v))
    });
    resolve_enabled(
        explicit,
        crate::interpreter::builtins::template::is_dev_mode(),
    )
}

fn parse_flag(value: &str) -> bool {
    value == "1" || value.eq_ignore_ascii_case("true")
}

/// An explicit `SOLI_OPENAPI` wins; without one, dev mode decides.
fn resolve_enabled(explicit: Option<bool>, dev_mode: bool) -> bool {
    explicit.unwrap_or(dev_mode)
}

/// The spec title (`SOLI_OPENAPI_TITLE`, default `"Soli API"`).
fn spec_title() -> String {
    crate::platform::env::var("SOLI_OPENAPI_TITLE").unwrap_or_else(|_| "Soli API".to_string())
}

/// Convert a Soli path pattern (`/posts/:id`, `/files/*path`) to an OpenAPI
/// path (`/posts/{id}`, `/files/{path}`) plus the extracted parameter names.
fn openapi_path(pattern: &str) -> (String, Vec<String>) {
    let mut params = Vec::new();
    let mut out = String::new();
    for seg in pattern.split('/') {
        if seg.is_empty() {
            continue;
        }
        out.push('/');
        if let Some((head, ext)) = crate::interpreter::builtins::server::split_format_segment(seg) {
            // `photo.:fmt` → `photo.{fmt}`, `:id.:fmt` → `{id}.{fmt}`.
            match head.strip_prefix(':') {
                Some(name) => {
                    out.push_str(&format!("{{{}}}", name));
                    params.push(name.to_string());
                }
                None => out.push_str(head),
            }
            out.push_str(&format!(".{{{}}}", ext));
            params.push(ext.to_string());
        } else if let Some(name) = seg.strip_prefix(':').or_else(|| seg.strip_prefix('*')) {
            out.push('{');
            out.push_str(name);
            out.push('}');
            params.push(name.to_string());
        } else {
            out.push_str(seg);
        }
    }
    if out.is_empty() {
        out.push('/');
    }
    (out, params)
}

/// A stable, unique operationId for a route.
fn operation_id(method: &str, handler: &str) -> String {
    let sanitized: String = handler
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("{}_{}", method.to_lowercase(), sanitized)
}

/// The documents `config/routes.sl` declares with `openapi(...)`, in the
/// order their first route was registered.
pub fn documents() -> Vec<std::sync::Arc<OpenApiDoc>> {
    documents_of(&get_routes())
}

fn documents_of(routes: &[Route]) -> Vec<std::sync::Arc<OpenApiDoc>> {
    let mut docs: Vec<std::sync::Arc<OpenApiDoc>> = Vec::new();
    for doc in routes.iter().filter_map(|r| r.openapi.as_ref()) {
        if !docs.iter().any(|d| d.name == doc.name) {
            docs.push(doc.clone());
        }
    }
    docs
}

/// Whether `doc` may be served: everything is where the endpoints are on
/// (`--dev`, `SOLI_OPENAPI=1`); elsewhere only a `"public": true` document.
pub fn document_visible(doc: &OpenApiDoc) -> bool {
    doc.public || openapi_enabled()
}

/// Build the OpenAPI 3 document from the registered app routes: every route
/// when the app declares no `openapi(...)` document, otherwise the routes of
/// every document together. Internal (`/_*`, `/__*`) paths and non-HTTP
/// verbs (WebSocket) are skipped; routes sharing a path collapse into one
/// path item with multiple methods.
pub fn generate_spec() -> serde_json::Value {
    let routes = get_routes();
    let documented = routes.iter().any(|r| r.openapi.is_some());
    let selected: Vec<&Route> = routes
        .iter()
        .filter(|r| !documented || r.openapi.is_some())
        .collect();
    let mut spec = build_spec(&selected, &spec_title(), "1.0.0", None);
    // The merged spec takes the servers of the first document that has some.
    if let Some(doc) = documents_of(&routes)
        .into_iter()
        .find(|d| !d.servers.is_empty())
    {
        set_servers(&mut spec, &doc.servers);
    }
    spec
}

/// The OpenAPI document named `name` (`openapi("v1", …)` in the routes), or
/// `None` when the app declares no such document.
pub fn generate_document(name: &str) -> Option<serde_json::Value> {
    let routes = get_routes();
    let doc = documents_of(&routes).into_iter().find(|d| d.name == name)?;
    let selected: Vec<&Route> = routes
        .iter()
        .filter(|r| r.openapi.as_ref().is_some_and(|d| d.name == name))
        .collect();
    let mut spec = build_spec(
        &selected,
        &doc.title,
        &doc.version,
        doc.description.as_deref(),
    );
    set_servers(&mut spec, &doc.servers);
    Some(spec)
}

/// The top-level `servers` array. Nothing is
/// written when the document declares no server.
fn set_servers(
    spec: &mut serde_json::Value,
    servers: &[crate::interpreter::builtins::server::OpenApiServer],
) {
    if servers.is_empty() {
        return;
    }
    let list: Vec<serde_json::Value> = servers
        .iter()
        .map(|s| {
            let mut entry = serde_json::json!({ "url": s.url });
            if let Some(description) = &s.description {
                entry["description"] = serde_json::json!(description);
            }
            entry
        })
        .collect();
    spec["servers"] = serde_json::Value::Array(list);
}

fn build_spec(
    routes: &[&Route],
    title: &str,
    version: &str,
    description: Option<&str>,
) -> serde_json::Value {
    use serde_json::{json, Map, Value};

    const HTTP_METHODS: [&str; 7] = ["get", "post", "put", "patch", "delete", "head", "options"];

    let mut paths: Map<String, Value> = Map::new();
    let mut operation_ids = std::collections::HashSet::new();
    for route in routes {
        if route.path_pattern.starts_with("/_") {
            continue; // framework/internal (also covers /__*)
        }
        let method = route.method.to_lowercase();
        if !HTTP_METHODS.contains(&method.as_str()) {
            continue; // e.g. WS
        }
        let (opath, params) = openapi_path(&route.path_pattern);
        let doc = action_doc(&route.handler_name);
        if doc.as_ref().is_some_and(|d| d.hidden) {
            continue;
        }
        let mut op = build_operation(&method, &route.handler_name, &params, doc.as_ref());
        // Several paths can use the same action. Clients still need distinct methods.
        if let Some(id) = op["operationId"].as_str() {
            let mut candidate = id.to_owned();
            let mut suffix = 2;
            while !operation_ids.insert(candidate.clone()) {
                candidate = format!("{id}_{suffix}");
                suffix += 1;
            }
            op.insert("operationId".into(), json!(candidate));
        }

        let entry = paths.entry(opath).or_insert_with(|| json!({}));
        if let Value::Object(m) = entry {
            m.insert(method, Value::Object(op));
        }
    }

    let mut info = json!({ "title": title, "version": version });
    if let Some(description) = description {
        info["description"] = json!(description);
    }
    let mut spec = json!({
        "openapi": "3.1.0",
        "info": info,
        "paths": Value::Object(paths),
    });
    contracts::attach(&mut spec);
    spec
}

/// The doc comments of the action behind `handler` (`posts#show`,
/// `admin/categories#index`), from the controller registry.
fn action_doc(handler: &str) -> Option<ActionDoc> {
    let (controller, action) = handler.split_once('#')?;
    crate::interpreter::builtins::controller::registry::CONTROLLER_REGISTRY
        .read(|registry| registry.get(controller)?.docs.get(action).cloned())
}

/// One operation: the route's structure, plus what its doc comments add.
fn build_operation(
    method: &str,
    handler: &str,
    path_params: &[String],
    doc: Option<&ActionDoc>,
) -> serde_json::Map<String, serde_json::Value> {
    use serde_json::{json, Map, Value};

    let mut op = Map::new();
    op.insert("operationId".into(), json!(operation_id(method, handler)));
    let summary = doc.and_then(|d| d.summary.clone());
    op.insert(
        "summary".into(),
        json!(summary.unwrap_or_else(|| handler.to_string())),
    );
    if let Some(description) = doc.and_then(|d| d.description.clone()) {
        op.insert("description".into(), json!(description));
    }
    let tag = doc.and_then(|d| d.tag.clone()).or_else(|| {
        handler
            .split('#')
            .next()
            .filter(|t| !t.is_empty())
            .map(String::from)
    });
    if let Some(tag) = tag {
        op.insert("tags".into(), json!([tag]));
    }
    if doc.is_some_and(|d| d.deprecated) {
        op.insert("deprecated".into(), json!(true));
    }

    let param = |p: &DocParam, location: &str, required: bool| {
        let mut v = json!({
            "name": p.name,
            "in": location,
            "required": required,
            "schema": { "type": openapi_type(&p.kind) }
        });
        if let Some(description) = &p.description {
            v["description"] = json!(description);
        }
        v
    };
    let mut parameters: Vec<Value> = path_params
        .iter()
        .map(
            |name| match doc.and_then(|d| d.params.iter().find(|p| &p.name == name)) {
                Some(p) => param(p, "path", true),
                None => json!({
                    "name": name,
                    "in": "path",
                    "required": true,
                    "schema": { "type": "string" }
                }),
            },
        )
        .collect();
    if let Some(d) = doc {
        parameters.extend(d.query.iter().map(|p| param(p, "query", p.required)));
        parameters.extend(d.headers.iter().map(|p| param(p, "header", p.required)));
    }
    if !parameters.is_empty() {
        op.insert("parameters".into(), json!(parameters));
    }

    if matches!(method, "post" | "put" | "patch") {
        if let Some(body) = doc.and_then(|doc| request_body(handler, doc)) {
            op.insert("requestBody".into(), body);
        }
    }

    let mut responses = Map::new();
    for r in doc.map(|d| d.responses.as_slice()).unwrap_or_default() {
        responses.insert(r.code.clone(), response(&r.code, &r.payload));
    }
    if responses.is_empty() {
        responses.insert("200".into(), json!({ "description": "OK" }));
    }
    op.insert("responses".into(), Value::Object(responses));
    op
}

/// The `permit(...)` shape with the types its model declares: `permit` says
/// which fields an action takes (`true`, any scalar), the model's typed fields
/// say what they hold. The model is the controller's, by name
/// (`admin/categories#create` → `Category`).
fn with_model_types(handler: &str, mut schema: serde_json::Value) -> serde_json::Value {
    let Some(resource) = handler
        .split('#')
        .next()
        .and_then(|controller| controller.rsplit('/').next())
    else {
        return schema;
    };
    let model = crate::scaffold::utils::to_pascal_case(
        &crate::interpreter::builtins::model::singularize(resource),
    );
    let Some(types) = crate::interpreter::builtins::model::attributes::types_of(&model) else {
        return schema;
    };
    if let Some(properties) = schema.get_mut("properties").and_then(|p| p.as_object_mut()) {
        for (field, ty) in types.iter() {
            // `{}`: a scalar. A nested or list shape says more than the type.
            if let Some(slot) = properties.get_mut(field) {
                if slot.as_object().is_some_and(|shape| shape.is_empty()) {
                    *slot = ty.json_schema();
                }
            }
        }
    }
    schema
}

/// `@body`, else the `permit(...)` shape.
fn request_body(handler: &str, doc: &ActionDoc) -> Option<serde_json::Value> {
    use serde_json::json;
    if let Some(body) = &doc.body {
        let mut out = json!({ "required": true, "content": { "application/json": {} } });
        if let Some(example) = parse_json(body.example.as_deref()) {
            out["content"]["application/json"] =
                json!({ "schema": schema_from_example(&example), "example": example });
        }
        if let Some(schema) = contracts::payload(body) {
            out["content"]["application/json"]["schema"] = schema;
        } else if let Some(description) = &body.description {
            out["description"] = json!(description);
        }
        return Some(out);
    }
    let schema = with_model_types(handler, parse_json(doc.permit_schema.as_deref())?);
    Some(json!({
        "description": "Fields accepted by the action's permit() whitelist",
        "content": { "application/json": { "schema": schema } }
    }))
}

fn response(code: &str, payload: &DocPayload) -> serde_json::Value {
    use serde_json::json;
    let reason = code
        .parse::<u16>()
        .ok()
        .and_then(|c| hyper::StatusCode::from_u16(c).ok())
        .and_then(|c| c.canonical_reason())
        .unwrap_or("Response");
    let mut out =
        json!({ "description": payload.description.clone().unwrap_or_else(|| reason.to_string()) });
    if let Some(schema) = contracts::payload(payload) {
        return json!({"description":reason,"content":{"application/json":{"schema":schema}}});
    }
    if let Some(example) = parse_json(payload.example.as_deref()) {
        out["content"] = json!({
            "application/json": { "schema": schema_from_example(&example), "example": example }
        });
    }
    out
}

fn parse_json(text: Option<&str>) -> Option<serde_json::Value> {
    serde_json::from_str(text?).ok()
}

/// The spec serialized as pretty JSON.
pub fn generate_spec_json() -> String {
    serde_json::to_string_pretty(&generate_spec()).unwrap_or_else(|_| "{}".to_string())
}

/// A self-hosting Scalar API-reference page pointed at `/openapi.json`. Scalar
/// loads from a CDN, so this needs network access in the browser (documented).
pub fn ui_page() -> String {
    ui_page_for("/openapi.json", "API Reference")
}

/// A Scalar page over one spec URL.
pub fn ui_page_for(spec_url: &str, title: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<title>{}</title></head><body>\
<script id=\"api-reference\" data-url=\"{}\"></script>\
<script src=\"https://cdn.jsdelivr.net/npm/@scalar/api-reference\"></script>\
</body></html>",
        html_escape(title),
        html_escape(spec_url)
    )
}

/// A Scalar page offering several documents, with Scalar's document
/// selector: one source per document, its title and its spec URL.
pub fn ui_page_for_documents(docs: &[std::sync::Arc<OpenApiDoc>]) -> String {
    let sources: Vec<serde_json::Value> = docs
        .iter()
        .map(|d| {
            serde_json::json!({
                "title": d.title,
                "slug": d.name,
                "url": format!("/openapi/{}.json", d.name),
            })
        })
        .collect();
    // Inside <script>: no `</` may survive, or a title could close the tag.
    let config = serde_json::json!({ "sources": sources })
        .to_string()
        .replace("</", "<\\/");
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<title>API Reference</title></head><body><div id=\"app\"></div>\
<script src=\"https://cdn.jsdelivr.net/npm/@scalar/api-reference\"></script>\
<script>Scalar.createApiReference('#app', {config})</script>\
</body></html>"
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_undocumented_route_keeps_the_structural_operation() {
        let op = build_operation("get", "posts#show", &["id".to_string()], None);
        assert_eq!(
            serde_json::Value::Object(op),
            serde_json::json!({
                "operationId": "get_posts_show",
                "summary": "posts#show",
                "tags": ["posts"],
                "parameters": [
                    { "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }
                ],
                "responses": { "200": { "description": "OK" } }
            })
        );
    }

    #[test]
    fn doc_comments_fill_the_operation() {
        let src = r#"
  # Create a post.
  # Notifies followers.
  # @param id Int  Blog key
  # @query draft Bool Save as draft
  # @header X-Request-Id String! Idempotency key
  # @body {"title": "Hello", "views": 3}
  # @response 201 {"_key": "42"}
  # @response 422 Validation failed
  # @tag Blog
  # @deprecated
  def create
  end
"#;
        let docs = crate::interpreter::builtins::controller::api_docs::extract_action_docs(src);
        let op = serde_json::Value::Object(build_operation(
            "post",
            "posts#create",
            &["id".to_string()],
            docs.get("create"),
        ));
        assert_eq!(op["summary"], "Create a post.");
        assert_eq!(op["description"], "Notifies followers.");
        assert_eq!(op["tags"], serde_json::json!(["Blog"]));
        assert_eq!(op["deprecated"], true);
        let params = op["parameters"].as_array().unwrap();
        assert_eq!(params[0]["schema"]["type"], "integer");
        assert_eq!(params[0]["description"], "Blog key");
        assert_eq!(params[1]["in"], "query");
        assert_eq!(params[1]["required"], false);
        assert_eq!(params[2]["in"], "header");
        assert_eq!(params[2]["required"], true);
        let body = &op["requestBody"]["content"]["application/json"];
        assert_eq!(body["schema"]["properties"]["views"]["type"], "integer");
        assert_eq!(body["example"]["title"], "Hello");
        assert_eq!(op["responses"]["201"]["description"], "Created");
        assert_eq!(
            op["responses"]["201"]["content"]["application/json"]["example"]["_key"],
            "42"
        );
        assert_eq!(op["responses"]["422"]["description"], "Validation failed");
        assert!(
            op["responses"].get("200").is_none(),
            "declared responses replace the default"
        );
    }

    #[test]
    fn permit_describes_the_body_of_a_write_only() {
        let src = "  def update
    permit(params, {\"title\": true, \"tags\": []})
  end
";
        let docs = crate::interpreter::builtins::controller::api_docs::extract_action_docs(src);
        let put = serde_json::Value::Object(build_operation(
            "put",
            "posts#update",
            &[],
            docs.get("update"),
        ));
        let schema = &put["requestBody"]["content"]["application/json"]["schema"];
        assert_eq!(schema["properties"]["tags"]["type"], "array");
        assert_eq!(
            put["summary"], "posts#update",
            "no doc block: summary stays the handler"
        );
        let get = serde_json::Value::Object(build_operation(
            "get",
            "posts#update",
            &[],
            docs.get("update"),
        ));
        assert!(get.get("requestBody").is_none());
    }

    #[test]
    fn dev_mode_enables_it_unless_the_variable_says_otherwise() {
        assert!(resolve_enabled(None, true), "on by default under --dev");
        assert!(
            !resolve_enabled(None, false),
            "off by default in production"
        );
        assert!(
            !resolve_enabled(Some(parse_flag("0")), true),
            "SOLI_OPENAPI=0 wins in dev"
        );
        assert!(
            resolve_enabled(Some(parse_flag("true")), false),
            "SOLI_OPENAPI=true in production"
        );
        assert!(!resolve_enabled(Some(parse_flag("off")), false));
    }

    #[test]
    fn openapi_path_templates_params() {
        assert_eq!(
            openapi_path("/posts/:id"),
            ("/posts/{id}".into(), vec!["id".into()])
        );
        assert_eq!(
            openapi_path("/users/:uid/posts/:pid"),
            (
                "/users/{uid}/posts/{pid}".into(),
                vec!["uid".into(), "pid".into()]
            )
        );
        assert_eq!(
            openapi_path("/files/*path"),
            ("/files/{path}".into(), vec!["path".into()])
        );
        assert_eq!(
            openapi_path("/posts/:id/cover.:fmt"),
            (
                "/posts/{id}/cover.{fmt}".into(),
                vec!["id".into(), "fmt".into()]
            )
        );
        assert_eq!(
            openapi_path("/files/:name.:fmt"),
            (
                "/files/{name}.{fmt}".into(),
                vec!["name".into(), "fmt".into()]
            )
        );
        assert_eq!(openapi_path("/"), ("/".into(), Vec::<String>::new()));
        assert_eq!(
            openapi_path("/health"),
            ("/health".into(), Vec::<String>::new())
        );
    }

    #[test]
    fn operation_id_is_sanitized() {
        assert_eq!(operation_id("GET", "posts#show"), "get_posts_show");
        assert_eq!(operation_id("post", "users#create"), "post_users_create");
    }
}
