//! Schema builtins for SQL migrations — the bridge from the migration DSL to
//! [`crate::db::ddl`].
//!
//! These are the private helpers `MigrationDb` calls (see
//! `crate::migration::execute_migration_sql`); apps use the `db.*` methods, not
//! these names. Each one compiles portable DDL for the active connection's
//! dialect and runs it, so one migration file works on Postgres, MySQL, and
//! SQLite.

use crate::db::ddl;
use crate::interpreter::call_shape::CallShape;
use crate::interpreter::value::{value_to_json, HashKey, NativeFunction, Value};
use crate::interpreter::Environment;

/// Reject the call early on a non-SQL connection, naming the operation.
fn require_sql(op: &str) -> Result<crate::db::sql_compile::Dialect, String> {
    if !crate::db::is_sql() {
        return Err(format!(
            "{op} needs a SQL connection (postgres, mysql, or sqlite). Column \
             tables have no meaning on SoliDB, which is schemaless — use \
             create_collection there."
        ));
    }
    crate::db::sql::active_dialect()
}

fn arg_string(args: &[Value], index: usize, op: &str, what: &str) -> Result<String, String> {
    match args.get(index) {
        Some(Value::String(s)) => Ok(s.to_string()),
        _ => Err(format!("{op}: {what} must be a string")),
    }
}

/// A hash as **ordered** `(key, json)` pairs.
///
/// Order is the point: Soli hashes are insertion-ordered, and a table's columns
/// should be created in the order the migration lists them.
fn ordered_pairs(value: &Value, op: &str) -> Result<Vec<(String, serde_json::Value)>, String> {
    let Value::Hash(hash) = value else {
        return Err(format!("{op}: expected a hash of columns"));
    };
    let mut out = Vec::new();
    for (key, val) in hash.borrow().iter() {
        let HashKey::String(name) = key else {
            return Err(format!("{op}: column names must be strings"));
        };
        out.push((name.to_string(), value_to_json(val)?));
    }
    Ok(out)
}

/// Parse a column argument: a type string (`"string"`) or an options hash.
fn column_spec(name: &str, value: &Value, op: &str) -> Result<ddl::ColumnSpec, String> {
    let json = value_to_json(value).map_err(|e| format!("{op}: {e}"))?;
    ddl::parse_column(name, &json)
}

fn string_list(value: Option<&Value>, op: &str) -> Result<Vec<String>, String> {
    match value {
        Some(Value::String(s)) => Ok(vec![s.to_string()]),
        Some(Value::Array(items)) => items
            .borrow()
            .iter()
            .map(|item| match item {
                Value::String(s) => Ok(s.to_string()),
                other => Err(format!(
                    "{op}: column names must be strings, got {}",
                    other.type_name()
                )),
            })
            .collect(),
        _ => Err(format!("{op}: expected a column name or an array of them")),
    }
}

/// Look up one option in a hash argument.
fn option_bool(args: &[Value], index: usize, key: &str) -> Result<bool, String> {
    let Some(Value::Hash(hash)) = args.get(index) else {
        return Ok(false);
    };
    for (k, v) in hash.borrow().iter() {
        if let HashKey::String(name) = k {
            if name.as_ref() == key {
                return match v {
                    Value::Bool(b) => Ok(*b),
                    Value::Null => Ok(false),
                    other => Err(format!(
                        "option {key:?} expects true or false, got {}",
                        other.type_name()
                    )),
                };
            }
        }
    }
    Ok(false)
}

