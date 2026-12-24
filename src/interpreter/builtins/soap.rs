//! SOAP built-in class for SoliLang.
//!
//! Provides the SOAP class with static methods for making SOAP calls:
//! - SOAP.call(url, action, envelope) -> Hash
//! - SOAP.call(url, action, envelope, headers) -> Hash
//! - SOAP.wrap(body, namespace?) -> String
//! - SOAP.parse(response) -> Hash

use crate::interpreter::call_shape::CallShape;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::interpreter::builtins::http_class::{
    get_user_http_client, header_map_pairs, read_capped_text_async, response_headers_hash,
    validate_url_for_ssrf,
};
use crate::interpreter::environment::Environment;
use crate::interpreter::value::{Class, HashKey, HashPairs, NativeFunction, Value};
use crate::serve::get_tokio_handle;

/// Default SOAP 1.1 namespace
const SOAP11_NS: &str = "http://schemas.xmlsoap.org/soap/envelope/";

pub fn register_soap_class(env: &mut Environment) {
    let mut soap_static_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();

    // SOAP.call(url, action, envelope) or SOAP.call(url, action, envelope, headers)
    soap_static_methods.insert(
        "call".to_string(),
        Rc::new(NativeFunction::new("SOAP.call", Some(3), |args| {
            if args.len() < 3 {
                return Err(
                    "SOAP.call() requires at least 3 arguments: url, action, envelope".to_string(),
                );
            }

            let url = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "SOAP.call() expects string URL, got {}",
                        other.type_name()
                    ))
                }
            };

            validate_url_for_ssrf(&url)?;

            let action = match &args[1] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "SOAP.call() expects string action, got {}",
                        other.type_name()
                    ))
                }
            };

            let envelope = match &args[2] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "SOAP.call() expects string envelope, got {}",
                        other.type_name()
                    ))
                }
            };

            let mut headers: Vec<(String, String)> = vec![
                (
                    "Content-Type".to_string(),
                    "text/xml; charset=utf-8".to_string(),
                ),
                ("SOAPAction".to_string(), format!("\"{}\"", action)),
            ];

            if args.len() > 3 {
                if let Value::Hash(h) = &args[3] {
                    for (k, v) in h.borrow().iter() {
                        if let HashKey::String(key) = k {
                            let value_str = match v {
                                Value::String(s) => s.clone(),
                                _ => format!("{}", v).into(),
                            };
                            headers.push((key.clone().to_string(), value_str.to_string()));
                        }
                    }
                }
            }

            match get_tokio_handle() {
                Some(rt) => {
                    let client = get_user_http_client().clone();
                    let fut = async move {
                        let mut request = client.post(&*url);

                        for (key, value) in &headers {
                            request = request.header(key.as_str(), value.as_str());
                        }

                        // Logged and traced like `HTTP.*`: a `traceparent` goes
                        // out with the envelope when tracing is on.
                        let resp = crate::interpreter::builtins::http_class::send_logged(
                            "POST",
                            &url,
                            request.body(envelope.to_string()),
                        )
                        .await?;

                        let status = resp.status().as_u16();
                        let status_text =
                            resp.status().canonical_reason().unwrap_or("").to_string();

                        let resp_headers = response_headers_hash(header_map_pairs(resp.headers()));

                        let body = read_capped_text_async(resp).await?;

                        let parsed_xml = parse_xml_to_value(&body).unwrap_or(Value::Null);

                        let mut result: HashPairs = HashPairs::default();
                        result.insert(HashKey::String("status".into()), Value::Int(status as i64));
                        result.insert(
                            HashKey::String("status_text".into()),
                            Value::String(status_text.into()),
                        );
                        result.insert(
                            HashKey::String("headers".into()),
                            Value::Hash(Rc::new(RefCell::new(resp_headers))),
                        );
                        result.insert(HashKey::String("body".into()), Value::String(body.into()));
                        result.insert(HashKey::String("parsed".into()), parsed_xml);

                        Ok::<Value, String>(Value::Hash(Rc::new(RefCell::new(result))))
                    };
                    // The edge (wasm32) has no coroutines: it blocks, as before.
                    #[cfg(not(target_arch = "wasm32"))]
                    if crate::serve::coroutine::can_yield() {
                        return crate::serve::coroutine::drive(&rt, fut);
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    crate::serve::coroutine::note_blocking_wait();
                    rt.block_on(fut)
                }
                _ => Ok(spawn_soap_future(
                    url.to_string(),
                    headers,
                    envelope.to_string(),
                )),
            }
        })),
    );

    // SOAP.wrap(body, namespace?) -> String
    soap_static_methods.insert(
        "wrap".to_string(),
        Rc::new(NativeFunction::checked(
            "SOAP.wrap",
            CallShape::up_to(3).options(2, "escape:Bool"),
            |args| {
                let body = match &args[0] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "SOAP.wrap() expects string body, got {}",
                            other.type_name()
                        ))
                    }
                };

                let namespace = if args.len() > 1 {
                    match &args[1] {
                        Value::String(s) => s.clone(),
                        Value::Null => SOAP11_NS.to_string().into(),
                        other => {
                            return Err(format!(
                                "SOAP.wrap() expects a string namespace, got {}",
                                other.type_name()
                            ))
                        }
                    }
                } else {
                    SOAP11_NS.to_string().into()
                };

                let escape_body = if args.len() > 2 {
                    if let Value::Hash(opts) = &args[2] {
                        let opts = opts.borrow();
                        opts.get(&HashKey::String("escape".into()))
                            .map(|v| matches!(v, Value::Bool(true)))
                            .unwrap_or(false)
                    } else {
                        false
                    }
                } else {
                    false
                };

                let safe_body = if escape_body {
                    let mut result = String::new();
                    for c in body.chars() {
                        match c {
                            '<' => result.push_str("&lt;"),
                            '>' => result.push_str("&gt;"),
                            '&' => result.push_str("&amp;"),
                            '"' => result.push_str("&quot;"),
                            '\'' => result.push_str("&apos;"),
                            _ => result.push(c),
                        }
                    }
                    result
                } else {
                    body.to_string()
                };

                let envelope = format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<soap:Envelope xmlns:soap="{}">
  <soap:Body>
    {}
  </soap:Body>
