//! Expressions: names, fields, calls, operators, lambdas, `match`.

use std::sync::Arc;

use super::names::{Global, Want};
use super::percent::{Beside, LambdaReads, Reads, hint, innermost, is_soft, plain, unsoft};
use super::{Binding, Checker, NODE_BOOLS};
use crate::diagnostic::{misspells_keyword, suggest};
use crate::hir::{self, CallArg, Callee, DefId, DefKind, ExprKind, LocalKind, Target};
use crate::syntax::Span;
use crate::syntax::ast::{self, ArgKind, BinaryOp, UnaryOp};
use crate::ty::{FnSig, ParamSig, Prim, RecordId, Ty};

/// Why a place cannot be written.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum NotWritable {
    Let(String),
    Param(String),
    BoundProp(String),
    ReadOnlyField {
        owner: String,
        field: String,
    },
    /// `prefs = …` for `state prefs from "….toml" { … }`.
    SettingsRecord {
        name: String,
        field: String,
    },
    Local(String),
    /// An `rw` field reached through neither its service, an item of a
    /// service's keyed list, nor `state`: there is nothing to write to
    /// (`let p = prefs` in a handler, then `p.compact = true`).
    Unrooted(String),
    Other,
}

/// `a.b.c` for messages, if `e` is a plain path.
pub(crate) fn path_text(e: &ast::Expr) -> Option<String> {
    match &e.kind {
        ast::ExprKind::Name(i) => Some(i.name.clone()),
        ast::ExprKind::Field {
            base,
            name,
            optional,
        } => Some(format!(
            "{}{}{}",
            path_text(base)?,
            if *optional { "?." } else { "." },
            name.name
        )),
        ast::ExprKind::Token(k) => Some(format!(
            "${}",
            k.segments
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join(".")
        )),
        ast::ExprKind::Call { callee, .. } => Some(format!("{}(…)", path_text(callee)?)),
        ast::ExprKind::Paren(inner) => path_text(inner),
        _ => None,
    }
}

/// How a place or a key is written, for messages: `a.b`, `"a"`, `3`,
/// `m["a"]`; `None` for anything longer.
pub(crate) fn written(e: &ast::Expr) -> Option<String> {
    match &e.kind {
        ast::ExprKind::String(s) => Some(format!("{:?}", s.value)),
        ast::ExprKind::Number(n) if n.unit.is_none() => Some(n.value.to_string()),
        ast::ExprKind::Bool(b) => Some(b.to_string()),
        ast::ExprKind::Index { base, index } => {
            Some(format!("{}[{}]", written(base)?, written(index)?))
        }
        _ => path_text(e),
    }
}

/// (flex) A literal that takes its type from where it is written: a
/// plain whole number (`int` or `float`), an empty list.
fn takes_type(e: &ast::Expr) -> bool {
    match &e.kind {
        ast::ExprKind::Number(n) => n.unit.is_none() && !n.fraction,
        ast::ExprKind::Array(items) => items.is_empty(),
        ast::ExprKind::Paren(inner) => takes_type(inner),
        ast::ExprKind::Unary {
            op: UnaryOp::Neg,
            expr,
        } => takes_type(expr),
        _ => false,
    }
}

fn quoted(e: &ast::Expr) -> String {
    path_text(e).map_or_else(|| "this value".to_string(), |p| format!("`{p}`"))
}

impl<'a> Checker<'a> {
    /// Checks `e` and returns it typed. `expected` guides enum variants,
    /// lambda parameters, number literals and empty lists; mismatches are
    /// reported by [`Checker::require`]. Where it is a `float`, a percentage
    /// is its fraction ([`Checker::fitted`]).
    pub fn expr(&mut self, e: &'a ast::Expr, expected: Option<&Ty>) -> hir::Expr {
        let h = self.unfitted(e, expected);
        match expected {
            Some(t) => self.fitted(h, t),
            None => h,
        }
    }

    /// [`Checker::expr`], a percentage still one: an operand's, whose other
    /// side says how it is read ([`fractions`]), and a place `<->` binds.
    pub(super) fn unfitted(&mut self, e: &'a ast::Expr, expected: Option<&Ty>) -> hir::Expr {
        // A thin dispatcher: deep expressions recurse through here, so each
        // case lives in its own function and this frame stays small.
        let span = e.span;
        // An assignment target's path is its names, fields and indexes;
        // anything else in it (a call, an operand) is read.
        let place = self.ctx.place;
        if place
            && !matches!(
                e.kind,
                ast::ExprKind::Field { .. } | ast::ExprKind::Index { .. } | ast::ExprKind::Paren(_)
            )
        {
            self.ctx.place = false;
        }
        // The parser bounds trees at 256 levels; grow the stack anyway, so
        // a deeper tree costs heap rather than aborting the process.
        let h = super::grow(|| self.expr_kind(e, expected, span));
        self.ctx.place = place;
        h
    }

    fn expr_kind(&mut self, e: &'a ast::Expr, expected: Option<&Ty>, span: Span) -> hir::Expr {
        match &e.kind {
            ast::ExprKind::Number(n) => self.number(n, expected, span),
            ast::ExprKind::String(s) => hir::Expr {
                kind: ExprKind::Text(s.value.clone()),
                ty: Ty::TEXT,
                span,
            },
            ast::ExprKind::Color(c) => self.color(c, span),
            ast::ExprKind::Bool(b) => hir::Expr {
                kind: ExprKind::Bool(*b),
                ty: Ty::BOOL,
                span,
            },
            ast::ExprKind::Null => hir::Expr {
                kind: ExprKind::Null,
                ty: Ty::Null,
                span,
            },
            ast::ExprKind::Name(id) => self.name_expr(id, expected),
            ast::ExprKind::Token(key) => self.token_expr(key),
            ast::ExprKind::Array(items) => self.array(items, expected, span),
            ast::ExprKind::Dict(entries) => self.dict(entries, expected, span),
            ast::ExprKind::Paren(inner) => {
                let mut h = self.unfitted(inner, expected);
                let within = std::mem::replace(&mut h.span, span);
                if matches!(h.kind, ExprKind::Number { .. }) {
                    self.decimal(&h, Some(within));
                }
                h
            }
            ast::ExprKind::Unary { op, expr } => self.unary(*op, expr, expected, span),
            ast::ExprKind::Binary { op, lhs, rhs } => self.binary(*op, lhs, rhs, expected, span),
            ast::ExprKind::Ternary { cond, then, else_ } => {
                self.ternary(cond, then, else_, expected, span)
            }
            ast::ExprKind::Field {
                base,
                name,
                optional,
            } => self.field_expr(base, name, *optional, span),
            ast::ExprKind::Call { callee, args } => self.call_expr(callee, args, span),
            ast::ExprKind::Index { base, index } => self.index(base, index, span),
            ast::ExprKind::Lambda { params, body } => self.lambda(params, body, expected, span),
            ast::ExprKind::Match(m) => self.match_expr(m, expected, span),
            ast::ExprKind::Commas(items) => self.loose_parts(items, true, span),
            ast::ExprKind::Spaced(items) => self.loose_parts(items, false, span),
            ast::ExprKind::Error => hir::Expr::error(span),
        }
    }

    #[inline(never)]
    fn number(&mut self, n: &ast::Number, expected: Option<&Ty>, span: Span) -> hir::Expr {
        let ty = match n.unit {
            Some(ast::Unit::Px | ast::Unit::Ch) => Ty::LENGTH,
            Some(ast::Unit::Percent) => Ty::PERCENT,
            Some(ast::Unit::Deg) => Ty::ANGLE,
            Some(ast::Unit::S | ast::Unit::Ms | ast::Unit::Min | ast::Unit::H) => Ty::DURATION,
            None if !n.fraction && expected.is_some_and(accepts_int) => Ty::INT,
            None => Ty::FLOAT,
        };
        let h = hir::Expr {
            kind: ExprKind::Number {
                value: n.value,
                unit: n.unit,
            },
            ty,
            span,
        };
        if n.fraction && n.unit.is_none() && matches!(n.value, 0.0 | 1.0) {
            self.decimal(&h, None);
        }
        h
    }

    #[inline(never)]
    fn color(&mut self, c: &ast::Color, span: Span) -> hir::Expr {
        if !self.ctx.prop && self.ctx.let_value {
            self.let_colours.push(span);
        }
        if self.ctx.prop {
            self.warning(
                "check::raw_color",
                "raw colour in a prop",
                span,
                "this colour ignores the theme",
            )
            .help = Some(
                "use a token such as `$accent` or `$fg.muted`, so theme swaps reach it".into(),
            );
        }
        hir::Expr {
            kind: ExprKind::Color(c.rgba),
            ty: Ty::COLOR,
            span,
        }
    }

    #[inline(never)]
    fn ternary(
        &mut self,
        cond: &'a ast::Expr,
        then: &'a ast::Expr,
        else_: &'a ast::Expr,
        expected: Option<&Ty>,
        span: Span,
    ) -> hir::Expr {
        let c = self.expect(cond, &Ty::BOOL, "the condition");
        let mut t = self.expr(then, expected);
        // An empty `[]` branch gives no hint; it takes the other's type.
        let hint = expected
            .cloned()
            .or_else(|| hint(&t.ty, else_).filter(|_| !is_untyped_empty(&t)));
        let mut f = self.expr(else_, hint.as_ref());
        fill_empty_branch(&mut t, &f);
        fill_empty_branch(&mut f, &t);
        let ty = self.join_branches(&t, &f, "`?:`");
        self.mixed(expected, &ty, &[(&t.ty, t.span), (&f.ty, f.span)]);
        hir::Expr {
            kind: ExprKind::Ternary {
                cond: Box::new(c),
                then: Box::new(t),
                else_: Box::new(f),
            },
            ty,
            span,
        }
    }

    #[inline(never)]
    fn index(&mut self, base: &'a ast::Expr, index: &'a ast::Expr, span: Span) -> hir::Expr {
        let b = self.expr(base, None);
        // The key is read, even in an assignment's target.
        let place = std::mem::replace(&mut self.ctx.place, false);
        let i = match b.ty.non_null() {
            Ty::Dict(k, _) => {
                let k = (**k).clone();
                self.expect(index, &k, "a key")
            }
            Ty::List(elem, _) if elem.is_error() => {
                let i = self.expr(index, Some(&Ty::INT));
                if !self.untyped_list_keyed(&b, base, &i) {
                    self.require(&i, &Ty::INT, "an index");
                }
                i
            }
            _ => self.expect(index, &Ty::INT, "an index"),
        };
        self.ctx.place = place;
        let ty = match b.ty.clone() {
            Ty::Error | Ty::Any => Ty::Error,
            Ty::Optional(_) => {
                self.nullable_use(&b, base, "index");
                Ty::Error
            }
            // `m[k]` reads null for a key it does not hold; written, it is
            // the entry itself (`m[k] = v`, `m[k].f = x`).
            Ty::Dict(_, v) if place => *v,
            Ty::Dict(_, v) => v.optional(),
            t => match t.list_elem() {
                Some((elem, _)) => elem.clone(),
                None => {
                    let shown = self.show(&t);
                    self.error(
                        "check::type_mismatch",
                        format!("only lists and dictionaries can be indexed, not `{shown}`"),
                        base.span,
                        format!("this is `{shown}`"),
                    );
                    Ty::Error
                }
            },
        };
        hir::Expr {
            kind: ExprKind::Index {
                base: Box::new(b),
                index: Box::new(i),
            },
            ty,
            span,
        }
    }

    /// Commas or spaces outside a prop value (already reported by whoever
    /// placed them): checked for names only.
    #[inline(never)]
    fn loose_parts(&mut self, items: &'a [ast::Expr], commas: bool, span: Span) -> hir::Expr {
        let parts = items.iter().map(|i| self.expr(i, None)).collect();
        hir::Expr {
            kind: if commas {
                ExprKind::Commas(parts)
            } else {
                ExprKind::Spaced(parts)
            },
            ty: Ty::Error,
            span,
        }
    }

    /// Checks `e` against `ty`, reporting a mismatch.
    pub fn expect(&mut self, e: &'a ast::Expr, ty: &Ty, what: &str) -> hir::Expr {
        let h = self.expr(e, Some(ty));
        self.require(&h, ty, what);
        h
    }

    /// Reports `h` not fitting `ty`; true if it fits.
    pub fn require(&mut self, h: &hir::Expr, ty: &Ty, what: &str) -> bool {
        // `any` takes anything but a loading value (`join(",", hits)`):
        // the loading state would be forgotten.
        let async_to_any = matches!(h.ty, Ty::Async(_)) && matches!(ty.non_null(), Ty::Any);
        if self.types.assignable(&h.ty, ty) && !async_to_any {
            return true;
        }
        // A whole-number literal is an `int` wherever one fits (decision
        // "whole numbers are ints"), so a mismatch names it that way too.
        let whole_literal = h.ty == Ty::FLOAT
            && matches!(
                h.kind,
                ExprKind::Number { value, unit: None } if value.fract() == 0.0
            );
        let found = if whole_literal {
            "int".to_string()
        } else {
            self.show(&h.ty)
        };
        let want = self.show(ty);
        match &h.ty {
            Ty::Optional(inner) if self.types.assignable(inner, ty) => {
                self.error(
                    "check::nullable",
                    format!("{what} expects `{want}`, but this may be null"),
                    h.span,
                    format!("this is `{found}`"),
                )
                .help = Some("give a fallback: `… ?? default`".into());
            }
            Ty::Async(inner) if async_to_any || self.types.assignable(inner, ty) => {
                let message = if async_to_any {
                    format!("{what} cannot take a value that may still be loading")
                } else {
                    format!("{what} expects `{want}`, but this may still be loading")
                };
                self.error(
                    "check::async",
                    message,
                    h.span,
                    format!("this is `{found}`"),
                )
                .help = Some("give a value for while it loads or fails: `… ?? fallback`".into());
            }
            Ty::Prim(p) if p.is_scalar() && matches!(ty, Ty::Prim(Prim::Duration)) => {
                self.error(
                    "check::type_mismatch",
                    format!("{what} expects a duration, which needs a unit"),
                    h.span,
                    "a plain number",
                )
                .help = Some("write `6s` or `200ms`".into());
            }
            _ => {
                let help = (accepts_int(ty) && h.ty == Ty::FLOAT).then(|| self.int_help(h));
                self.error(
                    "check::type_mismatch",
                    format!("{what} expects `{want}`, found `{found}`"),
                    h.span,
                    format!("this is `{found}`"),
                )
                .help = help;
            }
        }
        false
    }

    /// Help for a `float` where an `int` is expected.
    pub(super) fn int_help(&self, h: &hir::Expr) -> String {
        if let ExprKind::Def(d) = h.kind {
            let def = &self.defs[d.0 as usize];
            let kw = match def.kind {
                DefKind::State => Some("state"),
                DefKind::Let => Some("let"),
                _ => None,
            };
            if let Some(kw) = kw {
                let n = &def.name;
                return if self.float_pins.contains(&(def.file, def.span)) {
                    format!(
                        "a fraction is written to `{n}`, so it is a `float`; round it here: `{n}.round()`"
                    )
                } else {
                    format!("declare it `{kw} {n}: int = …`, or round it here: `{n}.round()`")
                };
            }
        }
        "round it: `(…).round()`, `.floor()` or `.ceil()`".into()
    }

    fn join_branches(&mut self, a: &hir::Expr, b: &hir::Expr, what: &str) -> Ty {
        match self.types.join(&a.ty, &b.ty) {
            Some(t) => t,
            None => {
                let (sa, sb) = (self.show(&a.ty), self.show(&b.ty));
                let file = self.file();
                self.error(
                    "check::type_mismatch",
                    format!("the branches of {what} differ: `{sa}` and `{sb}`"),
                    b.span,
                    format!("this is `{sb}`"),
                )
                .add_secondary(file, a.span, format!("this is `{sa}`"));
                Ty::Error
            }
        }
    }

    // -----------------------------------------------------------------------
    // Names

    /// The variant `name` of the enum `expected` asks for, if any.
    fn expected_variant(
        &self,
        name: &str,
        expected: Option<&Ty>,
    ) -> Option<(crate::ty::EnumId, u32)> {
        let mut found = None;
        let mut visit = |t: &Ty| {
            if let Ty::Enum(e) = t
                && found.is_none()
                && let Some(v) = self.types.enum_(*e).variant(name)
            {
                found = Some((*e, v));
            }
        };
        match expected {
            Some(Ty::Union(ts)) => ts.iter().for_each(|t| visit(t.non_null())),
            Some(t) => visit(t.non_null()),
            None => {}
        }
        found
    }

    /// The user enums that have variant `name`.
    fn user_variants(&self, name: &str) -> Vec<(crate::ty::EnumId, u32)> {
        self.types
            .enums
            .iter()
            .enumerate()
            .skip(self.schema.types.enums.len())
            .filter(|(_, e)| matches!(e.origin, crate::ty::Origin::User(..)))
            .filter_map(|(i, e)| e.variant(name).map(|v| (crate::ty::EnumId(i as u32), v)))
            .collect()
    }

    /// The only user enum that has variant `name` (`state kind = volume`).
    /// Builtin enums' variants need a position that expects them.
    fn unique_variant(&self, name: &str) -> Result<Option<(crate::ty::EnumId, u32)>, Vec<String>> {
        let pool = self.user_variants(name);
        match pool.as_slice() {
            [] => Ok(None),
            [one] => Ok(Some(*one)),
            many => Err(many
                .iter()
                .map(|(e, _)| self.types.enum_(*e).name.clone())
                .collect()),
        }
    }

    /// Global `d`, named `name`, read as a value at `span`.
    fn global_value(&mut self, d: DefId, name: &str, span: Span) -> hir::Expr {
        let def = &self.defs[d.0 as usize];
        let what = match def.kind {
            DefKind::Component => Some("a component: use it as an element (`Name arg { … }`)"),
            DefKind::Surface(_) => Some("a surface, not a value"),
            DefKind::Type(_) => Some("a type: build one with `Name(field: value, …)`"),
            _ => None,
        };
        if let Some(what) = what {
            self.error(
                "check::not_a_value",
                format!("`{name}` is {what}"),
                span,
                "not a value",
            );
            return hir::Expr::error(span);
        }
        self.binding_expr(Binding::Def(d), span)
    }

    /// Whether a declaration of the config claims `name` at a position
    /// that accepts `want`, hiding a builtin of that name: a name
    /// declared once always does, as before; a name declared in several
    /// files only through a declaration of an accepted kind.
    pub(super) fn claims(&self, name: &str, want: Want) -> bool {
        !matches!(self.global_in(self.module, name, want), Global::Missing)
    }

    /// (M6) `tray.Name` in an expression where file `tray` declares a
    /// component, type, enum or `fn` called `Name` (and no `state` or
    /// `let` of it), no local or file-level name `tray` is in scope, and
    /// no service, value or enum called `tray` has a member `Name`, which
    /// keeps the meaning it had (spec.md 4.2, 14).
    fn qualifies(&self, file: &str, name: &str) -> bool {
        self.file_for_name(file).is_some_and(|m| {
            !self.file_scopes[m].contains_key(name)
                && self.module_globals[m]
                    .get(name)
                    .is_some_and(|d| super::names::shareable(&self.defs[d.0 as usize].kind))
        }) && !self.member_of_other(file, name)
    }

