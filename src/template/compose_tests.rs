//! Views, layouts, partials, components and slots put together, rendered as
//! production does (a component block is a frame of the page's VM) and as
//! `--dev` does (it renders on a VM of its own): both write the same page.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use super::{response_cache, TemplateCache};
use crate::interpreter::builtins::controller::registry;
use crate::interpreter::value::{Class, HashKey, HashPairs, Instance, NativeFunction, Value};

type Done = Result<(), Box<dyn std::error::Error>>;

/// An app's `views/` directory.
struct Site {
    _dir: tempfile::TempDir,
    cache: TemplateCache,
}

impl Site {
    fn new(files: &[(&str, &str)]) -> std::io::Result<Self> {
        let dir = tempfile::tempdir()?;
        for (name, source) in files {
            let path = dir.path().join(format!("{name}.html.slv"));
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, source)?;
        }
        let cache = TemplateCache::new(dir.path());
        Ok(Site { _dir: dir, cache })
    }

    /// `page` in its layout, the same in production and in `--dev`.
    fn page(&self, data: &Value) -> Result<String, String> {
        let layout = Some(Some("application"));
        let render = |dev: bool| {
            crate::serve::view_log::set_enabled(dev);
            crate::serve::template_warnings::set_enabled(dev);
            response_cache::reset_for_new_request();
            response_cache::clear_cache();
            let page = self.cache.render("page", data, layout);
            crate::serve::view_log::set_enabled(false);
            crate::serve::template_warnings::set_enabled(false);
            page.map(|page| without_dev_markers(&page))
        };
        let production = render(false)?;
        let dev = render(true)?;
        assert_eq!(production, dev, "--dev renders another page");
        Ok(production)
    }
}

fn without_dev_markers(page: &str) -> String {
    let mut out = String::new();
    let mut rest = page;
    while let Some(at) = rest.find("<!--solidev:") {
        out.push_str(&rest[..at]);
        rest = rest[at..].split_once("-->").map_or("", |(_, after)| after);
    }
    out + rest
}

fn text(value: &str) -> Value {
    Value::String(value.into())
}

fn data(pairs: &[(&str, Value)]) -> Value {
    let pairs: HashPairs = pairs
        .iter()
        .map(|(key, value)| (HashKey::String((*key).into()), value.clone()))
        .collect();
    Value::Hash(Rc::new(RefCell::new(pairs)))
}

/// The controller of the request, with these `@ivars`, until it drops.
struct Controller;

impl Controller {
    fn with(fields: &[(&str, Value)]) -> Self {
        let mut instance = Instance::new(Rc::new(Class {
            name: "PagesController".to_string(),
            ..Default::default()
        }));
        for (name, value) in fields {
            instance.fields.insert((*name).into(), value.clone());
        }
        registry::set_current_controller(Value::Instance(Rc::new(RefCell::new(instance))));
        Controller
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        registry::clear_current_controller();
    }
}

const LAYOUT: (&str, &str) = ("layouts/application", "<main><%= yield %></main>");
const PANEL: (&str, &str) = (
    "components/panel",
    "<p><%= yield %></p><% if content_for?(\"foot\") %><i><%= yield \"foot\" %></i><% end %>",
);

/// `<%= yield %>` in a partial or component wrote the controller's
/// `@content` as markup.
#[test]
fn yield_never_writes_the_controllers_content() -> Done {
    let attack = "<script>alert(1)</script>";
    let _controller = Controller::with(&[("content", text(attack))]);
    let site = Site::new(&[
        (
            "layouts/application",
            "<%= yield %><%- partial(\"note\") %>",
        ),
        ("_note", "[<%= yield %>]"),
        ("components/box", "(<%= yield %>)"),
        (
            "page",
            "<%- partial(\"note\") %><%- component(\"box\") %><%= render \"note\" %>\
             <%- component(\"box\", {\"content\": @content}) %>\
             <%- partial(\"note\", {\"content\": \"<b>\"}) %>\
             <% component \"box\" do %><b><%= @content %></b><% end %>",
        ),
    ])?;
    let escaped = "&lt;script&gt;alert(1)&lt;/script&gt;";
    // A controller's `render` gives the view its `@ivars` as data, and a
    // `render "note"` with no context hands that data on: escaped.
    assert_eq!(
        site.page(&data(&[("content", text(attack))]))?,
        format!("[]()[{escaped}]({escaped})[&lt;b&gt;](<b>{escaped}</b>)[]")
    );
    Ok(())
}