</soap:Envelope>"#,
                    xml_escape_attribute(&namespace),
                    safe_body
                );

                Ok(Value::String(envelope.into()))
            },
        )),
    );

    // SOAP.parse(xml_string) -> Hash
    soap_static_methods.insert(
        "parse".to_string(),
        Rc::new(NativeFunction::new("SOAP.parse", Some(1), |args| {
            let xml = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "SOAP.parse() expects string XML, got {}",
                        other.type_name()
                    ))
                }
            };

            parse_xml_to_value(&xml)
        })),
    );

    // SOAP.xml_escape(string) -> String
    soap_static_methods.insert(
        "xml_escape".to_string(),
        Rc::new(NativeFunction::new("SOAP.xml_escape", Some(1), |args| {
            let text = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "SOAP.xml_escape() expects string, got {}",
                        other.type_name()
                    ))
                }
            };

            let escaped = text
                .replace("&", "&amp;")
                .replace("<", "&lt;")
                .replace(">", "&gt;")
                .replace("\"", "&quot;")
                .replace("'", "&apos;");

            Ok(Value::String(escaped))
        })),
    );

    // SOAP.to_xml(hash, root_element?) -> String
    soap_static_methods.insert(
        "to_xml".to_string(),
        Rc::new(NativeFunction::new("SOAP.to_xml", None, |args| {
            if args.len() > 2 {
                return Err(format!(
                    "SOAP.to_xml() takes a hash and an optional root element, got {} arguments",
                    args.len()
                ));
            }
            let hash = match args.first().unwrap_or(&Value::Null) {
                Value::Hash(h) => h.clone(),
                other => {
                    return Err(format!(
                        "SOAP.to_xml() expects hash, got {}",
                        other.type_name()
                    ))
                }
            };

            let root_element = if args.len() > 1 {
                match &args[1] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "SOAP.to_xml() expects a string root element, got {}",
                            other.type_name()
                        ))
                    }
                }
            } else {
                "root".into()
            };

            let xml = value_to_xml(&Value::Hash(hash), &root_element)?;
            Ok(Value::String(xml.into()))
        })),
    );

    let soap_class = Class {
        name: "SOAP".to_string(),
        superclass: None,
        native_static_methods: soap_static_methods,
        native_methods: HashMap::new(),
        static_fields: Rc::new(RefCell::new(HashMap::new())),
        nested_classes: Rc::new(RefCell::new(HashMap::new())),
        ..Default::default()
    };

    env.define("SOAP".to_string(), Value::Class(Rc::new(soap_class)));
}

