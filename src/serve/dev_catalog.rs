//! The `--dev` component and mailer preview catalogs (`/__soli/components`
//! and `/__soli/mailers`): list every `.html.slv` view, read its declared
//! props and leading `<%# preview %>` header, and render a gallery of iframe
//! cards, plus the single-mailer preview (`/__soli/mailers/<rel>`) the
//! gallery's iframes point at. Extracted from the serve god-module. Dev-only.

use hyper::Response;
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

use super::operator_shell::{self, Section};
use super::{dev_bar, html_ok, vfs_read_to_string, vfs_walk_dir, ResponseBody};
use crate::template::{IncludeKind, TemplateCache};

/// A preview page is rendered two ways: standalone (it's directly linkable) and
/// inside the gallery's iframe cards. The catalogs append `?framed=1` to their
/// iframe srcs so only the standalone view carries navigation chrome — a back
/// link repeated inside every card would be noise, not navigation.
fn preview_is_framed(query: Option<&str>) -> bool {
    query.is_some_and(|q| q.split('&').any(|pair| pair == "framed=1"))
}

/// The back link for a preview page, empty when the page is framed. Previews
/// render on white, so the link is styled for a light page.
/// Shared with the mailer preview, which lives in the serve module.
#[allow(dead_code)]
pub(crate) fn preview_back_link(query: Option<&str>) -> &'static str {
    if preview_is_framed(query) {
        return "";
    }
    "<p style=\"margin:0 0 1rem;font:12px ui-monospace,monospace;\">\
<a href=\"/\" style=\"color:#0969da;text-decoration:none;\">&larr; back to the app</a></p>"
}

/// Read a view template's raw `.html.slv` source by views-relative path (VFS-aware).
pub(crate) fn view_raw_source(views_dir: &std::path::Path, rel: &str) -> Option<String> {
    let path = views_dir.join(format!("{}.html.slv", rel));
    vfs_read_to_string(&path.to_string_lossy()).ok()
}

/// Read a component's raw `.html.slv` source.
fn component_raw_source(views_dir: &std::path::Path, name: &str) -> Option<String> {
    view_raw_source(views_dir, &format!("components/{}", name))
}

/// Load the app's view helpers (`app/helpers/*.sl`) on THIS thread.
///
/// Workers load them at start, but `/__soli/*` pages are answered in the async
/// handler, before any worker: previews had only the built-in helpers, and a
/// template calling an app helper (a translation helper such as `tr_in`, used
/// by every localised email) rendered "Cannot call non-function value" in the
/// gallery while the real email rendered fine. Reloaded on every preview — the
/// pages are dev-only, and a helper edited in `--dev` shows on the next load.
fn load_app_helpers_for_preview(views_dir: &std::path::Path) {
    let Some(app_dir) = views_dir.parent() else {
        return;
    };
    let helpers_dir = app_dir.join("helpers");
    crate::interpreter::builtins::template::clear_view_helpers();
    if let Err(e) = crate::interpreter::builtins::template::load_view_helpers(&helpers_dir) {
        eprintln!("preview: could not load view helpers: {}", e);
    }
    // A partial or component the preview renders resolves helpers in the
    // template env, built once per thread: rebuild it with these.
    crate::template::core_eval::reset_builtins_rc();
}

/// Extract example preview data from a leading `<%# preview: {json} %>` header;
/// an empty hash when absent or malformed.
pub(crate) fn component_preview_data(raw: &str) -> crate::interpreter::value::Value {
    use crate::interpreter::value::{HashPairs, Value};
    let empty = || {
        Value::Hash(std::rc::Rc::new(std::cell::RefCell::new(
            HashPairs::default(),
        )))
    };
    let Some(start) = raw.find("<%#") else {
        return empty();
    };
    let after = &raw[start + 3..];
    let Some(end) = after.find("%>") else {
        return empty();
    };
    let Some(json_str) = after[..end].trim().strip_prefix("preview:") else {
        return empty();
    };
    let Ok(j) = serde_json::from_str::<serde_json::Value>(json_str.trim()) else {
        return empty();
    };
    match crate::interpreter::value_json::json_to_value_ref(&j) {
        Ok(v) => {
            crate::interpreter::builtins::template::inject_template_helpers(&v);
            v
        }
        Err(_) => empty(),
    }
}

/// Names declared via `props("a", "b")` in a component's source (display only).
fn component_declared_props(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = raw;
    while let Some(pos) = rest.find("props(") {
        let after = &rest[pos + 6..];
        let end = after.find(')').unwrap_or(after.len());
        let args = &after[..end];
        let mut in_str = false;
        let mut cur = String::new();
        for c in args.chars() {
            if c == '"' {
                if in_str {
                    if !cur.is_empty() && !out.contains(&cur) {
                        out.push(std::mem::take(&mut cur));
                    }
                    cur.clear();
                    in_str = false;
                } else {
                    in_str = true;
                }
            } else if in_str {
                cur.push(c);
            }
        }
        rest = &after[end..];
    }
    out
}

const PREVIEW_NOTE: &str = "Dev-only. Previews render with the built-in helpers, the app\u{2019}s \
view helpers (<code>app/helpers</code>) and any <code>&lt;%# preview: {...} %&gt;</code> data at \
the top of the file; request context isn\u{2019}t available here.";

fn catalog_shell(section: Section, heading: &str, body: &str) -> String {
    operator_shell::page(section, heading, PREVIEW_NOTE, body)
}

