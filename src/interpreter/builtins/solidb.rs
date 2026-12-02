//! SoliDB client built-in functions.

use crate::interpreter::call_shape::CallShape;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::LazyLock;
use std::sync::RwLock;

use crate::solidb_http::SoliDBClient;
use base64::{engine::general_purpose::STANDARD, Engine as _};

use crate::interpreter::environment::Environment;
use crate::interpreter::value::{HashKey, Instance, NativeFunction, Value};

// Execute DB operation synchronously and propagate errors as Soli
// runtime exceptions (the surrounding NativeFunction closure already
// returns `Result<Value, String>`, so an Err here surfaces to user
// code that can `rescue` it — and to the migration runner, which used
// to silently stamp "Applied" because the previous implementation
// converted DB errors into the literal string "Error: ..." instead).
fn exec_db_sync<F>(f: F) -> Result<Value, String>
where
    F: FnOnce() -> Result<String, String>,
{
    let json_str = f()?;
    // One-pass into Soli Value when the body is JSON; otherwise keep the raw
    // text (some endpoints return plain strings / non-JSON diagnostics).
    match crate::interpreter::value::parse_json(&json_str) {
        Ok(v) => Ok(v),
        Err(_) => Ok(Value::String(json_str.into())),
    }
}

/// Argument `at` of `solidb_<method>()` as a string.
fn string_arg(args: &[Value], at: usize, method: &str, what: &str) -> Result<String, String> {
    match args.get(at) {
        Some(Value::String(s)) => Ok(s.to_string()),
        Some(other) => Err(format!(
            "{}() expects string {}, got {}",
            method,
            what,
            other.type_name()
        )),
        None => Err(format!("{}() expects a {}", method, what)),
    }
}

/// Execute DB operation that returns serde_json::Value directly.
/// This skips the double JSON conversion (Value -> String -> Value).
/// Errors propagate as Soli runtime exceptions (see exec_db_sync).
fn exec_db_json<F>(f: F) -> Result<Value, String>
where
    F: FnOnce() -> Result<serde_json::Value, String>,
{
    let json = f()?;
    Ok(crate::interpreter::value::json_to_value(json).unwrap_or(Value::Null))
}

/// Seconds stored on a Solidb instance by `db.timeout(secs)`.
const TIMEOUT_FIELD: &str = "_timeout_secs";

/// Parse a positive finite number of seconds from an Int or Float.
/// Same contract as `Model.timeout` / HTTP `{"timeout": n}`: a typo raises
/// rather than silently keeping the 10s client default.
fn parse_positive_secs(value: &Value, what: &str) -> Result<f64, String> {
    let secs = match value {
        Value::Int(n) => *n as f64,
        Value::Float(f) => *f,
        other => {
            return Err(format!(
                "{} expects a number of seconds, got {}",
                what,
                other.type_name()
            ))
        }
    };
    if !secs.is_finite() || secs <= 0.0 {
        return Err(format!(
            "{} expects a positive number of seconds, got {}",
            what, secs
        ));
    }
    Ok(secs)
}

fn instance_timeout_secs(instance: &Instance) -> Option<f64> {
    match instance.get(TIMEOUT_FIELD) {
        Some(Value::Float(f)) => Some(f),
        Some(Value::Int(n)) => Some(n as f64),
        _ => None,
    }
}

/// Options hash for `db.query(sdbql, binds, { "timeout": n })`.
/// Unknown keys raise so a typo cannot silently do nothing.
fn parse_query_options(value: &Value) -> Result<Option<f64>, String> {
    let Value::Hash(hash) = value else {
        return Err(format!(
            "query() expects an options hash as the third argument, got {}",
            value.type_name()
        ));
    };
    let mut timeout_secs = None;
    for (k, v) in hash.borrow().iter() {
        let HashKey::String(key) = k else {
            continue;
        };
        match key.as_ref() {
            "timeout" => {
                if !matches!(v, Value::Null) {
                    timeout_secs = Some(parse_positive_secs(v, "query() timeout")?);
                }
            }
            other => {
                return Err(format!(
                    "query() unknown option '{}'; expected timeout",
                    other
                ))
            }
        }
    }
    Ok(timeout_secs)
}

/// True when `sdbql` is a data-modification (or DDL) statement.
///
/// `grouped` only coalesces reads — a write via `db.query` must still run
/// immediately, matching Model `create`/`update`/`delete`. Strings and
/// comments are skipped so `FILTER doc.status == "INSERT"` is not a write.
pub(crate) fn sdbql_is_data_modification(sdbql: &str) -> bool {
    let bytes = sdbql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        // `//` line comment
        if c == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // `/* … */` block comment
        if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = i.saturating_add(2);
            continue;
        }
        // Quoted string — skip contents, including escaped quotes.
        if c == b'"' || c == b'\'' {
            let quote = c;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = i.saturating_add(2);
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if is_write_keyword(&sdbql[start..i]) {
                return true;
            }
            continue;
        }
        i += 1;
    }
    false
}

fn is_write_keyword(word: &str) -> bool {
    word.eq_ignore_ascii_case("INSERT")
        || word.eq_ignore_ascii_case("UPDATE")
        || word.eq_ignore_ascii_case("REMOVE")
        || word.eq_ignore_ascii_case("DELETE")
        || word.eq_ignore_ascii_case("UPSERT")
        || word.eq_ignore_ascii_case("REPLACE")
        || word.eq_ignore_ascii_case("CREATE")
        || word.eq_ignore_ascii_case("DROP")
        || word.eq_ignore_ascii_case("TRUNCATE")
        || word.eq_ignore_ascii_case("GRANT")
        || word.eq_ignore_ascii_case("REVOKE")
        || word.eq_ignore_ascii_case("ALTER")
}

