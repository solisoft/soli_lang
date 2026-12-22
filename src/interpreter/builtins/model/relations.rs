//! Model relationships: has_many, has_one, belongs_to.
//!
//! Provides Rails-style association DSL for declaring relationships between models.
//! Relations are stored in the MODEL_REGISTRY alongside validations and callbacks.
//!
//! ```soli
//! class User extends Model
//!     has_many("posts")
//!     has_one("profile")
//! end
//!
//! class Post extends Model
//!     belongs_to("user")
//! end
//! ```

use super::core::MODEL_REGISTRY;
use crate::interpreter::value::Value;

/// The type of relationship between two models.
#[derive(Debug, Clone, PartialEq)]
pub enum RelationType {
    HasMany,
    HasOne,
    BelongsTo,
    /// Polymorphic relation - stores type in a separate field (e.g., commentable_type)
    Polymorphic,
    /// Many-to-many through a join table (e.g., posts_tags).
    HasAndBelongsToMany,
}

/// What happens to associated records when the owner is hard-deleted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DependentStrategy {
    /// Per-row instance deletes: child callbacks, nested cascades, and the
    /// child's own soft-delete semantics all apply.
    Delete,
    /// One bulk REMOVE: no callbacks, hard delete, no nesting.
    DeleteAll,
    /// One bulk UPDATE setting the foreign key to null.
    Nullify,
}

/// `counter_cache:` option value as written in the DSL.
#[derive(Debug, Clone, PartialEq)]
pub enum CounterCacheOption {
    /// `counter_cache: true` — column name derived from the child collection.
    Enabled,
    /// `counter_cache: "custom_count"` — explicit column name.
    Column(String),
}

/// Parsed relation options hash (shared by all four DSL entry points).
#[derive(Debug, Clone, Default)]
pub struct RelationOptions {
    pub class_name: Option<String>,
    pub foreign_key: Option<String>,
    /// HABTM only.
    pub join_table: Option<String>,
    /// HABTM only.
    pub association_foreign_key: Option<String>,
    pub dependent: Option<DependentStrategy>,
    pub through: Option<String>,
    pub source: Option<String>,
    pub counter_cache: Option<CounterCacheOption>,
    /// belongs_to `polymorphic: true` — the child stores `{name}_id` + `{name}_type`.
    pub polymorphic: bool,
    /// has_many/has_one `as: "commentable"` — the inverse of a polymorphic belongs_to.
    pub as_name: Option<String>,
}

/// Definition of a single relationship.
#[derive(Debug, Clone)]
pub struct RelationDef {
    /// The name used in DSL calls, e.g. "posts", "profile", "user"
    pub name: String,
    /// The type of relationship
    pub relation_type: RelationType,
    /// The related model class name, e.g. "Post", "Profile", "User"
    pub class_name: String,
    /// The collection name for the related model, e.g. "posts", "profiles", "users"
    pub collection: String,
    /// The foreign key field, e.g. "user_id"
    pub foreign_key: String,
    /// For polymorphic relations: the field storing the type (e.g., "commentable_type")
    pub polymorphic_type_field: Option<String>,
    /// For polymorphic relations: the expected type value (e.g., "Post")
    pub polymorphic_type_value: Option<String>,
    /// HABTM join table name, e.g. "posts_tags"
    pub join_table: Option<String>,
    /// HABTM foreign key on the join table pointing at the related class, e.g. "tag_id"
    pub association_foreign_key: Option<String>,
    /// Cascade strategy applied when the owner is hard-deleted.
    pub dependent: Option<DependentStrategy>,
    /// `has_many through:` — the name of the intermediate relation on the owner.
    pub through: Option<String>,
    /// Optional `source:` on a through relation (relation name on the through model).
    pub source: Option<String>,
    /// belongs_to `counter_cache:` — the resolved parent column name.
    pub counter_cache: Option<String>,
}

impl RelationDef {
    /// The type column of a `has_many as:` relation and the class it must name:
    /// another class's child can hold the same key.
    pub fn type_guard(&self) -> Option<(&str, &str)> {
        self.polymorphic_type_field
            .as_deref()
            .zip(self.polymorphic_type_value.as_deref())
    }
}

fn option_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.to_string()),
        Value::Symbol(s) => Some(s.to_string()),
        _ => None,
    }
}

/// The name an option gives, or `nil` as if it were left out.
fn named(option: &str, value: &Value) -> Result<Option<String>, String> {
    match option_string(value) {
        None if !matches!(value, Value::Null) => Err(format!(
            "`{option}:` expects a name, got {}",
            value.type_name()
        )),
        name => Ok(name),
    }
}

fn relation_option_names(kind: &RelationType) -> &'static [&'static str] {
    match kind {
        RelationType::HasMany => &[
            "class_name",
            "foreign_key",
            "dependent",
            "through",
            "source",
            "as",
        ],
        RelationType::HasOne => &["class_name", "foreign_key", "dependent", "as"],
        RelationType::BelongsTo | RelationType::Polymorphic => {
            &["class_name", "foreign_key", "counter_cache", "polymorphic"]
        }
        RelationType::HasAndBelongsToMany => &[
            "class_name",
            "foreign_key",
            "association_foreign_key",
            "join_table",
        ],
    }
}