/// Dev-only component catalog index (`GET /__soli/components`).
pub(crate) fn handle_component_catalog() -> Response<ResponseBody> {
    let cache = match crate::interpreter::builtins::template::get_template_cache() {
        Ok(c) => c,
        Err(e) => {
            return html_ok(catalog_shell(
                Section::Components,
                "Components",
                &format!(
                    "<p class=\"notice bad\">Template cache unavailable: {}</p>",
                    dev_bar::html_escape(&e)
                ),
            ))
        }
    };
    let views_dir = cache.views_dir().to_path_buf();
    let comp_dir = views_dir.join("components");
    let dir_str = comp_dir.to_string_lossy().to_string();
    let prefix = format!("{}/", dir_str.trim_end_matches('/'));
    let names: Vec<String> = vfs_walk_dir(&dir_str)
        .unwrap_or_default()
        .into_iter()
        .filter(|f| f.ends_with(".html.slv"))
        .map(|f| {
            f.strip_prefix(&prefix)
                .unwrap_or(&f)
                .trim_end_matches(".html.slv")
                .to_string()
        })
        .filter(|n| crate::template::is_safe_template_name(n))
        .collect();
    let actions = components_controller_actions(&views_dir);
    let (mut skipped, mut names): (Vec<String>, Vec<String>) =
        names.into_iter().partition(|n| actions.contains(n));
    names.sort();
    names.dedup();
    skipped.sort();
    skipped.dedup();
    // Say which views were left out, or an app whose only views/components/
    // files belong to its ComponentsController sees an empty page and no reason.
    let skipped_html = if skipped.is_empty() {
        String::new()
    } else {
        let list: Vec<String> = skipped
            .iter()
            .map(|n| format!("<code>{}</code>", dev_bar::html_escape(n)))
            .collect();
        format!(
            "<p class=\"muted\">Not listed: {}, the views of the app's <code>ComponentsController</code> \
in <code>app/views/components/</code>, pages rather than components.</p>",
            list.join(", ")
        )
    };

    if names.is_empty() {
        return html_ok(catalog_shell(
            Section::Components,
            "Components",
            &format!(
                "<div class=\"empty\"><b>No components yet.</b><span>Add one under \
<code>app/views/components/</code>, or run <code>soli generate component card</code>.</span></div>{skipped_html}"
            ),
        ));
    }

    let mut cards = String::new();
    for name in &names {
        let esc = dev_bar::html_escape(name);
        let raw = component_raw_source(&views_dir, name).unwrap_or_default();
        let fields = component_class(&views_dir, name)
            .map(|class| class.fields)
            .unwrap_or_default();
        let inputs: Vec<String> = component_inputs(&raw, &fields)
            .into_iter()
            .map(|input| input.name)
            .collect();
        let declared_html = if inputs.is_empty() {
            String::new()
        } else {
            format!(
                "<span class=\"muted mono\">inputs: {}</span>",
                dev_bar::html_escape(&inputs.join(", "))
            )
        };
        let filter_text = dev_bar::html_escape(&format!("{name} {}", inputs.join(" ")));
        cards.push_str(&format!(
            "<div class=\"card\" data-filter-item=\"components\" data-filter-text=\"{filter_text}\"><div class=\"card-head\">\
<a href=\"/__soli/components/{esc}\">{esc}</a>{declared_html}</div>\
<iframe src=\"/__soli/components/{esc}?framed=1\" style=\"height:190px;\" title=\"{esc}\" loading=\"lazy\"></iframe>\
</div>",
        ));
    }
    html_ok(catalog_shell(
        Section::Components,
        "Components",
        &format!(
            "<div class=\"toolbar\"><input type=\"search\" class=\"grow\" data-filter-input=\"components\" \
placeholder=\"Filter components by name or prop (/)\" aria-label=\"Filter components\">\
<span class=\"muted mono\" data-filter-count=\"components\">{} / {}</span></div>\
<div class=\"gallery\">{}</div>{skipped_html}",
            names.len(),
            names.len(),
            cards
        ),
    ))
}

/// The actions of the app's own `ComponentsController`: `app/views/components/`
/// is also where its views live (a status page's "components"), and those are
/// pages reading the controller's `@ivars`, not components a preview can render.
fn components_controller_actions(views_dir: &std::path::Path) -> Vec<String> {
    let Some(app_dir) = views_dir.parent() else {
        return Vec::new();
    };
    let path = app_dir.join("controllers/components_controller.sl");
    vfs_read_to_string(&path.to_string_lossy())
        .map(|source| controller_actions(&source))
        .unwrap_or_default()
}

/// The public method names a controller source defines (`def edit`).
pub(crate) fn controller_actions(source: &str) -> Vec<String> {
    static DEF: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^\s*def\s+([a-z][A-Za-z0-9_]*)").expect("regex"));
    DEF.captures_iter(source)
        .map(|caps| caps[1].to_string())
        .collect()
}

/// Dev-only component page (`GET /__soli/components/<name>`).
///
/// Standalone, it is the component's technical sheet: a live preview, its
/// inputs (declared props, class fields, preview keys), its slots, how to call
/// it and its source. With `?framed=1` — the gallery cards and the sheet's own
/// preview — it is the bare render, dressed in the app's stylesheets.
pub(crate) fn handle_component_preview(name: &str, query: Option<&str>) -> Response<ResponseBody> {
    if !crate::template::is_safe_template_name(name) {
        return html_ok("<!doctype html><p>invalid component name</p>".to_string());
    }
    if preview_is_framed(query) {
        return html_ok(component_framed_render(name));
    }
    html_ok(component_sheet(name))
}

/// The bare render of a component inside the app's own `<head>` assets.
fn component_framed_render(name: &str) -> String {
    let (inner, head) = match crate::interpreter::builtins::template::get_template_cache() {
        Ok(cache) => {
            let raw = component_raw_source(cache.views_dir(), name).unwrap_or_default();
            load_app_helpers_for_preview(cache.views_dir());
            let data = component_preview_data(&raw);
            let html = match cache.render_component(name, &data) {
                Ok(html) => html,
                Err(e) => format!(
                    "<pre style=\"all:revert;white-space:pre-wrap;word-break:break-word;margin:0;padding:12px;\
background:#fff5f5;color:#b00;border:1px solid #f3c4c4;border-radius:6px;font:12px/1.5 ui-monospace,monospace\">render error: {}</pre>",
                    dev_bar::html_escape(&e)
                ),
            };
            (html, app_layout_head(&cache))
        }
        Err(e) => (
            format!("template cache unavailable: {}", dev_bar::html_escape(&e)),
            AppHead::default(),
        ),
    };
    // The preview's own rule comes first so the app's stylesheets win over it.
    format!(
        "<!doctype html><html{html_attrs}><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<style>body{{margin:0;padding:1rem;}}</style>{assets}</head>\
<body{body_attrs}>{inner}</body></html>",
        html_attrs = head.html_attrs,
        body_attrs = head.body_attrs,
        assets = head.assets,
    )
}

