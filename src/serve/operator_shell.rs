//! The one look every built-in `/__soli/*` page shares: the overview, errors,
//! queries, spam, jobs, mobile, the mail inbox, the mailer and component
//! catalogs, and the tests dashboard.
//!
//! Styled as the **Soli Solar Console** (Obsidian Night / Warm Paper Day,
//! matching `soli serve` file mode and the docs site), with a collapsible
//! two-group sidebar (*Operations* vs *Workbench*), sticky breadcrumb bar,
//! Day/Night toggle, and shared CSS/JS assets served from `/__soli/shell.css`
//! and `/__soli/shell.js` with content-hashed ETags.
//!
//! The pages that exist only under `--dev` (inbox, mailers, components, tests)
//! are left out of the sidebar in production, where they answer 404.

use bytes::Bytes;
use hyper::{Response, StatusCode};

use super::dev_bar::html_escape;
use super::prefetch::fnv1a_64;
use super::{finish_response, ResponseBody};

pub(crate) const SHELL_CSS: &str = include_str!("operator_shell.css");
pub(crate) const SHELL_JS: &str = include_str!("operator_shell.js");

/// Sun favicon matching `files/shell.rs` and the docs site.
const FAVICON: &str = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 32 32'%3E%3Ccircle cx='16' cy='16' r='12' fill='%23F59E0B'/%3E%3C/svg%3E";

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

    fn dev_only(self) -> bool {
        matches!(
            self,
            Section::Inbox
                | Section::Mailers
                | Section::Components
                | Section::Tests
                | Section::Developer(_)
        )
    }
}

const SECTIONS: [Section; 10] = [
    Section::Overview,
    Section::Errors,
    Section::SlowQueries,
    Section::Spam,
    Section::Jobs,
    Section::Mobile,
    Section::Inbox,
    Section::Mailers,
    Section::Components,
    Section::Tests,
];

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
    let mut nav = String::new();
    let mut added_dev_heading = false;
    for item in SECTIONS
        .into_iter()
        .chain(super::dev_console::SCREENS.iter().map(Section::Developer))
    {
        // Off, the page answers 404: no link to it.
        if item == Section::Mobile && !super::admin_auth::is_on("MOBILE", dev_mode) {
            continue;
        }
        if item.dev_only() {
            if !dev_mode {
                continue;
            }
            if !added_dev_heading {
                nav.push_str("<span class=\"nav-group\">Workbench</span>");
                added_dev_heading = true;
            }
        }
        if item == Section::Developer(&super::dev_console::SCREENS[0]) {
            nav.push_str(r#"<span class="nav-group">Development</span>"#);
        }
        let current = if item == section {
            " aria-current=\"page\""
        } else {
            ""
        };
        nav.push_str(&format!(
            "<a href=\"{}\"{current}>{}</a>",
            item.href(),
            item.label()
        ));
    }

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
<script data-soli-boot>{THEME_BOOT}</script>{head_extra}</head><body>\
<div class=\"sb-backdrop\" id=\"sb-backdrop\"></div>\
<div class=\"shell\">\
<aside class=\"sidebar\" aria-label=\"Soli console\">\
<div class=\"sb-brand\"><a class=\"brand\" href=\"{home}\"><span class=\"mark\" aria-hidden=\"true\"></span>soli</a>{env_badge}</div>\
<div class=\"nav-group\" style=\"padding:12px 19px 0;margin:0;\">Operations</div>\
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
<button type=\"button\" class=\"ghost\" data-theme-toggle aria-label=\"Switch theme\" title=\"Switch theme (t)\">Day</button>\
<a class=\"to-app\" href=\"/\">Back to app <span aria-hidden=\"true\">\u{2197}</span></a>\
</div></header>\
<main class=\"wrap\">{head}{body}</main>\
</div></div>\
<script src=\"/__soli/shell.js?v={js_ver:x}\" defer></script>\
</body></html>",
        title_text = html_escape(title),
        head_extra = extras.head,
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
        assert!(html.contains("env-badge prod\">prod<"));
        let dev = page_with(Section::Errors, "Errors", "", "", true);
        assert!(dev.contains("href=\"/__soli/inbox\""));
        assert!(dev.contains("Workbench"));
        assert!(dev.contains("env-badge\">dev<"));
    }

    #[test]
    fn the_current_page_is_marked_and_the_title_escaped() {
        let html = page_with(Section::Jobs, "<Jobs>", "", "", true);
        assert!(html.contains("<a href=\"/__soli/jobs\" aria-current=\"page\">Jobs</a>"));
        // The overview is the bar's first item, in production too.
        let prod = page_with(Section::Errors, "Errors", "", "", false);
        let nav = prod
            .split("aria-label=\"Soli pages\">")
            .nth(1)
            .unwrap_or("");
        assert!(
            nav.starts_with("<a href=\"/__soli/\">Overview</a>"),
            "{nav}"
        );
        assert!(html.contains("&lt;Jobs&gt;"));
        assert!(!html.contains("<Jobs>"));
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
