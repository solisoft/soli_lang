//! `Model`'s core reads and its first write: `create`, `find`, `where`,
//! `live_where`, `broadcast`, the query mocks, `all` / `all_json`, and the
//! chain modifiers `order`, `timeout` and `limit`.
//!
//! Split out of `register_model_class`, which registered the whole ORM surface
//! as inline closures in one 4,329-line function — the largest in the
//! repository, and why `core.rs` was over seven thousand lines. Every ORM
//! change touched that function, so every parallel change conflicted inside it.
//!
//! These files are siblings of `core.rs` rather than a `register/`
//! subdirectory on purpose: the moved code carries 224 `super::` paths to
//! sixteen sibling modules, and a directory would have changed what every one
//! of them means.
//!
//! Nothing here is new. Each `register` fills the same map the one function
//! filled, in the same order — though the order does not matter, since every
//! entry is an independent closure keyed by its own name.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::core::*;
use super::query::QueryBuilder;
use crate::interpreter::value::HashKey;
use crate::interpreter::value::{NativeFunction, Value};

/// `data` with the model's literal field defaults under it: a declared field
/// the hash does not name gets its default, one it names keeps its value.
pub(super) fn with_literal_defaults(
    class: &Rc<crate::interpreter::value::Class>,
    data: Value,
) -> Value {
    let Value::Hash(given) = &data else {
        return data;
    };
    let mut scratch = crate::interpreter::value::Instance::new(class.clone());
    crate::interpreter::executor::access::member::start_literal_defaults(class, &mut scratch);
    let mut names: Vec<_> = scratch
        .fields
        .iter()
        .filter(|(name, value)| !name.starts_with('_') && !matches!(value, Value::Null))
        .collect();
    if names.is_empty() {
        return data;
    }
    // The field map has no order; a sorted one keeps the document's keys
    // the same from one run to the next.
    names.sort_by(|a, b| a.0.cmp(b.0));
    let mut merged = crate::interpreter::value::HashPairs::default();
    for (name, value) in names {
        merged.insert(HashKey::String(name.clone()), value.clone());
    }
    for (key, value) in given.borrow().iter() {
        merged.insert(key.clone(), value.clone());
    }
    Value::Hash(Rc::new(RefCell::new(merged)))
}

/// Turn the stored shape of each `value_field` on `instance` (a hash, or an
/// array of them) into its value object, as the read path does.
pub(crate) fn hydrate_value_fields(
    class_name: &str,
    instance: &mut crate::interpreter::value::Instance,
) {
    for (field, spec) in super::registry::get_value_fields(class_name) {
        if let Some(stored @ (Value::Hash(_) | Value::Array(_))) = instance.get(&field) {
            if let Some(value) = crate::interpreter::domain::hydrate_field(&spec, &stored) {
                instance.set(field, value);
            }
        }
    }
}

