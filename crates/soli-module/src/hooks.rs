//! Host runtime hooks installed by `solilang` so `soli-module` can read
//! through the active VFS, deserialize AST blobs from protected bundles, check
//! SSRF IP rules, and query the host `solilang` crate version without
//! depending on `interpreter`, `bundle`, or `serve`.

use std::net::IpAddr;
use std::sync::OnceLock;

use soli_syntax::ast::Program;

#[derive(Clone, Copy)]
pub struct ModuleHooks {
    pub is_blocked_ip: fn(IpAddr) -> bool,
    pub vfs_read: fn(&str) -> Result<Vec<u8>, String>,
    pub vfs_exists: fn(&str) -> bool,
    pub is_ast_blob: fn(&[u8]) -> bool,
    pub deserialize_program: fn(&[u8]) -> Result<Program, String>,
    pub soli_version: fn() -> &'static str,
}

static HOOKS: OnceLock<ModuleHooks> = OnceLock::new();

/// Install host runtime hooks. First call wins.
pub fn set(hooks: ModuleHooks) {
    let _ = HOOKS.set(hooks);
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_blocked_ip(ip: IpAddr) -> bool {
    if let Some(h) = HOOKS.get() {
        return (h.is_blocked_ip)(ip);
    }
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_blocked_ip(IpAddr::V4(v4));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

pub(crate) fn vfs_read(path: &str) -> Result<Vec<u8>, String> {
    if let Some(h) = HOOKS.get() {
        return (h.vfs_read)(path);
    }
    std::fs::read(path).map_err(|e| e.to_string())
}

pub(crate) fn vfs_exists(path: &str) -> bool {
    if let Some(h) = HOOKS.get() {
        return (h.vfs_exists)(path);
    }
    std::path::Path::new(path).exists()
}

pub(crate) fn is_ast_blob(bytes: &[u8]) -> bool {
    HOOKS.get().is_some_and(|h| (h.is_ast_blob)(bytes))
}

pub(crate) fn deserialize_program(bytes: &[u8]) -> Result<Program, String> {
    match HOOKS.get() {
        Some(h) => (h.deserialize_program)(bytes),
        None => Err("AST blob deserialization hook not installed".to_string()),
    }
}

pub(crate) fn soli_version() -> &'static str {
    HOOKS
        .get()
        .map(|h| (h.soli_version)())
        .unwrap_or(env!("CARGO_PKG_VERSION"))
}
