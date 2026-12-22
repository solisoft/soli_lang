//! HTML string manipulation functions.
//!
//! Provides shared implementations for HTML escaping, unescaping, sanitization, and stripping.

use std::collections::HashSet;
use std::sync::OnceLock;

use crate::interpreter::environment::Environment;
use crate::interpreter::value::{NativeFunction, Value};

/// Register all HTML built-in functions.
pub fn register_html_builtins(env: &mut Environment) {
    // html_escape(string) - Escape HTML special characters
    env.define(
        "html_escape".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "html_escape",
            Some(1),
            |args| match &args[0] {
                Value::String(s) => Ok(Value::String(html_escape(s).into())),
                Value::Null => Ok(Value::String("".into())),
                other => Err(format!(
                    "html_escape expects string, got {}",
                    other.type_name()
                )),
            },
        )),
    );

    // qr_svg(text, size?) - A QR code as inline SVG, rendered on the server.
    env.define(
        "qr_svg".to_string(),
        Value::NativeFunction(NativeFunction::new("qr_svg", None, |args| {
            let text = match args.first() {
                Some(Value::String(s)) => s.clone(),
                Some(other) => {
                    return Err(format!(
                        "qr_svg() expects a string, got {}",
                        other.type_name()
                    ))
                }
                None => return Err("qr_svg() expects (text, size?)".to_string()),
            };
            let size = match args.get(1) {
                None | Some(Value::Null) => 200,
                Some(Value::Int(n)) if (16..=4096).contains(n) => *n as u32,
                Some(_) => {
                    return Err("qr_svg() size must be an Int between 16 and 4096".to_string())
                }
            };
            if args.len() > 2 {
                return Err(format!(
                    "qr_svg() expects (text, size?), got {} arguments",
                    args.len()
                ));
            }
            crate::mobile::qr::svg(&text, size).map(|svg| Value::String(svg.into()))
        })),
    );

    // html_unescape(string) - Unescape HTML entities
    env.define(
        "html_unescape".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "html_unescape",
            Some(1),
            |args| match &args[0] {
                Value::String(s) => Ok(Value::String(html_unescape(s).into())),
                other => Err(format!(
                    "html_unescape expects string, got {}",
                    other.type_name()
                )),
            },
        )),
    );

    // sanitize_html(string) - Remove dangerous HTML tags and attributes
    env.define(
        "sanitize_html".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "sanitize_html",
            Some(1),
            |args| match &args[0] {
                Value::String(s) => Ok(Value::String(sanitize_html(s).into())),
                other => Err(format!(
                    "sanitize_html expects string, got {}",
                    other.type_name()
                )),
            },
        )),
    );

    // strip_html(string) -> string - removes all HTML tags
    env.define(
        "strip_html".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "strip_html",
            Some(1),
            |args| match &args[0] {
                Value::String(s) => Ok(Value::String(strip_html(s).into())),
                other => Err(format!(
                    "strip_html expects string, got {}",
                    other.type_name()
                )),
            },
        )),
    );
}

/// Escape HTML special characters (`'` as `&#39;`): Soli's `html_escape()`,
/// and the server's own HTML pages (error pages, dev bar, coverage report).
/// Templates use `template::renderer::html_escape`, which writes `&#x27;`.
pub fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Encode every non-ASCII char as an HTML numeric entity ("é" -> "&#233;").
///
/// ASCII bytes (tags, attributes, existing `&#…;` entities) are left untouched, so the
/// result renders identically under any charset — useful for embedding accented text in
/// HTML email bodies that providers/clients re-emit as Latin-1 regardless of the declared
/// charset. The function is idempotent: `&#233;` is pure ASCII, so re-running is a no-op.
pub fn html_numeric_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let cp = c as u32;
        if cp > 127 {
            out.push_str(&format!("&#{};", cp));
        } else {
            out.push(c);
        }
    }
    out
}

/// Unescape HTML entities back to characters, one level: `&amp;lt;` is the text
/// `&lt;`, not a `<`.
pub fn html_unescape(s: &str) -> String {
    let mut result = s.to_string();
    let replacements = [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&#x27;", "'"),
        ("&apos;", "'"),
        ("&nbsp;", " "),
        // Last: the `&` it leaves must not start another entity.
        ("&amp;", "&"),
    ];
    for (from, to) in replacements {
        result = result.replace(from, to);
    }
    result
}

