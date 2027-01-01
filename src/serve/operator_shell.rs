//! The one look every built-in `/__soli/*` page shares: the overview, errors,
//! queries, spam, jobs, mobile, the mail inbox, the mailer and component
//! catalogs, and the tests dashboard.
//!
//! One palette (day and night), a collapsible sidebar in three groups
//! (*Development*, *Operations*, *Workbench*), a breadcrumb bar with a page
//! finder (Ctrl K), and CSS/JS assets served from `/__soli/shell.css` and
//! `/__soli/shell.js` with content-hashed ETags. `dev_console.css` holds only
//! what the development tools draw inside `#workbench`: a colour, a size or a
//! control every page has belongs in `operator_shell.css`.
//!
//! The pages that exist only under `--dev` (the development tools, inbox,
//! mailers, components, tests) are left out of the sidebar in production,
//! where they answer 404.

use std::sync::LazyLock;

use bytes::Bytes;
use hyper::{Response, StatusCode};

use super::dev_bar::html_escape;
use super::prefetch::fnv1a_64;
use super::{finish_response, ResponseBody};

pub(crate) const SHELL_CSS: &str = include_str!("operator_shell.css");
pub(crate) const SHELL_JS: &str = include_str!("operator_shell.js");

/// Sun favicon matching `files/shell.rs` and the docs site.
const FAVICON: &str = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 32 32'%3E%3Ccircle cx='16' cy='16' r='12' fill='%23F59E0B'/%3E%3C/svg%3E";

/// The outline icons of the console, one path each on a 24 by 24 grid. The page
/// of a section takes the last part of its address as its icon's name.
const ICONS: &[(&str, &str)] = &[
    (
        "debugger",
        "M7 8h10v8a5 5 0 0 1-10 0zM9 8V5a3 3 0 0 1 6 0v3M3 9l4 2m10 0 4-2M3 15h4m10 0h4M4 21l4-3m8 0 4 3M12 12v8",
    ),
    (
        "requests",
        "M10 5h11l-4-4M21 5l-4 4M14 19H3l4 4M3 19l4-4M3 5h2M19 19h2",
    ),
    (
        "logs",
        "M3 5h18M3 12h13M3 19h8",
    ),
    (
        "runner",
        "M6 3l15 9-15 9z",
    ),
    (
        "playground",
        "M3 3l19 9-19 9 4-9zM7 12h15",
    ),
    (
        "database",
        "M3 6a9 4 0 1 0 18 0 9 4 0 1 0-18 0M3 6v12a9 4 0 0 0 18 0V6M3 12a9 4 0 0 0 18 0",
    ),
    (
        "overview",
        "M3 3h7v7H3z M14 3h7v7h-7z M3 14h7v7H3z M14 14h7v7h-7z",
    ),
    (
        "graph",
        "M9 2h6v6H9z M2 16h6v6H2z M16 16h6v6h-6z M12 8v4M5 16v-4h14v4",
    ),
    (
        "impact",
        "M6 3v12m0 0a3 3 0 1 0 .01 0M18 3a3 3 0 1 0 .01 0M18 9q0 8-9 9",
    ),
    (
        "ci",
        "M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0M7 12l3 3 7-7",
    ),
    (
        "mutations",
        "M8 3h8M10 3v6L3 20q0 1 2 1h14q2 0 2-1L14 9V3M7 14h10",
    ),
    (
        "performance",
        "M2 12h5l3-9 4 18 3-9h5",
    ),
    (
        "zeus",
        "M13 2L4 14h7l-1 8 9-12h-7z",
    ),
    (
        "memory",
        "M5 5h14v14H5z M9 9h6v6H9z M9 2v3m6-3v3M9 19v3m6-3v3M2 9h3m-3 6h3M19 9h3m-3 6h3",
    ),
    (
        "security",
        "M12 2l9 4v5q0 7-9 11-9-4-9-11V6z M8 12l3 3 5-6",
    ),
    (
        "api",
        "M7 6l-5 6 5 6M17 6l5 6-5 6M14 3l-4 18",
    ),
    (
        "migrations",
        "M3 6a9 4 0 1 0 18 0 9 4 0 1 0-18 0M3 6v12a9 4 0 0 0 18 0V6M3 12a9 4 0 0 0 18 0",
    ),
    (
        "home",
        "M2 11l10-9 10 9M5 9v12h14V9M10 21v-7h4v7",
    ),
    (
        "errors",
        "M12 3L1 21h22zM12 10v4m0 3v.2",
    ),
    (
        "slow_queries",
        "M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0M12 7v5l4 2",
    ),
    (
        "spam",
        "M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0M6 6l12 12",
    ),
    (
        "jobs",
        "M3 7h18v14H3zM8 7V3h8v4M3 12h18m-9-1v3",
    ),
    (
        "mobile",
        "M6 2h12v20H6zM11 18h2",
    ),
    (
        "inbox",
        "M6 4h12l4 10v6H2v-6zM2 14h6l2 3h4l2-3h6",
    ),
    (
        "mailers",
        "M2 5h20v14H2zM2 5l10 8L22 5",
    ),
    (
        "components",
        "M12 2l10 5v10l-10 5-10-5V7zM2 7l10 5 10-5M12 12v10",
    ),
    (
        "tests",
        "M9 6h12M9 12h12M9 18h12M2 5l2 2 2-3M2 11l2 2 2-3M2 17l2 2 2-3",
    ),
    (
        "file",
        "M5 2h9l5 5v15H5z M14 2v6h5M9 12h6m-6 4h4",
    ),
    (
        "search",
        "M18 10a8 8 0 1 1-16 0 8 8 0 1 1 16 0M16 16l6 6",
    ),
    (
        "copy",
        "M8 8h13v13H8zM4 16H3V3h13v1",
    ),
    (
        "refresh",
        "M21 11a9 9 0 1 0-3 8M21 4v7h-7",
    ),
    (
        "arrow",
        "M6 18L18 6M6 6h12v12",
    ),
    (
        "back",
        "M20 12H4m7-7-7 7 7 7",
    ),
    (
        "gauge",
        "M2 17a10 10 0 1 1 20 0M12 15l5-6M6 17h12",
    ),
    (
        "bars",
        "M4 20v-6m8 6V4m8 16V9",
    ),
    (
        "layers",
        "M2 7l10-5 10 5-10 5zM2 12l10 5 10-5M2 17l10 5 10-5",
    ),
    (
        "terminal",
        "M4 5l7 7-7 7m9 0h8",
    ),
];