/// Connect, select the database, and apply basic auth if the instance carries
/// any — the four lines that open every `Solidb` verb.
///
/// They were written out at each of the twenty-four call sites, identically,
/// which is how the error message came to say "Failed to connect" without
/// naming the host it failed to reach.
fn connected_client(
    host: &str,
    database: &str,
    auth_username: &Option<String>,
    auth_password: &Option<String>,
) -> Result<SoliDBClient, String> {
    let mut client =
        SoliDBClient::connect(host).map_err(|e| format!("Failed to connect to {host}: {e}"))?;
    client.set_database(database);
    if let (Some(u), Some(p)) = (auth_username.as_deref(), auth_password.as_deref()) {
        client = client.with_basic_auth(u, p);
    }
    Ok(client)
}

/// Whether this Solidb instance talks to the same host + database the ORM
/// uses, so a `db.query` inside `grouped` can join the coalesced batch.
fn targets_orm_endpoint(host: &str, database: &str) -> bool {
    if crate::db::is_sql() {
        return false;
    }
    if database != crate::interpreter::builtins::model::db_config::get_database_name() {
        return false;
    }
    let Ok(client) = SoliDBClient::connect(host) else {
        return false;
    };
    let (scheme, host) = crate::interpreter::builtins::model::db_scheme_and_host();
    let orm = format!("{}{}", scheme, host);
    client.base_url().trim_end_matches('/') == orm.trim_end_matches('/')
}

/// Delete a file over the native driver when this Solidb instance is the
/// ORM's own endpoint. A file is a document of a blob collection, and the
/// driver's document delete takes its chunks with it, as HTTP's does. HTTP's
/// also compacted the collection before answering (SoliDB up to 3.1.1),
/// which cost ~800 ms per deleted file in an app. `None`: use HTTP — another
/// host or database, the driver off or unreachable.
fn delete_blob_over_driver(
    host: &str,
    database: &str,
    collection: &str,
    blob_id: &str,
) -> Option<Result<(), String>> {
    #[cfg(feature = "solidb-driver")]
    {
        if !targets_orm_endpoint(host, database) {
            return None;
        }
        crate::interpreter::builtins::model::crud::mark_durable_write();
        let url = format!(
            "/_api/database/{}/document/{}/{}",
            database, collection, blob_id
        );
        crate::solidb_driver::try_delete(collection, blob_id)
            .map(|r| r.map(|_| ()).map_err(|e| e.document_error(&url)))
    }
    #[cfg(not(feature = "solidb-driver"))]
    {
        let _ = (host, database, collection, blob_id);
        None
    }
}

fn should_coalesce_raw_query(host: &str, database: &str, sdbql: &str) -> bool {
    crate::interpreter::builtins::model::batch::is_active()
        && !sdbql_is_data_modification(sdbql)
        && targets_orm_endpoint(host, database)
}

fn rows_to_array(rows: Vec<serde_json::Value>) -> Value {
    let values: Vec<Value> = rows
        .into_iter()
        .map(crate::interpreter::builtins::model::json_to_value_owned)
        .collect();
    Value::Array(Rc::new(RefCell::new(values)))
}

/// Run `db.query`: apply the per-call/instance timeout, join a live `grouped`
/// batch when this is a read against the ORM endpoint, otherwise hit SoliDB
/// through this instance's own client.
fn run_solidb_query(
    host: String,
    database: String,
    auth_username: Option<String>,
    auth_password: Option<String>,
    sdbql: String,
    bind_vars: Option<HashMap<String, serde_json::Value>>,
    timeout_secs: Option<f64>,
) -> Result<Value, String> {
    let _db_timeout = crate::interpreter::builtins::model::crud::scoped_db_timeout(timeout_secs);

    if should_coalesce_raw_query(&host, &database, &sdbql) {
        return Ok(crate::interpreter::builtins::model::batch::register(
            sdbql,
            bind_vars.unwrap_or_default(),
            Box::new(|rows| Ok(rows_to_array(rows))),
        ));
    }

    exec_db_json(move || {
        let mut client =
            SoliDBClient::connect(&host).map_err(|e| format!("Failed to connect: {}", e))?;
        client.set_database(&database);
        if let (Some(u), Some(p)) = (auth_username.as_deref(), auth_password.as_deref()) {
            client = client.with_basic_auth(u, p);
        }
        let results = client
            .query(&sdbql, bind_vars)
            .map_err(|e| format!("Query failed: {}", e))?;
        Ok(serde_json::Value::Array(results))
    })
}

static SOLIDB_STATES: LazyLock<RwLock<HashMap<usize, SolidbState>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));
static SOLIDB_NEXT_ID: AtomicUsize = AtomicUsize::new(1);

struct SolidbState {
    host: String,
    database: String,
    auth_username: Option<String>,
    // SEC-073: auth_password is retained for the lifetime of the Solidb
    // instance (until close() is called). Each DB operation clones the
    // password and passes it to with_basic_auth(). There is no JWT or
    // short-lived token — the raw credentials stay in memory. This is
    // acceptable for process-resident credentials but means memory dumps
    // or core dumps could expose them. Consider using a HashMap backed by
    // mmap'd memory or a keyring for higher-sensitivity deployments.
    auth_password: Option<String>,
    connected: bool,
}

impl SolidbState {
    fn new(host: String, database: String) -> Self {
        Self {
            host,
            database,
            auth_username: None,
            auth_password: None,
            connected: false,
        }
    }
}

pub fn register_solidb_builtins(env: &mut Environment) {
    register_global_solidb_functions(env);
    register_solidb_class(env);
}

