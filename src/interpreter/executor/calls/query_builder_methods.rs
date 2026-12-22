//! Method call evaluation - QueryBuilder methods.

use std::cell::RefCell;
use std::rc::Rc;

use crate::error::RuntimeError;
use crate::interpreter::builtins::model::{
    execute_query_builder, execute_query_builder_aggregate, execute_query_builder_count,
    execute_query_builder_delete_all, execute_query_builder_exists, execute_query_builder_first,
    execute_query_builder_group_by, execute_query_builder_update_all, AggregationFunc,
};
use crate::interpreter::executor::{Interpreter, RuntimeResult};
use crate::interpreter::value::Value;
use crate::span::Span;

/// Rows per round-trip for `find_each` / `in_batches` when the caller does not
/// say. Matches SoliDB's own default cursor batch size.
const DEFAULT_BATCH_SIZE: usize = 1000;

/// Ceiling on `batch_size`. The point of batching is to bound memory, and
/// SoliDB's own cursor batch caps at 10,000 -- a larger value defeats both.
const MAX_BATCH_SIZE: usize = 10_000;

impl Interpreter {
    /// Handle QueryBuilder methods for chaining: where, order, limit, offset, all, first, count
    pub(crate) fn call_query_builder_method(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        method_name: &str,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        // Traversal mode (instance.traverse(...)) composes with
        // where/order/limit/offset/select/pluck and the terminals, but not
        // with eager-loading, relation joins, aggregation modes, or bulk
        // writes — reject those early with a clear message.
        if qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .traversal
            .is_some()
            && matches!(
                method_name,
                "includes"
                    | "includes_count"
                    | "join"
                    | "group_by"
                    | "aggregate"
                    | "having"
                    | "update_all"
                    | "delete_all"
            )
        {
            return Err(RuntimeError::General {
                message: format!("{}() cannot be combined with traverse()", method_name),
                span,
            });
        }

        // Ruby-style symbols read naturally as field names — `.pluck(:id,
        // :title)`, `.order(:created_at, :desc)`. Normalize them to strings
        // once here so every builder method accepts both forms without each
        // argument matcher having to care.
        let arguments: Vec<Value> = arguments
            .into_iter()
            .map(|a| match a {
                Value::Symbol(s) => Value::String(s),
                other => other,
            })
            .collect();

        // `tenant_owned`: a method that runs the query checks it names one
        // tenant first, so the error points at the call. The guard tags the
        // queries it issues with an `across_tenants` reason, if any.
        let _tenant = if crate::interpreter::builtins::model::tenant_guard::any_declared()
            && runs_query(method_name)
        {
            crate::interpreter::builtins::model::tenant_guard::check_builder(
                &qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>(),
                method_name,
            )
            .map_err(|message| RuntimeError::General { message, span })?
        } else {
            None
        };

        match method_name {
            // `.find(key)`: the record with that key among the chain's rows.
            // With a block, `find` is the array method below.
            "find"
                if arguments.len() == 1
                    && matches!(arguments[0], Value::String(_) | Value::Int(_)) =>
            {
                self.qb_find_key(qb, arguments, span)
            }
            "find_by" => self.qb_find_by(qb, arguments, span),
            "create" => self.qb_create(qb, arguments, span),
            "where" => self.qb_where(qb, arguments, span),
            "where_translated" => {
                if arguments.len() > 1 {
                    return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
                }
                let class_name = crate::interpreter::symbol::symbol_string(
                    qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
                        .class_name,
                )
                .unwrap_or_default()
                .to_string();
                let Some(Value::Hash(conditions)) = arguments.first() else {
                    return Err(RuntimeError::type_error(
                        "where_translated() expects a Hash of conditions",
                        span,
                    ));
                };
                // A namespace of its own for the binds, past the builder's.
                let namespace = qb
                    .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
                    .bind_vars
                    .len()
                    + 1;
                let (filter, binds) =
                    crate::interpreter::builtins::model::translated::translated_filter(
                        &class_name,
                        &conditions.borrow(),
                        namespace,
                    )
                    .map_err(|e| RuntimeError::type_error(e, span))?;
                let mut bind_hash = crate::interpreter::value::HashPairs::default();
                for (name, value) in binds {
                    bind_hash.insert(
                        crate::interpreter::value::HashKey::String(name.into()),
                        crate::interpreter::value_json::json_to_value_or_null(value),
                    );
                }
                self.qb_where(
                    qb,
                    vec![
                        Value::String(filter.into()),
                        Value::Hash(Rc::new(RefCell::new(bind_hash))),
                    ],
                    span,
                )
            }
            "order_translated" => {
                let class_name = crate::interpreter::symbol::symbol_string(
                    qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
                        .class_name,
                )
                .unwrap_or_default()
                .to_string();
                let (field, direction) =
                    crate::interpreter::builtins::model::translated::order_translated_args(
                        &arguments,
                    )
                    .map_err(|e| RuntimeError::type_error(e, span))?;
                let criteria =
                    crate::interpreter::builtins::model::translated::translated_sort_criteria(
                        &class_name,
                        &field,
                        &direction,
                    )
                    .map_err(|e| RuntimeError::type_error(e, span))?;
                let mut new_qb = qb
                    .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
                    .clone();
                for (criterion, direction) in criteria {
                    new_qb.set_order(criterion, direction);
                }
                Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
                    new_qb,
                )))
            }
            "order" => self.qb_order(qb, arguments, span, false),
            "reorder" => self.qb_order(qb, arguments, span, true),
            "limit" => self.qb_limit(qb, arguments, span),
            "offset" => self.qb_offset(qb, arguments, span),
            "timeout" => self.qb_timeout(qb, arguments, span),
            "includes" => self.qb_includes(qb, arguments, span),
            "includes_count" => self.qb_includes_count(qb, arguments, span),
            "select" | "fields" => self.qb_select(qb, arguments, span),
            "join" => self.qb_join(qb, arguments, span),
            "all" => self.qb_all(qb, arguments, span),
            "first" => self.qb_first(qb, arguments, span),
            "count" => self.qb_count(qb, arguments, span),
            "paginate" => self.qb_paginate(qb, arguments, span),
            "delete_all" => self.qb_delete_all(qb, arguments, span),
            "update_all" => self.qb_update_all(qb, arguments, span),
            "exists" => self.qb_exists(qb, arguments, span),
            "pluck" => self.qb_pluck(qb, arguments, span),
            "similar" => self.qb_similar(qb, arguments, span),
            "sum" => self.qb_aggregate(qb, arguments, span, AggregationFunc::Sum),
            "avg" => self.qb_aggregate(qb, arguments, span, AggregationFunc::Avg),
            "min" => self.qb_aggregate(qb, arguments, span, AggregationFunc::Min),
            "max" => self.qb_aggregate(qb, arguments, span, AggregationFunc::Max),
            "median" => self.qb_aggregate(qb, arguments, span, AggregationFunc::Median),
            "stddev" => self.qb_aggregate(qb, arguments, span, AggregationFunc::Stddev),
            "variance" => self.qb_aggregate(qb, arguments, span, AggregationFunc::Variance),
            "count_distinct" => {
                self.qb_aggregate(qb, arguments, span, AggregationFunc::CountDistinct)
            }
            "aggregate" => self.qb_aggregate_spec(qb, arguments, span),
            "having" => self.qb_having(qb, arguments, span),
            "group_by" => self.qb_group_by(qb, arguments, span),
            "time_bucket" => self.qb_time_bucket(qb, arguments, span),
            "to_query" => self.qb_to_query(qb, arguments, span),
            // Batch iteration. Must sit *above* the array passthrough below:
            // `each` and friends materialize the whole result set first, which
            // is exactly what these exist to avoid.
            "find_each" | "in_batches" | "find_in_batches" => super::super::stop_on_block_break(
                Self::batch_iterate(&qb, arguments, span, method_name, &mut |block, rows| {
                    self.call_value(block.clone(), vec![rows], span).map(drop)
                }),
            ),
            // Array passthrough: materialize the QueryBuilder once, then
            // dispatch the method to the resulting array. Lets has_many
            // relations behave Enumerable-style — user.posts.each(...),
            // user.posts.map(...), user.posts.length, etc.
            "length" | "len" | "size" | "each" | "map" | "filter" | "reduce" | "find" | "any?"
            | "all?" | "sort" | "sort_by" | "reverse" | "uniq" | "compact" | "compact_blank"
            | "flatten" | "last" | "empty?" | "includes?" | "contains" | "contains?" | "sample"
            | "shuffle" | "take" | "drop" | "zip" | "to_string" | "to_json" | "is_a?" | "to_a"
            | "to_array" => {
                // Without a block, one row is the answer.
                let mut qb = qb;
                if method_name == "any?" && arguments.is_empty() {
                    let mut one = qb
                        .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
                        .clone();
                    if one.limit_val.is_none() {
                        one.set_limit(1);
                        qb = soli_core::opaque::OpaqueCell::new(one);
                    }
                }
                let materialized = crate::interpreter::builtins::model::query_rows(&qb)
                    .map_err(|message| RuntimeError::General { message, span })?;
                // The rows themselves (arrays have no `to_a` to dispatch to).
                if matches!(method_name, "to_a" | "to_array") && arguments.is_empty() {
                    return Ok(materialized);
                }
                let method = Rc::new(crate::interpreter::value::ValueMethod {
                    receiver: Box::new(materialized),
                    method_name: method_name.to_string(),
                });
                self.call_method(method, arguments, span)
            }
            _ => Err(RuntimeError::no_such_property(
                "QueryBuilder".to_string(),
                method_name.to_string(),
                span,
            )),
        }
    }

    /// `.find(key)` on a chain: the record with that key among its rows, or
    /// RecordNotFound (a 404) like `Model.find`.
    fn qb_find_key(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        let key = match &arguments[0] {
            Value::Int(n) => n.to_string(),
            Value::String(s) => s.to_string(),
            other => other.to_string(),
        };
        let class_name = crate::interpreter::symbol::symbol_string(
            qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
                .class_name,
        )
        .unwrap_or("record")
        .to_string();
        let mut pairs = crate::interpreter::value::HashPairs::default();
        pairs.insert(
            crate::interpreter::value::HashKey::String("_key".into()),
            Value::String(key.as_str().into()),
        );
        let filtered = self.qb_where(qb, vec![Value::Hash(Rc::new(RefCell::new(pairs)))], span)?;
        let Value::QueryBuilder(filtered) = filtered else {
            return Err(RuntimeError::type_error("find(key): not a query", span));
        };
        let found = execute_query_builder_first(
            &filtered.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>(),
        )
        .and_then(|found| found.force_checked())
        .map_err(|message| RuntimeError::General { message, span })?;
        match found {
            Value::Null => Err(RuntimeError::General {
                message: format!(
                    "{}{} with id '{}' not found",
                    RuntimeError::RECORD_NOT_FOUND_MARKER,
                    class_name,
                    key
                ),
                span,
            }),
            record => Ok(record),
        }
    }

    /// `.find_by(field, value)` on a chain: its first row with that value,
    /// or nil.
    fn qb_find_by(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        let (Some(Value::String(field)), Some(value), 2) =
            (arguments.first(), arguments.get(1), arguments.len())
        else {
            return Err(RuntimeError::type_error(
                "find_by(field, value) expects a field name and a value",
                span,
            ));
        };
        let mut pairs = crate::interpreter::value::HashPairs::default();
        pairs.insert(
            crate::interpreter::value::HashKey::String(field.clone()),
            value.clone(),
        );
        let filtered = self.qb_where(qb, vec![Value::Hash(Rc::new(RefCell::new(pairs)))], span)?;
        let Value::QueryBuilder(filtered) = filtered else {
            return Err(RuntimeError::type_error("find_by: not a query", span));
        };
        let found = execute_query_builder_first(
            &filtered.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>(),
        );
        found
            .and_then(|found| found.force_checked())
            .map_err(|message| RuntimeError::General { message, span })
    }

    /// `owner.comments.create({...})` — create a child through the relation
    /// accessor: the association seed (FK, plus the polymorphic type pair on
    /// `as:` relations) is stamped over the given attributes, then the child
    /// persists through the regular save path (validations, callbacks,
    /// counter caches, dirty tracking). Returns the instance — carrying
    /// `_errors` on validation failure, like `Model.create`.
    fn qb_create(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        let (seed, class, class_name) = {
            let qb_ref = qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>();
            if qb_ref.through.is_some() {
                return Err(RuntimeError::General {
                    message: "create() on a through: relation is not supported — create the \
record and push it (`owner.rel << record`) or create the join record directly"
                        .to_string(),
                    span,
                });
            }
            let Some(seed) = qb_ref.assoc_seed.clone() else {
                return Err(RuntimeError::General {
                    message: "create() is only available on a has_many relation accessor of a \
persisted record (e.g. user.posts.create({...})) — use Model.create for plain inserts"
                        .to_string(),
                    span,
                });
            };
            let Some(class) = qb_ref.class.clone() else {
                return Err(RuntimeError::General {
                    message: "create(): the relation's model class is not loaded".to_string(),
                    span,
                });
            };
            let class_name = crate::interpreter::symbol_string(qb_ref.class_name)
                .unwrap_or("unknown")
                .to_string();
            (seed, class, class_name)
        };

        let attrs = match arguments.first() {
            None => None,
            Some(attrs @ Value::Hash(_)) => Some(attrs),
            Some(other) => {
                return Err(RuntimeError::General {
                    message: format!(
                        "{}.create() expects an attribute hash, got {}",
                        class_name,
                        other.type_name()
                    ),
                    span,
                })
            }
        };

        let child = Rc::new(RefCell::new(crate::interpreter::value::Instance::new(
            class,
        )));
        // As `Model.create` takes them: `attr_accessible` applied, each value
        // cast to its attribute's type, no `_key` and no STI `type`.
        if let Some(attrs) = attrs {
            crate::interpreter::builtins::model::core::seed_instance_attributes(&child, attrs)
                .map_err(|message| RuntimeError::General { message, span })?;
        }
        // The association seed wins over caller-supplied values.
        for (field, value) in &seed {
            child
                .borrow_mut()
                .set(field.clone(), Value::String(value.as_str().into()));
        }

        let child_value = Value::Instance(child);
        let result = self.save_model_instance(&child_value, span)?;
        // Match Model.create's contract: `_errors` is null on success (the
        // save path stamps an empty array) and an error array on failure.
        if matches!(result, Value::Bool(true)) {
            if let Value::Instance(inst) = &child_value {
                inst.borrow_mut().set("_errors", Value::Null);
            }
        }
        Ok(child_value)
    }

    fn qb_where(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        // Two shapes (mirrors `Model.where`):
        //   1. Hash form (safe):     where({field: value, ...})
        //   2. String form (raw):    where("doc.foo == @foo", {foo: ...})
        // Plus the legacy 1-arg string form (no binds), which still works.
        if arguments.is_empty() || arguments.len() > 2 {
            return Err(RuntimeError::type_error(
                "where() expects 1 or 2 arguments: a Hash filter, or a string filter (with optional bind-vars hash)",
                span,
            ));
        }
        let (filter, bind_vars, new_pred): (
            String,
            std::collections::HashMap<String, serde_json::Value>,
            Option<crate::db::hash_filter::HashFilter>,
        ) = match &arguments[0] {
            Value::Hash(hash) => {
                if arguments.len() != 1 {
                    return Err(RuntimeError::type_error(
                            "where(Hash) takes a single argument; the bind-vars hash is only valid with the string filter form",
                            span,
                        ));
                }
                // Render in a bind namespace the builder is not already using:
                // merging two `.where` hashes that touch the same field used to
                // overwrite the first one's bound value with the second's.
                let already_bound = {
                    let existing =
                        qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>();
                    let names: std::collections::HashSet<String> =
                        existing.bind_vars.keys().cloned().collect();
                    names
                };
                let class_name = crate::interpreter::symbol::symbol_string(
                    qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
                        .class_name,
                )
                .unwrap_or_default();
                crate::interpreter::builtins::model::refuse_ordered_decimal(
                    class_name,
                    &Value::Hash(hash.clone()),
                    "where",
                )
                .map_err(|e| RuntimeError::General { message: e, span })?;
                let (pred, filter, binds) =
                    crate::interpreter::builtins::model::parse_hash_filter_avoiding(
                        hash,
                        "where",
                        &|name: &str| already_bound.contains(name),
                    )
                    .map_err(|e| RuntimeError::General { message: e, span })?;
                (
                    filter,
                    binds,
                    if pred.is_empty() { None } else { Some(pred) },
                )
            }
            Value::String(s) => {
                let filter = s.clone();
                let binds = match arguments.get(1) {
                    Some(Value::Hash(hash)) => {
                        let mut map = std::collections::HashMap::new();
                        for (k, v) in hash.borrow().iter() {
                            if let crate::interpreter::value::HashKey::String(key) = k {
                                let json_val =
                                        crate::interpreter::builtins::model::ensure_string_form_bind_value(
                                            v, key, "where",
                                        )
                                        .map_err(|e| RuntimeError::General {
                                            message: e,
                                            span,
                                        })?;
                                map.insert(key.to_string(), json_val);
                            }
                        }
                        map
                    }
                    Some(_) => {
                        return Err(RuntimeError::type_error(
                            "where() expects hash for bind variables",
                            span,
                        ))
                    }
                    None => std::collections::HashMap::new(),
                };
                // `None` for the IR: the string form contributes nothing
                // structured, and `raw` below records that it ran so the SQL
                // compiler can refuse the mixed shape rather than drop it.
                (filter.to_string(), binds, None)
            }
            _ => {
                return Err(RuntimeError::type_error(
                    "where() expects a Hash filter or a string filter expression",
                    span,
                ))
            }
        };

        // `where({})` (or an empty string filter) is a no-op — return the
        // builder unchanged rather than combining in an empty clause, which
        // would produce invalid AQL like `(...) AND ()`.
        if filter.trim().is_empty() {
            return Ok(Value::QueryBuilder(qb));
        }

        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        // A string `.where` is raw SDBQL, not the echo of a hash filter. Record
        // it so `list_query_from_parts` can tell the two apart — it drops the
        // echo when a hash filter is present, which silently discarded a
        // chained string predicate.
        if new_pred.is_none() {
            new_qb.has_raw_where = true;
        }
        // A new condition, perhaps new binds: the tenant check runs again.
        new_qb.tenant_verified.set(false);
        if let Some(existing_filter) = &new_qb.filter {
            new_qb.filter = Some(format!("({}) AND ({})", existing_filter, filter));
        } else {
            new_qb.filter = Some(filter);
        }
        for (k, v) in bind_vars {
            // The bind map of a string filter is the app's — sometimes the
            // request's own hash. It never replaces a bind the framework
            // set (the owner of a `through:` relation, a traversal's start).
            if new_pred.is_none() {
                crate::interpreter::builtins::model::core::reject_reserved_bind_name(&k, "where")
                    .map_err(|message| RuntimeError::General { message, span })?;
            }
            new_qb.merge_filter_bind(k, v, span)?;
        }
        if let Some(pred) = new_pred {
            new_qb.hash_filter = Some(match new_qb.hash_filter.take() {
                Some(existing) => crate::db::hash_filter::HashFilter::And(vec![existing, pred]),
                None => pred,
            });
        }
        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }

    /// `.order(field, direction?)` or `.order({field: direction, …})`: add
    /// sort criteria after the ones the query already has. `.reorder(…)`
    /// (`replace`) drops those first; with no argument it only drops them.
    fn qb_order(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
        replace: bool,
    ) -> RuntimeResult<Value> {
        let method = if replace { "reorder" } else { "order" };
        let criteria = if replace && arguments.is_empty() {
            Vec::new()
        } else {
            let criteria =
                crate::interpreter::builtins::model::order_criteria_from_args(&arguments, method)
                    .map_err(|e| RuntimeError::type_error(e, span))?;
            let class_name = crate::interpreter::symbol::symbol_string(
                qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
                    .class_name,
            )
            .unwrap_or_default()
            .to_string();
            crate::interpreter::builtins::model::translated::expand_translated_order(
                &class_name,
                criteria,
            )
        };
        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        if replace {
            new_qb.clear_order();
        }
        for (field, direction) in criteria {
            new_qb.set_order(field, direction);
        }
        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }

    fn qb_limit(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let limit = match &arguments[0] {
            Value::Int(n) if *n >= 0 => *n as usize,
            _ => {
                return Err(RuntimeError::type_error(
                    "limit() expects positive integer",
                    span,
                ))
            }
        };

        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        new_qb.set_limit(limit);
        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }

    /// `.timeout(secs)` — raise (or lower) the request timeout for this one
    /// query, overriding the internal DB client's 10s default. Chainable and
    /// position-independent like `.limit`; the value travels with the builder
    /// and is applied when a terminal method actually issues the request.
    fn qb_timeout(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        // Same contract as the Http class's `{"timeout": n}` option: seconds,
        // Int or Float, and a non-positive or non-finite value is a hard error
        // so a typo fails loudly instead of silently keeping the 10s default.
        let secs = match &arguments[0] {
            Value::Int(n) => *n as f64,
            Value::Float(f) => *f,
            other => {
                return Err(RuntimeError::type_error(
                    format!(
                        "timeout() expects a number of seconds, got {}",
                        other.type_name()
                    ),
                    span,
                ))
            }
        };
        if !secs.is_finite() || secs <= 0.0 {
            return Err(RuntimeError::type_error(
                format!(
                    "timeout() expects a positive number of seconds, got {}",
                    secs
                ),
                span,
            ));
        }

        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        new_qb.set_timeout(secs);
        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }

    fn qb_offset(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let offset = match &arguments[0] {
            Value::Int(n) if *n >= 0 => *n as usize,
            _ => {
                return Err(RuntimeError::type_error(
                    "offset() expects positive integer",
                    span,
                ))
            }
        };

        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        new_qb.set_offset(offset);
        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }

    fn qb_includes(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.is_empty() {
            return Err(RuntimeError::type_error(
                "includes() requires at least one relation name",
                span,
            ));
        }

        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        let class_name = crate::interpreter::symbol_string(new_qb.class_name)
            .unwrap_or("unknown")
            .to_string();

        if arguments.len() == 1 && matches!(&arguments[0], Value::Hash(_)) {
            // Pattern B: hash arg → { "posts": ["title", "body"] }
            if let Value::Hash(hash) = &arguments[0] {
                for (k, v) in hash.borrow().iter() {
                    let rel_name = match k {
                        crate::interpreter::value::HashKey::String(s) => s.clone(),
                        _ => continue,
                    };
                    let rel =
                        crate::interpreter::builtins::model::get_relation(&class_name, &rel_name)
                            .ok_or_else(|| RuntimeError::General {
                            message: format!(
                                "No relation '{}' defined on {}",
                                rel_name, class_name
                            ),
                            span,
                        })?;
                    crate::interpreter::builtins::model::relations::reject_through_relation(
                        "includes", &rel,
                    )
                    .map_err(|message| RuntimeError::General { message, span })?;
                    crate::interpreter::builtins::model::relations::reject_polymorphic_relation(
                        "includes", &rel,
                    )
                    .map_err(|message| RuntimeError::General { message, span })?;
                    let fields = match v {
                        Value::Array(arr) => {
                            let field_names: Vec<String> = arr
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
                            if field_names.is_empty() {
                                None
                            } else {
                                Some(field_names)
                            }
                        }
                        _ => None,
                    };
                    new_qb.add_include(
                        rel_name.to_string(),
                        rel,
                        None,
                        std::collections::HashMap::new(),
                        fields,
                    );
                }
            }
        } else if arguments.len() >= 2 && matches!(arguments.last(), Some(Value::Hash(_))) {
            // Pattern C: positional filtered include
            let rel_name = match &arguments[0] {
                Value::String(s) => s.clone(),
                _ => {
                    return Err(RuntimeError::type_error(
                        "includes() expects string relation name as first argument",
                        span,
                    ))
                }
            };
            let rel = crate::interpreter::builtins::model::get_relation(&class_name, &rel_name)
                .ok_or_else(|| RuntimeError::General {
                    message: format!("No relation '{}' defined on {}", rel_name, class_name),
                    span,
                })?;
            crate::interpreter::builtins::model::relations::reject_through_relation(
                "includes", &rel,
            )
            .map_err(|message| RuntimeError::General { message, span })?;
            crate::interpreter::builtins::model::relations::reject_polymorphic_relation(
                "includes", &rel,
            )
            .map_err(|message| RuntimeError::General { message, span })?;

            let filter = if arguments.len() >= 3 {
                match &arguments[1] {
                    Value::String(s) => Some(s.to_string()),
                    _ => None,
                }
            } else {
                None
            };

            if let Some(options) = arguments.last() {
                crate::interpreter::builtins::model::refuse_ordered_decimal(
                    &rel.class_name,
                    options,
                    "includes",
                )
                .map_err(|message| RuntimeError::General { message, span })?;
            }
            let options_hash = match arguments.last() {
                Some(Value::Hash(h)) => h.borrow(),
                _ => unreachable!(),
            };

            let options = crate::interpreter::builtins::model::core::parse_include_options(
                filter,
                &options_hash,
                crate::interpreter::builtins::model::core::free_filter_slot(
                    &new_qb.bind_vars,
                    new_qb.includes.len(),
                    true,
                ),
            )
            .map_err(|e| RuntimeError::General { message: e, span })?;
            drop(options_hash);
            for (key, value) in &options.bind_vars {
                crate::interpreter::builtins::model::core::check_filter_bind(
                    &new_qb.bind_vars,
                    key,
                    value,
                )
                .map_err(|message| RuntimeError::General { message, span })?;
            }
            let hash_filter = options.hash_filter;
            new_qb.add_include(
                rel_name.to_string(),
                rel,
                options.filter,
                options.bind_vars,
                options.fields,
            );
            if let Some(pred) = hash_filter {
                if let Some(clause) = new_qb
                    .includes
                    .iter_mut()
                    .find(|clause| clause.relation_name == rel_name.as_ref())
                {
                    clause.hash_filter = Some(pred);
                }
            }
        } else {
            // Pattern A: all strings → multi-relation unfiltered
            for arg in &arguments {
                let rel_name = match arg {
                    Value::String(s) => s.clone(),
                    _ => {
                        return Err(RuntimeError::type_error(
                            "includes() expects string relation names",
                            span,
                        ))
                    }
                };
                let rel = crate::interpreter::builtins::model::get_relation(&class_name, &rel_name)
                    .ok_or_else(|| RuntimeError::General {
                        message: format!("No relation '{}' defined on {}", rel_name, class_name),
                        span,
                    })?;
                crate::interpreter::builtins::model::relations::reject_through_relation(
                    "includes", &rel,
                )
                .map_err(|message| RuntimeError::General { message, span })?;
                crate::interpreter::builtins::model::relations::reject_polymorphic_relation(
                    "includes", &rel,
                )
                .map_err(|message| RuntimeError::General { message, span })?;
                new_qb.add_include(
                    rel_name.to_string(),
                    rel,
                    None,
                    std::collections::HashMap::new(),
                    None,
                );
            }
        }

        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }

    fn qb_includes_count(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.is_empty() {
            return Err(RuntimeError::type_error(
                "includes_count() requires at least one relation name",
                span,
            ));
        }

        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        let class_name = crate::interpreter::symbol_string(new_qb.class_name)
            .unwrap_or("unknown")
            .to_string();

        for arg in &arguments {
            let rel_name = match arg {
                Value::String(s) => s.clone(),
                _ => {
                    return Err(RuntimeError::type_error(
                        "includes_count() expects string relation names",
                        span,
                    ))
                }
            };
            let rel = crate::interpreter::builtins::model::get_relation(&class_name, &rel_name)
                .ok_or_else(|| RuntimeError::General {
                    message: format!("No relation '{}' defined on {}", rel_name, class_name),
                    span,
                })?;
            new_qb
                .add_include_count(rel_name.to_string(), rel)
                .map_err(|e| RuntimeError::General { message: e, span })?;
        }

        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }

    fn qb_select(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.is_empty() {
            return Err(RuntimeError::type_error(
                "select() requires at least one field name",
                span,
            ));
        }

        let mut fields = Vec::new();
        for arg in &arguments {
            match arg {
                Value::String(s) => {
                    crate::interpreter::builtins::model::validate_field_name(s, "select")
                        .map_err(|e| RuntimeError::type_error(e, span))?;
                    fields.push(s.to_string());
                }
                _ => {
                    return Err(RuntimeError::type_error(
                        "select() expects string field names",
                        span,
                    ))
                }
            }
        }

        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        new_qb.set_select(fields);
        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }

    fn qb_join(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.is_empty() || arguments.len() > 3 {
            return Err(RuntimeError::type_error(
                "join() expects 1-3 arguments: relation name, optional filter, optional bind vars",
                span,
            ));
        }

        let rel_name = match &arguments[0] {
            Value::String(s) => s.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "join() expects string relation name",
                    span,
                ))
            }
        };

        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        let class_name = crate::interpreter::symbol_string(new_qb.class_name)
            .unwrap_or("unknown")
            .to_string();

        let rel = crate::interpreter::builtins::model::get_relation(&class_name, &rel_name)
            .ok_or_else(|| RuntimeError::General {
                message: format!("No relation '{}' defined on {}", rel_name, class_name),
                span,
            })?;
        crate::interpreter::builtins::model::relations::reject_through_relation("join", &rel)
            .map_err(|message| RuntimeError::General { message, span })?;
        crate::interpreter::builtins::model::relations::reject_polymorphic_relation("join", &rel)
            .map_err(|message| RuntimeError::General { message, span })?;

        if let Some(filter) = arguments.get(1) {
            crate::interpreter::builtins::model::refuse_ordered_decimal(
                &rel.class_name,
                filter,
                "join",
            )
            .map_err(|message| RuntimeError::General { message, span })?;
        }
        let (filter, bind_vars, hash_filter) =
            crate::interpreter::builtins::model::parse_join_filter_args(
                arguments.get(1),
                arguments.get(2),
                crate::interpreter::builtins::model::core::free_filter_slot(
                    &new_qb.bind_vars,
                    new_qb.joins.len(),
                    false,
                ),
            )
            .map_err(|e| RuntimeError::General { message: e, span })?;

        for (key, value) in &bind_vars {
            crate::interpreter::builtins::model::core::check_filter_bind(
                &new_qb.bind_vars,
                key,
                value,
            )
            .map_err(|message| RuntimeError::General { message, span })?;
        }
        new_qb.add_join(rel_name.to_string(), rel, filter, bind_vars);
        if let Some(pred) = hash_filter {
            if let Some(clause) = new_qb
                .joins
                .iter_mut()
                .find(|clause| clause.relation_name == rel_name.as_ref())
            {
                clause.hash_filter = Some(pred);
            }
        }
        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }

    /// `.find_each(fn(record) { ... })` / `.in_batches(fn(batch) { ... })` --
    /// walk the whole result set holding only one batch in memory.
    ///
    /// Paging is *keyset*, not `LIMIT offset, n`: each batch filters
    /// `doc._key > <last key seen>` and sorts by `_key` ascending. Offset paging
    /// degrades as the offset grows (the server still walks the skipped rows)
    /// and, worse, skips or repeats rows when the collection is written to
    /// while the scan runs -- which is exactly what a long data-correction job
    /// does to the collection it is correcting.
    ///
    /// `find_each` hands `call` one record at a time, the others the whole
    /// batch array. `call` runs the block on the engine that asked.
    pub(crate) fn batch_iterate(
        qb: &soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
        method_name: &str,
        call: &mut dyn FnMut(&Value, Value) -> RuntimeResult<()>,
    ) -> RuntimeResult<Value> {
        let per_batch = method_name != "find_each";
        if arguments.is_empty() || arguments.len() > 2 {
            return Err(RuntimeError::General {
                message: format!(
                    "{}() expects a block and an optional options hash: \
                     {}(fn(x) {{ ... }}, {{ \"batch_size\": 1000 }})",
                    method_name, method_name
                ),
                span,
            });
        }
        let block = arguments[0].clone();
        if !matches!(
            block,
            Value::Function(_) | Value::NativeFunction(_) | Value::VmClosure(_)
        ) {
            return Err(RuntimeError::type_error(
                format!("{}() expects a function as its first argument", method_name),
                span,
            ));
        }
        let batch_size = Self::batch_size_option(arguments.get(1), method_name, span)?;

        Self::reject_unbatchable(
            &qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>(),
            method_name,
            span,
        )?;

        // A relation accessor on an unpersisted owner matches nothing by
        // construction; answer without a round-trip, like `count`/`exists?`.
        if qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .never_matches
        {
            return Ok(Value::Null);
        }

        let mut after: Option<serde_json::Value> = None;
        loop {
            let mut batch_qb = qb
                .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
                .clone();
            batch_qb.set_order("_key".to_string(), "asc".to_string());
            batch_qb.set_limit(batch_size);
            batch_qb.offset_val = None;
            if let Some(cursor) = after.take() {
                batch_qb.set_keyset_after(cursor);
            }

            let rows = match execute_query_builder(&batch_qb)
                .map_err(|message| RuntimeError::General { message, span })?
            {
                Value::Array(rows) => rows,
                other => {
                    return Err(RuntimeError::type_error(
                        format!(
                            "{}() expected rows but the query returned {}",
                            method_name,
                            other.type_name()
                        ),
                        span,
                    ))
                }
            };

            // Move the rows out: the array was built for this batch and nothing
            // else holds it, so cloning every record would be pure waste.
            let records = std::mem::take(&mut *rows.borrow_mut());
            if records.is_empty() {
                return Ok(Value::Null);
            }
            // Read the cursor before the callback runs: the block is free to
            // delete or rewrite the record it was handed.
            let last = Self::batch_cursor_key(
                records.last().expect("batch checked non-empty"),
                method_name,
                span,
            )?;
            let exhausted = records.len() < batch_size;

            if per_batch {
                let batch = Value::Array(Rc::new(RefCell::new(records)));
                call(&block, batch)?;
            } else {
                for record in records {
                    call(&block, record)?;
                }
            }

            if exhausted {
                return Ok(Value::Null);
            }
            after = Some(last);
        }
    }

    /// Read `{ "batch_size": n }` from the optional second argument.
    fn batch_size_option(
        options: Option<&Value>,
        method_name: &str,
        span: Span,
    ) -> RuntimeResult<usize> {
        let Some(options) = options else {
            return Ok(DEFAULT_BATCH_SIZE);
        };
        let Value::Hash(pairs) = options else {
            return Err(RuntimeError::type_error(
                format!(
                    "{}() expects an options hash as its second argument, e.g. \
                     {{ \"batch_size\": 500 }}",
                    method_name
                ),
                span,
            ));
        };
        crate::interpreter::call_shape::Options::parse("batch_size")
            .check(method_name, &pairs.borrow())
            .map_err(|e| RuntimeError::type_error(e, span))?;
        let found = pairs
            .borrow()
            .get(&crate::interpreter::value::HashKey::String(
                "batch_size".into(),
            ))
            .cloned();
        match found {
            None => Ok(DEFAULT_BATCH_SIZE),
            Some(Value::Int(n)) if n >= 1 && (n as usize) <= MAX_BATCH_SIZE => Ok(n as usize),
            Some(_) => Err(RuntimeError::General {
                message: format!(
                    "{}(): batch_size must be an integer between 1 and {}",
                    method_name, MAX_BATCH_SIZE
                ),
                span,
            }),
        }
    }

    /// Refuse the builder shapes keyset paging cannot serve.
    ///
    /// Every one of these is refused loudly rather than silently ignored:
    /// these methods exist to drive data-correction and scoring jobs, and a
    /// dropped `.order` or `.limit` there is a wrong run that reports success.
    fn reject_unbatchable(
        qb: &crate::interpreter::builtins::model::QueryBuilder,
        method_name: &str,
        span: Span,
    ) -> RuntimeResult<()> {
        // Deferred reads cannot drive the loop: the next batch's filter needs
        // the last key of this one, so the block would enqueue a placeholder it
        // must immediately force -- paying the round-trip `grouped` avoids,
        // once per batch.
        if crate::interpreter::builtins::model::batch::is_active() {
            return Err(RuntimeError::General {
                message: format!(
                    "{}() cannot run inside grouped(): each batch needs the previous \
                     batch's rows to position the next query, so the reads cannot be \
                     coalesced. Move the iteration outside the grouped block.",
                    method_name
                ),
                span,
            });
        }

        let clause = if qb.order_by.is_some() {
            Some((
                ".order()",
                "batches are ordered by `_key` so the cursor advances",
            ))
        } else if qb.limit_val.is_some() {
            Some((".limit()", "the batch size sets the limit"))
        } else if qb.offset_val.is_some() {
            Some((".offset()", "batches are positioned by key, not by offset"))
        } else if qb.exists_mode {
            Some((".exists", "it returns a boolean, not records"))
        } else if qb.aggregation.is_some() {
            Some(("an aggregate", "it returns a single value, not records"))
        } else if qb.group_by_info.is_some()
            || !qb.group_fields.is_empty()
            || !qb.aggregate_specs.is_empty()
        {
            Some((
                ".group_by()",
                "grouped rows are not records and carry no `_key`",
            ))
        } else if qb.time_bucket_info.is_some() {
            Some((
                ".time_bucket()",
                "bucket rows are not records and carry no `_key`",
            ))
        } else if qb.similar_query.is_some() {
            Some((
                ".similar()",
                "similarity results are ordered by score, which keyset paging would override",
            ))
        } else if qb.pluck_fields.is_some() {
            Some((
                ".pluck()",
                "projected rows carry no `_key` to position the next batch",
            ))
        } else {
            None
        };

        match clause {
            None => Ok(()),
            Some((what, why)) => Err(RuntimeError::General {
                message: format!(
                    "{}() cannot be combined with {}: {}.",
                    method_name, what, why
                ),
                span,
            }),
        }
    }

    /// The cursor for the next batch: the key of the last record in this one.
    ///
    /// SoliDB and document-mode SQL tables both carry `_key`; a column-mode
    /// table names it `id`, so both are accepted and the value keeps its JSON
    /// type (an integer key must not be compared as text).
    fn batch_cursor_key(
        record: &Value,
        method_name: &str,
        span: Span,
    ) -> RuntimeResult<serde_json::Value> {
        let field = |name: &str| -> Option<Value> {
            match record {
                Value::Instance(instance) => instance.borrow().get(name),
                Value::Hash(pairs) => pairs
                    .borrow()
                    .get(&crate::interpreter::value::HashKey::String(name.into()))
                    .cloned(),
                _ => None,
            }
        };
        match field("_key").or_else(|| field("id")) {
            Some(Value::String(key)) => Ok(serde_json::Value::String(key.to_string())),
            Some(Value::Int(key)) => Ok(serde_json::Value::Number(key.into())),
            _ => Err(RuntimeError::General {
                message: format!(
                    "{}(): a record came back with no `_key`, so the next batch cannot \
                     be positioned. A `.select()` that drops `_key` is the usual cause.",
                    method_name
                ),
                span,
            }),
        }
    }

    fn qb_all(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        let qb_ref = qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>();
        let answer = if qb_ref.exists_mode {
            execute_query_builder_exists(&qb_ref)
        } else if let Some((ref func, ref field)) = qb_ref.aggregation {
            execute_query_builder_aggregate(&qb_ref, func.clone(), field)
        } else if !qb_ref.group_fields.is_empty() || !qb_ref.aggregate_specs.is_empty() {
            crate::interpreter::builtins::model::execute_query_builder_grouped(&qb_ref)
        } else if let Some((ref gf, ref func, ref af)) = qb_ref.group_by_info {
            execute_query_builder_group_by(&qb_ref, gf, func.clone(), af)
        } else if qb_ref.time_bucket_info.is_some() {
            crate::interpreter::builtins::model::execute_query_builder_time_bucket(&qb_ref)
        } else {
            execute_query_builder(&qb_ref)
        };
        answer.map_err(|message| RuntimeError::General { message, span })
    }

    fn qb_first(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        // `.first(n)` — the first n rows, as an array. Rails spells it the same
        // way, and without it the only way to say "the three most recent" was
        // `.limit(3).all`, which reads as a different intent.
        //
        // Deliberately a separate path from the no-argument form: `.first`
        // returns a record or null, `.first(n)` returns an array. Collapsing
        // them would make the return type depend on an argument's presence,
        // which no caller can branch on cleanly.
        if let Some(count) = arguments.first() {
            if arguments.len() > 1 {
                return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
            }
            return self.qb_first_n(qb, count, span);
        }
        let qb_ref = qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>();
        let found = if qb_ref.exists_mode {
            execute_query_builder_exists(&qb_ref)
        } else if let Some((ref func, ref field)) = qb_ref.aggregation {
            execute_query_builder_aggregate(&qb_ref, func.clone(), field)
        } else if !qb_ref.group_fields.is_empty() || !qb_ref.aggregate_specs.is_empty() {
            // Grouped mode: .first returns the first group row (the whole
            // result for ungrouped multi-aggregates, which yield one row).
            let rows = crate::interpreter::builtins::model::execute_query_builder_grouped(&qb_ref)
                .map_err(|e| RuntimeError::General { message: e, span })?
                .force_checked()
                .map_err(|e| RuntimeError::General { message: e, span })?;
            if let Value::Array(arr) = &rows {
                let first = arr.borrow().first().cloned();
                return Ok(first.unwrap_or(Value::Null));
            }
            Ok(rows)
        } else if let Some((ref gf, ref func, ref af)) = qb_ref.group_by_info {
            execute_query_builder_group_by(&qb_ref, gf, func.clone(), af)
        } else if qb_ref.time_bucket_info.is_some() {
            crate::interpreter::builtins::model::execute_query_builder_time_bucket(&qb_ref)
        } else {
            execute_query_builder_first(&qb_ref)
        };
        // A read the database failed raises, as `.all` and `.count` do: nil
        // ("no such row") or a string would be a failure taken for an answer.
        found.map_err(|message| RuntimeError::General { message, span })
    }

    /// `.first(n)` — the first `n` rows as an array, i.e. `.limit(n).all`.
    ///
    /// An existing `.limit()` is overridden rather than combined: `.limit(50).first(3)`
    /// means three, the same way `.limit(10).limit(3)` means three.
    fn qb_first_n(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        count: &Value,
        span: Span,
    ) -> RuntimeResult<Value> {
        let n = match count {
            // `*n as usize` on a negative would wrap to a full-collection scan.
            Value::Int(n) if *n < 0 => {
                return Err(RuntimeError::General {
                    message: format!("first() expects a non-negative count, got {n}"),
                    span,
                })
            }
            Value::Int(n) => crate::interpreter::limits::clamp_page_size(*n as usize),
            other => {
                return Err(RuntimeError::type_error(
                    format!(
                        "first() expects an integer count, got {}",
                        other.type_name()
                    ),
                    span,
                ))
            }
        };

        // Modes where "the first n rows" has no meaning: an aggregate is one
        // value, an existence check is a boolean. Say so rather than silently
        // ignoring the argument.
        {
            let qb_ref = qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>();
            if qb_ref.exists_mode || qb_ref.aggregation.is_some() {
                return Err(RuntimeError::General {
                    message: "first(n) is not available on an aggregate or exists query — \
                              it returns a single value, not rows"
                        .to_string(),
                    span,
                });
            }
        }

        if n == 0 {
            return Ok(Value::Array(Rc::new(RefCell::new(Vec::new()))));
        }

        // Clone so the caller's builder keeps whatever limit it had; then reuse
        // the `.all` path wholesale, which already handles grouped, group_by
        // and time-bucket modes plus the multi-database connection routing.
        let limited = {
            let mut cloned = qb
                .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
                .clone();
            cloned.set_limit(n);
            Rc::new(RefCell::new(cloned))
        };
        self.qb_all(soli_core::opaque::OpaqueCell(limited), Vec::new(), span)
    }

    fn qb_count(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        execute_query_builder_count(
            &qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>(),
        )
        .map_err(|message| RuntimeError::General { message, span })
    }

    fn qb_paginate(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() > 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let params = match arguments.first() {
            Some(Value::Hash(h)) => h.borrow().clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "paginate() expects a Hash argument",
                    span,
                ))
            }
        };

        use crate::interpreter::builtins::model::core::page_param;
        use crate::interpreter::value::HashKey;
        let page = page_param(params.get(&HashKey::String("page".into()))).unwrap_or(1);
        // Clamped: `per` is a request parameter, and an unbounded page size
        // loads the whole collection.
        let per = page_param(params.get(&HashKey::String("per".into())))
            .map_or(25, crate::interpreter::limits::clamp_page_size);

        // Forced: inside `grouped` the count comes back deferred, and the
        // page arithmetic needs the number.
        let total_val = crate::interpreter::builtins::model::execute_query_builder_count(
            &qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>(),
        )
        .and_then(|total| total.force_checked())
        .map_err(|message| RuntimeError::General { message, span })?;
        let total = match total_val {
            Value::Int(n) => n as usize,
            _ => 0,
        };

        let total_pages = if total == 0 { 1 } else { total.div_ceil(per) };
        let page = if page > total_pages {
            total_pages
        } else {
            page
        };
        let offset = (page - 1) * per;

        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        new_qb.set_offset(offset);
        new_qb.set_limit(per);

        let records = crate::interpreter::builtins::model::execute_query_builder(&new_qb)
            .map_err(|message| RuntimeError::General { message, span })?;

        let mut pagination = crate::interpreter::value::HashPairs::default();
        pagination.insert(HashKey::String("page".into()), Value::Int(page as i64));
        pagination.insert(HashKey::String("per".into()), Value::Int(per as i64));
        pagination.insert(HashKey::String("total".into()), Value::Int(total as i64));
        pagination.insert(
            HashKey::String("total_pages".into()),
            Value::Int(total_pages as i64),
        );

        let mut result = crate::interpreter::value::HashPairs::default();
        result.insert(HashKey::String("records".into()), records);
        result.insert(
            HashKey::String("pagination".into()),
            Value::Hash(Rc::new(RefCell::new(pagination))),
        );

        Ok(Value::Hash(Rc::new(RefCell::new(result))))
    }

    fn qb_exists(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        // Sets exists mode on QB — use .first to execute, .to_query to inspect
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        new_qb.exists_mode = true;
        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }

    fn qb_delete_all(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        if qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .through
            .is_some()
        {
            return Err(RuntimeError::General {
                message: "delete_all on a through: relation is not supported — it would remove \
target rows, not join rows; delete the through relation's records instead"
                    .to_string(),
                span,
            });
        }
        execute_query_builder_delete_all(
            &qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>(),
        )
        .map_err(|message| RuntimeError::General { message, span })
    }

    fn qb_update_all(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        if qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .through
            .is_some()
        {
            return Err(RuntimeError::General {
                message: "update_all on a through: relation is not supported — update the \
through relation's records instead"
                    .to_string(),
                span,
            });
        }
        {
            let qb_ref = qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>();
            let class_name = crate::interpreter::symbol_string(qb_ref.class_name)
                .unwrap_or_default()
                .to_string();
            if crate::interpreter::builtins::model::is_timeseries_model(&class_name) {
                return Err(RuntimeError::General {
                    message: crate::interpreter::builtins::model::timeseries_insert_only_error(
                        &class_name,
                        "update_all",
                    ),
                    span,
                });
            }
        }
        let update_data = match &arguments[0] {
            hash @ Value::Hash(_) => {
                let class_name = crate::interpreter::symbol_string(
                    qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
                        .class_name,
                )
                .unwrap_or_default()
                .to_string();
                let hash = crate::interpreter::builtins::model::attributes::cast_attributes(
                    &class_name,
                    hash.clone(),
                );
                let mut data = crate::interpreter::value::value_to_json(&hash)
                    .map_err(|e| RuntimeError::type_error(e, span))?;
                // A patch never rewrites a row's key, an edge's endpoints or
                // an STI `type`, on any number of rows at once.
                crate::interpreter::builtins::model::core::strip_reserved_document_keys(
                    &mut data,
                    &class_name,
                );
                data
            }
            other => {
                return Err(RuntimeError::type_error(
                    format!("update_all() expects a hash, got {}", other.type_name()),
                    span,
                ))
            }
        };
        execute_query_builder_update_all(
            &qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>(),
            update_data,
        )
        .map_err(|message| RuntimeError::General { message, span })
    }

    fn qb_pluck(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        // pluck accepts one or more field names: pluck("name") or pluck("name", "email")
        if arguments.is_empty() {
            return Err(RuntimeError::new(
                "pluck() requires at least one field name",
                span,
            ));
        }
        let mut fields = Vec::new();
        for arg in &arguments {
            match arg {
                Value::String(s) => {
                    crate::interpreter::builtins::model::validate_field_name(s, "pluck")
                        .map_err(|e| RuntimeError::type_error(e, span))?;
                    fields.push(s.to_string());
                }
                _other => {
                    return Err(RuntimeError::type_error(
                        "pluck() expects string field names",
                        span,
                    ))
                }
            }
        }
        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        new_qb.set_pluck(fields);
        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }

    fn qb_aggregate(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
        func: AggregationFunc,
    ) -> RuntimeResult<Value> {
        // sum("field"), avg("field"), min("field"), max("field")
        // Sets aggregation mode on QB — use .first to execute, .to_query to inspect
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let field = match &arguments[0] {
            Value::String(s) => s.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "aggregate function expects string field name",
                    span,
                ))
            }
        };
        crate::interpreter::builtins::model::validate_field_name(&field, "aggregate")
            .map_err(|e| RuntimeError::type_error(e, span))?;
        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        new_qb.aggregation = Some((func, field.to_string()));
        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }

    fn qb_group_by(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() > 3 {
            return Err(RuntimeError::wrong_arity(3, arguments.len(), span));
        }
        // 1-arg form: group_by("country") or group_by(["country", "plan"]) —
        // sets multi-key grouping; combine with .aggregate({...})/.having().
        // Without aggregates, an implicit per-group count applies.
        if arguments.len() == 1 {
            let fields: Vec<String> = match &arguments[0] {
                Value::String(s) => vec![s.to_string()],
                Value::Array(arr) => {
                    let arr = arr.borrow();
                    let mut out = Vec::with_capacity(arr.len());
                    for v in arr.iter() {
                        match v {
                            Value::String(s) => out.push(s.to_string()),
                            other => {
                                return Err(RuntimeError::type_error(
                                    format!(
                                        "group_by() expects string field names, got {} in array",
                                        other.type_name()
                                    ),
                                    span,
                                ))
                            }
                        }
                    }
                    out
                }
                other => {
                    return Err(RuntimeError::type_error(
                        format!(
                            "group_by() expects a field name or array of field names, got {}",
                            other.type_name()
                        ),
                        span,
                    ))
                }
            };
            if fields.is_empty() {
                return Err(RuntimeError::new(
                    "group_by() requires at least one field",
                    span,
                ));
            }
            for f in &fields {
                crate::interpreter::builtins::model::validate_field_name(f, "group_by")
                    .map_err(|e| RuntimeError::type_error(e, span))?;
            }
            let mut new_qb = qb
                .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
                .clone();
            if new_qb.group_by_info.is_some() || new_qb.time_bucket_info.is_some() {
                return Err(RuntimeError::new(
                    "group_by() cannot be combined with the legacy 3-arg group_by or \
                     time_bucket",
                    span,
                ));
            }
            new_qb.group_fields = fields;
            return Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
                new_qb,
            )));
        }

        // Legacy 3-arg form: group_by("field", "sum", "amount") — unchanged,
        // returns [{group, result}] rows.
        if arguments.len() < 3 {
            return Err(RuntimeError::type_error(
                "group_by() expects a field (or array of fields), or the legacy \
                 (field, func, agg_field) form",
                span,
            ));
        }
        let group_field = match &arguments[0] {
            Value::String(s) => s.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "group_by() expects string group field name",
                    span,
                ))
            }
        };
        crate::interpreter::builtins::model::validate_field_name(&group_field, "group_by")
            .map_err(|e| RuntimeError::type_error(e, span))?;
        let func_name = match &arguments[1] {
            Value::String(s) => s.clone().to_lowercase(),
            _ => {
                return Err(RuntimeError::type_error(
                    "group_by() expects string function name",
                    span,
                ))
            }
        };
        let agg_field = match &arguments[2] {
            Value::String(s) => s.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "group_by() expects string aggregate field name",
                    span,
                ))
            }
        };
        crate::interpreter::builtins::model::validate_field_name(&agg_field, "group_by")
            .map_err(|e| RuntimeError::type_error(e, span))?;
        let func = match func_name.as_str() {
            "sum" => AggregationFunc::Sum,
            "avg" => AggregationFunc::Avg,
            "min" => AggregationFunc::Min,
            "max" => AggregationFunc::Max,
            _ => {
                return Err(RuntimeError::new(
                    "group_by() function must be one of: sum, avg, min, max",
                    span,
                ))
            }
        };
        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        new_qb.group_by_info = Some((group_field.to_string(), func, agg_field.to_string()));
        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }

    /// aggregate({alias: [func, field], ...}) — multi-aggregate spec for the
    /// grouped mode (with or without group_by). Repeated calls extend the
    /// spec list.
    fn qb_aggregate_spec(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let specs = crate::interpreter::builtins::model::parse_aggregate_spec_hash(&arguments[0])
            .map_err(|e| RuntimeError::General { message: e, span })?;
        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        if new_qb.group_by_info.is_some() || new_qb.time_bucket_info.is_some() {
            return Err(RuntimeError::new(
                "aggregate() cannot be combined with the legacy 3-arg group_by or time_bucket",
                span,
            ));
        }
        new_qb.aggregate_specs.extend(specs);
        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }

    /// having("total > @min", {min: ...}) — post-COLLECT filter over bare
    /// group/aggregate aliases. String is developer-trusted like string-form
    /// where(); binds merge into the query's bind vars.
    fn qb_having(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.is_empty() || arguments.len() > 2 {
            return Err(RuntimeError::type_error(
                "having() expects a filter string and an optional bind-vars hash",
                span,
            ));
        }
        let filter = match &arguments[0] {
            Value::String(s) => s.to_string(),
            other => {
                return Err(RuntimeError::type_error(
                    format!(
                        "having() expects a filter string, got {}",
                        other.type_name()
                    ),
                    span,
                ))
            }
        };
        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        if new_qb.group_fields.is_empty() && new_qb.aggregate_specs.is_empty() {
            return Err(RuntimeError::new(
                "having() requires group_by()/aggregate() earlier in the chain",
                span,
            ));
        }
        if let Some(Value::Hash(hash)) = arguments.get(1) {
            for (k, v) in hash.borrow().iter() {
                if let crate::interpreter::value::HashKey::String(key) = k {
                    let json_val =
                        crate::interpreter::builtins::model::ensure_string_form_bind_value(
                            v, key, "having",
                        )
                        .map_err(|e| RuntimeError::General { message: e, span })?;
                    new_qb.merge_filter_bind(key.to_string(), json_val, span)?;
                }
            }
        } else if let Some(other) = arguments.get(1) {
            return Err(RuntimeError::type_error(
                format!(
                    "having() bind vars must be a hash, got {}",
                    other.type_name()
                ),
                span,
            ));
        }
        new_qb.having = Some(filter);
        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }

    /// time_bucket(interval, aggregates) — timeseries bucketed aggregation.
    /// `interval` is "<n><s|m|h|d>"; `aggregates` maps alias → field for
    /// sum/avg/min/max keys, plus `count: true`. Keyword style works too:
    /// `.time_bucket("1h", avg: "value")` (named args collapse to a hash).
    fn qb_time_bucket(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.is_empty() || arguments.len() > 2 {
            return Err(RuntimeError::type_error(
                "time_bucket(interval, {aggregates}) expects an interval string and an \
                 aggregates hash, e.g. time_bucket(\"1h\", { \"avg\": \"value\" })",
                span,
            ));
        }

        {
            let qb_ref = qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>();
            if qb_ref.traversal.is_some()
                || qb_ref.group_by_info.is_some()
                || qb_ref.aggregation.is_some()
            {
                return Err(RuntimeError::General {
                    message: "time_bucket() cannot be combined with traverse()/group_by()/\
                              aggregations"
                        .to_string(),
                    span,
                });
            }
        }

        let class_name = {
            let qb_ref = qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>();
            crate::interpreter::symbol_string(qb_ref.class_name)
                .unwrap_or_default()
                .to_string()
        };
        let spec = crate::interpreter::builtins::model::query::parse_time_bucket_args(
            &arguments[0],
            arguments.get(1),
            &class_name,
        )
        .map_err(|e| RuntimeError::General { message: e, span })?;

        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        new_qb.time_bucket_info = Some(spec);
        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }

    fn qb_to_query(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        let qb_ref = qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>();

        // Handle special modes
        let (query, bind_vars) = if qb_ref.exists_mode {
            qb_ref.build_exists_query()
        } else if let Some((ref func, ref field)) = qb_ref.aggregation {
            crate::interpreter::builtins::model::build_aggregation_query(
                &qb_ref,
                func.clone(),
                field,
            )
        } else if !qb_ref.group_fields.is_empty() || !qb_ref.aggregate_specs.is_empty() {
            qb_ref
                .build_grouped_query()
                .map_err(|e| RuntimeError::General { message: e, span })?
        } else if let Some((ref group_field, ref func, ref agg_field)) = qb_ref.group_by_info {
            qb_ref.build_group_by_query(group_field, func.clone(), agg_field)
        } else if qb_ref.time_bucket_info.is_some() {
            qb_ref.build_time_bucket_query()
        } else {
            qb_ref.build_query()
        };

        if bind_vars.is_empty() {
            Ok(Value::String(query.into()))
        } else {
            Ok(Value::String(
                format!("{} | bind_vars: {:?}", query, bind_vars).into(),
            ))
        }
    }

    /// similar(query, [field], [k], [options]) — vector similarity. `query`
    /// is a text string (embedded client-side) or a numeric vector literal.
    /// Options: `exact: true` (force client-side exact cosine even with a
    /// declared vector index), `ef_search: n` (ANN search width).
    fn qb_similar(
        &mut self,
        qb: soli_core::opaque::OpaqueCell,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        use crate::interpreter::builtins::model::query::{SimilarInput, SimilarSpec};

        if arguments.is_empty() || arguments.len() > 4 {
            return Err(RuntimeError::wrong_arity(4, arguments.len(), span));
        }
        let input = match &arguments[0] {
            Value::String(s) => SimilarInput::Text(s.to_string()),
            Value::Array(arr) => {
                let vec: Vec<f64> = arr
                    .borrow()
                    .iter()
                    .map(|v| match v {
                        Value::Int(n) => Ok(*n as f64),
                        Value::Float(f) => Ok(*f),
                        other => Err(RuntimeError::type_error(
                            format!(
                                "similar() vector entries must be numbers, got {}",
                                other.type_name()
                            ),
                            span,
                        )),
                    })
                    .collect::<Result<_, _>>()?;
                if vec.is_empty() {
                    return Err(RuntimeError::new("similar() vector is empty", span));
                }
                SimilarInput::Vector(vec)
            }
            other => {
                return Err(RuntimeError::type_error(
                    format!(
                        "similar() expects query text or a numeric vector, got {}",
                        other.type_name()
                    ),
                    span,
                ))
            }
        };
        let field = match arguments.get(1) {
            Some(Value::String(s)) => s.clone(),
            _ => "embedding".into(),
        };
        let top_k = match arguments.get(2) {
            // Same reasoning as `paginate`'s `per`: a nearest-neighbour count
            // taken from a request must not be able to ask for the whole index.
            Some(Value::Int(n)) if *n > 0 => {
                crate::interpreter::limits::clamp_page_size(*n as usize)
            }
            _ => 10,
        };
        let mut exact = false;
        let mut ef_search: Option<usize> = None;
        if let Some(Value::Hash(opts)) = arguments.get(3) {
            for (k, v) in opts.borrow().iter() {
                let key = match k {
                    crate::interpreter::value::HashKey::String(s) => s.to_string(),
                    _ => continue,
                };
                match (key.as_str(), v) {
                    ("exact", Value::Bool(b)) => exact = *b,
                    ("ef_search", Value::Int(n)) if *n > 0 => ef_search = Some(*n as usize),
                    (other, _) => {
                        return Err(RuntimeError::General {
                            message: format!(
                                "similar() unknown/invalid option '{}': expected exact: Bool \
                                 or ef_search: Int",
                                other
                            ),
                            span,
                        })
                    }
                }
            }
        }

        let mut new_qb = qb
            .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
            .clone();
        new_qb.similar_query = Some(SimilarSpec {
            input,
            field: field.to_string(),
            top_k,
            exact,
            ef_search,
        });
        // Similar search results always need a limit (top_k)
        if new_qb.limit_val.is_none() || new_qb.limit_val.unwrap() > top_k {
            new_qb.limit_val = Some(top_k);
        }
        Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(
            new_qb,
        )))
    }
}

