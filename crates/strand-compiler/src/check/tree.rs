//! Trees: components, surfaces, elements and their props, `when`, `if`,
//! `for`, `match`, poses, `state`/`let` placement, keyframes and services.

use std::collections::HashSet;
use std::sync::Arc;

use super::collect::first_program;
use super::expr::path_text;
use super::{Checker, NodeCtx, TOP_KEYWORDS, TREE_KEYWORDS};
use crate::diagnostic::{Diagnostic, Suggestion};
use crate::hir::{self, DefId, DefKind, ElementKind, LocalKind, Node, Target};
use crate::schema::PropSchema;
use crate::source::FileId;
use crate::syntax::Span;
use crate::syntax::ast::{self, ItemKind};
use crate::ty::{FieldDef, FnSig, Origin, ParamSig, Prim, RecordDef, Ty};

/// (keyboard) Whether `on …` names an event of its element, the handlers a
/// `when` may hold (not `on change` or a service's event).
fn element_event(o: &ast::On) -> bool {
    matches!(&o.event, ast::Event::Named { path, .. } if path.len() == 1)
}

/// Why `persist` and settings files refuse a type.
const PLAIN_DATA_HELP: &str = "only plain data is stored: numbers, text, paths, colours, enums, and lists, dictionaries and records of those; for a node or a live item (a window, an app) store its key instead";

/// What a tree block may hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// A component's body: elements, state, handlers; no props.
    Component,
    /// An element's block. `root` for a surface or a list item's element,
    /// which may hold `state`.
    Element { root: bool },
    /// An `if`/`for`/`match` body. `list_item` for a `for` body.
    Children { list_item: bool },
    /// `when`, poses, selectors, keyframe stops: props only.
    Props,
    /// A component call's block: parameters and children for its `slot`.
    Call,
}

/// A prop as written: in a block, or the named head of an element
/// (`pages current: page`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct PropRef<'a> {
    pub name: &'a ast::Ident,
    pub two_way: Option<Span>,
    pub value: &'a ast::Expr,
    pub transition: Option<&'a ast::Expr>,
    pub block: Option<&'a ast::Block<ast::Item>>,
}

/// (M4) The props an `svg`'s `#id { … }` block takes: what render
/// applies to a layer (`media/svg.rs`).
const SVG_PART_PROPS: &[&str] = &["rotate", "scale", "x", "y", "opacity", "fill"];

impl<'a> PropRef<'a> {
    pub fn of(p: &'a ast::Prop) -> Self {
        Self {
            name: &p.name,
            two_way: p.two_way,
            value: &p.value,
            transition: p.transition.as_ref(),
            block: p.block.as_ref(),
        }
    }

