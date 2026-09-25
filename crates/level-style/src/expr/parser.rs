//! A precedence-climbing parser for the expression language. See the grammar in `docs/STYLE.md` §9.6.

use crate::expr::ExprDiag;
use crate::expr::ast::{Arg, Ast, AstKind, BinaryOp, Span, UnaryOp};
use crate::expr::lexer::{Tok, Token, tokenize};

/// How deeply expressions may nest.
pub(crate) const MAX_DEPTH: u32 = 64;

/// Functions whose literal arguments may be percentages (`50%`).
const PERCENT_FUNCTIONS: [&str; 4] = ["rgb", "rgba", "hsl", "hsla"];

/// Parses an expression.
pub(crate) fn parse(src: &str) -> Result<Ast, ExprDiag> {
    let tokens = tokenize(src)?;
    let mut parser = Parser { tokens, pos: 0, depth: 0 };
    if parser.peek() == &Tok::Eof {
        return Err(ExprDiag::syntax(Span::new(0, src.len()), "empty expression")
            .with_hint("write a value such as 1, 'text', #ffffff or an expression such as rank * 2"));
    }
    let ast = parser.expr(0)?;
    match parser.peek() {
        Tok::Eof => Ok(ast),
        tok => {
            let hint = match tok {
                Tok::Ident(_) | Tok::Str(_) | Tok::Number(_) => {
                    "two values in a row need an operator between them, such as `+` or `&&`"
                }
                Tok::RParen | Tok::RBracket => "this bracket has no opening partner",
                Tok::Arrow => "`=>` is only valid inside match(), interpolate() and step()",
                _ => "remove it, or add what should come before it",
            };
            Err(ExprDiag::syntax(parser.span(), format!("unexpected {}", tok.describe())).with_hint(hint))
        }
    }
}

struct Parser<'s> {
    tokens: Vec<Token<'s>>,
    pos: usize,
    depth: u32,
}

/// Binding levels, lowest first.
const COND: u8 = 1;
const OR: u8 = 2;
const AND: u8 = 3;
const EQUALITY: u8 = 4;
const RELATION: u8 = 5;
const COALESCE: u8 = 6;
const ADDITIVE: u8 = 7;
const TERM: u8 = 8;

enum Infix {
    Binary(BinaryOp),
    In { negated: bool },
    Cond,
}

