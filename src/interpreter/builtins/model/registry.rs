use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::callbacks::ModelCallbacks;
use super::relations::RelationDef;
use super::state_machine::StateMachineDef;
use super::uploaders::UploaderConfig;
use super::validation::ValidationRule;
use crate::interpreter::value::Class;
use crate::serve::tenant::TenantValue;

/// A model field bound to an enum type via `enum_field`: (field name, enum class).
type EnumFieldBinding = (String, Rc<Class>);

/// `edge from: "users", to: "users"` declaration: the two vertex collections
/// this edge model connects. Endpoint coercion (`Follow.create(from: alice)`)
/// validates against these.
#[derive(Debug, Clone)]
pub struct EdgeSpec {
    pub from_collection: String,
    pub to_collection: String,
}

/// `timeseries retention: "30d", timestamp: "recorded_at"` declaration.
/// Timeseries collections are insert-only on the DB side; `timestamp_field`
/// defaults to the server-set `_created_at` when not declared.
#[derive(Debug, Clone, Default)]
pub struct TimeseriesSpec {
    pub retention: Option<String>,
    pub timestamp_field: Option<String>,
}

/// One `column "name", "type", {...}` declaration on a columnar model.
#[derive(Debug, Clone)]
pub struct ColumnarColumnDef {
    pub name: String,
    /// Wire type string (int64/float64/string/bool/timestamp/json — the
    /// client validates against the server whitelist before sending).
    pub data_type: String,
    pub nullable: bool,
    pub indexed: bool,
}

/// `columnar` + `column` declarations of a columnar model.
#[derive(Debug, Clone, Default)]
pub struct ColumnarSchemaDef {
    pub columns: Vec<ColumnarColumnDef>,
    pub compression: Option<String>,
}

/// A `vector_index "field", dimension: N` declaration (HNSW ANN index).
#[derive(Debug, Clone)]
pub struct VectorIndexDef {
    pub name: String,
    pub field: String,
    pub dimension: usize,
    pub metric: Option<String>,
    pub m: Option<usize>,
    pub ef_construction: Option<usize>,
    pub quantization: Option<String>,
}

/// A `fulltext_index "title", "body"` declaration (n-gram inverted index).
#[derive(Debug, Clone)]
pub struct FulltextIndexDef {
    pub name: String,
    pub fields: Vec<String>,
}

/// A `geo_index "location"` declaration.
#[derive(Debug, Clone)]
pub struct GeoIndexDef {
    pub name: String,
    pub field: String,
}

/// An `index "email", unique: true` declaration (secondary index).
#[derive(Debug, Clone)]
pub struct SecondaryIndexDef {
    pub name: String,
    pub fields: Vec<String>,
    pub index_type: String,
    pub unique: bool,
}

/// A field declared with `encrypts`.
#[derive(Debug, Clone)]
pub struct EncryptedField {
    pub name: String,
    /// The collection of the model that declared it.
    pub collection: String,
    /// `encrypts(:ssn, {"bound_as": "patients.ssn"})`.
    pub bound_as: Option<String>,
}

impl EncryptedField {
    /// What its values are sealed for: the table and the field. Two models on
    /// one table read each other's.
    pub fn bound_to(&self) -> String {
        self.bound_as.clone().unwrap_or_else(|| {
            let table = get_table_mapping(&self.collection);
            let table = table.as_ref().unwrap_or(&self.collection);
            format!("{table}.{}", self.name)
        })
    }
}

