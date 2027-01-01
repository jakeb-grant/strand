//! Mounting: lowered trees become scene nodes, watched prop memos,
//! structural effects, handlers and timers.

// `ValueKey` hashes and compares the value, never the pending future an
// `Async` may hold.
#![allow(clippy::mutable_key_type)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use strand_core::{Error, KeyedSource, Runtime};
use strand_scene::{NodeKind, Prop as SceneProp, PropValue, SceneOp, TokenTable, Transition};

use super::Ctx;
use super::convert;
use super::emit::{Binding, ClaimRec, FragId, Listener, NodeEntry, PropOut};
use crate::hir::{DefId, LocalId, PoseKind, TimerKind};
use crate::lower::{
    ChunkId, Element, ElementKind, Event, For, ForKey, Handler, Node, Program, Prop, StateInit,
    Surface, Timer, TokenDef,
};
use crate::ty::Ty;
use crate::vm::value::{NodeState, Slot, Value, ValueKey};
use crate::vm::{Env, EventCtx, Frame};

mod probe;

/// The element a handler or timer sits on.
#[derive(Clone)]
pub(crate) struct ElemCtx {
    pub scene: strand_scene::NodeId,
    pub state: Rc<NodeState>,
}

/// How far past its threshold a container query that holds must move
/// before it stops holding, logical pixels (design.md: 4 px hysteresis).
pub const QUERY_HYSTERESIS: f64 = 4.0;

/// One source of a prop's value: the base binding or a `when` block.
#[derive(Clone)]
struct Source {
    cond: Option<ChunkId>,
    value: SourceValue,
    /// Its `~` expression, evaluated with the value it goes with: a
    /// transition that depends on state applies to the change that
    /// switched it (spec.md 6.6). `None`: the default.
    transition: Option<ChunkId>,
}

#[derive(Clone)]
enum SourceValue {
    Chunk(ChunkId, Ty),
    Pose(Vec<Prop>),
    Tokens(Vec<TokenDef>),
    /// A `shader` node's `u_*` props, the base ones or a `when` block's:
    /// every source that holds gives its part of the one `Prop::Uniforms`.
    Uniforms(Vec<Prop>),
    /// A `shader` node's checked file (`Prop::Shader`).
    Shader(Arc<strand_scene::shader::ShaderCode>),
    /// (M4) A `canvas`'s `draw:` lambda, run with a `Canvas` of the
    /// node's laid-out size; its recorded ops are `Prop::Draw`.
    Draw(ChunkId, crate::hir::NodeIdx),
    /// (M4) A tree-level `play shake`: the keyframes once, on mount.
    Play(ChunkId),
    /// (shadow-buffer) `Prop::ShadowRoom`: every `shadow:` and `glow:`
    /// value of the node, each evaluated whichever condition holds,
    /// whether its size or place may change, and a panel's or OSD's every
    /// `x:` and `y:` value.
    Room {
        shadows: Vec<(ChunkId, Ty)>,
        glows: Vec<(ChunkId, Ty)>,
        moves: bool,
        xs: Vec<(ChunkId, Ty)>,
        ys: Vec<(ChunkId, Ty)>,
    },
}

/// Which branch of a [`Switch`] to show (`None`: none).
type Pick = Rc<dyn Fn(&Runtime) -> Result<Option<usize>, Error>>;

/// Branches mounted one at a time ([`Ctx::mount_branches`]): an `if`, a
/// `match`, an on-demand element.
struct Switch {
    pick: Pick,
    branches: Vec<Arc<Vec<Node>>>,
    /// Declare the branch's own `let`s and `state`s in its scope and
    /// mount its nodes; else the branch is one on-demand element, mounted
    /// as it is (its `let`s and `state`s belong to the scope around it).
    declare: bool,
    /// Its place in the instance tree.
    tag: String,
    /// What it is, for its errors.
    what: String,
    /// What `pick` reads: chunks in the scope, and nodes directly.
    reads: (Vec<ChunkId>, Vec<strand_core::NodeId>),
    at: (crate::source::FileId, crate::syntax::Span),
    /// A `page`: its `pages` node. When the page is shown its place
    /// among that `pages`' pages ([`PagesOrder`]) is set as the `pages`'
    /// `row_first` (render slides pages by it).
    page: Option<strand_scene::NodeId>,
}

/// (M4) The order of the pages of each `pages`, for directional
/// transitions. A page's place is its switch fragment's place in the
/// fragment tree: source order for pages written out, item order for
/// pages a `for` makes, and the order they mount in across `if`s,
/// `match`es and components from other files. `row_first` on the
/// `pages` moves by one towards the side the new page is on, so render
/// slides forward or back.
#[derive(Default)]
pub(crate) struct PagesOrder {
    next: u64,
    /// Each mounted page's switch fragment, by a token of its own
    /// (fragment ids are reused).
    live: HashMap<u64, FragId>,
    /// Per `pages`: the page shown last (its token, its fragment's place
    /// then) and the `row_first` it set.
    shown: HashMap<strand_scene::NodeId, (u64, Vec<usize>, f32)>,
}

/// Where fragment `frag` is in the fragment tree: its index among its
/// parent's children at each level, from the top. Two places compare in
/// mount order.
fn frag_path(em: &super::emit::Emitter, frag: FragId) -> Vec<usize> {
    let mut out = Vec::new();
    let mut cur = frag;
    while let Some(p) = em.frag(cur).and_then(|f| f.parent) {
        let Some(pf) = em.frag(p) else {
            break;
        };
        out.push(
            pf.children
                .iter()
                .position(|c| *c == cur)
                .unwrap_or(usize::MAX),
        );
        cur = p;
    }
    out.reverse();
    out
}

type ListFn = Box<dyn Fn(&Runtime) -> Result<Vec<(ValueKey, Value)>, Error>>;
type ItemMount = Rc<dyn Fn(&Rc<Ctx>, &Runtime, &Rc<Env>, FragId, &Value)>;
/// A keyed list's diffs since a version (`None` when unchanged).
type ReadDiffs = Rc<
    dyn Fn(
        &Runtime,
        Option<u64>,
    ) -> Result<Option<(u64, Vec<strand_core::VecDiff<ValueKey, Value>>)>, Error>,
>;

/// Applies a keyed list's diffs to what is mounted.
type KeyedApply = dyn Fn(&Runtime, Vec<strand_core::VecDiff<ValueKey, Value>>);

/// What a keyed list does with an item that leaves.
type Leave = dyn Fn(&Runtime, Item);

/// What a keyed list does with an item that arrives at an index.
type Arrive = dyn Fn(&Runtime, usize, ValueKey, Value) -> Item;

/// Mounts a virtualised list's window; the keys it had before a change.
type SyncWindow = dyn Fn(&Runtime, Option<&std::collections::HashSet<ValueKey>>);

/// Moves a virtualised list's window: its first row and how many.
pub(crate) type SetWindow = dyn Fn(&Runtime, usize, usize);

/// (M6) A mounted virtualised list's setter and window, as
/// `Ctx::list_windows` holds them.
pub(crate) type WindowEntry = (Rc<SetWindow>, Rc<ListWindow>);

/// Where a keyed list's items come from.
enum ListSource {
    /// A list expression with each item's key, published as keyed diffs
    /// by `rt.keyed_memo` (it compares whole lists when its inputs
    /// change).
    Memo(ListFn),
    /// A keyed collection (a keyed `state`, a service's keyed field):
    /// its own diffs, item by item.
    Keyed(strand_core::KeyedSignal<ValueKey, Value>),
    /// An incremental view over a keyed collection (`xs.filter(…)`):
    /// its own diffs, item by item.
    Derived(strand_core::KeyedMemo<ValueKey, Value>),
}

/// One mounted item of a keyed list.
struct Item {
    key: ValueKey,
    frag: FragId,
    /// The item's value: set from `VecDiff::Update`, read by its bindings.
    cell: Option<strand_core::Signal<Value>>,
}

fn strip_key(
    d: strand_core::VecDiff<ValueKey, (ValueKey, Value)>,
) -> strand_core::VecDiff<ValueKey, Value> {
    use strand_core::VecDiff as D;
    match d {
        D::Reset { items } => D::Reset {
            items: items.into_iter().map(|(k, (_, v))| (k, v)).collect(),
        },
        D::Insert { index, key, value } => D::Insert {
            index,
            key,
            value: value.1,
        },
        D::Update { index, key, value } => D::Update {
            index,
            key,
            value: value.1,
        },
        D::Remove { index, key } => D::Remove { index, key },
        D::Move { from, to, key } => D::Move { from, to, key },
    }
}

/// A keyed list of instances to mount ([`Ctx::mount_keyed`]).
struct Keyed {
    /// The items with their keys, tracked.
    source: ListSource,
    /// The local each item's value is bound to.
    binding: Option<LocalId>,
    /// Elements each item owns.
    owned: Arc<std::collections::BTreeSet<crate::hir::NodeIdx>>,
    /// Mounts one item's content.
    item: ItemMount,
    /// What it is (`for x in … in bar`), and where, for its errors.
    what: String,
    at: (crate::source::FileId, crate::syntax::Span),
    /// Items that leave are parked, not unmounted (per-monitor bars).
    park: bool,
    /// Its place in the instance tree (`f12`: a `for`, `s3`: a bar).
    tag: String,
    /// What a [`ListSource::Memo`] reads: chunks evaluated in the list's
    /// scope, and nodes it reads directly (declared edges).
    reads: (Vec<ChunkId>, Vec<strand_core::NodeId>),
    /// (M4) The `list` scene node whose direct child the `for` is: only
    /// the rows of its window are mounted ([`Instance::set_list_window`]).
    /// (M6) With the `for`'s body, so a row not mounted can be probed
    /// ([`probe::RowProbe`]).
    ///
    /// [`Instance::set_list_window`]: super::Instance::set_list_window
    window: Option<(strand_scene::NodeId, Arc<Vec<Node>>)>,
}

/// Rows a virtualised list mounts before render has asked for a window
/// (`ToLogic::ListWindow`): about two launcher viewports of rows.
pub const DEFAULT_LIST_WINDOW: usize = 32;

/// The most rows a list window mounts, whatever render asks (a 4096 px
/// surface of 16 px rows with a viewport of overscan on each side).
pub const MAX_LIST_WINDOW: usize = 1024;

/// A virtualised list's rows: every item, and the window of them that
/// is mounted.
pub(crate) struct ListWindow {
    /// The `list` scene node.
    list: strand_scene::NodeId,
    /// Every item, in order.
    all: RefCell<Vec<(ValueKey, Value)>>,
    /// The window render asked for: the global index of its first row,
    /// and how many.
    first: Cell<usize>,
    count: Cell<usize>,
    /// The global index of the first mounted row (the window clamped to
    /// the list): mounted item `i` is `all[shown + i]`.
    shown: Cell<usize>,
    /// (M6) What its rows are made from, for a drop's `at`.
    probe: probe::RowProbe,
}

/// The `for` of a `list` whose only content is that `for` (handlers,
/// `when`s and poses aside), each of whose items makes exactly one row:
/// such a list mounts only its window. Render and the Router count each
/// child of the list as a row at `row_first` + its place, so an item
/// making two nodes, or none, would put every index off.
fn window_for<'a>(prog: &Program, kind: NodeKind, children: &'a [Node]) -> Option<&'a For> {
    if kind != NodeKind::List {
        return None;
    }
    let mut found = None;
    for n in children {
        match n {
            Node::For(f) if found.is_none() => found = Some(f),
            Node::For(_)
            | Node::Element(_)
            | Node::Surface(_)
            | Node::If { .. }
            | Node::Match { .. }
            | Node::Slot => return None,
            _ => {}
        }
    }
    found.filter(|f| one_node(prog, &f.body.nodes, 0))
}

/// True if `nodes` always mount exactly one scene node at their top: one
/// element that is not mounted on demand or a surface of its own, or a
/// component whose body does the same (followed to a few levels); no
/// `if`, `match`, `for` or slot beside it, whose node count can change.
fn one_node(prog: &Program, nodes: &[Node], depth: u32) -> bool {
    let mut n = 0;
    for node in nodes {
        match node {
            Node::Element(e) => {
                let one = match &e.kind {
                    ElementKind::Builtin(NodeKind::Page | NodeKind::Tooltip) => false,
                    ElementKind::Builtin(k) => !k.is_surface(),
                    ElementKind::Component(d) => {
                        depth < 8
                            && prog
                                .components
                                .get(d)
                                .is_some_and(|c| one_node(prog, &c.body.nodes, depth + 1))
                    }
                    ElementKind::Unknown(_) | ElementKind::File(_) => false,
                };
                if !one {
                    return false;
                }
                n += 1;
            }
            Node::For(_) | Node::Surface(_) | Node::If { .. } | Node::Match { .. } | Node::Slot => {
                return false;
            }
            _ => {}
        }
    }
    n == 1
}

/// Applies one keyed diff to a whole list.
fn apply_to(all: &mut Vec<(ValueKey, Value)>, d: strand_core::VecDiff<ValueKey, Value>) {
    use strand_core::VecDiff as D;
    match d {
        D::Reset { items } => *all = items,
        D::Insert { index, key, value } => {
            let at = index.min(all.len());
            all.insert(at, (key, value));
        }
        D::Update { index, value, .. } => {
            if let Some(e) = all.get_mut(index) {
                e.1 = value;
            }
        }
        D::Remove { index, .. } => {
            if index < all.len() {
                all.remove(index);
            }
        }
        D::Move { from, to, .. } => {
            if from < all.len() {
                let x = all.remove(from);
                let to = to.min(all.len());
                all.insert(to, x);
            }
        }
    }
}

/// A shader's `u_…` prop, which is no prop of the node's own.
fn is_uniform(p: &&Prop) -> bool {
    p.prop.is_none() && p.name.starts_with("u_")
}

/// Puts `v` in `all`, which is sorted by name.
fn put<T>(all: &mut Vec<(String, T)>, name: &str, v: T) {
    let at = all.partition_point(|(n, _)| n.as_str() < name);
    all.insert(at, (name.to_string(), v));
}

impl Ctx {
    pub(crate) fn eval(
        self: &Rc<Self>,
        rt: &Runtime,
        chunk: ChunkId,
        env: &Rc<Env>,
    ) -> Result<Value, Error> {
        self.vm.eval(rt, chunk, env)
    }

    pub(crate) fn error(&self, what: impl Into<String>, e: Error) {
        let err = self.unlocated(what.into(), e);
        self.errors.borrow_mut().push(err);
    }

    /// Mount `nodes` into fragment `frag`.
    pub(crate) fn mount_nodes(
        self: &Rc<Self>,
        rt: &Runtime,
        nodes: &Arc<Vec<Node>>,
        env: &Rc<Env>,
        frag: FragId,
        el: Option<&ElemCtx>,
    ) {
        for n in nodes.iter() {
            self.mount_node(rt, n, env, frag, el);
        }
    }

    fn mount_node(
        self: &Rc<Self>,
        rt: &Runtime,
        n: &Node,
        env: &Rc<Env>,
        frag: FragId,
        el: Option<&ElemCtx>,
    ) {
        // Trees nest up to 256 levels (the parser's bound); mounting
        // recurses once per level, so grow the stack on small threads.
        stacker::maybe_grow(64 * 1024, 1024 * 1024, || {
            self.mount_node_inner(rt, n, env, frag, el)
        });
    }

    fn mount_node_inner(
        self: &Rc<Self>,
        rt: &Runtime,
        n: &Node,
        env: &Rc<Env>,
        frag: FragId,
        el: Option<&ElemCtx>,
    ) {
        match n {
            Node::Element(e) => match e.kind {
                // Mounted only while shown (the schema's `on_demand`).
                ElementKind::Builtin(NodeKind::Page | NodeKind::Tooltip) => {
                    self.mount_on_demand(rt, e, env, frag)
                }
                _ => self.mount_element(rt, e, env, frag, Vec::new()),
            },
            Node::Surface(s) => self.mount_surface(rt, s, env, frag),
            Node::If {
                cond,
                then,
                else_,
                file,
                span,
            } => self.mount_switch(
                rt,
                *cond,
                vec![then.clone(), else_.clone()],
                true,
                env,
                frag,
                (*file, *span),
            ),
            Node::Match {
                selector,
                arms,
                file,
                span,
            } => self.mount_switch(
                rt,
                *selector,
                arms.clone(),
                false,
                env,
                frag,
                (*file, *span),
            ),
            Node::For(f) => self.mount_for(rt, f, env, frag, None),
            Node::Slot => {
                let mut cur = Some(env.clone());
                while let Some(e) = cur {
                    if let Some((children, caller)) = &e.slot {
                        let children = children.clone();
                        // The caller's children have one set of element
                        // states in the caller's scope (its `id:` names
                        // read them). A component mounting `slot` again
                        // while that set is on screen gives the copy its
                        // own states, so hovering one copy is not hovering
                        // both.
                        let mut elements = std::collections::BTreeSet::new();
                        slot_elements(&children, &mut elements);
                        let in_use = elements.iter().any(|i| {
                            caller
                                .existing_node_state(*i)
                                .is_some_and(|st| st.scene.get().is_some())
                        });
                        let owned = if in_use {
                            Arc::new(elements)
                        } else {
                            Arc::default()
                        };
                        let caller = Env::child(caller, owned, None, None);
                        caller.set_ident(format!("{}/slot", e.ident()));
                        self.mount_block(rt, frag, None, |ctx, rt, f| {
                            caller.set_owner(rt.current_owner());
                            ctx.note_env(&caller);
                            ctx.declare(rt, &children, &caller);
                            ctx.mount_nodes(rt, &children, &caller, f, None);
                        });
                        return;
                    }
                    cur = e.parent.clone();
                }
            }
            Node::Handler(h) => self.mount_handler(rt, h, env, el),
            Node::Timer(t) => self.mount_timer(rt, t, env, el),
            Node::State(_)
            | Node::Let { .. }
            | Node::When { .. }
            | Node::Pose { .. }
            | Node::Set(_)
            | Node::Play(_) => {}
        }
    }

    /// Create the `let`s and `state`s of a body in `env`: every `let`
    /// first (they are lazy), then each `state` with its initial value.
    pub(crate) fn declare(self: &Rc<Self>, rt: &Runtime, nodes: &[Node], env: &Rc<Env>) {
        self.declare_only(rt, nodes, env, Decls::Both);
    }

    /// [`Ctx::declare`] for the `state`s only, the `let`s only, or both:
    /// (lockmon) a lock's states are declared once above its instances,
    /// and each instance declares its `let`s.
    pub(crate) fn declare_only(
        self: &Rc<Self>,
        rt: &Runtime,
        nodes: &[Node],
        env: &Rc<Env>,
        which: Decls,
    ) {
        let mut lets = Vec::new();
        let mut states = Vec::new();
        collect_decls(nodes, &mut lets, &mut states);
        match which {
            Decls::Both => {}
            Decls::States => lets.clear(),
            Decls::Lets => states.clear(),
        }
        let mut made = Vec::with_capacity(lets.len());
        for (def, value) in lets {
            let (vm, e) = (self.vm.clone(), env.clone());
            let m = match self.async_let(rt, def, value, env) {
                Some(m) => m,
                None => rt.memo(move |rt| vm.eval(rt, value, &e)),
            };
            rt.set_name(m.id(), self.vm.prog.def(def).name.as_str());
            env.bind_def(def, Slot::Memo(m));
            made.push((def, m, value));
        }
        for s in states {
            self.declare_state(rt, s, env);
        }
        // View `let`s (`let shown = notifications.popups.filter(…)
        // .take(5)`) become core's incremental views now that the keyed
        // states they start from are bound, a view over another view of
        // this body after it; the plain memo bound above stays only for a
        // view this cannot build. A view declares its own edges.
        let prog = self.vm.prog.clone();
        let mut pending: Vec<DefId> = made
            .iter()
            .map(|(d, _, _)| *d)
            .filter(|d| prog.let_chains.contains_key(d))
            .collect();
        let mut viewed = Vec::new();
        while !pending.is_empty() {
            let ready: Vec<DefId> = pending
                .iter()
                .copied()
                .filter(|d| match prog.let_chains.get(d).map(|c| &c.root) {
                    Some(crate::lower::ChainRoot::Def(r)) => !pending.contains(r),
                    _ => true,
                })
                .collect();
            if ready.is_empty() {
                break;
            }
            pending.retain(|d| !ready.contains(d));
            for d in ready {
                if let Some(view) = self.let_view(rt, d, env) {
                    let list = rt.memo(move |rt| view.with(rt, crate::vm::value::list_of_items));
                    let _ = rt.reads_from(list.id(), &[view.id()]);
                    rt.set_name(list.id(), prog.def(d).name.as_str());
                    env.bind_def(d, Slot::View(view, list));
                    viewed.push(d);
                }
            }
        }
        // Every name of the body is bound now: declare what each `let`
        // reads (a `let` may read one declared after it).
        for (d, id, value) in made {
            if viewed.contains(&d) {
                // Never read: the view took its place.
                id.dispose(rt);
                continue;
            }
            self.declare_reads(rt, id.id(), &[value], env, &[]);
        }
    }

    /// `let hits = apps.search(query)`: a service method returning
    /// `Async`, as core's `rt.async_memo(args, fetch)` created on the
    /// `let`'s first read (so a closed launcher's search never runs). Each
    /// change of the arguments starts one [`ServiceHost::fetch`] and drops
    /// the superseded one; the value keeps its last result while pending.
    fn async_let(
        self: &Rc<Self>,
        rt: &Runtime,
        def: DefId,
        value: ChunkId,
        env: &Rc<Env>,
    ) -> Option<strand_core::Memo<Value>> {
        use crate::lower::Op;
        let prog = &self.vm.prog;
        if !matches!(prog.def(def).ty, Ty::Async(_)) {
            return None;
        }
        // `let hits = apps.search(q)` lowers to the call's site: the
        // `let` is that load.
        let value = match prog.chunk(value).ops.as_slice() {
            [Op::AsyncSite(site)] => *site,
            _ => value,
        };
        let chunk = prog.chunk(value);
        let load = match (chunk.ops.first(), chunk.ops.last()) {
            (Some(Op::Service(_)), Some(Op::CallMethod { action: false, .. })) => true,
            // (flex) `let r = calc(q)`: an action's command, its output
            // the value.
            (_, Some(Op::Exec { def, .. })) => self.vm.exec_has_result(*def),
            _ => false,
        };
        if !load {
            return None;
        }
        let env_for_reads = env.clone();
        // The chunk's own reads go on the load's effect.
        let me = Rc::downgrade(self);
        let declare: crate::vm::DeclareLoad = Rc::new(move |rt, effect| {
            if let Some(ctx) = me.upgrade() {
                ctx.declare_reads(rt, effect, &[value], &env_for_reads, &[]);
            }
        });
        Some(
            self.vm
                .async_load(rt, value, env, rt.current_owner(), declare),
        )
    }

