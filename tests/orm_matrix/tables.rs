//! The matrix on models of real tables (`table "…"`): the tables, and the
//! cases of `cases.soli` rewritten to use them.
use solilang::db::registry::registry_test_lock;
use solilang::db::{
    clear_registry_override, set_registry_for_tests, Adapter, ConnectionRegistry, ConnectionSpec,
};
use std::collections::HashMap;

/// The classes that get a table, and its columns. The others keep their
/// documents: a class of `cases.soli` that no table suits (`edge`, `columnar`,
/// `translate`…) says nothing about columns.
const TABLES: [(&str, &str, &str); 13] = [
    ("CxOwner", "cx_owners", "id {key}, name VARCHAR(100)"),
    (
        "CxItem",
        "cx_items",
        "id {key}, title VARCHAR(100), price INTEGER, kind VARCHAR(100), \
         cx_owner_id VARCHAR(64), hits INTEGER, labels {json}, m {json}, n BIGINT, \
         f DOUBLE PRECISION, s VARCHAR(100), b BOOLEAN, d DATE, z INTEGER, t {json}, \
         i INTEGER, big BIGINT, a {json}, h {json}",
    ),
    (
        "CxCard",
        "cx_cards",
        "id {key}, cx_owner_id VARCHAR(64), no INTEGER",
    ),
    ("CxTag", "cx_tags", "id {key}, name VARCHAR(100)"),
    (
        "",
        "cx_owners_cx_tags",
        "id {serial}, cx_owner_id VARCHAR(64), cx_tag_id VARCHAR(64)",
    ),
    (
        "CxSoft",
        "cx_softs",
        "id {serial}, n INTEGER, deleted_at {time}",
    ),
    (
        "CxCounter",
        "cx_counters",
        "id {serial}, name VARCHAR(100), cx_parts_count INTEGER",
    ),
    ("CxPart", "cx_parts", "id {serial}, cx_counter_id BIGINT"),
    ("CxSecret", "cx_secrets", "id {serial}, token TEXT"),
    ("CxUniq", "cx_uniqs", "id {serial}, email VARCHAR(100)"),
    (
        "CxHook",
        "cx_hooks",
        "id {serial}, name VARCHAR(100), admin BOOLEAN",
    ),
    (
        "CxTyped",
        "cx_typeds",
        "id {serial}, views INTEGER, published BOOLEAN, price DECIMAL(12,2)",
    ),
    (
        "CxTenant",
        "cx_tenants",
        "id {serial}, customer_id VARCHAR(100), n INTEGER",
    ),
];

/// The tables of `oracle.soli`.
const ORACLE: [(&str, &str); 3] = [
    ("ox_teams", "id {serial}, num INTEGER, name VARCHAR(100)"),
    (
        "ox_rows",
        "id {serial}, num INTEGER, n BIGINT, price DECIMAL(14,2), ratio DOUBLE PRECISION, \
         word VARCHAR(100), flag BOOLEAN, day DATE, team_id BIGINT",
    ),
    (
        "ox_times",
        "id {serial}, num INTEGER, at {time}, created_at {time}, updated_at {time}",
    ),
];

/// The column types the three servers spell differently.
fn spelled(adapter: Adapter, columns: &str) -> String {
    let (serial, time, json) = match adapter {
        Adapter::Postgres => ("BIGSERIAL PRIMARY KEY", "TIMESTAMPTZ", "JSONB"),
        Adapter::Mysql => ("BIGINT PRIMARY KEY AUTO_INCREMENT", "DATETIME(6)", "JSON"),
        _ => ("INTEGER PRIMARY KEY", "DATETIME", "JSON"),
    };
    columns
        .replace("{key}", "VARCHAR(64) NOT NULL PRIMARY KEY")
        .replace("{serial}", serial)
        .replace("{time}", time)
        .replace("{json}", json)
}

/// Make every table anew on the server at `url`.
pub fn create(adapter: Adapter, url: &str) -> Result<(), String> {
    let _lock = registry_test_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let spec = ConnectionSpec {
        name: "primary".to_string(),
        adapter,
        url: Some(url.to_string()),
        solidb_host: None,
        solidb_database: None,
        solidb_username: None,
        solidb_password: None,
        solidb_api_key: None,
        pool_size: Some(1),
        replicas: Vec::new(),
        replica_delay: None,
    };
    set_registry_for_tests(ConnectionRegistry {
        default: "primary".to_string(),
        connections: HashMap::from([("primary".to_string(), spec)]),
        from_file: false,
    });
    let tables = TABLES
        .iter()
        .map(|(_, table, columns)| (*table, *columns))
        .chain(ORACLE);
    let made = tables.into_iter().try_for_each(|(table, columns)| {
        solilang::db::sql::execute_ddl(&format!("DROP TABLE IF EXISTS {table}"))?;
        solilang::db::sql::execute_ddl(&format!(
            "CREATE TABLE {table} ({})",
            spelled(adapter, columns)
        ))
    });
    clear_registry_override();
    made
}

const GIVES_ITS_KEY: &str = r#"  before_create("give_key")

  def give_key
    @id = "k#{Crypto.random_hex(8)}" if @id.nil? && @_key.nil?
    true
  end
"#;

/// `cases.soli` with its classes on the tables above. They take names of their
/// own: the documents of the other run live on the same server.
pub fn cases() -> Result<String, String> {
    let mut source = crate::orm_matrix::CASES
        .replace("Mx", "Cx")
        .replace("mx_", "cx_");
    for (class, table, columns) in TABLES.iter().filter(|(class, ..)| !class.is_empty()) {
        let opening = format!("class {class} < Model\n");
        if source.matches(&opening).count() != 1 {
            return Err(format!("cases.soli does not open {class} once"));
        }
        // A key that is a text is the application's to give.
        let key = match columns.starts_with("id {key}") {
            true => GIVES_ITS_KEY,
            false => "",
        };
        source = source.replace(&opening, &format!("{opening}  table \"{table}\"\n{key}"));
    }
    // The one case written in SQL names a document's key.
    Ok(source.replace("cx_items WHERE _key", "cx_items WHERE id"))
}

/// What the rewritten cases reported, in the names `expected.tsv` uses.
pub fn reported(output: &str) -> String {
    output.replace("Cx", "Mx").replace("cx_", "mx_")
}
