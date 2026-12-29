use crate::hooks::is_loopback_host as is_loopback_solidb_host;
use reqwest;
use serde_json::Value;
use std::collections::HashMap;

fn deserialize_msgpack(bytes: &[u8]) -> Result<Value, SoliDBError> {
    rmp_serde::from_slice(bytes).map_err(|e| SoliDBError::Request {
        message: format!("MessagePack deserialization error: {}", e),
    })
}

/// Run an async future synchronously on this thread's DB runtime.
///
/// Shares one runtime (and therefore one connection pool) with every other DB
/// path via `http_class::block_on_db` — see `WORKER_DB_RT` for why this module
/// must not keep a reactor of its own.
fn block_on<F>(future: F) -> F::Output
where
    F: std::future::Future + 'static,
{
    crate::hooks::block_on_db(future)
}

pub struct SoliDBClient {
    base_url: String,
    database: Option<String>,
    api_key: Option<String>,
    jwt_token: Option<String>,
    username: Option<String>,
    password: Option<String>,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum SoliDBError {
    Request { message: String },
    CommitUnknown { tx_id: String, detail: String },
}

/// What a write that expects a given state of its target did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConditionalWrite {
    Written,
    /// Someone else wrote it since it was read: read it again.
    Changed,
    /// It is not there any more.
    Gone,
}

impl SoliDBError {
    /// The document, not the collection: that one stays an error.
    fn is_document_not_found(&self) -> bool {
        matches!(self, Self::Request { message } if message.contains("DocumentNotFound"))
    }

    /// The collection does not exist: nobody has written to it yet.
    pub fn is_collection_not_found(&self) -> bool {
        matches!(self, Self::Request { message } if message.contains("CollectionNotFound"))
    }

    fn is_conflict(&self) -> bool {
        matches!(self, Self::Request { message } if message.starts_with("HTTP 409"))
    }

    pub fn is_commit_outcome_unknown(&self) -> bool {
        matches!(self, Self::CommitUnknown { .. })
    }
}

/// Never follow a redirect or automatically resend a commit on a new connection.
#[cfg(not(target_arch = "wasm32"))]
pub fn commit_client() -> Result<reqwest::Client, SoliDBError> {
    thread_local! {
        static CLIENT: std::cell::OnceCell<reqwest::Client> = const { std::cell::OnceCell::new() };
    }
    CLIENT.with(|slot| {
        if let Some(client) = slot.get() {
            return Ok(client.clone());
        }
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        Ok(slot.get_or_init(|| client).clone())
    })
}

#[cfg(target_arch = "wasm32")]
pub fn commit_client() -> Result<reqwest::Client, SoliDBError> {
    Ok(crate::hooks::db_http_client())
}

/// A gateway or transport failure can arrive after the write became durable.
pub async fn check_commit(
    tx_id: &str,
    result: Result<reqwest::Response, reqwest::Error>,
) -> Result<(), SoliDBError> {
    let unknown = |detail| SoliDBError::CommitUnknown {
        tx_id: tx_id.to_owned(),
        detail,
    };
    let response = result.map_err(|e| unknown(e.to_string()))?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let mut bytes = Vec::new();
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut response = response;
        while let Ok(Some(chunk)) = response.chunk().await {
            if bytes.len() + chunk.len() > 16384 {
                break;
            }
            bytes.extend_from_slice(&chunk);
        }
    }
    #[cfg(target_arch = "wasm32")]
    if response.content_length().is_some_and(|len| len <= 16384) {
        bytes.extend_from_slice(&response.bytes().await.unwrap_or_default());
    }
    let body = String::from_utf8_lossy(&bytes);
    let json: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let rejected = match json["commitOutcome"].as_str() {
        Some(outcome) => {
            outcome == "rejected" && json["localCommitted"] == false && json["id"] == tx_id
        }
        None => status.is_client_error() && status.as_u16() != 408,
    };
    if !rejected {
        return Err(unknown(format!("{status} - {body}")));
    }
    Err(SoliDBError::Request {
        message: format!("Commit transaction failed: {status} - {body}"),
    })
}

impl std::fmt::Display for SoliDBError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Request { message } => f.write_str(message),
            Self::CommitUnknown { tx_id, detail } => write!(
                f,
                "COMMIT_OUTCOME_UNKNOWN {tx_id}: {detail}. Check durable state before retrying"
            ),
        }
    }
}

impl std::error::Error for SoliDBError {}

impl From<reqwest::Error> for SoliDBError {
    fn from(e: reqwest::Error) -> Self {
        SoliDBError::Request {
            message: format!("HTTP error: {}", e),
        }
    }
}

/// Percent-encode one URL path segment.
///
/// Every `/_api/...` path in this client is built with `format!`, and the
/// collection/key/name arguments reach it straight from Soli code — often from
/// a request param. The `url` crate normalises `..` while resolving, so an
/// unencoded key rewrote the whole path: `db.delete("posts", "../../../databases/production")`
/// became `DELETE /_api/databases/production`, sent with the app's own
/// credentials, and `"../../other_db/document/users/admin"` read or overwrote a
/// document in another database. `?` and `#` likewise smuggled in a query
/// string or fragment. The Model layer already encoded its keys
/// (`encode_key_for_url`); the raw client did not.
///
/// Encoding alone does not cover the pure-dot names: `.` and `..` contain no
/// character `urlencoding` escapes, and the URL parser treats `%2E` / `%2E%2E`
/// as dot segments too, so `db.delete("..", "production")` would still climb
/// a level. Those, and the empty segment (which collapses `//` routing), are
/// refused outright — none is a valid collection, key or name.
fn seg(value: &str) -> Result<String, SoliDBError> {
    if value.is_empty() || value == "." || value == ".." {
        return Err(SoliDBError::Request {
            message: format!(
                "invalid path segment {:?}: empty, \".\" and \"..\" are not valid names or keys",
                value
            ),
        });
    }
    Ok(urlencoding::encode(value).into_owned())
}

