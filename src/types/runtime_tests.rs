//! The checker's tests that need the runtime behind it (its globals, the method
//! registry): `soli-types` alone has neither, and left them ignored as
//! "covered in solilang", where nothing covered them.

use super::runtime_globals::runtime_globals;
use super::xml_classes::xml_classes;
use super::TypeChecker;

fn check(source: &str) -> Result<(), String> {
    crate::install_runtime_hooks();
    let tokens = crate::lexer::Scanner::new(source)
        .scan_tokens()
        .map_err(|e| e.to_string())?;
    let program = crate::parser::Parser::new(tokens)
        .parse()
        .map_err(|e| e.to_string())?;
    TypeChecker::new().check(&program).map_err(|errs| {
        errs.iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("; ")
    })
}

fn accepts(source: &str) {
    if let Err(e) = check(source) {
        panic!("{source:?} should type-check: {e}");
    }
}

fn refuses(source: &str) {
    assert!(check(source).is_err(), "{source:?} should be refused");
}

#[test]
fn building_mutating_and_serialising() {
    accepts(
        "doc = Xml.document(\"rss\", version: \"2.0\")\n\
         channel = doc.root.add(\"channel\")\n\
         channel.add(\"title\", \"News & views\")\n\
         [1, 2].each do |i|\n  item = channel.add(\"item\", id: i)\n  item.add(\"title\", \"P#{i}\")\n  \
         item.add(\"link\", \"u\", rel: \"alternate\", type: \"text/html\")\n  item.add_cdata(\"<b/>\")\nend\n\
         let xml: String = doc.to_xml(indent: 2)\n\
         let compact: String = doc.to_xml\n\
         let same: String = doc.to_s\n\
         let bare: XmlDocument = Xml.document\n\
         el = Xml.element(\"a\", [\"t\", Xml.element(\"b\")], {\"x\": 1})\n\
         el.children[0].remove\n\
         el.prepend(\"s\")\n\
         el.append(Xml.element(\"c\"))\n\
         el.children[0].insert_before(\"x\")\n\
         el.children[0].insert_after(Xml.element(\"d\"))\n\
         el.children[0].replace(Xml.element(\"e\"))\n\
         el.add_text(\"t\")\n\
         el.add_comment(\"c\")\n\
         el.add_pi(\"php\", \"echo 1\")\n\
         old = el.remove_attribute(\"x\")\n\
         copy = el.dup\n\
         el[\"id\"] = 1\n\
         el[\"id\"] = nil\n\
         el.set(\"k\", \"v\")\n\
         el.text = \"new\"\n\
         el.name = \"renamed\"\n\
         print(xml, compact, same, bare, old, copy == el)\n",
    );
}

/// #679: `xs.last(2)` was refused with "Cannot call non-function type
/// 'Int'" — the bare element type was called.
#[test]
fn first_and_last_take_a_count_and_read_bare_as_the_element() {
    accepts("xs = [1, 2, 3]\nprint(xs.last(2).length + xs.first(1)[0])\n");
    accepts("xs = [1, 2, 3]\nprint(xs.last + xs.first + 1)\n");
    accepts("xs = [1, 2, 3]\nprint(xs.last() + 1)\n");
}

#[test]
fn a_bare_to_i_is_the_int_it_returns() {
    accepts("x = \"12\".to_i + 1\nprint(x)\n");
    accepts("y = \"12\".to_i\nprint(y + 1)\n");
    accepts("print(\"12\".to_int + 1)\n");
    accepts("let n: Int = \"12\".to_i\nprint(n)\n");
}

#[test]
fn other_string_methods_with_optional_arguments_read_bare() {
    accepts("print(\"a b\".split[0] + \"!\")\n");
    accepts("print(\"a,b\".split(\",\")[0] + \"!\")\n");
    accepts("let s: String = \"a_b\".camelize\nprint(s)\n");
    accepts("let s: String = \"a_b\".camelize(true)\nprint(s)\n");
    accepts("let s: String = \"aab\".squeeze\nprint(s)\n");
    accepts("let s: String = \"aab\".squeeze(\"a\")\nprint(s)\n");
    // The runtime reads the piped-into member bare: `"a,b".split` is
    // already an Array, so both engines raise "Cannot call non-function
    // value".
    refuses("print(\",\" |> \"a,b\".split())\n");
    refuses("print(16 |> \"ff\".to_i())\n");
    // A method the runtime does not call bare still takes the piped value.
    accepts("print(\"a\" |> \"ab\".starts_with?())\n");
}