/// Every icon as a `<symbol>`, written once per page: the markup and
/// `dev_console.js` point at them with `<use href="#i-name">`.
static SPRITE: LazyLock<String> = LazyLock::new(|| {
    let mut out = String::from("<svg hidden>");
    for (name, path) in ICONS {
        out.push_str(&format!(
            "<symbol id=\"i-{name}\" viewBox=\"0 0 24 24\"><path d=\"{path}\"/></symbol>"
        ));
    }
    out.push_str("</svg>");
    out
});

pub(crate) fn icon(name: &str) -> String {
    debug_assert!(ICONS.iter().any(|(n, _)| *n == name), "no icon {name}");
    format!("<svg class=\"icon\" aria-hidden=\"true\"><use href=\"#i-{name}\"/></svg>")
}

/// One figure in a `<section class="tiles">`. `dot` is `red`, `amber`, `green`
/// or "" (grey) before the note, `None` for no dot. The texts are escaped here.
pub(crate) fn tile(
    href: Option<&str>,
    icon_name: &str,
    label: &str,
    value: &str,
    dot: Option<&str>,
    note: &str,
) -> String {
    let (open, close) = match href {
        Some(href) => (
            format!("<a class=\"tile\" href=\"{}\">", html_escape(href)),
            "</a>",
        ),
        None => ("<div class=\"tile\">".to_string(), "</div>"),
    };
    let dot = dot
        .map(|tone| format!("<span class=\"dot {tone}\" aria-hidden=\"true\"></span>"))
        .unwrap_or_default();

    format!(
        "{open}<span class=\"tile-icon\">{icon}</span><span class=\"tile-label\">{label}</span>\
<span class=\"tile-value\">{value}</span><span class=\"tile-note\">{dot}{note}</span>{close}",
        icon = icon(icon_name),
        label = html_escape(label),
        value = html_escape(value),
        note = html_escape(note),
    )
}

/// Apply saved theme and sidebar state before first paint to prevent flicker.
const THEME_BOOT: &str = "try{var d=document.documentElement,t=localStorage.getItem('soli-console-theme'),s=localStorage.getItem('soli-console-sidebar');if(t)d.dataset.theme=t;if(s==='collapsed'&&window.innerWidth>860)d.dataset.sidebar=s}catch(e){}";

pub(crate) fn handle_shell_css(if_none_match: Option<&str>) -> Response<ResponseBody> {
    asset(SHELL_CSS, "text/css; charset=utf-8", if_none_match)
}

pub(crate) fn handle_shell_js(if_none_match: Option<&str>) -> Response<ResponseBody> {
    asset(
        SHELL_JS,
        "application/javascript; charset=utf-8",
        if_none_match,
    )
}

