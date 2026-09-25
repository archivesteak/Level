//! Tokens of the expression language.

use crate::Color;
use crate::expr::ExprDiag;
use crate::expr::ast::Span;

/// A token kind.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Tok<'s> {
    Number(f64),
    Str(String),
    Color(Color),
    Ident(&'s str),
    /// `@name`, without the `@`.
    Palette(&'s str),
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Dot,
    Question,
    QuestionQuestion,
    Colon,
    Arrow,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    Bang,
    Eof,
}

impl Tok<'_> {
    /// How the token reads in messages.
    pub(crate) fn describe(&self) -> String {
        match self {
            Tok::Number(_) => "a number".into(),
            Tok::Str(_) => "a string".into(),
            Tok::Color(_) => "a colour".into(),
            Tok::Ident(name) => format!("`{name}`"),
            Tok::Palette(name) => format!("`@{name}`"),
            Tok::Eof => "the end of the expression".into(),
            other => format!("`{}`", other.symbol()),
        }
    }

    fn symbol(&self) -> &'static str {
        match self {
            Tok::LParen => "(",
            Tok::RParen => ")",
            Tok::LBracket => "[",
            Tok::RBracket => "]",
            Tok::Comma => ",",
            Tok::Dot => ".",
            Tok::Question => "?",
            Tok::QuestionQuestion => "??",
            Tok::Colon => ":",
            Tok::Arrow => "=>",
            Tok::Plus => "+",
            Tok::Minus => "-",
            Tok::Star => "*",
            Tok::Slash => "/",
            Tok::Percent => "%",
            Tok::EqEq => "==",
            Tok::NotEq => "!=",
            Tok::Lt => "<",
            Tok::Le => "<=",
            Tok::Gt => ">",
            Tok::Ge => ">=",
            Tok::AndAnd => "&&",
            Tok::OrOr => "||",
            Tok::Bang => "!",
            _ => "",
        }
    }
}

/// A token and where it is.
#[derive(Clone, Debug)]
pub(crate) struct Token<'s> {
    pub(crate) tok: Tok<'s>,
    pub(crate) span: Span,
}

