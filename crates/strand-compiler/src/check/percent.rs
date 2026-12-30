//! What a percentage is beside a plain number (spec.md 7.2): its fraction
//! (`5%` is 0.05) where the number surely is one, and what it was written as
//! anywhere else.
//!
//! A bare number has one type, `float`, whether it is a fraction, a size in
//! pixels or a number of percent. Its type alone decides nothing, then: a
//! place declared `float` does, and so does where a number comes from
//! ([`Reads`]). What neither decides keeps its percentage, as it always did,
//! and the check warns ([`WARNING`]).

use std::iter;

use super::{Checker, grow, whole_shape};
use crate::hir::{self, Callee, DefId, ExprKind, LambdaBody, LocalId};
use crate::syntax::Span;
use crate::syntax::ast::{self, BinaryOp, UnaryOp};
use crate::ty::{Prim, Ty};

/// The warning's code.
const WARNING: &str = "check::percent_or_number";

/// What a plain number is, by where it comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reads {
    /// 0 or 1, which any of the others may be.
    Either,
    /// Declared `float`, or written as a fraction (`0.5`).
    Fraction,
    /// Some other number (300, a count): pixels, or a number of percent.
    Number,
    /// It is, or may be, a percentage.
    Percent,
    /// Nothing says.
    Unsure,
}

impl Reads {
    /// What a value is that is one of the two, or their sum.
    pub(super) fn with(self, other: Self) -> Self {
        match (self, other) {
            (a, b) if a == b => a,
            (Self::Either, x) | (x, Self::Either) => x,
            (Self::Percent, Self::Number) | (Self::Number, Self::Percent) => Self::Percent,
            _ => Self::Unsure,
        }
    }

    /// What a name with no declared type is by its first value: 0 and 1
    /// alone say nothing of what it holds next.
    pub(super) fn named(self) -> Self {
        match self {
            Self::Either => Self::Unsure,
            r => r,
        }
    }
}

/// What the numbers are that a list's method gives its lambda, and what is
/// made of the lambda's own result.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LambdaReads {
    /// Its first parameter: an item, or what `reduce` has so far.
    pub first: Reads,
    pub items: Reads,
    /// `reduce`'s result, which goes to its first parameter.
    pub result: Option<Reads>,
}

impl LambdaReads {
    pub(super) fn items(items: Reads) -> Self {
        Self {
            first: items,
            items,
            result: None,
        }
    }
}

/// How a percentage meets a plain number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Beside {
    /// `+`, `-` or `%` where a `float` is expected, which each side was too.
    SumOfFloat,
    /// Any other `+`, `-` or `%`.
    Sum,
    /// A comparison: a number that is no fraction is one of percent
    /// (`p > 30`).
    Compared,
}

/// The type of the numbers in `ty`: of a list's items, a dictionary's values.
pub(super) fn innermost(ty: &Ty) -> &Ty {
    match ty {
        Ty::Optional(t) | Ty::Async(t) | Ty::List(t, _) | Ty::Dict(_, t) => innermost(t),
        t => t,
    }
}

/// `ty`'s numbers, which may be percentages too: what a value is expected to
/// be where plain numbers are and nothing says what they are. It is as
/// `float` to a literal and to arithmetic, and leaves a percentage one.
fn soft(ty: &Ty) -> Ty {
    match ty {
        Ty::Prim(Prim::Float) => Ty::Union(vec![Ty::FLOAT, Ty::PERCENT]),
        Ty::Optional(t) => soft(t).optional(),
        Ty::Async(t) => soft(t),
        Ty::List(t, keyed) => Ty::List(Box::new(soft(t)), *keyed),
        Ty::Dict(k, t) => Ty::dict((**k).clone(), soft(t)),
        t => t.clone(),
    }
}

/// Whether `ty` is what [`soft`] makes of plain numbers.
pub(super) fn is_soft(ty: &Ty) -> bool {
    matches!(innermost(ty), Ty::Union(ts) if matches!(ts[..], [Ty::FLOAT, Ty::PERCENT]))
}