fn asset(
    body: &'static str,
    content_type: &'static str,
    if_none_match: Option<&str>,
) -> Response<ResponseBody> {
    let etag = format!("\"{:x}\"", fnv1a_64(body.as_bytes()));

    if if_none_match.is_some_and(|v| crate::serve::blob_stream::if_none_match_hits(v, &etag)) {
        return finish_response(
            Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header("ETag", etag),
            Bytes::new(),
        );
    }

    finish_response(
        Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", content_type)
            .header("Content-Length", body.len().to_string())
            .header("ETag", etag)
            .header("Cache-Control", "public, max-age=0, must-revalidate"),
        Bytes::from_static(body.as_bytes()),
    )
}

/// Which page is rendering, for the sidebar's current item and breadcrumb.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Section {
    Overview,
    Errors,
    SlowQueries,
    Spam,
    Jobs,
    Mobile,
    Inbox,
    Mailers,
    Components,
    Tests,
    Developer(&'static super::dev_console::Screen),
}

impl Section {
    pub(crate) fn href(self) -> &'static str {
        match self {
            Section::Overview => "/__soli/",
            Section::Errors => "/__soli/errors",
            Section::SlowQueries => "/__soli/slow_queries",
            Section::Spam => "/__soli/spam",
            Section::Jobs => "/__soli/jobs",
            Section::Mobile => "/__soli/mobile",
            Section::Inbox => "/__soli/inbox",
            Section::Mailers => "/__soli/mailers",
            Section::Components => "/__soli/components",
            Section::Tests => "/__soli/tests",
            Section::Developer(s) => s.path,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Section::Overview => "Overview",
            Section::Errors => "Errors",
            Section::SlowQueries => "Queries",
            Section::Spam => "Spam",
            Section::Jobs => "Jobs",
            Section::Mobile => "Mobile",
            Section::Inbox => "Inbox",
            Section::Mailers => "Mailers",
            Section::Components => "Components",
            Section::Tests => "Tests",
            Section::Developer(s) => s.label,
        }
    }

    fn icon_name(self) -> &'static str {
        match self.href().rsplit('/').next() {
            Some(name) if !name.is_empty() => name,
            _ => "home",
        }
    }
}

const OPERATIONS: [Section; 6] = [
    Section::Overview,
    Section::Errors,
    Section::SlowQueries,
    Section::Spam,
    Section::Jobs,
    Section::Mobile,
];

const WORKBENCH: [Section; 4] = [
    Section::Inbox,
    Section::Mailers,
    Section::Components,
    Section::Tests,
];

/// The sidebar: one heading per group, and an icon before each page. The two
/// groups that exist only under `--dev` surround the operator's pages.
fn navigation(current: Section, dev_mode: bool) -> String {
    let development: Vec<Section> = super::dev_console::SCREENS
        .iter()
        .map(Section::Developer)
        .collect();
    let groups: [(&str, &[Section], bool); 3] = [
        ("Development", &development, true),
        ("Operations", &OPERATIONS, false),
        ("Workbench", &WORKBENCH, true),
    ];
    let mut nav = String::new();
    for (heading, items, dev_only) in groups {
        if dev_only && !dev_mode {
            continue;
        }
        nav.push_str(&format!("<span class=\"nav-group\">{heading}</span>"));
        for item in items {
            // Off, the page answers 404: no link to it.
            if *item == Section::Mobile && !super::admin_auth::is_on("MOBILE", dev_mode) {
                continue;
            }
            nav.push_str(&format!(
                "<a href=\"{}\"{}>{}{}</a>",
                item.href(),
                if *item == current {
                    " aria-current=\"page\""
                } else {
                    ""
                },
                icon(item.icon_name()),
                item.label()
            ));
        }
    }
    nav
}

/// A whole page: `title` is the heading, `intro` the line under it (HTML,
/// may be empty), `body` everything else.
pub(crate) fn page(section: Section, title: &str, intro: &str, body: &str) -> String {
    page_with(
        section,
        title,
        intro,
        body,
        crate::interpreter::builtins::template::is_dev_mode(),
    )
}

/// What a page adds to the shell beyond its heading and body.
#[derive(Default)]
pub(crate) struct Extras<'a> {
    /// Trusted markup for `<head>` (a `<meta http-equiv="refresh">`).
    pub head: &'a str,
    /// Trusted markup beside the heading (the overview's refresh controls).
    pub aside: &'a str,
}