/// What a preview borrows from the app's layout.
#[derive(Default, Debug, PartialEq)]
pub(crate) struct AppHead {
    /// `<link rel="stylesheet|preconnect|icon">`, `<style>` and `<script src>` tags.
    pub assets: String,
    /// Static `class` / `data-theme` / `lang` attributes of `<html>`, with a leading space.
    pub html_attrs: String,
    /// Static `class` / `data-theme` attributes of `<body>`, with a leading space.
    pub body_attrs: String,
}

/// The assets of `layouts/application.html.slv`, so a preview looks like the
/// app: its stylesheets whatever they are called (`vigie.css`, Tailwind's
/// build, Google Fonts), its `<style>` blocks, the scripts it loads by URL
/// (Alpine, htmx) and the classes on `<html>` / `<body>` (a `dark` theme).
/// Without a layout, `/css/application.css` when the app has one.
fn app_layout_head(cache: &TemplateCache) -> AppHead {
    let views_dir = cache.views_dir();
    match view_raw_source(views_dir, "layouts/application") {
        Some(layout) => layout_head_assets(&layout, cache, |path| {
            crate::interpreter::builtins::template::public_path_url(&path.into()).to_string()
        }),
        None => {
            let has_css = views_dir
                .parent()
                .and_then(|app| app.parent())
                .is_some_and(|root| root.join("public/css/application.css").is_file());
            AppHead {
                assets: if has_css {
                    "<link rel=\"stylesheet\" href=\"/css/application.css\">".to_string()
                } else {
                    String::new()
                },
                ..AppHead::default()
            }
        }
    }
}

// A comment can contain both an example include and example asset tags.
static COMMENTS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<%#.*?%>|<!--.*?-->").expect("regex"));

/// Inline the source of literal partial calls in the head, in cascade order.
/// The locals often need a request (e.g. the canonical URL). Never run them
/// or render the partial. The same asset filter applies to all the sources.
fn expand_head_partials(source: &str, cache: &TemplateCache, seen: &mut HashSet<String>) -> String {
    static PARTIAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?xs)
            <%[-=]\s* (?:(?:render_)?partial\s*\(\s* | render\s+)
            (?:"([\w./-]+)" | '([\w./-]+)') \s*
            (?:,.*?)? \)?\s* %>
        "#,
        )
        .expect("regex")
    });
    PARTIAL
        .replace_all(source, |caps: &regex::Captures<'_>| {
            let (_, [name]) = caps.extract();
            // Bound both cycles and long chains on the async handler's stack.
            if seen.len() >= 64
                || !crate::template::is_safe_template_name(name)
                || !seen.insert(name.to_owned())
            {
                return String::new();
            }
            let Ok(entry) = cache.include_entry(name, IncludeKind::Partial) else {
                return String::new();
            };
            let Ok(raw) = vfs_read_to_string(&entry.path.to_string_lossy()) else {
                return String::new();
            };
            expand_head_partials(&COMMENTS.replace_all(&raw, ""), cache, seen)
        })
        .into_owned()
}

/// Pick a layout's assets out of its source. Only `<%= public_path("…") %>`
/// and `<%= asset_path("…") %>` are evaluated (through `resolve`); a tag with
/// any other ERB in it depends on the request and is left out.
fn layout_head_assets(
    layout: &str,
    cache: &TemplateCache,
    resolve: impl Fn(&str) -> String,
) -> AppHead {
    static HEAD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<head\b[^>]*>.*?</head\s*>").expect("regex"));
    static PATH_CALL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"<%=\s*(?:public_path|asset_path)\(\s*"([^"]+)"\s*\)\s*%>"#).expect("regex")
    });
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<link\b(?:<%.*?%>|[^>])*>").expect("regex"));
    static STYLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<style\b[^>]*>.*?</style>").expect("regex"));
    static SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)<script\b(?:<%.*?%>|[^>])*\bsrc\s*=(?:<%.*?%>|[^>])*>\s*</script>")
            .expect("regex")
    });
    static REL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)\brel\s*=\s*["']?([^"'>]+)"#).expect("regex"));
    static OPEN_TAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<(html|body)\b((?:<%.*?%>|[^>])*)>").expect("regex"));
    static ATTR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\b(class|data-theme|lang)\s*=\s*"([^"]*)""#).expect("regex")
    });
    let layout = COMMENTS.replace_all(layout, "");
    let layout = HEAD.replace_all(&layout, |caps: &regex::Captures<'_>| {
        expand_head_partials(&caps[0], cache, &mut HashSet::new())
    });
    let resolved = |tag: &str| -> Option<String> {
        let tag = PATH_CALL.replace_all(tag, |caps: &regex::Captures<'_>| {
            dev_bar::html_escape(&resolve(&caps[1]))
        });
        (!tag.contains("<%")).then(|| tag.into_owned())
    };

    let mut found: Vec<(usize, String)> = Vec::new();
    for m in LINK.find_iter(&layout) {
        let keep = REL.captures(m.as_str()).is_some_and(|c| {
            c[1].split_whitespace().any(|rel| {
                ["stylesheet", "preconnect", "icon"].contains(&rel.to_ascii_lowercase().as_str())
            })
        });
        if keep {
            if let Some(tag) = resolved(m.as_str()) {
                found.push((m.start(), tag));
            }
        }
    }
    for m in STYLE.find_iter(&layout).chain(SCRIPT.find_iter(&layout)) {
        if let Some(tag) = resolved(m.as_str()) {
            found.push((m.start(), tag));
        }
    }
    // In the layout's order: a later stylesheet overrides an earlier one.
    found.sort_by_key(|(at, _)| *at);

    let mut head = AppHead {
        assets: found.into_iter().map(|(_, tag)| tag).collect(),
        ..AppHead::default()
    };
    for caps in OPEN_TAG.captures_iter(&layout) {
        let is_html = caps[1].eq_ignore_ascii_case("html");
        let target = if is_html {
            &mut head.html_attrs
        } else {
            &mut head.body_attrs
        };
        if !target.is_empty() {
            continue;
        }
        for attr in ATTR.captures_iter(&caps[2]) {
            if attr[2].contains("<%") || (!is_html && attr[1].eq_ignore_ascii_case("lang")) {
                continue;
            }
            target.push_str(&format!(
                " {}=\"{}\"",
                attr[1].to_ascii_lowercase(),
                &attr[2]
            ));
        }
    }
    head
}

