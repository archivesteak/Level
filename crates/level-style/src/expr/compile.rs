//! Type checking and compilation of the syntax tree into [`Node`]s, with constant folding.

use std::borrow::Cow;

use crate::diag::DiagnosticKind;
use crate::expr::ExprDiag;
use crate::expr::ast::{Arg, Ast, AstKind, BinaryOp, Span, UnaryOp};
use crate::expr::curve::Curve;
use crate::expr::node::{ArithOp, Builtin, CmpOp, InterpKind, Interpolate, Match, Node, Outputs, Step, ValueSet};
use crate::expr::types::{Deps, ItemType, Type};
use crate::suggest::did_you_mean;
use crate::{Color, EvalContext, Value};

/// Every function name, for suggestions.
pub(crate) const FUNCTIONS: &[&str] = &[
    "get",
    "has",
    "state",
    "feature_id",
    "geometry_type",
    "localized_name",
    "match",
    "interpolate",
    "step",
    "coalesce",
    "min",
    "max",
    "abs",
    "round",
    "floor",
    "ceil",
    "sqrt",
    "pow",
    "clamp",
    "ln",
    "log2",
    "upper",
    "lower",
    "concat",
    "to_string",
    "to_number",
    "length",
    "rgb",
    "rgba",
    "hsl",
    "hsla",
    "mix",
    "alpha",
];

/// What the caller expects from an expression.
#[derive(Clone, Copy)]
pub(crate) struct CompileOptions<'o> {
    /// The type the expression must produce.
    pub(crate) expected: Type,
    /// For keyword properties: the valid keywords. String literals the expression can produce are checked against
    /// them, and a lone identifier is rejected as a likely misspelt keyword.
    pub(crate) keywords: Option<&'static [&'static str]>,
    /// For colour properties: reject a lone identifier, which is almost always a colour name.
    pub(crate) reject_bare_identifier: bool,
    /// The palette's token names (sorted), to check `@token`s. `None` accepts any token.
    pub(crate) palette: Option<&'o [Box<str>]>,
}

impl CompileOptions<'_> {
    pub(crate) fn new(expected: Type) -> CompileOptions<'static> {
        CompileOptions { expected, keywords: None, reject_bare_identifier: false, palette: None }
    }
}

/// Where each dependency is first used, to point at it in errors.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DepSpans {
    pub(crate) zoom: Option<Span>,
    pub(crate) feature: Option<Span>,
    pub(crate) state: Option<Span>,
}

/// A compiled expression, before it is wrapped in an [`Expression`](crate::Expression).
pub(crate) struct Compiled {
    pub(crate) node: Node,
    pub(crate) ty: Type,
    pub(crate) deps: Deps,
    pub(crate) dep_spans: DepSpans,
}

/// Type-checks and compiles `ast`.
pub(crate) fn compile(ast: &Ast, options: &CompileOptions<'_>) -> Result<Compiled, Vec<ExprDiag>> {
    let mut compiler = Compiler { options, errors: Vec::new(), dep_spans: DepSpans::default() };
    compiler.check_bare_identifier(ast);
    if !compiler.errors.is_empty() {
        return Err(compiler.errors);
    }
    let typed = compiler.expr(ast);
    if compiler.errors.is_empty() {
        compiler.check_root(ast, &typed);
    }
    if let Some(keywords) = options.keywords
        && compiler.errors.is_empty()
    {
        compiler.check_keywords(ast, keywords);
    }
    if compiler.errors.is_empty() {
        Ok(Compiled { node: typed.node, ty: typed.ty, deps: typed.deps, dep_spans: compiler.dep_spans })
    } else {
        Err(compiler.errors)
    }
}

struct Compiler<'o> {
    options: &'o CompileOptions<'o>,
    errors: Vec<ExprDiag>,
    dep_spans: DepSpans,
}

/// A compiled node with its static type and dependencies.
struct Typed {
    node: Node,
    ty: Type,
    deps: Deps,
}

/// The truth value of a constant condition (`null` counts as false), or `None` when it isn't a constant Bool.
fn truthiness(node: &Node) -> Option<bool> {
    match node {
        Node::Const(Value::Bool(b)) => Some(*b),
        Node::Const(Value::Null) => Some(false),
        _ => None,
    }
}

impl Typed {
    fn konst(value: Value<'static>, ty: Type) -> Typed {
        Typed { node: Node::Const(value), ty, deps: Deps::NONE }
    }

    /// The placeholder returned after an error: a `null` of type Value, which is accepted almost everywhere, so one
    /// mistake doesn't cascade into several errors.
    fn error() -> Typed {
        Typed::konst(Value::Null, Type::Value)
    }

    fn constant(&self) -> Option<&Value<'static>> {
        match &self.node {
            Node::Const(value) => Some(value),
            _ => None,
        }
    }
}

/// "a Number", "an Array<…>".
pub(crate) fn an(ty: Type) -> String {
    match ty {
        Type::Array { .. } => format!("an {ty}"),
        _ => format!("a {ty}"),
    }
}

/// Whether a value of type `actual` may be used where `expected` is required (possibly with a runtime check).
pub(crate) fn accepts(expected: Type, actual: Type) -> bool {
    match (expected, actual) {
        (Type::Value, _) | (_, Type::Value) => true,
        (Type::Color, Type::String) => true,
        (Type::Array { item: ei, len: el }, Type::Array { item: ai, len: al }) => {
            (ei == ItemType::Value || ai == ItemType::Value || ei == ai) && (el.is_none() || al.is_none() || el == al)
        }
        (e, a) => e == a,
    }
}