/// Splits `src` into tokens, ending with [`Tok::Eof`].
pub(crate) fn tokenize(src: &str) -> Result<Vec<Token<'_>>, ExprDiag> {
    let bytes = src.as_bytes();
    let mut tokens = Vec::with_capacity(src.len() / 3 + 2);
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        let start = i;
        let single = |tok: Tok<'static>, len: usize| (tok, len);
        let (tok, len) = match c {
            b' ' | b'\t' | b'\n' | b'\r' => {
                i += 1;
                continue;
            }
            b'(' => single(Tok::LParen, 1),
            b')' => single(Tok::RParen, 1),
            b'[' => single(Tok::LBracket, 1),
            b']' => single(Tok::RBracket, 1),
            b',' => single(Tok::Comma, 1),
            b':' => single(Tok::Colon, 1),
            b'+' => single(Tok::Plus, 1),
            b'-' => single(Tok::Minus, 1),
            b'*' => single(Tok::Star, 1),
            b'/' => single(Tok::Slash, 1),
            b'%' => single(Tok::Percent, 1),
            b'?' if bytes.get(i + 1) == Some(&b'?') => single(Tok::QuestionQuestion, 2),
            b'?' => single(Tok::Question, 1),
            b'=' if bytes.get(i + 1) == Some(&b'=') => single(Tok::EqEq, 2),
            b'=' if bytes.get(i + 1) == Some(&b'>') => single(Tok::Arrow, 2),
            b'=' => {
                return Err(
                    ExprDiag::syntax(Span::new(i, i + 1), "unexpected `=`").with_hint("use `==` to compare values")
                );
            }
            b'!' if bytes.get(i + 1) == Some(&b'=') => single(Tok::NotEq, 2),
            b'!' => single(Tok::Bang, 1),
            b'<' if bytes.get(i + 1) == Some(&b'=') => single(Tok::Le, 2),
            b'<' => single(Tok::Lt, 1),
            b'>' if bytes.get(i + 1) == Some(&b'=') => single(Tok::Ge, 2),
            b'>' => single(Tok::Gt, 1),
            b'&' if bytes.get(i + 1) == Some(&b'&') => single(Tok::AndAnd, 2),
            b'&' => {
                return Err(ExprDiag::syntax(Span::new(i, i + 1), "unexpected `&`").with_hint("use `&&` for \"and\""));
            }
            b'|' if bytes.get(i + 1) == Some(&b'|') => single(Tok::OrOr, 2),
            b'|' => {
                return Err(ExprDiag::syntax(Span::new(i, i + 1), "unexpected `|`").with_hint("use `||` for \"or\""));
            }
            b'.' if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) => {
                let (n, len) = number(src, i)?;
                (Tok::Number(n), len)
            }
            b'.' => single(Tok::Dot, 1),
            b'0'..=b'9' => {
                let (n, len) = number(src, i)?;
                (Tok::Number(n), len)
            }
            b'\'' | b'"' => {
                let (text, len) = string(src, i)?;
                (Tok::Str(text), len)
            }
            b'#' => {
                let len = 1 + word_len(&bytes[i + 1..]);
                let digits = &src[i + 1..i + len];
                let color = Color::from_hex_digits(digits).ok_or_else(|| {
                    ExprDiag::syntax(Span::new(i, i + len), format!("invalid colour `#{digits}`"))
                        .with_hint("a hex colour has 3, 4, 6 or 8 hex digits, like #f80 or #ff8800cc")
                })?;
                (Tok::Color(color), len)
            }
            b'@' => {
                let len = word_len(&bytes[i + 1..]);
                if len == 0 {
                    return Err(ExprDiag::syntax(Span::new(i, i + 1), "expected a palette token name after `@`")
                        .with_hint("palette tokens look like @water"));
                }
                (Tok::Palette(&src[i + 1..i + 1 + len]), len + 1)
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let len = word_len(&bytes[i..]);
                (Tok::Ident(&src[i..i + len]), len)
            }
            _ => {
                let ch = src[i..].chars().next().unwrap_or('?');
                let span = Span::new(i, i + ch.len_utf8());
                let diag = ExprDiag::syntax(span, format!("unexpected character `{ch}`"));
                return Err(match ch {
                    '`' | '‘' | '’' | '“' | '”' => diag.with_hint("quote strings with ' or \""),
                    ';' => diag.with_hint("an expression is a single value, without `;`"),
                    _ => diag,
                });
            }
        };
        i += len;
        tokens.push(Token { tok, span: Span::new(start, i) });
    }
    tokens.push(Token { tok: Tok::Eof, span: Span::new(src.len(), src.len()) });
    Ok(tokens)
}

/// The length of an identifier-like run: ASCII letters, digits and `_`.
fn word_len(bytes: &[u8]) -> usize {
    bytes.iter().take_while(|b| b.is_ascii_alphanumeric() || **b == b'_').count()
}

/// Scans a number literal: `digits [. digits] [e [+-] digits]` or `. digits …`.
fn number(src: &str, start: usize) -> Result<(f64, usize), ExprDiag> {
    let bytes = src.as_bytes();
    let mut i = start;
    let digits = |i: &mut usize| {
        while bytes.get(*i).is_some_and(u8::is_ascii_digit) {
            *i += 1;
        }
    };
    digits(&mut i);
    if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
        i += 1;
        digits(&mut i);
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(bytes.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        if bytes.get(j).is_some_and(u8::is_ascii_digit) {
            i = j;
            digits(&mut i);
        }
    }
    let trailing = word_len(&bytes[i..]);
    if trailing > 0 {
        let span = Span::new(start, i + trailing);
        let text = &src[start..i + trailing];
        return Err(ExprDiag::syntax(span, format!("invalid number `{text}`"))
            .with_hint("numbers have no units: sizes are in dp, angles in degrees"));
    }
    let text = &src[start..i];
    match text.parse::<f64>() {
        Ok(n) if n.is_finite() => Ok((n, i - start)),
        _ => Err(ExprDiag::syntax(Span::new(start, i), format!("number `{text}` is out of range"))),
    }
}

