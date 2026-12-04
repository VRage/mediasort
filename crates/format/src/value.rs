//! Dynamic value model of the expression language (Groovy-like semantics).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

/// A dynamic object exposing named properties (a Groovy object or map in FileBot).
pub trait Object: fmt::Debug + Send + Sync {
    /// Returns the property, or `None` if the object has no such property.
    fn property(&self, name: &str) -> Option<Value>;
    /// String representation used when the object is rendered.
    fn display(&self) -> String;
}

/// A runtime value.
#[derive(Debug, Clone)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<Value>),
    /// A regex literal `/…/`.
    Pattern(String),
    Object(Arc<dyn Object>),
}

impl Value {
    pub fn object(object: impl Object + 'static) -> Self {
        Value::Object(Arc::new(object))
    }

    /// Human-readable type name for error messages.
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Bool(_) => "Boolean",
            Value::Int(_) => "Integer",
            Value::Float(_) => "Decimal",
            Value::Str(_) => "String",
            Value::List(_) => "List",
            Value::Pattern(_) => "Pattern",
            Value::Object(_) => "Object",
        }
    }

    /// Groovy truth: false, 0, empty string and empty list are false.
    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Bool(b) => *b,
            Value::Int(i) => *i != 0,
            Value::Float(f) => *f != 0.0,
            Value::Str(s) | Value::Pattern(s) => !s.is_empty(),
            Value::List(l) => !l.is_empty(),
            Value::Object(_) => true,
        }
    }

    /// Empty string or empty list.
    pub fn is_empty(&self) -> bool {
        match self {
            Value::Str(s) => s.is_empty(),
            Value::List(l) => l.is_empty(),
            _ => false,
        }
    }

    pub fn is_number(&self) -> bool {
        matches!(self, Value::Int(_) | Value::Float(_))
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Bool(b) => write!(f, "{b}"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Float(x) if x.is_finite() && x.fract() == 0.0 => write!(f, "{x:.1}"),
            Value::Float(x) => write!(f, "{x}"),
            Value::Str(s) | Value::Pattern(s) => f.write_str(s),
            Value::List(items) => {
                f.write_str("[")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{item}")?;
                }
                f.write_str("]")
            }
            Value::Object(o) => f.write_str(&o.display()),
        }
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Str(a), Value::Str(b)) | (Value::Pattern(a), Value::Pattern(b)) => a == b,
            (Value::List(a), Value::List(b)) => a == b,
            (Value::Object(a), Value::Object(b)) => Arc::ptr_eq(a, b) || a.display() == b.display(),
            (a, b) => matches!((a.as_f64(), b.as_f64()), (Some(x), Some(y)) if x == y),
        }
    }
}

macro_rules! from_int {
    ($($t:ty),*) => {
        $(impl From<$t> for Value {
            fn from(v: $t) -> Self {
                Value::Int(v as i64)
            }
        })*
    };
}
from_int!(i8, i16, i32, i64, u8, u16, u32, u64, usize);

impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Value::Float(v)
    }
}

impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Value::Bool(v)
    }
}

impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Value::Str(v.to_string())
    }
}

impl From<String> for Value {
    fn from(v: String) -> Self {
        Value::Str(v)
    }
}

impl From<Vec<Value>> for Value {
    fn from(v: Vec<Value>) -> Self {
        Value::List(v)
    }
}

/// A generic map-like [`Object`]. Property lookup falls back to case-insensitive matching,
/// like FileBot's media info maps (`audio.language` finds `Language`).
#[derive(Debug, Clone, Default)]
pub struct Record {
    display: Option<String>,
    fields: BTreeMap<String, Value>,
}

impl Record {
    pub fn new() -> Self {
        Self::default()
    }

    /// Overrides the default `[key:value, …]` rendering.
    pub fn with_display(mut self, display: impl Into<String>) -> Self {
        self.display = Some(display.into());
        self
    }

    pub fn with(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.fields.insert(key.into(), value.into());
        self
    }

    /// Adds the field only if a value is present.
    pub fn with_opt<V: Into<Value>>(self, key: impl Into<String>, value: Option<V>) -> Self {
        match value {
            Some(v) => self.with(key, v),
            None => self,
        }
    }
}