/// The type of an empty list or dictionary expected to be `ty`.
pub(super) fn unsoft(ty: &Ty) -> Ty {
    match ty {
        t @ Ty::Union(_) if is_soft(t) => Ty::FLOAT,
        Ty::Optional(t) => unsoft(t).optional(),
        Ty::List(t, keyed) => Ty::List(Box::new(unsoft(t)), *keyed),
        Ty::Dict(k, t) => Ty::dict((**k).clone(), unsoft(t)),
        t => t.clone(),
    }
}

/// `ty` with whole numbers as plain ones, as they are where plain ones are
/// expected: an `int` and a percentage are nothing together.
pub(super) fn plain(ty: &Ty) -> Ty {
    match ty {
        Ty::Prim(Prim::Int) => Ty::FLOAT,
        Ty::Optional(t) => plain(t).optional(),
        Ty::List(t, keyed) => Ty::List(Box::new(plain(t)), *keyed),
        Ty::Dict(k, t) => Ty::dict((**k).clone(), plain(t)),
        t => t.clone(),
    }
}

/// What `e` is expected to be by the type `ty` of a value beside it (a
/// branch, a list's item, a fallback), where the place they go to says
/// nothing. Plain numbers say little ([`soft`]): expecting a `float` would
/// make a percentage its fraction (`on ? 300 : 100%`).
pub(super) fn hint(ty: &Ty, e: &ast::Expr) -> Option<Ty> {
    match ty {
        t if t.is_lenient() => None,
        t if *innermost(t) == Ty::FLOAT => takes_hint(e).then(|| soft(t)),
        t => Some(t.clone()),
    }
}

/// Whether what `e` is expected to be reaches further than its own number.
fn takes_hint(e: &ast::Expr) -> bool {
    match &e.kind {
        ast::ExprKind::Paren(inner) => takes_hint(inner),
        ast::ExprKind::Unary { expr, .. } => takes_hint(expr),
        ast::ExprKind::Binary { .. }
        | ast::ExprKind::Ternary { .. }
        | ast::ExprKind::Match(_)
        | ast::ExprKind::Array(_)
        | ast::ExprKind::Dict(_) => true,
        _ => false,
    }
}

impl<'a> Checker<'a> {
    /// What the number, or the numbers, of `h` are.
    pub(super) fn reads(&self, h: &hir::Expr) -> Reads {
        // A sum of thousands of terms is as deep.
        grow(|| self.reads_now(h))
    }

