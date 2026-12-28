//! A map in two layers: entries shared by every copy, and the copy's own.
//!
//! `soli check` declares the whole application before each of its files. With
//! the declarations in the shared layer, a new checker starts from them
//! without declaring them again, and what a file declares stays its own.

use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct Layered<V> {
    shared: Arc<HashMap<String, V>>,
    own: HashMap<String, V>,
}

impl<V> Default for Layered<V> {
    fn default() -> Self {
        Self {
            shared: Default::default(),
            own: HashMap::new(),
        }
    }
}

impl<V> Layered<V> {
    pub fn get(&self, key: &str) -> Option<&V> {
        self.own.get(key).or_else(|| self.shared.get(key))
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Put `value` in the own layer, over a shared entry of that key.
    pub fn insert(&mut self, key: String, value: V) {
        self.own.insert(key, value);
    }

    /// The own entries alone.
    pub(crate) fn into_own(self) -> HashMap<String, V> {
        self.own
    }

    /// Every key, once.
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.own.keys().chain(
            self.shared
                .keys()
                .filter(|key| !self.own.contains_key(*key)),
        )
    }
}

impl<V: Clone> Layered<V> {
    /// The entry to change in place: a shared one is copied to the own layer
    /// first.
    pub fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        if !self.own.contains_key(key) {
            let shared = self.shared.get(key)?.clone();
            self.own.insert(key.to_string(), shared);
        }
        self.own.get_mut(key)
    }

    /// Move the own entries to the shared layer: a clone made from here on
    /// copies none of them.
    pub fn share(&mut self) {
        if self.own.is_empty() {
            return;
        }
        let own = std::mem::take(&mut self.own);
        Arc::make_mut(&mut self.shared).extend(own);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(map: &Layered<i32>) -> Vec<(String, i32)> {
        let mut out: Vec<(String, i32)> = map
            .keys()
            .filter_map(|key| map.get(key).map(|value| (key.clone(), *value)))
            .collect();
        out.sort();
        out
    }

    #[test]
    fn a_copy_writes_over_the_shared_entries_and_leaves_them() {
        let mut base = Layered::default();
        base.insert("a".to_string(), 1);
        base.insert("b".to_string(), 2);
        base.share();
        let mut copy = base.clone();
        copy.insert("a".to_string(), 10);
        copy.insert("c".to_string(), 3);
        if let Some(b) = copy.get_mut("b") {
            *b = 20;
        }
        assert_eq!(copy.get_mut("nowhere"), None);
        let pairs = |list: &[(&str, i32)]| {
            list.iter()
                .map(|(key, value)| (key.to_string(), *value))
                .collect::<Vec<_>>()
        };
        assert_eq!(sorted(&copy), pairs(&[("a", 10), ("b", 20), ("c", 3)]));
        assert_eq!(sorted(&base), pairs(&[("a", 1), ("b", 2)]));
        assert!(copy.contains_key("c") && !base.contains_key("c"));
    }

    #[test]
    fn sharing_twice_keeps_the_latest_entry() {
        let mut map = Layered::default();
        map.insert("a".to_string(), 1);
        map.share();
        map.insert("a".to_string(), 2);
        map.share();
        assert_eq!(sorted(&map.clone()), [("a".to_string(), 2)]);
    }
}