impl Compiler<'_> {
    fn error(&mut self, kind: DiagnosticKind, span: Span, message: impl Into<String>) -> &mut ExprDiag {
        self.errors.push(ExprDiag::new(kind, span, message));
        let last = self.errors.len() - 1;
        &mut self.errors[last]
    }

    fn type_error(&mut self, span: Span, message: impl Into<String>) -> &mut ExprDiag {
        self.error(DiagnosticKind::TypeMismatch, span, message)
    }

    fn note(&mut self, deps: Deps, span: Span) {
        let slot = if deps == Deps::ZOOM {
            &mut self.dep_spans.zoom
        } else if deps == Deps::FEATURE {
            &mut self.dep_spans.feature
        } else if deps == Deps::STATE {
            &mut self.dep_spans.state
        } else {
            return;
        };
        slot.get_or_insert(span);
    }

    /// Requires `t` to fit `expected`; reports `what needs a …` otherwise.
    fn require(&mut self, t: &Typed, span: Span, expected: Type, what: &str) -> bool {
        if accepts(expected, t.ty) {
            return true;
        }
        let message = format!("{what} needs {}, found {}", an(expected), an(t.ty));
        let diag = self.type_error(span, message);
        match (expected, t.ty) {
            (Type::Number, Type::String) => diag.hint = Some("convert it with to_number(…)".into()),
            (Type::String, Type::Number | Type::Bool) => diag.hint = Some("convert it with to_string(…)".into()),
            _ => {}
        }
        false
    }

    /// Replaces a dependency-free node by its value.
    fn fold(&self, t: Typed) -> Typed {
        if !t.deps.is_empty() || matches!(t.node, Node::Const(_)) {
            return t;
        }
        let cx = EvalContext::default();
        match t.node.eval(&cx) {
            Ok(value) => Typed { node: Node::Const(value.into_owned()), ty: t.ty, deps: t.deps },
            Err(_) => t,
        }
    }

    fn expr(&mut self, ast: &Ast) -> Typed {
        let span = ast.span;
        match &ast.kind {
            AstKind::Number(n) => Typed::konst(Value::Number(*n), Type::Number),
            AstKind::Str(s) => Typed::konst(Value::String(Cow::Owned(s.clone())), Type::String),
            AstKind::Color(c) => Typed::konst(Value::Color(*c), Type::Color),
            AstKind::Bool(b) => Typed::konst(Value::Bool(*b), Type::Bool),
            AstKind::Null => Typed::konst(Value::Null, Type::Value),
            AstKind::Percent(_) => {
                self.error(
                    DiagnosticKind::ExpressionSyntax,
                    span,
                    "a percentage is only valid as an argument of rgb(), rgba(), hsl() or hsla()",
                );
                Typed::error()
            }
            AstKind::Wildcard => {
                self.error(DiagnosticKind::ExpressionSyntax, span, "`_` is only valid as the last label of match()")
                    .hint = Some("write the default arm as `_ => value`".into());
                Typed::error()
            }
            AstKind::Zoom => {
                self.note(Deps::ZOOM, span);
                Typed { node: Node::Zoom, ty: Type::Number, deps: Deps::ZOOM }
            }
            AstKind::Prop(name) => {
                if matches!(name.as_str(), "localized_name" | "feature_id" | "geometry_type") {
                    self.error(DiagnosticKind::ExpressionSyntax, span, format!("`{name}` is a function")).hint =
                        Some(format!("write `{name}()`; to read a property with this name, write get('{name}')"));
                    return Typed::error();
                }
                self.note(Deps::FEATURE, span);
                Typed { node: Node::Prop(name.as_str().into()), ty: Type::Value, deps: Deps::FEATURE }
            }
            AstKind::State(key) => {
                self.note(Deps::STATE, span);
                Typed { node: Node::State(key.as_str().into()), ty: Type::Value, deps: Deps::STATE }
            }
            AstKind::Palette(name) => self.palette(name, span),
            AstKind::Array(items) => self.array(items),
            AstKind::Call { name, name_span, args } => self.call(name, *name_span, args, span),
            AstKind::Unary(op, operand) => {
                let t = self.expr(operand);
                let node = match op {
                    UnaryOp::Not => {
                        self.require(&t, operand.span, Type::Bool, "`!`");
                        Typed { node: Node::Not(Box::new(t.node)), ty: Type::Bool, deps: t.deps }
                    }
                    UnaryOp::Neg => {
                        self.require(&t, operand.span, Type::Number, "`-`");
                        Typed { node: Node::Neg(Box::new(t.node)), ty: Type::Number, deps: t.deps }
                    }
                };
                self.fold(node)
            }
            AstKind::Binary { op, op_span, lhs, rhs } => {
                let t = self.binary(*op, *op_span, lhs, rhs);
                self.fold(t)
            }
            AstKind::In { value, list, negated, op_span } => {
                let t = self.membership(value, list, *negated, *op_span);
                self.fold(t)
            }
            AstKind::Cond { cond, then, otherwise } => {
                let c = self.expr(cond);
                self.require(&c, cond.span, Type::Bool, "the condition of `?:`");
                let a = self.expr(then);
                let b = self.expr(otherwise);
                let errors = self.errors.len();
                let ty = self.unify(a.ty, b.ty, otherwise.span, |x, y| {
                    format!("the two branches of `?:` have different types: {x} and {y}")
                });
                self.hint_quoted_literal(errors, &[then, otherwise]);
                match truthiness(&c.node) {
                    Some(true) => Typed { node: a.node, ty, deps: a.deps },
                    Some(false) => Typed { node: b.node, ty, deps: b.deps },
                    None => {
                        let deps = c.deps | a.deps | b.deps;
                        self.fold(Typed { node: Node::Cond(Box::new([c.node, a.node, b.node])), ty, deps })
                    }
                }
            }
        }
    }

    fn unify(&mut self, a: Type, b: Type, span: Span, message: impl FnOnce(Type, Type) -> String) -> Type {
        match Type::unify(a, b) {
            Some(ty) => ty,
            None => {
                self.type_error(span, message(a, b));
                Type::Value
            }
        }
    }

    fn palette(&mut self, name: &str, span: Span) -> Typed {
        let index = match self.options.palette {
            None => u32::MAX,
            Some(names) => match names.binary_search_by(|n| (**n).cmp(name)) {
                Ok(i) => u32::try_from(i).unwrap_or(u32::MAX),
                Err(_) => {
                    let hint = match did_you_mean(name, names.iter().map(|n| &**n)) {
                        Some(best) => format!("did you mean `@{best}`?"),
                        None if names.is_empty() => "the style has no palette: define tokens in `colors`".to_string(),
                        None => format!(
                            "add it to `colors`, or use one of {}",
                            list(names.iter().map(|n| format!("@{n}")), 6)
                        ),
                    };
                    self.error(DiagnosticKind::UnknownToken, span, format!("unknown palette token `@{name}`")).hint =
                        Some(hint);
                    return Typed::error();
                }
            },
        };
        Typed { node: Node::Palette { name: name.into(), index }, ty: Type::Color, deps: Deps::PALETTE }
    }

    fn array(&mut self, items: &[Ast]) -> Typed {
        let mut nodes = Vec::with_capacity(items.len());
        let mut deps = Deps::NONE;
        let mut item: Option<ItemType> = None;
        for ast in items {
            let t = self.expr(ast);
            deps |= t.deps;
            let this = ItemType::from_type(t.ty);
            item = Some(match item {
                None => this,
                Some(prev) if prev == this => prev,
                Some(_) => ItemType::Value,
            });
            nodes.push(t.node);
        }
        let ty = Type::Array { item: item.unwrap_or(ItemType::Value), len: u32::try_from(items.len()).ok() };
        self.fold(Typed { node: Node::Array(nodes.into()), ty, deps })
    }

    fn binary(&mut self, op: BinaryOp, op_span: Span, lhs: &Ast, rhs: &Ast) -> Typed {
        let a = self.expr(lhs);
        let b = self.expr(rhs);
        let deps = a.deps | b.deps;
        let sym = op.symbol();
        match op {
            BinaryOp::And | BinaryOp::Or => {
                let what = format!("`{sym}`");
                self.require(&a, lhs.span, Type::Bool, &what);
                self.require(&b, rhs.span, Type::Bool, &what);
                // `false && x` is false and `true || x` is true whatever `x` is; `true && x` and `false || x` are
                // decided by `x` alone.
                let decisive = op == BinaryOp::Or;
                let (a, deps) = match truthiness(&a.node) {
                    Some(v) if v == decisive => return Typed::konst(Value::Bool(decisive), Type::Bool),
                    Some(_) => (None, b.deps),
                    None => (Some(a), deps),
                };
                let mut parts = Vec::new();
                for t in a.into_iter().chain([b]) {
                    match (op, t.node) {
                        (BinaryOp::And, Node::And(inner)) | (BinaryOp::Or, Node::Or(inner)) => parts.extend(inner),
                        (_, node) => parts.push(node),
                    }
                }
                let node = if op == BinaryOp::And { Node::And(parts.into()) } else { Node::Or(parts.into()) };
                Typed { node, ty: Type::Bool, deps }
            }
            BinaryOp::Coalesce => {
                let ty = self.unify(a.ty, b.ty, rhs.span, |x, y| {
                    format!("the two sides of `??` have different types: {x} and {y}")
                });
                if let Node::Const(value) = &a.node
                    && !value.is_null()
                {
                    return Typed { node: a.node, ty, deps: a.deps };
                }
                let mut parts = vec![a.node];
                match b.node {
                    Node::Coalesce(inner) => parts.extend(inner),
                    node => parts.push(node),
                }
                Typed { node: Node::Coalesce(parts.into()), ty, deps }
            }
            BinaryOp::Add if a.ty == Type::String || b.ty == Type::String => {
                let mut parts = Vec::new();
                for t in [a, b] {
                    match t.node {
                        Node::Concat(inner) => parts.extend(inner),
                        node => parts.push(node),
                    }
                }
                Typed { node: Node::Concat(parts.into()), ty: Type::String, deps }
            }
            BinaryOp::Add if a.ty == Type::Value || b.ty == Type::Value => {
                for (t, ast) in [(&a, lhs), (&b, rhs)] {
                    if !matches!(t.ty, Type::Value | Type::Number) {
                        self.type_error(
                            ast.span,
                            format!("`+` adds numbers or joins strings, but this is {}", an(t.ty)),
                        );
                    }
                }
                Typed { node: Node::Plus(Box::new([a.node, b.node])), ty: Type::Value, deps }
            }
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
                let what = format!("`{sym}`");
                self.require(&a, lhs.span, Type::Number, &what);
                self.require(&b, rhs.span, Type::Number, &what);
                let arith = match op {
                    BinaryOp::Add => ArithOp::Add,
                    BinaryOp::Sub => ArithOp::Sub,
                    BinaryOp::Mul => ArithOp::Mul,
                    BinaryOp::Div => ArithOp::Div,
                    _ => ArithOp::Rem,
                };
                Typed { node: Node::Arith(arith, Box::new([a.node, b.node])), ty: Type::Number, deps }
            }
            BinaryOp::Eq | BinaryOp::Ne => {
                let negate = op == BinaryOp::Ne;
                self.check_geometry_comparison(&a, &b, rhs.span);
                self.check_geometry_comparison(&b, &a, lhs.span);
                if a.ty != Type::Value && b.ty != Type::Value && !a.ty.same_kind(b.ty) {
                    let always = if negate { "true" } else { "false" };
                    self.type_error(op_span, format!("comparing {} with {} is always {always}", an(a.ty), an(b.ty)))
                        .hint = Some(
                        "values of different types are never equal; convert one side with to_string(…) or to_number(…)"
                            .into(),
                    );
                }
                let node = match (a.node, b.node) {
                    (input, Node::Const(Value::String(s))) | (Node::Const(Value::String(s)), input)
                        if !matches!(input, Node::Const(_)) =>
                    {
                        Node::EqualsStr { negate, input: Box::new(input), value: s.as_ref().into() }
                    }
                    (input, Node::Const(Value::Number(value))) | (Node::Const(Value::Number(value)), input)
                        if !matches!(input, Node::Const(_)) =>
                    {
                        Node::EqualsNum { negate, input: Box::new(input), value }
                    }
                    (x, y) => Node::Equals { negate, operands: Box::new([x, y]) },
                };
                Typed { node, ty: Type::Bool, deps }
            }
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                for (t, ast) in [(&a, lhs), (&b, rhs)] {
                    if !matches!(t.ty, Type::Value | Type::Number | Type::String) {
                        self.type_error(ast.span, format!("`{sym}` compares numbers or strings, not {}", an(t.ty)));
                    }
                }
                if matches!(a.ty, Type::Number | Type::String)
                    && matches!(b.ty, Type::Number | Type::String)
                    && a.ty != b.ty
                {
                    self.type_error(op_span, format!("can't compare {} with {}", a.ty, b.ty)).hint =
                        Some("convert one side with to_number(…) or to_string(…)".into());
                }
                let cmp = match op {
                    BinaryOp::Lt => CmpOp::Lt,
                    BinaryOp::Le => CmpOp::Le,
                    BinaryOp::Gt => CmpOp::Gt,
                    _ => CmpOp::Ge,
                };
                let numeric = a.ty == Type::Number && b.ty == Type::Number;
                let node = match (a.node, b.node) {
                    (input, Node::Const(Value::Number(value))) if !matches!(input, Node::Const(_)) => {
                        Node::CompareWith { op: cmp, input: Box::new(input), value, numeric }
                    }
                    (Node::Const(Value::Number(value)), input) if !matches!(input, Node::Const(_)) => {
                        Node::CompareWith { op: cmp.flip(), input: Box::new(input), value, numeric }
                    }
                    (x, y) if numeric => Node::CompareNum(cmp, Box::new([x, y])),
                    (x, y) => Node::Compare(cmp, Box::new([x, y])),
                };
                Typed { node, ty: Type::Bool, deps }
            }
        }
    }

    /// `geometry_type() == 'x'`: `x` must be a geometry type.
    fn check_geometry_comparison(&mut self, maybe_geometry: &Typed, other: &Typed, other_span: Span) {
        if !matches!(maybe_geometry.node, Node::GeometryType) {
            return;
        }
        if let Some(Value::String(s)) = other.constant()
            && crate::GeometryType::from_name(s).is_none()
        {
            let hint = did_you_mean(s, ["point", "line", "polygon"]).map(|best| format!("did you mean '{best}'?"));
            self.type_error(other_span, "geometry_type() is 'point', 'line' or 'polygon'").hint = hint;
        }
    }

    fn membership(&mut self, value: &Ast, list: &Ast, negate: bool, op_span: Span) -> Typed {
        let v = self.expr(value);
        let l = self.expr(list);
        let deps = v.deps | l.deps;
        let item = match l.ty {
            Type::Array { item, .. } => item,
            Type::Value => ItemType::Value,
            other => {
                self.type_error(list.span, format!("the right side of `in` must be an array, found {}", an(other)))
                    .hint = Some("write a list, such as class in ['primary', 'secondary']".into());
                return Typed::error();
            }
        };
        let item_ty = item.to_type();
        if v.ty != Type::Value && item_ty != Type::Value && !v.ty.same_kind(item_ty) {
            let diag = self.type_error(
                op_span,
                format!("`in` looks for {} in an array of {item_ty}s, so it is always {}", an(v.ty), !negate),
            );
            if matches!(value.kind, AstKind::Unary(UnaryOp::Not, _)) {
                diag.hint = Some("`!` binds tighter than `in`: write `!(x in [...])` or `x not in [...]`".into());
            }
        }
        let node = match l.node {
            Node::Const(Value::Array(items)) => {
                Node::In { negate, input: Box::new(v.node), set: Box::new(ValueSet::from_values(items)) }
            }
            list_node => Node::InList { negate, input: Box::new(v.node), list: Box::new(list_node) },
        };
        Typed { node, ty: Type::Bool, deps }
    }

    fn call(&mut self, name: &str, name_span: Span, args: &[Arg], span: Span) -> Typed {
        if !matches!(name, "match" | "interpolate" | "step")
            && let Some(labelled) = args.iter().find(|arg| arg.label.is_some())
        {
            self.error(
                DiagnosticKind::ExpressionSyntax,
                labelled.span(),
                format!("{name}() doesn't take `label => value` arguments"),
            )
            .hint = Some("`=>` is only valid inside match(), interpolate() and step()".into());
            return Typed::error();
        }
        let t = match name {
            "get" | "has" | "state" => self.key_function(name, args, span),
            "feature_id" | "geometry_type" | "localized_name" => {
                if !args.is_empty() {
                    self.arity(name, span, "takes no arguments");
                    return Typed::error();
                }
                let (node, ty, deps) = match name {
                    "feature_id" => (Node::FeatureId, Type::Value, Deps::FEATURE),
                    "geometry_type" => (Node::GeometryType, Type::String, Deps::FEATURE),
                    _ => (Node::LocalizedName, Type::Value, Deps::FEATURE | Deps::LANGUAGE),
                };
                self.note(Deps::FEATURE, span);
                return Typed { node, ty, deps };
            }
            "match" => self.match_(args, span),
            "interpolate" => self.interpolate(args, span),
            "step" => self.step(args, span),
            "coalesce" => {
                if args.is_empty() {
                    self.arity(name, span, "needs at least 1 argument");
                    return Typed::error();
                }
                let mut ty: Option<Type> = None;
                let mut deps = Deps::NONE;
                let mut nodes = Vec::new();
                for arg in args {
                    let t = self.expr(&arg.value);
                    ty = Some(match ty {
                        None => t.ty,
                        Some(prev) => self.unify(prev, t.ty, arg.value.span, |x, y| {
                            format!("coalesce() arguments have different types: {x} and {y}")
                        }),
                    });
                    deps |= t.deps;
                    nodes.push(t.node);
                }
                Typed { node: Node::Coalesce(nodes.into()), ty: ty.unwrap_or(Type::Value), deps }
            }
            "concat" => {
                if args.is_empty() {
                    self.arity(name, span, "needs at least 1 argument");
                    return Typed::error();
                }
                let mut deps = Deps::NONE;
                let mut nodes = Vec::new();
                for arg in args {
                    let t = self.expr(&arg.value);
                    deps |= t.deps;
                    match t.node {
                        Node::Concat(inner) => nodes.extend(inner),
                        node => nodes.push(node),
                    }
                }
                Typed { node: Node::Concat(nodes.into()), ty: Type::String, deps }
            }
            "linear" | "exp" | "bezier" => {
                self.error(
                    DiagnosticKind::ExpressionSyntax,
                    name_span,
                    format!("`{name}` is an interpolation curve"),
                )
                .hint = Some("curves are only valid as the first argument of interpolate()".into());
                return Typed::error();
            }
            _ => match builtin(name) {
                Some((builtin, arity)) => self.builtin(name, builtin, arity, args, span),
                None => {
                    let hint = match did_you_mean(name, FUNCTIONS.iter().copied()) {
                        Some(best) => format!("did you mean `{best}`?"),
                        None => "see the function list in docs/STYLE.md §9.4".to_string(),
                    };
                    self.error(DiagnosticKind::UnknownFunction, name_span, format!("unknown function `{name}`")).hint =
                        Some(hint);
                    return Typed::error();
                }
            },
        };
        self.fold(t)
    }

    fn arity(&mut self, name: &str, span: Span, requirement: &str) {
        self.type_error(span, format!("{name}() {requirement}"));
    }

    fn key_function(&mut self, name: &str, args: &[Arg], span: Span) -> Typed {
        let [arg] = args else {
            self.arity(name, span, &format!("takes 1 argument, found {}", args.len()));
            return Typed::error();
        };
        let AstKind::Str(key) = &arg.value.kind else {
            self.type_error(
                arg.value.span,
                format!("{name}() needs a string literal key, like {name}('name:latin')"),
            )
            .hint = Some(
                "keys are known when the style loads, so the tile decoder reads only the properties the style uses"
                    .into(),
            );
            return Typed::error();
        };
        let key: Box<str> = key.as_str().into();
        match name {
            "get" => {
                self.note(Deps::FEATURE, span);
                Typed { node: Node::Prop(key), ty: Type::Value, deps: Deps::FEATURE }
            }
            "has" => {
                self.note(Deps::FEATURE, span);
                Typed { node: Node::Has(key), ty: Type::Bool, deps: Deps::FEATURE }
            }
            _ => {
                self.note(Deps::STATE, span);
                Typed { node: Node::State(key), ty: Type::Value, deps: Deps::STATE }
            }
        }
    }

    fn builtin(&mut self, name: &str, builtin: Builtin, arity: Arity, args: &[Arg], span: Span) -> Typed {
        let ok = match arity {
            Arity::Exactly(n) => args.len() == n,
            Arity::AtLeast(n) => args.len() >= n,
        };
        if !ok {
            let requirement = match arity {
                Arity::Exactly(1) => format!("takes 1 argument, found {}", args.len()),
                Arity::Exactly(n) => format!("takes {n} arguments, found {}", args.len()),
                Arity::AtLeast(n) => format!("needs at least {n} argument{}", if n == 1 { "" } else { "s" }),
            };
            self.arity(name, span, &requirement);
            return Typed::error();
        }
        let mut deps = Deps::NONE;
        let mut nodes = Vec::with_capacity(args.len());
        for (i, arg) in args.iter().enumerate() {
            let t = match (&arg.value.kind, builtin) {
                (AstKind::Percent(p), Builtin::Rgb | Builtin::Rgba | Builtin::Hsl | Builtin::Hsla) => {
                    let value = match (builtin, i) {
                        (Builtin::Hsl | Builtin::Hsla, 0) => {
                            self.type_error(arg.value.span, "the hue is in degrees, not a percentage");
                            0.0
                        }
                        (_, 3) => p / 100.0,
                        (Builtin::Rgb | Builtin::Rgba, _) => p * 2.55,
                        _ => *p,
                    };
                    Typed::konst(Value::Number(value), Type::Number)
                }
                _ => self.expr(&arg.value),
            };
            let expected = match (builtin, i) {
                (Builtin::Mix, 0 | 1) | (Builtin::Alpha, 0) => Type::Color,
                (Builtin::ToString | Builtin::ToNumber, _) => Type::Value,
                (Builtin::Upper | Builtin::Lower, _) => Type::String,
                (Builtin::Length, _) => {
                    if !matches!(t.ty, Type::String | Type::Array { .. } | Type::Value) {
                        self.type_error(
                            arg.value.span,
                            format!("length() needs a String or an Array, found {}", an(t.ty)),
                        );
                    }
                    Type::Value
                }
                _ => Type::Number,
            };
            self.require(&t, arg.value.span, expected, &format!("{name}()"));
            deps |= t.deps;
            nodes.push(t.node);
        }
        let ty = match builtin {
            Builtin::Upper | Builtin::Lower | Builtin::ToString => Type::String,
            Builtin::Rgb | Builtin::Rgba | Builtin::Hsl | Builtin::Hsla | Builtin::Mix | Builtin::Alpha => Type::Color,
            _ => Type::Number,
        };
        Typed { node: Node::Call(builtin, nodes.into()), ty, deps }
    }

    /// Compiles a label or stop: it must fold to a constant.
    fn constant_label(&mut self, ast: &Ast, what: &str) -> Option<Value<'static>> {
        let t = self.expr(ast);
        match t.node {
            Node::Const(value) if t.deps.is_empty() => Some(value),
            _ => {
                self.type_error(ast.span, format!("{what} must be a literal"));
                None
            }
        }
    }

    fn match_(&mut self, args: &[Arg], span: Span) -> Typed {
        let Some((input_arg, arms)) = args.split_first().filter(|_| args.len() >= 2) else {
            self.type_error(
                span,
                "match() needs an input, at least one `label => value` arm, and a default arm `_ => value`",
            );
            return Typed::error();
        };
        if input_arg.label.is_some() {
            self.type_error(input_arg.span(), "the first argument of match() is its input, without a label");
            return Typed::error();
        }
        let input = self.expr(&input_arg.value);
        let mut deps = input.deps;
        let Some((default_arm, labelled)) =
            arms.split_last().filter(|(last, _)| matches!(last.label, Some(Ast { kind: AstKind::Wildcard, .. })))
        else {
            let last = arms.last().map_or(span, Arg::span);
            self.type_error(last, "match() needs a default arm `_ => value` at the end").hint =
                Some("the default is used when no label equals the input, including when it is null".into());
            return Typed::error();
        };
        if labelled.is_empty() {
            self.type_error(span, "match() needs at least one `label => value` arm before the default");
            return Typed::error();
        }
        let mut strings: Vec<(Box<str>, u32)> = Vec::new();
        let mut numbers: Vec<(f64, u32)> = Vec::new();
        let mut bools: [Option<u32>; 2] = [None, None];
        let mut arm_nodes = Vec::with_capacity(labelled.len());
        let mut ty: Option<Type> = None;
        for (index, arm) in labelled.iter().enumerate() {
            let index_u32 = u32::try_from(index).unwrap_or(u32::MAX);
            let Some(label_ast) = &arm.label else {
                self.type_error(arm.span(), "each match() arm needs a label: `label => value`");
                continue;
            };
            if matches!(label_ast.kind, AstKind::Wildcard) {
                self.type_error(label_ast.span, "the default arm `_ => value` must come last");
                continue;
            }
            if let Some(label) = self.constant_label(label_ast, "a match() label") {
                let values = match label {
                    Value::Array(items) => items,
                    single => vec![single],
                };
                for value in values {
                    let label_ty = match &value {
                        Value::String(_) => Type::String,
                        Value::Number(_) => Type::Number,
                        Value::Bool(_) => Type::Bool,
                        other => {
                            self.type_error(
                                label_ast.span,
                                format!("match() labels are strings, numbers or bools, not {}", a_type_of(other)),
                            )
                            .hint = Some("test for null with `x == null ? … : …` or `x ?? …`".into());
                            continue;
                        }
                    };
                    if input.ty != Type::Value && input.ty != label_ty {
                        self.type_error(
                            label_ast.span,
                            format!("this label is {}, but the input is {}", an(label_ty), an(input.ty)),
                        );
                    }
                    let duplicate = match value {
                        Value::String(s) => {
                            let s: Box<str> = s.as_ref().into();
                            let dup = strings.iter().any(|(x, _)| *x == s);
                            if !dup {
                                strings.push((s, index_u32));
                            }
                            dup
                        }
                        Value::Number(n) => {
                            let dup = numbers.iter().any(|(x, _)| *x == n);
                            if !dup {
                                numbers.push((n, index_u32));
                            }
                            dup
                        }
                        Value::Bool(b) => {
                            let slot = &mut bools[usize::from(b)];
                            let dup = slot.is_some();
                            slot.get_or_insert(index_u32);
                            dup
                        }
                        _ => false,
                    };
                    if duplicate {
                        self.type_error(label_ast.span, "duplicate match() label").hint =
                            Some("each label may appear only once; the first arm with it would always win".into());
                    }
                }
            }
            let out = self.expr(&arm.value);
            let errors = self.errors.len();
            ty = Some(self.merge_output(ty, out.ty, arm.value.span, "match()"));
            self.hint_quoted_literal(errors, &[&arm.value]);
            deps |= out.deps;
            arm_nodes.push(out.node);
        }
        let default = self.expr(&default_arm.value);
        let errors = self.errors.len();
        let ty = self.merge_output(ty, default.ty, default_arm.value.span, "match()");
        self.hint_quoted_literal(errors, &[&default_arm.value]);
        deps |= default.deps;
        strings.sort_by(|a, b| a.0.cmp(&b.0));
        let node = Node::Match(Box::new(Match {
            input: input.node,
            strings: strings.into(),
            numbers: numbers.into(),
            bools,
            arms: arm_nodes.into(),
            default: default.node,
        }));
        Typed { node, ty, deps }
    }

    /// If an error was just reported (after `errors_before`) and one of `asts` is a quoted number or colour, hints
    /// that literals are written without quotes.
    fn hint_quoted_literal(&mut self, errors_before: usize, asts: &[&Ast]) {
        if self.errors.len() <= errors_before {
            return;
        }
        let hint = asts.iter().find_map(|ast| match &ast.kind {
            AstKind::Str(s) if Color::parse(s).is_ok() && s.trim_start().starts_with('#') => {
                Some(format!("colours are written without quotes: {}", s.trim()))
            }
            AstKind::Str(s) if s.trim().parse::<f64>().is_ok() => {
                Some(format!("numbers are written without quotes: {}", s.trim()))
            }
            _ => None,
        });
        if let (Some(hint), Some(last)) = (hint, self.errors.last_mut())
            && last.hint.is_none()
        {
            last.hint = Some(hint);
        }
    }

    fn merge_output(&mut self, prev: Option<Type>, next: Type, span: Span, what: &str) -> Type {
        match prev {
            None => next,
            Some(prev) => {
                self.unify(prev, next, span, |x, y| format!("{what} values have different types: {x} and {y}"))
            }
        }
    }

    /// Parses increasing stops (`stop => value` arguments), returning the stops and the value ASTs.
    fn stops<'a>(&mut self, args: &'a [Arg], function: &str) -> Option<(Vec<f64>, Vec<&'a Ast>)> {
        let mut stops = Vec::with_capacity(args.len());
        let mut values = Vec::with_capacity(args.len());
        let mut ok = true;
        for arg in args {
            let Some(label) = &arg.label else {
                self.type_error(arg.span(), format!("{function}() stops are written `stop => value`"));
                ok = false;
                continue;
            };
            match self.constant_label(label, &format!("a {function}() stop")) {
                Some(Value::Number(stop)) => {
                    if let Some(&prev) = stops.last()
                        && stop <= prev
                    {
                        self.type_error(
                            label.span,
                            format!("stops must increase: {} comes after {}", fmt_num(stop), fmt_num(prev)),
                        );
                        ok = false;
                    }
                    stops.push(stop);
                }
                Some(other) => {
                    self.type_error(label.span, format!("{function}() stops are numbers, found {}", a_type_of(&other)));
                    ok = false;
                }
                None => ok = false,
            }
            values.push(&arg.value);
        }
        ok.then_some((stops, values))
    }

    fn curve(&mut self, ast: &Ast) -> Option<Curve> {
        let constant_numbers = |this: &mut Self, args: &[Arg]| -> Option<Vec<f64>> {
            let mut out = Vec::new();
            for arg in args {
                match this.constant_label(&arg.value, "a curve parameter")? {
                    Value::Number(n) => out.push(n),
                    other => {
                        this.type_error(
                            arg.value.span,
                            format!("curve parameters are numbers, found {}", a_type_of(&other)),
                        );
                        return None;
                    }
                }
            }
            Some(out)
        };
        match &ast.kind {
            AstKind::Prop(name) if name == "linear" => Some(Curve::Linear),
            AstKind::Call { name, args, .. } if name == "exp" => {
                let params = constant_numbers(self, args)?;
                match params[..] {
                    [base] if base > 0.0 => Some(Curve::Exponential(base)),
                    [_] => {
                        self.type_error(ast.span, "the base of exp() must be greater than 0");
                        None
                    }
                    _ => {
                        self.type_error(ast.span, format!("exp() takes 1 argument, found {}", params.len()));
                        None
                    }
                }
            }
            AstKind::Call { name, args, .. } if name == "bezier" => {
                let params = constant_numbers(self, args)?;
                match params[..] {
                    [x1, y1, x2, y2] if (0.0..=1.0).contains(&x1) && (0.0..=1.0).contains(&x2) => {
                        Some(Curve::Bezier(x1, y1, x2, y2))
                    }
                    [_, _, _, _] => {
                        self.type_error(ast.span, "bezier() x1 and x2 must be between 0 and 1");
                        None
                    }
                    _ => {
                        self.type_error(ast.span, format!("bezier() takes 4 arguments, found {}", params.len()));
                        None
                    }
                }
            }
            _ => {
                self.type_error(ast.span, "the first argument of interpolate() is its curve").hint =
                    Some("write linear, exp(1.5) or bezier(0.42, 0, 0.58, 1)".into());
                None
            }
        }
    }

    fn interpolate(&mut self, args: &[Arg], span: Span) -> Typed {
        if args.len() < 3 || args[0].label.is_some() || args[1].label.is_some() {
            self.type_error(span, "interpolate() takes a curve, an input and at least one `stop => value`").hint =
                Some("for example interpolate(linear, zoom, 10 => 1, 16 => 4)".into());
            return Typed::error();
        }
        let curve = self.curve(&args[0].value);
        let input = self.expr(&args[1].value);
        self.require(&input, args[1].value.span, Type::Number, "the input of interpolate()");
        let Some((stops, value_asts)) = self.stops(&args[2..], "interpolate") else { return Typed::error() };
        let Some(curve) = curve else { return Typed::error() };

        let mut deps = input.deps;
        let mut outputs = Vec::with_capacity(value_asts.len());
        let mut kind: Option<(InterpKind, Option<u32>, Span)> = None;
        for ast in value_asts {
            let t = self.expr(ast);
            deps |= t.deps;
            let this = match t.ty {
                Type::Number => Some((InterpKind::Number, None)),
                Type::Color => Some((InterpKind::Color, None)),
                Type::Array { item: ItemType::Number | ItemType::Value, len } => Some((InterpKind::Array, len)),
                Type::Value => None,
                other => {
                    let message = format!(
                        "interpolate() can only blend numbers, colours and arrays of numbers, but this value is {}",
                        an(other)
                    );
                    let diag = self.type_error(ast.span, message);
                    if let AstKind::Str(s) = &ast.kind
                        && (s.trim().parse::<f64>().is_ok() || Color::parse(s).is_ok())
                    {
                        diag.hint = Some(format!("write {}, without quotes", s.trim()));
                    }
                    outputs.push(t.node);
                    continue;
                }
            };
            if let Some((this_kind, this_len)) = this {
                match kind {
                    None => kind = Some((this_kind, this_len, ast.span)),
                    Some((k, len, _)) if k == this_kind && (len == this_len || len.is_none() || this_len.is_none()) => {
                    }
                    Some((k, _, _)) => {
                        let first = match k {
                            InterpKind::Number => "numbers",
                            InterpKind::Color => "colours",
                            InterpKind::Array => "arrays of the same length",
                        };
                        self.type_error(
                            ast.span,
                            format!(
                                "interpolate() values must all be {first}, like the first one; this one is {}",
                                an(t.ty)
                            ),
                        );
                    }
                }
            }
            outputs.push(t.node);
        }
        let kind = kind.map_or_else(
            || match self.options.expected {
                Type::Color => InterpKind::Color,
                Type::Array { .. } => InterpKind::Array,
                _ => InterpKind::Number,
            },
            |(k, _, _)| k,
        );
        let ty = match kind {
            InterpKind::Number => Type::Number,
            InterpKind::Color => Type::Color,
            InterpKind::Array => Type::number_array(None),
        };
        let outputs = specialise_outputs(kind, outputs);
        let node = Node::Interpolate(Box::new(Interpolate { curve, input: input.node, stops: stops.into(), outputs }));
        Typed { node, ty, deps }
    }

    fn step(&mut self, args: &[Arg], span: Span) -> Typed {
        if args.len() < 3 || args[0].label.is_some() || args[1].label.is_some() {
            self.type_error(span, "step() takes an input, a first value and at least one `stop => value`").hint =
                Some("for example step(zoom, 1, 12 => 2, 16 => 4)".into());
            return Typed::error();
        }
        let input = self.expr(&args[0].value);
        self.require(&input, args[0].value.span, Type::Number, "the input of step()");
        let first = self.expr(&args[1].value);
        let Some((stops, value_asts)) = self.stops(&args[2..], "step") else { return Typed::error() };
        let mut deps = input.deps | first.deps;
        let mut ty = first.ty;
        let mut outputs = vec![first.node];
        for ast in value_asts {
            let t = self.expr(ast);
            let errors = self.errors.len();
            ty = self.merge_output(Some(ty), t.ty, ast.span, "step()");
            self.hint_quoted_literal(errors, &[ast, &args[1].value]);
            deps |= t.deps;
            outputs.push(t.node);
        }
        let node = Node::Step(Box::new(Step { input: input.node, stops: stops.into(), outputs: outputs.into() }));
        Typed { node, ty, deps }
    }

    /// A lone identifier in a colour or keyword property is almost always a colour name or a misspelt keyword.
    fn check_bare_identifier(&mut self, ast: &Ast) {
        let AstKind::Prop(name) = &ast.kind else { return };
        if let Some(keywords) = self.options.keywords {
            if keywords.contains(&name.as_str()) {
                return;
            }
            let hint = match did_you_mean(name, keywords.iter().copied()) {
                Some(best) => format!("did you mean `{best}`? To read a feature property, write get('{name}')"),
                None => format!("to read a feature property, write get('{name}')"),
            };
            self.error(
                DiagnosticKind::InvalidValue,
                ast.span,
                format!("`{name}` is not one of: {}", keywords.join(", ")),
            )
            .hint = Some(hint);
        } else if self.options.reject_bare_identifier {
            self.error(
                DiagnosticKind::InvalidValue,
                ast.span,
                format!("`{name}` would read the feature property `{name}`; Level Style has no colour names"),
            )
            .hint = Some(format!(
                "write a colour like #ff0000 or a palette token like @{name}; to read a feature property, write get('{name}')"
            ));
        }
    }

    fn check_root(&mut self, ast: &Ast, typed: &Typed) {
        let expected = self.options.expected;
        if accepts(expected, typed.ty) {
            return;
        }
        let diag = self.type_error(ast.span, format!("expected {}, found {}", an(expected), an(typed.ty)));
        diag.hint = match (expected, typed.ty, &ast.kind) {
            (Type::Number, Type::String, AstKind::Str(s)) if s.trim().parse::<f64>().is_ok() => {
                Some(format!("write {}, without quotes", s.trim()))
            }
            (Type::Number, Type::String, _) => Some("convert it with to_number(…)".into()),
            (Type::String, Type::Number | Type::Bool, _) => Some("convert it with to_string(…)".into()),
            _ => None,
        };
    }

    /// Checks the string literals an expression can produce against the valid keywords.
    fn check_keywords(&mut self, ast: &Ast, keywords: &'static [&'static str]) {
        let mut outputs = Vec::new();
        result_literals(ast, &mut outputs);
        for (text, span) in outputs {
            if !keywords.contains(&text) {
                let hint = match did_you_mean(text, keywords.iter().copied()) {
                    Some(best) => format!("did you mean '{best}'?"),
                    None => format!("valid keywords: {}", keywords.join(", ")),
                };
                self.error(
                    DiagnosticKind::InvalidValue,
                    span,
                    format!("'{text}' is not one of: {}", keywords.join(", ")),
                )
                .hint = Some(hint);
            }
        }
    }
}

