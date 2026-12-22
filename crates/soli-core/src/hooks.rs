//! Host runtime hooks installed by `solilang` so `soli-core` (`Value`,
//! `Environment`, `error::suggest`) can invoke domain/model/XML/builtin
//! semantics without depending on those crates.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;

use crate::error::suggest::MethodDef;
use crate::interpreter::value::{DeferredCell, Instance, Value};
use crate::opaque::OpaqueCell;

/// Callbacks supplied by the host runtime (`solilang`).
#[derive(Clone, Copy)]
pub struct CoreHooks {
    pub is_shadowable_builtin: fn(&str) -> bool,
    pub xml_display: fn(&Instance) -> Option<String>,
    pub xml_eq: fn(&Instance, &Instance) -> Option<bool>,
    pub xml_takes_block: fn(&str) -> bool,
    pub domain_value_objects_declared: fn() -> bool,
    pub domain_hydrate: fn(&str, &Value) -> Option<Value>,
    pub domain_value_objects_equal: fn(&Instance, &Instance) -> bool,
    pub domain_value_fields: fn(&Instance) -> Vec<(String, Value)>,
    pub batch_force: fn(&Rc<RefCell<DeferredCell>>) -> Result<Value, String>,
    pub batch_flush_current: fn(),
    pub model_registry_generation: fn() -> u64,
    /// The members a read resolves through the model, and whether the model
    /// declares a state machine.
    pub model_members_needing_resolution: fn(&str) -> (Vec<String>, bool),
    pub known_primitive_methods: fn(&str) -> &'static [MethodDef],
    pub query_builder_display: fn(&OpaqueCell) -> String,
    pub image_plan_display: fn(&OpaqueCell) -> String,
}

static HOOKS: OnceLock<CoreHooks> = OnceLock::new();

/// Install host runtime hooks. First call wins.
pub fn set(hooks: CoreHooks) {
    let _ = HOOKS.set(hooks);
}

#[inline]
pub(crate) fn is_shadowable_builtin(name: &str) -> bool {
    HOOKS.get().is_some_and(|h| (h.is_shadowable_builtin)(name))
}

#[inline]
pub(crate) fn xml_display(inst: &Instance) -> Option<String> {
    HOOKS.get().and_then(|h| (h.xml_display)(inst))
}

#[inline]
pub(crate) fn xml_eq(a: &Instance, b: &Instance) -> Option<bool> {
    HOOKS.get().and_then(|h| (h.xml_eq)(a, b))
}

#[inline]
pub(crate) fn xml_takes_block(name: &str) -> bool {
    HOOKS.get().is_some_and(|h| (h.xml_takes_block)(name))
}

#[inline]
pub(crate) fn domain_value_objects_declared() -> bool {
    HOOKS
        .get()
        .is_some_and(|h| (h.domain_value_objects_declared)())
}

#[inline]
pub(crate) fn domain_hydrate(class_name: &str, fields: &Value) -> Option<Value> {
    HOOKS
        .get()
        .and_then(|h| (h.domain_hydrate)(class_name, fields))
}

#[inline]
pub(crate) fn domain_value_objects_equal(a: &Instance, b: &Instance) -> bool {
    HOOKS
        .get()
        .is_some_and(|h| (h.domain_value_objects_equal)(a, b))
}

#[inline]
pub(crate) fn domain_value_fields(inst: &Instance) -> Vec<(String, Value)> {
    HOOKS
        .get()
        .map(|h| (h.domain_value_fields)(inst))
        .unwrap_or_default()
}

#[inline]
pub(crate) fn batch_force(cell: &Rc<RefCell<DeferredCell>>) -> Result<Value, String> {
    match HOOKS.get() {
        Some(h) => (h.batch_force)(cell),
        None => Err("batch loader hook not installed".to_string()),
    }
}

#[inline]
pub(crate) fn batch_flush_current() {
    if let Some(h) = HOOKS.get() {
        (h.batch_flush_current)();
    }
}

#[inline]
pub(crate) fn model_registry_generation() -> u64 {
    HOOKS
        .get()
        .map(|h| (h.model_registry_generation)())
        .unwrap_or(0)
}

#[inline]
pub(crate) fn model_members_needing_resolution(class_name: &str) -> (Vec<String>, bool) {
    HOOKS
        .get()
        .map(|h| (h.model_members_needing_resolution)(class_name))
        .unwrap_or_default()
}

#[inline]
pub(crate) fn known_primitive_methods(key: &str) -> &'static [MethodDef] {
    HOOKS
        .get()
        .map(|h| (h.known_primitive_methods)(key))
        .unwrap_or(&[])
}

#[inline]
pub(crate) fn query_builder_display(qb: &OpaqueCell) -> String {
    HOOKS
        .get()
        .map(|h| (h.query_builder_display)(qb))
        .unwrap_or_else(|| "<QueryBuilder>".to_string())
}

#[inline]
pub(crate) fn image_plan_display(plan: &OpaqueCell) -> String {
    HOOKS
        .get()
        .map(|h| (h.image_plan_display)(plan))
        .unwrap_or_else(|| "<ImagePlan>".to_string())
}
