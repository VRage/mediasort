//! Format templates: literal text mixed with `{expression}` blocks.

use std::path::MAIN_SEPARATOR;
use std::str::FromStr;

use crate::ast::Expr;
use crate::bindings::Bindings;
use crate::error::{EvalError, ParseError};
use crate::eval::Evaluator;
use crate::lexer::lex_block;
use crate::methods::MethodRegistry;
use crate::parser::parse_tokens;
use crate::sanitize::{is_separator, normalize_path, sanitize_value};

/// One piece of a template.
#[derive(Debug, Clone, PartialEq)]
pub enum Segment {
    Text(String),
    Block { source: String, expr: Expr },
}

/// How a rendered path is assembled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderOptions {
    pub separator: char,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            separator: MAIN_SEPARATOR,
        }
    }
}

/// A block that rendered empty because its expression failed.
#[derive(Debug, Clone, PartialEq)]
pub struct BlockFailure {
    pub source: String,
    pub error: EvalError,
}

/// Result of rendering: the path plus diagnostics for blocks that were dropped.
#[derive(Debug, Clone, PartialEq)]
pub struct Rendered {
    pub path: String,
    pub failures: Vec<BlockFailure>,
    /// The part after the last `/` or `\` rendered empty (e.g. `{artist}/{album}/{unknown}`).
    /// Empty folders are dropped, so `path` would end with a folder name: never use it as is.
    pub missing_file_name: bool,
}

/// A parsed, reusable format template such as `{n} - {s00e00} - {t}`.
#[derive(Debug, Clone, PartialEq)]
pub struct Format {
    source: String,
    segments: Vec<Segment>,
}