    pub(crate) fn declare_state(
        self: &Rc<Self>,
        rt: &Runtime,
        s: &crate::lower::State,
        env: &Rc<Env>,
    ) {
        use super::reload::CellRec;
        use crate::reconcile::EditClass;
        let prog = self.vm.prog.clone();
        let info = prog.def(s.def);
        // `toasts.dnd` for a file's state, `Clock.open` for a component's
        // (or a surface's), qualified by the instance when there are
        // several: `TopBar[<monitor>].expanded`, `Row[<key>].open`.
        let owner = match info.owner {
            Some(o) => prog.owner_name(o),
            None => info.module.clone(),
        };
        let path = format!("{owner}{}.{}", env.instance_path(), info.name);
        // (M6) A reload matches cells by the owner's file and name, which
        // a component's name becoming shared does not change.
        let owner_key = match info.owner {
            Some(o) => prog.owner_key(o),
            None => info.module.clone(),
        };
        // The cell a reload keeps: same place in the instance tree, same
        // owner and name. A surface's scope is its own identity already,
        // and its name is its namespace (`strand-<Name>`): renaming it
        // recreates the surface with its state kept (design.md, "What
        // each edit does"), so its cells are keyed without it.
        let scope_key = env.ident();
        let surface_owned = info
            .owner
            .is_some_and(|o| matches!(prog.def(o).kind, crate::hir::DefKind::Surface(_)));
        let key: Rc<str> = match surface_owned {
            true => format!("{scope_key}#.{}", info.name).into(),
            false => format!("{scope_key}#{owner_key}.{}", info.name).into(),
        };
        // (report review) A lock's cells are in no glitch report.
        let secret = self.in_lock_scope(&scope_key);
        // A closed popup's content opening again: its cell, as it was.
        if self.closed.borrow_mut().remove(&key) && self.reopen_cell(rt, s, &key, env, &path) {
            return;
        }
        // The old cell and the program it was made by (a reload's old
        // program, or an older one for a bar parked across reloads).
        let carried = self
            .take_cell(&key)
            .or_else(|| self.pending.borrow_mut().remove(&key))
            .or_else(|| {
                // (M6) Its component moved here from another file: the
                // same call now names a same-named component whose old
                // file no longer declares it (a bar parked across the
                // reload keeps its cells in `pending`).
                let o = info.owner.filter(|_| !surface_owned)?;
                let name = &prog.def(o).name;
                self.moved_from(&prog, o)
                    .and_then(|m| self.take_cell(&format!("{scope_key}#{m}.{name}.{}", info.name)))
                    .or_else(|| self.take_parked_moved(&scope_key, &prog, o, &info.name))
            });
        // A fresh mount (no cell carried, no reload) is where a persisted
        // value under its path's other form is moved over.
        let fresh_mount = carried.is_none() && !self.reloading();

        let from = carried.as_ref().map(|c| c.1.clone());
        let carried = carried.map(|c| c.0);
        // (review) A cell that waited since a reload for its popup to open (or
        // its bar's monitor to come back) and is not taken over ends here:
        // the reload that ends the others has passed, and it held the path,
        // so nothing set in the new one was saved.
        let waited = carried
            .as_ref()
            .filter(|_| !self.reloading())
            .map(super::rec_holder);
        // As a reload compares it (`CellTy`).
        let ty = super::reload::CellTy::of(&prog.types, &info.ty);
        if let StateInit::Settings {
            path: file,
            record,
            fields,
        } = &s.init
        {
            self.declare_settings(
                rt,
                s.def,
                file,
                *record,
                fields,
                env,
                &path,
                key,
                carried.zip(from),
            );
            return;
        }
        let StateInit::Value(c) = &s.init else {
            return;
        };
        let default = match rt.untrack(|rt| self.eval(rt, *c, env)) {
            Ok(v) => v,
            Err(e) => {
                self.error(format!("state `{}`", info.name), e);
                Value::Null
            }
        };
        // What a reload does with the old cell: keep it (same type),
        // reset it (`@reset`, a new type), or nothing was there.
        let mut start: Option<Value> = None;
        // (M6) A kept persisted cell whose path changed form.
        let mut moved_live = false;
        let mut keep: Option<CellRec> = None;
        match carried {
            None => self.fresh_cell(&key),
            Some(rec) => {
                let (old_ty, why) = match &rec {
                    CellRec::Plain { ty, .. } | CellRec::Keyed { ty, .. } => {
                        (Some(ty.clone()), None)
                    }
                    CellRec::Settings { .. } => (None, Some("now a plain state")),
                };
                let why = if s.reset {
                    Some("@reset".to_string())
                } else if let Some(w) = why {
                    Some(w.to_string())
                } else {
                    old_ty
                        .filter(|o| !o.same(&ty))
                        .map(|old_ty| format!("type changed ({old_ty} → {ty})"))
                };

                match why {
                    Some(why) => {
                        self.report(|r| r.reset_cell(path.clone(), why));
                        // A persisted cell reset by `@reset` forgets what
                        // it stored.
                        if s.reset
                            && let CellRec::Plain {
                                persisted: Some(p), ..
                            } = &rec
                        {
                            let _ = p.reset(rt);
                        }
                    }
                    None => {
                        let (cur, old_default) = match &rec {
                            CellRec::Plain { sig, default, .. } => {
                                (sig.get_untracked(rt).ok(), default.clone())
                            }
                            CellRec::Keyed { list, default, .. } => {
                                (list.get_untracked(rt).ok(), default.clone())
                            }
                            CellRec::Settings { .. } => (None, Value::Null),
                        };
                        match cur.zip(from.as_ref()).and_then(|(cur, from)| {
                            self.adopt_value(&cur, &old_default, &default, &path, from)
                        }) {
                            Some(v) => {
                                self.report(|r| r.kept.push(path.clone()));
                                start = Some(v);
                                keep = Some(rec);
                            }
                            None => self.report(|r| {
                                r.reset_cell(path.clone(), "value does not fit".to_string())
                            }),
                        }
                    }
                }
            }
        }
        // A keyed list (`state pins: [App] key id = []`) is a core keyed
        // collection: mutations are keyed operations and a `for` over it
        // follows its diffs. A reload keys the kept items again.
        if let Ty::List(_, true) = &info.ty
            && !s.persist
        {
            let key_path = prog.state_keys.get(&s.def).cloned();
            let items_of = start.clone().unwrap_or_else(|| default.clone());
            if let Some(old) = waited {
                rt.dispose(old);
            }
            let (holder, (k, list)) = rt.scope(|rt| {
                let mut kv = crate::vm::value::keyed_vec(prog.clone(), |p| &p.types, key_path);
                let items = items_of
                    .as_list()
                    .map(<[Value]>::to_vec)
                    .unwrap_or_default();
                if let Err(e) = kv.replace_all(items) {
                    self.error(format!("state `{}`", info.name), e.into());
                }
                let k = rt.keyed(kv);
                rt.set_name(k.id(), path.as_str());
                let list = rt.memo(move |rt| k.with(rt, crate::vm::value::list_of));
                let _ = rt.reads_from(list.id(), &[k.id()]);
                (k, list)
            });
            env.bind_def(s.def, Slot::Keyed(k, list));
            if secret {
                self.secret_cells.borrow_mut().insert(k.id());
            }
            self.note_cell(
                rt,
                key,
                CellRec::Keyed {
                    holder,
                    keyed: k,
                    list,
                    default,
                    ty,
                    path,
                },
            );
            return;
        }
        // A kept plain cell: moved to its new owner, the same signal.
        if let Some(CellRec::Plain {
            holder,
            sig,
            persisted,
            ..
        }) = keep
        {
            let adoptable = match (&persisted, s.persist && self.storage.persist.is_some()) {
                (None, false) => true,
                // Same path and a codec that reads the same: the handle
                // is kept and told the new default.
                (Some(p), true) => {
                    // (review) By the types, not by the value it has now:
                    // the codec stays with the handle, and an empty list
                    // says nothing of what is put in it later.
                    p.path() == path
                        && start.is_some()
                        && from
                            .as_ref()
                            .is_some_and(|from| prog.types.same_layout_of(&from.types, &info.ty))
                }
                _ => false,
            };
            if adoptable {
                let _ = rt.reparent(holder.id(), rt.current_owner());
                if let Some(p) = &persisted {
                    match p.redeclare(rt, default.clone()) {
                        Ok(strand_core::Redeclared::Kept) => {
                            let v = sig.get_untracked(rt).unwrap_or(Value::Null);
                            let shown = super::reload::shown_kept(&v, &prog.types);
                            self.report(|r| {
                                r.class(EditClass::StateDefault);
                                r.kept_over(crate::reconcile::KeptCell {
                                    path: path.clone(),
                                    shown,
                                });
                            });
                        }
                        Ok(strand_core::Redeclared::Adopted) => {
                            self.report(|r| r.class(EditClass::StateDefault))
                        }
                        _ => {}
                    }
                    self.persisted
                        .borrow_mut()
                        .insert(sig.id(), (path.clone(), p.clone()));
                } else if let Some(v) = &start {
                    // A reload write: `on change` takes it as its
                    // baseline instead of firing.
                    let _ = sig.set_reloaded(rt, v.clone());
                }
                env.bind_def(s.def, Slot::Signal(sig));
                if secret {
                    self.secret_cells.borrow_mut().insert(sig.id());
                }
                self.note_cell(
                    rt,
                    key,
                    CellRec::Plain {
                        holder,
                        sig,
                        persisted,
                        default,
                        ty,
                        path,
                    },
                );
                return;
            }
            if persisted.is_some() && s.persist {
                // The new cell takes the path over when the old one goes
                // (core's handover: it continues from the old value).
                self.handover_path(path.clone());
                // (M6) Its path changed (its component's name became
                // shared, or unique again): the old path is forgotten
                // once the old cell has gone (its last write with it).
                if let Some(old) = persisted.as_ref().map(|p| p.path().to_string())
                    && old != path
                {
                    self.drop_persisted(old);
                    moved_live = true;
                }
            }
        }
        if let Some(old) = waited {
            rt.dispose(old);
            // The value it had, as of a cell whose path changed.
            moved_live = start.is_some();
        }
        let (holder, (sig, persisted)) = rt.scope(|rt| match (&self.storage.persist, s.persist) {
            (Some(store), true) => {
                if fresh_mount
                    && let Some((alt, prefer)) = moved_path(&prog, s.def, &env.instance_path())
                {
                    let d = crate::vm::persist::encode_bytes(&prog.types, &info.ty, &default);
                    migrate_persisted(store, &path, &alt, &d, prefer);
                }
                let (pe, pd) = (prog.clone(), prog.clone());
                let (te, td) = (info.ty.clone(), info.ty.clone());
                // (dictionary) Stored entries whose key the program no
                // longer declares (an enum variant removed while the
                // shell was not running) are dropped as the store is read.
                let dropped = Rc::new(RefCell::new(crate::vm::value::Dropped::default()));
                let dd = dropped.clone();
                let cell = Rc::new(rt.persisted(
                    store,
                    &path,
                    default.clone(),
                    move |v| crate::vm::persist::encode_bytes(&pe.types, &te, v),
                    move |b| {
                        let (v, d) = crate::vm::persist::decode_bytes_dropping(&pd.types, &td, b)?;
                        dd.borrow_mut().merge(&d);
                        Some(v)
                    },
                ));
                // Noted at its first read (the store keeps them until
                // the cell is next written, so each start says so); a
                // reload's own translation notes what it drops from a
                // kept cell.
                if from.is_none()
                    && let Some(line) = dropped.borrow().notice(&path)
                {
                    self.notices.borrow_mut().push(line);
                }
                if let strand_core::Restore::KeptOverNewDefault(_) = &cell.restored
                    && let Ok(v) = cell.signal.get_untracked(rt)
                {
                    let cell = crate::reconcile::KeptCell {
                        path: path.clone(),
                        shown: super::reload::shown_kept(&v, &prog.types),
                    };
                    self.notices.borrow_mut().push(cell.notice());
                    self.kept.borrow_mut().push(cell);
                }
                // Newly persisted in a reload: the value it had. A kept
                // cell whose path changed: its live value, whatever an
                // older copy at the new path says.
                if (moved_live || matches!(cell.restored, strand_core::Restore::Default))
                    && let Some(v) = &start
                {
                    let v = crate::vm::settled(&self.vm, rt, Some(&info.ty), v);
                    let _ = cell.signal.set(rt, v);
                }

                let sig = cell.signal;
                // Kept for `@reset` (and the reconciler's `redeclare`), until
                // the cell ends ([`super::reload::CellEnds`]).
                self.persisted
                    .borrow_mut()
                    .insert(sig.id(), (path.clone(), cell.clone()));
                (sig, Some(cell))
            }
            _ => (
                rt.signal(start.clone().unwrap_or_else(|| default.clone())),
                None,
            ),
        });
        rt.set_name(sig.id(), path.as_str());
        env.bind_def(s.def, Slot::Signal(sig));
        if secret {
            self.secret_cells.borrow_mut().insert(sig.id());
        }
        self.note_cell(
            rt,
            key,
            CellRec::Plain {
                holder,
                sig,
                persisted,
                default,
                ty,
                path,
            },
        );
    }

    /// `state prefs from "prefs.toml" { typed fields }`: with a settings
    /// store, core's settings file (one `FieldSpec` per field: the
    /// declared default, decoded and written back as TOML by the field's
    /// type); without one, each field holds its default. Either way each
    /// field is its own signal and `prefs` reads as a record of them.
    /// Bind the cell kept under `key` for a closed popup's content (see
    /// [`Ctx::keep_cells`]) to `s` again, moved to the current scope:
    /// the same signal, collection or settings file, value and all.
    /// False if no such cell is left (it is then declared afresh).
    fn reopen_cell(
        self: &Rc<Self>,
        rt: &Runtime,
        s: &crate::lower::State,
        key: &str,
        env: &Rc<Env>,
        path: &str,
    ) -> bool {
        use super::reload::CellRec;
        let found = {
            let reg = self.registry.borrow();
            match reg.cells.get(key) {
                Some(CellRec::Plain { holder, sig, .. }) => Some((*holder, Ok(Slot::Signal(*sig)))),
                Some(CellRec::Keyed {
                    holder,
                    keyed,
                    list,
                    ..
                }) => Some((*holder, Ok(Slot::Keyed(*keyed, *list)))),
                Some(CellRec::Settings { holder, slot, .. }) => Some((*holder, Err(slot.clone()))),
                None => None,
            }
        };
        let Some((holder, slot)) = found else {
            return false;
        };
        if rt.reparent(holder.id(), rt.current_owner()).is_err() {
            return false;
        }
        match (slot, &s.init) {
            (Ok(slot), _) => env.bind_def(s.def, slot),
            (Err(settings), StateInit::Settings { record, .. }) => {
                self.bind_settings(rt, s.def, *record, settings, env, path)
            }
            (Err(_), _) => return false,
        }
        true
    }

    /// A popup closes: the cells of what its content mounted (owned under
    /// `content`, the content's scope) are moved to `keep` before the
    /// content is unmounted, and noted in [`Ctx::closed`] so the content
    /// mounted again takes them back ([`Ctx::reopen_cell`]).
    fn keep_cells(
        &self,
        rt: &Runtime,
        content: strand_core::NodeId,
        keep: strand_core::NodeId,
    ) -> usize {
        let reg = self.registry.borrow();
        let mut closed = self.closed.borrow_mut();
        let mut kept = 0;
        for (key, rec) in reg.cells.iter() {
            let holder = rec.holder().id();
            let mut cur = rt.owner_of(holder).ok().flatten();
            while let Some(c) = cur {
                if c == content {
                    break;
                }
                cur = rt.owner_of(c).ok().flatten();
            }
            if cur.is_some() && rt.reparent(holder, Some(keep)).is_ok() {
                closed.insert(key.clone());
                kept += 1;
            }
        }
        kept
    }

    /// A popup closes: each mounted keyed `for` disposes the cells kept
    /// for its rows whose key its data no longer has, as a row the data
    /// removes while it is mounted loses its state. Without it, a row
    /// whose key left while its popup was closed kept its cells under the
    /// popup's keep scope for the life of the surface.
    fn sweep_kept(&self, rt: &Runtime) {
        if self.closed.borrow().is_empty() && self.pending.borrow().is_empty() {
            return;
        }
        let live: Vec<Rc<super::Sweep>> = self
            .sweepers
            .borrow()
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .collect();
        for sweep in live {
            sweep(rt);
        }
    }