    fn reads_now(&self, h: &hir::Expr) -> Reads {
        let ty = innermost(&h.ty);
        match &h.kind {
            ExprKind::Null => return Reads::Either,
            ExprKind::Number { value, unit: None } => {
                return if *value != 0.0 && value.abs() < 1.0
                    || self.decimals.contains(&(self.file(), h.span))
                {
                    Reads::Fraction
                } else if *value == 0.0 || *value == 1.0 {
                    Reads::Either
                } else {
                    Reads::Number
                };
            }
            _ => {}
        }
        match ty {
            Ty::Prim(Prim::Percent) => return Reads::Percent,
            Ty::Prim(Prim::Int) => return Reads::Number,
            Ty::Prim(Prim::Text) | Ty::Error | Ty::Any => return Reads::Unsure,
            _ => {}
        }
        let all = |of: &mut dyn Iterator<Item = &hir::Expr>| {
            of.fold(Reads::Either, |r, h| r.with(self.reads(h)))
        };
        match &h.kind {
            // What the schema and a `type` name is declared there; so are
            // the fields of what a name holds.
            ExprKind::Service(_) | ExprKind::Value(_) | ExprKind::Node(_) => Reads::Fraction,
            ExprKind::Def(d) => self.def_reads(*d),
            ExprKind::Local(l) => self.local_reads(*l),
            ExprKind::Token(path) => self.token_reads(path),
            ExprKind::Field { base, .. } | ExprKind::Index { base, .. } => self.reads(base),
            ExprKind::Unary {
                op: UnaryOp::Neg | UnaryOp::Await,
                expr,
            } => self.reads(expr),
            ExprKind::Binary { op, lhs, rhs } => {
                let units = |t: &Ty| t.non_null().prim().is_some_and(|p| !p.is_scalar());
                if *op == BinaryOp::Div && units(&lhs.ty) && units(&rhs.ty) {
                    // One length of another.
                    return Reads::Fraction;
                }
                let (l, r) = (self.reads(lhs), self.reads(rhs));
                match (op, l, r) {
                    (BinaryOp::Div, Reads::Fraction, Reads::Number) => Reads::Fraction,
                    // How many, or how much of it: 3 / 4 as much as 300 / 2.
                    (BinaryOp::Div, Reads::Number, Reads::Number) => Reads::Unsure,
                    _ => l.with(r),
                }
            }
            ExprKind::Ternary { then, else_, .. } => self.reads(then).with(self.reads(else_)),
            ExprKind::Match { arms, .. } => all(&mut arms.iter().map(|(_, b)| b)),
            ExprKind::List(items) => all(&mut items.iter()),
            ExprKind::Dict(entries) => all(&mut entries.iter().map(|(_, v)| v)),
            ExprKind::Call { callee, args } => match callee {
                Callee::Fn(d) => self.def_reads(*d),
                Callee::Record(_) => Reads::Fraction,
                // A text's number is whatever it says.
                Callee::Builtin { name, .. } if name == "number" => Reads::Unsure,
                Callee::Builtin { .. } if *ty != Ty::FLOAT => Reads::Fraction,
                Callee::Builtin { .. } => {
                    let plain =
                        |h: &&hir::Expr| matches!(innermost(&h.ty), Ty::Prim(p) if p.is_scalar());
                    match all(&mut args.iter().map(|a| &a.value).filter(plain)) {
                        Reads::Either => Reads::Fraction,
                        r => r,
                    }
                }
                Callee::Method { receiver, name, .. } => {
                    let made = matches!(name.as_str(), "map" | "sum" | "reduce" | "flat_map");
                    match args.iter().find_map(|a| match &a.value.kind {
                        ExprKind::Lambda { body, .. } if made => Some(body),
                        _ => None,
                    }) {
                        Some(LambdaBody::Expr(e)) => self.reads(e),
                        Some(LambdaBody::Block(_)) => Reads::Unsure,
                        None => self.reads(receiver),
                    }
                }
                _ => Reads::Unsure,
            },
            _ => Reads::Unsure,
        }
    }

    /// What the numbers of a declaration are: only one with no declared type
    /// is on record.
    fn def_reads(&self, d: DefId) -> Reads {
        self.untyped_defs
            .get(&d)
            .copied()
            .unwrap_or(Reads::Fraction)
    }

    fn local_reads(&self, l: LocalId) -> Reads {
        self.untyped_locals
            .get(&l)
            .copied()
            .unwrap_or(Reads::Fraction)
    }

    pub(super) fn token_reads(&self, path: &str) -> Reads {
        self.untyped_tokens
            .get(path)
            .copied()
            .unwrap_or(Reads::Fraction)
    }

    /// `h`, when it is a percentage, as the fraction it is.
    fn fraction(&mut self, h: hir::Expr) -> hir::Expr {
        if *h.ty.non_null() != Ty::PERCENT {
            return h;
        }
        // One that may be null stays so: null over anything is null.
        let ty = if h.ty.is_optional() {
            Ty::FLOAT.optional()
        } else {
            Ty::FLOAT
        };
        let span = h.span;
        let number = |value, unit| ExprKind::Number { value, unit };
        let kind = match h.kind {
            ExprKind::Number {
                value,
                unit: Some(ast::Unit::Percent),
            } => {
                self.decimals.insert((self.file(), span));
                number(value / 100.0, None)
            }
            _ => ExprKind::Binary {
                op: BinaryOp::Div,
                lhs: Box::new(h),
                rhs: Box::new(hir::Expr {
                    kind: number(100.0, Some(ast::Unit::Percent)),
                    ty: Ty::PERCENT,
                    span,
                }),
            },
        };
        hir::Expr { kind, ty, span }
    }

    /// `h` as a value of `ty`, which it fits: a percentage as its fraction
    /// where `ty` is a `float`.
    pub(super) fn fitted(&mut self, h: hir::Expr, ty: &Ty) -> hir::Expr {
        match ty.non_null() {
            Ty::Prim(Prim::Float) => self.fraction(h),
            Ty::List(..) | Ty::Dict(..) | Ty::Fn(_) => {
                self.made_elsewhere(&h, ty);
                h
            }
            _ => h,
        }
    }