/// Strip all HTML tags from a string.
pub fn strip_html(s: &str) -> String {
    let mut result = String::new();
    let mut in_tag = false;

    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        // A tag opens on `<` and a letter, `/`, `!` or `?`, as in HTML; any
        // other `<` is text.
        let opens = |next: Option<&char>| {
            next.is_some_and(|n| n.is_ascii_alphabetic() || matches!(n, '/' | '!' | '?'))
        };
        if c == '<' && !in_tag && opens(chars.peek()) {
            in_tag = true;
        } else if c == '>' && in_tag {
            in_tag = false;
        } else if !in_tag {
            result.push(c);
        }
    }
    result
}

/// SEC-024: HTML sanitizer backed by `ammonia` (which uses `html5ever`'s
/// real HTML5 parser). The previous implementation was a substring
/// scanner that could be bypassed with entity-encoded attributes
/// (`<a href="java&#115;cript:...">`), unquoted attributes, comments,
/// CDATA, attribute newlines, and SVG sub-trees. A real parser is the
/// only durable defense — string scanning will keep producing bypasses.
fn sanitize_builder() -> &'static ammonia::Builder<'static> {
    static SANITIZER: OnceLock<ammonia::Builder<'static>> = OnceLock::new();
    SANITIZER.get_or_init(|| {
        let mut b = ammonia::Builder::default();
        // Allowlist: keep parity with the prior implementation's tag set.
        b.tags(HashSet::from([
            "p",
            "br",
            "b",
            "i",
            "u",
            "em",
            "strong",
            "a",
            "ul",
            "ol",
            "li",
            "blockquote",
            "code",
            "pre",
            "h1",
            "h2",
            "h3",
            "h4",
            "h5",
            "h6",
            "span",
            "div",
        ]));
        // No `style`: ammonia does not look inside CSS, so a user could lay a
        // fixed, full-page box over the app (a fake sign-in form). `class`
        // gets through only as the `language-*` names Markdown puts on code
        // blocks: on a page with a utility CSS framework, `class="fixed
        // inset-0 z-50"` draws the same overlay.
        b.generic_attributes(HashSet::from(["href", "title", "alt", "class", "id"]));
        b.attribute_filter(|_element, attribute, value| {
            if attribute != "class" {
                return Some(value.into());
            }
            let kept: Vec<&str> = value
                .split_whitespace()
                .filter(|name| is_code_language_class(name))
                .collect();
            if kept.is_empty() {
                None
            } else {
                Some(kept.join(" ").into())
            }
        });
        // Restrict `href` to network-safe schemes — refuses `javascript:`,
        // `data:`, `vbscript:`, etc. ammonia's own URL parser does the
        // entity-decoding so `java&#115;cript:` is also caught.
        b.url_schemes(HashSet::from(["http", "https", "mailto"]));
        b
    })
}

/// `language-rust`, `language-c++`: the class Markdown gives a fenced code
/// block, so highlighters can find it.
fn is_code_language_class(name: &str) -> bool {
    name.strip_prefix("language-").is_some_and(|lang| {
        !lang.is_empty()
            && lang
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '#' | '.'))
    })
}

/// Sanitize HTML by keeping only safe tags and removing dangerous attributes.
pub fn sanitize_html(s: &str) -> String {
    sanitize_builder().clean(s).to_string()
}