#[test]
fn array_methods_with_optional_arguments_read_bare() {
    for method in [
        "sort",
        "reverse",
        "uniq",
        "compact",
        "compact_blank",
        "flatten",
        "shuffle",
        "all",
        "rotate",
    ] {
        accepts(&format!("print([2, 1].{method}[0] + 1)\n"));
        accepts(&format!("print([2, 1].{method}()[0] + 1)\n"));
    }
    accepts("print([2, 1].sort(fn(a, b) { a - b })[0] + 1)\n");
    accepts("print([1, 2, 3].rotate(2)[0] + 1)\n");
    accepts("print([[1], [2]].flatten(1).length)\n");
    accepts("print([1, 2].count + 1)\n");
    accepts("print([1, 2].count(fn(x) { x > 1 }) + 1)\n");
    accepts("print([1, 2].count { |x| x > 1 } + 1)\n");
}

/// Bare, `each_with_index` answers `[item, index]` pairs, not the
/// receiver it answers when given a block.
#[test]
fn a_bare_each_with_index_is_the_pairs() {
    accepts("print([5, 6].each_with_index[0][1] + 1)\n");
    accepts("print([5, 6].each_with_index.map { |pair| pair[1] })\n");
    accepts("[5, 6].each_with_index do |x, i|\n  print(x + i)\nend\n");
}

/// Every native the runtime registers on the four classes has a
/// signature here — not the parameterless `Any` that
/// `absorb_runtime_globals` gives a verb nobody modelled — and nothing is
/// modelled that the runtime does not have. `new` (which refuses) and the
/// hidden constructor are left to the runtime.
#[test]
fn every_native_is_modelled_and_nothing_else() {
    crate::install_runtime_hooks();
    let classes = xml_classes();
    for global in runtime_globals() {
        let Some(class) = classes.iter().find(|c| c.name == global.name) else {
            continue;
        };
        let verbs = global.class_verbs.as_ref().expect("a class");
        let mut runtime: Vec<&str> = verbs
            .iter()
            .map(String::as_str)
            .filter(|v| !matches!(*v, "new" | "__construct__"))
            .collect();
        runtime.sort_unstable();
        let mut modelled: Vec<&str> = class.methods.keys().map(String::as_str).collect();
        modelled.sort_unstable();
        assert_eq!(modelled, runtime, "{}", global.name);
    }
    for name in ["Xml", "XmlNode", "XmlDocument", "XmlReader"] {
        assert!(
            runtime_globals().iter().any(|g| g.name == name),
            "{name} is no runtime global"
        );
    }
}

/// A zero-parameter signature here is a native the runtime runs bare,
/// and a native it runs bare either takes no parameter here or is typed
/// as its call when read bare (`runtime_calls_bare`).
#[test]
fn zero_parameter_signatures_are_the_natives_run_bare() {
    use super::hooks::runtime_calls_bare;
    crate::install_runtime_hooks();
    for class in xml_classes() {
        for (name, method) in &class.methods {
            if method.params.is_empty() {
                assert!(
                    runtime_calls_bare(&class.name, name, method.is_static),
                    "{}.{name} is declared without parameters but is not run bare",
                    class.name
                );
            }
        }
    }
    assert!(runtime_calls_bare("XmlNode", "to_xml", false));
    assert!(runtime_calls_bare("Xml", "document", true));
    assert!(!runtime_calls_bare("Xml", "parse", true));
    assert!(!runtime_calls_bare("XmlNode", "get", false));
}

#[test]
fn datetime_format_accepts_an_optional_locale() {
    accepts(r#"print(DateTime.parse("2024-01-15T12:30:00+02:00").format("%A"))"#);
    accepts(r#"print(DateTime.parse("2024-01-15T12:30:00+02:00").format("%A", "fr"))"#);
    refuses(r#"print(DateTime.parse("2024-01-15T12:30:00+02:00").format("%A", 1))"#);
}
