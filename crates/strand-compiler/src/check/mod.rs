//! Name resolution and type checking.
//!
//! [`check`] takes every parsed file of a config (no imports: they form one
//! program) and returns the typed [`Program`](crate::hir::Program) plus
//! diagnostics. It never panics and always returns a program: names it
//! cannot resolve and expressions that do not type-check become
//! [`Ty::Error`], which is accepted everywhere, so one mistake gives one
//! diagnostic.
//!
//! Scoping (see `docs/internal/decisions.md`, wave2-check):
//! - components, surfaces, enums, types, fns, token sets, keyframes and
//!   custom services are global across the config's files; declaring one
//!   twice is an error naming both places;
//! - top-level `state` and `let` belong to their file; `export` makes them
//!   reachable from other files (and the CLI) as `file.name`;
//! - `state`/`let` in a component, surface or list item belong to it;
//!   handler and fn `let`s are local.
//!
//! The passes: collect declarations ([`collect`]), resolve signatures
//! (types, component parameters, fn signatures, token sets), then check
//! each file in order. `let`s, `state`s and fns without a return type are
//! checked on first use, which is also how static cycles are found.

mod actions;
pub mod assets;
mod boxes;
mod canvas;
mod collect;
mod cycles;
pub mod dbus;
mod effects;
mod expr;
pub mod files;
mod lock;
pub mod names;
pub mod paths;
mod percent;
mod prepin;
mod secrets;
pub mod settings;
pub mod shaders;
mod stmt;
mod surfaces;
mod tokens;
mod tree;

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::diagnostic::{Diagnostic, suggest};
use crate::hir::{
    self, Def, DefId, DefKind, Local, LocalId, LocalKind, NodeIdx, Program, Reference, Target,
};
use crate::schema::{ElementSchema, Schema};
use crate::source::FileId;
use crate::syntax::Span;
use crate::syntax::ast;
use crate::ty::{Prim, Ty, TypeTable};

/// Runs `f`, first moving to a fresh heap-allocated stack segment if
/// little of the current one is left. Every lazily checked entry point
/// (declarations, token entries, component bodies) goes through here, so
/// how deep a chain of definitions nests is bounded by memory, not by the
/// calling thread's stack.
pub(crate) fn grow<T>(f: impl FnOnce() -> T) -> T {
    const RED_ZONE: usize = 256 * 1024;
    const SEGMENT: usize = 4 * 1024 * 1024;
    stacker::maybe_grow(RED_ZONE, SEGMENT, f)
}

/// One file of the program.
#[derive(Clone, Copy, Debug)]
pub struct Module<'a> {
    pub file: FileId,
    /// The file stem: `theme` for `theme.strand` (the `theme` of
    /// `theme.look`).
    pub name: &'a str,
    pub ast: &'a ast::File,
    /// (dictionary) The file's text, for a fix that keeps what was
    /// written (`m[k] += f(x)` rewritten whole).
    pub text: &'a str,
}

/// What [`check`] returns.
#[derive(Debug, Default)]
pub struct Checked {
    pub program: Program,
    pub diagnostics: Vec<Diagnostic>,
    /// How many times the program was checked: 1, plus one per round of
    /// whole-number states found fractional (see [`check`]).
    pub passes: usize,
}

impl Checked {
    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(Diagnostic::is_error)
    }
}

/// Passes after which hand-offs are followed over-approximately (see
/// [`check`]).
pub const DEEP_FLOWS_AFTER: usize = 3;

/// Resolves names and checks types across every file of a config.
pub fn check<'a>(modules: &'a [Module<'a>], schema: &'a Schema) -> Checked {
    // An untyped `state`/`let` holding a whole number (`state i = 0`) is
    // an `int` until a fraction is written to it (`i = 0.5`, `i += t`, a
    // slider's `value: <-> i`); then it is a `float` and the program is
    // checked again with it pinned. A pass also records which whole
    // declarations are assigned from which (`b = a`, `b = a * 2`, also
    // through an untyped `let`, handler local or fn value in between), and
    // the pins are closed over those hand-offs, so a chain of them costs
    // one extra pass, not one per link. The fraction writes the source
    // shows plainly (`level = 0.5`, `level += dy * 0.05`, a slider's
    // `<-> level`) are pinned before the first pass ([`prepin`]), so the
    // usual config is checked once.
    //
    // Every pass but the last pins at least one more declaration (or
    // widens an inferred component parameter, see
    // [`Checker::param_pins`]), pins only grow and are bounded by the
    // declarations, so the loop ends. Hand-offs are followed through
    // arithmetic, `?:`, `??`, `match`, list literals and indexing; one the
    // checker does not follow precisely (a record field, `.first`) costs a
    // pass. So that a long chain of those cannot cost one pass per link
    // (quadratic), passes from [`DEEP_FLOWS_AFTER`] on record every
    // whole-number declaration a written value reads anywhere as a source:
    // over-approximate (such a config may get a `float` where an `int`
    // would have done), but the closure then pins the rest of the chain at
    // once.
    let mut pins: HashSet<DeclAt> = prepin::pre_pins(modules, schema);
    let mut param_pins: HashMap<DeclAt, Ty> = HashMap::new();
    let mut passes = 0;
    loop {
        let mut c = Checker::new(modules, schema);
        c.float_pins = pins.clone();
        c.param_pins = param_pins.clone();
        passes += 1;
        c.deep_flows = passes > DEEP_FLOWS_AFTER;
        c.run();
        let before = pins.len();
        pins.extend(c.widened.iter().copied());
        close_flows(&mut pins, &c.flows);
        let mut params_moved = false;
        for (k, t) in c.new_param_pins.drain() {
            if param_pins.get(&k) != Some(&t) {
                param_pins.insert(k, t);
                params_moved = true;
            }
        }
        if pins.len() == before && !params_moved {
            let mut out = c.finish();
            out.passes = passes;
            return out;
        }
    }
}

/// A declaration by where its name is: stable across checker passes.
pub(crate) type DeclAt = (FileId, Span);

/// Adds to `pins` every whole-number declaration assigned (directly or
/// through other hand-offs) from a pinned one: `(target, source)` edges.
fn close_flows(pins: &mut HashSet<DeclAt>, flows: &[(DeclAt, DeclAt)]) {
    let mut from: HashMap<DeclAt, Vec<DeclAt>> = HashMap::new();
    for &(target, source) in flows {
        from.entry(source).or_default().push(target);
    }
    let mut queue: Vec<DeclAt> = pins.iter().copied().collect();
    while let Some(s) = queue.pop() {
        for &t in from.get(&s).into_iter().flatten() {
            if pins.insert(t) {
                queue.push(t);
            }
        }
    }
}

/// A whole-number literal with no unit (`3`, `-1`, `(0)`): an `int` where
/// nothing else fixes its type (an untyped `state`/`let`, an argument to
/// an inferred component parameter).
pub(crate) fn is_whole_literal(e: &ast::Expr) -> bool {
    match &e.kind {
        ast::ExprKind::Number(n) => !n.fraction && n.unit.is_none(),
        ast::ExprKind::Paren(inner) => is_whole_literal(inner),
        ast::ExprKind::Unary {
            op: ast::UnaryOp::Neg,
            expr,
        } => is_whole_literal(expr),
        _ => false,
    }
}

/// The type a whole-number value takes where nothing else fixes it: `int`
/// for a whole-number literal, `[int]` for a list literal of them (`[1,
/// 2]`), `[[int]]` for a list of those, and so on; through `?:` and
/// `match` when every branch has that shape or is an empty list (`match
/// name { "DP-8" => [1, 2], _ => [] }` is `[int]`, decisions.md
/// m6-w2-language, Gaps 12). Arithmetic other than `/` on such whole
/// numbers is one too (`24 * 60`, `-(1 + 2)`, spec.md 7.1). `None` for
/// anything else, a lone empty list included.
pub(crate) fn whole_shape(e: &ast::Expr) -> Option<Ty> {
    if is_whole_literal(e) {
        return Some(Ty::INT);
    }
    // A sum of thousands of terms is as deep, so each level may grow the
    // stack as the checker's own walk does.
    let whole_int = |e: &ast::Expr| grow(|| whole_shape(e)) == Some(Ty::INT);
    match &e.kind {
        ast::ExprKind::Paren(inner) => whole_shape(inner),
        ast::ExprKind::Binary {
            op: ast::BinaryOp::Add | ast::BinaryOp::Sub | ast::BinaryOp::Mul | ast::BinaryOp::Rem,
            lhs,
            rhs,
        } => (whole_int(lhs) && whole_int(rhs)).then_some(Ty::INT),
        ast::ExprKind::Unary {
            op: ast::UnaryOp::Neg,
            expr,
        } => whole_int(expr).then_some(Ty::INT),
        ast::ExprKind::Array(items) => {
            let mut items = items.iter().map(whole_shape);
            let first = items.next()??;
            items
                .all(|t| t.as_ref() == Some(&first))
                .then(|| Ty::list(first))
        }
        ast::ExprKind::Ternary { then, else_, .. } => branches_shape([&**then, &**else_]),
        ast::ExprKind::Match(m) => branches_shape(m.arms.iter().map(|a| &a.body)),
        _ => None,
    }
}