/// Metadata for a model class (validations, callbacks).
#[derive(Debug, Clone, Default)]
pub struct ModelMetadata {
    pub validations: Vec<ValidationRule>,
    pub callbacks: ModelCallbacks,
    pub relations: Vec<RelationDef>,
    pub soft_delete: bool,
    /// `optimistic_lock`: updates carry and check `lock_version`.
    pub optimistic_lock: bool,
    pub translated_fields: Vec<String>,
    /// The typed fields of the class body (`views: Int = 0`), cast on
    /// assignment and on read.
    pub attribute_types: super::attributes::AttributeTypes,
    /// Fields encrypted at rest via the `encrypts` DSL (AES-256-GCM).
    pub encrypted_fields: Vec<EncryptedField>,
    pub uploaders: Vec<UploaderConfig>,
    /// `attr_accessible` whitelist. `None` = not declared (legacy/unsafe
    /// passthrough); `Some([])` = nothing is mass-assignable; `Some(list)` =
    /// only listed keys are accepted in mass-assign paths.
    pub accessible_attributes: Option<Vec<String>>,
    /// Declarative state machines (`state_machine :field do … end`). Plain data
    /// only — guard/before/after closures live in the `state_machine`
    /// thread-locals. Keyed by field, so a model may declare more than one.
    pub state_machines: Vec<StateMachineDef>,
    /// Set by the `edge` class-body DSL.
    pub edge: Option<EdgeSpec>,
    /// Set by the `timeseries` class-body DSL.
    pub timeseries: Option<TimeseriesSpec>,
    /// Set by the `columnar`/`column` class-body DSL.
    pub columnar: Option<ColumnarSchemaDef>,
    /// Set by the `vector_index` class-body DSL.
    pub vector_indexes: Vec<VectorIndexDef>,
    /// Set by the `fulltext_index` class-body DSL.
    pub fulltext_indexes: Vec<FulltextIndexDef>,
    /// Set by the `geo_index` class-body DSL.
    pub geo_indexes: Vec<GeoIndexDef>,
    /// Set by the `index` class-body DSL.
    pub secondary_indexes: Vec<SecondaryIndexDef>,
    /// Named database connection from class-body `connection "…"`.
    /// `None` = registry default connection.
    pub connection_name: Option<String>,
    /// Physical table this model maps to, when it declared `table "name"`.
    /// Its presence is what puts the model in **column mode**: reads and writes
    /// target real columns of an existing table instead of `_key` + `doc`.
    pub table_mapping: Option<String>,
}

/// Registry mapping class names to their metadata, for the application on this
/// thread.
///
/// Per application, not per process: two apps routinely declare a model of the
/// same name, and a shared registry would hand one app the other's validations,
/// callbacks, relations, encrypted fields and connection routing. Collection
/// names collide just as readily, which is why the four maps below are keyed
/// per application too.
pub static MODEL_REGISTRY: TenantValue<HashMap<String, ModelMetadata>> =
    TenantValue::read_mostly(HashMap::new);

/// Bumped by every write to [`MODEL_REGISTRY`]: a class's cached list of the
/// members that need model resolution (`Class::model_member_needs_resolution`)
/// is good while it matches.
static REGISTRY_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Write [`MODEL_REGISTRY`] — the only way to: it bumps the generation that
/// per-class caches check.
pub(crate) fn write_model_registry<R>(
    f: impl FnOnce(&mut HashMap<String, ModelMetadata>) -> R,
) -> R {
    let result = MODEL_REGISTRY.write(f);
    REGISTRY_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Release);
    result
}

