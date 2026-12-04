//! Expression evaluator.

use crate::ast::{BinaryOp, Expr, InterpPart, Literal, UnaryOp};
use crate::bindings::Bindings;
use crate::error::EvalError;
use crate::methods::MethodRegistry;
use crate::ops;
use crate::pattern::{find, full_match, pattern_text};
use crate::value::Value;

/// Evaluates expressions against a [`Bindings`] source using a [`MethodRegistry`].
pub struct Evaluator<'a> {
    bindings: &'a dyn Bindings,
    methods: &'a MethodRegistry,
}

impl<'a> Evaluator<'a> {
    pub fn new(bindings: &'a dyn Bindings, methods: &'a MethodRegistry) -> Self {
        Self { bindings, methods }
    }

    pub fn eval(&self, expr: &Expr) -> Result<Value, EvalError> {
        match expr {
            Expr::Binding(name) => self
                .bindings
                .get(name)
                .ok_or_else(|| EvalError::UndefinedBinding(name.clone())),
            Expr::Literal(literal) => Ok(match literal {
                Literal::Int(i) => Value::Int(*i),
                Literal::Float(f) => Value::Float(*f),
                Literal::Str(s) => Value::Str(s.clone()),
                Literal::Bool(b) => Value::Bool(*b),
            }),
            Expr::Interpolated(parts) => {
                let mut out = String::new();
                for part in parts {
                    match part {
                        InterpPart::Lit(l) => out.push_str(l),
                        InterpPart::Expr(e) => out.push_str(&self.eval(e)?.to_string()),
                    }
                }
                Ok(Value::Str(out))
            }
            Expr::Regex(p) => Ok(Value::Pattern(p.clone())),
            Expr::List(items) => items
                .iter()
                .map(|e| self.eval(e))
                .collect::<Result<Vec<_>, _>>()
                .map(Value::List),
            Expr::Property { target, name } => property(&self.eval(target)?, name),
            Expr::Index { target, index } => index_value(&self.eval(target)?, &self.eval(index)?),
            Expr::MethodCall { target, name, args } => {
                let target = self.eval(target)?;
                let args = self.method_args(name, args)?;
                self.methods.call(name, &target, &args)
            }
            Expr::FunctionCall { name, args } => self.call_function(name, args),
            Expr::Closure(body) => self.eval(body),
            Expr::Unary { op, operand } => {
                let value = self.eval(operand)?;
                match (op, value) {
                    (UnaryOp::Not, v) => Ok(Value::Bool(!v.is_truthy())),
                    (UnaryOp::Neg, Value::Int(i)) => Ok(Value::Int(-i)),
                    (UnaryOp::Neg, Value::Float(f)) => Ok(Value::Float(-f)),
                    (UnaryOp::Neg, v) => {
                        Err(EvalError::Type(format!("cannot negate {}", v.type_name())))
                    }
                }
            }
            Expr::Binary { op, left, right } => self.binary(*op, left, right),
            Expr::Ternary {
                cond,
                then,
                otherwise,
            } => {
                if self.eval(cond)?.is_truthy() {
                    self.eval(then)
                } else {
                    self.eval(otherwise)
                }
            }
            // Unlike Groovy, a failing left side also falls back. This makes `{a ?: b}` robust.
            Expr::Elvis { value, fallback } => match self.eval(value) {
                Ok(v) if v.is_truthy() => Ok(v),
                _ => self.eval(fallback),
            },
        }
    }

    fn method_args(&self, method: &str, args: &[Expr]) -> Result<Vec<Value>, EvalError> {
        args.iter()
            .map(|a| match a {
                Expr::Closure(_) => Err(EvalError::InvalidArguments {
                    method: method.to_string(),
                    reason: "closure arguments are not supported".into(),
                }),
                other => self.eval(other),
            })
            .collect()
    }

