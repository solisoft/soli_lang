//! Uploader DSL: declarative blob attachments on models.
//!
//! ```soli
//! class Contact extends Model
//!     uploader("photo", {
//!         "multiple":      false,
//!         "content_types": ["image/jpeg", "image/png"],
//!         "max_size":      2_000_000,
//!         "collection":    "contact_photos"
//!     })
//! end
//! ```
//!
//! Configs are stored alongside validations/callbacks/relations in
//! `MODEL_REGISTRY`. Soli code reads them through the global
//! `model_uploader_config(class_name, field)` helper to drive validation,
//! storage, and route resolution.

use super::core::MODEL_REGISTRY;

/// Single uploader declaration on a model class.
#[derive(Debug, Clone)]
pub struct UploaderConfig {
    /// Field name (e.g. "photo"). The model column is `<name>_blob_id` for
    /// single uploaders or `<name>_blob_ids` for multiple.
    pub name: String,
    /// `true` keeps an array of blob ids on the document; `false` keeps one.
    pub multiple: bool,
    /// MIME types accepted; everything else is rejected before upload.
    pub content_types: Vec<String>,
    /// Hard cap (bytes). Uploads above this are rejected.
    pub max_size: u64,
    /// SolidB collection name. Defaults to `<class_snake>_<name>s`.
    pub collection: String,
    /// Optional storage-time format conversion for image uploads:
    /// `"jpeg"` | `"png"` | `"webp"`. `None` stores the original bytes as-is.
    /// Non-image uploads (PDF, etc.) are never converted.
    pub format: Option<String>,
    /// Encoder quality (1-100) for lossy formats (jpeg, webp). `None` → 82.
    pub quality: Option<u8>,
    /// Optional downscale caps (px). The original is scaled down to fit within
    /// `(max_width, max_height)` preserving aspect ratio; never upscaled.
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    /// Storage backend: `"solidb"` (default for `uploader`), `"disk"`, `"s3"`,
    /// or `"r2"` (Cloudflare R2).
    /// `has_one_attached` / `has_many_attached` default to `"disk"`.
    pub service: String,
    /// `"encrypted": true` seals the bytes at rest (SBE, AES-256-GCM in
    /// segments; see `builtins::blob_crypto`) with `SOLI_ENCRYPTION_KEY`.
    pub encrypted: bool,
}

/// Register an uploader on a class. Called from the `uploader(...)` native
/// when the class body is executed.
pub fn register_uploader(class_name: &str, config: UploaderConfig) {
    super::registry::write_model_registry(|registry| {
        let metadata = registry.entry(class_name.to_string()).or_default();
        if let Some(slot) = metadata
            .uploaders
            .iter_mut()
            .find(|u| u.name == config.name)
        {
            *slot = config;
        } else {
            metadata.uploaders.push(config);
        }
    })
}

/// Get one uploader config by field name.
pub fn get_uploader(class_name: &str, field: &str) -> Option<UploaderConfig> {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .and_then(|m| m.uploaders.iter().find(|u| u.name == field).cloned())
    })
}

/// Get every uploader config on a class. Used by the `before_delete` cleanup
/// path and by the `AttachmentsController` to enumerate files.
pub fn get_uploaders(class_name: &str) -> Vec<UploaderConfig> {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| m.uploaders.clone())
            .unwrap_or_default()
    })
}

/// Refuse an option an attachment does not read, or one of the wrong type:
/// `"max_size": "5mb"` was no limit, a misspelt `encrypted` a plaintext blob.
pub fn check_options(
    what: &str,
    options: &crate::interpreter::value::HashPairs,
    multiple: bool,
) -> Result<(), String> {
    use crate::interpreter::call_shape::Options;
    const ATTACHED: &str = "content_types:Array max_size:Int collection:String format:String \
         quality:Int max_width:Int max_height:Int service:String encrypted:Bool";
    const UPLOADER: &str = "multiple:Bool content_types:Array max_size:Int collection:String \
         format:String quality:Int max_width:Int max_height:Int service:String encrypted:Bool";
    let known = if multiple { UPLOADER } else { ATTACHED };
    Options::parse(known).check(what, options)
}

/// Read a string-valued field from an Instance — convenience for native
/// helpers that need to inspect an instance's blob-id columns. Returns
/// `None` for missing fields, null values, or non-string values.
pub fn get_uploader_field_value_as_string(
    inst: &crate::interpreter::value::Instance,
    field: &str,
) -> Option<String> {
    match inst.get(field)? {
        crate::interpreter::value::Value::String(s) => Some(s.to_string()),
        _ => None,
    }
}

/// Default SolidB collection name from a class + field. Mirrors
/// `class_name_to_collection` (snake-case + plural) and appends `_<field>s`.
/// e.g. `("Contact", "photo")` → `"contact_photos"`.
pub fn default_collection(class_name: &str, field: &str) -> String {
    let snake = camel_to_snake(class_name);
    format!("{}_{}s", snake, field)
}

fn camel_to_snake(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for (i, ch) in s.chars().enumerate() {
        if ch.is_uppercase() {
            if i != 0 {
                out.push('_');
            }
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_collection_simple() {
        assert_eq!(default_collection("Contact", "photo"), "contact_photos");
    }

    #[test]
    fn default_collection_camel_case_class() {
        assert_eq!(default_collection("BlogPost", "cover"), "blog_post_covers");
    }
}