/// The builder methods that run the query (rather than refine it): what the
/// `tenant_owned` guard checks before they run.
fn runs_query(method_name: &str) -> bool {
    matches!(
        method_name,
        "all"
            | "first"
            | "count"
            | "paginate"
            | "delete_all"
            | "update_all"
            | "find_each"
            | "in_batches"
            | "find_in_batches"
            | "length"
            | "len"
            | "size"
            | "each"
            | "map"
            | "filter"
            | "reduce"
            | "find"
            | "any?"
            | "all?"
            | "sort"
            | "sort_by"
            | "reverse"
            | "uniq"
            | "compact"
            | "compact_blank"
            | "flatten"
            | "last"
            | "empty?"
            | "includes?"
            | "contains"
            | "contains?"
            | "sample"
            | "shuffle"
            | "take"
            | "drop"
            | "zip"
            | "to_string"
            | "to_json"
            | "to_a"
            | "to_array"
    )
}

impl crate::interpreter::builtins::model::QueryBuilder {
    // All clauses share one SDBQL bind map. Never change an earlier predicate.
    fn merge_filter_bind(
        &mut self,
        key: String,
        value: serde_json::Value,
        span: Span,
    ) -> RuntimeResult<()> {
        crate::interpreter::builtins::model::core::check_filter_bind(&self.bind_vars, &key, &value)
            .map_err(|message| RuntimeError::General { message, span })?;
        self.bind_vars.insert(key, value);
        Ok(())
    }
}
