use thiserror::Error;

/// Syntax error in a format template.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum ParseError {
    #[error("unexpected character '{ch}' at position {pos}")]
    UnexpectedChar { ch: char, pos: usize },
    #[error("unterminated string starting at position {pos}")]
    UnterminatedString { pos: usize },
    #[error("unterminated regex starting at position {pos}")]
    UnterminatedRegex { pos: usize },
    #[error("unclosed expression block starting at position {pos}")]
    UnclosedBlock { pos: usize },
    #[error("invalid number at position {pos}")]
    InvalidNumber { pos: usize },
    #[error("unexpected {found} at position {pos}, expected {expected}")]
    UnexpectedToken {
        found: String,
        expected: String,
        pos: usize,
    },
    #[error("unexpected end of expression, expected {expected}")]
    UnexpectedEnd { expected: String },
}

/// Error while evaluating an expression. Inside a template block it makes the block render empty.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum EvalError {
    #[error("binding '{0}' is not defined")]
    UndefinedBinding(String),
    #[error("no property '{property}' on {type_name}")]
    NoSuchProperty { property: String, type_name: String },
    #[error("no method '{method}' on {type_name}")]
    NoSuchMethod { method: String, type_name: String },
    #[error("invalid arguments for '{method}': {reason}")]
    InvalidArguments { method: String, reason: String },
    #[error("type error: {0}")]
    Type(String),
    #[error("invalid pattern '{pattern}': {reason}")]
    InvalidPattern { pattern: String, reason: String },
    #[error("index {index} out of bounds")]
    IndexOutOfBounds { index: i64 },
    #[error("pattern '{pattern}' does not match")]
    NoMatch { pattern: String },
    #[error("no value")]
    NoValue,
}