pub(super) fn register(native_static_methods: &mut HashMap<String, Rc<NativeFunction>>) {
    // CRUD Methods
    // ====================================================================

    // Model.create(data) - Insert document with validation. Always returns
    // an instance of the class. On success, `_errors` is unset (reads as
    // null). When a validation or the database refuses the data, the
    // instance is NOT persisted and `_errors` is populated as an Array — of
    // {field, message} hashes, or of the database's own message when it
    // named no field. A database that failed raises.
    // `Model.create(data, {"key": "k"})` inserts under a chosen `_key`; a key
    // already taken comes back as `_errors`, like any failed insert.
    use super::crud::{exec_insert, json_to_value};
    use super::validation::run_validations;
    use crate::interpreter::value::value_to_json;
    native_static_methods.insert(
        "create".to_string(),
        Rc::new(NativeFunction::new("Model.create", None, |args| {
            let class = get_class_rc_from_args(args)?;
            let class_name = class.name.clone();
            let collection = class_name_to_collection(&class_name);
            super::registry::warn_ordinary_rows(&class_name);

            let raw_data = args
                .get(1)
                .cloned()
                .ok_or_else(|| "Model.create() requires data argument".to_string())?;
            // The attributes hash never chooses `_key` (see
            // strip_reserved_document_keys); a caller that means to pick the
            // key says so in this separate options hash, which request params
            // cannot reach by accident.
            let chosen_key = create_key_option(args.get(2))?;

            // Strong-params filter: when the model declared
            // `attr_accessible(...)`, drop any non-whitelisted keys
            // before they reach validation, the in-memory instance,
            // or the DB write. Models without a declaration get the
            // raw hash through unchanged (back-compat).
            let data = filter_mass_assign(&class_name, &raw_data);

            // Edge models: coerce from:/to: into _from/_to document ids.
            // Endpoints are read from the raw hash so attr_accessible
            // can't strip them; missing/invalid endpoints surface as
            // _errors like validation failures.
            let mut edge_refs: Option<(String, String)> = None;
            let data = match super::registry::get_edge_spec(&class_name) {
                Some(edge_spec) => match super::graph::transform_edge_data(&raw_data, &edge_spec) {
                    Ok((from_ref, to_ref)) => {
                        edge_refs = Some((from_ref.clone(), to_ref.clone()));
                        super::graph::rebuild_edge_data(&data, &from_ref, &to_ref)
                    }
                    Err(endpoint_errors) => {
                        let instance = Rc::new(RefCell::new(
                            crate::interpreter::value::Instance::new(class.clone()),
                        ));
                        seed_instance_attributes(&instance, &data)?;
                        let error_values: Vec<Value> = endpoint_errors
                            .into_iter()
                            .map(|(field, message)| {
                                let mut pairs = crate::interpreter::value::HashPairs::default();
                                pairs.insert(
                                    HashKey::String("field".into()),
                                    Value::String(field.into()),
                                );
                                pairs.insert(
                                    HashKey::String("message".into()),
                                    Value::String(message.into()),
                                );
                                Value::Hash(Rc::new(RefCell::new(pairs)))
                            })
                            .collect();
                        instance
                            .borrow_mut()
                            .set("_errors", Value::Array(Rc::new(RefCell::new(error_values))));
                        return Ok(Value::Instance(instance));
                    }
                },
                None => data,
            };

            // The fields declared with a literal default (`status: String =
            // "draft"`) that the attributes do not name start at it, as
            // `Model.new(attrs)` then `save` has them: validated, written,
            // and on the instance handed back. `create` used to leave them
            // out of all three.
            let data = with_literal_defaults(&class, data);

            // Build a base instance from the (filtered) attributes so
            // the returned object carries the data we'd actually
            // persist, even on failure.
            let instance = Rc::new(RefCell::new(crate::interpreter::value::Instance::new(
                class.clone(),
            )));
            seed_instance_attributes(&instance, &data)?;
            // `value_field`s as value objects, as a record read back has
            // them — not the hash the caller passed.
            hydrate_value_fields(&class_name, &mut instance.borrow_mut());
            // apply_hash_to_instance skips `_`-prefixed keys; the edge
            // payload is the exception the caller should see.
            if let Some((ref from_ref, ref to_ref)) = edge_refs {
                let mut inst_mut = instance.borrow_mut();
                inst_mut.set("_from", Value::String(from_ref.clone().into()));
                inst_mut.set("_to", Value::String(to_ref.clone().into()));
            }

            // Run validations against the filtered input — non-permitted
            // fields are gone, so callers can't satisfy a validation
            // (or trigger one) by smuggling fields the model never
            // intended to accept.
            let errors = run_validations(&class_name, Some(&class), &data, None)?;
            if !errors.is_empty() {
                let error_values: Vec<Value> = errors.iter().map(|e| e.to_value()).collect();
                instance
                    .borrow_mut()
                    .set("_errors", Value::Array(Rc::new(RefCell::new(error_values))));
                return Ok(Value::Instance(instance));
            }

            let data_value: Result<serde_json::Value, String> = match &data {
                Value::Hash(hash) => {
                    let mut map = serde_json::Map::new();
                    for (k, v) in hash.borrow().iter() {
                        if let HashKey::String(key) = k {
                            map.insert(key.clone().to_string(), value_to_json(v)?);
                        }
                    }
                    Ok(serde_json::Value::Object(map))
                }
                other => Err(format!(
                    "Model.create() expects hash data, got {}",
                    other.type_name()
                )),
            };
            let mut data_value = data_value?;
            // Created outside the default locale, a translated field is also
            // that locale's translation (`translated::seed_translation`).
            if let Some(translated) = super::register_instance::fold_pending_translations(&instance)
            {
                if let serde_json::Value::Object(ref mut map) = data_value {
                    map.insert("translated_fields".to_string(), translated);
                }
            }
            strip_reserved_document_keys(&mut data_value, &class_name);
            // Edge endpoints go back in after the strip. They are not mass
            // assignment: `transform_edge_data` resolved and validated them
            // against the edge spec's declared collections just above, and
            // an edge document without them is not an edge.
            if let Some((ref from_ref, ref to_ref)) = edge_refs {
                if let serde_json::Value::Object(ref mut map) = data_value {
                    map.insert(
                        "_from".to_string(),
                        serde_json::Value::String(from_ref.clone()),
                    );
                    map.insert("_to".to_string(), serde_json::Value::String(to_ref.clone()));
                }
            }

            // STI subclasses stamp their discriminator so rows in the
            // shared base collection hydrate as the right class.
            if super::registry::is_sti_subclass(&class_name) {
                if let serde_json::Value::Object(ref mut map) = data_value {
                    map.insert(
                        "type".to_string(),
                        serde_json::Value::String(class_name.clone()),
                    );
                }
                instance
                    .borrow_mut()
                    .set("type", Value::String(class_name.as_str().into()));
            }

            // `optimistic_lock`: a new record starts at version 0.
            if super::registry::is_optimistic_lock(&class_name) {
                if let serde_json::Value::Object(ref mut map) = data_value {
                    map.insert("lock_version".to_string(), serde_json::json!(0));
                }
                instance.borrow_mut().set("lock_version", Value::Int(0));
            }

            let inserted = match chosen_key.as_deref() {
                Some(key) => super::crud::exec_insert_new(&collection, key, data_value),
                None => exec_insert(&collection, None, data_value),
            };
            match inserted {
                Ok(id) => {
                    let mut inst_mut = instance.borrow_mut();
                    if let serde_json::Value::Object(ref id_map) = id {
                        for field in &["_key", "_id", "_rev", "_created_at", "_updated_at"] {
                            if let Some(val) = id_map.get(*field) {
                                inst_mut.set(field.to_string(), json_to_value(val));
                            }
                        }
                    }
                    super::crud::adopt_assigned_fields(&mut inst_mut, &id);
                    // A column-aware insert answers with the stored row, so
                    // adopt it: column defaults and the stamped
                    // created_at/updated_at are otherwise invisible until
                    // the record is read back.
                    let column_schema = super::column_mode::schema_for_collection(&collection);
                    if column_schema.is_some() {
                        super::column_mode::adopt_row_fields(&mut inst_mut, &id);
                    }
                    // `id` is the row's identifier, not the whole response.
                    // The response shape differs per backend — SoliDB
                    // returns `{_key, _id, _rev}`, while a column-aware
                    // insert returns every column of the stored row — so
                    // take the row's own `id` when it has one, else its
                    // `_key`. Assigning the response object wholesale made
                    // `instance.id` a hash (and, in column mode, clobbered
                    // the real `id` column that hydration had just set).
                    let id_value = match &id {
                        serde_json::Value::Object(map) => map
                            .get("id")
                            .or_else(|| map.get("_key"))
                            .map(json_to_value)
                            .unwrap_or_else(|| json_to_value(&id)),
                        other => json_to_value(other),
                    };
                    inst_mut.set("id", id_value);
                    super::dirty::finalize_persist(&mut inst_mut);
                    super::counter_cache::bump_for_instance(&inst_mut, 1);
                    drop(inst_mut);
                    // Same conversion the read path applies, so a timestamp
                    // is a DateTime whether the record was created or found.
                    if let Some(schema) = column_schema {
                        super::column_mode::convert_temporal_fields(
                            &schema,
                            Value::Instance(instance.clone()),
                        );
                    }
                    Ok(Value::Instance(instance))
                }
                Err(e) => {
                    let error_values = build_persistence_errors(&class_name, e)?;
                    instance
                        .borrow_mut()
                        .set("_errors", Value::Array(Rc::new(RefCell::new(error_values))));
                    Ok(Value::Instance(instance))
                }
            }
        })),
    );

    // Model.find(id) - Get by ID, returns a class instance
    use super::crud::json_doc_to_instance;
    native_static_methods.insert(
        "find".to_string(),
        Rc::new(NativeFunction::new("Model.find", Some(2), |args| {
            let class = get_class_rc_from_args(args)?;
            let collection = class_name_to_collection(&class.name);

            let id = match args.get(1) {
                Some(Value::String(s)) => s.clone(),
                // A column-aware model on a serial/identity key is looked
                // up with a number (`Order.find(42)`), which is also what
                // `instance.id` hands back. Keys travel as strings
                // internally; the column layer converts back to the
                // primary key's real type.
                Some(Value::Int(n)) => n.to_string().into(),
                Some(other) => {
                    return Err(format!(
                        "Model.find() expects a string or integer id, got {}",
                        other.type_name()
                    ))
                }
                None => return Err("Model.find() requires id argument".to_string()),
            };

            // Inside a `grouped {}` block: rewrite the key lookup to a
            // cursor query so it can be coalesced with the others. The
            // transform preserves the RecordNotFound-on-miss contract, so
            // the error still surfaces (as a 404) when the deferred is read.
            // SQL-bound collections skip registration — the coalesced flush
            // is raw SDBQL, which SQL adapters reject; exec_get below
            // routes them correctly.
            if super::batch::is_active() && !super::crud::collection_is_sql(&collection) {
                let sdbql = format!(
                    "FOR doc IN {} FILTER doc._key == @k LIMIT 1 RETURN doc",
                    collection
                );
                let mut binds = std::collections::HashMap::new();
                binds.insert("k".to_string(), serde_json::Value::String(id.to_string()));
                let class2 = class.clone();
                let class_name = class.name.clone();
                let id2 = id.clone();
                return Ok(super::batch::register(
                    sdbql,
                    binds,
                    Box::new(move |rows| match rows.first() {
                        Some(doc) if sti_row_matches(&class_name, doc) => {
                            Ok(json_doc_to_instance(&class2, doc))
                        }
                        _ => Err(format!(
                            "{}{} with id '{}' not found",
                            crate::error::RuntimeError::RECORD_NOT_FOUND_MARKER,
                            class_name,
                            id2
                        )),
                    }),
                ));
            }

            // In a `grouped` block on D1: run at flush time, in one batch
            // with the block's other reads.
            if super::batch::is_active() {
                let (class2, collection2, id2) = (class.clone(), collection.clone(), id.clone());
                let connection = super::registry::get_connection_for_collection(&collection);
                if let Some(deferred) =
                    super::batch::defer_on_d1(connection.as_deref(), move || {
                        find_by_key(&class2, &collection2, &id2)
                    })
                {
                    return Ok(deferred);
                }
            }

            find_by_key(&class, &collection, &id)
        })),
    );

    // Model.where(...) - Returns a QueryBuilder for chaining.
    //
    // Two forms:
    //   1. Hash form (safe — recommended for user input):
    //        Model.where({"email": "alice@x", "active": true})
    //      Each key is validated as an AQL identifier; values flow
    //      through bind parameters, so attacker-controlled data
    //      cannot reach the query template.
    //
    //   2. String form (developer-trusted — see docs/models.md for
    //      the security note):
    //        Model.where("doc.age >= @age", {"age": 18})
    //      Filter is concatenated verbatim into the AQL FILTER
    //      clause, so the *string itself* must never come from
    //      untrusted input.
    use std::collections::HashMap as StdHashMap;
    native_static_methods.insert(
        "where".to_string(),
        Rc::new(NativeFunction::new("Model.where", Some(3), |args| {
            let class = get_class_rc_from_args(args)?;
            let class_name = class.name.clone();
            let collection = class_name_to_collection(&class_name);

            let (filter, bind_vars): (String, StdHashMap<String, serde_json::Value>) =
                match args.get(1) {
                    Some(Value::Hash(hash)) => {
                        // Safe hash form. A second argument (bind_vars
                        // for the string form) is meaningless here and
                        // is rejected up-front so callers don't think
                        // they can mix forms.
                        if args.get(2).is_some() {
                            return Err("Model.where(Hash) takes a single argument; \
                                    the bind-vars hash is only valid with the string filter form"
                                .to_string());
                        }
                        refuse_ordered_decimal(&class_name, &Value::Hash(hash.clone()), "where")?;
                        let (pred, filter, binds) = parse_hash_filter(hash, "where")?;
                        let mut qb = QueryBuilder::new_with_class(
                            class_name.clone(),
                            collection.clone(),
                            class.clone(),
                        );
                        qb.hash_filter = if pred.is_empty() { None } else { Some(pred) };
                        qb.set_filter(filter, binds);
                        return Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(qb)));
                    }
                    Some(Value::String(s)) => {
                        let filter = s.clone();
                        let binds = match args.get(2) {
                            Some(Value::Hash(hash)) => {
                                let mut map = StdHashMap::new();
                                for (k, v) in hash.borrow().iter() {
                                    if let HashKey::String(key) = k {
                                        map.insert(
                                            key.to_string(),
                                            ensure_string_form_bind_value(v, key, "where")?,
                                        );
                                    }
                                }
                                map
                            }
                            Some(other) => {
                                return Err(format!(
                                    "Model.where() expects hash for bind variables, got {}",
                                    other.type_name()
                                ))
                            }
                            None => StdHashMap::new(),
                        };
                        (filter.to_string(), binds)
                    }
                    Some(other) => {
                        return Err(format!(
                            "Model.where() expects a Hash filter or a string filter expression, \
                             got {}",
                            other.type_name()
                        ))
                    }
                    None => return Err("Model.where() requires a filter argument".to_string()),
                };

            let mut qb = QueryBuilder::new_with_class(class_name, collection, class);
            // Only the string form reaches here (the hash form returned
            // above), so this filter is raw SDBQL rather than a hash echo.
            qb.has_raw_where = true;
            qb.set_filter(filter, bind_vars);

            Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(qb)))
        })),
    );

    // Model.where_translated({"title": "Bonjour"}) — compare a translated
    // field as a reader in the current locale sees it (its translation along
    // the locale's regional chain, then the column). Other fields compare as
    // `where` does. SoliDB only, like a string `where`.
    native_static_methods.insert(
        "where_translated".to_string(),
        Rc::new(NativeFunction::new(
            "Model.where_translated",
            Some(2),
            |args| {
                let class = get_class_rc_from_args(args)?;
                let Some(Value::Hash(conditions)) = args.get(1) else {
                    return Err("where_translated() expects a Hash of conditions".to_string());
                };
                let (filter, binds) =
                    super::translated::translated_filter(&class.name, &conditions.borrow(), 0)?;
                let mut qb = QueryBuilder::new_with_class(
                    class.name.clone(),
                    class_name_to_collection(&class.name),
                    class.clone(),
                );
                qb.has_raw_where = true;
                qb.set_filter(filter, binds);
                Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(qb)))
            },
        )),
    );

    // Model.order_translated("title", "desc") — sort by what a reader in the
    // current locale sees. SoliDB only.
    native_static_methods.insert(
        "order_translated".to_string(),
        Rc::new(NativeFunction::new(
            "Model.order_translated",
            None,
            |args| {
                let class = get_class_rc_from_args(args)?;
                let mut qb = QueryBuilder::new_with_class(
                    class.name.clone(),
                    class_name_to_collection(&class.name),
                    class.clone(),
                );
                let (field, direction) = super::translated::order_translated_args(&args[1..])?;
                for (criterion, direction) in
                    super::translated::translated_sort_criteria(&class.name, &field, &direction)?
                {
                    qb.set_order(criterion, direction);
                }
                Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(qb)))
            },
        )),
    );

    // Model.sync_translated_columns — move each `translated_fields.{field}.
    // {default locale}` entry (written before the default locale's value
    // lived in the column) into the column. Returns how many records were
    // rewritten, field by field summed. SoliDB only.
    native_static_methods.insert(
        "sync_translated_columns".to_string(),
        Rc::new(NativeFunction::new_auto_invocable(
            "Model.sync_translated_columns",
            Some(1),
            |args| {
                let class = get_class_rc_from_args(args)?;
                if crate::db::is_sql() {
                    return Err("sync_translated_columns() is SoliDB-only".to_string());
                }
                let fields = super::get_translated_fields(&class.name);
                if fields.is_empty() {
                    return Err(format!(
                        "sync_translated_columns(): {} declares no translated field",
                        class.name
                    ));
                }
                let collection = class_name_to_collection(&class.name);
                let qb = QueryBuilder::new_with_class(
                    class.name.clone(),
                    collection.clone(),
                    class.clone(),
                );
                let head = qb.for_head();
                let mut binds = qb.bind_vars.clone();
                binds.insert(
                    "__tr_default".to_string(),
                    serde_json::Value::String(
                        crate::interpreter::builtins::i18n::helpers::default_locale(),
                    ),
                );
                let mut rewritten: i64 = 0;
                for field in &fields {
                    let statement =
                        super::translated::sync_column_statement(field, &head, &collection)?;
                    if let Value::Array(rows) = super::crud::exec_auto_collection_with_binds(
                        statement,
                        binds.clone(),
                        &collection,
                    )? {
                        rewritten += rows.borrow().len() as i64;
                    }
                }
                Ok(Value::Int(rewritten))
            },
        )),
    );

    // Model.missing_translations("es") — the records that lack a translation
    // in that locale for at least one translated field. SoliDB only.
    native_static_methods.insert(
        "missing_translations".to_string(),
        Rc::new(NativeFunction::new(
            "Model.missing_translations",
            Some(2),
            |args| {
                let class = get_class_rc_from_args(args)?;
                let locale = match args.get(1) {
                    Some(Value::String(s)) | Some(Value::Symbol(s)) => s.to_string(),
                    _ => {
                        return Err(
                            "missing_translations(locale) expects a locale string".to_string()
                        )
                    }
                };
                let (filter, binds) = super::translated::missing_filter(&class.name, &locale)?;
                let mut qb = QueryBuilder::new_with_class(
                    class.name.clone(),
                    class_name_to_collection(&class.name),
                    class.clone(),
                );
                qb.has_raw_where = true;
                qb.set_filter(filter, binds);
                Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(qb)))
            },
        )),
    );

    // Model.live_where(filter) — reactive live query. Behaves exactly like
    // `where(filter).all()` (runs the query, returns the instances array),
    // but ALSO subscribes the currently-rendering LiveView to the queried
    // collection, so a later write to it re-renders the view. Outside a
    // LiveView render the subscribe is a no-op, so `live_where` is a safe
    // drop-in for `.all()` anywhere. See `crate::live::live_query`.
    native_static_methods.insert(
            "live_where".to_string(),
            Rc::new(NativeFunction::new("Model.live_where", Some(3), |args| {
                let class = get_class_rc_from_args(args)?;
                let class_name = class.name.clone();
                let collection = class_name_to_collection(&class_name);

                // A hash of equalities is matched against each written row, so
                // only rows that satisfy it wake the view. The string form is
                // opaque SDBQL -> `None` (wake conservatively).
                let mut hash_filter = None;
                let (filter, bind_vars, matcher): (
                    String,
                    StdHashMap<String, serde_json::Value>,
                    crate::live::live_query::Matcher,
                ) = match args.get(1) {
                        Some(Value::Hash(hash)) => {
                            if args.get(2).is_some() {
                                return Err("Model.live_where(Hash) takes a single argument; \
                                    the bind-vars hash is only valid with the string filter form"
                                    .to_string());
                            }
                            let (pred, filter, binds) = parse_hash_filter(hash, "live_where")?;
                            // Only equalities can be matched against a written
                            // row; anything else wakes on every write.
                            let matcher = pred.flat_equalities();
                            if !pred.is_empty() {
                                hash_filter = Some(pred);
                            }
                            (filter, binds, matcher)
                        }
                        Some(Value::String(s)) => {
                            let filter = s.clone();
                            let binds = match args.get(2) {
                                Some(Value::Hash(hash)) => {
                                    let mut map = StdHashMap::new();
                                    for (k, v) in hash.borrow().iter() {
                                        if let HashKey::String(key) = k {
                                            map.insert(
                                                key.to_string(),
                                                ensure_string_form_bind_value(v, key, "live_where")?,
                                            );
                                        }
                                    }
                                    map
                                }
                                Some(other) => {
                                    return Err(format!(
                                        "Model.live_where() expects hash for bind variables, got {}",
                                        other.type_name()
                                    ))
                                }
                                None => StdHashMap::new(),
                            };
                            (filter.to_string(), binds, None)
                        }
                        Some(other) => {
                            return Err(format!(
                                "Model.live_where() expects a Hash filter or a string filter expression, got {}",
                                other.type_name()
                            ))
                        }
                        None => {
                            return Err("Model.live_where() requires a filter argument".to_string())
                        }
                    };

                // Record the subscription before `collection` is moved into the
                // builder (no-op when not inside a LiveView render).
                crate::live::live_query::subscribe(&collection, matcher);

                let mut qb = QueryBuilder::new_with_class(class_name, collection, class);
                qb.hash_filter = hash_filter;
                qb.set_filter(filter, bind_vars);

                // One-shot: run the query and return the instances, like `.all()`.
                super::query::execute_query_builder(&qb)
            })),
        );

    // Model.broadcast(payload, opts?) — publish `payload` to the model's
    // collection channel over WebSocket AND SSE, so any subscribed client (raw
    // WS, SSE, htmx) gets model-change events. A convenience over the
    // top-level `broadcast(channel, payload, opts?)` with channel = the
    // collection name, including its realtime-bus fan-out and `{"local": true}`.
    // Returns this process's SSE subscriber count. Non-string payloads
    // JSON-encode.
    native_static_methods.insert(
        "broadcast".to_string(),
        Rc::new(NativeFunction::new("Model.broadcast", None, |args| {
            if args.len() > 3 {
                return Err(format!(
                    "Model.broadcast(payload, opts?) takes 1 to 2 arguments, got {}",
                    args.len().saturating_sub(1)
                ));
            }
            let class = get_class_rc_from_args(args)?;
            let channel = class_name_to_collection(&class.name);
            let payload = args
                .get(1)
                .ok_or_else(|| "Model.broadcast() requires a payload argument".to_string())?;
            let message = crate::interpreter::builtins::server::broadcast_payload_to_string(
                payload,
                "Model.broadcast",
            )?;
            let local_only = crate::interpreter::builtins::server::broadcast_local_only(
                args.get(2),
                "Model.broadcast",
            )?;
            let delivered = crate::interpreter::builtins::server::broadcast_message(
                &channel, &message, local_only,
            );
            Ok(Value::Int(delivered as i64))
        })),
    );

    // Model.mock_query_result(query, results_array) - Register mock DB response for testing
    use super::crud::register_query_mock;
    native_static_methods.insert(
        "mock_query_result".to_string(),
        Rc::new(NativeFunction::new(
            "Model.mock_query_result",
            Some(3),
            |args| {
                let query = match args.get(1) {
                    Some(Value::String(s)) => s.clone(),
                    _ => {
                        return Err(
                            "mock_query_result expects query string as second argument".to_string()
                        )
                    }
                };
                let results_array = match args.get(2) {
                    Some(Value::Array(arr)) => arr
                        .borrow()
                        .iter()
                        .map(|v| value_to_json(v).map_err(|e| format!("Invalid JSON: {}", e)))
                        .collect::<Result<Vec<_>, _>>()?,
                    _ => {
                        return Err(
                            "mock_query_result expects results array as third argument".to_string()
                        )
                    }
                };
                register_query_mock(query.to_string(), results_array);
                Ok(Value::Null)
            },
        )),
    );

    // Model.clear_mocks() - Clear all registered mock responses
    use super::crud::clear_query_mocks;
    native_static_methods.insert(
        "clear_mocks".to_string(),
        Rc::new(NativeFunction::new("Model.clear_mocks", None, |_| {
            clear_query_mocks();
            Ok(Value::Null)
        })),
    );

    // Model.all() - Get all documents as class instances
    use super::crud::exec_auto_collection_as_instances;
    native_static_methods.insert(
        "all".to_string(),
        Rc::new(NativeFunction::new_auto_invocable(
            "Model.all",
            Some(1),
            |args| {
                let class = get_class_rc_from_args(args)?;
                let collection = class_name_to_collection(&class.name);
                // SQL document adapters have no raw SDBQL — route through
                // the QueryBuilder so hash filters / soft-delete / STI
                // scopes compile to portable SQL.
                // Connection-aware: a model with its own `connection` may sit on a
                // different engine than the ambient default. The bare
                // `db::is_sql()` sent a Postgres-backed model's read to SoliDB
                // while `.where(...).all()` on the same model reached Postgres.
                // A `table "…"` model on a connection that cannot serve it must fail
                // here rather than fall through to the document path below.
                super::column_mode::ensure_supported(&collection)?;
                // A soft-delete model goes the same way on SoliDB: the bare
                // statement below has no `deleted_at` guard, so `Model.all`
                // listed the rows `Model.where(…).all` hides.
                if super::crud::collection_is_sql(&collection)
                    || super::core::is_soft_delete(&class.name)
                {
                    let qb =
                        QueryBuilder::new_with_class(class.name.clone(), collection, class.clone());
                    return super::query::execute_query_builder(&qb);
                }
                let sdbql = format!(
                    "FOR doc IN {}{} RETURN doc",
                    collection,
                    sti_scope_clause(&class.name)
                );
                if super::batch::is_active() {
                    let class2 = class.clone();
                    return Ok(super::batch::register(
                        sdbql,
                        std::collections::HashMap::new(),
                        Box::new(move |rows| {
                            let values: Vec<Value> = rows
                                .iter()
                                .map(|j| super::crud::json_doc_to_instance(&class2, j))
                                .collect();
                            Ok(Value::Array(Rc::new(RefCell::new(values))))
                        }),
                    ));
                }
                exec_auto_collection_as_instances(sdbql, &collection, &class)
            },
        )),
    );

    // Model.all_json() - Get all documents as raw JSON string (fastest)
    use super::crud::exec_async_query_raw;
    native_static_methods.insert(
        "all_json".to_string(),
        Rc::new(NativeFunction::new_auto_invocable(
            "Model.all_json",
            Some(1),
            |args| {
                let class = get_class_rc_from_args(args)?;
                let collection = class_name_to_collection(&class.name);
                // Connection-aware: a model with its own `connection` may sit on a
                // different engine than the ambient default. The bare
                // `db::is_sql()` sent a Postgres-backed model's read to SoliDB
                // while `.where(...).all()` on the same model reached Postgres.
                // A `table "…"` model on a connection that cannot serve it must fail
                // here rather than fall through to the document path below.
                super::column_mode::ensure_supported(&collection)?;
                if super::crud::collection_is_sql(&collection) {
                    let qb =
                        QueryBuilder::new_with_class(class.name.clone(), collection, class.clone());
                    // Forced: inside `grouped` on D1 the read comes back deferred.
                    let rows = super::query::execute_query_builder(&qb)?.force_checked()?;
                    // Mirror SoliDB all_json: return a JSON array string.
                    return Ok(match rows {
                        Value::Array(arr) => {
                            let json_rows: Vec<serde_json::Value> = arr
                                .borrow()
                                .iter()
                                .map(|v| {
                                    crate::interpreter::value::value_to_json(v)
                                        .unwrap_or(serde_json::Value::Null)
                                })
                                .collect();
                            Value::String(
                                serde_json::to_string(&json_rows)
                                    .unwrap_or_else(|_| "[]".into())
                                    .into(),
                            )
                        }
                        other => Value::String(format!("{}", other).into()),
                    });
                }
                let sdbql = format!(
                    "FOR doc IN {}{} RETURN doc",
                    collection,
                    sti_scope_clause(&class.name)
                );
                exec_async_query_raw(sdbql, None)
            },
        )),
    );

    // Model.order(field, direction?) - Returns a QueryBuilder with ordering (no filter)
    native_static_methods.insert(
        "order".to_string(),
        Rc::new(NativeFunction::new("Model.order", Some(3), |args| {
            let class = get_class_rc_from_args(args)?;
            let class_name = class.name.clone();
            let collection = class_name_to_collection(&class_name);

            let criteria = super::translated::expand_translated_order(
                &class_name,
                order_criteria_from_args(&args[1..], "order")?,
            );
            let mut qb = QueryBuilder::new_with_class(class_name, collection, class);
            for (field, direction) in criteria {
                qb.set_order(field, direction);
            }

            Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(qb)))
        })),
    );

    // Model.timeout(secs) - Returns a QueryBuilder whose one request may
    // run for `secs` instead of the internal DB client's 10s default.
    native_static_methods.insert(
        "timeout".to_string(),
        Rc::new(NativeFunction::new("Model.timeout", Some(2), |args| {
            let class = get_class_rc_from_args(args)?;
            let class_name = class.name.clone();
            let collection = class_name_to_collection(&class_name);

            let secs = match args.get(1) {
                Some(Value::Int(n)) => *n as f64,
                Some(Value::Float(f)) => *f,
                Some(other) => {
                    return Err(format!(
                        "Model.timeout() expects a number of seconds, got {}",
                        other.type_name()
                    ))
                }
                None => return Err("Model.timeout() requires a number".to_string()),
            };
            if !secs.is_finite() || secs <= 0.0 {
                return Err(format!(
                    "Model.timeout() expects a positive number of seconds, got {}",
                    secs
                ));
            }

            let mut qb = QueryBuilder::new_with_class(class_name, collection, class);
            qb.set_timeout(secs);
            Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(qb)))
        })),
    );

    // Model.limit(n) - Returns a QueryBuilder with a limit (no filter)
    native_static_methods.insert(
        "limit".to_string(),
        Rc::new(NativeFunction::new("Model.limit", Some(2), |args| {
            let class = get_class_rc_from_args(args)?;
            let class_name = class.name.clone();
            let collection = class_name_to_collection(&class_name);

            let limit = match args.get(1) {
                // `*n as usize` turned a negative into `usize::MAX`, i.e.
                // `LIMIT 18446744073709551615` — a full-collection scan from
                // `?limit=-1`.
                Some(Value::Int(n)) if *n < 0 => {
                    return Err(format!(
                        "Model.limit() expects a non-negative integer, got {n}"
                    ))
                }
                Some(Value::Float(f)) if *f < 0.0 => {
                    return Err(format!(
                        "Model.limit() expects a non-negative number, got {f}"
                    ))
                }
                Some(Value::Int(n)) => *n as usize,
                Some(Value::Float(f)) => *f as usize,
                Some(other) => {
                    return Err(format!(
                        "Model.limit() expects integer, got {}",
                        other.type_name()
                    ))
                }
                None => return Err("Model.limit() requires a number".to_string()),
            };

            let mut qb = QueryBuilder::new_with_class(class_name, collection, class);
            qb.set_limit(limit);

            Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(qb)))
        })),
    );
}

