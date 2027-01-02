//! What templates write their output with: the page buffers the views' VM
//! renders into, and the escapes (`h`, `j`, attributes, URLs).

use std::borrow::Cow;
use std::cell::RefCell;

use crate::interpreter::value::{copied_str, Value};

const RENDER_BUFFER_POOL_LIMIT: usize = 64;
const RENDER_BUFFER_MAX_CAPACITY: usize = 256 * 1024;
/// Below this, copying the bytes out costs less than handing back a 4096-byte
/// buffer. A layout-sized result stays in the buffer it grew in.
const TIGHT_COPY_BELOW: usize = 1024;

thread_local! {
    static RENDER_BUFFERS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// An empty page buffer of at least `min_capacity` bytes from this thread's
/// pool: the tree-walker's renders and the views' VM (`vm_template`) share
/// it, so a partial rendered per row reuses one buffer instead of allocating
/// 4096 bytes and freeing them again.
pub(crate) fn take_render_buffer(min_capacity: usize) -> String {
    let mut buf = RENDER_BUFFERS
        .with(|pool| pool.borrow_mut().pop())
        .unwrap_or_default();
    buf.reserve(min_capacity);
    buf
}

/// What a render hands back from the page buffer `output` it wrote: a small
/// result as a tight copy, the buffer going back to the pool; a larger one as
/// the buffer itself, so a full view is not copied on the way out.
pub(crate) fn finish_render_buffer(output: String) -> String {
    if output.len() < TIGHT_COPY_BELOW && output.capacity() >= 4096 {
        let tight = String::from(output.as_str());
        recycle_render_buffer(output);
        tight
    } else {
        output
    }
}

/// An include's rendered page once its caller has copied it into its own
/// page: back to the pool when it is a page buffer (a result too large for
/// [`finish_render_buffer`] to copy out), dropped when it is a tight copy.
pub(crate) fn recycle_include_page(page: String) {
    if page.capacity() >= 4096 {
        recycle_render_buffer(page);
    }
}

/// An include's rendered page as a value (`partial()`, `component()`). The
/// string is copied either way (`EcoString` has its own layout), so the page
/// buffer goes back to the pool rather than to the allocator.
pub(crate) fn page_into_value(page: String) -> Value {
    let value = Value::String(copied_str(&page));
    recycle_include_page(page);
    value
}

fn recycle_render_buffer(mut buf: String) {
    buf.clear();
    if buf.capacity() > RENDER_BUFFER_MAX_CAPACITY {
        return;
    }
    RENDER_BUFFERS.with(|pool| {
        let mut pool = pool.borrow_mut();
        if pool.len() < RENDER_BUFFER_POOL_LIMIT {
            pool.push(buf);
        }
    });
}

#[cfg(test)]
pub(crate) fn pooled_render_buffers() -> usize {
    RENDER_BUFFERS.with(|pool| pool.borrow().len())
}

/// Write a Value directly to the output buffer, applying HTML escaping if needed.
/// Avoids intermediate String allocations for Int/Float/Bool (which can't contain HTML chars).
#[inline]
pub(crate) fn write_value_to_output(value: &Value, escaped: bool, output: &mut String) {
    use std::fmt::Write;
    match value {
        Value::String(s) => {
            if escaped {
                escape_into(output, s);
            } else {
                output.push_str(s);
            }
        }
        // Int/Float/Bool never contain HTML special chars — skip html_escape entirely.
        // itoa writes digits into a stack buffer (no heap String).
        Value::Int(n) => {
            output.push_str(itoa::Buffer::new().format(*n));
        }
        // Same text as `{}` (ryu for up to 15 significant digits, Display past
        // that), without core fmt's formatter machinery.
        Value::Float(n) => {
            let _ = crate::interpreter::value::write_float(*n, output);
        }
        Value::Bool(b) => {
            output.push_str(if *b { "true" } else { "false" });
        }
        Value::Null => {}
        // Decimal / DateTime: digits, `-`, `.`, `:` and spaces only — never an
        // HTML special — so they go straight into the buffer either way.
        Value::Decimal(_) | Value::DateTime(_, _) => value.write_to_string(output),
        Value::Symbol(sym) => {
            output.push(':');
            if escaped {
                escape_into(output, sym);
            } else {
                output.push_str(sym);
            }
        }
        Value::Array(arr) => {
            let arr = arr.borrow();
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    output.push_str(", ");
                }
                write_value_to_output(item, escaped, output);
            }
        }
        _ => {
            // Hash / Instance / Function / … — Display can embed user data, so
            // honor the escape flag.
            if escaped {
                escape_into(output, &value.to_string());
            } else {
                let _ = write!(output, "{}", value);
            }
        }
    }
}

/// Whether `b` is one of the five bytes HTML escaping replaces:
/// `&` (0x26) and `'` (0x27) are the two bytes that OR 1 gives 0x27, `<`
/// (0x3C) and `>` (0x3E) the two that OR 2 gives 0x3E. Three compares, no
/// branch, so a fixed-size fold over it becomes vector code.
#[inline(always)]
fn is_html_special(b: u8) -> bool {
    ((b | 1) == b'\'') | ((b | 2) == b'>') | (b == b'"')
}

/// The entity `<%= %>` writes for a special byte.
#[inline(always)]
fn html_entity(b: u8) -> &'static str {
    match b {
        b'&' => "&amp;",
        b'<' => "&lt;",
        b'>' => "&gt;",
        b'"' => "&quot;",
        _ => "&#x27;",
    }
}

/// The high bit of each byte of `word` that HTML escaping replaces, by the
/// three compares of [`is_html_special`] on eight bytes at once. Exact: no
/// other bit is set, whatever the neighbours hold.
#[inline(always)]
fn html_specials(word: u64) -> u64 {
    const EACH: u64 = u64::from_ne_bytes([1; 8]);
    const LOW: u64 = 0x7f * EACH;
    let zeros = |x: u64| !(((x & LOW) + LOW) | x | LOW);
    zeros((word | EACH) ^ (b'\'' as u64 * EACH))
        | zeros((word | (2 * EACH)) ^ (b'>' as u64 * EACH))
        | zeros(word ^ (b'"' as u64 * EACH))
}

/// Four to eight bytes as a word, or the first eight of more, the first in the
/// low bits and zeros after the last. `None` under four bytes.
#[inline(always)]
fn load_word(bytes: &[u8]) -> Option<u64> {
    if let Some(word) = bytes.first_chunk::<8>() {
        return Some(u64::from_le_bytes(*word));
    }
    let head = u64::from(u32::from_le_bytes(*bytes.first_chunk::<4>()?));
    let tail = u64::from(u32::from_le_bytes(*bytes.last_chunk::<4>()?));
    Some(head | tail << (8 * (bytes.len() - 4)))
}

