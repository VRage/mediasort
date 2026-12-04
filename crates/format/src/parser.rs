//! Recursive-descent parser: tokens → [`Expr`].
//!
//! Precedence (low → high): ternary/elvis, `||`, `&&`, equality (`== != =~ ==~`),
//! relational, additive, multiplicative, unary, postfix (`.` `?.` `[]` calls).

use crate::ast::{BinaryOp, Expr, InterpPart, Literal, UnaryOp};
use crate::error::ParseError;
use crate::lexer::{Spanned, StrPart, Token, lex_expression};

/// Parses a standalone expression such as `n.upper()`.
pub fn parse_expression(src: &str) -> Result<Expr, ParseError> {
    parse_tokens(&lex_expression(src)?)
}

/// Parses an already tokenized expression. All tokens must be consumed.
pub fn parse_tokens(tokens: &[Spanned]) -> Result<Expr, ParseError> {
    let mut parser = Parser { tokens, idx: 0 };
    let expr = parser.ternary()?;
    match tokens.get(parser.idx) {
        Some(extra) => Err(unexpected(extra, "end of expression")),
        None => Ok(expr),
    }
}

fn unexpected(s: &Spanned, expected: &str) -> ParseError {
    ParseError::UnexpectedToken {
        found: format!("{:?}", s.token),
        expected: expected.to_string(),
        pos: s.pos,
    }
}

fn binary(op: BinaryOp, left: Expr, right: Expr) -> Expr {
    Expr::Binary {
        op,
        left: Box::new(left),
        right: Box::new(right),
    }
}

struct Parser<'t> {
    tokens: &'t [Spanned],
    idx: usize,
}

