//! The score engraver's builtins.
//!
//! `score()` and the score editor of the catalogue (`eui_builders_score.sl`),
//! and an application that engraves on its server, call eui-score through
//! these doors. The engraver itself is the application's WebAssembly module
//! (`engraver.rs`, `soli.toml` `[eui] score_wasm`): it is built at the app's
//! own eui-score pin, so a fix to the engraver ships with the app, without
//! a Soli release.
//!
//! - `eui_score_layout(src, width, layout)` engraves and answers what a view
//!   reads to place things and hit-test them: the systems, their pages and
//!   tops, and each bar's items with their numbers, x and heads. The
//!   engraving itself stays in the engraver, keyed by its source and layout.
//! - `eui_score_bands(laid, sp, opts, total)` draws a page of it as bands,
//!   one canvas each (`score_bands`), with `opts["marks"]` lighting items.
//! - `eui_score_midi(src, opts)` and `eui_score_pdf(src, title)` write the
//!   files.
//! - `eui_score_parse(src)` reads a source back for an editor: its header,
//!   staves (events, props, lyrics), groups and the first staff's events,
//!   under the names the catalogue's reader gave them.
//!
//! A source the engraver cannot set is refused with the engraver's message,
//! "score: … (at character N)": `eui_score_layout` answers it as
//! `{"error": message}`, which the catalogue throws as the Soli engraver
//! throws it — a native function's error would carry the call's position
//! after it, and the editor shows the message to the person. The other
//! three fail with it as an error; `eui_score_parse` answers it as `eui_score_layout`
//! does.

use std::collections::HashMap;

use serde_json::{json, Value as Json};

use super::engraver;
use crate::interpreter::value::{
    hash_from_pairs, hash_get_value, json_to_value, value_to_json, Value,
};

fn num(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Int(n)) => Some(*n as f64),
        Some(Value::Float(f)) => Some(*f),
        _ => None,
    }
}

fn get(h: &Value, key: &str) -> Option<Value> {
    match h {
        Value::Hash(pairs) => hash_get_value(&pairs.borrow(), &Value::String(key.into())).cloned(),
        _ => None,
    }
}

fn string_arg(args: &[Value], at: usize, what: &str) -> Result<String, String> {
    match args.get(at) {
        Some(Value::String(s)) => Ok(s.to_string()),
        other => Err(format!(
            "{what} expects a string, got {}",
            other.map_or("nothing".to_string(), |v| v.type_name().to_string())
        )),
    }
}

fn array(xs: Vec<Value>) -> Value {
    Value::Array(std::rc::Rc::new(std::cell::RefCell::new(xs)))
}

/// A layout hash as the engraver reads it: its numbers and flags, as given.
fn layout_json(v: &Value) -> Json {
    match v {
        Value::Hash(_) => value_to_json(v).unwrap_or(Json::Null),
        _ => Json::Null,
    }
}

/// `eui_score_layout(src, width, layout)`.
pub fn layout(args: &[Value]) -> Result<Value, String> {
    let src = string_arg(args, 0, "eui_score_layout()")?;
    let width = num(args.get(1)).ok_or("eui_score_layout() expects a width in staff spaces")?;
    let laid = args.get(2).cloned().unwrap_or(Value::Null);
    let answer = engraver::call(
        &json!({"fn": "layout", "src": src, "width": width, "layout": layout_json(&laid)}),
    )?;
    if let Some(message) = answer.get("error").and_then(Json::as_str) {
        return Ok(hash_from_pairs([("error", Value::String(message.into()))]));
    }
    let field = |k: &str| json_to_value(answer.get(k).cloned().unwrap_or(Json::Null));
    Ok(hash_from_pairs([
        ("native", Value::Bool(true)),
        ("src", Value::String(src.into())),
        ("width_ss", Value::Float(width)),
        ("layout", laid),
        ("systems", field("systems")?),
        ("pages", field("pages")?),
        ("height", field("height")?),
        ("width", field("width")?),
        ("left", field("left")?),
        ("paper", field("paper")?),
        // With `"fit": true` in the layout, the paper the score is laid on,
        // as the PDF prints it (#1267); nil otherwise, or from a module
        // before it.
        ("sheet", field("sheet")?),
    ]))
}