    pub fn name_expr(&mut self, id: &ast::Ident, expected: Option<&Ty>) -> hir::Expr {
        let span = id.span;
        let name = id.name.as_str();
        // Read before anything else is checked (a pending declaration
        // forced below has names of its own).
        let field_base = std::mem::take(&mut self.field_base);
        let mk = |kind, ty| hir::Expr { kind, ty, span };
        let variant = self.expected_variant(name, expected);
        let value = self.lookup_scope(name).or_else(|| {
            self.file_scopes[self.module]
                .get(name)
                .map(|&d| Binding::Def(d))
        });
        if let (Some((e, _)), Some(b)) = (variant, value) {
            // `state top = 5` and `edge: top`: never pick one silently.
            let (file, decl) = match b {
                Binding::Local(l) => (
                    self.locals[l.0 as usize].file,
                    self.locals[l.0 as usize].span,
                ),
                Binding::Def(d) => (self.defs[d.0 as usize].file, self.defs[d.0 as usize].span),
            };
            let en = self.types.enum_(e).name.clone();
            self.error(
                "check::ambiguous",
                format!("`{name}` is both a name in scope and a variant of `{en}`"),
                span,
                "which one?",
            )
            .add_secondary(file, decl, format!("the name `{name}`"))
            .help = Some(format!(
                "write `{en}.{name}` for the variant, or rename the `{name}` declared here"
            ));
            return hir::Expr::error(span);
        }
        if let Some(b) = self.lookup_scope(name) {
            return self.binding_expr(b, span);
        }
        if let Some((e, v)) = variant {
            self.add_ref(span, Target::Variant(e, v));
            return mk(ExprKind::Variant(e, v), Ty::Enum(e));
        }
        if NODE_BOOLS.contains(&name) || name == "self" {
            if let Some(&d) = self.file_scopes[self.module].get(name) {
                self.node_bool_hides(name, d, span);
            }
            return self.node_expr(name, span);
        }
        if let Some(&d) = self.file_scopes[self.module].get(name) {
            return self.binding_expr(Binding::Def(d), span);
        }
        match self.global(name, span, Want::Value) {
            Global::One(d) => return self.global_value(d, name, span),
            Global::Ambiguous(_) => return hir::Expr::error(span),
            Global::Missing => {}
        }
        // A builtin is read before the fallback below, so where nothing
        // expects an enum a bare name a config's variant shares reads the
        // builtin, as it always has (spec.md 14); say so, since the
        // author meant the variant. `network.ssid` is the service's
        // field: a variant has none.
        if !field_base && expected.is_none_or(|t| t.is_lenient()) {
            self.variant_hidden_by_builtin(name, span);
        }
        if let Some(&rec) = self.schema.services.get(name) {
            self.add_ref(span, Target::Service(name.to_string()));
            return mk(ExprKind::Service(name.to_string()), Ty::Record(rec));
        }
        if let Some(t) = self.schema.values.get(name) {
            self.add_ref(span, Target::Builtin(name.to_string()));
            return mk(ExprKind::Value(name.to_string()), t.clone());
        }
        // `options: Edge`: a schema enum itself, as a config enum's name
        // reads (`options: Look`). A config declaration of the name was
        // found above and wins.
        if let Some(e) = self.schema.types.find_enum(name) {
            return mk(ExprKind::EnumType(e), Ty::EnumType(e));
        }
        let fallback = if expected.is_none_or(|t| t.is_lenient()) {
            self.unique_variant(name)
        } else {
            Ok(None)
        };
        match fallback {
            Ok(Some((e, v))) => {
                self.add_ref(span, Target::Variant(e, v));
                return mk(ExprKind::Variant(e, v), Ty::Enum(e));
            }
            Ok(None) => {}
            Err(enums) => {
                self.error(
                    "check::ambiguous",
                    format!("`{name}` is a variant of several enums"),
                    span,
                    "which one?",
                )
                .help = Some(format!(
                    "write the enum: {}",
                    enums
                        .iter()
                        .map(|e| format!("`{e}.{name}`"))
                        .collect::<Vec<_>>()
                        .join(" or ")
                ));
                return hir::Expr::error(span);
            }
        }
        if let Some(&m) = self.file_index.get(name) {
            let file = self.modules[m].file;
            self.add_ref(span, Target::File(file));
            self.error(
                "check::not_a_value",
                format!("`{name}` is a file"),
                span,
                "not a value",
            )
            .help = Some(format!("read what it exports: `{name}.something`"));
            return hir::Expr::error(span);
        }
        // (M6) A component's `screen` is found last, where the name would
        // otherwise be unknown, so it never changes what a name that
        // loads today means (spec.md 5.2 and 14).
        if let Some(b) = self.implicit_screen(name) {
            return self.binding_expr(b, span);
        }
        self.unknown_name(id, expected, field_base);
        hir::Expr::error(span)
    }

    /// (builtin-shadow) A `check::shadows_builtin` warning where a bare
    /// `name` reads the builtin service or value `name` although a config
    /// enum declares a variant `name` (`state module = network` beside
    /// `enum Module { network, battery }`), naming the enum: the builtin
    /// keeps the reading it has had (spec.md 4.2 and 14), and the
    /// silent choice is what the warning makes loud.
    fn variant_hidden_by_builtin(&mut self, name: &str, span: Span) {
        let what = if self.schema.services.contains_key(name) {
            "service"
        } else if self.schema.values.contains_key(name) {
            "value"
        } else {
            return;
        };
        let enums: Vec<_> = self
            .user_variants(name)
            .into_iter()
            .map(|(e, _)| {
                let def = self.types.enum_(e);
                (def.name.clone(), def.origin.clone())
            })
            .collect();
        let Some((first, _)) = enums.first() else {
            return;
        };
        let written = enums
            .iter()
            .map(|(e, _)| format!("`{e}.{name}`"))
            .collect::<Vec<_>>()
            .join(" or ");
        let d = self.warning(
            "check::shadows_builtin",
            format!(
                "`{name}` here reads the builtin {what} `{name}`, not the variant `{first}.{name}`"
            ),
            span,
            format!("the builtin {what}"),
        );
        for (e, origin) in &enums {
            if let crate::ty::Origin::User(file, decl) = origin {
                d.add_secondary(*file, *decl, format!("`{e}` has a variant `{name}`"));
            }
        }
        d.help = Some(format!(
            "write {written} for the variant: a bare `{name}` reads the builtin {what} wherever no enum is expected"
        ));
    }

    /// (builtin-name-diagnostics) A `check::shadows_builtin` warning at a
    /// bare node boolean `name` read where the file declares a `state` or
    /// `let` of that name (`d`): the use reads the node's, not the
    /// declaration, which its error (a type mismatch, a write to a
    /// binding) does not say. The declaration has its own warning
    /// (`Checker::hidden_by_node_bool`).
    fn node_bool_hides(&mut self, name: &str, d: DefId, span: Span) {
        let def = &self.defs[d.0 as usize];
        let what = match def.kind {
            DefKind::State | DefKind::Settings => "state",
            DefKind::Let => "let",
            _ => return,
        };
        let (file, decl) = (def.file, def.span);
        let place = if self.nodes.is_empty() {
            "a node boolean (no element is here)"
        } else {
            "the enclosing element's own boolean"
        };
        self.warning(
            "check::shadows_builtin",
            format!("`{name}` here is {place}, not the `{what} {name}`"),
            span,
            "the node boolean",
        )
        .add_secondary(file, decl, format!("the `{what}` it does not read"))
        .help = Some(format!(
            "rename the `{what} {name}` and read it by its new name"
        ));
    }

    fn unknown_name(&mut self, id: &ast::Ident, expected: Option<&Ty>, field_base: bool) {
        // A name an element brings into scope (`screen` in a bar), used
        // outside it: say where it lives before offering anything else.
        if let Some(help) = self.element_scope_help(&id.name) {
            self.error(
                "check::unknown_name",
                format!("unknown name `{}`", id.name),
                id.span,
                "not in scope here",
            )
            .help = Some(help);
            return;
        }
        let variant_help = self.builtin_variant_help(&id.name, expected);
        let label = match expected {
            Some(t @ Ty::Enum(_)) => format!("not a name, nor a variant of `{}`", self.show(t)),
            _ if variant_help.is_some() => "no enum expected here".to_string(),
            _ => "not found".to_string(),
        };
        let hint = if variant_help.is_none() && self.may_suggest() {
            self.name_suggestion(&id.name, expected, field_base)
        } else {
            None
        };
        let d = self.error(
            "check::unknown_name",
            format!("unknown name `{}`", id.name),
            id.span,
            label,
        );
        d.help = variant_help;
        match hint {
            Some(NameHint::Fix(fix)) => {
                d.suggest(id.span, fix);
            }
            Some(NameHint::Help(help)) => d.help = Some(help),
            None => {}
        }
    }

    /// `screen` outside a `bar`: the elements whose blocks bring `name`
    /// into scope.
    fn element_scope_help(&self, name: &str) -> Option<String> {
        // (gallery) A `let` of a call's block, read by the call itself.
        if let Some((call, names)) = &self.call_block
            && names.iter().any(|n| n == name)
        {
            return Some(format!(
                "the `{name}` in this block is `{call}`'s content, declared where its `slot` is; a parameter or handler of the call can't read it: declare `{name}` before `{call}`"
            ));
        }
        // (flex) Inside a panel or OSD on the focused monitor.
        if name == "screen"
            && let Some(k) = self
                .nodes
                .first()
                .map(|n| n.kind.as_str())
                .filter(|k| matches!(*k, "panel" | "osd"))
        {
            return Some(format!(
                "a `{k}` on the focused monitor is one surface the compositor places: give it `screens: all` (or monitor names) to have one a monitor, with `screen` in scope"
            ));
        }
        // (window) A window is one surface wherever the monitors are.
        if name == "screen" && self.nodes.first().is_some_and(|n| n.kind == "window") {
            return Some(
                "a `window` is one surface the compositor puts on a monitor: `screen` is not in scope in it"
                    .into(),
            );
        }
        let (kinds, per_screen): (Vec<&String>, Vec<&String>) = self
            .schema
            .elements
            .iter()
            .filter(|(_, e)| e.scope.iter().any(|(n, _)| n == name))
            .map(|(k, _)| k)
            .partition(|k| name != "screen" || !matches!(k.as_str(), "panel" | "osd"));
        let kinds: Vec<String> = kinds.iter().map(|k| format!("`{k}`")).collect();
        if kinds.is_empty() {
            return None;
        }
        if !per_screen.is_empty() {
            let per_screen: Vec<String> = per_screen.iter().map(|k| format!("`{k}`")).collect();
            return Some(format!(
                "`{name}` is in scope only inside {}, and inside {} when its `screens:` picks monitors: use it in that element's block",
                join_or(&kinds),
                join_or(&per_screen)
            ));
        }
        Some(format!(
            "`{name}` is in scope only inside {}: use it in that element's block",
            join_or(&kinds)
        ))
    }

    /// A bare builtin variant where nothing expects its enum (`Side
    /// center` for an inferred parameter, `let a = center`): the enum
    /// must be written, or the position typed.
    fn builtin_variant_help(&self, name: &str, expected: Option<&Ty>) -> Option<String> {
        if expected.is_some_and(|t| !t.is_lenient()) {
            return None;
        }
        let enums: Vec<&str> = self.types.enums[..self.schema.types.enums.len()]
            .iter()
            .filter(|e| e.variant(name).is_some())
            .map(|e| e.name.as_str())
            .collect();
        let first = *enums.first()?;
        let written = enums
            .iter()
            .map(|e| format!("`{e}.{name}`"))
            .collect::<Vec<_>>()
            .join(" or ");
        Some(match &self.infer_arg {
            Some(param) => format!(
                "`{name}` is a builtin variant, and the parameter it fills has no type to resolve it by: write {written}, or give the parameter a type (`{param}: {first}`)"
            ),
            None => format!(
                "`{name}` is a builtin variant, and nothing here expects its enum: write {written}"
            ),
        })
    }

    /// The name an unknown name was meant to be: the variants of the enum the
    /// position expects come first (`edge: tp` → `top`), then every name
    /// in scope and the literal keywords that fit there (`dark: bool? =
    /// ture` → `true`), then other files' exports (`dnd` → `toasts.dnd`).
    fn name_suggestion(
        &self,
        word: &str,
        expected: Option<&Ty>,
        field_base: bool,
    ) -> Option<NameHint> {
        let mut variants: Vec<&str> = Vec::new();
        let mut add = |t: &Ty| {
            if let Ty::Enum(e) = t.non_null() {
                variants.extend(self.types.enum_(*e).variants.iter().map(String::as_str));
            }
        };
        match expected {
            Some(Ty::Union(ts)) => ts.iter().for_each(&mut add),
            Some(t) => add(t),
            None => {}
        }
        // `play shak`: the keyframes in the config.
        if expected.is_some_and(|t| *t == Ty::opaque("Keyframes")) {
            variants.extend(
                self.globals
                    .iter()
                    .filter(|(_, d)| self.defs[d.0 as usize].kind == DefKind::Keyframes)
                    .map(|(n, _)| n.as_str()),
            );
        }
        if let Some(v) = suggest(word, variants) {
            return Some(NameHint::Fix(v.to_string()));
        }
        // Another file's private declaration of exactly this name: a help,
        // not a fix, since the edit is `export` in the other file.
        if !field_base && let Some(help) = self.private_elsewhere(word) {
            return Some(NameHint::Help(help));
        }
        let mut names = self.value_candidates(field_base);
        if !field_base {
            let keywords = literal_keywords(expected).iter();
            names.extend(keywords.filter(|k| misspells_keyword(word, k)));
        }
        if let Some(v) = suggest(word, names) {
            return Some(NameHint::Fix(v.to_string()));
        }
        if field_base {
            return None;
        }
        self.export_suggestion(word).map(NameHint::Fix)
    }

    /// `priv` read bare while another file declares it without `export`.
    fn private_elsewhere(&self, word: &str) -> Option<String> {
        let (m, d) = self
            .file_scopes
            .iter()
            .enumerate()
            .filter(|(m, _)| *m != self.module)
            .find_map(|(m, scope)| scope.get(word).map(|d| (m, *d)))?;
        if self.defs[d.0 as usize].exported {
            return None;
        }
        let file = self.modules[m].name;
        Some(format!(
            "`{file}.{word}` exists but is private to {file}.strand; add `export` to reach it as `{file}.{word}`: `{}`",
            self.export_form(d)
        ))
    }

    pub fn binding_expr(&mut self, b: Binding, span: Span) -> hir::Expr {
        match b {
            Binding::Local(l) => {
                self.add_ref(span, Target::Local(l));
                let local = &self.locals[l.0 as usize];
                if self.untyped.contains(&l) && self.reported.insert((local.file, local.span)) {
                    let (name, lspan, lfile) = (local.name.clone(), local.span, local.file);
                    self.error(
                        "check::needs_type",
                        format!("parameter `{name}` needs a type"),
                        span,
                        "its type is needed here",
                    )
                    .add_secondary(lfile, lspan, "declared without a type")
                    .help = Some(format!(
                        "nothing passes it a value, so its type cannot come from a caller; write the type it takes, such as `{name}: Notification` or `{name}: float`"
                    ));
                }
                let local = &self.locals[l.0 as usize];
                let kind = match local.kind {
                    LocalKind::NodeId(n) => ExprKind::Node(n),
                    _ => ExprKind::Local(l),
                };
                hir::Expr {
                    kind,
                    ty: local.ty.clone(),
                    span,
                }
            }
            Binding::Def(d) => {
                self.add_ref(span, Target::Def(d));
                let ty = match self.defs[d.0 as usize].kind {
                    DefKind::Tokens => Ty::opaque("TokenSet"),
                    DefKind::Keyframes => Ty::opaque("Keyframes"),
                    _ => self.def_ty(d, span),
                };
                hir::Expr {
                    kind: ExprKind::Def(d),
                    ty,
                    span,
                }
            }
        }
    }

    fn node_record(&self) -> Ty {
        self.types
            .find_schema_record("Node")
            .map_or(Ty::Error, Ty::Record)
    }

    fn node_expr(&mut self, name: &str, span: Span) -> hir::Expr {
        let Some(node) = self.nodes.last() else {
            self.error(
                "check::no_node",
                format!("`{name}` belongs to an element, and there is none here"),
                span,
                "not inside an element",
            )
            .help = Some(format!(
                "use `{name}` inside the element it describes, or give that element an `id:` and read `id.{}`",
                if name == "self" { "width" } else { name }
            ));
            return hir::Expr::error(span);
        };
        let base = hir::Expr {
            kind: ExprKind::Node(node.idx),
            ty: self.node_record(),
            span,
        };
        if name == "self" {
            return base;
        }
        if let Ty::Record(r) = base.ty {
            self.add_ref(span, Target::Field(r, name.to_string()));
        }
        hir::Expr {
            kind: ExprKind::Field {
                base: Box::new(base),
                name: name.to_string(),
                optional: false,
            },
            ty: Ty::BOOL,
            span,
        }
    }

    // -----------------------------------------------------------------------
    // Fields

    fn field_expr(
        &mut self,
        base: &'a ast::Expr,
        name: &ast::Ident,
        optional: bool,
        span: Span,
    ) -> hir::Expr {
        // (M6) `tray.Kind.dark`: a variant of the enum file `tray`
        // declares.
        if let ast::ExprKind::Field {
            base: inner,
            name: en,
            optional: false,
        } = &base.kind
            && let ast::ExprKind::Name(f) = &inner.kind
            && self.qualifies(&f.name, &en.name)
            && let super::names::Qualified::Found(d) = self.qualified(f, en)
            && let DefKind::Enum(e) = self.defs[d.0 as usize].kind
        {
            return self.variant_of(e, name, span);
        }
        // `self.width`, `hover`: node names, read before any file (a
        // `self.strand` changes nothing).
        if let ast::ExprKind::Name(b) = &base.kind
            && b.name != "self"
            && !super::NODE_BOOLS.contains(&b.name.as_str())
            && self.lookup_scope(&b.name).is_none()
            && !self.file_scopes[self.module].contains_key(&b.name)
        {
            // (M6) `tray.Kind`, `tray.fmt`: what file `tray` declares.
            if self.qualifies(&b.name, &name.name) {
                return match self.qualified(b, name) {
                    super::names::Qualified::Found(d) => {
                        self.global_value(d, &format!("{}.{}", b.name, name.name), span)
                    }
                    _ => hir::Expr::error(span),
                };
            }
            // `Look.dark`.
            match self.global(&b.name, b.span, Want::Enum) {
                Global::One(d) => {
                    if let DefKind::Enum(e) = self.defs[d.0 as usize].kind {
                        self.add_ref(b.span, Target::Def(d));
                        return self.variant_of(e, name, span);
                    }
                }
                Global::Ambiguous(_) => return hir::Expr::error(span),
                Global::Missing => {}
            }
            if let Some(e) = self.schema.types.find_enum(&b.name)
                && !self.claims(&b.name, Want::Enum)
            {
                return self.variant_of(e, name, span);
            }
            // `theme.look`: another file's export.
            if !self.globals.contains_key(&b.name)
                && !self.schema.services.contains_key(&b.name)
                && !self.schema.values.contains_key(&b.name)
                && let Some(&m) = self.file_index.get(&b.name)
            {
                return self.export_expr(m, b, name, span);
            }
            // `battery.x` where `battery.strand` exports `x`: the file is
            // named like a builtin, which its declaration already reports
            // (`check::redeclared`); the service has no such member, so
            // the read stays quiet rather than adding a second error.
            if let Some(&m) = self.file_index.get(&b.name)
                && m != self.module
                && self.file_scopes[m]
                    .get(&name.name)
                    .is_some_and(|d| self.defs[d.0 as usize].exported)
                && !self.builtin_has_member(&b.name, &name.name)
            {
                return hir::Expr::error(span);
            }
        }
        // (lockmon) `rec.running`: an action's run.
        if let Some(hb) = self.action_run(base) {
            if let ExprKind::Def(d) = hb.kind {
                // (proc-run) `backup.percent_done`: its block's field, read
                // from the service serving the block (decisions.md
                // proc-interface).
                if let Some(&rid) = self.action_blocks.get(&d)
                    && self.types.record(rid).field(&name.name).is_some()
                {
                    let svc = hir::Expr {
                        kind: ExprKind::Service(self.defs[d.0 as usize].name.clone()),
                        ty: Ty::Record(rid),
                        span: base.span,
                    };
                    return self.member(svc, base, name, optional, span);
                }
                self.run_output_read(d, name);
            }
            return self.member(hb, base, name, optional, span);
        }
        // Only `name_expr` reads (and clears) it.
        self.field_base = matches!(base.kind, ast::ExprKind::Name(_));
        let hb = self.expr(base, None);
        self.member(hb, base, name, optional, span)
    }

    /// (lockmon) `base` names a declared action (`action rec(…) […]`)
    /// and no local: its run, an `ActionRun` (`rec.running`,
    /// `rec.started`, `rec.stop()`; spec.md 5.7). Only a field read or a
    /// method call reaches here, so the bare name is still no value.
    fn action_run(&mut self, base: &ast::Expr) -> Option<hir::Expr> {
        let ast::ExprKind::Name(b) = &base.kind else {
            return None;
        };
        if self.lookup_scope(&b.name).is_some() {
            return None;
        }
        let d = match self.file_scopes[self.module].get(&b.name) {
            Some(&d) => d,
            None => self.global_named(self.module, &b.name, Want::Value)?,
        };
        if self.defs[d.0 as usize].kind != DefKind::Action {
            return None;
        }
        let r = self.types.find_schema_record("ActionRun")?;
        self.add_ref(b.span, Target::Def(d));
        Some(hir::Expr {
            kind: ExprKind::Def(d),
            ty: Ty::Record(r),
            span: base.span,
        })
    }