/// Parse the optional trailing options hash of a relation DSL call.
/// An unknown key, a key of another relation kind or a value of the wrong
/// shape raises at class-load time: a misspelt `dependent:` was a relation
/// whose rows stayed behind.
pub fn parse_relation_options(
    arg: Option<&Value>,
    kind: &RelationType,
) -> Result<RelationOptions, String> {
    let mut options = RelationOptions::default();
    let hash = match arg {
        None | Some(Value::Null) => return Ok(options),
        Some(Value::Hash(hash)) => hash,
        Some(other) => {
            return Err(format!(
                "a relation takes its options as a hash, got {}",
                other.type_name()
            ))
        }
    };

    use crate::interpreter::value::HashKey;
    for (k, v) in hash.borrow().iter() {
        let HashKey::String(key) = k else {
            return Err(format!(
                "a relation option is a string, not the symbol or value {}",
                k.json_key()
            ));
        };
        match key.as_ref() {
            "class_name" => options.class_name = named(key, v)?,
            "foreign_key" => options.foreign_key = named(key, v)?,
            "join_table" if matches!(kind, RelationType::HasAndBelongsToMany) => {
                options.join_table = named(key, v)?
            }
            "association_foreign_key" if matches!(kind, RelationType::HasAndBelongsToMany) => {
                options.association_foreign_key = named(key, v)?
            }
            "dependent" => {
                if !matches!(kind, RelationType::HasMany | RelationType::HasOne) {
                    return Err(
                        "`dependent:` is only supported on has_many/has_one relations".to_string(),
                    );
                }
                let strategy = option_string(v).ok_or_else(|| {
                    "`dependent:` expects \"delete\", \"delete_all\" or \"nullify\"".to_string()
                })?;
                options.dependent = Some(match strategy.as_str() {
                    "delete" | "destroy" => DependentStrategy::Delete,
                    "delete_all" => DependentStrategy::DeleteAll,
                    "nullify" => DependentStrategy::Nullify,
                    other => {
                        return Err(format!(
                            "`dependent:` expects \"delete\", \"delete_all\" or \"nullify\", got \"{}\"",
                            other
                        ))
                    }
                });
            }
            "through" => {
                if !matches!(kind, RelationType::HasMany) {
                    return Err("`through:` is only supported on has_many relations".to_string());
                }
                options.through = option_string(v);
                if options.through.is_none() {
                    return Err("`through:` expects a relation name".to_string());
                }
            }
            "source" => {
                options.source = option_string(v);
                if options.source.is_none() {
                    return Err("`source:` expects a relation name".to_string());
                }
            }
            "counter_cache" => {
                if !matches!(kind, RelationType::BelongsTo) {
                    return Err(
                        "`counter_cache:` is only supported on belongs_to relations".to_string()
                    );
                }
                options.counter_cache = match v {
                    Value::Bool(true) => Some(CounterCacheOption::Enabled),
                    Value::Bool(false) => None,
                    other => match option_string(other) {
                        Some(column) => Some(CounterCacheOption::Column(column)),
                        None => {
                            return Err("`counter_cache:` expects true or a column name".to_string())
                        }
                    },
                };
            }
            "polymorphic" => {
                if !matches!(kind, RelationType::BelongsTo) {
                    return Err(
                        "`polymorphic:` is only supported on belongs_to relations".to_string()
                    );
                }
                options.polymorphic = match v {
                    Value::Bool(b) => *b,
                    _ => return Err("`polymorphic:` expects true or false".to_string()),
                };
            }
            "as" => {
                if !matches!(kind, RelationType::HasMany | RelationType::HasOne) {
                    return Err(
                        "`as:` is only supported on has_many/has_one relations (the inverse of a polymorphic belongs_to)"
                            .to_string(),
                    );
                }
                options.as_name = option_string(v);
                if options.as_name.is_none() {
                    return Err(
                        "`as:` expects the polymorphic name (e.g. \"commentable\")".to_string()
                    );
                }
            }
            unknown => {
                let known = relation_option_names(kind);
                let hint = crate::error::suggest::best_match(unknown, known)
                    .map(|near| format!(", did you mean `{near}:`?"))
                    .unwrap_or_default();
                return Err(format!(
                    "`{unknown}:` is not an option of this relation{hint} (options: {})",
                    known.join(", ")
                ));
            }
        }
    }

    if options.dependent.is_some() && options.through.is_some() {
        return Err(
            "`dependent:` cannot be combined with `through:` (through relations are read-only)"
                .to_string(),
        );
    }
    if options.source.is_some() && options.through.is_none() {
        return Err("`source:` requires `through:`".to_string());
    }
    if options.polymorphic && options.class_name.is_some() {
        return Err(
            "`polymorphic: true` cannot be combined with `class_name:` — the target type is read from the record at runtime"
                .to_string(),
        );
    }
    if options.as_name.is_some() && options.through.is_some() {
        return Err("`as:` cannot be combined with `through:`".to_string());
    }

    Ok(options)
}

