//! Simplified OOP Model system for SoliLang.
//!
//! Collection name is auto-derived from the class name:
//! - `User` → `"users"`
//! - `BlogPost` → `"blog_posts"`
//!
//! # Query Generation
//!
//! The Model system generates SDBQL (SoliDB Query Language) queries:
//! - `User.all()` → `FOR doc IN users RETURN doc`
//! - `User.where("doc.age >= @age", { "age": 18 })` → `FOR doc IN users FILTER doc.age >= @age RETURN doc`
//! - `User.count()` → `RETURN COLLECTION_COUNT("users")`
//!
//! # CRUD Operations
//!
//! ```soli
//! // Create — returns an instance. On failure the instance is NOT persisted
//! // and carries an `_errors` array; on success `_errors` is null.
//! let user = User.create({ "name": "Alice", "email": "alice@example.com" });
//! if user._errors { /* not persisted — inspect user._errors */ }
//!
//! // Batch create
//! let batch = User.create_many([{ "name": "A" }, { "name": "B" }]);
//! // batch["created"], batch["errors"]
//!
//! // Read
//! let found = User.find("user_id");
//! let by_field = User.find_by("email", "alice@example.com");
//! let first = User.first_by("name", "Alice");  // with ordering
//! let all = User.all();
//! let adults = User.where("doc.age >= @age", { "age": 18 }).all();
//!
//! // Find or create
//! let user = User.find_or_create_by("email", "new@example.com");
//! let user = User.find_or_create_by("email", "new@example.com", { "name": "New" });
//!
//! // Update
//! User.update("user_id", { "name": "Alice Smith" });
//! user.name = "Alice";
//! user.update();  // instance method
//! user.save();  // insert or update based on _key
//!
//! // Upsert (insert or update by id)
//! User.upsert("user_id", { "name": "Alice" });  // update if exists, insert if not
//!
//! // Delete
//! User.delete("user_id");
//! user.delete();  // instance method
//!
//! // Count
//! let total = User.count();
//! let exists = User.where(...).exists();  // boolean
//! ```
//!
//! # Query Builder Chaining
//!
//! ```soli
//! User.where("doc.age >= @age", { "age": 18 })
//!     .where("doc.active == @active", { "active": true })
//!     .order("created_at", "desc")
//!     .limit(10)
//!     .offset(20)
//!     .all();
//!
//! // Pluck - get single field values
//! let names = User.where(...).pluck("name");  // ["Alice", "Bob", ...]
//! let name = User.find_by("id", "123").pluck("name");  // single value
//!
//! // Aggregations
//! let total = User.where(...).sum("balance");
//! let average = User.where(...).avg("score");
//! let min_score = User.where(...).min("score");
//! let max_score = User.where(...).max("score");
//!
//! // Group by aggregation
//! let by_country = User.group_by("country", "sum", "balance");
//! // Returns: [{group: "US", result: 1000}, {group: "FR", result: 500}, ...]
//! ```
//!
//! # Instance Methods
//!
//! ```soli
//! let user = User.find("id");
//!
//! // Field operations
//! user.name = "New Name";
//! user.update();  // persist changes
//! user.save();   // insert (if new) or update (if exists)
//! user.reload(); // refresh from database
//!
//! // Atomic operations
//! user.increment("view_count");     // +1
//! user.increment("view_count", 5);  // +5
//! user.decrement("stock");           // -1
//! user.touch();                      // update _updated_at
//! ```
//!
//! # Validations
//!
//! ```soli
//! class User extends Model {
//!     validates("email", { "presence": true, "uniqueness": true })
//!     validates("name", { "presence": true, "min_length": 2, "max_length": 100 })
//!     validates("age", { "numericality": true, "min": 0, "max": 150 })
//!     validates("website", { "format": "^https?://" })
//! }
//! ```
//!
//! Validation options:
//! - `presence: true` - Field must be present and not empty
//! - `uniqueness: true` - Field value must be unique in collection
//! - `min_length: n` - String must be at least n characters
//! - `max_length: n` - String must be at most n characters
//! - `format: "regex"` - String must match regex pattern
//! - `numericality: true` - Value must be a number
//! - `min: n` - Number must be >= n
//! - `max: n` - Number must be <= n
//! - `custom: "method_name"` - Call custom validation method
//!
//! # Callbacks
//!
//! ```soli
//! class User extends Model {
//!     before_save("normalize_email")
//!     after_create("send_welcome_email")
//!     before_update("log_changes")
//!     after_delete("cleanup_related")
//! }
//! ```
//!
//! Available callbacks:
//! - `before_save`, `after_save`
//! - `before_create`, `after_create`
//! - `before_update`, `after_update`
//! - `before_delete`, `after_delete`
//!
//! # Relationships
//!
//! Declare associations using `has_many`, `has_one`, and `belongs_to`:
//!
//! ```soli
//! class User extends Model {
//!     has_many("posts")
//!     has_one("profile")
//! }
//!
//! class Post extends Model {
//!     belongs_to("user")
//!     has_many("comments")
//! }
//! ```
//!
//! Naming conventions (overridable via options hash):
//! - `has_many("posts")` → class `Post`, collection `posts`, FK `user_id`
//! - `has_one("profile")` → class `Profile`, collection `profiles`, FK `user_id`
//! - `belongs_to("user")` → class `User`, collection `users`, FK `user_id`
//!
//! # Eager Loading (includes)
//!
//! Preload related records to avoid N+1 queries:
//!
//! ```soli
//! User.includes("posts", "profile").all()
//! User.where("active = @a", { "a": true }).includes("posts").first()
//! ```
//!
//! Generated SDBQL uses LET subqueries + MERGE:
//! - `User.includes("posts")` →
//!   `FOR doc IN users LET _rel_posts = (...) RETURN MERGE(doc, {posts: _rel_posts})`
//!
//! # Join Filtering
//!
//! Filter by existence of related records (no preloading):
//!
//! ```soli
//! User.join("posts").all()                                 // users who have posts
//! User.join("posts", "published = @p", { "p": true }).count()  // users with published posts
//! ```
//!
//! # Relationship Accessors (Instance Methods)
//!
//! Access related records directly from model instances:
//!
//! ```soli
//! let user = User.find("user_id");
//! let posts = user.posts;        // has_many relation
//! let profile = user.profile;    // has_one relation
//! let author = post.user;        // belongs_to relation
//!
//! // Chain query builder methods on relations
//! let published_posts = user.posts.where("published = @p", { "p": true }).all();
//! ```
//!
//! # Scopes
//!
//! Define reusable query scopes:
//!
//! ```soli
//! class User extends Model
//!     scope("active", "active = @a", { "a": true })
//!     scope("recent", "1 = 1", {})  // no filter
//! end
//!
//! // Use scopes
//! let active_users = User.scope("active").all();
//! User.scope("recent").limit(10).all();
//! ```
//!
//! # Soft Delete
//!
//! Enable soft delete to mark records as deleted instead of removing them:
//!
//! ```soli
//! class Post extends Model
//!     soft_delete
//! end
//!
//! let post = Post.find("id");
//! post.delete();           // Sets deleted_at timestamp
//! post.restore();          // Clears deleted_at (restores)
//! Post.with_deleted.all()  // Include soft-deleted records
//! Post.only_deleted.all()  // Query only deleted records
//! ```
//!
//! # Polymorphic Relations
//!
//! One model belongs to any of several others on a single association. The
//! child stores `{name}_id` + `{name}_type`; parents declare the inverse
//! with `as:` (all their queries are type-guarded):
//!
//! ```soli
//! class Comment extends Model
//!     belongs_to("commentable", { "polymorphic": true })
//! end
//!
//! class Post extends Model
//!     has_many("comments", { "as": "commentable" })
//! end
//!
//! // Access polymorphically — class resolved from commentable_type at runtime
//! let comment = Comment.find("id");
//! let item = comment.commentable;  // Returns Post, Photo, etc.
//! let comments = post.comments;    // Only rows with commentable_type == "Post"
//! ```
//!
//! Eager-loading a polymorphic belongs_to raises (per-row dynamic target
//! collections); the `as:` inverse eager-loads normally.
//!
//! # Transactions
//!
//! `Model.transaction` runs a block in a single SolidB transaction: it commits
//! when the block returns and rolls back (re-raising) if the block throws.
//! Document writes inside the block (`create`/`save`/`update`/`delete` and key
//! reads via `find`) participate automatically because the plain `exec_*` CRUD
//! helpers route through the `_tx` variants while `crud::CURRENT_TX` is set.
//!
//! ```soli
//! Model.transaction(fn() {
//!     from.withdraw(amount)
//!     to.deposit(amount)
//! })
//! ```
//!
//! The block form is run by the executor interceptor in
//! `executor::calls::function` (a `NativeFunction` can't invoke a closure), so
//! the bytecode VM compiler refuses to compile it and the production request
//! path falls back to the tree-walking interpreter for that handler. The
//! string form `Model.transaction("AQL")` and the manual handle form
//! `Model.transaction()` remain native calls.