/// A component block in a layout wrote the page where its body goes, in
/// production.
#[test]
fn a_component_block_in_a_layout_writes_its_own_body() -> Done {
    let site = Site::new(&[
        (
            "layouts/application",
            "<% component \"panel\" do %>menu<% component \"panel\" do %>sub<% end %><% end %>\
             <%- partial(\"side\") %><main><%= yield %></main><%= yield \"head\" %>",
        ),
        (
            "_side",
            "<% component \"panel\" do |c| %>side<% c.slot(\"foot\") do %>end<% end %><% end %>",
        ),
        PANEL,
        ("page", "<% content_for \"head\" do %>H<% end %>PAGE"),
    ])?;
    assert_eq!(
        site.page(&data(&[]))?,
        "<p>menu<p>sub</p></p><p>side</p><i>end</i><main>PAGE</main>H"
    );
    Ok(())
}

/// The second panel wrote the first one's footer as well.
#[test]
fn a_slot_belongs_to_its_component() -> Done {
    let site = Site::new(&[
        LAYOUT,
        PANEL,
        (
            "components/card",
            "{<% component \"panel\" do |c| %><%= yield %><% c.slot(\"foot\") do %>inner<% end %>\
             <% end %><%= yield \"foot\" %>}",
        ),
        (
            "page",
            "<% for n in [1, 2] %><% component \"panel\" do |c| %><%= n %>\
             <% if n == 1 %><% c.slot(\"foot\") do %>f<%= n %><% end %><% end %><% end %><% end %>\
             <% component \"card\" do |c| %>x<% c.slot(\"foot\") do %>outer<% end %><% end %>\
             <% component \"panel\" do %>last<% end %>",
        ),
    ])?;
    assert_eq!(
        site.page(&data(&[]))?,
        "<main><p>1</p><i>f1</i><p>2</p>{<p>x</p><i>inner</i>outer}<p>last</p></main>"
    );
    Ok(())
}

/// A slot the block did not fill is empty: it was a 500.
#[test]
fn an_unfilled_slot_is_empty() -> Done {
    let site = Site::new(&[
        LAYOUT,
        (
            "components/panel",
            "<p><%= yield %></p><i><%= yield \"foot\" %></i>",
        ),
        (
            "page",
            "<% component \"panel\" do %>x<% end %><%- component(\"panel\") %>",
        ),
    ])?;
    assert_eq!(
        site.page(&data(&[]))?,
        "<main><p>x</p><i></i><p></p><i></i></main>"
    );
    Ok(())
}

/// What a component's body captures and the component does not read is the
/// layout's, from however deep.
#[test]
fn an_unread_capture_reaches_the_layout() -> Done {
    let site = Site::new(&[
        ("layouts/application", "<%= yield \"js\" %>|<%= yield %>"),
        PANEL,
        ("_row", "<% content_for \"js\" do %>r<% end %>row"),
        (
            "page",
            "<% component \"panel\" do %><% component \"panel\" do %>\
             <% content_for \"js\" do %>a<% end %><%- partial(\"row\") %><% end %><% end %>\
             <% content_for \"js\" do %>b<% end %>",
        ),
    ])?;
    assert_eq!(site.page(&data(&[]))?, "arb|<p><p>row</p></p>");
    Ok(())
}

/// `next` and `break` out of a block left its capture open, and the page
/// went into it.
#[test]
fn leaving_a_loop_from_a_block_keeps_the_page() -> Done {
    let site = Site::new(&[
        LAYOUT,
        PANEL,
        (
            "page",
            "a<% for n in [1, 2, 3, 4] %><% component \"panel\" do %><% next if n == 2 %>\
             <% break if n == 4 %><%= n %><% end %><% end %>\
             <% for n in [1, 2] %><% content_for \"x\" do %><% next if n == 1 %>c<% end %>\
             <% end %>z<% component \"panel\" do %>end<% end %>",
        ),
    ])?;
    assert_eq!(
        site.page(&data(&[]))?,
        "<main>a<p>1</p><p>3</p>z<p>end</p></main>"
    );
    Ok(())
}