/// The one whole-number shape every branch has, an empty list fitting
/// any list shape; `None` when they differ or none has one.
fn branches_shape<'e>(branches: impl IntoIterator<Item = &'e ast::Expr>) -> Option<Ty> {
    let mut shape: Option<Ty> = None;
    let mut empties = false;
    for b in branches {
        if is_empty_list(b) {
            empties = true;
            continue;
        }
        let s = whole_shape(b)?;
        match &shape {
            Some(prev) if *prev != s => return None,
            _ => shape = Some(s),
        }
    }
    match shape {
        Some(Ty::List(..)) | None => shape,
        // `c ? 1 : []` is no shape at all.
        Some(_) if empties => None,
        s => s,
    }
}

fn is_empty_list(e: &ast::Expr) -> bool {
    match &e.kind {
        ast::ExprKind::Paren(inner) => is_empty_list(inner),
        ast::ExprKind::Array(items) => items.is_empty(),
        _ => false,
    }
}

/// `shape` with its `int`s made `float`s: what a whole-number declaration
/// becomes once a fraction is written to it.
pub(crate) fn fractional(shape: &Ty) -> Ty {
    match shape {
        Ty::List(t, keyed) => Ty::List(Box::new(fractional(t)), *keyed),
        _ => Ty::FLOAT,
    }
}

/// Whether `ty` is a whole-number shape: `int`, `[int]`, `[[int]]` and
/// so on (what [`fractional`] widens).
pub(crate) fn is_whole_ty(ty: &Ty) -> bool {
    match ty {
        Ty::List(t, _) => is_whole_ty(t),
        t => *t == Ty::INT,
    }
}

/// Tree keywords, offered when an unknown element looks like one
/// (`whn hover { … }` → `when`).
pub(crate) const TREE_KEYWORDS: &[&str] = &[
    "when", "if", "else", "match", "for", "on", "after", "every", "enter", "exit", "state", "let",
    "slot", "set", "play",
];

/// Top-level keywords, offered the same way.
pub(crate) const TOP_KEYWORDS: &[&str] = &[
    "component",
    "bar",
    "panel",
    "osd",
    "lock",
    "window",
    "state",
    "let",
    "export",
    "enum",
    "type",
    "fn",
    "tokens",
    "use",
    "service",
    "permit",
    "keyframes",
];

/// Unknown names per file that get a did-you-mean; see
/// [`Checker::may_suggest`].
pub(crate) const SUGGESTIONS_PER_FILE: u32 = 200;

/// The node booleans every element has.
pub(crate) const NODE_BOOLS: &[&str] = &["hover", "pressed", "focused", "selected"];

#[derive(Clone, Copy, Debug)]
pub(crate) enum Binding {
    Local(LocalId),
    Def(DefId),
}

/// Where the checker is.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Ctx {
    /// In a handler body: assignment, actions and `await` are allowed.
    pub handler: bool,
    /// In a `fn` body: no assignment to outside names, no actions.
    pub pure_fn: bool,
    /// The component being checked.
    pub component: Option<DefId>,
    /// The component or surface nested `state`/`let` belong to.
    pub owner: Option<DefId>,
    /// In a prop value: raw colours are linted.
    pub prop: bool,
    /// In a `let`'s value: raw colours are collected in
    /// [`Checker::let_colours`], linted if the `let` holds a colour.
    pub let_value: bool,
    /// Checking a token definition (an index into the token entries).
    pub token_entry: Option<usize>,
    /// The `fn` whose body is being checked.
    pub fn_def: Option<DefId>,
    /// In a lambda a binding makes (not a handler's, not a `fn`'s): an
    /// async service call there never gets its answer.
    pub binding_lambda: bool,
    /// (M6) In a `use tokens …, palette …` clause: the palette is being
    /// chosen, so `$palette.<name>` cannot be read there.
    pub in_use: bool,
    /// On the path of an assignment's target (its names, fields and
    /// indexes, not its keys): a dictionary entry `m[k]` there is the
    /// entry written, a `V`, where a read gives a `V?` (decisions.md,
    /// dictionary).
    pub place: bool,
    /// (action-coalesced) In a `for` body of a handler: a declared action
    /// without a result called here loses all but its latest queued call.
    pub in_loop: bool,
}