    /// (proc-run) `calc.lines` or `calc.code` on an action with a result:
    /// several of its calls run at once, so its run keeps neither.
    fn run_output_read(&mut self, d: DefId, name: &ast::Ident) {
        if !matches!(name.name.as_str(), "lines" | "code") {
            return;
        }
        let Ty::Fn(sig) = &self.defs[d.0 as usize].ty else {
            return;
        };
        if !matches!(sig.ret, Ty::Async(_)) {
            return;
        }
        let action = self.defs[d.0 as usize].name.clone();
        let (what, always) = if name.name == "lines" {
            ("lines", "always `[]`")
        } else {
            ("status", "always null")
        };
        self.warning(
            "check::no_run_output",
            format!(
                "`{action}` has a result, so its run keeps no {what}: several of its calls may \
                 run at once"
            ),
            name.span,
            always,
        )
        .help = Some("drop the `-> T`, or read the call's `.error`".into());
    }

    /// Whether the builtin service or value `base` has a field or method
    /// `member`.
    fn builtin_has_member(&self, base: &str, member: &str) -> bool {
        let rec = match self.schema.services.get(base) {
            Some(r) => Some(*r),
            None => match self.schema.values.get(base).map(Ty::non_null) {
                Some(Ty::Record(r)) => Some(*r),
                Some(_) => None,
                // Not a builtin at all (a global): let the lookup speak.
                None => return true,
            },
        };
        rec.is_some_and(|r| {
            let rec = self.types.record(r);
            rec.field(member).is_some() || rec.method(member).is_some()
        })
    }

    fn variant_of(&mut self, e: crate::ty::EnumId, name: &ast::Ident, span: Span) -> hir::Expr {
        match self.types.enum_(e).variant(&name.name) {
            Some(v) => {
                self.add_ref(name.span, Target::Variant(e, v));
                hir::Expr {
                    kind: ExprKind::Variant(e, v),
                    ty: Ty::Enum(e),
                    span,
                }
            }
            None => {
                let def = self.types.enum_(e);
                let fix = Self::closest(&name.name, &def.variants);
                let en = def.name.clone();
                self.error(
                    "check::unknown_field",
                    format!("`{en}` has no variant `{}`", name.name),
                    name.span,
                    "not a variant",
                )
                .suggest_opt(name.span, fix);
                hir::Expr::error(span)
            }
        }
    }

    fn export_expr(
        &mut self,
        m: usize,
        file: &ast::Ident,
        name: &ast::Ident,
        span: Span,
    ) -> hir::Expr {
        let fid = self.modules[m].file;
        self.add_ref(file.span, Target::File(fid));
        match self.file_scopes[m].get(&name.name).copied() {
            Some(d) if self.defs[d.0 as usize].exported || m == self.module => {
                self.add_ref(name.span, Target::Def(d));
                let ty = self.def_ty(d, name.span);
                hir::Expr {
                    kind: ExprKind::Def(d),
                    ty,
                    span,
                }
            }
            Some(d) => {
                let (df, ds) = (self.defs[d.0 as usize].file, self.defs[d.0 as usize].span);
                self.error(
                    "check::not_exported",
                    format!("`{}` is not exported from `{}`", name.name, file.name),
                    name.span,
                    "private to its file",
                )
                .add_secondary(df, ds, "declared here")
                .help = Some(format!(
                    "add `export` to its declaration: `{}`",
                    self.export_form(d)
                ));
                hir::Expr::error(span)
            }
            None => {
                let candidates: Vec<String> = self.file_scopes[m]
                    .iter()
                    .filter(|(_, d)| self.defs[d.0 as usize].exported)
                    .map(|(n, _)| n.clone())
                    .collect();
                let fix = Self::closest(&name.name, &candidates);
                self.error(
                    "check::unknown_field",
                    format!("`{}` exports no `{}`", file.name, name.name),
                    name.span,
                    "not exported there",
                )
                .suggest_opt(name.span, fix);
                hir::Expr::error(span)
            }
        }
    }

    pub(crate) fn nullable_use(&mut self, h: &hir::Expr, base: &ast::Expr, what: &str) {
        let shown = self.show(&h.ty);
        let help = match (what, path_text(base)) {
            ("field", Some(p)) => {
                format!("use `?.` to read through null: `{p}?.…`, then `?? default`")
            }
            _ => "give a fallback first: `(… ?? default)`".to_string(),
        };
        self.error(
            "check::nullable",
            format!("{} may be null", quoted(base)),
            base.span,
            format!("this is `{shown}`"),
        )
        .help = Some(help);
    }

    fn async_use(&mut self, h: &hir::Expr, base: &ast::Expr) {
        let shown = self.show(&h.ty);
        self.error(
            "check::async",
            format!("{} may still be loading", quoted(base)),
            base.span,
            format!("this is `{shown}`"),
        )
        .help =
            Some("read `.value` (null while loading) or give a fallback: `… ?? fallback`".into());
    }

    /// Checks a `let`'s value (see [`Checker::named_value`]).
    pub(crate) fn let_value(&mut self, value: &'a ast::Expr, expected: Option<&Ty>) -> hir::Expr {
        self.named_value("a `let`", expected, |c| c.expr(value, expected))
    }

    /// Checks the value of a declaration that names a value: a `let`, a
    /// `state`'s initial value, a `fn`'s result or a parameter default. A
    /// raw colour in it that the declaration hands on as a colour (`let c
    /// = #ff0000`, then `bg: c`) bypasses the theme as a prop's would, so
    /// it gets the same lint; one inside `material(seed: …)` does not.
    /// Settings defaults never come here.
    pub(crate) fn named_value(
        &mut self,
        what: &str,
        declared: Option<&Ty>,
        check: impl FnOnce(&mut Self) -> hir::Expr,
    ) -> hir::Expr {
        let mark = self.let_colours.len();
        let saved = self.ctx.let_value;
        self.ctx.let_value = true;
        let h = check(self);
        self.ctx.let_value = saved;
        let found = self.let_colours.split_off(mark.min(self.let_colours.len()));
        let ty = declared.unwrap_or(&h.ty);
        if colour_like(ty) {
            for span in found {
                self.warning(
                    "check::raw_color",
                    format!("raw colour in {what}"),
                    span,
                    "this colour ignores the theme",
                )
                .help = Some(
                    "use a token such as `$accent` or `$fg.muted`, so theme swaps reach it".into(),
                );
            }
        }
        h
    }

    /// `base.name` once `base` is checked.
    fn member(
        &mut self,
        base: hir::Expr,
        base_ast: &ast::Expr,
        name: &ast::Ident,
        optional: bool,
        span: Span,
    ) -> hir::Expr {
        // (proc-run) A D-Bus method's run prints nothing and has no status.
        if matches!(name.name.as_str(), "lines" | "code")
            && let ExprKind::Field {
                base: svc,
                name: act,
                ..
            } = &base.kind
            && self.dbus_action_run(svc, act).is_some()
        {
            self.error(
                "check::unknown_field",
                format!("`{}.{act}` has no `{}`", self.defs_name(svc), name.name),
                name.span,
                "a D-Bus method call prints nothing and ends with no status",
            )
            .help = Some(
                "its run has `running`, `started` and `error`; a command action's run has \
                 `lines` and `code`"
                    .into(),
            );
            return hir::Expr::error(span);
        }
        // (service-ready) Every service's own field, builtin or declared.
        if name.name == crate::schema::READY && self.is_service_expr(&base) {
            return hir::Expr {
                kind: ExprKind::Field {
                    base: Box::new(base),
                    name: name.name.clone(),
                    optional,
                },
                ty: Ty::BOOL,
                span,
            };
        }
        // (dbus-action-run) `bolt.enroll.error`: a `from dbus` service's
        // action read without a call is its run, as a declared command
        // action's name is (spec.md 5.6).
        if let Some(r) = self.dbus_action_run(&base, &name.name) {
            self.add_ref(name.span, Target::Field(r.0, name.name.clone()));
            return hir::Expr {
                kind: ExprKind::Field {
                    base: Box::new(base),
                    name: name.name.clone(),
                    optional,
                },
                ty: Ty::Record(r.1),
                span,
            };
        }
        let (ty, nullable) = match base.ty.clone() {
            Ty::Error | Ty::Any => (Ty::Error, false),
            Ty::Null => {
                self.nullable_use(&base, base_ast, "field");
                (Ty::Error, false)
            }
            Ty::Optional(inner) => {
                if !optional {
                    self.nullable_use(&base, base_ast, "field");
                }
                (self.field_of(&inner, base_ast, name, &base), optional)
            }
            Ty::Async(inner) => match name.name.as_str() {
                "pending" => (Ty::BOOL, false),
                "error" => (Ty::TEXT.optional(), false),
                "value" => ((*inner).clone().optional(), false),
                // `hits.len`: how many the last result had (0 before the
                // first). Element reads (`.first`, `.last`) would forget
                // the loading state, so they need `?? fallback` first.
                "len" if inner.list_elem().is_some() => {
                    (self.field_of(&inner, base_ast, name, &base), false)
                }
                _ => {
                    self.async_use(&base, base_ast);
                    (Ty::Error, false)
                }
            },
            t => (self.field_of(&t, base_ast, name, &base), false),
        };
        let ty = if nullable { ty.optional() } else { ty };
        hir::Expr {
            kind: ExprKind::Field {
                base: Box::new(base),
                name: name.name.clone(),
                optional,
            },
            ty,
            span,
        }
    }

    /// (dbus-action-run) `base` is a config's own service (`service bolt
    /// from dbus …`) and `member` one of its actions, not a field: the
    /// service's record and the `ActionRun` record the read gives.
    pub(crate) fn dbus_action_run(
        &self,
        base: &hir::Expr,
        member: &str,
    ) -> Option<(crate::ty::RecordId, crate::ty::RecordId)> {
        let ExprKind::Def(d) = &base.kind else {
            return None;
        };
        let DefKind::Service(r) = self.defs[d.0 as usize].kind else {
            return None;
        };
        let rec = self.types.record(r);
        if rec.field(member).is_some() || rec.method(member).is_none() {
            return None;
        }
        Some((r, self.types.find_schema_record("ActionRun")?))
    }

    /// The name of the declaration `e` reads (`bolt`), for messages.
    fn defs_name(&self, e: &hir::Expr) -> String {
        match &e.kind {
            ExprKind::Def(d) => self.defs[d.0 as usize].name.clone(),
            _ => String::new(),
        }
    }

    /// A service itself: a builtin one (`battery`) or the config's own
    /// (`service ppd from dbus …`).
    pub(crate) fn is_service_expr(&self, e: &hir::Expr) -> bool {
        match &e.kind {
            ExprKind::Service(_) => true,
            ExprKind::Def(d) => matches!(self.defs[d.0 as usize].kind, DefKind::Service(_)),
            _ => false,
        }
    }

    /// The type of field `name` of a value of type `t`.
    fn field_of(
        &mut self,
        t: &Ty,
        base_ast: &ast::Expr,
        name: &ast::Ident,
        base: &hir::Expr,
    ) -> Ty {
        let n = name.name.as_str();
        match t {
            Ty::Error | Ty::Any => Ty::Error,
            Ty::List(elem, keyed) => {
                let members = crate::schema::list_members(elem, *keyed, &Ty::Error);
                match members.iter().find(|m| m.name == n) {
                    Some(m) if m.kind == crate::schema::MemberKind::Field => m.ty.clone(),
                    found => {
                        let candidates: Vec<String> = members
                            .iter()
                            .filter(|m| m.kind == crate::schema::MemberKind::Field)
                            .map(|m| m.name.clone())
                            .collect();
                        self.no_field(t, base_ast, name, &candidates, found.is_some());
                        Ty::Error
                    }
                }
            }
            Ty::Dict(k, v) => {
                let entry = self.entry_of(k, v);
                let members = crate::schema::dict_members(k, v, &entry);
                match members.iter().find(|m| m.name == n) {
                    Some(m) if m.kind == crate::schema::MemberKind::Field => m.ty.clone(),
                    found => {
                        let candidates: Vec<String> = members
                            .iter()
                            .filter(|m| m.kind == crate::schema::MemberKind::Field)
                            .map(|m| m.name.clone())
                            .collect();
                        self.no_field(t, base_ast, name, &candidates, found.is_some());
                        // (dictionary) Python's and JS's words for them.
                        let alias = match n {
                            "size" | "length" | "count" => Some("len"),
                            "items" | "pairs" => Some("entries"),
                            _ => None,
                        };
                        if found.is_none()
                            && let Some(to) = alias
                            && let Some(d) = self.diags.last_mut()
                            && d.code == "check::unknown_field"
                        {
                            d.suggest(name.span, to);
                        }
                        Ty::Error
                    }
                }
            }
            Ty::Prim(Prim::Text | Prim::Path) if n == "len" => Ty::INT,
            Ty::Record(r) => {
                let rec = self.types.record(*r);
                if let Some(f) = rec.field(n) {
                    let ty = f.ty.clone();
                    self.add_ref(name.span, Target::Field(*r, n.to_string()));
                    ty
                } else {
                    let is_method = rec.method(n).is_some();
                    let candidates: Vec<String> = rec.member_names().map(String::from).collect();
                    self.no_field(t, base_ast, name, &candidates, is_method);
                    Ty::Error
                }
            }
            _ => {
                let methods: Vec<String> =
                    self.methods_for(t).iter().map(|m| m.name.clone()).collect();
                let is_method = methods.iter().any(|m| m == n);
                let _ = base;
                self.no_field(t, base_ast, name, &methods, is_method);
                Ty::Error
            }
        }
    }

    fn no_field(
        &mut self,
        t: &Ty,
        base: &ast::Expr,
        name: &ast::Ident,
        candidates: &[String],
        is_method: bool,
    ) {
        let owner =
            path_text(base).map_or_else(|| format!("`{}`", self.show(t)), |p| format!("`{p}`"));
        if is_method {
            self.error(
                "check::not_a_value",
                format!("`{}` is a method", name.name),
                name.span,
                "call it",
            )
            .help = Some(format!("write `{}(…)`", name.name));
            return;
        }
        let fix = Self::closest(&name.name, candidates);
        self.error(
            "check::unknown_field",
            format!("{owner} has no field `{}`", name.name),
            name.span,
            "unknown field",
        )
        .suggest_opt(name.span, fix);
    }

    /// Methods the schema gives a builtin type.
    fn methods_for(&self, t: &Ty) -> Vec<crate::ty::MethodDef> {
        match t {
            Ty::Prim(Prim::Int) => {
                let mut v = self.schema.methods_of("int").to_vec();
                v.extend(self.schema.methods_of("float").iter().cloned());
                v
            }
            Ty::Prim(p) => self.schema.methods_of(p.name()).to_vec(),
            Ty::Opaque(n) => self.schema.methods_of(n).to_vec(),
            _ => Vec::new(),
        }
    }

    // -----------------------------------------------------------------------
    // Calls

    fn call_expr(&mut self, callee: &'a ast::Expr, args: &'a [ast::Arg], span: Span) -> hir::Expr {
        match &callee.kind {
            ast::ExprKind::Name(id) => self.call_name(id, args, span),
            ast::ExprKind::Field {
                base,
                name,
                optional,
            } => {
                // (M6) `tray.fmt(x)`, `tray.Item(…)`: what file `tray`
                // declares (spec.md 4.2).
                if let ast::ExprKind::Name(f) = &base.kind
                    && self.qualifies(&f.name, &name.name)
                {
                    let found = match self.qualified(f, name) {
                        super::names::Qualified::Found(d) => self.call_def(d, name, args, span),
                        _ => None,
                    };
                    return found.unwrap_or_else(|| {
                        for a in args {
                            self.expr(&a.value, None);
                        }
                        hir::Expr::error(span)
                    });
                }
                // (lockmon) `rec.stop()`.
                let recv = match self.action_run(base) {
                    Some(r) => r,
                    None => self.expr(base, None),
                };
                // (dbus-action-run) A D-Bus method's call cannot be taken
                // back: the daemon may act whatever strand does.
                if name.name == "stop"
                    && let ExprKind::Field {
                        base: svc,
                        name: act,
                        ..
                    } = &recv.kind
                    && self.dbus_action_run(svc, act).is_some()
                {
                    self.error(
                        "check::unknown_field",
                        format!("`{}.{act}` has no method `stop`", self.defs_name(svc)),
                        name.span,
                        "a D-Bus method call cannot be stopped",
                    )
                    .help = Some(
                        "its run has `running`, `started` and `error`; the daemon answers the \
                         call however long it takes"
                            .into(),
                    );
                    for a in args {
                        self.expr(&a.value, None);
                    }
                    return hir::Expr::error(span);
                }
                self.method_call(recv, base, name, *optional, args, span)
            }
            _ => {
                let f = self.expr(callee, None);
                self.call_value(f, args, span)
            }
        }
    }

    fn call_value(&mut self, f: hir::Expr, args: &'a [ast::Arg], span: Span) -> hir::Expr {
        match f.ty.clone() {
            Ty::Fn(sig) => {
                let (args, ret) = self.call_args(&sig, args, "the function", span);
                hir::Expr {
                    kind: ExprKind::Call {
                        callee: Callee::Value(Box::new(f)),
                        args,
                    },
                    ty: ret,
                    span,
                }
            }
            Ty::Error | Ty::Any => {
                for a in args {
                    self.expr(&a.value, None);
                }
                hir::Expr::error(span)
            }
            t => {
                let shown = self.show(&t);
                self.error(
                    "check::type_mismatch",
                    format!("`{shown}` is not a function"),
                    f.span,
                    "cannot be called",
                );
                hir::Expr::error(span)
            }
        }
    }

    /// A call of global `d` (a `fn`, a `type`'s constructor, an
    /// action), named by `id` as written: `None` when `d` is not
    /// callable and no builtin of its name is either, so the caller
    /// goes on to the builtins.
    fn call_def(
        &mut self,
        d: DefId,
        id: &ast::Ident,
        args: &'a [ast::Arg],
        span: Span,
    ) -> Option<hir::Expr> {
        let name = id.name.as_str();
        match self.defs[d.0 as usize].kind.clone() {
            DefKind::Fn => {
                self.add_ref(id.span, Target::Def(d));
                let ty = self.def_ty(d, id.span);
                if self.ctx.pure_fn && self.stack.contains(&d) && ty.is_error() {
                    return Some(hir::Expr::error(span));
                }
                let Ty::Fn(sig) = ty else {
                    for a in args {
                        self.expr(&a.value, None);
                    }
                    return Some(hir::Expr::error(span));
                };
                let (args, ret) = self.call_args(&sig, args, &format!("`{name}`"), span);
                if self.speculating == 0 {
                    match self.ctx.fn_def {
                        Some(caller) => self.fn_calls.push((caller, d)),
                        None if !self.ctx.handler => {
                            self.binding_fn_calls.push((d, self.module, span));
                        }
                        None => {}
                    }
                }
                return Some(hir::Expr {
                    kind: ExprKind::Call {
                        callee: Callee::Fn(d),
                        args,
                    },
                    ty: ret,
                    span,
                });
            }
            DefKind::Type(r) => {
                self.add_ref(id.span, Target::Def(d));
                return Some(self.construct(r, args, span));
            }
            DefKind::Action => {
                self.add_ref(id.span, Target::Def(d));
                let sig = match self.defs[d.0 as usize].ty.clone() {
                    Ty::Fn(sig) => Some(sig),
                    _ => None,
                };
                // (flex) An action with a result is a load, as an async
                // service method is: fine in a binding, refused in a pure
                // `fn` and in a binding's lambda, which it could not
                // answer.
                let result = sig.as_ref().is_some_and(|s| matches!(s.ret, Ty::Async(_)));
                let reported = if result {
                    self.result_action_check(name, id.span)
                } else {
                    self.action_check(name, id.span)
                };
                if !result && !reported {
                    self.action_coalesced(d, name, id.span);
                }
                let Some(sig) = sig else {
                    for a in args {
                        self.expr(&a.value, None);
                    }
                    return Some(hir::Expr::error(span));
                };
                let (args, _) = self.call_args(&sig, args, &format!("`{name}`"), span);
                let ty = if reported {
                    Ty::Error
                } else if result {
                    sig.ret.clone()
                } else {
                    Ty::Unit
                };
                return Some(hir::Expr {
                    kind: ExprKind::Call {
                        callee: Callee::Action(d),
                        args,
                    },
                    ty,
                    span,
                });
            }
            DefKind::Component => {
                self.error(
                    "check::not_a_value",
                    format!("`{name}` is a component, not a function"),
                    id.span,
                    "components are elements",
                )
                .help = Some(format!("write it as an element: `{name} arg {{ … }}`"));
                return Some(hir::Expr::error(span));
            }
            kind => {
                // `enum wave { … }` then `wave(2s)`: never the
                // builtin behind the user's name.
                let what = match kind {
                    DefKind::Surface(_) => "surface",
                    DefKind::Enum(_) => "enum",
                    DefKind::Tokens => "token set",
                    DefKind::Keyframes => "keyframes",
                    DefKind::Service(_) => "service",
                    _ => "declaration",
                };
                if let Some(e) = self.hides_builtin(id, what, args, span) {
                    self.add_ref(id.span, Target::Def(d));
                    return Some(e);
                }
            }
        }
        None
    }