/// Read `Model.create(attrs, {"key": "..."})`'s options hash. `None` when the
/// caller passed no options; an unknown option or a key that is not a
/// non-empty string raises rather than silently inserting under a random key.
fn create_key_option(options: Option<&Value>) -> Result<Option<String>, String> {
    let pairs = match options {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Hash(pairs)) => pairs,
        Some(other) => {
            return Err(format!(
                "Model.create() options must be a Hash, got {}",
                other.type_name()
            ))
        }
    };
    let mut key = None;
    for (k, v) in pairs.borrow().iter() {
        match (k, v) {
            (HashKey::String(name), Value::String(s)) if &**name == "key" && !s.is_empty() => {
                key = Some(s.to_string());
            }
            (HashKey::String(name), Value::Int(n)) if &**name == "key" => {
                key = Some(n.to_string());
            }
            (HashKey::String(name), other) if &**name == "key" => {
                return Err(format!(
                    "Model.create() option \"key\" must be a non-empty String, got {}",
                    other.type_name()
                ))
            }
            (other, _) => {
                return Err(format!(
                    "Model.create() got unknown option {} (expected \"key\")",
                    other
                ))
            }
        }
    }
    Ok(key)
}

/// `Model.find(id)` outside the coalesced SoliDB path: the record, or the
/// RecordNotFound error the request handler turns into a 404.
fn find_by_key(
    class: &Rc<crate::interpreter::value::Class>,
    collection: &str,
    id: &str,
) -> Result<Value, String> {
    let sti = super::registry::is_sti_subclass(&class.name);
    let found = if !sti && super::crud::collection_is_sql(collection) {
        super::column_mode::fetch_by_key(class, collection, id)
    } else {
        // STI: a subclass find only matches rows of its own hierarchy — a
        // base-class row raises RecordNotFound exactly like a missing key
        // (Rails semantics).
        super::crud::exec_get(collection, id).map(|doc| {
            sti_row_matches(&class.name, &doc)
                .then(|| super::column_mode::record_from_row(class, collection, doc))
        })
    };
    match found {
        Ok(Some(record)) => Ok(record),
        // A read that failed is not a row that is missing: answered with
        // RecordNotFound, a database that did not reply was a 404, and
        // `Post.find(id) rescue nil` took the row for gone.
        // (A key the store cannot address — not a number for an integer
        // key, an empty or dotted document key — names no row: a miss.)
        Err(e)
            if !super::crud::document_already_gone(&e.to_string())
                && !super::crud::key_names_no_row(&e.to_string()) =>
        {
            Err(e.to_string())
        }
        // Not found → raise with the RecordNotFound marker so the HTTP
        // request handler converts it into a 404 response. Callers that
        // want the "or null" shape should use find_by / first_by, or wrap
        // in try/catch.
        _ => Err(format!(
            "{}{} with id '{}' not found",
            crate::error::RuntimeError::RECORD_NOT_FOUND_MARKER,
            class.name,
            id
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::value::HashPairs;

    fn options(key: &str, value: Value) -> Value {
        let mut pairs = HashPairs::default();
        pairs.insert(HashKey::String(key.into()), value);
        Value::Hash(Rc::new(RefCell::new(pairs)))
    }

    #[test]
    fn no_options_means_a_server_chosen_key() {
        assert_eq!(create_key_option(None), Ok(None));
        assert_eq!(create_key_option(Some(&Value::Null)), Ok(None));
    }

    #[test]
    fn the_key_option_is_read() {
        let opts = options("key", Value::String("joe_inbound_token".into()));
        assert_eq!(
            create_key_option(Some(&opts)),
            Ok(Some("joe_inbound_token".to_string()))
        );
        assert_eq!(
            create_key_option(Some(&options("key", Value::Int(42)))),
            Ok(Some("42".to_string()))
        );
    }

    /// A typo must not quietly insert under a random key — that is the very
    /// failure the option exists to prevent.
    #[test]
    fn unknown_options_and_bad_keys_raise() {
        let typo = options("_key", Value::String("k".into()));
        assert!(create_key_option(Some(&typo)).is_err());
        let empty = options("key", Value::String("".into()));
        assert!(create_key_option(Some(&empty)).is_err());
        assert!(create_key_option(Some(&Value::String("k".into()))).is_err());
    }
}