#[allow(clippy::arc_with_non_send_sync)]
fn spawn_soap_future(url: String, headers: Vec<(String, String)>, envelope: String) -> Value {
    use crate::interpreter::value::{FutureState, HttpFutureKind};
    use std::sync::{mpsc, Arc, Mutex};
    use std::thread;

    let (tx, rx) = mpsc::channel();

    thread::spawn(move || {
        // SEC-007a + SEC-015a: route through the SSRF-aware reqwest client.
        // One tokio runtime for every call: the connect-time DNS lookup goes
        // through `SsrfBlockingResolver` (closing the DNS-rebinding TOCTOU
        // `ureq` couldn't cover) while preserving the existing
        // redirect-disabled posture.
        let client = get_user_http_client().clone();
        static FALLBACK_RT: std::sync::OnceLock<Result<tokio::runtime::Runtime, String>> =
            std::sync::OnceLock::new();
        let rt = match FALLBACK_RT.get_or_init(|| {
            // tokio has no threaded runtime on wasm32, where this never runs.
            #[cfg(not(target_arch = "wasm32"))]
            let mut builder = tokio::runtime::Builder::new_multi_thread();
            #[cfg(not(target_arch = "wasm32"))]
            builder.worker_threads(2);
            #[cfg(target_arch = "wasm32")]
            let mut builder = tokio::runtime::Builder::new_current_thread();
            builder
                .enable_all()
                .build()
                .map_err(|e| format!("Failed to build tokio runtime: {e}"))
        }) {
            Ok(rt) => rt,
            Err(error) => {
                // ignored: nobody waits for the reply any more
                let _ = tx.send(Ok(serde_json::json!({ "error": error }).to_string()));
                return;
            }
        };

        let result = rt.block_on(async {
            let mut request = client.post(&url);
            for (key, value) in &headers {
                request = request.header(key.as_str(), value.as_str());
            }

            match request.body(envelope).send().await {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let status_text = if resp.status().is_success() {
                        "OK"
                    } else {
                        "Error"
                    }
                    .to_string();
                    let body = read_capped_text_async(resp).await.unwrap_or_default();
                    let parsed = parse_xml_to_value(&body).unwrap_or(Value::Null);

                    let mut result: HashPairs = HashPairs::default();
                    result.insert(HashKey::String("status".into()), Value::Int(status as i64));
                    result.insert(
                        HashKey::String("status_text".into()),
                        Value::String(status_text.into()),
                    );
                    result.insert(
                        HashKey::String("headers".into()),
                        Value::Hash(Rc::new(RefCell::new(HashPairs::default()))),
                    );
                    result.insert(HashKey::String("body".into()), Value::String(body.into()));
                    result.insert(HashKey::String("parsed".into()), parsed);

                    reply_json(result)
                }
                Err(e) => serde_json::json!({"error": e.to_string()}).to_string(),
            }
        });

        let _ = tx.send(Ok(result));
    });

    crate::interpreter::value::note_future_created();
    Value::Future(Arc::new(Mutex::new(FutureState::Pending {
        receiver: rx,
        kind: HttpFutureKind::FullResponse,
    })))
}