    fn call_name(&mut self, id: &ast::Ident, args: &'a [ast::Arg], span: Span) -> hir::Expr {
        let name = id.name.as_str();
        // Every user binding comes before the builtins (they are a
        // prelude): a block or parameter name, then the file's `state` and
        // `let`, then the config's globals. So a builtin added by a service
        // crate never changes what an existing call means.
        let value = self.lookup_scope(name).or_else(|| {
            self.file_scopes[self.module]
                .get(name)
                .map(|&d| Binding::Def(d))
        });
        if let Some(b) = value {
            let f = self.binding_expr(b, id.span);
            if !matches!(f.ty, Ty::Fn(_) | Ty::Error | Ty::Any) {
                let shown = self.show(&f.ty);
                return self
                    .hides_builtin(id, &shown, args, span)
                    .unwrap_or_else(|| {
                        // Not named like a builtin: `call_value` says it
                        // cannot be called.
                        self.call_value(f, args, span)
                    });
            }
            return self.call_value(f, args, span);
        }
        match self.global(name, id.span, Want::Call) {
            Global::One(d) => {
                if let Some(e) = self.call_def(d, id, args, span) {
                    return e;
                }
            }
            Global::Ambiguous(_) => {
                for a in args {
                    self.expr(&a.value, None);
                }
                return hir::Expr::error(span);
            }
            Global::Missing => {}
        }
        if let Some(sigs) = self.schema.functions.get(name) {
            self.add_ref(id.span, Target::Builtin(name.to_string()));
            let sigs = sigs.clone();
            let reported = sigs.iter().any(|s| s.action) && self.action_check(name, id.span);
            // `material(seed: #7aa2f7)`, `palette(accent: #7aa2f7)`: where a
            // raw colour belongs.
            let saved = (self.ctx.let_value, self.ctx.prop);
            if name == "material" || name == "palette" {
                self.ctx.let_value = false;
                self.ctx.prop = false;
            }
            let (overload, args, ret) = self.call_overloads(&sigs, args, name, span);
            (self.ctx.let_value, self.ctx.prop) = saved;
            self.time_in_builtin(name, &args);
            self.pi_as_degrees(name, &args);
            let ret = if reported { Ty::Error } else { ret };
            return hir::Expr {
                kind: ExprKind::Call {
                    callee: Callee::Builtin {
                        name: name.to_string(),
                        overload,
                    },
                    args,
                },
                ty: ret,
                span,
            };
        }
        if let Some(r) = self.schema.types.find_record(name)
            && !self.schema.services.contains_key(name)
        {
            return self.construct(r, args, span);
        }
        let mut candidates: Vec<String> = self.schema.functions.keys().cloned().collect();
        candidates.extend(
            self.globals
                .iter()
                .filter(|(_, d)| {
                    matches!(self.defs[d.0 as usize].kind, DefKind::Fn | DefKind::Type(_))
                })
                .map(|(n, _)| n.clone()),
        );
        let fix = Self::closest(name, &candidates);
        self.error(
            "check::unknown_name",
            format!("unknown function `{name}`"),
            id.span,
            "not found",
        )
        .suggest_opt(id.span, fix);
        for a in args {
            self.expr(&a.value, None);
        }
        hir::Expr::error(span)
    }

    /// How declaration `d` reads with `export` added, in its own form:
    /// `export state look = …`, `export state prefs from "…" { … }`,
    /// `export fn f(…)`.
    pub(super) fn export_form(&self, d: hir::DefId) -> String {
        let def = &self.defs[d.0 as usize];
        let n = &def.name;
        match &def.kind {
            DefKind::State => format!("export state {n} = …"),
            DefKind::Settings => format!("export state {n} from \"…\" {{ … }}"),
            DefKind::Let => format!("export let {n} = …"),
            DefKind::Fn => format!("export fn {n}(…)"),
            DefKind::Component => format!("export component {n}"),
            DefKind::Enum(_) => format!("export enum {n} {{ … }}"),
            DefKind::Type(_) => format!("export type {n} {{ … }}"),
            DefKind::Tokens => format!("export tokens {n} {{ … }}"),
            DefKind::Keyframes => format!("export keyframes {n} {{ … }}"),
            DefKind::Service(_) => format!("export service {n} from …"),
            DefKind::Surface(k) => format!("export {k} {n}"),
            DefKind::Action => format!("action {n}(…)"),
        }
    }

    /// A call of a user name that is not a function but hides a builtin
    /// function (`state blur = 4px` then `blur(16)`): an error naming the
    /// hidden builtin, never a silent call of it. `None` when no builtin
    /// function has that name.
    fn hides_builtin(
        &mut self,
        id: &ast::Ident,
        shown: &str,
        args: &'a [ast::Arg],
        span: Span,
    ) -> Option<hir::Expr> {
        let name = id.name.as_str();
        if !self.schema.functions.contains_key(name) {
            return None;
        }
        for a in args {
            self.expr(&a.value, None);
        }
        self.error(
            "check::type_mismatch",
            format!("`{name}` here is a value of type `{shown}`, not a function"),
            id.span,
            "cannot be called",
        )
        .help = Some(format!(
            "`{name}` in scope hides the builtin `{name}`; rename it to call the builtin"
        ));
        Some(hir::Expr::error(span))
    }

    /// `Pin(app: a, label: "x")`. An optional field may be left out (it
    /// is null), and (services-round) so may a list field (it is empty),
    /// as (dictionary) may a dictionary field, so a record that gains one
    /// stays buildable as before (spec.md 5.4).
    fn construct(&mut self, r: RecordId, args: &'a [ast::Arg], span: Span) -> hir::Expr {
        let rec = self.types.record(r);
        let sig = FnSig::new(
            rec.fields
                .iter()
                .map(|f| ParamSig {
                    name: f.name.clone(),
                    ty: f.ty.clone(),
                    has_default: f.ty.is_optional() || matches!(f.ty, Ty::List(..) | Ty::Dict(..)),
                    default: None,
                    variadic: false,
                })
                .collect(),
            Ty::Record(r),
        );
        let name = rec.name.clone();
        let (args, ty) = self.call_args(&sig, args, &format!("`{name}`"), span);
        hir::Expr {
            kind: ExprKind::Call {
                callee: Callee::Record(r),
                args,
            },
            ty,
            span,
        }
    }

    /// Actions change the world: handlers only.
    /// Reports an action called outside a handler; true if it did, so the
    /// caller types the call as already reported.
    fn action_check(&mut self, what: &str, span: Span) -> bool {
        if self.ctx.pure_fn {
            self.error(
                "check::impure",
                format!("`{what}` is an action, and fns are pure"),
                span,
                "changes something",
            )
            .help = Some("call it from a handler instead".into());
        } else if !self.ctx.handler {
            self.error(
                "check::action_in_binding",
                format!("`{what}` is an action, so it runs in a handler"),
                span,
                "changes something",
            )
            .help = Some(format!(
                "call it from a handler: `on click {{ {what}(…) }}`"
            ));
        } else {
            return false;
        }
        true
    }

    /// (flex) Where an action with a result (`action calc(q: text) ->
    /// text […]`) may be called: a handler awaits it and a binding loads
    /// it, but a `fn` is pure and a binding's lambda never gets its
    /// answer. True when it reported.
    fn result_action_check(&mut self, what: &str, span: Span) -> bool {
        if self.ctx.pure_fn {
            self.error(
                "check::impure",
                format!("`{what}` runs a command, and fns are pure"),
                span,
                "runs a program",
            )
            .help = Some(format!(
                "call it where its value is used: `let r = {what}(…)`, then pass `r ?? …` in"
            ));
        } else if self.ctx.binding_lambda {
            self.error(
                "check::action_in_binding",
                format!("`{what}` in a lambda never answers the binding"),
                span,
                "its output never reaches this binding",
            )
            .help = Some(format!(
                "call it outside the lambda: `let r = {what}(…)`, then read `r ?? fallback`"
            ));
        } else {
            return false;
        }
        true
    }

    /// Picks an overload and checks the arguments against it.
    ///
    /// The overload is chosen by the call's shape first (named
    /// parameters, a `from` argument, how many positional arguments, which
    /// required parameters are filled), so `material(seed: …)` and
    /// `material(image: …)` check their arguments once. Only overloads the
    /// shape cannot tell apart (`radial(center, 40%)` against
    /// `radial(#000, #fff)`) are tried in turn; a declaration first read
    /// inside such an attempt keeps its own diagnostics (see
    /// [`Checker::force`]), and nested attempts are bounded
    /// ([`MAX_SPECULATION`]), so nested overloaded calls cost linear time.
    pub(crate) fn call_overloads(
        &mut self,
        sigs: &[Arc<FnSig>],
        args: &'a [ast::Arg],
        name: &str,
        span: Span,
    ) -> (usize, Vec<CallArg>, Ty) {
        let what = format!("`{name}`");
        let fits: Vec<usize> = (0..sigs.len())
            .filter(|&i| shape_fits(&sigs[i], args))
            .collect();
        // No overload fits the shape: the one with fewest errors explains
        // the mistake best.
        let tried: Vec<usize> = if fits.is_empty() {
            (0..sigs.len()).collect()
        } else {
            fits
        };
        if tried.len() == 1 || self.speculating >= MAX_SPECULATION {
            let i = tried[0];
            let (a, r) = self.call_args(&sigs[i], args, &what, span);
            return (i, a, r);
        }
        let mut best: Option<(usize, usize)> = None;
        for &i in &tried {
            let mark = (self.diags.len(), self.refs.len());
            let reported = self.reported.clone();
            // A rolled-back attempt spends none of the did-you-mean budget.
            let suggestions = self.suggestions_left.clone();
            self.speculating += 1;
            let (a, r) = self.call_args(&sigs[i], args, &what, span);
            self.speculating -= 1;
            let errors = self.diags[mark.0..].iter().filter(|d| d.is_error()).count();
            if errors == 0 {
                self.release_kept();
                return (i, a, r);
            }
            self.diags.truncate(mark.0);
            self.refs.truncate(mark.1);
            self.reported = reported;
            self.suggestions_left = suggestions;
            if best.is_none_or(|(_, e)| errors < e) {
                best = Some((i, errors));
            }
        }
        let i = best.map_or(tried[0], |(i, _)| i);
        let (a, r) = self.call_args(&sigs[i], args, &what, span);
        self.release_kept();
        (i, a, r)
    }

    /// Matches arguments to parameters and checks them. Returns the
    /// arguments and the call's type.
    pub(crate) fn call_args(
        &mut self,
        sig: &FnSig,
        args: &'a [ast::Arg],
        what: &str,
        span: Span,
    ) -> (Vec<CallArg>, Ty) {
        let mut filled = vec![false; sig.params.len()];
        let mut out = Vec::new();
        let mut lifted = false;
        // `oklch(from c, l: l + 0.1)`: the channels are names in the
        // other arguments.
        let channels = args.iter().any(|a| matches!(a.kind, ArgKind::From(_)));
        if channels {
            self.push_scope();
            for (n, t) in [
                ("l", Ty::FLOAT),
                ("c", Ty::FLOAT),
                ("h", Ty::ANGLE),
                ("alpha", Ty::FLOAT),
            ] {
                self.bind_local(n, t, span, LocalKind::Channel);
            }
        }
        let mut next_pos = 0usize;
        for a in args {
            let idx = match &a.kind {
                ArgKind::Named(n) => match sig
                    .params
                    .iter()
                    .position(|p| p.name == n.name && !p.variadic)
                {
                    Some(i) => Some(i),
                    None => {
                        let names: Vec<String> = sig
                            .params
                            .iter()
                            .filter(|p| !p.variadic && !p.name.is_empty())
                            .map(|p| p.name.clone())
                            .collect();
                        let given = given_args(sig, args);
                        let d = self.error(
                            "check::unknown_param",
                            format!("{what} has no parameter `{}`", n.name),
                            n.span,
                            "unknown parameter",
                        );
                        Self::unknown_param_fixes(d, n.span, &n.name, &names, &given);
                        None
                    }
                },
                ArgKind::From(_) => match sig.params.iter().position(|p| p.name == "from") {
                    Some(i) => Some(i),
                    None => {
                        self.error(
                            "check::unknown_param",
                            format!("{what} takes no `from`"),
                            a.span,
                            "unknown parameter",
                        );
                        None
                    }
                },
                ArgKind::Positional => {
                    // A defaulted `from` before a variadic (`conic(from: 0,
                    // ...stops)`) is given by name only, so `conic($a, $b)`
                    // are all stops.
                    let by_name_only = |p: &ParamSig| {
                        p.name == "from"
                            && p.has_default
                            && sig.params.last().is_some_and(|l| l.variadic)
                    };
                    while next_pos < sig.params.len()
                        && ((filled[next_pos] && !sig.params[next_pos].variadic)
                            || by_name_only(&sig.params[next_pos]))
                    {
                        next_pos += 1;
                    }
                    if next_pos < sig.params.len() {
                        Some(next_pos)
                    } else {
                        self.error(
                            "check::too_many_args",
                            format!(
                                "{what} takes {} argument{}",
                                sig.params.len(),
                                if sig.params.len() == 1 { "" } else { "s" }
                            ),
                            a.span,
                            "one too many",
                        );
                        None
                    }
                }
            };
            let Some(i) = idx else {
                let v = self.expr(&a.value, None);
                out.push(CallArg {
                    param: None,
                    value: v,
                    span: a.span,
                });
                continue;
            };
            let p = &sig.params[i];
            if filled[i] && !p.variadic {
                self.error(
                    "check::duplicate_arg",
                    format!("{} is given twice", p.label(i)),
                    a.span,
                    "given again here",
                );
            }
            filled[i] = true;
            let want = p.ty.clone();
            let mut given = self.given.iter().rev();
            let v = if let Some((_, v)) = given.find(|(e, _)| std::ptr::eq(*e, &a.value)) {
                v.clone()
            } else if channels && !matches!(a.kind, ArgKind::From(_)) || !channels {
                self.expr(&a.value, Some(&want))
            } else {
                // The `from` colour itself does not see the channels.
                let saved = self.scopes.pop();
                let v = self.expr(&a.value, Some(&want));
                if let Some(s) = saved {
                    self.scopes.push(s);
                }
                v
            };
            let arg_what = format!("{} of {what}", p.label(i));
            if sig.lift && v.ty.is_optional() && !want.is_optional() {
                lifted = true;
                let inner = hir::Expr {
                    ty: v.ty.non_null().clone(),
                    ..v.clone()
                };
                self.require(&inner, &want, &arg_what);
            } else {
                self.require(&v, &want, &arg_what);
            }
            out.push(CallArg {
                param: Some(i),
                value: v,
                span: a.span,
            });
        }
        if channels {
            self.pop_scope();
        }
        let missing: Vec<(usize, &ParamSig)> = sig
            .params
            .iter()
            .enumerate()
            .zip(&filled)
            .filter(|((_, p), f)| !**f && !p.has_default && !p.variadic)
            .map(|(p, _)| p)
            .collect();
        if !missing.is_empty() {
            self.error(
                "check::missing_arg",
                format!(
                    "{what} needs {}",
                    join_labels(&missing.iter().map(|(i, p)| p.label(*i)).collect::<Vec<_>>())
                ),
                span,
                "missing argument",
            );
        }
        let mut ret = sig.ret.clone();
        // `map(n => …)` returns what the lambda returns: the signature
        // says `any`, the argument knows.
        if lifted {
            ret = ret.optional();
        }
        (out, ret)
    }

    fn method_call(
        &mut self,
        recv: hir::Expr,
        recv_ast: &'a ast::Expr,
        name: &ast::Ident,
        optional: bool,
        args: &'a [ast::Arg],
        span: Span,
    ) -> hir::Expr {
        let (ty, nullable) = match recv.ty.clone() {
            Ty::Error | Ty::Any => {
                for a in args {
                    self.expr(&a.value, None);
                }
                return hir::Expr::error(span);
            }
            Ty::Optional(inner) => {
                if !optional {
                    self.nullable_use(&recv, recv_ast, "field");
                }
                ((*inner).clone(), optional)
            }
            // `hits.take(3)`, `hits.filter(…)`: a transform of a loading
            // list is still loading (`Async<[U]>`, `.pending` kept).
            Ty::Async(inner)
                if inner.list_elem().is_some()
                    && crate::schema::ASYNC_TRANSFORMS.contains(&name.name.as_str()) =>
            {
                let list = (*inner).clone();
                let Ty::List(elem, keyed) = &list else {
                    return hir::Expr::error(span);
                };
                let (args, ret) = self.list_method(&recv, recv_ast, elem, *keyed, name, args, span);
                let ret = if ret.is_error() {
                    ret
                } else {
                    Ty::Async(Box::new(ret))
                };
                return hir::Expr {
                    kind: ExprKind::Call {
                        callee: Callee::Method {
                            receiver: Box::new(recv),
                            name: name.name.clone(),
                            overload: 0,
                        },
                        args,
                    },
                    ty: ret,
                    span,
                };
            }
            Ty::Async(_) => {
                self.async_use(&recv, recv_ast);
                for a in args {
                    self.expr(&a.value, None);
                }
                return hir::Expr::error(span);
            }
            t => (t, false),
        };
        let n = name.name.as_str();
        let wrap = |kind, ty: Ty| hir::Expr {
            kind,
            ty: if nullable { ty.optional() } else { ty },
            span,
        };
        let dict_call = match &ty {
            Ty::Dict(k, v) => Some(self.dict_method(&recv, recv_ast, k, v, name, args, span)),
            _ => None,
        };
        if let Some((args, ret)) = dict_call {
            return wrap(
                ExprKind::Call {
                    callee: Callee::Method {
                        receiver: Box::new(recv),
                        name: n.to_string(),
                        overload: 0,
                    },
                    args,
                },
                ret,
            );
        }
        if let Ty::List(elem, keyed) = &ty {
            let (args, ret) = self.list_method(&recv, recv_ast, elem, *keyed, name, args, span);
            return wrap(
                ExprKind::Call {
                    callee: Callee::Method {
                        receiver: Box::new(recv),
                        name: n.to_string(),
                        overload: 0,
                    },
                    args,
                },
                ret,
            );
        }
        let methods = match &ty {
            Ty::Record(r) => {
                let rec = self.types.record(*r);
                if let Some(m) = rec.method(n) {
                    let sigs = m.sigs.clone();
                    self.add_ref(name.span, Target::Field(*r, n.to_string()));
                    Some(sigs)
                } else if let Some(Ty::Fn(sig)) = rec.field(n).map(|f| f.ty.clone()) {
                    Some(vec![sig])
                } else {
                    let candidates: Vec<String> = rec.member_names().map(String::from).collect();
                    let owner = path_text(recv_ast).unwrap_or_else(|| rec.name.clone());
                    let fix = Self::closest(n, &candidates);
                    self.error(
                        "check::unknown_field",
                        format!("`{owner}` has no method `{n}`"),
                        name.span,
                        "unknown method",
                    )
                    .suggest_opt(name.span, fix);
                    None
                }
            }
            t => {
                let methods = self.methods_for(t);
                match methods.iter().find(|m| m.name == n) {
                    Some(m) => Some(m.sigs.clone()),
                    None => {
                        let candidates: Vec<String> =
                            methods.iter().map(|m| m.name.clone()).collect();
                        let shown = self.show(t);
                        let fix = Self::closest(n, &candidates);
                        self.error(
                            "check::unknown_field",
                            format!("`{shown}` has no method `{n}`"),
                            name.span,
                            "unknown method",
                        )
                        .suggest_opt(name.span, fix);
                        None
                    }
                }
            }
        };
        let Some(sigs) = methods else {
            for a in args {
                self.expr(&a.value, None);
            }
            return hir::Expr::error(span);
        };
        let label = path_text(recv_ast).map_or_else(|| n.to_string(), |p| format!("{p}.{n}"));
        let reported = sigs.iter().any(|s| s.action) && self.action_check(&label, name.span);
        self.selection_on_a_list(&recv, n, &label, name.span);
        let (overload, args, ret) = self.call_overloads(&sigs, args, &label, span);
        let ret = if reported { Ty::Error } else { ret };
        if matches!(recv.kind, ExprKind::Service(_)) && matches!(ret, Ty::Async(_)) {
            if self.ctx.binding_lambda {
                self.warning(
                    "check::async_in_binding_fn",
                    format!("`{label}` in a lambda never answers the binding"),
                    span,
                    "its answer never reaches this binding",
                )
                .help = Some(format!(
                    "call it outside the lambda: `let r = {label}(…)`, then read `r ?? fallback`"
                ));
            } else if let Some(f) = self.ctx.fn_def
                && self.speculating == 0
            {
                self.fetching_fns.insert(f);
            }
        }
        wrap(
            ExprKind::Call {
                callee: Callee::Method {
                    receiver: Box::new(recv),
                    name: n.to_string(),
                    overload,
                },
                args,
            },
            ret,
        )
    }