/// A relation declared in a bounded context names a model of that context
/// by default: `belongs_to("customer")` on `Billing::Invoice` is
/// `Billing::Customer` (`class_name:` reaches any other).
/// The class a relation-like name (`:invoice`) means from `owner_class`:
/// classified, in the owner's bounded context.
pub fn related_class_name(owner_class: &str, name: &str) -> String {
    in_owner_context(owner_class, classify(name))
}

fn in_owner_context(owner_class: &str, class_name: String) -> String {
    match owner_class.rsplit_once("::") {
        Some((namespace, _)) => format!("{namespace}::{class_name}"),
        None => class_name,
    }
}

/// `Billing::Invoice` → `Invoice`: what a foreign key is named after.
fn short_class_name(class_name: &str) -> &str {
    class_name.rsplit("::").next().unwrap_or(class_name)
}

/// Build a RelationDef applying naming conventions.
///
/// - `has_many("posts")` → class `Post`, collection `posts`, fk `user_id`
/// - `belongs_to("user")` → class `User`, collection `users`, fk `user_id`
/// - `has_one("profile")` → class `Profile`, collection `profiles`, fk `user_id`
pub fn build_relation(
    owner_class: &str,
    name: &str,
    relation_type: RelationType,
    options: &RelationOptions,
) -> RelationDef {
    // belongs_to + polymorphic: true → the child stores `{name}_id` +
    // `{name}_type`; the target class/collection are resolved at runtime
    // from the type field, so the derived class_name/collection are unused.
    let relation_type = if options.polymorphic && relation_type == RelationType::BelongsTo {
        RelationType::Polymorphic
    } else {
        relation_type
    };

    let class_name = options
        .class_name
        .clone()
        .unwrap_or_else(|| in_owner_context(owner_class, classify(name)));

    let collection = if options.class_name.is_some() || class_name.contains("::") {
        super::core::class_name_to_collection(&class_name)
    } else {
        // For has_many, name is already plural (e.g. "posts")
        // For belongs_to/has_one, name is singular → pluralize
        match relation_type {
            RelationType::HasMany | RelationType::HasAndBelongsToMany => name.to_string(),
            RelationType::HasOne | RelationType::BelongsTo | RelationType::Polymorphic => {
                pluralize(name)
            }
        }
    };

    let foreign_key = options.foreign_key.clone().unwrap_or_else(|| {
        match relation_type {
            // has_many/has_one: FK is on the related model. Named after the
            // owner — or after the `as:` name for polymorphic inverses.
            RelationType::HasMany | RelationType::HasOne => match &options.as_name {
                Some(as_name) => format!("{}_id", as_name),
                None => format!("{}_id", to_snake_case(short_class_name(owner_class))),
            },
            // belongs_to (plain or polymorphic): FK is on the owner model,
            // named after the relation
            RelationType::BelongsTo | RelationType::Polymorphic => format!("{}_id", name),
            // habtm uses build_habtm_relation; not built here
            RelationType::HasAndBelongsToMany => {
                format!("{}_id", to_snake_case(short_class_name(owner_class)))
            }
        }
    });

    // Type discriminator fields:
    // - child side (Polymorphic): `{name}_type`, value read per-record.
    // - parent side (`as:`): `{as}_type` must equal this owner's class name.
    let (polymorphic_type_field, polymorphic_type_value) =
        if relation_type == RelationType::Polymorphic {
            (Some(format!("{}_type", name)), None)
        } else if let Some(as_name) = &options.as_name {
            (
                Some(format!("{}_type", as_name)),
                Some(owner_class.to_string()),
            )
        } else {
            (None, None)
        };

    // belongs_to counter_cache: true derives the parent column from the
    // owner's (child's) collection: Comment.belongs_to("post") → comments_count.
    let counter_cache = match &options.counter_cache {
        Some(CounterCacheOption::Enabled) => Some(format!(
            "{}_count",
            super::core::class_name_to_collection(owner_class)
        )),
        Some(CounterCacheOption::Column(column)) => Some(column.clone()),
        None => None,
    };

    RelationDef {
        name: name.to_string(),
        relation_type,
        class_name,
        collection,
        foreign_key,
        polymorphic_type_field,
        polymorphic_type_value,
        join_table: None,
        association_foreign_key: None,
        dependent: options.dependent,
        through: options.through.clone(),
        source: options.source.clone(),
        counter_cache,
    }
}

/// Build a `has_and_belongs_to_many` relation applying naming conventions.
///
/// - `has_and_belongs_to_many("tags")` on `Post`
///   → class `Tag`, collection `tags`, join table `posts_tags`,
///   owner FK `post_id`, association FK `tag_id`
/// - Join table is the alphabetical concatenation of the two pluralized
///   collections (Rails convention): `posts_tags`, not `tags_posts`.
pub fn build_habtm_relation(
    owner_class: &str,
    name: &str,
    options: &RelationOptions,
) -> RelationDef {
    let class_name = options
        .class_name
        .clone()
        .unwrap_or_else(|| in_owner_context(owner_class, classify(name)));

    let collection = if options.class_name.is_some() || class_name.contains("::") {
        super::core::class_name_to_collection(&class_name)
    } else {
        // habtm name is plural (e.g. "tags")
        name.to_string()
    };

    let owner_collection = super::core::class_name_to_collection(owner_class);

    let foreign_key = options
        .foreign_key
        .clone()
        .unwrap_or_else(|| format!("{}_id", to_snake_case(short_class_name(owner_class))));

    let association_foreign_key = options
        .association_foreign_key
        .clone()
        .unwrap_or_else(|| format!("{}_id", to_snake_case(&class_name)));

    let join_table = options.join_table.clone().unwrap_or_else(|| {
        let mut pair = [owner_collection.as_str(), collection.as_str()];
        pair.sort();
        format!("{}_{}", pair[0], pair[1])
    });

    RelationDef {
        name: name.to_string(),
        relation_type: RelationType::HasAndBelongsToMany,
        class_name,
        collection,
        foreign_key,
        polymorphic_type_field: None,
        polymorphic_type_value: None,
        join_table: Some(join_table),
        association_foreign_key: Some(association_foreign_key),
        dependent: None,
        through: None,
        source: None,
        counter_cache: None,
    }
}