impl Format {
    pub fn parse(source: &str) -> Result<Self, ParseError> {
        let mut segments = Vec::new();
        let mut text = String::new();
        let mut pos = 0;
        while let Some(c) = source[pos..].chars().next() {
            if c == '{' {
                if !text.is_empty() {
                    segments.push(Segment::Text(std::mem::take(&mut text)));
                }
                let block = lex_block(source, pos + 1)?;
                let expr = parse_tokens(&block.tokens)?;
                segments.push(Segment::Block {
                    source: source[pos + 1..block.end].trim().to_string(),
                    expr,
                });
                pos = block.end + 1;
            } else {
                text.push(c);
                pos += c.len_utf8();
            }
        }
        if !text.is_empty() {
            segments.push(Segment::Text(text));
        }
        Ok(Self {
            source: source.to_string(),
            segments,
        })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// Names of the top-level bindings the format uses (`{n} {audio.language}` → n, audio).
    pub fn binding_names(&self) -> std::collections::BTreeSet<String> {
        fn walk(expr: &Expr, names: &mut std::collections::BTreeSet<String>) {
            match expr {
                Expr::Binding(name) => {
                    names.insert(name.clone());
                }
                Expr::Literal(_) | Expr::Regex(_) => {}
                Expr::Interpolated(parts) => {
                    for part in parts {
                        if let crate::ast::InterpPart::Expr(e) = part {
                            walk(e, names);
                        }
                    }
                }
                Expr::List(items) | Expr::FunctionCall { args: items, .. } => {
                    items.iter().for_each(|e| walk(e, names));
                }
                Expr::Property { target, .. } | Expr::Closure(target) => walk(target, names),
                Expr::Unary { operand, .. } => walk(operand, names),
                Expr::Index { target, index } => {
                    walk(target, names);
                    walk(index, names);
                }
                Expr::MethodCall { target, args, .. } => {
                    walk(target, names);
                    args.iter().for_each(|e| walk(e, names));
                }
                Expr::Binary { left, right, .. } => {
                    walk(left, names);
                    walk(right, names);
                }
                Expr::Ternary {
                    cond,
                    then,
                    otherwise,
                } => {
                    walk(cond, names);
                    walk(then, names);
                    walk(otherwise, names);
                }
                Expr::Elvis { value, fallback } => {
                    walk(value, names);
                    walk(fallback, names);
                }
            }
        }
        let mut names = std::collections::BTreeSet::new();
        for segment in &self.segments {
            if let Segment::Block { expr, .. } = segment {
                walk(expr, &mut names);
            }
        }
        names
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    /// Renders with the standard methods and the platform's path separator.
    pub fn render(&self, bindings: &dyn Bindings) -> String {
        self.render_with(
            bindings,
            MethodRegistry::shared(),
            &RenderOptions::default(),
        )
        .path
    }

    /// Renders and reports which blocks failed. A failing block renders empty (FileBot semantics).
    pub fn render_with(
        &self,
        bindings: &dyn Bindings,
        methods: &MethodRegistry,
        options: &RenderOptions,
    ) -> Rendered {
        let evaluator = Evaluator::new(bindings, methods);
        let mut raw = String::new();
        let mut failures = Vec::new();
        for segment in &self.segments {
            match segment {
                Segment::Text(t) => raw.push_str(t),
                Segment::Block { source, expr } => match evaluator.eval(expr) {
                    Ok(value) => raw.push_str(&sanitize_value(&value.to_string())),
                    Err(error) => failures.push(BlockFailure {
                        source: source.clone(),
                        error,
                    }),
                },
            }
        }
        let missing_file_name = raw.contains(is_separator)
            && raw
                .rsplit(is_separator)
                .next()
                .is_some_and(|last| last.trim().trim_end_matches('.').trim().is_empty());
        Rendered {
            path: normalize_path(&raw, options.separator),
            failures,
            missing_file_name,
        }
    }
}

impl FromStr for Format {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Format::parse(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bindings::MapBindings;
    use crate::value::{Record, Value};

    const SLASH: RenderOptions = RenderOptions { separator: '/' };

    fn bindings() -> MapBindings {
        MapBindings::new()
            .with("n", "Firefly")
            .with("y", 2002)
            .with("s", 1)
            .with("s00e00", "S01E01")
            .with("t", "Serenity: Part 1")
            .with(
                "audio",
                Value::List(vec![Value::object(Record::new().with("language", "en"))]),
            )
    }

    #[test]
    fn an_empty_last_part_is_reported() {
        let r = render("{n}/{y}/{nope}");
        assert!(r.missing_file_name);
        assert_eq!(r.path, "Firefly/2002", "empty folders are still dropped");
        assert!(render("{n}/ {nope} ./").missing_file_name);
        assert!(!render("{n}/{nope}/{t}").missing_file_name);
        assert!(!render("{n}/{t}").missing_file_name);
        assert!(
            !render("{nope}").missing_file_name,
            "no folders: just an empty name"
        );
    }

    fn render(template: &str) -> Rendered {
        Format::parse(template)
            .unwrap()
            .render_with(&bindings(), MethodRegistry::shared(), &SLASH)
    }

    #[test]
    fn a_path_value_keeps_its_drive_letter() {
        let b = MapBindings::new()
            .with("drive", "D:\\Media\\Serien")
            .with("unc", "\\\\NAS\\Movies")
            .with("n", "Dark: Season");
        let f = |t: &str| {
            Format::parse(t)
                .unwrap()
                .render_with(&b, MethodRegistry::shared(), &SLASH)
                .path
        };
        assert_eq!(f("{drive}/{n}"), "D:/Media/Serien/Dark - Season");
        assert_eq!(f("{unc}/{n}"), "//NAS/Movies/Dark - Season");
        assert_eq!(f("{n}"), "Dark - Season");
    }

    #[test]
    fn parse_segments() {
        let f = Format::parse("a{n}b").unwrap();
        assert_eq!(f.source(), "a{n}b");
        assert_eq!(f.segments().len(), 3);
        assert_eq!(f.segments()[0], Segment::Text("a".into()));
        assert!(matches!(&f.segments()[1], Segment::Block { source, .. } if source == "n"));
    }

    #[test]
    fn block_source_is_trimmed() {
        let f = Format::parse("{ n }").unwrap();
        assert!(matches!(&f.segments()[0], Segment::Block { source, .. } if source == "n"));
    }

    #[test]
    fn text_only_template() {
        assert_eq!(render("plain text").path, "plain text");
        assert!(Format::parse("").unwrap().segments().is_empty());
    }

    #[test]
    fn simple_episode_format() {
        assert_eq!(
            render("{n} - {s00e00} - {t}").path,
            "Firefly - S01E01 - Serenity - Part 1"
        );
    }

    #[test]
    fn missing_bindings_render_empty_and_are_reported() {
        let out = render("{n} ({y}){' CD'+pi}{'.'+lang}");
        assert_eq!(out.path, "Firefly (2002)");
        assert_eq!(out.failures.len(), 2);
        assert_eq!(out.failures[0].source, "' CD'+pi");
        assert_eq!(
            out.failures[0].error,
            EvalError::UndefinedBinding("pi".into())
        );
    }

    #[test]
    fn folders_from_text_and_blocks() {
        assert_eq!(
            render("TV/{n}{'/Season '+s}/{s00e00}").path,
            "TV/Firefly/Season 1/S01E01"
        );
    }

    #[test]
    fn interpolation_and_methods() {
        assert_eq!(
            render("{n.space('.').lower()}.{\"s$s\"}").path,
            "firefly.s1"
        );
    }

    #[test]
    fn closures_inside_blocks() {
        assert_eq!(render("{any{pi}{y}}").path, "2002");
    }

    #[test]
    fn unicode_text_is_preserved() {
        assert_eq!(render("Serien – {n} ✓").path, "Serien – Firefly ✓");
    }

    #[test]
    fn render_uses_platform_separator() {
        let f = Format::parse("a/{n}").unwrap();
        assert_eq!(f.render(&bindings()), format!("a{MAIN_SEPARATOR}Firefly"));
        assert_eq!(RenderOptions::default().separator, MAIN_SEPARATOR);
    }

    #[test]
    fn from_str() {
        let f: Format = "{n}".parse().unwrap();
        assert_eq!(f.segments().len(), 1);
    }

    #[test]
    fn parse_errors() {
        assert_eq!(
            Format::parse("{n").unwrap_err(),
            ParseError::UnclosedBlock { pos: 0 }
        );
        assert!(matches!(
            Format::parse("{}").unwrap_err(),
            ParseError::UnexpectedEnd { .. }
        ));
        assert!(matches!(
            Format::parse("{a b}").unwrap_err(),
            ParseError::UnexpectedToken { .. }
        ));
    }

    #[test]
    fn stray_closing_brace_is_text() {
        assert_eq!(render("a}b").path, "a}b");
    }
}
