//! The compiled expression tree and its evaluator.
//!
//! Nodes are typed by construction (the compiler only builds well-typed trees), and each node kind has one
//! *primary* evaluator: numbers in [`Node::eval_num`], bools in [`Node::eval_bool`], colours in
//! [`Node::eval_color`], and everything else in [`Node::eval`]. The typed evaluators work on plain `f64`, `bool` and
//! [`Color`] values, so those paths never allocate; strings are borrowed from the feature wherever possible.

use std::borrow::Cow;

use crate::expr::curve::Curve;
use crate::expr::{PaletteColor, PaletteUse};
use crate::{Color, EvalContext, Value};

/// A runtime failure: a type mismatch, a non-finite number, a missing palette token… It carries no data, because
/// failures are expected (feature data is untyped) and handled silently: `??` and `coalesce` catch them, filters
/// treat them as `false`, and properties fall back to their default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Fault;

pub(crate) type R<T> = Result<T, Fault>;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Node {
    Const(Value<'static>),
    Zoom,
    Prop(Box<str>),
    Has(Box<str>),
    State(Box<str>),
    FeatureId,
    GeometryType,
    LocalizedName,
    Palette {
        name: Box<str>,
        index: u32,
    },
    Array(Box<[Node]>),
    Neg(Box<Node>),
    Arith(ArithOp, Box<[Node; 2]>),
    /// `+` where the operand types are only known at runtime: adds numbers or concatenates strings.
    Plus(Box<[Node; 2]>),
    Concat(Box<[Node]>),
    Not(Box<Node>),
    And(Box<[Node]>),
    Or(Box<[Node]>),
    Equals {
        negate: bool,
        operands: Box<[Node; 2]>,
    },
    /// `x == 'literal'`: compares without building a second value.
    EqualsStr {
        negate: bool,
        input: Box<Node>,
        value: Box<str>,
    },
    /// `x == 3`: compares without building a second value.
    EqualsNum {
        negate: bool,
        input: Box<Node>,
        value: f64,
    },
    Compare(CmpOp, Box<[Node; 2]>),
    /// `x < 3` (or `3 > x`, flipped): a comparison with a constant number. `numeric` when `x` is Number-typed.
    CompareWith {
        op: CmpOp,
        input: Box<Node>,
        value: f64,
        numeric: bool,
    },
    /// A comparison of two Number-typed operands.
    CompareNum(CmpOp, Box<[Node; 2]>),
    /// `x in [literals]`.
    In {
        negate: bool,
        input: Box<Node>,
        set: Box<ValueSet>,
    },
    /// `x in list`, where the list is only known at runtime.
    InList {
        negate: bool,
        input: Box<Node>,
        list: Box<Node>,
    },
    Cond(Box<[Node; 3]>),
    Coalesce(Box<[Node]>),
    Match(Box<Match>),
    Interpolate(Box<Interpolate>),
    Step(Box<Step>),
    Call(Builtin, Box<[Node]>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArithOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl ArithOp {
    fn apply(self, a: f64, b: f64) -> f64 {
        match self {
            ArithOp::Add => a + b,
            ArithOp::Sub => a - b,
            ArithOp::Mul => a * b,
            ArithOp::Div => a / b,
            ArithOp::Rem => a % b,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CmpOp {
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    /// The same comparison with the operands swapped: `a < b` is `b > a`.
    pub(crate) fn flip(self) -> CmpOp {
        match self {
            CmpOp::Lt => CmpOp::Gt,
            CmpOp::Le => CmpOp::Ge,
            CmpOp::Gt => CmpOp::Lt,
            CmpOp::Ge => CmpOp::Le,
        }
    }

    fn test(self, ordering: std::cmp::Ordering) -> bool {
        match self {
            CmpOp::Lt => ordering.is_lt(),
            CmpOp::Le => ordering.is_le(),
            CmpOp::Gt => ordering.is_gt(),
            CmpOp::Ge => ordering.is_ge(),
        }
    }
}

/// Built-in functions that take evaluated arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Builtin {
    Min,
    Max,
    Abs,
    Round,
    Floor,
    Ceil,
    Sqrt,
    Pow,
    Clamp,
    Ln,
    Log2,
    ToNumber,
    Length,
    Upper,
    Lower,
    ToString,
    Rgb,
    Rgba,
    Hsl,
    Hsla,
    Mix,
    Alpha,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Output {
    Number,
    String,
    Color,
}

impl Builtin {
    fn output(self) -> Output {
        use Builtin::*;
        match self {
            Min | Max | Abs | Round | Floor | Ceil | Sqrt | Pow | Clamp | Ln | Log2 | ToNumber | Length => {
                Output::Number
            }
            Upper | Lower | ToString => Output::String,
            Rgb | Rgba | Hsl | Hsla | Mix | Alpha => Output::Color,
        }
    }
}

/// A set of literal values, for `in`.
#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct ValueSet {
    /// Sorted.
    pub(crate) strings: Box<[Box<str>]>,
    pub(crate) numbers: Box<[f64]>,
    pub(crate) bools: [bool; 2],
    pub(crate) null: bool,
    /// Colours and arrays, compared one by one.
    pub(crate) others: Box<[Value<'static>]>,
}

/// Above this many entries, sorted lookups switch from a linear scan to binary search.
const LINEAR_SCAN_MAX: usize = 8;

impl ValueSet {
    pub(crate) fn from_values(values: Vec<Value<'static>>) -> ValueSet {
        let mut strings = Vec::new();
        let mut numbers = Vec::new();
        let mut others = Vec::new();
        let mut set = ValueSet::default();
        for value in values {
            match value {
                Value::String(s) => strings.push(Box::<str>::from(s.as_ref())),
                Value::Number(n) => numbers.push(n),
                Value::Bool(b) => set.bools[usize::from(b)] = true,
                Value::Null => set.null = true,
                other => others.push(other),
            }
        }
        strings.sort_unstable();
        strings.dedup();
        set.strings = strings.into();
        set.numbers = numbers.into();
        set.others = others.into();
        set
    }

    fn contains(&self, value: &Value<'_>) -> bool {
        match value {
            Value::String(s) => {
                if self.strings.len() <= LINEAR_SCAN_MAX {
                    self.strings.iter().any(|x| **x == **s)
                } else {
                    self.strings.binary_search_by(|x| (**x).cmp(s)).is_ok()
                }
            }
            Value::Number(n) => self.numbers.contains(n),
            Value::Bool(b) => self.bools[usize::from(*b)],
            Value::Null => self.null,
            other => self.others.iter().any(|x| x.loosely_equals(other)),
        }
    }
}

/// `match(input, label => arm, …, _ => default)`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Match {
    pub(crate) input: Node,
    /// Sorted by label.
    pub(crate) strings: Box<[(Box<str>, u32)]>,
    pub(crate) numbers: Box<[(f64, u32)]>,
    pub(crate) bools: [Option<u32>; 2],
    pub(crate) arms: Box<[Node]>,
    pub(crate) default: Node,
}

impl Match {
    fn select(&self, cx: &EvalContext<'_>) -> R<&Node> {
        let arm = match self.input.operand(cx)? {
            Value::String(s) => {
                if self.strings.len() <= LINEAR_SCAN_MAX {
                    self.strings.iter().find(|(label, _)| **label == *s).map(|(_, arm)| *arm)
                } else {
                    let found = self.strings.binary_search_by(|(label, _)| (**label).cmp(&s));
                    found.ok().map(|i| self.strings[i].1)
                }
            }
            Value::Number(n) => self.numbers.iter().find(|(label, _)| *label == n).map(|(_, arm)| *arm),
            Value::Bool(b) => self.bools[usize::from(b)],
            _ => None,
        };
        Ok(match arm {
            Some(i) => self.arms.get(i as usize).unwrap_or(&self.default),
            None => &self.default,
        })
    }
}

/// `interpolate(curve, input, stop => value, …)`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Interpolate {
    pub(crate) curve: Curve,
    pub(crate) input: Node,
    /// Strictly increasing.
    pub(crate) stops: Box<[f64]>,
    pub(crate) outputs: Outputs,
}

/// The values of an `interpolate`, specialised when they are all constants.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Outputs {
    Numbers(Box<[f64]>),
    Colors(Box<[Color]>),
    Nodes(InterpKind, Box<[Node]>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InterpKind {
    Number,
    Color,
    Array,
}

/// Where an input falls among the stops.
enum Segment {
    /// Exactly at, or outside, the stops: output `i`.
    At(usize),
    /// Between outputs `i` and `i + 1`, with the blend factor.
    Between(usize, f64),
}

impl Interpolate {
    pub(crate) fn kind(&self) -> InterpKind {
        match &self.outputs {
            Outputs::Numbers(_) => InterpKind::Number,
            Outputs::Colors(_) => InterpKind::Color,
            Outputs::Nodes(kind, _) => *kind,
        }
    }

    fn segment(&self, cx: &EvalContext<'_>) -> R<Segment> {
        let x = self.input.eval_num(cx)?;
        let upper = self.stops.partition_point(|stop| *stop <= x);
        Ok(if upper == 0 {
            Segment::At(0)
        } else if upper == self.stops.len() {
            Segment::At(upper - 1)
        } else {
            let lower = upper - 1;
            Segment::Between(lower, self.curve.factor(x, self.stops[lower], self.stops[upper]))
        })
    }

    fn eval_num(&self, cx: &EvalContext<'_>) -> R<f64> {
        let segment = self.segment(cx)?;
        match (&self.outputs, segment) {
            (Outputs::Numbers(values), Segment::At(i)) => Ok(values[i]),
            (Outputs::Numbers(values), Segment::Between(i, t)) => Ok(values[i] + (values[i + 1] - values[i]) * t),
            (Outputs::Nodes(_, nodes), Segment::At(i)) => nodes[i].eval_num(cx),
            (Outputs::Nodes(_, nodes), Segment::Between(i, t)) => {
                let (a, b) = (nodes[i].eval_num(cx)?, nodes[i + 1].eval_num(cx)?);
                Ok(a + (b - a) * t)
            }
            (Outputs::Colors(_), _) => Err(Fault),
        }
    }

    fn eval_color(&self, cx: &EvalContext<'_>) -> R<Color> {
        let segment = self.segment(cx)?;
        match (&self.outputs, segment) {
            (Outputs::Colors(values), Segment::At(i)) => Ok(values[i]),
            (Outputs::Colors(values), Segment::Between(i, t)) => Ok(values[i].lerp(values[i + 1], t as f32)),
            (Outputs::Nodes(_, nodes), Segment::At(i)) => nodes[i].eval_color(cx),
            (Outputs::Nodes(_, nodes), Segment::Between(i, t)) => {
                Ok(nodes[i].eval_color(cx)?.lerp(nodes[i + 1].eval_color(cx)?, t as f32))
            }
            (Outputs::Numbers(_), _) => Err(Fault),
        }
    }

    fn eval_array<'a>(&'a self, cx: &EvalContext<'a>) -> R<Value<'a>> {
        let Outputs::Nodes(_, nodes) = &self.outputs else { return Err(Fault) };
        match self.segment(cx)? {
            Segment::At(i) => number_array(nodes[i].eval(cx)?),
            Segment::Between(i, t) => {
                let (Value::Array(a), Value::Array(b)) = (nodes[i].eval(cx)?, nodes[i + 1].eval(cx)?) else {
                    return Err(Fault);
                };
                if a.len() != b.len() {
                    return Err(Fault);
                }
                a.iter()
                    .zip(&b)
                    .map(|pair| match pair {
                        (Value::Number(x), Value::Number(y)) => Ok(Value::Number(x + (y - x) * t)),
                        _ => Err(Fault),
                    })
                    .collect::<R<Vec<_>>>()
                    .map(Value::Array)
            }
        }
    }
}

/// Checks that a value is an array of numbers.
fn number_array(value: Value<'_>) -> R<Value<'_>> {
    match &value {
        Value::Array(items) if items.iter().all(|v| matches!(v, Value::Number(_))) => Ok(value),
        _ => Err(Fault),
    }
}

/// `step(input, value0, stop => value, …)`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Step {
    pub(crate) input: Node,
    /// Strictly increasing.
    pub(crate) stops: Box<[f64]>,
    /// One more than `stops`.
    pub(crate) outputs: Box<[Node]>,
}

impl Step {
    fn select(&self, cx: &EvalContext<'_>) -> R<&Node> {
        let x = self.input.eval_num(cx)?;
        let i = self.stops.partition_point(|stop| *stop <= x);
        self.outputs.get(i).ok_or(Fault)
    }
}

fn finite(x: f64) -> R<f64> {
    if x.is_finite() { Ok(x) } else { Err(Fault) }
}

/// Reads a feature property: `null` when it is missing, or when there is no feature.
#[inline]
fn property<'a>(cx: &EvalContext<'a>, key: &str) -> Value<'a> {
    cx.feature.and_then(|f| f.property(key)).unwrap_or(Value::Null)
}

impl Node {
    /// Evaluates an operand, going straight to the feature for the most common operand: a property.
    #[inline]
    fn operand<'a>(&'a self, cx: &EvalContext<'a>) -> R<Value<'a>> {
        match self {
            Node::Prop(key) => Ok(property(cx, key)),
            Node::Const(value) => Ok(value.reborrow()),
            _ => self.eval(cx),
        }
    }

    /// Evaluates to a [`Value`].
    pub(crate) fn eval<'a>(&'a self, cx: &EvalContext<'a>) -> R<Value<'a>> {
        match self {
            Node::Const(value) => Ok(value.reborrow()),
            Node::Prop(key) => Ok(property(cx, key)),
            Node::State(key) => Ok(cx.state.and_then(|s| s.state(key)).unwrap_or(Value::Null)),
            Node::FeatureId => Ok(cx.feature.and_then(|f| f.id()).unwrap_or(Value::Null)),
            Node::GeometryType => {
                Ok(cx.feature.map_or(Value::Null, |f| Value::String(Cow::Borrowed(f.geometry_type().as_str()))))
            }
            Node::LocalizedName => Ok(localized_name(cx)),
            Node::Array(items) => items.iter().map(|item| item.eval(cx)).collect::<R<Vec<_>>>().map(Value::Array),
            Node::Plus(operands) => plus(operands[0].eval(cx)?, operands[1].eval(cx)?),
            Node::Concat(parts) => {
                let mut text = String::new();
                for part in parts.iter() {
                    part.eval(cx)?.write_text(&mut text);
                }
                Ok(Value::String(Cow::Owned(text)))
            }
            Node::Cond(c) => {
                if c[0].eval_bool(cx)? {
                    c[1].eval(cx)
                } else {
                    c[2].eval(cx)
                }
            }
            Node::Coalesce(options) => {
                for option in options.iter() {
                    if let Ok(value) = option.eval(cx)
                        && !value.is_null()
                    {
                        return Ok(value);
                    }
                }
                Ok(Value::Null)
            }
            Node::Match(m) => m.select(cx)?.eval(cx),
            Node::Step(s) => s.select(cx)?.eval(cx),
            Node::Interpolate(i) => match i.kind() {
                InterpKind::Number => Ok(Value::Number(i.eval_num(cx)?)),
                InterpKind::Color => Ok(Value::Color(i.eval_color(cx)?)),
                InterpKind::Array => i.eval_array(cx),
            },
            Node::Call(builtin, args) => match builtin.output() {
                Output::Number => Ok(Value::Number(self.eval_num(cx)?)),
                Output::Color => Ok(Value::Color(self.eval_color(cx)?)),
                Output::String => string_builtin(*builtin, args, cx),
            },
            Node::Zoom | Node::Neg(_) | Node::Arith(..) => Ok(Value::Number(self.eval_num(cx)?)),
            Node::Palette { .. } => Ok(Value::Color(self.eval_color(cx)?)),
            Node::Has(_)
            | Node::Not(_)
            | Node::And(_)
            | Node::Or(_)
            | Node::Equals { .. }
            | Node::EqualsStr { .. }
            | Node::EqualsNum { .. }
            | Node::Compare(..)
            | Node::CompareWith { .. }
            | Node::CompareNum(..)
            | Node::In { .. }
            | Node::InList { .. } => Ok(Value::Bool(self.eval_bool(cx)?)),
        }
    }

    /// Evaluates to a number. A Value that isn't a number is a failure.
    pub(crate) fn eval_num(&self, cx: &EvalContext<'_>) -> R<f64> {
        match self {
            Node::Const(Value::Number(n)) => Ok(*n),
            Node::Zoom => Ok(cx.zoom),
            Node::Neg(x) => Ok(-x.eval_num(cx)?),
            Node::Arith(op, operands) => finite(op.apply(operands[0].eval_num(cx)?, operands[1].eval_num(cx)?)),
            Node::Cond(c) => {
                if c[0].eval_bool(cx)? {
                    c[1].eval_num(cx)
                } else {
                    c[2].eval_num(cx)
                }
            }
            Node::Match(m) => m.select(cx)?.eval_num(cx),
            Node::Step(s) => s.select(cx)?.eval_num(cx),
            Node::Interpolate(i) if i.kind() == InterpKind::Number => i.eval_num(cx),
            Node::Call(builtin, args) if builtin.output() == Output::Number => number_builtin(*builtin, args, cx),
            _ => match self.operand(cx)? {
                Value::Number(n) => Ok(n),
                _ => Err(Fault),
            },
        }
    }

    /// Evaluates to a bool. `null` counts as `false`; any other non-bool is a failure.
    pub(crate) fn eval_bool(&self, cx: &EvalContext<'_>) -> R<bool> {
        match self {
            Node::Const(Value::Bool(b)) => Ok(*b),
            Node::Const(Value::Null) => Ok(false),
            Node::Has(key) => Ok(cx.feature.is_some_and(|f| f.property(key).is_some())),
            Node::Not(x) => Ok(!x.eval_bool(cx)?),
            Node::And(xs) => {
                for x in xs.iter() {
                    if !x.eval_bool(cx)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            Node::Or(xs) => {
                for x in xs.iter() {
                    if x.eval_bool(cx)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Node::Equals { negate, operands } => {
                let (a, b) = (operands[0].operand(cx)?, operands[1].operand(cx)?);
                Ok(a.loosely_equals(&b) != *negate)
            }
            Node::EqualsStr { negate, input, value } => {
                let equal = matches!(input.operand(cx)?, Value::String(s) if *s == **value);
                Ok(equal != *negate)
            }
            Node::EqualsNum { negate, input, value } => {
                let equal = matches!(input.operand(cx)?, Value::Number(n) if n == *value);
                Ok(equal != *negate)
            }
            Node::CompareWith { op, input, value, numeric } => {
                let x = if *numeric {
                    input.eval_num(cx)?
                } else {
                    match input.operand(cx)? {
                        Value::Number(n) => n,
                        _ => return Ok(false),
                    }
                };
                Ok(x.partial_cmp(value).is_some_and(|o| op.test(o)))
            }
            Node::Compare(op, operands) => {
                let (a, b) = (operands[0].operand(cx)?, operands[1].operand(cx)?);
                let ordering = match (&a, &b) {
                    (Value::Number(x), Value::Number(y)) => x.partial_cmp(y),
                    (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
                    _ => None,
                };
                Ok(ordering.is_some_and(|o| op.test(o)))
            }
            Node::CompareNum(op, operands) => {
                let (a, b) = (operands[0].eval_num(cx)?, operands[1].eval_num(cx)?);
                Ok(a.partial_cmp(&b).is_some_and(|o| op.test(o)))
            }
            Node::In { negate, input, set } => Ok(set.contains(&input.operand(cx)?) != *negate),
            Node::InList { negate, input, list } => {
                let value = input.operand(cx)?;
                match list.eval(cx)? {
                    Value::Array(items) => Ok(items.iter().any(|item| item.loosely_equals(&value)) != *negate),
                    _ => Err(Fault),
                }
            }
            Node::Cond(c) => {
                if c[0].eval_bool(cx)? {
                    c[1].eval_bool(cx)
                } else {
                    c[2].eval_bool(cx)
                }
            }
            Node::Match(m) => m.select(cx)?.eval_bool(cx),
            Node::Step(s) => s.select(cx)?.eval_bool(cx),
            _ => match self.operand(cx)? {
                Value::Bool(b) => Ok(b),
                Value::Null => Ok(false),
                _ => Err(Fault),
            },
        }
    }

    /// Evaluates to a colour. Strings in a colour syntax are parsed; anything else that isn't a colour fails.
    pub(crate) fn eval_color(&self, cx: &EvalContext<'_>) -> R<Color> {
        match self {
            Node::Const(Value::Color(c)) => Ok(*c),
            Node::Palette { name, index } => cx.palette.lookup(name, *index).ok_or(Fault),
            Node::Cond(c) => {
                if c[0].eval_bool(cx)? {
                    c[1].eval_color(cx)
                } else {
                    c[2].eval_color(cx)
                }
            }
            Node::Match(m) => m.select(cx)?.eval_color(cx),
            Node::Step(s) => s.select(cx)?.eval_color(cx),
            Node::Interpolate(i) if i.kind() == InterpKind::Color => i.eval_color(cx),
            Node::Call(builtin, args) if builtin.output() == Output::Color => color_builtin(*builtin, args, cx),
            _ => value_to_color(self.operand(cx)?),
        }
    }

    /// Whether this node or one below it reads a palette token.
    fn reads_palette(&self) -> bool {
        let mut found = false;
        self.visit(&mut |node| found |= matches!(node, Node::Palette { .. }));
        found
    }

    /// How this colour uses the palette: tokens only as whole results of branches ([`PaletteUse::Select`]), or in
    /// computations ([`PaletteUse::Compute`]).
    pub(crate) fn palette_use(&self) -> PaletteUse {
        let branches = |nodes: &mut dyn Iterator<Item = &Node>| nodes.map(Node::palette_use).max();
        let chooser = |input: &Node, nodes: &mut dyn Iterator<Item = &Node>| {
            if input.reads_palette() { PaletteUse::Compute } else { branches(nodes).unwrap_or(PaletteUse::None) }
        };
        match self {
            Node::Palette { .. } => PaletteUse::Select,
            Node::Cond(c) => chooser(&c[0], &mut c[1..].iter()),
            Node::Match(m) => chooser(&m.input, &mut m.arms.iter().chain(std::iter::once(&m.default))),
            Node::Step(s) => chooser(&s.input, &mut s.outputs.iter()),
            Node::Coalesce(options) => branches(&mut options.iter()).unwrap_or(PaletteUse::None),
            _ if self.reads_palette() => PaletteUse::Compute,
            _ => PaletteUse::None,
        }
    }

    /// Evaluates to a colour like [`eval_color`](Self::eval_color), but a palette token chosen as a whole comes back
    /// as the token. Tokens inside computations are evaluated to colours.
    pub(crate) fn eval_palette_color(&self, cx: &EvalContext<'_>) -> R<PaletteColor> {
        match self {
            Node::Palette { name, index } => {
                cx.palette.position_hinted(name, *index).map(PaletteColor::Token).ok_or(Fault)
            }
            Node::Cond(c) => {
                if c[0].eval_bool(cx)? {
                    c[1].eval_palette_color(cx)
                } else {
                    c[2].eval_palette_color(cx)
                }
            }
            Node::Match(m) => m.select(cx)?.eval_palette_color(cx),
            Node::Step(s) => s.select(cx)?.eval_palette_color(cx),
            Node::Coalesce(options) => {
                // As `eval`: the first option that evaluates to something other than null is the result.
                for option in options.iter() {
                    match option.eval_palette_color(cx) {
                        Ok(color) => return Ok(color),
                        Err(Fault) => match option.eval(cx) {
                            Ok(value) if !value.is_null() => return Err(Fault),
                            _ => {}
                        },
                    }
                }
                Err(Fault)
            }
            _ => self.eval_color(cx).map(PaletteColor::Color),
        }
    }

    /// Calls `f` on this node and every node below it.
    pub(crate) fn visit(&self, f: &mut dyn FnMut(&Node)) {
        f(self);
        let mut each = |nodes: &[Node]| nodes.iter().for_each(|n| n.visit(f));
        match self {
            Node::Const(_)
            | Node::Zoom
            | Node::Prop(_)
            | Node::Has(_)
            | Node::State(_)
            | Node::FeatureId
            | Node::GeometryType
            | Node::LocalizedName
            | Node::Palette { .. } => {}
            Node::Array(items) | Node::Concat(items) | Node::And(items) | Node::Or(items) | Node::Coalesce(items) => {
                each(items);
            }
            Node::Call(_, args) => each(args),
            Node::Neg(x) | Node::Not(x) => each(std::slice::from_ref(&**x)),
            Node::Arith(_, xs) | Node::Plus(xs) | Node::Compare(_, xs) | Node::CompareNum(_, xs) => each(&xs[..]),
            Node::Equals { operands, .. } => each(&operands[..]),
            Node::EqualsStr { input, .. }
            | Node::EqualsNum { input, .. }
            | Node::CompareWith { input, .. }
            | Node::In { input, .. } => each(std::slice::from_ref(&**input)),
            Node::InList { input, list, .. } => {
                each(std::slice::from_ref(&**input));
                each(std::slice::from_ref(&**list));
            }
            Node::Cond(xs) => each(&xs[..]),
            Node::Match(m) => {
                each(std::slice::from_ref(&m.input));
                each(&m.arms);
                each(std::slice::from_ref(&m.default));
            }
            Node::Interpolate(i) => {
                each(std::slice::from_ref(&i.input));
                if let Outputs::Nodes(_, nodes) = &i.outputs {
                    each(nodes);
                }
            }
            Node::Step(s) => {
                each(std::slice::from_ref(&s.input));
                each(&s.outputs);
            }
        }
    }
}

/// Converts a value where a colour is expected.
pub(crate) fn value_to_color(value: Value<'_>) -> R<Color> {
    match value {
        Value::Color(c) => Ok(c),
        Value::String(s) => Color::parse(&s).map_err(|_| Fault),
        _ => Err(Fault),
    }
}

/// Converts a value where a string is expected: strings as they are, numbers and bools as text.
pub(crate) fn value_to_text(value: Value<'_>) -> R<Cow<'_, str>> {
    match value {
        Value::String(s) => Ok(s),
        Value::Number(_) | Value::Bool(_) => {
            let mut text = String::new();
            value.write_text(&mut text);
            Ok(Cow::Owned(text))
        }
        _ => Err(Fault),
    }
}

/// `+` on runtime values.
fn plus<'a>(a: Value<'a>, b: Value<'a>) -> R<Value<'a>> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => finite(x + y).map(Value::Number),
        (a @ Value::String(_), b) | (a, b @ Value::String(_)) => {
            let mut text = String::new();
            a.write_text(&mut text);
            b.write_text(&mut text);
            Ok(Value::String(Cow::Owned(text)))
        }
        _ => Err(Fault),
    }
}

/// `localized_name()`: `name:<language>` (full tag, then primary subtag), `name:en`, `name:latin`, `name`.
fn localized_name<'a>(cx: &EvalContext<'a>) -> Value<'a> {
    let Some(feature) = cx.feature else { return Value::Null };
    let lookup = |key: &str| match feature.property(key) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(value) => Some(value),
    };
    if let Some(language) = cx.language.filter(|l| !l.is_empty()) {
        if let Some(value) = with_name_key(language, lookup) {
            return value;
        }
        let primary = language.split(['-', '_']).next().unwrap_or(language);
        if primary.len() < language.len()
            && !primary.is_empty()
            && let Some(value) = with_name_key(primary, lookup)
        {
            return value;
        }
    }
    ["name:en", "name:latin", "name"].into_iter().find_map(lookup).unwrap_or(Value::Null)
}

/// Calls `f` with `name:<language>`, built on the stack for typical tags.
fn with_name_key<T>(language: &str, f: impl FnOnce(&str) -> T) -> T {
    const PREFIX: &[u8] = b"name:";
    let len = PREFIX.len() + language.len();
    let mut buffer = [0u8; 64];
    if len <= buffer.len() {
        buffer[..PREFIX.len()].copy_from_slice(PREFIX);
        buffer[PREFIX.len()..len].copy_from_slice(language.as_bytes());
        if let Ok(key) = std::str::from_utf8(&buffer[..len]) {
            return f(key);
        }
    }
    f(&format!("name:{language}"))
}

fn number_builtin(builtin: Builtin, args: &[Node], cx: &EvalContext<'_>) -> R<f64> {
    let arg = |i: usize| args.get(i).ok_or(Fault)?.eval_num(cx);
    match builtin {
        Builtin::Min | Builtin::Max => {
            let mut result = arg(0)?;
            for node in &args[1..] {
                let x = node.eval_num(cx)?;
                result = if builtin == Builtin::Min { result.min(x) } else { result.max(x) };
            }
            Ok(result)
        }
        Builtin::Abs => Ok(arg(0)?.abs()),
        Builtin::Round => Ok(arg(0)?.round()),
        Builtin::Floor => Ok(arg(0)?.floor()),
        Builtin::Ceil => Ok(arg(0)?.ceil()),
        Builtin::Sqrt => finite(arg(0)?.sqrt()),
        Builtin::Pow => finite(arg(0)?.powf(arg(1)?)),
        Builtin::Clamp => {
            let (x, lo, hi) = (arg(0)?, arg(1)?, arg(2)?);
            Ok(x.max(lo).min(hi))
        }
        Builtin::Ln => finite(arg(0)?.ln()),
        Builtin::Log2 => finite(arg(0)?.log2()),
        Builtin::ToNumber => match args.first().ok_or(Fault)?.eval(cx)? {
            Value::Number(n) => Ok(n),
            Value::Bool(b) => Ok(if b { 1.0 } else { 0.0 }),
            Value::String(s) => s.trim().parse::<f64>().ok().filter(|n| n.is_finite()).ok_or(Fault),
            _ => Err(Fault),
        },
        Builtin::Length => match args.first().ok_or(Fault)?.eval(cx)? {
            Value::String(s) => Ok(s.chars().count() as f64),
            Value::Array(items) => Ok(items.len() as f64),
            _ => Err(Fault),
        },
        _ => Err(Fault),
    }
}

fn color_builtin(builtin: Builtin, args: &[Node], cx: &EvalContext<'_>) -> R<Color> {
    let num = |i: usize| args.get(i).ok_or(Fault)?.eval_num(cx);
    let color = |i: usize| args.get(i).ok_or(Fault)?.eval_color(cx);
    match builtin {
        Builtin::Rgb => Ok(Color::from_rgb255(num(0)?, num(1)?, num(2)?, 1.0)),
        Builtin::Rgba => Ok(Color::from_rgb255(num(0)?, num(1)?, num(2)?, num(3)?)),
        Builtin::Hsl => Ok(Color::from_hsla(num(0)?, num(1)? / 100.0, num(2)? / 100.0, 1.0)),
        Builtin::Hsla => Ok(Color::from_hsla(num(0)?, num(1)? / 100.0, num(2)? / 100.0, num(3)?)),
        Builtin::Mix => Ok(color(0)?.lerp(color(1)?, num(2)?.clamp(0.0, 1.0) as f32)),
        Builtin::Alpha => Ok(color(0)?.with_alpha(num(1)?.clamp(0.0, 1.0) as f32)),
        _ => Err(Fault),
    }
}

fn string_builtin<'a>(builtin: Builtin, args: &'a [Node], cx: &EvalContext<'a>) -> R<Value<'a>> {
    let value = args.first().ok_or(Fault)?.eval(cx)?;
    let text = match builtin {
        Builtin::Upper => Cow::Owned(value_to_text(value)?.to_uppercase()),
        Builtin::Lower => Cow::Owned(value_to_text(value)?.to_lowercase()),
        Builtin::ToString => match value {
            Value::String(s) => s,
            other => {
                let mut text = String::new();
                other.write_text(&mut text);
                Cow::Owned(text)
            }
        },
        _ => return Err(Fault),
    };
    Ok(Value::String(text))
}
