//! Sources of top-level variables (`{n}`, `{y}`, …).

use std::collections::HashMap;

use crate::value::Value;

/// Resolves top-level names of an expression. This is the port between the format engine
/// and whatever knows about media (episodes, movies, media info, files).
pub trait Bindings {
    /// The value bound to `name`, or `None` if it is undefined.
    fn get(&self, name: &str) -> Option<Value>;
}

/// Simple in-memory bindings.
#[derive(Debug, Clone, Default)]
pub struct MapBindings {
    values: HashMap<String, Value>,
}

impl MapBindings {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, name: impl Into<String>, value: impl Into<Value>) -> Self {
        self.insert(name, value);
        self
    }

    pub fn insert(&mut self, name: impl Into<String>, value: impl Into<Value>) {
        self.values.insert(name.into(), value.into());
    }
}

impl Bindings for MapBindings {
    fn get(&self, name: &str) -> Option<Value> {
        self.values.get(name).cloned()
    }
}

/// Chains several sources; the first source that defines a name wins.
#[derive(Default)]
pub struct CompositeBindings {
    sources: Vec<Box<dyn Bindings + Send + Sync>>,
}

impl CompositeBindings {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, source: impl Bindings + Send + Sync + 'static) -> Self {
        self.sources.push(Box::new(source));
        self
    }

    pub fn len(&self) -> usize {
        self.sources.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }
}

impl Bindings for CompositeBindings {
    fn get(&self, name: &str) -> Option<Value> {
        self.sources.iter().find_map(|s| s.get(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_bindings_get_and_insert() {
        let mut b = MapBindings::new().with("n", "Firefly");
        b.insert("y", 2002);
        assert_eq!(b.get("n").unwrap(), Value::from("Firefly"));
        assert_eq!(b.get("y").unwrap(), Value::Int(2002));
        assert_eq!(b.get("x"), None);
    }

    #[test]
    fn composite_first_source_wins() {
        let c = CompositeBindings::new()
            .with(MapBindings::new().with("n", "first"))
            .with(MapBindings::new().with("n", "second").with("y", 1));
        assert_eq!(c.len(), 2);
        assert!(!c.is_empty());
        assert_eq!(c.get("n").unwrap(), Value::from("first"));
        assert_eq!(c.get("y").unwrap(), Value::Int(1));
        assert_eq!(c.get("z"), None);
    }

    #[test]
    fn empty_composite() {
        let c = CompositeBindings::new();
        assert!(c.is_empty());
        assert_eq!(c.get("n"), None);
    }
}