fn option_string(args: &[Value], index: usize, key: &str) -> Option<String> {
    let Some(Value::Hash(hash)) = args.get(index) else {
        return None;
    };
    for (k, v) in hash.borrow().iter() {
        if let HashKey::String(name) = k {
            if name.as_ref() == key {
                if let Value::String(s) = v {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

/// Whether `columns` name fields of a DOCUMENT table (`_key` + `doc`) rather
/// than columns of `table`: it has both of those, and none of the names. A
/// table that cannot be read (it does not exist yet) is taken at its word.
fn names_document_fields(table: &str, columns: &[String]) -> bool {
    // The table may have been created a statement ago, in this migration.
    crate::db::introspect::invalidate_schema(table);
    let Ok(schema) = crate::db::introspect::get_schema(table) else {
        return false;
    };
    schema.has_column("_key")
        && schema.has_column("doc")
        && columns.iter().all(|column| !schema.has_column(column))
}

pub fn register_sql_ddl_builtins(env: &mut Environment) {
    // create_table(name, columns) — a real column table.
    env.define(
        "__soli_sql_create_columns".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "__soli_sql_create_columns",
            Some(2),
            |args| {
                let op = "create_table(name, columns)";
                let dialect = require_sql(op)?;
                let table = arg_string(args, 0, op, "the table name")?;
                let pairs = ordered_pairs(args.get(1).unwrap_or(&Value::Null), op)?;
                let spec = ddl::parse_table_spec(&table, &pairs)?;
                let sql = ddl::create_table_sql(dialect, &spec)?;
                crate::db::sql::execute_ddl(&sql)?;
                Ok(Value::Bool(true))
            },
        )),
    );

    env.define(
        "__soli_sql_add_column".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "__soli_sql_add_column",
            Some(3),
            |args| {
                let op = "add_column(table, name, type)";
                let dialect = require_sql(op)?;
                let table = arg_string(args, 0, op, "the table name")?;
                let name = arg_string(args, 1, op, "the column name")?;
                let col = column_spec(&name, args.get(2).unwrap_or(&Value::Null), op)?;
                let sql = ddl::add_column_sql(dialect, &table, &col)?;
                crate::db::sql::execute_ddl(&sql)?;
                Ok(Value::Bool(true))
            },
        )),
    );

    env.define(
        "__soli_sql_drop_column".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "__soli_sql_drop_column",
            Some(2),
            |args| {
                let op = "drop_column(table, name)";
                let dialect = require_sql(op)?;
                let table = arg_string(args, 0, op, "the table name")?;
                let name = arg_string(args, 1, op, "the column name")?;
                let sql = ddl::drop_column_sql(dialect, &table, &name)?;
                crate::db::sql::execute_ddl(&sql)?;
                Ok(Value::Bool(true))
            },
        )),
    );

    env.define(
        "__soli_sql_rename_column".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "__soli_sql_rename_column",
            Some(3),
            |args| {
                let op = "rename_column(table, from, to)";
                let dialect = require_sql(op)?;
                let table = arg_string(args, 0, op, "the table name")?;
                let from = arg_string(args, 1, op, "the current column name")?;
                let to = arg_string(args, 2, op, "the new column name")?;
                let sql = ddl::rename_column_sql(dialect, &table, &from, &to)?;
                crate::db::sql::execute_ddl(&sql)?;
                Ok(Value::Bool(true))
            },
        )),
    );

    env.define(
        "__soli_sql_rename_table".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "__soli_sql_rename_table",
            Some(2),
            |args| {
                let op = "rename_table(from, to)";
                let dialect = require_sql(op)?;
                let from = arg_string(args, 0, op, "the current table name")?;
                let to = arg_string(args, 1, op, "the new table name")?;
                let sql = ddl::rename_table_sql(dialect, &from, &to)?;
                crate::db::sql::execute_ddl(&sql)?;
                Ok(Value::Bool(true))
            },
        )),
    );

    env.define(
        "__soli_sql_add_index".to_string(),
        Value::NativeFunction(NativeFunction::new("__soli_sql_add_index", None, |args| {
            let op = "add_index(table, columns, options?)";
            CallShape::up_to(3)
                .options(2, "unique:Bool name:String")
                .check("add_index", args)?;
            let dialect = require_sql(op)?;
            let table = arg_string(args, 0, op, "the table name")?;
            let columns = string_list(args.get(1), op)?;
            let unique = option_bool(args, 2, "unique")?;
            let name = option_string(args, 2, "name");

            // A `doc.` prefix indexes a JSON field of a DOCUMENT table
            // (`_key` + `doc`) rather than a real column. Mixing the two in one
            // index cannot work — they live in different places.
            let mut doc_fields: Vec<String> = columns
                .iter()
                .filter_map(|c| c.strip_prefix("doc.").map(str::to_string))
                .collect();
            // On a DOCUMENT table a bare name that is not one of its columns
            // is a field of `doc` too — which is what a migration shared with
            // SoliDB writes (`db.create_index("users", "idx", ["email"])`).
            // Indexing it as a column was wrong on every engine: Postgres and
            // MySQL refuse the missing column, and SQLite reads the quoted
            // name as a string constant, so a UNIQUE index refused the
            // table's second row whatever it held.
            if doc_fields.is_empty() && names_document_fields(&table, &columns) {
                doc_fields = columns.clone();
            }
            if !doc_fields.is_empty() {
                // Every sibling helper guards through `ddl::add_index_sql`; this
                // branch never reaches it, so the engine's own tables have to be
                // refused here. `ensure_doc_index` itself stays unguarded — the
                // job engine indexes `_jobs` through it on purpose.
                ddl::assert_user_table(&table)?;
                if doc_fields.len() != columns.len() {
                    // (Unreachable for bare names: those are all fields or none.)
                    return Err(format!(
                        "{op}: mix of document fields (\"doc.status\") and real columns \
                         (\"status\") in one index. A document table keeps its fields inside \
                         `doc`; a column table keeps them as columns."
                    ));
                }
                let index = name.unwrap_or_else(|| ddl::doc_index_name(&table, &doc_fields));
                crate::db::sql::ensure_doc_index(&table, &doc_fields, &index, unique)?;
                return Ok(Value::Bool(true));
            }

            let sql = ddl::add_index_sql(dialect, &table, &columns, name.as_deref(), unique)?;
            crate::db::sql::execute_ddl(&sql)?;
            Ok(Value::Bool(true))
        })),
    );

    // `db.list_indexes(table)` on SQL, in SoliDB's shape (`[{"name": …}]`),
    // so the `down` a shared migration writes — drop every index, then the
    // collection — runs here too. The primary key's own index is left out:
    // it is not one a migration created, and dropping it is refused.
    env.define(
        "__soli_sql_list_indexes".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "__soli_sql_list_indexes",
            Some(1),
            |args| {
                let op = "list_indexes(table)";
                require_sql(op)?;
                let table = arg_string(args, 0, op, "the table name")?;
                ddl::assert_user_table(&table)?;
                let primary = format!("{table}_pkey");
                let indexes = crate::db::sql::list_index_names(&table)?
                    .into_iter()
                    .filter(|name| {
                        name != "PRIMARY"
                            && name != &primary
                            && !name.starts_with("sqlite_autoindex_")
                    })
                    .map(|name| {
                        crate::interpreter::value::hash_from_pairs([(
                            "name",
                            Value::String(name.into()),
                        )])
                    })
                    .collect();
                Ok(Value::Array(std::rc::Rc::new(std::cell::RefCell::new(
                    indexes,
                ))))
            },
        )),
    );

    env.define(
        "__soli_sql_drop_index".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "__soli_sql_drop_index",
            Some(2),
            |args| {
                let op = "drop_index(table, name)";
                let dialect = require_sql(op)?;
                let table = arg_string(args, 0, op, "the table name")?;
                let name = arg_string(args, 1, op, "the index name")?;
                let sql = ddl::drop_index_sql(dialect, &table, &name)?;
                crate::db::sql::execute_ddl(&sql)?;
                Ok(Value::Bool(true))
            },
        )),
    );

    // The escape hatch: whatever the portable DSL cannot express (a CHECK
    // constraint, a partial index, `ALTER COLUMN TYPE`). Engine-specific by
    // definition, so a migration using it targets one backend.
    env.define(
        "__soli_sql_execute".to_string(),
        Value::NativeFunction(NativeFunction::new("__soli_sql_execute", Some(1), |args| {
            let op = "execute(sql)";
            require_sql(op)?;
            let sql = arg_string(args, 0, op, "the statement")?;
            // Dedicated connection (or a reset afterwards on sqlite::memory:)
            // so SET / ATTACH / PRAGMA cannot poison the request pool.
            crate::db::sql::execute_raw(&sql)?;
            Ok(Value::Bool(true))
        })),
    );
}

#[cfg(test)]
mod tests {
    use crate::interpreter::value::Value;
    use crate::interpreter::Interpreter;

    #[test]
    fn schema_helpers_are_not_on_the_default_interpreter() {
        let interp = Interpreter::new();
        let env = interp.environment.borrow();
        assert!(
            env.get("__soli_sql_execute").is_none(),
            "db.execute must not be callable from request handlers or templates"
        );
        assert!(env.get("__soli_sql_create_columns").is_none());
        assert!(env.get("__soli_sql_add_column").is_none());
    }

    #[test]
    fn schema_helpers_are_on_the_migration_interpreter() {
        let interp = Interpreter::new_for_migrations();
        let env = interp.environment.borrow();
        assert!(matches!(
            env.get("__soli_sql_execute"),
            Some(Value::NativeFunction(_))
        ));
        assert!(matches!(
            env.get("__soli_sql_create_columns"),
            Some(Value::NativeFunction(_))
        ));
    }
}