impl<'t> Parser<'t> {
    fn peek(&self) -> Option<&'t Token> {
        self.tokens.get(self.idx).map(|s| &s.token)
    }

    fn advance(&mut self) -> Option<&'t Spanned> {
        let t = self.tokens.get(self.idx)?;
        self.idx += 1;
        Some(t)
    }

    fn eat(&mut self, token: &Token) -> bool {
        if self.peek() == Some(token) {
            self.idx += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, token: &Token, expected: &str) -> Result<(), ParseError> {
        match self.tokens.get(self.idx) {
            Some(s) if &s.token == token => {
                self.idx += 1;
                Ok(())
            }
            Some(s) => Err(unexpected(s, expected)),
            None => Err(ParseError::UnexpectedEnd {
                expected: expected.to_string(),
            }),
        }
    }

    fn ident(&mut self, expected: &str) -> Result<String, ParseError> {
        match self.tokens.get(self.idx) {
            Some(Spanned {
                token: Token::Ident(name),
                ..
            }) => {
                self.idx += 1;
                Ok(name.clone())
            }
            Some(s) => Err(unexpected(s, expected)),
            None => Err(ParseError::UnexpectedEnd {
                expected: expected.to_string(),
            }),
        }
    }

    fn ternary(&mut self) -> Result<Expr, ParseError> {
        let cond = self.or()?;
        if self.eat(&Token::Question) {
            let then = self.ternary()?;
            self.expect(&Token::Colon, "':'")?;
            let otherwise = self.ternary()?;
            return Ok(Expr::Ternary {
                cond: Box::new(cond),
                then: Box::new(then),
                otherwise: Box::new(otherwise),
            });
        }
        if self.eat(&Token::Elvis) {
            let fallback = self.ternary()?;
            return Ok(Expr::Elvis {
                value: Box::new(cond),
                fallback: Box::new(fallback),
            });
        }
        Ok(cond)
    }

    fn or(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.and()?;
        while self.eat(&Token::Or) {
            left = binary(BinaryOp::Or, left, self.and()?);
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.equality()?;
        while self.eat(&Token::And) {
            left = binary(BinaryOp::And, left, self.equality()?);
        }
        Ok(left)
    }

    fn equality(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.relational()?;
        loop {
            let op = match self.peek() {
                Some(Token::Eq) => BinaryOp::Eq,
                Some(Token::Ne) => BinaryOp::Ne,
                Some(Token::Find) => BinaryOp::Find,
                Some(Token::Match) => BinaryOp::Match,
                _ => return Ok(left),
            };
            self.idx += 1;
            left = binary(op, left, self.relational()?);
        }
    }

    fn relational(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.additive()?;
        loop {
            let op = match self.peek() {
                Some(Token::Lt) => BinaryOp::Lt,
                Some(Token::Le) => BinaryOp::Le,
                Some(Token::Gt) => BinaryOp::Gt,
                Some(Token::Ge) => BinaryOp::Ge,
                _ => return Ok(left),
            };
            self.idx += 1;
            left = binary(op, left, self.additive()?);
        }
    }

    fn additive(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.multiplicative()?;
        loop {
            let op = match self.peek() {
                Some(Token::Plus) => BinaryOp::Add,
                Some(Token::Minus) => BinaryOp::Sub,
                _ => return Ok(left),
            };
            self.idx += 1;
            left = binary(op, left, self.multiplicative()?);
        }
    }

    fn multiplicative(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.unary()?;
        loop {
            let op = match self.peek() {
                Some(Token::Star) => BinaryOp::Mul,
                Some(Token::Slash) => BinaryOp::Div,
                Some(Token::Percent) => BinaryOp::Mod,
                _ => return Ok(left),
            };
            self.idx += 1;
            left = binary(op, left, self.unary()?);
        }
    }

    fn unary(&mut self) -> Result<Expr, ParseError> {
        if self.eat(&Token::Not) {
            return Ok(Expr::Unary {
                op: UnaryOp::Not,
                operand: Box::new(self.unary()?),
            });
        }
        if self.eat(&Token::Minus) {
            return Ok(Expr::Unary {
                op: UnaryOp::Neg,
                operand: Box::new(self.unary()?),
            });
        }
        self.postfix()
    }

    fn postfix(&mut self) -> Result<Expr, ParseError> {
        let mut expr = self.primary()?;
        loop {
            match self.peek() {
                Some(Token::Dot | Token::SafeDot) => {
                    self.idx += 1;
                    let name = self.ident("property or method name")?;
                    if matches!(self.peek(), Some(Token::LParen | Token::LBrace)) {
                        let args = self.call_args()?;
                        expr = Expr::MethodCall {
                            target: Box::new(expr),
                            name,
                            args,
                        };
                    } else {
                        expr = Expr::Property {
                            target: Box::new(expr),
                            name,
                        };
                    }
                }
                Some(Token::LBracket) => {
                    self.idx += 1;
                    let index = self.ternary()?;
                    self.expect(&Token::RBracket, "']'")?;
                    expr = Expr::Index {
                        target: Box::new(expr),
                        index: Box::new(index),
                    };
                }
                _ => return Ok(expr),
            }
        }
    }

    /// `(a, b)` optionally followed by trailing closures `{…}{…}`.
    fn call_args(&mut self) -> Result<Vec<Expr>, ParseError> {
        let mut args = Vec::new();
        if self.eat(&Token::LParen) && !self.eat(&Token::RParen) {
            loop {
                args.push(self.ternary()?);
                if self.eat(&Token::RParen) {
                    break;
                }
                self.expect(&Token::Comma, "',' or ')'")?;
            }
        }
        while self.peek() == Some(&Token::LBrace) {
            args.push(self.closure()?);
        }
        Ok(args)
    }

    fn closure(&mut self) -> Result<Expr, ParseError> {
        self.expect(&Token::LBrace, "'{'")?;
        let body = self.ternary()?;
        self.expect(&Token::RBrace, "'}'")?;
        Ok(Expr::Closure(Box::new(body)))
    }

    fn primary(&mut self) -> Result<Expr, ParseError> {
        let Some(spanned) = self.advance() else {
            return Err(ParseError::UnexpectedEnd {
                expected: "expression".into(),
            });
        };
        match &spanned.token {
            Token::Ident(name) => match name.as_str() {
                "true" => Ok(Expr::Literal(Literal::Bool(true))),
                "false" => Ok(Expr::Literal(Literal::Bool(false))),
                _ if matches!(self.peek(), Some(Token::LParen | Token::LBrace)) => {
                    Ok(Expr::FunctionCall {
                        name: name.clone(),
                        args: self.call_args()?,
                    })
                }
                _ => Ok(Expr::Binding(name.clone())),
            },
            Token::Int(i) => Ok(Expr::Literal(Literal::Int(*i))),
            Token::Float(f) => Ok(Expr::Literal(Literal::Float(*f))),
            Token::Str(s) => Ok(Expr::Literal(Literal::Str(s.clone()))),
            Token::GStr(parts) => {
                let parts = parts
                    .iter()
                    .map(|p| match p {
                        StrPart::Lit(l) => Ok(InterpPart::Lit(l.clone())),
                        StrPart::Expr(src) => parse_expression(src).map(InterpPart::Expr),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(Expr::Interpolated(parts))
            }
            Token::Regex(r) => Ok(Expr::Regex(r.clone())),
            Token::LParen => {
                let expr = self.ternary()?;
                self.expect(&Token::RParen, "')'")?;
                Ok(expr)
            }
            Token::LBracket => {
                let mut items = Vec::new();
                if !self.eat(&Token::RBracket) {
                    loop {
                        items.push(self.ternary()?);
                        if self.eat(&Token::RBracket) {
                            break;
                        }
                        self.expect(&Token::Comma, "',' or ']'")?;
                    }
                }
                Ok(Expr::List(items))
            }
            Token::LBrace => {
                self.idx -= 1;
                self.closure()
            }
            _ => Err(unexpected(spanned, "expression")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> Expr {
        parse_expression(src).unwrap()
    }

    fn b(name: &str) -> Expr {
        Expr::Binding(name.into())
    }

    fn s(v: &str) -> Expr {
        Expr::Literal(Literal::Str(v.into()))
    }

    fn int(v: i64) -> Expr {
        Expr::Literal(Literal::Int(v))
    }

    fn prop(target: Expr, name: &str) -> Expr {
        Expr::Property {
            target: Box::new(target),
            name: name.into(),
        }
    }

    #[test]
    fn binding() {
        assert_eq!(parse("n"), b("n"));
    }

    #[test]
    fn literals() {
        assert_eq!(parse("1"), int(1));
        assert_eq!(parse("1.5"), Expr::Literal(Literal::Float(1.5)));
        assert_eq!(parse("'x'"), s("x"));
        assert_eq!(parse("true"), Expr::Literal(Literal::Bool(true)));
        assert_eq!(parse("false"), Expr::Literal(Literal::Bool(false)));
        assert_eq!(parse("/de/"), Expr::Regex("de".into()));
    }

    #[test]
    fn property_chain() {
        assert_eq!(parse("localize.de.n"), prop(prop(b("localize"), "de"), "n"));
    }

    #[test]
    fn safe_navigation_is_property_access() {
        assert_eq!(parse("a?.b"), prop(b("a"), "b"));
    }

    #[test]
    fn method_call_with_arguments() {
        assert_eq!(
            parse("n.replace('a', 'b')"),
            Expr::MethodCall {
                target: Box::new(b("n")),
                name: "replace".into(),
                args: vec![s("a"), s("b")]
            }
        );
    }

    #[test]
    fn method_call_without_arguments() {
        assert_eq!(
            parse("n.upper()"),
            Expr::MethodCall {
                target: Box::new(b("n")),
                name: "upper".into(),
                args: vec![]
            }
        );
    }

    #[test]
    fn method_call_with_closure() {
        assert_eq!(
            parse("x.each{it}"),
            Expr::MethodCall {
                target: Box::new(b("x")),
                name: "each".into(),
                args: vec![Expr::Closure(Box::new(b("it")))]
            }
        );
    }

    #[test]
    fn chained_method_calls() {
        let e = parse("n.space('.').lower()");
        let Expr::MethodCall { target, name, .. } = e else {
            panic!()
        };
        assert_eq!(name, "lower");
        assert!(matches!(*target, Expr::MethodCall { ref name, .. } if name == "space"));
    }

    #[test]
    fn function_call_with_closures() {
        assert_eq!(
            parse("any{a}{b}"),
            Expr::FunctionCall {
                name: "any".into(),
                args: vec![
                    Expr::Closure(Box::new(b("a"))),
                    Expr::Closure(Box::new(b("b")))
                ]
            }
        );
    }

    #[test]
    fn function_call_with_parens() {
        assert_eq!(
            parse("f(1)"),
            Expr::FunctionCall {
                name: "f".into(),
                args: vec![int(1)]
            }
        );
    }

    #[test]
    fn index() {
        assert_eq!(
            parse("genres[0]"),
            Expr::Index {
                target: Box::new(b("genres")),
                index: Box::new(int(0))
            }
        );
    }

    #[test]
    fn list_literal() {
        assert_eq!(parse("[]"), Expr::List(vec![]));
        assert_eq!(parse("[1, 'a']"), Expr::List(vec![int(1), s("a")]));
    }

    #[test]
    fn standalone_closure() {
        assert_eq!(parse("{a}"), Expr::Closure(Box::new(b("a"))));
    }

    #[test]
    fn unary_operators() {
        assert_eq!(
            parse("!a"),
            Expr::Unary {
                op: UnaryOp::Not,
                operand: Box::new(b("a"))
            }
        );
        assert_eq!(
            parse("-1"),
            Expr::Unary {
                op: UnaryOp::Neg,
                operand: Box::new(int(1))
            }
        );
    }

    #[test]
    fn additive_binds_tighter_than_equality() {
        assert_eq!(
            parse("'a' + b == c"),
            binary(BinaryOp::Eq, binary(BinaryOp::Add, s("a"), b("b")), b("c"))
        );
    }

    #[test]
    fn multiplicative_binds_tighter_than_additive() {
        assert_eq!(
            parse("1 + 2 * 3"),
            binary(BinaryOp::Add, int(1), binary(BinaryOp::Mul, int(2), int(3)))
        );
        assert_eq!(
            parse("a / 2 % 3"),
            binary(BinaryOp::Mod, binary(BinaryOp::Div, b("a"), int(2)), int(3))
        );
        assert_eq!(parse("1 - 2"), binary(BinaryOp::Sub, int(1), int(2)));
    }

    #[test]
    fn and_binds_tighter_than_or() {
        assert_eq!(
            parse("a || b && c"),
            binary(BinaryOp::Or, b("a"), binary(BinaryOp::And, b("b"), b("c")))
        );
    }

    #[test]
    fn relational_operators() {
        assert_eq!(parse("a < 1"), binary(BinaryOp::Lt, b("a"), int(1)));
        assert_eq!(parse("a <= 1"), binary(BinaryOp::Le, b("a"), int(1)));
        assert_eq!(parse("a > 1"), binary(BinaryOp::Gt, b("a"), int(1)));
        assert_eq!(parse("a >= 1"), binary(BinaryOp::Ge, b("a"), int(1)));
    }

    #[test]
    fn equality_operators() {
        assert_eq!(parse("a != 1"), binary(BinaryOp::Ne, b("a"), int(1)));
        assert_eq!(
            parse("a ==~ /x/"),
            binary(BinaryOp::Match, b("a"), Expr::Regex("x".into()))
        );
    }

    #[test]
    fn ternary_with_regex_find() {
        assert_eq!(
            parse("audio.language =~ /de/ ? localize.de.n : n"),
            Expr::Ternary {
                cond: Box::new(binary(
                    BinaryOp::Find,
                    prop(b("audio"), "language"),
                    Expr::Regex("de".into())
                )),
                then: Box::new(prop(prop(b("localize"), "de"), "n")),
                otherwise: Box::new(b("n")),
            }
        );
    }

    #[test]
    fn elvis() {
        assert_eq!(
            parse("a ?: b"),
            Expr::Elvis {
                value: Box::new(b("a")),
                fallback: Box::new(b("b"))
            }
        );
    }

    #[test]
    fn interpolated_string() {
        assert_eq!(
            parse("\" CD$pi\""),
            Expr::Interpolated(vec![
                InterpPart::Lit(" CD".into()),
                InterpPart::Expr(b("pi"))
            ])
        );
    }

    #[test]
    fn parentheses() {
        assert_eq!(
            parse("(1 + 2) * 3"),
            binary(BinaryOp::Mul, binary(BinaryOp::Add, int(1), int(2)), int(3))
        );
    }

    #[test]
    fn errors() {
        assert_eq!(
            parse_expression("").unwrap_err(),
            ParseError::UnexpectedEnd {
                expected: "expression".into()
            }
        );
        assert!(matches!(
            parse_expression("a b").unwrap_err(),
            ParseError::UnexpectedToken { pos: 2, .. }
        ));
        assert_eq!(
            parse_expression("a ? b").unwrap_err(),
            ParseError::UnexpectedEnd {
                expected: "':'".into()
            }
        );
        assert_eq!(
            parse_expression("(a").unwrap_err(),
            ParseError::UnexpectedEnd {
                expected: "')'".into()
            }
        );
        assert!(matches!(
            parse_expression("f(a b)").unwrap_err(),
            ParseError::UnexpectedToken { .. }
        ));
        assert!(matches!(
            parse_expression("[a b]").unwrap_err(),
            ParseError::UnexpectedToken { .. }
        ));
        assert!(matches!(
            parse_expression("a.1").unwrap_err(),
            ParseError::UnexpectedToken { .. }
        ));
        assert_eq!(
            parse_expression("a.").unwrap_err(),
            ParseError::UnexpectedEnd {
                expected: "property or method name".into()
            }
        );
        assert!(matches!(
            parse_expression(")").unwrap_err(),
            ParseError::UnexpectedToken { .. }
        ));
        assert!(matches!(
            parse_expression("\"${a b}\"").unwrap_err(),
            ParseError::UnexpectedToken { .. }
        ));
        assert_eq!(
            parse_expression("a[1").unwrap_err(),
            ParseError::UnexpectedEnd {
                expected: "']'".into()
            }
        );
    }
}
