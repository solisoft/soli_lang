//! Host runtime hooks installed by `solilang` so `soli-graph` can collect
//! runtime routes, map model class names to collections, and read SolidB
//! connection credentials without depending on `interpreter` or `serve`.

use std::path::Path;
use std::sync::OnceLock;

use crate::builder::RouteSnapshot;

#[derive(Clone, Copy)]
pub struct GraphHooks {
    pub collect_routes: fn(&Path) -> Option<RouteSnapshot>,
    pub class_name_to_collection: fn(&str) -> String,
    pub db_scheme_and_host: fn() -> (String, String),
    pub get_database_name: fn() -> String,
    pub get_jwt_token: fn() -> Option<String>,
    pub get_api_key: fn() -> Option<String>,
}

static HOOKS: OnceLock<GraphHooks> = OnceLock::new();

/// Install host runtime hooks. First call wins.
pub fn set(hooks: GraphHooks) {
    let _ = HOOKS.set(hooks);
}

pub(crate) fn collect_routes(app_path: &Path) -> Option<RouteSnapshot> {
    HOOKS.get().and_then(|h| (h.collect_routes)(app_path))
}

pub(crate) fn class_name_to_collection(class_name: &str) -> String {
    if let Some(h) = HOOKS.get() {
        return (h.class_name_to_collection)(class_name);
    }
    // Fallback when running standalone unit tests without host hooks:
    // PascalCase -> snake_case + simple pluralize.
    let mut snake = String::with_capacity(class_name.len() + 4);
    for (i, ch) in class_name.chars().enumerate() {
        if ch.is_uppercase() {
            if i > 0 {
                snake.push('_');
            }
            for lc in ch.to_lowercase() {
                snake.push(lc);
            }
        } else {
            snake.push(ch);
        }
    }
    soli_core::inflect::pluralize(&snake)
}

pub(crate) fn db_scheme_and_host() -> (String, String) {
    HOOKS
        .get()
        .map(|h| (h.db_scheme_and_host)())
        .unwrap_or_else(|| ("http".to_string(), "localhost:6745".to_string()))
}

pub(crate) fn get_database_name() -> String {
    HOOKS
        .get()
        .map(|h| (h.get_database_name)())
        .unwrap_or_else(|| "default".to_string())
}

pub(crate) fn get_jwt_token() -> Option<String> {
    HOOKS.get().and_then(|h| (h.get_jwt_token)())
}

pub(crate) fn get_api_key() -> Option<String> {
    HOOKS.get().and_then(|h| (h.get_api_key)())
}