/// A path from the engraver (`[1, x, y, w, h]` or `[5, cmd, args…]`, its
/// coordinates written as floats, an outline's commands as ints) in an
/// ink: `[1, ink, x, y, w, h, 0]`, `[5, ink, cmd, args…]`.
fn path_value(p: &Json, ink: &Value) -> Result<Value, String> {
    let parts = p
        .as_array()
        .ok_or("score: the engraver answered a path that is not a list")?;
    let rect = parts.first().and_then(Json::as_i64) == Some(1);
    let mut out = Vec::with_capacity(parts.len() + 2);
    for (k, v) in parts.iter().enumerate() {
        out.push(json_to_value(v.clone())?);
        if k == 0 {
            out.push(ink.clone());
        }
    }
    if rect {
        out.push(Value::Int(0));
    }
    Ok(array(out))
}

/// The engraver's bands, `[{y, h, paths, ranges}]`, as `eui_score_bands`
/// answers them: `paths` in `ink`, and `lit`, the paths of the items `marks`
/// names, in their colours.
fn bands_value(bands: &Json, ink: &Value, marks: &HashMap<String, Value>) -> Result<Value, String> {
    let mut out = Vec::new();
    for bd in bands.as_array().map_or(&[][..], Vec::as_slice) {
        let paths = bd
            .get("paths")
            .and_then(Json::as_array)
            .map_or(&[][..], Vec::as_slice);
        let mut lit = Vec::new();
        for range in bd
            .get("ranges")
            .and_then(Json::as_array)
            .map_or(&[][..], Vec::as_slice)
        {
            let r: Vec<u64> = range
                .as_array()
                .map_or(Vec::new(), |r| r.iter().filter_map(Json::as_u64).collect());
            let [item, start, end] = r[..] else { continue };
            if let Some(colour) = marks.get(&item.to_string()) {
                for p in paths.iter().take(end as usize).skip(start as usize) {
                    lit.push(path_value(p, colour)?);
                }
            }
        }
        let drawn = paths
            .iter()
            .map(|p| path_value(p, ink))
            .collect::<Result<Vec<_>, _>>()?;
        out.push(hash_from_pairs([
            (
                "y",
                Value::Int(bd.get("y").and_then(Json::as_i64).unwrap_or(0)),
            ),
            (
                "h",
                Value::Int(bd.get("h").and_then(Json::as_i64).unwrap_or(0)),
            ),
            ("paths", array(drawn)),
            ("lit", array(lit)),
        ]));
    }
    Ok(array(out))
}

/// `eui_score_bands(laid, sp, opts, total)`: `laid` is what
/// `eui_score_layout` answered; `opts` takes "colour", "marks" (an item's
/// number, as a string, to the role it is lit in) and "page_index". Each
/// band answers its `paths` in the plain ink and, apart, a copy of its lit
/// items' paths in their colours (`lit`), which the catalogue lays over it:
/// the playhead changes `lit` and leaves the band as it was.
pub fn bands(args: &[Value]) -> Result<Value, String> {
    let laid = args.first().cloned().unwrap_or(Value::Null);
    let src = match get(&laid, "src") {
        Some(Value::String(s)) => s.to_string(),
        _ => return Err("eui_score_bands() expects what eui_score_layout() answered".into()),
    };
    let width = num(get(&laid, "width_ss").as_ref()).unwrap_or(75.0);
    let layout = layout_json(&get(&laid, "layout").unwrap_or(Value::Null));
    let sp = num(args.get(1)).ok_or("eui_score_bands() expects px a staff space")?;
    let opts = args.get(2).cloned().unwrap_or(Value::Null);
    let total = num(args.get(3)).unwrap_or(0.0) as i64;
    let ink = get(&opts, "colour").unwrap_or_else(|| Value::String("text.default".into()));
    let page = num(get(&opts, "page_index").as_ref())
        .unwrap_or(0.0)
        .max(0.0) as usize;
    let marks: HashMap<String, Value> = match get(&opts, "marks") {
        Some(Value::Hash(pairs)) => pairs
            .borrow()
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
        _ => HashMap::new(),
    };
    let bands = engraver::call(&json!({
        "fn": "bands", "src": src, "width": width, "layout": layout, "sp": sp, "page": page, "total": total
    }))?;
    bands_value(&bands, &ink, &marks)
}