    /// (keyboard) `results.next()` where the checker can see `results` is
    /// not a `list`: an `id:` written on another element, or on a call of
    /// a component whose root is one. `self` and a conditional id it can't
    /// see through; those do nothing at run time, with a notice.
    fn selection_on_a_list(&mut self, recv: &hir::Expr, n: &str, label: &str, span: Span) {
        let is_node = matches!(recv.ty, Ty::Record(r)
            if Some(r) == self.types.find_schema_record("Node"));
        let ask = strand_scene::NodeAsk::from_action(n, Some(0.0), None);
        let wants: &[&str] = match ask {
            Some(strand_scene::NodeAsk::List(_)) => &["list"],
            Some(a) if a.scrolls() => &["scroll", "list"],
            _ => return,
        };
        if !is_node {
            return;
        }
        let ExprKind::Node(idx) = recv.kind else {
            return;
        };
        let Some(element) = self.id_elements.get(&idx).copied() else {
            return;
        };
        let kind = element.kind.name.clone();
        let root = if element.qual.is_none() && self.schema.element(&kind).is_some() {
            Some(kind)
        } else if element.qual.is_none() {
            self.global_named(self.module, &kind, super::names::Want::Component)
                .and_then(|d| self.call_root(d))
                .map(|(root, _)| root)
        } else {
            None
        };
        let Some(root) = root.filter(|r| !wants.contains(&r.as_str())) else {
            return;
        };
        if wants.contains(&"scroll") {
            self.error(
                "check::not_a_scroll",
                format!("`{label}` moves a `scroll` or `list`, and this names a `{root}`"),
                span,
                "does not scroll",
            );
        } else {
            self.error(
                "check::not_a_list",
                format!("`{label}` moves a `list`'s selection, and this names a `{root}`"),
                span,
                "not a list",
            );
        }
    }

    /// The key type of a keyed list value.
    fn key_ty(&mut self, recv: &hir::Expr, elem: &Ty) -> Option<Ty> {
        if let Some(path) = self.key_path_of(recv, 0) {
            return match elem {
                Ty::Record(r) => self.types.field_path(*r, &path),
                _ => Some(elem.clone()),
            };
        }
        if let Ty::Record(r) = elem
            && let Some(path) = self.types.record(*r).key.clone()
        {
            return self.types.field_path(*r, &path);
        }
        None
    }

    /// (dictionary) The path of the field the items of a list expression
    /// are known by, when it is not their own identity: the `key` of the
    /// keyed `state` it derives from, through `let`s (`view_keys`)
    /// and the steps that keep items (`filter`, `take`, `skip`, `sort_by`,
    /// `reverse`; `fuzzy`'s `Match<T>` by `item.<key>`). Lowering finds
    /// `xs.get(k)`'s item by the same path (`Lowerer::get_key`).
    pub(super) fn key_path_of(&self, e: &hir::Expr, depth: usize) -> Option<Vec<String>> {
        if depth > 64 {
            return None;
        }
        match &e.kind {
            ExprKind::Def(d) => self
                .state_keys
                .get(d)
                .or_else(|| self.view_keys.get(d))
                .cloned(),
            ExprKind::Call {
                callee: hir::Callee::Method { receiver, name, .. },
                ..
            } if matches!(
                name.as_str(),
                "filter" | "take" | "skip" | "sort_by" | "reverse"
            ) =>
            {
                self.key_path_of(receiver, depth + 1)
            }
            ExprKind::Call {
                callee: hir::Callee::Method { receiver, name, .. },
                ..
            } if name == "fuzzy" => self
                .key_path_of(receiver, depth + 1)
                .or_else(|| match receiver.ty.non_null().list_elem() {
                    Some((Ty::Record(r), _)) => self.types.record(*r).key.clone(),
                    _ => None,
                })
                .map(|path| std::iter::once("item".to_string()).chain(path).collect()),
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn list_method(
        &mut self,
        recv: &hir::Expr,
        recv_ast: &ast::Expr,
        elem: &Ty,
        keyed: bool,
        name: &ast::Ident,
        args: &'a [ast::Arg],
        span: Span,
    ) -> (Vec<CallArg>, Ty) {
        let t = elem.clone();
        let n = name.name.as_str();
        let members = crate::schema::list_members(&t, keyed, &Ty::Error);
        let Some(member) = members
            .iter()
            .find(|m| m.name == n && m.kind == crate::schema::MemberKind::Method)
        else {
            let candidates: Vec<String> = members
                .iter()
                .filter(|m| m.kind == crate::schema::MemberKind::Method)
                .map(|m| m.name.clone())
                .collect();
            let fix = Self::closest(n, &candidates);
            self.error(
                "check::unknown_field",
                format!("lists have no method `{n}`"),
                name.span,
                "unknown method",
            )
            .suggest_opt(name.span, fix);
            for a in args {
                self.expr(&a.value, None);
            }
            return (Vec::new(), Ty::Error);
        };
        let mutation = member.writes;
        let needs_key = member.sigs[0].params.iter().any(|p| p.name == "key");
        let sig = if needs_key {
            let key = match self.key_ty(recv, elem) {
                Some(k) => k,
                None => {
                    let owner = quoted(recv_ast);
                    // An unkeyed `state` list of records: offer each field
                    // that could key it, at its declaration.
                    let slot = match (&recv.kind, elem) {
                        (ExprKind::Def(d), Ty::Record(r)) => self
                            .key_slots
                            .get(d)
                            .map(|&(file, at)| (file, at, self.key_fields(*r))),
                        _ => None,
                    };
                    let d = self.error(
                        "check::missing_key",
                        format!("`{n}` needs a keyed collection, and {owner} has no key"),
                        name.span,
                        "no key to find items by",
                    );
                    // Only a `state` list of records can declare a key; a
                    // `let` or a list of plain values is helped to what it
                    // has instead.
                    let xs = path_text(recv_ast).unwrap_or_else(|| "xs".into());
                    d.help = Some(match (n, slot.is_some()) {
                        // (dictionary) `get` is by key only.
                        ("get", true) => format!(
                            "declare one: `state {xs}: [T] key field = []`; without one, \
                             `{xs}[i]` reads an item by its position and `{xs}.find(x => …)` \
                             by a test"
                        ),
                        // A list of records is searched by one of its
                        // fields; a list of plain values by the value.
                        ("get", false) if matches!(elem, Ty::Record(_)) => format!(
                            "only a `state` list of records has a key; `{xs}[i]` reads an item \
                             by its position and `{xs}.find(x => x.field == k)` by a test"
                        ),
                        ("get", false) => format!(
                            "only a `state` list of records has a key; `{xs}[i]` reads an item \
                             by its position, `{xs}.find(x => x == k)` by a test, and \
                             `{xs}.contains(k)` says whether it is there"
                        ),
                        (_, true) => format!("declare one: `state {xs}: [T] key field = []`"),
                        (_, false) => format!(
                            "only a `state` list of records has a key: \
                             `state {xs}: [T] key field = []`"
                        ),
                    });
                    if let Some((file, at, fields)) = slot {
                        for f in fields {
                            super::tree::add_key(
                                d,
                                file,
                                Span::new(at, at),
                                format!(" key {f}"),
                                format!("Add `key {f}`"),
                            );
                        }
                    }
                    Ty::Error
                }
            };
            let mut sig = (*member.sigs[0]).clone();
            for p in &mut sig.params {
                if p.name == "key" {
                    p.ty = key.clone();
                }
            }
            sig
        } else {
            (*member.sigs[0]).clone()
        };
        let label = path_text(recv_ast).map_or_else(|| n.to_string(), |p| format!("{p}.{n}"));
        if n == "reduce" {
            return self.reduce_call(&t, args, &label, span, self.reads(recv));
        }
        if mutation
            && !self.action_check(&label, name.span)
            && let Err(why) = self.writable(recv)
        {
            self.not_writable(why, recv.span, "change");
        }
        if n == "join" && !self.types.assignable(&t, &Ty::TEXT) {
            let shown = self.show(&t);
            self.error(
                "check::type_mismatch",
                format!("`join` needs a list of `text`, found `[{shown}]`"),
                recv.span,
                "not text",
            )
            .help = Some("turn the items into text first: `.map(x => …)`".into());
        }
        // (M6) A fraction pushed or inserted into a whole-number list
        // widens it, as a fraction written to it does (see [`super::check`]).
        let mut sig = sig;
        let whole_item = match self.whole_target(recv) {
            Some((_, Ty::List(item, _))) if matches!(n, "push" | "insert") => {
                if let Some(p) = sig.params.iter_mut().find(|p| p.name == "item") {
                    p.ty = super::fractional(&item);
                }
                Some(*item)
            }
            _ => None,
        };
        let given = self.given.len();
        if matches!(n, "push" | "insert" | "contains")
            && let Some(at) = sig.params.iter().position(|p| p.name == "item")
        {
            self.placed_item(recv, args, at);
        }
        let items = LambdaReads::items(self.reads(recv));
        let outer = self.lambda_reads.replace(items);
        let (out, ret) = self.call_args(&sig, args, &format!("`{label}`"), span);
        self.lambda_reads = outer;
        self.given.truncate(given);
        if let Some(item) = whole_item {
            let item_param = sig.params.iter().position(|p| p.name == "item");
            for a in out
                .iter()
                .filter(|a| a.param.is_some() && a.param == item_param)
            {
                let literal = args
                    .iter()
                    .find(|x| x.value.span == a.value.span)
                    .is_some_and(|x| super::whole_shape(&x.value).is_some());
                let from = self.written_ty(&a.value);
                if !literal && !self.types.assignable(&from, &item) {
                    let target = hir::Expr {
                        kind: ExprKind::Index {
                            base: Box::new(recv.clone()),
                            index: Box::new(hir::Expr::error(a.span)),
                        },
                        ty: item.clone(),
                        span: a.span,
                    };
                    self.widen(&target, &from);
                }
                self.record_flow(recv, &a.value);
            }
        }
        let ret = if n == "sum" {
            self.sum_type(&out, &t, recv.span)
        } else if n == "map" {
            let produced = out
                .first()
                .and_then(|a| match &a.value.ty {
                    Ty::Fn(s) => Some(s.ret.clone()),
                    _ => None,
                })
                .unwrap_or(Ty::Error);
            Ty::List(Box::new(produced), keyed)
        } else if n == "fuzzy" {
            Ty::List(Box::new(self.match_of(&t)), keyed)
        } else {
            ret
        };
        (out, ret)
    }

    /// A method of a dictionary `[k: v]` (`schema::dict_members`):
    /// `filter`, `remove`, `clear`. The writing ones are for handlers, on
    /// a dictionary that can be written.
    #[allow(clippy::too_many_arguments)]
    fn dict_method(
        &mut self,
        recv: &hir::Expr,
        recv_ast: &ast::Expr,
        key: &Ty,
        value: &Ty,
        name: &ast::Ident,
        args: &'a [ast::Arg],
        span: Span,
    ) -> (Vec<CallArg>, Ty) {
        let n = name.name.as_str();
        let entry = self.entry_of(key, value);
        let members = crate::schema::dict_members(key, value, &entry);
        let Some(member) = members
            .iter()
            .find(|m| m.name == n && m.kind == crate::schema::MemberKind::Method)
        else {
            let candidates: Vec<String> = members
                .iter()
                .filter(|m| m.kind == crate::schema::MemberKind::Method)
                .map(|m| m.name.clone())
                .collect();
            let is_field = members.iter().any(|m| m.name == n);
            let d = self.error(
                "check::unknown_field",
                format!("dictionaries have no method `{n}`"),
                name.span,
                if is_field {
                    "a field, not a method"
                } else {
                    "unknown method"
                },
            );
            if is_field {
                d.help = Some(format!("read it without `()`: `.{n}`"));
            } else {
                self.foreign_dict_method(recv_ast, &entry, name, args, span, &candidates);
            }
            for a in args {
                // A lambda (`m.forEach(e => …)`) has no parameter type to
                // take here: one mistake, one diagnostic.
                if !matches!(a.value.kind, ast::ExprKind::Lambda { .. }) {
                    self.expr(&a.value, None);
                }
            }
            return (Vec::new(), Ty::Error);
        };
        let sig = (*member.sigs[0]).clone();
        let label = path_text(recv_ast).map_or_else(|| n.to_string(), |p| format!("{p}.{n}"));
        if member.writes
            && !self.action_check(&label, name.span)
            && let Err(why) = self.writable(recv)
        {
            self.not_writable(why, recv.span, "change");
        }
        self.call_args(&sig, args, &format!("`{label}`"), span)
    }

    /// (dictionary) Help for a method a dictionary does not have, by what
    /// the name means in Python or JS: `get(k)` and `set(k, v)` are
    /// `m[k]` and `m[k] = v` (with a fix), `has(k)` is `m[k] != null`,
    /// `delete(k)` and `pop(k)` are `remove(k)`, `items()` is `.entries`,
    /// a list method (`map`, `forEach`) goes through `.entries`, and
    /// `size()` is `.len`. The help names the receiver as written.
    fn foreign_dict_method(
        &mut self,
        recv_ast: &ast::Expr,
        entry: &Ty,
        name: &ast::Ident,
        args: &'a [ast::Arg],
        span: Span,
        candidates: &[String],
    ) {
        let n = name.name.as_str();
        let m = path_text(recv_ast).unwrap_or_else(|| "m".into());
        let arg = |i: usize| -> Option<&'a str> {
            let a = args.get(i)?;
            if a.kind != ast::ArgKind::Positional {
                return None;
            }
            self.text_of(a.value.span)
        };
        // `m.get(k)` with a plain `.` (not `?.`) and positional
        // arguments: the call's tail can be rewritten.
        let plain_dot = self.text_of(Span::new(recv_ast.span.end, name.span.start)) == Some(".");
        // A write's fix only for a call standing as its own statement:
        // `let x = m.set(k, v)` would become `let x = m[k] = v`.
        let alone = self.stmt_expr == Some(span);
        let tail = Span::new(recv_ast.span.end, span.end);
        let list_method = crate::schema::list_members(entry, true, &Ty::Error)
            .iter()
            .any(|x| x.name == n && x.kind == crate::schema::MemberKind::Method && !x.writes);
        let (a0, a1) = (arg(0), arg(1));
        let Some(d) = self.diags.last_mut() else {
            return;
        };
        match n {
            "get" => {
                d.help = Some(format!(
                    "read an entry by its key: `{m}[k]`, null when it is absent"
                ));
                if let (true, Some(k), 1) = (plain_dot, a0, args.len()) {
                    d.add_suggestion(tail, format!("[{k}]"));
                }
            }
            "has" | "contains" | "has_key" | "includes" => {
                d.help = Some(format!(
                    "a missing key reads null: `{m}[k] != null` is true when `k` is there"
                ));
            }
            "set" | "insert" | "put" | "push" | "add" => {
                d.help = Some(format!(
                    "write an entry by its key, in a handler: `{m}[k] = v`"
                ));
                if let (true, true, Some(k), Some(v), 2) = (alone, plain_dot, a0, a1, args.len()) {
                    d.add_suggestion(tail, format!("[{k}] = {v}"));
                }
            }
            "delete" | "pop" | "del" | "erase" | "discard" | "unset" => {
                d.help = Some(format!("forget an entry by its key: `{m}.remove(k)`"));
                // Python's `pop` returns the value; `remove` returns nothing.
                if alone && args.len() == 1 {
                    d.add_suggestion(name.span, "remove");
                }
            }
            "items" | "iter" | "each" | "pairs" | "for_each" | "forEach" => {
                if list_method {
                    d.help = Some(format!(
                        "its entries are a list, each a `key` and a `value`: `{m}.entries.{n}(…)`"
                    ));
                    d.add_suggestion(Span::at(name.span.start), "entries.");
                } else {
                    d.help = Some(format!(
                        "its entries are a list, each a `key` and a `value`: `{m}.entries`, \
                         walked with `for e in {m}.entries`"
                    ));
                    if args.is_empty() {
                        d.add_suggestion(Span::new(name.span.start, span.end), "entries");
                    }
                }
            }
            "size" | "length" | "count" if args.is_empty() => {
                d.help = Some(format!("its number of entries is a field: `{m}.len`"));
                d.add_suggestion(Span::new(name.span.start, span.end), "len");
            }
            _ if list_method => {
                d.help = Some(format!(
                    "its entries are a list, each a `key` and a `value`: `{m}.entries.{n}(…)`"
                ));
                d.add_suggestion(Span::at(name.span.start), "entries.");
            }
            _ => {
                let fix = Self::closest(n, candidates);
                d.suggest_opt(name.span, fix);
            }
        }
    }

    /// `m["a"]` where `m` is an untyped `[]` (`state m = []`), a list read
    /// by position: says how to declare the dictionary that was meant
    /// (`check::dict_untyped`). True when it reported.
    fn untyped_list_keyed(&mut self, b: &hir::Expr, base: &ast::Expr, i: &hir::Expr) -> bool {
        let key = i.ty.non_null();
        if *key == Ty::INT || key.is_lenient() || !self.types.is_dict_key(key) {
            return false;
        }
        let k = self.show(key);
        let decl = match b.kind {
            ExprKind::Def(d) => {
                let def = &self.defs[d.0 as usize];
                match def.kind {
                    DefKind::State => Some(format!("state {}: [{k}: V] = []", def.name)),
                    DefKind::Let => Some(format!("let {}: [{k}: V] = …", def.name)),
                    _ => None,
                }
            }
            _ => None,
        };
        let what = if key == &Ty::TEXT {
            "text".to_string()
        } else {
            format!("`{k}`")
        };
        let owner = quoted(base);
        self.error(
            "check::dict_untyped",
            format!("{owner} is an untyped `[]`, a list read by position"),
            i.span,
            format!("a `{k}` key"),
        )
        .help = Some(match decl {
            Some(d) => format!("to key by {what}, declare it: `{d}`"),
            None => format!("to key by {what}, give it a dictionary type: `[{k}: V]`"),
        });
        true
    }

    /// (flex) `xs.reduce(init, f)`, typed by `init`'s type `U`: `f` is a
    /// `fn(U, T) -> U` and the call a `U`. A whole-number `init` (`0`) is
    /// tried as an `int` first and, when `f` then gives a fraction, as a
    /// `float`, as a whole-number `state` widens.
    fn reduce_call(
        &mut self,
        elem: &Ty,
        args: &'a [ast::Arg],
        label: &str,
        span: Span,
        items: Reads,
    ) -> (Vec<CallArg>, Ty) {
        let init = args
            .iter()
            .find(|a| matches!(&a.kind, ArgKind::Named(n) if n.name == "init"))
            .or_else(|| args.iter().find(|a| a.kind == ArgKind::Positional));
        let before = self.given.len();
        let mut start = Reads::Either;
        let u = match init {
            // (review) Checked once, here, and given to the call: checked
            // again there, one `reduce` in another's `init` doubled the work.
            Some(a) if !takes_type(&a.value) => {
                let h = self.expr(&a.value, None);
                let ty = h.ty.clone();
                start = self.reads(&h);
                self.given.push((&a.value, h));
                ty
            }
            // `0` or `[]`, which takes its type from the parameter: its
            // diagnostics rolled back, the call checks it.
            Some(a) => {
                let mark = (self.diags.len(), self.refs.len());
                let reported = self.reported.clone();
                let suggestions = self.suggestions_left.clone();
                self.speculating += 1;
                // A whole number is an `int` here, as `state n = 0` is.
                let whole = matches!(&a.value.kind, ast::ExprKind::Number(_));
                let h = self.expr(&a.value, whole.then_some(&Ty::INT));
                start = self.reads(&h);
                self.speculating -= 1;
                self.diags.truncate(mark.0);
                self.refs.truncate(mark.1);
                self.reported = reported;
                self.suggestions_left = suggestions;
                self.release_kept();
                h.ty
            }
            None => Ty::Error,
        };
        let sig = |u: &Ty| {
            let f = Ty::Fn(Arc::new(FnSig::positional(
                vec![u.clone(), elem.clone()],
                u.clone(),
            )));
            Arc::new(FnSig::new(
                vec![
                    ParamSig {
                        name: "init".into(),
                        ty: u.clone(),
                        has_default: false,
                        default: None,
                        variadic: false,
                    },
                    ParamSig {
                        name: "f".into(),
                        ty: f,
                        has_default: false,
                        default: None,
                        variadic: false,
                    },
                ],
                u.clone(),
            ))
        };
        let sigs = if u == Ty::INT {
            vec![sig(&Ty::INT), sig(&Ty::FLOAT)]
        } else {
            vec![sig(&u)]
        };
        // What it has so far is its start and what the items add to it.
        let so_far = match innermost(&u) {
            Ty::Prim(Prim::Int | Prim::Float | Prim::Percent) => start.with(items),
            _ => start,
        };
        let outer = self.lambda_reads.replace(LambdaReads {
            first: so_far,
            items,
            result: Some(so_far.named()),
        });
        let (_, out, ret) = self.call_overloads(&sigs, args, label, span);
        self.lambda_reads = outer;
        self.given.truncate(before);
        (out, ret)
    }

    /// `xs.sum()` or `xs.sum(x => …)`: numbers of one kind, added up
    /// (decisions.md m6-w2-language, Gaps 11).
    fn sum_type(&mut self, out: &[CallArg], elem: &Ty, span: Span) -> Ty {
        let added = match out.first().map(|a| &a.value.ty) {
            Some(Ty::Fn(s)) => s.ret.clone(),
            Some(_) => return Ty::Error,
            None => elem.clone(),
        };
        if added.is_lenient() {
            return Ty::Error;
        }
        match added.prim() {
            Some(p) if p.is_numeric() => added,
            _ => {
                let shown = self.show(&added);
                self.error(
                    "check::type_mismatch",
                    format!("`sum` adds numbers, not `{shown}`"),
                    span,
                    "not numbers",
                )
                .help = Some("give the number to add for each item: `.sum(x => x.width)`".into());
                Ty::Error
            }
        }
    }

    // -----------------------------------------------------------------------
    // Operators

    fn unary(
        &mut self,
        op: UnaryOp,
        e: &'a ast::Expr,
        expected: Option<&Ty>,
        span: Span,
    ) -> hir::Expr {
        let (inner, ty) = match op {
            UnaryOp::Not => {
                let h = self.expect(e, &Ty::BOOL, "`!`");
                (h, Ty::BOOL)
            }
            UnaryOp::Neg => {
                let h = self.unfitted(e, expected);
                let ty = match &h.ty {
                    t if t.is_numeric() || t.is_lenient() => t.clone(),
                    t => {
                        let shown = self.show(t);
                        self.error(
                            "check::type_mismatch",
                            format!("`-` needs a number, found `{shown}`"),
                            h.span,
                            format!("this is `{shown}`"),
                        );
                        Ty::Error
                    }
                };
                (h, ty)
            }
            UnaryOp::Await => {
                if !self.ctx.handler || self.ctx.pure_fn {
                    self.error(
                        "check::await_outside_handler",
                        "`await` only works in handlers",
                        span,
                        "not in a handler",
                    )
                    .help = Some(
                        "bindings never wait: bind the `Async` value and read `?? fallback`".into(),
                    );
                }
                let h = self.expr(e, None);
                let ty = match &h.ty {
                    Ty::Async(t) => (**t).clone(),
                    t if t.is_lenient() => Ty::Error,
                    t => {
                        let shown = self.show(t);
                        self.error(
                            "check::type_mismatch",
                            format!("`await` needs an `Async` value, found `{shown}`"),
                            h.span,
                            "nothing to wait for",
                        );
                        Ty::Error
                    }
                };
                (h, ty)
            }
        };
        hir::Expr {
            kind: ExprKind::Unary {
                op,
                expr: Box::new(inner),
            },
            ty,
            span,
        }
    }

    /// A bare name nothing declares (a variant waiting for its type).
    /// `my-bar.open` with neither `my` nor `bar` known: a name written
    /// in kebab case, read as a subtraction. One error for the whole
    /// name rather than one per half.
    fn kebab_name(&mut self, lhs: &ast::Expr, rhs: &ast::Expr, span: Span) -> Option<hir::Expr> {
        let ast::ExprKind::Name(a) = &lhs.kind else {
            return None;
        };
        let mut root = rhs;
        while let ast::ExprKind::Field { base, .. } = &root.kind {
            root = base;
        }
        let ast::ExprKind::Name(b) = &root.kind else {
            return None;
        };
        if a.span.end + 1 != b.span.start
            || !self.is_unbound_name(lhs)
            || !self.is_unbound_name(root)
        {
            return None;
        }
        let written = format!("{}-{}", a.name, b.name);
        let snake = format!("{}_{}", a.name, b.name);
        let help = if self.file_index.contains_key(&written) {
            format!("rename `{written}.strand` to `{snake}.strand` and read `{snake}.…`")
        } else {
            format!("names are snake_case: `{snake}`")
        };
        self.error(
            "check::unknown_name",
            format!("unknown name `{written}`"),
            Span::new(a.span.start, b.span.end),
            format!("read as `{} - {}`", a.name, b.name),
        )
        .help = Some(help);
        Some(hir::Expr::error(span))
    }

    fn is_unbound_name(&self, e: &ast::Expr) -> bool {
        match &e.kind {
            ast::ExprKind::Name(i) => {
                self.lookup_scope(&i.name).is_none()
                    && !self.file_scopes[self.module].contains_key(&i.name)
                    && !self.globals.contains_key(&i.name)
                    && !self.schema.services.contains_key(&i.name)
                    && !self.schema.values.contains_key(&i.name)
                    && !(NODE_BOOLS.contains(&i.name.as_str()) && !self.nodes.is_empty())
            }
            _ => false,
        }
    }

    fn operand_ok(&mut self, h: &hir::Expr, ast: &ast::Expr) -> bool {
        match &h.ty {
            Ty::Optional(_) | Ty::Null => {
                self.nullable_use(h, ast, "operand");
                false
            }
            Ty::Async(_) => {
                self.async_use(h, ast);
                false
            }
            _ => true,
        }
    }

    fn binary(
        &mut self,
        op: BinaryOp,
        lhs: &'a ast::Expr,
        rhs: &'a ast::Expr,
        expected: Option<&Ty>,
        span: Span,
    ) -> hir::Expr {
        if op == BinaryOp::Sub
            && let (ast::ExprKind::Token(key), ast::ExprKind::Name(name)) = (&lhs.kind, &rhs.kind)
            && let Some(e) = self.kebab_token(key, name, span)
        {
            return e;
        }
        if op == BinaryOp::Sub
            && let Some(e) = self.kebab_name(lhs, rhs, span)
        {
            return e;
        }
        let (l, r, ty) = match op {
            BinaryOp::Coalesce => self.coalesce(lhs, rhs, expected),
            BinaryOp::And | BinaryOp::Or => self.logic(op, lhs, rhs),
            BinaryOp::Eq | BinaryOp::Ne => self.equality(lhs, rhs, span),
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                self.comparison(op, lhs, rhs, span)
            }
            _ => self.arithmetic(op, lhs, rhs, expected, span),
        };
        hir::Expr {
            kind: ExprKind::Binary {
                op,
                lhs: Box::new(l),
                rhs: Box::new(r),
            },
            ty,
            span,
        }
    }