/// Extract a substring from start to end index.
pub fn substring(s: &str, start: usize, end: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    let end = end.min(chars.len());
    let start = start.min(end);
    chars[start..end].iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SEC-024: bypass cases that defeated the prior substring scanner
    /// must all produce inert output now that ammonia is doing the work.
    /// Each case asserts the output cannot trigger script execution
    /// — the exact normalized form is ammonia's call.
    #[test]
    fn sanitize_html_blocks_known_bypasses() {
        let cases: &[(&str, &str)] = &[
            // Entity-encoded `javascript:` in an attribute.
            (
                r#"<a href="java&#115;cript:alert(1)">x</a>"#,
                "entity-encoded javascript",
            ),
            // Unquoted `javascript:` attribute.
            (
                r#"<a href=javascript:alert(1)>x</a>"#,
                "unquoted javascript",
            ),
            // Tab/newline-separated attribute.
            (
                "<a\thref=\"javascript:alert(1)\">x</a>",
                "tab-separated attribute",
            ),
            (
                "<a\nhref=\"javascript:alert(1)\">x</a>",
                "newline-separated attribute",
            ),
            // Mixed-case scheme.
            (
                r#"<a href="JaVaScRiPt:alert(1)">x</a>"#,
                "mixed-case javascript",
            ),
            // SVG sub-tree with onload.
            (
                "<svg><g onload=\"alert(1)\">x</g></svg>",
                "svg onload sub-tree",
            ),
            // foreignObject with embedded script.
            (
                "<svg><foreignObject><script>alert(1)</script></foreignObject></svg>",
                "svg foreignObject script",
            ),
            // iframe srcdoc.
            (
                "<iframe srcdoc=\"<script>alert(1)</script>\">x</iframe>",
                "iframe srcdoc",
            ),
            // HTML comment hiding script.
            (
                "<!-- <script>alert(1)</script> -->",
                "comment-wrapped script",
            ),
            // CDATA wrapper.
            (
                "<![CDATA[<script>alert(1)</script>]]>",
                "cdata-wrapped script",
            ),
            // event handler with leading space.
            (
                "<p onclick =\"alert(1)\">x</p>",
                "event handler with whitespace",
            ),
        ];
        for (input, label) in cases {
            let output = sanitize_html(input);
            let lower = output.to_lowercase();
            assert!(
                !lower.contains("javascript:"),
                "[{}] expected `javascript:` to be stripped, got: {}",
                label,
                output
            );
            assert!(
                !lower.contains("<script"),
                "[{}] expected `<script` to be stripped, got: {}",
                label,
                output
            );
            assert!(
                !lower.contains("onload"),
                "[{}] expected `onload` to be stripped, got: {}",
                label,
                output
            );
            assert!(
                !lower.contains("onclick"),
                "[{}] expected `onclick` to be stripped, got: {}",
                label,
                output
            );
            assert!(
                !lower.contains("onerror"),
                "[{}] expected `onerror` to be stripped, got: {}",
                label,
                output
            );
            assert!(
                !lower.contains("srcdoc"),
                "[{}] expected `srcdoc` to be stripped, got: {}",
                label,
                output
            );
        }
    }

    /// Neither inline CSS nor layout classes survive: either could cover the
    /// page with an attacker's box. Markdown's code-block class does.
    #[test]
    fn sanitize_html_drops_style_and_layout_classes() {
        let out = sanitize_html(
            r#"<p style="position:fixed;inset:0;z-index:9999" class="fixed inset-0 z-50">fake</p>"#,
        );
        assert!(!out.contains("style"), "{out}");
        assert!(!out.contains("class"), "{out}");
        assert!(out.contains("fake"), "{out}");

        let code =
            sanitize_html(r#"<pre><code class="language-rust fixed">fn x() {}</code></pre>"#);
        assert!(code.contains(r#"class="language-rust""#), "{code}");
        assert!(!code.contains("fixed"), "{code}");

        assert!(is_code_language_class("language-c++"));
        assert!(!is_code_language_class("language-"));
        assert!(!is_code_language_class("language-x\"onclick"));
    }

    /// SEC-024 negative side: legitimate safe HTML must still survive.
    #[test]
    fn sanitize_html_keeps_safe_content() {
        // Plain paragraph text.
        let out = sanitize_html("<p>hello <b>world</b></p>");
        assert!(out.contains("hello"));
        assert!(out.contains("<b>world</b>") || out.contains("<b>world"));
        assert!(out.contains("<p>"));

        // Safe link.
        let out = sanitize_html(r#"<a href="https://example.com">click</a>"#);
        assert!(out.contains("https://example.com"));
        assert!(out.contains("click"));

        // mailto: scheme allowed.
        let out = sanitize_html(r#"<a href="mailto:x@y.z">contact</a>"#);
        assert!(out.contains("mailto:x@y.z"));
    }

    /// SEC-024: dangerous tags (script, iframe, object, embed, style)
    /// must be removed even if the rest of the document is safe.
    #[test]
    fn sanitize_html_removes_dangerous_tags() {
        for input in [
            "<script>alert(1)</script>",
            "<style>body{}</style>",
            "<object data='evil'></object>",
            "<embed src='evil'>",
            "<iframe src='evil'></iframe>",
            "<form action='evil'><input></form>",
            "<meta http-equiv='refresh' content='0;url=evil'>",
        ] {
            let out = sanitize_html(input);
            let lower = out.to_lowercase();
            assert!(
                !lower.contains("<script")
                    && !lower.contains("<style")
                    && !lower.contains("<object")
                    && !lower.contains("<embed")
                    && !lower.contains("<iframe")
                    && !lower.contains("<form")
                    && !lower.contains("<input")
                    && !lower.contains("<meta"),
                "input `{}` left a dangerous tag in output: {}",
                input,
                out
            );
        }
    }
}
