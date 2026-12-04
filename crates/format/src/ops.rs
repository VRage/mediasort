//! Arithmetic and comparison operators with Groovy-like semantics.

use std::cmp::Ordering;

use crate::error::EvalError;
use crate::value::Value;

fn type_error(op: &str, a: &Value, b: &Value) -> EvalError {
    EvalError::Type(format!(
        "cannot apply '{op}' to {} and {}",
        a.type_name(),
        b.type_name()
    ))
}

fn numbers(a: &Value, b: &Value) -> Option<(f64, f64)> {
    Some((a.as_f64()?, b.as_f64()?))
}

/// `+`: list append, numeric addition, otherwise string concatenation.
pub fn add(a: Value, b: Value) -> Value {
    match (a, b) {
        (Value::List(mut l), Value::List(r)) => {
            l.extend(r);
            Value::List(l)
        }
        (Value::List(mut l), v) => {
            l.push(v);
            Value::List(l)
        }
        (Value::Int(x), Value::Int(y)) => x
            .checked_add(y)
            .map_or(Value::Float(x as f64 + y as f64), Value::Int),
        (a, b) => match numbers(&a, &b) {
            Some((x, y)) => Value::Float(x + y),
            None => Value::Str(format!("{a}{b}")),
        },
    }
}

pub fn sub(a: &Value, b: &Value) -> Result<Value, EvalError> {
    if let (Value::Int(x), Value::Int(y)) = (a, b) {
        return Ok(x
            .checked_sub(*y)
            .map_or(Value::Float(*x as f64 - *y as f64), Value::Int));
    }
    numbers(a, b)
        .map(|(x, y)| Value::Float(x - y))
        .ok_or_else(|| type_error("-", a, b))
}

pub fn mul(a: &Value, b: &Value) -> Result<Value, EvalError> {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => Ok(x
            .checked_mul(*y)
            .map_or(Value::Float(*x as f64 * *y as f64), Value::Int)),
        (Value::Str(s), Value::Int(n)) if *n >= 0 => Ok(Value::Str(s.repeat(*n as usize))),
        _ => numbers(a, b)
            .map(|(x, y)| Value::Float(x * y))
            .ok_or_else(|| type_error("*", a, b)),
    }
}

pub fn div(a: &Value, b: &Value) -> Result<Value, EvalError> {
    let (x, y) = numbers(a, b).ok_or_else(|| type_error("/", a, b))?;
    if y == 0.0 {
        return Err(EvalError::Type("division by zero".into()));
    }
    if let (Value::Int(i), Value::Int(j)) = (a, b) {
        if i % j == 0 {
            return Ok(Value::Int(i / j));
        }
    }
    Ok(Value::Float(x / y))
}

pub fn rem(a: &Value, b: &Value) -> Result<Value, EvalError> {
    let (x, y) = numbers(a, b).ok_or_else(|| type_error("%", a, b))?;
    if y == 0.0 {
        return Err(EvalError::Type("division by zero".into()));
    }
    match (a, b) {
        (Value::Int(i), Value::Int(j)) => Ok(Value::Int(i % j)),
        _ => Ok(Value::Float(x % y)),
    }
}

pub fn compare(a: &Value, b: &Value) -> Result<Ordering, EvalError> {
    if let Some((x, y)) = numbers(a, b) {
        return x.partial_cmp(&y).ok_or_else(|| type_error("<=>", a, b));
    }
    match (a, b) {
        (Value::Str(x), Value::Str(y)) => Ok(x.cmp(y)),
        _ => Err(type_error("<=>", a, b)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> Value {
        Value::from(v)
    }

    #[test]
    fn add_strings_and_mixed() {
        assert_eq!(add(s("Season "), s("01")), s("Season 01"));
        assert_eq!(add(s("_"), Value::Int(1)), s("_1"));
        assert_eq!(add(Value::Int(1), s("a")), s("1a"));
        assert_eq!(
            add(s("_"), Value::List(vec![s("deu"), s("eng")])),
            s("_[deu, eng]")
        );
    }

    #[test]
    fn add_numbers() {
        assert_eq!(add(Value::Int(1), Value::Int(2)), Value::Int(3));
        assert_eq!(add(Value::Int(1), Value::Float(0.5)), Value::Float(1.5));
        assert_eq!(
            add(Value::Int(i64::MAX), Value::Int(1)),
            Value::Float(i64::MAX as f64 + 1.0)
        );
    }

    #[test]
    fn add_lists() {
        assert_eq!(
            add(Value::List(vec![1.into()]), Value::List(vec![2.into()])),
            Value::List(vec![1.into(), 2.into()])
        );
        assert_eq!(
            add(Value::List(vec![1.into()]), s("x")),
            Value::List(vec![1.into(), s("x")])
        );
    }

    #[test]
    fn subtraction() {
        assert_eq!(sub(&Value::Int(5), &Value::Int(2)).unwrap(), Value::Int(3));
        assert_eq!(
            sub(&Value::Float(1.5), &Value::Int(1)).unwrap(),
            Value::Float(0.5)
        );
        assert_eq!(
            sub(&Value::Int(i64::MIN), &Value::Int(1)).unwrap(),
            Value::Float(i64::MIN as f64 - 1.0)
        );
        assert!(sub(&s("a"), &Value::Int(1)).is_err());
    }

    #[test]
    fn multiplication() {
        assert_eq!(mul(&Value::Int(3), &Value::Int(4)).unwrap(), Value::Int(12));
        assert_eq!(
            mul(&Value::Float(1.5), &Value::Int(2)).unwrap(),
            Value::Float(3.0)
        );
        assert_eq!(mul(&s("ab"), &Value::Int(2)).unwrap(), s("abab"));
        assert_eq!(
            mul(&Value::Int(i64::MAX), &Value::Int(2)).unwrap(),
            Value::Float(i64::MAX as f64 * 2.0)
        );
        assert!(mul(&s("ab"), &Value::Int(-1)).is_err());
        assert!(mul(&s("a"), &s("b")).is_err());
    }

    #[test]
    fn division() {
        assert_eq!(div(&Value::Int(6), &Value::Int(3)).unwrap(), Value::Int(2));
        assert_eq!(
            div(&Value::Int(7), &Value::Int(2)).unwrap(),
            Value::Float(3.5)
        );
        assert_eq!(
            div(&Value::Float(1.0), &Value::Int(4)).unwrap(),
            Value::Float(0.25)
        );
        assert!(div(&Value::Int(1), &Value::Int(0)).is_err());
        assert!(div(&s("a"), &Value::Int(1)).is_err());
    }

    #[test]
    fn remainder() {
        assert_eq!(rem(&Value::Int(7), &Value::Int(3)).unwrap(), Value::Int(1));
        assert_eq!(
            rem(&Value::Float(7.5), &Value::Int(2)).unwrap(),
            Value::Float(1.5)
        );
        assert!(rem(&Value::Int(1), &Value::Int(0)).is_err());
        assert!(rem(&s("a"), &Value::Int(1)).is_err());
    }

    #[test]
    fn comparison() {
        assert_eq!(
            compare(&Value::Int(1), &Value::Float(2.0)).unwrap(),
            Ordering::Less
        );
        assert_eq!(compare(&s("b"), &s("a")).unwrap(), Ordering::Greater);
        assert!(compare(&s("a"), &Value::Int(1)).is_err());
        assert!(compare(&Value::Float(f64::NAN), &Value::Int(1)).is_err());
    }
}