/// A resolved `has_many through:` — everything the query layer needs to
/// filter the target collection by membership in the intermediate relation.
#[derive(Debug, Clone)]
pub struct ThroughResolution {
    pub target_class_name: String,
    pub target_collection: String,
    /// Collection of the intermediate (through) relation.
    pub join_collection: String,
    /// FK on the join row pointing back at the owner.
    pub owner_fk: String,
    /// What the subquery returns per join row (`jt.<select_field>`).
    pub select_field: String,
    /// Field on the target compared with `IN` (`doc.<target_field>`).
    pub target_field: String,
    /// Whether the through model soft-deletes (adds a `deleted_at` guard).
    pub join_soft_delete: bool,
}

/// Resolve a `through:` relation lazily at access time (the through model
/// may be defined after the owner). Errors name exactly what was searched.
pub fn resolve_through(
    owner_class: &str,
    relation: &RelationDef,
) -> Result<ThroughResolution, String> {
    let through_name = relation
        .through
        .as_deref()
        .expect("resolve_through called without through:");

    let through_rel = get_relation(owner_class, through_name).ok_or_else(|| {
        format!(
            "has_many \"{}\", through: \"{}\" on {}: no relation \"{}\" is declared",
            relation.name, through_name, owner_class, through_name
        )
    })?;
    if through_rel.relation_type != RelationType::HasMany {
        return Err(format!(
            "has_many \"{}\", through: \"{}\" on {}: the through relation must be a has_many (for HABTM, declare a join model instead)",
            relation.name, through_name, owner_class
        ));
    }

    let source_name = relation
        .source
        .clone()
        .unwrap_or_else(|| singularize(&relation.name));
    let source_rel = get_relation(&through_rel.class_name, &source_name).ok_or_else(|| {
        format!(
            "has_many \"{}\", through: \"{}\" on {}: {} declares no relation \"{}\" — declare it or pick one with source:",
            relation.name, through_name, owner_class, through_rel.class_name, source_name
        )
    })?;

    let join_soft_delete = super::registry::is_soft_delete(&through_rel.class_name);

    match source_rel.relation_type {
        // user → memberships → teams: join rows carry team_id.
        RelationType::BelongsTo => Ok(ThroughResolution {
            target_class_name: source_rel.class_name.clone(),
            target_collection: source_rel.collection.clone(),
            join_collection: through_rel.collection.clone(),
            owner_fk: through_rel.foreign_key.clone(),
            select_field: source_rel.foreign_key.clone(),
            target_field: "_key".to_string(),
            join_soft_delete,
        }),
        // user → posts → comments: distant children carry post_id.
        RelationType::HasMany => Ok(ThroughResolution {
            target_class_name: source_rel.class_name.clone(),
            target_collection: source_rel.collection.clone(),
            join_collection: through_rel.collection.clone(),
            owner_fk: through_rel.foreign_key.clone(),
            select_field: "_key".to_string(),
            target_field: source_rel.foreign_key.clone(),
            join_soft_delete,
        }),
        _ => Err(format!(
            "has_many \"{}\", through: \"{}\" on {}: source relation \"{}\" on {} must be a belongs_to or has_many — pick another with source:",
            relation.name, through_name, owner_class, source_name, through_rel.class_name
        )),
    }
}

/// v1: `through:` relations are read-only accessors — they can't be
/// eager-loaded or join-filtered (the LET/join SQL shapes assume a direct
/// FK). Call at every relation-resolution site that feeds includes/join.
/// Refuse a `through:` relation only where it is genuinely unimplemented.
///
/// The SQL adapters batch it (`query::sql_include_through`); the AQL LET shape
/// assumes a direct foreign key and does not. `.join` through an intermediate is
/// unimplemented on both.
pub fn reject_through_on_solidb(op: &str, relation: &RelationDef) -> Result<(), String> {
    if relation.through.is_none() {
        return Ok(());
    }
    if op == "includes" && crate::db::is_sql() {
        return Ok(());
    }
    reject_through_relation(op, relation)
}

pub fn reject_through_relation(op: &str, relation: &RelationDef) -> Result<(), String> {
    if relation.through.is_some() {
        return Err(format!(
            "{}(\"{}\"): through: relations can't be eager-loaded or join-filtered yet — query the accessor (e.g. record.{}) instead",
            op, relation.name, relation.name
        ));
    }
    Ok(())
}

