//! Tokenizer for format expressions.

use crate::error::ParseError;

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Ident(String),
    Int(i64),
    Float(f64),
    /// Plain string literal (single quotes, or double quotes without interpolation).
    Str(String),
    /// Double-quoted string with `$name` / `${expr}` interpolation.
    GStr(Vec<StrPart>),
    Regex(String),
    Dot,
    SafeDot,
    Comma,
    Colon,
    Question,
    Elvis,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Not,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    /// `=~` (regex find)
    Find,
    /// `==~` (regex full match)
    Match,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StrPart {
    Lit(String),
    /// Source of an interpolated expression.
    Expr(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Spanned {
    pub token: Token,
    /// Byte offset in the source.
    pub pos: usize,
}

/// Tokens of one `{…}` template block and the byte offset of its closing brace.
#[derive(Debug, Clone, PartialEq)]
pub struct LexedBlock {
    pub tokens: Vec<Spanned>,
    pub end: usize,
}

/// Lexes a template block. `start` is the byte offset right after the opening `{`.
pub fn lex_block(src: &str, start: usize) -> Result<LexedBlock, ParseError> {
    let mut lexer = Lexer::new(src, start);
    let tokens = lexer.run(true)?;
    match lexer.block_end {
        Some(end) => Ok(LexedBlock { tokens, end }),
        None => Err(ParseError::UnclosedBlock {
            pos: start.saturating_sub(1),
        }),
    }
}

/// Lexes a complete standalone expression.
pub fn lex_expression(src: &str) -> Result<Vec<Spanned>, ParseError> {
    Lexer::new(src, 0).run(false)
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// A `/` starts a regex unless the previous token ends a value (then it is a division).
fn regex_allowed(previous: Option<&Spanned>) -> bool {
    !matches!(
        previous.map(|s| &s.token),
        Some(
            Token::Ident(_)
                | Token::Int(_)
                | Token::Float(_)
                | Token::Str(_)
                | Token::GStr(_)
                | Token::Regex(_)
                | Token::RParen
                | Token::RBracket
                | Token::RBrace
        )
    )
}

fn flush(lit: &mut String, parts: &mut Vec<StrPart>) {
    if !lit.is_empty() {
        parts.push(StrPart::Lit(std::mem::take(lit)));
    }
}

struct Lexer<'a> {
    src: &'a str,
    origin: usize,
    pos: usize,
    block_end: Option<usize>,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str, pos: usize) -> Self {
        Self {
            src,
            origin: pos,
            pos,
            block_end: None,
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.src[self.pos..].chars().nth(n)
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn starts_with(&self, s: &str) -> bool {
        self.src[self.pos..].starts_with(s)
    }

    fn eat_while(&mut self, f: impl Fn(char) -> bool) {
        while self.peek().is_some_and(&f) {
            self.bump();
        }
    }

    fn run(&mut self, in_block: bool) -> Result<Vec<Spanned>, ParseError> {
        let mut tokens: Vec<Spanned> = Vec::new();
        let mut depth = 0usize;
        loop {
            self.eat_while(char::is_whitespace);
            let start = self.pos;
            let Some(c) = self.peek() else {
                if in_block {
                    return Err(ParseError::UnclosedBlock {
                        pos: self.origin.saturating_sub(1),
                    });
                }
                return Ok(tokens);
            };
            let token = match c {
                '{' => {
                    self.bump();
                    depth += 1;
                    Token::LBrace
                }
                '}' if depth == 0 => {
                    if in_block {
                        self.block_end = Some(start);
                        return Ok(tokens);
                    }
                    return Err(ParseError::UnexpectedChar { ch: c, pos: start });
                }
                '}' => {
                    self.bump();
                    depth -= 1;
                    Token::RBrace
                }
                '\'' => self.single_quoted(start)?,
                '"' => self.double_quoted(start)?,
                '/' if regex_allowed(tokens.last()) => self.regex(start)?,
                c if c.is_ascii_digit() => self.number(start)?,
                c if is_ident_start(c) => self.ident(start),
                c => self.operator(c, start)?,
            };
            tokens.push(Spanned { token, pos: start });
        }
    }

    fn escape(&mut self, start: usize) -> Result<String, ParseError> {
        Ok(match self.bump() {
            None => return Err(ParseError::UnterminatedString { pos: start }),
            Some('n') => "\n".into(),
            Some('t') => "\t".into(),
            Some('r') => "\r".into(),
            Some('\\') => "\\".into(),
            Some('\'') => "'".into(),
            Some('"') => "\"".into(),
            Some('$') => "$".into(),
            Some(other) => format!("\\{other}"),
        })
    }

    fn single_quoted(&mut self, start: usize) -> Result<Token, ParseError> {
        self.bump();
        let mut s = String::new();
        loop {
            match self.bump() {
                None => return Err(ParseError::UnterminatedString { pos: start }),
                Some('\'') => return Ok(Token::Str(s)),
                Some('\\') => s.push_str(&self.escape(start)?),
                Some(c) => s.push(c),
            }
        }
    }

    fn double_quoted(&mut self, start: usize) -> Result<Token, ParseError> {
        self.bump();
        let mut parts = Vec::new();
        let mut lit = String::new();
        let mut has_expr = false;
        loop {
            match self.bump() {
                None => return Err(ParseError::UnterminatedString { pos: start }),
                Some('"') => break,
                Some('\\') => lit.push_str(&self.escape(start)?),
                Some('$') if self.peek() == Some('{') => {
                    self.bump();
                    let inner_start = self.pos;
                    let mut depth = 1;
                    loop {
                        match self.bump() {
                            None => return Err(ParseError::UnterminatedString { pos: start }),
                            Some('{') => depth += 1,
                            Some('}') => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            Some(_) => {}
                        }
                    }
                    flush(&mut lit, &mut parts);
                    parts.push(StrPart::Expr(
                        self.src[inner_start..self.pos - 1].to_string(),
                    ));
                    has_expr = true;
                }
                Some('$') if self.peek().is_some_and(is_ident_start) => {
                    let expr_start = self.pos;
                    loop {
                        self.eat_while(is_ident_char);
                        if self.peek() == Some('.') && self.peek_at(1).is_some_and(is_ident_start) {
                            self.bump();
                        } else {
                            break;
                        }
                    }
                    flush(&mut lit, &mut parts);
                    parts.push(StrPart::Expr(self.src[expr_start..self.pos].to_string()));
                    has_expr = true;
                }
                Some(c) => lit.push(c),
            }
        }
        flush(&mut lit, &mut parts);
        if has_expr {
            return Ok(Token::GStr(parts));
        }
        let text = parts
            .into_iter()
            .map(|p| match p {
                StrPart::Lit(l) | StrPart::Expr(l) => l,
            })
            .collect();
        Ok(Token::Str(text))
    }

    fn regex(&mut self, start: usize) -> Result<Token, ParseError> {
        self.bump();
        let mut s = String::new();
        loop {
            match self.bump() {
                None => return Err(ParseError::UnterminatedRegex { pos: start }),
                Some('/') => return Ok(Token::Regex(s)),
                Some('\\') if self.peek() == Some('/') => {
                    self.bump();
                    s.push('/');
                }
                Some('\\') => {
                    s.push('\\');
                    match self.bump() {
                        Some(c) => s.push(c),
                        None => return Err(ParseError::UnterminatedRegex { pos: start }),
                    }
                }
                Some(c) => s.push(c),
            }
        }
    }

    fn number(&mut self, start: usize) -> Result<Token, ParseError> {
        self.eat_while(|c| c.is_ascii_digit());
        let is_float =
            self.peek() == Some('.') && self.peek_at(1).is_some_and(|c| c.is_ascii_digit());
        if is_float {
            self.bump();
            self.eat_while(|c| c.is_ascii_digit());
        }
        let text = &self.src[start..self.pos];
        let invalid = |_| ParseError::InvalidNumber { pos: start };
        if is_float {
            text.parse()
                .map(Token::Float)
                .map_err(|e: std::num::ParseFloatError| invalid(e.to_string()))
        } else {
            text.parse()
                .map(Token::Int)
                .map_err(|e: std::num::ParseIntError| invalid(e.to_string()))
        }
    }

    fn ident(&mut self, start: usize) -> Token {
        self.eat_while(is_ident_char);
        Token::Ident(self.src[start..self.pos].to_string())
    }

    fn operator(&mut self, c: char, start: usize) -> Result<Token, ParseError> {
        const MULTI: [(&str, Token); 10] = [
            ("==~", Token::Match),
            ("==", Token::Eq),
            ("=~", Token::Find),
            ("!=", Token::Ne),
            ("<=", Token::Le),
            (">=", Token::Ge),
            ("&&", Token::And),
            ("||", Token::Or),
            ("?.", Token::SafeDot),
            ("?:", Token::Elvis),
        ];
        for (text, token) in MULTI {
            if self.starts_with(text) {
                self.pos += text.len();
                return Ok(token);
            }
        }
        let token = match c {
            '.' => Token::Dot,
            ',' => Token::Comma,
            ':' => Token::Colon,
            '?' => Token::Question,
            '(' => Token::LParen,
            ')' => Token::RParen,
            '[' => Token::LBracket,
            ']' => Token::RBracket,
            '+' => Token::Plus,
            '-' => Token::Minus,
            '*' => Token::Star,
            '/' => Token::Slash,
            '%' => Token::Percent,
            '!' => Token::Not,
            '<' => Token::Lt,
            '>' => Token::Gt,
            _ => return Err(ParseError::UnexpectedChar { ch: c, pos: start }),
        };
        self.bump();
        Ok(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(src: &str) -> Vec<Token> {
        lex_expression(src)
            .unwrap()
            .into_iter()
            .map(|s| s.token)
            .collect()
    }

    fn ident(s: &str) -> Token {
        Token::Ident(s.into())
    }

    #[test]
    fn identifier() {
        assert_eq!(tokens("n"), vec![ident("n")]);
        assert_eq!(
            tokens("s00e00 _x ä1"),
            vec![ident("s00e00"), ident("_x"), ident("ä1")]
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(tokens("42 2.5"), vec![Token::Int(42), Token::Float(2.5)]);
    }

    #[test]
    fn number_followed_by_method_dot_is_int() {
        assert_eq!(tokens("1.x"), vec![Token::Int(1), Token::Dot, ident("x")]);
    }

    #[test]
    fn integer_overflow_is_invalid_number() {
        assert_eq!(
            lex_expression("99999999999999999999").unwrap_err(),
            ParseError::InvalidNumber { pos: 0 }
        );
    }

    #[test]
    fn method_call() {
        assert_eq!(
            tokens("s.pad(2)"),
            vec![
                ident("s"),
                Token::Dot,
                ident("pad"),
                Token::LParen,
                Token::Int(2),
                Token::RParen
            ]
        );
    }

    #[test]
    fn all_operators() {
        assert_eq!(
            tokens("==~ == =~ != <= >= && || ?. ?: . , : ? ( ) [ ] + - * % ! < >"),
            vec![
                Token::Match,
                Token::Eq,
                Token::Find,
                Token::Ne,
                Token::Le,
                Token::Ge,
                Token::And,
                Token::Or,
                Token::SafeDot,
                Token::Elvis,
                Token::Dot,
                Token::Comma,
                Token::Colon,
                Token::Question,
                Token::LParen,
                Token::RParen,
                Token::LBracket,
                Token::RBracket,
                Token::Plus,
                Token::Minus,
                Token::Star,
                Token::Percent,
                Token::Not,
                Token::Lt,
                Token::Gt,
            ]
        );
    }

    #[test]
    fn single_quoted_string_with_escapes() {
        assert_eq!(
            tokens(r"'it\'s \\ \n \t \r \q'"),
            vec![Token::Str("it's \\ \n \t \r \\q".into())]
        );
    }

    #[test]
    fn single_quoted_string_does_not_interpolate() {
        assert_eq!(tokens("'$pi'"), vec![Token::Str("$pi".into())]);
    }

    #[test]
    fn double_quoted_plain_string() {
        assert_eq!(
            tokens(r#""_ \"x\" \$""#),
            vec![Token::Str("_ \"x\" $".into())]
        );
    }

    #[test]
    fn double_quoted_with_variable() {
        assert_eq!(
            tokens(r#"" CD$pi""#),
            vec![Token::GStr(vec![
                StrPart::Lit(" CD".into()),
                StrPart::Expr("pi".into())
            ])]
        );
    }

    #[test]
    fn double_quoted_with_dotted_variable() {
        assert_eq!(
            tokens(r#""$lang.ISO3!""#),
            vec![Token::GStr(vec![
                StrPart::Expr("lang.ISO3".into()),
                StrPart::Lit("!".into())
            ])]
        );
    }

    #[test]
    fn double_quoted_with_expression() {
        assert_eq!(
            tokens(r#""[${n.replace('a', '{b}')}]""#),
            vec![Token::GStr(vec![
                StrPart::Lit("[".into()),
                StrPart::Expr("n.replace('a', '{b}')".into()),
                StrPart::Lit("]".into()),
            ])]
        );
    }

    #[test]
    fn lone_dollar_is_literal() {
        assert_eq!(tokens(r#""5 $""#), vec![Token::Str("5 $".into())]);
    }

    #[test]
    fn regex_after_operator() {
        assert_eq!(
            tokens("a =~ /de/"),
            vec![ident("a"), Token::Find, Token::Regex("de".into())]
        );
    }

    #[test]
    fn regex_as_first_argument() {
        assert_eq!(
            tokens(r"x(/\d+/)"),
            vec![
                ident("x"),
                Token::LParen,
                Token::Regex(r"\d+".into()),
                Token::RParen
            ]
        );
    }

    #[test]
    fn regex_escaped_slash() {
        assert_eq!(
            tokens(r"=~ /a\/b/"),
            vec![Token::Find, Token::Regex("a/b".into())]
        );
    }

    #[test]
    fn slash_after_value_is_division() {
        assert_eq!(
            tokens("a / 2"),
            vec![ident("a"), Token::Slash, Token::Int(2)]
        );
        assert_eq!(
            tokens("(a) / 2"),
            vec![
                Token::LParen,
                ident("a"),
                Token::RParen,
                Token::Slash,
                Token::Int(2)
            ]
        );
    }

    #[test]
    fn positions_are_byte_offsets() {
        let spans = lex_expression("ab + c").unwrap();
        let positions: Vec<usize> = spans.iter().map(|s| s.pos).collect();
        assert_eq!(positions, vec![0, 3, 5]);
    }

    #[test]
    fn block_end_is_found() {
        let block = lex_block("{n} rest", 1).unwrap();
        assert_eq!(block.end, 2);
        assert_eq!(block.tokens.len(), 1);
    }

    #[test]
    fn block_with_nested_closures() {
        let src = "{any{a}{b}}x";
        let block = lex_block(src, 1).unwrap();
        assert_eq!(block.end, 10);
        assert_eq!(&src[block.end..], "}x");
    }

    #[test]
    fn block_brace_inside_string_is_ignored() {
        let src = "{'}' + \"}\"}";
        assert_eq!(lex_block(src, 1).unwrap().end, src.len() - 1);
    }

    #[test]
    fn unclosed_block() {
        assert_eq!(
            lex_block("{n", 1).unwrap_err(),
            ParseError::UnclosedBlock { pos: 0 }
        );
    }

    #[test]
    fn stray_closing_brace_in_expression() {
        assert_eq!(
            lex_expression("a}").unwrap_err(),
            ParseError::UnexpectedChar { ch: '}', pos: 1 }
        );
    }

    #[test]
    fn braces_inside_expression_are_tokens() {
        assert_eq!(
            tokens("{a}"),
            vec![Token::LBrace, ident("a"), Token::RBrace]
        );
    }

    #[test]
    fn unterminated_literals() {
        assert_eq!(
            lex_expression("'abc").unwrap_err(),
            ParseError::UnterminatedString { pos: 0 }
        );
        assert_eq!(
            lex_expression("\"abc").unwrap_err(),
            ParseError::UnterminatedString { pos: 0 }
        );
        assert_eq!(
            lex_expression("\"${abc\"").unwrap_err(),
            ParseError::UnterminatedString { pos: 0 }
        );
        assert_eq!(
            lex_expression("'a\\").unwrap_err(),
            ParseError::UnterminatedString { pos: 0 }
        );
        assert_eq!(
            lex_expression("=~ /abc").unwrap_err(),
            ParseError::UnterminatedRegex { pos: 3 }
        );
        assert_eq!(
            lex_expression("=~ /a\\").unwrap_err(),
            ParseError::UnterminatedRegex { pos: 3 }
        );
    }

    #[test]
    fn unexpected_characters() {
        assert_eq!(
            lex_expression("a # b").unwrap_err(),
            ParseError::UnexpectedChar { ch: '#', pos: 2 }
        );
        assert_eq!(
            lex_expression("a = b").unwrap_err(),
            ParseError::UnexpectedChar { ch: '=', pos: 2 }
        );
        assert_eq!(
            lex_expression("a & b").unwrap_err(),
            ParseError::UnexpectedChar { ch: '&', pos: 2 }
        );
    }
}