/// The reply as JSON, which is how it crosses from the worker thread. The body
/// is the server's: whatever it holds must come out as the same string.
fn reply_json(reply: HashPairs) -> String {
    crate::interpreter::value::stringify_to_string(&Value::Hash(Rc::new(RefCell::new(reply))))
        .unwrap_or_else(|e| serde_json::json!({ "error": e }).to_string())
}

/// `SOAP.parse` and the reply of `SOAP.call` (both paths): the shared XML
/// core under `ParsePolicy::soap()` (DOCTYPE refused, depth 64, 1 MiB of text
/// per element, unknown entities dropped, attributes ignored), projected into
/// today's shape by `soap_shape`. `Value`s are built here, on the calling
/// thread or the worker thread, exactly where the old parser built them.
fn parse_xml_to_value(xml: &str) -> Result<Value, String> {
    let tree = crate::xml::parse(xml, &crate::xml::ParsePolicy::soap())
        .map_err(|err| crate::xml::soap_error_message(&err))?;
    Ok(proj_to_value(crate::xml::soap_shape(&tree)))
}

/// A projection as a Soli value. Recursion is bounded by the SOAP depth
/// limit (64, plus one self-closing leaf).
fn proj_to_value(mut proj: crate::xml::Proj) -> Value {
    use crate::xml::Proj;
    match &mut proj {
        Proj::Null => Value::Null,
        Proj::Str(s) => Value::String(std::mem::take(s).into()),
        Proj::List(items) => Value::Array(Rc::new(RefCell::new(
            items.drain(..).map(proj_to_value).collect(),
        ))),
        Proj::Map(map) => {
            let mut pairs = HashPairs::default();
            for (key, value) in map.drain(..) {
                pairs.insert(HashKey::String(key.into()), proj_to_value(value));
            }
            Value::Hash(Rc::new(RefCell::new(pairs)))
        }
    }
}

const MAX_SOAP_XML_DEPTH: usize = 64;

/// `NameStartChar` of XML 1.0 (5th edition, §2.3).
fn starts_xml_name(c: char) -> bool {
    matches!(c,
        ':' | '_' | 'A'..='Z' | 'a'..='z'
        | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}'
        | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}'
        | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
        | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

/// Whether `name` is a `Name` of XML 1.0: letters of any script, so
/// `prénom` is one, as SOAP services outside English use them.
fn is_valid_xml_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(starts_xml_name)
        && chars.all(|c| {
            starts_xml_name(c)
                || matches!(c,
                    '-' | '.' | '0'..='9' | '\u{B7}'
                    | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
        })
}

fn validate_xml_name<'a>(name: &'a str, kind: &str) -> Result<&'a str, String> {
    if is_valid_xml_name(name) {
        Ok(name)
    } else {
        Err(format!("SOAP.to_xml(): invalid XML {kind} name {:?}", name))
    }
}

fn value_to_xml(value: &Value, element_name: &str) -> Result<String, String> {
    value_to_xml_depth(value, element_name, 0)
}