/// Scans a quoted string with escapes, returning its value and length.
fn string(src: &str, start: usize) -> Result<(String, usize), ExprDiag> {
    let quote = src.as_bytes()[start];
    let mut out = String::new();
    let mut chars = src[start + 1..].char_indices();
    while let Some((offset, c)) = chars.next() {
        let at = start + 1 + offset;
        match c {
            c if c as u32 == u32::from(quote) => return Ok((out, at + 1 - start)),
            '\\' => {
                let Some((_, escaped)) = chars.next() else { break };
                match escaped {
                    '\\' | '\'' | '"' | '/' => out.push(escaped),
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'u' => {
                        let rest = &src[at + 2..];
                        let (code, len) = unicode_escape(rest).ok_or_else(|| {
                            ExprDiag::syntax(Span::new(at, at + 2), "invalid unicode escape")
                                .with_hint("write \\u{e9} or \\u00e9")
                        })?;
                        out.push(code);
                        for _ in 0..len {
                            chars.next();
                        }
                    }
                    other => {
                        return Err(ExprDiag::syntax(
                            Span::new(at, at + 1 + other.len_utf8()),
                            format!("invalid escape `\\{other}`"),
                        )
                        .with_hint("valid escapes are \\\\ \\' \\\" \\n \\t \\r and \\u{…}"));
                    }
                }
            }
            _ => out.push(c),
        }
    }
    let q = quote as char;
    Err(ExprDiag::syntax(Span::new(start, src.len()), "unterminated string").with_hint(format!("add a closing {q}")))
}

/// Parses the part after `\u`: `{hex…}` or four hex digits. Returns the char and how many chars were consumed.
fn unicode_escape(rest: &str) -> Option<(char, usize)> {
    if let Some(body) = rest.strip_prefix('{') {
        let end = body.find('}')?;
        let hex = &body[..end];
        if hex.is_empty() || hex.len() > 6 {
            return None;
        }
        let code = u32::from_str_radix(hex, 16).ok()?;
        Some((char::from_u32(code)?, end + 2))
    } else {
        let hex = rest.get(..4)?;
        let code = u32::from_str_radix(hex, 16).ok()?;
        Some((char::from_u32(code)?, 4))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<Tok<'_>> {
        tokenize(src).unwrap().into_iter().map(|t| t.tok).collect()
    }

    #[test]
    fn operators_and_literals() {
        assert_eq!(
            kinds("a<=b ?? 'x' => #fff @land .5 1e3"),
            vec![
                Tok::Ident("a"),
                Tok::Le,
                Tok::Ident("b"),
                Tok::QuestionQuestion,
                Tok::Str("x".into()),
                Tok::Arrow,
                Tok::Color(Color::WHITE),
                Tok::Palette("land"),
                Tok::Number(0.5),
                Tok::Number(1000.0),
                Tok::Eof
            ]
        );
        assert_eq!(kinds("state.hover"), vec![Tok::Ident("state"), Tok::Dot, Tok::Ident("hover"), Tok::Eof]);
    }

    #[test]
    fn strings_and_escapes() {
        assert_eq!(
            kinds(r#"'it\'s' "a\"b" '\u{e9}é\n'"#)[..3],
            [Tok::Str("it's".into()), Tok::Str("a\"b".into()), Tok::Str("éé\n".into())]
        );
        assert!(tokenize("'abc").unwrap_err().message.contains("unterminated"));
        assert!(tokenize(r"'\q'").unwrap_err().message.contains("invalid escape"));
        assert!(tokenize(r"'\u{110000}'").is_err());
        assert!(tokenize(r"'\u12'").is_err());
    }

    #[test]
    fn errors() {
        for (src, needle) in [
            ("a = b", "unexpected `=`"),
            ("a & b", "unexpected `&`"),
            ("a | b", "unexpected `|`"),
            ("#12345", "invalid colour"),
            ("12px", "invalid number"),
            ("1e400", "out of range"),
            ("@", "palette token"),
            ("a ; b", "unexpected character"),
            ("ü", "unexpected character"),
        ] {
            let err = tokenize(src).unwrap_err();
            assert!(err.message.contains(needle), "{src}: {}", err.message);
        }
    }
}
