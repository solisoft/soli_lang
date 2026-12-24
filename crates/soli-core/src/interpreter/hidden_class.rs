//! Hidden Classes (Shapes) for objects - enables inline caching and fast property access.

use crate::interpreter::{HiddenClassId, SymbolId, Value, INLINE_CACHE};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, RwLock};

pub static HIDDEN_CLASS_REGISTRY: LazyLock<HiddenClassRegistry> =
    LazyLock::new(HiddenClassRegistry::new);

#[derive(Debug, Clone)]
pub struct HiddenClass {
    pub id: HiddenClassId,
    pub parent_id: Option<HiddenClassId>,
    pub property_offsets: HashMap<SymbolId, usize>,
    pub property_count: usize,
    pub transition_map: HashMap<SymbolId, HiddenClassId>,
    pub is_sealed: bool,
}

impl HiddenClass {
    pub fn new(id: HiddenClassId, parent_id: Option<HiddenClassId>) -> Self {
        Self {
            id,
            parent_id,
            property_offsets: HashMap::new(),
            property_count: 0,
            transition_map: HashMap::new(),
            is_sealed: false,
        }
    }

    pub fn get_property_offset(
        &self,
        symbol_id: SymbolId,
        registry: &HiddenClassRegistry,
    ) -> Option<usize> {
        if let Some(offset) = self.property_offsets.get(&symbol_id) {
            Some(*offset)
        } else if let Some(parent_id) = self.parent_id {
            registry
                .get(parent_id)
                .and_then(|hc| hc.get_property_offset(symbol_id, registry))
        } else {
            None
        }
    }

    pub fn has_property(&self, symbol_id: SymbolId, registry: &HiddenClassRegistry) -> bool {
        self.property_offsets.contains_key(&symbol_id)
            || self
                .parent_id
                .and_then(|pid| {
                    registry
                        .get(pid)
                        .map(|hc| hc.has_property(symbol_id, registry))
                })
                .unwrap_or(false)
    }

    pub fn total_property_count(&self, registry: &HiddenClassRegistry) -> usize {
        let parent_count = self
            .parent_id
            .and_then(|pid| registry.get(pid))
            .map(|hc| hc.total_property_count(registry))
            .unwrap_or(0);
        self.property_count + parent_count
    }
}

#[derive(Debug)]
pub struct HiddenClassRegistry {
    classes: RwLock<HashMap<HiddenClassId, Arc<HiddenClass>>>,
    transitions: RwLock<HashMap<(HiddenClassId, SymbolId), HiddenClassId>>,
    root_id: HiddenClassId,
}

impl HiddenClassRegistry {
    fn new() -> Self {
        let root_id = HiddenClassId(0);
        let mut classes = HashMap::new();
        classes.insert(root_id, Arc::new(HiddenClass::new(root_id, None)));
        Self {
            classes: RwLock::new(classes),
            transitions: RwLock::new(HashMap::new()),
            root_id,
        }
    }

    pub fn get(&self, id: HiddenClassId) -> Option<Arc<HiddenClass>> {
        self.classes.read().unwrap().get(&id).cloned()
    }

    pub fn root(&self) -> HiddenClassId {
        self.root_id
    }