/// See [`write_model_registry`].
pub(crate) fn model_registry_generation() -> u64 {
    REGISTRY_GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

/// The members of `class_name` that a read must resolve through the model
/// (its relations and translated fields), not take from the raw field, and
/// whether it declares a state machine.
pub(crate) fn members_needing_model_resolution(class_name: &str) -> (Vec<String>, bool) {
    MODEL_REGISTRY.read(|registry| {
        registry.get(class_name).map_or_else(Default::default, |m| {
            let members = m
                .relations
                .iter()
                .map(|r| r.name.clone())
                .chain(m.translated_fields.iter().cloned())
                .collect();
            (members, !m.state_machines.is_empty())
        })
    })
}

/// Collection name -> encrypted field names. Keyed by collection so the DB
/// write layer (exec_insert/exec_update) can encrypt without a class handle.
static ENCRYPTED_COLLECTIONS: TenantValue<HashMap<String, Vec<EncryptedField>>> =
    TenantValue::read_mostly(HashMap::new);

/// Collection name -> SolidB collection type ("edge", "timeseries", ...).
/// Keyed by collection so the auto-create path (try_create_collection_once)
/// can send the right `type` without a class handle.
static COLLECTION_TYPES: TenantValue<HashMap<String, String>> =
    TenantValue::read_mostly(HashMap::new);

/// Collection name -> database connection name (for multi-DB routing).
static COLLECTION_CONNECTIONS: TenantValue<HashMap<String, String>> =
    TenantValue::read_mostly(HashMap::new);

/// Collection name -> physical table, for column-aware models. Keyed by
/// collection so the CRUD paths can look it up without a class handle,
/// mirroring COLLECTION_CONNECTIONS.
static COLLECTION_TABLES: TenantValue<HashMap<String, String>> =
    TenantValue::read_mostly(HashMap::new);

/// Record the SolidB collection type declared for a collection (via the
/// `edge`/`timeseries` class-body DSL). Re-declaring overwrites.
pub fn register_collection_type(collection: &str, ctype: &str) {
    COLLECTION_TYPES.write(|c| c.insert(collection.to_string(), ctype.to_string()));
}

/// Bind a model (and its collection) to a named database connection.
pub fn register_connection(class_name: &str, connection: &str) {
    let collection = crate::interpreter::builtins::model::class_name_to_collection(class_name);
    write_model_registry(|registry| {
        let metadata = registry.entry(class_name.to_string()).or_default();
        metadata.connection_name = Some(connection.to_string());
    });
    COLLECTION_CONNECTIONS.write(|c| c.insert(collection, connection.to_string()));
}

/// Bind a model (and its collection) to an existing physical table, putting it
/// in column mode. Records only — the schema is introspected on first use, so
/// declaration order inside the class body does not matter.
pub fn register_table_mapping(class_name: &str, table: &str) {
    let collection = crate::interpreter::builtins::model::class_name_to_collection(class_name);
    write_model_registry(|registry| {
        let metadata = registry.entry(class_name.to_string()).or_default();
        metadata.table_mapping = Some(table.to_string());
    });
    COLLECTION_TABLES.write(|c| c.insert(collection, table.to_string()));
}

/// Physical table for a collection, when its model declared `table "name"`.
pub fn get_table_mapping(collection: &str) -> Option<String> {
    COLLECTION_TABLES.read(|c| c.get(collection).cloned())
}

/// Every declared column-aware model as `(class, collection, table)`, plus the
/// document-only declarations it also carries — everything the boot sweep needs
/// to validate a model without re-reading the registry per check.
pub struct ColumnModelDecl {
    pub class_name: String,
    pub collection: String,
    pub table: String,
    pub soft_delete: bool,
    pub encrypted_fields: Vec<String>,
    pub is_sti_subclass: bool,
    pub collection_type: Option<String>,
}

/// Declared column-aware models, for the boot sweep that introspects and
/// validates them before serving traffic.
pub fn all_column_models() -> Vec<ColumnModelDecl> {
    // The collection types are read out first: holding both locks across the
    // sweep is what the guards used to do, but `class_name_to_collection` below
    // re-enters the registry, and one nested lock is enough to reason about.
    let types = COLLECTION_TYPES.read(|types| types.clone());
    MODEL_REGISTRY.read(|registry| {
        registry
            .iter()
            .filter_map(|(class_name, metadata)| {
                let table = metadata.table_mapping.clone()?;
                let collection =
                    crate::interpreter::builtins::model::class_name_to_collection(class_name);
                Some(ColumnModelDecl {
                    class_name: class_name.clone(),
                    soft_delete: metadata.soft_delete,
                    encrypted_fields: names(&metadata.encrypted_fields),
                    is_sti_subclass: is_sti_subclass(class_name),
                    collection_type: types.get(&collection).cloned(),
                    collection,
                    table,
                })
            })
            .collect()
    })
}

/// Connection name for a model class, if declared.
pub fn get_connection_for_class(class_name: &str) -> Option<String> {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .and_then(|m| m.connection_name.clone())
    })
}

/// Connection name for a collection (from any model that registered it).
pub fn get_connection_for_collection(collection: &str) -> Option<String> {
    COLLECTION_CONNECTIONS.read(|c| c.get(collection).cloned())
}

/// Run `f` with the model's database connection active (multi-DB routing).
pub fn run_on_model_connection<T>(class_name: &str, f: impl FnOnce() -> T) -> T {
    match get_connection_for_class(class_name) {
        Some(n) => crate::db::with_connection(&n, f),
        None => f(),
    }
}

/// Run `f` with the collection's database connection active.
pub fn run_on_collection_connection<T>(collection: &str, f: impl FnOnce() -> T) -> T {
    match get_connection_for_collection(collection) {
        Some(n) => crate::db::with_connection(&n, f),
        None => f(),
    }
}

/// The declared SolidB collection type for a collection, if any.
pub fn get_collection_type(collection: &str) -> Option<String> {
    COLLECTION_TYPES.read(|c| c.get(collection).cloned())
}

/// Register an encrypted field for a model (by class) and its collection.
pub fn register_encryption(class_name: &str, field: EncryptedField) {
    fn declare(fields: &mut Vec<EncryptedField>, field: EncryptedField) {
        match fields.iter_mut().find(|known| known.name == field.name) {
            Some(known) => *known = field,
            None => fields.push(field),
        }
    }
    let collection = field.collection.clone();
    write_model_registry(|registry| {
        let metadata = registry.entry(class_name.to_string()).or_default();
        declare(&mut metadata.encrypted_fields, field.clone());
    });
    ENCRYPTED_COLLECTIONS.write(|cols| declare(cols.entry(collection).or_default(), field));
}

fn names(fields: &[EncryptedField]) -> Vec<String> {
    fields.iter().map(|field| field.name.clone()).collect()
}

