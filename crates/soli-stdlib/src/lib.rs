//! Standard library builtins for SoliLang.

// Std's go nowhere in a Worker.
#[cfg(target_arch = "wasm32")]
#[macro_use(eprintln)]
extern crate soli_platform;

pub mod app_links;
pub mod assigns_helpers;
pub mod body_limit;
pub mod bytes;
pub mod clock;
pub mod dotenv;
pub mod env;
pub mod geo;
pub mod json;
pub mod logger;
pub mod mock_http;
pub mod money;
pub mod nanoid;
pub mod path_class;
pub mod permit;
pub mod primitives;
pub mod rate_limit;
pub mod regex;
pub mod resilience;
pub mod resp;
pub mod respond_to;
pub mod response_helpers;
pub mod secure_cookies;
pub mod security_headers;
pub mod strings;
pub mod system;
pub mod toml_yaml;
pub mod trust_proxy;
pub mod types;
pub mod ulid;
pub mod url_class;
pub mod uuid;
pub mod validation;