    fn call_function(&self, name: &str, args: &[Expr]) -> Result<Value, EvalError> {
        match name {
            // First alternative that evaluates without error to a non-empty value.
            "any" => args
                .iter()
                .filter_map(|a| self.eval(a).ok())
                .find(|v| !v.is_empty())
                .ok_or(EvalError::NoValue),
            // All alternatives that evaluate without error to a non-empty value.
            "allOf" => {
                let values: Vec<Value> = args
                    .iter()
                    .filter_map(|a| self.eval(a).ok())
                    .filter(|v| !v.is_empty())
                    .collect();
                if values.is_empty() {
                    Err(EvalError::NoValue)
                } else {
                    Ok(Value::List(values))
                }
            }
            _ => Err(EvalError::NoSuchMethod {
                method: name.to_string(),
                type_name: "global scope".into(),
            }),
        }
    }

    fn binary(&self, op: BinaryOp, left: &Expr, right: &Expr) -> Result<Value, EvalError> {
        match op {
            BinaryOp::And => {
                return Ok(Value::Bool(
                    self.eval(left)?.is_truthy() && self.eval(right)?.is_truthy(),
                ));
            }
            BinaryOp::Or => {
                return Ok(Value::Bool(
                    self.eval(left)?.is_truthy() || self.eval(right)?.is_truthy(),
                ));
            }
            _ => {}
        }
        let a = self.eval(left)?;
        let b = self.eval(right)?;
        match op {
            BinaryOp::Add => Ok(ops::add(a, b)),
            BinaryOp::Sub => ops::sub(&a, &b),
            BinaryOp::Mul => ops::mul(&a, &b),
            BinaryOp::Div => ops::div(&a, &b),
            BinaryOp::Mod => ops::rem(&a, &b),
            BinaryOp::Eq => Ok(Value::Bool(a == b)),
            BinaryOp::Ne => Ok(Value::Bool(a != b)),
            BinaryOp::Lt => Ok(Value::Bool(ops::compare(&a, &b)?.is_lt())),
            BinaryOp::Le => Ok(Value::Bool(ops::compare(&a, &b)?.is_le())),
            BinaryOp::Gt => Ok(Value::Bool(ops::compare(&a, &b)?.is_gt())),
            BinaryOp::Ge => Ok(Value::Bool(ops::compare(&a, &b)?.is_ge())),
            BinaryOp::Find => find(&a.to_string(), &pattern_text(&b)).map(Value::Bool),
            BinaryOp::Match => full_match(&a.to_string(), &pattern_text(&b)).map(Value::Bool),
            BinaryOp::And | BinaryOp::Or => unreachable!("handled above"),
        }
    }
}

/// Property access. On lists it spreads over the elements (Groovy GPath: `audio.language`).
fn property(target: &Value, name: &str) -> Result<Value, EvalError> {
    match target {
        Value::Object(o) => o.property(name).ok_or_else(|| EvalError::NoSuchProperty {
            property: name.to_string(),
            type_name: target.type_name().to_string(),
        }),
        Value::List(items) => Ok(Value::List(
            items
                .iter()
                .filter_map(|i| property(i, name).ok())
                .collect(),
        )),
        other => Err(EvalError::NoSuchProperty {
            property: name.to_string(),
            type_name: other.type_name().to_string(),
        }),
    }
}