/// Encrypted field names for a model class (used to decrypt on load).
pub fn get_encrypted_fields(class_name: &str) -> Vec<String> {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| names(&m.encrypted_fields))
            .unwrap_or_default()
    })
}

/// Encrypt the declared `encrypts` fields of `document` in place (string values
/// only). Called from the DB write layer so every standard Model write path
/// (create/save/update) is covered, including inside a transaction.
pub fn encrypt_document_fields(
    collection: &str,
    document: &mut serde_json::Value,
) -> Result<(), String> {
    let Some(fields) = ENCRYPTED_COLLECTIONS.read(|cols| cols.get(collection).cloned()) else {
        return Ok(());
    };
    if let Some(obj) = document.as_object_mut() {
        for field in &fields {
            if let Some(serde_json::Value::String(plaintext)) = obj.get(&field.name) {
                let ciphertext = crate::interpreter::builtins::crypto::encrypt_field(
                    plaintext,
                    &field.bound_to(),
                )?;
                obj.insert(field.name.clone(), serde_json::Value::String(ciphertext));
            }
        }
    }
    Ok(())
}

// Thread-local registry for model classes (used for lazy relation conversion).
thread_local! {
    pub static MODEL_CLASSES: RefCell<HashMap<String, Rc<Class>>> = RefCell::new(HashMap::new());
    /// `enum_field` declarations: model class name → [(field, enum class)].
    /// Thread-local because it holds `Rc<Class>` (registered per worker when the
    /// model's class body runs). Drives enum reconstruction on DB reads.
    pub static ENUM_FIELDS: RefCell<HashMap<String, Vec<EnumFieldBinding>>> =
        RefCell::new(HashMap::new());

    /// `value_field(:total, Amount)`: model → (field, value-object class name).
    /// By name, resolved when a record is read: the value object's file may
    /// load after the model's.
    pub static VALUE_FIELDS: RefCell<HashMap<String, Vec<(String, String)>>> =
        RefCell::new(HashMap::new());
}

thread_local! {
    /// `part_of`: child model → the aggregate root it belongs to.
    pub static PART_OF: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
    /// The model classes whose `transaction` blocks are running, outermost
    /// first (a nested `Root.transaction` joins, but is counted).
    pub static TRANSACTION_ROOTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Set once a model declares `part_of`: until then the write guard is one
/// relaxed load.
pub static AGGREGATES_DECLARED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// `part_of :invoice` on `class_name`.
pub fn register_part_of(class_name: &str, root: &str) {
    AGGREGATES_DECLARED.store(true, std::sync::atomic::Ordering::Relaxed);
    PART_OF.with(|m| {
        m.borrow_mut()
            .insert(class_name.to_string(), root.to_string())
    });
}

/// A write of `class_name`: refused when it is part of an aggregate whose
/// root's `transaction` is not running — an aggregate changes through its
/// root.
pub fn check_aggregate_write(class_name: &str) -> Result<(), String> {
    if !AGGREGATES_DECLARED.load(std::sync::atomic::Ordering::Relaxed) {
        return Ok(());
    }
    let Some(root) = PART_OF.with(|m| m.borrow().get(class_name).cloned()) else {
        return Ok(());
    };
    if TRANSACTION_ROOTS.with(|r| r.borrow().contains(&root)) {
        return Ok(());
    }
    Err(format!(
        "{class_name} is part of the {root} aggregate: change it inside \
         {root}.transaction do … end (deleting a {root} that cascades to it too)"
    ))
}

/// Register a model field as holding a value object (`value_field`). On read
/// the stored hash becomes that value object again; on save anything else
/// is a validation error.
pub fn register_value_field(class_name: &str, field: &str, value_class: &str) {
    VALUE_FIELDS.with(|fields| {
        let mut map = fields.borrow_mut();
        let entry = map.entry(class_name.to_string()).or_default();
        entry.retain(|(name, _)| name != field);
        entry.push((field.to_string(), value_class.to_string()));
    });
}

/// The `value_field`s of `class_name`: (field, value-object class name).
pub fn get_value_fields(class_name: &str) -> Vec<(String, String)> {
    VALUE_FIELDS.with(|fields| fields.borrow().get(class_name).cloned().unwrap_or_default())
}

/// Register a model field as holding values of the given enum class (the
/// `enum_field(:status, Status)` DSL). On read, `json_doc_to_instance` rebuilds
/// the enum from its stored string/object via `build_enum_value`.
pub fn register_enum_field(class_name: &str, field: &str, enum_class: Rc<Class>) {
    ENUM_FIELDS.with(|fields| {
        let mut map = fields.borrow_mut();
        let entry = map.entry(class_name.to_string()).or_default();
        // Re-declaring a field replaces the prior mapping.
        entry.retain(|(name, _)| name != field);
        entry.push((field.to_string(), enum_class));
    });
}

/// The enum fields declared on a model class: [(field, enum class)].
pub fn get_enum_fields(class_name: &str) -> Vec<EnumFieldBinding> {
    ENUM_FIELDS.with(|fields| fields.borrow().get(class_name).cloned().unwrap_or_default())
}

/// Register (or replace, by field) a state machine declared on a model class.
/// Re-declaring the same field overwrites the prior machine.
pub fn set_state_machine(class_name: &str, def: StateMachineDef) {
    write_model_registry(|registry| {
        let metadata = registry.entry(class_name.to_string()).or_default();
        metadata.state_machines.retain(|m| m.field != def.field);
        metadata.state_machines.push(def);
    })
}

/// All state machines declared on a model class.
pub fn get_state_machines(class_name: &str) -> Vec<StateMachineDef> {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| m.state_machines.clone())
            .unwrap_or_default()
    })
}