pub mod attributes;
pub mod batch;
pub mod callbacks;
pub mod column_mode;
pub mod columnar;
pub mod core;
pub mod counter_cache;
pub mod crud;
pub mod db_config;
pub mod dirty;
mod engine_context;
pub mod graph;
pub mod graph_rag;
pub mod habtm;
pub mod index_sync;
pub mod query;
pub mod query_log;
mod register_aggregate;
mod register_chain;
mod register_crud;
mod register_dsl;
mod register_finders;
mod register_instance;
pub(crate) use register_instance::full_messages_of;
mod register_mutate;
mod register_search;
pub(crate) mod registry;
pub mod relations;
pub mod rerank;
pub mod scopes;
pub mod search;
pub mod state_machine;
pub mod tenant_guard;
pub mod translated;
pub mod uploaders;
pub mod validation;

pub use callbacks::{register_callback, ModelCallbacks};
pub(crate) use core::filter_mass_assign;
pub use core::{
    build_safe_filter_from_hash, class_name_to_collection, db_host, db_scheme_and_host,
    duration_to_cutoff_rfc3339, ensure_scalar_bind_value, ensure_string_form_bind_value,
    get_model_engine_context, get_or_create_metadata, get_translated_fields, init_db_config,
    init_jwt_token, is_translated_field, order_criteria_from_args, parse_hash_filter,
    parse_hash_filter_avoiding, parse_join_filter_args, refuse_ordered_decimal,
    register_model_builtins, register_translation, set_model_engine_context,
    timeseries_insert_only_error, update_metadata, validate_field_name, validate_order_direction,
    validate_retention_duration, EngineContextGuard, Model, ModelMetadata, MODEL_REGISTRY,
};
pub use core::{in_band_if_gone, in_band_if_no_row};
pub use crud::{
    exec_async_query, exec_async_query_raw, exec_async_query_with_binds, exec_auto_collection,
    exec_auto_collection_with_binds, json_doc_to_instance_owned, json_to_value,
    json_to_value_owned,
};
pub use query::{
    build_aggregation_query, execute_query_builder, execute_query_builder_aggregate,
    execute_query_builder_count, execute_query_builder_delete_all, execute_query_builder_exists,
    execute_query_builder_first, execute_query_builder_group_by, execute_query_builder_grouped,
    execute_query_builder_time_bucket, execute_query_builder_update_all, parse_aggregate_spec_hash,
    query_rows, AggregateSpec, AggregationFunc, IncludeClause, IncludeCountClause, JoinClause,
    QueryBuilder, ThroughClause, TimeBucketSpec, THROUGH_FK_BIND,
};
pub(crate) use register_crud::hydrate_value_fields;
pub use registry::{
    clear_all_model_registries, clear_model_classes, get_collection_type, get_columnar_schema,
    get_edge_spec, get_model_class, get_timeseries_spec, is_columnar_model, is_edge_model,
    is_soft_delete, is_timeseries_model, member_needs_model_resolution, register_collection_type,
    register_model_class, run_on_model_connection, ColumnarColumnDef, ColumnarSchemaDef, EdgeSpec,
    TimeseriesSpec,
};
pub use relations::{
    build_relation, classify, get_relation, get_relations, parse_relation_options,
    register_relation, resolve_through, singularize, DependentStrategy, RelationDef,
    RelationOptions, RelationType, ThroughResolution,
};
pub use uploaders::{
    default_collection as default_upload_collection, get_uploader,
    get_uploader_field_value_as_string, get_uploaders, register_uploader, UploaderConfig,
};
pub use validation::{register_validation, run_validations, ValidationError, ValidationRule};

