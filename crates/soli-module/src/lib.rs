//! Module system for Solilang.
//!
//! This module provides:
//! - Import/export resolution
//! - Package file (soli.toml) parsing
//! - Module dependency graph building
//! - Circular dependency detection

pub mod builder;
pub mod credentials;
pub mod hooks;
// `soli deploy` drives the system `ssh` and `rsync`, so it is Unix-only.
// Deploying to a remote server is a server-ops feature a Windows desktop
// build has no use for, and a build can drop it with the `ssh` feature.
#[cfg(all(unix, feature = "ssh"))]
pub mod deploy;
// Reading deploy.toml is not: `soli cloud` and `soli env` take their target
// server from it and build everywhere.
pub mod deploy_config;
pub mod installer;
pub mod lockfile;
mod package;
pub mod preview;
pub mod registry;
mod resolver;
#[cfg(not(target_arch = "wasm32"))]
mod tar_extract;
mod tree_hash;

pub use package::{
    compare_versions, enforce_min_soli_version, is_valid_version, pinned_soli_version, Dependency,
    Package,
};
pub use resolver::{set_stmt_source_path, ModuleResolver, ResolveError, ResolvedModule};