/// Collects string literals in result position: branches of `?:`, `??` operands, match/step values, coalesce
/// arguments.
fn result_literals<'a>(ast: &'a Ast, out: &mut Vec<(&'a str, Span)>) {
    match &ast.kind {
        AstKind::Str(s) => out.push((s, ast.span)),
        AstKind::Cond { then, otherwise, .. } => {
            result_literals(then, out);
            result_literals(otherwise, out);
        }
        AstKind::Binary { op: BinaryOp::Coalesce, lhs, rhs, .. } => {
            result_literals(lhs, out);
            result_literals(rhs, out);
        }
        AstKind::Call { name, args, .. } if name == "match" => {
            args.iter().skip(1).for_each(|arg| result_literals(&arg.value, out));
        }
        AstKind::Call { name, args, .. } if name == "step" => {
            args.iter().skip(1).for_each(|arg| result_literals(&arg.value, out));
        }
        AstKind::Call { name, args, .. } if name == "coalesce" => {
            args.iter().for_each(|arg| result_literals(&arg.value, out));
        }
        _ => {}
    }
}

/// Stores constant outputs unboxed, so the common all-constant `interpolate` evaluates without dispatch.
fn specialise_outputs(kind: InterpKind, nodes: Vec<Node>) -> Outputs {
    match kind {
        InterpKind::Number => {
            let numbers: Option<Vec<f64>> =
                nodes.iter().map(|n| if let Node::Const(Value::Number(x)) = n { Some(*x) } else { None }).collect();
            if let Some(numbers) = numbers {
                return Outputs::Numbers(numbers.into());
            }
        }
        InterpKind::Color => {
            let colors: Option<Vec<Color>> =
                nodes.iter().map(|n| if let Node::Const(Value::Color(c)) = n { Some(*c) } else { None }).collect();
            if let Some(colors) = colors {
                return Outputs::Colors(colors.into());
            }
        }
        InterpKind::Array => {}
    }
    Outputs::Nodes(kind, nodes.into())
}