/// One input of a component, gathered from every place that names it.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct ComponentInput {
    pub name: String,
    /// Listed in `props(...)`: `--dev` warns when a caller leaves it out.
    pub declared: bool,
    /// The type annotation of the component class's field of that name.
    pub field_type: Option<String>,
    /// The `<%# preview %>` example, as JSON.
    pub example: Option<serde_json::Value>,
}

/// Every input a component documents: `props(...)` first, in their order, then
/// the class's fields, then the remaining preview keys. `content` / `body`
/// are the default slot, shown under slots rather than here.
pub(crate) fn component_inputs(
    raw: &str,
    class_fields: &[(String, String)],
) -> Vec<ComponentInput> {
    let preview = component_preview_json(raw);
    let mut inputs: Vec<ComponentInput> = Vec::new();
    fn add(inputs: &mut Vec<ComponentInput>, name: &str) -> usize {
        if let Some(at) = inputs.iter().position(|input| input.name == name) {
            return at;
        }
        inputs.push(ComponentInput {
            name: name.to_string(),
            ..ComponentInput::default()
        });
        inputs.len() - 1
    }
    for name in component_declared_props(raw) {
        let at = add(&mut inputs, &name);
        inputs[at].declared = true;
    }
    for (name, ty) in class_fields {
        let at = add(&mut inputs, name);
        inputs[at].field_type = Some(ty.clone());
    }
    if let Some(serde_json::Value::Object(map)) = &preview {
        for (name, value) in map {
            if name == "content" || name == "body" {
                continue;
            }
            let at = add(&mut inputs, name);
            inputs[at].example = Some(value.clone());
        }
    }
    inputs
}

/// The `<%# preview: {json} %>` header as JSON, when there is a valid one.
fn component_preview_json(raw: &str) -> Option<serde_json::Value> {
    let start = raw.find("<%#")?;
    let after = &raw[start + 3..];
    let end = after.find("%>")?;
    let json = after[..end].trim().strip_prefix("preview:")?;
    serde_json::from_str(json.trim()).ok()
}

/// The slots a component renders: `Some("")` for the default one
/// (`yield`, `content`, `body`), then each named one (`yield "x"`,
/// `content_for "x"`).
pub(crate) fn component_slots(raw: &str) -> (bool, Vec<String>) {
    static CODE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<%[=\-]?([^#].*?)-?%>").expect("regex"));
    static NAMED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\b(?:yield|content_for)\s*\(?\s*"([^"]+)""#).expect("regex")
    });
    static DEFAULT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\byield\b(?:\s*$|\s*[^\s("])|\b(?:content|body)\b"#).expect("regex")
    });
    let mut has_default = false;
    let mut named: Vec<String> = Vec::new();
    for code in CODE.captures_iter(raw) {
        let code = code[1].trim();
        for slot in NAMED.captures_iter(code) {
            if !named.contains(&slot[1].to_string()) {
                named.push(slot[1].to_string());
            }
        }
        if DEFAULT.is_match(&NAMED.replace_all(code, "")) {
            has_default = true;
        }
    }
    (has_default, named)
}

/// The controller `@ivars` a component reads: inputs too, but ones a preview
/// cannot give, so a component that needs them fails to render here.
pub(crate) fn component_ivars(raw: &str) -> Vec<String> {
    static CODE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<%[=\-]?([^#].*?)-?%>").expect("regex"));
    static IVAR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?:^|[^\w@"'])@([a-z_][A-Za-z0-9_]*)"#).expect("regex"));
    let mut out: Vec<String> = Vec::new();
    for code in CODE.captures_iter(raw) {
        for ivar in IVAR.captures_iter(&code[1]) {
            if !out.contains(&ivar[1].to_string()) {
                out.push(ivar[1].to_string());
            }
        }
    }
    out
}

/// A component's class, as its page shows it.
struct ComponentClass {
    name: String,
    /// Relative to the app: `app/components/stats_card_component.sl`.
    file: String,
    /// `name: Type` declarations, in order.
    fields: Vec<(String, String)>,
}

/// The component class's file and its `name: Type` fields, when
/// `app/components/` defines `<Name>Component`.
fn component_class(views_dir: &std::path::Path, name: &str) -> Option<ComponentClass> {
    let class_name = crate::template::component_class_name(name);
    let dir = views_dir.parent()?.join("components");
    let dir_str = dir.to_string_lossy().to_string();
    for file in vfs_walk_dir(&dir_str).unwrap_or_default() {
        if !file.ends_with(".sl") {
            continue;
        }
        let Ok(source) = vfs_read_to_string(&file) else {
            continue;
        };
        if let Some(fields) = class_fields(&source, &class_name) {
            let rel = file
                .strip_prefix(&format!("{}/", dir_str.trim_end_matches('/')))
                .unwrap_or(&file);
            return Some(ComponentClass {
                name: class_name,
                file: format!("app/components/{rel}"),
                fields,
            });
        }
    }
    None
}

/// The `name: Type` field declarations of `class <class_name>`, in order;
/// `None` when the source does not define that class.
pub(crate) fn class_fields(source: &str, class_name: &str) -> Option<Vec<(String, String)>> {
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^\s+([a-z_][A-Za-z0-9_]*)\s*:\s*([A-Za-z][A-Za-z0-9_<>,\[\] ?|]*?)\s*(?:=.*)?$",
        )
        .expect("regex")
    });
    let mut lines = source.lines();
    lines.find(|line| {
        let line = line.trim_start();
        line.strip_prefix("class ")
            .and_then(|rest| rest.split([' ', '<', '\t']).next())
            == Some(class_name)
    })?;
    let mut fields = Vec::new();
    for line in lines {
        let trimmed = line.trim_start();
        if trimmed.starts_with("def ")
            || trimmed.starts_with("new(")
            || trimmed.starts_with("static ")
            || trimmed == "end"
            || trimmed.starts_with("class ")
        {
            break;
        }
        if let Some(caps) = FIELD.captures(line) {
            fields.push((caps[1].to_string(), caps[2].trim().to_string()));
        }
    }
    Some(fields)
}