/// A polymorphic belongs_to can't be eager-loaded or join-filtered: the
/// target collection varies per row, which doesn't fit a single LET
/// subquery/join. (The parent-side `as:` inverse eager-loads fine — it has
/// a fixed collection.) Call alongside `reject_through_relation`.
pub fn reject_polymorphic_relation(op: &str, relation: &RelationDef) -> Result<(), String> {
    if relation.relation_type == RelationType::Polymorphic {
        return Err(format!(
            "{}(\"{}\"): a polymorphic belongs_to can't be eager-loaded or join-filtered (the target collection varies per row) — access record.{} directly",
            op, relation.name, relation.name
        ));
    }
    Ok(())
}

/// Register a relation for a model class in the MODEL_REGISTRY.
/// Seed `qb` with a relation's owner filter — the foreign key, plus the type
/// pair of an `as:` relation — as a hash filter: the SQL adapters compile the
/// predicate, SoliDB runs its SDBQL echo, as for `.where({ ... })`. The string
/// filter it replaces (`fk == @__rel_fk`) reached SoliDB only: on SQL, every
/// `owner.posts` read and `dependent:` cascade raised, or answered the error
/// text as if it were the rows.
pub fn seed_relation_filter(
    qb: &mut super::query::QueryBuilder,
    rel: &RelationDef,
    owner_key: serde_json::Value,
) -> Result<(), String> {
    let mut map = serde_json::Map::new();
    map.insert(rel.foreign_key.clone(), owner_key);
    if let (Some(field), Some(value)) = (&rel.polymorphic_type_field, &rel.polymorphic_type_value) {
        map.insert(field.clone(), serde_json::Value::String(value.clone()));
    }
    let pred = crate::db::hash_filter::HashFilter::from_json_map(&map, &rel.name)?;
    let (sdbql, binds) = pred.to_sdbql();
    qb.hash_filter = Some(pred);
    qb.set_filter(sdbql, binds);
    // The owner is a loaded record: its key is the tenant anchor
    // (`tenant_guard`).
    qb.tenant_anchored = true;
    Ok(())
}

pub fn register_relation(class_name: &str, relation: RelationDef) {
    super::registry::write_model_registry(|registry| {
        let metadata = registry.entry(class_name.to_string()).or_default();
        metadata.relations.push(relation);
    })
}

/// Get all relations for a model class.
pub fn get_relations(class_name: &str) -> Vec<RelationDef> {
    let relations: Vec<RelationDef> = MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| m.relations.clone())
            .unwrap_or_default()
    });
    relations.into_iter().map(settle_class_name).collect()
}

/// A relation whose derived class does not exist, pointed at the class its
/// name most likely means. Taking the `s` off a plural cannot tell `buses`
/// (bus) from `remises` (remise), `caches` (cache) or `houses` (house): the
/// singular comes out as `Remis`, `Cach`, `Hous`. When no model has that name
/// and one has it with the `e` back, that one is the target — so
/// `has_many("order_remises")` reaches `OrderRemise` without a `class_name:`.
/// A relation declared before its target class loads is settled on a later
/// read, which is why this runs on the way out of the registry and not in
/// `build_relation`.
fn settle_class_name(mut relation: RelationDef) -> RelationDef {
    if relation.relation_type == RelationType::Polymorphic {
        return relation;
    }
    if super::registry::get_model_class(&relation.class_name).is_some() {
        // A class whose name ends in `s` keeps it as its collection (`Bus`
        // → `bus`, `Address` → `address`), while the relation was named with
        // the English plural: `has_many("buses")` read a `buses` collection
        // nothing writes to. The model's own collection is the one to read.
        let own = super::core::class_name_to_collection(&relation.class_name);
        if own.ends_with('s') && relation.collection == format!("{own}es") {
            relation.collection = own;
        }
        return relation;
    }
    let with_e = format!("{}e", relation.class_name);
    if super::registry::get_model_class(&with_e).is_some() {
        if with_e.contains("::") {
            relation.collection = super::core::class_name_to_collection(&with_e);
        }
        relation.class_name = with_e;
    }
    relation
}

/// Get a specific relation by name for a model class.
pub fn get_relation(class_name: &str, relation_name: &str) -> Option<RelationDef> {
    MODEL_REGISTRY
        .read(|registry| {
            registry.get(class_name).and_then(|m| {
                m.relations
                    .iter()
                    .find(|r| r.name == relation_name)
                    .cloned()
            })
        })
        .map(settle_class_name)
}

// ---------------------------------------------------------------------------
// Naming helpers
// ---------------------------------------------------------------------------

use crate::inflect::pluralize;
pub use crate::inflect::singularize;

/// Convert a relation name to PascalCase class name.
/// "posts" → "Post", "blog_posts" → "BlogPost", "profile" → "Profile"
pub fn classify(name: &str) -> String {
    let singular = singularize(name);
    to_pascal_case(&singular)
}

/// Convert snake_case to PascalCase.
fn to_pascal_case(s: &str) -> String {
    s.split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(c) => {
                    let mut result = c.to_uppercase().to_string();
                    result.extend(chars);
                    result
                }
                None => String::new(),
            }
        })
        .collect()
}