    /// Warns of percentages that go where `float`s are declared and cannot be
    /// made fractions there: the items of a list that was made elsewhere, or
    /// what a list gives a function (`[5%].map((x: float) => …)`).
    pub(super) fn made_elsewhere(&mut self, h: &hir::Expr, ty: &Ty) {
        // Each part was looked at by itself.
        let parts = matches!(
            h.kind,
            ExprKind::Ternary { .. } | ExprKind::Match { .. } | ExprKind::Binary { .. }
        );
        let stays =
            |from: &Ty, to: &Ty| *innermost(from) == Ty::PERCENT && *innermost(to) == Ty::FLOAT;
        let stay = match (ty.non_null(), h.ty.non_null()) {
            (Ty::Fn(gives), Ty::Fn(takes)) => {
                let mut both = gives.params.iter().zip(&takes.params);
                both.any(|(g, t)| stays(&g.ty, &t.ty))
            }
            (to, from) => stays(from, to),
        };
        if stay && !parts {
            self.warning(
                WARNING,
                "percentages for numbers declared `float`",
                h.span,
                "each stays a percentage",
            )
            .help = Some(
                "`50%` is 50 there: declare the numbers `float` where they are written, or make \
                 each its fraction, `.map(p => p / 100%)`; a function that takes percentages \
                 declares `percent`"
                    .into(),
            );
        }
    }

    /// Records what the `state`, `let` or result `id`, which has no declared
    /// type, is by its value `h`.
    pub(super) fn untyped_def(&mut self, id: DefId, h: &hir::Expr) {
        let r = self.reads(h).named();
        self.untyped_defs.insert(id, r);
    }

    /// The same for a name in a handler, a `for` or a lambda, of a value that
    /// is `r`.
    pub(super) fn untyped_local(&mut self, l: LocalId, r: Reads) {
        self.untyped_locals.insert(l, r.named());
    }

    /// Records the token `path`, which has no declared type, of the value `h`.
    pub(super) fn untyped_token(&mut self, path: &str, h: &hir::Expr) {
        let r = self.reads(h).named();
        let known = self.untyped_tokens.get(path).copied();
        let r = known.map_or(r, |k| k.with(r));
        self.untyped_tokens.insert(path.to_string(), r);
    }

    /// Records the number `h`, a `1.0` or `0.0`, as a fraction; `within`, when
    /// what is in this parenthesis is one.
    pub(super) fn decimal(&mut self, h: &hir::Expr, within: Option<Span>) {
        let file = self.file();
        if within.is_none_or(|s| self.decimals.contains(&(file, s))) {
            self.decimals.insert((file, h.span));
        }
    }

    /// What `e`, the other side of a sum or a comparison, is expected to be
    /// by `h`.
    pub(super) fn beside(&self, h: &hir::Expr, e: &ast::Expr) -> Option<Ty> {
        let fraction =
            *innermost(&h.ty) == Ty::FLOAT && takes_hint(e) && self.reads(h) == Reads::Fraction;
        if fraction {
            Some(h.ty.clone())
        } else {
            hint(&h.ty, e)
        }
    }

