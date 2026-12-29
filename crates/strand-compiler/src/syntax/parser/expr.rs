//! Expressions, prop values, types, parameters and patterns.

use crate::diagnostic::Diagnostic;

use super::super::ast::*;
use super::super::lexer::split_number;
use super::super::span::Span;
use super::{K, Parser, TREE_KEYWORDS, Tok};

/// Binding power and associativity of binary operators (higher binds
/// tighter). See `docs/grammar.md`, "Expressions".
fn binary_op(kind: K) -> Option<(BinaryOp, u8, bool)> {
    Some(match kind {
        K::QuestionQuestion => (BinaryOp::Coalesce, 1, true),
        K::OrOr => (BinaryOp::Or, 2, false),
        K::AndAnd => (BinaryOp::And, 3, false),
        K::EqEq => (BinaryOp::Eq, 4, false),
        K::BangEq => (BinaryOp::Ne, 4, false),
        K::Lt => (BinaryOp::Lt, 5, false),
        K::LtEq => (BinaryOp::Le, 5, false),
        K::Gt => (BinaryOp::Gt, 5, false),
        K::GtEq => (BinaryOp::Ge, 5, false),
        K::Plus => (BinaryOp::Add, 6, false),
        K::Minus => (BinaryOp::Sub, 6, false),
        K::Star => (BinaryOp::Mul, 7, false),
        K::Slash => (BinaryOp::Div, 7, false),
        K::Percent => (BinaryOp::Rem, 7, false),
        _ => return None,
    })
}

const COMPARE: u8 = 5;

/// Tokens that need something after them: a line ending in one reads its
/// right-hand side from the next line (`docs/grammar.md`, rule 4).
pub(crate) fn demands_operand(kind: K) -> bool {
    binary_op(kind).is_some()
        || matches!(
            kind,
            K::TwoWay
                | K::Tilde
                | K::Comma
                | K::Question
                | K::Colon
                | K::Eq
                | K::FatArrow
                | K::Bang
        )
}

/// Parses the text of a `#…` colour.
fn parse_color(hex: &str) -> Option<[u8; 4]> {
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let nib = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).ok().map(|v| v * 17);
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    match hex.len() {
        3 => Some([nib(0)?, nib(1)?, nib(2)?, 255]),
        4 => Some([nib(0)?, nib(1)?, nib(2)?, nib(3)?]),
        6 => Some([byte(0)?, byte(2)?, byte(4)?, 255]),
        8 => Some([byte(0)?, byte(2)?, byte(4)?, byte(6)?]),
        _ => None,
    }
}

/// Resolves escapes in a string token's text (quotes included).
fn unescape(raw: &str) -> String {
    let inner = raw.strip_prefix('"').unwrap_or(raw);
    let inner = inner.strip_suffix('"').unwrap_or(inner);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('0') => out.push('\0'),
            Some('u') => {
                let rest = chars.as_str();
                // (review) The `}` is looked for no further than the digits
                // go, or each `\u{` without one read the rest of the text.
                let decoded = rest
                    .strip_prefix('{')
                    .and_then(|r| {
                        let end = r.find(|c: char| !c.is_ascii_hexdigit())?;
                        r[end..].starts_with('}').then(|| &r[..end])
                    })
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok().map(|v| (hex.len(), v)))
                    .and_then(|(len, v)| char::from_u32(v).map(|c| (len, c)));
                match decoded {
                    Some((len, ch)) => {
                        out.push(ch);
                        chars = rest[len + 2..].chars();
                    }
                    None => out.push('u'),
                }
            }
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