/// Index of the first HTML special byte in `bytes` at or after `from`.
///
/// Clean 16-byte blocks are skipped with a branch-free fold; the block holding
/// a special, and a tail under 16 bytes, go eight bytes at a time, and the
/// last three one by one. The fold is over a `u8`: over a `bool` the compiler
/// widens each compare to four bytes, and a long text took three times as long.
#[inline]
fn next_html_special(bytes: &[u8], from: usize) -> Option<usize> {
    const BLOCK: usize = 16;
    let mut rest = bytes.get(from..)?;
    while let Some(block) = rest.first_chunk::<BLOCK>() {
        let specials = block
            .iter()
            .fold(0, |found, &b| found | u8::from(is_html_special(b)));
        if specials != 0 {
            break;
        }
        rest = &rest[BLOCK..];
    }
    while let Some(word) = load_word(rest) {
        let specials = html_specials(word);
        if specials != 0 {
            let at = specials.trailing_zeros() as usize / 8;
            return Some(bytes.len() - rest.len() + at);
        }
        rest = rest.get(8..).unwrap_or_default();
    }
    let at = rest.iter().position(|&b| is_html_special(b))?;
    Some(bytes.len() - rest.len() + at)
}

/// HTML-escape `s` straight onto the end of `out`: each clean run is copied
/// with one `push_str`, each special replaced by its entity (`&amp;` `&lt;`
/// `&gt;` `&quot;` `&#x27;`). No intermediate buffer.
pub fn escape_into(out: &mut String, s: &str) {
    let bytes = s.as_bytes();
    let mut start = 0;
    while let Some(pos) = next_html_special(bytes, start) {
        // `pos` is an ASCII byte, so both slices end on a char boundary.
        out.push_str(&s[start..pos]);
        out.push_str(html_entity(bytes[pos]));
        start = pos + 1;
    }
    out.push_str(&s[start..]);
}

/// Escape HTML special characters.
/// Returns Cow::Borrowed when no escaping is needed (fast path).
pub fn html_escape(s: &str) -> Cow<'_, str> {
    let Some(first) = next_html_special(s.as_bytes(), 0) else {
        return Cow::Borrowed(s);
    };
    let mut out = String::with_capacity(s.len() + 16);
    out.push_str(&s[..first]);
    escape_into(&mut out, &s[first..]);
    Cow::Owned(out)
}

/// Escape for use in a JavaScript string literal context — a `'…'`, a `"…"`
/// or a template literal.
///
/// Backslash, the three quote characters, `$` (a `${…}` inside a template
/// literal runs), and the line terminators. `<`, `>` and `&` become `\x3c`,
/// `\x3e` and `\x26`: the literal then cannot close the surrounding
/// `<script>` block, and — unlike the HTML entities this used to emit, which
/// a script block does not decode — the string still holds the characters it
/// was given.
pub fn js_escape(s: &str) -> Cow<'_, str> {
    let needs = |c: char| {
        matches!(
            c,
            '\\' | '"'
                | '\''
                | '`'
                | '$'
                | '<'
                | '>'
                | '&'
                | '\n'
                | '\r'
                | '\t'
                | '\u{2028}'
                | '\u{2029}'
        )
    };
    if !s.chars().any(needs) {
        return Cow::Borrowed(s);
    }
    let mut result = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '\\' => result.push_str("\\\\"),
            '"' => result.push_str("\\\""),
            '\'' => result.push_str("\\'"),
            '`' => result.push_str("\\x60"),
            '$' => result.push_str("\\x24"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            '<' => result.push_str("\\x3c"),
            '>' => result.push_str("\\x3e"),
            '&' => result.push_str("\\x26"),
            '\u{2028}' => result.push_str("\\u2028"),
            '\u{2029}' => result.push_str("\\u2029"),
            other => result.push(other),
        }
    }
    Cow::Owned(result)
}

/// Quoted HTML attributes and escaped template output encode the same five characters.
pub fn attr_escape(s: &str) -> Cow<'_, str> {
    html_escape(s)
}

