//! Execution-context primitives shared across Solilang crates:
//! - [`own_lines`] (what each thread writes on its own cache lines)
//! - [`request_local`] (`request_local!` macro for coroutine-swappable per-request state)
//! - [`render_reads`] (what a render read besides its data, for the HTML caches)
//! - [`tenant`] (per-application isolation for multi-tenant serving)

pub mod own_lines;
pub mod render_reads;
pub mod request_local;
pub mod tenant;