impl Parser<'_> {
    pub(crate) fn error_expr(&self) -> Expr {
        Expr {
            kind: ExprKind::Error,
            span: Span::at(self.prev_end()),
        }
    }

    /// The current token can start an expression.
    pub(crate) fn starts_expr(&self) -> bool {
        matches!(
            self.kind(),
            K::Ident
                | K::Dollar
                | K::Number
                | K::String
                | K::Hash
                | K::LParen
                | K::LBracket
                | K::Bang
                | K::Minus
        )
    }

    /// The current token can start another term of a space-separated group.
    fn starts_term(&self) -> bool {
        match self.kind() {
            K::Dollar | K::Number | K::String | K::Hash | K::LParen | K::LBracket => true,
            K::Ident => {
                let word = self.text(self.cur());
                self.nth_kind(1) != K::Colon && !TREE_KEYWORDS.contains(&word) && word != "else"
            }
            _ => false,
        }
    }

    /// A prop or token value: comma shorthand of space-separated groups.
    pub(crate) fn value(&mut self) -> Expr {
        let first = self.spaced();
        if !self.at(K::Comma) {
            return first;
        }
        let start = first.span.start;
        let mut items = vec![first];
        while self.eat(K::Comma).is_some() {
            items.push(self.spaced());
        }
        Expr {
            kind: ExprKind::Commas(items),
            span: self.finish(start),
        }
    }

    fn spaced(&mut self) -> Expr {
        let outer = self.value_level.replace(self.nl.len());
        let e = self.spaced_terms();
        self.value_level = outer;
        e
    }

    fn spaced_terms(&mut self) -> Expr {
        let first = self.expr();
        if !(self.same_line() && self.starts_term()) {
            return first;
        }
        let start = first.span.start;
        let mut terms = vec![first];
        while self.same_line() && self.starts_term() {
            let before = self.pos;
            if self.at(K::LParen) {
                self.spaced_call_hint(terms.last());
            }
            terms.push(self.expr());
            if self.pos == before {
                break;
            }
        }
        Expr {
            kind: ExprKind::Spaced(terms),
            span: self.finish(start),
        }
    }

    /// `bg: f (x)` is two values, `f` and `(x)`; warn when the first looks
    /// like something meant to be called.
    fn spaced_call_hint(&mut self, prev: Option<&Expr>) {
        let callee = match prev.map(|e| &e.kind) {
            Some(ExprKind::Name(id)) => id.name.clone(),
            Some(ExprKind::Field { name, .. }) => name.name.clone(),
            _ => return,
        };
        let paren = self.cur().span;
        self.diags.push(
            Diagnostic::warning(
                "syntax::spaced_call",
                format!("`{callee} (…)` is two values, not a call"),
            )
            .with_label(paren, "a separate value")
            .with_help(format!("to call `{callee}`, remove the space before `(`")),
        );
    }

    /// In a space-separated value, `0 -2px` (space before the sign, none
    /// after) could mean a negative term or a subtraction; it parses as a
    /// subtraction, so say so instead of silently changing the meaning.
    fn check_sign(&mut self, op: Tok) {
        if self.value_level != Some(self.nl.len()) || !op.ws_before || self.cur().ws_before {
            return;
        }
        let sign = self.text(op);
        let operand = self.text(self.cur());
        self.push_error(
            Diagnostic::error(
                "syntax::ambiguous_sign",
                format!("`{sign}{operand}` here is ambiguous"),
            )
            .with_label(
                op.span.to(self.cur().span),
                format!("this subtracts `{operand}` from the term before it"),
            )
            .with_help(if sign == "-" {
                format!(
                    "write `(-{operand})` for a separate term, \
                     or put a space after the sign (`- {operand}`) to subtract"
                )
            } else {
                // There is no unary `+`: a positive term is written bare.
                format!(
                    "write `{operand}` (no sign) for a separate term, \
                     or put a space after the sign (`+ {operand}`) to add"
                )
            }),
        );
    }

    /// A full expression, including lambdas.
    pub(crate) fn expr(&mut self) -> Expr {
        if !self.enter() {
            self.skip_group();
            return self.error_expr();
        }
        let e = if self.at_lambda() {
            self.lambda()
        } else {
            self.ternary()
        };
        self.leave();
        e
    }

    fn at_lambda(&self) -> bool {
        match self.kind() {
            K::Ident => self.nth_kind(1) == K::FatArrow,
            K::LParen => {
                // Only names, types and punctuation of a parameter list may
                // appear before `) =>`.
                for i in 1..512 {
                    match self.nth_kind(i) {
                        K::RParen => return self.nth_kind(i + 1) == K::FatArrow,
                        K::Ident
                        | K::Colon
                        | K::Comma
                        | K::LBracket
                        | K::RBracket
                        | K::Lt
                        | K::Gt
                        | K::Question
                        | K::Dot => {}
                        _ => return false,
                    }
                }
                false
            }
            _ => false,
        }
    }

    fn lambda(&mut self) -> Expr {
        let start = self.cur().span.start;
        let params = if self.at(K::Ident) {
            let name = self.ident("a parameter");
            vec![Param {
                span: name.span,
                name,
                ty: None,
                default: None,
            }]
        } else {
            self.params()
        };
        self.expect(K::FatArrow);
        let body = if self.at(K::LBrace) {
            LambdaBody::Block(self.stmt_block("the lambda body"))
        } else {
            LambdaBody::Expr(Box::new(self.expr()))
        };
        Expr {
            kind: ExprKind::Lambda { params, body },
            span: self.finish(start),
        }
    }

    fn ternary(&mut self) -> Expr {
        let (cond, height) = self.measured(|p| p.binary(0));
        if !self.at(K::Question) {
            return cond;
        }
        // The node sits one level above its condition; its branches are
        // parsed at its own level.
        self.node_fits(height);
        let start = cond.span.start;
        self.bump();
        let then = self.expr();
        let else_ = if self.expect(K::Colon).is_some() {
            self.expr()
        } else {
            self.error_expr()
        };
        Expr {
            kind: ExprKind::Ternary {
                cond: Box::new(cond),
                then: Box::new(then),
                else_: Box::new(else_),
            },
            span: self.finish(start),
        }
    }

    fn binary(&mut self, min: u8) -> Expr {
        let (mut lhs, mut height) = self.measured(Self::unary);
        // An error operand sits at the end of the previous token, which
        // may be before the current one: start the node at whichever is
        // first so children stay inside it.
        let start = lhs.span.start;
        let mut last_compare = false;
        // Each link of a left-associative chain deepens the tree, so it
        // counts toward the tree-depth limit, on top of the operand it
        // builds on; `height` is the height of `lhs`.
        while let Some((op, prec, right)) = binary_op(self.kind()) {
            // A line starting with a sign touching its operand (`-1 => b`,
            // `-y.f()`) starts a new item; `- 1` continues the line.
            if self.kind() == K::Minus && self.on_new_line() && !self.nth(1).ws_before {
                break;
            }
            if prec < min || !self.node_fits(height) {
                break;
            }
            let op_tok = self.bump();
            if matches!(op, BinaryOp::Add | BinaryOp::Sub) {
                self.check_sign(op_tok);
            }
            let chained = prec == COMPARE && last_compare;
            last_compare = prec == COMPARE;
            // The right operand hangs under the new node, beside `lhs`:
            // the node is as high as the higher of the two, plus one.
            let (rhs, rhs_height) = self.measured(|p| {
                if p.enter() {
                    let r = p.binary(if right { prec } else { prec + 1 });
                    p.leave();
                    r
                } else {
                    p.error_expr()
                }
            });
            height = (height + 1).max(rhs_height);
            if chained {
                let help = self.chain_help(&lhs, op_tok, &rhs);
                self.push_error(
                    Diagnostic::error(
                        "syntax::chained_comparison",
                        "comparisons cannot be chained",
                    )
                    .with_label(op_tok.span, "second comparison")
                    .with_help(help),
                );
            }
            lhs = Expr {
                kind: ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span: self.finish(start),
            };
        }
        lhs
    }

    /// The fix for `a < b < c`, in the user's own operands when they are
    /// short: `a < b && b < c`.
    fn chain_help(&self, lhs: &Expr, op: Tok, rhs: &Expr) -> String {
        let generic = "combine them with `&&`: `a < b && b < c`".to_string();
        let ExprKind::Binary { rhs: middle, .. } = &lhs.kind else {
            return generic;
        };
        let (first, middle, last) = (
            lhs.span.text(self.src),
            middle.span.text(self.src),
            rhs.span.text(self.src),
        );
        if middle.is_empty() || last.is_empty() || first.len() + middle.len() + last.len() > 60 {
            return generic;
        }
        let op = self.text(op);
        format!("combine them with `&&`: `{first} && {middle} {op} {last}`")
    }

    fn unary(&mut self) -> Expr {
        let start = self.cur().span.start;
        let op = match self.kind() {
            K::Bang => Some(UnaryOp::Not),
            K::Minus => Some(UnaryOp::Neg),
            K::Ident if self.at_kw("await") && self.nth_kind(1) != K::FatArrow => {
                Some(UnaryOp::Await)
            }
            _ => None,
        };
        let Some(op) = op else {
            return self.postfix();
        };
        self.bump();
        let expr = if self.enter() {
            let e = self.unary();
            self.leave();
            e
        } else {
            self.error_expr()
        };
        Expr {
            kind: ExprKind::Unary {
                op,
                expr: Box::new(expr),
            },
            span: self.finish(start),
        }
    }

    fn postfix(&mut self) -> Expr {
        let (mut e, mut height) = self.measured(Self::primary);
        let start = e.span.start;
        // Links count on top of the base (`(a.b.c).d`); arguments and
        // indices hang under their link, beside the base. `height` is the
        // height of `e`.
        loop {
            let link = matches!(self.kind(), K::Dot | K::QuestionDot)
                || (matches!(self.kind(), K::LParen | K::LBracket) && self.touching());
            if !link || !self.node_fits(height) {
                break;
            }
            height += 1;
            match self.kind() {
                K::Dot | K::QuestionDot => {
                    let optional = self.bump().kind == K::QuestionDot;
                    let name = self.field_name();
                    e = Expr {
                        kind: ExprKind::Field {
                            base: Box::new(e),
                            name,
                            optional,
                        },
                        span: self.finish(start),
                    };
                }
                K::LParen if self.touching() => {
                    let (args, args_height) = self.measured(Self::call_args);
                    height = height.max(args_height);
                    e = Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(e),
                            args,
                        },
                        span: self.finish(start),
                    };
                }
                K::LBracket if self.touching() => {
                    self.bump();
                    let (index, index_height) = self.measured(|p| {
                        p.with_nl(false, |p| {
                            let i = p.expr();
                            p.expect(K::RBracket);
                            i
                        })
                    });
                    height = height.max(index_height);
                    e = Expr {
                        kind: ExprKind::Index {
                            base: Box::new(e),
                            index: Box::new(index),
                        },
                        span: self.finish(start),
                    };
                }
                _ => break,
            }
        }
        e
    }

    /// A field name after `.`: a word, or digits (`x.0`). It must be on the
    /// same line: `audio.` at the end of a line is unfinished, and the next
    /// line is its own item.
    fn field_name(&mut self) -> Ident {
        if self.on_new_line() {
            self.expected("a field name");
            return Ident {
                name: String::new(),
                span: Span::at(self.prev_end()),
            };
        }
        let t = self.cur();
        if t.kind == K::Number && self.text(t).bytes().all(|b| b.is_ascii_digit()) {
            self.bump();
            return Ident {
                name: self.text(t).to_string(),
                span: t.span,
            };
        }
        self.ident("a field name")
    }

    pub(crate) fn primary(&mut self) -> Expr {
        if self.prev_kind().is_some_and(demands_operand) && self.dangling_at_line_end() {
            return self.error_expr();
        }
        let t = self.cur();
        let kind = match t.kind {
            K::Number => {
                self.bump();
                ExprKind::Number(self.number(t))
            }
            K::String => {
                self.bump();
                ExprKind::String(self.string_lit(t))
            }
            K::Hash => {
                self.bump();
                ExprKind::Color(self.color(t))
            }
            K::Dollar => return self.token_path(),
            K::Ident => match self.text(t) {
                "true" => {
                    self.bump();
                    ExprKind::Bool(true)
                }
                "false" => {
                    self.bump();
                    ExprKind::Bool(false)
                }
                "null" => {
                    self.bump();
                    ExprKind::Null
                }
                "match" if self.nth_kind(1) != K::FatArrow => {
                    let m = self.match_(&mut |p: &mut Self| p.expr());
                    ExprKind::Match(Box::new(m))
                }
                _ => ExprKind::Name(self.ident("a name")),
            },
            K::LParen => {
                self.bump();
                let inner = self.with_nl(false, |p| {
                    let e = p.expr();
                    p.expect(K::RParen);
                    e
                });
                ExprKind::Paren(Box::new(inner))
            }
            K::LBracket => {
                self.bump();
                self.with_nl(false, |p| p.bracket_items())
            }
            K::LBrace if self.braced_dict() => return self.braced_dict_literal(),
            _ => {
                self.expected("an expression");
                return self.error_expr();
            }
        };
        Expr {
            kind,
            span: self.finish(t.span.start),
        }
    }

    /// The items of `[ … ]` after its `[`: a list, or a dictionary when
    /// the first item is `key: value` (`docs/grammar.md`, `primary`). A
    /// ternary key has taken its own `:` by then (`[c ? a : b: v]`).
    fn bracket_items(&mut self) -> ExprKind {
        let open = self.prev_end().saturating_sub(1);
        if self.at(K::Colon) && self.nth_kind(1) == K::RBracket {
            // `[:]`: Swift's empty dictionary.
            self.bump();
            let close = self.bump();
            self.push_error(
                Diagnostic::error("syntax::dict_item", "an empty dictionary is `[]`")
                    .with_label(Span::new(open, close.span.end), "no `[:]` form")
                    .with_suggestion(Span::new(open, close.span.end), "[]"),
            );
            return ExprKind::Array(Vec::new());
        }
        let mut items = Vec::new();
        let mut entries = Vec::new();
        // Whether the first item was `key: value`.
        let mut dict = None;
        while !matches!(
            self.kind(),
            K::RBracket | K::Eof | K::LBrace | K::RBrace | K::Semi
        ) {
            let before = self.pos;
            let item = self.expr();
            let entry = self.at(K::Colon);
            let is_dict = *dict.get_or_insert(entry);
            if entry {
                self.bump();
                let value = self.expr();
                if is_dict {
                    entries.push((item, value));
                } else {
                    let first: Option<&Expr> = items.first();
                    let mut d = Diagnostic::error(
                        "syntax::dict_item",
                        "every item of a dictionary is `key: value`",
                    )
                    .with_label(item.span.to(value.span), "a `key: value` item in a list");
                    if let Some(f) = first {
                        d = d.with_secondary(f.span, "this item has no value, so this is a list");
                    }
                    self.push_error(d.with_help(
                        "give every item a value for a dictionary (`[k: v, …]`), or none for a list",
                    ));
                    items.push(item);
                }
            } else if is_dict {
                let first = entries
                    .first()
                    .map(|(k, v): &(Expr, Expr)| k.span.to(v.span));
                let mut d = Diagnostic::error(
                    "syntax::dict_item",
                    "every item of a dictionary is `key: value`",
                )
                .with_label(item.span, "this item has no value");
                if let Some(f) = first {
                    d = d.with_secondary(f, "a `key: value` item, so this is a dictionary");
                }
                self.push_error(d.with_help(
                    "give every item a value for a dictionary (`[k: v, …]`), or none for a list",
                ));
            } else {
                items.push(item);
            }
            if self.eat(K::Comma).is_none() || self.pos == before {
                break;
            }
        }
        self.expect(K::RBracket);
        if dict == Some(true) {
            ExprKind::Dict(entries)
        } else {
            ExprKind::Array(items)
        }
    }

    /// At a `{` where an expression starts: does it read as a dictionary
    /// written in braces (`{}`, `{"a": 1}`, `{low: 3s}`)? An expression
    /// never starts with `{`, so this only picks the message. In a prop
    /// value a name and `:` may be a sub-block's prop, so there only a
    /// quoted or number key counts.
    fn braced_dict(&self) -> bool {
        let in_value = self.value_level == Some(self.nl.len());
        match (self.nth_kind(1), self.nth_kind(2)) {
            (K::RBrace, _) => !in_value,
            (K::String | K::Number, K::Colon) => true,
            (K::Ident, K::Colon) => !in_value,
            _ => false,
        }
    }

    /// `{1: "a"}` where an expression starts: skipped whole, and reported
    /// with the bracketed form as its fix (decisions.md, dictionary).
    fn braced_dict_literal(&mut self) -> Expr {
        let start = self.cur().span.start;
        // The fix is offered only for a shape that can only be a
        // dictionary: every key quoted or a number (`{"a": 1}`, `{}`). A
        // name key (`{app: "a", label: "b"}`) may be a record meant JS's
        // way, so the help names both forms.
        let fits = self.braced_shape(false).plain_keys;
        self.skip_group();
        let span = self.finish(start);
        let d = Diagnostic::error("syntax::dict_braces", "dictionaries use brackets: `[k: v]`")
            .with_label(span, "braces hold a block, not a value");
        let d = if fits {
            bracketed_fix(
                d,
                span,
                self.src,
                "write it `[k: v, …]`; an empty one is `[]`",
            )
        } else {
            let inner = braced_inner(span, self.src).unwrap_or("k: v, …");
            d.with_help(format!(
                "a record is built by its type's name, `Name({inner})`; a dictionary is \
                 `[{inner}]`"
            ))
        };
        self.push_error(d);
        Expr {
            kind: ExprKind::Error,
            span,
        }
    }

    /// (dictionary) What stands directly inside the braces at `{`: how
    /// many `:` and how many `,` or `;`, and whether every key (the first
    /// token, and each after a `,` or `;`) is a quoted text or a number.
    /// In a type (`generic`) `<…>` nests as brackets do.
    fn braced_shape(&self, generic: bool) -> BracedShape {
        let mut depth = 0usize;
        let mut shape = BracedShape {
            colons: 0,
            separators: 0,
            plain_keys: true,
            type_key: false,
        };
        let mut at_key = true;
        for i in 1..256 {
            let k = self.nth_kind(i);
            if depth == 0 && at_key && k != K::RBrace {
                if i == 1 && k == K::Ident {
                    let name = self.text(self.nth(i));
                    shape.type_key = matches!(name, "int" | "text" | "path" | "bool")
                        || name.starts_with(char::is_uppercase);
                }
                shape.plain_keys &= matches!(k, K::String | K::Number);
                at_key = false;
            }
            match k {
                K::LBrace | K::LBracket | K::LParen => depth += 1,
                K::Lt if generic => depth += 1,
                K::Gt if generic => depth = depth.saturating_sub(1),
                K::RBracket | K::RParen => depth = depth.saturating_sub(1),
                K::RBrace if depth == 0 => return shape,
                K::RBrace => depth -= 1,
                K::Eof => return shape,
                K::Colon if depth == 0 => shape.colons += 1,
                K::Comma | K::Semi if depth == 0 => {
                    shape.separators += 1;
                    at_key = true;
                }
                _ => {}
            }
        }
        shape
    }

    /// At a `{` where a type starts: does it read as a dictionary type
    /// written in braces (`{int: text}`)? True when a `:` stands directly
    /// inside it before its `}`.
    fn braced_dict_type(&self) -> bool {
        let mut depth = 0usize;
        for i in 1..64 {
            match self.nth_kind(i) {
                K::LBrace | K::LBracket | K::LParen | K::Lt => depth += 1,
                K::RBracket | K::RParen | K::Gt => depth = depth.saturating_sub(1),
                K::RBrace | K::Eof => return false,
                K::Colon if depth == 0 => return true,
                _ => {}
            }
        }
        false
    }

    fn number(&mut self, t: Tok) -> Number {
        let (digits, suffix) = split_number(self.text(t));
        let value: f64 = digits.parse().unwrap_or(0.0);
        // Integers past 2^53 (and anything past f64) are not stored exactly.
        if !value.is_finite() || (!digits.contains('.') && value > 9_007_199_254_740_992.0) {
            self.push_error(
                Diagnostic::warning(
                    "syntax::number_precision",
                    format!("`{digits}` is too large to be stored exactly"),
                )
                .with_label(t.span, format!("this is read as {value:e}"))
                .with_help("numbers are 64-bit floats; whole numbers are exact up to 2^53"),
            );
        }
        Number {
            value,
            fraction: digits.contains('.'),
            unit: Unit::from_suffix(suffix),
        }
    }

    pub(crate) fn string_lit(&self, t: Tok) -> StringLit {
        StringLit {
            value: unescape(self.text(t)),
            span: t.span,
        }
    }

    fn color(&mut self, t: Tok) -> Color {
        let text = self.text(t);
        match parse_color(&text[1..]) {
            Some(rgba) => Color { rgba },
            None => {
                let mut d =
                    Diagnostic::error("syntax::bad_colour", format!("`{text}` is not a colour"))
                        .with_label(
                            t.span,
                            "colours are `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`",
                        );
                if !text[1..].bytes().all(|b| b.is_ascii_hexdigit()) {
                    d = d.with_help(
                        "an SVG selector such as `#needle { … }` goes at the start of an item",
                    );
                }
                self.push_error(d);
                Color {
                    rgba: [0, 0, 0, 255],
                }
            }
        }
    }

    /// `$a.b.2`; stops before a segment that is a method call.
    fn token_path(&mut self) -> Expr {
        let t = self.bump();
        let mut segments = vec![Ident {
            name: self.text(t)[1..].to_string(),
            span: Span::new(t.span.start + 1, t.span.end),
        }];
        loop {
            if !self.at(K::Dot) {
                break;
            }
            let seg = self.nth(1);
            if seg.nl_before && self.nl_significant() {
                break; // `$a.` ending a line: postfix reports it
            }
            let seg_ok = seg.kind == K::Ident
                || (seg.kind == K::Number && self.text(seg).bytes().all(|b| b.is_ascii_digit()));
            let call = self.nth_kind(2) == K::LParen && !self.nth(2).ws_before;
            if !seg_ok || call {
                break;
            }
            self.bump();
            let s = self.bump();
            segments.push(Ident {
                name: self.text(s).to_string(),
                span: s.span,
            });
        }
        let span = self.finish(t.span.start);
        self.check_kebab_token(span);
        Expr {
            kind: ExprKind::Token(TokenKey {
                dollar: true,
                segments,
                span,
            }),
            span,
        }
    }

    /// `$fg-muted` (touching `-` and word) is `$fg - muted`; token names
    /// are snake_case, so it was almost certainly meant as one name.
    fn check_kebab_token(&mut self, path: Span) {
        let (dash, word) = (self.cur(), self.nth(1));
        if dash.kind != K::Minus || dash.ws_before || word.kind != K::Ident || word.ws_before {
            return;
        }
        let written = format!("{}-{}", self.text_span(path), self.text(word));
        self.diags.push(
            Diagnostic::warning(
                "syntax::kebab_case",
                format!("`{written}` subtracts `{}` from a token", self.text(word)),
            )
            .with_label(path.to(word.span), "read as a subtraction")
            .with_help(format!(
                "names are snake_case: `{}`; or put spaces around `-` to subtract",
                written.replace('-', "_")
            )),
        );
    }

    fn text_span(&self, span: Span) -> &str {
        span.text(self.src)
    }

    /// `(args)` of a call or attribute; the current token is `(`.
    pub(crate) fn call_args(&mut self) -> Vec<Arg> {
        self.bump();
        self.with_nl(false, |p| {
            let mut args = Vec::new();
            while !matches!(
                p.kind(),
                K::RParen | K::Eof | K::LBrace | K::RBrace | K::Semi
            ) {
                let before = p.pos;
                args.push(p.arg());
                if p.eat(K::Comma).is_none() || p.pos == before {
                    break;
                }
            }
            p.expect(K::RParen);
            args
        })
    }

    fn arg(&mut self) -> Arg {
        let start = self.cur().span.start;
        let kind = if self.at(K::Ident) && self.nth_kind(1) == K::Colon {
            let name = self.ident("an argument name");
            self.bump();
            ArgKind::Named(name)
        } else if self.at_kw("from") && self.relative_source_follows() {
            ArgKind::From(self.bump().span)
        } else {
            ArgKind::Positional
        };
        let value = self.expr();
        let start = start.min(value.span.start);
        Arg {
            kind,
            value,
            span: self.finish(start),
        }
    }

    /// After `from` in an argument: does an expression follow (relative
    /// colour source), rather than `from` itself being the value?
    fn relative_source_follows(&self) -> bool {
        let next = self.nth(1);
        match next.kind {
            K::Ident | K::Dollar | K::Number | K::String | K::Hash | K::LBracket | K::Bang => true,
            K::LParen => next.ws_before,
            _ => false,
        }
    }

    /// `(name: Type = default, …)`; the current token is `(`.
    pub(crate) fn params(&mut self) -> Vec<Param> {
        self.bump();
        self.with_nl(false, |p| {
            let mut params = Vec::new();
            while p.at(K::Ident) {
                let start = p.cur().span.start;
                let name = p.ident("a parameter name");
                let ty = p.eat(K::Colon).map(|_| p.ty());
                let default = p.eat(K::Eq).map(|_| p.expr());
                params.push(Param {
                    name,
                    ty,
                    default,
                    span: p.finish(start),
                });
                if p.eat(K::Comma).is_none() {
                    break;
                }
            }
            p.expect(K::RParen);
            params
        })
    }

    /// `Name`, `[T]`, `Async<T>`, `T?`.
    pub(crate) fn ty(&mut self) -> Type {
        let start = self.cur().span.start;
        if !self.enter() {
            self.skip_group();
            return Type {
                kind: TypeKind::Error,
                span: Span::at(self.prev_end()),
            };
        }
        let mut ty = match self.kind() {
            K::LBracket => {
                self.bump();
                let kind = self.with_nl(false, |p| {
                    let t = p.ty();
                    let kind = if p.eat(K::Colon).is_some() {
                        TypeKind::Dict(Box::new(t), Box::new(p.ty()))
                    } else {
                        TypeKind::List(Box::new(t))
                    };
                    p.expect(K::RBracket);
                    kind
                });
                Type {
                    kind,
                    span: self.finish(start),
                }
            }
            K::LBrace if self.braced_dict_type() => {
                // `{K: V}` is a dictionary type; more than one field
                // (`{x: int, y: int}`), or one named as a field
                // (`{name: text}`), is a record type written TS's way,
                // which `[…]` would not fix.
                let shape = self.braced_shape(true);
                let fits = shape.colons == 1 && shape.separators == 0 && shape.type_key;
                self.skip_group();
                let span = self.finish(start);
                let d =
                    Diagnostic::error("syntax::dict_braces", "dictionaries use brackets: `[K: V]`")
                        .with_label(span, "braces hold a record's fields or a block, not a type");
                self.push_error(if fits {
                    bracketed_fix(d, span, self.src, "write it `[K: V]`")
                } else {
                    d.with_help(
                        "a record type is declared by its name, `type Name { x: int; y: int }`, \
                         and written `Name`; a dictionary type is `[K: V]`",
                    )
                });
                Type {
                    kind: TypeKind::Error,
                    span,
                }
            }
            K::Ident => {
                let mut path = vec![self.ident("a type")];
                while self.at(K::Dot) && self.nth_kind(1) == K::Ident {
                    self.bump();
                    path.push(self.ident("a type"));
                }
                let mut args = Vec::new();
                if self.at(K::Lt) {
                    self.bump();
                    self.with_nl(false, |p| {
                        loop {
                            args.push(p.ty());
                            if p.eat(K::Comma).is_none() {
                                break;
                            }
                        }
                        p.expect(K::Gt);
                    });
                }
                Type {
                    kind: TypeKind::Named { path, args },
                    span: self.finish(start),
                }
            }
            _ => {
                self.expected("a type");
                Type {
                    kind: TypeKind::Error,
                    span: Span::at(self.prev_end()),
                }
            }
        };
        while self.at(K::Question) && self.touching() {
            self.bump();
            ty = Type {
                kind: TypeKind::Optional(Box::new(ty)),
                span: self.finish(start),
            };
        }
        self.leave();
        ty
    }

    fn pattern(&mut self) -> Pattern {
        let start = self.cur().span.start;
        let t = self.cur();
        let kind = match t.kind {
            K::Ident if self.text(t) == "_" => {
                self.bump();
                PatternKind::Wildcard
            }
            K::Ident if !matches!(self.text(t), "true" | "false" | "null") => {
                let mut path = vec![self.ident("a pattern")];
                while self.at(K::Dot) {
                    self.bump();
                    path.push(self.ident("a variant name"));
                }
                PatternKind::Path(path)
            }
            K::Ident | K::Number | K::String | K::Hash | K::Minus => {
                PatternKind::Literal(self.unary())
            }
            _ => {
                self.expected_at_token("a pattern");
                PatternKind::Error
            }
        };
        Pattern {
            kind,
            span: self.finish(start),
        }
    }

    /// `match x { pat => body, … }` with arm bodies parsed by `arm_body`.
    pub(crate) fn match_<B>(&mut self, arm_body: &mut impl FnMut(&mut Self) -> B) -> Match<B> {
        self.bump(); // match
        let scrutinee = self.expr();
        let mut arms = Vec::new();
        let Some(open) = self.eat(K::LBrace) else {
            self.expected("`{` and the match arms");
            return Match {
                scrutinee,
                arms,
                arms_span: Span::at(self.prev_end()),
            };
        };
        if !self.enter() {
            return Match {
                scrutinee,
                arms,
                arms_span: self.finish(open.span.start),
            };
        }
        self.with_nl(true, |p| {
            loop {
                while p.eat(K::Comma).is_some() || p.eat(K::Semi).is_some() {}
                if p.block_ends(open, true) {
                    break;
                }
                let before = p.pos;
                let start = p.cur().span.start;
                let pattern = p.pattern();
                if p.pos == before {
                    // Not an arm at all (and reported): skip it.
                    p.skip_stray();
                    continue;
                }
                p.expect(K::FatArrow);
                let body = arm_body(p);
                let start = start.min(pattern.span.start);
                arms.push(Arm {
                    pattern,
                    body,
                    span: p.finish(start),
                });
                if p.pos == before {
                    p.skip_stray();
                    continue;
                }
                if !(p.at(K::Comma) || p.at_item_end()) {
                    p.expected("`,` or a line break between arms");
                    p.recover_line();
                }
            }
        });
        self.leave();
        Match {
            scrutinee,
            arms,
            arms_span: self.finish(open.span.start),
        }
    }
}

