//! Direct document access on an explicit list of development collections.
//! Never accept SQL, SDBQL, a connection string or a database name.
use crate::db;
use crate::interpreter::builtins::model::crud;
use crate::serve::{internal_store, tenant};
use serde::Deserialize;
use serde_json::{json, Value};

fn collections() -> Vec<String> {
    crate::platform::env::var("SOLI_DEV_COLLECTIONS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| {
            s.len() <= 63
                && s.starts_with(|c: char| c.is_ascii_alphabetic())
                && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        })
        .map(str::to_owned)
        .collect()
}

fn writable() -> bool {
    crate::platform::env::var("SOLI_DEV_DB_WRITE").as_deref() == Ok("1")
}

pub(super) fn settings() -> Value {
    json!({"collections":collections(),"writable":writable(),"adapter":db::adapter_label()})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Action {
    collection: String,
    op: String,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    key: String,
    #[serde(default)]
    fields: Value,
}

pub(super) async fn execute(bytes: &[u8]) -> Result<Value, &'static str> {
    let action: Action = serde_json::from_slice(bytes).map_err(|_| "Invalid operation")?;
    if !collections().contains(&action.collection) {
        return Err("Collection not enabled.");
    }
    if action.op != "list" {
        if !writable() {
            return Err("Database access is read-only.");
        }
        if action.key.is_empty()
            || action.key.len() > 128
            || !action
                .key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err("Use a key with 1–128 letters, digits, underscores or hyphens.");
        }
        if action.op != "delete"
            && !action.fields.as_object().is_some_and(|fields| {
                !fields.is_empty() && fields.keys().all(|k| !k.is_empty() && !k.starts_with('_'))
            })
        {
            return Err("Provide JSON fields without reserved keys.");
        }
    }
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let permit = SLOTS
        .try_acquire()
        .map_err(|_| "Database busy. Retry shortly.")?;
    let id = tenant::current_id();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        tenant::scoped(id, || action.run())
    })
    .await
    .map_err(|e| logged(e, "Database worker unavailable."))?
}

/// The page gets `message`; the terminal of `soli serve --dev` gets the cause.
fn logged(cause: impl std::fmt::Display, message: &'static str) -> &'static str {
    eprintln!("[dev database] {message} {cause}");
    message
}

impl Action {
    fn run(self) -> Result<Value, &'static str> {
        let name = &self.collection;
        let key = &self.key;
        let sql = db::is_sql();
        if self.op == "list" {
            let offset = self.offset;
            if offset > 1_000_000 {
                return Err("Page out of range.");
            }
            let result = if sql {
                let mut query =
                    internal_store::list_query(name, None, Some("_key"), false, Some(26));
                query.offset = Some(offset);
                db::sql::select(&query)
            } else {
                crud::exec_async_query_with_binds(
                    format!("FOR d IN {name} SORT d._key ASC LIMIT {offset}, 26 RETURN d"),
                    None,
                )
            };
            let mut rows = match result {
                Ok(rows) => rows,
                Err(e) if internal_store::is_missing_collection(&e) => Vec::new(),
                Err(_) => {
                    return Err("Cannot read this collection. Check the development database.")
                }
            };
            let more = rows.len() > 25;
            rows.truncate(25);
            if serde_json::to_vec(&rows).map_or(true, |bytes| bytes.len() > super::LIMIT as usize) {
                return Err("Page exceeds the 8 MiB limit.");
            }
            return Ok(json!({"rows":rows,"more":more}));
        }
        match self.op.as_str() {
            "create" => if sql {
                db::sql::insert_new(name, key, self.fields)
            } else {
                crud::exec_insert_new(name, key, self.fields)
            }
            .map_err(|e| logged(e, "Insert failed. Check the key and collection."))?,
            "patch" => if sql {
                db::sql::update_row(name, key, self.fields, true)
            } else {
                crud::exec_update_row(name, key, self.fields, true)
            }
            .map_err(|e| logged(e, "Update failed. Check that the document exists."))?,
            "delete" => {
                if !internal_store::delete(name, key).map_err(|e| logged(e, "Delete failed."))? {
                    return Err("Document not found.");
                }
                Value::Null
            }
            _ => return Err("Unknown database operation."),
        };
        Ok(json!({"saved":true}))
    }
}