fn index_value(target: &Value, index: &Value) -> Result<Value, EvalError> {
    let resolve = |i: i64, len: usize| -> Result<usize, EvalError> {
        let idx = if i < 0 { len as i64 + i } else { i };
        if idx < 0 || idx >= len as i64 {
            Err(EvalError::IndexOutOfBounds { index: i })
        } else {
            Ok(idx as usize)
        }
    };
    match (target, index) {
        (Value::List(items), Value::Int(i)) => Ok(items[resolve(*i, items.len())?].clone()),
        (Value::Str(s), Value::Int(i)) => {
            let chars: Vec<char> = s.chars().collect();
            Ok(Value::Str(chars[resolve(*i, chars.len())?].to_string()))
        }
        (Value::Object(_), Value::Str(key)) => property(target, key),
        _ => Err(EvalError::Type(format!(
            "cannot index {} with {}",
            target.type_name(),
            index.type_name()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bindings::MapBindings;
    use crate::parser::parse_expression;
    use crate::value::Record;

    fn bindings() -> MapBindings {
        MapBindings::new()
            .with("n", "Firefly")
            .with("s", 1)
            .with("empty", "")
            .with("genres", Value::List(vec!["Drama".into(), "Sci-Fi".into()]))
            .with(
                "audio",
                Value::List(vec![
                    Value::object(Record::new().with("Language", "de")),
                    Value::object(Record::new().with("Language", "en")),
                    Value::object(Record::new()),
                ]),
            )
            .with(
                "localize",
                Value::object(
                    Record::new()
                        .with("de", Value::object(Record::new().with("n", "Glühwürmchen"))),
                ),
            )
    }

    fn eval(src: &str) -> Result<Value, EvalError> {
        let b = bindings();
        let methods = MethodRegistry::standard();
        Evaluator::new(&b, &methods).eval(&parse_expression(src).unwrap())
    }

    fn ok(src: &str) -> Value {
        eval(src).unwrap()
    }

    #[test]
    fn bindings_and_literals() {
        assert_eq!(ok("n"), Value::from("Firefly"));
        assert_eq!(ok("1"), Value::Int(1));
        assert_eq!(ok("1.5"), Value::Float(1.5));
        assert_eq!(ok("'x'"), Value::from("x"));
        assert_eq!(ok("true"), Value::Bool(true));
        assert_eq!(ok("/x/"), Value::Pattern("x".into()));
        assert_eq!(ok("[1, n]"), Value::List(vec![1.into(), "Firefly".into()]));
    }

    #[test]
    fn undefined_binding() {
        assert_eq!(
            eval("pi").unwrap_err(),
            EvalError::UndefinedBinding("pi".into())
        );
        assert_eq!(
            eval("' CD' + pi").unwrap_err(),
            EvalError::UndefinedBinding("pi".into())
        );
    }

    #[test]
    fn interpolation() {
        assert_eq!(ok("\"$n S${s + 1}\""), Value::from("Firefly S2"));
        assert!(eval("\"x$pi\"").is_err());
    }

    #[test]
    fn property_on_object_and_spread_on_list() {
        assert_eq!(ok("localize.de.n"), Value::from("Glühwürmchen"));
        assert_eq!(
            ok("audio.language"),
            Value::List(vec!["de".into(), "en".into()])
        );
        assert!(matches!(
            eval("localize.fr").unwrap_err(),
            EvalError::NoSuchProperty { .. }
        ));
        assert!(matches!(
            eval("n.foo").unwrap_err(),
            EvalError::NoSuchProperty { .. }
        ));
    }

    #[test]
    fn indexing() {
        assert_eq!(ok("genres[0]"), Value::from("Drama"));
        assert_eq!(ok("genres[-1]"), Value::from("Sci-Fi"));
        assert_eq!(ok("n[0]"), Value::from("F"));
        assert_eq!(ok("localize['de'].n"), Value::from("Glühwürmchen"));
        assert_eq!(
            eval("genres[2]").unwrap_err(),
            EvalError::IndexOutOfBounds { index: 2 }
        );
        assert_eq!(
            eval("genres[-3]").unwrap_err(),
            EvalError::IndexOutOfBounds { index: -3 }
        );
        assert!(matches!(eval("s[0]").unwrap_err(), EvalError::Type(_)));
    }

    #[test]
    fn method_calls() {
        assert_eq!(ok("n.upper()"), Value::from("FIREFLY"));
        assert_eq!(ok("s.pad(2)"), Value::from("01"));
        assert!(matches!(
            eval("n.nope()").unwrap_err(),
            EvalError::NoSuchMethod { .. }
        ));
        assert!(matches!(
            eval("n.upper{it}").unwrap_err(),
            EvalError::InvalidArguments { .. }
        ));
    }

    #[test]
    fn any_returns_first_successful_non_empty_value() {
        assert_eq!(ok("any{pi}{empty}{n}{s}"), Value::from("Firefly"));
        assert_eq!(eval("any{pi}{empty}").unwrap_err(), EvalError::NoValue);
    }

    #[test]
    fn all_of_collects_successful_values() {
        assert_eq!(
            ok("allOf{n}{pi}{s}"),
            Value::List(vec!["Firefly".into(), 1.into()])
        );
        assert_eq!(eval("allOf{pi}").unwrap_err(), EvalError::NoValue);
    }

    #[test]
    fn unknown_function() {
        assert!(matches!(
            eval("foo(1)").unwrap_err(),
            EvalError::NoSuchMethod { .. }
        ));
    }

    #[test]
    fn standalone_closure_evaluates_body() {
        assert_eq!(ok("{n}"), Value::from("Firefly"));
    }

    #[test]
    fn unary() {
        assert_eq!(ok("!empty"), Value::Bool(true));
        assert_eq!(ok("-s"), Value::Int(-1));
        assert_eq!(ok("-1.5"), Value::Float(-1.5));
        assert!(eval("-n").is_err());
    }

    #[test]
    fn arithmetic_and_concatenation() {
        assert_eq!(ok("'Season ' + s"), Value::from("Season 1"));
        assert_eq!(ok("s + 1"), Value::Int(2));
        assert_eq!(ok("5 - s"), Value::Int(4));
        assert_eq!(ok("2 * 3"), Value::Int(6));
        assert_eq!(ok("6 / 3"), Value::Int(2));
        assert_eq!(ok("7 % 3"), Value::Int(1));
        assert_eq!(ok("'_' + audio.language"), Value::from("_[de, en]"));
    }

    #[test]
    fn comparisons() {
        assert_eq!(ok("s == 1"), Value::Bool(true));
        assert_eq!(ok("s != 1"), Value::Bool(false));
        assert_eq!(ok("s < 2"), Value::Bool(true));
        assert_eq!(ok("s <= 1"), Value::Bool(true));
        assert_eq!(ok("s > 1"), Value::Bool(false));
        assert_eq!(ok("s >= 2"), Value::Bool(false));
        assert!(eval("n < 1").is_err());
    }

    #[test]
    fn logical_operators_short_circuit() {
        assert_eq!(ok("empty && pi"), Value::Bool(false));
        assert_eq!(ok("n || pi"), Value::Bool(true));
        assert_eq!(ok("n && s"), Value::Bool(true));
        assert_eq!(ok("empty || s"), Value::Bool(true));
    }

    #[test]
    fn regex_operators() {
        assert_eq!(ok("audio.language =~ /de/"), Value::Bool(true));
        assert_eq!(ok("audio.language =~ /fr/"), Value::Bool(false));
        assert_eq!(ok("n =~ 'ref'"), Value::Bool(true));
        assert_eq!(ok("n ==~ /Fire.*/"), Value::Bool(true));
        assert_eq!(ok("n ==~ /Fire/"), Value::Bool(false));
        assert!(matches!(
            eval("n =~ /(/").unwrap_err(),
            EvalError::InvalidPattern { .. }
        ));
    }

    #[test]
    fn ternary() {
        assert_eq!(
            ok("audio.language =~ /de/ ? localize.de.n : n"),
            Value::from("Glühwürmchen")
        );
        assert_eq!(
            ok("audio.language =~ /fr/ ? localize.de.n : n"),
            Value::from("Firefly")
        );
        assert!(eval("pi ? 1 : 2").is_err());
    }

    #[test]
    fn elvis_falls_back_on_falsy_or_error() {
        assert_eq!(ok("n ?: 'x'"), Value::from("Firefly"));
        assert_eq!(ok("empty ?: 'x'"), Value::from("x"));
        assert_eq!(ok("pi ?: 'x'"), Value::from("x"));
    }
}