/// The leading `<%# … %>` comments that are not the preview header: what the
/// author wrote about the component.
pub(crate) fn component_description(raw: &str) -> String {
    let mut rest = raw.trim_start();
    let mut notes: Vec<String> = Vec::new();
    while let Some(after) = rest.strip_prefix("<%#") {
        let Some(end) = after.find("%>") else {
            break;
        };
        let comment = after[..end].trim();
        if !comment.starts_with("preview:") {
            let text: Vec<&str> = comment
                .lines()
                .map(|line| line.trim().trim_start_matches('#').trim())
                .collect();
            notes.push(text.join("\n").trim().to_string());
        }
        rest = after[end + 2..].trim_start();
    }
    notes.retain(|note| !note.is_empty());
    notes.join("\n\n")
}

/// The type a preview example suggests, for an input with no annotation.
fn json_type_name(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "nil",
        serde_json::Value::Bool(_) => "Bool",
        serde_json::Value::Number(n) if n.is_f64() => "Float",
        serde_json::Value::Number(_) => "Int",
        serde_json::Value::String(_) => "String",
        serde_json::Value::Array(_) => "Array",
        serde_json::Value::Object(_) => "Hash",
    }
}

/// A Soli literal for an example value, for the usage snippet.
fn soli_literal(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "nil".to_string(),
        serde_json::Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(soli_literal)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        serde_json::Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!(
                    "{}: {}",
                    serde_json::Value::String(k.clone()),
                    soli_literal(v)
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => other.to_string(),
    }
}

/// How to call the component: the hash form, and the block form when it has
/// a default slot.
pub(crate) fn component_usage(
    name: &str,
    inputs: &[ComponentInput],
    has_default: bool,
    named: &[String],
) -> String {
    let pairs: Vec<String> = inputs
        .iter()
        .map(|input| {
            let value = input
                .example
                .as_ref()
                .map(soli_literal)
                .unwrap_or_else(|| "nil".to_string());
            format!("\"{}\": {}", input.name, value)
        })
        .collect();
    let hash = if pairs.is_empty() {
        String::new()
    } else if pairs.iter().map(String::len).sum::<usize>() > 60 {
        format!(", {{\n  {}\n}}", pairs.join(",\n  "))
    } else {
        format!(", {{{}}}", pairs.join(", "))
    };
    let mut out = format!("<%- component(\"{name}\"{hash}) %>");
    if has_default || !named.is_empty() {
        let binding = if named.is_empty() { "" } else { " |c|" };
        out.push_str(&format!(
            "\n\n<%- component(\"{name}\"{hash}) do{binding} %>\n"
        ));
        for slot in named {
            out.push_str(&format!("  <%- c.slot(\"{slot}\") do %>…<%- end %>\n"));
        }
        if has_default {
            out.push_str("  …default slot…\n");
        }
        out.push_str("<%- end %>");
    }
    out
}