#[derive(Clone, Copy)]
enum Arity {
    Exactly(usize),
    AtLeast(usize),
}

fn builtin(name: &str) -> Option<(Builtin, Arity)> {
    use Arity::{AtLeast, Exactly};
    Some(match name {
        "min" => (Builtin::Min, AtLeast(1)),
        "max" => (Builtin::Max, AtLeast(1)),
        "abs" => (Builtin::Abs, Exactly(1)),
        "round" => (Builtin::Round, Exactly(1)),
        "floor" => (Builtin::Floor, Exactly(1)),
        "ceil" => (Builtin::Ceil, Exactly(1)),
        "sqrt" => (Builtin::Sqrt, Exactly(1)),
        "pow" => (Builtin::Pow, Exactly(2)),
        "clamp" => (Builtin::Clamp, Exactly(3)),
        "ln" => (Builtin::Ln, Exactly(1)),
        "log2" => (Builtin::Log2, Exactly(1)),
        "to_number" => (Builtin::ToNumber, Exactly(1)),
        "length" => (Builtin::Length, Exactly(1)),
        "upper" => (Builtin::Upper, Exactly(1)),
        "lower" => (Builtin::Lower, Exactly(1)),
        "to_string" => (Builtin::ToString, Exactly(1)),
        "rgb" => (Builtin::Rgb, Exactly(3)),
        "rgba" => (Builtin::Rgba, Exactly(4)),
        "hsl" => (Builtin::Hsl, Exactly(3)),
        "hsla" => (Builtin::Hsla, Exactly(4)),
        "mix" => (Builtin::Mix, Exactly(3)),
        "alpha" => (Builtin::Alpha, Exactly(2)),
        _ => return None,
    })
}

fn a_type_of(value: &Value<'_>) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Array(_) => "an Array".to_string(),
        other => format!("a {}", other.type_name()),
    }
}

fn fmt_num(n: f64) -> String {
    Value::Number(n).to_string()
}

/// Lists up to `max` items, then "…".
pub(crate) fn list(items: impl Iterator<Item = String>, max: usize) -> String {
    let mut out: Vec<String> = Vec::new();
    for (i, item) in items.enumerate() {
        if i == max {
            out.push("…".to_string());
            break;
        }
        out.push(item);
    }
    out.join(", ")
}
