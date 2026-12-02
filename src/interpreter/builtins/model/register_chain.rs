//! `Model`'s query-chain starters: `includes`, `includes_count`,
//! `select`/`fields` and `join` — the calls that open a chain.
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

use std::collections::HashMap;
use std::rc::Rc;

use super::core::*;
use super::relations::get_relation;
use crate::interpreter::value::{NativeFunction, Value};

pub(super) fn register(native_static_methods: &mut HashMap<String, Rc<NativeFunction>>) {
    // Query Chain Starters: includes, join
    // ====================================================================

    // Model.includes("posts", "profile") - eager load relations
    use super::query::QueryBuilder;
    use crate::interpreter::value::HashKey;
    native_static_methods.insert(
        "includes".to_string(),
        Rc::new(NativeFunction::new("Model.includes", None, |args| {
            let class = get_class_rc_from_args(args)?;
            let class_name = class.name.clone();
            let collection = class_name_to_collection(&class_name);

            let mut qb = QueryBuilder::new_with_class(class_name.clone(), collection, class);
            let arguments = &args[1..];

            if arguments.len() == 1 && matches!(&arguments[0], Value::Hash(_)) {
                // Pattern B: hash arg → { "posts": ["title", "body"] }
                if let Value::Hash(hash) = &arguments[0] {
                    for (k, v) in hash.borrow().iter() {
                        let rel_name = match k {
                            HashKey::String(s) => s.clone(),
                            _ => continue,
                        };
                        let rel = get_relation(&class_name, &rel_name).ok_or_else(|| {
                            format!("No relation '{}' defined on {}", rel_name, class_name)
                        })?;
                        super::relations::reject_through_on_solidb("includes", &rel)?;
                        crate::interpreter::domain::check_relation_target(
                            &class_name,
                            &rel.class_name,
                        )?;
                        super::relations::reject_polymorphic_relation("includes", &rel)?;
                        let fields = match v {
                            Value::Array(arr) => {
                                let names: Vec<String> = arr
                                    .borrow()
                                    .iter()
                                    .filter_map(|v| {
                                        if let Value::String(s) = v {
                                            Some(s.to_string())
                                        } else {
                                            None
                                        }
                                    })
                                    .collect();
                                if names.is_empty() {
                                    None
                                } else {
                                    Some(names)
                                }
                            }
                            _ => None,
                        };
                        qb.add_include(
                            rel_name.to_string(),
                            rel,
                            None,
                            std::collections::HashMap::new(),
                            fields,
                        );
                    }
                }
            } else if arguments.len() >= 2 && matches!(arguments.last(), Some(Value::Hash(_))) {
                // Pattern C: filtered include
                let rel_name = match &arguments[0] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "includes() expects string relation name, got {}",
                            other.type_name()
                        ))
                    }
                };
                let rel = get_relation(&class_name, &rel_name).ok_or_else(|| {
                    format!("No relation '{}' defined on {}", rel_name, class_name)
                })?;
                super::relations::reject_through_on_solidb("includes", &rel)?;
                crate::interpreter::domain::check_relation_target(&class_name, &rel.class_name)?;
                super::relations::reject_polymorphic_relation("includes", &rel)?;

                let filter = if arguments.len() >= 3 {
                    match &arguments[1] {
                        Value::String(s) => Some(s.to_string()),
                        _ => None,
                    }
                } else {
                    None
                };

                if let Some(options) = arguments.last() {
                    super::core::refuse_ordered_decimal(&rel.class_name, options, "includes")?;
                }
                let options_hash = match arguments.last() {
                    Some(Value::Hash(h)) => h.borrow(),
                    _ => unreachable!(),
                };

                let options =
                    super::core::parse_include_options(filter, &options_hash, qb.includes.len())?;
                drop(options_hash);
                let hash_filter = options.hash_filter;
                qb.add_include(
                    rel_name.to_string(),
                    rel,
                    options.filter,
                    options.bind_vars,
                    options.fields,
                );
                if let Some(pred) = hash_filter {
                    if let Some(last) = qb.includes.last_mut() {
                        last.hash_filter = Some(pred);
                    }
                }
            } else {
                // Pattern A: all strings → multi-relation unfiltered
                for arg in arguments {
                    let rel_name = match arg {
                        Value::String(s) => s.clone(),
                        other => {
                            return Err(format!(
                                "includes() expects string relation names, got {}",
                                other.type_name()
                            ))
                        }
                    };
                    let rel = get_relation(&class_name, &rel_name).ok_or_else(|| {
                        format!("No relation '{}' defined on {}", rel_name, class_name)
                    })?;
                    super::relations::reject_through_on_solidb("includes", &rel)?;
                    crate::interpreter::domain::check_relation_target(
                        &class_name,
                        &rel.class_name,
                    )?;
                    super::relations::reject_polymorphic_relation("includes", &rel)?;
                    qb.add_include(
                        rel_name.to_string(),
                        rel,
                        None,
                        std::collections::HashMap::new(),
                        None,
                    );
                }
            }

            Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(qb)))
        })),
    );

    // Model.includes_count("posts", "comments") — preload relation counts
    // as <name>_count fields on each parent doc. Only valid for HasMany
    // and HABTM relations.
    native_static_methods.insert(
        "includes_count".to_string(),
        Rc::new(NativeFunction::new("Model.includes_count", None, |args| {
            let class = get_class_rc_from_args(args)?;
            let class_name = class.name.clone();
            let collection = class_name_to_collection(&class_name);

            let mut qb = QueryBuilder::new_with_class(class_name.clone(), collection, class);
            let arguments = &args[1..];

            if arguments.is_empty() {
                return Err("includes_count() requires at least one relation name".to_string());
            }

            for arg in arguments {
                let rel_name = match arg {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "includes_count() expects string relation names, got {}",
                            other.type_name()
                        ))
                    }
                };
                let rel = get_relation(&class_name, &rel_name).ok_or_else(|| {
                    format!("No relation '{}' defined on {}", rel_name, class_name)
                })?;
                super::relations::reject_through_on_solidb("includes", &rel)?;
                crate::interpreter::domain::check_relation_target(&class_name, &rel.class_name)?;
                super::relations::reject_polymorphic_relation("includes", &rel)?;
                qb.add_include_count(rel_name.to_string(), rel)?;
            }

            Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(qb)))
        })),
    );

    // Model.select("name", "email") / Model.fields("name", "email") - field selection
    let select_fn = Rc::new(NativeFunction::new("Model.select", None, |args| {
        let class = get_class_rc_from_args(args)?;
        let class_name = class.name.clone();
        let collection = class_name_to_collection(&class_name);

        let mut qb = QueryBuilder::new_with_class(class_name, collection, class);
        let mut fields = Vec::new();
        for arg in &args[1..] {
            match arg {
                Value::String(s) | Value::Symbol(s) => {
                    validate_field_name(s, "select")?;
                    fields.push(s.to_string());
                }
                other => {
                    return Err(format!(
                        "select() expects a field name (string or symbol)s, got {}",
                        other.type_name()
                    ))
                }
            }
        }
        qb.set_select(fields);
        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(qb)))
    }));
    native_static_methods.insert("select".to_string(), select_fn.clone());
    native_static_methods.insert("fields".to_string(), select_fn);

    // Model.join("posts") or Model.join("posts", "published = @p", { p: true })
    native_static_methods.insert(
        "join".to_string(),
        Rc::new(NativeFunction::new("Model.join", None, |args| {
            let class = get_class_rc_from_args(args)?;
            let class_name = class.name.clone();
            let collection = class_name_to_collection(&class_name);

            let rel_name = match args.get(1) {
                Some(Value::String(s)) => s.clone(),
                Some(other) => {
                    return Err(format!(
                        "join() expects string relation name, got {}",
                        other.type_name()
                    ))
                }
                None => return Err("join() requires a relation name".to_string()),
            };

            let rel = get_relation(&class_name, &rel_name)
                .ok_or_else(|| format!("No relation '{}' defined on {}", rel_name, class_name))?;
            super::relations::reject_through_on_solidb("join", &rel)?;
            crate::interpreter::domain::check_relation_target(&class_name, &rel.class_name)?;
            super::relations::reject_polymorphic_relation("join", &rel)?;

            if let Some(filter) = args.get(2) {
                super::core::refuse_ordered_decimal(&rel.class_name, filter, "join")?;
            }
            let (filter, bind_vars, hash_filter) =
                parse_join_filter_args(args.get(2), args.get(3), 0)?;

            let mut qb = QueryBuilder::new_with_class(class_name, collection, class);
            qb.add_join(rel_name.to_string(), rel, filter, bind_vars);
            if let Some(pred) = hash_filter {
                if let Some(last) = qb.joins.last_mut() {
                    last.hash_filter = Some(pred);
                }
            }

            Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(qb)))
        })),
    );

    // ====================================================================
}