fn register_global_solidb_functions(env: &mut Environment) {
    env.define(
        "solidb_connect".to_string(),
        Value::NativeFunction(NativeFunction::new("solidb_connect", Some(1), |args| {
            let addr = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "solidb_connect() expects string address, got {}",
                        other.type_name()
                    ))
                }
            };

            exec_db_sync(move || {
                let client = SoliDBClient::connect(&addr)
                    .map_err(|e| format!("Failed to connect to SoliDB: {}", e))?;
                let version = client.ping().map_err(|e| format!("Ping failed: {}", e))?;
                Ok(format!("Connected (ping: {})", version))
            })
        })),
    );

    env.define(
        "solidb_ping".to_string(),
        Value::NativeFunction(NativeFunction::new("solidb_ping", Some(1), |args| {
            let addr = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "solidb_ping() expects string address, got {}",
                        other.type_name()
                    ))
                }
            };

            exec_db_sync(move || {
                let client = SoliDBClient::connect(&addr)
                    .map_err(|e| format!("Failed to connect: {}", e))?;
                let timestamp = client.ping().map_err(|e| format!("Ping failed: {}", e))?;
                Ok(timestamp.to_string())
            })
        })),
    );

    env.define(
        "solidb_auth".to_string(),
        Value::NativeFunction(NativeFunction::new("solidb_auth", Some(4), |args| {
            let addr = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "solidb_auth() expects string address as first argument, got {}",
                        other.type_name()
                    ))
                }
            };

            let _database = match &args[1] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "solidb_auth() expects string database as second argument, got {}",
                        other.type_name()
                    ))
                }
            };

            let username = match &args[2] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "solidb_auth() expects string username as third argument, got {}",
                        other.type_name()
                    ))
                }
            };

            let password = match &args[3] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "solidb_auth() expects string password as fourth argument, got {}",
                        other.type_name()
                    ))
                }
            };

            exec_db_sync(move || {
                let _client = SoliDBClient::connect(&addr)
                    .map_err(|e| format!("Failed to connect: {}", e))?
                    .with_basic_auth(&username, &password);
                Ok("Authenticated".to_string())
            })
        })),
    );

    env.define(
        "solidb_query".to_string(),
        Value::NativeFunction(NativeFunction::new("solidb_query", None, |args| {
            if args.len() < 3 || args.len() > 4 {
                return Err(format!(
                    "solidb_query() expects 3 or 4 arguments (host, database, sdbql[, bind_vars]), got {}",
                    args.len()
                ));
            }
            let addr = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "solidb_query() expects string address as first argument, got {}",
                        other.type_name()
                    ))
                }
            };

            let database = match &args[1] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "solidb_query() expects string database as second argument, got {}",
                        other.type_name()
                    ))
                }
            };

            let sdbql = match &args[2] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "solidb_query() expects string SDBQL query as third argument, got {}",
                        other.type_name()
                    ))
                }
            };

            let bind_vars = if args.len() > 3 {
                match &args[3] {
                    Value::Hash(hash) => {
                        let mut map = std::collections::HashMap::new();
                        for (k, v) in hash.borrow().iter() {
                            if let HashKey::String(key) = k {
                                map.insert(key.to_string(), value_to_json(v)?);
                            }
                        }
                        Some(map)
                    }
                    _ => None,
                }
            } else {
                None
            };

            exec_db_json(move || {
                let mut client = SoliDBClient::connect(&addr)
                    .map_err(|e| format!("Failed to connect: {}", e))?;
                client.set_database(&database);
                let results = client
                    .query(&sdbql, bind_vars)
                    .map_err(|e| format!("Query failed: {}", e))?;
                // Return directly as JSON array - skip string serialization
                Ok(serde_json::Value::Array(results))
            })
        })),
    );
}

/// What the calls with options accept. An index declared `{"uniqe": true}` was
/// created without being unique.
fn call_shape(method: &str) -> Option<CallShape> {
    let shape = match method {
        "create_columnar" => CallShape::up_to(3).hash_options(2, "compression:String"),
        "create_counter" => CallShape::up_to(3).options(
            2,
            "start:Int reset:String timezone:String prefix:String suffix:String padding:Int \
             durable:Bool",
        ),
        // `sparse` never did anything and is in migrations already run.
        "create_index" => CallShape::up_to(4).hash_options(3, "unique:Bool type:String sparse"),
        "create_vector_index" => {
            CallShape::up_to(5).hash_options(4, "metric:String quantization:String")
        }
        "create_foreign_key" => {
            CallShape::up_to(4).options(3, "name:String on_delete:String by:String")
        }
        _ => return None,
    };
    Some(shape.of_a_method())
}