pub fn register_translation(class_name: &str, field_name: &str) {
    write_model_registry(|registry| {
        let metadata = registry.entry(class_name.to_string()).or_default();
        if !metadata.translated_fields.iter().any(|s| s == field_name) {
            metadata.translated_fields.push(field_name.to_string());
        }
    })
}

pub fn get_translated_fields(class_name: &str) -> Vec<String> {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| m.translated_fields.clone())
            .unwrap_or_default()
    })
}

/// Whether reading `name` on an instance of `class_name` means more than
/// returning the stored field: a declared relation (loaded, or converted from a
/// preloaded hash) or a translated field (read in the current locale). One
/// registry read for both, for the VM's field fast path.
pub fn member_needs_model_resolution(class_name: &str, name: &str) -> bool {
    MODEL_REGISTRY.read(|registry| {
        registry.get(class_name).is_some_and(|m| {
            m.relations.iter().any(|r| r.name == name)
                || m.translated_fields.iter().any(|s| s == name)
        })
    })
}

pub fn is_translated_field(class_name: &str, field_name: &str) -> bool {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| m.translated_fields.iter().any(|s| s == field_name))
            .unwrap_or(false)
    })
}

pub fn get_or_create_metadata(class_name: &str) -> ModelMetadata {
    MODEL_REGISTRY.read(|registry| registry.get(class_name).cloned().unwrap_or_default())
}

pub fn update_metadata(class_name: &str, metadata: ModelMetadata) {
    write_model_registry(|registry| {
        registry.insert(class_name.to_string(), metadata);
    })
}

/// Declare the whitelist of attributes accepted by mass-assign on this
/// model. Each call replaces the previous list (re-declaring is OK; the
/// last declaration wins). Pass an empty list to lock down the model
/// completely (`Model.create({...})` will then drop every key).
pub fn register_accessible_attributes(class_name: &str, fields: Vec<String>) {
    write_model_registry(|registry| {
        let metadata = registry.entry(class_name.to_string()).or_default();
        metadata.accessible_attributes = Some(fields);
    })
}

/// `None` means the model never called `attr_accessible(...)` and falls
/// back to the legacy "all fields writable" behaviour. Returning the cloned
/// list is fine — it's typically a handful of strings, so cloning beats
/// keeping a long-lived read lock across the filter loop.
pub fn get_accessible_attributes(class_name: &str) -> Option<Vec<String>> {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .and_then(|m| m.accessible_attributes.clone())
    })
}

/// Whether the model declared `optimistic_lock`.
pub fn is_optimistic_lock(class_name: &str) -> bool {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| m.optimistic_lock)
            .unwrap_or(false)
    })
}

pub fn is_soft_delete(class_name: &str) -> bool {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| m.soft_delete)
            .unwrap_or(false)
    })
}

/// The `edge` declaration on a model class, if any.
pub fn get_edge_spec(class_name: &str) -> Option<EdgeSpec> {
    MODEL_REGISTRY.read(|registry| registry.get(class_name).and_then(|m| m.edge.clone()))
}