    pub fn add_property(
        &self,
        current_id: HiddenClassId,
        symbol_id: SymbolId,
    ) -> (HiddenClassId, usize) {
        {
            let transitions = self.transitions.read().unwrap();
            if let Some(&new_id) = transitions.get(&(current_id, symbol_id)) {
                let classes = self.classes.read().unwrap();
                if let Some(new_class) = classes.get(&new_id) {
                    if let Some(&offset) = new_class.property_offsets.get(&symbol_id) {
                        return (new_id, offset);
                    }
                }
            }
        }

        // Consistent lock order: transitions -> classes (matches read path above).
        let mut transitions = self.transitions.write().unwrap();
        let mut classes = self.classes.write().unwrap();

        if let Some(&new_id) = transitions.get(&(current_id, symbol_id)) {
            if let Some(new_class) = classes.get(&new_id) {
                if let Some(&offset) = new_class.property_offsets.get(&symbol_id) {
                    return (new_id, offset);
                }
            }
        }

        let current_class = Arc::clone(classes.get(&current_id).unwrap());
        let total_props = {
            let mut count = 0usize;
            let mut cur = Some(current_id);
            let mut steps = 0usize;
            while let Some(cid) = cur {
                if steps >= 1024 {
                    break;
                }
                steps += 1;
                if let Some(hc) = classes.get(&cid) {
                    count += hc.property_count;
                    cur = hc.parent_id;
                } else {
                    break;
                }
            }
            count
        };
        if current_class.is_sealed {
            return (current_id, total_props);
        }

        let new_id = INLINE_CACHE.new_hidden_class_id();
        let new_offset = total_props;

        let mut new_class = HiddenClass::new(new_id, Some(current_id));
        new_class.property_offsets = current_class.property_offsets.clone();
        new_class.property_offsets.insert(symbol_id, new_offset);
        new_class.property_count = current_class.property_count + 1;
        new_class.transition_map = current_class.transition_map.clone();

        classes.insert(new_id, Arc::new(new_class));
        transitions.insert((current_id, symbol_id), new_id);

        (new_id, new_offset)
    }

    pub fn seal(&self, id: HiddenClassId) {
        let mut classes = self.classes.write().unwrap();
        if let Some(class) = classes.get(&id) {
            let mut updated = (**class).clone();
            updated.is_sealed = true;
            classes.insert(id, Arc::new(updated));
        }
    }
}

#[derive(Debug, Clone)]
pub struct HiddenClassObject {
    pub hidden_class_id: HiddenClassId,
    pub fields: Vec<(SymbolId, Value)>,
}

impl Default for HiddenClassObject {
    fn default() -> Self {
        Self::new()
    }
}

impl HiddenClassObject {
    pub fn new() -> Self {
        Self {
            hidden_class_id: HIDDEN_CLASS_REGISTRY.root(),
            fields: Vec::new(),
        }
    }

    pub fn get(&self, symbol_id: SymbolId) -> Option<&Value> {
        if let Some(offset) = HIDDEN_CLASS_REGISTRY
            .get(self.hidden_class_id)
            .and_then(|hc| hc.get_property_offset(symbol_id, &HIDDEN_CLASS_REGISTRY))
        {
            if offset < self.fields.len() {
                return self.fields.get(offset).map(|(_, v)| v);
            }
        }
        self.fields
            .iter()
            .find(|(s, _)| *s == symbol_id)
            .map(|(_, v)| v)
    }

    pub fn set(&mut self, symbol_id: SymbolId, value: Value) {
        if let Some(offset) = HIDDEN_CLASS_REGISTRY
            .get(self.hidden_class_id)
            .and_then(|hc| hc.get_property_offset(symbol_id, &HIDDEN_CLASS_REGISTRY))
        {
            if offset < self.fields.len() && self.fields[offset].0 == symbol_id {
                self.fields[offset].1 = value;
                return;
            }
        }

        let (new_id, new_offset) =
            HIDDEN_CLASS_REGISTRY.add_property(self.hidden_class_id, symbol_id);
        self.hidden_class_id = new_id;

        while self.fields.len() <= new_offset {
            self.fields.push((symbol_id, Value::Null));
        }

        self.fields[new_offset] = (symbol_id, value);
    }

    pub fn hidden_class_id(&self) -> HiddenClassId {
        self.hidden_class_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::get_symbol;

    #[test]
    fn test_hidden_class_property_lookup() {
        let registry = HiddenClassRegistry::new();
        let (id, _) = registry.add_property(registry.root(), get_symbol("test"));

        let class = registry.get(id).unwrap();
        assert!(class.has_property(get_symbol("test"), &registry));
        assert_eq!(
            class.get_property_offset(get_symbol("test"), &registry),
            Some(0)
        );
    }
}