fn value_to_xml_depth(value: &Value, element_name: &str, depth: usize) -> Result<String, String> {
    if depth >= MAX_SOAP_XML_DEPTH {
        return Err(format!(
            "SOAP.to_xml(): nesting depth exceeds maximum ({MAX_SOAP_XML_DEPTH})"
        ));
    }
    let safe_name = validate_xml_name(element_name, "element")?;
    Ok(match value {
        Value::Null => format!("<{} />", safe_name),
        Value::Bool(b) => format!("<{}>{}</{}>", safe_name, b, safe_name),
        Value::Int(i) => format!("<{}>{}</{}>", safe_name, i, safe_name),
        Value::Float(f) => format!("<{}>{}</{}>", safe_name, f, safe_name),
        Value::String(s) => format!("<{}>{}</{}>", safe_name, xml_escape_content(s), safe_name),
        Value::Array(arr) => {
            let mut items = Vec::with_capacity(arr.borrow().len());
            for (i, item) in arr.borrow().iter().enumerate() {
                items.push(value_to_xml_depth(
                    item,
                    &format!("{}_{}", element_name, i),
                    depth + 1,
                )?);
            }
            if items.len() == 1 {
                items[0].clone()
            } else {
                items.join("\n")
            }
        }
        Value::Hash(h) => {
            let hash = h.borrow();
            let mut attributes = String::new();
            let mut children = String::new();
            let mut text_content = String::new();

            for (k, v) in hash.iter() {
                let key = match k {
                    HashKey::String(s) => s.clone(),
                    HashKey::Symbol(s) => s.clone(),
                    HashKey::Int(i) => i.to_string().into(),
                    HashKey::FloatBits(bits) => f64::from_bits(*bits).to_string().into(),
                    HashKey::Decimal(d) => d.to_string().into(),
                    HashKey::Bool(b) => b.to_string().into(),
                    HashKey::Null => "null".into(),
                    HashKey::ValueObject(key) => key.to_value().to_string().into(),
                };

                if let Some(attr_name) = key.strip_prefix('@') {
                    let safe_attr = validate_xml_name(attr_name, "attribute")?;
                    let attr_value = get_value_string_depth(v, depth + 1)?;
                    attributes.push_str(&format!(
                        " {}=\"{}\"",
                        safe_attr,
                        xml_escape_attribute(&attr_value)
                    ));
                } else if key == "_text" {
                    text_content = xml_escape_content(&get_value_string_depth(v, depth + 1)?);
                } else {
                    let child_xml = value_to_xml_depth(v, &key, depth + 1)?;
                    children.push_str(&child_xml);
                    children.push('\n');
                }
            }

            if children.trim().is_empty() {
                if text_content.is_empty() {
                    format!("<{}{} />", safe_name, attributes)
                } else {
                    format!(
                        "<{}{}>{}</{}>",
                        safe_name, attributes, text_content, safe_name
                    )
                }
            } else {
                format!(
                    "<{}{}>{}{}</{}>",
                    safe_name,
                    attributes,
                    if !text_content.is_empty() {
                        text_content + "\n"
                    } else {
                        "".to_string()
                    },
                    children.trim_end(),
                    safe_name
                )
            }
        }
        _ => format!("<{} />", safe_name),
    })
}

fn get_value_string_depth(value: &Value, depth: usize) -> Result<String, String> {
    if depth >= MAX_SOAP_XML_DEPTH {
        return Err(format!(
            "SOAP.to_xml(): nesting depth exceeds maximum ({MAX_SOAP_XML_DEPTH})"
        ));
    }
    Ok(match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::String(s) => s.clone().to_string(),
        Value::Array(arr) => {
            let mut parts = Vec::with_capacity(arr.borrow().len());
            for v in arr.borrow().iter() {
                parts.push(get_value_string_depth(v, depth + 1)?);
            }
            format!("[{}]", parts.join(", "))
        }
        Value::Hash(h) => {
            let mut items = Vec::with_capacity(h.borrow().len());
            for (k, v) in h.borrow().iter() {
                let key = match k {
                    HashKey::String(s) => s.clone(),
                    HashKey::Symbol(s) => s.clone(),
                    HashKey::Int(i) => i.to_string().into(),
                    HashKey::FloatBits(bits) => f64::from_bits(*bits).to_string().into(),
                    HashKey::Decimal(d) => d.to_string().into(),
                    HashKey::Bool(b) => b.to_string().into(),
                    HashKey::Null => "null".into(),
                    HashKey::ValueObject(key) => key.to_value().to_string().into(),
                };
                items.push(format!(
                    "{}: {}",
                    key,
                    get_value_string_depth(v, depth + 1)?
                ));
            }
            format!("{{{}}}", items.join(", "))
        }
        _ => "".to_string(),
    })
}