/// `edge`, `timeseries` and `columnar` are SoliDB's: on a SQL connection such
/// a model's rows are ordinary ones (no retention, no traversal). Said once per
/// class, at its first `create`.
pub fn warn_ordinary_rows(class_name: &str) {
    static SAID: std::sync::Mutex<std::collections::BTreeSet<String>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let Some(feature) = MODEL_REGISTRY.read(|registry| {
        let model = registry.get(class_name)?;
        if model.edge.is_some() {
            Some("edge")
        } else if model.timeseries.is_some() {
            Some("timeseries")
        } else if model.columnar.is_some() {
            Some("columnar")
        } else {
            None
        }
    }) else {
        return;
    };
    if !run_on_model_connection(class_name, crate::db::is_sql) {
        return;
    }
    let first = SAID
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(class_name.to_string());
    if first {
        eprintln!(
            "[model] {class_name}: `{feature}` is SoliDB-only, its rows on this SQL connection \
             are ordinary ones"
        );
    }
}

pub fn is_edge_model(class_name: &str) -> bool {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| m.edge.is_some())
            .unwrap_or(false)
    })
}

/// The `timeseries` declaration on a model class, if any.
pub fn get_timeseries_spec(class_name: &str) -> Option<TimeseriesSpec> {
    MODEL_REGISTRY.read(|registry| registry.get(class_name).and_then(|m| m.timeseries.clone()))
}

/// Mark a model as columnar (the `columnar` DSL). Keeps any columns already
/// declared; sets/replaces the compression option.
pub fn set_columnar(class_name: &str, compression: Option<String>) {
    write_model_registry(|registry| {
        let metadata = registry.entry(class_name.to_string()).or_default();
        let schema = metadata.columnar.get_or_insert_with(Default::default);
        schema.compression = compression;
    })
}

/// Add (or replace, by name) a `column` declaration on a columnar model.
pub fn add_columnar_column(class_name: &str, def: ColumnarColumnDef) {
    write_model_registry(|registry| {
        let metadata = registry.entry(class_name.to_string()).or_default();
        let schema = metadata.columnar.get_or_insert_with(Default::default);
        schema.columns.retain(|c| c.name != def.name);
        schema.columns.push(def);
    })
}

/// Register (replace-by-name) a vector index declaration.
pub fn add_vector_index(class_name: &str, def: VectorIndexDef) {
    write_model_registry(|registry| {
        let metadata = registry.entry(class_name.to_string()).or_default();
        metadata.vector_indexes.retain(|d| d.name != def.name);
        metadata.vector_indexes.push(def);
    })
}

/// The declared vector index covering `field`, if any.
pub fn get_vector_index_for_field(class_name: &str, field: &str) -> Option<VectorIndexDef> {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .and_then(|m| m.vector_indexes.iter().find(|d| d.field == field).cloned())
    })
}

/// All declared vector indexes for a class.
pub fn get_vector_indexes(class_name: &str) -> Vec<VectorIndexDef> {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| m.vector_indexes.clone())
            .unwrap_or_default()
    })
}

pub fn add_fulltext_index(class_name: &str, def: FulltextIndexDef) {
    write_model_registry(|registry| {
        let metadata = registry.entry(class_name.to_string()).or_default();
        metadata.fulltext_indexes.retain(|d| d.name != def.name);
        metadata.fulltext_indexes.push(def);
    })
}

pub fn get_fulltext_indexes(class_name: &str) -> Vec<FulltextIndexDef> {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| m.fulltext_indexes.clone())
            .unwrap_or_default()
    })
}

pub fn add_geo_index(class_name: &str, def: GeoIndexDef) {
    write_model_registry(|registry| {
        let metadata = registry.entry(class_name.to_string()).or_default();
        metadata.geo_indexes.retain(|d| d.name != def.name);
        metadata.geo_indexes.push(def);
    })
}

pub fn get_geo_indexes(class_name: &str) -> Vec<GeoIndexDef> {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| m.geo_indexes.clone())
            .unwrap_or_default()
    })
}

pub fn add_secondary_index(class_name: &str, def: SecondaryIndexDef) {
    write_model_registry(|registry| {
        let metadata = registry.entry(class_name.to_string()).or_default();
        metadata.secondary_indexes.retain(|d| d.name != def.name);
        metadata.secondary_indexes.push(def);
    })
}

/// Snapshot of every model's declared indexes, keyed by collection — the
/// input to `sync_declared_indexes`.
#[allow(clippy::type_complexity)]
pub fn all_declared_indexes() -> Vec<(
    String,
    Vec<SecondaryIndexDef>,
    Vec<VectorIndexDef>,
    Vec<FulltextIndexDef>,
    Vec<GeoIndexDef>,
)> {
    // `class_name_to_collection` reads the registry again, from inside this
    // closure — a nested read, exactly as it was under the old guard.
    MODEL_REGISTRY.read(|registry| {
        registry
            .iter()
            .filter(|(_, m)| {
                !m.secondary_indexes.is_empty()
                    || !m.vector_indexes.is_empty()
                    || !m.fulltext_indexes.is_empty()
                    || !m.geo_indexes.is_empty()
            })
            .map(|(class_name, m)| {
                (
                    crate::interpreter::builtins::model::class_name_to_collection(class_name),
                    m.secondary_indexes.clone(),
                    m.vector_indexes.clone(),
                    m.fulltext_indexes.clone(),
                    m.geo_indexes.clone(),
                )
            })
            .collect()
    })
}