impl SoliDBClient {
    pub fn connect(host: &str) -> Result<Self, SoliDBError> {
        let trimmed = host.trim().trim_end_matches('/');
        // SEC-027: preserve an explicit `http://` / `https://` prefix.
        // If unscheme'd, default to `https://` for remote hosts and
        // `http://` for loopback so the dev loop (localhost SoliDB)
        // keeps working without forcing TLS, but a remote DB is TLS by
        // default. Was unconditionally `http://` regardless of intent.
        let base_url = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            trimmed.to_string()
        } else if is_loopback_solidb_host(trimmed) {
            format!("http://{}", trimmed)
        } else {
            format!("https://{}", trimmed)
        };

        Ok(Self {
            base_url,
            database: None,
            api_key: None,
            jwt_token: None,
            username: None,
            password: None,
        })
    }

    pub fn with_api_key(mut self, api_key: &str) -> Self {
        self.api_key = Some(api_key.to_string());
        self
    }

    pub fn with_jwt_token(mut self, token: &str) -> Self {
        self.jwt_token = Some(token.to_string());
        self
    }

    pub fn with_basic_auth(mut self, username: &str, password: &str) -> Self {
        self.username = Some(username.to_string());
        self.password = Some(password.to_string());
        self
    }

    pub fn set_database(&mut self, database: &str) {
        self.database = Some(database.to_string());
    }

    /// Scheme + host this client talks to, without a trailing slash.
    /// Used to decide whether a `db.query` can join the ORM's `grouped` batch.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn get_db(&self) -> Result<&str, SoliDBError> {
        self.database
            .as_deref()
            .ok_or_else(|| SoliDBError::Request {
                message: "No database specified".to_string(),
            })
    }

    /// Attach the configured credentials to an outbound request.
    /// Auth priority: JWT (fastest) > API key > Basic auth.
    fn apply_auth(&self, mut request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(jwt) = &self.jwt_token {
            request = request.header("Authorization", format!("Bearer {}", jwt));
        } else if let Some(api_key) = &self.api_key {
            request = request.header("x-api-key", api_key);
        } else if let (Some(u), Some(p)) = (&self.username, &self.password) {
            request = request.basic_auth(u, Some(p));
        }
        request
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, SoliDBError> {
        self.request_with_timeout(method, path, body, None)
    }

    /// Like [`request`], but lets the caller cap this single call with a
    /// per-request timeout (overriding the shared client's longer default).
    /// Used by the readiness probe so a request fired while SoliDB is still
    /// booting fails fast and the retry loop can poll, instead of riding the
    /// shared 10s timeout on one stuck attempt.
    fn request_with_timeout(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        timeout: Option<std::time::Duration>,
    ) -> Result<Value, SoliDBError> {
        self.request_sized(method, path, body, timeout, None)
            .map(|(value, _)| value)
    }

    fn request_sized(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        timeout: Option<std::time::Duration>,
        if_match: Option<&str>,
    ) -> Result<(Value, usize), SoliDBError> {
        let url = format!("{}{}", self.base_url, path);
        let client = crate::hooks::db_http_client();
        let mut request = self.apply_auth(client.request(method.clone(), &url));

        request = request.header("Accept", "application/json");
        if let Some(rev) = if_match {
            request = request.header("If-Match", format!("\"{rev}\""));
        }

        // An explicit per-call timeout (readiness probe) wins; otherwise the
        // ORM's thread-local `.timeout(secs)` / `db.timeout(secs)` override
        // applies so a Solidb query raised the same way as a Model query is
        // not stuck on the shared client's 10s default.
        let timeout = timeout.or_else(crate::hooks::current_db_timeout);
        if let Some(t) = timeout {
            request = request.timeout(t);
        }

        if let Some(b) = body {
            let json_bytes = serde_json::to_vec(b).map_err(|e| SoliDBError::Request {
                message: format!("Failed to serialize request body: {}", e),
            })?;
            request = request
                .header("Content-Type", "application/json")
                .body(json_bytes);
        }

        let path_owned = path.to_string();
        let method_clone = method.clone();

        // Single block_on for the entire operation (send + read response).
        // Holding a response body stream outside a tokio context causes
        // "there is no reactor running" panics with reqwest 0.12.
        block_on(async move {
            let response = request.send().await.map_err(|e| SoliDBError::Request {
                message: format!("HTTP request failed: {}", e),
            })?;

            let status = response.status();

            if !status.is_success() {
                let error_text = response
                    .text()
                    .await
                    .unwrap_or_else(|_| "Unknown error".to_string());
                return Err(SoliDBError::Request {
                    message: format!("HTTP {} {}: {}", status, path_owned, error_text),
                });
            }

            let content_type = response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();

            let bytes = response.bytes().await.map_err(|e| SoliDBError::Request {
                message: format!("Failed to read response: {}", e),
            })?;

            if bytes.is_empty() {
                // 204 No Content (and other empty-body 2xx replies, e.g.
                // from DELETE) are legitimately empty. Surface them as
                // a JSON null so the caller can treat "no body" as
                // "operation succeeded with nothing to return" instead
                // of getting a spurious error.
                if status == reqwest::StatusCode::NO_CONTENT {
                    return Ok((Value::Null, 0));
                }
                return Err(SoliDBError::Request {
                    message: format!("Empty response for HTTP {} {}", method_clone, path_owned),
                });
            }

            if content_type.contains("msgpack") {
                deserialize_msgpack(&bytes)
            } else {
                // JSON fallback — use serde_json to parse into serde_json::Value
                // (needed because SoliDB client returns serde_json::Value, not our Value)
                serde_json::from_slice(&bytes).map_err(|e| SoliDBError::Request {
                    message: format!(
                        "Failed to parse response: {} - Body: {}",
                        e,
                        String::from_utf8_lossy(&bytes)
                    ),
                })
            }
            .map(|v| (v, bytes.len()))
        })
    }

    pub fn ping(&self) -> Result<bool, SoliDBError> {
        self.ping_with_timeout(None)
    }

    /// Connectivity probe (`RETURN 1`) with an optional per-call timeout.
    /// The session readiness/keep-warm loops pass a short timeout so a probe
    /// that stalls fails fast and the retry loop stays responsive, rather than
    /// riding the shared client's long default timeout on a single attempt.
    pub fn ping_with_timeout(
        &self,
        timeout: Option<std::time::Duration>,
    ) -> Result<bool, SoliDBError> {
        // Do a simple query to check connectivity
        let db = self.database.as_deref().unwrap_or("solidb");
        let path = format!("/_api/database/{}/cursor", seg(db)?);
        let _ = self.request_with_timeout(
            reqwest::Method::POST,
            &path,
            Some(&serde_json::json!({
                "query": "RETURN 1"
            })),
            timeout,
        )?;
        Ok(true)
    }

    pub fn list_databases(&self) -> Result<Vec<String>, SoliDBError> {
        let response: Value = self.request(reqwest::Method::GET, "/_api/databases", None)?;
        Ok(response
            .get("databases")
            .and_then(|d| d.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| s.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default())
    }

    pub fn create_database(&self, name: &str) -> Result<(), SoliDBError> {
        // `/_api/databases` (plural) is GET-only (list); creation is a POST to
        // the singular `/_api/database`, and deletion a DELETE under it.
        self.request(
            reqwest::Method::POST,
            "/_api/database",
            Some(&serde_json::json!({"name": name})),
        )?;
        Ok(())
    }

    pub fn delete_database(&self, name: &str) -> Result<(), SoliDBError> {
        self.request(
            reqwest::Method::DELETE,
            &format!("/_api/database/{}", seg(name)?),
            None,
        )?;
        Ok(())
    }

    pub fn list_collections(&self) -> Result<Vec<Value>, SoliDBError> {
        let db = self.get_db()?;
        let response: Value = self.request(
            reqwest::Method::GET,
            &format!("/_api/database/{}/collection", seg(db)?),
            None,
        )?;
        Ok(response
            .get("collections")
            .and_then(|c| c.as_array())
            .cloned()
            .unwrap_or_default())
    }

    pub fn create_collection(
        &self,
        name: &str,
        collection_type: Option<&str>,
    ) -> Result<(), SoliDBError> {
        let db = self.get_db()?;
        let mut body = serde_json::json!({"name": name});
        if let Some(ct) = collection_type {
            body["type"] = serde_json::Value::String(ct.to_string());
        }
        self.request(
            reqwest::Method::POST,
            &format!("/_api/database/{}/collection", seg(db)?),
            Some(&body),
        )?;
        Ok(())
    }

    pub fn drop_collection(&self, name: &str) -> Result<(), SoliDBError> {
        let db = self.get_db()?;
        self.request(
            reqwest::Method::DELETE,
            &format!("/_api/database/{}/collection/{}", seg(db)?, seg(name)?),
            None,
        )?;
        Ok(())
    }

    /// Create a columnar store. `columns` are `{name, type, nullable?,
    /// indexed?}` objects (the wire key really is `type`); compression is
    /// "lz4" (default) or "none".
    pub fn create_columnar(
        &self,
        name: &str,
        columns: &Value,
        compression: Option<&str>,
    ) -> Result<Value, SoliDBError> {
        let db = self.get_db()?;
        let mut body = serde_json::json!({ "name": name, "columns": columns });
        if let Some(c) = compression {
            body["compression"] = serde_json::Value::String(c.to_string());
        }
        let created = self.request(
            reqwest::Method::POST,
            &format!("/_api/database/{}/columnar", seg(db)?),
            Some(&body),
        )?;
        // SoliDB ignores `indexed` in a column definition (it used to mark
        // the column without building anything), so the index is built here.
        // An older server refuses it as a duplicate: nothing more to do.
        let indexed = columns
            .as_array()
            .into_iter()
            .flatten()
            .filter(|column| column.get("indexed").and_then(Value::as_bool) == Some(true));
        for column in indexed {
            let Some(column_name) = column.get("name").and_then(Value::as_str) else {
                continue;
            };
            let built = self.request(
                reqwest::Method::POST,
                &format!("/_api/database/{}/columnar/{}/index", seg(db)?, seg(name)?),
                Some(&serde_json::json!({ "column": column_name })),
            );
            if let Err(e) = built {
                if !e.to_string().contains("already has an index") {
                    return Err(e);
                }
            }
        }
        Ok(created)
    }

    pub fn drop_columnar(&self, name: &str) -> Result<(), SoliDBError> {
        let db = self.get_db()?;
        self.request(
            reqwest::Method::DELETE,
            &format!("/_api/database/{}/columnar/{}", seg(db)?, seg(name)?),
            None,
        )?;
        Ok(())
    }

    pub fn list_columnar(&self) -> Result<Vec<Value>, SoliDBError> {
        let db = self.get_db()?;
        let response: Value = self.request(
            reqwest::Method::GET,
            &format!("/_api/database/{}/columnar", seg(db)?),
            None,
        )?;
        Ok(response
            .get("collections")
            .and_then(|c| c.as_array())
            .cloned()
            .unwrap_or_default())
    }

    /// Prune a (timeseries) collection: delete documents older than the
    /// RFC3339 cutoff. Returns the number of deleted documents.
    pub fn prune_collection(&self, name: &str, older_than_iso: &str) -> Result<u64, SoliDBError> {
        crate::hooks::mark_durable_write();
        let db = self.get_db()?;
        let body = serde_json::json!({ "older_than": older_than_iso });
        let response: Value = self.request(
            reqwest::Method::POST,
            &format!(
                "/_api/database/{}/collection/{}/prune",
                seg(db)?,
                seg(name)?
            ),
            Some(&body),
        )?;
        Ok(response
            .get("deleted")
            .and_then(|v| v.as_u64())
            .unwrap_or_default())
    }

    // Each write below arms the durable-write tripwire
    // (`crud::mark_durable_write`): a served handler that wrote through a
    // `Solidb` client and then failed on the VM is not re-run on the
    // tree-walker, which would write again.
    pub fn insert(
        &self,
        collection: &str,
        key: Option<&str>,
        mut document: Value,
    ) -> Result<Value, SoliDBError> {
        crate::hooks::mark_durable_write();
        let db = self.get_db()?;
        if let Some(k) = key {
            if let Some(obj) = document.as_object_mut() {
                obj.insert("_key".to_string(), serde_json::json!(k));
            }
        }
        let path = format!("/_api/database/{}/document/{}", seg(db)?, seg(collection)?);
        self.request(reqwest::Method::POST, &path, Some(&document))
    }

    pub fn get(&self, collection: &str, key: &str) -> Result<Option<Value>, SoliDBError> {
        let db = self.get_db()?;
        let path = format!(
            "/_api/database/{}/document/{}/{}",
            seg(db)?,
            seg(collection)?,
            seg(key)?
        );
        match self.request(reqwest::Method::GET, &path, None) {
            Ok(response) => Ok(Some(response)),
            Err(e) if e.is_document_not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn update(
        &self,
        collection: &str,
        key: &str,
        document: Value,
        _merge: bool,
    ) -> Result<Value, SoliDBError> {
        crate::hooks::mark_durable_write();
        let db = self.get_db()?;
        let path = format!(
            "/_api/database/{}/document/{}/{}",
            seg(db)?,
            seg(collection)?,
            seg(key)?
        );
        let response: Value = self.request(reqwest::Method::PUT, &path, Some(&document))?;
        Ok(response)
    }

    /// [`update`](Self::update) of the revision `rev` alone (of any, without
    /// one), and of a document that exists.
    pub fn update_if(
        &self,
        collection: &str,
        key: &str,
        document: &Value,
        rev: Option<&str>,
    ) -> Result<ConditionalWrite, SoliDBError> {
        crate::hooks::mark_durable_write();
        let path = format!(
            "/_api/database/{}/document/{}/{}",
            seg(self.get_db()?)?,
            seg(collection)?,
            seg(key)?
        );
        match self.request_sized(reqwest::Method::PUT, &path, Some(document), None, rev) {
            Ok(_) => Ok(ConditionalWrite::Written),
            Err(e) if e.is_document_not_found() => Ok(ConditionalWrite::Gone),
            Err(e) if e.is_conflict() => Ok(ConditionalWrite::Changed),
            Err(e) => Err(e),
        }
    }

    /// [`insert`](Self::insert) that says when the key is taken.
    pub fn insert_new(
        &self,
        collection: &str,
        key: &str,
        document: Value,
    ) -> Result<ConditionalWrite, SoliDBError> {
        match self.insert(collection, Some(key), document) {
            Ok(_) => Ok(ConditionalWrite::Written),
            Err(e) if e.is_conflict() => Ok(ConditionalWrite::Changed),
            Err(e) => Err(e),
        }
    }

    /// [`delete`](Self::delete) that says whether the document was there.
    pub fn delete_existing(&self, collection: &str, key: &str) -> Result<bool, SoliDBError> {
        match self.delete(collection, key) {
            Ok(()) => Ok(true),
            Err(e) if e.is_document_not_found() => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn delete(&self, collection: &str, key: &str) -> Result<(), SoliDBError> {
        crate::hooks::mark_durable_write();
        let db = self.get_db()?;
        let path = format!(
            "/_api/database/{}/document/{}/{}",
            seg(db)?,
            seg(collection)?,
            seg(key)?
        );
        self.request(reqwest::Method::DELETE, &path, None)?;
        Ok(())
    }

    /// SoliDB has no route that lists a collection's documents: a query does.
    pub fn list(
        &self,
        collection: &str,
        limit: i32,
        offset: i32,
    ) -> Result<Vec<Value>, SoliDBError> {
        // The name goes into the query's text.
        if collection.is_empty()
            || !collection
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(SoliDBError::Request {
                message: format!("invalid collection name {collection:?}"),
            });
        }
        self.query(
            &format!("FOR doc IN {collection} LIMIT {offset}, {limit} RETURN doc"),
            None,
        )
    }

    pub fn query(
        &self,
        sdbql: &str,
        bind_vars: Option<HashMap<String, Value>>,
    ) -> Result<Vec<Value>, SoliDBError> {
        self.query_observed(sdbql, bind_vars, false, |_| ())
            .map(|(rows, _, _)| rows)
    }

    /// The callback reads only the first cursor envelope. No rows or
    /// serialized copies have to be kept for the duration of a cursor.
    pub fn query_observed<T>(
        &self,
        sdbql: &str,
        bind_vars: Option<HashMap<String, Value>>,
        profile: bool,
        observe: impl FnOnce(&Value) -> T,
    ) -> Result<(Vec<Value>, T, usize), SoliDBError> {
        fn take_rows(response: &mut Value) -> Vec<Value> {
            match response.get_mut("result").map(Value::take) {
                Some(Value::Array(rows)) => rows,
                _ => Vec::new(),
            }
        }
        crate::hooks::mark_if_sdbql_writes(sdbql);
        let db = self.get_db()?;
        let mut payload = serde_json::json!({
            "query": sdbql
        });
        if profile {
            payload["profile"] = serde_json::json!("counters");
        }
        if let Some(bv) = bind_vars {
            payload["bindVars"] = serde_json::json!(bv);
        }
        let path = format!("/_api/database/{}/cursor", seg(db)?);
        let (mut response, mut size) =
            self.request_sized(reqwest::Method::POST, &path, Some(&payload), None, None)?;
        let stats = observe(&response);

        // Drain the cursor to completion. SolidB caps each batch at `batchSize`
        // (default 1000) and, when more rows remain, returns `has_more: true`
        // plus a cursor `id` to be followed via `PUT /_api/cursor/{id}`. Reading
        // only the first batch silently truncates any result set larger than one
        // batch — e.g. graph sync's `fetch_keys` on a >1000-node graph would miss
        // the tail keys, misclassify already-stored docs as new, and abort the
        // rebuild with a duplicate-`_key` INSERT. Following the cursor makes
        // `query` return the full result set for every caller.
        let mut results = take_rows(&mut response);
        let mut has_more = response
            .get("has_more")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut cursor_id = response
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string);
        while has_more {
            let Some(id) = cursor_id.as_deref() else {
                break;
            };
            let (mut batch, len) = self.request_sized(
                reqwest::Method::PUT,
                &format!("/_api/cursor/{}", seg(id)?),
                None,
                None,
                None,
            )?;
            size += len;
            results.extend(take_rows(&mut batch));
            has_more = batch
                .get("has_more")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            cursor_id = batch.get("id").and_then(Value::as_str).map(str::to_string);
        }
        Ok((results, stats, size))
    }

    pub fn explain(
        &self,
        sdbql: &str,
        bind_vars: Option<HashMap<String, Value>>,
    ) -> Result<Value, SoliDBError> {
        let db = self.get_db()?;
        let mut payload = serde_json::json!({
            "query": sdbql
        });
        if let Some(bv) = bind_vars {
            payload["bindVars"] = serde_json::json!(bv);
        }
        let path = format!("/_api/database/{}/explain", seg(db)?);
        let response: Value = self.request(reqwest::Method::POST, &path, Some(&payload))?;
        Ok(response)
    }

    pub fn begin_transaction(&self, isolation_level: Option<&str>) -> Result<String, SoliDBError> {
        let db = seg(self.get_db()?)?;
        let response = self.request(
            reqwest::Method::POST,
            &format!("/_api/database/{db}/transaction/begin"),
            Some(
                &serde_json::json!({"isolationLevel":isolation_level.unwrap_or("read_committed")}),
            ),
        )?;
        // See the note in `model::crud::begin_transaction`: the server calls
        // this field `id`, not `tx_id`.
        response
            .get("tx_id")
            .or_else(|| response.get("id"))
            .and_then(|t| t.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .ok_or_else(|| SoliDBError::Request {
                message: format!("No transaction id in response: {response}"),
            })
    }

    pub fn commit_transaction(&self, tx_id: &str) -> Result<(), SoliDBError> {
        let url = format!(
            "{}/_api/database/{}/transaction/{}/commit",
            self.base_url,
            seg(self.get_db()?)?,
            seg(tx_id)?
        );
        let mut request = self.apply_auth(commit_client()?.post(url));
        if let Some(timeout) = crate::hooks::current_db_timeout() {
            request = request.timeout(timeout);
        }
        let tx_id = tx_id.to_owned();
        let result = block_on(async move { check_commit(&tx_id, request.send().await).await });
        if !matches!(result, Err(SoliDBError::Request { .. })) {
            crate::hooks::mark_durable_write();
        }
        result
    }

    pub fn rollback_transaction(&self, tx_id: &str) -> Result<(), SoliDBError> {
        self.request(
            reqwest::Method::POST,
            &format!(
                "/_api/database/{}/transaction/{}/rollback",
                seg(self.get_db()?)?,
                seg(tx_id)?
            ),
            None,
        )?;
        Ok(())
    }

    pub fn create_index(
        &self,
        collection: &str,
        name: &str,
        fields: Vec<String>,
        unique: bool,
        index_type: &str,
    ) -> Result<Value, SoliDBError> {
        let db = self.get_db()?;
        // Server-recognized types: hash, persistent (skiplist/btree aliases),
        // fulltext, bloom, cuckoo. The old `sparse` key was dropped — the
        // server never read it.
        let payload = serde_json::json!({
            "name": name,
            "type": index_type,
            "fields": fields,
            "unique": unique
        });
        // SolidB index routes are `/_api/database/{db}/index/{collection}`
        // (NOT `/{collection}/indexes` — that path was retired and now
        // 404s, which used to silently corrupt every migration that
        // declared an index because the error was swallowed by
        // exec_db_sync into a string return value).
        let path = format!("/_api/database/{}/index/{}", seg(db)?, seg(collection)?);
        let response: Value = self.request(reqwest::Method::POST, &path, Some(&payload))?;
        Ok(response)
    }

    pub fn create_vector_index(
        &self,
        collection: &str,
        name: &str,
        field: &str,
        dimension: usize,
        metric: &str,
        quantization: Option<&str>,
    ) -> Result<Value, SoliDBError> {
        let db = self.get_db()?;
        let mut payload = serde_json::json!({
            "name": name,
            "field": field,
            "dimension": dimension,
            "metric": metric,
        });
        if let Some(q) = quantization {
            payload["quantization"] = serde_json::json!(q);
        }
        let path = format!("/_api/database/{}/vector/{}", seg(db)?, seg(collection)?);
        let response: Value = self.request(reqwest::Method::POST, &path, Some(&payload))?;
        Ok(response)
    }

    /// ANN vector search: `POST /_api/database/{db}/vector/{coll}/{index}/search`.
    /// Returns the raw `results` array (each `{doc_key, score, document}`).
    pub fn vector_search(
        &self,
        collection: &str,
        index: &str,
        vector: &[f64],
        limit: usize,
        ef_search: Option<usize>,
    ) -> Result<Vec<Value>, SoliDBError> {
        let db = self.get_db()?;
        let mut body = serde_json::json!({ "vector": vector, "limit": limit });
        if let Some(ef) = ef_search {
            body["ef_search"] = serde_json::json!(ef);
        }
        let path = format!(
            "/_api/database/{}/vector/{}/{}/search",
            seg(db)?,
            seg(collection)?,
            seg(index)?
        );
        let response: Value = self.request(reqwest::Method::POST, &path, Some(&body))?;
        Ok(response
            .get("results")
            .and_then(|r| r.as_array())
            .cloned()
            .unwrap_or_default())
    }

    pub fn drop_vector_index(&self, collection: &str, name: &str) -> Result<(), SoliDBError> {
        let db = self.get_db()?;
        let path = format!(
            "/_api/database/{}/vector/{}/{}",
            seg(db)?,
            seg(collection)?,
            seg(name)?
        );
        self.request(reqwest::Method::DELETE, &path, None)?;
        Ok(())
    }

    pub fn drop_index(&self, collection: &str, name: &str) -> Result<(), SoliDBError> {
        let db = self.get_db()?;
        let path = format!(
            "/_api/database/{}/index/{}/{}",
            seg(db)?,
            seg(collection)?,
            seg(name)?
        );
        self.request(reqwest::Method::DELETE, &path, None)?;
        Ok(())
    }

    pub fn list_indexes(&self, collection: &str) -> Result<Vec<Value>, SoliDBError> {
        let db = self.get_db()?;
        let path = format!("/_api/database/{}/index/{}", seg(db)?, seg(collection)?);
        let response: Value = self.request(reqwest::Method::GET, &path, None)?;
        Ok(response
            .get("indexes")
            .and_then(|i| i.as_array())
            .cloned()
            .unwrap_or_default())
    }

    fn counters_path(&self, collection: &str) -> Result<String, SoliDBError> {
        let db = self.get_db()?;
        Ok(format!(
            "/_api/database/{}/collection/{}/counters",
            seg(db)?,
            seg(collection)?
        ))
    }

    /// Declare that SoliDB numbers `field` of `collection` on insert.
    /// `options` holds what the server's `POST …/counters` takes besides
    /// the field (`start`, `reset`, `timezone`, `prefix`, `suffix`,
    /// `padding`, `durable`, `node`). Returns the counter with its state.
    pub fn create_counter(
        &self,
        collection: &str,
        field: &str,
        options: &Value,
    ) -> Result<Value, SoliDBError> {
        let mut body = match options {
            Value::Object(_) => options.clone(),
            _ => serde_json::json!({}),
        };
        body["field"] = Value::String(field.to_string());
        self.request(
            reqwest::Method::POST,
            &self.counters_path(collection)?,
            Some(&body),
        )
    }

    /// The counters of `collection`, each with where it stands.
    pub fn list_counters(&self, collection: &str) -> Result<Vec<Value>, SoliDBError> {
        let response: Value =
            self.request(reqwest::Method::GET, &self.counters_path(collection)?, None)?;
        Ok(response
            .get("counters")
            .and_then(|c| c.as_array())
            .cloned()
            .unwrap_or_default())
    }

    /// Stop numbering `field`. The stored values and their unique index stay.
    pub fn drop_counter(&self, collection: &str, field: &str) -> Result<(), SoliDBError> {
        let path = format!("{}/{}", self.counters_path(collection)?, seg(field)?);
        self.request(reqwest::Method::DELETE, &path, None)?;
        Ok(())
    }

    /// Make `next` the number the next insert gets.
    pub fn set_counter_next(
        &self,
        collection: &str,
        field: &str,
        next: u64,
    ) -> Result<Value, SoliDBError> {
        let path = format!("{}/{}/next", self.counters_path(collection)?, seg(field)?);
        self.request(
            reqwest::Method::PUT,
            &path,
            Some(&serde_json::json!({ "next": next })),
        )
    }

    fn field_rules_path(&self, collection: &str) -> Result<String, SoliDBError> {
        let db = self.get_db()?;
        Ok(format!(
            "/_api/database/{}/collection/{}/rules",
            seg(db)?,
            seg(collection)?
        ))
    }

    /// Declare what `collection` asks of top-level fields of its documents
    /// (`PUT …/rules`), in place of the rules it had; an empty list removes
    /// them. Returns the rules as stored.
    pub fn set_field_rules(&self, collection: &str, rules: &Value) -> Result<Value, SoliDBError> {
        let response: Value = self.request(
            reqwest::Method::PUT,
            &self.field_rules_path(collection)?,
            Some(&serde_json::json!({ "rules": rules })),
        )?;
        Ok(response
            .get("rules")
            .cloned()
            .unwrap_or(Value::Array(Vec::new())))
    }

    /// The field rules of `collection`, in the order they were declared.
    pub fn list_field_rules(&self, collection: &str) -> Result<Value, SoliDBError> {
        let response: Value = self.request(
            reqwest::Method::GET,
            &self.field_rules_path(collection)?,
            None,
        )?;
        Ok(response
            .get("rules")
            .cloned()
            .unwrap_or(Value::Array(Vec::new())))
    }

    fn foreign_keys_path(&self, collection: &str) -> Result<String, SoliDBError> {
        let db = self.get_db()?;
        Ok(format!(
            "/_api/database/{}/collection/{}/foreign-keys",
            seg(db)?,
            seg(collection)?
        ))
    }

    /// Declare that `field` of `collection` holds the `_key` of a document
    /// of `references`, or null. `options` holds what the server's
    /// `POST …/foreign-keys` takes besides those (`on_delete`: `restrict`,
    /// `cascade` or `set_null`; `by`; `name`). Returns the key as stored.
    /// Refused (409) when stored documents point to a parent that is not
    /// there.
    pub fn create_foreign_key(
        &self,
        collection: &str,
        field: &str,
        references: &str,
        options: &Value,
    ) -> Result<Value, SoliDBError> {
        let mut body = match options {
            Value::Object(_) => options.clone(),
            _ => serde_json::json!({}),
        };
        body["field"] = Value::String(field.to_string());
        body["references"] = Value::String(references.to_string());
        self.request(
            reqwest::Method::POST,
            &self.foreign_keys_path(collection)?,
            Some(&body),
        )
    }

    /// The foreign keys of `collection` (`foreign_keys`) and those of other
    /// collections that refer to it (`referenced_by`).
    pub fn list_foreign_keys(&self, collection: &str) -> Result<Value, SoliDBError> {
        self.request(
            reqwest::Method::GET,
            &self.foreign_keys_path(collection)?,
            None,
        )
    }

    /// Remove the foreign key `name` of `collection`. Its index stays.
    pub fn drop_foreign_key(&self, collection: &str, name: &str) -> Result<(), SoliDBError> {
        let path = format!("{}/{}", self.foreign_keys_path(collection)?, seg(name)?);
        self.request(reqwest::Method::DELETE, &path, None)?;
        Ok(())
    }

    pub fn collection_stats(&self, collection: &str) -> Result<Value, SoliDBError> {
        let db = self.get_db()?;
        let path = format!(
            "/_api/database/{}/collection/{}/stats",
            seg(db)?,
            seg(collection)?
        );
        let response: Value = self.request(reqwest::Method::GET, &path, None)?;
        Ok(response)
    }

    /// Upload a blob using SoliDB's native blob API
    /// (`POST /_api/blob/{db}/{collection}`). The endpoint chunks the file and
    /// stores the chunks in the blob collection, so downloads via either the
    /// blob HTTP API or the DB admin UI see real binary data rather than a
    /// document with a base64 `data` field. Previously this method posted a
    /// regular document with the base64-encoded body, which meant blobs
    /// written from Soli were unreadable from anything that used the real
    /// blob endpoints.
    pub fn store_blob(
        &self,
        collection: &str,
        data: &[u8],
        filename: &str,
        content_type: &str,
    ) -> Result<String, SoliDBError> {
        crate::hooks::mark_durable_write();
        let db = self.get_db()?.to_string();
        let url = format!(
            "{}/_api/blob/{}/{}",
            self.base_url,
            seg(&db)?,
            seg(collection)?
        );
        let client = crate::hooks::db_http_client();

        let data_owned = data.to_vec();
        let filename = filename.to_string();
        let content_type = content_type.to_string();

        let jwt = self.jwt_token.clone();
        let api_key = self.api_key.clone();
        let basic = self.username.clone().zip(self.password.clone());

        block_on(async move {
            let part = reqwest::multipart::Part::bytes(data_owned)
                .file_name(filename)
                .mime_str(&content_type)
                .map_err(|e| SoliDBError::Request {
                    message: format!("Invalid content type: {}", e),
                })?;
            let form = reqwest::multipart::Form::new().part("file", part);

            let mut request = client.post(&url).multipart(form);
            if let Some(jwt) = jwt {
                request = request.header("Authorization", format!("Bearer {}", jwt));
            } else if let Some(api_key) = api_key {
                request = request.header("x-api-key", api_key);
            } else if let Some((u, p)) = basic {
                request = request.basic_auth(u, Some(p));
            }
            request = request.header("Accept", "application/json");

            let response = request.send().await.map_err(|e| SoliDBError::Request {
                message: format!("HTTP request failed: {}", e),
            })?;

            let status = response.status();
            if !status.is_success() {
                let error_text = response
                    .text()
                    .await
                    .unwrap_or_else(|_| "Unknown error".to_string());
                return Err(SoliDBError::Request {
                    message: format!("HTTP {} {}: {}", status, url, error_text),
                });
            }

            let doc: Value = response.json().await.map_err(|e| SoliDBError::Request {
                message: format!("Failed to parse upload response: {}", e),
            })?;

            doc.get("_key")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .ok_or_else(|| SoliDBError::Request {
                    message: "Blob upload response missing _key".to_string(),
                })
        })
    }

    /// Download a blob's raw bytes via SoliDB's native blob API
    /// (`GET /_api/blob/{db}/{collection}/{key}`). Returns the unencoded bytes
    /// the browser (or any client) can use directly.
    pub fn get_blob(&self, collection: &str, blob_id: &str) -> Result<Vec<u8>, SoliDBError> {
        let url = format!(
            "{}/_api/blob/{}/{}/{}",
            self.base_url,
            seg(self.get_db()?)?,
            seg(collection)?,
            seg(blob_id)?
        );
        let client = crate::hooks::db_http_client();

        let jwt = self.jwt_token.clone();
        let api_key = self.api_key.clone();
        let basic = self.username.clone().zip(self.password.clone());

        block_on(async move {
            let mut request = client.get(&url);
            if let Some(jwt) = jwt {
                request = request.header("Authorization", format!("Bearer {}", jwt));
            } else if let Some(api_key) = api_key {
                request = request.header("x-api-key", api_key);
            } else if let Some((u, p)) = basic {
                request = request.basic_auth(u, Some(p));
            }

            let response = request.send().await.map_err(|e| SoliDBError::Request {
                message: format!("HTTP request failed: {}", e),
            })?;

            let status = response.status();
            if !status.is_success() {
                let error_text = response
                    .text()
                    .await
                    .unwrap_or_else(|_| "Unknown error".to_string());
                return Err(SoliDBError::Request {
                    message: format!("HTTP {} {}: {}", status, url, error_text),
                });
            }

            let bytes = response.bytes().await.map_err(|e| SoliDBError::Request {
                message: format!("Failed to read blob bytes: {}", e),
            })?;
            Ok(bytes.to_vec())
        })
    }

    /// Where a raw blob download goes, and the credentials it carries: the URL
    /// of `GET /_api/blob/{db}/{collection}/{key}` (every segment encoded) and
    /// the one auth header [`Self::apply_auth`] would send.
    ///
    /// For a caller that sends the request itself — the attachment route
    /// relays the body to the client as it arrives instead of buffering it
    /// through [`Self::get_blob`].
    pub fn blob_download_target(
        &self,
        collection: &str,
        blob_id: &str,
    ) -> Result<(String, Option<(String, String)>), SoliDBError> {
        let db = self.get_db()?;
        let url = format!(
            "{}/_api/blob/{}/{}/{}",
            self.base_url,
            seg(db)?,
            seg(collection)?,
            seg(blob_id)?
        );
        Ok((url, self.auth_header()))
    }

    /// The credentials as a single header, in [`Self::apply_auth`]'s order.
    fn auth_header(&self) -> Option<(String, String)> {
        use base64::Engine as _;
        if let Some(jwt) = &self.jwt_token {
            Some(("Authorization".to_string(), format!("Bearer {}", jwt)))
        } else if let Some(api_key) = &self.api_key {
            Some(("x-api-key".to_string(), api_key.clone()))
        } else if let (Some(u), Some(p)) = (&self.username, &self.password) {
            let token = base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}"));
            Some(("Authorization".to_string(), format!("Basic {token}")))
        } else {
            None
        }
    }

    /// Fetch blob metadata (the document that describes a blob — name, type,
    /// size, chunks, created). Also exposes `filename` and `content_type`
    /// aliases for callers written against the previous document-backed
    /// implementation of this client.
    pub fn get_blob_metadata(
        &self,
        collection: &str,
        blob_id: &str,
    ) -> Result<serde_json::Value, SoliDBError> {
        let db = self.get_db()?;
        let path = format!(
            "/_api/database/{}/document/{}/{}",
            seg(db)?,
            seg(collection)?,
            seg(blob_id)?
        );
        let response: Value = self.request(reqwest::Method::GET, &path, None)?;

        let mut metadata = serde_json::Map::new();
        if let Some(obj) = response.as_object() {
            for (k, v) in obj.iter() {
                if k != "data" {
                    metadata.insert(k.clone(), v.clone());
                }
            }
        }
        // Compat aliases: the native blob doc uses `name`/`type`, but existing
        // callers read `filename`/`content_type`. Expose both so we don't
        // break them.
        if !metadata.contains_key("filename") {
            if let Some(name) = metadata.get("name").cloned() {
                metadata.insert("filename".to_string(), name);
            }
        }
        if !metadata.contains_key("content_type") {
            if let Some(ty) = metadata.get("type").cloned() {
                metadata.insert("content_type".to_string(), ty);
            }
        }

        Ok(serde_json::Value::Object(metadata))
    }

    pub fn delete_blob(&self, collection: &str, blob_id: &str) -> Result<(), SoliDBError> {
        crate::hooks::mark_durable_write();
        let db = self.get_db()?;
        let path = format!(
            "/_api/database/{}/document/{}/{}",
            seg(db)?,
            seg(collection)?,
            seg(blob_id)?
        );
        self.request(reqwest::Method::DELETE, &path, None)?;
        Ok(())
    }

    // ===== Cron API =====

    /// List all cron entries in the current database.
    pub fn list_crons(&self) -> Result<Vec<Value>, SoliDBError> {
        let db = self.get_db()?;
        let response: Value = self.request(
            reqwest::Method::GET,
            &format!("/_api/database/{}/cron", seg(db)?),
            None,
        )?;
        Ok(extract_array(&response, &["crons", "result", "data"]))
    }

    /// Update a cron entry. `fields` is a JSON object of fields to change.
    pub fn update_cron(&self, id: &str, fields: Value) -> Result<(), SoliDBError> {
        let db = self.get_db()?;
        self.request(
            reqwest::Method::PUT,
            &format!("/_api/database/{}/cron/{}", seg(db)?, seg(id)?),
            Some(&fields),
        )?;
        Ok(())
    }

    /// Delete a cron entry by id.
    pub fn delete_cron(&self, id: &str) -> Result<(), SoliDBError> {
        let db = self.get_db()?;
        self.request(
            reqwest::Method::DELETE,
            &format!("/_api/database/{}/cron/{}", seg(db)?, seg(id)?),
            None,
        )?;
        Ok(())
    }
}

/// Pull an array out of a SolidB list-style response, trying common envelope
/// keys before falling back to treating the response itself as the array.
fn extract_array(response: &Value, keys: &[&str]) -> Vec<Value> {
    for key in keys {
        if let Some(arr) = response.get(*key).and_then(|v| v.as_array()) {
            return arr.clone();
        }
    }
    response.as_array().cloned().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SEC-027: explicit `https://` survives `connect()` round-trip.
    #[test]
    fn connect_preserves_explicit_scheme() {
        let c = SoliDBClient::connect("https://db.example.com:8080").unwrap();
        assert_eq!(c.base_url, "https://db.example.com:8080");
        let c = SoliDBClient::connect("http://db.example.com:8080").unwrap();
        assert_eq!(c.base_url, "http://db.example.com:8080");
    }

    /// SEC-027: unscheme'd remote host upgrades to `https://`.
    #[test]
    fn connect_defaults_remote_to_https() {
        let c = SoliDBClient::connect("db.internal:8080").unwrap();
        assert_eq!(c.base_url, "https://db.internal:8080");
        let c = SoliDBClient::connect("10.0.0.1:6745").unwrap();
        assert_eq!(c.base_url, "https://10.0.0.1:6745");
    }

    /// SEC-027: unscheme'd loopback stays on `http://` so the dev loop
    /// (`localhost` SoliDB) still works without TLS.
    #[test]
    fn connect_defaults_loopback_to_http() {
        let c = SoliDBClient::connect("localhost:6745").unwrap();
        assert_eq!(c.base_url, "http://localhost:6745");
        let c = SoliDBClient::connect("127.0.0.1:6745").unwrap();
        assert_eq!(c.base_url, "http://127.0.0.1:6745");
    }
}

#[cfg(test)]
mod path_encoding_tests {
    use super::*;

    /// A key is one path segment. Left raw, `..` was resolved away by the URL
    /// parser and the request landed on a different endpoint entirely — with
    /// the app's own SoliDB credentials attached.
    #[test]
    fn traversal_in_a_key_cannot_leave_its_segment() {
        let encoded = seg("../../../databases/production").unwrap();
        assert!(!encoded.contains('/'), "{encoded}");
        assert_eq!(encoded, "..%2F..%2F..%2Fdatabases%2Fproduction");

        let path = format!(
            "/_api/database/{}/document/{}/{}",
            seg("app").unwrap(),
            seg("posts").unwrap(),
            encoded
        );
        assert_eq!(
            path,
            "/_api/database/app/document/posts/..%2F..%2F..%2Fdatabases%2Fproduction"
        );
    }

    /// `?` and `#` would otherwise start a query string or fragment, silently
    /// dropping the rest of the intended path.
    #[test]
    fn query_and_fragment_characters_are_encoded() {
        assert_eq!(seg("a?b#c").unwrap(), "a%3Fb%23c");
        assert_eq!(seg("a b").unwrap(), "a%20b");
        assert_eq!(seg("100%").unwrap(), "100%25");
    }

    /// Ordinary keys must survive untouched, or every existing document read
    /// would break.
    #[test]
    fn ordinary_keys_are_unchanged() {
        assert_eq!(
            seg("019329ab-7c4d-7e00-8000-1f2b3c4d5e6f").unwrap(),
            "019329ab-7c4d-7e00-8000-1f2b3c4d5e6f"
        );
        assert_eq!(seg("posts").unwrap(), "posts");
        assert_eq!(seg("user_42").unwrap(), "user_42");
        // Dots inside a name are fine; only the pure-dot segments climb.
        assert_eq!(seg("a.b").unwrap(), "a.b");
        assert_eq!(seg("...").unwrap(), "...");
    }

    /// `.` and `..` survive percent-encoding unchanged and the URL parser
    /// resolves them (and their `%2E` spellings), so they must be refused.
    #[test]
    fn dot_and_empty_segments_are_refused() {
        for bad in ["", ".", ".."] {
            let err = seg(bad).expect_err("pure-dot / empty segment must be refused");
            assert!(err.to_string().contains("invalid path segment"), "{err}");
        }
    }
}