/// An element being checked.
#[derive(Clone, Debug)]
pub(crate) struct NodeCtx<'a> {
    pub idx: NodeIdx,
    pub kind: String,
    pub schema: Option<&'a ElementSchema>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum LazyAst<'a> {
    Let(&'a ast::Let, bool),
    State(&'a ast::State, bool),
    Fn(&'a ast::FnDecl),
}

#[derive(Clone, Debug)]
pub(crate) struct Pending<'a> {
    pub what: LazyAst<'a>,
    pub module: usize,
    pub scope_depth: usize,
    pub node_depth: usize,
    pub ctx: Ctx,
}

#[derive(Clone, Debug)]
pub(crate) enum LazyState<'a> {
    /// Not checked lazily, or its type is known.
    Ready,
    Pending(Pending<'a>),
    Checking,
    Done,
}

#[derive(Clone, Debug)]
pub(crate) enum DoneHir {
    Let(hir::LetDecl),
    State(hir::StateDecl),
    Fn(hir::FnDecl),
}

/// A component's call signature.
#[derive(Clone, Debug)]
pub(crate) struct CompSig {
    pub params: Vec<CompParam>,
    pub has_slot: bool,
    /// (M6) The kind of the one element the component's tree is (an
    /// element or component name), which a call's `id:` and handlers
    /// are about; `None` when the tree is not one element.
    pub root: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct CompParam {
    pub name: String,
    pub ty: Ty,
    pub has_default: bool,
    /// What its numbers are, when its type is not declared.
    pub reads: percent::Reads,
    /// Written with neither a type nor a default (`Toast(n)`): its type
    /// is joined from the arguments at its call sites.
    pub infer: bool,
}

/// An argument passed to a parameter whose type is inferred: where, its
/// type, and what its numbers are.
pub(crate) type PassedArg = (FileId, Span, Ty, percent::Reads);

/// A component whose body waits for its call sites (it has a parameter
/// to infer).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Deferred<'a> {
    pub module: usize,
    /// Where its item goes among the file's items.
    pub index: usize,
    pub def: DefId,
    pub ast: &'a ast::Component,
}

pub(crate) struct Checker<'a> {
    pub schema: &'a Schema,
    pub modules: &'a [Module<'a>],
    pub types: TypeTable,
    pub defs: Vec<Def>,
    pub lazy: Vec<LazyState<'a>>,
    pub done: HashMap<DefId, DoneHir>,
    pub locals: Vec<Local>,
    pub refs: Vec<Reference>,
    pub diags: Vec<Diagnostic>,
    /// Global names: components, surfaces, enums, types, fns, token sets,
    /// keyframes, custom services.
    pub globals: HashMap<String, DefId>,
    /// (M6) Each file's own global declarations (`names.rs`).
    pub module_globals: Vec<HashMap<String, DefId>>,
    /// (M6) Every declaration of each global name, one per file: more
    /// than one only for components, types, enums and `fn`s.
    pub global_decls: HashMap<String, Vec<DefId>>,
    /// Each file's top-level `state`/`let`.
    pub file_scopes: Vec<HashMap<String, DefId>>,
    /// File stems, for `file.name`.
    pub file_index: HashMap<String, usize>,
    pub comp_sigs: HashMap<DefId, CompSig>,
    pub tokens: tokens::Tokens<'a>,
    /// Key paths of keyed `state` collections.
    pub state_keys: HashMap<DefId, Vec<String>>,
    /// (dictionary) Key paths of `let`s over one (`let shown =
    /// pins.filter(…)`): what `shown.get(k)` finds by.
    pub view_keys: HashMap<DefId, Vec<String>>,
    /// Where `key …` would go in an unkeyed `state` list of records.
    pub key_slots: HashMap<DefId, (FileId, u32)>,
    /// Untyped component parameters (an error if used).
    pub untyped: HashSet<LocalId>,
    pub reported: HashSet<(FileId, Span)>,
    /// `id:` names, found before the tree is checked so they can be used
    /// before the element that declares them.
    pub ids: HashMap<(usize, Span), (LocalId, NodeIdx)>,
    /// (keyboard) The element a plain `id:` names, for what only one kind
    /// of element can do (`check::not_a_list`).
    pub id_elements: HashMap<NodeIdx, &'a ast::Element>,
    /// Programs `permit exec` allows; `None` allows any.
    pub permits: Vec<Option<Vec<String>>>,
    /// (proc-run) The record of each top-level action's block of fields
    /// (`action backup(…) […] { percent_done: float? }`), served as a
    /// `from listen` service named after the action (decisions.md
    /// proc-interface).
    pub action_blocks: HashMap<DefId, crate::ty::RecordId>,
    pub uses: Vec<(usize, Span, &'static str)>,

    pub module: usize,
    pub scopes: Vec<Vec<(String, Binding)>>,
    /// (gallery) While a component call's parameter or handler is
    /// checked: the component's name, and the names its block declares,
    /// which are the content's of its `slot` and not in scope there.
    pub call_block: Option<(String, Vec<String>)>,
    pub nodes: Vec<NodeCtx<'a>>,
    pub ctx: Ctx,
    /// Lazily checked definitions in progress, for cycle reports.
    pub stack: Vec<DefId>,
    pub next_node: u32,
    /// The type `page` names take inside `pages` (its `current`).
    pub pages_current: Vec<Ty>,
    /// Declarations by the span of their name, per file.
    pub item_defs: HashMap<(usize, Span), DefId>,
    /// Checked defaults of component parameters.
    pub param_defaults: HashMap<(DefId, usize), hir::Expr>,
    pub out_files: Vec<hir::FileHir>,
    /// (M5) `file` elements' compiled `text:` props, by the value's span
    /// (`files.rs`).
    pub file_texts: Vec<((FileId, Span), std::sync::Arc<crate::template::Template>)>,
    /// (M5) `file` elements' literal `template:` paths (`files.rs`).
    pub file_templates: Vec<files::TemplatePath>,
    /// (M5) The current file's top-level `file` elements.
    pub top_outputs: Vec<hir::Element>,
    /// Component calls being checked.
    pub calls: Vec<tree::CallCtx>,
    /// Token entries of each component's `tokens { }`.
    pub comp_tokens: HashMap<DefId, Vec<usize>>,
    /// Components' `tokens { }` blocks, flattened once every file's names
    /// are known: (M6) a component whose name another file declares too
    /// keeps its tokens under `$file.Name.…` (spec.md 4.2).
    pub token_blocks: Vec<(DefId, usize, &'a ast::Block<ast::TokenEntry>)>,
    /// Parameters of fns whose return type comes from their body.
    pub fn_params: HashMap<DefId, Vec<crate::ty::ParamSig>>,
    /// Argument types at the call sites of parameters to infer, with
    /// where each was passed.
    pub param_args: HashMap<(DefId, usize), Vec<PassedArg>>,
    /// Inferred parameters whose callers disagree (already reported).
    pub infer_failed: HashSet<(DefId, usize)>,
    pub deferred: Vec<Deferred<'a>>,
    /// Did-you-mean suggestions each file may still compute.
    pub suggestions_left: Vec<u32>,
    /// The name being checked is the base of `name.field`.
    pub field_base: bool,
    /// `let`s whose value reads nothing that changes (`let c = 1`).
    pub constant_lets: HashSet<DefId>,
    /// (flex) The `let`s whose value is a time signal (`t`, `wave(…)`):
    /// a canvas's `draw:` reading one is an error (`canvas.rs`).
    pub time_lets: HashSet<DefId>,
    /// `fn`s whose body calls an async service method directly.
    pub fetching_fns: HashSet<DefId>,
    /// `fn` calls inside `fn` bodies: caller, callee.
    pub fn_calls: Vec<(DefId, DefId)>,
    /// `fn` calls in bindings: callee, module and span of the call.
    pub binding_fn_calls: Vec<(DefId, usize, Span)>,
    /// Untyped `state`s and `let`s initialised with a whole number (or a
    /// list of them), with the type they hold this pass: `int`, `[int]`
    /// (see [`check`] and [`whole_shape`]).
    pub whole: HashMap<DefId, Ty>,
    /// Of those, the ones a fraction was written to this pass.
    pub widened: HashSet<(FileId, Span)>,
    /// Whole-number declarations earlier passes found fractions written
    /// to: typed `float`.
    pub float_pins: HashSet<(FileId, Span)>,
    /// (dictionary) `state`s whose dictionary type comes from their
    /// literal (`state m = ["a": 1]`): a fraction written to an entry is
    /// helped to a declaration, not rounded.
    pub untyped_dicts: HashSet<DefId>,
    /// (dictionary) The span of the expression statement being checked,
    /// a call standing alone: only there can a foreign method's fix turn
    /// it into a write (`m.set(k, v)` to `m[k] = v`).
    pub stmt_expr: Option<Span>,
    /// (action-coalesced) The declared actions without a result called so
    /// far in each block being checked, innermost last: a call of one
    /// already called in this block or an enclosing one runs after it on
    /// every path.
    pub action_calls: Vec<Vec<DefId>>,
    /// The inferred component parameter whose argument is being checked
    /// (for the help on a bare builtin variant: `Side center`).
    pub infer_arg: Option<String>,
    /// Follow hand-offs through every read, not only the precise forms
    /// (a late pass, see [`check`]).
    pub deep_flows: bool,
    /// Hand-offs between whole-number declarations this pass: `(target,
    /// source)` for `target = …source…` (see [`check`]).
    pub flows: Vec<(DeclAt, DeclAt)>,
    /// The whole-number declarations the value of an untyped `let` or
    /// `state`, or of a fn without a return type, reads (through
    /// arithmetic, `?:`, `??` and other such values), so a hand-off
    /// through it is followed like a direct one.
    pub value_sources: HashMap<DefId, Vec<DefId>>,
    /// The same for handler and fn `let`s.
    pub local_sources: HashMap<LocalId, Vec<DefId>>,
    /// Inferred component parameters (by the parameter's name) widened by
    /// an earlier pass: a call inside a cycle of such components passed a
    /// type the joined one did not cover (`A 0.5` after `A 1`).
    pub param_pins: HashMap<DeclAt, Ty>,
    /// Those found this pass.
    pub new_param_pins: HashMap<DeclAt, Ty>,
    /// Components whose inferred parameters have been joined.
    pub inferred: HashSet<DefId>,
    /// Overload attempts in progress ([`Checker::call_overloads`]).
    pub speculating: u32,
    /// (review) Arguments checked before the call they are in, to learn
    /// their type ([`Checker::reduce_call`]): the call takes them as they are.
    pub given: Vec<(&'a ast::Expr, hir::Expr)>,
    /// Diagnostics and references of declarations first checked during an
    /// overload attempt: they belong to the declaration, not the attempt,
    /// so a failed attempt does not drop them.
    pub kept: Vec<Diagnostic>,
    /// (final-review) What the numbers of each `state`, `let` and `fn`
    /// result without a declared type are, and of each such name in a
    /// handler, a `for`, a lambda or a component's parameters.
    pub untyped_defs: HashMap<DefId, percent::Reads>,
    pub untyped_locals: HashMap<LocalId, percent::Reads>,
    /// Fractions their value does not show: `1.0`, and a percentage made one
    /// (`300%`).
    pub decimals: HashSet<(FileId, Span)>,
    /// The same of a token, by its path.
    pub untyped_tokens: HashMap<String, percent::Reads>,
    /// What the numbers a list's method gives its lambda are.
    pub lambda_reads: Option<percent::LambdaReads>,
    pub kept_refs: Vec<Reference>,
    /// Raw colours in the `let` values being checked (see
    /// [`Checker::let_colour_lint`]).
    pub let_colours: Vec<Span>,
    /// (M6) Each component's `screen` (spec.md 5.2): the screen of the
    /// bar it is mounted in, a hidden parameter its callers pass. By
    /// component, and every such local made by component.
    pub comp_screen: HashMap<DefId, LocalId>,
    pub screen_owner: HashMap<LocalId, DefId>,
    /// Components that read their `screen` themselves.
    pub screen_read: HashSet<DefId>,
    /// Component calls and the `screen` in scope at each.
    pub screen_calls: Vec<ScreenCall>,
    /// The calls that pass `screen`, by call node, with what they pass.
    pub call_screens: BTreeMap<NodeIdx, LocalId>,
}

/// (M6) A component call and the `screen` in scope where it is made.
#[derive(Clone, Debug)]
pub(crate) struct ScreenCall {
    pub callee: DefId,
    pub at: Option<LocalId>,
    pub node: NodeIdx,
    pub module: usize,
    pub span: Span,
}

impl<'a> Checker<'a> {
    fn new(modules: &'a [Module<'a>], schema: &'a Schema) -> Self {
        Self {
            schema,
            modules,
            types: schema.types.clone(),
            defs: Vec::new(),
            lazy: Vec::new(),
            done: HashMap::new(),
            locals: Vec::new(),
            refs: Vec::new(),
            diags: Vec::new(),
            globals: HashMap::new(),
            module_globals: vec![HashMap::new(); modules.len()],
            global_decls: HashMap::new(),
            file_scopes: vec![HashMap::new(); modules.len()],
            file_index: HashMap::new(),
            comp_sigs: HashMap::new(),
            tokens: tokens::Tokens::default(),
            state_keys: HashMap::new(),
            view_keys: HashMap::new(),
            key_slots: HashMap::new(),
            untyped: HashSet::new(),
            reported: HashSet::new(),
            ids: HashMap::new(),
            id_elements: HashMap::new(),
            permits: Vec::new(),
            action_blocks: HashMap::new(),
            uses: Vec::new(),
            module: 0,
            scopes: Vec::new(),
            call_block: None,
            nodes: Vec::new(),
            ctx: Ctx::default(),
            stack: Vec::new(),
            next_node: 0,
            pages_current: Vec::new(),
            item_defs: HashMap::new(),
            param_defaults: HashMap::new(),
            out_files: Vec::new(),
            file_texts: Vec::new(),
            file_templates: Vec::new(),
            top_outputs: Vec::new(),
            calls: Vec::new(),
            comp_tokens: HashMap::new(),
            token_blocks: Vec::new(),
            fn_params: HashMap::new(),
            param_args: HashMap::new(),
            infer_failed: HashSet::new(),
            deferred: Vec::new(),
            suggestions_left: vec![SUGGESTIONS_PER_FILE; modules.len()],
            deep_flows: false,
            field_base: false,
            constant_lets: HashSet::new(),
            time_lets: HashSet::new(),
            fetching_fns: HashSet::new(),
            fn_calls: Vec::new(),
            binding_fn_calls: Vec::new(),
            whole: HashMap::new(),
            widened: HashSet::new(),
            float_pins: HashSet::new(),
            untyped_dicts: HashSet::new(),
            stmt_expr: None,
            action_calls: Vec::new(),
            infer_arg: None,
            flows: Vec::new(),
            value_sources: HashMap::new(),
            local_sources: HashMap::new(),
            param_pins: HashMap::new(),
            new_param_pins: HashMap::new(),
            inferred: HashSet::new(),
            speculating: 0,
            given: Vec::new(),
            kept: Vec::new(),
            untyped_defs: HashMap::new(),
            untyped_locals: HashMap::new(),
            decimals: HashSet::new(),
            untyped_tokens: HashMap::new(),
            lambda_reads: None,
            kept_refs: Vec::new(),
            let_colours: Vec::new(),
            comp_screen: HashMap::new(),
            screen_owner: HashMap::new(),
            screen_read: HashSet::new(),
            screen_calls: Vec::new(),
            call_screens: BTreeMap::new(),
        }
    }

    fn run(&mut self) {
        self.collect();
        self.signatures();
        let mut files = Vec::new();
        for (i, m) in self.modules.iter().enumerate() {
            self.module = i;
            let items = self.file_items(&m.ast.items);
            files.push(hir::FileHir {
                file: m.file,
                name: m.name.to_string(),
                items,
                outputs: std::mem::take(&mut self.top_outputs),
            });
        }
        self.deferred_components(&mut files);
        self.after(&files);
        self.component_cycles(&files);
        self.box_loops(&files);
        self.fetching_fn_calls();
        self.component_screens(&mut files);
        self.out_files = files;
    }

    /// A `fn` that calls an async service method (itself or through the
    /// `fn`s it calls), called in a binding: the call there is fetched
    /// once in place and never answers the binding (only a binding's own
    /// call is the scope's load). Warned at the binding's call.
    fn fetching_fn_calls(&mut self) {
        if self.fetching_fns.is_empty() || self.binding_fn_calls.is_empty() {
            return;
        }
        let mut fetching = self.fetching_fns.clone();
        loop {
            let before = fetching.len();
            for (caller, callee) in &self.fn_calls {
                if fetching.contains(callee) {
                    fetching.insert(*caller);
                }
            }
            if fetching.len() == before {
                break;
            }
        }
        let calls = std::mem::take(&mut self.binding_fn_calls);
        let saved = self.module;
        for (d, module, span) in calls {
            if !fetching.contains(&d) {
                continue;
            }
            self.module = module;
            let name = self.defs[d.0 as usize].name.clone();
            self.warning(
                "check::async_in_binding_fn",
                format!("`{name}` calls an async service method, which never answers a binding"),
                span,
                "its answer never reaches this binding",
            )
            .help = Some(format!(
                "call the service method in the binding itself (`let r = apps.search(q)`, read `r ?? fallback`), or call `{name}` from a handler with `await`"
            ));
        }
        self.module = saved;
    }

    /// (M6) `screen` in a component is the screen of the bar it is
    /// mounted in (spec.md 5.2): a hidden parameter, which a component
    /// takes when it reads `screen` or calls one that takes it, and its
    /// callers pass from the `screen` in scope at the call. A call with
    /// no `screen` there (outside any bar) is a load error.
    fn component_screens(&mut self, files: &mut [hir::FileHir]) {
        if self.comp_screen.is_empty() {
            return;
        }
        let mut need = self.screen_read.clone();
        loop {
            let before = need.len();
            for c in &self.screen_calls {
                if need.contains(&c.callee)
                    && let Some(d) = c.at.and_then(|l| self.screen_owner.get(&l))
                {
                    need.insert(*d);
                }
            }
            if need.len() == before {
                break;
            }
        }
        if need.is_empty() {
            return;
        }
        let calls = std::mem::take(&mut self.screen_calls);
        let saved = self.module;
        for c in calls {
            if !need.contains(&c.callee) {
                continue;
            }
            match c.at {
                Some(l) => {
                    self.call_screens.insert(c.node, l);
                }
                None => {
                    self.module = c.module;
                    let name = self.defs[c.callee.0 as usize].name.clone();
                    self.error(
                        "check::no_screen",
                        format!("`{name}` reads `screen`, and there is no `screen` here"),
                        c.span,
                        "no `screen` here",
                    )
                    .help = Some(format!(
                        "`screen` is the monitor of the surface a component is in: use `{name}` in a \
                         `bar`, a `panel` or `osd` with `screens: all` (or monitor names), or the \
                         `lock`, or give it a `screen: Screen` parameter and pass one"
                    ));
                }
            }
        }
        self.module = saved;
        for f in files.iter_mut() {
            for item in &mut f.items {
                if let hir::Item::Component(c) = item
                    && need.contains(&c.def)
                {
                    c.screen = self.comp_screen.get(&c.def).copied();
                }
            }
        }
    }

    fn finish(mut self) -> Checked {
        let files = std::mem::take(&mut self.out_files);
        self.diags.extend(lock::check(self.modules));
        // A lock with no way out is judged only on a program that checked
        // clean: a misspelt `auth.submit` already has its own error.
        let clean = !self.diags.iter().any(Diagnostic::is_error);
        self.diags.extend(lock::way_out(&files, clean));
        // (oi-lock) Where a password flows, on a program that checked
        // clean: an error's `Ty::Error` would hide what a value is.
        if clean {
            self.diags
                .extend(secrets::flow(&files, &self.defs, &self.locals, &self.types));
        }
        // (M5) `file`s' `text:` holes read tokens the config has.
        let all = self.tokens.all_types(self.schema);
        self.diags
            .extend(files::text_tokens(&self.file_texts, &all));
        // Stable order: by file, then position.
        self.diags.sort_by_key(|d| {
            (
                d.file(),
                d.primary_span().map_or(0, |s| s.start),
                d.primary_span().map_or(0, |s| s.end),
            )
        });
        self.diags.dedup();
        let tokens = all;
        let unqualifiable = self.unqualifiable();
        Checked {
            program: Program {
                files,
                defs: self.defs,
                locals: self.locals,
                types: self.types,
                tokens,
                refs: self.refs,
                file_texts: self.file_texts,
                file_templates: self.file_templates,
                call_screens: self.call_screens,
                unqualifiable,
            },
            diagnostics: self.diags,
            passes: 1,
        }
    }

    // -----------------------------------------------------------------------
    // Small helpers

    pub fn file(&self) -> FileId {
        self.modules[self.module].file
    }

    /// (dictionary) The text `span` covers in the file being checked.
    pub fn text_of(&self, span: Span) -> Option<&'a str> {
        self.modules[self.module]
            .text
            .get(span.start as usize..span.end as usize)
    }

    pub fn show(&self, t: &Ty) -> String {
        self.types.show(t).to_string()
    }

    /// An error with its primary label in the current file.
    pub fn error(
        &mut self,
        code: &'static str,
        message: impl Into<String>,
        span: Span,
        label: impl Into<String>,
    ) -> &mut Diagnostic {
        let file = self.file();
        self.diags
            .push(Diagnostic::error(code, message).with_label_in(file, span, label));
        self.diags.last_mut().expect("just pushed")
    }

    pub fn warning(
        &mut self,
        code: &'static str,
        message: impl Into<String>,
        span: Span,
        label: impl Into<String>,
    ) -> &mut Diagnostic {
        let file = self.file();
        self.diags
            .push(Diagnostic::warning(code, message).with_label_in(file, span, label));
        self.diags.last_mut().expect("just pushed")
    }

    pub fn add_ref(&mut self, span: Span, target: Target) {
        let file = self.file();
        self.refs.push(Reference { file, span, target });
    }

    pub fn add_def(&mut self, def: Def, lazy: LazyState<'a>) -> DefId {
        self.defs.push(def);
        self.lazy.push(lazy);
        DefId(self.defs.len() as u32 - 1)
    }

    pub fn add_local(&mut self, name: &str, ty: Ty, span: Span, kind: LocalKind) -> LocalId {
        self.locals.push(Local {
            name: name.to_string(),
            ty,
            file: self.file(),
            span,
            kind,
        });
        LocalId(self.locals.len() as u32 - 1)
    }

    pub fn new_node(&mut self) -> NodeIdx {
        self.next_node += 1;
        NodeIdx(self.next_node - 1)
    }

    pub fn push_scope(&mut self) {
        self.scopes.push(Vec::new());
    }

    pub fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    pub fn bind(&mut self, name: &str, b: Binding) {
        if let Some(s) = self.scopes.last_mut() {
            s.push((name.to_string(), b));
        }
    }

    pub fn bind_local(&mut self, name: &str, ty: Ty, span: Span, kind: LocalKind) -> LocalId {
        let id = self.add_local(name, ty, span, kind);
        self.bind(name, Binding::Local(id));
        id
    }

    pub fn lookup_scope(&self, name: &str) -> Option<Binding> {
        self.scopes
            .iter()
            .rev()
            .flat_map(|s| s.iter().rev())
            .find(|(n, _)| n == name)
            .map(|(_, b)| *b)
    }

    /// Runs `f` with the context of another place (a lazily checked
    /// declaration), restoring the current one afterwards.
    pub fn with_place<T>(
        &mut self,
        module: usize,
        scope_depth: usize,
        node_depth: usize,
        ctx: Ctx,
        f: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let same = module == self.module;
        let saved_module = std::mem::replace(&mut self.module, module);
        let saved_scopes = std::mem::take(&mut self.scopes);
        let saved_nodes = std::mem::take(&mut self.nodes);
        if same {
            self.scopes = saved_scopes[..scope_depth.min(saved_scopes.len())].to_vec();
            self.nodes = saved_nodes[..node_depth.min(saved_nodes.len())].to_vec();
        }
        let saved_ctx = std::mem::replace(&mut self.ctx, ctx);
        let saved_pages = std::mem::take(&mut self.pages_current);
        let out = f(self);
        self.module = saved_module;
        self.scopes = saved_scopes;
        self.nodes = saved_nodes;
        self.ctx = saved_ctx;
        self.pages_current = saved_pages;
        out
    }

    /// The type of a definition, checking it first if it is still pending.
    /// `span` is where it is read (for a cycle report).
    pub fn def_ty(&mut self, id: DefId, span: Span) -> Ty {
        match &self.lazy[id.0 as usize] {
            LazyState::Ready | LazyState::Done => self.defs[id.0 as usize].ty.clone(),
            LazyState::Checking => {
                self.report_cycle(id, span);
                Ty::Error
            }
            LazyState::Pending(_) => {
                self.force(id);
                self.defs[id.0 as usize].ty.clone()
            }
        }
    }

    /// Checks a pending declaration now.
    ///
    /// A chain of declarations (`let a0 = a1 + 1`, `let a1 = a2 + 1`, …)
    /// is checked as nested first uses, one set of expression frames per
    /// link, so the stack grows onto the heap here: a long chain must not
    /// overflow a worker thread's stack (the LSP's, the reload compile's).
    pub fn force(&mut self, id: DefId) {
        grow(|| self.force_now(id));
    }

    fn force_now(&mut self, id: DefId) {
        // Only a pending one: a declaration read before its own line is
        // `Done` when its line asks again, and has to stay so.
        if !matches!(self.lazy[id.0 as usize], LazyState::Pending(_)) {
            return;
        }
        let LazyState::Pending(p) =
            std::mem::replace(&mut self.lazy[id.0 as usize], LazyState::Checking)
        else {
            return;
        };
        let mark = (self.diags.len(), self.refs.len());
        self.stack.push(id);
        let done = self.with_place(p.module, p.scope_depth, p.node_depth, p.ctx, |c| {
            match p.what {
                LazyAst::Let(l, reset) => DoneHir::Let(c.let_decl(id, l, reset)),
                LazyAst::State(s, reset) => DoneHir::State(c.state_decl(id, s, reset)),
                LazyAst::Fn(f) => DoneHir::Fn(c.fn_decl(id, f)),
            }
        });
        self.stack.pop();
        self.done.insert(id, done);
        self.lazy[id.0 as usize] = LazyState::Done;
        self.keep_from(mark);
    }

    /// A declaration checked lazily while an overload attempt is in
    /// progress is checked once: its diagnostics and references since
    /// `mark` are set aside, so the attempt failing does not drop them.
    pub(crate) fn keep_from(&mut self, mark: (usize, usize)) {
        if self.speculating > 0 {
            let d = self.diags.split_off(mark.0.min(self.diags.len()));
            self.kept.extend(d);
            let r = self.refs.split_off(mark.1.min(self.refs.len()));
            self.kept_refs.extend(r);
        }
    }

    /// Puts the set-aside diagnostics and references back once no
    /// overload attempt is in progress.
    pub(crate) fn release_kept(&mut self) {
        if self.speculating == 0 {
            self.diags.append(&mut self.kept);
            self.refs.append(&mut self.kept_refs);
        }
    }

    /// Takes the HIR of a declaration, checking it if nobody has yet.
    pub fn take_done(&mut self, id: DefId) -> Option<DoneHir> {
        self.force(id);
        self.done.remove(&id)
    }

    fn report_cycle(&mut self, id: DefId, span: Span) {
        let Some(pos) = self.stack.iter().position(|d| *d == id) else {
            return;
        };
        let path: Vec<String> = self.stack[pos..]
            .iter()
            .chain(std::iter::once(&id))
            .map(|d| format!("`{}`", self.defs[d.0 as usize].name))
            .collect();
        let def = &self.defs[id.0 as usize];
        let (def_file, def_span, name) = (def.file, def.span, def.name.clone());
        let what = match def.kind {
            DefKind::Fn => "function",
            DefKind::State | DefKind::Settings => "state",
            _ => "let",
        };
        let help = if def.kind == DefKind::Fn {
            "give the function a return type (`-> T`) or break the recursion".to_string()
        } else {
            "a value cannot depend on itself; break the loop with a `state`".to_string()
        };
        self.error(
            "check::cycle",
            format!("static cycle: {}", path.join(" → ")),
            span,
            format!("this reads `{name}` while computing it"),
        )
        .add_secondary(def_file, def_span, format!("the {what} `{name}`"))
        .help = Some(help);
    }

    /// Names for did-you-mean at a value position, borrowed (an unknown
    /// name must not copy every name in scope). File stems only when the
    /// name is read as `name.field` (`thme.look`).
    pub fn value_candidates(&self, field_base: bool) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for s in &self.scopes {
            out.extend(s.iter().map(|(n, _)| n.as_str()));
        }
        if !self.nodes.is_empty() {
            out.extend(NODE_BOOLS.iter().copied());
            out.push("self");
        }
        out.extend(self.file_scopes[self.module].keys().map(String::as_str));
        for (n, d) in &self.globals {
            if matches!(
                self.defs[d.0 as usize].kind,
                DefKind::Fn | DefKind::Tokens | DefKind::Service(_) | DefKind::Enum(_)
            ) {
                out.push(n);
            }
        }
        out.extend(self.schema.services.keys().map(String::as_str));
        out.extend(self.schema.values.keys().map(String::as_str));
        if field_base {
            out.extend(self.file_index.keys().map(String::as_str));
        }
        out
    }

    /// The expected type for the value of an untyped `state`/`let`: `int`
    /// for a whole-number literal (see [`check`]), unless an earlier pass
    /// pinned it to `float`.
    pub fn whole_hint(&mut self, id: DefId, value: &ast::Expr) -> Option<Ty> {
        let def = &self.defs[id.0 as usize];
        let shape = whole_shape(value)?;
        if self.float_pins.contains(&(def.file, def.span)) {
            return None;
        }
        self.whole.insert(id, shape.clone());
        Some(shape)
    }

    /// The whole-number declaration `target` writes, with the type of
    /// the part it writes: `i` (`int`), `xs` (`[int]`), `xs[0]` (`int`).
    fn whole_target(&self, target: &hir::Expr) -> Option<(DefId, Ty)> {
        match &target.kind {
            hir::ExprKind::Def(d) => Some((*d, self.whole.get(d)?.clone())),
            hir::ExprKind::Index { base, .. } => match self.whole_target(base)? {
                (d, Ty::List(item, _)) => Some((d, *item)),
                _ => None,
            },
            _ => None,
        }
    }

    /// The type `value` has before a target's type shaped it: a list
    /// literal checked against `[int]` has that type even with a fraction
    /// among its items (each such item is reported), so its items are
    /// joined again here (`[0.5]` is a `[float]`), for [`Checker::widen`].
    pub fn written_ty(&self, value: &hir::Expr) -> Ty {
        let hir::ExprKind::List(items) = &value.kind else {
            return value.ty.clone();
        };
        let mut joined: Option<Ty> = None;
        for i in items {
            let t = self.written_ty(i);
            joined = match joined {
                None => Some(t),
                Some(prev) => match self.types.join(&prev, &t) {
                    Some(j) => Some(j),
                    None => return value.ty.clone(),
                },
            };
        }
        joined.map_or_else(|| value.ty.clone(), Ty::list)
    }

    /// Writes a value of type `from` into `target`: if `target` is a
    /// whole-number declaration (or an item of one) and `from` is
    /// fractional, records it for the next pass and returns true (the
    /// write is not an error).
    pub fn widen(&mut self, target: &hir::Expr, from: &Ty) -> bool {
        let Some((d, shape)) = self.whole_target(target) else {
            return false;
        };
        if self.types.assignable(from, &shape) || !self.types.assignable(from, &fractional(&shape))
        {
            return false;
        }
        let def = &self.defs[d.0 as usize];
        self.widened.insert((def.file, def.span));
        true
    }

    /// The declarations `e`'s value comes from, for [`Checker::record_flow`]:
    /// through arithmetic, `?:` and `??` (which keep a `float` a `float`),
    /// and through untyped `let`s, handler locals and fn values, whose own
    /// sources were recorded when they were checked.
    pub fn flow_sources(&self, e: &hir::Expr, out: &mut Vec<DefId>) {
        match &e.kind {
            hir::ExprKind::Def(d) => {
                out.push(*d);
                out.extend(self.value_sources.get(d).into_iter().flatten());
            }
            hir::ExprKind::Local(l) => {
                out.extend(self.local_sources.get(l).into_iter().flatten());
            }
            hir::ExprKind::Call {
                callee: hir::Callee::Fn(d),
                ..
            } => out.extend(self.value_sources.get(d).into_iter().flatten()),
            hir::ExprKind::Unary {
                op: hir::UnaryOp::Neg,
                expr,
            } => self.flow_sources(expr, out),
            hir::ExprKind::Binary {
                op:
                    hir::BinaryOp::Add
                    | hir::BinaryOp::Sub
                    | hir::BinaryOp::Mul
                    | hir::BinaryOp::Div
                    | hir::BinaryOp::Rem
                    | hir::BinaryOp::Coalesce,
                lhs,
                rhs,
            } => {
                self.flow_sources(lhs, out);
                self.flow_sources(rhs, out);
            }
            hir::ExprKind::Ternary { then, else_, .. } => {
                self.flow_sources(then, out);
                self.flow_sources(else_, out);
            }
            // `[a][0]`: an item of a list literal is one of its items.
            hir::ExprKind::Index { base, .. } => self.flow_sources(base, out),
            hir::ExprKind::List(items) => {
                for i in items {
                    self.flow_sources(i, out);
                }
            }
            hir::ExprKind::Match { arms, .. } => {
                for (_, a) in arms {
                    self.flow_sources(a, out);
                }
            }
            _ if self.deep_flows => self.deep_sources(e, out),
            _ => {}
        }
    }

    /// The declarations whose value `e` may hand on, wherever it reads
    /// them: the over-approximate hand-offs of a late pass (see [`check`]).
    /// It stops where no fraction can pass: at values that hold no number
    /// (comparisons, `&&`, text), at members with a fixed type (`.len`,
    /// `.round()`, `.count(…)`), and at operands that only select (an
    /// index, a match scrutinee, a `?:` condition).
    fn deep_sources(&self, e: &hir::Expr, out: &mut Vec<DefId>) {
        use hir::ExprKind as K;
        if !holds_number(&e.ty) {
            return;
        }
        match &e.kind {
            K::Def(_) | K::Local(_) => self.flow_sources(e, out),
            K::Field { base, name, .. } => {
                if self.member_carries(&base.ty, name, None) {
                    self.deep_sources(base, out);
                }
            }
            K::Call { callee, args } => {
                match callee {
                    hir::Callee::Fn(d) => {
                        out.extend(self.value_sources.get(d).into_iter().flatten());
                    }
                    hir::Callee::Method {
                        receiver,
                        name,
                        overload,
                    } => {
                        if !self.member_carries(&receiver.ty, name, Some(*overload)) {
                            return;
                        }
                        self.deep_sources(receiver, out);
                    }
                    hir::Callee::Value(f) => self.deep_sources(f, out),
                    _ => {}
                }
                for a in args {
                    self.deep_sources(&a.value, out);
                }
            }
            K::Index { base, .. } => self.deep_sources(base, out),
            K::Unary { expr, .. } => self.deep_sources(expr, out),
            K::Binary {
                op:
                    hir::BinaryOp::Add
                    | hir::BinaryOp::Sub
                    | hir::BinaryOp::Mul
                    | hir::BinaryOp::Div
                    | hir::BinaryOp::Rem
                    | hir::BinaryOp::Coalesce,
                lhs,
                rhs,
            } => {
                self.deep_sources(lhs, out);
                self.deep_sources(rhs, out);
            }
            K::Ternary { then, else_, .. } => {
                self.deep_sources(then, out);
                self.deep_sources(else_, out);
            }
            K::Match { arms, .. } => {
                for (_, a) in arms {
                    self.deep_sources(a, out);
                }
            }
            K::List(items) | K::Commas(items) | K::Spaced(items) => {
                for i in items {
                    self.deep_sources(i, out);
                }
            }
            K::Dict(entries) => {
                for (_, v) in entries {
                    self.deep_sources(v, out);
                }
            }
            K::Lambda {
                body: hir::LambdaBody::Expr(b),
                ..
            } => self.deep_sources(b, out),
            _ => {}
        }
    }

    /// `Match<T>`, the record `xs.fuzzy` gives for items of type `elem`: the
    /// schema's `Match` with `item: T` under its own name, one per `T`, so
    /// `m.item.name` is checked and all that takes a record (fields, reloads,
    /// `for` keys) needs nothing new. A keyed item keys it by `item.<key>`,
    /// as `Hit` is by `app.id`.
    pub(crate) fn match_of(&mut self, elem: &Ty) -> Ty {
        if elem.is_error() {
            return Ty::Error;
        }
        // By its item, not its name: a type's shown name changes once
        // another file declares the same one.
        let made = self.types.records.iter().rposition(|r| {
            r.name.starts_with("Match<") && r.field("item").is_some_and(|item| item.ty == *elem)
        });
        if let Some(i) = made {
            return Ty::Record(crate::ty::RecordId(i as u32));
        }
        let name = format!("Match<{}>", self.show(elem));
        let Some(template) = self.types.find_schema_record("Match") else {
            return Ty::Error;
        };
        let mut def = self.types.record(template).clone();
        def.name = name;
        if let Some(item) = def.fields.iter_mut().find(|f| f.name == "item") {
            item.ty = elem.clone();
        }
        def.key = match elem.non_null() {
            Ty::Record(r) => self.types.record(*r).key.as_ref().map(|path| {
                std::iter::once("item".to_string())
                    .chain(path.iter().cloned())
                    .collect()
            }),
            _ => None,
        };
        Ty::Record(self.types.add_record(def))
    }

    /// `Entry<K, V>`, an entry of a `[K: V]` (what `m.entries` holds and
    /// `m.filter` takes): the schema's `Entry` with `key: K` and `value:
    /// V` under its own name, one per (K, V), keyed by `key`, made as
    /// [`Checker::match_of`] makes `Match<T>`.
    pub(crate) fn entry_of(&mut self, key: &Ty, value: &Ty) -> Ty {
        if key.is_error() && value.is_error() {
            return Ty::Error;
        }
        if let Some(r) = crate::schema::find_entry(&self.types, key, value) {
            return Ty::Record(r);
        }
        let name = format!("Entry<{}, {}>", self.show(key), self.show(value));
        let Some(template) = self.types.find_schema_record("Entry") else {
            return Ty::Error;
        };
        let mut def = self.types.record(template).clone();
        def.name = name;
        for f in &mut def.fields {
            match f.name.as_str() {
                "key" => f.ty = key.clone(),
                "value" => f.ty = value.clone(),
                _ => {}
            }
        }
        Ty::Record(self.types.add_record(def))
    }

    /// `[K: V]` as written: reports a key type no dictionary takes
    /// (`check::dict_key`) and an optional value (`check::dict_value`).
    /// What is reported stays a dictionary of what was meant, so its uses
    /// check without more errors.
    pub(crate) fn dict_type(&mut self, key: Ty, key_span: Span, value: Ty, value_span: Span) -> Ty {
        let key = if self.dict_key_ok(&key, key_span) {
            key
        } else {
            Ty::Error
        };
        let value = if let Ty::Optional(inner) = &value {
            let shown = self.show(&value);
            let plain = self.show(inner);
            self.error(
                "check::dict_value",
                format!("a dictionary's value cannot be `{shown}`"),
                value_span,
                "may be null",
            )
            .help = Some(format!(
                "a missing key already reads null; drop the `?`: `{plain}`"
            ));
            (**inner).clone()
        } else if value == Ty::Null {
            self.error(
                "check::dict_value",
                "a dictionary's value cannot be `null`",
                value_span,
                "only null",
            )
            .help = Some("a missing key already reads null; give the values a type".into());
            Ty::Error
        } else {
            value
        };
        Ty::dict(key, value)
    }

    /// Whether `key` may key a dictionary; reports `check::dict_key` at
    /// `span` when not.
    pub(crate) fn dict_key_ok(&mut self, key: &Ty, span: Span) -> bool {
        if self.types.is_dict_key(key) {
            return true;
        }
        let shown = self.show(key);
        let help = match key {
            Ty::Optional(inner) => {
                format!("a key is never null; drop the `?`: `{}`", self.show(inner))
            }
            Ty::Prim(p) if p.is_scalar() => format!(
                "keys are compared exactly, and a `{shown}` may be a fraction: key by a whole \
                 number (`x.round()` is an `int`) or by `text`"
            ),
            Ty::Prim(p) if p.is_numeric() => format!(
                "keys are compared exactly, and a `{shown}` carries a unit (`2px` and `2ch` \
                 would be two keys): key by a whole number (`x.round()` is an `int`) or by `text`"
            ),
            Ty::Record(r) => {
                let rec = self.types.record(*r);
                match rec
                    .key
                    .as_ref()
                    .and_then(|path| self.types.field_path(*r, path).map(|t| (path.join("."), t)))
                {
                    Some((path, t)) if self.types.is_dict_key(&t) => format!(
                        "key by its `{path}`, a `{}`: `[{}: …]`",
                        self.show(&t),
                        self.show(&t)
                    ),
                    _ => "keys are `int`, `text`, `path`, `bool` or an enum: key by one of its \
                          fields"
                        .into(),
                }
            }
            _ => "keys are `int`, `text`, `path`, `bool` or an enum".into(),
        };
        self.error(
            "check::dict_key",
            format!("a dictionary cannot be keyed by `{shown}`"),
            span,
            "not a key type",
        )
        .help = Some(help);
        false
    }

    /// True if member `name` of a `recv` hands on the receiver's items
    /// (`.first`, `.filter(…)`, `.map(…)`), false if its type is fixed
    /// (`.len`, `.count(…)`, `.round()`, a record's declared field).
    fn member_carries(&self, recv: &Ty, name: &str, overload: Option<usize>) -> bool {
        const MARK: &str = "\u{0}item";
        let generic = match recv {
            Ty::Optional(inner) => return self.member_carries(inner, name, overload),
            Ty::List(_, keyed) => Ty::List(Box::new(Ty::opaque(MARK)), *keyed),
            Ty::Async(inner) => match &**inner {
                Ty::List(_, keyed) => {
                    Ty::Async(Box::new(Ty::List(Box::new(Ty::opaque(MARK)), *keyed)))
                }
                _ => Ty::Async(Box::new(Ty::opaque(MARK))),
            },
            Ty::Error => return true,
            _ => return false,
        };
        let members = crate::schema::members_of(&generic, self.schema, &self.types);
        let Some(m) = members.iter().find(|m| m.name == name) else {
            return true;
        };
        let ty = match overload {
            Some(i) => m.sigs.get(i).map_or(Ty::Error, |s| s.ret.clone()),
            None => m.ty.clone(),
        };
        ty == Ty::Error || mentions_opaque(&ty, MARK)
    }

    /// The whole-number declarations `e` reads, deduplicated (what
    /// [`Checker::value_sources`] and [`Checker::local_sources`] keep).
    pub fn whole_sources(&self, e: &hir::Expr) -> Vec<DefId> {
        let mut found = Vec::new();
        self.flow_sources(e, &mut found);
        // Pinned declarations are sources too: `xs = [a]` with `a` pinned
        // to `float` hands the fraction on through the flow, where the
        // list item's `int` would only be an error.
        found.retain(|d| {
            let def = &self.defs[d.0 as usize];
            self.whole.contains_key(d) || self.float_pins.contains(&(def.file, def.span))
        });
        found.sort_unstable_by_key(|d| d.0);
        found.dedup_by_key(|d| d.0);
        found
    }

    /// Records the sources of an untyped declaration's value (see
    /// [`Checker::value_sources`]).
    pub fn record_value_sources(&mut self, id: DefId, value: &hir::Expr) {
        let found = self.whole_sources(value);
        if !found.is_empty() {
            self.value_sources.insert(id, found);
        }
    }

    /// Records that `value` is written into `target`: if both sides are
    /// whole-number declarations, a fraction in the source makes the
    /// target fractional too (see [`check`]).
    pub fn record_flow(&mut self, target: &hir::Expr, value: &hir::Expr) {
        let Some((t, _)) = self.whole_target(target) else {
            return;
        };
        let td = &self.defs[t.0 as usize];
        let tk = (td.file, td.span);
        for s in self.whole_sources(value) {
            if s != t {
                let sd = &self.defs[s.0 as usize];
                self.flows.push((tk, (sd.file, sd.span)));
            }
        }
    }

    /// Whether a bare `name` resolves to anything at a value position
    /// (ignoring enum variants, which need an expected type).
    pub fn names_something(&self, name: &str) -> bool {
        self.names_other_than_a_file(name) || self.file_index.contains_key(name)
    }

    /// [`Checker::names_something`] but a file of the config.
    pub fn names_other_than_a_file(&self, name: &str) -> bool {
        self.lookup_scope(name).is_some()
            || NODE_BOOLS.contains(&name)
            || name == "self"
            || self.file_scopes[self.module].contains_key(name)
            || self.globals.contains_key(name)
            || self.schema.services.contains_key(name)
            || self.schema.values.contains_key(name)
    }

    /// Whether an unknown name in the current file may still compute a
    /// suggestion: each costs a pass over every name in scope, so a file
    /// full of broken names (a large paste) stops suggesting after
    /// [`SUGGESTIONS_PER_FILE`].
    pub fn may_suggest(&mut self) -> bool {
        let left = &mut self.suggestions_left[self.module];
        if *left == 0 {
            return false;
        }
        *left -= 1;
        true
    }

    /// `file.name` for an unknown bare name another file exports
    /// (`dnd` → `toasts.dnd`), exact matches first.
    pub fn export_suggestion(&self, word: &str) -> Option<String> {
        let mut exports: Vec<(&str, &str)> = Vec::new();
        for (m, scope) in self.file_scopes.iter().enumerate() {
            if m == self.module {
                continue;
            }
            for (n, d) in scope {
                if self.defs[d.0 as usize].exported {
                    exports.push((self.modules[m].name, n.as_str()));
                }
            }
        }
        exports.sort_unstable();
        let (file, name) = match exports.iter().find(|(_, n)| *n == word) {
            Some(&hit) => hit,
            None => {
                let name = suggest(word, exports.iter().map(|(_, n)| *n))?;
                *exports.iter().find(|(_, n)| *n == name)?
            }
        };
        Some(format!("{file}.{name}"))
    }

    /// The fixes for an unknown parameter `name` at `span` of a call taking
    /// `params`, `given` the parameters the call already sets: "did you
    /// mean `x`?" for the closest parameter left (then the closest of all),
    /// or for the only one left (design.md "What you see" #2: `expanded`
    /// left at a call after the parameter became `open`). Otherwise the
    /// help lists the parameters and each one left is a choice.
    pub fn unknown_param_fixes(
        d: &mut Diagnostic,
        span: Span,
        name: &str,
        params: &[String],
        given: &[String],
    ) {
        let open: Vec<String> = params
            .iter()
            .filter(|p| !given.contains(p))
            .cloned()
            .collect();
        let near = Self::closest(name, &open).or_else(|| Self::closest(name, params));
        if let Some(s) = near {
            d.suggest(span, s);
            return;
        }
        if let [only] = open.as_slice() {
            d.suggest(span, only.clone());
            return;
        }
        if !params.is_empty() {
            let quoted: Vec<String> = params.iter().map(|n| format!("`{n}`")).collect();
            d.help = Some(match quoted.as_slice() {
                [init @ .., last] if !init.is_empty() => {
                    format!("it takes {} and {last}", init.join(", "))
                }
                _ => format!("it takes {}", quoted.join(", ")),
            });
        }
        for p in open {
            d.add_suggestion(span, p);
        }
    }

    /// The closest of `candidates` to `word`, for
    /// [`Diagnostic::suggest_opt`] ("did you mean `x`?" with `x` as the
    /// quick fix).
    pub fn closest(word: &str, candidates: &[String]) -> Option<String> {
        suggest(word, candidates.iter().map(String::as_str)).map(str::to_string)
    }

    // -----------------------------------------------------------------------
    // Types written in source

    /// Resolves a written type.
    pub fn resolve_type(&mut self, t: &ast::Type) -> Ty {
        match &t.kind {
            ast::TypeKind::Error => Ty::Error,
            ast::TypeKind::List(inner) => {
                let elem = self.resolve_type(inner);
                Schema::list_of(&self.types, elem)
            }
            ast::TypeKind::Optional(inner) => self.resolve_type(inner).optional(),
            ast::TypeKind::Dict(k, v) => {
                let key = self.resolve_type(k);
                let value = self.resolve_type(v);
                self.dict_type(key, k.span, value, v.span)
            }
            ast::TypeKind::Named { path, args } => {
                let name: Vec<&str> = path.iter().map(|i| i.name.as_str()).collect();
                let span = t.span;
                if name == ["Async"] {
                    return match args.as_slice() {
                        [a] => Ty::Async(Box::new(self.resolve_type(a))),
                        _ => {
                            self.error(
                                "check::unknown_type",
                                "`Async` takes one type: `Async<T>`",
                                span,
                                "expected one type argument",
                            );
                            Ty::Error
                        }
                    };
                }
                // `Match<T>`, what `xs.fuzzy` gives; a config's own `type
                // Match` hides it, as it hides any schema type.
                if name == ["Match"] && !self.types.user_named("Match") {
                    return match args.as_slice() {
                        [a] => {
                            let elem = self.resolve_type(a);
                            self.match_of(&elem)
                        }
                        _ => {
                            self.error(
                                "check::unknown_type",
                                "`Match` takes one type: `Match<T>`",
                                span,
                                "expected one type argument",
                            );
                            Ty::Error
                        }
                    };
                }
                // `Entry<K, V>`, an entry of a `[K: V]`, as `Match<T>`.
                if name == ["Entry"] && !self.types.user_named("Entry") {
                    return match args.as_slice() {
                        [k, v] => {
                            let key = self.resolve_type(k);
                            let value = self.resolve_type(v);
                            match self.dict_type(key, k.span, value, v.span) {
                                Ty::Dict(key, value) => self.entry_of(&key, &value),
                                _ => Ty::Error,
                            }
                        }
                        _ => {
                            self.error(
                                "check::unknown_type",
                                "`Entry` takes two types: `Entry<K, V>`",
                                span,
                                "expected two type arguments",
                            );
                            Ty::Error
                        }
                    };
                }
                if !args.is_empty() {
                    self.error(
                        "check::unknown_type",
                        format!("`{}` takes no type arguments", name.join(".")),
                        span,
                        "remove the `<…>`",
                    );
                }
                if let [one] = name.as_slice() {
                    // The language's own types first: a `type color` is a
                    // redeclaration, reported where it is declared.
                    let own = match *one {
                        "any" => Some(Ty::Any),
                        "unit" => Some(Ty::Unit),
                        n => crate::ty::Prim::from_name(n).map(Ty::Prim),
                    };
                    if let Some(t) = own {
                        return t;
                    }
                    let user = match self.global(one, path[0].span, names::Want::Type) {
                        names::Global::Ambiguous(_) => return Ty::Error,
                        g => g.one(),
                    };
                    if let Some(id) = user {
                        match self.defs[id.0 as usize].kind {
                            DefKind::Enum(e) => {
                                self.add_ref(path[0].span, Target::Def(id));
                                return Ty::Enum(e);
                            }
                            DefKind::Type(r) => {
                                self.add_ref(path[0].span, Target::Def(id));
                                return Ty::Record(r);
                            }
                            _ => {}
                        }
                    }
                    if let Some(ty) = self.schema.named_type(one) {
                        return ty;
                    }
                }
                // (M6) `tray.Item`: the type or enum file `tray` declares
                // (spec.md 4.2).
                if let [f, n] = path.as_slice()
                    && let Some(m) = self.file_for_name(&f.name)
                    && self.module_globals[m].contains_key(&n.name)
                {
                    match self.qualified(f, n) {
                        names::Qualified::Found(id) => match self.defs[id.0 as usize].kind {
                            DefKind::Enum(e) => return Ty::Enum(e),
                            DefKind::Type(r) => return Ty::Record(r),
                            _ => {
                                self.error(
                                    "check::unknown_type",
                                    format!("`{}.{}` is not a type", f.name, n.name),
                                    span,
                                    "not a type",
                                );
                                return Ty::Error;
                            }
                        },
                        _ => return Ty::Error,
                    }
                }
                let mut candidates: Vec<String> = [
                    "int", "float", "bool", "text", "color", "paint", "path", "length", "percent",
                    "angle", "duration", "font", "shadow", "Async",
                ]
                .iter()
                .map(|s| s.to_string())
                .collect();
                candidates.extend(self.types.records.iter().map(|r| r.name.clone()));
                candidates.extend(self.types.enums.iter().map(|e| e.name.clone()));
                candidates.extend(self.schema.aliases.keys().cloned());
                candidates.extend(self.schema.opaques.keys().cloned());
                let written = name.join(".");
                let fix = Self::closest(&written, &candidates);
                let at = match (path.first(), path.last()) {
                    (Some(a), Some(b)) => Span::new(a.span.start, b.span.end),
                    _ => span,
                };
                self.error(
                    "check::unknown_type",
                    format!("unknown type `{written}`"),
                    span,
                    "not a type",
                )
                .suggest_opt(at, fix);
                Ty::Error
            }
        }
    }
}