fn register_solidb_class(env: &mut Environment) {
    // Each instance method is registered twice from the same closure: as a
    // standalone `solidb_<name>` global (legacy / explicit form) and as a
    // class native_method so `db.<name>(...)` routes through the executor's
    // instance-method dispatch. The class is built after this loop and given
    // to the constructor closure below.
    let mut native_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();

    let method_definitions = vec![
        ("auth", 2),
        ("query", 1),
        ("timeout", 1),
        ("get", 2),
        ("insert", 3),
        ("update", 3),
        ("upsert", 3),
        ("delete", 2),
        ("list", 1),
        ("explain", 1),
        ("ping", 0),
        ("connected", 0),
        ("close", 0),
        ("create_collection", 1),
        ("drop_collection", 1),
        ("prune_collection", 2),
        ("create_columnar", 2),
        ("drop_columnar", 1),
        ("list_columnar", 0),
        ("list_collections", 0),
        ("collection_stats", 1),
        ("create_index", 3),
        ("create_vector_index", 4),
        ("drop_index", 2),
        ("drop_vector_index", 2),
        ("list_indexes", 1),
        ("create_counter", 2),
        ("drop_counter", 2),
        ("list_counters", 1),
        ("set_counter_next", 3),
        ("set_field_rules", 2),
        ("list_field_rules", 1),
        ("create_foreign_key", 3),
        ("drop_foreign_key", 2),
        ("list_foreign_keys", 1),
        ("store_blob", 4),
        ("get_blob", 2),
        ("get_blob_metadata", 2),
        ("delete_blob", 2),
        ("blob_response", 3),
    ];

    for (method_name, min_args) in method_definitions {
        let method = method_name.to_string();
        let arity = min_args + 1;
        // `create_collection` accepts an optional `collection_type` arg;
        // `query` accepts optional `bind_vars` and `options` hashes. Both
        // register variadic and validate arg counts inside the dispatch arm.
        let variadic = matches!(
            method_name,
            "create_collection"
                | "query"
                | "create_columnar"
                | "blob_response"
                | "create_counter"
                | "create_index"
                | "create_vector_index"
                | "create_foreign_key"
        );
        let registered_arity = if variadic { None } else { Some(arity) };
        // User-facing arity (without the implicit instance arg) for the
        // class native_method. Method dispatch in the executor prepends
        // the instance automatically.
        let user_arity = if variadic { None } else { Some(min_args) };

        let inner = Rc::new(NativeFunction::new(
            format!("solidb_{}", method_name),
            registered_arity,
            move |args| {
                if args.len() < arity {
                    return Err(format!(
                        "solidb_{}() requires at least {} argument(s)",
                        method, arity
                    ));
                }

                if let Some(shape) = call_shape(&method) {
                    shape.check(&method, args)?;
                }

                let instance_rc = match &args[0] {
                    Value::Instance(inst) => inst.clone(),
                    other => {
                        return Err(format!(
                            "solidb_{}() must be called on a Solidb instance, got {}",
                            method,
                            other.type_name()
                        ))
                    }
                };

                let instance_id = {
                    let inst_guard = instance_rc.borrow();
                    match inst_guard.get("_id") {
                        Some(Value::Int(id)) => id as usize,
                        _ => return Err("Solidb instance missing _id".to_string()),
                    }
                };

                let states = SOLIDB_STATES.read().map_err(|e| e.to_string())?;
                let state = states
                    .get(&instance_id)
                    .ok_or_else(|| "Solidb instance not found".to_string())?;

                let host = state.host.clone();
                let database = state.database.clone();
                let auth_username = state.auth_username.clone();
                let auth_password = state.auth_password.clone();
                let state_connected = state.connected;
                drop(states);

                match method.as_str() {
                    "auth" => {
                        let username = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "auth() expects string username, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let password = match &args[2] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "auth() expects string password, got {}",
                                    other.type_name()
                                ))
                            }
                        };

                        let mut states = SOLIDB_STATES.write().map_err(|e| e.to_string())?;
                        let state = states
                            .get_mut(&instance_id)
                            .ok_or_else(|| "Solidb instance not found".to_string())?;
                        state.auth_username = Some(username.clone().to_string());
                        state.auth_password = Some(password.clone().to_string());
                        state.connected = true;
                        drop(states);

                        exec_db_sync(move || {
                            let _client = SoliDBClient::connect(&host)
                                .map_err(|e| format!("Failed to connect: {}", e))?
                                .with_basic_auth(&username, &password);
                            Ok("Authenticated".to_string())
                        })
                    }
                    "timeout" => {
                        if args.len() != 2 {
                            return Err(format!(
                                "timeout() expects 1 argument (seconds), got {}",
                                args.len() - 1
                            ));
                        }
                        let secs = parse_positive_secs(&args[1], "timeout()")?;
                        instance_rc
                            .borrow_mut()
                            .set(TIMEOUT_FIELD, Value::Float(secs));
                        Ok(Value::Instance(instance_rc))
                    }
                    "query" => {
                        if args.len() < 2 || args.len() > 4 {
                            return Err(format!(
                                "query() expects 1 to 3 arguments (sdbql[, bind_vars[, options]]), got {}",
                                args.len() - 1
                            ));
                        }
                        let sdbql = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "query() expects string SDBQL, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let bind_vars = if args.len() > 2 {
                            match &args[2] {
                                Value::Hash(hash) => {
                                    let mut map = std::collections::HashMap::new();
                                    for (k, v) in hash.borrow().iter() {
                                        if let HashKey::String(key) = k {
                                            map.insert(key.to_string(), value_to_json(v)?);
                                        }
                                    }
                                    Some(map)
                                }
                                Value::Null => None,
                                other => {
                                    return Err(format!(
                                        "query() expects a bind-vars hash, got {}",
                                        other.type_name()
                                    ))
                                }
                            }
                        } else {
                            None
                        };
                        let options_timeout = if args.len() > 3 {
                            parse_query_options(&args[3])?
                        } else {
                            None
                        };
                        let timeout_secs = options_timeout
                            .or_else(|| instance_timeout_secs(&instance_rc.borrow()));
                        run_solidb_query(
                            host,
                            database,
                            auth_username,
                            auth_password,
                            sdbql.to_string(),
                            bind_vars,
                            timeout_secs,
                        )
                    }
                    "get" => {
                        let collection = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "get() expects string collection, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let key = match &args[2] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "get() expects string key, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_json(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            let doc = client
                                .get(&collection, &key)
                                .map_err(|e| format!("Get failed: {}", e))?;
                            // Return doc or null if not found
                            Ok(doc.unwrap_or(serde_json::Value::Null))
                        })
                    }
                    "insert" => {
                        let collection = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "insert() expects string collection, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let key = match &args[2] {
                            Value::String(s) => Some(s.clone()),
                            Value::Null => None,
                            other => {
                                return Err(format!(
                                    "insert() expects string or null key, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let document = value_to_json(&args[3])?;
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_json(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            let result = client
                                .insert(&collection, key.as_deref(), document)
                                .map_err(|e| format!("Insert failed: {}", e))?;
                            Ok(result)
                        })
                    }
                    "update" | "upsert" => {
                        let collection = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "{}() expects string collection, got {}",
                                    method,
                                    other.type_name()
                                ))
                            }
                        };
                        let key = match &args[2] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "{}() expects string key, got {}",
                                    method,
                                    other.type_name()
                                ))
                            }
                        };
                        let document = value_to_json(&args[3])?;
                        let merge = method == "upsert";
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_json(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            let missing = merge
                                && client
                                    .get(&collection, &key)
                                    .map_err(|e| format!("Upsert failed: {}", e))?
                                    .is_none();
                            if missing {
                                return client
                                    .insert(&collection, Some(&key), document)
                                    .map_err(|e| format!("Upsert failed: {}", e));
                            }
                            let result = client
                                .update(&collection, &key, document, merge)
                                .map_err(|e| format!("Update failed: {}", e))?;
                            Ok(result)
                        })
                    }
                    "delete" => {
                        let collection = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "delete() expects string collection, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let key = match &args[2] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "delete() expects string key, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .delete(&collection, &key)
                                .map_err(|e| format!("Delete failed: {}", e))?;
                            Ok("OK".to_string())
                        })
                    }
                    "list" => {
                        let collection = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "list() expects string collection, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_json(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            let docs = client
                                .list(&collection, 100, 0)
                                .map_err(|e| format!("List failed: {}", e))?;
                            // Return directly as JSON array - skip string serialization
                            Ok(serde_json::Value::Array(docs))
                        })
                    }
                    "explain" => {
                        let sdbql = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "explain() expects string SDBQL, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let bind_vars = if args.len() > 2 {
                            match &args[2] {
                                Value::Hash(hash) => {
                                    let mut map = std::collections::HashMap::new();
                                    for (k, v) in hash.borrow().iter() {
                                        if let HashKey::String(key) = k {
                                            map.insert(key.to_string(), value_to_json(v)?);
                                        }
                                    }
                                    Some(map)
                                }
                                _ => None,
                            }
                        } else {
                            None
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_json(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            let explanation = client
                                .explain(&sdbql, bind_vars)
                                .map_err(|e| format!("Explain failed: {}", e))?;
                            Ok(explanation)
                        })
                    }
                    "ping" => {
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            let timestamp =
                                client.ping().map_err(|e| format!("Ping failed: {}", e))?;
                            Ok(timestamp.to_string())
                        })
                    }
                    "connected" => Ok(Value::Bool(state_connected)),
                    "close" => {
                        // SEC-073: Remove state from global HashMap to free memory.
                        // The password field is dropped here implicitly; there is
                        // no JWT bootstrap step that would let us zero it sooner.
                        let mut states = SOLIDB_STATES.write().map_err(|e| e.to_string())?;
                        states.remove(&instance_id);
                        Ok(Value::Bool(true))
                    }
                    "create_collection" => {
                        let name = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "create_collection() expects string name, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let collection_type = if args.len() > 2 {
                            match &args[2] {
                                Value::String(s) if s.is_empty() => None,
                                Value::String(s) => Some(s.clone()),
                                Value::Null => None,
                                other => {
                                    return Err(format!(
                                        "create_collection() expects string or null type, got {}",
                                        other.type_name()
                                    ))
                                }
                            }
                        } else {
                            None
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        if collection_type.as_deref() == Some("columnar") {
                            return Err(
                                "create_collection() does not make columnar stores: use create_columnar()"
                                    .to_string(),
                            );
                        }
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .create_collection(&name, collection_type.as_deref())
                                .map_err(|e| format!("Create collection failed: {}", e))?;
                            Ok(format!("Created collection: {}", name))
                        })
                    }
                    "create_columnar" => {
                        let name = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "create_columnar() expects string name, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let columns = match args.get(2) {
                            Some(cols @ Value::Array(_)) => {
                                crate::interpreter::value::value_to_json(cols)?
                            }
                            _ => {
                                return Err("create_columnar() expects an array of column hashes \
                                     ({\"name\", \"type\", \"nullable\"?, \"indexed\"?})"
                                    .to_string())
                            }
                        };
                        let compression = match args.get(3) {
                            Some(Value::Hash(opts)) => {
                                use crate::interpreter::value::HashKey;
                                let mut c = None;
                                for (k, v) in opts.borrow().iter() {
                                    if let (HashKey::String(key), Value::String(s)) = (k, v) {
                                        if key.as_str() == "compression" {
                                            c = Some(s.to_string());
                                        }
                                    }
                                }
                                c
                            }
                            Some(Value::String(s)) => Some(s.to_string()),
                            _ => None,
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            let resp = client
                                .create_columnar(&name, &columns, compression.as_deref())
                                .map_err(|e| format!("Create columnar failed: {}", e))?;
                            Ok(resp.to_string())
                        })
                    }
                    "drop_columnar" => {
                        let name = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "drop_columnar() expects string name, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .drop_columnar(&name)
                                .map_err(|e| format!("Drop columnar failed: {}", e))?;
                            Ok(format!("Dropped columnar store: {}", name))
                        })
                    }
                    "list_columnar" => {
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            let list = client
                                .list_columnar()
                                .map_err(|e| format!("List columnar failed: {}", e))?;
                            Ok(serde_json::Value::Array(list).to_string())
                        })
                    }
                    "prune_collection" => {
                        let name = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "prune_collection() expects string name, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let older_than = match &args[2] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "prune_collection() expects an RFC3339 timestamp, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            let deleted = client
                                .prune_collection(&name, &older_than)
                                .map_err(|e| format!("Prune failed: {}", e))?;
                            // exec_db_sync parses the string as JSON → Int.
                            Ok(deleted.to_string())
                        })
                    }
                    "drop_collection" => {
                        let name = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "drop_collection() expects string name, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .drop_collection(&name)
                                .map_err(|e| format!("Drop collection failed: {}", e))?;
                            Ok(format!("Dropped collection: {}", name))
                        })
                    }
                    "list_collections" => {
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_json(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            let collections = client
                                .list_collections()
                                .map_err(|e| format!("List collections failed: {}", e))?;
                            // Return directly as JSON array - skip string serialization
                            Ok(serde_json::Value::Array(collections))
                        })
                    }
                    "collection_stats" => {
                        let collection = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "collection_stats() expects string collection, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_json(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            let stats = client
                                .collection_stats(&collection)
                                .map_err(|e| format!("Collection stats failed: {}", e))?;
                            Ok(stats)
                        })
                    }
                    "create_index" => {
                        let collection = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "create_index() expects string collection, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let name = match &args[2] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "create_index() expects string index name, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let fields: Vec<String> = match &args[3] {
                            Value::Array(arr) => {
                                let borrowed = arr.borrow();
                                borrowed
                                    .iter()
                                    .map(|v| match v {
                                        Value::String(s) | Value::Symbol(s) => Ok(s.to_string()),
                                        other => Err(format!(
                                            "create_index() expects string fields, got {}",
                                            other.type_name()
                                        )),
                                    })
                                    .collect::<Result<_, String>>()?
                            }
                            Value::String(s) => vec![s.clone().to_string()],
                            other => {
                                return Err(format!(
                                    "create_index() expects array or string fields, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        // Options: bool (unique shorthand) or a hash with
                        // `unique` and `type` keys. Default type stays "hash"
                        // to preserve historical Solidb#create_index behavior;
                        // pass type: "persistent"/"fulltext"/"bloom"/"cuckoo"
                        // for the other kinds. (`sparse` was dropped — the
                        // server never read it.)
                        let (unique, index_type) = if args.len() > 4 {
                            match &args[4] {
                                Value::Bool(b) => (*b, "hash".to_string()),
                                Value::Hash(hash) => {
                                    let borrowed = hash.borrow();
                                    let unique = borrowed
                                            .iter()
                                            .find(|(k, _)| matches!(k, HashKey::String(s) if **s == *"unique"))
                                            .and_then(|(_, v)| if let Value::Bool(b) = v { Some(*b) } else { None })
                                            .unwrap_or(false);
                                    let index_type = borrowed
                                            .iter()
                                            .find(|(k, _)| matches!(k, HashKey::String(s) if **s == *"type"))
                                            .and_then(|(_, v)| if let Value::String(s) = v { Some(s.to_string()) } else { None })
                                            .unwrap_or_else(|| "hash".to_string());
                                    (unique, index_type)
                                }
                                _ => (false, "hash".to_string()),
                            }
                        } else {
                            (false, "hash".to_string())
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .create_index(&collection, &name, fields, unique, &index_type)
                                .map_err(|e| format!("Create index failed: {}", e))?;
                            Ok(format!("Created index: {} on {}", name, collection))
                        })
                    }
                    "create_vector_index" => {
                        let collection = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "create_vector_index() expects string collection, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let name = match &args[2] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "create_vector_index() expects string index name, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let field = match &args[3] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "create_vector_index() expects string field, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let dimension = match &args[4] {
                            Value::Int(n) => *n as usize,
                            other => {
                                return Err(format!(
                                    "create_vector_index() expects int dimension, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let (metric, quantization) = if args.len() > 5 {
                            match &args[5] {
                                Value::Hash(hash) => {
                                    let borrowed = hash.borrow();
                                    let metric = borrowed.iter()
                                        .find(|(k, _)| matches!(k, HashKey::String(s) if **s == *"metric"))
                                        .and_then(|(_, v)| if let Value::String(s) = v { Some(s.clone()) } else { None })
                                        .unwrap_or_else(|| "cosine".into());
                                    let quantization = borrowed.iter()
                                        .find(|(k, _)| matches!(k, HashKey::String(s) if **s == *"quantization"))
                                        .and_then(|(_, v)| if let Value::String(s) = v { Some(s.clone()) } else { None });
                                    (metric, quantization)
                                }
                                Value::String(s) => (s.clone(), None),
                                _ => ("cosine".into(), None),
                            }
                        } else {
                            ("cosine".into(), None)
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .create_vector_index(
                                    &collection,
                                    &name,
                                    &field,
                                    dimension,
                                    &metric,
                                    quantization.as_deref(),
                                )
                                .map_err(|e| format!("Create vector index failed: {}", e))?;
                            Ok(format!("Created vector index: {} on {}", name, collection))
                        })
                    }
                    "drop_index" => {
                        let collection = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "drop_index() expects string collection, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let name = match &args[2] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "drop_index() expects string index name, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .drop_index(&collection, &name)
                                .map_err(|e| format!("Drop index failed: {}", e))?;
                            Ok(format!("Dropped index: {} from {}", name, collection))
                        })
                    }
                    "drop_vector_index" => {
                        let collection = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "drop_vector_index() expects string collection, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let name = match &args[2] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "drop_vector_index() expects string index name, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .drop_vector_index(&collection, &name)
                                .map_err(|e| format!("Drop vector index failed: {}", e))?;
                            Ok(format!(
                                "Dropped vector index: {} from {}",
                                name, collection
                            ))
                        })
                    }
                    "list_indexes" => {
                        let collection = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "list_indexes() expects string collection, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_json(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            let indexes = client
                                .list_indexes(&collection)
                                .map_err(|e| format!("List indexes failed: {}", e))?;
                            Ok(serde_json::Value::Array(indexes))
                        })
                    }
                    "create_counter" => {
                        let collection = string_arg(args, 1, "create_counter", "collection")?;
                        let field = string_arg(args, 2, "create_counter", "field")?;
                        let options = match args.get(3) {
                            None | Some(Value::Null) => serde_json::json!({}),
                            Some(opts @ Value::Hash(_)) => {
                                crate::interpreter::value::value_to_json(opts)?
                            }
                            Some(other) => {
                                return Err(format!(
                                    "create_counter() expects an options hash, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_json(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .create_counter(&collection, &field, &options)
                                .map_err(|e| format!("Create counter failed: {}", e))
                        })
                    }
                    "drop_counter" => {
                        let collection = string_arg(args, 1, "drop_counter", "collection")?;
                        let field = string_arg(args, 2, "drop_counter", "field")?;
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .drop_counter(&collection, &field)
                                .map_err(|e| format!("Drop counter failed: {}", e))?;
                            Ok(format!("Dropped counter: {} from {}", field, collection))
                        })
                    }
                    "list_counters" => {
                        let collection = string_arg(args, 1, "list_counters", "collection")?;
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_json(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            let counters = client
                                .list_counters(&collection)
                                .map_err(|e| format!("List counters failed: {}", e))?;
                            Ok(serde_json::Value::Array(counters))
                        })
                    }
                    "set_field_rules" => {
                        let collection = string_arg(args, 1, "set_field_rules", "collection")?;
                        let rules = match args.get(2) {
                            Some(rules @ Value::Array(_)) => {
                                crate::interpreter::value::value_to_json(rules)?
                            }
                            Some(other) => {
                                return Err(format!(
                                    "set_field_rules() expects an array of rules, got {}",
                                    other.type_name()
                                ))
                            }
                            None => {
                                return Err("set_field_rules() expects an array of rules".into())
                            }
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_json(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .set_field_rules(&collection, &rules)
                                .map_err(|e| format!("Set field rules failed: {}", e))
                        })
                    }
                    "list_field_rules" => {
                        let collection = string_arg(args, 1, "list_field_rules", "collection")?;
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_json(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .list_field_rules(&collection)
                                .map_err(|e| format!("List field rules failed: {}", e))
                        })
                    }
                    "create_foreign_key" => {
                        let collection = string_arg(args, 1, "create_foreign_key", "collection")?;
                        let field = string_arg(args, 2, "create_foreign_key", "field")?;
                        let references = string_arg(args, 3, "create_foreign_key", "references")?;
                        let options = match args.get(4) {
                            None | Some(Value::Null) => serde_json::json!({}),
                            Some(opts @ Value::Hash(_)) => {
                                crate::interpreter::value::value_to_json(opts)?
                            }
                            Some(other) => {
                                return Err(format!(
                                    "create_foreign_key() expects an options hash, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_json(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .create_foreign_key(&collection, &field, &references, &options)
                                .map_err(|e| format!("Create foreign key failed: {}", e))
                        })
                    }
                    "drop_foreign_key" => {
                        let collection = string_arg(args, 1, "drop_foreign_key", "collection")?;
                        let name = string_arg(args, 2, "drop_foreign_key", "name")?;
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .drop_foreign_key(&collection, &name)
                                .map_err(|e| format!("Drop foreign key failed: {}", e))?;
                            Ok(format!("Dropped foreign key: {} from {}", name, collection))
                        })
                    }
                    "list_foreign_keys" => {
                        let collection = string_arg(args, 1, "list_foreign_keys", "collection")?;
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_json(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .list_foreign_keys(&collection)
                                .map_err(|e| format!("List foreign keys failed: {}", e))
                        })
                    }
                    "set_counter_next" => {
                        let collection = string_arg(args, 1, "set_counter_next", "collection")?;
                        let field = string_arg(args, 2, "set_counter_next", "field")?;
                        let next = match &args[3] {
                            Value::Int(n) if *n >= 1 => *n as u64,
                            other => {
                                return Err(format!(
                                    "set_counter_next() expects a number of 1 or more, got {}",
                                    other
                                ))
                            }
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_json(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .set_counter_next(&collection, &field, next)
                                .map_err(|e| format!("Set counter next failed: {}", e))
                        })
                    }
                    "store_blob" => {
                        let collection = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "store_blob() expects string collection, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let data_base64 = match &args[2] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "store_blob() expects base64 string data, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let filename = match &args[3] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "store_blob() expects string filename, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let content_type = match &args[4] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "store_blob() expects string content_type, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let data = STANDARD
                            .decode(&*data_base64)
                            .map_err(|e| format!("Failed to decode base64: {}", e))?;
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            let blob_id = client
                                .store_blob(&collection, &data, &filename, &content_type)
                                .map_err(|e| format!("Store blob failed: {}", e))?;
                            Ok(blob_id)
                        })
                    }
                    "get_blob" => {
                        let collection = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "get_blob() expects string collection, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let blob_id = match &args[2] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "get_blob() expects string blob_id, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            let data = client
                                .get_blob(&collection, &blob_id)
                                .map_err(|e| format!("Get blob failed: {}", e))?;
                            Ok(STANDARD.encode(&data))
                        })
                    }
                    "get_blob_metadata" => {
                        let collection = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "get_blob_metadata() expects string collection, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let blob_id = match &args[2] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "get_blob_metadata() expects string blob_id, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_json(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            let metadata = client
                                .get_blob_metadata(&collection, &blob_id)
                                .map_err(|e| format!("Get blob metadata failed: {}", e))?;
                            Ok(metadata)
                        })
                    }
                    "blob_response" => {
                        // (collection, blob_id, req[, headers[, options]]) ->
                        // a response hash whose body the server streams from
                        // SoliDB, with the client's Range. `{"encrypted": true}`
                        // opens an SBE-sealed blob on the way out. See
                        // `serve::blob_stream`.
                        if args.len() > 6 {
                            return Err(format!(
                                "blob_response() expects 3 to 5 arguments (collection, blob_id, req[, headers[, options]]), got {}",
                                args.len() - 1
                            ));
                        }
                        let collection = match &args[1] {
                            Value::String(s) => s.to_string(),
                            other => {
                                return Err(format!(
                                    "blob_response() expects string collection, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let blob_id = match &args[2] {
                            Value::String(s) => s.to_string(),
                            other => {
                                return Err(format!(
                                    "blob_response() expects string blob_id, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let encrypted = match args.get(5) {
                            None | Some(Value::Null) => false,
                            Some(Value::Hash(options)) => matches!(
                                options.borrow().get(&HashKey::String("encrypted".into())),
                                Some(Value::Bool(true))
                            ),
                            Some(other) => {
                                return Err(format!(
                                    "blob_response() expects an options hash, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let sealed = if encrypted {
                            use crate::interpreter::builtins::blob_crypto;
                            Some(crate::serve::blob_stream::Sealed {
                                purpose: blob_crypto::purpose(&collection),
                                keys: blob_crypto::keyring()?,
                            })
                        } else {
                            None
                        };
                        let client =
                            connected_client(&host, &database, &auth_username, &auth_password)?;
                        let (url, auth) = client
                            .blob_download_target(&collection, &blob_id)
                            .map_err(|e| format!("blob_response() failed: {}", e))?;
                        crate::serve::blob_stream::blob_response(
                            crate::serve::blob_stream::Source::Http { url, auth },
                            &blob_id,
                            &args[3],
                            args.get(4),
                            sealed,
                        )
                    }
                    "delete_blob" => {
                        let collection = match &args[1] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "delete_blob() expects string collection, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        let blob_id = match &args[2] {
                            Value::String(s) => s.clone(),
                            other => {
                                return Err(format!(
                                    "delete_blob() expects string blob_id, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        if let Some(result) =
                            delete_blob_over_driver(&host, &database, &collection, &blob_id)
                        {
                            return result
                                .map(|()| Value::String("OK".into()))
                                .map_err(|e| format!("Delete blob failed: {}", e));
                        }
                        let auth_username = auth_username.clone();
                        let auth_password = auth_password.clone();
                        exec_db_sync(move || {
                            let client =
                                connected_client(&host, &database, &auth_username, &auth_password)?;
                            client
                                .delete_blob(&collection, &blob_id)
                                .map_err(|e| format!("Delete blob failed: {}", e))?;
                            Ok("OK".to_string())
                        })
                    }
                    _ => Err(format!("Unknown method: {}", method)),
                }
            },
        ));

        // Legacy / explicit form: solidb_<name>(instance, ...args)
        env.define(
            format!("solidb_{}", method_name),
            Value::NativeFunction((*inner).clone()),
        );

        // Class native_method: db.<name>(...args). The executor prepends
        // the instance, so we register with the user-facing arity and
        // delegate to the same closure.
        let inner_for_method = inner.clone();
        let display_name = format!("Solidb.{}", method_name);
        native_methods.insert(
            method_name.to_string(),
            Rc::new(NativeFunction::new(display_name, user_arity, move |args| {
                (inner_for_method.func)(args)
            })),
        );
    }

    let solidb_class = Rc::new(crate::interpreter::value::Class {
        name: "Solidb".to_string(),
        superclass: None,
        methods: Rc::new(RefCell::new(HashMap::new())),
        static_methods: HashMap::new(),
        native_static_methods: HashMap::new(),
        native_methods,
        static_fields: Rc::new(RefCell::new(HashMap::new())),
        fields: HashMap::new(),
        constructor: None,
        nested_classes: Rc::new(RefCell::new(HashMap::new())),
        ..Default::default()
    });

    env.define(
        "Solidb".to_string(),
        Value::NativeFunction(NativeFunction::new("Solidb", Some(2), move |args| {
            let host = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "Solidb() expects string host as first argument, got {}",
                        other.type_name()
                    ))
                }
            };

            let database = match &args[1] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "Solidb() expects string database as second argument, got {}",
                        other.type_name()
                    ))
                }
            };

            let instance_id = SOLIDB_NEXT_ID.fetch_add(1, Ordering::SeqCst);

            let mut states = SOLIDB_STATES.write().map_err(|e| e.to_string())?;
            states.insert(
                instance_id,
                SolidbState::new(host.to_string(), database.to_string()),
            );
            drop(states);

            let mut inner = Instance::new(solidb_class.clone());
            inner.set("_id", Value::Int(instance_id as i64));
            let instance = Rc::new(RefCell::new(inner));

            Ok(Value::Instance(instance))
        })),
    );
}