/// Convert PascalCase to snake_case.
pub fn to_snake_case(s: &str) -> String {
    let mut result = String::new();
    for (i, c) in s.chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            result.push('_');
        }
        result.push(c.to_lowercase().next().unwrap());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_singularize() {
        assert_eq!(singularize("posts"), "post");
        assert_eq!(singularize("users"), "user");
        assert_eq!(singularize("profile"), "profile");
        assert_eq!(singularize("s"), "s"); // edge case: single char
    }

    #[test]
    fn test_classify() {
        assert_eq!(classify("posts"), "Post");
        assert_eq!(classify("blog_posts"), "BlogPost");
        assert_eq!(classify("profile"), "Profile");
        assert_eq!(classify("user"), "User");
    }

    #[test]
    fn test_to_snake_case() {
        assert_eq!(to_snake_case("User"), "user");
        assert_eq!(to_snake_case("BlogPost"), "blog_post");
        assert_eq!(to_snake_case("UserProfile"), "user_profile");
    }

    #[test]
    fn test_build_has_many() {
        let rel = build_relation(
            "User",
            "posts",
            RelationType::HasMany,
            &RelationOptions::default(),
        );
        assert_eq!(rel.name, "posts");
        assert_eq!(rel.relation_type, RelationType::HasMany);
        assert_eq!(rel.class_name, "Post");
        assert_eq!(rel.collection, "posts");
        assert_eq!(rel.foreign_key, "user_id");
    }

    #[test]
    fn test_build_has_one() {
        let rel = build_relation(
            "User",
            "profile",
            RelationType::HasOne,
            &RelationOptions::default(),
        );
        assert_eq!(rel.name, "profile");
        assert_eq!(rel.relation_type, RelationType::HasOne);
        assert_eq!(rel.class_name, "Profile");
        assert_eq!(rel.collection, "profiles");
        assert_eq!(rel.foreign_key, "user_id");
    }

    #[test]
    fn test_build_belongs_to() {
        let rel = build_relation(
            "Post",
            "user",
            RelationType::BelongsTo,
            &RelationOptions::default(),
        );
        assert_eq!(rel.name, "user");
        assert_eq!(rel.relation_type, RelationType::BelongsTo);
        assert_eq!(rel.class_name, "User");
        assert_eq!(rel.collection, "users");
        assert_eq!(rel.foreign_key, "user_id");
    }

    #[test]
    fn test_build_has_many_with_overrides() {
        let options = RelationOptions {
            class_name: Some("Article".to_string()),
            foreign_key: Some("author_id".to_string()),
            ..Default::default()
        };
        let rel = build_relation("User", "posts", RelationType::HasMany, &options);
        assert_eq!(rel.class_name, "Article");
        assert_eq!(rel.collection, "articles");
        assert_eq!(rel.foreign_key, "author_id");
    }

    #[test]
    fn test_build_belongs_to_compound_name() {
        let rel = build_relation(
            "Comment",
            "blog_post",
            RelationType::BelongsTo,
            &RelationOptions::default(),
        );
        assert_eq!(rel.class_name, "BlogPost");
        assert_eq!(rel.collection, "blog_posts");
        assert_eq!(rel.foreign_key, "blog_post_id");
    }

    #[test]
    fn test_build_habtm_alphabetical_join_table() {
        let rel = build_habtm_relation("Post", "tags", &RelationOptions::default());
        assert_eq!(rel.relation_type, RelationType::HasAndBelongsToMany);
        assert_eq!(rel.class_name, "Tag");
        assert_eq!(rel.collection, "tags");
        assert_eq!(rel.foreign_key, "post_id");
        assert_eq!(rel.association_foreign_key.as_deref(), Some("tag_id"));
        assert_eq!(rel.join_table.as_deref(), Some("posts_tags"));
    }

    #[test]
    fn test_build_habtm_reverse_alphabetical() {
        // Tag's side of the relation: "posts" — alphabetical sort still gives posts_tags
        let rel = build_habtm_relation("Tag", "posts", &RelationOptions::default());
        assert_eq!(rel.foreign_key, "tag_id");
        assert_eq!(rel.association_foreign_key.as_deref(), Some("post_id"));
        assert_eq!(rel.join_table.as_deref(), Some("posts_tags"));
    }

    #[test]
    fn test_build_habtm_with_overrides() {
        let options = RelationOptions {
            class_name: Some("Tag".to_string()),
            foreign_key: Some("article_id".to_string()),
            association_foreign_key: Some("tag_id".to_string()),
            join_table: Some("article_labels".to_string()),
            ..Default::default()
        };
        let rel = build_habtm_relation("Article", "labels", &options);
        assert_eq!(rel.class_name, "Tag");
        assert_eq!(rel.collection, "tags");
        assert_eq!(rel.foreign_key, "article_id");
        assert_eq!(rel.association_foreign_key.as_deref(), Some("tag_id"));
        assert_eq!(rel.join_table.as_deref(), Some("article_labels"));
    }

    fn options_hash(pairs: &[(&str, Value)]) -> Value {
        use crate::interpreter::value::{HashKey, HashPairs};
        use std::cell::RefCell;
        use std::rc::Rc;
        let mut map = HashPairs::default();
        for (k, v) in pairs {
            map.insert(HashKey::String((*k).into()), v.clone());
        }
        Value::Hash(Rc::new(RefCell::new(map)))
    }

    #[test]
    fn parse_dependent_strategies_and_destroy_alias() {
        for (raw, expected) in [
            ("delete", DependentStrategy::Delete),
            ("destroy", DependentStrategy::Delete),
            ("delete_all", DependentStrategy::DeleteAll),
            ("nullify", DependentStrategy::Nullify),
        ] {
            let hash = options_hash(&[("dependent", Value::String(raw.into()))]);
            let options = parse_relation_options(Some(&hash), &RelationType::HasMany).unwrap();
            assert_eq!(options.dependent, Some(expected), "for {raw}");
        }
        // Symbol values (named-arg style) parse identically.
        let hash = options_hash(&[("dependent", Value::Symbol("delete_all".into()))]);
        let options = parse_relation_options(Some(&hash), &RelationType::HasOne).unwrap();
        assert_eq!(options.dependent, Some(DependentStrategy::DeleteAll));
    }

    #[test]
    fn parse_rejects_bad_dependent() {
        let hash = options_hash(&[("dependent", Value::String("purge".into()))]);
        let err = parse_relation_options(Some(&hash), &RelationType::HasMany).unwrap_err();
        assert!(err.contains("purge"), "got: {err}");

        let hash = options_hash(&[("dependent", Value::String("delete".into()))]);
        let err = parse_relation_options(Some(&hash), &RelationType::BelongsTo).unwrap_err();
        assert!(err.contains("has_many/has_one"), "got: {err}");
    }

    #[test]
    fn parse_rejects_dependent_with_through() {
        let hash = options_hash(&[
            ("dependent", Value::String("delete".into())),
            ("through", Value::String("memberships".into())),
        ]);
        let err = parse_relation_options(Some(&hash), &RelationType::HasMany).unwrap_err();
        assert!(err.contains("through"), "got: {err}");
    }

    #[test]
    fn parse_through_and_source() {
        let hash = options_hash(&[
            ("through", Value::String("memberships".into())),
            ("source", Value::String("company".into())),
        ]);
        let options = parse_relation_options(Some(&hash), &RelationType::HasMany).unwrap();
        assert_eq!(options.through.as_deref(), Some("memberships"));
        assert_eq!(options.source.as_deref(), Some("company"));

        let hash = options_hash(&[("through", Value::String("x".into()))]);
        let err = parse_relation_options(Some(&hash), &RelationType::BelongsTo).unwrap_err();
        assert!(err.contains("has_many"), "got: {err}");

        let hash = options_hash(&[("source", Value::String("company".into()))]);
        let err = parse_relation_options(Some(&hash), &RelationType::HasMany).unwrap_err();
        assert!(err.contains("requires `through:`"), "got: {err}");
    }

    #[test]
    fn parse_counter_cache_forms() {
        let hash = options_hash(&[("counter_cache", Value::Bool(true))]);
        let options = parse_relation_options(Some(&hash), &RelationType::BelongsTo).unwrap();
        assert_eq!(options.counter_cache, Some(CounterCacheOption::Enabled));

        let hash = options_hash(&[("counter_cache", Value::String("my_count".into()))]);
        let options = parse_relation_options(Some(&hash), &RelationType::BelongsTo).unwrap();
        assert_eq!(
            options.counter_cache,
            Some(CounterCacheOption::Column("my_count".to_string()))
        );

        let hash = options_hash(&[("counter_cache", Value::Bool(false))]);
        let options = parse_relation_options(Some(&hash), &RelationType::BelongsTo).unwrap();
        assert_eq!(options.counter_cache, None);

        let hash = options_hash(&[("counter_cache", Value::Bool(true))]);
        let err = parse_relation_options(Some(&hash), &RelationType::HasMany).unwrap_err();
        assert!(err.contains("belongs_to"), "got: {err}");

        let hash = options_hash(&[("counter_cache", Value::Int(3))]);
        let err = parse_relation_options(Some(&hash), &RelationType::BelongsTo).unwrap_err();
        assert!(err.contains("true or a column name"), "got: {err}");
    }

    #[test]
    fn counter_cache_true_derives_column_from_owner_collection() {
        let hash = options_hash(&[("counter_cache", Value::Bool(true))]);
        let options = parse_relation_options(Some(&hash), &RelationType::BelongsTo).unwrap();
        let rel = build_relation("Comment", "post", RelationType::BelongsTo, &options);
        assert_eq!(rel.counter_cache.as_deref(), Some("comments_count"));

        let hash = options_hash(&[("counter_cache", Value::String("cc".into()))]);
        let options = parse_relation_options(Some(&hash), &RelationType::BelongsTo).unwrap();
        let rel = build_relation("Comment", "post", RelationType::BelongsTo, &options);
        assert_eq!(rel.counter_cache.as_deref(), Some("cc"));
    }

    #[test]
    fn what_a_relation_does_not_read_is_refused() {
        let refused = |value: &Value, kind: RelationType| {
            parse_relation_options(Some(value), &kind)
                .err()
                .unwrap_or_default()
        };
        let hash = options_hash(&[("dependant", Value::String("delete".into()))]);
        let err = refused(&hash, RelationType::HasMany);
        assert!(err.contains("did you mean `dependent:`?"), "got: {err}");
        let hash = options_hash(&[("join_table", Value::String("a_b".into()))]);
        let err = refused(&hash, RelationType::HasMany);
        assert!(err.contains("`join_table:` is not an option"), "got: {err}");
        let hash = options_hash(&[("class_name", Value::Int(1))]);
        let err = refused(&hash, RelationType::BelongsTo);
        assert!(
            err.contains("`class_name:` expects a name, got int"),
            "{err}"
        );
        let err = refused(&Value::String("Post".into()), RelationType::BelongsTo);
        assert!(err.contains("options as a hash, got string"), "got: {err}");
    }

    #[test]
    fn polymorphic_belongs_to_builds_child_side() {
        let hash = options_hash(&[("polymorphic", Value::Bool(true))]);
        let options = parse_relation_options(Some(&hash), &RelationType::BelongsTo).unwrap();
        let rel = build_relation("Comment", "commentable", RelationType::BelongsTo, &options);
        assert_eq!(rel.relation_type, RelationType::Polymorphic);
        assert_eq!(rel.foreign_key, "commentable_id");
        assert_eq!(
            rel.polymorphic_type_field.as_deref(),
            Some("commentable_type")
        );
        assert_eq!(rel.polymorphic_type_value, None);
    }

    #[test]
    fn as_option_builds_parent_side() {
        let hash = options_hash(&[("as", Value::String("commentable".into()))]);
        let options = parse_relation_options(Some(&hash), &RelationType::HasMany).unwrap();
        let rel = build_relation("Post", "comments", RelationType::HasMany, &options);
        assert_eq!(rel.relation_type, RelationType::HasMany);
        assert_eq!(rel.class_name, "Comment");
        assert_eq!(rel.collection, "comments");
        assert_eq!(rel.foreign_key, "commentable_id");
        assert_eq!(
            rel.polymorphic_type_field.as_deref(),
            Some("commentable_type")
        );
        assert_eq!(rel.polymorphic_type_value.as_deref(), Some("Post"));
    }

    #[test]
    fn as_option_on_has_one() {
        let hash = options_hash(&[("as", Value::Symbol("imageable".into()))]);
        let options = parse_relation_options(Some(&hash), &RelationType::HasOne).unwrap();
        let rel = build_relation("Product", "image", RelationType::HasOne, &options);
        assert_eq!(rel.foreign_key, "imageable_id");
        assert_eq!(rel.polymorphic_type_value.as_deref(), Some("Product"));
    }

    #[test]
    fn polymorphic_option_rejections() {
        // polymorphic: on has_many
        let hash = options_hash(&[("polymorphic", Value::Bool(true))]);
        let err = parse_relation_options(Some(&hash), &RelationType::HasMany).unwrap_err();
        assert!(err.contains("belongs_to"), "got: {err}");

        // non-bool value
        let hash = options_hash(&[("polymorphic", Value::String("yes".into()))]);
        let err = parse_relation_options(Some(&hash), &RelationType::BelongsTo).unwrap_err();
        assert!(err.contains("true or false"), "got: {err}");

        // polymorphic + class_name
        let hash = options_hash(&[
            ("polymorphic", Value::Bool(true)),
            ("class_name", Value::String("Post".into())),
        ]);
        let err = parse_relation_options(Some(&hash), &RelationType::BelongsTo).unwrap_err();
        assert!(err.contains("class_name"), "got: {err}");

        // as: on belongs_to
        let hash = options_hash(&[("as", Value::String("commentable".into()))]);
        let err = parse_relation_options(Some(&hash), &RelationType::BelongsTo).unwrap_err();
        assert!(err.contains("has_many/has_one"), "got: {err}");

        // as: + through:
        let hash = options_hash(&[
            ("as", Value::String("commentable".into())),
            ("through", Value::String("memberships".into())),
        ]);
        let err = parse_relation_options(Some(&hash), &RelationType::HasMany).unwrap_err();
        assert!(err.contains("through"), "got: {err}");
    }

    #[test]
    fn counter_cache_allowed_on_polymorphic_belongs_to() {
        let hash = options_hash(&[
            ("polymorphic", Value::Bool(true)),
            ("counter_cache", Value::Bool(true)),
        ]);
        let options = parse_relation_options(Some(&hash), &RelationType::BelongsTo).unwrap();
        let rel = build_relation("Comment", "commentable", RelationType::BelongsTo, &options);
        assert_eq!(rel.relation_type, RelationType::Polymorphic);
        assert_eq!(rel.counter_cache.as_deref(), Some("comments_count"));
    }

    #[test]
    fn test_has_many_on_compound_owner() {
        let rel = build_relation(
            "BlogPost",
            "comments",
            RelationType::HasMany,
            &RelationOptions::default(),
        );
        assert_eq!(rel.foreign_key, "blog_post_id");
        assert_eq!(rel.collection, "comments");
        assert_eq!(rel.class_name, "Comment");
    }
}