    #[inline(never)]
    fn coalesce(
        &mut self,
        lhs: &'a ast::Expr,
        rhs: &'a ast::Expr,
        expected: Option<&Ty>,
    ) -> (hir::Expr, hir::Expr, Ty) {
        let l = self.expr(lhs, expected.map(|t| t.clone().optional()).as_ref());
        let inner = match &l.ty {
            Ty::Optional(t) | Ty::Async(t) => (**t).clone(),
            Ty::Null => expected.map_or(Ty::Error, unsoft),
            t => t.clone(),
        };
        let by_value = hint(&inner, rhs);
        let hint = if by_value.as_ref().is_some_and(is_soft) {
            expected.cloned().or(by_value)
        } else {
            by_value.or_else(|| expected.cloned())
        };
        let r = self.expr(rhs, hint.as_ref());
        let ty = match self.types.join(&inner, &r.ty) {
            Some(t) => t,
            None => {
                let (a, b) = (self.show(&inner), self.show(&r.ty));
                self.error(
                    "check::type_mismatch",
                    format!("the fallback is `{b}`, but the value is `{a}`"),
                    r.span,
                    format!("this is `{b}`"),
                );
                Ty::Error
            }
        };
        self.mixed(expected, &ty, &[(&inner, l.span), (&r.ty, r.span)]);
        (l, r, ty)
    }

    #[inline(never)]
    fn logic(
        &mut self,
        op: BinaryOp,
        lhs: &'a ast::Expr,
        rhs: &'a ast::Expr,
    ) -> (hir::Expr, hir::Expr, Ty) {
        let what = format!("`{}`", op.as_str());
        let l = self.expect(lhs, &Ty::BOOL, &what);
        let r = self.expect(rhs, &Ty::BOOL, &what);
        (l, r, Ty::BOOL)
    }

    #[inline(never)]
    fn equality(
        &mut self,
        lhs: &'a ast::Expr,
        rhs: &'a ast::Expr,
        span: Span,
    ) -> (hir::Expr, hir::Expr, Ty) {
        let (l, r) = if self.is_unbound_name(lhs) && !self.is_unbound_name(rhs) {
            let r = self.unfitted(rhs, None);
            let beside = self.beside(&r, lhs).map(|t| t.non_null().clone());
            let l = self.unfitted(lhs, beside.as_ref());
            (l, r)
        } else {
            let l = self.unfitted(lhs, None);
            let beside = self.beside(&l, rhs).map(|t| t.non_null().clone());
            let r = self.unfitted(rhs, beside.as_ref());
            (l, r)
        };
        let (l, r, _) = self.fractions((l, lhs), (r, rhs), Beside::Compared);
        // Numbers with units are equal-comparable exactly when they are
        // ordering-comparable (spec.md 7.2): `90deg == 90px` and
        // `1s == 1000` are load errors, as `90deg < 10px` and `1s < 2` are.
        let comparable = match (l.ty.non_null().prim(), r.ty.non_null().prim()) {
            (Some(a), Some(b)) if a.is_numeric() && b.is_numeric() => common_unit(a, b).is_some(),
            _ => self.types.assignable(&l.ty, &r.ty) || self.types.assignable(&r.ty, &l.ty),
        };
        if !comparable {
            let (a, b) = (self.show(&l.ty), self.show(&r.ty));
            self.error(
                "check::type_mismatch",
                format!("cannot compare `{a}` with `{b}`"),
                span,
                "never equal",
            );
        }
        (l, r, Ty::BOOL)
    }

    #[inline(never)]
    fn comparison(
        &mut self,
        op: BinaryOp,
        lhs: &'a ast::Expr,
        rhs: &'a ast::Expr,
        span: Span,
    ) -> (hir::Expr, hir::Expr, Ty) {
        let l = self.unfitted(lhs, None);
        let beside = self.beside(&l, rhs);
        let r = self.unfitted(rhs, beside.as_ref());
        let (l, r, _) = self.fractions((l, lhs), (r, rhs), Beside::Compared);
        if self.operand_ok(&l, lhs) && self.operand_ok(&r, rhs) && !self.both_dates(&l, &r) {
            self.arith(op, &l, &r, span);
        }
        (l, r, Ty::BOOL)
    }

    /// Two builtin `Date`s order by time (spec.md 7.2; decisions.md
    /// m6-w2-language, Gaps 16): `d.date < clock.today`.
    fn both_dates(&self, l: &hir::Expr, r: &hir::Expr) -> bool {
        let Some(date) = self.schema.types.find_record("Date") else {
            return false;
        };
        l.ty == Ty::Record(date) && r.ty == Ty::Record(date)
    }

    #[inline(never)]
    fn arithmetic(
        &mut self,
        op: BinaryOp,
        lhs: &'a ast::Expr,
        rhs: &'a ast::Expr,
        expected: Option<&Ty>,
        span: Span,
    ) -> (hir::Expr, hir::Expr, Ty) {
        let sum = matches!(op, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Rem);
        // So many times a percentage is one: only a sum needs both alike.
        // Where plain numbers go that nothing says more of, a percentage or
        // a fraction on one side still does.
        let place = expected.filter(|t| is_soft(t));
        let expected = expected.filter(|t| !is_soft(t));
        let beside = |c: &Self, h: &hir::Expr, e: &ast::Expr| {
            let by = if sum { c.beside(h, e) } else { hint(&h.ty, e) };
            match place {
                Some(p)
                    if by.as_ref().is_none_or(|t| match innermost(t) {
                        t if *t == Ty::PERCENT => matches!(p.non_null(), Ty::List(..)),
                        t => *t == Ty::INT,
                    }) =>
                {
                    Some(p.clone())
                }
                _ => by,
            }
        };
        // (flex, critic:int-literal-arith) A literal on the left that takes
        // its type from where it is (`2500 + n`, `[] + xs`) takes it from
        // the right operand, as the right one does from the left
        // (`n + 2500`): both are `int` for an `int` `n`.
        let (l, r) = if expected.is_none() && takes_type(lhs) && !takes_type(rhs) {
            let r = self.unfitted(rhs, place);
            let beside = beside(self, &r, lhs);
            let l = self.unfitted(lhs, beside.as_ref());
            (l, r)
        } else {
            let l = self.unfitted(lhs, expected.or(place));
            let beside = expected.cloned().or_else(|| beside(self, &l, rhs));
            let r = self.unfitted(rhs, beside.as_ref());
            (l, r)
        };
        let (l, r, in_percent) = if sum {
            let how = match expected.map(Ty::non_null) {
                Some(t) if *t == Ty::FLOAT => Beside::SumOfFloat,
                _ => Beside::Sum,
            };
            self.fractions((l, lhs), (r, rhs), how)
        } else {
            (l, r, false)
        };
        let ty = if !(self.operand_ok(&l, lhs) && self.operand_ok(&r, rhs)) {
            Ty::Error
        } else if in_percent {
            Ty::PERCENT
        } else {
            self.arith(op, &l, &r, span)
        };
        if matches!(ty, Ty::List(..)) {
            if let Some(t) = expected {
                self.made_elsewhere(&l, t);
                self.made_elsewhere(&r, t);
            }
            self.mixed(expected, &ty, &[(&l.ty, l.span), (&r.ty, r.span)]);
        }
        (l, r, ty)
    }

    /// The type of arithmetic on numbers with units (comparisons give the
    /// operands' common type).
    fn arith(&mut self, op: BinaryOp, l: &hir::Expr, r: &hir::Expr, span: Span) -> Ty {
        use Prim::*;
        let (a, b) = match (l.ty.prim(), r.ty.prim()) {
            _ if l.ty.is_lenient() || r.ty.is_lenient() => return Ty::Error,
            // `a + b` joins two texts (decisions.md m6-w2-language, Gaps 11).
            (Some(Text), Some(Text)) if op == BinaryOp::Add => return Ty::TEXT,
            // (flex) and two lists of one item type.
            _ if op == BinaryOp::Add && matches!((&l.ty, &r.ty), (Ty::List(..), Ty::List(..))) => {
                return self.list_join(l, r, span);
            }
            (Some(a), Some(b)) if a.is_numeric() && b.is_numeric() => (a, b),
            _ => {
                let (sa, sb) = (self.show(&l.ty), self.show(&r.ty));
                let text = |t: &Ty| *t == Ty::TEXT;
                let help = (op == BinaryOp::Add && (text(&l.ty) || text(&r.ty))).then(|| {
                    "`+` joins two texts; make the other one text, or use `join(\"\", a, b)`"
                        .to_string()
                });
                self.error(
                    "check::type_mismatch",
                    format!("`{}` needs numbers, found `{sa}` and `{sb}`", op.as_str()),
                    span,
                    "not numbers",
                )
                .help = help;
                return Ty::Error;
            }
        };
        match arith_prim(op, a, b) {
            Some(p) => Ty::Prim(p),
            None => {
                let help = (a == Duration || b == Duration)
                    .then(|| "durations need units: `1s + 200ms`".to_string())
                    .or_else(|| percent_help(a, b));
                self.error(
                    "check::type_mismatch",
                    format!(
                        "cannot apply `{}` to `{}` and `{}`",
                        op.as_str(),
                        a.name(),
                        b.name()
                    ),
                    span,
                    "units do not combine",
                )
                .help = help;
                Ty::Error
            }
        }
    }

    /// (flex) `a + b` on two lists: the items of both, one item type
    /// (`[1] + [0.5]` is a `[float]`; an empty `[]` takes the other's).
    fn list_join(&mut self, l: &hir::Expr, r: &hir::Expr, span: Span) -> Ty {
        let (Ty::List(a, ka), Ty::List(b, kb)) = (&l.ty, &r.ty) else {
            return Ty::Error;
        };
        let item = match (a.is_error(), b.is_error()) {
            (true, false) => Some((**b).clone()),
            (false, true) => Some((**a).clone()),
            _ => self.types.join(a, b),
        };
        match item {
            Some(t) => Ty::List(Box::new(t), *ka && *kb),
            None => {
                let (sa, sb) = (self.show(&l.ty), self.show(&r.ty));
                self.error(
                    "check::type_mismatch",
                    format!("`+` joins lists of one item type, found `{sa}` and `{sb}`"),
                    span,
                    "items differ",
                )
                .help = Some("make the items one type, with `.map(x => …)`".into());
                Ty::Error
            }
        }
    }

    // -----------------------------------------------------------------------
    // Lists, lambdas, match

    fn array(&mut self, items: &'a [ast::Expr], expected: Option<&Ty>, span: Span) -> hir::Expr {
        // `[]` where a dictionary is expected is the empty dictionary.
        if items.is_empty()
            && let Some(Ty::Dict(k, v)) = expected.map(Ty::non_null)
        {
            return hir::Expr {
                kind: ExprKind::Dict(Vec::new()),
                ty: Ty::Dict(k.clone(), Box::new(unsoft(v))),
                span,
            };
        }
        let want = expected.and_then(|t| match t.non_null() {
            Ty::List(e, _) => Some((**e).clone()),
            _ => None,
        });
        // Plain numbers and percentages: the items say which.
        let soft = want.clone().filter(is_soft);
        if items.is_empty()
            && let Some(w) = &soft
        {
            return hir::Expr {
                kind: ExprKind::List(Vec::new()),
                ty: Ty::list(unsoft(w)),
                span,
            };
        }
        let want = want.filter(|w| !is_soft(w));
        let mut parts = Vec::new();
        let mut ty: Option<Ty> = want.clone();
        for i in items {
            let h = match &want {
                Some(w) => self.expect(i, w, "a list item"),
                None => {
                    let hint = soft
                        .clone()
                        .or_else(|| ty.as_ref().and_then(|t| hint(t, i)));
                    self.expr(i, hint.as_ref())
                }
            };
            if want.is_none() {
                let item = if soft.is_some() {
                    plain(&h.ty)
                } else {
                    h.ty.clone()
                };
                ty = match ty.take() {
                    None => Some(item),
                    Some(prev) => Some(match self.types.join(&prev, &item) {
                        Some(t) => t,
                        None => {
                            let (a, b) = (self.show(&prev), self.show(&h.ty));
                            self.error(
                                "check::type_mismatch",
                                format!("list items differ: `{a}` and `{b}`"),
                                h.span,
                                format!("this is `{b}`"),
                            );
                            Ty::Error
                        }
                    }),
                };
            }
            parts.push(h);
        }
        let elem = ty.unwrap_or(Ty::Error);
        if want.is_none() {
            let items: Vec<_> = parts.iter().map(|h| (&h.ty, h.span)).collect();
            self.mixed(expected, &elem, &items);
        }
        hir::Expr {
            kind: ExprKind::List(parts),
            ty: Ty::list(elem),
            span,
        }
    }