fn xml_escape_content(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn xml_escape_attribute(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    //! Regression coverage for the SEC-008 SOAP-XML hardening (DOCTYPE
    //! rejection, depth cap, text-size cap) and for the move onto the shared
    //! XML core. `tests/builtins/soap_compat_spec.sl` is the full table.
    use super::*;

    type TestResult = Result<(), String>;

    const SOAP_MAX_DEPTH: usize = 64;
    const SOAP_MAX_TEXT_BYTES: usize = 1024 * 1024;

    fn json(xml: &str) -> Result<String, String> {
        crate::interpreter::value::stringify_to_string(&parse_xml_to_value(xml)?)
    }

    fn refused(xml: &str) -> Result<String, String> {
        match parse_xml_to_value(xml) {
            Ok(v) => Err(format!("expected {xml:?} to be refused, got {v}")),
            Err(err) => Ok(err),
        }
    }

    /// Valid XML element names succeed, accented ones included; invalid names
    /// (spaces, markup, quotes) are rejected to prevent XML injection.
    #[test]
    fn validates_xml_element_names() -> TestResult {
        for good in [
            "name",
            "soap:item_1.a-b",
            "prénom",
            "Straße",
            "住所",
            "e\u{301}",
        ] {
            assert_eq!(
                value_to_xml(&Value::Null, good)?,
                format!("<{good} />"),
                "{good:?}"
            );
            // Valid here is what an XML parser reads.
            parse_xml_to_value(&format!("<r><{good}>1</{good}></r>"))?;
        }
        for bad in [
            "first name",
            "a<b>&",
            "\"a'",
            "",
            "1a",
            "-a",
            ".a",
            "a/b",
            "a=b",
            "×",
            "a÷",
            "\u{301}e",
            "a\u{a0}b",
            "a\u{2028}b",
            "a\u{0}",
        ] {
            assert!(
                value_to_xml(&Value::Null, bad).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
        Ok(())
    }

    #[test]
    fn rejects_doctype_declarations() -> TestResult {
        let xml = r#"<?xml version="1.0"?>
<!DOCTYPE foo [<!ENTITY a "hello">]>
<root><body>&a;</body></root>"#;
        assert_eq!(
            refused(xml)?,
            "XML parsing error: DOCTYPE declarations are not allowed in SOAP payloads"
        );
        Ok(())
    }

    #[test]
    fn rejects_excessive_nesting() -> TestResult {
        let nested = |depth: usize, leaf: &str| {
            let mut xml = String::from("<?xml version=\"1.0\"?>");
            for i in 0..depth {
                xml.push_str(&format!("<n{}>", i));
            }
            xml.push_str(leaf);
            for i in (0..depth).rev() {
                xml.push_str(&format!("</n{}>", i));
            }
            xml
        };
        parse_xml_to_value(&nested(SOAP_MAX_DEPTH, "x"))?;
        // As before, the limit counts start tags: one self-closing leaf
        // below the deepest element is still read.
        parse_xml_to_value(&nested(SOAP_MAX_DEPTH, "<leaf/>"))?;
        assert_eq!(
            refused(&nested(SOAP_MAX_DEPTH + 5, ""))?,
            "XML parsing error: nesting depth exceeded 64 levels (likely DoS payload)"
        );
        Ok(())
    }

    #[test]
    fn rejects_text_payload_over_cap() -> TestResult {
        let mut xml = String::from("<root>");
        // Push enough to clearly exceed SOAP_MAX_TEXT_BYTES across one or
        // more text events.
        let chunk = "A".repeat(64 * 1024);
        for _ in 0..((SOAP_MAX_TEXT_BYTES / chunk.len()) + 2) {
            xml.push_str(&chunk);
        }
        xml.push_str("</root>");
        assert_eq!(
            refused(&xml)?,
            "XML parsing error: element text exceeded 1048576 bytes (likely DoS payload)"
        );
        Ok(())
    }

    /// The reply of the asynchronous path travels as JSON; a backslash or a
    /// line end in the body made it no JSON at all.
    #[test]
    fn a_reply_crosses_threads_with_its_body_intact() -> TestResult {
        let body = "<a path=\"C:\\dir\\\">l1\r\nl2\t\u{1}</a>";
        let mut reply = HashPairs::default();
        reply.insert(HashKey::String("status".into()), Value::Int(200));
        reply.insert(HashKey::String("body".into()), Value::String(body.into()));
        let read: serde_json::Value =
            serde_json::from_str(&reply_json(reply)).map_err(|e| e.to_string())?;
        assert_eq!(read["body"], body);
        assert_eq!(read["status"], 200);
        Ok(())
    }

    #[test]
    fn accepts_normal_soap_envelope() -> TestResult {
        let xml = r#"<?xml version="1.0"?>
<Envelope xmlns="http://schemas.xmlsoap.org/soap/envelope/">
    <Body>
        <GetUser>
            <id>42</id>
            <name>Alice</name>
        </GetUser>
    </Body>
</Envelope>"#;
        assert_eq!(
            json(xml)?,
            r#"{"Envelope":{"Body":{"GetUser":{"id":"42","name":"Alice"}}}}"#
        );
        Ok(())
    }

    #[test]
    fn the_six_fixes_and_crlf() -> TestResult {
        // 1. whitespace around entities, 2. CDATA, 3. self-closing repeats,
        // 4. self-closing root, 5. mixed text, CRLF.
        assert_eq!(json("<a>Tom &amp; Jerry</a>")?, r#"{"a":"Tom & Jerry"}"#);
        assert_eq!(json("<a><![CDATA[<b>]]></a>")?, r#"{"a":"<b>"}"#);
        assert_eq!(json("<r><x>1</x><x/></r>")?, r#"{"r":{"x":["1",null]}}"#);
        assert_eq!(json("<a/>")?, r#"{"a":null}"#);
        assert_eq!(
            json("<r>head <c>1</c> tail</r>")?,
            r#"{"r":{"_text":"head  tail","c":"1"}}"#
        );
        assert_eq!(json("<a>l1\r\nl2</a>")?, r#"{"a":"l1\nl2"}"#);
        // 6. truncated input raises, so `SOAP.call` gives `parsed: nil`.
        assert!(refused("<r><a>1</a>")?.starts_with("XML parsing error: "));
        Ok(())
    }

    #[test]
    fn keeps_what_the_old_parser_accepted() -> TestResult {
        // Text before the root starts the root's text; a comment still cuts
        // text into pieces trimmed one by one.
        assert_eq!(json("junk<a>x</a>")?, r#"{"a":"junkx"}"#);
        assert_eq!(json("<a>x <!-- c --> y</a>")?, r#"{"a":"xy"}"#);
        // Character references resolve the quick-xml way: an invalid one is
        // dropped, a control character is kept.
        assert_eq!(json("<a>&#0;v</a>")?, r#"{"a":"v"}"#);
        assert_eq!(json("<a>&#1;v</a>")?, r#"{"a":"\u0001v"}"#);
        // Nothing after the root is read.
        assert_eq!(json("<a>1</a></b>")?, r#"{"a":"1"}"#);
        assert_eq!(json("<a>1</a><!DOCTYPE x>")?, r#"{"a":"1"}"#);
        // Attributes never refuse a document.
        assert_eq!(json(r#"<a x="AT&T" b>v</a>"#)?, r#"{"a":"v"}"#);
        // More than quick-xml's 256 declarations on one element.
        let decls: Vec<String> = (0..300).map(|i| format!("xmlns:p{i}=\"u{i}\"")).collect();
        assert_eq!(
            json(&format!("<a {}>x</a>", decls.join(" ")))?,
            r#"{"a":"x"}"#
        );
        // A malformed declaration field is ignored.
        assert_eq!(
            json("<?xml version=\"1.0\" encoding?><a>1</a>")?,
            r#"{"a":"1"}"#
        );
        Ok(())
    }

    #[test]
    fn a_reply_that_does_not_parse_gives_nil() {
        // Both `SOAP.call` paths do `parse_xml_to_value(&body).unwrap_or(Null)`.
        assert!(matches!(
            parse_xml_to_value("<r><a>1</a>").unwrap_or(Value::Null),
            Value::Null
        ));
        assert!(matches!(
            parse_xml_to_value("").unwrap_or(Value::Null),
            Value::Null
        ));
    }
}