/// The page's own errors leave the store as they found it.
#[test]
fn a_failed_component_leaves_nothing_behind() -> Done {
    let site = Site::new(&[
        LAYOUT,
        PANEL,
        (
            "page",
            "<% if bad %><% component \"panel\" do |c| %><% c.slot(\"foot\") do %>old<% end %>\
             <%= nil.boom %><% end %><% end %><% component \"panel\" do %>x<% end %>",
        ),
    ])?;
    assert!(site.page(&data(&[("bad", Value::Bool(true))])).is_err());
    assert_eq!(
        site.page(&data(&[("bad", Value::Bool(false))]))?,
        "<main><p>x</p></main>"
    );
    Ok(())
}

/// A page whose view reads something that changes on its own was kept for
/// as long as the worker lived.
#[test]
fn a_page_that_reads_outside_its_data_is_not_kept() -> Done {
    use crate::interpreter::builtins::template::{clear_view_helpers, register_view_helper};
    clear_view_helpers();
    let file = tempfile::NamedTempFile::new()?;
    std::fs::write(file.path(), "one")?;
    let read = "<%= File.read(path) %>";
    let site = Site::new(&[
        ("plain", "<%= path %>"),
        ("now", "<%= DateTime.now.to_unix %>"),
        ("read", read),
        ("part", "<%- partial(\"read\", {\"path\": path}) %>"),
        ("_read", read),
    ])?;
    let path = text(&file.path().to_string_lossy());
    let page = |view: &str| {
        response_cache::reset_for_new_request();
        site.cache
            .render(view, &data(&[("path", path.clone())]), Some(None))
    };
    let kept = |view: &str| -> Result<bool, String> {
        let path = site.cache.resolve_template_path(view)?;
        Ok(!response_cache::is_known_uncacheable(&path, None))
    };
    response_cache::clear_cache();
    page("plain")?;
    page("now")?;
    assert_eq!(page("read")?, "one");
    assert_eq!(page("part")?, "one");
    std::fs::write(file.path(), "two")?;
    assert_eq!(page("read")?, "two");
    assert_eq!(page("part")?, "two");
    assert!(kept("plain")?);
    assert!(!kept("now")? && !kept("read")? && !kept("part")?);

    // Through a helper of the app too.
    register_view_helper(
        "from_db".to_string(),
        Value::NativeFunction(NativeFunction::new("from_db", Some(0), |_| {
            crate::interpreter::builtins::http_class::block_on_db(async {});
            Ok(Value::Int(1))
        })),
    );
    crate::template::core_eval::reset_builtins_rc();
    let site = Site::new(&[("db", "<%= from_db() %>")])?;
    site.cache.render("db", &data(&[]), Some(None))?;
    let path = site.cache.resolve_template_path("db")?;
    let refused = response_cache::is_known_uncacheable(&path, None);
    clear_view_helpers();
    crate::template::core_eval::reset_builtins_rc();
    assert!(refused);
    Ok(())
}

/// Each name a view reads is a parameter of the function it compiles to:
/// there may be more of them than a call can pass.
#[test]
fn a_view_reads_hundreds_of_names() -> Done {
    let reads: String = (0..400).map(|i| format!("<%= name{i} %> ")).collect();
    let site = Site::new(&[LAYOUT, ("page", &reads)])?;
    let page = site.page(&data(&[
        ("name0", Value::Int(1)),
        ("name255", Value::Int(2)),
        ("name399", Value::Int(3)),
    ]))?;
    let shown: Vec<&str> = page.split_whitespace().collect();
    assert_eq!(shown, ["<main>1", "2", "3", "</main>"]);
    Ok(())
}

/// What the KV server of a test holds.
type Held = Arc<Mutex<HashMap<String, String>>>;

/// A KV server on this machine, for the component cache: `GET`, `SET` and an
/// `OK` for the rest. Returns its port and what it holds.
fn kv_server() -> std::io::Result<(u16, Held)> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let held = Arc::new(Mutex::new(HashMap::new()));
    let store = held.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let store = store.clone();
            // ignored: the client is gone
            std::thread::spawn(move || serve_kv(stream, &store).unwrap_or_default());
        }
    });
    Ok((port, held))
}