    /// Two operands, each with what was written: a percentage beside a
    /// fraction as its own. A whole-number literal beside one is
    /// an `int`, though its type is a `float` where nothing asks for an
    /// `int`: `p > 30` compares percentages, and `100% - 20` is a load error,
    /// not -19. True when the two are left as they are, for a sum in percent.
    pub(super) fn fractions(
        &mut self,
        (mut l, lhs): (hir::Expr, &ast::Expr),
        (mut r, rhs): (hir::Expr, &ast::Expr),
        how: Beside,
    ) -> (hir::Expr, hir::Expr, bool) {
        let percent = |h: &hir::Expr| *h.ty.non_null() == Ty::PERCENT;
        let whole = |e: &ast::Expr| whole_shape(e) == Some(Ty::INT);
        let (pl, pr) = (percent(&l), percent(&r));
        if pr && whole(lhs) {
            l.ty = Ty::INT;
        }
        if pl && whole(rhs) {
            r.ty = Ty::INT;
        }
        let float = |h: &hir::Expr| *h.ty.non_null() == Ty::FLOAT;
        let (number, at) = match (pl, pr) {
            (true, false) if float(&r) => (&r, l.span),
            (false, true) if float(&l) => (&l, r.span),
            _ => return (l, r, false),
        };
        let reads = self.reads(number);
        if reads == Reads::Fraction || how == Beside::SumOfFloat && reads == Reads::Either {
            return (self.fraction(l), self.fraction(r), false);
        }
        let clear = reads == Reads::Percent || how == Beside::Compared && reads != Reads::Unsure;
        if !clear {
            self.warning(
                WARNING,
                "a percentage beside a number that may be a fraction or not",
                at,
                "stays a percentage",
            )
            .help = Some(
                "say what the number is: declared `: float` it is a fraction, and `50%` beside \
                 it is 0.5; a number of percent is written `n * 1%`"
                    .into(),
            );
        }
        (l, r, how != Beside::Compared)
    }

    /// `value` for a place that holds plain numbers of type `ty`, which
    /// `place` says what they are. A percentage is its fraction in a
    /// fraction's place; in one of no declared type it stays, as a size there
    /// wants it.
    pub(super) fn placed(&mut self, value: &'a ast::Expr, ty: &Ty, place: Reads) -> hir::Expr {
        if place == Reads::Fraction || *innermost(ty) != Ty::FLOAT {
            return self.expr(value, Some(ty));
        }
        let v = self.expr(value, Some(&soft(ty)));
        if place == Reads::Unsure && *innermost(&v.ty) == Ty::PERCENT {
            self.warning(
                WARNING,
                "a percentage for a number with no declared type",
                v.span,
                "stays a percentage",
            )
            .help = Some(
                "declare the type: `: length` where it is a size, `: float` where `50%` is 0.5"
                    .into(),
            );
        }
        v
    }

    /// Warns of a value that is a percentage in one part and a plain number
    /// in another where no place gives a type (`let w = on ? 100% : 300`,
    /// `[5%, 0.1]`): it stays a percentage, as a width wants it, and where a
    /// `float` reads the value later its `5%` is 5. `parts` are the types
    /// joined to `ty`.
    pub(super) fn mixed(&mut self, expected: Option<&Ty>, ty: &Ty, parts: &[(&Ty, Span)]) {
        let placed = expected.is_some_and(|t| !t.is_lenient() && !is_soft(t));
        if placed || *innermost(ty) != Ty::FLOAT {
            return;
        }
        let percent = |(t, _): &&(&Ty, Span)| *innermost(t) == Ty::PERCENT;
        if let Some((_, span)) = parts.iter().find(percent) {
            self.warning(
                WARNING,
                "a percentage and a plain number in one value",
                *span,
                "stays a percentage",
            )
            .help = Some(
                "say which is meant: declare the type (`let w: length = …` keeps the percentage, \
                 `: float` makes `5%` 0.05), or give both a unit (`100%` and `300px`)"
                    .into(),
            );
        }
    }

    /// Checks `item` ahead of the call that writes it into the list `recv`,
    /// or looks for it there, by [`Checker::placed`], when the list's numbers
    /// have no declared type.
    pub(super) fn placed_item(&mut self, recv: &hir::Expr, args: &'a [ast::Arg], at: usize) {
        let place = self.reads(recv);
        let Some((item, _)) = recv.ty.list_elem() else {
            return;
        };
        if place == Reads::Fraction || *innermost(item) != Ty::FLOAT {
            return;
        }
        let item = item.clone();
        let named = |a: &&ast::Arg| matches!(&a.kind, ast::ArgKind::Named(n) if n.name == "item");
        let positional = |a: &&ast::Arg| a.kind == ast::ArgKind::Positional;
        let arg = iter::empty()
            .chain(args.iter().find(named))
            .chain(args.iter().filter(positional).nth(at))
            .next();
        if let Some(a) = arg {
            let h = self.placed(&a.value, &item, place);
            self.given.push((&a.value, h));
        }
    }
}