// Re-export value_to_json from value module for backward compatibility
pub use crate::interpreter::value::value_to_json;

/// The names of `Model`'s class methods (`where`, `find_by`, `create`…),
/// sorted, for tools that list them without a running interpreter (the
/// language server's completion after `Post.`). Built from the same
/// `register_*` groups `Model` is installed from; nothing here runs at
/// request time.
pub fn model_static_method_names() -> Vec<String> {
    let mut methods = std::collections::HashMap::new();
    register_dsl::register(&mut methods);
    register_chain::register(&mut methods);
    register_crud::register(&mut methods);
    register_mutate::register(&mut methods);
    register_finders::register(&mut methods);
    register_aggregate::register(&mut methods);
    register_search::register(&mut methods);
    let mut names: Vec<String> = methods.into_keys().collect();
    names.sort();
    names
}

/// The names of a model instance's built-in methods (`save`, `update`,
/// `errors`…), sorted; see [`model_static_method_names`].
pub fn model_instance_method_names() -> Vec<String> {
    let mut methods = std::collections::HashMap::new();
    register_instance::register(&mut methods);
    let mut names: Vec<String> = methods.into_keys().collect();
    names.sort();
    names
}

#[cfg(test)]
mod method_name_tests {
    use super::*;
    use crate::interpreter::environment::Environment;
    use crate::interpreter::value::Value;

    /// The accessors list exactly what `register_model_builtins` installs, so
    /// a method added outside the `register_*` groups fails here.
    #[test]
    fn the_name_accessors_match_the_installed_model_class() {
        let mut env = Environment::new();
        register_model_builtins(&mut env);
        let Some(Value::Class(model)) = env.get("Model") else {
            panic!("Model is not installed");
        };
        let mut statics: Vec<String> = model.native_static_methods.keys().cloned().collect();
        statics.sort();
        let mut instance: Vec<String> = model.native_methods.keys().cloned().collect();
        instance.sort();
        assert_eq!(model_static_method_names(), statics);
        assert_eq!(model_instance_method_names(), instance);
        for name in ["where", "find_by", "create", "all", "scope"] {
            assert!(statics.iter().any(|s| s == name), "{name}");
        }
        assert!(instance.iter().any(|s| s == "save"));
    }
}