/// The standalone page for one component.
fn component_sheet(name: &str) -> String {
    let esc_name = dev_bar::html_escape(name);
    let title = format!("Components / {name}");
    let cache = match crate::interpreter::builtins::template::get_template_cache() {
        Ok(cache) => cache,
        Err(e) => {
            return catalog_shell(
                Section::Components,
                &title,
                &format!(
                    "<p class=\"notice bad\">Template cache unavailable: {}</p>",
                    dev_bar::html_escape(&e)
                ),
            )
        }
    };
    let views_dir = cache.views_dir().to_path_buf();
    let Some(raw) = component_raw_source(&views_dir, name) else {
        return catalog_shell(
            Section::Components,
            &title,
            &format!(
                "<p class=\"notice bad\">No <code>app/views/components/{esc_name}.html.slv</code>.</p>\
<p><a href=\"/__soli/components\">&larr; all components</a></p>"
            ),
        );
    };
    if components_controller_actions(&views_dir)
        .iter()
        .any(|a| a == name)
    {
        return catalog_shell(
            Section::Components,
            &title,
            &format!(
                "<p class=\"notice\"><code>app/views/components/{esc_name}.html.slv</code> is the view of \
<code>ComponentsController#{esc_name}</code>, a page of the app, not a component: it is not previewed here.</p>\
<p><a href=\"/__soli/components\">&larr; all components</a></p>"
            ),
        );
    }
    let class = component_class(&views_dir, name);
    let fields = class
        .as_ref()
        .map(|class| class.fields.as_slice())
        .unwrap_or(&[]);
    let inputs = component_inputs(&raw, fields);
    let (has_default, named) = component_slots(&raw);
    let description = component_description(&raw);

    let mut body = String::new();
    body.push_str(
        "<p class=\"summary\"><a href=\"/__soli/components\">&larr; all components</a></p>",
    );
    if !description.is_empty() {
        body.push_str(&format!(
            "<div class=\"panel\"><p style=\"white-space:pre-wrap;margin:0\">{}</p></div>",
            dev_bar::html_escape(&description)
        ));
    }

    body.push_str(&format!(
        "<h3>Preview</h3><div class=\"stage\" data-stage><div class=\"stage-bar\">\
<div class=\"seg-ctrl\">\
<button type=\"button\" data-stage-width=\"375px\" aria-pressed=\"false\">Mobile 375</button>\
<button type=\"button\" data-stage-width=\"768px\" aria-pressed=\"false\">Tablet 768</button>\
<button type=\"button\" data-stage-width=\"100%\" aria-pressed=\"true\">Full</button>\
</div>\
<div class=\"seg-ctrl\">\
<button type=\"button\" data-stage-bg=\"light\" aria-pressed=\"true\">Light</button>\
<button type=\"button\" data-stage-bg=\"dark\" aria-pressed=\"false\">Dark</button>\
<button type=\"button\" data-stage-bg=\"check\" aria-pressed=\"false\">Checker</button>\
</div></div>\
<div class=\"stage-canvas\" data-bg=\"light\">\
<iframe class=\"preview\" src=\"/__soli/components/{esc_name}?framed=1\" \
title=\"{esc_name}\" onload=\"try{{this.style.height=Math.max(120,this.contentDocument.documentElement.scrollHeight)+'px'}}catch(e){{}}\"></iframe>\
</div></div>"
    ));

    body.push_str("<h3>Inputs</h3>");
    if inputs.is_empty() {
        body.push_str(
            "<p class=\"muted\">None documented. Declare them with <code>&lt;% props(\"title\") %&gt;</code>, \
give them example values in a <code>&lt;%# preview: {...} %&gt;</code> header, or as fields of the component class.</p>",
        );
    } else {
        body.push_str(
            "<div class=\"table-wrap\"><table><thead><tr><th>Name</th><th>Type</th><th>Required</th>\
<th>Example</th></tr></thead><tbody>",
        );
        for input in &inputs {
            let ty = match (&input.field_type, &input.example) {
                (Some(ty), _) => dev_bar::html_escape(ty),
                (None, Some(example)) if !example.is_null() => format!(
                    "<span class=\"muted\" title=\"inferred from the preview example\">{}?</span>",
                    json_type_name(example)
                ),
                _ => "<span class=\"muted\">&mdash;</span>".to_string(),
            };
            let required = if input.declared {
                "<span class=\"tag\" title=\"listed in props(): --dev warns when a caller leaves it out\">props()</span>"
            } else {
                "<span class=\"muted\">optional</span>"
            };
            let example = match &input.example {
                Some(value) => format!(
                    "<code>{}</code>",
                    dev_bar::html_escape(&soli_literal(value))
                ),
                None => "<span class=\"muted\">&mdash;</span>".to_string(),
            };
            body.push_str(&format!(
                "<tr><td class=\"mono subj\">{}</td><td class=\"mono\">{ty}</td><td>{required}</td><td>{example}</td></tr>",
                dev_bar::html_escape(&input.name)
            ));
        }
        body.push_str("</tbody></table></div>");
    }
    body.push_str(
        "<p class=\"muted\" style=\"margin-top:8px\">Every input is a bare local in the template \
(<code>locals[\"name\"]</code> when it collides with a builtin), and the controller's <code>@ivars</code> \
are visible too.</p>",
    );

    let ivars = component_ivars(&raw);
    if !ivars.is_empty() {
        let list: Vec<String> = ivars
            .iter()
            .map(|ivar| format!("<code>@{}</code>", dev_bar::html_escape(ivar)))
            .collect();
        body.push_str(&format!(
            "<p class=\"notice\">Reads the controller's {}: a page that renders it must set them, \
and the preview cannot, so a render error above may come from there.</p>",
            list.join(", ")
        ));
    }

    body.push_str("<h3>Slots</h3>");
    if !has_default && named.is_empty() {
        body.push_str("<p class=\"muted\">None: the component renders no block content.</p>");
    } else {
        body.push_str("<dl>");
        if has_default {
            body.push_str(
                "<dt class=\"mono\">default</dt><dd>the block body, read as <code>yield</code> / <code>content</code> \
(or a <code>\"content\"</code> key in the hash)</dd>",
            );
        }
        for slot in &named {
            let esc = dev_bar::html_escape(slot);
            body.push_str(&format!(
                "<dt class=\"mono\">{esc}</dt><dd><code>c.slot(\"{esc}\")</code> or <code>content_for \"{esc}\"</code> \
in the block, read as <code>yield \"{esc}\"</code></dd>"
            ));
        }
        body.push_str("</dl>");
    }

    body.push_str("<h3>Usage</h3>");
    body.push_str(&operator_shell::codebox(
        "Template call",
        "component-usage",
        &component_usage(name, &inputs, has_default, &named),
    ));

    body.push_str("<h3>Files</h3><div class=\"panel\"><dl>");
    body.push_str(&format!(
        "<dt>Template</dt><dd class=\"mono\">app/views/components/{esc_name}.html.slv</dd>"
    ));
    match &class {
        Some(ComponentClass { name: class_name, file, .. }) => body.push_str(&format!(
            "<dt>Class</dt><dd class=\"mono\">{} <span class=\"muted\">in {}</span> \
&mdash; bound as <code>this</code>; its fields receive the inputs</dd>",
            dev_bar::html_escape(class_name),
            dev_bar::html_escape(file)
        )),
        None => body.push_str(&format!(
            "<dt>Class</dt><dd class=\"muted\">none (<code>soli generate component {esc_name} --class</code> adds \
<code>{}</code>)</dd>",
            dev_bar::html_escape(&crate::template::component_class_name(name))
        )),
    }
    body.push_str("</dl></div>");

    body.push_str(&format!(
        "<details><summary>Template source</summary>{}</details>",
        operator_shell::codebox("Source", "component-source", &raw)
    ));

    catalog_shell(
        Section::Components,
        &title,
        &format!("<div class=\"sheet\">{body}</div>"),
    )
}