    /// A windowed list's rows leave the window (`rows`: each row's
    /// content scope and key): the cells owned under each are moved to a
    /// scope of its own under `root`, made only for rows that have any,
    /// and noted in [`Ctx::closed`] as [`Ctx::keep_cells`] does. One pass
    /// over the registry for all the rows; cells already kept (in
    /// `closed`, under a keep scope) are skipped without walking their
    /// owners, so a move costs the live cells, not every row scrolled
    /// past.
    fn keep_row_cells(
        &self,
        rt: &Runtime,
        rows: &HashMap<strand_core::NodeId, ValueKey>,
        root: strand_core::NodeId,
    ) -> Vec<(ValueKey, strand_core::Scope)> {
        let reg = self.registry.borrow();
        let mut closed = self.closed.borrow_mut();
        let mut keeps: HashMap<strand_core::NodeId, (ValueKey, strand_core::Scope)> =
            HashMap::new();
        for (key, rec) in reg.cells.iter() {
            if closed.contains(key) {
                continue;
            }
            let holder = rec.holder().id();
            let mut cur = rt.owner_of(holder).ok().flatten();
            while let Some(c) = cur {
                if rows.contains_key(&c) {
                    break;
                }
                cur = rt.owner_of(c).ok().flatten();
            }
            let Some(content) = cur else {
                continue;
            };
            let keep = match keeps.get(&content) {
                Some((_, s)) => s.id(),
                None => {
                    let Ok((s, ())) = rt.with_owner(root, |rt| rt.scope(|_| ())) else {
                        continue;
                    };
                    let Some(k) = rows.get(&content) else {
                        s.dispose(rt);
                        continue;
                    };
                    keeps.insert(content, (k.clone(), s));
                    s.id()
                }
            };
            if rt.reparent(holder, Some(keep)).is_ok() {
                closed.insert(key.clone());
            }
        }
        keeps.into_values().collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn declare_settings(
        self: &Rc<Self>,
        rt: &Runtime,
        def: DefId,
        file: &str,
        record: crate::ty::RecordId,
        defaults: &[Option<ChunkId>],
        env: &Rc<Env>,
        path: &str,
        key: Rc<str>,
        carried: Option<(super::reload::CellRec, Arc<crate::lower::Program>)>,
    ) {
        use super::reload::CellRec;
        let prog = self.vm.prog.clone();
        let rec = prog.types.record(record).clone();
        let mut specs = Vec::with_capacity(rec.fields.len());
        for (f, d) in rec.fields.iter().zip(defaults) {
            let default = match d {
                Some(c) => match rt.untrack(|rt| self.eval(rt, *c, env)) {
                    Ok(v) => v,
                    Err(e) => {
                        self.error(format!("settings `{}.{}`", path, f.name), e);
                        crate::vm::schema_host::default_value(&prog.types, &f.ty)
                    }
                },
                None => crate::vm::schema_host::default_value(&prog.types, &f.ty),
            };
            specs.push((f.name.clone(), f.ty.clone(), default));
        }
        let resolved = self.storage.resolve(file);
        // (M6) The type string each field's handle compares: the one it
        // holds when the type is the same by `CellTy::same` (a type
        // becoming shared, or a unique one moved to another file), else
        // the new stable form.
        let held: Vec<(String, crate::ty::CellTy, String)> = match &carried {
            Some((CellRec::Settings { slot, .. }, _)) => slot.types.clone(),
            _ => Vec::new(),
        };
        let types: Vec<(String, crate::ty::CellTy, String)> = specs
            .iter()
            .map(|(name, ty, _)| {
                let now = crate::ty::CellTy::of(&prog.types, ty);
                let passed = match held.iter().find(|h| h.0 == *name) {
                    Some((_, was, s)) if was.same(&now) => s.clone(),
                    _ => now.stable().to_string(),
                };
                (name.clone(), now, passed)
            })
            .collect();
        // `from`: a reload's old program, whose values the kept handle's
        // fields hold; each is carried into this one by `translate`
        // (dictionary: an enum by its variant's name, so an enum key
        // follows its variant and an entry whose variant is gone drops).
        let make_specs = |specs: Vec<(String, Ty, Value)>,
                          from: Option<Arc<crate::lower::Program>>|
         -> Vec<strand_core::FieldSpec<Value>> {
            specs
                .into_iter()
                .map(|(name, ty, default)| {
                    let (pd, pe) = (prog.clone(), prog.clone());
                    let (td, te) = (ty.clone(), ty.clone());
                    let shown = types
                        .iter()
                        .find(|t| t.0 == name)
                        .map(|t| t.2.clone())
                        .unwrap_or_else(|| prog.types.stable(&ty).to_string());
                    let spec = strand_core::FieldSpec::new(
                        name,
                        default,
                        move |item| crate::vm::persist::decode_item(&pd.types, &td, item),
                        move |v| crate::vm::persist::encode_item(&pe.types, &te, v),
                    )
                    .with_type(shown);
                    match &from {
                        Some(from) => {
                            let (from, to) = (from.clone(), prog.clone());
                            spec.with_carry(move |v| {
                                crate::vm::value::translate(v, &from.types, &to.types).map(|x| x.0)
                            })
                        }
                        None => spec,
                    }
                })
                .collect()
        };
        // A reload keeps the file's handle (same file): its fields are
        // redeclared (kept by name, a new default adopted only where
        // nothing set the field, a changed type resets that field).
        let kept = match carried {
            Some((
                CellRec::Settings {
                    holder,
                    slot,
                    file: Some(f),
                    ..
                },
                from,
            )) if resolved.as_deref() == Some(f.as_path()) && slot.handle.is_some() => {
                Some((holder, slot, from))
            }
            Some((
                CellRec::Settings {
                    holder,
                    slot,
                    file: None,
                    ..
                },
                from,
            )) if self.storage.settings.is_none() => Some((holder, slot, from)),
            Some(_) => None,
            None => {
                self.fresh_cell(&key);
                None
            }
        };
        let (holder, (fields, handle)) = match kept {
            Some((holder, old, from)) => {
                let _ = rt.reparent(holder.id(), rt.current_owner());
                self.report(|r| r.kept.push(path.to_string()));
                let out = match &old.handle {
                    Some(h) => {
                        // (dictionary) Entries the carry drops (an enum
                        // key whose variant is gone): one line per field,
                        // as a kept state's.
                        for (name, sig) in h.signals() {
                            if !specs.iter().any(|s| *s.0 == *name) {
                                continue;
                            }
                            let Ok(v) = sig.get_untracked(rt) else {
                                continue;
                            };
                            let dropped =
                                crate::vm::value::translate_dropping(&v, &from.types, &prog.types)
                                    .and_then(|(_, _, d)| d.notice(&format!("{path}.{name}")));
                            if let Some(line) = dropped {
                                self.report(|r| r.notice(line));
                            }
                        }
                        let specs = make_specs(specs, Some(from.clone()));
                        let _ = rt.with_owner(holder.id(), |rt| h.redeclare(rt, specs));
                        let fields = h
                            .signals()
                            .into_iter()
                            .map(|(n, s)| (n.to_string(), s))
                            .collect();
                        (fields, Some(h.clone()))
                    }
                    None => {
                        let fields = rt
                            .with_owner(holder.id(), |rt| {
                                specs
                                    .into_iter()
                                    .map(|(name, _, default)| {
                                        let v = old
                                            .field(&name)
                                            .and_then(|s| s.get_untracked(rt).ok())
                                            .and_then(|v| {
                                                let (v, _, dropped) =
                                                    crate::vm::value::translate_dropping(
                                                        &v,
                                                        &from.types,
                                                        &prog.types,
                                                    )?;
                                                // (dictionary) Entries whose
                                                // enum key is gone: one line,
                                                // as a kept state's.
                                                let cell = format!("{path}.{name}");
                                                if let Some(line) = dropped.notice(&cell) {
                                                    self.report(|r| r.notice(line));
                                                }
                                                Some(v)
                                            })
                                            .unwrap_or(default);
                                        (name, rt.signal(v))
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        (fields, None)
                    }
                };
                (holder, out)
            }
            None => rt.scope(|rt| match (&self.storage.settings, resolved.clone()) {
                (Some(store), Some(resolved)) => {
                    let handle = rt.settings_file(store, resolved, make_specs(specs, None));
                    let fields = handle
                        .signals()
                        .into_iter()
                        .map(|(n, s)| (n.to_string(), s))
                        .collect();
                    (fields, Some(handle))
                }
                _ => (
                    specs
                        .into_iter()
                        .map(|(name, _, default)| (name, rt.signal(default)))
                        .collect::<Vec<_>>(),
                    None,
                ),
            }),
        };
        let slot = Rc::new(crate::vm::SettingsSlot {
            fields,
            handle,
            types,
        });
        {
            // Settings declared in a component or branch that was
            // unmounted since leave dead entries: drop them whenever the
            // list has doubled since the last prune (amortised O(1) per
            // mount, and the list stays within twice the live count).
            let mut all = self.settings.borrow_mut();
            if all.len() >= self.settings_prune_at.get() {
                all.retain(|w| w.strong_count() > 0);
                self.settings_prune_at
                    .set((all.len() * 2).max(super::SETTINGS_PRUNE_MIN));
            }
            all.push(Rc::downgrade(&slot));
        }
        if self.in_lock_scope(&env.ident()) {
            let mut secret = self.secret_cells.borrow_mut();
            secret.extend(slot.fields.iter().map(|(_, f)| f.id()));
        }
        self.note_cell(
            rt,
            key,
            CellRec::Settings {
                holder,
                slot: slot.clone(),
                file: resolved,
                path: path.to_string(),
            },
        );
        self.bind_settings(rt, def, record, slot, env, path);
    }

    /// Bind a settings file's `slot` to `def` in `env`: its fields, and
    /// the record a read of the whole state gives (a memo of the current
    /// scope).
    fn bind_settings(
        self: &Rc<Self>,
        rt: &Runtime,
        def: DefId,
        record: crate::ty::RecordId,
        slot: Rc<crate::vm::SettingsSlot>,
        env: &Rc<Env>,
        path: &str,
    ) {
        let prog = self.vm.prog.clone();
        let (sl, names): (Rc<crate::vm::SettingsSlot>, Vec<String>) = (
            slot.clone(),
            prog.types
                .record(record)
                .fields
                .iter()
                .map(|f| f.name.clone())
                .collect(),
        );
        let types = prog.clone();
        let memo = rt.memo(move |rt| {
            let mut values = Vec::with_capacity(names.len());
            for (n, f) in names.iter().zip(&types.types.record(record).fields) {
                values.push(match sl.field(n) {
                    Some(s) => s.get(rt)?,
                    None => crate::vm::schema_host::default_value(&types.types, &f.ty),
                });
            }
            Ok(Value::record(record, values))
        });
        rt.set_name(memo.id(), path);
        let ids: Vec<_> = slot.fields.iter().map(|(_, f)| f.id()).collect();
        let _ = rt.reads_from(memo.id(), &ids);
        env.bind_settings(def, slot);
        env.bind_def(def, Slot::Memo(memo));
    }

    /// A fragment at `at` under `parent` with its own scope, filled by
    /// `fill` inside that scope.
    pub(crate) fn mount_block(
        self: &Rc<Self>,
        rt: &Runtime,
        parent: FragId,
        at: Option<usize>,
        fill: impl FnOnce(&Rc<Ctx>, &Runtime, FragId),
    ) -> FragId {
        let frag = self.em.borrow_mut().new_frag(Some(parent), at);
        let (scope, ()) = rt.scope(|rt| fill(self, rt, frag));
        self.em.borrow_mut().set_scope(frag, scope);
        frag
    }

    /// Unmount everything in `frag` (`keep_self`: its content only).
    pub(crate) fn unmount(&self, rt: &Runtime, frag: FragId, keep_self: bool) {
        let gone = self.em.borrow_mut().unmount(frag, keep_self);
        {
            let mut reg = self.registry.borrow_mut();
            for (k, id) in gone.keys {
                if reg.nodes.get(&k).is_some_and(|n| n.0 == id) {
                    reg.nodes.remove(&k);
                }
            }
        }
        for s in gone.scopes {
            s.dispose(rt);
        }
        for st in gone.states {
            for f in [st.hover, st.pressed, st.focused, st.selected] {
                let _ = f.set(rt, false);
            }
            if let Some(p) = st.pointer_cell.get() {
                let _ = p.set(rt, Value::Null);
            }
            // (M6) Conditional ids naming it name nothing now.
            // A remount pushes them again: the element's state outlives
            // its unmount when an `if` or page remounts it.
            for a in st.claims.take() {
                let _ = a.hold(rt, &st, false);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Elements

    pub(crate) fn mount_element(
        self: &Rc<Self>,
        rt: &Runtime,
        e: &Element,
        env: &Rc<Env>,
        parent: FragId,
        extra: Vec<(SceneProp, PropValue)>,
    ) {
        self.mount_element_with(rt, e, env, parent, extra, None);
    }

    /// [`Ctx::mount_element`] for a surface whose body reads `services`:
    /// they are acquired while it is shown. An element or component that
    /// would sit deeper than [`super::MAX_MOUNT_DEPTH`] is not mounted:
    /// a located error says so.
    pub(crate) fn mount_element_with(
        self: &Rc<Self>,
        rt: &Runtime,
        e: &Element,
        env: &Rc<Env>,
        parent: FragId,
        extra: Vec<(SceneProp, PropValue)>,
        services: Option<&Arc<crate::lower::ServiceUses>>,
    ) {
        if let ElementKind::Component(d) = &e.kind
            && self.runaway.borrow().contains(d)
        {
            return;
        }
        if self.em.borrow().depth(parent) >= super::MAX_MOUNT_DEPTH {
            self.too_deep(e, env);
            return;
        }
        self.mounting.set(self.mounting.get() + 1);
        self.mount_element_inner(rt, e, env, parent, extra, services);
        let left = self.mounting.get().saturating_sub(1);
        self.mounting.set(left);
        if left == 0 {
            self.runaway.borrow_mut().clear();
        }
    }

    /// Reports an element or component past [`super::MAX_MOUNT_DEPTH`]
    /// and stops the component that got there from mounting again until
    /// the mount in progress returns.
    fn too_deep(&self, e: &Element, env: &Rc<Env>) {
        let (what, runaway) = match &e.kind {
            ElementKind::Component(d) => (
                format!("component `{}`", self.vm.prog.def(*d).name),
                Some(*d),
            ),
            ElementKind::Builtin(k) => (format!("`{}`", k.name()), env.component),
            ElementKind::Unknown(_) | ElementKind::File(_) => {
                ("an element".to_string(), env.component)
            }
        };
        let what = match (&e.kind, env.component) {
            (ElementKind::Component(_), _) | (_, None) => what,
            (_, Some(c)) => format!("{what} in component `{}`", self.vm.prog.owner_name(c)),
        };
        if let Some(d) = runaway {
            self.runaway.borrow_mut().insert(d);
        }
        self.errors.borrow_mut().push(super::RuntimeError {
            what,
            error: Error::failed(format!(
                "not mounted: it would nest more than {} elements and components deep (a component that keeps mounting itself?)",
                super::MAX_MOUNT_DEPTH
            )),
            file: Some(e.file),
            span: Some(e.span),
            node: None,
            component: env.component,
            scope: env.fault_scope(),
            handler: false,
            source: None,
        });
    }

    fn mount_element_inner(
        self: &Rc<Self>,
        rt: &Runtime,
        e: &Element,
        env: &Rc<Env>,
        parent: FragId,
        extra: Vec<(SceneProp, PropValue)>,
        services: Option<&Arc<crate::lower::ServiceUses>>,
    ) {
        // A nested surface (a `popup` in a bar) holds what its children
        // read while it is shown.
        let services = services.or(e.services.as_ref());
        let kind = match &e.kind {
            ElementKind::Builtin(k) => *k,
            ElementKind::Component(d) => return self.mount_component(rt, *d, e, env, parent),
            ElementKind::Unknown(_) => return,
            ElementKind::File(f) => return self.mount_output(rt, e, f, env),
        };
        let frag = {
            let mut em = self.em.borrow_mut();
            let frag = em.new_frag(Some(parent), None);
            em.deepen(frag);
            frag
        };
        // A reload keeps the node this element was (same place in the
        // instance tree, same identity, same kind).
        let key: Rc<str> = format!("{}/e{}", env.ident(), self.sid(e.file, e.span)).into();
        // (lockmon) The key a lock instance's input shares with its twins.
        let twin = match kind == NodeKind::Input {
            true => self.twin_key(&key),
            false => None,
        };
        let claimed = self.claim_node(&key, kind);
        let id = self
            .em
            .borrow_mut()
            .create_with(frag, kind, claimed.as_ref().map(|c| c.0));
        // (M5) A child of an element holding a `for` that is not one of
        // its rows (a header beside a column's cards, a dock item's icon
        // beside its window dots) is that element's own content: a drag
        // source in it is not the element's item (`drop_index`).
        {
            let mut em = self.em.borrow_mut();
            let holds_rows = em.scene_parent(frag).is_some_and(|p| {
                matches!(
                    em.sent.get(&p).and_then(|m| m.get(&SceneProp::DropRows)),
                    Some(PropValue::Bool(true))
                )
            });
            if holds_rows && !em.in_rows(frag) {
                em.set(
                    id,
                    SceneProp::NotRow,
                    PropValue::Bool(true),
                    Transition::Instant,
                );
            }
        }
        let state = env.node_state(rt, e.node);
        if let Some((_, was)) = &claimed
            && !Rc::ptr_eq(was, &state)
        {
            // Hovered stays hovered across a reload, and (M6) a
            // `trigger: hover` popup the router opened stays open.
            for (a, b) in [
                (was.hover, state.hover),
                (was.pressed, state.pressed),
                (was.focused, state.focused),
                (was.selected, state.selected),
                (was.open, state.open),
            ] {
                if let Ok(true) = a.get_untracked(rt) {
                    let _ = b.set(rt, true);
                }
            }
            for (a, b) in [(was.width, state.width), (was.height, state.height)] {
                if let Ok(v) = a.get_untracked(rt) {
                    let _ = b.set(rt, v);
                }
            }
            if let Some(a) = was.rect_cell.get()
                && let Ok(v) = a.get_untracked(rt)
            {
                let _ = state.rect(rt).set(rt, v);
            }
            // (flex) So is the pointer over it: render reports only what
            // changed.
            if let Some(a) = was.pointer_cell.get()
                && let Ok(v) = a.get_untracked(rt)
            {
                let _ = state.pointer(rt).set(rt, v);
            }
            // (window) A window kept open across a reload keeps what the
            // compositor said of it: it says it again only on a change.
            if let Some(a) = was.window_cell.get() {
                let b = state.window(rt);
                for (a, b) in [
                    (a.maximized, b.maximized),
                    (a.fullscreen, b.fullscreen),
                    (a.tiled, b.tiled),
                    (a.decorated, b.decorated),
                ] {
                    if let Ok(true) = a.get_untracked(rt) {
                        let _ = b.set(rt, true);
                    }
                }
            }
            // (keyboard) A list keeps the place of its selection: the
            // router, which keeps the row, says so again only on a change.
            if let Some(a) = was.selected_index_cell.get()
                && let Ok(v) = a.get_untracked(rt)
            {
                let _ = state.selected_index(rt).set(rt, v);
            }
            state.list_moved.set(was.list_moved.get());
            // (keyboard) A scroll keeps its place, which render says again
            // only on a change.
            for (a, b) in [
                (was.scroll_x_cell.get(), state.scroll_x(rt)),
                (was.scroll_y_cell.get(), state.scroll_y(rt)),
            ] {
                if let Some(a) = a
                    && let Ok(v) = a.get_untracked(rt)
                {
                    let _ = b.set(rt, v);
                }
            }
            // (oi-lock) So does a thumbnail told it has nothing to show.
            if let Some(a) = was.blank_cell.get()
                && let Ok(true) = a.get_untracked(rt)
            {
                let _ = state.blank(rt).set(rt, true);
            }
        }
        state.scene.set(Some(id));
        if let Some(bits) = self.vm.prog.node_watch.get(&e.node) {
            self.vm.watch(&state, *bits);
        }
        self.note_node(key.clone(), id, kind, state.clone());
        self.mount_aliases(rt, e, env, &state);
        for &l in &e.scope {
            if env.local(l).is_none() {
                // A letter's `index`/`count` is render's (per letter).
                let name = self.vm.prog.local(l).name.as_str();
                let v = crate::vm::builtins::scope_value(kind, name).unwrap_or(Value::int(0));
                let m = rt.memo(move |_| Ok(v.clone()));
                let _ = rt.reads_from(m.id(), &[]);
                env.bind_local(l, Slot::Memo(m));
            }
        }
        {
            let mut em = self.em.borrow_mut();
            let parent_scene = em.scene_parent(frag);
            em.nodes.insert(
                id,
                NodeEntry {
                    idx: e.node,
                    kind,
                    file: e.file,
                    span: e.span,
                    surface: kind.is_surface(),
                    parent: parent_scene,
                    state: state.clone(),
                    events: HashMap::new(),
                    key_claims: Vec::new(),
                    two_way: Vec::new(),
                    bindings: Vec::new(),
                    key: Some(key),
                },
            );
            for (p, v) in &extra {
                em.set(id, *p, v.clone(), Transition::Default);
            }
        }
        for (prop, sources) in self.sources(rt, e, env) {
            // A prop the instance sets itself (a bar's monitor pin) wins.
            if extra.iter().any(|(p, _)| *p == prop) {
                continue;
            }
            self.bind_prop(rt, id, prop, sources, env, kind, (e.file, e.span));
        }
        // (history) A graph of a kept series shows its backlog.
        if kind == NodeKind::Graph {
            self.bind_backlog(rt, id, e, env);
        }
        // (M6) A `trigger: hover` popup's `open` is the router's to write
        // (spec.md 6.3): bound to its node's `shown`, closed until then.
        if kind == NodeKind::Popup
            && self
                .em
                .borrow()
                .sent
                .get(&id)
                .and_then(|m| m.get(&SceneProp::Trigger))
                == Some(&PropValue::Keyword("hover".into()))
        {
            self.bind_shown(rt, id, &state, env, (e.file, e.span));
        }
        // (lockmon) An `input` of a lock's instance whose text is the
        // lock's one `state` (or a top-level one) names its twins: the
        // same input on every other monitor, one text between them. One
        // bound to a component's or a `for` item's own state, which each
        // monitor has its own of, has none.
        if let Some(twin) = twin
            && self.shares_text(e, env)
        {
            self.em.borrow_mut().set(
                id,
                SceneProp::Twin,
                PropValue::Text(twin),
                Transition::Instant,
            );
        }
        let mut two_way = Vec::new();
        for p in e.props.iter().chain(e.arg.iter()) {
            if let (Some(sp), Some(tw)) = (p.prop, &p.two_way) {
                let mut em = self.em.borrow_mut();
                if let Some(entry) = em.nodes.get_mut(&id) {
                    entry.two_way.push((sp, tw.clone(), env.clone()));
                    two_way.push(PropValue::Keyword(sp.name().into()));
                }
            }
        }
        if !two_way.is_empty() {
            // Render and input write only what is bound two-way (Escape
            // and click-away close an `open: <-> x` surface).
            self.em.borrow_mut().set(
                id,
                SceneProp::TwoWay,
                PropValue::List(two_way),
                Transition::Instant,
            );
        }
        // `on drop` targets: the type each handler's value parameter
        // takes (`Drop` for other programs' drops, `any` for everything),
        // which render matches against the dragged value's type.
        let mut accepts: Vec<PropValue> = Vec::new();
        for n in e.children.iter() {
            if let Node::Handler(h) = n
                && let Some(want) = self.drop_accepts(h)
            {
                for name in accept_keys(&self.vm.prog.types, &want) {
                    let k = PropValue::Keyword(name);
                    if !accepts.contains(&k) {
                        accepts.push(k);
                    }
                }
            }
        }
        // (M4) An element whose direct child is a `for`: its children
        // are rows with an index among them, draggable or not. (M5) Set
        // on every such element, not only `on drop` targets, so render
        // knows a nested list's items (a kanban column's cards) are that
        // list's rows and not the outer list's (`drop_index`).
        if e.children.iter().any(|n| matches!(n, Node::For(_))) {
            self.em.borrow_mut().set(
                id,
                SceneProp::DropRows,
                PropValue::Bool(true),
                Transition::Instant,
            );
        }
        if !accepts.is_empty() {
            self.em.borrow_mut().set(
                id,
                SceneProp::Accepts,
                PropValue::List(accepts),
                Transition::Instant,
            );
        }
        let ec = ElemCtx { scene: id, state };
        if kind.is_surface() {
            self.mount_surface_body(rt, e, env, frag, ec, services.cloned());
        } else if let Some(f) = window_for(&self.vm.prog, kind, &e.children) {
            // A `for` that is the list's direct child: only its window's
            // rows are mounted.
            for n in e.children.iter() {
                match n {
                    Node::For(x) if std::ptr::eq(x, f) => {
                        self.mount_for(rt, f, env, frag, Some(id));
                    }
                    _ => self.mount_node(rt, n, env, frag, Some(&ec)),
                }
            }
        } else {
            self.mount_nodes(rt, &e.children, env, frag, Some(&ec));
        }
    }

    /// A surface's children. Its own `on show`, `on hide` (and other
    /// element events) stay live; the rest is mounted the first time the
    /// surface is shown, in the order written, and the services its body
    /// reads are acquired only while it is shown. A surface that starts
    /// closed (not a `popup` or `lock`) mounts the `on change` handlers
    /// written in its body at once, frozen, so the tick that first opens
    /// it is seen; each is renumbered where it is written when the rest
    /// mounts ([`Runtime::renumber`]), so the handlers of one tick still
    /// run in the order written. The instance sends `show` when `open`
    /// turns true (or at mount for a surface without `open`) and `hide`
    /// when it turns false.
    ///
    /// Hidden, a `bar`'s, `panel`'s, `osd`'s or `window`'s content is
    /// frozen with [`Runtime::suspend_closed`] (state kept, nothing
    /// evaluated, its nodes left on the scene): its `on change` handlers
    /// wait, noting each tick's value, and when it opens run once for what
    /// they missed and for a change made in the tick that opens it
    /// (decisions.md panel-change-closed). A `popup`'s is unmounted, as
    /// the schema's `on_demand` says: its nodes leave the scene and its
    /// scopes go, but the `state`s of the components in it are kept
    /// ([`Ctx::keep_cells`]) and bound again when it opens (a calendar's
    /// month survives closing it). (lock-polish) So is a `lock`'s, so it
    /// plays its way out as the session unlocks; its handlers and timers
    /// are its logic's (`lock_logic`), and its `state`s the lock's scope's.
    fn mount_surface_body(
        self: &Rc<Self>,
        rt: &Runtime,
        e: &Element,
        env: &Rc<Env>,
        frag: FragId,
        ec: ElemCtx,
        services: Option<Arc<crate::lower::ServiceUses>>,
    ) {
        let (own, content): (Vec<Node>, Vec<Node>) =
            e.children.iter().cloned().partition(
                |n| matches!(n, Node::Handler(h) if matches!(h.event, Event::Element(_))),
            );
        self.mount_nodes(rt, &Arc::new(own), env, frag, Some(&ec));
        let open = {
            let em = self.em.borrow();
            em.nodes.get(&ec.scene).and_then(|n| {
                n.bindings.iter().find_map(|b| {
                    em.bindings
                        .get(b)
                        .filter(|b| b.prop == SceneProp::Open)
                        .map(|b| b.memo)
                })
            })
        };
        let on_demand = matches!(e.kind, ElementKind::Builtin(NodeKind::Popup));
        let is_lock = matches!(e.kind, ElementKind::Builtin(NodeKind::Lock));
        if is_lock {
            let (weak, scene) = (Rc::downgrade(self), ec.scene);
            rt.on_cleanup(move || {
                if let Some(ctx) = weak.upgrade() {
                    ctx.lock_logic_gone(scene);
                }
            });
        }
        // (panel-change-closed) A surface that starts closed mounts the
        // `on change` handlers of its body itself now, frozen while it is
        // closed, so the tick that first opens it changes what they watch
        // as any later one does. One that starts open mounts all of it now
        // in order; a popup's content mounts each time it opens, and the
        // lock's logic is its own (`lock_logic`).
        let starts_open = match open {
            None => true,
            Some(memo) => rt
                .untrack(|rt| memo.get(rt))
                .is_ok_and(|o| matches!(o.value, PropValue::Bool(true))),
        };
        let early_change = !(on_demand || is_lock || starts_open);
        let services = services.unwrap_or_default();
        let content = Arc::new(content);
        let inner = self.em.borrow_mut().new_frag(Some(frag), None);
        // The scope the content is mounted in (a new one each time a
        // popup opens, made where this one is: `show` runs inside the
        // `open` effect), and where a closed popup keeps its cells.
        let outer = rt.current_owner();
        let (block, ()) = rt.scope(|_| ());
        let block = Rc::new(Cell::new(block));
        // (lock-polish) A lock's content is unmounted as a popup's is,
        // so it leaves when the lock closes for the unlock and its exit
        // poses play (render's `lock_closing`); each lock mounts it anew.
        let keep = (on_demand || is_lock).then(|| rt.scope(|_| ()).0);
        let token = self.hold(rt, services);
        // Each early handler's scope, where it is written in `content`.
        let early: Vec<Option<strand_core::NodeId>> = content
            .iter()
            .map(|n| {
                let change =
                    matches!(n, Node::Handler(h) if matches!(h.event, Event::Change { .. }));
                if !(early_change && change) {
                    return None;
                }
                rt.with_owner(block.get().id(), |rt| {
                    rt.scope(|rt| self.mount_node(rt, n, env, inner, Some(&ec)))
                        .0
                        .id()
                })
                .ok()
            })
            .collect();
        // Whether `block` is suspended as closed (`suspend_closed`).
        let frozen = Rc::new(Cell::new(false));
        let mounted = Rc::new(Cell::new(false));
        let blocked = Rc::new(Cell::new(false));
        let shown: Rc<Cell<Option<bool>>> = Rc::default();
        // (audit-reload-show) A reload that keeps this surface shown
        // mounts it as a boot does, but it does not open: its first
        // `show` mounts, holds and resumes without routing `show`.
        let quiet = Cell::new(self.kept_shown(rt, ec.scene, ec.state.open));
        let (me, env) = (self.clone(), env.clone());
        let open_state = ec.state.open;
        let show = move |rt: &Runtime, is_open: bool| {
            let prev = shown.replace(Some(is_open));
            if prev == Some(is_open) {
                return;
            }
            let quiet = quiet.replace(false);
            // (M6) `p.open` follows it (a `trigger: hover` popup's is
            // what drives it already).
            let _ = open_state.set(rt, is_open);
            // A lock's new request is its `open` going false to true; a
            // mount that starts open (a reload) is not one.
            if is_lock && is_open && prev == Some(false) {
                me.lock_opened();
            }
            // (lockmon) The lock's own logic runs while any of its
            // instances shows.
            if is_lock {
                me.lock_logic_shown(rt, ec.scene, is_open);
            }
            if is_open {
                me.set_held(rt, token, true);
                if blocked.replace(false) {
                    me.block_services(rt, block.get().id(), false);
                }
                if frozen.replace(false) {
                    rt.resume(block.get().id());
                }
                if !mounted.replace(true) {
                    let _ = rt.with_owner(block.get().id(), |rt| {
                        for (i, n) in content.iter().enumerate() {
                            // An early handler takes its place in the
                            // order written.
                            match early.get(i).copied().flatten() {
                                Some(scope) => rt.renumber(scope),
                                None => me.mount_node(rt, n, &env, inner, Some(&ec)),
                            }
                        }
                    });
                }
                if !quiet {
                    me.route(rt, ec.scene, "show", Vec::new(), None);
                }
            } else {
                // Closed before anything else mounted: its body's
                // `on change` handlers wait, keeping up.
                if !mounted.get() && keep.is_none() && !is_lock && !frozen.replace(true) {
                    let _ = rt.suspend_closed(block.get().id());
                }
                if mounted.get() {
                    match keep {
                        Some(keep) => {
                            // Unmounted, its components' cells kept.
                            mounted.set(false);
                            let old = block.get();
                            let _ = me.keep_cells(rt, old.id(), keep.id());
                            me.sweep_kept(rt);
                            me.unmount(rt, inner, true);
                            old.dispose(rt);
                            let fresh = match outer {
                                Some(o) => rt.with_owner(o, |rt| rt.scope(|_| ()).0),
                                None => Ok(rt.scope(|_| ()).0),
                            };
                            if let Ok(fresh) = fresh {
                                block.set(fresh);
                            }
                        }
                        None => {
                            if !frozen.replace(true) {
                                let _ = rt.suspend_closed(block.get().id());
                            }
                            // Components in the content let go of their
                            // services too, and nested surfaces of theirs.
                            if !blocked.replace(true) {
                                me.block_services(rt, block.get().id(), true);
                            }
                        }
                    }
                }
                me.set_held(rt, token, false);
                if prev.is_some() {
                    me.route(rt, ec.scene, "hide", Vec::new(), None);
                }
            }
        };
        match open {
            None => show(rt, true),
            Some(memo) => {
                let is_open = move |rt: &Runtime| {
                    memo.get(rt)
                        .map(|o| matches!(o.value, PropValue::Bool(true)))
                };
                if let Ok(o) = rt.untrack(|rt| is_open(rt)) {
                    show(rt, o);
                }
                let effect = rt.effect(move |rt| {
                    let o = is_open(rt)?;
                    rt.untrack(|rt| show(rt, o));
                    Ok(())
                });
                let _ = rt.reads_from(effect.id(), &[memo.id()]);
                rt.set_name(effect.id(), "surface open");
            }
        }
    }

    /// (M6) `e`'s conditional ids (`when c { id: name }`): each names it
    /// while its condition holds, and lets go when the condition stops
    /// holding or `e` unmounts ([`Ctx::unmount`]). Where several
    /// elements' conditions hold, the last to start holding is named. Render
    /// reports each such element's box (`Prop::Watch`), so a value
    /// following `name.box` moves from one to the next.
    fn mount_aliases(
        self: &Rc<Self>,
        rt: &Runtime,
        e: &Element,
        env: &Rc<Env>,
        state: &Rc<NodeState>,
    ) {
        for c in e.children.iter() {
            let Node::When {
                cond,
                alias: Some(a),
                ..
            } = c
            else {
                continue;
            };
            let alias = env.node_state(rt, *a);
            state.claims.borrow_mut().push(alias.clone());
            // What is read through the name is measured on each element it
            // may name before the name moves there, so a value following
            // `name.box` travels from the last box rather than from zeros.
            // A name read only for its booleans measures nothing.
            if let Some(bits) = self.vm.prog.alias_watch.get(a).filter(|b| **b != 0) {
                self.vm.watch(state, *bits);
            }
            let (ctx, env, me, cond) = (self.clone(), env.clone(), state.clone(), *cond);
            let effect = rt.effect(move |rt| {
                let on = ctx.eval(rt, cond, &env)?.truthy();
                rt.untrack(|rt| alias.hold(rt, &me, on))
            });
            rt.set_name(effect.id(), "conditional id");
        }
    }

    /// The sources of each scene prop of `e`, in first-mention order:
    /// the base binding (the positional argument, a prop, a sub-prop),
    /// then each `when` in source order (later wins), poses, `set { }`
    /// and `play`.
    fn sources(
        self: &Rc<Self>,
        rt: &Runtime,
        e: &Element,
        env: &Rc<Env>,
    ) -> Vec<(SceneProp, Vec<Source>)> {
        let mut out: Vec<(SceneProp, Vec<Source>)> = Vec::new();
        let mut push = |p: SceneProp, s: Source| match out.iter_mut().find(|(q, _)| *q == p) {
            Some((_, v)) => v.push(s),
            None => out.push((p, vec![s])),
        };
        let add = |p: &Prop, cond: Option<ChunkId>, push: &mut dyn FnMut(SceneProp, Source)| {
            if let Some(sp) = p.prop {
                push(
                    sp,
                    Source {
                        cond,
                        value: SourceValue::Chunk(p.value, p.ty.clone()),
                        transition: p.transition,
                    },
                );
            }
            for s in &p.sub {
                if let Some(sp) = s.prop {
                    push(
                        sp,
                        Source {
                            cond,
                            value: SourceValue::Chunk(s.value, s.ty.clone()),
                            transition: None,
                        },
                    );
                }
            }
        };
        if let Some(a) = &e.arg {
            add(a, None, &mut push);
        }
        for p in &e.props {
            add(p, None, &mut push);
        }
        let mut sets: Vec<TokenDef> = Vec::new();
        for c in e.children.iter() {
            match c {
                Node::When { cond, props, .. } => {
                    for p in props {
                        add(p, Some(*cond), &mut push);
                    }
                }
                Node::Pose { kind, props } => {
                    let p = match kind {
                        PoseKind::Enter => SceneProp::Enter,
                        PoseKind::Exit => SceneProp::Exit,
                    };
                    push(
                        p,
                        Source {
                            cond: None,
                            value: SourceValue::Pose(props.clone()),
                            transition: None,
                        },
                    );
                }
                Node::Set(defs) => sets.extend(defs.iter().cloned()),
                Node::Play(c) => push(
                    SceneProp::Play,
                    Source {
                        cond: None,
                        value: SourceValue::Play(*c),
                        transition: None,
                    },
                ),
                _ => {}
            }
        }
        if matches!(e.kind, ElementKind::Builtin(NodeKind::Shader)) {
            self.shader_sources(rt, e, env, &mut push);
        }
        if !sets.is_empty() {
            push(
                SceneProp::Tokens,
                Source {
                    cond: None,
                    value: SourceValue::Tokens(sets),
                    transition: None,
                },
            );
        }
        if matches!(e.kind, ElementKind::Builtin(NodeKind::Canvas)) {
            for (p, sources) in out.iter_mut() {
                if *p != SceneProp::Draw {
                    continue;
                }
                for s in sources.iter_mut() {
                    if let SourceValue::Chunk(c, _) = s.value {
                        s.value = SourceValue::Draw(c, e.node);
                    }
                }
            }
        }
        // `exit` mirrors `enter` unless given (design.md, "Poses").
        let has_exit = out.iter().any(|(p, _)| *p == SceneProp::Exit);
        if !has_exit && let Some((_, enter)) = out.iter().find(|(p, _)| *p == SceneProp::Enter) {
            let mirrored = enter.clone();
            out.push((SceneProp::Exit, mirrored));
        }
        let surface = matches!(
            e.kind,
            ElementKind::Builtin(NodeKind::Panel | NodeKind::Osd)
        );
        if let Some(room) = self.shadow_room(&out, surface) {
            out.push((SceneProp::ShadowRoom, vec![room]));
        }
        out
    }

    /// (shadow-buffer) A node whose shadow or glow may change (one set in
    /// a `when`, a hover's lift, a bound one), or whose box casting one
    /// may change its size, tells render every value it may
    /// take (`Prop::ShadowRoom`): a panel's or OSD's buffer reserves their
    /// room from its first frame, so the first time one shows never
    /// resizes it. A node whose shadow and box are fixed sends nothing.
    /// A `surface` (a panel or OSD) whose `x` or `y` may change sends
    /// every value of them too: where the compositor would animate a
    /// margin (Hyprland) its moves are painted, in room its buffer
    /// reserves from its first frame.
    fn shadow_room(&self, out: &[(SceneProp, Vec<Source>)], surface: bool) -> Option<Source> {
        let prog = &self.vm.prog;
        let of = |p: SceneProp| out.iter().find(|(q, _)| *q == p).map(|(_, s)| s.as_slice());
        // Set in a `when`, or read from something that may change.
        let varies = |p: SceneProp| {
            of(p).is_some_and(|s| {
                s.iter().any(|s| {
                    s.cond.is_some()
                        || !matches!(s.value, SourceValue::Chunk(c, _) if prog.chunk(c).is_static())
                })
            })
        };
        let chunks = |p: SceneProp| -> Vec<(ChunkId, Ty)> {
            of(p)
                .unwrap_or_default()
                .iter()
                .filter_map(|s| match &s.value {
                    SourceValue::Chunk(c, ty) => Some((*c, ty.clone())),
                    _ => None,
                })
                .collect()
        };
        let (mut shadows, mut glows) = (chunks(SceneProp::Shadow), chunks(SceneProp::Glow));
        // A flow node's `x`/`y` are paint offsets, whose room is never
        // taken (a hover's lift moves its shadow, not the buffer).
        let moves = [SceneProp::Width, SceneProp::Height, SceneProp::Size]
            .into_iter()
            .any(varies);
        let cast = !(shadows.is_empty() && glows.is_empty())
            && (moves || varies(SceneProp::Shadow) || varies(SceneProp::Glow));
        if !cast {
            (shadows, glows) = (Vec::new(), Vec::new());
        }
        let placed = surface && [SceneProp::X, SceneProp::Y].into_iter().any(varies);
        let (xs, ys) = if placed {
            (chunks(SceneProp::X), chunks(SceneProp::Y))
        } else {
            (Vec::new(), Vec::new())
        };
        if !cast && !placed {
            return None;
        }
        Some(Source {
            cond: None,
            value: SourceValue::Room {
                shadows,
                glows,
                moves: moves && cast,
                xs,
                ys,
            },
            transition: None,
        })
    }

    /// A `shader` node's `Prop::Shader` (its checked file, by the path it
    /// names) and `Prop::Uniforms` (its `u_*` props: one value in the
    /// scene, each resolved and moving by itself, `pick_uniforms`).
    fn shader_sources(
        self: &Rc<Self>,
        rt: &Runtime,
        e: &Element,
        env: &Rc<Env>,
        push: &mut dyn FnMut(SceneProp, Source),
    ) {
        let whens = e.children.iter().filter_map(|c| match c {
            Node::When { cond, props, .. } => Some((Some(*cond), props)),
            _ => None,
        });
        for (cond, props) in std::iter::once((None, &e.props)).chain(whens) {
            let own: Vec<Prop> = props.iter().filter(is_uniform).cloned().collect();
            if !own.is_empty() {
                push(
                    SceneProp::Uniforms,
                    Source {
                        cond,
                        transition: None,
                        value: SourceValue::Uniforms(own),
                    },
                );
            }
        }
        // The path is a literal (the checker says so), so this reads
        // nothing reactive.
        let path = e
            .arg
            .as_ref()
            .and_then(|a| rt.untrack(|rt| self.eval(rt, a.value, env)).ok());
        if let Some(Value::Text(path)) = path
            && let Some(code) = self.vm.prog.shaders.get(&*path)
        {
            push(
                SceneProp::Shader,
                Source {
                    cond: None,
                    value: SourceValue::Shader(code.clone()),
                    transition: None,
                },
            );
        }
    }

    /// The values of a shader's `u_…` props, sorted by name.
    fn uniforms<'p>(
        self: &Rc<Self>,
        rt: &Runtime,
        props: impl Iterator<Item = &'p Prop>,
        env: &Rc<Env>,
    ) -> Result<Vec<(String, PropValue)>, Error> {
        let mut entries = Vec::new();
        for p in props {
            put(&mut entries, &p.name, self.uniform(rt, p, env)?);
        }
        Ok(entries)
    }

    /// The value of a shader's `u_…` prop `p`.
    fn uniform(self: &Rc<Self>, rt: &Runtime, p: &Prop, env: &Rc<Env>) -> Result<PropValue, Error> {
        let v = self.eval(rt, p.value, env)?;
        Ok(match convert::prop_value(&self.vm.prog.types, &p.ty, &v) {
            // A length reaches the GPU × the surface's scale (the
            // shader ABI): render must know it is one.
            PropValue::Number(n) if p.ty == Ty::LENGTH => {
                PropValue::Length(strand_scene::Length::Px(n))
            }
            v => v,
        })
    }

    /// (uniform-moves) A shader's `u_…` props, each as any prop is: from
    /// the last of `sources` that `holds` and sets it, with that one's
    /// `~`. Names in `boot` those that read a place or size not laid out yet.
    fn pick_uniforms(
        self: &Rc<Self>,
        rt: &Runtime,
        sources: &[Source],
        env: &Rc<Env>,
        holds: impl Fn(&Runtime, usize, ChunkId) -> Result<bool, Error>,
        boot: &super::emit::BootRead,
    ) -> Result<PropOut, Error> {
        use crate::vm::builtins::{reads_boot_box, reads_unlaid};
        let mut all: Vec<(String, PropValue)> = Vec::new();
        let (mut moves, mut unlaid) = (Vec::new(), Vec::new());
        for (i, s) in sources.iter().enumerate().rev() {
            let SourceValue::Uniforms(props) = &s.value else {
                continue;
            };
            let (on, read) = reads_boot_box(|| s.cond.map_or(Ok(true), |c| holds(rt, i, c)));
            let on = on?;
            for p in props {
                let mut read = read;
                if on && !all.iter().any(|(n, _)| *n == p.name) {
                    let (v, own) = reads_unlaid(|| self.uniform(rt, p, env));
                    read |= own;
                    put(&mut all, &p.name, v?);
                    if let Some(t) = p.transition {
                        put(&mut moves, &p.name, self.curve(rt, t, env));
                    }
                }
                if read {
                    unlaid.push(p.name.clone());
                }
            }
        }
        boot.uniforms.replace(unlaid);
        Ok(PropOut {
            value: PropValue::Uniforms(all),
            source: 0,
            transition: match moves.is_empty() {
                true => Transition::Default,
                false => Transition::Uniforms(moves),
            },
            node: None,
        })
    }

    /// The transition a `~` gives, read with the value it goes with, so
    /// one that depends on state (`~ (open ? 160ms : 1s)`) gives the
    /// change that switched it its new one. One that fails to evaluate is
    /// the default.
    fn curve(self: &Rc<Self>, rt: &Runtime, t: ChunkId, env: &Rc<Env>) -> Transition {
        self.eval(rt, t, env)
            .map(|v| convert::transition(&self.vm.prog.types, &v))
            .unwrap_or_default()
    }

    fn source_value(
        self: &Rc<Self>,
        rt: &Runtime,
        prop: SceneProp,
        s: &SourceValue,
        env: &Rc<Env>,
    ) -> Result<(PropValue, Option<Rc<NodeState>>), Error> {
        let types = &self.vm.prog.types;
        let value = match s {
            SourceValue::Chunk(c, ty) => {
                let v = self.eval(rt, *c, env)?;
                let value = convert::prop_value_for(types, prop, ty, &v);
                // An element named (`nav: results`): which node it is goes
                // to render at the tick's end ([`Ctx::node_props`]).
                if let Value::Node(n) = v
                    && matches!(value, PropValue::Node(_) | PropValue::Unset)
                {
                    return Ok((value, Some(n)));
                }
                value
            }
            SourceValue::Pose(props) => {
                let mut pose = Vec::new();
                for p in props {
                    if let Some(sp) = p.prop {
                        let v = self.eval(rt, p.value, env)?;
                        pose.push((sp, convert::prop_value_for(types, sp, &p.ty, &v)));
                    }
                }
                // (uniform-moves) A shader's, which render lays over the
                // node's own.
                let uniforms = self.uniforms(rt, props.iter().filter(is_uniform), env)?;
                if !uniforms.is_empty() {
                    pose.push((SceneProp::Uniforms, PropValue::Uniforms(uniforms)));
                }
                PropValue::Pose(pose)
            }
            SourceValue::Tokens(defs) => {
                let mut t = TokenTable::default();
                for d in defs {
                    let v = self.eval(rt, d.value, env)?;
                    convert::token_entry(types, &mut t, &d.path, &d.ty, &v);
                }
                PropValue::Tokens(Box::new(t))
            }
            SourceValue::Draw(c, idx) => {
                let f = self.eval(rt, *c, env)?;
                let st = env.node_state(rt, *idx);
                // Read like `self.width`: render reports the size.
                self.vm.watch(&st, crate::vm::value::NodeState::WATCH_SIZE);
                let (w, h) = (st.width.get(rt)?, st.height.get(rt)?);
                let canvas = self
                    .vm
                    .types()
                    .find_schema_record("Canvas")
                    .map_or(Value::Null, |r| Value::record(r, vec![w, h]));
                let (out, ops) = self.vm.record_canvas(|| self.vm.call(rt, &f, vec![canvas]));
                out?;
                PropValue::DrawList(Arc::from(ops))
            }
            SourceValue::Uniforms(props) => {
                PropValue::Uniforms(self.uniforms(rt, props.iter(), env)?)
            }
            SourceValue::Shader(code) => PropValue::Shader(code.clone()),
            SourceValue::Room {
                shadows,
                glows,
                moves,
                xs,
                ys,
            } => {
                // A value that fails here (it reads what only its `when`
                // makes valid) reserves nothing; the prop's own binding
                // reports its errors.
                let each = |p: SceneProp, chunks: &[(ChunkId, Ty)]| {
                    chunks
                        .iter()
                        .filter_map(|(c, ty)| {
                            let v = self.eval(rt, *c, env).ok()?;
                            Some(convert::prop_value_for(types, p, ty, &v))
                        })
                        .filter(|v| !matches!(v, PropValue::Unset))
                        .collect::<Vec<_>>()
                };
                PropValue::List(vec![
                    PropValue::List(each(SceneProp::Shadow, shadows)),
                    PropValue::List(each(SceneProp::Glow, glows)),
                    PropValue::Bool(*moves),
                    PropValue::List(each(SceneProp::X, xs)),
                    PropValue::List(each(SceneProp::Y, ys)),
                ])
            }
            SourceValue::Play(c) => match self.eval(rt, *c, env)? {
                Value::Keyframes(d) => self.keyframes(rt, d, 0)?,
                _ => PropValue::Unset,
            },
        };
        Ok((value, None))
    }

    /// One watched memo per scene prop: the last `when` that holds wins,
    /// else the base binding, else unset.
    #[allow(clippy::too_many_arguments)]
    fn bind_prop(
        self: &Rc<Self>,
        rt: &Runtime,
        id: strand_scene::NodeId,
        prop: SceneProp,
        sources: Vec<Source>,
        env: &Rc<Env>,
        kind: NodeKind,
        at: (crate::source::FileId, crate::syntax::Span),
    ) {
        let sources = Rc::new(sources);
        let (ctx, e, srcs) = (self.clone(), env.clone(), sources.clone());
        // Which `when` held last time: a container query (a condition on
        // a laid-out size, `self.width < 300`) that held keeps holding
        // while it would hold 4 px either way, so it cannot flicker.
        let held: Rc<RefCell<Vec<bool>>> = Rc::new(RefCell::new(vec![false; sources.len()]));
        // A `lock`'s `open` is held true while the session is locked
        // (`lock.rs`).
        let lock_open = (kind == NodeKind::Lock && prop == SceneProp::Open).then(|| self.clone());
        let drag = prop == SceneProp::Drag;
        // An `image`'s, `svg`'s or `lottie`'s relative file goes to render
        // under the config directory (spec.md 6.1): render reads the path
        // it is handed, and the process's directory is not the config's.
        let media = prop == SceneProp::Source && crate::check::assets::KINDS.contains(&kind.name());
        let base = media.then(|| self.storage.config_dir.clone()).flatten();
        // (M6) The file it draws, while it is bound, for the watcher
        // ([`Instance::asset_files`]): a slot of its own, so a reload
        // binding the same node again is not undone by the old binding's
        // cleanup.
        let asset = media.then(|| Rc::new(()));
        if let Some(slot) = &asset {
            let weak = Rc::downgrade(self);
            let slot = slot.clone();
            rt.on_cleanup(move || {
                if let Some(ctx) = weak.upgrade() {
                    ctx.set_asset(&slot, None);
                }
            });
        }
        if drag {
            // The source's value goes with its node.
            let weak = Rc::downgrade(self);
            rt.on_cleanup(move || {
                if let Some(ctx) = weak.upgrade() {
                    ctx.drags.borrow_mut().remove(&id);
                }
            });
        }
        let boot: Rc<super::emit::BootRead> = Rc::default();
        let boot_in = boot.clone();
        let pick = move |rt: &Runtime| -> Result<PropOut, strand_core::Error> {
            // Whether the condition `c` of source `i` holds.
            let holds = |rt: &Runtime, i: usize, c: ChunkId| -> Result<bool, strand_core::Error> {
                let (v, query) = crate::vm::builtins::layout_query(0.0, || ctx.eval(rt, c, &e));
                let mut on = v?.truthy();
                let was = held.borrow().get(i).copied().unwrap_or(false);
                if !on && query.read && was {
                    for bias in [-QUERY_HYSTERESIS, QUERY_HYSTERESIS] {
                        let (v, _) =
                            crate::vm::builtins::layout_query(bias, || ctx.eval(rt, c, &e));
                        if v?.truthy() {
                            on = true;
                            break;
                        }
                    }
                }
                // A size not laid out yet (boot's 0) seeds nothing: a
                // container that first lays out at 301 px shows the
                // same variant as one that grew to it.
                if let Some(h) = held.borrow_mut().get_mut(i) {
                    *h = on && !query.boot_value;
                }
                Ok(on)
            };
            if prop == SceneProp::Uniforms {
                return ctx.pick_uniforms(rt, &srcs, &e, holds, &boot_in);
            }
            for (i, s) in srcs.iter().enumerate().rev() {
                if let Some(c) = s.cond
                    && !holds(rt, i, c)?
                {
                    continue;
                }
                // A `drag:` source goes to render as its value's type
                // name (what `on drop` targets accept); the value stays
                // here for the drop to deliver.
                if let (true, SourceValue::Chunk(c, _)) = (drag, &s.value) {
                    let v = ctx.eval(rt, *c, &e)?;
                    let types = &ctx.vm.prog.types;
                    let name = PropValue::Keyword(drag_type(types, &v));
                    // (M4) With what other programs get when the
                    // compositor carries it out (`strand_scene::drag_export`),
                    // and (M5) the value's identity last, so a drop can
                    // leave out another list's copy of it
                    // (`drag_identity`).
                    let mut items = drag_export(types, &v).unwrap_or_default();
                    items.insert(0, name);
                    items.push(PropValue::List(vec![PropValue::Text(drag_identity(
                        types, &v,
                    ))]));
                    let value = PropValue::List(items);
                    ctx.drags.borrow_mut().insert(id, v);
                    return Ok(PropOut {
                        value,
                        source: i,
                        transition: Transition::Default,
                        node: None,
                    });
                }
                let (value, node) = ctx.source_value(rt, prop, &s.value, &e)?;
                let value = match (value, &base) {
                    (PropValue::Text(t), Some(dir)) => PropValue::Text(
                        crate::check::assets::local_source(kind.name(), &t, dir).unwrap_or(t),
                    ),
                    (v, _) => v,
                };
                let transition = s
                    .transition
                    .map_or(Transition::Default, |t| ctx.curve(rt, t, &e));
                return Ok(PropOut {
                    value,
                    source: i,
                    transition,
                    node,
                });
            }
            if drag {
                ctx.drags.borrow_mut().remove(&id);
            }
            Ok(PropOut {
                value: PropValue::Unset,
                source: 0,
                transition: Transition::Default,
                node: None,
            })
        };
        let boot_in = boot.clone();
        let assets = asset.map(|slot| (slot, self.clone()));
        let memo = rt.memo(move |rt| {
            let (out, read) = crate::vm::builtins::reads_boot_box(|| pick(rt));
            boot_in.now.set(read);
            let out = out?;
            if let Some((slot, ctx)) = &assets {
                let file = match &out.value {
                    PropValue::Text(t) if crate::check::assets::is_local(kind.name(), t) => {
                        crate::check::assets::file_of(t, None)
                    }
                    _ => None,
                };
                ctx.set_asset(slot, file);
            }
            Ok(match &lock_open {
                Some(ctx) => ctx.hold_lock_open(rt, out),
                None => out,
            })
        });
        let what: Rc<str> = format!("{}.{}", kind.name(), prop.name()).into();
        rt.set_name(memo.id(), &*what);
        let mut chunks = Vec::new();
        for s in sources.iter() {
            chunks.extend(s.cond);
            match &s.value {
                SourceValue::Chunk(c, _) | SourceValue::Play(c) => chunks.push(*c),
                SourceValue::Pose(props) => chunks.extend(props.iter().map(|p| p.value)),
                SourceValue::Tokens(defs) => chunks.extend(defs.iter().map(|d| d.value)),
                SourceValue::Uniforms(props) => chunks.extend(props.iter().map(|p| p.value)),
                SourceValue::Shader(_) => {}
                SourceValue::Draw(c, _) => chunks.push(*c),
                SourceValue::Room {
                    shadows,
                    glows,
                    xs,
                    ys,
                    ..
                } => {
                    chunks.extend(
                        shadows
                            .iter()
                            .chain(glows)
                            .chain(xs)
                            .chain(ys)
                            .map(|(c, _)| *c),
                    );
                }
            }
        }
        self.declare_reads(rt, memo.id(), &chunks, env, &[]);
        let site = Rc::new(super::Site {
            what,
            file: at.0,
            span: at.1,
            node: Some(id),
            component: env.component,
            scope: env.fault_scope(),
            reported: Default::default(),
        });
        match memo.get_untracked(rt) {
            Ok(out) => {
                // A node named, mounted or not, is set at the tick's end,
                // as it is then.
                let named = out.node.is_some();
                self.name_node(id, prop, out.node);
                if !named {
                    let t = boot.transition(out.transition);
                    self.em.borrow_mut().set(id, prop, out.value, t);
                }
            }
            Err(e) => {
                let err = self.located_at(&site, memo.id(), e);
                self.errors.borrow_mut().push(err);
            }
        }
        if rt.watch(memo.id()).is_ok() {
            let mut em = self.em.borrow_mut();
            em.bindings.insert(
                memo.id(),
                Binding {
                    scene: id,
                    prop,
                    memo,
                    site,
                    boot,
                },
            );
            if let Some(entry) = em.nodes.get_mut(&id) {
                entry.bindings.push(memo.id());
            }
        }
        if prop == SceneProp::SelectedIndex && kind == NodeKind::List {
            let state = self.em.borrow().nodes.get(&id).map(|e| e.state.clone());
            if let Some(state) = state {
                read_start(rt, memo, &state);
            }
        }
    }

    /// (M6) Binds `id`'s `open` to its node's `shown` (a `trigger: hover`
    /// popup's, which the router writes through [`Instance::write`]), as
    /// [`Ctx::bind_prop`] binds a prop to its sources: the surface's body
    /// mounts while it is true.
    ///
    /// [`Instance::write`]: crate::instantiate::Instance::write
    fn bind_shown(
        self: &Rc<Self>,
        rt: &Runtime,
        id: strand_scene::NodeId,
        state: &Rc<crate::vm::value::NodeState>,
        env: &Rc<Env>,
        at: (crate::source::FileId, crate::syntax::Span),
    ) {
        let shown = state.open;
        let memo = rt.memo(move |rt| {
            Ok(PropOut {
                value: PropValue::Bool(shown.get(rt)?),
                source: 0,
                transition: Transition::Instant,
                node: None,
            })
        });
        let _ = rt.reads_from(memo.id(), &[shown.id()]);
        let what: Rc<str> = "popup.open".into();
        rt.set_name(memo.id(), &*what);
        let site = Rc::new(super::Site {
            what,
            file: at.0,
            span: at.1,
            node: Some(id),
            component: env.component,
            scope: env.fault_scope(),
            reported: Default::default(),
        });
        if let Ok(out) = memo.get_untracked(rt) {
            self.em
                .borrow_mut()
                .set(id, SceneProp::Open, out.value, Transition::Instant);
        }
        if rt.watch(memo.id()).is_ok() {
            let mut em = self.em.borrow_mut();
            em.bindings.insert(
                memo.id(),
                Binding {
                    scene: id,
                    prop: SceneProp::Open,
                    memo,
                    site,
                    boot: Default::default(),
                },
            );
            if let Some(entry) = em.nodes.get_mut(&id) {
                entry.bindings.push(memo.id());
            }
        }
    }

    /// (history) A `graph` whose value is a kept series: its
    /// [`SceneProp::Backlog`], the series' history now, again each time
    /// the history gains a point while this scope is live.
    fn bind_backlog(
        self: &Rc<Self>,
        rt: &Runtime,
        id: strand_scene::NodeId,
        e: &Element,
        env: &Rc<Env>,
    ) {
        let Some(value) = e
            .arg
            .iter()
            .chain(&e.props)
            .find(|p| p.prop == Some(SceneProp::Value))
        else {
            return;
        };
        let history = self.history.borrow().clone();
        let Some((key, span)) = history.key_of(value.value) else {
            return;
        };
        let version = history.version(&key);
        let memo = rt.memo(move |rt| {
            Ok(PropOut {
                value: history.backlog(rt, &key, span),
                source: 0,
                transition: Transition::Instant,
                node: None,
            })
        });
        let _ = rt.reads_from(memo.id(), &version.into_iter().collect::<Vec<_>>());
        let what: Rc<str> = "graph.backlog".into();
        rt.set_name(memo.id(), &*what);
        let site = Rc::new(super::Site {
            what,
            file: e.file,
            span: e.span,
            node: Some(id),
            component: env.component,
            scope: env.fault_scope(),
            reported: Default::default(),
        });
        if let Ok(out) = memo.get_untracked(rt) {
            self.em
                .borrow_mut()
                .set(id, SceneProp::Backlog, out.value, Transition::Instant);
        }
        if rt.watch(memo.id()).is_ok() {
            let mut em = self.em.borrow_mut();
            em.bindings.insert(
                memo.id(),
                Binding {
                    scene: id,
                    prop: SceneProp::Backlog,
                    memo,
                    site,
                    boot: Default::default(),
                },
            );
            if let Some(entry) = em.nodes.get_mut(&id) {
                entry.bindings.push(memo.id());
            }
        }
    }

    // -----------------------------------------------------------------------
    // Structure

    /// `if`/`else` (`two`: the selector is a condition) and `match` (the
    /// selector gives an arm index): mounts the chosen branch now and
    /// swaps branches when the selector changes. A swapped-out branch is
    /// removed (render plays its `exit`) and its scope disposed.
    #[allow(clippy::too_many_arguments)]
    fn mount_switch(
        self: &Rc<Self>,
        rt: &Runtime,
        selector: ChunkId,
        branches: Vec<Arc<Vec<Node>>>,
        two: bool,
        env: &Rc<Env>,
        parent: FragId,
        at: (crate::source::FileId, crate::syntax::Span),
    ) {
        // Its place in the instance tree (`i12`: an `if`, `m3`: a `match`).
        let tag = format!("{}{}", if two { "i" } else { "m" }, self.sid(at.0, at.1));
        let (ctx, e) = (self.clone(), env.clone());
        let pick: Pick = Rc::new(move |rt: &Runtime| -> Result<Option<usize>, Error> {
            let v = ctx.eval(rt, selector, &e)?;
            Ok(if two {
                Some(if v.truthy() { 0 } else { 1 })
            } else {
                v.as_f64().map(|i| i as usize)
            })
        });
        let what = format!(
            "{} in {}",
            if two { "if" } else { "match" },
            self.module_of(at.0)
        );
        let branches = Switch {
            pick,
            branches,
            declare: true,
            tag,
            what,
            reads: (vec![selector], Vec::new()),
            at,
            page: None,
        };
        self.mount_branches(rt, branches, env, parent);
    }

    /// A `page` or a `tooltip`, mounted only while it is shown (the
    /// schema's `on_demand`): a page while its name is its `pages`'
    /// `current`, a tooltip while the element it sits in is hovered.
    /// Hidden, it is unmounted: its nodes leave the scene and what they
    /// read stops being read. Its `state`s belong to the enclosing scope,
    /// so they are kept, as a closed popup keeps its own.
    fn mount_on_demand(self: &Rc<Self>, rt: &Runtime, e: &Element, env: &Rc<Env>, parent: FragId) {
        let ElementKind::Builtin(kind) = e.kind else {
            return;
        };
        // The element it sits in (through any `if`, `match` or `for`).
        let host = {
            let em = self.em.borrow();
            em.scene_at(parent).and_then(|h| {
                let n = em.nodes.get(&h)?;
                let current = n.bindings.iter().find_map(|b| {
                    em.bindings
                        .get(b)
                        .filter(|b| b.prop == SceneProp::Current)
                        .map(|b| b.memo)
                });
                Some((h, n.kind, n.state.clone(), current))
            })
        };
        let Some((host, host_kind, host_state, current)) = host else {
            return;
        };
        let (pick, reads): (Pick, (Vec<ChunkId>, Vec<strand_core::NodeId>)) = match kind {
            NodeKind::Tooltip => {
                let hover = host_state.hover;
                (
                    Rc::new(move |rt: &Runtime| Ok(hover.get(rt)?.then_some(0))),
                    (Vec::new(), vec![hover.id()]),
                )
            }
            NodeKind::Page => {
                // A page outside `pages`, or `pages` with no `current`,
                // shows nothing.
                let (Some(current), NodeKind::Pages, Some(name)) =
                    (current, host_kind, e.arg.as_ref())
                else {
                    return;
                };
                let (ctx, env2, chunk, ty) =
                    (self.clone(), env.clone(), name.value, name.ty.clone());
                (
                    Rc::new(move |rt: &Runtime| {
                        let shown = current.get(rt)?.value;
                        let v = ctx.eval(rt, chunk, &env2)?;
                        let name = convert::prop_value_for(
                            &ctx.vm.prog.types,
                            SceneProp::Current,
                            &ty,
                            &v,
                        );
                        Ok((shown == name).then_some(0))
                    }),
                    (vec![chunk], vec![current.id()]),
                )
            }
            _ => return,
        };
        let sid = self.sid(e.file, e.span);
        let branches = Switch {
            pick,
            branches: vec![Arc::new(vec![Node::Element(e.clone())])],
            declare: false,
            tag: format!("d{sid}"),
            what: format!("{} in {}", kind.name(), self.module_of(e.file)),
            reads,
            at: (e.file, e.span),
            page: (kind == NodeKind::Page).then_some(host),
        };
        self.mount_branches(rt, branches, env, parent);
    }

    /// The `row_first` a `pages` gets as its page `token` (switch
    /// fragment `frag`) is shown: the last one's, one more when the page
    /// comes after the one shown before it, one less when before, 0 for
    /// the first page shown.
    fn page_order(&self, pages: strand_scene::NodeId, token: u64, frag: FragId) -> f32 {
        let em = self.em.borrow();
        let path = frag_path(&em, frag);
        let mut po = self.pages.borrow_mut();
        let order = match po.shown.get(&pages) {
            None => 0.0,
            Some((t, _, v)) if *t == token => *v,
            Some((t, was, v)) => {
                // The last page where it is now, or where it was if it
                // has gone.
                let old = po
                    .live
                    .get(t)
                    .map_or_else(|| was.clone(), |f| frag_path(&em, *f));
                match path.cmp(&old) {
                    std::cmp::Ordering::Greater => v + 1.0,
                    std::cmp::Ordering::Less => v - 1.0,
                    std::cmp::Ordering::Equal => *v,
                }
            }
        };
        po.shown.insert(pages, (token, path, order));
        po.shown.retain(|p, _| em.nodes.contains_key(p));
        order
    }

    /// Mounts the branch `pick` chooses now, and swaps branches when it
    /// changes. A swapped-out branch is removed (render plays its
    /// `exit`) and its scope disposed.
    fn mount_branches(self: &Rc<Self>, rt: &Runtime, s: Switch, env: &Rc<Env>, parent: FragId) {
        let Switch {
            pick,
            branches,
            declare,
            tag,
            what,
            reads,
            at,
            page,
        } = s;
        let frag = self.em.borrow_mut().new_frag(Some(parent), None);
        let (block, ()) = rt.scope(|_| ());
        // A page: its place among its `pages`' pages, while it is mounted.
        let token = page.map(|_| {
            let mut po = self.pages.borrow_mut();
            po.next += 1;
            let token = po.next;
            po.live.insert(token, frag);
            let me = Rc::downgrade(self);
            let _ = rt.with_owner(block.id(), |rt| {
                rt.on_cleanup(move || {
                    if let Some(me) = me.upgrade() {
                        me.pages.borrow_mut().live.remove(&token);
                    }
                })
            });
            token
        });
        let current: Rc<Cell<Option<Option<usize>>>> = Rc::new(Cell::new(None));
        let branches = Rc::new(branches);
        let show = {
            let (ctx, env, branches) = (self.clone(), env.clone(), branches.clone());
            Rc::new(move |rt: &Runtime, which: Option<usize>| {
                ctx.unmount(rt, frag, true);
                // A page shown: its `pages` slides by its place.
                if let (Some(pages), Some(token), Some(_)) = (page, token, which) {
                    let order = ctx.page_order(pages, token, frag);
                    ctx.em.borrow_mut().set(
                        pages,
                        SceneProp::RowFirst,
                        PropValue::Number(order),
                        Transition::Instant,
                    );
                }
                if let Some(nodes) = which.and_then(|i| branches.get(i)).cloned() {
                    // The branch's own `let`s and `state`s live while it
                    // is mounted.
                    let benv = Env::child(&env, Arc::default(), None, None);
                    benv.set_ident(format!("{}/{tag}.{}", env.ident(), which.unwrap_or(0)));
                    let _ = rt.with_owner(block.id(), |rt| {
                        ctx.mount_block(rt, frag, None, |ctx, rt, f| {
                            benv.set_owner(rt.current_owner());
                            ctx.note_env(&benv);
                            if declare {
                                ctx.declare(rt, &nodes, &benv);
                                ctx.mount_nodes(rt, &nodes, &benv, f, None);
                            } else {
                                // The on-demand element itself.
                                for n in nodes.iter() {
                                    if let Node::Element(e) = n {
                                        ctx.mount_element(rt, e, &benv, f, Vec::new());
                                    }
                                }
                            }
                        });
                    });
                }
            })
        };
        // A failing first pick is not reported here: the effect below
        // runs it again in this flush and reports it, located.
        if let Ok(which) = rt.untrack(|rt| pick(rt)) {
            show(rt, which);
            current.set(Some(which));
        }
        let env2 = env.clone();
        let pick = Rc::new(pick);
        let picks = pick.clone();
        let _ = rt.with_owner(block.id(), |rt| {
            let effect = rt.effect(move |rt| {
                let which = pick(rt)?;
                if current.get() != Some(which) {
                    rt.untrack(|rt| show(rt, which));
                    current.set(Some(which));
                }
                Ok(())
            });
            rt.set_name(effect.id(), what.as_str());
            self.declare_reads(rt, effect.id(), &reads.0, &env2, &reads.1);
            self.site(rt, effect.id(), what, at.0, at.1, &env2, None);
            self.probe(rt, effect.id(), move |rt| picks(rt).is_ok());
        });
    }

    /// A keyed list of instances: `for` items and per-monitor bars. Items
    /// keep their identity (and state) by key; inserts, removes and moves
    /// are applied as they come, so only the changed items touch the
    /// scene, and each item's value is its own cell, so changing one item
    /// re-runs that item's bindings only. With `park`, an item that leaves
    /// is taken off the scene but kept, frozen, until it comes back (state
    /// and all) or is forgotten ([`Instance::forget_screen`]).
    fn mount_keyed(self: &Rc<Self>, rt: &Runtime, parent: FragId, env: &Rc<Env>, k: Keyed) {
        let Keyed {
            source,
            binding,
            owned,
            item,
            what,
            at,
            park,
            reads,
            tag,
            window,
        } = k;
        let prefix: Rc<str> = format!("{}/{tag}", env.ident()).into();
        let frag = {
            let mut em = self.em.borrow_mut();
            let frag = em.new_frag(Some(parent), None);
            // (M5) A `for`'s items are rows of the node they sit in
            // (`Prop::NotRow` marks that node's other content); parked
            // per-monitor bars are surfaces.
            if !park && let Some(f) = em.frag_mut(frag) {
                f.rows = true;
            }
            frag
        };
        let (block, ()) = rt.scope(|_| ());
        let list_id: Cell<Option<strand_core::NodeId>> = Cell::new(None);
        let Ok(read) = rt.with_owner(block.id(), |rt| -> ReadDiffs {
            match source {
                ListSource::Memo(list) => {
                    let keyed =
                        rt.keyed_memo(|t: &(ValueKey, Value)| t.0.clone(), move |rt| list(rt));
                    rt.set_name(keyed.id(), what.as_str());
                    self.declare_reads(rt, keyed.id(), &reads.0, env, &reads.1);
                    self.site(rt, keyed.id(), what.as_str(), at.0, at.1, env, None);
                    let kid = keyed.id();
                    list_id.set(Some(kid));
                    Rc::new(move |rt: &Runtime, since: Option<u64>| {
                        let snap = keyed.snapshot(rt)?;
                        if since == Some(snap.version()) {
                            return Ok(None);
                        }
                        let diffs = snap
                            .diffs_or_reset(since)
                            .into_iter()
                            .map(strip_key)
                            .collect();
                        Ok(Some((snap.version(), diffs)))
                    })
                }
                ListSource::Derived(view) => {
                    list_id.set(Some(view.id()));
                    self.site(rt, view.id(), what.as_str(), at.0, at.1, env, None);
                    Rc::new(move |rt: &Runtime, since: Option<u64>| {
                        let snap = view.snapshot(rt)?;
                        if since == Some(snap.version()) {
                            return Ok(None);
                        }
                        Ok(Some((snap.version(), snap.diffs_or_reset(since))))
                    })
                }
                ListSource::Keyed(cell) => {
                    list_id.set(Some(cell.id()));
                    Rc::new(move |rt: &Runtime, since: Option<u64>| {
                        let snap = cell.snapshot(rt)?;
                        if since == Some(snap.version()) {
                            return Ok(None);
                        }
                        Ok(Some((snap.version(), snap.diffs_or_reset(since))))
                    })
                }
            }
        }) else {
            return;
        };
        let items: Rc<RefCell<Vec<Item>>> = Rc::default();
        let parked: Rc<RefCell<HashMap<ValueKey, Item>>> = Rc::default();
        let version: Rc<Cell<Option<u64>>> = Rc::default();
        let mount_item = {
            let (ctx, env, owned, item) = (self.clone(), env.clone(), owned.clone(), item.clone());
            let prefix = prefix.clone();
            Rc::new(
                move |rt: &Runtime, at: usize, key: ValueKey, value: Value| -> Item {
                    let item_env = Env::child(&env, owned.clone(), None, None);
                    let shown = key.0.show(&ctx.vm.prog.types);
                    item_env.set_ident(format!("{prefix}[{shown}]"));
                    item_env.set_instance(shown);
                    let (ctx2, ie) = (ctx.clone(), item_env.clone());
                    let item = item.clone();
                    let cell: Rc<Cell<Option<strand_core::Signal<Value>>>> = Rc::default();
                    let c2 = cell.clone();
                    let f = rt
                        .with_owner(block.id(), |rt| {
                            ctx.mount_block(rt, frag, Some(at), |ctx, rt, f| {
                                ie.set_owner(rt.current_owner());
                                ctx.note_env(&ie);
                                let value_cell = rt.signal(value.clone());
                                c2.set(Some(value_cell));
                                if let Some(b) = binding {
                                    ie.bind_local(b, Slot::Signal(value_cell));
                                }
                                item(&ctx2, rt, &ie, f, &value);
                            })
                        })
                        .unwrap_or(frag);
                    Item {
                        key,
                        frag: f,
                        cell: cell.get(),
                    }
                },
            )
        };
        let set_value = |rt: &Runtime, it: &Item, v: Value| {
            if let Some(c) = it.cell {
                let _ = c.set(rt, v);
            }
        };
        // An item that leaves: unmounted, or (`park`) taken off the scene
        // and frozen.
        let ident_of = {
            let (ctx, prefix) = (self.clone(), prefix.clone());
            move |key: &ValueKey| -> Rc<str> {
                format!("{prefix}[{}]", key.0.show(&ctx.vm.prog.types)).into()
            }
        };
        let leave = {
            let (ctx, parked) = (self.clone(), parked.clone());
            let ident_of = ident_of.clone();
            Rc::new(move |rt: &Runtime, it: Item| {
                if !park {
                    ctx.unmount(rt, it.frag, false);
                    return;
                }
                ctx.parked.borrow_mut().insert(ident_of(&it.key));
                let scope = ctx.em.borrow_mut().park(it.frag);
                if let Some(s) = scope {
                    ctx.block_services(rt, s.id(), true);
                    let _ = rt.suspend(s.id());
                }
                parked.borrow_mut().insert(it.key.clone(), it);
            })
        };
        // An item that arrives: a parked one comes back, else a new one.
        let arrive = {
            let (ctx, parked, mount_item) = (self.clone(), parked.clone(), mount_item.clone());
            let ident_of = ident_of.clone();
            Rc::new(
                move |rt: &Runtime, at: usize, key: ValueKey, value: Value| -> Item {
                    let back = parked.borrow_mut().remove(&key);
                    if park {
                        ctx.parked.borrow_mut().remove(&ident_of(&key));
                    }
                    match back {
                        Some(it) => {
                            let scope = ctx.em.borrow_mut().unpark(it.frag, at);
                            set_value(rt, &it, value);
                            if let Some(s) = scope {
                                ctx.block_services(rt, s.id(), false);
                                rt.resume(s.id());
                            }
                            it
                        }
                        None => mount_item(rt, at, key, value),
                    }
                },
            )
        };
        if park {
            let (ctx, parked) = (self.clone(), parked.clone());
            let ident_of = ident_of.clone();
            let forget: Rc<super::Forget> = Rc::new(move |rt: &Runtime, key: &Value| {
                let ident = ident_of(&ValueKey(key.clone()));
                ctx.parked.borrow_mut().remove(&ident);
                // Cells a reload kept for it go too.
                let pending: Vec<Rc<str>> = ctx
                    .pending
                    .borrow()
                    .keys()
                    .filter(|k| k.starts_with(&*ident))
                    .cloned()
                    .collect();
                for k in pending {
                    let rec = ctx.pending.borrow_mut().remove(&k);
                    if let Some(rec) = rec {
                        rec.0.dispose(rt);
                    }
                }
                let gone = parked.borrow_mut().remove(&ValueKey(key.clone()));
                match gone {
                    Some(it) => {
                        ctx.unmount(rt, it.frag, false);
                        true
                    }
                    None => false,
                }
            });
            self.forgetters.borrow_mut().push(Rc::downgrade(&forget));
            // The list's scope keeps its forgetter alive.
            rt.on_cleanup(move || drop(forget));
        }
        // Every key the data has (a windowed list mounts only some), for
        // its sweeper: a closed popup's kept cells of rows whose key is
        // not among them are disposed when a popup closes, and so are
        // those a reload left waiting in `pending`.
        let live: Rc<RefCell<std::collections::HashSet<ValueKey>>> = Rc::default();
        if !park {
            let (ctx, live, prefix) = (self.clone(), live.clone(), prefix.clone());
            let sweep: Rc<super::Sweep> = Rc::new(move |rt: &Runtime| {
                let start = format!("{prefix}[");
                let (gone, waiting): (Vec<strand_core::Scope>, Vec<Rc<str>>) = {
                    let closed = ctx.closed.borrow();
                    let pending = ctx.pending.borrow();
                    let mine: Vec<&Rc<str>> =
                        closed.iter().filter(|k| k.starts_with(&start)).collect();
                    let waits: Vec<&Rc<str>> =
                        pending.keys().filter(|k| k.starts_with(&start)).collect();
                    if mine.is_empty() && waits.is_empty() {
                        return;
                    }
                    let rows: Vec<String> = live
                        .borrow()
                        .iter()
                        .map(|k| format!("{prefix}[{}]", k.0.show(&ctx.vm.prog.types)))
                        .collect();
                    let in_row = |k: &str| {
                        rows.iter().any(|r| {
                            k.strip_prefix(r.as_str())
                                .is_some_and(|rest| rest.starts_with(['#', '/']))
                        })
                    };
                    let reg = ctx.registry.borrow();
                    (
                        mine.into_iter()
                            .filter(|k| !in_row(k))
                            .filter_map(|k| reg.cells.get(k).map(|c| c.holder()))
                            .collect(),
                        waits.into_iter().filter(|k| !in_row(k)).cloned().collect(),
                    )
                };
                // Their cleanups take them out of the registry and
                // `closed`.
                for s in gone {
                    s.dispose(rt);
                }
                // (audit-popup-row-cells) A reload moved a closed popup's
                // row cells (and a windowed list's off-window ones) to
                // `pending`: they obey the same rule.
                for k in waiting {
                    let rec = ctx.pending.borrow_mut().remove(&k);
                    if let Some((rec, _)) = rec {
                        rec.dispose(rt);
                    }
                }
            });
            {
                let mut all = self.sweepers.borrow_mut();
                if all.len() >= self.sweepers_prune_at.get() {
                    all.retain(|w| w.strong_count() > 0);
                    self.sweepers_prune_at
                        .set((all.len() * 2).max(super::SETTINGS_PRUNE_MIN));
                }
                all.push(Rc::downgrade(&sweep));
            }
            // The list's scope keeps its sweeper alive.
            rt.on_cleanup(move || drop(sweep));
        }
        let plain = {
            let (ctx, items) = (self.clone(), items.clone());
            let (leave, arrive) = (leave.clone(), arrive.clone());
            Rc::new(
                move |rt: &Runtime, diffs: Vec<strand_core::VecDiff<ValueKey, Value>>| {
                    for d in diffs {
                        match d {
                            strand_core::VecDiff::Reset { items: new } => {
                                let old: Vec<Item> = items.borrow_mut().drain(..).collect();
                                let placed = ctx.reconcile(
                                    rt,
                                    frag,
                                    old,
                                    new,
                                    |rt, it, v| set_value(rt, it, v),
                                    |rt, it| leave(rt, it),
                                    |rt, at, k, v| arrive(rt, at, k, v),
                                );
                                *items.borrow_mut() = placed;
                            }
                            strand_core::VecDiff::Insert { index, key, value } => {
                                let it = arrive(rt, index, key, value);
                                let mut its = items.borrow_mut();
                                let at = index.min(its.len());
                                its.insert(at, it);
                            }
                            strand_core::VecDiff::Remove { index, .. } => {
                                let removed = {
                                    let mut its = items.borrow_mut();
                                    (index < its.len()).then(|| its.remove(index))
                                };
                                if let Some(it) = removed {
                                    leave(rt, it);
                                }
                            }
                            strand_core::VecDiff::Move { from, to, .. } => {
                                let moved = {
                                    let mut its = items.borrow_mut();
                                    if from < its.len() {
                                        let x = its.remove(from);
                                        let to = to.min(its.len());
                                        let f = x.frag;
                                        its.insert(to, x);
                                        Some((f, to))
                                    } else {
                                        None
                                    }
                                };
                                if let Some((f, to)) = moved {
                                    ctx.em.borrow_mut().move_frag(f, to);
                                }
                            }
                            // One item's new value: its cell only.
                            strand_core::VecDiff::Update { index, value, .. } => {
                                let cell = items.borrow().get(index).and_then(|it| it.cell);
                                if let Some(c) = cell {
                                    let _ = c.set(rt, value);
                                }
                            }
                        }
                    }
                },
            )
        };
        let inner: Rc<KeyedApply> = match window {
            None => plain,
            Some((list, nodes)) => {
                let probe = probe::RowProbe {
                    env: env.clone(),
                    binding,
                    owned: owned.clone(),
                    nodes,
                    prefix: prefix.clone(),
                };
                self.windowed(rt, list, frag, items, leave, arrive, probe)
            }
        };
        let apply: Rc<KeyedApply> = match park {
            true => inner,
            false => Rc::new(move |rt, diffs| {
                {
                    let mut live = live.borrow_mut();
                    for d in &diffs {
                        match d {
                            strand_core::VecDiff::Reset { items } => {
                                live.clear();
                                live.extend(items.iter().map(|(k, _)| k.clone()));
                            }
                            strand_core::VecDiff::Insert { key, .. } => {
                                live.insert(key.clone());
                            }
                            strand_core::VecDiff::Remove { key, .. } => {
                                live.remove(key);
                            }
                            strand_core::VecDiff::Move { .. }
                            | strand_core::VecDiff::Update { .. } => {}
                        }
                    }
                }
                inner(rt, diffs)
            }),
        };
        let r = read.clone();
        match rt.untrack(|rt| r(rt, None)) {
            Ok(Some((v, diffs))) => {
                apply(rt, diffs);
                version.set(Some(v));
            }
            Ok(None) => {}
            // The effect below reads again in this flush and reports
            // the failure, located: not twice.
            Err(_) => {}
        }
        let env2 = env.clone();
        let reads_now = read.clone();
        let _ = rt.with_owner(block.id(), |rt| {
            let effect = rt.effect(move |rt| {
                if let Some((v, diffs)) = read(rt, version.get())? {
                    rt.untrack(|rt| apply(rt, diffs));
                    version.set(Some(v));
                }
                Ok(())
            });
            rt.set_name(effect.id(), what.as_str());
            let _ = rt.reads_from(effect.id(), &list_id.get().into_iter().collect::<Vec<_>>());
            self.site(rt, effect.id(), what.as_str(), at.0, at.1, &env2, None);
            self.probe(rt, effect.id(), move |rt| reads_now(rt, None).is_ok());
        });
    }

    /// The diff applier of a virtualised list (a `for` that is the
    /// direct child of `list`): every item is kept in a [`ListWindow`],
    /// and only the rows of the window render asked for are mounted, by
    /// key, so a row that stays in the window keeps its node and state.
    /// A row the window unmounts keeps the cells of its `state`s (as a
    /// closed popup does) until it is mounted again, so it comes back as
    /// it was, or until the data drops its key.
    /// A change to a mounted row is that row's ops and a change outside
    /// the window sends no row op. Rows the window mounts or unmounts
    /// (not ones the data added or removed) are marked `window`, so render
    /// plays no pose or FLIP for them; `row_count` and `row_first` on the
    /// list say where the mounted rows are.
    #[allow(clippy::too_many_arguments)]
    fn windowed(
        self: &Rc<Self>,
        rt: &Runtime,
        list: strand_scene::NodeId,
        frag: FragId,
        items: Rc<RefCell<Vec<Item>>>,
        leave: Rc<Leave>,
        arrive: Rc<Arrive>,
        probe: probe::RowProbe,
    ) -> Rc<KeyedApply> {
        let win = Rc::new(ListWindow {
            list,
            all: RefCell::default(),
            first: Cell::new(0),
            count: Cell::new(DEFAULT_LIST_WINDOW),
            shown: Cell::new(0),
            probe,
        });
        // The cells of rows the window unmounted, by key: one scope per
        // row that had any, under one disposed with the list.
        let (keep_root, ()) = rt.scope(|_| ());
        let kept: Rc<RefCell<HashMap<ValueKey, strand_core::Scope>>> = Rc::default();
        // Mounts the window's rows against the mounted ones. `existed`:
        // the keys the list had before this change (`None`: it did not
        // change, the window moved), so a row that arrives with it is
        // the data's, not the window's.
        let sync: Rc<SyncWindow> = {
            let (ctx, win, items, kept) = (self.clone(), win.clone(), items.clone(), kept.clone());
            Rc::new(move |rt, existed| {
                // Rows whose key the data dropped: their kept cells go.
                if existed.is_some() && !kept.borrow().is_empty() {
                    let gone: Vec<strand_core::Scope> = {
                        let all = win.all.borrow();
                        let keys: std::collections::HashSet<&ValueKey> =
                            all.iter().map(|(k, _)| k).collect();
                        let mut kept = kept.borrow_mut();
                        let dropped: Vec<ValueKey> =
                            kept.keys().filter(|k| !keys.contains(k)).cloned().collect();
                        dropped.iter().filter_map(|k| kept.remove(k)).collect()
                    };
                    for s in gone {
                        s.dispose(rt);
                    }
                }
                let (want, len, lo, alive) = {
                    let all = win.all.borrow();
                    let len = all.len();
                    let count = win.count.get();
                    // A window past the end shows the list's last rows.
                    let mut lo = win.first.get().min(len);
                    if lo == len {
                        lo = len.saturating_sub(count);
                    }
                    let hi = (lo + count).min(len);
                    // Mounted rows still in the list: leaving the window
                    // is the window's doing.
                    let mounted: std::collections::HashSet<ValueKey> =
                        items.borrow().iter().map(|it| it.key.clone()).collect();
                    let alive: std::collections::HashSet<ValueKey> = all
                        .iter()
                        .filter(|(k, _)| mounted.contains(k))
                        .map(|(k, _)| k.clone())
                        .collect();
                    (all[lo..hi].to_vec(), len, lo, alive)
                };
                // Rows leaving the window, not the list: their cells wait
                // for them, moved in one pass over the registry for all of
                // them before their nodes go.
                let leaving: HashMap<strand_core::NodeId, ValueKey> = {
                    let wanted: std::collections::HashSet<&ValueKey> =
                        want.iter().map(|(k, _)| k).collect();
                    let em = ctx.em.borrow();
                    items
                        .borrow()
                        .iter()
                        .filter(|it| alive.contains(&it.key) && !wanted.contains(&it.key))
                        .filter_map(|it| {
                            let content = em.frag(it.frag).and_then(|f| f.scope)?.id();
                            Some((content, it.key.clone()))
                        })
                        .collect()
                };
                if !leaving.is_empty() {
                    for (key, keep) in ctx.keep_row_cells(rt, &leaving, keep_root.id()) {
                        if let Some(old) = kept.borrow_mut().insert(key, keep) {
                            old.dispose(rt);
                        }
                    }
                }
                let start = ctx.em.borrow().ops.len();
                let marked: RefCell<std::collections::HashSet<strand_scene::NodeId>> =
                    RefCell::default();
                let old: Vec<Item> = items.borrow_mut().drain(..).collect();
                let placed = ctx.reconcile(
                    rt,
                    frag,
                    old,
                    want,
                    |rt, it, v| {
                        if let Some(c) = it.cell {
                            let _ = c.set(rt, v);
                        }
                    },
                    |rt, it| {
                        if alive.contains(&it.key) {
                            marked
                                .borrow_mut()
                                .extend(ctx.em.borrow().top_nodes(it.frag));
                        }
                        leave(rt, it);
                    },
                    |rt, at, k, v| {
                        let by_window = existed.is_none_or(|e| e.contains(&k));
                        // Its kept cells are bound again as it mounts;
                        // what is left of them goes.
                        let held = kept.borrow_mut().remove(&k);
                        let it = arrive(rt, at, k, v);
                        if let Some(s) = held {
                            s.dispose(rt);
                        }
                        if by_window {
                            marked
                                .borrow_mut()
                                .extend(ctx.em.borrow().top_nodes(it.frag));
                        }
                        it
                    },
                );
                *items.borrow_mut() = placed;
                win.shown.set(lo);
                let marked = marked.into_inner();
                let mut em = ctx.em.borrow_mut();
                if !marked.is_empty() {
                    for op in &mut em.ops[start..] {
                        match op {
                            SceneOp::Create {
                                id, parent, window, ..
                            } if *parent == Some(win.list) && marked.contains(id) => *window = true,
                            SceneOp::Remove { id, window } if marked.contains(id) => *window = true,
                            _ => {}
                        }
                    }
                }
                em.set(
                    win.list,
                    SceneProp::RowCount,
                    PropValue::Number(len as f32),
                    Transition::Instant,
                );
                em.set(
                    win.list,
                    SceneProp::RowFirst,
                    PropValue::Number(lo as f32),
                    Transition::Instant,
                );
            })
        };
        // Render's window requests, while the list is mounted.
        {
            let (moved, sync) = (win.clone(), sync.clone());
            let set: Rc<SetWindow> = Rc::new(move |rt, first, count| {
                moved.first.set(first);
                moved.count.set(count.clamp(1, MAX_LIST_WINDOW));
                sync(rt, None);
            });
            self.list_windows
                .borrow_mut()
                .insert(list, (set, win.clone()));
            let ctx = Rc::downgrade(self);
            rt.on_cleanup(move || {
                if let Some(ctx) = ctx.upgrade() {
                    ctx.list_windows.borrow_mut().remove(&list);
                }
            });
        }
        Rc::new(move |rt: &Runtime, diffs| {
            // The keys before the first change that adds, removes or
            // moves rows; until then mounted row `i` is `all[shown + i]`.
            let mut before: Option<std::collections::HashSet<ValueKey>> = None;
            for d in diffs {
                if let strand_core::VecDiff::Update { index, value, .. } = &d
                    && before.is_none()
                {
                    let shown = win.shown.get();
                    let cell = index
                        .checked_sub(shown)
                        .and_then(|i| items.borrow().get(i).and_then(|it| it.cell));
                    if let Some(c) = cell {
                        let _ = c.set(rt, value.clone());
                    }
                } else if before.is_none() {
                    before = Some(win.all.borrow().iter().map(|(k, _)| k.clone()).collect());
                }
                apply_to(&mut win.all.borrow_mut(), d);
            }
            if let Some(b) = before {
                sync(rt, Some(&b));
            }
        })
    }

    /// A whole new list (a first publish, or a reader that fell behind
    /// the diff log) against the mounted items, by key: items that left
    /// leave (`leave`), new ones arrive (`arrive`), kept ones take their
    /// new value (`update`), and only the items outside the longest run
    /// already in order are moved, so identity and state are kept and a
    /// list where one item moved sends one `Move`.
    #[allow(clippy::too_many_arguments)]
    fn reconcile(
        self: &Rc<Self>,
        rt: &Runtime,
        frag: FragId,
        old: Vec<Item>,
        new: Vec<(ValueKey, Value)>,
        update: impl Fn(&Runtime, &Item, Value),
        leave: impl Fn(&Runtime, Item),
        mut arrive: impl FnMut(&Runtime, usize, ValueKey, Value) -> Item,
    ) -> Vec<Item> {
        let wanted: std::collections::HashSet<&ValueKey> = new.iter().map(|(k, _)| k).collect();
        let mut kept: HashMap<ValueKey, (usize, Item)> = HashMap::new();
        for it in old {
            if wanted.contains(&it.key) && !kept.contains_key(&it.key) {
                let at = kept.len();
                kept.insert(it.key.clone(), (at, it));
            } else {
                leave(rt, it);
            }
        }
        // Old positions of the kept items, in new order; the longest
        // increasing run of them stays put.
        let seq: Vec<usize> = new
            .iter()
            .filter_map(|(k, _)| kept.get(k).map(|(i, _)| *i))
            .collect();
        let stay: std::collections::HashSet<usize> = longest_increasing(&seq).into_iter().collect();
        let mut out: Vec<Item> = Vec::with_capacity(new.len());
        let position = |ctx: &Rc<Ctx>, f: FragId| {
            ctx.em
                .borrow()
                .frag(frag)
                .and_then(|p| p.children.iter().position(|c| *c == f))
        };
        for (k, v) in new {
            // Right after the previous item, wherever that is now.
            let prev = out.last().and_then(|it| position(self, it.frag));
            let it = match kept.remove(&k) {
                Some((i, it)) => {
                    if !stay.contains(&i) {
                        // `move_frag` counts positions without the moved
                        // item.
                        let at = match (prev, position(self, it.frag)) {
                            (None, _) => 0,
                            (Some(p), Some(cur)) if cur < p => p,
                            (Some(p), _) => p + 1,
                        };
                        self.em.borrow_mut().move_frag(it.frag, at);
                    }
                    update(rt, &it, v);
                    it
                }
                None => arrive(rt, prev.map_or(0, |p| p + 1), k, v),
            };
            out.push(it);
        }
        out
    }

    fn mount_for(
        self: &Rc<Self>,
        rt: &Runtime,
        f: &For,
        env: &Rc<Env>,
        parent: FragId,
        window: Option<strand_scene::NodeId>,
    ) {
        let source = match self.keyed_source(rt, f, env) {
            Some(k) => ListSource::Keyed(k),
            None if let Some(view) = self.keyed_chain(rt, f, env) => ListSource::Derived(view),
            None => {
                let (ctx, e) = (self.clone(), env.clone());
                let (iter, key, binding) = (f.iter, f.key.clone(), f.binding);
                ListSource::Memo(Box::new(move |rt| {
                    let v = ctx.eval(rt, iter, &e)?;
                    let types = &ctx.vm.prog.types;
                    let items = v.as_list().unwrap_or(&[]);
                    let mut out = Vec::with_capacity(items.len());
                    for item in items {
                        let k = match &key {
                            ForKey::Path(p) => {
                                item.key_path(types, p).cloned().unwrap_or(Value::Null)
                            }
                            ForKey::Value => item.clone(),
                            ForKey::Expr(c) => {
                                ctx.vm
                                    .eval_with(rt, *c, &e, vec![(binding, item.clone())])?
                            }
                        };
                        out.push((ValueKey(k), item.clone()));
                    }
                    Ok(out)
                }))
            }
        };
        let nodes = f.body.nodes.clone();
        let item: ItemMount = Rc::new(move |ctx, rt, env, frag, _v| {
            ctx.declare(rt, &nodes, env);
            ctx.mount_nodes(rt, &nodes, env, frag, None);
        });
        self.mount_keyed(
            rt,
            parent,
            env,
            Keyed {
                source,
                binding: Some(f.binding),
                owned: f.body.owned.clone(),
                item,
                what: format!(
                    "for {} in … in {}",
                    self.vm.prog.local(f.binding).name,
                    self.module_of(f.file)
                ),
                at: (f.file, f.span),
                park: false,
                window: window.map(|w| (w, f.body.nodes.clone())),
                tag: format!("f{}", self.sid(f.file, f.span)),
                reads: (
                    std::iter::once(f.iter)
                        .chain(match &f.key {
                            ForKey::Expr(c) => Some(*c),
                            _ => None,
                        })
                        .collect(),
                    Vec::new(),
                ),
            },
        );
    }

    /// The keyed collection a `for` iterates directly, if it does: a bare
    /// keyed `state` (`for p in pins`) or a service's keyed field (`for n
    /// in notifications.popups`), with the collection's own key. Then the
    /// loop follows the collection's diffs; any other expression (`xs.filter(…)`)
    /// is compared as a whole list when it changes.
    fn keyed_source(
        &self,
        rt: &Runtime,
        f: &For,
        env: &Rc<Env>,
    ) -> Option<strand_core::KeyedSignal<ValueKey, Value>> {
        use crate::lower::Op;
        let prog = &self.vm.prog;
        let chunk = prog.chunk(f.iter);
        match chunk.ops.as_slice() {
            [Op::Def(d)] => {
                let Some(Slot::Keyed(k, _)) = env.def(*d) else {
                    return None;
                };
                let own = prog.state_keys.get(d).cloned().or_else(|| {
                    match prog
                        .def(*d)
                        .ty
                        .list_elem()
                        .map(|(t, _)| t.non_null().clone())
                    {
                        Some(Ty::Record(r)) => prog.types.record(r).key.clone(),
                        _ => None,
                    }
                });
                let same = match (&f.key, own) {
                    (ForKey::Path(p), Some(o)) => *p == o,
                    (ForKey::Value, None) => true,
                    _ => false,
                };
                same.then_some(k)
            }
            [Op::Service(s), Op::Field(n)] => {
                if !matches!(f.key, ForKey::Path(_)) {
                    return None;
                }
                self.vm
                    .host
                    .read_keyed(rt, &chunk.names[*s as usize], &chunk.names[*n as usize])
            }
            _ => None,
        }
    }

    fn mount_component(
        self: &Rc<Self>,
        rt: &Runtime,
        def: DefId,
        call: &Element,
        caller: &Rc<Env>,
        parent: FragId,
    ) {
        let Some(comp) = self.vm.prog.components.get(&def).cloned() else {
            return;
        };
        let env = Env::child(
            &self.vm.root,
            comp.body.owned.clone(),
            Some((call.children.clone(), caller.clone())),
            Some(def),
        );
        let args: Vec<Option<ChunkId>> = comp
            .params
            .iter()
            .map(|(local, _)| {
                let name = &self.vm.prog.local(*local).name;
                call.arg
                    .iter()
                    .chain(call.props.iter())
                    .find(|p| &p.name == name)
                    .map(|p| p.value)
            })
            .collect();
        env.set_ident(format!(
            "{}/c{}",
            caller.ident(),
            self.sid(call.file, call.span)
        ));
        self.mount_block(rt, parent, None, |ctx, rt, frag| {
            ctx.em.borrow_mut().deepen(frag);
            env.set_owner(rt.current_owner());
            ctx.note_env(&env);
            let mut defaults = Vec::new();
            for ((local, default), arg) in comp.params.iter().zip(args) {
                let vm = ctx.vm.clone();
                let m = match (arg, default) {
                    (Some(c), _) => {
                        let e = caller.clone();
                        let m = rt.memo(move |rt| vm.eval(rt, c, &e));
                        ctx.declare_reads(rt, m.id(), &[c], caller, &[]);
                        m
                    }
                    (None, Some(d)) => {
                        let (e, d) = (env.clone(), *d);
                        let m = rt.memo(move |rt| vm.eval(rt, d, &e));
                        defaults.push((m.id(), d));
                        m
                    }
                    (None, None) => {
                        let m = rt.memo(|_| Ok(Value::Null));
                        let _ = rt.reads_from(m.id(), &[]);
                        m
                    }
                };
                env.bind_local(*local, Slot::Memo(m));
            }
            // Defaults may read other parameters: declared once all are
            // bound.
            for (id, d) in defaults.drain(..) {
                ctx.declare_reads(rt, id, &[d], &env, &[]);
            }
            ctx.acquire(rt, &comp.body.services);
            // (M6) The call's `id:` and handlers are its root element's:
            // the root shares the call's state (the caller's, or the one
            // an outer call handed this call as its root).
            let shared = comp.root.and_then(|root| {
                let st = if call.id.is_some() || !call.call_handlers.is_empty() {
                    Some(caller.node_state(rt, call.node))
                } else {
                    caller.existing_node_state(call.node)
                };
                st.inspect(|st| {
                    // (eval-finish) A call handed an outer call's state:
                    // its `id:` names the same element.
                    if st.idx != call.node && !st.calls.borrow().contains(&call.node) {
                        st.calls.borrow_mut().push(call.node);
                    }
                    env.adopt_node(root, st.clone())
                })
            });
            ctx.declare(rt, &comp.body.nodes, &env);
            ctx.mount_nodes(rt, &comp.body.nodes, &env, frag, None);
            if let Some(state) = shared
                && let Some(scene) = state.scene.get()
                && !call.call_handlers.is_empty()
            {
                ctx.mount_call_handlers(rt, &call.call_handlers, caller, ElemCtx { scene, state });
            }
        });
    }

    /// (M6) A component call's handlers, on its root element `ec`, run
    /// in the caller's scope; an `on drop` among them adds the types it
    /// takes to what the root accepts.
    fn mount_call_handlers(
        self: &Rc<Self>,
        rt: &Runtime,
        handlers: &[Node],
        caller: &Rc<Env>,
        ec: ElemCtx,
    ) {
        let mut accepts: Vec<PropValue> = Vec::new();
        for n in handlers {
            if let Node::Handler(h) = n {
                if let Some(want) = self.drop_accepts(h) {
                    accepts.extend(
                        accept_keys(&self.vm.prog.types, &want)
                            .into_iter()
                            .map(PropValue::Keyword),
                    );
                }
                self.mount_handler(rt, h, caller, Some(&ec));
            }
        }
        if accepts.is_empty() {
            return;
        }
        let mut em = self.em.borrow_mut();
        let mut all = match em
            .sent
            .get(&ec.scene)
            .and_then(|m| m.get(&SceneProp::Accepts))
        {
            Some(PropValue::List(l)) => l.clone(),
            _ => Vec::new(),
        };
        for a in accepts {
            if !all.contains(&a) {
                all.push(a);
            }
        }
        em.set(
            ec.scene,
            SceneProp::Accepts,
            PropValue::List(all),
            Transition::Instant,
        );
    }

    /// (M6) Hold the builtin `service` for the current scope, whatever
    /// the config declares (spec.md 4.2), and let go when it goes.
    pub(crate) fn hold_builtin(self: &Rc<Self>, rt: &Runtime, service: &'static str) {
        self.vm.host.acquire_builtin(rt, service);
        let (weak, wrt) = (Rc::downgrade(self), rt.downgrade());
        rt.on_cleanup(move || {
            if let (Some(ctx), Some(rt)) = (weak.upgrade(), wrt.upgrade()) {
                ctx.vm.host.release_builtin(&rt, service);
            }
        });
    }

    /// Acquire services for the current scope and release them when it
    /// goes.
    pub(crate) fn acquire(self: &Rc<Self>, rt: &Runtime, services: &crate::lower::ServiceUses) {
        let token = self.hold(rt, Arc::new(services.clone()));
        self.set_held(rt, token, true);
    }

    /// Register the services a scope (the current owner) reads, not yet
    /// held; released when the scope goes. [`Ctx::set_held`] holds them
    /// (a surface shown) or lets go (hidden), and a scope under a hidden
    /// surface's content or a parked bar lets go of them until it is
    /// shown or back ([`Ctx::block_services`]).
    pub(crate) fn hold(
        self: &Rc<Self>,
        rt: &Runtime,
        services: Arc<crate::lower::ServiceUses>,
    ) -> u64 {
        let token = self.next_hold.get();
        self.next_hold.set(token + 1);
        let scope = rt.current_owner();
        let blocks = {
            let blocked = self.blocked.borrow();
            let mut n = 0;
            if !blocked.is_empty() {
                let mut cur = scope;
                while let Some(c) = cur {
                    n += blocked.get(&c).copied().unwrap_or(0);
                    cur = rt.owner_of(c).ok().flatten();
                }
            }
            n
        };
        self.holds.borrow_mut().insert(
            token,
            super::Hold {
                scope,
                services,
                want: false,
                blocks,
                acquired: false,
            },
        );
        let (weak, wrt) = (Rc::downgrade(self), rt.downgrade());
        rt.on_cleanup(move || {
            if let (Some(ctx), Some(rt)) = (weak.upgrade(), wrt.upgrade()) {
                let gone = ctx.holds.borrow_mut().remove(&token);
                if let Some(h) = gone
                    && h.acquired
                {
                    hold_services(&*ctx.vm.host, &rt, &h.services, false);
                }
            }
        });
        token
    }

    /// Acquire or release so a hold matches what it wants and its blocks.
    fn sync_hold(&self, rt: &Runtime, h: &mut super::Hold) {
        let should = h.want && h.blocks == 0;
        if should == h.acquired {
            return;
        }
        h.acquired = should;
        hold_services(&*self.vm.host, rt, &h.services, should);
    }

    /// Hold (`true`) or let go of a registered scope's services.
    pub(crate) fn set_held(&self, rt: &Runtime, token: u64, on: bool) {
        let mut holds = self.holds.borrow_mut();
        if let Some(h) = holds.get_mut(&token) {
            h.want = on;
            self.sync_hold(rt, h);
        }
    }

    /// Every scope under `root` lets go of its services (`true`: a surface
    /// hidden, a bar parked) or takes them again (`false`).
    pub(crate) fn block_services(&self, rt: &Runtime, root: strand_core::NodeId, block: bool) {
        {
            let mut blocked = self.blocked.borrow_mut();
            let n = blocked.entry(root).or_insert(0);
            if block {
                *n += 1;
            } else {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    blocked.remove(&root);
                }
            }
        }
        let mut holds = self.holds.borrow_mut();
        for h in holds.values_mut() {
            let Some(scope) = h.scope else { continue };
            let mut cur = Some(scope);
            let mut under = false;
            while let Some(c) = cur {
                if c == root {
                    under = true;
                    break;
                }
                cur = rt.owner_of(c).ok().flatten();
            }
            if !under {
                continue;
            }
            if block {
                h.blocks += 1;
            } else {
                h.blocks = h.blocks.saturating_sub(1);
            }
            self.sync_hold(rt, h);
        }
        drop(holds);
        // A scope gone for good (a forgotten bar) leaves no block behind.
        self.blocked.borrow_mut().retain(|&id, _| rt.exists(id));
    }

    /// A surface: once, or for a `bar` (and (flex) a `panel` or `osd`
    /// whose `screens:` is not `focused`), once per monitor of the
    /// `screens` service (those its own `screens:` picks) with `screen`
    /// in scope, pinned to that monitor with `screens: "<monitor id>"`.
    /// Instances are keyed by the monitor's identity (make, model and
    /// description), and one whose monitor goes is parked with its state
    /// until the monitor comes back or is forgotten. (lockmon) A `lock`
    /// is per monitor as a bar is, every monitor by default, and its own
    /// `state`s are one for all its instances (declared once, in a scope
    /// above them), so what is typed into one is typed into every one;
    /// `screens: focused`, or a `screens:` that picks no plugged monitor,
    /// is one instance whose `screen` is the focused monitor (else the
    /// first, else an empty one), changing in place as focus moves. Each
    /// `input` in a lock's instance carries its twins' key
    /// ([`SceneProp::Twin`]): the same input on every monitor.
    pub(crate) fn mount_surface(
        self: &Rc<Self>,
        rt: &Runtime,
        s: &Surface,
        env: &Rc<Env>,
        parent: FragId,
    ) {
        let mut extra = Vec::new();
        if let Some(n) = &s.name {
            extra.push((SceneProp::Name, PropValue::Text(n.clone())));
        }
        let element = Arc::new(s.element.clone());
        let services = s.body.services.clone();
        let Some(screen) = s.screen else {
            let env = Env::child(env, s.body.owned.clone(), None, None);
            env.set_ident(format!(
                "{}/s{}",
                env.ident(),
                self.sid(s.element.file, s.element.span)
            ));
            self.note_surface(env.ident(), false);
            self.note_lock_scope(s.kind, env.ident());
            self.mount_block(rt, parent, None, |ctx, rt, frag| {
                env.set_owner(rt.current_owner());
                ctx.note_env(&env);
                ctx.declare(rt, &element.children, &env);
                ctx.mount_element_with(rt, &element, &env, frag, extra, Some(&services));
            });
            return;
        };
        // The bar's own `screens:` (`"DP-1"`, a list, `focused`, `all`)
        // picks the monitors that get one.
        let pick = element
            .props
            .iter()
            .find(|p| p.prop == Some(SceneProp::Screens))
            .map(|p| p.value);
        let tag = format!("s{}", self.sid(s.element.file, s.element.span));
        let ident: Rc<str> = format!("{}/{tag}", env.ident()).into();
        self.note_surface(ident.clone(), true);
        self.note_lock_scope(s.kind, ident.clone());
        let lock = s.kind == NodeKind::Lock;
        // (lockmon) A lock's own `state`s live in a scope above its
        // instances, one for every monitor.
        let lock_env = lock.then(|| {
            let l = Env::child(env, Arc::default(), None, None);
            l.set_ident(ident.clone());
            l
        });
        // (flex review) `screens:` that evaluates to `focused` (written
        // as an expression, so `screen` is in scope): one instance, keyed
        // by a constant as the lock's, whose `screen` follows focus in
        // place, unpinned, so moving focus does not mount it again (a
        // launcher keeps its query).
        let on_focused = Rc::new(Cell::new(false));
        let (ctx, outer, focus_now) = (
            self.clone(),
            lock_env.clone().unwrap_or_else(|| env.clone()),
            on_focused.clone(),
        );
        let list: ListFn = Box::new(move |rt| {
            let all = ctx.vm.host.read_builtin(rt, "screens", "all")?;
            let types = &ctx.vm.prog.types;
            let wanted = match pick {
                Some(c) => Some(ctx.eval(rt, c, &outer)?),
                None => None,
            };
            let focused = match &wanted {
                Some(Value::Enum(e, i))
                    if types
                        .enum_(*e)
                        .variants
                        .get(*i as usize)
                        .map(String::as_str)
                        == Some("focused") =>
                {
                    Some(ctx.vm.host.read_builtin(rt, "screens", "focused")?)
                }
                _ => None,
            };
            if !lock {
                focus_now.set(focused.is_some());
            }
            if !lock && let Some(f) = &focused {
                ctx.bar_instances(&ident, usize::from(!f.is_null()));
                return Ok(if f.is_null() {
                    Vec::new()
                } else {
                    vec![(ValueKey(Value::text("focused")), f.clone())]
                });
            }
            let names: Option<Vec<String>> = match &wanted {
                Some(Value::Text(t)) => Some(vec![t.to_string()]),
                Some(Value::List(items)) => Some(
                    items
                        .iter()
                        .filter_map(|v| v.as_text().map(str::to_string))
                        .collect(),
                ),
                _ => None,
            };
            let mut out = Vec::new();
            if focused.is_none() {
                for sc in all.as_list().unwrap_or(&[]) {
                    let key = screen_key(types, sc);
                    let keep = match &names {
                        Some(names) => names.iter().any(|n| {
                            sc.field(types, "name").and_then(Value::as_text) == Some(n.as_str())
                                || sc.field(types, "id").and_then(Value::as_text)
                                    == Some(n.as_str())
                        }),
                        None => true,
                    };
                    if keep {
                        out.push((ValueKey(Value::text(key)), sc.clone()));
                    }
                }
            }
            if lock {
                // (lockmon) `screens: focused`, or nothing it picks is
                // plugged in: one instance on the focused monitor, else
                // the first, else an empty `Screen` while none is known.
                // The lock always has content (it fails closed).
                let one = out.is_empty();
                focus_now.set(one);
                if one {
                    let focused = match focused {
                        Some(f) => f,
                        None => ctx.vm.host.read_builtin(rt, "screens", "focused")?,
                    };
                    let screen = match focused {
                        Value::Null => all.as_list().and_then(|l| l.first()).cloned(),
                        f => Some(f),
                    };
                    let screen = screen.unwrap_or_else(|| {
                        types.find_schema_record("Screen").map_or(Value::Null, |r| {
                            crate::vm::builtins::default_of(types, &crate::ty::Ty::Record(r))
                        })
                    });
                    return Ok(vec![(ValueKey(Value::text("focused")), screen)]);
                }
                return Ok(out);
            }
            // In a reload: a single surface turned bar hands its cells
            // to the bar's only instance.
            ctx.bar_instances(&ident, out.len());
            Ok(out)
        });
        let lock_children = lock.then(|| element.clone());
        // (lockmon) The lock's own timers and `on change` and service
        // handlers, beside its `state`s, run once in the lock's scope;
        // each monitor's instance mounts the rest.
        let mut logic = Vec::new();
        let element = match lock {
            true => {
                let mut e = (*element).clone();
                e.children = super::lock::lock_logic(&e.children, &mut logic);
                Arc::new(e)
            }
            false => element,
        };
        let item: ItemMount = Rc::new(move |ctx, rt, env, frag, v| {
            let mut extra = extra.clone();
            // The instance's own pin wins over the bar's `screens:`.
            if !on_focused.get() {
                extra.push((
                    SceneProp::Screens,
                    PropValue::Text(screen_key(&ctx.vm.prog.types, v)),
                ));
            } else {
                // (lockmon) The one instance is the focused monitor's,
                // whatever its `screens:` named; (screens-focus) its
                // `screen` follows the focus, so the surface does too,
                // where a panel with no `screens:` stays where the
                // compositor put it.
                extra.push((
                    SceneProp::Screens,
                    PropValue::Keyword(strand_scene::FOLLOW_FOCUS.into()),
                ));
            }
            if lock {
                // (lockmon) Its states are the lock's (declared above);
                // its `let`s, which may read `screen`, are its own.
                ctx.note_lock_instance(env.ident());
                ctx.declare_only(rt, &element.children, env, Decls::Lets);
            } else {
                ctx.declare(rt, &element.children, env);
            }
            ctx.mount_element_with(rt, &element, env, frag, extra, Some(&services));
        });
        let keyed = Keyed {
            source: ListSource::Memo(list),
            binding: Some(screen),
            owned: s.body.owned.clone(),
            item,
            what: if lock {
                "lock on every screen".to_string()
            } else {
                format!("{} on every screen", s.kind.name())
            },
            at: (s.element.file, s.element.span),
            park: true,
            window: None,
            tag,
            reads: (
                pick.into_iter().collect(),
                ["all", "focused"]
                    .into_iter()
                    .flat_map(|f| self.vm.host.sources_builtin(rt, "screens", Some(f)))
                    .collect(),
            ),
        };
        match lock_env.zip(lock_children) {
            Some((lenv, children)) => {
                self.mount_block(rt, parent, None, |ctx, rt, frag| {
                    lenv.set_owner(rt.current_owner());
                    // A fault in one monitor's instance freezes that
                    // instance only; one in the shared state, all.
                    lenv.set_fault_bound();
                    ctx.note_env(&lenv);
                    ctx.declare_only(rt, &children.children, &lenv, Decls::States);
                    ctx.set_lock_logic(rt, &lenv, logic);
                    ctx.mount_keyed(rt, frag, &lenv, keyed);
                });
            }
            None => self.mount_keyed(rt, parent, env, keyed),
        }
    }

    // -----------------------------------------------------------------------
    // Handlers and timers

    fn event_ctx(el: Option<&ElemCtx>, event: &str, args: Vec<Value>) -> Option<Rc<EventCtx>> {
        Some(Rc::new(EventCtx::new(
            el.map(|e| e.state.clone()),
            el.map(|e| e.scene),
            event,
            args,
        )))
    }

    /// A handler body's future, reporting its error (located) instead of
    /// returning it.
    pub(crate) fn reporting(
        self: &Rc<Self>,
        site: Rc<super::Site>,
        fut: impl std::future::Future<Output = Result<(), Error>> + 'static,
    ) -> impl std::future::Future<Output = Result<(), Error>> + 'static {
        let weak = Rc::downgrade(self);
        async move {
            match fut.await {
                Err(e) if e != Error::Cancelled => {
                    // (build-ready review) The same error as this
                    // handler's last run that failed, with no run
                    // completing between: not reported again (a timer
                    // failing every tick, a scroll handler every step).
                    // A `strand watch` started since (a later epoch)
                    // hears it once more.
                    let Some(ctx) = weak.upgrade() else {
                        return Ok(());
                    };
                    let now = (ctx.fault_epoch.get(), e.to_string());
                    if site.reported.borrow().as_ref() == Some(&now) {
                        return Ok(());
                    }
                    *site.reported.borrow_mut() = Some(now);
                    let mut err = ctx.located(&site, e);
                    // (handler-fault) A value: it freezes nothing.
                    err.handler = true;
                    ctx.errors.borrow_mut().push(err);
                    Ok(())
                }
                Ok(()) => {
                    // A run that completes: its next failure is news.
                    site.reported.borrow_mut().take();
                    Ok(())
                }
                r => r,
            }
        }
    }

    /// (keyboard) Tells render the claims active on `scene` now
    /// (`Prop::KeyClaims`), in source order.
    fn send_key_claims(self: &Rc<Self>, rt: &Runtime, scene: strand_scene::NodeId) {
        let claims: Vec<ClaimRec> = match self.em.borrow().nodes.get(&scene) {
            Some(entry) => entry.key_claims.clone(),
            None => return,
        };
        let active: Vec<strand_scene::KeyClaim> = claims
            .iter()
            .enumerate()
            .filter(|(_, c)| c.listener.active(rt))
            .map(|(i, c)| strand_scene::KeyClaim {
                handler: i as u32,
                patterns: c.patterns.clone(),
            })
            .collect();
        self.em.borrow_mut().set(
            scene,
            SceneProp::KeyClaims,
            PropValue::KeyClaims(active.into()),
            Transition::Instant,
        );
    }

    pub(crate) fn mount_handler(
        self: &Rc<Self>,
        rt: &Runtime,
        h: &Handler,
        env: &Rc<Env>,
        el: Option<&ElemCtx>,
    ) {
        let (vm, body, params) = (self.vm.clone(), h.body, h.params.clone());
        let file = self.vm.prog.chunk(body).file;
        // An `on drop` runs only for a value of the type it takes (an
        // element may have one per type).
        let accepts = self.drop_accepts(h);
        match &h.event {
            Event::Element(name) => {
                let Some(el) = el else { return };
                let q = rt.input_events::<Rc<EventCtx>>();
                let site = rt.handler_site();
                let loc = self.site(
                    rt,
                    site,
                    format!("on {name}"),
                    file,
                    h.span,
                    env,
                    Some(el.scene),
                );
                let when = h.when.map(|c| {
                    let (me, e) = (self.clone(), env.clone());
                    let m = rt.memo(move |rt| Ok(me.eval(rt, c, &e)?.truthy()));
                    self.declare_reads(rt, m.id(), &[c], env, &[]);
                    rt.set_name(m.id(), "handler's when");
                    m
                });
                let (e, me) = (env.clone(), self.clone());
                let r = q.on(rt, move |rt, ctx| {
                    if let Some(want) = &accepts
                        && !ctx
                            .args
                            .first()
                            .is_some_and(|v| drop_matches(&me.vm.prog.types, want, v))
                    {
                        return Ok(());
                    }
                    let frame: Frame = params
                        .iter()
                        .copied()
                        .zip(ctx.args.iter().cloned())
                        .collect();
                    let fut = vm.handler(rt, body, e.clone(), frame, Some(ctx.clone()));
                    // (keyboard) Asked as the body starts: keys queued while
                    // logic was busy all arrive here before the first runs,
                    // and it may turn the condition false for the next.
                    let (rt2, keep) = (rt.clone(), when);
                    let fut = async move {
                        match keep {
                            Some(w) if !w.get_untracked(&rt2).unwrap_or(false) => Ok(()),
                            _ => fut.await,
                        }
                    };
                    rt.spawn_input(Some(site), me.reporting(loc.clone(), fut));
                    Ok(())
                });
                // The body's tasks write as the site.
                self.declare_writes(rt, site, body, env);
                self.keep_handler(rt, env, file, h.span, site);
                if let Ok(l) = r {
                    let _ = rt.reads_from(l, &[]);
                    let listener = Listener {
                        queue: q,
                        site,
                        when,
                        propagates: self.vm.prog.reads(body).propagates,
                    };
                    let claim = !h.keys.is_empty();
                    if let Some(entry) = self.em.borrow_mut().nodes.get_mut(&el.scene) {
                        if claim {
                            entry.key_claims.push(ClaimRec {
                                listener,
                                patterns: h.keys.clone(),
                            });
                        } else {
                            // Several `on click` on one element all run, in
                            // source order.
                            entry.events.entry(name.clone()).or_default().push(listener);
                        }
                    }
                    if claim {
                        self.send_key_claims(rt, el.scene);
                        // (keyboard) Render matches what is active, so it
                        // hears of a `when` that flips.
                        if let Some(w) = when {
                            let (me, scene) = (self.clone(), el.scene);
                            let effect = rt.effect(move |rt| {
                                let _ = w.get(rt);
                                rt.untrack(|rt| me.send_key_claims(rt, scene));
                                Ok(())
                            });
                            rt.set_name(effect.id(), "key claim's when");
                        }
                    }
                }
            }
            Event::Service { service, event } => {
                let Some(q) = self.vm.host.event(rt, service, event) else {
                    return;
                };
                let site = rt.handler_site();
                let ev = format!("{service}.{event}");
                let loc = self.site(
                    rt,
                    site,
                    format!("on {ev}"),
                    file,
                    h.span,
                    env,
                    el.map(|e| e.scene),
                );
                let (e, me) = (env.clone(), self.clone());
                let el = el.cloned();
                // (proc-lines) A queue of external input (a command's
                // `line` events) runs its handlers as input: a handler
                // keeping every line is never throttled (spec.md 8.7).
                let input = q.is_input(rt);
                let r = q.on(rt, move |rt, args: &Vec<Value>| {
                    let frame: Frame = params.iter().copied().zip(args.iter().cloned()).collect();
                    let ctx = Ctx::event_ctx(el.as_ref(), &ev, args.clone());
                    let fut = vm.handler(rt, body, e.clone(), frame, ctx);
                    let fut = me.reporting(loc.clone(), fut);
                    if input {
                        rt.spawn_input(Some(site), fut);
                    } else {
                        rt.spawn_for(site, fut);
                    }
                    Ok(())
                });
                self.declare_writes(rt, site, body, env);
                self.keep_handler(rt, env, file, h.span, site);
                if let Ok(l) = r {
                    let _ = rt.reads_from(l, &[]);
                }
            }
            Event::Change {
                targets,
                debounce,
                input,
            } => {
                // What the tracked expression reads: each target and the
                // item whose identity re-baselines it.
                let tracked: Vec<ChunkId> = targets
                    .iter()
                    .flat_map(|(t, k)| std::iter::once(*t).chain(*k))
                    .collect();
                // Each target with the identity of the item it reads
                // (`Unit` for one that has none: compared by value), so
                // a switch re-baselines only the targets it moves.
                let targets = targets.clone();
                let (ctx, e) = (self.clone(), env.clone());
                let track = move |rt: &Runtime| -> Result<Vec<(Value, Value)>, Error> {
                    let mut out = Vec::with_capacity(targets.len());
                    for (t, k) in &targets {
                        let id = match k {
                            Some(k) => ctx.eval(rt, *k, &e)?.identity(&ctx.vm.prog.types),
                            None => Value::Unit,
                        };
                        out.push((id, ctx.eval(rt, *t, &e)?));
                    }
                    Ok(out)
                };
                let track = Rc::new(track);
                let tracks = track.clone();
                let track = move |rt: &Runtime| track(rt);
                let loc = Rc::new(super::Site {
                    what: "on change".into(),
                    file,
                    span: h.span,
                    node: el.map(|e| e.scene),
                    component: env.component,
                    scope: env.fault_scope(),
                    reported: Default::default(),
                });
                let (e, me, l) = (env.clone(), self.clone(), loc.clone());
                let el = el.cloned();
                let input = *input;
                let start = move |rt: &Runtime| {
                    let ctx = Ctx::event_ctx(el.as_ref(), "change", Vec::new());
                    let fut = vm.handler(rt, body, e.clone(), Frame::new(), ctx);
                    // (flex) A change of input state (`self.pointer`) is
                    // the user, as `on click` is (spec.md 8.7).
                    if input {
                        rt.spawn_input(None, me.reporting(l.clone(), fut));
                    } else {
                        rt.spawn(me.reporting(l.clone(), fut));
                    }
                };
                let id = match debounce {
                    None => {
                        let id = rt
                            .on_change_each(track, move |rt, _| {
                                start(rt);
                                Ok(())
                            })
                            .id();
                        // (panel-change-closed) In a closed surface it
                        // keeps up, to see the tick that opens it.
                        rt.keep_up_while_closed(id);
                        self.declare_reads(rt, id, &tracked, env, &[]);
                        self.declare_writes(rt, id, body, env);
                        if let Some(site) = rt.site_of(id) {
                            self.keep_handler(rt, env, file, h.span, site);
                        }
                        id
                    }
                    Some(d) => {
                        // The debounce follows a reactive duration: a new
                        // duration replaces the debounce, taking over a
                        // countdown in flight (`rescale_from`).
                        let d = *d;
                        let (ctx, e) = (self.clone(), env.clone());
                        let owner = rt.current_owner();
                        let (track, start) = (Rc::new(track), Rc::new(start));
                        let current: Rc<
                            Cell<Option<(std::time::Duration, strand_core::Debounced)>>,
                        > = Rc::default();
                        // A reload's old debounce, kept (frozen) until the
                        // new one exists to take its countdown over.
                        let carried: Rc<Cell<Option<strand_core::Debounced>>> = Rc::default();
                        {
                            let hkey: Rc<str> =
                                format!("{}/h{}", env.ident(), self.sid(file, h.span)).into();
                            let hash = self.hash(file, h.span);
                            let old = self.take_handler(
                                rt,
                                &hkey,
                                hash,
                                None,
                                crate::reconcile::EditClass::Handler,
                            );
                            if let Some(cur) = old.and_then(|o| o.debounce)
                                && let Some((_, d)) = cur.take()
                            {
                                d.effect.dispose(rt);
                                let _ = rt.reparent(d.timer.id(), rt.current_owner());
                                let _ = rt.suspend(d.timer.id());
                                carried.set(Some(d));
                            }
                            self.note_handler(
                                rt,
                                hkey,
                                super::reload::HandlerRec {
                                    site: None,
                                    hash,
                                    timer: None,
                                    debounce: Some(current.clone()),
                                },
                            );
                        }
                        let effect = rt.effect(move |rt| {
                            let delay = ctx.eval(rt, d, &e)?.as_duration().ok_or_else(|| {
                                Error::failed("`on change … after` needs a duration from 0 up")
                            })?;
                            if current.get().is_some_and(|(cur, _)| cur == delay) {
                                return Ok(());
                            }
                            let (t, s) = (track.clone(), start.clone());
                            let make = move |rt: &Runtime| {
                                rt.on_change_after_each(
                                    move |rt| t(rt),
                                    delay,
                                    move |rt| {
                                        s(rt);
                                        Ok(())
                                    },
                                )
                            };
                            let new = rt.untrack(|rt| match owner {
                                Some(o) => rt.with_owner(o, make),
                                None => Ok(make(rt)),
                            })?;
                            rt.keep_up_while_closed(new.effect.id());
                            // The tracked reads on the debounce's effect,
                            // the body's writes on its timer.
                            rt.untrack(|rt| {
                                ctx.declare_reads(rt, new.effect.id(), &tracked, &e, &[]);
                                ctx.declare_writes(rt, new.timer.id(), body, &e);
                                let _ = rt.reads_from(new.timer.id(), &[]);
                            });
                            if let Some((_, old)) = current.take() {
                                let _ = new.rescale_from(rt, old);
                                old.dispose(rt);
                            } else if let Some(old) = carried.take() {
                                let _ = new.rescale_from(rt, old);
                                old.dispose(rt);
                            }
                            current.set(Some((delay, new)));
                            Ok(())
                        });
                        self.declare_reads(rt, effect.id(), &[d], env, &[]);
                        // (panel-change-closed) In a closed surface it
                        // still makes its `on change`, which keeps up.
                        rt.keep_up_while_closed(effect.id());
                        effect.id()
                    }
                };
                rt.set_name(id, "on change");
                self.sites.borrow_mut().insert(id, loc);
                let waits = debounce.map(|d| (d, self.clone(), env.clone()));
                self.probe(rt, id, move |rt| {
                    tracks(rt).is_ok()
                        && waits.as_ref().is_none_or(|(d, ctx, e)| {
                            // As the timer reads it: a negative one is none.
                            ctx.eval(rt, *d, e).is_ok_and(|d| d.as_duration().is_some())
                        })
                });
                let weak = Rc::downgrade(self);
                rt.on_cleanup(move || {
                    if let Some(ctx) = weak.upgrade() {
                        ctx.sites.borrow_mut().remove(&id);
                    }
                });
            }
        }
    }

    pub(crate) fn mount_timer(
        self: &Rc<Self>,
        rt: &Runtime,
        t: &Timer,
        env: &Rc<Env>,
        el: Option<&ElemCtx>,
    ) {
        let (ctx, e, duration, kind) = (self.clone(), env.clone(), t.duration, t.kind);
        let word = match kind {
            TimerKind::After => "after",
            TimerKind::Every => "every",
        };
        let dur = move |rt: &Runtime| {
            let v = ctx.eval(rt, duration, &e)?;
            match v.as_duration() {
                // A zero period would wake the host forever: an error
                // value naming the timer, not a silent pause.
                Some(d) if d.is_zero() && kind == TimerKind::Every => {
                    Err(Error::failed("`every` needs a positive period, not 0s"))
                }
                Some(d) => Ok(d),
                None => Err(Error::failed(format!(
                    "`{word}` needs a duration from 0 to {} s, not {}",
                    std::time::Duration::MAX.as_secs(),
                    v.show(&ctx.vm.prog.types)
                ))),
            }
        };
        let (ctx, e, cond) = (self.clone(), env.clone(), t.while_);
        let cond = move |rt: &Runtime| match cond {
            Some(c) => Ok(ctx.eval(rt, c, &e)?.truthy()),
            None => Ok(true),
        };
        let name = format!("{word} timer in {}", self.module_of(t.file));
        let scene = el.map(|e| e.scene);
        let loc = Rc::new(super::Site {
            what: name.as_str().into(),
            file: t.file,
            span: t.span,
            node: scene,
            component: env.component,
            scope: env.fault_scope(),
            reported: Default::default(),
        });
        let (vm, e, body, me, l) = (
            self.vm.clone(),
            env.clone(),
            t.body,
            self.clone(),
            loc.clone(),
        );
        let el = el.cloned();
        // A fire while the previous run is still suspended at an `await`
        // is skipped: one run of a timer at a time, so a slow `await`
        // neither piles up runs nor lets an older run write after a newer
        // one (docs/internal/decisions.md, wave2-vm).
        let last: Rc<Cell<Option<strand_core::Task>>> = Rc::default();
        let run = move |rt: &Runtime| {
            if last.get().is_some_and(|t| !t.is_finished(rt)) {
                return Ok(());
            }
            let ctx = Ctx::event_ctx(el.as_ref(), "timer", Vec::new());
            let fut = vm.handler(rt, body, e.clone(), Frame::new(), ctx);
            last.set(Some(rt.spawn(me.reporting(l.clone(), fut))));
            Ok(())
        };
        let (dur, cond) = (Rc::new(dur), Rc::new(cond));
        let (d, c) = (dur.clone(), cond.clone());
        let counts = move |rt: &Runtime| d(rt).is_ok() && c(rt).is_ok();
        let (dur, cond) = (move |rt: &Runtime| dur(rt), move |rt: &Runtime| cond(rt));
        let timer = match t.kind {
            TimerKind::After => rt.after_dyn(dur, cond, run),
            TimerKind::Every => rt.every_dyn(dur, cond, run),
        };
        rt.set_name(timer.id(), name.as_str());
        {
            // A reload: the new timer takes the old countdown over,
            // rescaled to its duration.
            let hkey: Rc<str> = format!("{}/t{}", env.ident(), self.sid(t.file, t.span)).into();
            let hash = self.hash(t.file, t.span);
            let site = rt.site_of(timer.id());
            if let Some(old) =
                self.take_handler(rt, &hkey, hash, site, crate::reconcile::EditClass::Timer)
                && let Some(ot) = old.timer
            {
                let _ = timer.rescale_from(rt, ot);
            }
            self.note_handler(
                rt,
                hkey,
                super::reload::HandlerRec {
                    site,
                    hash,
                    timer: Some(timer),
                    debounce: None,
                },
            );
        }
        let mut reads = vec![t.duration];
        reads.extend(t.while_);
        self.declare_reads(rt, timer.id(), &reads, env, &[]);
        self.declare_writes(rt, timer.id(), t.body, env);
        self.site(rt, timer.id(), name, t.file, t.span, env, scene);
        self.probe(rt, timer.id(), counts);
    }
}

/// The values of one longest strictly increasing subsequence of `seq`.
impl Ctx {
    /// The type an `on drop` handler's value parameter takes (`any` when
    /// it says none; `T` for `T?`). `None` for any other handler.
    fn drop_accepts(&self, h: &Handler) -> Option<Ty> {
        if !matches!(&h.event, Event::Element(n) if n == "drop") {
            return None;
        }
        let ty = h
            .params
            .first()
            .map_or(Ty::Any, |l| self.vm.prog.local(*l).ty.clone());
        Some(ty.non_null().clone())
    }
}

impl super::Instance {
    /// (M4) The current value of `drag:` source `node` (what dropping it
    /// delivers to `on drop`), if it is mounted with one.
    pub fn drag_value(&self, node: strand_scene::NodeId) -> Option<Value> {
        self.ctx.drags.borrow().get(&node).cloned()
    }

    /// (M6) A drop's `at` of `value` (a `drag:` source's) on virtualised
    /// list `list`, whose first `before` rows render could not see
    /// (`strand_render::HiddenRows`): one less when one of them is a copy
    /// of the dragged item by render's own test, so `at` counts the
    /// list's rows without its first copy, as spec.md 6.7 says and as
    /// `list.move(key, at)` takes it out. Render calls a row a copy when
    /// it holds a `drag:` source whose typed identity
    /// (`strand_scene::drag_identity`: the type's name, then a keyed
    /// record's key or else the value) is the dragged one's. A row not
    /// mounted has no `drag:` value, so its own are worked out from its
    /// item: its tree is walked and each `drag:` source in it evaluated
    /// as if it were mounted ([`probe::RowProbe`]; decisions.md m6-edges,
    /// m6-integration-w1). Render sends `before` only when it left out
    /// no mounted copy before the pointer and the source is not one of
    /// the list's rows. A list that is gone leaves `at` as it is.
    pub fn drop_at(&self, value: &Value, at: u32, list: strand_scene::NodeId, before: u32) -> u32 {
        let win = match self.ctx.list_windows.borrow().get(&list) {
            Some((_, win)) => win.clone(),
            None => return at,
        };
        let types = &self.ctx.vm.prog.types;
        let id = drag_identity(types, value);
        let hidden: Vec<(ValueKey, Value)> = {
            let all = win.all.borrow();
            all[..(before as usize).min(all.len())].to_vec()
        };
        let copy = hidden.iter().any(|(key, item)| {
            self.ctx
                .probe_row(&self.rt, &win.probe, key, item)
                .iter()
                .any(|d| drag_identity(types, d) == id)
        });
        if copy { at.saturating_sub(1) } else { at }
    }
}

/// (M6, spec.md 4.2) The other path a component's persisted `state`
/// `def` may be stored under: while the component's name is shared it
/// is stored as `a.Row.open`, and the bare `Row.open` it had while
/// unique is read once (when no other file's `Row` has a `state open`,
/// which could own it); while unique it is stored as `Row.open`, and
/// `a.Row.open`, from a time it was shared, wins (it is the newer).
/// The `bool` is whether the other path wins over a value already
/// stored. `None` for a state outside a component.
fn moved_path(prog: &crate::lower::Program, def: DefId, inst: &str) -> Option<(String, bool)> {
    let info = prog.def(def);
    let o = info.owner?;
    let comp = prog.def(o);
    if comp.kind != crate::hir::DefKind::Component {
        return None;
    }
    if prog.owner_name(o) == comp.name {
        return Some((
            format!("{}.{}{inst}.{}", comp.module, comp.name, info.name),
            true,
        ));
    }
    let others = prog.defs.iter().any(|x| {
        x.name == info.name
            && x.owner.is_some_and(|xo| {
                xo != o
                    && prog.def(xo).kind == crate::hir::DefKind::Component
                    && prog.def(xo).name == comp.name
            })
    });
    (!others).then(|| (format!("{}{inst}.{}", comp.name, info.name), false))
}

/// Moves a persisted value from `alt` to `path` (see [`moved_path`]):
/// when nothing is stored at `path`, or `prefer`. A value equal to the
/// default it was saved under is not carried (a new default would be
/// adopted for it), and with `prefer` an older copy at `path` is removed
/// so the default stands; one that differs is kept, stamped with today's
/// `default`. `alt` is forgotten either way, so a stale copy never comes
/// back. Best effort: a store that cannot be read or written keeps both.
fn migrate_persisted(
    store: &strand_core::persist::PersistStore,
    path: &str,
    alt: &str,
    default: &[u8],
    prefer: bool,
) {
    if store.is_read_only() || path == alt {
        return;
    }
    let Ok(Some(old)) = store.load(alt) else {
        return;
    };
    let here = matches!(store.load(path), Ok(Some(_)));
    if prefer || !here {
        let at_default = strand_core::persist::value_hash(&old.value) == old.default_hash;
        let moved = if at_default {
            // The newer copy says "the default": an older one at `path`
            // must not come back in its place.
            !here || store.remove(path).is_ok()
        } else {
            store.save(path, default, &old.value).is_ok()
        };
        if !moved {
            return;
        }
    }
    let _ = store.remove(alt);
}

/// A type's name as drag and drop matches it: the checker's display
/// name, with `path` read as `text` (a path converts to text both ways)
/// and a schema type the config shadows named plainly.
fn type_key(types: &crate::ty::TypeTable, ty: &Ty) -> String {
    let name = types.show(ty).to_string();
    let name = name.strip_prefix("builtin ").unwrap_or(&name);
    match name {
        "path" => "text".to_string(),
        n => n.to_string(),
    }
}

/// The type name a dragged value goes to render by (`Prop::Drag`), as
/// [`type_key`] names an `on drop` parameter's type.
pub(crate) fn drag_type(types: &crate::ty::TypeTable, v: &Value) -> String {
    type_key(types, &value_ty(v))
}

/// (M5) A dragged value's identity in `Prop::Drag`
/// (`strand_scene::drag_identity`): an FNV-1a hash, in hex, of its type
/// name and of its identity (a keyed record's key, else itself) in a
/// lossless encoding ([`identity_bytes`]), so values the language calls
/// equal (`==`, what `move` finds; one pin drawn on the dock of each
/// monitor) have equal identities, and values it does not (`["a, b"]`
/// and `["a", "b"]`) differ. Stable while a program runs, not between
/// programs: a record's or enum's index in the type table is part of it, so
/// a schema or config adding a type can change it.
fn drag_identity(types: &crate::ty::TypeTable, v: &Value) -> String {
    let mut bytes = drag_type(types, v).into_bytes();
    bytes.push(0);
    identity_bytes(&v.identity(types), &mut bytes);
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// `v` as bytes, tagged and length-prefixed, equal exactly when the
/// language's `==` (`builtins::equal`) holds: a number by its value
/// whatever its unit, a record by its type and fields, a function or an
/// element by which one it is (the language compares those by
/// reference), anything else by its debug form.
fn identity_bytes(v: &Value, out: &mut Vec<u8>) {
    let text = |out: &mut Vec<u8>, t: &str| {
        out.extend((t.len() as u64).to_le_bytes());
        out.extend(t.bytes());
    };
    let many = |out: &mut Vec<u8>, tag: u8, xs: &[Value]| {
        out.push(tag);
        out.extend((xs.len() as u64).to_le_bytes());
        for x in xs {
            identity_bytes(x, out);
        }
    };
    match v {
        Value::Null => out.push(0),
        Value::Unit => out.push(1),
        Value::Bool(b) => out.extend([2, u8::from(*b)]),
        Value::Num(n, _) => {
            out.push(3);
            let n = if *n == 0.0 { 0.0 } else { *n };
            out.extend(n.to_bits().to_le_bytes());
        }
        Value::Text(t) => {
            out.push(4);
            text(out, t);
        }
        Value::Color(c) => {
            out.push(5);
            out.extend(c.to_rgba8());
        }
        Value::Enum(e, i) => {
            out.push(6);
            out.extend(e.0.to_le_bytes());
            out.extend(i.to_le_bytes());
        }
        Value::Record(r) => {
            out.push(7);
            out.extend(r.ty.0.to_le_bytes());
            many(out, 8, &r.fields);
        }
        Value::List(xs) => many(out, 9, xs),
        Value::Commas(xs) => many(out, 10, xs),
        Value::Spaced(xs) => many(out, 11, xs),
        Value::Fn(f) => {
            out.push(12);
            out.extend((Rc::as_ptr(f) as usize as u64).to_le_bytes());
        }
        Value::Node(n) => {
            out.push(13);
            out.extend((Rc::as_ptr(n) as usize as u64).to_le_bytes());
        }
        Value::Service(s) => {
            out.push(14);
            text(out, s);
        }
        other => {
            out.push(15);
            text(out, &format!("{other:?}"));
        }
    }
}

/// (M4) What a dragged value gives other programs, after its type name
/// in `Prop::Drag` (`strand_scene::drag_export` reads it): `[kind,
/// items…]` for text, a `Drop` and an `App`; `None` for values with no
/// form outside Strand.
fn drag_export(types: &crate::ty::TypeTable, v: &Value) -> Option<Vec<PropValue>> {
    let kw = |k: &str| PropValue::Keyword(k.into());
    let text = |v: &Value| v.as_text().map(|t| PropValue::Text(t.to_string()));
    match v {
        Value::Text(t) => Some(vec![kw("text"), PropValue::Text(t.to_string())]),
        Value::Record(_) => match drag_type(types, v).as_str() {
            "App" => Some(vec![kw("app"), text(v.field(types, "id")?)?]),
            "Drop" => {
                let kind = v.field(types, "kind")?.show(types);
                let mut out = vec![kw(&kind)];
                match kind.as_str() {
                    "files" => {
                        out.extend(v.field(types, "files")?.as_list()?.iter().filter_map(text))
                    }
                    "text" => out.push(text(v.field(types, "text")?)?),
                    "app" => out.push(text(v.field(types, "app")?.field(types, "id")?)?),
                    _ => return None,
                }
                Some(out)
            }
            _ => None,
        },
        _ => None,
    }
}

/// The type of a value, as far as drag and drop tells types apart.
fn value_ty(v: &Value) -> Ty {
    use crate::vm::value::Num;
    match v {
        Value::Bool(_) => Ty::BOOL,
        Value::Num(_, Num::Int) => Ty::INT,
        Value::Num(_, Num::Px | Num::Ch) => Ty::LENGTH,
        Value::Num(_, Num::Percent) => Ty::PERCENT,
        Value::Num(_, Num::Deg) => Ty::ANGLE,
        Value::Num(_, Num::Ms) => Ty::DURATION,
        Value::Num(..) => Ty::FLOAT,
        Value::Text(_) => Ty::TEXT,
        Value::Color(_) => Ty::Prim(crate::ty::Prim::Color),
        Value::Enum(e, _) => Ty::Enum(*e),
        Value::Record(r) => Ty::Record(r.ty),
        Value::List(items) => Ty::List(Box::new(items.first().map_or(Ty::Any, value_ty)), false),
        Value::Null => Ty::Null,
        _ => Ty::Any,
    }
}

/// True if an `on drop` taking `want` takes `v`: as a call would, so an
/// `int` fits a `float` parameter and an empty list (whose items say no
/// type) fits any list type.
/// A value of no type drag and drop names fits only an untyped one.
pub(crate) fn drop_matches(types: &crate::ty::TypeTable, want: &Ty, v: &Value) -> bool {
    let t = value_ty(v);
    if t.is_lenient() {
        return want.is_lenient();
    }
    types.assignable(&t, want)
}

/// The dragged type names (`Prop::Drag`, from [`drag_type`]) an `on
/// drop` taking `want` accepts (`Prop::Accepts`), so render matches by
/// name what [`drop_matches`] takes: `want`'s own name, the scalar types
/// that fit it (`int` for `float`), and for a list type the empty list
/// (`[any]`) and lists of those scalars.
fn accept_keys(types: &crate::ty::TypeTable, want: &Ty) -> Vec<String> {
    use crate::ty::Prim::*;
    const SCALARS: [crate::ty::Prim; 15] = [
        Bool, Int, Float, Length, Percent, Angle, Duration, Color, Paint, Text, Path, Font, Shadow,
        Insets, Corners,
    ];
    if want.is_lenient() {
        return vec!["any".into()];
    }
    let mut keys = vec![type_key(types, want)];
    let mut add = |t: Ty| {
        let k = type_key(types, &t);
        if !keys.contains(&k) {
            keys.push(k);
        }
    };
    let fits = |p: crate::ty::Prim| -> Vec<crate::ty::Prim> {
        SCALARS
            .into_iter()
            .filter(|c| *c != p && types.assignable(&Ty::Prim(*c), &Ty::Prim(p)))
            .collect()
    };
    match want {
        Ty::Prim(p) => fits(*p).into_iter().for_each(|c| add(Ty::Prim(c))),
        Ty::List(item, _) => {
            add(Ty::List(Box::new(Ty::Any), false));
            if let Ty::Prim(p) = &**item {
                fits(*p)
                    .into_iter()
                    .for_each(|c| add(Ty::List(Box::new(Ty::Prim(c)), false)));
            }
        }
        _ => {}
    }
    keys
}

fn longest_increasing(seq: &[usize]) -> Vec<usize> {
    // tails[l]: index into seq of the smallest tail of a run of length l+1.
    let mut tails: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; seq.len()];
    for (i, &x) in seq.iter().enumerate() {
        let l = tails.partition_point(|&t| seq[t] < x);
        if l > 0 {
            prev[i] = Some(tails[l - 1]);
        }
        if l == tails.len() {
            tails.push(i);
        } else {
            tails[l] = i;
        }
    }
    let mut out = Vec::with_capacity(tails.len());
    let mut cur = tails.last().copied();
    while let Some(i) = cur {
        out.push(seq[i]);
        cur = prev[i];
    }
    out.reverse();
    out
}

/// A monitor's identity as the bars know it: its `id` (make, model and
/// description), or its connector name when the host gives no id.
fn screen_key(types: &crate::ty::TypeTable, sc: &Value) -> String {
    match sc.field(types, "id").and_then(Value::as_text) {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => sc
            .field(types, "name")
            .and_then(Value::as_text)
            .unwrap_or("")
            .to_string(),
    }
}

/// The elements of a component call's children that the caller's scope
/// owns (not inside `for` items, which own theirs).
fn slot_elements(nodes: &[Node], out: &mut std::collections::BTreeSet<crate::hir::NodeIdx>) {
    for n in nodes {
        match n {
            Node::Element(e) => {
                out.insert(e.node);
                slot_elements(&e.children, out);
            }
            Node::If { then, else_, .. } => {
                slot_elements(then, out);
                slot_elements(else_, out);
            }
            Node::Match { arms, .. } => {
                for a in arms {
                    slot_elements(a, out);
                }
            }
            _ => {}
        }
    }
}

/// Which declarations [`Ctx::declare_only`] makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decls {
    Both,
    States,
    Lets,
}

/// The `let`s and `state`s of a body: in its elements, not in `if`/
/// `match` branches (each branch declares its own as it mounts), `for`
/// items or components (they have their own scope).
fn collect_decls<'a>(
    nodes: &'a [Node],
    lets: &mut Vec<(DefId, ChunkId)>,
    states: &mut Vec<&'a crate::lower::State>,
) {
    for n in nodes {
        match n {
            Node::Let { def, value } => lets.push((*def, *value)),
            Node::State(s) => states.push(s),
            Node::Element(e) if !matches!(e.kind, ElementKind::Component(_)) => {
                collect_decls(&e.children, lets, states)
            }
            _ => {}
        }
    }
}

/// Acquire (`on`) or release what a scope holds of the services: each
/// service, and the fields it reads directly. A service is acquired
/// before its fields and released after them.
pub(crate) fn hold_services(
    host: &dyn crate::vm::ServiceHost,
    rt: &Runtime,
    uses: &crate::lower::ServiceUses,
    on: bool,
) {
    if on {
        for (s, f) in uses {
            match f {
                None => host.acquire(rt, s),
                Some(f) => host.acquire_field(rt, s, f),
            }
        }
    } else {
        for (s, f) in uses.iter().rev() {
            match f {
                None => host.release(rt, s),
                Some(f) => host.release_field(rt, s, f),
            }
        }
    }
}

/// (list-start) A `list`'s changed start is its `results.selected_index`
/// in the flush that changes it, before the `on change` handlers and what
/// reads it run, while the user has not moved the selection since it last
/// started: the router takes it as it settles that diff (decisions.md
/// list-start). Below 0 is the first row, as render reads it. Its write is
/// run as input (`Runtime::as_input`), uncounted by the write-rate guard,
/// as the router's own report of the place is. Its first
/// value is left to the end of the tick (`Instance::read_starts`), so an
/// `on change` mounted with the list hears it as it did, rather than
/// taking it for its first value.
fn read_start(rt: &Runtime, memo: strand_core::Memo<PropOut>, state: &Rc<NodeState>) {
    let index = state.selected_index(rt);
    let st = state.clone();
    let mut first = true;
    let effect = rt.effect(move |rt| {
        let out = memo.get(rt);
        rt.untrack(|rt| {
            let first = std::mem::replace(&mut first, false);
            let Ok(PropOut {
                value: PropValue::Number(f),
                ..
            }) = out
            else {
                return Ok(());
            };
            if !f.is_finite() {
                return Ok(());
            }
            // The router takes the start as the list's place, as it would
            // a key: the write is input's, not counted by the write-rate
            // guard, so a start that changes every frame (a search a key
            // repeats) is neither a feedback loop nor held.
            if !first && !st.list_moved.get() {
                rt.as_input(|rt| index.set(rt, Value::int(i64::from(f as u32))))?;
            }
            Ok(())
        })
    });
    let _ = rt.reads_from(effect.id(), &[memo.id()]);
    let _ = rt.writes_to(effect.id(), index.id());
    rt.set_name(effect.id(), "list start");
}

#[cfg(test)]
mod tests {
    use super::longest_increasing;
    use std::rc::Rc;

    #[test]
    fn longest_increasing_runs() {
        assert_eq!(longest_increasing(&[]), Vec::<usize>::new());
        assert_eq!(longest_increasing(&[0, 1, 2]), [0, 1, 2]);
        // One item moved from the front to the back.
        assert_eq!(longest_increasing(&[1, 2, 3, 0]), [1, 2, 3]);
        assert_eq!(longest_increasing(&[3, 0, 1, 2]), [0, 1, 2]);
        assert_eq!(longest_increasing(&[2, 1, 0]).len(), 1);
    }

    /// An element under an `if` keeps its state across remounts (it is
    /// owned by the enclosing surface's `Env`); its conditional ids are
    /// claimed once per mount, not once more on every remount.
    #[test]
    fn a_remounted_elements_conditional_ids_are_claimed_once() {
        use crate::instantiate::{Instance, Storage};
        use crate::vm::Value;
        use crate::vm::schema_host::SchemaHost;
        let mut map = crate::SourceMap::new();
        map.add(
            "cond.strand",
            "export state c = true\n\
             bar B {\n\
               if c { box { when true { id: n }; text \"x\" } }\n\
               text \"{n.hover}\"\n\
             }\n"
            .to_string(),
        );
        let compiled = crate::compile(&map);
        assert_eq!(compiled.errors(), 0, "{:#?}", compiled.diagnostics);
        let program = std::sync::Arc::new(crate::lower::lower(
            &compiled.program,
            crate::schema::Schema::builtin(),
        ));
        let rt = strand_core::Runtime::new();
        let host = Rc::new(SchemaHost::mock(&rt, &program.types));
        let screen = host.record(
            "Screen",
            &[
                ("id", Value::text("Mock | DP-1 | Display")),
                ("name", Value::text("DP-1")),
                ("make", Value::text("Mock")),
                ("model", Value::text("DP-1")),
                ("description", Value::text("Display")),
            ],
        );
        host.set(&rt, "screens.all", Value::list(vec![screen]))
            .unwrap();
        let inst = Instance::new(&rt, program, host.clone(), Storage::none());
        inst.flush();
        for _ in 0..20 {
            inst.set("cond.c", Value::Bool(false)).unwrap();
            inst.flush();
            inst.set("cond.c", Value::Bool(true)).unwrap();
            inst.flush();
        }
        let em = inst.ctx.em.borrow();
        let claims: Vec<usize> = em
            .nodes
            .values()
            .map(|n| n.state.claims.borrow().len())
            .filter(|n| *n > 0)
            .collect();
        assert_eq!(claims, [1], "claims per element holding a conditional id");
    }
}
