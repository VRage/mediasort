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

impl ParseError {
    /// Byte offset of the error in the source, if known.
    pub fn position(&self) -> Option<usize> {
        match self {
            ParseError::UnexpectedChar { pos, .. }
            | ParseError::UnterminatedString { pos }
            | ParseError::UnterminatedRegex { pos }
            | ParseError::UnclosedBlock { pos }
            | ParseError::InvalidNumber { pos }
            | ParseError::UnexpectedToken { pos, .. } => Some(*pos),
            ParseError::UnexpectedEnd { .. } => None,
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_of_every_variant() {
        assert_eq!(
            ParseError::UnexpectedChar { ch: '#', pos: 1 }.position(),
            Some(1)
        );
        assert_eq!(
            ParseError::UnterminatedString { pos: 2 }.position(),
            Some(2)
        );
        assert_eq!(ParseError::UnterminatedRegex { pos: 3 }.position(), Some(3));
        assert_eq!(ParseError::UnclosedBlock { pos: 4 }.position(), Some(4));
        assert_eq!(ParseError::InvalidNumber { pos: 5 }.position(), Some(5));
        let token = ParseError::UnexpectedToken {
            found: "x".into(),
            expected: "y".into(),
            pos: 6,
        };
        assert_eq!(token.position(), Some(6));
        assert_eq!(
            ParseError::UnexpectedEnd {
                expected: "x".into()
            }
            .position(),
            None
        );
    }

    #[test]
    fn messages() {
        assert_eq!(
            ParseError::UnclosedBlock { pos: 0 }.to_string(),
            "unclosed expression block starting at position 0"
        );
        assert_eq!(
            EvalError::UndefinedBinding("pi".into()).to_string(),
            "binding 'pi' is not defined"
        );
    }
}