impl<'s> Parser<'s> {
    fn peek(&self) -> &Tok<'s> {
        &self.tokens[self.pos.min(self.tokens.len() - 1)].tok
    }

    fn peek_at(&self, ahead: usize) -> &Tok<'s> {
        &self.tokens[(self.pos + ahead).min(self.tokens.len() - 1)].tok
    }

    fn span(&self) -> Span {
        self.tokens[self.pos.min(self.tokens.len() - 1)].span
    }

    fn bump(&mut self) -> Token<'s> {
        let token = self.tokens[self.pos.min(self.tokens.len() - 1)].clone();
        if self.pos < self.tokens.len() - 1 {
            self.pos += 1;
        }
        token
    }

    fn eat(&mut self, tok: &Tok<'_>) -> bool {
        if self.peek() == tok {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, tok: &Tok<'_>, what: &str, opened: Option<Span>) -> Result<Span, ExprDiag> {
        if self.peek() == tok {
            return Ok(self.bump().span);
        }
        let found = self.peek().describe();
        let mut diag = ExprDiag::syntax(self.span(), format!("expected {what}, found {found}"));
        if let Some(open) = opened {
            diag = diag.with_hint(format!("to close the bracket at column {}", open.start + 1));
        }
        Err(diag)
    }

    fn enter(&mut self) -> Result<(), ExprDiag> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(ExprDiag::syntax(self.span(), format!("expression nests more than {MAX_DEPTH} levels deep"))
                .with_hint("split it up, for example into several layers"));
        }
        Ok(())
    }

    fn infix(&self) -> Option<(Infix, u8)> {
        Some(match self.peek() {
            Tok::Question => (Infix::Cond, COND),
            Tok::OrOr => (Infix::Binary(BinaryOp::Or), OR),
            Tok::AndAnd => (Infix::Binary(BinaryOp::And), AND),
            Tok::EqEq => (Infix::Binary(BinaryOp::Eq), EQUALITY),
            Tok::NotEq => (Infix::Binary(BinaryOp::Ne), EQUALITY),
            Tok::Lt => (Infix::Binary(BinaryOp::Lt), RELATION),
            Tok::Le => (Infix::Binary(BinaryOp::Le), RELATION),
            Tok::Gt => (Infix::Binary(BinaryOp::Gt), RELATION),
            Tok::Ge => (Infix::Binary(BinaryOp::Ge), RELATION),
            Tok::Ident("in") => (Infix::In { negated: false }, RELATION),
            Tok::Ident("not") if self.peek_at(1) == &Tok::Ident("in") => (Infix::In { negated: true }, RELATION),
            Tok::QuestionQuestion => (Infix::Binary(BinaryOp::Coalesce), COALESCE),
            Tok::Plus => (Infix::Binary(BinaryOp::Add), ADDITIVE),
            Tok::Minus => (Infix::Binary(BinaryOp::Sub), ADDITIVE),
            Tok::Star => (Infix::Binary(BinaryOp::Mul), TERM),
            Tok::Slash => (Infix::Binary(BinaryOp::Div), TERM),
            Tok::Percent => (Infix::Binary(BinaryOp::Rem), TERM),
            _ => return None,
        })
    }

    /// Parses an expression whose operators all bind at least as tightly as `min`.
    fn expr(&mut self, min: u8) -> Result<Ast, ExprDiag> {
        self.enter()?;
        let mut lhs = self.unary()?;
        // The level of the last non-associative operator applied at this level, to reject chains like a < b < c.
        let mut chained: Option<(u8, Span)> = None;
        while let Some((infix, level)) = self.infix() {
            if level < min {
                break;
            }
            let op_token = self.bump();
            let mut op_span = op_token.span;
            match infix {
                Infix::Cond => {
                    let then = self.expr(COND)?;
                    self.expect(&Tok::Colon, "`:` (the `else` part of `?:`)", None)?;
                    let otherwise = self.expr(COND)?;
                    let span = lhs.span.to(otherwise.span);
                    lhs = Ast {
                        kind: AstKind::Cond {
                            cond: Box::new(lhs),
                            then: Box::new(then),
                            otherwise: Box::new(otherwise),
                        },
                        span,
                    };
                }
                Infix::In { negated } => {
                    if negated {
                        op_span = op_span.to(self.bump().span);
                    }
                    if let Some((prev, prev_span)) = chained
                        && prev == level
                    {
                        return Err(chain_error(prev_span, op_span));
                    }
                    let list = self.expr(level + 1)?;
                    let span = lhs.span.to(list.span);
                    lhs = Ast {
                        kind: AstKind::In { value: Box::new(lhs), list: Box::new(list), negated, op_span },
                        span,
                    };
                    chained = Some((level, op_span));
                }
                Infix::Binary(op) => {
                    let non_assoc = level == EQUALITY || level == RELATION;
                    if non_assoc
                        && let Some((prev, prev_span)) = chained
                        && prev == level
                    {
                        return Err(chain_error(prev_span, op_span));
                    }
                    // `??` is right-associative; everything else here is left-associative.
                    let rhs = if op == BinaryOp::Coalesce { self.expr(level)? } else { self.expr(level + 1)? };
                    let span = lhs.span.to(rhs.span);
                    lhs = Ast { kind: AstKind::Binary { op, op_span, lhs: Box::new(lhs), rhs: Box::new(rhs) }, span };
                    if non_assoc {
                        chained = Some((level, op_span));
                    }
                }
            }
        }
        self.depth -= 1;
        Ok(lhs)
    }

    fn unary(&mut self) -> Result<Ast, ExprDiag> {
        let op = match self.peek() {
            Tok::Bang => UnaryOp::Not,
            Tok::Minus => UnaryOp::Neg,
            _ => return self.primary(),
        };
        self.enter()?;
        let op_span = self.bump().span;
        let operand = self.unary()?;
        self.depth -= 1;
        let span = op_span.to(operand.span);
        // Fold `-<number literal>` right away, so negative numbers are literals (useful for match labels).
        if let (UnaryOp::Neg, AstKind::Number(n)) = (op, &operand.kind) {
            return Ok(Ast { kind: AstKind::Number(-n), span });
        }
        Ok(Ast { kind: AstKind::Unary(op, Box::new(operand)), span })
    }

    fn primary(&mut self) -> Result<Ast, ExprDiag> {
        let token = self.bump();
        let span = token.span;
        let kind = match token.tok {
            Tok::Number(n) => AstKind::Number(n),
            Tok::Str(s) => AstKind::Str(s),
            Tok::Color(c) => AstKind::Color(c),
            Tok::Palette(name) => AstKind::Palette(name.to_string()),
            Tok::LParen => {
                let inner = self.expr(0)?;
                let close = self.expect(&Tok::RParen, "`)`", Some(span))?;
                return Ok(Ast { kind: inner.kind, span: span.to(close) });
            }
            Tok::LBracket => {
                let mut items = Vec::new();
                while self.peek() != &Tok::RBracket {
                    items.push(self.expr(0)?);
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                let close = self.expect(&Tok::RBracket, "`]` or `,`", Some(span))?;
                return Ok(Ast { kind: AstKind::Array(items), span: span.to(close) });
            }
            Tok::Ident(name) => return self.identifier(name, span),
            tok => {
                let diag = ExprDiag::syntax(span, format!("expected a value, found {}", tok.describe()));
                return Err(match tok {
                    Tok::Eof => diag.with_hint("the expression ends too early"),
                    Tok::Dot => diag.with_hint("write decimals with a leading digit, like 0.5"),
                    _ => diag,
                });
            }
        };
        Ok(Ast { kind, span })
    }

    fn identifier(&mut self, name: &'s str, span: Span) -> Result<Ast, ExprDiag> {
        let kind = match name {
            "true" => AstKind::Bool(true),
            "false" => AstKind::Bool(false),
            "null" => AstKind::Null,
            "_" => AstKind::Wildcard,
            "zoom" if self.peek() == &Tok::LParen => {
                return Err(ExprDiag::syntax(span, "`zoom` is not a function").with_hint("write `zoom`, without ()"));
            }
            "zoom" => AstKind::Zoom,
            "state" if self.peek() == &Tok::Dot => {
                self.bump();
                let key = self.bump();
                let Tok::Ident(key_name) = key.tok else {
                    return Err(ExprDiag::syntax(
                        key.span,
                        format!("expected a state key after `state.`, found {}", key.tok.describe()),
                    )
                    .with_hint("for keys that aren't identifiers, write state('my-key')"));
                };
                return Ok(Ast { kind: AstKind::State(key_name.to_string()), span: span.to(key.span) });
            }
            "state" if self.peek() != &Tok::LParen => {
                return Err(ExprDiag::syntax(span, "`state` needs a key")
                    .with_hint("read feature state with state.hover or state('hover')"));
            }
            "in" | "not" => {
                let hint = if name == "not" {
                    "negate with `!`, or write `x not in [...]`"
                } else {
                    "`in` goes between a value and an array: class in ['a', 'b']"
                };
                return Err(ExprDiag::syntax(span, format!("unexpected `{name}`")).with_hint(hint));
            }
            _ if self.peek() == &Tok::LParen => return self.call(name, span),
            _ => AstKind::Prop(name.to_string()),
        };
        Ok(Ast { kind, span })
    }

    fn call(&mut self, name: &str, name_span: Span) -> Result<Ast, ExprDiag> {
        let open = self.bump().span;
        let percent_allowed = PERCENT_FUNCTIONS.contains(&name);
        let mut args = Vec::new();
        while self.peek() != &Tok::RParen {
            if percent_allowed && let Some(percent) = self.percent() {
                args.push(Arg { label: None, value: percent });
            } else {
                let first = self.expr(0)?;
                if self.eat(&Tok::Arrow) {
                    let value = self.expr(0)?;
                    args.push(Arg { label: Some(first), value });
                } else {
                    args.push(Arg { label: None, value: first });
                }
            }
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        let close = self.expect(&Tok::RParen, "`)` or `,`", Some(open))?;
        Ok(Ast { kind: AstKind::Call { name: name.to_string(), name_span, args }, span: name_span.to(close) })
    }

    /// `number %` followed by `,` or `)`: a percentage argument.
    fn percent(&mut self) -> Option<Ast> {
        let (negative, offset) = if self.peek() == &Tok::Minus { (true, 1) } else { (false, 0) };
        let Tok::Number(n) = *self.peek_at(offset) else { return None };
        if self.peek_at(offset + 1) != &Tok::Percent || !matches!(self.peek_at(offset + 2), Tok::Comma | Tok::RParen) {
            return None;
        }
        let start = self.span();
        for _ in 0..=offset + 1 {
            self.bump();
        }
        let end = self.tokens[self.pos - 1].span;
        Some(Ast { kind: AstKind::Percent(if negative { -n } else { n }), span: start.to(end) })
    }
}

fn chain_error(first: Span, second: Span) -> ExprDiag {
    ExprDiag::syntax(second, "comparisons can't be chained").with_hint(format!(
        "`a < b < c` doesn't mean what it looks like; write `a < b && b < c` (first comparison at column {})",
        first.start + 1
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Renders the tree as an S-expression, to check structure and precedence.
    fn sexp(ast: &Ast) -> String {
        match &ast.kind {
            AstKind::Number(n) => format!("{n}"),
            AstKind::Percent(n) => format!("{n}%"),
            AstKind::Str(s) => format!("'{s}'"),
            AstKind::Color(c) => c.to_string(),
            AstKind::Bool(b) => b.to_string(),
            AstKind::Null => "null".into(),
            AstKind::Zoom => "zoom".into(),
            AstKind::Wildcard => "_".into(),
            AstKind::Prop(p) => p.clone(),
            AstKind::State(k) => format!("state.{k}"),
            AstKind::Palette(p) => format!("@{p}"),
            AstKind::Array(items) => format!("[{}]", items.iter().map(sexp).collect::<Vec<_>>().join(" ")),
            AstKind::Call { name, args, .. } => {
                let args: Vec<String> = args
                    .iter()
                    .map(|a| match &a.label {
                        Some(l) => format!("{}=>{}", sexp(l), sexp(&a.value)),
                        None => sexp(&a.value),
                    })
                    .collect();
                format!("({name} {})", args.join(" "))
            }
            AstKind::Unary(UnaryOp::Not, x) => format!("(! {})", sexp(x)),
            AstKind::Unary(UnaryOp::Neg, x) => format!("(neg {})", sexp(x)),
            AstKind::Binary { op, lhs, rhs, .. } => format!("({} {} {})", op.symbol(), sexp(lhs), sexp(rhs)),
            AstKind::In { value, list, negated, .. } => {
                format!("({} {} {})", if *negated { "not-in" } else { "in" }, sexp(value), sexp(list))
            }
            AstKind::Cond { cond, then, otherwise } => format!("(? {} {} {})", sexp(cond), sexp(then), sexp(otherwise)),
        }
    }

    fn p(src: &str) -> String {
        sexp(&parse(src).unwrap_or_else(|e| panic!("{src}: {}", e.message)))
    }

    #[test]
    fn precedence() {
        assert_eq!(p("1 + 2 * 3"), "(+ 1 (* 2 3))");
        assert_eq!(p("1 - 2 - 3"), "(- (- 1 2) 3)");
        assert_eq!(p("a ?? b ?? c"), "(?? a (?? b c))");
        assert_eq!(p("a ?? 1 < 5"), "(< (?? a 1) 5)");
        assert_eq!(p("a + b ?? c"), "(?? (+ a b) c)");
        assert_eq!(p("a || b && c"), "(|| a (&& b c))");
        assert_eq!(p("a == 1 && b != 2"), "(&& (== a 1) (!= b 2))");
        assert_eq!(p("a < 1 == true"), "(== (< a 1) true)");
        assert_eq!(p("!a && -b < 3"), "(&& (! a) (< (neg b) 3))");
        assert_eq!(p("c ? 1 : d ? 2 : 3"), "(? c 1 (? d 2 3))");
        assert_eq!(p("a || b ? x : y"), "(? (|| a b) x y)");
        assert_eq!(p("class in ['a', 'b'] && x not in [1]"), "(&& (in class ['a' 'b']) (not-in x [1]))");
        assert_eq!(p("a + 1 in [2]"), "(in (+ a 1) [2])");
        assert_eq!(p("-2 * 3"), "(* -2 3)");
        assert_eq!(p("(1 + 2) * 3"), "(* (+ 1 2) 3)");
    }

    #[test]
    fn primaries() {
        assert_eq!(p("state.hover"), "state.hover");
        assert_eq!(p("state('x-y')"), "(state 'x-y')");
        assert_eq!(p("@land"), "@land");
        assert_eq!(p("[1, 2,]"), "[1 2]");
        assert_eq!(p("[]"), "[]");
        assert_eq!(p("match(x, 'a' => 1, ['b'] => 2, _ => 3,)"), "(match x 'a'=>1 ['b']=>2 _=>3)");
        assert_eq!(p("rgb(100%, 50 %, -1%)"), "(rgb 100% 50% -1%)");
        assert_eq!(p("rgb(10 % 3, 1, 1)"), "(rgb (% 10 3) 1 1)");
        assert_eq!(p("hsl(1, 2, 3)"), "(hsl 1 2 3)");
        assert_eq!(p("f()"), "(f )");
        assert_eq!(p("true && false || null"), "(|| (&& true false) null)");
    }

    #[test]
    fn syntax_errors() {
        for (src, needle) in [
            ("", "empty expression"),
            ("   ", "empty expression"),
            ("1 +", "expected a value"),
            ("(1 + 2", "expected `)`"),
            ("[1, 2", "expected `]`"),
            ("f(1 2)", "expected `)` or `,`"),
            ("a b", "unexpected `b`"),
            ("1 < a < 5", "comparisons can't be chained"),
            ("a == b != c", "comparisons can't be chained"),
            ("a in [1] in [2]", "comparisons can't be chained"),
            ("zoom()", "`zoom` is not a function"),
            ("state", "`state` needs a key"),
            ("state.1", "`state` needs a key"),
            ("state.'x'", "expected a state key"),
            ("not a", "unexpected `not`"),
            ("c ? 1", "expected `:`"),
            ("x => 1", "unexpected `=>`"),
            (")", "expected a value"),
            ("50%", "expected a value"),
        ] {
            let err = parse(src).expect_err(src);
            assert!(err.message.contains(needle), "{src}: {}", err.message);
        }
    }

    #[test]
    fn depth_limit() {
        let deep = format!("{}1{}", "(".repeat(70), ")".repeat(70));
        assert!(parse(&deep).unwrap_err().message.contains("nests more than"));
        let bangs = format!("{}true", "!".repeat(100));
        assert!(parse(&bangs).is_err());
        let ok = format!("{}1{}", "(".repeat(30), ")".repeat(30));
        assert!(parse(&ok).is_ok());
    }
}