pub fn is_columnar_model(class_name: &str) -> bool {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| m.columnar.is_some())
            .unwrap_or(false)
    })
}

pub fn get_columnar_schema(class_name: &str) -> Option<ColumnarSchemaDef> {
    MODEL_REGISTRY.read(|registry| registry.get(class_name).and_then(|m| m.columnar.clone()))
}

pub fn is_timeseries_model(class_name: &str) -> bool {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| m.timeseries.is_some())
            .unwrap_or(false)
    })
}

thread_local! {
    /// STI: child model class name → its model superclass name (a user model,
    /// never `Model` itself). Populated at class registration; a model that
    /// inherits from another model shares its base's collection and copies
    /// its metadata down (Rails single-table inheritance, per-collection).
    static STI_PARENTS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

/// The STI parent of a class, when it has one.
pub fn sti_parent(class_name: &str) -> Option<String> {
    STI_PARENTS.with(|m| m.borrow().get(class_name).cloned())
}

/// Is this class an STI subclass (a model inheriting from another model)?
pub fn is_sti_subclass(class_name: &str) -> bool {
    STI_PARENTS.with(|m| m.borrow().contains_key(class_name))
}

/// Is this class the base of an STI hierarchy — i.e. does some other model
/// inherit from it? Used to reserve the `type` discriminator against mass
/// assignment: a client that can set `type` on the base collection makes its
/// row hydrate as a subclass it was never entitled to.
pub fn is_sti_base(class_name: &str) -> bool {
    STI_PARENTS.with(|m| m.borrow().values().any(|parent| parent == class_name))
}

/// The root of a class's STI hierarchy: the ancestor whose superclass is
/// `Model` itself. Non-STI classes are their own base.
pub fn sti_base(class_name: &str) -> String {
    let mut current = class_name.to_string();
    loop {
        match sti_parent(&current) {
            Some(parent) => current = parent,
            None => return current,
        }
    }
}

/// The `type` discriminator values a query on `class_name` matches: the
/// class itself plus every transitive STI descendant.
pub fn sti_type_names(class_name: &str) -> Vec<String> {
    let mut names = vec![class_name.to_string()];
    let mut i = 0;
    STI_PARENTS.with(|m| {
        let map = m.borrow();
        while i < names.len() {
            for (child, parent) in map.iter() {
                if *parent == names[i] && !names.contains(child) {
                    names.push(child.clone());
                }
            }
            i += 1;
        }
    });
    names
}

/// Register a model class for lazy relation conversion.
/// Called when model classes are set up.
pub fn register_model_class(class_name: &str, class: Rc<Class>) {
    // The class body about to run makes the declaration anew.
    super::tenant_guard::forget_class(class_name);
    // STI: a model inheriting from another user model. Record the parent
    // link and copy the parent's metadata down — the child's own class-body
    // DSL runs *after* this registration and appends on top, so declaration
    // order gives Rails semantics (parent rules first, child refinements
    // after). Re-registration (hot reload) re-copies, so the child never
    // stacks duplicates.
    if let Some(parent) = class
        .superclass
        .as_ref()
        .filter(|sc| sc.name != "Model" && sc.is_model_subclass())
    {
        STI_PARENTS.with(|m| {
            m.borrow_mut()
                .insert(class_name.to_string(), parent.name.clone());
        });

        // Read released before `copy_rule_conditions`, which re-enters the
        // registry to write the child's rules.
        let parent_meta = MODEL_REGISTRY.read(|registry| registry.get(&parent.name).cloned());
        if let Some(meta) = parent_meta {
            super::validation::copy_rule_conditions(&parent.name, class_name, &meta.validations);
            write_model_registry(|registry| registry.insert(class_name.to_string(), meta));
        } else {
            write_model_registry(|registry| registry.remove(class_name));
        }
        super::scopes::copy_scopes(&parent.name, class_name);
        super::state_machine::copy_closures(&parent.name, class_name);
    }

    MODEL_CLASSES.with(|classes: &RefCell<HashMap<String, Rc<Class>>>| {
        classes.borrow_mut().insert(class_name.to_string(), class);
    });
}

/// Get a model class by name. Returns None if not registered.
pub fn get_model_class(class_name: &str) -> Option<Rc<Class>> {
    MODEL_CLASSES.with(|classes: &RefCell<HashMap<String, Rc<Class>>>| {
        classes.borrow().get(class_name).cloned()
    })
}

/// Clear all registered model classes. Used during hot reload.
pub fn clear_model_classes() {
    MODEL_CLASSES.with(|classes: &RefCell<HashMap<String, Rc<Class>>>| {
        classes.borrow_mut().clear();
    });
    STI_PARENTS.with(|m| m.borrow_mut().clear());
    ENUM_FIELDS.with(|fields| fields.borrow_mut().clear());
    VALUE_FIELDS.with(|fields| fields.borrow_mut().clear());
    PART_OF.with(|m| m.borrow_mut().clear());
    super::tenant_guard::clear();
    super::state_machine::clear();
}

/// Clear all model registries (MODEL_REGISTRY and MODEL_CLASSES). Used during hot reload.
pub fn clear_all_model_registries() {
    write_model_registry(|registry| registry.clear());
    COLLECTION_TYPES.write(|c| c.clear());
    COLLECTION_TABLES.write(|c| c.clear());
    // Cached table shapes belong to the mappings just dropped.
    crate::db::introspect::clear_schema_cache();
    ENUM_FIELDS.with(|fields| fields.borrow_mut().clear());
    VALUE_FIELDS.with(|fields| fields.borrow_mut().clear());
    PART_OF.with(|m| m.borrow_mut().clear());
    STI_PARENTS.with(|m| m.borrow_mut().clear());
    MODEL_CLASSES.with(|classes: &RefCell<HashMap<String, Rc<Class>>>| {
        classes.borrow_mut().clear();
    });
    super::tenant_guard::clear();
    super::state_machine::clear();
}

#[cfg(test)]
mod encryption_tests {
    use super::*;

    fn declare(class: &str, collection: &str, field: &str, bound_as: Option<&str>) {
        let field = EncryptedField {
            name: field.to_string(),
            collection: collection.to_string(),
            bound_as: bound_as.map(str::to_string),
        };
        register_encryption(class, field);
    }

    #[test]
    fn registers_encrypts_and_round_trips_a_document() {
        std::env::set_var("SOLI_ENCRYPTION_KEY", "unit-test-key-please-rotate");
        declare("EncTestUser", "enc_test_users", "ssn", None);
        assert_eq!(get_encrypted_fields("EncTestUser"), vec!["ssn".to_string()]);

        let mut doc = serde_json::json!({ "ssn": "123-45-6789", "name": "Bob" });
        encrypt_document_fields("enc_test_users", &mut doc).unwrap();

        let stored = doc["ssn"].as_str().unwrap();
        assert_ne!(stored, "123-45-6789", "ssn should be encrypted at rest");
        assert_eq!(doc["name"], "Bob", "non-encrypted field is untouched");

        let decrypted =
            crate::interpreter::builtins::crypto::decrypt_field(stored, "enc_test_users.ssn")
                .unwrap();
        assert_eq!(decrypted, "123-45-6789", "decrypts back to plaintext");
    }

    /// A model is declared again at each reload, and by a subclass: a field
    /// encrypted twice is not what `decrypt` gives back.
    #[test]
    fn a_field_declared_again_is_encrypted_once() -> Result<(), String> {
        use crate::interpreter::builtins::crypto::decrypt_field;
        std::env::set_var("SOLI_ENCRYPTION_KEY", "unit-test-key-please-rotate");
        for field in ["ssn", "iban", "ssn", "iban"] {
            declare("EncTestTwice", "enc_test_twice", field, None);
        }
        assert_eq!(get_encrypted_fields("EncTestTwice"), ["ssn", "iban"]);

        let mut doc = serde_json::json!({ "ssn": "123", "iban": "FR76", "age": 4 });
        encrypt_document_fields("enc_test_twice", &mut doc)?;
        for (field, plain) in [("ssn", "123"), ("iban", "FR76")] {
            let stored = doc[field].as_str().ok_or("not a string")?;
            assert_ne!(stored, plain);
            assert_eq!(
                decrypt_field(stored, &format!("enc_test_twice.{field}"))?,
                plain
            );
        }
        assert_eq!(doc["age"], 4);
        Ok(())
    }

    #[test]
    fn unencrypted_collection_is_left_alone() {
        let mut doc = serde_json::json!({ "x": "plain" });
        encrypt_document_fields("collection_with_no_encrypts", &mut doc).unwrap();
        assert_eq!(doc["x"], "plain");
    }
}