/// `d` with the fix for a braced dictionary at `span`: the same text in
/// brackets when it is on one line (`{1: "a"}` to `[1: "a"]`), otherwise
/// `help`.
fn bracketed_fix(mut d: Diagnostic, span: Span, src: &str, help: &str) -> Diagnostic {
    match braced_inner(span, src) {
        Some(t) => {
            d.suggest(span, format!("[{t}]"));
            d
        }
        None => d.with_help(help),
    }
}

/// What a `{ … }` on one line holds, trimmed.
fn braced_inner(span: Span, src: &str) -> Option<&str> {
    span.text(src)
        .strip_prefix('{')
        .and_then(|t| t.strip_suffix('}'))
        .filter(|t| !t.contains('\n'))
        .map(str::trim)
}

/// (dictionary) See `Parser::braced_shape`.
struct BracedShape {
    colons: usize,
    separators: usize,
    plain_keys: bool,
    /// The first key names a type: a builtin key type or a capitalised
    /// name (`{int: text}`, `{Urgency: int}`), not a field (`{name: text}`).
    type_key: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours() {
        assert_eq!(parse_color("7aa2f7"), Some([0x7a, 0xa2, 0xf7, 255]));
        assert_eq!(parse_color("fff"), Some([255, 255, 255, 255]));
        assert_eq!(parse_color("00000080"), Some([0, 0, 0, 0x80]));
        assert_eq!(parse_color("needle"), None);
        assert_eq!(parse_color("12345"), None);
    }

    #[test]
    fn escapes() {
        assert_eq!(unescape(r#""a\"b\n\u{2039}""#), "a\"b\n‹");
        assert_eq!(unescape(r#""bad \u{zz}""#), "bad u{zz}");
        // (review) Each looked for its `}` to the end of the text: over a
        // minute for these.
        let open = r"\u{1".repeat(200_000);
        assert_eq!(unescape(&format!("\"{open}\"")), "u{1".repeat(200_000));
    }
}
