//! Execution-context primitives shared across Solilang crates:
//! - [`request_local`] (`request_local!` macro for coroutine-swappable per-request state)
//! - [`render_reads`] (what a render read besides its data, for the HTML caches)
//! - [`tenant`] (per-application isolation for multi-tenant serving)

pub mod render_reads;
pub mod request_local;
pub mod tenant;
