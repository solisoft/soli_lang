//! HTTP and native binary driver transports for SoliDB.

#[cfg(feature = "solidb-driver")]
pub(crate) use soli_core::interpreter;
#[cfg(feature = "solidb-driver")]
pub(crate) use soli_platform as platform;

pub mod hooks;
#[cfg(feature = "solidb-driver")]
pub mod solidb_driver;
#[cfg(feature = "solidb-driver")]
pub use solidb_client;
pub mod solidb_http;