/// Escape for use in a URL query parameter context.
/// Percent-encodes characters that are not safe in query values.
pub fn url_escape(s: &str) -> Cow<'_, str> {
    urlencoding::encode(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::value::{HashKey, HashPairs};
    use crate::template::parser::{parse_template, TemplateNode};
    use std::rc::Rc;

    /// `nodes` rendered on the view VM, as a view is.
    fn render_nodes(nodes: &[TemplateNode], data: &Value, _: Option<()>) -> Result<String, String> {
        crate::template::vm_template::tests::render_nodes_on_view_vm(nodes, data)
    }

    #[test]
    fn nested_delimiters_render_in_simple_and_loop_views() -> Result<(), String> {
        let data = make_hash(vec![]);
        let tag = r##"<%- "A#{ "100%>" }B" %>"##;
        for (src, expected) in [
            (tag.to_owned(), "A100%>B"),
            (
                format!("<% for i in [1, 2] %>{tag}<% end %>"),
                "A100%>BA100%>B",
            ),
        ] {
            assert_eq!(render_nodes(&parse_template(&src)?, &data, None)?, expected);
        }
        Ok(())
    }

    fn make_hash(pairs: Vec<(&str, Value)>) -> Value {
        let hash: HashPairs = pairs
            .into_iter()
            .map(|(k, v)| (HashKey::String(k.to_string().into()), v))
            .collect();
        Value::Hash(Rc::new(RefCell::new(hash)))
    }

    /// A `Value::Deferred` holding an already-resolved array, as an `@ivar`
    /// assigned inside `grouped(fn() { ... })` reaches a view.
    fn resolved_deferred(items: Vec<Value>) -> Value {
        deferred_of(Value::Array(Rc::new(RefCell::new(items))))
    }

    fn deferred_of(resolved: Value) -> Value {
        Value::Deferred(Rc::new(RefCell::new(
            crate::interpreter::value::DeferredCell {
                resolved: Some(resolved),
                failed: None,
                delivered: false,
            },
        )))
    }

    /// Found by the `template_parse_render` fuzz target: `<%= patch %>` named a
    /// request helper without calling it, the renderer auto-called every
    /// callable regardless of arity, and `patch`'s body indexed `args[0]` on an
    /// empty slice — an abort, not a catchable error. The paren-free form is
    /// only for callables that accept zero arguments.
    #[test]
    fn a_paren_free_helper_that_needs_arguments_does_not_panic() {
        for source in [
            "<%= patch%>",
            "<%= get %>",
            "<%= post %>",
            "<%= request %>",
            "<%= set_header %>",
        ] {
            let Ok(nodes) = parse_template(source) else {
                panic!("{source:?} should parse");
            };
            // Must not panic; rendering it either way is fine.
            let _ = render_nodes(&nodes, &Value::Null, None);
        }
    }

    /// The guard above must not cost the feature it guards: a genuinely
    /// zero-argument callable is still invoked without parentheses.
    #[test]
    fn a_paren_free_zero_arg_method_is_still_called() {
        let Ok(nodes) = parse_template("<%= name.upcase %>") else {
            panic!("template should parse");
        };
        let data = make_hash(vec![("name", Value::String("ada".into()))]);
        assert_eq!(render_nodes(&nodes, &data, None), Ok("ADA".to_string()));
    }

    /// `<% for post in user.posts %>` in a view the tree-walker renders.
    #[test]
    fn a_loop_over_a_query_runs_it() -> Result<(), String> {
        use crate::interpreter::builtins::model::{crud, QueryBuilder};
        // The tests of the SQL adapters send every query of the process to SQLite.
        let _lock = crate::db::registry::registry_test_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let nodes = parse_template("<% for p in posts %>[<%= p[\"title\"] %>]<% end %>")?;
        let query = QueryBuilder::new("LoopPost".to_string(), "loop_posts".to_string());
        let (sdbql, _) = query.build_query();
        let posts = Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(query));
        let data = make_hash(vec![("posts", posts)]);

        let rows = vec![
            serde_json::json!({"title": "a"}),
            serde_json::json!({"title": "b"}),
        ];
        crud::register_query_mock(sdbql, rows);
        let html = render_nodes(&nodes, &data, None);
        crud::clear_query_mocks();
        assert_eq!(html?, "[a][b]");
        Ok(())
    }

    #[test]
    fn a_small_include_returns_its_buffer_to_the_pool() -> Result<(), Box<dyn std::error::Error>> {
        let Ok(nodes) = parse_template("<%= name %>") else {
            panic!("template should parse");
        };
        let data = make_hash(vec![("name", Value::String("ada".into()))]);
        let before = pooled_render_buffers();

        let html = render_nodes(&nodes, &data, None)?;
        assert_eq!(html, "ada");
        assert!(
            html.capacity() < 1024,
            "small include kept the render buffer (capacity {})",
            html.capacity()
        );
        assert_eq!(pooled_render_buffers(), before + 1);

        let html = render_nodes(&nodes, &data, None)?;
        assert_eq!(html, "ada");
        assert_eq!(pooled_render_buffers(), before + 1);
        Ok(())
    }

    /// An include's page goes back to the pool once its caller copied it,
    /// when it is a page buffer; a tight copy is just dropped.
    #[test]
    fn an_included_page_buffer_returns_to_the_pool() {
        let before = pooled_render_buffers();
        recycle_include_page(String::from("tight"));
        assert_eq!(pooled_render_buffers(), before);

        let mut page = take_render_buffer(4096);
        let taken = pooled_render_buffers();
        page.push_str(&"x".repeat(2000));
        let Value::String(value) = page_into_value(page) else {
            panic!("a page is a string value");
        };
        assert_eq!(value.as_str(), "x".repeat(2000));
        assert_eq!(pooled_render_buffers(), taken + 1);
        let reused = take_render_buffer(4096);
        assert!(reused.is_empty() && reused.capacity() >= 4096);
    }

    #[test]
    fn a_full_buffer_is_the_result() -> Result<(), Box<dyn std::error::Error>> {
        let Ok(nodes) = parse_template(&"x".repeat(1100)) else {
            panic!("template should parse");
        };
        let before = pooled_render_buffers();
        let html = render_nodes(&nodes, &Value::Null, None)?;
        assert_eq!(html.len(), 1100);
        assert!(
            html.capacity() >= 4096,
            "filled buffer was copied out (capacity {})",
            html.capacity()
        );
        assert_eq!(pooled_render_buffers(), before);
        Ok(())
    }

    #[test]
    fn for_loop_iterates_a_grouped_deferred() {
        let deferred =
            resolved_deferred(vec![Value::String("a".into()), Value::String("b".into())]);
        // The trap behind the old error text: `type_name()` forces the deferred
        // and reports the *resolved* type, so the error arm rendered the
        // self-contradictory "Cannot iterate over array".
        assert_eq!(deferred.type_name(), "array");

        let nodes = parse_template("<% for post in posts %><%= post %><% end %>").unwrap();
        let data = make_hash(vec![("posts", deferred)]);
        assert_eq!(render_nodes(&nodes, &data, None).unwrap(), "ab");
    }

    #[test]
    fn if_tests_what_a_grouped_deferred_resolves_to() {
        // `<% if %>` uses `Value::is_truthy`, which resolves a Deferred: a
        // row that is not there is falsy, as it is in Soli code.
        let Ok(nodes) = parse_template("<% if post %>some<% else %>none<% end %>") else {
            panic!("template should parse");
        };
        for (resolved, shown) in [
            (Value::Null, "none"),
            (Value::Bool(false), "none"),
            (Value::Int(0), "some"),
            (Value::Array(Rc::new(RefCell::new(vec![]))), "some"),
        ] {
            let data = make_hash(vec![("post", deferred_of(resolved))]);
            assert_eq!(render_nodes(&nodes, &data, None), Ok(shown.to_string()));
        }
    }

    #[test]
    fn for_loop_still_rejects_a_genuinely_uniterable_value() {
        // The deferred normalization must not soften the real error.
        let nodes = parse_template("<% for x in n %>y<% end %>").unwrap();
        let data = make_hash(vec![("n", Value::Int(3))]);
        let err = render_nodes(&nodes, &data, None).unwrap_err();
        assert!(
            err.to_lowercase().contains("cannot iterate over"),
            "was: {err}"
        );
    }

    #[test]
    fn test_render_literal() {
        let nodes = vec![TemplateNode::Literal("Hello World".to_string())];
        let data = make_hash(vec![]);
        let result = render_nodes(&nodes, &data, None).unwrap();
        assert_eq!(result, "Hello World");
    }

    #[test]
    fn test_render_output_escaped() {
        let Ok(nodes) = parse_template("<%= name %>") else {
            panic!("template should parse");
        };
        let data = make_hash(vec![("name", Value::String("<script>".into()))]);
        let result = render_nodes(&nodes, &data, None).unwrap();
        assert_eq!(result, "&lt;script&gt;");
    }

    #[test]
    fn test_render_output_raw() {
        let Ok(nodes) = parse_template("<%- html %>") else {
            panic!("template should parse");
        };
        let data = make_hash(vec![("html", Value::String("<b>bold</b>".into()))]);
        let result = render_nodes(&nodes, &data, None).unwrap();
        assert_eq!(result, "<b>bold</b>");
    }

    #[test]
    fn test_render_at_prefixed_var_falls_back_to_local() {
        // `@title` in a view has no class context — it should resolve to the
        // bare `title` local rather than erroring with "'this' outside of class".
        // Mirrors the lenient-vars mode the real Renderer enters during render.
        let _guard = crate::interpreter::executor::enter_template_lenient_vars();

        let nodes = parse_template("<%= @title %>|<%= title %>").unwrap();
        let data = make_hash(vec![("title", Value::String("Welcome".into()))]);
        let result = render_nodes(&nodes, &data, None).unwrap();
        assert_eq!(result, "Welcome|Welcome");

        // Member access and method calls through an `@ivar` work too.
        let user = make_hash(vec![("name", Value::String("Alice".into()))]);
        let nodes = parse_template("<%= @user.name %>|<%= @title.upcase %>").unwrap();
        let data = make_hash(vec![("user", user), ("title", Value::String("hi".into()))]);
        let result = render_nodes(&nodes, &data, None).unwrap();
        assert_eq!(result, "Alice|HI");

        // A missing `@ivar` yields Null (empty output), like any absent local.
        let nodes = parse_template("[<%= @missing %>]").unwrap();
        let result = render_nodes(&nodes, &make_hash(vec![]), None).unwrap();
        assert_eq!(result, "[]");
    }

    /// #633: `||=` (and the other compound assignments) on a name the
    /// template does not define panicked with "RefCell already borrowed": a
    /// layout's `<% heading ||= "MyApp" %>` answered 500 on every page that
    /// did not set `@heading`.
    #[test]
    fn compound_assignment_on_an_unset_template_name() -> Result<(), String> {
        let _guard = crate::interpreter::executor::enter_template_lenient_vars();
        let render = |source: &str, data: Value| -> Result<String, String> {
            let nodes = parse_template(source).map_err(|e| format!("{source}: {e:?}"))?;
            render_nodes(&nodes, &data, None).map_err(|e| format!("{source}: {e}"))
        };
        for (source, expected) in [
            ("<% heading ||= \"MyApp\" %><%= heading %>", "MyApp"),
            ("<% n ??= 3 %><% n += 1 %><%= n %>", "4"),
        ] {
            assert_eq!(render(source, make_hash(vec![]))?, expected, "{source}");
        }
        // A set value is kept.
        let data = make_hash(vec![("heading", Value::String("Posts".into()))]);
        assert_eq!(
            render("<% heading ||= \"MyApp\" %><%= heading %>", data)?,
            "Posts"
        );
        Ok(())
    }

    #[test]
    fn test_render_if_true() {
        let nodes = parse_template("<% if show %>visible<% end %>").unwrap();
        let data = make_hash(vec![("show", Value::Bool(true))]);
        let result = render_nodes(&nodes, &data, None).unwrap();
        assert_eq!(result, "visible");
    }

    #[test]
    fn test_render_if_false() {
        let nodes = parse_template("<% if show %>visible<% else %>hidden<% end %>").unwrap();
        let data = make_hash(vec![("show", Value::Bool(false))]);
        let result = render_nodes(&nodes, &data, None).unwrap();
        assert_eq!(result, "hidden");
    }

    #[test]
    fn test_render_for_loop() {
        let nodes = parse_template("<% for item in items %><%= item %><% end %>").unwrap();
        let items = Value::Array(Rc::new(RefCell::new(vec![
            Value::String("a".into()),
            Value::String("b".into()),
            Value::String("c".into()),
        ])));
        let data = make_hash(vec![("items", items)]);
        let result = render_nodes(&nodes, &data, None).unwrap();
        assert_eq!(result, "abc");
    }

    #[test]
    fn test_hash_access() {
        let nodes = parse_template("<%= user[\"name\"] %>").unwrap();
        let user = make_hash(vec![("name", Value::String("Alice".into()))]);
        let data = make_hash(vec![("user", user)]);
        let result = render_nodes(&nodes, &data, None).unwrap();
        assert_eq!(result, "Alice");
    }

    #[test]
    fn test_html_escape() {
        assert_eq!(
            html_escape("<script>alert('xss')</script>"),
            "&lt;script&gt;alert(&#x27;xss&#x27;)&lt;/script&gt;"
        );
    }

    #[test]
    fn test_html_escape_preserves_utf8() {
        assert_eq!(html_escape("café"), "café");
        assert_eq!(html_escape("日本語"), "日本語");
        assert_eq!(html_escape("🚀 rocket"), "🚀 rocket");
        assert_eq!(html_escape("<é> & \"ñ\""), "&lt;é&gt; &amp; &quot;ñ&quot;");
    }

    #[test]
    fn test_html_escape_borrows_when_clean() {
        let plain = "no special chars 日本語";
        match html_escape(plain) {
            Cow::Borrowed(s) => assert_eq!(s, plain),
            Cow::Owned(_) => panic!("expected borrowed Cow for clean input"),
        }
    }

    /// Every length up to three words, every start, one special at every
    /// place, among bytes that are one bit away from a special.
    #[test]
    fn test_next_html_special_finds_the_first_one() {
        for filler in [b'a', b'%', b'(', b'=', b'?', b'#', 0xA7, 0xBC, 0x00] {
            for len in 0..=40 {
                let mut bytes = vec![filler; len];
                for from in 0..=len {
                    assert_eq!(next_html_special(&bytes, from), None, "{filler} {len}");
                }
                for at in 0..len {
                    for special in *b"&<>\"'" {
                        bytes[at] = special;
                        for from in 0..=len {
                            let expected = (from <= at).then_some(at);
                            assert_eq!(next_html_special(&bytes, from), expected);
                        }
                    }
                    bytes[at] = filler;
                }
            }
        }
    }

    /// The byte-at-a-time escaper `escape_into` replaced: the reference its
    /// output must match byte for byte.
    fn reference_escape(s: &str) -> String {
        let mut out = String::new();
        for c in s.chars() {
            match c {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\'' => out.push_str("&#x27;"),
                _ => out.push(c),
            }
        }
        out
    }

    #[test]
    fn test_is_html_special_matches_exactly_five_bytes() {
        for b in 0..=255u8 {
            assert_eq!(
                is_html_special(b),
                matches!(b, b'&' | b'<' | b'>' | b'"' | b'\''),
                "byte {:#04x}",
                b
            );
        }
    }

    #[test]
    fn test_escape_into_matches_reference_across_block_boundaries() {
        // Every special at every offset of strings that straddle the 16-byte
        // block size, with multibyte text around it, plus runs of specials.
        let fillers = ["a", "é", "日", "🚀"];
        for filler in fillers {
            for len in 0..40 {
                for special in ['&', '<', '>', '"', '\'', 'x'] {
                    for at in 0..=len {
                        let mut s: String = filler.repeat(at);
                        s.push(special);
                        s.push_str(&filler.repeat(len - at));
                        let mut out = String::from("prefix:");
                        escape_into(&mut out, &s);
                        assert_eq!(out, format!("prefix:{}", reference_escape(&s)));
                        assert_eq!(html_escape(&s), reference_escape(&s));
                    }
                }
            }
        }
        let dense = "<>&\"'".repeat(13) + "tail" + &"'".repeat(17);
        let mut out = String::new();
        escape_into(&mut out, &dense);
        assert_eq!(out, reference_escape(&dense));
        let mut out = String::new();
        escape_into(&mut out, "");
        assert_eq!(out, "");
    }

    #[test]
    fn test_html_escape_borrows_long_clean_input() {
        let plain = "a clean paragraph with no specials, long enough for blocks. ".repeat(40);
        assert!(matches!(html_escape(&plain), Cow::Borrowed(_)));
        assert!(matches!(html_escape(&(plain.clone() + "'")), Cow::Owned(_)));
    }

    #[test]
    fn test_write_value_floats_match_display() {
        let floats = [
            0.0,
            -0.0,
            1.0,
            -1.5,
            6.02214,
            0.1 + 0.2,
            1e15,
            1e16,
            1e21,
            1e-7,
            123456789012345.0,
            1658206780088562.2,
            f64::MAX,
            f64::MIN_POSITIVE,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ];
        for n in floats {
            for escaped in [true, false] {
                let mut out = String::new();
                write_value_to_output(&Value::Float(n), escaped, &mut out);
                assert_eq!(out, format!("{}", n), "float {:?}", n);
            }
        }
    }

    #[test]
    fn test_write_value_symbol_escapes_and_decimal_writes_direct() {
        let mut out = String::new();
        write_value_to_output(&Value::Symbol("a<b>'c'".into()), true, &mut out);
        assert_eq!(out, ":a&lt;b&gt;&#x27;c&#x27;");
        let mut out = String::new();
        write_value_to_output(&Value::Symbol("a<b".into()), false, &mut out);
        assert_eq!(out, ":a<b");

        let decimal = Value::Decimal(crate::interpreter::value::DecimalValue(
            "-1234.50"
                .parse()
                .unwrap_or_else(|e| panic!("a decimal: {e}")),
            2,
        ));
        let mut expected = String::new();
        decimal.write_to_string(&mut expected);
        assert_eq!(expected, "-1234.50");
        for escaped in [true, false] {
            let mut out = String::new();
            write_value_to_output(&decimal, escaped, &mut out);
            assert_eq!(out, expected);
        }
        let datetime = Value::DateTime(
            1_700_000_000_000_000_000,
            crate::interpreter::value::DtZone::UTC,
        );
        let mut out = String::new();
        write_value_to_output(&datetime, true, &mut out);
        assert_eq!(out, "2023-11-14 22:13:20");
    }

    #[test]
    fn attr_output_escapes_once_in_views_and_loops() -> Result<(), String> {
        let data = make_hash(vec![(
            "value",
            Value::String(r#"é &amp; "O'Brien" <x>"#.into()),
        )]);
        let encoded = "é &amp;amp; &quot;O&#x27;Brien&quot; &lt;x&gt;";
        for src in [
            "<%= attr(value) %>",
            "<%= (attr(value)) %>",
            "<%- attr(value) %>",
            "<%= value %>",
            "<% for i in [1] %><%= attr(value) %><% end %>",
        ] {
            let view = format!(r#"<input value="{src}">"#);
            assert_eq!(
                render_nodes(&parse_template(&view)?, &data, None)?,
                format!(r#"<input value="{encoded}">"#),
                "{src}"
            );
        }
        Ok(())
    }

    #[test]
    fn attr_output_keeps_shadowed_calls_and_compositions_escaped() -> Result<(), String> {
        let data = make_hash(vec![("value", Value::String("<x>".into()))]);
        for (src, expected) in [
            (
                r#"<% let attr = fn(x) { x + "&" } %><%= attr(value) %>"#,
                "&lt;x&gt;&amp;",
            ),
            ("<%= attr(value) + value %>", "&amp;lt;x&amp;gt;&lt;x&gt;"),
            (
                "<% escaped = attr(value) %><%= escaped %>",
                "&amp;lt;x&amp;gt;",
            ),
        ] {
            assert_eq!(
                render_nodes(&parse_template(src)?, &data, None)?,
                expected,
                "{src}"
            );
        }
        Ok(())
    }

    #[test]
    fn test_escaped_output_tag_renders_entities() -> Result<(), String> {
        let nodes = parse_template("<p><%= title %></p>")?;
        let data = make_hash(vec![(
            "title",
            Value::String("O'Brien & \"Sons\" <ltd> — café".into()),
        )]);
        let result = render_nodes(&nodes, &data, None)?;
        assert_eq!(
            result,
            "<p>O&#x27;Brien &amp; &quot;Sons&quot; &lt;ltd&gt; — café</p>"
        );
        Ok(())
    }

    #[test]
    fn test_code_block_assignment() {
        let nodes =
            parse_template("<% let colors = [\"#D3CCFF\", \"#FF8C8C\"] %><%= colors %>").unwrap();
        let data = make_hash(vec![]);
        let result = render_nodes(&nodes, &data, None).unwrap();
        assert_eq!(result, "#D3CCFF, #FF8C8C");
    }

    #[test]
    fn test_code_block_for_loop() {
        let nodes = parse_template("<% let colors = [\"#D3CCFF\", \"#FF8C8C\"] %><% for color in colors %><%= color %><% end %>").unwrap();
        let data = make_hash(vec![]);
        let result = render_nodes(&nodes, &data, None).unwrap();
        assert_eq!(result, "#D3CCFF#FF8C8C");
    }

    #[test]
    fn each_do_block_renders_like_for() {
        // `<% xs.each do |x| %>` is tokenizer sugar for `<% for x in xs %>`.
        let items = || {
            Value::Array(Rc::new(RefCell::new(vec![
                Value::String("a".into()),
                Value::String("b".into()),
            ])))
        };
        let nodes = parse_template("<% items.each do |item| %>[<%= item %>]<% end %>").unwrap();
        let result = render_nodes(&nodes, &make_hash(vec![("items", items())]), None).unwrap();
        assert_eq!(result, "[a][b]");

        // Two-param form carries the index, mirroring `for item, i in items`.
        let nodes =
            parse_template("<% items.each do |item, i| %><%= i %>:<%= item %>;<% end %>").unwrap();
        let result = render_nodes(&nodes, &make_hash(vec![("items", items())]), None).unwrap();
        assert_eq!(result, "0:a;1:b;");
    }

    /// What `source` renders to, or its error, which no expected text equals.
    fn render_source(source: &str, data: &Value) -> String {
        parse_template(source)
            .and_then(|nodes| render_nodes(&nodes, data, None))
            .unwrap_or_else(|e| format!("error: {e}"))
    }

    /// Over a hash, `.each do |k, v|` gives the key and the value, as in a
    /// script; `for a, b in` stays the pair and its index.
    #[test]
    fn each_do_block_over_a_hash_gives_key_and_value() {
        let render = |source: &str| {
            let prices = make_hash(vec![("tea", Value::Int(3)), ("ink", Value::Int(4))]);
            let data = make_hash(vec![("prices", prices), ("k", Value::Int(9))]);
            render_source(source, &data)
        };
        assert_eq!(
            render("<% prices.each do |k, v| %><%= k %>=<%= v %>;<% end %><%= k %>"),
            "tea=3;ink=4;9"
        );
        assert_eq!(
            render("<% prices.each do |k, v| %><% next if v == 3 %><%= k %><% end %>"),
            "ink"
        );
        assert_eq!(
            render("<% for pair, i in prices %><%= i %><%= pair[0] %>;<% end %>"),
            "0tea;1ink;"
        );
        assert_eq!(render("<% {}.each do |k, v| %>x<% end %>"), "");
    }

    /// A hash is written as it prints, escaped by `<%= %>`.
    #[test]
    fn a_hash_is_written_as_its_text() {
        let render = |source: &str| {
            let user = make_hash(vec![("name", Value::String("<b>".into()))]);
            let data = make_hash(vec![("user", user)]);
            render_source(source, &data)
        };
        assert_eq!(render("<%= user %>"), "{name =&gt; &lt;b&gt;}");
        assert_eq!(render("<%- user %>"), "{name => <b>}");
        assert_eq!(render("<%= [user, 1] %>"), "{name =&gt; &lt;b&gt;}, 1");
        assert_eq!(render("<%= {} %>"), "{}");
    }

    #[test]
    fn test_render_for_loop_with_index() {
        let nodes = parse_template("<% for item, i in items %><%= i %><% end %>").unwrap();
        let items = Value::Array(Rc::new(RefCell::new(vec![
            Value::String("a".into()),
            Value::String("b".into()),
            Value::String("c".into()),
        ])));
        let data = make_hash(vec![("items", items)]);
        let result = render_nodes(&nodes, &data, None).unwrap();
        assert_eq!(result, "012");
    }

    #[test]
    fn test_content_for_captures_to_store_not_output() {
        use crate::template::content_store;
        let _frame = content_store::ensure_frame();

        let nodes = parse_template(
            "before<% content_for \"head\" do %><script src=\"/a.js\"></script><% end %>after",
        )
        .unwrap();
        let result = render_nodes(&nodes, &make_hash(vec![]), None).unwrap();
        assert_eq!(result, "beforeafter");
        assert_eq!(
            content_store::get("head").as_deref(),
            Some("<script src=\"/a.js\"></script>")
        );
    }

    #[test]
    fn test_content_for_appends_on_multiple_calls() {
        use crate::template::content_store;
        let _frame = content_store::ensure_frame();

        let nodes = parse_template(
            "<% content_for \"head\" do %>one<% end %><% content_for \"head\" do %>two<% end %>",
        )
        .unwrap();
        render_nodes(&nodes, &make_hash(vec![]), None).unwrap();
        assert_eq!(content_store::get("head").as_deref(), Some("onetwo"));
    }

    #[test]
    fn test_content_for_interpolation_escaped_once() {
        use crate::template::content_store;
        let _frame = content_store::ensure_frame();

        // `<%= %>` inside a capture escapes at capture time; the literal
        // markup around it stays raw.
        let nodes =
            parse_template("<% content_for \"head\" do %><b><%= label %></b><% end %>").unwrap();
        let data = make_hash(vec![("label", Value::String("<xss>".into()))]);
        render_nodes(&nodes, &data, None).unwrap();
        assert_eq!(
            content_store::get("head").as_deref(),
            Some("<b>&lt;xss&gt;</b>")
        );
    }

    #[test]
    fn test_content_for_sees_view_locals_and_loop_vars() {
        use crate::template::content_store;
        let _frame = content_store::ensure_frame();

        let nodes = parse_template(
            "<% for item in items %><% content_for \"list\" do %>[<%= item %>]<% end %><% end %>",
        )
        .unwrap();
        let items = Value::Array(Rc::new(RefCell::new(vec![
            Value::String("a".into()),
            Value::String("b".into()),
        ])));
        let data = make_hash(vec![("items", items)]);
        render_nodes(&nodes, &data, None).unwrap();
        assert_eq!(content_store::get("list").as_deref(), Some("[a][b]"));
    }

    #[test]
    fn test_yield_in_view_still_errors() {
        for src in ["<%= yield %>", "<%= yield \"head\" %>"] {
            let nodes = parse_template(src).unwrap();
            let err = render_nodes(&nodes, &make_hash(vec![]), None).unwrap_err();
            assert!(
                err.contains("outside of layout context"),
                "source {}: got {}",
                src,
                err
            );
        }
    }

    // --- form builder (form_with / csrf_field / button_to) ---------------

    /// The form builder is bytecode: a form renders on the view VM.
    fn render_form(src: &str, data: Vec<(&str, Value)>) -> String {
        crate::template::vm_template::tests::render_on_view_vm(src, &make_hash(data))
            .unwrap_or_else(|e| panic!("{src}: {e}"))
    }

    fn record_with_errors(pairs: Vec<(&str, Value)>, errors: Vec<(&str, &str)>) -> Value {
        let errs: Vec<Value> = errors
            .into_iter()
            .map(|(field, message)| {
                make_hash(vec![
                    ("field", Value::String(field.into())),
                    ("message", Value::String(message.into())),
                ])
            })
            .collect();
        let mut all = pairs;
        all.push(("_errors", Value::Array(Rc::new(RefCell::new(errs)))));
        make_hash(all)
    }

    #[test]
    fn form_with_get_form_has_no_csrf_or_method_override() {
        let html = render_form(
            "<% f = form_with(null, {\"url\": \"/search\", \"method\": \"get\"}) %><%- f.open() %><%- f.close() %>",
            vec![],
        );
        assert_eq!(html, "<form action=\"/search\" method=\"GET\"></form>");
    }

    #[test]
    fn form_with_post_embeds_csrf_token() {
        let html = render_form(
            "<% f = form_with(null, {\"url\": \"/posts\"}) %><%- f.open() %>",
            vec![],
        );
        assert!(html.starts_with("<form action=\"/posts\" method=\"POST\">"));
        assert!(
            html.contains("name=\"_csrf_token\" value=\""),
            "missing csrf field: {}",
            html
        );
    }

    #[test]
    fn form_with_patch_emits_method_override_field() {
        let html = render_form(
            "<% f = form_with(null, {\"url\": \"/posts/7\", \"method\": \"patch\"}) %><%- f.open() %>",
            vec![],
        );
        assert!(
            html.contains("<input type=\"hidden\" name=\"_method\" value=\"PATCH\">"),
            "missing _method override: {}",
            html
        );
    }

    #[test]
    fn form_with_extra_options_become_form_attributes() {
        let html = render_form(
            "<% f = form_with(null, {\"url\": \"/x\", \"multipart\": true, \"class\": \"stack\"}) %><%- f.open() %>",
            vec![],
        );
        assert!(html.contains("enctype=\"multipart/form-data\""), "{}", html);
        assert!(html.contains("class=\"stack\""), "{}", html);
    }

    #[test]
    fn text_field_prefills_value_and_escapes_it() {
        let record = make_hash(vec![("title", Value::String("a \"b\" <c>".into()))]);
        let html = render_form(
            "<% f = form_with(post, {\"url\": \"/posts\"}) %><%- f.text_field(\"title\") %>",
            vec![("post", record)],
        );
        assert!(
            html.contains(
                "type=\"text\" id=\"title\" name=\"title\" value=\"a &quot;b&quot; &lt;c&gt;\""
            ),
            "unexpected input html: {}",
            html
        );
    }

    #[test]
    fn password_field_never_prefills() {
        let record = make_hash(vec![("password", Value::String("secret".into()))]);
        let html = render_form(
            "<% f = form_with(user, {\"url\": \"/login\"}) %><%- f.password_field(\"password\") %>",
            vec![("user", record)],
        );
        assert!(!html.contains("secret"), "password leaked: {}", html);
        assert!(html.contains("type=\"password\""), "{}", html);
    }

    #[test]
    fn field_with_errors_gets_error_class_and_aria() {
        let record = record_with_errors(vec![], vec![("title", "cant be blank")]);
        let html = render_form(
            "<% f = form_with(post, {\"url\": \"/posts\"}) %><%- f.text_field(\"title\", {\"class\": \"input\"}) %><%- f.errors_for(\"title\") %>",
            vec![("post", record)],
        );
        assert!(html.contains("class=\"input field-error\""), "{}", html);
        assert!(html.contains("aria-invalid=\"true\""), "{}", html);
        assert!(
            html.contains("<span class=\"field-error-message\">cant be blank</span>"),
            "missing inline error: {}",
            html
        );
    }

    #[test]
    fn error_summary_lists_all_messages() {
        let record = record_with_errors(
            vec![],
            vec![("title", "can be blank"), ("body", "too short")],
        );
        let html = render_form(
            "<% f = form_with(post, {\"url\": \"/posts\"}) %><%- f.error_summary() %>",
            vec![("post", record)],
        );
        assert!(
            html.starts_with("<div class=\"form-errors\"><ul>"),
            "{}",
            html
        );
        assert!(html.contains("<li>Title can be blank</li>"), "{}", html);
        assert!(html.contains("<li>Body too short</li>"), "{}", html);
    }

    #[test]
    fn error_summary_empty_for_clean_record() {
        let record = make_hash(vec![("title", Value::String("ok".into()))]);
        let html = render_form(
            "<% f = form_with(post, {\"url\": \"/posts\"}) %>[<%- f.error_summary() %>]",
            vec![("post", record)],
        );
        assert_eq!(html, "[]");
    }

    #[test]
    fn select_marks_current_value_selected_and_supports_pairs() {
        // `[[` opens a nested array like any other pair of brackets (it was a
        // Lua-style raw string until that syntax was removed).
        let record = make_hash(vec![("status", Value::String("late".into()))]);
        let html = render_form(
            "<% f = form_with(rec, {\"url\": \"/x\"}) %><% choices = [[\"On time\", \"up\"], [\"Late\", \"late\"]] %><%- f.select(\"status\", choices) %>",
            vec![("rec", record)],
        );
        assert!(
            html.contains("<option value=\"up\">On time</option>"),
            "{}",
            html
        );
        assert!(
            html.contains("<option value=\"late\" selected>Late</option>"),
            "{}",
            html
        );
    }

    #[test]
    fn check_box_checked_from_bool_value() {
        let record = make_hash(vec![("published", Value::Bool(true))]);
        let html = render_form(
            "<% f = form_with(rec, {\"url\": \"/x\"}) %><%- f.check_box(\"published\") %>",
            vec![("rec", record)],
        );
        assert!(
            html.contains("name=\"published\" value=\"true\" checked"),
            "{}",
            html
        );
    }

    #[test]
    fn label_humanizes_field_name() {
        let html = render_form(
            "<% f = form_with(null, {\"url\": \"/x\"}) %><%- f.label(\"first_name\") %>",
            vec![],
        );
        assert_eq!(html, "<label for=\"first_name\">First name</label>");
    }

    #[test]
    fn button_to_delete_emits_override_csrf_and_confirm() {
        let html = render_form(
            "<%- button_to(\"Delete\", \"/posts/7\", {\"method\": \"delete\", \"confirm\": \"Sure?\"}) %>",
            vec![],
        );
        assert!(
            html.starts_with("<form action=\"/posts/7\" method=\"POST\">"),
            "{}",
            html
        );
        assert!(
            html.contains("<input type=\"hidden\" name=\"_method\" value=\"DELETE\">"),
            "{}",
            html
        );
        assert!(html.contains("name=\"_csrf_token\""), "{}", html);
        // `data-confirm`, not an inline `onclick`: the old form JavaScript-escaped
        // the message into a double-quoted attribute, so a quote in it closed the
        // attribute and opened a live event handler.
        assert!(
            html.ends_with("<button type=\"submit\" data-confirm=\"Sure?\">Delete</button></form>"),
            "{}",
            html
        );
    }

    #[test]
    fn form_with_block_wraps_body_in_open_close() {
        let record = make_hash(vec![("title", Value::String("Hi".into()))]);
        let html = render_form(
            "<% form_with(post, {\"url\": \"/posts\"}) do %><%- f.text_field(\"title\") %><% end %>",
            vec![("post", record)],
        );
        assert!(
            html.starts_with("<form action=\"/posts\" method=\"POST\">"),
            "{}",
            html
        );
        assert!(html.contains("name=\"_csrf_token\""), "{}", html);
        assert!(html.contains("value=\"Hi\""), "{}", html);
        assert!(html.ends_with("</form>"), "{}", html);
    }

    #[test]
    fn form_with_block_supports_named_var_and_output_tags() {
        // Rails-style: the opener reads naturally as an output tag; `-%>`
        // swallows the newline after each tag.
        let html = render_form(
            "<%- form_with(null, {\"url\": \"/search\", \"method\": \"get\"}) do |form| -%>\n<%- form.text_field(\"q\") -%>\n<%- end -%>\n",
            vec![],
        );
        assert_eq!(
            html,
            "<form action=\"/search\" method=\"GET\"><input type=\"text\" id=\"q\" name=\"q\"></form>"
        );
    }

    #[test]
    fn form_with_block_nests_inside_for() {
        let items = Value::Array(Rc::new(RefCell::new(vec![
            Value::String("a".into()),
            Value::String("b".into()),
        ])));
        let html = render_form(
            "<% for item in items %><% form_with(null, {\"url\": \"/x\", \"method\": \"get\"}) do %><%= item %><% end %><% end %>",
            vec![("items", items)],
        );
        assert_eq!(
            html,
            "<form action=\"/x\" method=\"GET\">a</form><form action=\"/x\" method=\"GET\">b</form>"
        );
    }

    #[test]
    fn form_with_block_missing_end_errors() {
        let err = parse_template("<% form_with(null) do %>never closed").unwrap_err();
        assert!(err.contains("Unclosed form_with block"), "got: {}", err);
    }

    #[test]
    fn trim_marker_swallows_following_newline() {
        let html = render_form(
            "<%= name -%>\nrest",
            vec![("name", Value::String("A".into()))],
        );
        assert_eq!(html, "Arest");
        // Without the marker the newline stays.
        let html = render_form(
            "<%= name %>\nrest",
            vec![("name", Value::String("A".into()))],
        );
        assert_eq!(html, "A\nrest");
    }

    #[test]
    fn fields_for_prefixes_names_and_prefills_nested_values() {
        let record = make_hash(vec![(
            "author",
            make_hash(vec![("name", Value::String("Ada".into()))]),
        )]);
        let html = render_form(
            "<% f = form_with(post, {\"url\": \"/x\"}) %><% af = f.fields_for(\"author\") %><%- af.label(\"name\") %><%- af.text_field(\"name\") %>",
            vec![("post", record)],
        );
        assert!(
            html.contains("<label for=\"author_name\">Name</label>"),
            "{}",
            html
        );
        assert!(
            html.contains(
                "<input type=\"text\" id=\"author_name\" name=\"author[name]\" value=\"Ada\">"
            ),
            "{}",
            html
        );
    }

    #[test]
    fn fields_for_block_binds_sub_builder_without_wrapping() {
        let record = make_hash(vec![(
            "author",
            make_hash(vec![("name", Value::String("Ada".into()))]),
        )]);
        let html = render_form(
            "<%- form_with(post, {\"url\": \"/x\"}) do |f| -%>\n<%- f.fields_for(\"author\") do |af| -%>\n<%- af.text_field(\"name\") -%>\n<%- end -%>\n<%- end -%>",
            vec![("post", record)],
        );
        assert!(
            html.contains("name=\"author[name]\" value=\"Ada\""),
            "{}",
            html
        );
        // Exactly one form tag pair — the fields_for block adds no wrapper.
        assert_eq!(html.matches("<form").count(), 1, "{}", html);
        assert_eq!(html.matches("</form>").count(), 1, "{}", html);
    }

    #[test]
    fn fields_for_with_index_and_deep_nesting() {
        let html = render_form(
            "<% f = form_with(null, {\"url\": \"/x\"}) %><% item = f.fields_for(\"items\", 0) %><%- item.text_field(\"sku\") %>",
            vec![],
        );
        assert!(
            html.contains("id=\"items_0_sku\" name=\"items[0][sku]\""),
            "{}",
            html
        );
    }

    #[test]
    fn select_multiple_appends_brackets_and_name_override_wins() {
        let html = render_form(
            "<% f = form_with(null, {\"url\": \"/x\"}) %><% choices = [\"a\", \"b\"] %><%- f.select(\"tags\", choices, {\"multiple\": true}) %><%- f.text_field(\"extra\", {\"name\": \"custom[key]\"}) %>",
            vec![],
        );
        assert!(
            html.contains("<select id=\"tags\" name=\"tags[]\" multiple>"),
            "{}",
            html
        );
        assert!(html.contains("name=\"custom[key]\""), "{}", html);
    }

    #[test]
    fn csrf_meta_tag_and_field_share_the_session_token() {
        let html = render_form("<%- csrf_meta_tag() %>|<%- csrf_field() %>", vec![]);
        let token_of = |marker: &str| {
            let start = html.find(marker).unwrap() + marker.len();
            html[start..start + 32].to_string()
        };
        let meta_token = token_of("content=\"");
        let field_token = token_of("value=\"");
        assert_eq!(meta_token, field_token);
        assert_eq!(meta_token.len(), 32);
    }

    #[test]
    fn js_escape_holds_in_every_kind_of_string_literal() {
        assert_eq!(js_escape("plain"), "plain");
        assert_eq!(js_escape("a'b\"c"), "a\\'b\\\"c");
        // A template literal: no backtick to close it, no `${` to run.
        assert_eq!(js_escape("`${alert(1)}`"), "\\x60\\x24{alert(1)}\\x60");
        // The script block cannot be closed, and the data is not turned
        // into HTML entities a script would show as they are.
        assert_eq!(js_escape("</script>&"), "\\x3c/script\\x3e\\x26");
        assert_eq!(js_escape("a\nb\u{2028}c"), "a\\nb\\u2028c");
    }
}
