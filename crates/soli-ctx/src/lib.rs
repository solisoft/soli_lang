//! Execution-context primitives shared across Solilang crates:
//! - [`request_local`] (`request_local!` macro for coroutine-swappable per-request state)
//! - [`tenant`] (per-application isolation for multi-tenant serving)

pub mod request_local;
pub mod tenant;