    /// (dictionary) An untyped literal whose values may be null (`[1:
    /// null, 2: "a"]`, `["a": x?.name]`): `check::dict_value` at the
    /// first such value. A written `null` is an entry to leave out, since
    /// a missing key already reads null, with a fix that removes it; any
    /// other value needs a fallback.
    fn literal_null_value(
        &mut self,
        entries: &[(ast::Expr, ast::Expr)],
        parts: &[(hir::Expr, hir::Expr)],
    ) {
        let null_at = entries
            .iter()
            .position(|(_, v)| matches!(v.kind, ast::ExprKind::Null));
        if let Some(i) = null_at {
            let (k, v) = &entries[i];
            // The entry and the comma on one side of it.
            let cut = match (entries.get(i + 1), i.checked_sub(1).map(|p| &entries[p])) {
                (Some((next, _)), _) => Some(Span::new(k.span.start, next.span.start)),
                (None, Some((_, prev))) => Some(Span::new(prev.span.end, v.span.end)),
                (None, None) => None,
            };
            let d = self.error(
                "check::dict_value",
                "a dictionary's value cannot be `null`",
                v.span,
                "null",
            );
            d.help = Some(match cut {
                Some(_) => "leave this entry out: a missing key already reads null".into(),
                None => "leave this entry out: a missing key already reads null; an empty \
                         dictionary is `[]` with its type declared, `let m: [K: V] = []`"
                    .into(),
            });
            if let Some(cut) = cut {
                d.add_suggestion(cut, "");
                if let Some(s) = d.suggestions.last_mut() {
                    s.title = Some("Leave the entry out".into());
                }
            }
            return;
        }
        let Some((_, v)) = parts.iter().find(|(_, v)| v.ty.is_optional()) else {
            return;
        };
        let shown = self.show(&v.ty);
        self.error(
            "check::dict_value",
            format!("a dictionary's value cannot be `{shown}`"),
            v.span,
            "may be null",
        )
        .help = Some(
            "a missing key already reads null; give a fallback, `… ?? default`, \
             or leave the entry out when it is null"
                .into(),
        );
    }

    /// `[k: v, …]`: typed by `expected` when that is a dictionary,
    /// otherwise by its entries as a list literal is by its items (`[1:
    /// "web"]` is `[int: text]`, a whole-number key or value an `int`). A
    /// key written twice as the same constant is `check::dict_duplicate`.
    fn dict(
        &mut self,
        entries: &'a [(ast::Expr, ast::Expr)],
        expected: Option<&Ty>,
        span: Span,
    ) -> hir::Expr {
        let want = expected.and_then(|t| match t.non_null() {
            Ty::Dict(k, v) => Some(((**k).clone(), (**v).clone())),
            _ => None,
        });
        // Plain numbers and percentages: the values say which.
        let soft = want.clone().filter(|(_, v)| is_soft(v));
        let want = want.filter(|(_, v)| !is_soft(v));
        let mut parts = Vec::new();
        let (mut key_ty, mut value_ty) = (None, None);
        let mut seen: Vec<(String, Span)> = Vec::new();
        for (k, v) in entries {
            let (hk, hv) = match &want {
                Some((wk, wv)) => (
                    self.expect(k, wk, "a dictionary key"),
                    self.expect(v, wv, "a dictionary value"),
                ),
                None => {
                    let k_hint = soft
                        .as_ref()
                        .map(|(k, _)| k.clone())
                        .or_else(|| super::whole_shape(k))
                        .or_else(|| key_ty.clone());
                    let hk = self.expr(k, k_hint.as_ref());
                    let v_hint = soft
                        .as_ref()
                        .map(|(_, v)| v.clone())
                        .or_else(|| super::whole_shape(v))
                        .or_else(|| value_ty.as_ref().and_then(|t| hint(t, v)));
                    let hv = self.expr(v, v_hint.as_ref());
                    key_ty = self.join_item(key_ty, &hk.ty, hk.span, "keys");
                    let value = if soft.is_some() {
                        plain(&hv.ty)
                    } else {
                        hv.ty.clone()
                    };
                    value_ty = self.join_item(value_ty, &value, hv.span, "values");
                    (hk, hv)
                }
            };
            if let Some(c) = constant_key(&hk) {
                match seen.iter().find(|(s, _)| *s == c) {
                    Some((_, first)) => {
                        let file = self.file();
                        let written = match hk.kind {
                            ExprKind::Variant(e, v) => {
                                self.types.enum_(e).variants[v as usize].clone()
                            }
                            _ => c[1..].to_string(),
                        };
                        self.error(
                            "check::dict_duplicate",
                            format!("`{written}` is a key twice in this dictionary"),
                            k.span,
                            "written again here",
                        )
                        .add_secondary(file, *first, "first here")
                        .help = Some("a key holds one value: remove one of them".into());
                    }
                    None => seen.push((c, k.span)),
                }
            }
            parts.push((hk, hv));
        }
        let ty = match want {
            Some((k, v)) => Ty::dict(k, v),
            None => {
                let (key, value) = (key_ty.unwrap_or(Ty::Error), value_ty.unwrap_or(Ty::Error));
                let key_span = entries.first().map_or(span, |(k, _)| k.span);
                let value_span = entries.first().map_or(span, |(_, v)| v.span);
                let values: Vec<_> = parts.iter().map(|(_, v)| (&v.ty, v.span)).collect();
                self.mixed(expected, &value, &values);
                let value = match value {
                    Ty::Optional(inner) => {
                        self.literal_null_value(entries, &parts);
                        *inner
                    }
                    Ty::Null => {
                        self.literal_null_value(entries, &parts);
                        Ty::Error
                    }
                    v => v,
                };
                self.dict_type(key, key_span, value, value_span)
            }
        };
        hir::Expr {
            kind: ExprKind::Dict(parts),
            ty,
            span,
        }
    }

    /// The type an untyped dictionary literal's keys (or values) have so
    /// far, joined with `h`'s, as a list literal joins its items.
    fn join_item(&mut self, prev: Option<Ty>, ty: &Ty, span: Span, what: &str) -> Option<Ty> {
        Some(match prev {
            None => ty.clone(),
            Some(prev) => match self.types.join(&prev, ty) {
                Some(t) => t,
                None => {
                    let (a, b) = (self.show(&prev), self.show(ty));
                    self.error(
                        "check::type_mismatch",
                        format!("dictionary {what} differ: `{a}` and `{b}`"),
                        span,
                        format!("this is `{b}`"),
                    );
                    Ty::Error
                }
            },
        })
    }

    fn lambda(
        &mut self,
        params: &'a [ast::Param],
        body: &'a ast::LambdaBody,
        expected: Option<&Ty>,
        span: Span,
    ) -> hir::Expr {
        let sig = match expected.map(Ty::non_null) {
            Some(Ty::Fn(s)) => Some(s.clone()),
            _ => None,
        };
        let reads = self.lambda_reads.take();
        self.push_scope();
        let mut locals = Vec::new();
        let mut tys = Vec::new();
        for (i, p) in params.iter().enumerate() {
            let from_sig = sig
                .as_ref()
                .and_then(|s| s.params.get(i))
                .map(|p| p.ty.clone());
            let ty = match (&p.ty, from_sig) {
                (Some(t), want) => {
                    let t = self.resolve_type(t);
                    if let Some(w) = want
                        && !self.types.assignable(&w, &t)
                    {
                        let (a, b) = (self.show(&w), self.show(&t));
                        self.error(
                            "check::type_mismatch",
                            format!("this parameter receives `{a}`, not `{b}`"),
                            p.span,
                            format!("declared `{b}`"),
                        );
                    }
                    t
                }
                (None, Some(w)) => w,
                (None, None) => {
                    self.error(
                        "check::needs_type",
                        format!("cannot tell the type of `{}`", p.name.name),
                        p.name.span,
                        "add `: T`",
                    )
                    .help = Some(format!("write `({}: T) => …`", p.name.name));
                    Ty::Error
                }
            };
            tys.push(ty.clone());
            let local = self.bind_local(&p.name.name, ty, p.name.span, LocalKind::LambdaParam);
            if p.ty.is_none() {
                let r = match reads {
                    Some(r) if i == 0 => r.first,
                    Some(r) => r.items,
                    None if *innermost(&tys[i]) == Ty::FLOAT => Reads::Unsure,
                    None => Reads::Fraction,
                };
                self.untyped_local(local, r);
            }
            locals.push(local);
        }
        if let Some(s) = &sig
            && params.len() > s.params.len()
        {
            self.error(
                "check::too_many_args",
                format!(
                    "this function receives {} argument{}",
                    s.params.len(),
                    if s.params.len() == 1 { "" } else { "s" }
                ),
                span,
                "too many parameters",
            );
        }
        let want_ret = sig.as_ref().map(|s| s.ret.clone());
        let outer_binding_lambda = self.ctx.binding_lambda;
        self.ctx.binding_lambda |= !self.ctx.handler && !self.ctx.pure_fn;
        let (hbody, ret) = match body {
            ast::LambdaBody::Expr(e) => {
                let (h, ty) = match &want_ret {
                    Some(r) if !matches!(r, Ty::Any | Ty::Unit) => {
                        let h = match reads.and_then(|r| r.result) {
                            Some(place) => self.placed(e, r, place),
                            None => self.expr(e, Some(r)),
                        };
                        // A result already reported against the expected
                        // type: the lambda takes that type, so the call
                        // does not report it again.
                        let ty = if self.require(&h, r, "the function's result") {
                            h.ty.clone()
                        } else {
                            r.clone()
                        };
                        (h, ty)
                    }
                    _ => {
                        let h = self.expr(e, None);
                        let ty = h.ty.clone();
                        (h, ty)
                    }
                };
                (hir::LambdaBody::Expr(Box::new(h)), ty)
            }
            ast::LambdaBody::Block(b) => {
                let stmts = self.stmts(&b.items);
                let ty = match stmts.last().map(|s| &s.kind) {
                    Some(hir::StmtKind::Expr(e)) => e.ty.clone(),
                    _ => Ty::Unit,
                };
                (hir::LambdaBody::Block(stmts), ty)
            }
        };
        // Another overload of the call may check it again.
        self.lambda_reads = reads;
        self.ctx.binding_lambda = outer_binding_lambda;
        self.pop_scope();
        hir::Expr {
            kind: ExprKind::Lambda {
                params: locals,
                body: hbody,
            },
            ty: Ty::Fn(Arc::new(FnSig::named(
                params
                    .iter()
                    .map(|p| p.name.name.clone())
                    .zip(tys)
                    .collect(),
                ret,
            ))),
            span,
        }
    }

    fn match_expr(
        &mut self,
        m: &'a ast::Match<ast::Expr>,
        expected: Option<&Ty>,
        span: Span,
    ) -> hir::Expr {
        let s = self.expr(&m.scrutinee, None);
        let mut arms = Vec::new();
        let mut ty: Option<Ty> = None;
        let mut patterns = Vec::new();
        // Arms that are an empty `[]` take the type the other arms give,
        // so they join last.
        let mut empty = Vec::new();
        for arm in &m.arms {
            let p = self.pattern(&arm.pattern, &s);
            patterns.push((p.clone(), arm.pattern.span));
            let hint = expected
                .cloned()
                .or_else(|| ty.as_ref().and_then(|t| hint(t, &arm.body)));
            let b = self.expr(&arm.body, hint.as_ref());
            if is_untyped_empty(&b) {
                empty.push(arms.len());
                arms.push((p, b));
                continue;
            }
            ty = Some(self.join_arm(ty, &b));
            arms.push((p, b));
        }
        for i in empty {
            let b = &mut arms[i].1;
            if let Some(t) = &ty {
                fill_empty(b, t);
            }
            ty = Some(self.join_arm(ty, b));
        }
        self.exhaustive(&s.ty, &patterns, m.arms_span);
        let ty = ty.unwrap_or(Ty::Error);
        let bodies: Vec<_> = arms.iter().map(|(_, b)| (&b.ty, b.span)).collect();
        self.mixed(expected, &ty, &bodies);
        hir::Expr {
            kind: ExprKind::Match {
                scrutinee: Box::new(s),
                arms,
            },
            ty,
            span,
        }
    }

    /// The arms' type so far joined with arm `b`'s.
    fn join_arm(&mut self, ty: Option<Ty>, b: &hir::Expr) -> Ty {
        match ty {
            None => b.ty.clone(),
            Some(prev) => match self.types.join(&prev, &b.ty) {
                Some(t) => t,
                None => {
                    let (a, c) = (self.show(&prev), self.show(&b.ty));
                    self.error(
                        "check::type_mismatch",
                        format!("the arms of `match` differ: `{a}` and `{c}`"),
                        b.span,
                        format!("this is `{c}`"),
                    );
                    Ty::Error
                }
            },
        }
    }

    pub(crate) fn pattern(&mut self, p: &'a ast::Pattern, of: &hir::Expr) -> hir::Pattern {
        let scrutinee = &of.ty;
        match &p.kind {
            ast::PatternKind::Wildcard => hir::Pattern::Wildcard,
            ast::PatternKind::Error => hir::Pattern::Error,
            ast::PatternKind::Literal(e) => {
                let h = self.placed(e, scrutinee, self.reads(of));
                self.require(&h, scrutinee, "this pattern");
                hir::Pattern::Literal(h)
            }
            ast::PatternKind::Path(segs) => {
                let target = scrutinee.non_null();
                let (enum_id, vname) = match segs.as_slice() {
                    [one] => match target {
                        Ty::Enum(e) => (Some(*e), one),
                        t if t.is_lenient() => return hir::Pattern::Error,
                        t => {
                            let shown = self.show(t);
                            self.error(
                                "check::type_mismatch",
                                format!("`{}` is not a value of `{shown}`", one.name),
                                one.span,
                                "only enums match by name",
                            )
                            .help = Some("match a literal, or `_`".into());
                            return hir::Pattern::Error;
                        }
                    },
                    // (M6) `tray.Kind.dark`.
                    [f, en, v] if self.qualifies(&f.name, &en.name) => {
                        let e = match self.qualified(f, en) {
                            super::names::Qualified::Found(d) => {
                                match self.defs[d.0 as usize].kind {
                                    DefKind::Enum(e) => Some(e),
                                    _ => None,
                                }
                            }
                            _ => return hir::Pattern::Error,
                        };
                        if e.is_none() {
                            self.error(
                                "check::unknown_type",
                                format!("`{}.{}` is not an enum", f.name, en.name),
                                en.span,
                                "not an enum",
                            );
                            return hir::Pattern::Error;
                        }
                        (e, v)
                    }
                    [en, v] => {
                        let user = match self.global(&en.name, en.span, Want::Enum) {
                            Global::Ambiguous(_) => return hir::Pattern::Error,
                            g => g.one(),
                        };
                        let e = user
                            .and_then(|d| match self.defs[d.0 as usize].kind {
                                DefKind::Enum(e) => Some(e),
                                _ => None,
                            })
                            .or_else(|| self.schema.types.find_enum(&en.name));

                        if e.is_none() {
                            self.error(
                                "check::unknown_type",
                                format!("unknown enum `{}`", en.name),
                                en.span,
                                "not an enum",
                            );
                            return hir::Pattern::Error;
                        }
                        (e, v)
                    }
                    _ => {
                        self.error(
                            "check::unknown_name",
                            "a pattern is a variant (`dark`, `Look.dark`), a literal or `_`",
                            p.span,
                            "not a pattern",
                        );
                        return hir::Pattern::Error;
                    }
                };
                let Some(e) = enum_id else {
                    return hir::Pattern::Error;
                };
                // A qualified variant against something that is not this
                // enum (a `text` holding "dark") never matches: the same
                // mismatch as against another enum.
                if !target.is_lenient() && *target != Ty::Enum(e) {
                    let (a, b) = (self.types.enum_(e).name.clone(), self.show(target));
                    self.error(
                        "check::type_mismatch",
                        format!("this matches `{b}`, not `{a}`"),
                        p.span,
                        if matches!(target, Ty::Enum(_)) {
                            "wrong enum"
                        } else {
                            "not an enum"
                        },
                    );
                    return hir::Pattern::Error;
                }
                match self.types.enum_(e).variant(&vname.name) {
                    Some(v) => {
                        self.add_ref(vname.span, Target::Variant(e, v));
                        hir::Pattern::Variant(e, v)
                    }
                    None => {
                        let def = self.types.enum_(e);
                        let fix = Self::closest(&vname.name, &def.variants);
                        let en = def.name.clone();
                        self.error(
                            "check::unknown_name",
                            format!("`{en}` has no variant `{}`", vname.name),
                            vname.span,
                            "not a variant",
                        )
                        .suggest_opt(vname.span, fix);
                        hir::Pattern::Error
                    }
                }
            }
        }
    }