// Use centralized value_to_json from value module
use crate::interpreter::value::value_to_json;

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(v: Value) -> Result<f64, String> {
        parse_positive_secs(&v, "timeout()")
    }

    #[test]
    fn parse_positive_secs_accepts_int_and_float() {
        assert_eq!(secs(Value::Int(120)).unwrap(), 120.0);
        assert_eq!(secs(Value::Float(0.5)).unwrap(), 0.5);
    }

    #[test]
    fn parse_positive_secs_rejects_zero_negative_non_finite_and_non_numeric() {
        for bad in [
            Value::Int(0),
            Value::Int(-1),
            Value::Float(0.0),
            Value::Float(-0.25),
            Value::Float(f64::NAN),
            Value::Float(f64::INFINITY),
            Value::String("60".into()),
            Value::Null,
        ] {
            assert!(
                secs(bad.clone()).is_err(),
                "{bad:?} should not be a valid timeout"
            );
        }
    }

    #[test]
    fn sdbql_reads_are_not_data_modification() {
        for q in [
            "FOR d IN users RETURN d",
            "RETURN 1",
            "LET x = 1 RETURN x",
            "FOR d IN users FILTER d.status == \"INSERT\" RETURN d",
            "// INSERT is a comment\nFOR d IN users RETURN d",
            "/* UPDATE */ FOR d IN users RETURN d",
            "FOR d IN updates RETURN d",
        ] {
            assert!(
                !sdbql_is_data_modification(q),
                "{q:?} should be treated as a read"
            );
        }
    }

    #[test]
    fn sdbql_writes_and_ddl_are_data_modification() {
        for q in [
            "INSERT { name: \"x\" } INTO users",
            "FOR d IN users INSERT d INTO archive",
            "UPDATE u WITH { seen: true } IN users",
            "REMOVE u IN users",
            "UPSERT { _key: \"k\" } INSERT { n: 1 } UPDATE { n: OLD.n + 1 } IN hits",
            "CREATE COLLECTION extra",
            "DROP COLLECTION extra",
        ] {
            assert!(
                sdbql_is_data_modification(q),
                "{q:?} should run immediately inside grouped"
            );
        }
    }

    /// A SoliDB write that is not a model save — a bulk `update_all` /
    /// `delete_all`, `db.query("INSERT …")` — arms the durable-write
    /// tripwire, so a handler that ran it and then failed on the VM is not
    /// re-run on the tree-walker. A read does not.
    #[test]
    fn an_sdbql_write_arms_the_durable_write_tripwire() {
        use crate::interpreter::builtins::model::crud::{
            clear_durable_commit, had_durable_commit, mark_if_sdbql_writes,
        };
        clear_durable_commit();
        mark_if_sdbql_writes("FOR doc IN orders FILTER doc.paid RETURN doc");
        assert!(!had_durable_commit());
        mark_if_sdbql_writes("FOR doc IN orders FILTER doc.paid UPDATE doc WITH @p IN orders");
        assert!(had_durable_commit());
        clear_durable_commit();
        mark_if_sdbql_writes("FOR doc IN orders REMOVE doc IN orders");
        assert!(had_durable_commit());
        clear_durable_commit();
    }

    #[test]
    fn parse_query_options_reads_timeout_and_rejects_unknown_keys() {
        use crate::interpreter::value::{HashKey, HashPairs};
        let mut ok = HashPairs::default();
        ok.insert(HashKey::String("timeout".into()), Value::Int(60));
        let hash = Value::Hash(Rc::new(RefCell::new(ok)));
        assert_eq!(parse_query_options(&hash).unwrap(), Some(60.0));

        let mut bad = HashPairs::default();
        bad.insert(HashKey::String("typo".into()), Value::Int(1));
        let hash = Value::Hash(Rc::new(RefCell::new(bad)));
        let err = parse_query_options(&hash).unwrap_err();
        assert!(err.contains("unknown option"), "{err}");
    }
}