impl<'a> Checker<'a> {
    /// The element schema for kind `name`.
    pub fn element_schema(&self, name: &str) -> Option<&'a ElementSchema> {
        self.schema.element(name)
    }
}

/// True if a value of this type may hold a number a fraction could reach.
fn holds_number(ty: &Ty) -> bool {
    match ty {
        Ty::Error | Ty::Any | Ty::Prim(Prim::Int | Prim::Float) => true,
        Ty::Optional(t) | Ty::List(t, _) | Ty::Async(t) | Ty::Dict(_, t) => holds_number(t),
        Ty::Tuple(ts) | Ty::Union(ts) => ts.iter().any(holds_number),
        Ty::Fn(sig) => holds_number(&sig.ret),
        _ => false,
    }
}

/// True if `ty` mentions the opaque type `name`.
fn mentions_opaque(ty: &Ty, name: &str) -> bool {
    match ty {
        Ty::Opaque(n) => &**n == name,
        Ty::Optional(t) | Ty::List(t, _) | Ty::Async(t) => mentions_opaque(t, name),
        Ty::Dict(k, v) => mentions_opaque(k, name) || mentions_opaque(v, name),
        Ty::Tuple(ts) | Ty::Union(ts) => ts.iter().any(|t| mentions_opaque(t, name)),
        Ty::Fn(sig) => {
            mentions_opaque(&sig.ret, name)
                || sig.params.iter().any(|p| mentions_opaque(&p.ty, name))
        }
        _ => false,
    }
}