    /// Reports the variants a `match` misses, and arms no value can reach
    /// (a variant or literal matched twice, anything after `_`).
    pub(crate) fn exhaustive(
        &mut self,
        scrutinee: &Ty,
        patterns: &[(hir::Pattern, Span)],
        span: Span,
    ) {
        self.unreachable_arms(patterns);
        if patterns
            .iter()
            .any(|(p, _)| matches!(p, hir::Pattern::Wildcard | hir::Pattern::Error))
        {
            return;
        }
        let missing: Vec<String> = match scrutinee {
            Ty::Enum(e) => self
                .types
                .enum_(*e)
                .variants
                .iter()
                .enumerate()
                .filter(|(i, _)| {
                    !patterns
                        .iter()
                        .any(|(p, _)| matches!(p, hir::Pattern::Variant(pe, v) if pe == e && *v as usize == *i))
                })
                .map(|(_, v)| v.clone())
                .collect(),
            Ty::Prim(Prim::Bool) => ["true", "false"]
                .into_iter()
                .filter(|b| {
                    !patterns.iter().any(|(p, _)| {
                        matches!(p, hir::Pattern::Literal(hir::Expr { kind: ExprKind::Bool(x), .. }) if x.to_string() == *b)
                    })
                })
                .map(String::from)
                .collect(),
            t if t.is_lenient() => Vec::new(),
            _ => vec!["_".to_string()],
        };
        if !missing.is_empty() {
            self.error(
                "check::non_exhaustive",
                format!(
                    "`match` misses {}",
                    missing
                        .iter()
                        .map(|m| format!("`{m}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                span,
                "not every value has an arm",
            )
            .help = Some("add the missing arms, or `_ => …`".into());
        }
    }

    fn unreachable_arms(&mut self, patterns: &[(hir::Pattern, Span)]) {
        let key = |p: &hir::Pattern| -> Option<String> {
            match p {
                hir::Pattern::Variant(e, v) => Some(format!("{}.{v}", e.0)),
                hir::Pattern::Literal(h) => match &h.kind {
                    ExprKind::Bool(b) => Some(format!("b{b}")),
                    ExprKind::Text(t) => Some(format!("t{t:?}")),
                    ExprKind::Number { value, unit } => Some(format!("n{value}{unit:?}")),
                    _ => None,
                },
                hir::Pattern::Wildcard | hir::Pattern::Error => None,
            }
        };
        let mut seen: Vec<(String, Span)> = Vec::new();
        let mut wildcard: Option<Span> = None;
        let file = self.file();
        for (p, span) in patterns {
            if let Some(w) = wildcard {
                self.error(
                    "check::unreachable_arm",
                    "this arm can never match",
                    *span,
                    "after `_`",
                )
                .add_secondary(file, w, "`_` matches everything first")
                .help = Some("move `_` to the last arm, or remove this one".into());
                continue;
            }
            if matches!(p, hir::Pattern::Wildcard) {
                wildcard = Some(*span);
                continue;
            }
            let Some(k) = key(p) else { continue };
            if let Some((_, first)) = seen.iter().find(|(s, _)| *s == k) {
                let first = *first;
                self.error(
                    "check::unreachable_arm",
                    "this arm can never match",
                    *span,
                    "matched by an earlier arm",
                )
                .add_secondary(file, first, "already matched here")
                .help = Some("remove the repeated arm, or merge their bodies".into());
            } else {
                seen.push((k, *span));
            }
        }
    }

    // -----------------------------------------------------------------------
    // Places

    /// Whether `e` can be assigned (or bound with `<->`).
    pub(crate) fn writable(&self, e: &hir::Expr) -> Result<(), NotWritable> {
        self.writable_place(e, true)
    }

    /// `whole`: `e` is the whole target, not the base of a field or index
    /// in it. A settings record is written field by field only: what a
    /// whole-record write would mean against its TOML file (overlay, file
    /// and defaults merge per field) is undefined.
    fn writable_place(&self, e: &hir::Expr, whole: bool) -> Result<(), NotWritable> {
        match &e.kind {
            ExprKind::Def(d) => {
                let def = &self.defs[d.0 as usize];
                match def.kind {
                    DefKind::State => Ok(()),
                    DefKind::Settings if whole => {
                        let field = match &def.ty {
                            Ty::Record(r) => self.types.record(*r).fields.first(),
                            _ => None,
                        };
                        Err(NotWritable::SettingsRecord {
                            name: def.name.clone(),
                            field: field.map_or_else(|| "field".into(), |f| f.name.clone()),
                        })
                    }
                    DefKind::Settings => Ok(()),
                    DefKind::Let => Err(NotWritable::Let(def.name.clone())),
                    _ => Err(NotWritable::Other),
                }
            }
            ExprKind::Local(l) => {
                let local = &self.locals[l.0 as usize];
                match local.kind {
                    LocalKind::Param => Err(NotWritable::Param(local.name.clone())),
                    LocalKind::Let => Err(NotWritable::Let(local.name.clone())),
                    _ => Err(NotWritable::Local(local.name.clone())),
                }
            }
            ExprKind::Field { base, name, .. } => {
                if base.ty.is_error() {
                    // Already reported.
                    return Ok(());
                }
                if let ExprKind::Node(_) = base.kind {
                    return Err(NotWritable::BoundProp(name.clone()));
                }
                if name == crate::schema::READY
                    && self.is_service_expr(base)
                    && let Ty::Record(r) = base.ty.non_null()
                {
                    return Err(NotWritable::ReadOnlyField {
                        owner: self.types.record(*r).name.clone(),
                        field: name.clone(),
                    });
                }
                let rec = match base.ty.non_null() {
                    Ty::Record(r) => Some(self.types.record(*r)),
                    _ => None,
                };
                match rec.and_then(|r| r.field(name).map(|f| (r, f))) {
                    Some((_, f)) if f.rw => self.rw_root(base, name),
                    Some((r, _)) if matches!(r.origin, crate::ty::Origin::User(..)) => {
                        // A plain record: writable through the state
                        // holding it.
                        self.writable_place(base, false)
                    }
                    Some((r, _)) => Err(NotWritable::ReadOnlyField {
                        owner: r.name.clone(),
                        field: name.clone(),
                    }),
                    // An unknown field, already reported.
                    None if e.ty.is_error() => Ok(()),
                    None => Err(NotWritable::Other),
                }
            }
            ExprKind::Index { base, .. } => self.writable_place(base, false),
            ExprKind::Node(_) => Err(NotWritable::BoundProp("self".into())),
            ExprKind::Error => Ok(()),
            _ => Err(NotWritable::Other),
        }
    }

    /// Whether an item of a service's keyed list (a schema record with a
    /// key): writes below it go to the service by the item's key.
    pub(crate) fn is_service_item(&self, ty: &Ty) -> bool {
        match ty.non_null() {
            Ty::Record(r) => {
                let def = self.types.record(*r);
                def.key.is_some() && !def.handle && matches!(def.origin, crate::ty::Origin::Schema)
            }
            _ => false,
        }
    }

    /// An `rw` field `field` of `base`: written through the service it
    /// starts at (`audio.sink.volume`), through an item of a service's
    /// keyed list (`s.volume` for `s` in `audio.sinks`, `audio.sinks[0]
    /// .volume`: the service finds the item by its key), through a
    /// config-declared service (`ppd.profile`), or in `state`
    /// or a settings file. Reached any other way, the write would go
    /// nowhere.
    fn rw_root(&self, base: &hir::Expr, field: &str) -> Result<(), NotWritable> {
        let mut cur = base;
        loop {
            if self.is_service_item(&cur.ty) {
                return Ok(());
            }
            match &cur.kind {
                ExprKind::Service(_) | ExprKind::Error => return Ok(()),
                // A config's own service (`service ppd from dbus …`):
                // written through that service, as a builtin one is.
                ExprKind::Def(d) if matches!(self.defs[d.0 as usize].kind, DefKind::Service(_)) => {
                    return Ok(());
                }
                ExprKind::Def(_) => return self.writable_place(cur, false),
                ExprKind::Field { base, .. } | ExprKind::Index { base, .. } => cur = base,
                _ if cur.ty.is_error() => return Ok(()),
                _ => return Err(NotWritable::Unrooted(field.to_string())),
            }
        }
    }

    /// Reports a write to something that cannot be written. `verb` is
    /// "assign" or "bind".
    pub(crate) fn not_writable(&mut self, why: NotWritable, span: Span, verb: &str) {
        let (code, msg, label, help) = match why {
            NotWritable::Let(n) => (
                "check::assign_to_let",
                format!("cannot {verb} `{n}`: it is a `let`"),
                "derived, read-only".to_string(),
                format!("a `let` follows its expression; to {verb} it, make it `state {n} = …`"),
            ),
            NotWritable::Param(n) => (
                "check::assign_to_prop",
                format!("cannot {verb} `{n}`: it is a parameter, bound by the caller"),
                "a bound prop".to_string(),
                format!(
                    "assigning would cut the binding; keep a `state` here and {verb} that, or change what the caller passes"
                ),
            ),
            NotWritable::BoundProp(n) if n == "self" => (
                "check::assign_to_prop",
                format!("cannot {verb} `self`: it is the element"),
                "the element itself".to_string(),
                "bind a prop to a `state` (`opacity: v`) and assign the state instead".to_string(),
            ),
            NotWritable::BoundProp(n) => (
                "check::assign_to_prop",
                format!("cannot {verb} `{n}`: props are bindings"),
                "a bound prop".to_string(),
                format!("bind the prop to a `state` (`{n}: v`) and assign the state instead"),
            ),
            NotWritable::SettingsRecord { name, field } => (
                "check::read_only",
                format!("cannot {verb} the whole settings record `{name}`"),
                "a settings file".to_string(),
                format!("{verb} a field: `{name}.{field} = …`"),
            ),
            NotWritable::ReadOnlyField { owner, field } => (
                "check::read_only",
                format!("cannot {verb} `{field}`: `{owner}` does not mark it `rw`"),
                "read-only".to_string(),
                "only `state`, settings fields and `rw` service fields can be written".to_string(),
            ),
            NotWritable::Local(n) => (
                "check::read_only",
                format!("cannot {verb} `{n}`"),
                "read-only".to_string(),
                "only `state`, settings fields and `rw` service fields can be written".to_string(),
            ),
            NotWritable::Unrooted(f) => (
                "check::read_only",
                format!("cannot {verb} `{f}` here: it is not reached from a `state`, a service or an item of a service's list"),
                "nothing to write to".to_string(),
                "write it where it lives: `prefs.compact = …`, `audio.sink.volume = …`, or `s.volume = …` for `s` in `audio.sinks`".to_string(),
            ),
            NotWritable::Other => (
                "check::read_only",
                format!("cannot {verb} this"),
                "not a writable place".to_string(),
                "only `state`, settings fields and `rw` service fields can be written".to_string(),
            ),
        };
        self.error(code, msg, span, label).help = Some(help);
    }

    /// Whether `e` reads anything that can change (for `on change`).
    pub(crate) fn is_reactive(&self, e: &hir::Expr) -> bool {
        use ExprKind as K;
        match &e.kind {
            K::Def(d) => match self.defs[d.0 as usize].kind {
                DefKind::State | DefKind::Settings | DefKind::Service(_) => true,
                // A `let` changes when what it reads does (checked
                // before it is read, so this does not recurse).
                DefKind::Let => !self.constant_lets.contains(d),
                DefKind::Component
                | DefKind::Surface(_)
                | DefKind::Fn
                | DefKind::Enum(_)
                | DefKind::Type(_)
                | DefKind::Tokens
                | DefKind::Keyframes => false,
                // (lockmon) `rec.running`: its commands start and end.
                DefKind::Action => true,
            },
            K::Value(v) => v != "pi",
            K::Service(_) | K::Node(_) | K::Token(_) | K::Error => true,
            K::Local(l) => !matches!(self.locals[l.0 as usize].kind, LocalKind::Channel),
            K::Number { .. } | K::Text(_) | K::Color(_) | K::Bool(_) | K::Null => false,
            K::Variant(..) | K::EnumType(_) => false,
            K::Field { base, .. } => self.is_reactive(base),
            K::Index { base, index } => self.is_reactive(base) || self.is_reactive(index),
            K::Call { callee, args } => {
                let c = match callee {
                    Callee::Method { receiver, .. } => self.is_reactive(receiver),
                    Callee::Value(f) => self.is_reactive(f),
                    _ => false,
                };
                c || args.iter().any(|a| self.is_reactive(&a.value))
            }
            K::Unary { expr, .. } => self.is_reactive(expr),
            K::Binary { lhs, rhs, .. } => self.is_reactive(lhs) || self.is_reactive(rhs),
            K::Ternary { cond, then, else_ } => {
                self.is_reactive(cond) || self.is_reactive(then) || self.is_reactive(else_)
            }
            K::Match { scrutinee, arms } => {
                self.is_reactive(scrutinee) || arms.iter().any(|(_, a)| self.is_reactive(a))
            }
            K::List(items) | K::Commas(items) | K::Spaced(items) => {
                items.iter().any(|i| self.is_reactive(i))
            }
            K::Dict(entries) => entries
                .iter()
                .any(|(k, v)| self.is_reactive(k) || self.is_reactive(v)),
            K::Lambda { .. } => false,
        }
    }
}

/// A dictionary key written as a constant, as text that is equal for
/// equal keys (`3` and `3.0` alike, as the runtime keys them): `None` for
/// a computed key.
fn constant_key(h: &hir::Expr) -> Option<String> {
    match &h.kind {
        ExprKind::Number { value, unit: None } => Some(format!("n{value}")),
        ExprKind::Unary {
            op: UnaryOp::Neg,
            expr,
        } => match expr.kind {
            ExprKind::Number { value, unit: None } => Some(format!("n{}", -value)),
            _ => None,
        },
        ExprKind::Text(t) => Some(format!("t{t:?}")),
        ExprKind::Bool(b) => Some(format!("b{b}")),
        ExprKind::Variant(e, v) => Some(format!("v{}.{v}", e.0)),
        _ => None,
    }
}

/// A colour, paint, or a list or nullable of them.
fn colour_like(t: &Ty) -> bool {
    match t {
        Ty::Prim(Prim::Color | Prim::Paint) => true,
        Ty::Optional(t) | Ty::List(t, _) => colour_like(t),
        Ty::Tuple(ts) | Ty::Union(ts) => ts.iter().any(colour_like),
        _ => false,
    }
}

/// How deep overload attempts nest before the first overload that fits
/// the call's shape is taken without trying the others.
pub(crate) const MAX_SPECULATION: u32 = 2;

/// Whether a call's arguments fit an overload's parameters by shape alone:
/// every named argument names a parameter, a `from` argument is given
/// exactly when the overload takes one, the positional arguments fit and
/// every required parameter is filled.
fn shape_fits(sig: &FnSig, args: &[ast::Arg]) -> bool {
    let mut filled = vec![false; sig.params.len()];
    let has_from = sig.params.iter().any(|p| p.name == "from");
    let mut from = false;
    let mut positional = 0usize;
    for a in args {
        match &a.kind {
            ArgKind::Named(n) => {
                match sig
                    .params
                    .iter()
                    .position(|p| p.name == n.name && !p.variadic)
                {
                    Some(i) if !filled[i] => filled[i] = true,
                    _ => return false,
                }
            }
            ArgKind::From(_) => from = true,
            ArgKind::Positional => positional += 1,
        }
    }
    // `from x` needs a `from` parameter. Shape never fills `from`
    // positionally: a required one (`oklch(from c, …)`) must be given by
    // `from x` or `from: x`, which tells it from `oklch(l, c, h)`; a
    // defaulted one (`conic(from: 0, ...stops)`) only by name.
    let from_at = sig.params.iter().position(|p| p.name == "from");
    if from && !has_from {
        return false;
    }
    if from && let Some(i) = from_at {
        if filled[i] {
            return false;
        }
        filled[i] = true;
    }
    for (i, p) in sig.params.iter().enumerate() {
        if positional == 0 {
            break;
        }
        if Some(i) == from_at {
            continue;
        }
        if p.variadic {
            positional = 0;
            filled[i] = true;
        } else if !filled[i] {
            filled[i] = true;
            positional -= 1;
        }
    }
    positional == 0
        && sig
            .params
            .iter()
            .zip(&filled)
            .all(|(p, f)| *f || p.has_default || p.variadic)
}

fn accepts_int(t: &Ty) -> bool {
    match t {
        Ty::Prim(Prim::Int) => true,
        Ty::Optional(t) => accepts_int(t),
        Ty::Union(ts) => ts.iter().any(accepts_int),
        _ => false,
    }
}

/// The literal keywords that fit where `expected` goes: `true` and `false`
/// for a `bool`, `null` for a `T?`, and all three where nothing says what
/// goes there (`let on = ture`).
fn literal_keywords(expected: Option<&Ty>) -> &'static [&'static str] {
    fn fits(t: &Ty) -> (bool, bool) {
        match t {
            Ty::Error | Ty::Any => (true, true),
            Ty::Prim(Prim::Bool) => (true, false),
            Ty::Null => (false, true),
            Ty::Optional(t) => (fits(t).0, true),
            Ty::Union(ts) => ts
                .iter()
                .map(fits)
                .fold((false, false), |a, b| (a.0 || b.0, a.1 || b.1)),
            _ => (false, false),
        }
    }
    match expected.map_or((true, true), fits) {
        (true, true) => &["true", "false", "null"],
        (true, false) => &["true", "false"],
        (false, true) => &["null"],
        (false, false) => &[],
    }
}

/// What an unknown name's diagnostic offers: a replacement for the name
/// (a quick fix), or only a help line.
enum NameHint {
    Fix(String),
    Help(String),
}

/// The parameters of `sig` that `args` set: by name, by `from`, or by
/// position (in order, past the named ones).
fn given_args(sig: &FnSig, args: &[ast::Arg]) -> Vec<String> {
    let mut given: Vec<String> = args
        .iter()
        .filter_map(|a| match &a.kind {
            ArgKind::Named(n) => Some(n.name.clone()),
            ArgKind::From(_) => Some("from".to_string()),
            ArgKind::Positional => None,
        })
        .collect();
    let mut next = 0;
    for _ in args
        .iter()
        .filter(|a| matches!(a.kind, ArgKind::Positional))
    {
        while next < sig.params.len() && given.contains(&sig.params[next].name) {
            next += 1;
        }
        let Some(p) = sig.params.get(next) else { break };
        given.push(p.name.clone());
        if !p.variadic {
            next += 1;
        }
    }
    given
}

/// An empty `[]` whose type nothing gave yet (`[Error]`), alone or as
/// every branch of a `?:` or `match`: it takes its type from a sibling
/// branch (`ok ? [] : pkgs_of(r)`).
fn is_untyped_empty(h: &hir::Expr) -> bool {
    let unknown = matches!(&h.ty, Ty::List(e, _) if e.is_error());
    unknown
        && match &h.kind {
            ExprKind::List(items) => items.is_empty(),
            ExprKind::Ternary { then, else_, .. } => {
                is_untyped_empty(then) && is_untyped_empty(else_)
            }
            ExprKind::Match { arms, .. } => arms.iter().all(|(_, b)| is_untyped_empty(b)),
            _ => false,
        }
}

/// Gives the untyped empty branch `h` the type of its sibling `other`, as
/// if `[]` had been checked expecting it.
fn fill_empty_branch(h: &mut hir::Expr, other: &hir::Expr) {
    if is_untyped_empty(h) && !is_untyped_empty(other) {
        fill_empty(h, &other.ty);
    }
}

/// `[]` checked against `ty` after the fact: a list of `ty`'s items, or
/// the empty dictionary. Any other type leaves it as is, so the branches'
/// mismatch is still reported.
fn fill_empty(h: &mut hir::Expr, ty: &Ty) {
    if !is_untyped_empty(h) {
        return;
    }
    let filled = match ty.non_null() {
        Ty::List(e, _) if !e.is_error() => Ty::list((**e).clone()),
        Ty::Dict(..) => ty.non_null().clone(),
        _ => return,
    };
    match &mut h.kind {
        ExprKind::List(_) => {
            if matches!(filled, Ty::Dict(..)) {
                h.kind = ExprKind::Dict(Vec::new());
            }
        }
        ExprKind::Ternary { then, else_, .. } => {
            fill_empty(then, &filled);
            fill_empty(else_, &filled);
        }
        ExprKind::Match { arms, .. } => {
            for (_, b) in arms {
                fill_empty(b, &filled);
            }
        }
        _ => return,
    }
    h.ty = filled;
}

/// `a, b or c` of labels already formatted.
fn join_or(quoted: &[String]) -> String {
    match quoted {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} or {last}", init.join(", ")),
    }
}

/// `a, b and c` of labels already formatted.
fn join_labels(quoted: &[String]) -> String {
    match quoted {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

/// The type of `a op b` on two numbers, or `None` when their units do not
/// combine: `arith`'s table, which a compound assignment (`x op= e`, that
/// is `x = x op e`) checks its result against too.
pub(super) fn arith_prim(op: BinaryOp, a: Prim, b: Prim) -> Option<Prim> {
    use Prim::*;
    let scalar = |p: Prim| p.is_scalar();
    match op {
        BinaryOp::Mul => match (a, b) {
            (Int, Int) => Some(Int),
            (x, y) if scalar(x) && scalar(y) => Some(Float),
            (x, d) | (d, x) if scalar(x) => Some(d),
            _ => None,
        },
        BinaryOp::Div => match (a, b) {
            (x, y) if scalar(x) && scalar(y) => Some(Float),
            (d, x) if scalar(x) => Some(d),
            (x, y) if x == y => Some(Float),
            _ => None,
        },
        // (review) What a percentage is of is not known here, so `100% - 20px`
        // has no value, and `n + 5%` on an `int` could mean 5 or 0.05 (beside
        // a `float` it is a [`fraction`] by now).
        BinaryOp::Add | BinaryOp::Sub | BinaryOp::Rem if (a == Percent) != (b == Percent) => None,
        _ => common_unit(a, b),
    }
}

/// What to write in place of a percentage added to something else.
pub(super) fn percent_help(a: Prim, b: Prim) -> Option<String> {
    let help = match (a, b) {
        (Prim::Int, Prim::Percent) | (Prim::Percent, Prim::Int) => {
            "write both as percentages (`100% - 20%`, `n * 1%`), or the whole number as a \
             `float` (`1.0 - p`)"
        }
        // Only a compound assignment: an operator has made them alike.
        (Prim::Percent, Prim::Float) => {
            "this holds a percentage, so what is added is one too: `5%`, or `n * 1%`"
        }
        (Prim::Length, Prim::Percent) | (Prim::Percent, Prim::Length) => {
            "what the percentage is of is not known here: to fill what is left, use `grow: 1`, \
             or `pad` on the parent"
        }
        _ => return None,
    };
    Some(help.into())
}

/// The unit two numbers are added, subtracted or compared in, or `None`
/// when their units never mix (spec.md 7.2): plain numbers are pixels and
/// degrees beside a length, angle or percentage, a length and a
/// percentage compare as written, and a duration goes only with a
/// duration.
fn common_unit(a: Prim, b: Prim) -> Option<Prim> {
    use Prim::*;
    match (a, b) {
        (Int, Int) => Some(Int),
        (x, y) if x.is_scalar() && y.is_scalar() => Some(Float),
        (x, y) if x == y => Some(x),
        // Plain numbers are pixels and degrees.
        (x @ (Length | Angle | Percent), y) | (y, x @ (Length | Angle | Percent))
            if y.is_scalar() =>
        {
            Some(x)
        }
        (Length, Percent) | (Percent, Length) => Some(Length),
        _ => None,
    }
}
