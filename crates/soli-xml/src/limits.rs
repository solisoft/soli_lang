//! Ceilings on XML parsing, serialization and XPath evaluation.
//!
//! Read from `SOLI_MAX_XML_*` / `SOLI_MAX_XPATH_VISITS` environment variables
//! with generous defaults. A host without a process environment (e.g. wasm32
//! Workers) can install an environment lookup via [`set_env_reader`].

use std::sync::OnceLock;

static ENV_READER: OnceLock<fn(&str) -> Option<String>> = OnceLock::new();

/// Install a custom environment lookup (e.g. for wasm32 Workers). First call wins.
pub fn set_env_reader(reader: fn(&str) -> Option<String>) {
    let _ = ENV_READER.set(reader);
}

fn env_u64(name: &str, default: u64) -> u64 {
    let value = match ENV_READER.get() {
        Some(reader) => reader(name),
        None => std::env::var(name).ok(),
    };
    value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(default)
}

/// Largest XML input `Xml.parse` / `Xml.parse_file` (and one streamed
/// subtree, and one `to_xml` output) may hold, in bytes.
/// `SOLI_MAX_XML_BYTES` overrides it; a per-call option may only lower it.
pub fn max_xml_bytes() -> u64 {
    env_u64("SOLI_MAX_XML_BYTES", 64 * 1024 * 1024)
}

/// Deepest element nesting an XML parse accepts.
/// `SOLI_MAX_XML_DEPTH` overrides it.
pub fn max_xml_depth() -> u64 {
    env_u64("SOLI_MAX_XML_DEPTH", 256)
}

/// Most nodes one XML tree may hold — parsed, built and removed (tombstoned)
/// nodes alike. `SOLI_MAX_XML_NODES` overrides it.
pub fn max_xml_nodes() -> u64 {
    env_u64("SOLI_MAX_XML_NODES", 1_000_000)
}

/// Most attributes one XML element may carry (namespace declarations are
/// capped separately, by quick-xml, at 256). `SOLI_MAX_XML_ATTRS` overrides it.
pub fn max_xml_attrs() -> u64 {
    env_u64("SOLI_MAX_XML_ATTRS", 1024)
}

/// Most node visits one XPath evaluation may make before it is abandoned.
/// `SOLI_MAX_XPATH_VISITS` overrides it.
pub fn max_xpath_visits() -> u64 {
    env_u64("SOLI_MAX_XPATH_VISITS", 10_000_000)
}
