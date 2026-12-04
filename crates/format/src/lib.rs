//! FileBot-compatible format expression engine.
//!
//! Pipeline: template text → lexer → parser (AST, [`ast::Expr`]) → [`Evaluator`] over a [`Bindings`] source.
//!
//! ```
//! use mediasort_format::{Format, MapBindings, RenderOptions, MethodRegistry};
//!
//! let format = Format::parse("{n} - {s00e00}{' CD'+pi}").unwrap();
//! let bindings = MapBindings::new().with("n", "Firefly").with("s00e00", "S01E01");
//! let out = format.render_with(&bindings, MethodRegistry::shared(), &RenderOptions { separator: '/' });
//! assert_eq!(out.path, "Firefly - S01E01");
//! ```

pub mod ast;
mod bindings;
mod error;
mod eval;
mod lexer;
mod methods;
mod ops;
mod parser;
mod pattern;
mod sanitize;
mod template;
mod value;

pub use bindings::{Bindings, CompositeBindings, MapBindings};
pub use error::{EvalError, ParseError};
pub use eval::Evaluator;
pub use methods::{MethodFn, MethodRegistry};
pub use parser::parse_expression;
pub use sanitize::{normalize_path, sanitize_value};
pub use template::{BlockFailure, Format, RenderOptions, Rendered, Segment};
pub use value::{Object, Record, Value};