/// `eui_score_midi(src, opts)`: "bpm" and "beat" for a source with no
/// `\tempo`, "program" for a staff that names no instrument.
pub fn midi(args: &[Value]) -> Result<Value, String> {
    let src = string_arg(args, 0, "eui_score_midi()")?;
    let opts = args.get(1).cloned().unwrap_or(Value::Null);
    let mut request = json!({"fn": "midi", "src": src});
    for key in ["bpm", "beat", "program"] {
        if let Some(n) = num(get(&opts, key).as_ref()) {
            request[key] = json!(n);
        }
    }
    let bytes = engraver::call(&request)?;
    Ok(array(
        bytes
            .as_array()
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .map(|b| Value::Int(b.as_i64().unwrap_or(0)))
            .collect(),
    ))
}

/// `eui_score_pdf(src, title)`: the A4 pages; `title` for a source whose
/// header names none.
pub fn pdf(args: &[Value]) -> Result<Value, String> {
    let src = string_arg(args, 0, "eui_score_pdf()")?;
    let title = match args.get(1) {
        Some(Value::String(s)) => s.to_string(),
        _ => String::new(),
    };
    let file = engraver::call(&json!({"fn": "pdf", "src": src, "title": title}))?;
    Ok(Value::String(file.as_str().unwrap_or_default().into()))
}

/// `eui_score_parse(src)`: what the source says, or `{"error": message}` for
/// what the engraver refuses. A module older than the door's `parse` says
/// so, rather than "no function".
pub fn parse(args: &[Value]) -> Result<Value, String> {
    let src = string_arg(args, 0, "eui_score_parse()")?;
    let answer = engraver::call(&json!({"fn": "parse", "src": src})).map_err(|e| {
        if e.contains("no function") {
            "eui_score_parse(): this engraver module cannot read a source back (eui-score-server before `parse`); rebuild it at a newer eui".to_string()
        } else {
            e
        }
    })?;
    if let Some(message) = answer.get("error").and_then(Json::as_str) {
        return Ok(hash_from_pairs([("error", Value::String(message.into()))]));
    }
    json_to_value(answer)
}

/// `eui_math(src, opts)`: a formula typeset by the engraver module's math
/// engine (eui-math, #1261). `opts`: `display` (a block, or within a line),
/// `size` (the em, in px or pt), `colour` (the ink of its paths). Answers
/// `{width, height, depth, paths, svg}` — the baseline `height` from the
/// top, the paths as a canvas takes them, the SVG for a PDF — or
/// `{error: "math: … (at character N)"}`.
pub fn math(args: &[Value]) -> Result<Value, String> {
    let src = string_arg(args, 0, "eui_math()")?;
    let opts = args.get(1).cloned().unwrap_or(Value::Null);
    let display = matches!(get(&opts, "display"), Some(Value::Bool(true)));
    let size = num(get(&opts, "size").as_ref()).unwrap_or(16.0);
    let ink = get(&opts, "colour").unwrap_or_else(|| Value::String("text.default".into()));
    let answer = engraver::call(&json!({"fn": "math", "src": src, "display": display, "size": size})).map_err(|e| {
        if e.contains("no function") {
            "eui_math(): this engraver module has no math engine (eui-score-server before `math`); rebuild it at a newer eui".to_string()
        } else {
            e
        }
    })?;
    if let Some(message) = answer.get("error").and_then(Json::as_str) {
        return Ok(hash_from_pairs([("error", Value::String(message.into()))]));
    }
    let paths = answer
        .get("paths")
        .and_then(Json::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|p| path_value(p, &ink))
        .collect::<Result<Vec<_>, _>>()?;
    let field = |k: &str| json_to_value(answer.get(k).cloned().unwrap_or(Json::Null));
    Ok(hash_from_pairs([
        ("width", field("width")?),
        ("height", field("height")?),
        ("depth", field("depth")?),
        ("paths", array(paths)),
        ("svg", field("svg")?),
    ]))
}