    fn head(name: &'a ast::Ident, value: &'a ast::Expr) -> Self {
        Self {
            name,
            two_way: None,
            value,
            transition: None,
            block: None,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CallCtx {
    pub def: DefId,
    /// The call's node: its `id:` and handlers are its root element's.
    pub node: hir::NodeIdx,
    pub name: String,
    pub filled: Vec<bool>,
    /// The parameters the call sets anywhere (the positional argument,
    /// the head's named one and the props in its block).
    pub given: Vec<String>,
    pub has_slot: bool,
    pub reported_children: bool,
}

impl<'a> Checker<'a> {
    // -----------------------------------------------------------------------
    // Declarations with trees

    pub(super) fn component(&mut self, id: DefId, c: &'a ast::Component) -> hir::Component {
        let sig = self.comp_sigs.get(&id).cloned();
        let saved = self.ctx;
        self.ctx.component = Some(id);
        self.ctx.owner = Some(id);
        self.ctx.handler = false;
        self.ctx.prop = false;
        self.push_scope();
        let mut params = Vec::new();
        for (i, p) in c.params.iter().flatten().enumerate() {
            let ty = sig
                .as_ref()
                .and_then(|s| s.params.get(i))
                .map_or(Ty::Error, |p| p.ty.clone());
            self.shadows_builtin(&p.name, "parameter");
            let local = self.bind_local(&p.name.name, ty.clone(), p.name.span, LocalKind::Param);
            if let Some(q) = sig.as_ref().and_then(|s| s.params.get(i))
                && p.ty.is_none()
            {
                self.untyped_local(local, q.reads);
            }
            self.add_ref(p.name.span, Target::Local(local));
            // No type, no default and nothing inferred from callers (none
            // call it): an error where it is read. Callers that disagree
            // were reported at the parameter.
            if p.ty.is_none()
                && p.default.is_none()
                && ty.is_error()
                && !self.infer_failed.contains(&(id, i))
            {
                self.untyped.insert(local);
            }
            params.push(hir::Param {
                local,
                default: self.param_defaults.remove(&(id, i)),
            });
        }
        // (M6) `screen` is the screen of the bar the component is in,
        // read where no other `screen` is (spec.md 5.2).
        if !c.params.iter().flatten().any(|p| p.name.name == "screen")
            && let Some(ty) = self.bar_screen_ty()
        {
            let l = self.add_local("screen", ty, c.name.span, LocalKind::ElementScope);
            self.comp_screen.insert(id, l);
            self.screen_owner.insert(l, id);
        }
        let tokens = match self.comp_tokens.get(&id).cloned() {
            Some(entries) => self.token_defs(&entries),
            None => Vec::new(),
        };
        // A parameter and a body-level `state`/`let` share one block.
        for item in &c.body.items {
            let name = match &item.kind {
                ItemKind::State(s) => &s.name,
                ItemKind::Let(l) => &l.name,
                _ => continue,
            };
            if let Some(p) = c.params.iter().flatten().find(|p| p.name.name == name.name) {
                let file = self.file();
                self.error(
                    "check::redeclared",
                    format!("`{}` is declared twice", name.name),
                    name.span,
                    "declared again here",
                )
                .add_secondary(file, p.name.span, "a parameter of the component")
                .help = Some("rename one of them".into());
            }
        }
        self.collect_ids(&c.body.items);
        let (_, body) = self.tree_items(&c.body.items, Place::Component);
        self.pop_scope(); // ids
        self.pop_scope();
        self.ctx = saved;
        hir::Component {
            def: id,
            params,
            tokens,
            body,
            has_slot: sig.is_some_and(|s| s.has_slot),
            screen: None,
        }
    }

    pub(super) fn surface(
        &mut self,
        def: Option<DefId>,
        s: &'a ast::Surface,
        span: Span,
    ) -> hir::Surface {
        let kind = s.kind.name.clone();
        let schema = self.element_schema(&kind);
        let saved = self.ctx;
        self.ctx.owner = def;
        self.ctx.component = None;
        self.ctx.handler = false;
        self.ctx.prop = false;
        let node = self.new_node();
        self.add_ref(s.kind.span, Target::Element(kind.clone()));
        self.nodes.push(NodeCtx {
            idx: node,
            kind: kind.clone(),
            schema,
        });
        self.push_scope();
        let mut screen = None;
        if let Some(sc) = schema {
            let per_screen = per_screen(&kind, &s.body.items);
            for (n, t) in &sc.scope {
                // (flex) A panel's or OSD's `screen` only with a
                // `screens:` other than `focused`: one instance a monitor.
                if n == "screen" && !per_screen {
                    continue;
                }
                let l = self.bind_local(n, t.clone(), s.kind.span, LocalKind::ElementScope);
                if n == "screen" {
                    screen = Some(l);
                }
            }
        }
        self.collect_ids(&s.body.items);
        let id = self.root_id(&s.body.items, node);
        let first_ref = self.refs.len();
        let (props, children) = self.tree_items(&s.body.items, Place::Element { root: true });
        if kind == "lock" {
            self.lock_state_screen(&s.body.items, &children, screen, first_ref);
        }
        self.surface_props(&kind, &props, &children);
        if kind == "window" {
            self.window_open(&props, &children, s.kind.span);
        }
        self.effect_props(&props, &children);
        self.pop_scope();
        self.pop_scope();
        self.nodes.pop();
        self.ctx = saved;
        hir::Surface {
            def,
            element: hir::Element {
                node,
                kind: ElementKind::Builtin(kind),
                span,
                arg: None,
                id,
                props,
                children,
            },
        }
    }

    /// (window) `id: w` written on a top-level surface itself names the
    /// surface's root, read as any element's (`w.open`, a window's
    /// `w.maximized`, `w.maximize()`), across its whole body. Bound
    /// beside the ids `collect_ids` found in it; one of those with the
    /// same name is named twice.
    fn root_id(&mut self, items: &'a [ast::Item], node: hir::NodeIdx) -> Option<hir::LocalId> {
        let name = items.iter().find_map(|i| match &i.kind {
            ItemKind::Prop(p)
                if p.name.name == "id"
                    && let ast::ExprKind::Name(n) = &p.value.kind =>
            {
                Some(n)
            }
            _ => None,
        })?;
        if let Some(super::Binding::Local(prev)) = self.lookup_scope(&name.name)
            && matches!(self.locals[prev.0 as usize].kind, LocalKind::NodeId(_))
        {
            let (file, at) = (self.file(), self.locals[prev.0 as usize].span);
            self.error(
                "check::redeclared",
                format!("`id: {}` is used twice", name.name),
                name.span,
                "named again here",
            )
            .add_secondary(file, at, "first named here");
            return None;
        }
        let node_ty = self
            .types
            .find_schema_record("Node")
            .map_or(Ty::Error, Ty::Record);
        Some(self.bind_local(&name.name, node_ty, name.span, LocalKind::NodeId(node)))
    }

    /// (lockmon) `check::lock_state_screen`: a lock's `state`s are one for
    /// every monitor's instance, declared once above them, so a starting
    /// value that reads `screen` (each instance's own) or a `let` of the
    /// lock (declared per instance) has no one value to start from.
    fn lock_state_screen(
        &mut self,
        items: &'a [ast::Item],
        children: &[hir::Node],
        screen: Option<hir::LocalId>,
        first_ref: usize,
    ) {
        fn starts<'b>(items: &'b [ast::Item], out: &mut Vec<(&'b ast::Ident, Span)>) {
            for i in items {
                match &i.kind {
                    ItemKind::State(st) => {
                        if let ast::StateInit::Value { value, .. } = &st.init {
                            out.push((&st.name, value.span));
                        }
                    }
                    ItemKind::Element(e) => {
                        if let Some(b) = &e.block {
                            starts(&b.items, out);
                        }
                    }
                    _ => {}
                }
            }
        }
        fn lets(nodes: &[hir::Node], out: &mut Vec<DefId>) {
            for n in nodes {
                match n {
                    hir::Node::Let(l) => out.push(l.def),
                    hir::Node::Element(e) if !matches!(e.kind, ElementKind::Component(_)) => {
                        lets(&e.children, out)
                    }
                    _ => {}
                }
            }
        }
        let mut states = Vec::new();
        starts(items, &mut states);
        let mut own = Vec::new();
        lets(children, &mut own);
        self.lock_logic_screen(children, screen, &own);
        if states.is_empty() {
            return;
        }
        let file = self.file();
        let mut found = Vec::new();
        for (name, value) in states {
            let read = self.refs[first_ref.min(self.refs.len())..]
                .iter()
                .filter(|r| r.file == file)
                .filter(|r| r.span.start >= value.start && r.span.end <= value.end)
                .find_map(|r| match r.target {
                    Target::Local(l) if Some(l) == screen => Some("`screen`".to_string()),
                    Target::Def(d) if own.contains(&d) => Some(format!(
                        "`{}`, a `let` of the lock",
                        self.defs[d.0 as usize].name
                    )),
                    _ => None,
                });
            if let Some(what) = read {
                found.push((name.name.clone(), value, what));
            }
        }
        for (name, at, what) in found {
            self.error(
                "check::lock_state_screen",
                format!("the lock's `state {name}` cannot start from {what}"),
                at,
                "read once for every monitor",
            )
            .help = Some(
                "a lock's `state` is one for the lock on every monitor (so a password typed on \
                 one is typed on all): start it from a value, and read `screen` in props or a \
                 `let` instead"
                    .to_string(),
            );
        }
    }

    /// (lockmon) `check::lock_state_screen` for the lock's own logic: its
    /// timers and its `on change` and service handlers, in its body and
    /// its elements (where its `state`s are), run once for the lock, not
    /// once per monitor's instance (`instantiate::mount::lock_logic`),
    /// so they read nothing one monitor's instance has: `screen`, a
    /// `let` of the lock (`own`), an element of the lock (`self`, `hover`,
    /// an `id:` name) or `play` on one.
    fn lock_logic_screen(
        &mut self,
        children: &[hir::Node],
        screen: Option<hir::LocalId>,
        own: &[DefId],
    ) {
        fn logic<'b>(nodes: &'b [hir::Node], out: &mut Vec<(&'static str, &'b hir::Node)>) {
            for n in nodes {
                match n {
                    hir::Node::Handler(h) => match &h.event {
                        hir::Event::Element(_) => {}
                        hir::Event::Change { .. } => out.push(("`on change`", n)),
                        hir::Event::Service { .. } => out.push(("service handler", n)),
                    },
                    hir::Node::Timer(t) => out.push((
                        match t.kind {
                            hir::TimerKind::Every => "`every` timer",
                            hir::TimerKind::After => "`after` timer",
                        },
                        n,
                    )),
                    hir::Node::Element(e) if !matches!(e.kind, ElementKind::Component(_)) => {
                        logic(&e.children, out)
                    }
                    _ => {}
                }
            }
        }
        let mut found = Vec::new();
        logic(children, &mut found);
        let mut bad = Vec::new();
        for (what, n) in found {
            let read = |e: &hir::Expr| -> Option<(Span, String)> {
                match &e.kind {
                    hir::ExprKind::Local(l) if Some(*l) == screen => {
                        Some((e.span, "`screen`".to_string()))
                    }
                    hir::ExprKind::Local(l)
                        if matches!(self.locals[l.0 as usize].kind, LocalKind::NodeAlias(_)) =>
                    {
                        Some((e.span, "an element of the lock".to_string()))
                    }
                    hir::ExprKind::Node(_) => Some((e.span, "an element of the lock".to_string())),
                    hir::ExprKind::Def(d) if own.contains(d) => Some((
                        e.span,
                        format!("`{}`, a `let` of the lock", self.defs[d.0 as usize].name),
                    )),
                    _ => None,
                }
            };
            let hit = match n {
                hir::Node::Handler(h) => {
                    let head = match &h.event {
                        hir::Event::Change { targets, debounce } => targets
                            .iter()
                            .chain(debounce.iter())
                            .find_map(|e| super::lock::first_expr(e, &read)),
                        _ => None,
                    };
                    head.or_else(|| super::lock::first_in(&h.body, &read))
                }
                hir::Node::Timer(t) => super::lock::first_expr(&t.duration, &read)
                    .or_else(|| {
                        t.while_
                            .as_ref()
                            .and_then(|w| super::lock::first_expr(w, &read))
                    })
                    .or_else(|| super::lock::first_in(&t.body, &read)),
                _ => None,
            };
            if let Some(hit) = hit {
                bad.push((what, hit));
            }
        }
        for (what, (at, read)) in bad {
            self.error(
                "check::lock_state_screen",
                format!("the lock's {what} runs once for every monitor, so it cannot read {read}"),
                at,
                "one monitor's",
            )
            .help = Some(
                "a lock's timers and `on change` and service handlers run once for the lock, as \
                 its `state`s are one (so a counter steps once, not once per monitor): read \
                 `screen` and the lock's elements in props, a `let` or an element's own \
                 handler (`on key`, `on activate`) instead"
                    .to_string(),
            );
        }
    }

    /// Finds the `id:` names of a component or surface body, so they can be
    /// read anywhere in it, and binds them in a new scope. (M6) An `id:`
    /// in an element's `when` block is a conditional id: it names that
    /// element while the condition holds (one in a `for` copy names the
    /// copy whose condition holds), and the same name may be given in
    /// several `when`s; it cannot also be a plain id.
    fn collect_ids(&mut self, items: &'a [ast::Item]) {
        self.push_scope();
        /// A name, the element it names, and whether a `when` gives it.
        type Found<'b> = Vec<(&'b ast::Ident, Span, bool, &'b ast::Element)>;
        fn id_of(items: &[ast::Item]) -> Option<&ast::Ident> {
            items.iter().find_map(|p| match &p.kind {
                ItemKind::Prop(p)
                    if p.name.name == "id"
                        && let ast::ExprKind::Name(n) = &p.value.kind =>
                {
                    Some(n)
                }
                _ => None,
            })
        }
        fn walk<'b>(items: &'b [ast::Item], out: &mut Found<'b>) {
            for i in items {
                match &i.kind {
                    ItemKind::Element(e) => {
                        if let Some(b) = &e.block {
                            if let Some(n) = id_of(&b.items) {
                                out.push((n, i.span, false, e));
                            }
                            for w in &b.items {
                                if let ItemKind::When(w) = &w.kind
                                    && let Some(n) = id_of(&w.body.items)
                                {
                                    out.push((n, i.span, true, e));
                                }
                            }
                            walk(&b.items, out);
                        }
                    }
                    ItemKind::If(f) => walk_if(f, out),
                    ItemKind::For(f) => walk(&f.body.items, out),
                    ItemKind::Match(m) => {
                        for a in &m.arms {
                            match &a.body {
                                ast::ArmBody::Block(b) => walk(&b.items, out),
                                ast::ArmBody::Single(s) => walk(std::slice::from_ref(&**s), out),
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        fn walk_if<'b>(f: &'b ast::If<ast::Item>, out: &mut Found<'b>) {
            walk(&f.then.items, out);
            match &f.else_ {
                Some(ast::Else::If(i, _)) => walk_if(i, out),
                Some(ast::Else::Block(b)) => walk(&b.items, out),
                None => {}
            }
        }
        let mut found: Found<'a> = Vec::new();
        walk(items, &mut found);
        let node_ty = self
            .types
            .find_schema_record("Node")
            .map_or(Ty::Error, Ty::Record);
        // Plain ids first: a `when` naming one of them keeps the meaning
        // it had before conditional ids (none).
        let plain: Vec<(String, Span)> = found
            .iter()
            .filter(|(_, _, cond, _)| !cond)
            .map(|(n, _, _, _)| (n.name.clone(), n.span))
            .collect();
        // Name → where first named, and whether conditionally.
        let mut seen: Vec<(String, Span, bool)> = Vec::new();
        for (name, el_span, cond, element) in found {
            if cond {
                if seen.iter().any(|(n, _, was)| *n == name.name && *was) {
                    // Another `when` naming it: the same conditional id.
                    continue;
                }
                if let Some(what) = self.taken_name(&name.name, items, &plain) {
                    self.conditional_id_ignored(name, what, &plain);
                    continue;
                }
            } else if let Some((_, prev, _)) = seen.iter().find(|(n, _, _)| *n == name.name) {
                let (file, prev) = (self.file(), *prev);
                self.error(
                    "check::redeclared",
                    format!("`id: {}` is used twice", name.name),
                    name.span,
                    "named again here",
                )
                .add_secondary(file, prev, "first named here");
                continue;
            }
            seen.push((name.name.clone(), name.span, cond));
            let idx = self.new_node();
            let kind = if cond {
                LocalKind::NodeAlias(idx)
            } else {
                LocalKind::NodeId(idx)
            };
            let local = self.bind_local(&name.name, node_ty.clone(), name.span, kind);
            if !cond {
                self.ids.insert((self.module, el_span), (local, idx));
                self.id_elements.insert(idx, element);
            }
        }
    }

    /// (M6) What `name` already means where a conditional id would bind
    /// it (`None`: nothing). Before conditional ids, `when c { id: x }`
    /// loaded and did nothing (spec.md 14): a name that means something
    /// there keeps that meaning, and the `when`'s `id:` keeps doing
    /// nothing.
    fn taken_name(
        &self,
        name: &str,
        items: &[ast::Item],
        plain: &[(String, Span)],
    ) -> Option<String> {
        if plain.iter().any(|(n, _)| n == name) {
            return Some("the plain `id:` of another element here".into());
        }
        let declared_here = items.iter().any(|i| match &i.kind {
            ItemKind::State(s) => s.name.name == name,
            ItemKind::Let(l) => l.name.name == name,
            _ => false,
        });
        if declared_here || self.lookup_scope(name).is_some() {
            return Some("a name in scope here".into());
        }
        if self.file_scopes[self.module].contains_key(name) || self.globals.contains_key(name) {
            return Some("a declaration of this config".into());
        }
        if self.schema.services.contains_key(name)
            || self.schema.values.contains_key(name)
            || self.schema.functions.contains_key(name)
            || super::NODE_BOOLS.contains(&name)
            || name == "self"
        {
            return Some("a builtin name".into());
        }
        if let Some(e) = self.types.enums.iter().find(|e| e.variant(name).is_some()) {
            return Some(format!("a variant of `{}`", e.name));
        }
        if self.file_index.contains_key(name) {
            return Some("a file of this config".into());
        }
        None
    }

    /// Warns that a `when`'s `id:` names nothing, as before conditional
    /// ids, because its name already means `what`.
    fn conditional_id_ignored(
        &mut self,
        name: &ast::Ident,
        what: String,
        plain: &[(String, Span)],
    ) {
        let file = self.file();
        let d = self.warning(
            "check::conditional_id_ignored",
            format!(
                "this `id: {}` names nothing: `{}` is already {what}",
                name.name, name.name
            ),
            name.span,
            "this `id:` has no effect",
        );
        if let Some((_, at)) = plain.iter().find(|(n, _)| *n == name.name) {
            d.add_secondary(file, *at, "the plain id");
        }
        d.help = Some(format!(
            "a name given in `when` blocks names whichever element's condition holds, but only a name that means nothing else there; rename it (`id: current_{}`) to make it one",
            name.name
        ));
    }

    // -----------------------------------------------------------------------
    // Blocks

    pub(crate) fn tree_items(
        &mut self,
        items: &'a [ast::Item],
        place: Place,
    ) -> (Vec<hir::Prop>, Vec<Node>) {
        let mut out = (Vec::new(), Vec::new());
        if place == Place::Props {
            self.push_scope();
        } else {
            self.declare_block(items);
        }
        for item in items {
            if place == Place::Call && matches!(item.kind, ItemKind::Prop(_) | ItemKind::On(_)) {
                self.outside_block(|c| c.tree_item(item, place, &mut out));
            } else {
                self.tree_item(item, place, &mut out);
            }
        }
        self.pop_scope();
        out
    }

    /// (gallery) Runs `f` without the innermost scope, a component call's
    /// block: its `let`s are declared where the component's `slot` mounts
    /// what the block holds (later, more than once, or never), while the
    /// call's parameters and handlers run in the scope around the call.
    fn outside_block(&mut self, f: impl FnOnce(&mut Self)) {
        let block = self.scopes.pop().unwrap_or_default();
        let names = block.iter().map(|(n, _)| n.clone()).collect();
        let name = self.calls.last().map(|c| c.name.clone());
        let saved = std::mem::replace(&mut self.call_block, name.map(|c| (c, names)));
        f(self);
        self.call_block = saved;
        self.scopes.push(block);
    }

    /// One item of a tree block. Trees nest deeply, so this dispatcher and
    /// the per-kind functions below keep their frames small.
    #[inline(never)]
    fn tree_item(
        &mut self,
        item: &'a ast::Item,
        place: Place,
        out: &mut (Vec<hir::Prop>, Vec<Node>),
    ) {
        let span = item.span;
        if !matches!(item.kind, ItemKind::State(_) | ItemKind::Let(_)) {
            self.reset_attr(item);
        }
        let structural = matches!(
            item.kind,
            ItemKind::Element(_) | ItemKind::If(_) | ItemKind::For(_) | ItemKind::Match(_)
        );
        if structural {
            if place == Place::Props {
                let what = match &item.kind {
                    ItemKind::Element(e) => e.kind.name.as_str(),
                    ItemKind::If(_) => "if",
                    ItemKind::For(_) => "for",
                    _ => "match",
                };
                self.props_only(span, what);
                return;
            }
            self.child_allowed(place, span);
        }
        let node = match &item.kind {
            ItemKind::Prop(p) => {
                self.item_prop(p, span, place, &mut out.0);
                None
            }
            ItemKind::Element(e) => {
                self.element(e, span, place == Place::Children { list_item: true })
            }
            ItemKind::When(w) => {
                out.1.extend(self.item_when(w, span, place));
                None
            }
            ItemKind::If(i) => Some(Node::If(self.tree_if(i, span))),
            ItemKind::For(f) => Some(Node::For(self.tree_for(f, span))),
            ItemKind::Match(m) => Some(Node::Match(self.tree_match(m, span))),
            ItemKind::On(o) => self.item_on(o, span, place),
            ItemKind::Timer(t) => self.item_timer(t, span, place),
            ItemKind::Pose(p) => self.item_pose(p, span, place),
            ItemKind::Slot => self.item_slot(span, place),
            ItemKind::Set(b) => self.item_set(b, span, place),
            ItemKind::Selector(s) => self.item_selector(s, span, place),
            ItemKind::Play(e) => self.item_play(e, span, place),
            ItemKind::State(s) => self.item_state(s, span, place),
            ItemKind::Let(l) => self.item_let(l, span, place),
            // Declarations here were reported by the parser.
            _ => None,
        };
        out.1.extend(node);
    }

    #[inline(never)]
    fn item_prop(
        &mut self,
        p: &'a ast::Prop,
        span: Span,
        place: Place,
        props: &mut Vec<hir::Prop>,
    ) {
        match place {
            Place::Element { .. } | Place::Props => {
                props.push(self.node_prop(PropRef::of(p), span))
            }
            Place::Call => props.extend(self.call_prop(PropRef::of(p), span)),
            Place::Component | Place::Children { .. } => {
                let where_ = if place == Place::Component {
                    "a component's body"
                } else {
                    "an `if`, `for` or `match` body"
                };
                self.error(
                    "check::misplaced",
                    format!("props cannot go directly in {where_}"),
                    p.name.span,
                    "not on an element",
                )
                .help = Some(if place == Place::Component {
                    "put it on an element: `row { … }`".to_string()
                } else {
                    "to style conditionally use `when cond { … }`; to choose children use `if`"
                        .to_string()
                });
                let saved = self.ctx;
                self.ctx.prop = true;
                self.expr(&p.value, None);
                self.ctx = saved;
            }
        }
    }

    #[inline(never)]
    fn item_when(&mut self, w: &'a ast::When, span: Span, place: Place) -> Vec<Node> {
        if !self.node_needed(place, "`when`", span) {
            return Vec::new();
        }
        let cond = self.expect(&w.cond, &Ty::BOOL, "`when`");
        // (keyboard) An element's handlers may sit here too, and come out
        // beside the `when` carrying its condition, so what walks handlers
        // and conditions needs no new case.
        let mut handlers = Vec::new();
        let mut out = (Vec::new(), Vec::new());
        for item in &w.body.items {
            match &item.kind {
                ItemKind::On(o) if element_event(o) => {
                    self.reset_attr(item);
                    let h = self.item_on(o, item.span, place);
                    handlers.extend(h.map(|n| match n {
                        Node::Handler(h) => Node::Handler(hir::Handler {
                            when: Some(cond.clone()),
                            ..h
                        }),
                        n => n,
                    }));
                }
                _ => self.tree_item(item, Place::Props, &mut out),
            }
        }
        let props = out.0;
        self.duplicate_props(&props);
        let mut nodes = vec![Node::When(hir::When { cond, props, span })];
        nodes.append(&mut handlers);
        nodes
    }

    #[inline(never)]
    fn item_on(&mut self, o: &'a ast::On, span: Span, place: Place) -> Option<Node> {
        if place == Place::Props {
            self.not_here(place, span, "handlers");
            return None;
        }
        if place == Place::Call {
            // (M6) A handler on a call is its root element's: checked
            // against that element's events, run in the caller's scope.
            let call = self.calls.last()?.clone();
            let Some((kind, schema)) = self.call_root(call.def) else {
                self.no_call_root(span, "a handler");
                return None;
            };
            self.nodes.push(NodeCtx {
                idx: call.node,
                kind,
                schema: Some(schema),
            });
            let h = self.handler(o, span);
            self.nodes.pop();
            return h.map(Node::Handler);
        }
        let h = self.handler(o, span)?;
        // (keyboard) An `if`, `for` or `match` body mounts with no element,
        // so an element's handler there would never run.
        if matches!(h.event, hir::Event::Element(_)) && matches!(place, Place::Children { .. }) {
            self.error(
                "check::misplaced",
                "an element's handler belongs directly on its element",
                span,
                "in an `if`, `for` or `match` body, it would never run",
            )
            .help = Some(
                "put it on the element, in a `when` to turn it on and off: `when view != home { on click { … } }`; or on an element in this body"
                    .into(),
            );
        }
        Some(Node::Handler(h))
    }

    #[inline(never)]
    fn item_timer(&mut self, t: &'a ast::Timer, span: Span, place: Place) -> Option<Node> {
        if matches!(place, Place::Props | Place::Call) {
            self.not_here(place, span, "timers");
            return None;
        }
        Some(Node::Timer(self.timer(t, span)))
    }

    #[inline(never)]
    fn item_pose(&mut self, p: &'a ast::Pose, span: Span, place: Place) -> Option<Node> {
        if place == Place::Call {
            self.not_here(place, span, "poses");
            return None;
        }
        if !self.node_needed(place, "a pose", span) {
            return None;
        }
        self.pose_transitions(&p.body.items, p.kind);
        let (props, _) = self.tree_items(&p.body.items, Place::Props);
        Some(Node::Pose(hir::Pose {
            kind: p.kind,
            props,
            span,
        }))
    }

    /// (pose-transition) A `~` in a pose block is an error: a pose is
    /// where its node moves from (or to), and each prop moves along its
    /// own `~` (design.md "Springs everywhere": "Override per prop with
    /// `~`"), so a second curve there was parsed and never read. The fix
    /// takes it out; the help says where it goes (decisions.md
    /// pose-transition).
    fn pose_transitions(&mut self, items: &'a [ast::Item], kind: hir::PoseKind) {
        let pose = match kind {
            hir::PoseKind::Enter => "enter",
            hir::PoseKind::Exit => "exit",
        };
        for item in items {
            if let ItemKind::Prop(q) = &item.kind
                && let Some(t) = &q.transition
            {
                self.pose_transition(&q.name.name, q.value.span, t.span, Some(pose));
            }
        }
    }

    /// The error of [`Self::pose_transitions`], and of a `~` on `enter:`
    /// or `exit:` itself (`pose: None`), whose preset moves props along
    /// their own curves too.
    fn pose_transition(&mut self, name: &str, value: Span, curve: Span, pose: Option<&str>) {
        let (message, help) = match pose {
            Some(pose) => (
                format!("a pose takes no `~`: `{name}` moves along its own"),
                format!(
                    "put the curve on the node's own `{name}`: `{name}: <its value> ~ <curve>; {pose} {{ {name}: … }}`"
                ),
            ),
            None => (
                format!(
                    "`{name}` takes no `~`: the props its pose moves each move along their own"
                ),
                format!(
                    "put the curve on the props the pose moves, such as `opacity: 1 ~ <curve>; {name}: …`"
                ),
            ),
        };
        let d = self.error("check::pose_transition", message, curve, "never read");
        d.help = Some(help);
        d.add_suggestion(Span::new(value.end, curve.end), "");
        if let Some(f) = d.suggestions.last_mut() {
            f.title = Some("Remove the `~`".into());
        }
    }

    #[inline(never)]
    fn item_slot(&mut self, span: Span, place: Place) -> Option<Node> {
        if self.ctx.component.is_none() || place == Place::Props {
            self.error(
                "check::misplaced",
                "`slot` belongs in a component's tree",
                span,
                "no component here",
            )
            .help = Some("a component renders the children its caller passes at `slot`".into());
            return None;
        }
        Some(Node::Slot(span))
    }

    #[inline(never)]
    fn item_set(
        &mut self,
        b: &'a ast::Block<ast::TokenEntry>,
        span: Span,
        place: Place,
    ) -> Option<Node> {
        if place == Place::Props {
            self.props_only(span, "set");
            return None;
        }
        Some(Node::Set(self.set_block(b), span))
    }

    #[inline(never)]
    fn item_selector(&mut self, s: &'a ast::Selector, span: Span, place: Place) -> Option<Node> {
        let ok = self
            .nodes
            .last()
            .and_then(|n| n.schema)
            .is_some_and(|s| s.flags.selectors)
            && place == Place::Element { root: false };
        if !ok {
            self.error(
                "check::misplaced",
                format!("`#{}` selects a part of an `svg`", s.name.name),
                s.name.span,
                "not inside an `svg`",
            );
            return None;
        }
        let (props, _) = self.tree_items(&s.body.items, Place::Props);
        // A layer takes only what render applies to it (builtin.schema's
        // `svg`); the rest of the `svg`'s props would do nothing there.
        for p in props
            .iter()
            .filter(|p| !SVG_PART_PROPS.contains(&p.name.as_str()))
        {
            self.error(
                "check::svg_part_prop",
                format!("`#{}` cannot take `{}`", s.name.name, p.name),
                p.span,
                "not a prop of an svg layer",
            )
            .help = Some(format!(
                "an svg layer takes {}",
                SVG_PART_PROPS
                    .iter()
                    .map(|n| format!("`{n}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        Some(Node::Selector(hir::Selector {
            node: self.new_node(),
            name: s.name.name.clone(),
            props,
            span,
        }))
    }

    #[inline(never)]
    fn item_play(&mut self, e: &'a ast::Expr, span: Span, place: Place) -> Option<Node> {
        if place == Place::Props {
            self.props_only(span, "play");
            return None;
        }
        Some(Node::Play(self.play_target(e)))
    }

    #[inline(never)]
    fn item_state(&mut self, s: &'a ast::State, span: Span, place: Place) -> Option<Node> {
        if place == Place::Props {
            self.props_only(span, "state");
            return None;
        }
        let allowed = matches!(
            place,
            Place::Component | Place::Element { root: true } | Place::Children { list_item: true }
        );
        if !allowed {
            let on = self
                .nodes
                .last()
                .map_or("here".to_string(), |n| format!("on a `{}`", n.kind));
            self.error(
                "check::state_placement",
                "`state` lives on components, surfaces and list items",
                s.name.span,
                format!("not {on}"),
            )
            .help = Some(
                "move it up to the component (or surface), or into the `for` body it belongs to"
                    .into(),
            );
        }
        let id = *self.item_defs.get(&(self.module, s.name.span))?;
        match self.take_done(id) {
            Some(super::DoneHir::State(st)) => Some(Node::State(st)),
            _ => None,
        }
    }

    #[inline(never)]
    fn item_let(&mut self, l: &'a ast::Let, span: Span, place: Place) -> Option<Node> {
        if place == Place::Props {
            self.props_only(span, "let");
            return None;
        }
        let id = *self.item_defs.get(&(self.module, l.name.span))?;
        match self.take_done(id) {
            Some(super::DoneHir::Let(lt)) => Some(Node::Let(lt)),
            _ => None,
        }
    }

    fn props_only(&mut self, span: Span, what: &str) {
        self.error(
            "check::misplaced",
            "this block holds props only",
            span,
            format!("`{what}` is not a prop"),
        )
        .help = Some(
            "`when`, poses and selectors set props of their element (a `when` may also hold its element's handlers); use `if` to add children"
                .into(),
        );
    }

    fn not_here(&mut self, place: Place, span: Span, what: &str) {
        let (msg, help) = if place == Place::Call {
            (
                format!("{what} cannot go in a component call"),
                "put them inside the component's own elements".to_string(),
            )
        } else {
            (
                format!("{what} cannot go in this block"),
                "this block holds props only; a `when` may also hold its element's handlers, such as `on click`".to_string(),
            )
        };
        self.error("check::misplaced", msg, span, "not here").help = Some(help);
    }

    /// `when` and poses need the element they style.
    fn node_needed(&mut self, place: Place, what: &str, span: Span) -> bool {
        if place == Place::Props {
            self.props_only(span, what.trim_matches('`'));
            return false;
        }
        if place == Place::Call || self.nodes.is_empty() || place == Place::Component {
            self.error(
                "check::no_node",
                format!("{what} styles an element, and there is none here"),
                span,
                "not inside an element",
            )
            .help = Some("put it inside the element it styles".into());
            return false;
        }
        true
    }

    /// Children of a component call go to its `slot`.
    fn child_allowed(&mut self, place: Place, span: Span) {
        if place != Place::Call {
            return;
        }
        let Some(call) = self.calls.last_mut() else {
            return;
        };
        if !call.has_slot && !call.reported_children {
            call.reported_children = true;
            let name = call.name.clone();
            self.error(
                "check::children_not_allowed",
                format!("`{name}` has no `slot`, so it takes no children"),
                span,
                "a child",
            )
            .help = Some(format!(
                "add `slot` where `{name}` should render its children"
            ));
        }
    }

    // -----------------------------------------------------------------------
    // Structure

    fn tree_if(&mut self, i: &'a ast::If<ast::Item>, span: Span) -> hir::IfNode {
        let cond = self.expect(&i.cond, &Ty::BOOL, "the condition");
        let (_, then) = self.tree_items(&i.then.items, Place::Children { list_item: false });
        let else_ = match &i.else_ {
            None => Vec::new(),
            Some(ast::Else::Block(b)) => {
                self.tree_items(&b.items, Place::Children { list_item: false })
                    .1
            }
            Some(ast::Else::If(inner, s)) => vec![Node::If(self.tree_if(inner, *s))],
        };
        hir::IfNode {
            cond,
            then,
            else_,
            span,
        }
    }

    fn tree_for(&mut self, f: &'a ast::For<ast::Item>, span: Span) -> hir::ForNode {
        // A literal list of whole numbers is `[int]`, as an untyped
        // `let`'s is (decisions.md m6-w2-language, Gaps 12).
        let hint = super::whole_shape(&f.iter);
        let iter = self.expr(&f.iter, hint.as_ref());
        let elem = self.iter_elem(&iter, &f.iter);
        let keyed = iter.ty.list_elem().is_some_and(|(_, k)| k);
        self.push_scope();
        let binding = self.bind_local(
            &f.binding.name,
            elem.clone(),
            f.binding.span,
            LocalKind::ForBinding,
        );
        self.untyped_local(binding, self.reads(&iter));
        self.add_ref(f.binding.span, Target::Local(binding));
        let key = f.key.as_ref().map(|k| {
            let h = self.expr(k, None);
            if !self.types.is_comparable(&h.ty) {
                let shown = self.show(&h.ty);
                self.error(
                    "check::type_mismatch",
                    format!("a key must be plain data, not `{shown}`"),
                    k.span,
                    "not comparable",
                );
            }
            h
        });
        if key.is_none() && !keyed && !iter.ty.is_lenient() && !elem.is_lenient() {
            let b = &f.binding.name;
            // One fix per field that could key an item, the guess first
            // (`key p.app`: keying by a whole record is rarely what
            // identifies it); plain items key by themselves.
            let candidates: Vec<String> = match &elem {
                Ty::Record(r) => self
                    .key_fields(*r)
                    .into_iter()
                    .map(|n| format!("{b}.{n}"))
                    .collect(),
                t if self.types.is_comparable(t) => vec![b.clone()],
                _ => Vec::new(),
            };
            let suggestion = candidates.first().cloned().unwrap_or_else(|| b.clone());
            let what =
                path_text(&f.iter).map_or_else(|| "this list".to_string(), |p| format!("`{p}`"));
            let at = Span::new(f.iter.span.end, f.iter.span.end);
            let file = self.file();
            let d = self.error(
                "check::missing_key",
                format!("{what} is plain data, so `for` needs a `key`"),
                f.iter.span,
                "items have no identity",
            );
            d.help = Some(format!(
                "say what identifies an item: `for {b} in … key {suggestion}`"
            ));
            for c in candidates {
                add_key(d, file, at, format!(" key {c}"), format!("Add `key {c}`"));
            }
        }
        let (_, body) = self.tree_items(&f.body.items, Place::Children { list_item: true });
        self.pop_scope();
        hir::ForNode {
            binding,
            iter,
            key,
            body,
            span,
        }
    }

    fn tree_match(
        &mut self,
        m: &'a ast::Match<ast::ArmBody<ast::Item>>,
        span: Span,
    ) -> hir::MatchNode {
        let scrutinee = self.expr(&m.scrutinee, None);
        let mut arms = Vec::new();
        let mut pats = Vec::new();
        for arm in &m.arms {
            let p = self.pattern(&arm.pattern, &scrutinee.ty);
            pats.push((p.clone(), arm.pattern.span));
            let body = match &arm.body {
                ast::ArmBody::Block(b) => {
                    self.tree_items(&b.items, Place::Children { list_item: false })
                        .1
                }
                ast::ArmBody::Single(i) => {
                    self.tree_items(
                        std::slice::from_ref(&**i),
                        Place::Children { list_item: false },
                    )
                    .1
                }
            };
            arms.push((p, body));
        }
        self.exhaustive(&scrutinee.ty, &pats, m.arms_span);
        hir::MatchNode {
            scrutinee,
            arms,
            span,
        }
    }

    // -----------------------------------------------------------------------
    // Elements

    #[inline(never)]
    fn element(&mut self, el: &'a ast::Element, span: Span, list_item: bool) -> Option<Node> {
        let kind = el.kind.name.as_str();
        // (M6) `tray.Row e { … }`: the component file `tray` declares.
        if let Some(q) = &el.qual {
            // A file's component whenever no local or file-level name
            // `q` is in scope: a service or value cannot be placed, so
            // `tray.Row` is `tray.strand`'s even beside the `tray`
            // service. Otherwise `n.expire 3`, `svc.x 1`: a name in
            // scope, a service or a value before the `.` is a statement
            // in the wrong place, as the parser says of `n.expire()`.
            let in_file = self.file_for_name(&q.name).is_some_and(|m| {
                self.module_globals[m]
                    .get(&el.kind.name)
                    .is_some_and(|d| super::names::shareable(&self.defs[d.0 as usize].kind))
            });
            if !in_file && self.names_other_than_a_file(&q.name) {
                let dot = Span::new(q.span.end, q.span.end + 1);
                self.error(
                    "syntax::expected",
                    "expected `;` or a line break after this element, found `.`",
                    dot,
                    "expected `;` or a line break after this element",
                )
                .help = Some("statements go inside a handler: `on click { … }`".into());
                return None;
            }
            return match self.qualified(q, &el.kind) {
                super::names::Qualified::Found(d)
                    if self.defs[d.0 as usize].kind == DefKind::Component =>
                {
                    Some(self.component_call(d, el, span))
                }
                super::names::Qualified::Found(_) => {
                    self.error(
                        "check::misplaced",
                        format!("`{}.{kind}` is not a component", q.name),
                        el.kind.span,
                        "cannot be placed",
                    )
                    .help = Some("only a component is placed as an element".into());
                    None
                }
                super::names::Qualified::Reported => None,
                super::names::Qualified::NotAFile => {
                    let files: Vec<&str> = self.file_index.keys().map(String::as_str).collect();
                    let fix = crate::diagnostic::suggest(&q.name, files).map(str::to_string);
                    self.error(
                        "check::unknown_name",
                        format!("no file `{}.strand` in this config", q.name),
                        q.span,
                        "not a file",
                    )
                    .suggest_opt(q.span, fix);
                    None
                }
            };
        }
        if kind == "file" {
            return Some(self.file_element(el, span));
        }
        if let Some(schema) = self.element_schema(kind) {
            return Some(self.builtin_element(el, schema, span, list_item));
        }
        self.other_element(el, span)
    }

    #[inline(never)]
    fn other_element(&mut self, el: &'a ast::Element, span: Span) -> Option<Node> {
        let kind = el.kind.name.as_str();
        let user = match self.global(kind, el.kind.span, super::names::Want::Component) {
            super::names::Global::Ambiguous(_) => return None,
            g => g.one(),
        };
        if let Some(d) = user {
            match self.defs[d.0 as usize].kind {
                DefKind::Component => return Some(self.component_call(d, el, span)),
                DefKind::Surface(_) => {
                    self.error(
                        "check::misplaced",
                        format!("`{kind}` is a surface, not an element"),
                        el.kind.span,
                        "cannot be placed",
                    )
                    .help =
                        Some("surfaces stand alone; move shared parts into a `component`".into());
                    return None;
                }
                _ => {}
            }
        }
        self.unknown_element(el, span)
    }

    /// (flex) An `arc` written before its line became its `stroke:`
    /// (decisions.md flex): `width` beside a `size` (or with no
    /// `height`) and no `stroke` was the line's width, and is now a box
    /// that narrow. A warning with the rewrite, since it still checks.
    fn arc_width(&mut self, el: &ast::Element) {
        let Some(block) = &el.block else { return };
        let prop = |name: &str| {
            block.items.iter().find_map(|i| match &i.kind {
                ast::ItemKind::Prop(p) if p.name.name == name => Some(p),
                _ => None,
            })
        };
        let Some(width) = prop("width") else { return };
        if prop("stroke").is_some() || (prop("height").is_some() && prop("size").is_none()) {
            return;
        }
        let d = self.warning(
            "check::arc_width",
            "an `arc`'s `width` is its box's width, not its line's",
            width.name.span,
            "sizes the box",
        );
        d.help = Some(
            "an arc's line is its `stroke:` (`stroke: 4`, or `stroke: 4, $accent`); its box is \
             `size:`, or `width` and `height`"
                .into(),
        );
        d.add_suggestion(width.name.span, "stroke");
    }

    /// (keyboard) What a `list`'s `axis` and `columns` can't do: `axis:
    /// both`, a grid along x, and a written `columns` below 1. Only `axis:
    /// vertical` written out, or none, can stand beside `columns`.
    fn list_shape(&mut self, el: &ast::Element) {
        let Some(block) = &el.block else { return };
        let prop = |name: &str| {
            block.items.iter().find_map(|i| match &i.kind {
                ast::ItemKind::Prop(p) if p.name.name == name => Some(p),
                _ => None,
            })
        };
        if let Some(columns) = prop("columns")
            && let ast::ExprKind::Number(n) = &columns.value.kind
            && n.value < 1.0
        {
            self.error(
                "check::list_axis",
                "`columns` is how many rows a line has, 1 or more",
                columns.value.span,
                "not a number of rows",
            );
        }
        let Some(axis) = prop("axis") else { return };
        let word = match &axis.value.kind {
            ast::ExprKind::Name(n) => Some(n.name.as_str()),
            _ => None,
        };
        if word == Some("both") {
            self.error(
                "check::list_axis",
                "a `list` runs one way: `vertical` or `horizontal`",
                axis.value.span,
                "not a way a list runs",
            );
        } else if word != Some("vertical")
            && let Some(columns) = prop("columns")
        {
            self.error(
                "check::list_axis",
                "`columns` is a grid of vertical lines, so a `list` with it can't run along `axis`",
                columns.name.span,
                "needs `axis: vertical`",
            )
            .help = Some("use `columns` alone for a grid, or `axis` alone for a strip".into());
        }
    }

    /// Checks before the block: placement, the node and the positional.
    #[inline(never)]
    fn element_head(
        &mut self,
        el: &'a ast::Element,
        schema: &'a crate::schema::ElementSchema,
        span: Span,
    ) -> (Option<hir::LocalId>, hir::NodeIdx, Option<hir::Expr>) {
        let kind = el.kind.name.as_str();
        if schema.flags.surface {
            self.error(
                "check::misplaced",
                format!("`{kind}` is a surface, declared at the top level"),
                el.kind.span,
                "not inside a tree",
            )
            .help = Some(format!(
                "declare it on its own: `{kind} Name {{ … }}`; inside a tree, `popup` anchors a surface"
            ));
        }
        if kind == "tooltip" {
            // Errors, not surprises: accepted (the schema has it) but not
            // drawn until rich tooltips land; say so rather than draw
            // nothing.
            self.warning(
                "check::not_drawn_yet",
                "the `tooltip { … }` element is not drawn yet",
                el.kind.span,
                "draws nothing for now",
            )
            .help = Some("use the `tooltip: expr` prop for a text tooltip".into());
        }
        if kind == "arc" {
            self.arc_width(el);
        }
        if kind == "list" {
            self.list_shape(el);
        }
        if let Some(parent) = self.misplaced_in(schema) {
            self.error(
                "check::misplaced",
                format!("`{kind}` goes directly inside `{parent}`"),
                el.kind.span,
                format!("not in a `{parent}`"),
            )
            .help = Some(format!(
                "write it inside a `{parent}`: `{parent} … {{ {kind} {{ … }} }}`"
            ));
        }
        self.add_ref(el.kind.span, Target::Element(kind.to_string()));
        let (id, node) = match self.ids.get(&(self.module, span)) {
            Some(&(l, n)) => (Some(l), n),
            None => (None, self.new_node()),
        };
        let saved = self.ctx;
        self.ctx.prop = false;
        let arg = match &el.arg {
            None | Some(ast::HeadArg::Named(..)) => None,
            // `bar X { … }` misplaced in a tree: `X` is the surface's
            // name, already part of the one error.
            Some(ast::HeadArg::Positional(_)) if schema.flags.surface => None,
            // `page wifi` outside `pages`: already one `misplaced` error;
            // with no `pages` there is no enum to read the name in.
            Some(ast::HeadArg::Positional(e))
                if kind == "page" && self.pages_current.is_empty() =>
            {
                if !matches!(e.kind, ast::ExprKind::Name(_)) {
                    self.expr(e, None);
                }
                None
            }
            Some(ast::HeadArg::Positional(e)) => {
                let want = if kind == "page" {
                    self.pages_current.last().cloned().or(Some(Ty::Any))
                } else {
                    schema.arg.clone()
                };
                match want {
                    Some(t) => Some(self.expect(e, &t, &format!("`{kind}`"))),
                    None => {
                        self.error(
                            "check::too_many_args",
                            format!("`{kind}` takes no positional value"),
                            e.span,
                            "nothing to fill",
                        )
                        .help = Some("set its props in the block: `{ name: value }`".into());
                        self.expr(e, None);
                        None
                    }
                }
            }
        };
        self.ctx = saved;
        (id, node, arg)
    }

    /// A prop set twice in one element (`value: <-> v; value: 0.3`): the
    /// second silently wins, so it is a redeclaration.
    fn duplicate_props(&mut self, props: &[hir::Prop]) {
        for (i, p) in props.iter().enumerate() {
            if let Some(first) = props[..i].iter().find(|q| q.name == p.name) {
                let (file, first_span) = (self.file(), first.span);
                self.error(
                    "check::redeclared",
                    format!("`{}` is set twice", p.name),
                    p.span,
                    "set again here",
                )
                .add_secondary(file, first_span, "first set here")
                .help = Some("keep one of them".into());
            }
        }
    }

    /// `meter 0.5 { value: 0.7 }`: the positional is the prop it fills
    /// (`ElementSchema::arg_prop`, which lowering reads too), so setting
    /// both is a prop set twice.
    fn positional_set_twice(
        &mut self,
        kind: &str,
        schema: &crate::schema::ElementSchema,
        arg: &hir::Expr,
        props: &[hir::Prop],
    ) {
        let Some(filled) = schema.arg_prop.as_deref() else {
            return;
        };
        if schema.prop(filled).is_none() {
            return;
        }
        if let Some(p) = props.iter().find(|p| p.name == filled) {
            let file = self.file();
            self.error(
                "check::redeclared",
                format!("`{filled}` is set twice"),
                p.span,
                "set again here",
            )
            .add_secondary(
                file,
                arg.span,
                format!("the positional value is `{kind}`'s `{filled}`"),
            )
            .help = Some(format!(
                "`{kind}` takes its {filled} positionally: keep one of them"
            ));
        }
    }

    /// `segmented { options: Look; value: <-> look }`: the value is one of
    /// the options, so it has the enum's type (or the list's item type).
    fn segmented_value(&mut self, props: &[hir::Prop]) {
        let Some(options) = props.iter().find(|p| p.name == "options") else {
            return;
        };
        let want = match &options.value.ty {
            Ty::EnumType(e) => Ty::Enum(*e),
            Ty::List(elem, _) => (**elem).clone(),
            t if t.is_lenient() => return,
            t => {
                let shown = self.show(t);
                self.error(
                    "check::type_mismatch",
                    "`options` takes an enum or a list",
                    options.value.span,
                    format!("this is `{shown}`"),
                )
                .help = Some("name the enum: `options: Look`, or give a list".into());
                return;
            }
        };
        let Some(value) = props.iter().find(|p| p.name == "value") else {
            return;
        };
        let got = &value.value.ty;
        if got.is_lenient() || want.is_lenient() {
            return;
        }
        let same = self.types.assignable(got, &want)
            && (!value.two_way || self.types.assignable(&want, got));
        if !same {
            let (a, b) = (self.show(got), self.show(&want));
            let (file, ospan) = (self.file(), options.value.span);
            self.error(
                "check::type_mismatch",
                format!("`value` is one of the options, so it is `{b}`, but this is `{a}`"),
                value.value.span,
                format!("this is `{a}`"),
            )
            .add_secondary(file, ospan, format!("the options are `{b}`"));
        }
    }

    #[inline(never)]
    fn builtin_element(
        &mut self,
        el: &'a ast::Element,
        schema: &'a crate::schema::ElementSchema,
        span: Span,
        list_item: bool,
    ) -> Node {
        let (id, node, arg) = self.element_head(el, schema, span);
        let kind = el.kind.name.as_str();
        self.nodes.push(NodeCtx {
            idx: node,
            kind: kind.to_string(),
            schema: Some(schema),
        });
        if kind == "pages" {
            self.pages_current.push(Ty::Any);
        }
        let mut props = Vec::new();
        if let Some(ast::HeadArg::Named(n, e)) = &el.arg {
            props.push(self.named_head(n, e, span));
        }
        self.push_scope();
        for (n, t) in &schema.scope {
            self.bind_local(n, t.clone(), el.kind.span, LocalKind::ElementScope);
        }
        let (block_props, children) = match &el.block {
            Some(b) => self.tree_items(&b.items, Place::Element { root: list_item }),
            None => (Vec::new(), Vec::new()),
        };
        self.pop_scope();
        if kind == "pages" {
            self.pages_current.pop();
        }
        self.nodes.pop();
        props.extend(block_props);
        self.duplicate_props(&props);
        if let Some(a) = &arg {
            self.positional_set_twice(kind, schema, a, &props);
        }
        if kind == "segmented" {
            self.segmented_value(&props);
        }
        self.surface_props(kind, &props, &children);
        self.effect_props(&props, &children);
        self.element_tail(kind, schema, &children);
        Node::Element(hir::Element {
            node,
            kind: ElementKind::Builtin(kind.to_string()),
            span,
            arg,
            id,
            props,
            children,
        })
    }

    #[inline(never)]
    fn element_tail(
        &mut self,
        kind: &str,
        schema: &crate::schema::ElementSchema,
        children: &[Node],
    ) {
        // A misplaced element is one mistake: its children are not also
        // reported (`letters { text "x" }` is a `letters` outside its
        // `text`, not also a `letters` holding a child).
        if schema.flags.leaf
            && self.misplaced_in(schema).is_none()
            && let Some(child) = children
                .iter()
                .find_map(|c| rendered_child(self.schema, c, kind))
        {
            self.error(
                "check::children_not_allowed",
                format!("`{kind}` takes no children"),
                child,
                "a child",
            )
            .help = Some(format!("wrap them together: `row {{ {kind} …; … }}`"));
        }
    }

    /// The element an element of `schema` goes directly inside, when the
    /// node being checked is not in one (`start` outside a `split`,
    /// `letters` outside a `text`).
    fn misplaced_in(&self, schema: &'a crate::schema::ElementSchema) -> Option<&'a str> {
        schema
            .flags
            .only_in
            .as_deref()
            .filter(|p| self.nodes.last().is_none_or(|n| n.kind != *p))
    }

    fn unknown_element(&mut self, el: &'a ast::Element, span: Span) -> Option<Node> {
        let kind = el.kind.name.as_str();
        let mut candidates: Vec<String> = self.schema.elements.keys().cloned().collect();
        candidates.extend(
            self.globals
                .iter()
                .filter(|(_, d)| self.defs[d.0 as usize].kind == DefKind::Component)
                .map(|(n, _)| n.clone()),
        );
        candidates.extend(TREE_KEYWORDS.iter().map(|s| s.to_string()));
        candidates.extend(TOP_KEYWORDS.iter().map(|s| s.to_string()));
        let fix = Self::closest(kind, &candidates);
        let label = if TOP_KEYWORDS.contains(&kind) {
            "a declaration keyword, here inside a tree"
        } else {
            "not an element or component"
        };
        self.error(
            "check::unknown_element",
            format!("unknown element `{kind}`"),
            el.kind.span,
            label,
        )
        .suggest_opt(el.kind.span, fix);
        // Check what it holds anyway, so the names inside resolve.
        let node = self.new_node();
        if let Some(ast::HeadArg::Positional(e) | ast::HeadArg::Named(_, e)) = &el.arg {
            self.expr(e, None);
        }
        self.nodes.push(NodeCtx {
            idx: node,
            kind: kind.to_string(),
            schema: None,
        });
        let (props, children) = match &el.block {
            Some(b) => self.tree_items(&b.items, Place::Element { root: false }),
            None => (Vec::new(), Vec::new()),
        };
        self.nodes.pop();
        Some(Node::Element(hir::Element {
            node,
            kind: ElementKind::Unknown(kind.to_string()),
            span,
            arg: None,
            id: None,
            props,
            children,
        }))
    }

    /// `pages current: page { … }`: the named head is the first prop.
    fn named_head(&mut self, n: &'a ast::Ident, e: &'a ast::Expr, span: Span) -> hir::Prop {
        self.node_prop(PropRef::head(n, e), span)
    }

    fn component_call(&mut self, d: DefId, el: &'a ast::Element, span: Span) -> Node {
        let kind = el.kind.name.clone();
        self.add_ref(el.kind.span, Target::Def(d));
        let sig = self.comp_sigs.get(&d).cloned().unwrap_or(super::CompSig {
            params: Vec::new(),
            has_slot: false,
            root: None,
        });
        // (M6) `id:` on a call names the component's root element.
        let (id, node) = match self.ids.get(&(self.module, span)) {
            Some(&(l, n)) => (Some(l), n),
            None => (None, self.new_node()),
        };
        let mut filled = vec![false; sig.params.len()];
        let saved = self.ctx;
        self.ctx.prop = true;
        let arg = match &el.arg {
            None => None,
            Some(ast::HeadArg::Positional(e)) => match sig.params.first() {
                Some(p) => {
                    filled[0] = true;
                    let p = p.clone();
                    Some(self.arg_value(d, 0, &p, e, &format!("`{}` of `{kind}`", p.name)))
                }
                None => {
                    self.error(
                        "check::too_many_args",
                        format!("`{kind}` takes no arguments"),
                        e.span,
                        "nothing to fill",
                    );
                    self.expr(e, None);
                    None
                }
            },
            Some(ast::HeadArg::Named(..)) => None,
        };
        self.ctx = saved;
        let mut given: Vec<String> = Vec::new();
        match &el.arg {
            Some(ast::HeadArg::Positional(_)) => {
                given.extend(sig.params.first().map(|p| p.name.clone()))
            }
            Some(ast::HeadArg::Named(n, _)) => given.push(n.name.clone()),
            None => {}
        }
        if let Some(b) = &el.block {
            given.extend(b.items.iter().filter_map(|i| match &i.kind {
                ItemKind::Prop(p) => Some(p.name.name.clone()),
                _ => None,
            }));
        }
        let at = self.screen_here();
        self.screen_calls.push(super::ScreenCall {
            callee: d,
            at,
            node,
            module: self.module,
            span: el.kind.span,
        });
        self.calls.push(CallCtx {
            def: d,
            node,
            name: kind.clone(),
            filled,
            given,
            has_slot: sig.has_slot,
            reported_children: false,
        });
        let mut props = Vec::new();
        if let Some(ast::HeadArg::Named(n, e)) = &el.arg {
            props.extend(self.call_prop(PropRef::head(n, e), span));
        }
        let (mut block_props, children) = match &el.block {
            Some(b) => self.tree_items(&b.items, Place::Call),
            None => (Vec::new(), Vec::new()),
        };
        props.append(&mut block_props);
        let call = self.calls.pop();
        if let Some(call) = call {
            let missing: Vec<String> = sig
                .params
                .iter()
                .zip(&call.filled)
                .filter(|(p, f)| !**f && !p.has_default)
                .map(|(p, _)| format!("`{}`", p.name))
                .collect();
            if !missing.is_empty() {
                self.error(
                    "check::missing_arg",
                    format!("`{kind}` needs {}", missing.join(", ")),
                    el.kind.span,
                    "missing argument",
                )
                .help = Some(format!(
                    "pass the first one after the name (`{kind} value`), the others in the block (`{{ name: value }}`)"
                ));
            }
        }
        Node::Element(hir::Element {
            node,
            kind: ElementKind::Component(d),
            span,
            arg,
            id,
            props,
            children,
        })
    }

    /// (M6) The element kind and schema a call of `d` stands for: its
    /// one root element, through components whose root is another
    /// component's call.
    pub(crate) fn call_root(&self, d: DefId) -> Option<(String, &'a crate::schema::ElementSchema)> {
        let mut def = d;
        for _ in 0..64 {
            let root = self.comp_sigs.get(&def)?.root.clone()?;
            if let Some(schema) = self.schema.element(&root) {
                return Some((root, schema));
            }
            // Named from the component's own file (`names.rs`).
            let module = self
                .modules
                .iter()
                .position(|m| m.file == self.defs[def.0 as usize].file)?;
            def = match self.global_named(module, &root, super::names::Want::Component) {
                Some(g) if matches!(self.defs[g.0 as usize].kind, hir::DefKind::Component) => g,
                _ => return None,
            };
        }
        None
    }

    /// (M6) The type of a bar's `screen`.
    pub(crate) fn bar_screen_ty(&self) -> Option<Ty> {
        self.schema
            .element("bar")?
            .scope
            .iter()
            .find(|(n, _)| n == "screen")
            .map(|(_, t)| t.clone())
    }

    /// (M6) Whether `screen` names a top-level declaration here, which
    /// a component's implicit `screen` never hides.
    fn screen_declared(&self) -> bool {
        self.file_scopes[self.module].contains_key("screen") || self.globals.contains_key("screen")
    }

    /// (M6) The `screen` in scope here, for a component call to pass: a
    /// bar's, a local of its type, or the calling component's own.
    fn screen_here(&self) -> Option<hir::LocalId> {
        match self.lookup_scope("screen") {
            Some(super::Binding::Local(l)) => {
                let want = self.bar_screen_ty()?;
                (self.locals[l.0 as usize].ty == want).then_some(l)
            }
            Some(super::Binding::Def(_)) => None,
            None if self.screen_declared() => None,
            None => self.comp_screen.get(&self.ctx.component?).copied(),
        }
    }

    /// (M6) `screen` read in a component where nothing else is named
    /// so: the component's own (the screen of the bar it is in).
    pub(crate) fn implicit_screen(&mut self, name: &str) -> Option<super::Binding> {
        if name != "screen" || self.screen_declared() {
            return None;
        }
        let c = self.ctx.component?;
        let l = *self.comp_screen.get(&c)?;
        self.screen_read.insert(c);
        Some(super::Binding::Local(l))
    }

    /// (M6) A call's `id:` or handler where its component's tree is not
    /// one element.
    fn no_call_root(&mut self, span: Span, what: &str) {
        let Some(call) = self.calls.last() else {
            return;
        };
        let name = call.name.clone();
        self.error(
            "check::misplaced",
            format!("{what} on a call of `{name}` needs one element to be about"),
            span,
            format!("`{name}`'s tree is not one element"),
        )
        .help = Some(format!(
            "wrap the call (`box {{ {name} … }}`) and put it there, or give `{name}` one root element"
        ));
    }

    /// The argument `e` to parameter `i` (`p`) of component `comp`.
    ///
    /// A parameter whose type comes from its callers expects nothing: the
    /// argument is checked as the value of an untyped `let` is (so a
    /// whole-number literal or `count + 1` is an `int`), and its type is
    /// recorded for the join. A call inside a cycle of such components can
    /// come after the join; an argument the joined type does not cover
    /// widens it for the next pass (see [`super::check`]), or, when the
    /// types do not join, is one error at the parameter.
    fn arg_value(
        &mut self,
        comp: DefId,
        i: usize,
        p: &super::CompParam,
        e: &'a ast::Expr,
        what: &str,
    ) -> hir::Expr {
        let several = matches!(e.kind, ast::ExprKind::Commas(_) | ast::ExprKind::Spaced(_));
        if !p.infer {
            if several {
                return self.prop_value(e, &p.ty, what);
            }
            let h = self.placed(e, &p.ty, p.reads);
            self.require(&h, &p.ty, what);
            return h;
        }
        let outer = self.infer_arg.take();
        self.infer_arg = Some(p.name.clone());
        let joined = self.inferred.contains(&comp);
        let h = match &e.kind {
            _ if several => self.prop_value(e, &p.ty, what),
            _ if joined => self.placed(e, &p.ty, p.reads),
            _ => {
                let hint = super::whole_shape(e);
                self.expr(e, hint.as_ref())
            }
        };
        self.infer_arg = outer;
        if !joined {
            self.passed(comp, i, &h);
        } else if !h.ty.is_lenient() && !p.ty.is_lenient() && !self.types.assignable(&h.ty, &p.ty) {
            self.late_arg(comp, i, p, &h);
        }
        h
    }

    /// An argument to an inferred parameter, passed after its type was
    /// joined (inside a cycle of inferring components), that the joined
    /// type does not cover: widens the parameter for the next pass, or
    /// reports the clash once.
    fn late_arg(&mut self, comp: DefId, i: usize, p: &super::CompParam, h: &hir::Expr) {
        let Some(span) = self.param_span(comp, i) else {
            return;
        };
        let key = (self.defs[comp.0 as usize].file, span);
        let joined = self
            .types
            .join(&p.ty, &h.ty)
            .and_then(|j| match self.new_param_pins.get(&key) {
                Some(prev) => self.types.join(prev, &j),
                None => Some(j),
            })
            .filter(|j| self.types.assignable(&h.ty, j));
        if let Some(j) = joined {
            self.new_param_pins.insert(key, j);
            return;
        }
        if !self.infer_failed.insert((comp, i)) {
            return;
        }
        let (sa, sb) = (self.show(&p.ty), self.show(&h.ty));
        let first = self
            .param_args
            .get(&(comp, i))
            .and_then(|v| v.iter().find(|(_, _, t, _)| !t.is_error()).cloned());
        let comp_name = self.defs[comp.0 as usize].name.clone();
        let name = p.name.clone();
        let file = self.file();
        let d = self.error(
            "check::needs_type",
            format!("parameter `{name}` of `{comp_name}` is passed `{sa}` and `{sb}`"),
            span,
            "its type comes from its callers, which disagree",
        );
        if let Some((f, s, ..)) = first {
            d.add_secondary(f, s, format!("`{sa}` here"));
        }
        d.add_secondary(file, h.span, format!("`{sb}` here")).help = Some(format!(
            "write the type it takes (`{name}: T`), or pass the same type everywhere"
        ));
    }

    /// A shader uniform's vector is a WGSL `vec2` to `vec4`: 2 to 4
    /// comma values (`u_dir: 1, 0`), never a list of any length.
    fn uniform_vector(&mut self, v: &hir::Expr) {
        let n = match &v.kind {
            hir::ExprKind::Commas(items) => items.len(),
            _ if matches!(v.ty, Ty::List(..)) => 0,
            _ => return,
        };
        if (2..=4).contains(&n) {
            return;
        }
        let found = if n == 0 {
            "a list, not comma values,".to_string()
        } else {
            format!("{n} values")
        };
        self.error(
            "check::type_mismatch",
            "a shader uniform vector has 2 to 4 components",
            v.span,
            format!("{found} here"),
        )
        .help = Some(
            "write a WGSL `vec2` to `vec4` as comma values (`u_dir: 1, 0`); pass more data as several uniforms"
                .into(),
        );
    }

    /// Records an argument for a parameter whose type comes from its
    /// call sites.
    fn passed(&mut self, comp: DefId, i: usize, h: &hir::Expr) {
        let (file, reads) = (self.file(), self.reads(h));
        self.param_args
            .entry((comp, i))
            .or_default()
            .push((file, h.span, h.ty.clone(), reads));
    }

    /// A prop in a component call: one of its parameters.
    fn call_prop(&mut self, p: PropRef<'a>, _span: Span) -> Option<hir::Prop> {
        let call = self.calls.last()?.clone();
        let sig = self.comp_sigs.get(&call.def).cloned()?;
        let name = p.name.name.as_str();
        let saved = self.ctx;
        self.ctx.prop = true;
        let out = match sig.params.iter().position(|q| q.name == name) {
            // (M6) `id:` on a call names its root element (bound by
            // `collect_ids`), unless the component has an `id` parameter.
            None if name == "id" => {
                if self.call_root(call.def).is_none() {
                    self.no_call_root(p.name.span, "`id:`");
                } else if let ast::ExprKind::Name(n) = &p.value.kind {
                    if let Some(b @ super::Binding::Local(_)) = self.lookup_scope(&n.name) {
                        // For hover, go-to and rename.
                        let _ = self.binding_expr(b, n.span);
                    }
                } else {
                    self.error(
                        "check::type_mismatch",
                        "`id` takes a name",
                        p.value.span,
                        "not a name",
                    )
                    .help = Some("write `id: card`, then read `card.hover`".into());
                }
                None
            }
            Some(i) => {
                if let Some(c) = self.calls.last_mut() {
                    if c.filled[i] {
                        self.error(
                            "check::duplicate_arg",
                            format!("`{name}` is given twice"),
                            p.name.span,
                            "given again here",
                        );
                    }
                    if let Some(c) = self.calls.last_mut() {
                        c.filled[i] = true;
                    }
                }
                if let Some(tw) = p.two_way {
                    self.error(
                        "check::two_way_prop",
                        "component parameters are not bound two-way",
                        tw,
                        "`<->` here",
                    )
                    .help = Some(
                        "pass the value; let the component's widgets bind their own state".into(),
                    );
                }
                let value = self.arg_value(
                    call.def,
                    i,
                    &sig.params[i],
                    p.value,
                    &format!("`{name}` of `{}`", call.name),
                );
                Some(hir::Prop {
                    name: name.to_string(),
                    span: p.name.span,
                    value,
                    two_way: false,
                    transition: p.transition.map(|t| self.transition(t)),
                    sub: Vec::new(),
                    inherited: false,
                })
            }
            None => {
                let names: Vec<String> = sig.params.iter().map(|q| q.name.clone()).collect();
                // design.md "What you see" #2: `unknown prop "expanded"; did
                // you mean "open"?`.
                let d = self.error(
                    "check::unknown_param",
                    format!("unknown prop `{name}`"),
                    p.name.span,
                    format!("`{}` has no parameter `{name}`", call.name),
                );
                Self::unknown_param_fixes(d, p.name.span, name, &names, &call.given);
                if names.is_empty() {
                    d.help = Some(format!("`{}` takes no parameters", call.name));
                }
                self.expr(p.value, None);
                None
            }
        };
        self.ctx = saved;
        out
    }

    // -----------------------------------------------------------------------
    // Props

    /// A prop of the enclosing element.
    fn node_prop(&mut self, p: PropRef<'a>, span: Span) -> hir::Prop {
        let node = self.nodes.last().cloned();
        let name = p.name.name.as_str();
        let ps = match node.as_ref().and_then(|n| n.schema) {
            Some(schema) => match schema.prop(name) {
                Some(ps) => Some(ps.clone()),
                None if schema.flags.uniforms && name.starts_with("u_") => Some(PropSchema {
                    name: name.to_string(),
                    ty: uniform_ty(),
                    two_way: false,
                    inherited: false,
                    sub: Vec::new(),
                }),
                None => {
                    let kind = node.as_ref().map_or("", |n| n.kind.as_str()).to_string();
                    let positional = name == kind && schema.arg.is_some();
                    let fix = if positional {
                        None
                    } else {
                        let candidates: Vec<String> =
                            schema.props.iter().map(|q| q.name.clone()).collect();
                        Self::closest(name, &candidates)
                    };
                    let d = self.error(
                        "check::unknown_prop",
                        format!("unknown prop `{name}` on `{kind}`"),
                        p.name.span,
                        "not a prop of this element",
                    );
                    if positional {
                        // `text { text: s }`: the element's own value.
                        d.help = Some(format!(
                            "`{kind}` takes its value positionally: `{kind} value {{ … }}`"
                        ));
                    }
                    d.suggest_opt(p.name.span, fix);
                    None
                }
            },
            None => None,
        };
        let Some(ps) = ps else {
            let saved = self.ctx;
            self.ctx.prop = true;
            // A bare variant (`elipsis: end`) cannot be read without the
            // prop's type; the unknown prop is the one error.
            // Nor can a bare name that resolves to nothing (`edge:
            // bottm` on `panel`): the prop's type would say what it is.
            let bare_variant = match &p.value.kind {
                ast::ExprKind::Name(id) => {
                    let n = id.name.as_str();
                    self.lookup_scope(n).is_none()
                        && (self.types.enums.iter().any(|e| e.variant(n).is_some())
                            || !self.names_something(n))
                }
                _ => false,
            };
            let value = if bare_variant {
                hir::Expr::error(p.value.span)
            } else {
                self.expr(p.value, None)
            };
            self.ctx = saved;
            return hir::Prop {
                name: name.to_string(),
                span: p.name.span,
                value,
                two_way: p.two_way.is_some(),
                transition: None,
                sub: Vec::new(),
                inherited: false,
            };
        };
        let mark = self.diags.len();
        let prop = self.prop_with(p, &ps, span);
        if name.starts_with("u_")
            && node
                .as_ref()
                .is_some_and(|n| n.schema.is_some_and(|s| s.prop(name).is_none()))
        {
            // A shader uniform: say what uniforms take, not the union.
            let lead = format!("`{name}` expects");
            let mut mismatch = false;
            for d in &mut self.diags[mark..] {
                if d.code == "check::type_mismatch" && d.message.starts_with(&lead) {
                    mismatch = true;
                    d.message = format!(
                        "shader uniform `{name}` takes a number, length, angle, duration or colour, or a comma vector of them"
                    );
                }
            }
            if !mismatch {
                self.uniform_vector(&prop.value);
            }
        }
        if let Some(n) = &node
            && n.kind == "pages"
            && name == "current"
            && let Some(last) = self.pages_current.last_mut()
        {
            *last = prop.value.ty.clone();
        }
        prop
    }

    fn prop_with(&mut self, p: PropRef<'a>, ps: &PropSchema, _span: Span) -> hir::Prop {
        let name = p.name.name.as_str();
        let saved = self.ctx;
        self.ctx.prop = true;
        let value = if name == "id" {
            match &p.value.kind {
                ast::ExprKind::Name(n) => match self.lookup_scope(&n.name) {
                    Some(b @ super::Binding::Local(_)) => self.binding_expr(b, n.span),
                    _ => hir::Expr::error(p.value.span),
                },
                _ => {
                    self.error(
                        "check::type_mismatch",
                        "`id` takes a name",
                        p.value.span,
                        "not a name",
                    )
                    .help = Some("write `id: results`, then read `results.hover`".into());
                    hir::Expr::error(p.value.span)
                }
            }
        } else if let Some(tw) = p.two_way {
            let rejected = !ps.two_way;
            if rejected {
                self.error(
                    "check::two_way_prop",
                    format!("`{name}` cannot be bound two-way"),
                    tw,
                    "the element never writes it",
                )
                .help = Some(
                    "`<->` is for props a widget writes back: `value`, `text`, `open`, `current`; bind this one with `name: value`"
                        .into(),
                );
            }
            let h = self.unfitted(p.value, Some(&ps.ty));
            if rejected {
                // The `<->` is the mistake; its target is not checked
                // against a binding that cannot exist.
            } else if let Err(why) = self.writable(&h) {
                self.not_writable_bind(why, p.value.span);
            } else if dict_entry_on_path(&h) {
                let entry = super::expr::written(p.value).unwrap_or_else(|| "m[k]".into());
                // `m[k]` reads a `V?` and writes a `V`: no one value to
                // bind, and the widget would write to a key that may be
                // gone.
                self.error(
                    "check::dict_two_way",
                    format!("`{name}` cannot be bound two-way to a dictionary entry"),
                    p.value.span,
                    "an entry may be missing",
                )
                .help = Some(format!(
                    "bind a `state` that starts from the entry, and write the entry when it \
                     changes: `state v = {entry} ?? …`, `{name}: <-> v` and \
                     `on change v {{ {entry} = v }}`"
                ));
            } else if self.widen(&h, &ps.ty) {
                // `state level = 0` bound to a slider: a `float` next pass.
            } else if !ps.ty.is_lenient()
                && !h.ty.is_lenient()
                && !(self.types.assignable(&h.ty, &ps.ty) && self.types.assignable(&ps.ty, &h.ty))
            {
                let (a, b) = (self.show(&h.ty), self.show(&ps.ty));
                self.error(
                    "check::type_mismatch",
                    format!("`{name}` reads and writes `{b}`, but this is `{a}`"),
                    h.span,
                    format!("this is `{a}`"),
                );
            }
            h
        } else if name == "range"
            && self.nodes.last().is_some_and(|n| n.kind == "slider")
            && let Some(at) = auto_end(p.value)
        {
            // (graph-follow review) `auto` would otherwise be an unknown
            // name with a guess at another (`auth`).
            self.error(
                "check::range_ends",
                "a slider's `range` is two numbers",
                at,
                "a slider takes no `auto`",
            )
            .help = Some(
                "`auto` is for `meter`, `arc` and `graph`, which follow what they show; what a \
                 slider writes must not depend on what it showed: `range: 0, 100`"
                    .into(),
            );
            hir::Expr::error(p.value.span)
        } else {
            self.prop_value(p.value, &ps.ty, &format!("`{name}`"))
        };
        if name == "draw" && self.nodes.last().is_some_and(|n| n.kind == "canvas") {
            self.time_in_draw(&value);
        }
        if matches!(name, "enter" | "exit")
            && let Some(t) = p.transition
        {
            self.pose_transition(name, p.value.span, t.span, None);
        }
        let transition = p.transition.map(|t| self.transition(t));
        let mut sub = Vec::new();
        if let Some(b) = p.block {
            if ps.sub.is_empty() {
                self.error(
                    "check::misplaced",
                    format!("`{name}` takes no block"),
                    b.span,
                    "no sub-props",
                );
            } else {
                for item in &b.items {
                    match &item.kind {
                        ItemKind::Prop(q) => match ps.sub.iter().find(|s| s.name == q.name.name) {
                            Some(qs) => {
                                sub.push(self.prop_with(PropRef::of(q), &qs.clone(), item.span))
                            }
                            None => {
                                let candidates: Vec<String> =
                                    ps.sub.iter().map(|s| s.name.clone()).collect();
                                let fix = Self::closest(&q.name.name, &candidates);
                                self.error(
                                    "check::unknown_prop",
                                    format!("`{name}` has no `{}`", q.name.name),
                                    q.name.span,
                                    "unknown",
                                )
                                .suggest_opt(q.name.span, fix);
                                self.expr(&q.value, None);
                            }
                        },
                        _ => self.props_only(item.span, name),
                    }
                }
            }
        }
        self.ctx = saved;
        hir::Prop {
            name: name.to_string(),
            span: p.name.span,
            value,
            two_way: p.two_way.is_some(),
            transition,
            sub,
            inherited: ps.inherited,
        }
    }

    /// `check::dict_service`: a dictionary in what a service or a command
    /// hands over (`what`: "a service field", "an action's parameter", …),
    /// which strand-services cannot carry yet (decisions.md, dictionary).
    pub(super) fn dict_service(&mut self, ty: &Ty, span: Span, what: &str) {
        let shown = self.show(ty);
        let message = if matches!(ty.non_null(), Ty::Dict(..)) {
            format!("{what} cannot hold a dictionary yet: `{shown}`")
        } else {
            format!("{what} cannot hold a dictionary yet, and `{shown}` holds one")
        };
        self.error("check::dict_service", message, span, "not yet")
            .help = Some(
            "services and commands do not carry dictionaries yet: read a list of a `type` you \
             declare instead (`type Pair { key: text; value: int }`)"
                .into(),
        );
    }

    fn not_writable_bind(&mut self, why: super::expr::NotWritable, span: Span) {
        let mark = self.diags.len();
        self.not_writable(why, span, "bind");
        if let Some(d) = self.diags.get_mut(mark) {
            d.code = "check::two_way_target";
            let reason = std::mem::replace(
                &mut d.message,
                "`<->` binds to a `state`, a settings field or an `rw` service field".into(),
            );
            if let Some(l) = d.labels.first_mut() {
                l.message = reason.trim_start_matches("cannot bind ").to_string();
            }
        }
    }

    /// `~ $motion.bouncy`, `~ 200ms`, `~ instant`, `~ ease(…)`.
    fn transition(&mut self, t: &'a ast::Expr) -> hir::Expr {
        let instant = self
            .schema
            .types
            .find_enum("Instant")
            .map_or(Ty::Error, Ty::Enum);
        let want = Ty::Union(vec![
            Ty::opaque("Spring"),
            Ty::DURATION,
            Ty::opaque("Easing"),
            instant,
        ]);
        let saved = self.ctx;
        self.ctx.prop = false;
        let h = self.expr(t, Some(&want));
        if !self.types.assignable(&h.ty, &want) {
            let shown = self.show(&h.ty);
            self.error(
                "check::type_mismatch",
                format!("`~` takes a spring, a duration, an easing or `instant`, found `{shown}`"),
                h.span,
                format!("this is `{shown}`"),
            )
            .help = Some(
                "`~ $motion.bouncy`, `~ 200ms`, `~ ease(out_back, 300ms)` or `~ instant`".into(),
            );
        }
        self.ctx = saved;
        h
    }

    /// A prop or token value against its type: comma shorthands and
    /// space-separated shadows and fonts are taken apart here.
    pub(crate) fn prop_value(&mut self, e: &'a ast::Expr, ty: &Ty, what: &str) -> hir::Expr {
        match &e.kind {
            ast::ExprKind::Commas(items) => self.commas(e, items, ty, what),
            ast::ExprKind::Spaced(items) => self.spaced(e, items, ty, what),
            _ => self.expect(e, ty, what),
        }
    }

    fn commas(
        &mut self,
        e: &'a ast::Expr,
        items: &'a [ast::Expr],
        ty: &Ty,
        what: &str,
    ) -> hir::Expr {
        let alts: Vec<&Ty> = match ty {
            Ty::Union(ts) => ts.iter().collect(),
            t => vec![t],
        };
        let shape = alts.iter().find_map(|t| match t {
            Ty::Prim(Prim::Insets | Prim::Corners) => Some(Shape::Sides((*t).clone())),
            Ty::Prim(Prim::Shadow) => Some(Shape::Shadows),
            Ty::Tuple(ts) => Some(Shape::Tuple(ts.clone())),
            Ty::List(elem, _) => Some(Shape::List((**elem).clone())),
            _ => None,
        });
        let mut parts = Vec::new();
        let out_ty = match shape {
            Some(Shape::Sides(t)) => {
                if items.len() > 4 {
                    self.error(
                        "check::too_many_args",
                        format!("{what} takes one to four values"),
                        items[4].span,
                        "a fifth value",
                    )
                    .help = Some("top, right, bottom, left — as in CSS".into());
                }
                for i in items {
                    let part = self.expect(i, &Ty::LENGTH, what);
                    // A percentage fits a length, but an inset has none.
                    if part.ty == Ty::PERCENT && t == Ty::Prim(Prim::Insets) {
                        self.error(
                            "check::type_mismatch",
                            format!("{what} takes lengths, not percentages"),
                            i.span,
                            "this is `percent`",
                        )
                        .help =
                            Some("work it out from a size, such as `screen.height * 0.1`".into());
                    }
                    parts.push(part);
                }
                t
            }
            Some(Shape::Tuple(ts)) => {
                for (k, i) in items.iter().enumerate() {
                    match ts.get(k) {
                        Some(t) => parts.push(self.prop_value(i, t, what)),
                        None => {
                            self.error(
                                "check::too_many_args",
                                format!("{what} takes {} values", ts.len()),
                                i.span,
                                "one too many",
                            );
                            parts.push(self.expr(i, None));
                        }
                    }
                }
                ty.clone()
            }
            Some(Shape::Shadows) => {
                for i in items {
                    parts.push(self.prop_value(i, &Ty::SHADOW, what));
                }
                Ty::SHADOW
            }
            Some(Shape::List(elem)) => {
                for i in items {
                    parts.push(self.prop_value(i, &elem, what));
                }
                Ty::list(elem)
            }
            None => {
                let shown = self.show(ty);
                self.error(
                    "check::type_mismatch",
                    format!("{what} takes one value, not a comma list"),
                    e.span,
                    format!("expects `{shown}`"),
                );
                for i in items {
                    parts.push(self.expr(i, None));
                }
                Ty::Error
            }
        };
        hir::Expr {
            kind: hir::ExprKind::Commas(parts),
            ty: out_ty,
            span: e.span,
        }
    }

    fn spaced(
        &mut self,
        e: &'a ast::Expr,
        items: &'a [ast::Expr],
        ty: &Ty,
        what: &str,
    ) -> hir::Expr {
        let accepts = |p: Prim| match ty {
            Ty::Prim(q) => *q == p,
            Ty::Union(ts) => ts.contains(&Ty::Prim(p)),
            Ty::Any => true,
            _ => false,
        };
        let mut parts = Vec::new();
        let out = if accepts(Prim::Shadow)
            && !matches!(
                items.first().map(|i| &i.kind),
                Some(ast::ExprKind::String(_))
            ) {
            let mut lengths = 0;
            for i in items {
                let h = self.expr(i, None);
                if self.types.assignable(&h.ty, &Ty::LENGTH) {
                    lengths += 1;
                } else if !self.types.assignable(&h.ty, &Ty::COLOR) {
                    let shown = self.show(&h.ty);
                    self.error(
                        "check::type_mismatch",
                        format!("a shadow is lengths and a colour, found `{shown}`"),
                        h.span,
                        format!("this is `{shown}`"),
                    );
                }
                parts.push(h);
            }
            if !(2..=4).contains(&lengths) {
                self.error(
                    "check::type_mismatch",
                    "a shadow takes x and y offsets, then blur and spread",
                    e.span,
                    format!("{lengths} length{}", if lengths == 1 { "" } else { "s" }),
                )
                .help = Some("`0 2px 8px $shadow.alpha(0.25)`".into());
            }
            Ty::SHADOW
        } else if accepts(Prim::Font) {
            for (k, i) in items.iter().enumerate() {
                let want = match k {
                    0 => Ty::TEXT,
                    1 => Ty::LENGTH,
                    _ => Ty::INT,
                };
                let label = match k {
                    0 => "the font family",
                    1 => "the font size",
                    _ => "the font weight",
                };
                parts.push(self.expect(i, &want, label));
                if k > 2 {
                    self.error(
                        "check::too_many_args",
                        "a font is family, size and weight",
                        i.span,
                        "one too many",
                    );
                }
            }
            Ty::FONT
        } else {
            let written: Option<Vec<String>> = items.iter().map(simple_text).collect();
            let help = match written {
                Some(w) => format!("separate the values with commas: `{}`", w.join(", ")),
                None => "separate the values with commas: `8, 8, 0`".to_string(),
            };
            self.error(
                "check::spaced_value",
                format!("{what} takes comma-separated values"),
                e.span,
                "space-separated values are for shadows and fonts",
            )
            .help = Some(help);
            for i in items {
                parts.push(self.expr(i, None));
            }
            Ty::Error
        };
        hir::Expr {
            kind: hir::ExprKind::Spaced(parts),
            ty: out,
            span: e.span,
        }
    }

    // -----------------------------------------------------------------------
    // State, let, fn

    pub(super) fn state_decl(
        &mut self,
        id: DefId,
        s: &'a ast::State,
        reset: bool,
    ) -> hir::StateDecl {
        match &s.init {
            ast::StateInit::Value {
                ty,
                key,
                value,
                persist,
            } => {
                let declared = ty.as_ref().map(|t| self.resolve_type(t));
                let h = self.named_value("a `state`", declared.as_ref(), |c| match &declared {
                    Some(t) => c.expect(value, t, "the default"),
                    None => {
                        let hint = c.whole_hint(id, value);
                        c.expr(value, hint.as_ref())
                    }
                });
                if declared.is_none() {
                    self.inferable(&h.ty, &s.name, value.span, "state");
                    self.untyped_def(id, &h);
                    self.record_value_sources(id, &h);
                }
                let untyped = declared.is_none();
                if untyped && matches!(h.ty, Ty::Dict(..)) {
                    self.untyped_dicts.insert(id);
                }
                let mut final_ty = declared.unwrap_or_else(|| h.ty.clone());
                // (M6) An untyped `state` whose value is a whole number it
                // did not get from a literal (`state size = w`, `state cur
                // = sizes[0]`) widens to `float` when a fraction is
                // written to it, as `state i = 0` does (see
                // [`super::check`]).
                if untyped && !self.whole.contains_key(&id) && super::is_whole_ty(&h.ty) {
                    let def = &self.defs[id.0 as usize];
                    if self.float_pins.contains(&(def.file, def.span)) {
                        final_ty = super::fractional(&h.ty);
                    } else {
                        self.whole.insert(id, h.ty.clone());
                    }
                }
                let key_path = key.as_ref().and_then(|k| self.state_key(&mut final_ty, k));
                if let Some(path) = &key_path {
                    self.state_keys.insert(id, path.clone());
                } else if key.is_none()
                    && matches!(final_ty.list_elem(), Some((Ty::Record(_), false)))
                {
                    // Where a keyed method's missing-key fix adds `key …`.
                    let at = ty.as_ref().map_or(s.name.span.end, |t| t.span.end);
                    self.key_slots.insert(id, (self.file(), at));
                }
                if let Some(p) = persist
                    && !self.types.is_data(&final_ty)
                {
                    let shown = self.show(&final_ty);
                    self.error(
                        "check::persist",
                        format!("`{}` cannot persist a `{shown}`", s.name.name),
                        *p,
                        "not plain data",
                    )
                    .help = Some(PLAIN_DATA_HELP.into());
                }
                self.defs[id.0 as usize].ty = final_ty;
                hir::StateDecl {
                    def: id,
                    init: hir::StateInit::Value {
                        key: key_path,
                        value: h,
                    },
                    persist: persist.is_some(),
                    reset,
                }
            }
            ast::StateInit::File { path, fields } => {
                let file = self.file();
                let rid = self.types.add_record(RecordDef::new(
                    s.name.name.clone(),
                    Origin::User(file, s.name.span),
                ));
                let mut defs: Vec<FieldDef> = Vec::new();
                let mut out = Vec::new();
                let saved = self.ctx;
                self.ctx.prop = false;
                for f in &fields.items {
                    if defs.iter().any(|d| d.name == f.name.name) {
                        self.error(
                            "check::redeclared",
                            format!("setting `{}` is declared twice", f.name.name),
                            f.name.span,
                            "declared again here",
                        );
                        continue;
                    }
                    let ty = self.resolve_type(&f.ty);
                    if !self.types.is_data(&ty) {
                        let shown = self.show(&ty);
                        self.error(
                            "check::persist",
                            format!(
                                "setting `{}` cannot be a `{shown}`: a settings file holds plain data",
                                f.name.name
                            ),
                            f.ty.span,
                            "not plain data",
                        )
                        .help = Some(PLAIN_DATA_HELP.into());
                    }
                    let default = match &f.default {
                        Some(d) => Some(self.expect(d, &ty, &format!("`{}`", f.name.name))),
                        None => {
                            self.error(
                                "check::needs_default",
                                format!("setting `{}` needs a default", f.name.name),
                                f.name.span,
                                "no default",
                            )
                            .help = Some(format!(
                                "a key missing from the file takes its default: `{}: … = value`",
                                f.name.name
                            ));
                            None
                        }
                    };
                    if let Some(rw) = f.rw {
                        self.error(
                            "check::misplaced",
                            "settings fields are always writable",
                            rw,
                            "`rw` is for service fields",
                        );
                    }
                    defs.push(FieldDef {
                        name: f.name.name.clone(),
                        ty: ty.clone(),
                        rw: true,
                    });
                    out.push(hir::SettingsField {
                        name: f.name.name.clone(),
                        span: f.name.span,
                        ty,
                        default,
                    });
                }
                self.ctx = saved;
                self.types.record_mut(rid).fields = defs;
                self.defs[id.0 as usize].ty = Ty::Record(rid);
                hir::StateDecl {
                    def: id,
                    init: hir::StateInit::File {
                        path: path.value.clone(),
                        path_span: path.span,
                        fields: out,
                    },
                    persist: false,
                    reset,
                }
            }
        }
    }

    /// The fields of `r` that could key its items, the compiler's guess
    /// first: an id-like field, else the first text or int one. The
    /// missing-key fixes offer each (the first preferred).
    pub(super) fn key_fields(&self, r: crate::ty::RecordId) -> Vec<String> {
        let rec = self.types.record(r);
        let guess = ["id", "key", "name", "app"]
            .into_iter()
            .find(|n| {
                rec.field(n)
                    .is_some_and(|f| self.types.is_comparable(&f.ty))
            })
            .or_else(|| {
                rec.fields
                    .iter()
                    .find(|f| f.ty == Ty::TEXT || f.ty == Ty::INT)
                    .map(|f| f.name.as_str())
            });
        let mut out: Vec<String> = guess.into_iter().map(str::to_string).collect();
        for f in &rec.fields {
            if !out.contains(&f.name) && self.types.is_comparable(&f.ty) {
                out.push(f.name.clone());
            }
        }
        out
    }

    /// `key app` of a keyed state collection: a field path of its items.
    fn state_key(&mut self, ty: &mut Ty, k: &ast::Expr) -> Option<Vec<String>> {
        fn path(e: &ast::Expr) -> Option<Vec<String>> {
            match &e.kind {
                ast::ExprKind::Name(n) => Some(vec![n.name.clone()]),
                ast::ExprKind::Field {
                    base,
                    name,
                    optional: false,
                } => {
                    let mut p = path(base)?;
                    p.push(name.name.clone());
                    Some(p)
                }
                _ => None,
            }
        }
        let Some(p) = path(k) else {
            let fields = match ty.list_elem() {
                Some((Ty::Record(r), _)) => self.key_fields(*r),
                _ => Vec::new(),
            };
            let file = self.file();
            let d = self.error(
                "check::missing_key",
                "a collection's `key` names a field of its items",
                k.span,
                "not a field name",
            );
            d.help = Some("`state pins: [Pin] key app = []`".into());
            for f in fields {
                add_key(d, file, k.span, f.clone(), format!("Use `key {f}`"));
            }
            return None;
        };
        if let Ty::Dict(..) = ty {
            self.error(
                "check::dict_keyed",
                "a dictionary is already keyed, by its keys",
                k.span,
                "a `key` clause on a dictionary",
            )
            .help = Some(
                "drop the `key …`: a list of records needs one, a dictionary `[K: V]` has its keys"
                    .into(),
            );
            return None;
        }
        let Ty::List(elem, _) = ty.clone() else {
            if !ty.is_lenient() {
                let shown = self.show(ty);
                self.error(
                    "check::missing_key",
                    format!("`key` is for lists, and this state is `{shown}`"),
                    k.span,
                    "not a list",
                );
            }
            return None;
        };
        match &*elem {
            Ty::Record(r) => match self.types.field_path(*r, &p) {
                Some(_) => {
                    *ty = Ty::List(elem.clone(), true);
                    Some(p)
                }
                None => {
                    let rec = self.types.record(*r);
                    let candidates: Vec<String> =
                        rec.fields.iter().map(|f| f.name.clone()).collect();
                    let fix = Self::closest(&p.join("."), &candidates);
                    let rn = rec.name.clone();
                    self.error(
                        "check::unknown_field",
                        format!("`{rn}` has no field `{}`", p.join(".")),
                        k.span,
                        "not a field of the items",
                    )
                    .suggest_opt(k.span, fix);
                    None
                }
            },
            t if t.is_lenient() => None,
            t => {
                let shown = self.show(t);
                self.error(
                    "check::missing_key",
                    format!("`key` names a field, and `{shown}` items have none"),
                    k.span,
                    "not a record",
                );
                None
            }
        }
    }

    /// `state xs = []` and `let x = null` need a type.
    fn inferable(&mut self, ty: &Ty, name: &ast::Ident, span: Span, what: &str) {
        let problem = match ty {
            Ty::Null => Some(format!("`{what} {}: T? = null`", name.name)),
            Ty::List(e, _) if e.is_error() => Some(format!(
                "`{what} {n}: [T] = []`, or for a dictionary `{what} {n}: [K: V] = []`",
                n = name.name
            )),
            _ => None,
        };
        if let Some(help) = problem {
            self.error(
                "check::needs_type",
                format!("cannot tell the type of `{}`", name.name),
                span,
                "nothing to infer from",
            )
            .help = Some(format!("write the type: {help}"));
        }
    }

    pub(super) fn let_decl(&mut self, id: DefId, l: &'a ast::Let, reset: bool) -> hir::LetDecl {
        let declared = l.ty.as_ref().map(|t| self.resolve_type(t));
        let value = match &declared {
            Some(t) => {
                let h = self.let_value(&l.value, Some(t));
                self.require(&h, t, &format!("`{}`", l.name.name));
                h
            }
            None => {
                let hint = self.whole_hint(id, &l.value);
                self.let_value(&l.value, hint.as_ref())
            }
        };
        if declared.is_none() {
            self.inferable(&value.ty, &l.name, l.value.span, "let");
            self.untyped_def(id, &value);
            self.record_value_sources(id, &value);
        }
        let ty = declared.unwrap_or_else(|| value.ty.clone());
        self.defs[id.0 as usize].ty = ty;
        // (dictionary) A `let` over a keyed `state` is known by its key.
        if let Some(path) = self.key_path_of(&value, 0) {
            self.view_keys.insert(id, path);
        }
        if !self.is_reactive(&value) {
            self.constant_lets.insert(id);
        }
        self.note_time_let(id, &value);
        hir::LetDecl {
            def: id,
            value,
            reset,
        }
    }

    pub(super) fn fn_decl(&mut self, id: DefId, f: &'a ast::FnDecl) -> hir::FnDecl {
        let (params, ret): (Vec<ParamSig>, Option<Ty>) = match &self.defs[id.0 as usize].ty {
            Ty::Fn(sig) => (sig.params.clone(), Some(sig.ret.clone())),
            _ => (self.fn_params.get(&id).cloned().unwrap_or_default(), None),
        };
        let saved = self.ctx;
        self.ctx = super::Ctx {
            pure_fn: true,
            fn_def: Some(id),
            ..super::Ctx::default()
        };
        self.push_scope();
        let locals: Vec<_> = f
            .params
            .iter()
            .zip(&params)
            .map(|(p, s)| {
                self.shadows_builtin(&p.name, "parameter");
                let l = self.bind_local(&p.name.name, s.ty.clone(), p.name.span, LocalKind::Param);
                self.add_ref(p.name.span, Target::Local(l));
                l
            })
            .collect();
        let body = self.fn_body(&f.body.items, ret.as_ref());
        let value_ty = match body.last().map(|s| &s.kind) {
            Some(hir::StmtKind::Expr(e)) => Some((e.ty.clone(), e.clone())),
            _ => None,
        };
        // A body that did not parse (`fn get() = a`) was reported by the
        // parser; it is not also "no value".
        let broken = matches!(body.last().map(|s| &s.kind), Some(hir::StmtKind::Error));
        match (&ret, &value_ty) {
            (_, None) if broken => {}
            (_, None) => {
                self.error(
                    "check::fn_value",
                    format!("`{}` has no value", f.name.name),
                    f.body.span,
                    "the last statement is not an expression",
                )
                .help = Some(
                    "a fn's value is its last expression: `fn f(x: float) -> float { x * 2 }`"
                        .into(),
                );
            }
            (Some(r), Some((_, e))) => {
                self.require(e, r, "the function's value");
            }
            (None, Some(_)) => {}
        }
        self.pop_scope();
        self.ctx = saved;
        if ret.is_none() {
            if let Some((_, e)) = &value_ty {
                // `a1 = f()` with `fn f() { a0 }` hands `a0` to `a1`.
                self.record_value_sources(id, e);
                self.untyped_def(id, e);
            }
            let r = value_ty.map_or(Ty::Error, |(t, _)| t);
            self.defs[id.0 as usize].ty = Ty::Fn(Arc::new(FnSig::new(params, r)));
        }
        hir::FnDecl {
            def: id,
            params: locals,
            body,
        }
    }

    // -----------------------------------------------------------------------
    // Keyframes and services

    pub(super) fn keyframes(&mut self, id: DefId, k: &'a ast::Keyframes) -> hir::Keyframes {
        let node_group = self.schema.groups.get("node");
        let node = self.new_node();
        self.nodes.push(NodeCtx {
            idx: node,
            kind: "keyframes".into(),
            schema: node_group,
        });
        let mut stops = Vec::new();
        let mut props = Vec::new();
        let settings = keyframe_settings(self.schema);
        for item in &k.body.items {
            match &item.kind {
                ItemKind::KeyframeStop(s) => {
                    let at = s
                        .stops
                        .iter()
                        .filter_map(|e| match &e.kind {
                            ast::ExprKind::Number(n) => {
                                if n.unit != Some(ast::Unit::Percent)
                                    || !(0.0..=100.0).contains(&n.value)
                                {
                                    self.error(
                                        "check::type_mismatch",
                                        "a keyframe stop is a percentage from 0% to 100%",
                                        e.span,
                                        "not a stop",
                                    );
                                }
                                Some(n.value)
                            }
                            _ => None,
                        })
                        .collect();
                    let (ps, _) = self.tree_items(&s.body.items, Place::Props);
                    stops.push(hir::KeyframeStop { at, props: ps });
                }
                ItemKind::Prop(p) => match settings.iter().find(|s| s.name == p.name.name) {
                    Some(s) => props.push(self.prop_with(PropRef::of(p), &s.clone(), item.span)),
                    None => {
                        let candidates: Vec<String> =
                            settings.iter().map(|s| s.name.clone()).collect();
                        let fix = Self::closest(&p.name.name, &candidates);
                        let d = self.error(
                            "check::unknown_prop",
                            format!("keyframes have no setting `{}`", p.name.name),
                            p.name.span,
                            "unknown",
                        );
                        d.help = Some("keyframes take `duration`, `delay`, `repeat` and `easing`; props go in stops: `50% { x: 4 }`".into());
                        d.suggest_opt(p.name.span, fix);
                    }
                },
                _ => {}
            }
        }
        self.nodes.pop();
        hir::Keyframes {
            def: id,
            stops,
            props,
        }
    }

    pub(super) fn service_decl(&mut self, id: DefId, s: &'a ast::Service) -> hir::ServiceDecl {
        let kind = s.source.kind.name.as_str();
        let mut args = Vec::new();
        // The evaluated source; cleared by any argument that is not a
        // constant.
        let mut constant = true;
        let mut texts: Vec<Option<ConstArg>> = Vec::new();
        match kind {
            "dbus" => {
                let bus = s.source.args.first();
                // The parser reports a missing or unknown bus and a missing
                // bus name (one mistake, one diagnostic): the checker only
                // stops evaluating the source.
                if !matches!(bus.map(|b| &b.kind),
                    Some(ast::ExprKind::Name(n)) if n.name == "system" || n.name == "session")
                {
                    constant = false;
                }
                for (i, a) in s.source.args.iter().enumerate().skip(1) {
                    if i > 2 {
                        self.error(
                            "check::too_many_args",
                            "a D-Bus service takes a bus, a name and an optional object path",
                            a.span,
                            "one too many",
                        );
                    }
                    let e = self.expect(a, &Ty::TEXT, "the bus name");
                    texts.push(const_arg(&e));
                    args.push(e);
                }
                if s.source.args.len() < 2 {
                    constant = false;
                }
            }
            "dir" | "file" | "listen" | "poll" => {
                // The parser reports a count other than one (and a poll
                // without `every`): one mistake, one diagnostic.
                for a in s.source.args.iter().take(1) {
                    let want = if kind == "file" || kind == "dir" {
                        Ty::PATH
                    } else {
                        Ty::Union(vec![Ty::TEXT, Ty::list(Ty::TEXT)])
                    };
                    let e = self.expect(a, &want, &format!("`{kind}`"));
                    texts.push(const_arg(&e));
                    args.push(e);
                }
                if s.source.args.len() != 1 {
                    constant = false;
                }
                // A poll of a file (a path, no spaces) runs nothing.
                let polls_file = kind == "poll"
                    && matches!(texts.first(), Some(Some(ConstArg::Text(t))) if is_file_target(t));
                if kind != "file" && kind != "dir" && !polls_file {
                    let chain = s.source.args.first().and_then(first_program);
                    let program = chain.as_ref().and_then(|c| c.last()).map(String::as_str);
                    // A block's own permit lists programs the same way a
                    // top-level one does: bare allows any, a list only those.
                    let in_block: Vec<Option<Vec<String>>> = s
                        .body
                        .items
                        .iter()
                        .filter_map(|i| match &i.kind {
                            ItemKind::Permit(p) if p.capability.name == "exec" => {
                                Some(super::collect::permit_programs(&p.args))
                            }
                            _ => None,
                        })
                        .collect();
                    let allowed =
                        in_block
                            .iter()
                            .chain(self.permits.iter())
                            .any(|p| match (p, &chain) {
                                (None, _) => true,
                                (Some(list), Some(chain)) => chain.iter().any(|w| list.contains(w)),
                                (Some(_), None) => false,
                            });
                    if !allowed {
                        let prog = program.unwrap_or("the command");
                        self.error(
                            "check::no_permit",
                            format!("running `{prog}` needs `permit exec`"),
                            s.source.span,
                            "not permitted",
                        )
                        .help = s
                            .source
                            .args
                            .first()
                            .map(|e| super::collect::permit_help(e, prog));
                    }
                }
            }
            _ => constant = false,
        }
        for (a, t) in s
            .source
            .args
            .iter()
            .skip(usize::from(kind == "dbus"))
            .zip(&texts)
        {
            if t.is_none() {
                self.error(
                    "check::not_constant",
                    "a service's source is fixed when the config loads: write it out",
                    a.span,
                    "not a constant",
                )
                .help = Some("a string (`\"…\"`), or a list of strings for a command".into());
                constant = false;
            }
        }
        let every = match (&s.source.every, kind) {
            (Some(e), "poll") => Some(self.expect(e, &Ty::DURATION, "`every`")),
            // An unknown source is the parser's one diagnostic: its
            // `every` is not also misplaced.
            (Some(e), "dbus" | "dir" | "file" | "listen") => {
                self.error(
                    "check::misplaced",
                    "`every` is for `poll` services",
                    e.span,
                    "not polled",
                );
                None
            }
            // A poll without `every` is the parser's diagnostic.
            _ => None,
        };
        // (proc-ok) `ok` on a polled command alone.
        let polls_file =
            matches!(texts.first(), Some(Some(ConstArg::Text(t))) if is_file_target(t));
        let ok = match &s.source.ok {
            Some(c) if kind == "poll" && !polls_file => self.ok_statuses(c),
            Some(c) => {
                let why = match kind {
                    "listen" => {
                        "a `from listen` command that ends is restarted, whatever its status"
                    }
                    "poll" => "a polled file runs no program",
                    _ => "only a command has an exit status",
                };
                self.ok_not_here(c, why);
                vec![0]
            }
            None => vec![0],
        };
        let interval = every.as_ref().and_then(const_duration);
        if let (Some(e), None) = (&s.source.every, interval)
            && kind == "poll"
        {
            self.error(
                "check::not_constant",
                "a poll's interval is fixed when the config loads: write it out",
                e.span,
                "not a constant duration above zero",
            )
            .help = Some("`every 5s`, `every 500ms`".into());
        }
        let spec = if !constant {
            None
        } else {
            match (kind, texts.as_slice()) {
                ("dbus", [Some(ConstArg::Text(name)), rest @ ..]) => {
                    let system = matches!(
                        s.source.args.first().map(|b| &b.kind),
                        Some(ast::ExprKind::Name(n)) if n.name == "system"
                    );
                    let path = match rest.first() {
                        Some(Some(ConstArg::Text(p))) => Some(p.clone()),
                        _ => None,
                    };
                    Some(hir::SourceSpec::Dbus {
                        system,
                        name: name.clone(),
                        path,
                    })
                }
                ("file", [Some(ConstArg::Text(path))]) => {
                    Some(hir::SourceSpec::File { path: path.clone() })
                }
                ("dir", [Some(ConstArg::Text(path))]) => {
                    Some(hir::SourceSpec::Dir { path: path.clone() })
                }
                ("listen", [Some(arg)]) => {
                    command_of(arg).map(|command| hir::SourceSpec::Listen { command })
                }
                ("poll", [Some(arg)]) => {
                    let target = match arg {
                        ConstArg::Text(t) if is_file_target(t) => {
                            Some(hir::PollTarget::File(t.clone()))
                        }
                        _ => command_of(arg).map(hir::PollTarget::Command),
                    };
                    match (target, interval) {
                        (Some(target), Some(every)) => Some(hir::SourceSpec::Poll {
                            target,
                            every,
                            ok: ok.clone(),
                        }),
                        _ => None,
                    }
                }
                _ => None,
            }
        };
        // A command polled faster than this forks for little: it runs at
        // this interval (the runtime clamps the same way).
        if let Some(hir::SourceSpec::Poll {
            target: hir::PollTarget::Command(_),
            every,
            ..
        }) = &spec
            && *every < hir::MIN_COMMAND_POLL
            && let Some(e) = &s.source.every
        {
            self.warning(
                "check::poll_too_fast",
                format!(
                    "a command is polled at most every {}ms",
                    hir::MIN_COMMAND_POLL.as_millis()
                ),
                e.span,
                format!("it runs every {}ms", hir::MIN_COMMAND_POLL.as_millis()),
            )
            .help =
                Some("use `from listen` for a command that reports changes, or poll a file".into());
        }
        let rid = match self.defs[id.0 as usize].kind {
            DefKind::Service(r) => Some(r),
            _ => None,
        };
        let declared: Vec<&'a ast::Field> = s
            .body
            .items
            .iter()
            .filter_map(|i| match &i.kind {
                ItemKind::Field(f) => Some(f),
                _ => None,
            })
            .collect();
        let fields = self.source_fields(kind, rid, &declared);
        // (M6) `action hold(profile: text) = HoldProfile`: a method of a
        // D-Bus object; other sources have none to call.
        let mut actions = Vec::new();
        for item in &s.body.items {
            let ItemKind::Action(a) = &item.kind else {
                continue;
            };
            if kind != "dbus" {
                self.error(
                    "check::misplaced",
                    format!("a `{kind}` service has no methods to call"),
                    a.span,
                    "not a `dbus` service",
                )
                .help = Some(
                    "declare a command at the top level instead: `action name(p: text) \
                     [\"program\", p]`"
                        .into(),
                );
                continue;
            }
            self.method_action_extras(a);
            let ast::ActionBody::Method(m) = &a.body else {
                continue;
            };
            let params = rid
                .and_then(|r| self.types.record(r).method(&a.name.name).cloned())
                .and_then(|m| m.sigs.first().cloned())
                .map(|sig| sig.params.iter().map(|p| p.ty.clone()).collect())
                .unwrap_or_default();
            actions.push(hir::ServiceAction {
                name: a.name.name.clone(),
                span: a.name.span,
                params,
                method: m.name.clone(),
                method_span: m.span,
            });
        }
        hir::ServiceDecl {
            def: id,
            file: self.file(),
            name_span: s.name.span,
            source_span: s.source.span,
            source: kind.to_string(),
            args,
            every,
            fields,
            actions,
            spec,
        }
    }

    /// The fields a source of `kind` fills (a service's, or (proc-run) an
    /// action's block, `kind` "action"), each with the key it reads; `rid`
    /// is the record the signatures gave them.
    pub(super) fn source_fields(
        &mut self,
        kind: &str,
        rid: Option<crate::ty::RecordId>,
        declared: &[&'a ast::Field],
    ) -> Vec<hir::ServiceField> {
        let mut fields = Vec::new();
        for f in declared {
            let ty = rid
                .and_then(|r| {
                    self.types
                        .record(r)
                        .field(&f.name.name)
                        .map(|d| d.ty.clone())
                })
                .unwrap_or(Ty::Error);
            let (source_key, key) = match f.default.as_ref().map(|d| &d.kind) {
                None => (None, vec![f.name.name.clone()]),
                Some(ast::ExprKind::String(s)) => (Some(s.value.clone()), vec![s.value.clone()]),
                Some(_) => match f.default.as_ref().and_then(key_path) {
                    Some(path) => (Some(path.join(".")), path),
                    None => (None, vec![f.name.name.clone()]),
                },
            };
            if holds_dict(&self.types, &ty, &mut HashSet::new()) {
                self.dict_service(&ty, f.ty.span, "a service field");
            } else if !readable(&self.types, &ty, &mut HashSet::new()) {
                self.error(
                    "check::type_mismatch",
                    format!(
                        "a service field holds data its source reads: `{}` is not data",
                        self.types.show(&ty)
                    ),
                    f.ty.span,
                    "not readable from a source",
                )
                .help = Some(
                    "use `bool`, `int`, `float`, `percent`, `length`, `angle`, `duration`, \
                     `color`, `text`, `path`, an enum, a `type` you declare, or a list or \
                     optional of these"
                        .into(),
                );
            }
            if let Some(d) = &f.default
                && source_key.is_none()
            {
                self.error(
                    "check::type_mismatch",
                    "a service field's `= …` names where it reads from",
                    d.span,
                    "not a property or key name",
                )
                .help = Some("`profile: text rw = ActiveProfile`".into());
            }
            // A D-Bus field reads one property whole: `= Prop.sub` would
            // otherwise read `Prop` and drop `.sub` without a word.
            if kind == "dbus"
                && key.len() > 1
                && let Some(d) = &f.default
            {
                self.error(
                    "check::type_mismatch",
                    "a `dbus` service's field reads one property: name it alone",
                    d.span,
                    "a key path, not a property name",
                )
                .help = Some(format!(
                    "`= {}`; declare the property's dictionary or struct as a `type`",
                    key[0]
                ));
            }
            if let Some(rw) = f.rw
                && kind != "dbus"
            {
                self.error(
                    "check::not_writable",
                    if kind == "action" {
                        "an action's fields cannot be written".to_string()
                    } else {
                        format!("a `{kind}` service's fields cannot be written")
                    },
                    rw,
                    "not writable",
                )
                .help = Some(
                    "only a `dbus` service's fields can be `rw` (writing sets the property)".into(),
                );
            }
            fields.push(hir::ServiceField {
                name: f.name.name.clone(),
                span: f.name.span,
                ty,
                rw: f.rw.is_some(),
                source_key,
                key,
                key_span: f.default.as_ref().map_or(f.name.span, |d| d.span),
            });
        }
        fields
    }
}

/// Whether a source's document can hold a value of `ty`, as a service
/// field's type (design.md: `from file`, `from listen` and `from poll`
/// are checked against the schema you declare): the primitives a value
/// converts to from text or a number, enums, and lists, optionals and
/// records you declare (`type`) of these. A schema record (`Screen`) is a
/// live entity its service owns; paints, fonts, shadows and handles are
/// not data a document holds.
/// (services-round) The builtin records a service's document may hold
/// (a `from dir` service's files, and their times): plain data, read
/// field by field like a declared `type`.
const DOCUMENT_RECORDS: &[&str] = &["File", "Date"];

/// Whether a value of `ty` holds a dictionary anywhere (itself, in a list
/// or an optional, or in a record's field).
pub(super) fn holds_dict(
    types: &crate::ty::TypeTable,
    ty: &Ty,
    seen: &mut HashSet<crate::ty::RecordId>,
) -> bool {
    match ty {
        Ty::Dict(..) => true,
        Ty::Optional(t) | Ty::List(t, _) | Ty::Async(t) => holds_dict(types, t, seen),
        Ty::Record(r) if seen.insert(*r) => {
            let fields = &types.record(*r).fields;
            super::grow(|| fields.iter().any(|f| holds_dict(types, &f.ty, seen)))
        }
        _ => false,
    }
}

/// Whether the place `h` goes through a dictionary entry (`m[k]`,
/// `m[k].f`).
pub(super) fn dict_entry_on_path(h: &hir::Expr) -> bool {
    match &h.kind {
        hir::ExprKind::Index { base, .. } if matches!(base.ty.non_null(), Ty::Dict(..)) => true,
        hir::ExprKind::Index { base, .. } | hir::ExprKind::Field { base, .. } => {
            dict_entry_on_path(base)
        }
        _ => false,
    }
}

pub(super) fn readable(
    types: &crate::ty::TypeTable,
    ty: &Ty,
    seen: &mut HashSet<crate::ty::RecordId>,
) -> bool {
    match ty {
        Ty::Error | Ty::Any | Ty::Enum(_) => true,
        Ty::Prim(p) => matches!(
            p,
            Prim::Bool
                | Prim::Int
                | Prim::Float
                | Prim::Length
                | Prim::Percent
                | Prim::Angle
                | Prim::Duration
                | Prim::Color
                | Prim::Text
                | Prim::Path
        ),
        Ty::Optional(inner) | Ty::List(inner, _) => readable(types, inner, seen),
        Ty::Record(r) => {
            if !seen.insert(*r) {
                return true;
            }
            let def = types.record(*r);
            // (services-round) The builtin records a document may hold:
            // a `from dir` service's `File`, and the `Date` it carries.
            let document = !matches!(def.origin, Origin::User(..))
                && DOCUMENT_RECORDS.contains(&def.name.as_str());
            if !document
                && (!matches!(def.origin, Origin::User(..))
                    || def.handle
                    || !def.methods.is_empty()
                    || !def.events.is_empty())
            {
                return false;
            }
            super::grow(|| def.fields.iter().all(|f| readable(types, &f.ty, seen)))
        }
        _ => false,
    }
}

/// A source argument known when the config loads.
enum ConstArg {
    Text(String),
    List(Vec<String>),
}

fn const_arg(e: &hir::Expr) -> Option<ConstArg> {
    match &e.kind {
        hir::ExprKind::Text(t) => Some(ConstArg::Text(t.clone())),
        hir::ExprKind::List(items) => items
            .iter()
            .map(|i| match &i.kind {
                hir::ExprKind::Text(t) => Some(t.clone()),
                _ => None,
            })
            .collect::<Option<Vec<String>>>()
            .map(ConstArg::List),
        _ => None,
    }
}

fn const_duration(e: &hir::Expr) -> Option<std::time::Duration> {
    let hir::ExprKind::Number { value, unit } = &e.kind else {
        return None;
    };
    let secs = match unit {
        Some(ast::Unit::S) => *value,
        Some(ast::Unit::Ms) => *value / 1000.0,
        Some(ast::Unit::Min) => *value * 60.0,
        Some(ast::Unit::H) => *value * 3600.0,
        _ => return None,
    };
    // `try_from` refuses what a `Duration` cannot hold (a typo like
    // `99999999999999999999s`): reported as not a constant, never a panic.
    (secs > 0.0)
        .then(|| std::time::Duration::try_from_secs_f64(secs).ok())
        .flatten()
}

/// A poll target that names a file: a path (`/…`, `~/…`, `./…`) with no
/// whitespace. Anything else is a command line.
pub(crate) fn is_file_target(t: &str) -> bool {
    (t.starts_with('/') || t.starts_with("~/") || t.starts_with("./"))
        && !t.chars().any(char::is_whitespace)
}

/// A command's arguments: a list as given, a string split into words
/// (`"…"` and `'…'` group, `\` escapes; no shell runs it).
fn command_of(arg: &ConstArg) -> Option<Vec<String>> {
    let argv = match arg {
        ConstArg::List(l) => l.clone(),
        ConstArg::Text(t) => split_words(t),
    };
    (!argv.is_empty() && !argv[0].is_empty()).then_some(argv)
}

/// Split a command line into words as a shell would, without running
/// one: whitespace separates, quotes group, a backslash escapes.
pub fn split_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut started = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            '"' | '\'' => {
                started = true;
                for d in chars.by_ref() {
                    if d == c {
                        break;
                    }
                    cur.push(d);
                }
            }
            '\\' => {
                started = true;
                if let Some(d) = chars.next() {
                    cur.push(d);
                }
            }
            c => {
                started = true;
                cur.push(c);
            }
        }
    }
    if started {
        out.push(cur);
    }
    out
}

/// `= ActiveProfile`, `= a.b`: the key path a field reads.
fn key_path(e: &ast::Expr) -> Option<Vec<String>> {
    match &e.kind {
        ast::ExprKind::Name(i) => Some(vec![i.name.clone()]),
        ast::ExprKind::Field {
            base,
            name,
            optional: false,
        } => {
            let mut p = key_path(base)?;
            p.push(name.name.clone());
            Some(p)
        }
        ast::ExprKind::Paren(inner) => key_path(inner),
        _ => None,
    }
}

enum Shape {
    Sides(Ty),
    Tuple(Vec<Ty>),
    Shadows,
    List(Ty),
}

/// What a shader uniform (`u_speed: 0.4`, `u_tint: $accent`, `u_dir: 1,
/// 0`) may hold: the values WGSL uniforms take (scalars, lengths, angles,
/// durations, colours, and comma vectors of them). `check/shaders.rs`
/// then checks each against the uniform naga reflects from the `.wgsl` file.
fn uniform_ty() -> Ty {
    let scalars = vec![
        Ty::FLOAT,
        Ty::PERCENT,
        Ty::LENGTH,
        Ty::ANGLE,
        Ty::DURATION,
        Ty::COLOR,
    ];
    let vector = Ty::List(Box::new(Ty::Union(scalars.clone())), false);
    let mut alts = scalars;
    alts.push(vector);
    Ty::Union(alts)
}

/// A child that renders inside its parent (of kind `parent`), for
/// "takes no children" (a `popup` or `tooltip` is its own surface, so a
/// leaf may hold one, and an element whose schema says it goes only in
/// `parent` is part of it: `letters` in a `text`).
fn rendered_child(schema: &crate::schema::Schema, n: &Node, parent: &str) -> Option<Span> {
    match n {
        Node::Element(e) => match &e.kind {
            ElementKind::Builtin(k) if k == "popup" || k == "tooltip" => None,
            ElementKind::Builtin(k)
                if schema
                    .element(k)
                    .is_some_and(|s| s.flags.only_in.as_deref() == Some(parent)) =>
            {
                None
            }
            _ => Some(e.span),
        },
        Node::If(i) => Some(i.span),
        Node::For(f) => Some(f.span),
        Node::Match(m) => Some(m.span),
        Node::Slot(s) => Some(*s),
        _ => None,
    }
}

/// `8`, `$space.2`, `x` as written, for a "use commas" fix.
fn simple_text(e: &ast::Expr) -> Option<String> {
    match &e.kind {
        ast::ExprKind::Number(n) => Some(format!(
            "{}{}",
            n.value,
            n.unit.map_or("", ast::Unit::as_str)
        )),
        ast::ExprKind::Unary {
            op: ast::UnaryOp::Neg,
            expr,
        } => simple_text(expr).map(|s| format!("-{s}")),
        _ => path_text(e),
    }
}

/// What a `keyframes` block may set besides its stops.
fn keyframe_settings(schema: &crate::schema::Schema) -> Vec<PropSchema> {
    let curve = schema.types.find_enum("Curve").map_or(Ty::Error, Ty::Enum);
    [
        ("duration", Ty::DURATION),
        ("delay", Ty::DURATION),
        ("repeat", Ty::INT),
        ("alternate", Ty::BOOL),
        ("easing", Ty::Union(vec![Ty::opaque("Easing"), curve])),
    ]
    .into_iter()
    .map(|(n, t)| PropSchema {
        name: n.to_string(),
        ty: t,
        two_way: false,
        inherited: false,
        sub: Vec::new(),
    })
    .collect()
}

/// Adds a missing-key fix to `d`: `replacement` for `span` in `file`
/// (zero-width to insert), titled for the editor's code action.
pub(super) fn add_key(
    d: &mut Diagnostic,
    file: FileId,
    span: Span,
    replacement: String,
    title: String,
) {
    d.suggestions.push(Suggestion {
        file,
        span,
        replacement,
        title: Some(title),
    });
}

/// (graph-follow review) Where a `range:` value says `auto` (the whole, or
/// either end).
fn auto_end(e: &ast::Expr) -> Option<Span> {
    match &e.kind {
        ast::ExprKind::Name(n) if n.name == "auto" => Some(n.span),
        ast::ExprKind::Commas(items) => items.iter().find_map(auto_end),
        _ => None,
    }
}

/// (flex) Whether a surface of `kind` with these items has one instance
/// per monitor, `screen` in scope: a `bar` and a `lock` always; a
/// `panel` or `osd` whose `screens:` is written and is not `focused`
/// (`all`, a name, a list, or an expression).
pub(crate) fn per_screen(kind: &str, items: &[ast::Item]) -> bool {
    match kind {
        // (window) One window, wherever the compositor puts it.
        "window" => false,
        "panel" | "osd" => items.iter().any(|i| {
            matches!(&i.kind, ItemKind::Prop(p) if p.name.name == "screens"
                && !matches!(&p.value.kind, ast::ExprKind::Name(n) if n.name == "focused"))
        }),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use crate::SourceMap;

    fn codes(src: &str) -> Vec<(String, String)> {
        let mut map = SourceMap::new();
        map.add("tree.strand", src.to_string());
        let c = crate::compile_with(&map, crate::schema::Schema::builtin());
        c.diagnostics
            .iter()
            .map(|d| (d.code.to_string(), d.message.clone()))
            .collect()
    }

    /// (M4) An svg layer's `#id { … }` block takes the six props render
    /// applies to a layer; any other prop of the `svg` is an error there.
    #[test]
    fn svg_layers_take_only_their_props() {
        let ok = "state level = 0.5\nbar B { edge: top; height: 30\n  svg \"/tmp/g.svg\" {\n    \
                  #needle { rotate: level * 270deg; scale: 1.2; x: 2; y: -1; opacity: 0.8 }\n    \
                  #face { fill: #ff0000 }\n  }\n}\n";
        let got = codes(ok);
        assert!(got.iter().all(|(c, _)| c == "check::raw_color"), "{got:?}");
        let bad = "bar B { edge: top; height: 30\n  svg \"/tmp/g.svg\" {\n    \
                   #needle { width: 10; pad: 4; rotate: 90deg }\n  }\n}\n";
        let ours: Vec<String> = codes(bad)
            .into_iter()
            .filter(|(c, _)| c == "check::svg_part_prop")
            .map(|(_, m)| m)
            .collect();
        assert_eq!(
            ours,
            [
                "`#needle` cannot take `width`",
                "`#needle` cannot take `pad`"
            ]
        );
    }
}