/// A labelled code block with a 1-click Copy button wired by `shell.js`.
pub(crate) fn codebox(label: &str, id: &str, code: &str) -> String {
    format!(
        "<div class=\"codebox\"><div class=\"codebox-head\"><span>{label}</span>\
<button type=\"button\" class=\"ghost\" data-copy-target=\"#{id}\">Copy</button></div>\
<pre id=\"{id}\">{code}</pre></div>",
        label = html_escape(label),
        id = html_escape(id),
        code = html_escape(code),
    )
}

fn page_with(section: Section, title: &str, intro: &str, body: &str, dev_mode: bool) -> String {
    render(section, title, intro, body, &Extras::default(), dev_mode)
}

pub(crate) fn render(
    section: Section,
    title: &str,
    intro: &str,
    body: &str,
    extras: &Extras<'_>,
    dev_mode: bool,
) -> String {
    let nav = navigation(section, dev_mode);

    let env_badge = if dev_mode {
        "<span class=\"env-badge\">dev</span>"
    } else {
        "<span class=\"env-badge prod\">prod</span>"
    };

    let crumbs = if title == section.label() {
        format!(
            "<a href=\"{home}\">__soli</a><span>/</span><span class=\"here\">{}</span>",
            html_escape(section.label()),
            home = Section::Overview.href(),
        )
    } else {
        format!(
            "<a href=\"{home}\">__soli</a><span>/</span><a href=\"{sec_href}\">{sec_label}</a>\
<span>/</span><span class=\"here\">{title}</span>",
            home = Section::Overview.href(),
            sec_href = section.href(),
            sec_label = html_escape(section.label()),
            title = html_escape(title),
        )
    };

    let intro = if intro.is_empty() {
        String::new()
    } else {
        format!("<p class=\"intro\">{intro}</p>")
    };
    let head = if extras.aside.is_empty() {
        format!(
            "<div class=\"head\"><h1>{}</h1>{intro}</div>",
            html_escape(title)
        )
    } else {
        format!(
            "<div class=\"head split\"><div class=\"head-text\"><h1>{}</h1>{intro}</div>\
<div class=\"head-aside\">{}</div></div>",
            html_escape(title),
            extras.aside
        )
    };

    let css_ver = fnv1a_64(SHELL_CSS.as_bytes());
    let js_ver = fnv1a_64(SHELL_JS.as_bytes());

    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<meta name=\"robots\" content=\"noindex\">\
<title>{title_text} \u{b7} Soli</title>\
<link rel=\"icon\" href=\"{FAVICON}\">\
<link rel=\"stylesheet\" href=\"/__soli/shell.css?v={css_ver:x}\">\
<script data-soli-boot>{THEME_BOOT}</script>{head_extra}</head><body>{sprite}\
<div class=\"sb-backdrop\" id=\"sb-backdrop\"></div>\
<div class=\"shell\">\
<aside class=\"sidebar\" aria-label=\"Soli console\">\
<div class=\"sb-brand\"><a class=\"brand\" href=\"{home}\"><span class=\"mark\" aria-hidden=\"true\"></span>soli</a>{env_badge}</div>\
<nav class=\"sections\" aria-label=\"Soli pages\">{nav}</nav>\
<div class=\"sb-foot\"><button type=\"button\" class=\"ghost grow\" data-theme-toggle aria-label=\"Switch theme\">Day</button>\
<a class=\"btn ghost\" href=\"/\">App <span aria-hidden=\"true\">\u{2197}</span></a></div>\
</aside>\
<div class=\"content-col\">\
<header class=\"top\">\
<button type=\"button\" class=\"ghost sb-toggle\" data-sidebar-toggle aria-label=\"Toggle navigation\" title=\"Toggle navigation ([)\">\u{2630}</button>\
<span class=\"top-brand\"><a class=\"brand\" href=\"{home}\"><span class=\"mark\" aria-hidden=\"true\"></span>soli</a>{env_badge}</span>\
<div class=\"crumbs\" aria-label=\"Breadcrumb\">{crumbs}</div>\
<div class=\"top-right\">\
<button type=\"button\" class=\"ghost find\" data-find aria-label=\"Find tool\">{search}<span>Find tool</span><kbd>Ctrl K</kbd></button>\
<button type=\"button\" class=\"ghost\" data-theme-toggle aria-label=\"Switch theme\" title=\"Switch theme (t)\">Day</button>\
<a class=\"to-app\" href=\"/\">Back to app <span aria-hidden=\"true\">\u{2197}</span></a>\
</div></header>\
<main class=\"wrap\">{head}{body}</main>\
</div></div>\
<script src=\"/__soli/shell.js?v={js_ver:x}\" defer></script>\
</body></html>",
        title_text = html_escape(title),
        head_extra = extras.head,
        sprite = *SPRITE,
        search = icon("search"),
        home = Section::Overview.href(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_hides_the_dev_only_pages() {
        let html = page_with(Section::Errors, "Errors", "", "", false);
        assert!(html.contains("href=\"/__soli/jobs\""));
        assert!(!html.contains("href=\"/__soli/inbox\""));
        assert!(!html.contains("href=\"/__soli/components\""));
        assert!(!html.contains("Workbench"));
        assert!(!html.contains("Development"));
        assert!(!html.contains("href=\"/__soli/requests\""));
        assert!(html.contains("env-badge prod\">prod<"));
        let dev = page_with(Section::Errors, "Errors", "", "", true);
        assert!(dev.contains("href=\"/__soli/inbox\""));
        assert!(dev.contains("href=\"/__soli/requests\""));
        assert!(dev.contains("Workbench"));
        assert!(dev.contains("env-badge\">dev<"));
    }

    #[test]
    fn the_current_page_is_marked_and_the_title_escaped() {
        let html = page_with(Section::Jobs, "<Jobs>", "", "", true);
        assert!(html.contains(&format!(
            "<a href=\"/__soli/jobs\" aria-current=\"page\">{}Jobs</a>",
            icon("jobs")
        )));
        assert_eq!(html.matches("aria-current=\"page\"").count(), 1);
        // The overview is the first page of the operator's group.
        let nav = navigation(Section::Errors, false);
        let first = format!(
            "<span class=\"nav-group\">Operations</span><a href=\"/__soli/\">{}Overview</a>",
            icon("home")
        );
        assert!(nav.starts_with(&first), "{nav}");
        assert!(html.contains("&lt;Jobs&gt;"));
        assert!(!html.contains("<Jobs>"));
    }

    #[test]
    fn every_page_has_the_same_shell() {
        // The menu, the finder and the stylesheet are the shell's, so a page
        // of the operator and one of the development tools differ by the
        // current item and by what they show.
        let tool = Section::Developer(&super::super::dev_console::SCREENS[2]);
        let frame = |section: Section| {
            let html = page_with(section, "T", "", "", true).replace(" aria-current=\"page\"", "");
            let (before, rest) = html.split_once("<div class=\"crumbs\"").unwrap_or_default();
            let after = rest
                .split_once("<div class=\"top-right\">")
                .unwrap_or_default();
            format!("{before}{}", after.1)
        };
        assert!(frame(tool).contains("data-find"));
        assert_eq!(frame(tool), frame(Section::Overview));
    }

    #[test]
    fn every_page_and_every_icon_asked_for_is_drawn() {
        let drawn = |name: &str| SPRITE.contains(&format!("<symbol id=\"i-{name}\""));
        for section in OPERATIONS.into_iter().chain(WORKBENCH).chain(
            super::super::dev_console::SCREENS
                .iter()
                .map(Section::Developer),
        ) {
            assert!(drawn(section.icon_name()), "{}", section.href());
        }
        // `icon('name')` in the script of the development tools.
        let script = include_str!("dev_console.js");
        let asked: Vec<&str> = script
            .split("icon('")
            .skip(1)
            .filter_map(|rest| rest.split('\'').next())
            .collect();
        assert!(asked.len() > 5, "{asked:?}");
        for name in asked {
            assert!(drawn(name), "{name}");
        }
    }

    #[test]
    fn a_tile_escapes_its_texts() {
        let html = tile(Some("/a?b&c"), "jobs", "<l>", "<v>", Some("red"), "<n>");
        assert!(
            html.starts_with("<a class=\"tile\" href=\"/a?b&amp;c\">"),
            "{html}"
        );
        for text in ["&lt;l&gt;", "&lt;v&gt;", "&lt;n&gt;", "dot red"] {
            assert!(html.contains(text), "{html}");
        }
        assert!(tile(None, "jobs", "l", "v", None, "n").starts_with("<div class=\"tile\">"));
    }

    #[test]
    fn shell_assets_serve_with_etag_and_304() {
        let css = handle_shell_css(None);
        assert_eq!(css.status(), StatusCode::OK);
        let etag = css.headers().get("ETag").unwrap().to_str().unwrap();
        assert_eq!(
            handle_shell_css(Some(etag)).status(),
            StatusCode::NOT_MODIFIED
        );

        let js = handle_shell_js(None);
        assert_eq!(js.status(), StatusCode::OK);
        let js_etag = js.headers().get("ETag").unwrap().to_str().unwrap();
        assert_eq!(
            handle_shell_js(Some(js_etag)).status(),
            StatusCode::NOT_MODIFIED
        );
    }
}
