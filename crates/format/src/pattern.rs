//! Regex helpers shared by operators and methods.

use regex::Regex;

use crate::error::EvalError;
use crate::value::Value;

/// The pattern text of a value: regex literals and strings as-is, everything else rendered.
pub fn pattern_text(value: &Value) -> String {
    match value {
        Value::Pattern(p) | Value::Str(p) => p.clone(),
        other => other.to_string(),
    }
}

pub fn compile(pattern: &str) -> Result<Regex, EvalError> {
    Regex::new(pattern).map_err(|e| EvalError::InvalidPattern {
        pattern: pattern.to_string(),
        reason: e.to_string(),
    })
}

/// Groovy `=~`: true if the pattern occurs anywhere in the text.
pub fn find(text: &str, pattern: &str) -> Result<bool, EvalError> {
    Ok(compile(pattern)?.is_match(text))
}

/// Groovy `==~`: true if the pattern matches the whole text.
pub fn full_match(text: &str, pattern: &str) -> Result<bool, EvalError> {
    Ok(compile(&format!("^(?:{pattern})$"))?.is_match(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_text_of_values() {
        assert_eq!(pattern_text(&Value::Pattern("a+".into())), "a+");
        assert_eq!(pattern_text(&Value::from("b")), "b");
        assert_eq!(pattern_text(&Value::Int(1)), "1");
    }

    #[test]
    fn find_anywhere() {
        assert!(find("[de, en]", "de").unwrap());
        assert!(!find("[en]", "de").unwrap());
    }

    #[test]
    fn full_match_whole_text() {
        assert!(full_match("1080p", r"\d+p").unwrap());
        assert!(!full_match("1080p HDR", r"\d+p").unwrap());
        assert!(full_match("ab", "a|ab").unwrap());
    }

    #[test]
    fn invalid_pattern() {
        assert!(matches!(
            compile("(").unwrap_err(),
            EvalError::InvalidPattern { .. }
        ));
        assert!(find("x", "(").is_err());
    }
}