/// From a flat list of view file paths (as returned by `vfs_walk_dir`), pick the
/// sorted, deduped `<mailer>/<action>` names: `.html.slv` files directly under a
/// `*_mailer/` directory. The `.text.slv` companions don't end in `.html.slv`,
/// so they're excluded; unsafe/traversal names are dropped.
pub(crate) fn mailer_view_names(files: &[String], prefix: &str) -> Vec<String> {
    let mut names: Vec<String> = files
        .iter()
        .filter(|f| f.ends_with(".html.slv"))
        .filter_map(|f| {
            let rel = f
                .strip_prefix(prefix)
                .unwrap_or(f)
                .trim_end_matches(".html.slv")
                .to_string();
            let (dir, _action) = rel.split_once('/')?;
            if dir.ends_with("_mailer") {
                Some(rel)
            } else {
                None
            }
        })
        .filter(|n| crate::template::is_safe_template_name(n))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Dev-only mailer preview gallery index (`GET /__soli/mailers`). Lists every
/// `app/views/<name>_mailer/<action>.html.slv` view and previews each in an
/// iframe — the email equivalent of the component catalog.
pub(crate) fn handle_mailer_catalog() -> Response<ResponseBody> {
    let cache = match crate::interpreter::builtins::template::get_template_cache() {
        Ok(c) => c,
        Err(e) => {
            return html_ok(catalog_shell(
                Section::Mailers,
                "Mailers",
                &format!(
                    "<p class=\"notice bad\">Template cache unavailable: {}</p>",
                    dev_bar::html_escape(&e)
                ),
            ))
        }
    };
    let views_dir = cache.views_dir().to_path_buf();
    let dir_str = views_dir.to_string_lossy().to_string();
    let prefix = format!("{}/", dir_str.trim_end_matches('/'));
    let names = mailer_view_names(&vfs_walk_dir(&dir_str).unwrap_or_default(), &prefix);

    // Templates with fake data live here; what the app actually sent lives in
    // the dev inbox, so cross-link the two.
    let inbox_link = "<p class=\"summary\">Templates with example data. \
Mail the app really sent is in the <a href=\"/__soli/inbox\">Inbox</a>.</p>";

    if names.is_empty() {
        return html_ok(catalog_shell(
            Section::Mailers,
            "Mailers",
            &format!(
                "{inbox_link}<div class=\"empty\"><b>No mailer views yet.</b><span>Generate one with \
<code>soli generate mailer user welcome</code>.</span></div>"
            ),
        ));
    }

    let mut cards = String::new();
    for rel in &names {
        let esc = dev_bar::html_escape(rel);
        cards.push_str(&format!(
            "<div class=\"card\" data-filter-item=\"mailers\" data-filter-text=\"{esc}\"><div class=\"card-head\">\
<a href=\"/__soli/mailers/{esc}\">{esc}</a></div>\
<iframe src=\"/__soli/mailers/{esc}?framed=1\" style=\"height:320px;\" title=\"{esc}\" loading=\"lazy\"></iframe>\
</div>",
        ));
    }
    html_ok(catalog_shell(
        Section::Mailers,
        "Mailers",
        &format!(
            "{inbox_link}<div class=\"toolbar\">\
<input type=\"search\" class=\"grow\" data-filter-input=\"mailers\" placeholder=\"Filter mailers (/)\" aria-label=\"Filter mailers\">\
<span class=\"muted mono\" data-filter-count=\"mailers\">{} / {}</span></div>\
<div class=\"gallery wide\">{}</div>",
            names.len(),
            names.len(),
            cards
        ),
    ))
}

/// Dev-only single mailer preview (`GET /__soli/mailers/<mailer>/<action>`),
/// used by the gallery iframes (`?framed=1`) and directly linkable inside the
/// console shell. Renders the HTML body only (no layout), with example data
/// from a `<%# preview: {json} %>` header.
pub(crate) fn handle_mailer_preview(rel: &str, query: Option<&str>) -> Response<ResponseBody> {
    if !crate::template::is_safe_template_name(rel) {
        return html_ok("<!doctype html><p>invalid mailer template</p>".to_string());
    }
    let inner = match crate::interpreter::builtins::template::get_template_cache() {
        Ok(cache) => {
            let raw = view_raw_source(cache.views_dir(), rel).unwrap_or_default();
            load_app_helpers_for_preview(cache.views_dir());
            let data = component_preview_data(&raw);
            match cache.render(rel, &data, Some(None)) {
                Ok(html) => html,
                Err(e) => format!(
                    "<pre style=\"color:#b00\">render error: {}</pre>",
                    dev_bar::html_escape(&e)
                ),
            }
        }
        Err(e) => format!("template cache unavailable: {}", dev_bar::html_escape(&e)),
    };
    let doc = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
<style>body{{margin:0;padding:1rem;font-family:system-ui,sans-serif;background:#fff;color:#111;}}</style>\
</head><body>{inner}</body></html>"
    );
    if preview_is_framed(query) {
        return html_ok(doc);
    }
    let esc_rel = dev_bar::html_escape(rel);
    let body = format!(
        "<div class=\"stage\" data-stage><div class=\"stage-bar\">\
<span class=\"muted mono\">app/views/{esc_rel}.html.slv</span>\
<div class=\"seg-ctrl\">\
<button type=\"button\" data-stage-width=\"100%\" aria-pressed=\"true\">Desktop</button>\
<button type=\"button\" data-stage-width=\"375px\" aria-pressed=\"false\">Mobile 375px</button>\
</div></div>\
<div class=\"stage-canvas\" data-bg=\"light\">\
<iframe class=\"mail\" sandbox title=\"{esc_rel}\" srcdoc=\"{doc_escaped}\"></iframe>\
</div></div>",
        doc_escaped = dev_bar::html_escape(&doc),
    );
    html_ok(operator_shell::page(
        Section::Mailers,
        rel,
        "<a href=\"/__soli/mailers\">\u{2190} All mailers</a>",
        &body,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preview_borrows_the_layouts_stylesheets_scripts_and_classes() {
        let layout = r#"<!DOCTYPE html>
<html lang="fr" class="dark">
<head>
  <title><%= @title %></title>
  <%# <link rel="stylesheet" href="/commented.css"> %>
  <link rel="stylesheet" href="<%= public_path("css/vigie.css") %>">
  <link rel="preconnect" href="https://fonts.googleapis.com">
  <link href="https://fonts.googleapis.com/css2?family=Inter" rel="stylesheet">
  <link rel="canonical" href="<%= share_url %>">
  <link rel="stylesheet" href="<%= theme_css(current_user()) %>">
  <style>:root{--brand:red}</style>
</head>
<body class="<%= body_class %>">
  <%= yield %>
  <script defer src="<%= public_path("js/alpine.min.js") %>"></script>
  <script>window.inline = 1</script>
</body>
</html>"#;
        let head = layout_head_assets(layout, &TemplateCache::new("views"), |path| {
            format!("/{path}?v=1")
        });
        assert_eq!(
            head.assets,
            "<link rel=\"stylesheet\" href=\"/css/vigie.css?v=1\">\
<link rel=\"preconnect\" href=\"https://fonts.googleapis.com\">\
<link href=\"https://fonts.googleapis.com/css2?family=Inter\" rel=\"stylesheet\">\
<style>:root{--brand:red}</style>\
<script defer src=\"/js/alpine.min.js?v=1\"></script>"
        );
        assert_eq!(head.html_attrs, " lang=\"fr\" class=\"dark\"");
        // A class computed per request is not one the preview can know.
        assert_eq!(head.body_attrs, "");
    }

    #[test]
    fn a_components_inputs_come_from_props_its_class_and_its_preview() {
        let raw = "<%# preview: { \"title\": \"Hi\", \"count\": 3, \"content\": null } %>\n\
<% props(\"title\", \"tone\") %><div><%= title %></div>";
        let fields = vec![("count".to_string(), "Int".to_string())];
        let inputs = component_inputs(raw, &fields);
        let names: Vec<&str> = inputs.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["title", "tone", "count"]);
        assert!(inputs[0].declared && inputs[1].declared && !inputs[2].declared);
        assert_eq!(inputs[0].example, Some(serde_json::json!("Hi")));
        assert_eq!(inputs[2].field_type.as_deref(), Some("Int"));
        assert_eq!(inputs[2].example, Some(serde_json::json!(3)));
    }

    #[test]
    fn slots_are_read_from_yield_content_and_content_for() {
        assert_eq!(component_slots("<p><%= title %></p>"), (false, vec![]));
        assert_eq!(component_slots("<div><%= yield %></div>"), (true, vec![]));
        assert_eq!(component_slots("<div><%- content %></div>"), (true, vec![]));
        assert_eq!(
            component_slots("<h><%= yield \"header\" %></h><f><%= content_for(\"footer\") %></f>"),
            (false, vec!["header".to_string(), "footer".to_string()])
        );
        // A word containing `content` is not the slot.
        assert_eq!(component_slots("<%= contents.length %>"), (false, vec![]));
    }

    #[test]
    fn class_fields_stop_at_the_first_method() {
        let source = "class OtherComponent < Component\n  x: Int\nend\n\
class StatsCardComponent < Component\n  label: String\n  value: Int = 0\n  tags: Array<String>\n\n\
  def before_render\n    y: Int\n  end\nend\n";
        assert_eq!(
            class_fields(source, "StatsCardComponent"),
            Some(vec![
                ("label".to_string(), "String".to_string()),
                ("value".to_string(), "Int".to_string()),
                ("tags".to_string(), "Array<String>".to_string()),
            ])
        );
        assert_eq!(class_fields(source, "MissingComponent"), None);
    }

    #[test]
    fn controller_actions_are_its_public_defs() {
        let source = "class ComponentsController < Controller\n  before_action(:auth)\n\n\
  # GET /admin/composants/:id\n  def edit(req)\n    render(\"components/edit\")\n  end\n\n\
  def update(req)\n  end\n\n  def _component(req)\n  end\nend\n";
        assert_eq!(controller_actions(source), ["edit", "update"]);
    }

    #[test]
    fn ivars_are_read_from_code_not_from_markup_or_strings() {
        let raw = "<a href=\"mailto:x@y.z\"><%= @page.title %></a><% if @user && \"@not\" %><%= @page._key %><% end %>";
        assert_eq!(component_ivars(raw), ["page", "user"]);
    }

    #[test]
    fn the_description_is_the_leading_comments_but_the_preview() {
        let raw = "<%# preview: {\"a\": 1} %>\n<%# A badge.\n    Use it for statuses. %>\n<span></span><%# not leading %>";
        assert_eq!(component_description(raw), "A badge.\nUse it for statuses.");
    }

    #[test]
    fn usage_shows_the_block_form_only_with_slots() {
        let inputs = vec![ComponentInput {
            name: "label".to_string(),
            example: Some(serde_json::json!("Active")),
            ..ComponentInput::default()
        }];
        assert_eq!(
            component_usage("badge", &inputs, false, &[]),
            "<%- component(\"badge\", {\"label\": \"Active\"}) %>"
        );
        let usage = component_usage("card", &inputs, true, &[]);
        assert!(usage.contains("}) do %>\n  …default slot…"), "{usage}");
        let usage = component_usage("card", &inputs, true, &["header".to_string()]);
        assert!(
            usage.contains("do |c| %>\n  <%- c.slot(\"header\") do %>"),
            "{usage}"
        );
    }
}
