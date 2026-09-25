//! The untyped syntax tree produced by the parser.

use crate::Color;

/// A byte range in the expression text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) struct Span {
    pub(crate) start: usize,
    pub(crate) end: usize,
}

impl Span {
    pub(crate) const fn new(start: usize, end: usize) -> Span {
        Span { start, end }
    }

    /// The smallest span covering both.
    pub(crate) fn to(self, other: Span) -> Span {
        Span::new(self.start.min(other.start), self.end.max(other.end))
    }
}

/// An expression node with its span.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Ast {
    pub(crate) kind: AstKind,
    pub(crate) span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AstKind {
    Number(f64),
    /// `50%`: only produced for literal arguments of the colour functions.
    Percent(f64),
    Str(String),
    Color(Color),
    Bool(bool),
    Null,
    Zoom,
    /// `_`: only meaningful as the default label of `match`.
    Wildcard,
    /// A bare identifier: a feature property.
    Prop(String),
    /// `state.key`.
    State(String),
    /// `@token`.
    Palette(String),
    Array(Vec<Ast>),
    Call {
        name: String,
        name_span: Span,
        args: Vec<Arg>,
    },
    Unary(UnaryOp, Box<Ast>),
    Binary {
        op: BinaryOp,
        op_span: Span,
        lhs: Box<Ast>,
        rhs: Box<Ast>,
    },
    In {
        value: Box<Ast>,
        list: Box<Ast>,
        negated: bool,
        op_span: Span,
    },
    Cond {
        cond: Box<Ast>,
        then: Box<Ast>,
        otherwise: Box<Ast>,
    },
}

/// A call argument, optionally labelled: `label => value`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Arg {
    pub(crate) label: Option<Ast>,
    pub(crate) value: Ast,
}

impl Arg {
    pub(crate) fn span(&self) -> Span {
        match &self.label {
            Some(label) => label.span.to(self.value.span),
            None => self.value.span,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnaryOp {
    Not,
    Neg,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Coalesce,
}

impl BinaryOp {
    pub(crate) fn symbol(self) -> &'static str {
        match self {
            BinaryOp::Add => "+",
            BinaryOp::Sub => "-",
            BinaryOp::Mul => "*",
            BinaryOp::Div => "/",
            BinaryOp::Rem => "%",
            BinaryOp::Eq => "==",
            BinaryOp::Ne => "!=",
            BinaryOp::Lt => "<",
            BinaryOp::Le => "<=",
            BinaryOp::Gt => ">",
            BinaryOp::Ge => ">=",
            BinaryOp::And => "&&",
            BinaryOp::Or => "||",
            BinaryOp::Coalesce => "??",
        }
    }
}