impl Object for Record {
    fn property(&self, name: &str) -> Option<Value> {
        self.fields.get(name).cloned().or_else(|| {
            self.fields
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.clone())
        })
    }

    fn display(&self) -> String {
        if let Some(d) = &self.display {
            return d.clone();
        }
        if self.fields.is_empty() {
            return "[:]".to_string();
        }
        let body: Vec<String> = self
            .fields
            .iter()
            .map(|(k, v)| format!("{k}:{v}"))
            .collect();
        format!("[{}]", body.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_scalars() {
        assert_eq!(Value::Bool(true).to_string(), "true");
        assert_eq!(Value::Int(-5).to_string(), "-5");
        assert_eq!(Value::Float(7.4).to_string(), "7.4");
        assert_eq!(Value::Float(3.0).to_string(), "3.0");
        assert_eq!(Value::from("x").to_string(), "x");
        assert_eq!(Value::Pattern("a+".into()).to_string(), "a+");
    }

    #[test]
    fn display_list_like_groovy() {
        let v = Value::List(vec!["deu".into(), "eng".into(), 1.into()]);
        assert_eq!(v.to_string(), "[deu, eng, 1]");
        assert_eq!(Value::List(vec![]).to_string(), "[]");
    }

    #[test]
    fn display_object_uses_object_display() {
        let v = Value::object(Record::new().with_display("obj"));
        assert_eq!(v.to_string(), "obj");
    }

    #[test]
    fn truthiness() {
        assert!(Value::Bool(true).is_truthy());
        assert!(!Value::Bool(false).is_truthy());
        assert!(!Value::Int(0).is_truthy());
        assert!(Value::Int(2).is_truthy());
        assert!(!Value::Float(0.0).is_truthy());
        assert!(Value::Float(0.5).is_truthy());
        assert!(!Value::from("").is_truthy());
        assert!(Value::from("a").is_truthy());
        assert!(!Value::List(vec![]).is_truthy());
        assert!(Value::List(vec![1.into()]).is_truthy());
        assert!(!Value::Pattern(String::new()).is_truthy());
        assert!(Value::object(Record::new()).is_truthy());
    }

    #[test]
    fn emptiness() {
        assert!(Value::from("").is_empty());
        assert!(Value::List(vec![]).is_empty());
        assert!(!Value::Int(0).is_empty());
    }

    #[test]
    fn numbers() {
        assert!(Value::Int(1).is_number());
        assert!(Value::Float(1.0).is_number());
        assert!(!Value::from("1").is_number());
        assert_eq!(Value::Int(2).as_f64(), Some(2.0));
        assert_eq!(Value::from("2").as_f64(), None);
    }

    #[test]
    fn equality() {
        assert_eq!(Value::Int(1), Value::Float(1.0));
        assert_ne!(Value::Int(1), Value::from("1"));
        assert_ne!(Value::Bool(true), Value::Int(1));
        assert_eq!(Value::List(vec![1.into()]), Value::List(vec![1.into()]));
        let o = Value::object(Record::new().with_display("a"));
        assert_eq!(o.clone(), o);
        assert_eq!(o, Value::object(Record::new().with_display("a")));
    }

    #[test]
    fn type_names() {
        assert_eq!(Value::Bool(true).type_name(), "Boolean");
        assert_eq!(Value::Int(1).type_name(), "Integer");
        assert_eq!(Value::Float(1.0).type_name(), "Decimal");
        assert_eq!(Value::from("").type_name(), "String");
        assert_eq!(Value::List(vec![]).type_name(), "List");
        assert_eq!(Value::Pattern(String::new()).type_name(), "Pattern");
        assert_eq!(Value::object(Record::new()).type_name(), "Object");
    }

    #[test]
    fn conversions() {
        assert_eq!(Value::from(5u32), Value::Int(5));
        assert_eq!(Value::from(5usize), Value::Int(5));
        assert_eq!(Value::from(1.5), Value::Float(1.5));
        assert_eq!(Value::from(true), Value::Bool(true));
        assert_eq!(Value::from(String::from("s")), Value::from("s"));
        assert_eq!(
            Value::from(vec![Value::Int(1)]),
            Value::List(vec![Value::Int(1)])
        );
    }

    #[test]
    fn record_property_lookup_is_case_insensitive_fallback() {
        let r = Record::new()
            .with("Language", "de")
            .with("language", "exact");
        assert_eq!(r.property("language").unwrap(), Value::from("exact"));
        let r = Record::new().with("Language", "de");
        assert_eq!(r.property("language").unwrap(), Value::from("de"));
        assert_eq!(r.property("missing"), None);
    }

    #[test]
    fn record_with_opt() {
        let r = Record::new()
            .with_opt("a", Some(1))
            .with_opt::<i32>("b", None);
        assert!(r.property("a").is_some());
        assert!(r.property("b").is_none());
    }

    #[test]
    fn record_default_display() {
        assert_eq!(Record::new().display(), "[:]");
        assert_eq!(
            Record::new().with("b", "x").with("a", 1).display(),
            "[a:1, b:x]"
        );
    }
}