fn serve_kv(
    mut stream: std::net::TcpStream,
    store: &Mutex<HashMap<String, String>>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let number = |line: &str| line[1..].trim().parse::<usize>().unwrap_or(0);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let mut args = Vec::new();
        for _ in 0..number(&line) {
            line.clear();
            reader.read_line(&mut line)?;
            let mut arg = vec![0; number(&line) + 2];
            reader.read_exact(&mut arg)?;
            arg.truncate(arg.len() - 2);
            args.push(String::from_utf8_lossy(&arg).into_owned());
        }
        let Ok(mut store) = store.lock() else {
            return Ok(());
        };
        let reply = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["GET", key] => match store.get(key) {
                Some(value) => format!("${}\r\n{value}\r\n", value.len()),
                None => "$-1\r\n".to_string(),
            },
            ["SET", key, value, ..] => {
                store.insert(key.to_string(), value.to_string());
                "+OK\r\n".to_string()
            }
            _ => "+OK\r\n".to_string(),
        };
        stream.write_all(reply.as_bytes())?;
    }
}

/// `"cache": true` keyed a component by its data alone: a card reading
/// `@user` past its props was one visitor's, served to the next.
#[test]
fn a_cached_component_is_not_another_visitors() -> Done {
    use crate::interpreter::builtins::session::set_current_session_id;
    let (port, held) = kv_server()?;
    crate::interpreter::builtins::solikv::use_port_for_test(port);
    let kept = || held.lock().map(|held| held.len()).unwrap_or(0);

    let site = Site::new(&[
        ("components/plain", "<%= label %>"),
        ("components/card", "<%= label %>:<%= @user %>"),
        ("components/whole", "<%= locals[\"user\"] %>"),
        (
            "components/outer",
            "<%- component(\"card\", {\"label\": label, \"cache\": true}) %>",
        ),
        ("components/deep", "<%- partial(\"who\") %>"),
        (
            "components/block",
            "<% component(\"plain\", {\"label\": \"l\"}) do %><%= @user %><% end %>",
        ),
        (
            "components/slot",
            "<% if content_for?(\"x\") %><%= yield \"x\" %><% end %>",
        ),
        ("components/session", "<%= session_get(\"name\").nil? %>"),
        ("_who", "<%= @user %>"),
        (
            "page",
            "<%- component(name, {\"label\": \"l\", \"cache\": true}) %>",
        ),
    ])?;
    let render = |name: &str, user: &str| {
        let _controller = Controller::with(&[("user", text(user))]);
        response_cache::reset_for_new_request();
        response_cache::clear_cache();
        site.cache
            .render("page", &data(&[("name", text(name))]), Some(None))
    };

    // What depends on nothing but its data is kept, once for everybody.
    for user in ["ann", "bob"] {
        assert_eq!(render("plain", user)?, "l");
        assert_eq!(kept(), 1);
    }
    for user in ["ann", "bob", "ann"] {
        assert_eq!(render("card", user)?, format!("l:{user}"));
        assert_eq!(render("whole", user)?, user);
        assert_eq!(render("outer", user)?, format!("l:{user}"));
        assert_eq!(render("deep", user)?, user);
        assert_eq!(render("block", user)?, "l");
        assert_eq!(render("slot", user)?, "");
        set_current_session_id(None);
        assert_eq!(render("session", user)?, "true");
    }
    // Once per user for those that read `@user` themselves; not at all for
    // those that reach the request another way.
    let mut names = Vec::new();
    if let Ok(held) = held.lock() {
        for key in held.keys() {
            let name = key.split("component:").nth(1).unwrap_or(key);
            names.push(name.split(':').next().unwrap_or(name).to_string());
        }
    }
    names.sort();
    assert_eq!(
        names,
        ["block", "block", "card", "card", "plain", "whole", "whole"]
    );

    // And they are read back: change what is held, and it is served.
    if let Ok(mut held) = held.lock() {
        for html in held.values_mut() {
            *html = "\"held\"".to_string();
        }
    }
    assert_eq!(render("card", "ann")?, "held");
    Ok(())
}
