//! Instantiation: a lowered [`Program`] mounted on a `strand-core`
//! runtime, emitting one [`SceneDiff`] per tick.
//!
//! [`Instance::new`] declares every file's `state`s and `let`s, starts
//! the top-level handlers and timers, mounts the surfaces (a `bar` once
//! per monitor of the `screens` service, with `screen` in scope) and
//! builds the token table. Every bound prop is a core memo the emitter
//! watches; `when` blocks are folded into it in source order (later
//! wins). `if`/`match` and `for` are effects that mount and unmount
//! fragments; keyed lists apply `VecDiff`s so items keep their identity
//! and state. Each [`Instance::tick`] runs the core tick and turns what it
//! changed into one diff: the structural ops made during the flush, then
//! the changed props, then a new token table if one changed.
//!
//! Input from the render thread comes back through
//! [`Instance::event`] (`on click` and friends, routed to the innermost
//! element with a handler, passed on by `propagate()`),
//! [`Instance::set_flag`] (`hover`, `pressed`, `focused`, `selected`),
//! [`Instance::set_size`] (layout facts) and [`Instance::write`] (`<->`
//! writes from widgets).

mod chain;
mod convert;
pub(crate) use convert::canvas_paint;
mod edges;
mod emit;
mod history;
pub use history::HistoryInfo;
pub mod inspect;
mod lock;
mod mirror;
mod mount;
mod outputs;
mod overlay;
mod reload;
mod report;
mod starts;
pub mod theme;

pub use outputs::{OutputChange, OutputContent};

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use strand_core::{Diagnostic, Error, Memo, NodeId as CoreId, Runtime, Scope};
use strand_scene::{
    Color, NodeId, NodeKind, Prop as SceneProp, PropValue, SceneDiff, SceneOp, TokenTable,
    Transition,
};

pub use convert::{
    BEZIER_DURATION, from_prop, prop_value, prop_value_for, token_entry, transition,
};
pub use emit::PropOut;
pub use lock::{IGNORED_CLOSE, SessionLock};
pub use mirror::{SceneMirror, show, show_expr};
pub use mount::{DEFAULT_LIST_WINDOW, MAX_LIST_WINDOW};
pub use overlay::{TOKENS_FILE, TokenOverlay};
pub use report::{CellTap, CellWrite};

use crate::hir::{DefId, DefKind};
use crate::lower::{Node, Program, TokenDef};
use crate::source::FileId;
use crate::syntax::Span;
use crate::vm::value::{NodeState, Value};
use crate::vm::{EventCtx, ServiceHost, Vm, VmHooks};
use emit::{Emitter, FragId};

/// A fragment of the mounted tree (see the `emit` module).
pub(crate) struct Frag {
    pub parent: Option<FragId>,
    pub children: Vec<FragId>,
    /// Children taken off the scene but kept (parked bars): not in
    /// `children`, still unmounted with this fragment.
    pub parked: Vec<FragId>,
    pub scene: Option<NodeId>,
    pub scope: Option<Scope>,
    /// Element and component levels above and including this fragment
    /// (see [`MAX_MOUNT_DEPTH`]).
    pub depth: u32,
    /// (M5) A `for`'s fragment: what is mounted in it is that `for`'s
    /// rows (`Emitter::in_rows`).
    pub rows: bool,
}

/// How many elements and components may nest at run time: the parser's
/// tree-depth bound. A component that keeps mounting itself (through an
/// `if`, a `match`, a `for` or an on-demand element, which the static
/// cycle check lets through) stops here with a located error instead of
/// hanging or exhausting memory.
pub const MAX_MOUNT_DEPTH: u32 = 256;

/// (M4) How long a keyframes block with no `duration:` plays.
pub const KEYFRAMES_DURATION: Duration = Duration::from_millis(300);

/// (list-start) How many times a tick flushes again for the starts it
/// read as lists' places ([`Instance::tick`]): a start that changes with
/// what reads it settles in one, and one that never settles is left to
/// the router after these.
const MAX_START_PASSES: usize = 3;

/// Which node flag render reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeFlag {
    Hover,
    Pressed,
    Focused,
    Selected,
    /// (window) A `window`'s compositor states (`w.maximized` …); its
    /// `focused` is the compositor's activated state.
    Maximized,
    Fullscreen,
    Tiled,
    Decorated,
    /// (oi-lock) A `thumbnail` has nothing to show (`t.blank`): its
    /// window went, its screen could not be captured, or inside a lock
    /// its monitor has no still from before the lock.
    Blank,
}

/// A runtime error, located: the error overlay's red outline and
/// click-to-`$EDITOR`, and the inspector's provenance, start here.
#[derive(Clone, Debug, PartialEq)]
pub struct RuntimeError {
    /// What failed: `text.text` (a prop), `every timer in toasts`, `on
    /// click`, `for x in …`, `state dnd`.
    pub what: String,
    /// The error value.
    pub error: Error,
    /// The file and span of the failing operation (the innermost: a prop
    /// failing because a `let` it reads failed points into the `let`),
    /// else of the binding, handler or timer that failed.
    pub file: Option<FileId>,
    pub span: Option<Span>,
    /// The scene node whose prop (or handler) failed.
    pub node: Option<NodeId>,
    /// The component whose instance it happened in.
    pub component: Option<DefId>,
    /// The core scope of that instance: [`Instance::freeze`] suspends it.
    pub scope: Option<CoreId>,
    /// (handler-fault) Raised by a handler's body (`on`, `after`,
    /// `every`): a value that ends that run only (spec.md 8.3), so
    /// [`Instance::freeze`] freezes nothing for it.
    pub handler: bool,
    /// The core node whose run failed (a prop's memo, an `if`'s or a
    /// `for`'s effect, a timer): once what it computes has a value again
    /// the fault is over ([`Update::recovered`]). `None` for one only a
    /// reload ends.
    pub source: Option<CoreId>,
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.what, self.error)
    }
}

impl RuntimeError {
    /// The message as text (`what: error`).
    pub fn message(&self) -> String {
        self.to_string()
    }

    /// True if the message contains `s` (tests).
    pub fn contains(&self, s: &str) -> bool {
        self.to_string().contains(s)
    }
}

/// Drops a parked bar by its monitor's key; true if one was parked.
pub(crate) type Forget = dyn Fn(&Runtime, &Value) -> bool;

/// Disposes the cells a closed popup kept for a keyed `for`'s rows whose
/// key its data no longer has ([`Ctx::sweep_kept`]).
pub(crate) type Sweep = dyn Fn(&Runtime);

/// Services a mounted scope reads ([`Ctx::hold`]).
pub(crate) struct Hold {
    pub scope: Option<CoreId>,
    pub services: Arc<crate::lower::ServiceUses>,
    /// The scope wants them (mounted, or its surface shown).
    pub want: bool,
    /// Blocked scopes it is under: a hidden surface's content, a parked
    /// bar. Held only while this is 0.
    pub blocks: u32,
    /// Acquired now.
    pub acquired: bool,
}

/// Where a binding, handler or timer comes from, for its errors.
#[derive(Clone, Debug)]
pub(crate) struct Site {
    pub what: Rc<str>,
    pub file: FileId,
    pub span: Span,
    pub node: Option<NodeId>,
    pub component: Option<DefId>,
    pub scope: Option<CoreId>,
    /// (build-ready review) A handler's error last reported, until a run
    /// of it completes: the same error again is not reported again, so a
    /// timer failing every tick is one fault, not one a tick. With the
    /// [`Ctx::fault_epoch`] it was reported in: a later epoch (a new
    /// `strand watch`) hears it again.
    pub reported: std::cell::RefCell<Option<(u64, String)>>,
}

/// What one tick produced.
#[derive(Debug, Default)]
pub struct Update {
    /// The tick's scene diff (possibly empty).
    pub diff: SceneDiff,
    /// Runtime errors, as values: failing bindings and handlers, with
    /// what failed and where.
    pub errors: Vec<RuntimeError>,
    /// Faults [`Instance::freeze`] held that are over: what failed has a
    /// value again, so the component runs on and its outline is off.
    pub recovered: Vec<RuntimeError>,
    /// Write-rate throttling, cancelled handlers and other notices.
    pub diagnostics: Vec<Diagnostic>,
    /// Lowering's warnings and persisted cells kept although their
    /// default changed, as lines.
    pub notices: Vec<String>,
    /// The persisted cells kept over a changed default (also in
    /// `notices`), for the overlay's `[reset]`.
    pub kept: Vec<crate::reconcile::KeptCell>,
}

/// A live persisted cell and its path.
pub(crate) type PersistedCell = (String, Rc<strand_core::Persisted<Value>>);

/// A parked bar's cell kept across a reload, with the program that made
/// it.
pub(crate) type ParkedCell = (reload::CellRec, Arc<Program>);

/// Whether what a failing `if`, `for`, timer or `on change` reads
/// computes now, asked without running it ([`Ctx::probe`]).
pub(crate) type Probe = Rc<dyn Fn(&Runtime) -> bool>;

/// The shared state of an instance (held by the closures the runtime
/// runs).
pub(crate) struct Ctx {
    pub vm: Rc<Vm>,
    pub em: RefCell<Emitter>,
    pub storage: Storage,
    /// Live persisted cells with their paths (`@reset`, the reconciler's
    /// `redeclare`), by signal id so an unmount removes its cell in O(1).
    pub persisted: RefCell<std::collections::HashMap<CoreId, PersistedCell>>,
    pub errors: RefCell<Vec<RuntimeError>>,
    /// Bindings, handlers and timers by core id, for locating their
    /// errors (removed when their scope goes).
    pub sites: RefCell<std::collections::HashMap<CoreId, Rc<Site>>>,
    /// Services each mounted scope reads, by token.
    pub holds: RefCell<std::collections::HashMap<u64, Hold>>,
    pub next_hold: Cell<u64>,
    /// Scopes whose holds are let go (a hidden surface's content, a
    /// parked bar), with how many reasons each.
    pub blocked: RefCell<std::collections::HashMap<CoreId, u32>>,
    /// Mounted settings files (the watcher's `reload_settings`).
    pub settings: RefCell<Vec<std::rc::Weak<crate::vm::SettingsSlot>>>,
    /// The length `settings` is next pruned of unmounted entries at
    /// (doubles with what survives: amortised O(1) per mount).
    pub settings_prune_at: Cell<usize>,
    /// Per-monitor bar lists: forget a parked monitor's bar by key.
    pub forgetters: RefCell<Vec<std::rc::Weak<Forget>>>,
    /// Mounted keyed `for`s: each disposes the kept cells of its rows
    /// whose key the data dropped, when a popup closes.
    pub sweepers: RefCell<Vec<std::rc::Weak<Sweep>>>,
    /// The length `sweepers` is next pruned of unmounted entries at, as
    /// `settings_prune_at`.
    pub sweepers_prune_at: Cell<usize>,
    pub notices: RefCell<Vec<String>>,
    /// Persisted cells kept over a changed default since the last tick.
    pub kept: RefCell<Vec<crate::reconcile::KeptCell>>,
    play_seq: Cell<u32>,
    /// (build-ready review) Bumped by [`Instance::report_faults_again`]
    /// and (lock-fault-epoch) when a lock session begins:
    /// a handler's repeated error is reported again once in each epoch.
    pub fault_epoch: Cell<u64>,
    /// Reload identities and handler hashes of the program (`None`: made
    /// from a bare program, keyed by span).
    pub identity: Option<Arc<crate::reconcile::Identity>>,
    pub hashes: Option<Arc<crate::reconcile::Hashes>>,
    /// What is mounted, by reload key (the next reload's carry).
    pub registry: RefCell<reload::Registry>,
    /// A reload in progress: the old instance's registry.
    pub carry: RefCell<Option<reload::Carry>>,
    /// Cells a reload kept waiting for their content to mount again: a
    /// parked bar's (its monitor unplugged) and a closed popup's (with a
    /// windowed list's off-window rows). A keyed `for`'s sweeper disposes
    /// those of its rows whose key its data dropped, when a popup closes.
    pub pending: RefCell<HashMap<Rc<str>, ParkedCell>>,
    /// Reload idents of parked bar instances.
    pub parked: RefCell<std::collections::HashSet<Rc<str>>>,
    /// Persisted paths a reload handed from an old cell to a new one.
    pub handover: RefCell<Vec<String>>,
    /// Runtime faults outlined in red: the node and the border it had.
    pub outlined: RefCell<HashMap<NodeId, Option<PropValue>>>,
    /// The faults [`Instance::freeze`] was given that still stand.
    pub standing: RefCell<Vec<RuntimeError>>,
    /// How to ask whether a failed effect would run now, by its node.
    pub probes: RefCell<HashMap<CoreId, Probe>>,
    /// Props whose value names an element (`nav: results`), with the
    /// element they name now: set at the end of each tick to the scene
    /// node it has then, once everything is mounted. It may not be
    /// mounted yet (`nav: results` above the `list { id: results }`, or
    /// inside an `if` that turns true later), and a remount (its `page`
    /// shown again) gives it a new node without the prop's memo running
    /// again; one that is not on the scene names nothing (`Unset`).
    /// Kept while the naming node lives and its binding names the
    /// element (nav-remount).
    pub node_props: RefCell<Vec<(NodeId, SceneProp, Rc<NodeState>)>>,
    /// Components that hit [`MAX_MOUNT_DEPTH`] in the mount in progress:
    /// not mounted again until it returns, so a recursion that fans out
    /// (`C` mounting two `C`s) costs one path to the cap, not 2^256.
    pub runaway: RefCell<std::collections::HashSet<DefId>>,
    /// Element mounts in progress on the stack (0 between mounts).
    pub mounting: Cell<u32>,
    /// Reload keys of the cells a closed popup's content kept (the
    /// `state`s of components in it) while the content is unmounted:
    /// they are bound again, values and all, when it opens.
    pub closed: RefCell<std::collections::HashSet<Rc<str>>>,
    /// The session lock as reported (`lock.rs`), carried across reloads;
    /// `None` only before the boot mounts.
    pub lock: RefCell<Option<Rc<lock::LockTrack>>>,
    /// (M4) Mounted virtualised lists, by `list` node: what moves each
    /// one's window ([`Instance::set_list_window`]) and (M6) the window
    /// itself, every item in order ([`Instance::drop_at`]).
    pub list_windows: RefCell<HashMap<NodeId, mount::WindowEntry>>,
    /// (M4) The order of each `pages`' pages (directional transitions).
    pub pages: RefCell<mount::PagesOrder>,
    /// (M4) Each mounted `drag:` source's current value, by node: what a
    /// drop of that node delivers ([`Instance::drag_value`]).
    pub drags: RefCell<HashMap<NodeId, Value>>,
    /// (M6) The local file each bound `image`, `svg` or `lottie` source
    /// draws, by its binding's slot ([`Instance::asset_files`]).
    pub(crate) assets: RefCell<HashMap<usize, PathBuf>>,
    /// (M6) `assets` changed since [`Instance::take_assets_changed`].
    pub(crate) assets_changed: Cell<bool>,
    /// (M5) The other-mode memo while something holds it (`theme.rs`).
    pub(crate) other: RefCell<Option<theme::OtherHold>>,
    /// (M5) Mounted `file` outputs (`outputs.rs`).
    pub(crate) outputs: RefCell<Vec<outputs::Slot>>,
    pub(crate) next_output: Cell<u64>,
    /// (M5) The outputs' shared check of the palette with no fallback
    /// (`outputs.rs`).
    pub(crate) palette_ok: Cell<Option<Memo<()>>>,
    /// (M5) Other-mode holds let go while the runtime was disposing,
    /// released at the next take.
    pub(crate) releases: Cell<usize>,
    /// (M5) The token table memo, once `boot` made it.
    pub(crate) tokens_memo: Cell<Option<Memo<TokenTable>>>,
    /// (review) The token tables being made ([`Ctx::table_with`]), the
    /// innermost last: what a token's value reads of another.
    making: RefCell<Vec<TokenTable>>,
    /// (M6) The palette the token table is made over
    /// ([`Ctx::current_palette`]), which `$palette.<name>` outside
    /// templates reads too.
    pub(crate) palette_memo: Cell<Option<Memo<Rc<strand_theme::Palette>>>>,
    /// (report review) Each cell's core ids (a settings file's: each
    /// field's) to its registry key, noted as it mounts, so the cell tap
    /// reads only the cells a tick wrote. An entry outlives its cell; a
    /// lookup checks the key still holds that id.
    pub(crate) cell_ids: RefCell<HashMap<CoreId, Rc<str>>>,
    /// (report review) Cells a glitch report leaves out entirely: a
    /// `lock` surface's own (and its components'), and each a password
    /// input's `text` or `value` is bound to two-way.
    pub(crate) secret_cells: RefCell<std::collections::HashSet<CoreId>>,
    /// (final-review) What each cell's holder does when it goes; one map
    /// through every reload ([`reload::CellEnds`]).
    pub(crate) cell_ends: RefCell<Rc<reload::CellEnds>>,
    /// (report review) The instance-tree scopes of mounted `lock`
    /// surfaces (a per-screen one's prefix).
    pub(crate) lock_scopes: RefCell<std::collections::HashSet<Rc<str>>>,
    /// (lockmon) Each mounted instance of the lock (`<prefix>[<screen>]`)
    /// and its prefix, for [`SceneProp::Twin`] keys.
    pub(crate) lock_instances: RefCell<HashMap<Rc<str>, Rc<str>>>,
    /// (lockmon) The lock's own timers and handlers, run once for all
    /// its instances ([`lock::LockLogic`]).
    pub(crate) lock_logic: RefCell<Option<Rc<lock::LockLogic>>>,
    /// (history) The instance's kept graph histories (shared by every
    /// `Ctx` of its reloads; set by the boot).
    pub(crate) history: RefCell<Rc<history::Histories>>,
    /// (window) What handlers asked of windows this step, in order
    /// (`SceneDiff::window_asks`).
    pub(crate) window_asks: RefCell<Vec<(NodeId, strand_scene::WindowAsk)>>,
    /// (keyboard) What handlers asked of nodes this step, in order
    /// (`SceneDiff::asks`).
    pub(crate) asks: RefCell<Vec<(NodeId, strand_scene::NodeAsk)>>,
    /// (keyboard) A selection action on an element that is no list was
    /// told to the tick's notices: once, or a timer repeats it for ever.
    pub(crate) not_a_list: Cell<bool>,
    /// (keyboard) So was a scroll action on an element that does not scroll.
    pub(crate) not_a_scroll: Cell<bool>,
    /// (audit-reload-queues) The hooks of earlier programs' VMs that
    /// handlers kept across reloads still run on, pointed at this one.
    pub(crate) forwards: RefCell<Vec<Rc<Forward>>>,
}

/// (audit-reload-queues) A VM a reload replaced keeps running the
/// handlers kept with an `await` in flight; its `play`, `propagate`,
/// window and element asks go to the instance's current [`Ctx`] through
/// this, so they reach the tree the host now shows. Kept nodes keep their
/// element state and scene id, so those carry over as they are; a
/// keyframes block, named by the old program's id, is found in the new
/// program by its file, owner and name.
pub(crate) struct Forward {
    /// The replaced VM (`Weak`: once no kept task holds it, this goes).
    old: std::rc::Weak<Vm>,
    to: RefCell<std::rc::Weak<Ctx>>,
}

impl Forward {
    fn to(&self) -> Option<Rc<Ctx>> {
        self.to.borrow().upgrade()
    }
}

/// The new program's keyframes block that `d` of `old` is: the same
/// file (by module), owner (by name) and name.
fn same_keyframes(old: &Program, d: DefId, new: &Program) -> Option<DefId> {
    let owner = |p: &Program, o: Option<DefId>| o.map(|o| p.def(o).name.clone());
    let od = old.def(d);
    let oo = owner(old, od.owner);
    let mut found = new.keyframes.keys().filter(|nd| {
        let nd = new.def(**nd);
        nd.name == od.name && nd.module == od.module && owner(new, nd.owner) == oo
    });
    match (found.next(), found.next()) {
        (Some(nd), None) => Some(*nd),
        _ => None,
    }
}

impl VmHooks for Forward {
    fn play(&self, rt: &Runtime, node: &Rc<NodeState>, keyframes: DefId) {
        let (Some(to), Some(old)) = (self.to(), self.old.upgrade()) else {
            return;
        };
        match same_keyframes(&old.prog, keyframes, &to.vm.prog) {
            Some(d) => to.play(rt, node, d),
            None => to.error("play", Error::failed("its keyframes are gone")),
        }
    }

    fn propagate(&self, rt: &Runtime, ctx: &EventCtx) {
        if let Some(to) = self.to() {
            to.propagate(rt, ctx);
        }
    }

    fn palette(&self, rt: &Runtime, name: &str) -> Result<Option<strand_scene::PropValue>, Error> {
        match self.to() {
            Some(to) => to.palette(rt, name),
            None => Ok(None),
        }
    }

    fn window(&self, rt: &Runtime, node: &Rc<NodeState>, ask: strand_scene::WindowAsk) {
        if let Some(to) = self.to() {
            to.window(rt, node, ask);
        }
    }

    fn ask(&self, rt: &Runtime, node: &Rc<NodeState>, ask: strand_scene::NodeAsk) {
        if let Some(to) = self.to() {
            to.ask(rt, node, ask);
        }
    }

    fn token(
        self: Rc<Self>,
        rt: &Runtime,
        e: &strand_scene::TokenExpr,
    ) -> Option<strand_scene::PropValue> {
        self.to()?.token(rt, e)
    }
}

impl Ctx {
    /// (M6) The file the binding of `slot` draws now (`None`: none, or
    /// unbound), for [`Instance::asset_files`].
    pub(crate) fn set_asset(&self, slot: &Rc<()>, file: Option<PathBuf>) {
        let key = Rc::as_ptr(slot) as usize;
        let mut assets = self.assets.borrow_mut();
        let changed = match file {
            Some(f) => assets.insert(key, f.clone()).is_none_or(|old| old != f),
            None => assets.remove(&key).is_some(),
        };
        if changed {
            self.assets_changed.set(true);
        }
    }

    /// `id`'s `prop` names element `node` now (`None`: no element). Its
    /// value is set at the tick's end ([`Ctx::settle_node_props`]).
    pub(crate) fn name_node(&self, id: NodeId, prop: SceneProp, node: Option<Rc<NodeState>>) {
        let mut named = self.node_props.borrow_mut();
        let at = named.iter().position(|(i, p, _)| *i == id && *p == prop);
        match (at, node) {
            (Some(at), Some(n)) => named[at].2 = n,
            (None, Some(n)) => named.push((id, prop, n)),
            (Some(at), None) => {
                named.swap_remove(at);
            }
            (None, None) => {}
        }
    }

    /// At the tick's end, once everything is mounted: each prop that
    /// names an element is set to the scene node the element has now,
    /// or unset while it has none (a node id that is gone is never sent:
    /// ids are reused). Props of nodes that are gone are let go.
    pub(crate) fn settle_node_props(&self) {
        let mut em = self.em.borrow_mut();
        self.node_props.borrow_mut().retain(|(id, prop, node)| {
            if !em.nodes.contains_key(id) {
                return false;
            }
            let value = node.scene.get().map_or(PropValue::Unset, PropValue::Node);
            em.set(*id, *prop, value, Transition::Default);
            true
        });
    }
}

impl VmHooks for Ctx {
    fn play(&self, rt: &Runtime, node: &Rc<NodeState>, keyframes: DefId) {
        let Some(id) = node.scene.get() else { return };
        let seq = self.play_seq.get().wrapping_add(1);
        self.play_seq.set(seq);
        // The sequence number makes a repeated `play shake` a new value.
        match self.keyframes(rt, keyframes, seq) {
            Ok(v) => self.em.borrow_mut().force(id, SceneProp::Play, v),
            Err(e) => self.error("play", e),
        }
    }

    fn propagate(&self, rt: &Runtime, ctx: &EventCtx) {
        let Some(scene) = ctx.scene else { return };
        if ctx.propagated.replace(true) {
            return;
        }
        let parent = self
            .em
            .borrow()
            .nodes
            .get(&scene)
            .and_then(|e| e.parent.filter(|_| !e.surface));
        if let Some(key) = &ctx.claim {
            self.next_claim(rt, parent, key, ctx.args.clone(), ctx.input);
        } else if let Some(p) = parent {
            self.route(rt, p, &ctx.event, ctx.args.clone(), ctx.input);
        }
    }

    fn palette(&self, rt: &Runtime, name: &str) -> Result<Option<strand_scene::PropValue>, Error> {
        use strand_scene::PropValue;
        let Some(m) = self.palette_memo.get() else {
            return Ok(None);
        };
        let p = m.get(rt)?;
        // The names `Palette::insert_into` gives the table's entries.
        Ok(match name {
            "name" => p.name().map(|n| PropValue::Text(n.to_string())),
            "source" => p.source().map(|s| PropValue::Text(s.to_string())),
            "dark" => Some(PropValue::Bool(p.is_dark())),
            _ => p.extra(name).map(PropValue::Color),
        })
    }

    fn token(
        self: Rc<Self>,
        rt: &Runtime,
        e: &strand_scene::TokenExpr,
    ) -> Option<strand_scene::PropValue> {
        // (review) Read by a token's own value: the table as it is so far
        // (making another for it had no end, nor could the memo be read).
        if let Some(t) = self.making.borrow().last() {
            return t.eval(e);
        }
        match self.tokens_memo.get() {
            Some(m) => m.get(rt).ok()?.eval(e),
            // While the program mounts (the table's memo is made after
            // it): the table over the palette memo, made for this read.
            None => self.token_table(rt).ok()?.eval(e),
        }
    }

    fn window(&self, _rt: &Runtime, node: &Rc<NodeState>, ask: strand_scene::WindowAsk) {
        // Only a mounted window's root: on another element, nothing.
        let Some(id) = node.scene.get() else { return };
        let is_window = self
            .em
            .borrow()
            .nodes
            .get(&id)
            .is_some_and(|e| e.kind == NodeKind::Window && Rc::ptr_eq(&e.state, node));
        if is_window {
            self.window_asks.borrow_mut().push((id, ask));
        }
    }

    fn ask(&self, _rt: &Runtime, node: &Rc<NodeState>, ask: strand_scene::NodeAsk) {
        use strand_scene::NodeAsk;
        // A node not mounted now has nothing to move.
        let Some(id) = node.scene.get() else { return };
        let kind = self
            .em
            .borrow()
            .nodes
            .get(&id)
            .filter(|e| Rc::ptr_eq(&e.state, node))
            .map(|e| e.kind);
        let Some(kind) = kind else { return };
        // `check::not_a_list` and `check::not_a_scroll` catch every `id:`
        // they can see; `self` and a conditional id reach here.
        if matches!(ask, NodeAsk::List(_)) && kind != NodeKind::List {
            if !self.not_a_list.replace(true) {
                self.notices.borrow_mut().push(format!(
                    "{ask:?} on an element that is not a `list` does nothing"
                ));
            }
            return;
        }
        if ask.scrolls() && !matches!(kind, NodeKind::List | NodeKind::Scroll) {
            if !self.not_a_scroll.replace(true) {
                self.notices.borrow_mut().push(format!(
                    "{ask:?} on an element that is not a `scroll` or `list` does nothing"
                ));
            }
            return;
        }
        self.asks.borrow_mut().push((id, ask));
    }
}

impl Ctx {
    /// (M4) The keyframes block `d`, evaluated, as `play` sends it: stops
    /// as fractions in order, settings applied (`repeat: 0` or less
    /// repeats forever), `seq` restarting it.
    pub(crate) fn keyframes(&self, rt: &Runtime, d: DefId, seq: u32) -> Result<PropValue, Error> {
        let prog = self.vm.prog.clone();
        let types = &prog.types;
        let Some(k) = prog.keyframes.get(&d) else {
            return Err(Error::failed("no such keyframes"));
        };
        let root = self.vm.root.clone();
        let mut out = strand_scene::Keyframes::new(k.name.clone(), seq, KEYFRAMES_DURATION);
        for s in &k.settings {
            let v = self.vm.eval(rt, s.value, &root)?;
            match s.name.as_str() {
                "duration" => out.duration = v.as_duration().unwrap_or(out.duration),
                "delay" => out.delay = v.as_duration().unwrap_or(out.delay),
                "repeat" => {
                    if let Value::Num(n, _) = v {
                        out.repeat = (n >= 1.0).then(|| n.min(u32::MAX as f64) as u32);
                    }
                }
                "alternate" => out.alternate = matches!(v, Value::Bool(true)),
                "easing" => out.easing = convert::easing(types, &v).unwrap_or(out.easing),
                _ => {}
            }
        }
        for (at, props) in &k.stops {
            let mut set = Vec::with_capacity(props.len());
            for p in props {
                if let Some(sp) = p.prop {
                    let v = self.vm.eval(rt, p.value, &root)?;
                    set.push((sp, convert::prop_value_for(types, sp, &p.ty, &v)));
                }
            }
            for a in at {
                let f = (*a / 100.0).clamp(0.0, 1.0) as f32;
                out.stops.push((f, set.clone()));
            }
        }
        out.stops.sort_by(|a, b| a.0.total_cmp(&b.0));
        Ok(PropValue::Keyframes(Arc::new(out)))
    }

    /// An error at `site`, at the failing op's span if the VM noted one.
    pub(crate) fn located(&self, site: &Site, e: Error) -> RuntimeError {
        let (file, span) = self.vm.fault_of(&e).unwrap_or((site.file, site.span));
        RuntimeError {
            what: site.what.to_string(),
            error: e,
            file: Some(file),
            span: Some(span),
            node: site.node,
            component: site.component,
            scope: site.scope,
            handler: false,
            source: None,
        }
    }

    /// [`Ctx::located`], for the run of core node `id`.
    pub(crate) fn located_at(&self, site: &Site, id: CoreId, e: Error) -> RuntimeError {
        RuntimeError {
            source: Some(id),
            ..self.located(site, e)
        }
    }

    /// An error with no site, located by the VM if it raised it.
    pub(crate) fn unlocated(&self, what: String, e: Error) -> RuntimeError {
        let at = self.vm.fault_of(&e);
        RuntimeError {
            what,
            error: e,
            file: at.map(|a| a.0),
            span: at.map(|a| a.1),
            node: None,
            component: None,
            scope: None,
            handler: false,
            source: None,
        }
    }

    /// `runs(rt)` answers whether the effect `id`, made in the current
    /// scope, would find its values now: what ends a fault of it
    /// ([`Instance::freeze`]).
    pub(crate) fn probe(
        self: &Rc<Self>,
        rt: &Runtime,
        id: CoreId,
        runs: impl Fn(&Runtime) -> bool + 'static,
    ) {
        self.probes.borrow_mut().insert(id, Rc::new(runs));
        let weak = Rc::downgrade(self);
        rt.on_cleanup(move || {
            if let Some(ctx) = weak.upgrade() {
                ctx.probes.borrow_mut().remove(&id);
            }
        });
    }

    /// Remember where core node `id` (a binding, handler or timer) comes
    /// from, until its scope goes.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn site(
        self: &Rc<Self>,
        rt: &Runtime,
        id: CoreId,
        what: impl Into<Rc<str>>,
        file: FileId,
        span: Span,
        env: &Rc<crate::vm::Env>,
        node: Option<NodeId>,
    ) -> Rc<Site> {
        let site = Rc::new(Site {
            what: what.into(),
            file,
            span,
            node,
            component: env.component,
            scope: env.fault_scope(),
            reported: Default::default(),
        });
        self.sites.borrow_mut().insert(id, site.clone());
        let weak = Rc::downgrade(self);
        rt.on_cleanup(move || {
            if let Some(ctx) = weak.upgrade() {
                ctx.sites.borrow_mut().remove(&id);
            }
        });
        site
    }

    /// The module (file stem) of `file`.
    pub(crate) fn module_of(&self, file: FileId) -> String {
        self.vm
            .prog
            .files
            .iter()
            .find(|f| f.file == file)
            .map(|f| f.module.clone())
            .unwrap_or_default()
    }

    /// Deliver `event` to `node` or its nearest ancestor with a handler.
    fn route(
        &self,
        rt: &Runtime,
        node: NodeId,
        event: &str,
        args: Vec<Value>,
        input: Option<crate::vm::InputCtx>,
    ) -> bool {
        // (keyboard) Return or space on a focused node: its own `on activate`
        // if it has one that is active, else a click, as a pointer's would be.
        let event = if event == "press" {
            let em = self.em.borrow();
            let activates = em.nodes.get(&node).is_some_and(|e| {
                e.events
                    .get("activate")
                    .is_some_and(|q| q.iter().any(|l| l.active(rt)))
            });
            if activates { "activate" } else { "click" }
        } else {
            event
        };
        let mut cur = Some(node);
        while let Some(n) = cur {
            let (queues, state, parent, own) = {
                let em = self.em.borrow();
                let Some(entry) = em.nodes.get(&n) else {
                    return false;
                };
                (
                    entry.events.get(event).cloned().unwrap_or_default(),
                    entry.state.clone(),
                    // A surface is the top of its own event tree: a click in
                    // a popup does not reach the element it is anchored to.
                    entry.parent.filter(|_| !entry.surface),
                    entry.takes_clicks(),
                )
            };
            // (keyboard) A handler whose `when` is false is not there.
            let queues: Vec<_> = queues.into_iter().filter(|l| l.active(rt)).collect();
            if !queues.is_empty() {
                // One context for every handler of the event on this
                // element: `propagate()` passes it on once.
                let mut ctx = EventCtx::new(Some(state), Some(n), event, args);
                ctx.input = input;
                let ctx = Rc::new(ctx);
                let mut ok = false;
                for l in queues {
                    ok |= l.queue.emit(rt, ctx.clone()).is_ok();
                }
                return ok;
            }
            // (review) A click a control took (a caret placed, a value
            // chosen) is its own: a reply field in a card is not the card.
            if event == "click" && own {
                return false;
            }
            cur = parent;
        }
        false
    }

    /// (keyboard) Runs the claim numbered `handler` of `node` for `key`,
    /// and no other handler. A claim whose `when` turned false since the
    /// router chose it (keys queued while logic was busy) does not run its
    /// body (`mount_handler`): its key is spent, since the router has
    /// stopped the default. So is a key sent for a claim that is no longer
    /// one of it (a reload renumbered them under a key in flight).
    fn run_claim(
        &self,
        rt: &Runtime,
        node: NodeId,
        handler: u32,
        key: &strand_scene::KeyInput,
        args: Vec<Value>,
        input: Option<crate::vm::InputCtx>,
    ) -> bool {
        let (claim, state) = {
            let em = self.em.borrow();
            let Some(entry) = em.nodes.get(&node) else {
                return false;
            };
            (
                entry.key_claims.get(handler as usize).cloned(),
                entry.state.clone(),
            )
        };
        let Some(claim) = claim.filter(|c| c.patterns.iter().any(|p| p.matches(key))) else {
            return false;
        };
        let mut ctx = EventCtx::new(Some(state), Some(node), "key", args);
        ctx.input = input;
        ctx.claim = Some(Rc::new(key.clone()));
        claim.listener.queue.emit(rt, Rc::new(ctx)).is_ok()
    }

    /// (keyboard) `propagate()` in a claim: the next active claim of `key`
    /// from `from` out to its surface. The default stays stopped, since
    /// the router stopped it before logic heard of the key.
    fn next_claim(
        &self,
        rt: &Runtime,
        from: Option<NodeId>,
        key: &strand_scene::KeyInput,
        args: Vec<Value>,
        input: Option<crate::vm::InputCtx>,
    ) {
        let mut cur = from;
        while let Some(n) = cur {
            let (claims, parent) = {
                let em = self.em.borrow();
                let Some(entry) = em.nodes.get(&n) else {
                    return;
                };
                (
                    entry.key_claims.clone(),
                    entry.parent.filter(|_| !entry.surface),
                )
            };
            let found = claims
                .iter()
                .rposition(|c| c.listener.active(rt) && c.patterns.iter().any(|p| p.matches(key)));
            if let Some(i) = found {
                self.run_claim(rt, n, i as u32, key, args, input);
                return;
            }
            cur = parent;
        }
    }

    /// The built-in palette: `material(seed: system.accent ?? #7aa2f7,
    /// dark: system.dark, contrast: system.contrast)`; in the other mode
    /// (M5) `system.dark` reads negated.
    pub(crate) fn default_palette(&self, rt: &Runtime) -> Result<strand_theme::Palette, Error> {
        let host = &self.vm.host;
        // The builtin `system`, whatever the config declares (spec.md 4.2).
        let dark = host.read_builtin(rt, "system", "dark")?.truthy() != self.vm.other_mode_active();
        let seed = match host.read_builtin(rt, "system", "accent")? {
            Value::Color(c) => c,
            _ => Color::from_hex(DEFAULT_SEED).unwrap_or(Color::BLACK),
        };
        let contrast = match host.read_builtin(rt, "system", "contrast")? {
            Value::Num(n, _) => n,
            _ => 0.0,
        };
        Ok(strand_theme::from_seed(
            seed,
            strand_theme::Options {
                dark,
                contrast,
                ..Default::default()
            },
        )
        .with_source("built-in"))
    }

    fn token_table(self: &Rc<Self>, rt: &Runtime) -> Result<TokenTable, Error> {
        let palette = match self.palette_memo.get() {
            Some(m) => m.get(rt)?,
            None => self.current_palette(rt)?,
        };
        self.table_with(rt, &palette)
    }

    /// The palette the token table is made over: `use palette`'s, else
    /// the last good one, else the built-in one. (M6) Its own memo, made
    /// before the program mounts, since `$palette.<name>` outside
    /// templates reads it ([`VmHooks::palette`]).
    fn current_palette(self: &Rc<Self>, rt: &Runtime) -> Result<Rc<strand_theme::Palette>, Error> {
        let prog = self.vm.prog.clone();
        let root = self.vm.root.clone();
        let theme = self.vm.theme();
        // (M5) The offline mount pins the palette root to the persisted
        // palette (decisions.md m5-tools, "the CLI", step 2).
        if let Some(p) = theme.as_ref().and_then(|t| t.pinned().cloned()) {
            return Ok(Rc::new(p));
        }
        let palette = match prog.use_palette {
            // A palette that fails (an imported file with a syntax error)
            // is reported, and the last good one holds.
            Some(c) => self.vm.eval(rt, c, &root).unwrap_or_else(|err| {
                self.error("use palette", err);
                Value::Null
            }),
            None => Value::Palette(Rc::new(self.default_palette(rt)?)),
        };
        let palette = match palette {
            Value::Async(a) => a.usable().cloned().unwrap_or(Value::Null),
            v => v,
        };
        match palette {
            Value::Palette(p) => {
                if let Some(theme) = &theme {
                    theme.remember_palette(&p);
                }
                Ok(p)
            }
            // Failed, or still loading with no fallback: the last good
            // palette (this run's, or persisted by the last), else the
            // built-in one, rather than no colours at all.
            _ => match theme.and_then(|t| t.last_palette()) {
                Some(p) => Ok(Rc::new(p)),
                None => Ok(Rc::new(self.default_palette(rt)?)),
            },
        }
    }

    /// The token table over `palette`: the built-in base tokens, the
    /// palette, component token defaults, the active set's chain and the
    /// runtime overlays. (M5) The other mode builds its table here too,
    /// so its failing entries are not reported a second time.
    pub(crate) fn table_with(
        self: &Rc<Self>,
        rt: &Runtime,
        palette: &strand_theme::Palette,
    ) -> Result<TokenTable, Error> {
        let prog = self.vm.prog.clone();
        let types = &prog.types;
        let report = !self.vm.other_mode_active();
        // The built-in theme's base tokens under everything: a config
        // with no theme file (the hello bar) is themed, and a theme that
        // defines only some base tokens keeps the rest.
        let mut t = strand_theme::defaults::base_tokens();
        palette.insert_into(&mut t);
        // (M6) Each extra the program reads outside templates is a token
        // too, `palette.<name>`, so it springs with a swap as the roles do
        // (decisions.md m6-w2-language).
        let origin = t.origin("accent").map(str::to_string);
        for name in &prog.palette_reads {
            if let Some(v @ strand_scene::PropValue::Color(_)) = t.palette_value(name).cloned() {
                let path = format!("palette.{name}");
                if let Some(o) = &origin {
                    t.set_origin(path.clone(), o.clone());
                }
                t.insert(path, v);
            }
        }
        self.making.borrow_mut().push(t);
        let made = self.token_entries(rt, &prog, report);
        let mut t = self.making.borrow_mut().pop().unwrap_or_default();
        made?;
        if report {
            self.token_overlay(rt, &prog, &mut t);
        } else {
            self.storage.tokens.apply_quietly(rt, types, &mut t);
        }
        Ok(t)
    }

    /// The program's own tokens, evaluated into the table being made.
    fn token_entries(
        self: &Rc<Self>,
        rt: &Runtime,
        prog: &Program,
        report: bool,
    ) -> Result<(), Error> {
        let root = self.vm.root.clone();
        let enter = |e: &TokenDef, origin: String| match self.vm.eval(rt, e.value, &root) {
            Ok(v) => {
                if let Some(t) = self.making.borrow_mut().last_mut() {
                    convert::token_entry(&prog.types, t, &e.path, &e.ty, &v);
                    t.set_origin(e.path.clone(), origin);
                }
            }
            Err(err) if report => self.error(format!("token `${}`", e.path), err),
            Err(_) => {}
        };
        // Component token defaults (`$Toast.radius`) before the sets, so
        // a set's `override Toast.radius` replaces them.
        for c in prog.components.values() {
            for e in &c.tokens {
                enter(e, format!("component {}", c.name));
            }
        }
        let set = match prog.use_tokens {
            Some(c) => match self.vm.eval(rt, c, &root)? {
                Value::TokenSet(d) => Some(d),
                _ => None,
            },
            None => prog.token_sets.keys().next().copied(),
        };
        let mut chain = Vec::new();
        let mut cur = set;
        while let Some(d) = cur {
            if chain.contains(&d) {
                break;
            }
            chain.push(d);
            cur = prog.token_sets.get(&d).and_then(|s| s.extends);
        }
        for d in chain.into_iter().rev() {
            let Some(s) = prog.token_sets.get(&d) else {
                continue;
            };
            for e in &s.entries {
                enter(e, format!("tokens {}", s.name));
            }
        }
        Ok(())
    }
}

fn rec_holder(rec: &reload::CellRec) -> CoreId {
    match rec {
        reload::CellRec::Plain { holder, .. }
        | reload::CellRec::Keyed { holder, .. }
        | reload::CellRec::Settings { holder, .. } => holder.id(),
    }
}

impl Ctx {
    pub(crate) fn create(
        vm: Rc<Vm>,
        em: Emitter,
        storage: Storage,
        identity: Option<Arc<crate::reconcile::Identity>>,
        hashes: Option<Arc<crate::reconcile::Hashes>>,
    ) -> Rc<Ctx> {
        let ctx = Rc::new(Ctx {
            vm: vm.clone(),
            em: RefCell::new(em),
            storage,
            persisted: RefCell::default(),
            errors: RefCell::default(),
            sites: RefCell::default(),
            forgetters: RefCell::default(),
            sweepers: RefCell::default(),
            sweepers_prune_at: Cell::new(SETTINGS_PRUNE_MIN),
            settings: RefCell::default(),
            settings_prune_at: Cell::new(SETTINGS_PRUNE_MIN),
            holds: RefCell::default(),
            next_hold: Cell::new(0),
            blocked: RefCell::default(),
            notices: RefCell::default(),
            kept: RefCell::default(),
            play_seq: Cell::new(0),
            fault_epoch: Cell::new(0),
            identity,
            hashes,
            registry: RefCell::default(),
            carry: RefCell::default(),
            pending: RefCell::default(),
            parked: RefCell::default(),
            node_props: RefCell::default(),
            runaway: RefCell::default(),
            mounting: Cell::new(0),
            closed: RefCell::default(),
            handover: RefCell::default(),
            outlined: RefCell::default(),
            standing: RefCell::default(),
            probes: RefCell::default(),
            lock: RefCell::default(),
            list_windows: RefCell::default(),
            drags: RefCell::default(),
            assets: RefCell::default(),
            assets_changed: Cell::new(false),
            pages: RefCell::default(),
            other: RefCell::default(),
            outputs: RefCell::default(),
            next_output: Cell::new(0),
            palette_ok: Cell::new(None),
            releases: Cell::new(0),
            tokens_memo: Cell::new(None),
            making: RefCell::default(),
            palette_memo: Cell::new(None),
            cell_ids: RefCell::default(),
            secret_cells: RefCell::default(),
            cell_ends: RefCell::default(),
            lock_scopes: RefCell::default(),
            lock_instances: RefCell::default(),
            lock_logic: RefCell::default(),
            history: RefCell::default(),
            window_asks: RefCell::default(),
            asks: RefCell::default(),
            not_a_list: Cell::default(),
            not_a_scroll: Cell::default(),
            forwards: RefCell::default(),
        });
        let weak: std::rc::Weak<Ctx> = Rc::downgrade(&ctx);
        let weak: std::rc::Weak<dyn VmHooks> = weak;
        vm.set_hooks(weak);
        ctx
    }
}

/// When the host loop should run [`Instance::step`] again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Wake {
    /// The logic-clock time of the next timer or sleeping handler.
    pub deadline: Option<Duration>,
    /// The wall-clock time a service needs (the clock's next minute;
    /// every second only while a binding shows seconds).
    pub wall: Option<SystemTime>,
}

impl Wake {
    /// How long to sleep from logic time `now` and wall time `wall_now`;
    /// `None`: until something else wakes the loop (input, a monitor
    /// hook, an IO reply through the runtime's wake hook).
    pub fn sleep_for(&self, now: Duration, wall_now: SystemTime) -> Option<Duration> {
        let logic = self.deadline.map(|d| d.saturating_sub(now));
        let wall = self
            .wall
            .map(|t| t.duration_since(wall_now).unwrap_or_default());
        [logic, wall].into_iter().flatten().min()
    }
}

/// Where an instance keeps what outlives it: `persist` cells (core's
/// [`strand_core::PersistStore`]) and settings files (core's
/// [`strand_core::SettingsStore`], files resolved against the config
/// directory).
#[derive(Clone, Debug, Default)]
pub struct Storage {
    pub persist: Option<strand_core::PersistStore>,
    pub settings: Option<strand_core::SettingsStore>,
    /// The config directory `from "prefs.toml"` is relative to.
    pub config_dir: Option<PathBuf>,
    /// (M5) The token overlay (`strand set '$accent' …`), in
    /// `tokens.toml` beside the persist store's directory.
    pub tokens: TokenOverlay,
}

impl Storage {
    /// Nothing kept (tests, `strand check`).
    pub fn none() -> Self {
        Self::default()
    }

    /// `$XDG_STATE_HOME/strand/persist` and `…/settings` (one IO thread),
    /// settings files resolved against `config_dir`.
    pub fn from_env(config_dir: impl Into<PathBuf>) -> Result<Self, strand_core::PersistError> {
        let persist = strand_core::PersistStore::from_env()?;
        Ok(Self {
            settings: Some(persist.settings()),
            tokens: tokens_beside(&persist),
            persist: Some(persist),
            config_dir: Some(config_dir.into()),
        })
    }

    /// Persist cells under `state_dir/persist`, settings overlays under
    /// `state_dir/settings`, settings files resolved against `config_dir`
    /// (tests).
    pub fn in_dirs(state_dir: impl Into<PathBuf>, config_dir: impl Into<PathBuf>) -> Self {
        let persist = strand_core::PersistStore::new(state_dir.into().join("persist"));
        Self {
            settings: Some(persist.settings()),
            tokens: tokens_beside(&persist),
            persist: Some(persist),
            config_dir: Some(config_dir.into()),
        }
    }

    /// (M5) The offline mount's storage (decisions.md m5-tools, "the
    /// CLI", step 2): `persist` cells read from `state_dir/persist`
    /// through a read-only store, settings files read (their overlays
    /// from `state_dir/settings`), the token overlay file applied, and
    /// the persisted palette pinned; nothing is ever written.
    pub fn read_only(state_dir: impl Into<PathBuf>, config_dir: impl Into<PathBuf>) -> Self {
        let persist = strand_core::PersistStore::read_only(state_dir.into().join("persist"));
        let dir = persist.dir();
        let tokens = TokenOverlay::read_only(dir.parent().unwrap_or(dir).join(TOKENS_FILE));
        Self {
            settings: Some(persist.settings()),
            tokens,
            persist: Some(persist),
            config_dir: Some(config_dir.into()),
        }
    }

    /// Whether this is [`Storage::read_only`]'s.
    pub fn is_read_only(&self) -> bool {
        self.persist
            .as_ref()
            .is_some_and(strand_core::PersistStore::is_read_only)
    }

    /// Where wallpaper seeds are cached: `palettes` beside the persist
    /// store (`$XDG_STATE_HOME/strand/palettes`); `None` without one.
    pub fn palette_dir(&self) -> Option<PathBuf> {
        let p = self.persist.as_ref()?;
        Some(p.dir().parent()?.join("palettes"))
    }

    /// A settings file's path: `~/…` from `$HOME`, absolute as is, else
    /// relative to the config directory.
    pub fn resolve(&self, file: &str) -> Option<PathBuf> {
        if let Some(rest) = file.strip_prefix("~/") {
            return std::env::var_os("HOME").map(|h| PathBuf::from(h).join(rest));
        }
        let p = PathBuf::from(file);
        if p.is_absolute() {
            return Some(p);
        }
        self.config_dir.as_ref().map(|d| d.join(p))
    }
}

/// The token overlay in `tokens.toml` beside `persist`'s directory
/// (`$XDG_STATE_HOME/strand/tokens.toml`).
fn tokens_beside(persist: &strand_core::PersistStore) -> TokenOverlay {
    let dir = persist.dir();
    TokenOverlay::at(dir.parent().unwrap_or(dir).join(TOKENS_FILE))
}

/// (dictionary) Where a `strand get`/`set` path leads
/// (`Instance::path_to`).
struct PathTo {
    def: DefId,
    steps: Vec<PathStep>,
    /// The type at the path's end.
    ty: crate::ty::Ty,
    /// The dictionary an entry step reads, as a handler names it
    /// (`prefs.wallpapers`), when the path ends at an entry.
    dict: Option<String>,
}

/// One step of a [`PathTo`]: a record's field, or a dictionary's key.
enum PathStep {
    Field(String),
    Key(Value),
}

/// A value of type `ty` written as text (`strand set`; a document's
/// text through the binary's `coerce`).
pub fn parse_text(types: &crate::ty::TypeTable, ty: &crate::ty::Ty, text: &str) -> Option<Value> {
    use crate::ty::{Prim, Ty};
    use crate::vm::Num;
    if let Ty::Optional(inner) = ty {
        return if text == "null" {
            Some(Value::Null)
        } else {
            parse_text(types, inner, text)
        };
    }
    let number = |t: &str, suffix: &str| t.strip_suffix(suffix)?.trim().parse::<f64>().ok();
    match ty {
        Ty::Enum(e) => types.enum_(*e).variant(text).map(|v| Value::Enum(*e, v)),
        // (doc-formats) The schema's `Date` from date text (RFC 3339,
        // RFC 2822, Unix time …) in the local zone: what a document's
        // field, `strand set` and `strand call` read.
        Ty::Record(r) if crate::vm::clock::is_date(types, *r) => {
            let parts = crate::vm::clock::date_from_text(text, crate::vm::clock::Zone::Local)?;
            Some(crate::vm::clock::date_value(*r, parts))
        }
        Ty::Prim(p) => Some(match p {
            Prim::Bool => match text {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                _ => return None,
            },
            Prim::Int => Value::int(text.parse::<i64>().ok()?),
            Prim::Float => Value::float(text.parse::<f64>().ok()?),
            Prim::Length => match number(text, "px") {
                Some(n) => Value::Num(n, Num::Px),
                None => Value::Num(text.parse::<f64>().ok()?, Num::Px),
            },
            Prim::Percent => Value::Num(number(text, "%")?, Num::Percent),
            Prim::Angle => Value::Num(number(text, "deg")?, Num::Deg),
            Prim::Duration => match number(text, "ms") {
                Some(n) => Value::Num(n, Num::Ms),
                None => Value::Num(number(text, "s")? * 1000.0, Num::Ms),
            },
            Prim::Color => Value::Color(strand_scene::Color::from_hex(text)?),
            Prim::Text | Prim::Path => Value::text(text),
            _ => return None,
        }),
        _ => None,
    }
}

/// The red outline of a faulty component.
fn fault_outline() -> PropValue {
    PropValue::Border(strand_scene::Border {
        width: 2.0,
        paint: strand_scene::Paint::Solid(Color::from_hex("#e5484d").unwrap_or(Color::BLACK)),
    })
}

/// The mounted-settings list (and the keyed `for`s' sweepers) is first
/// pruned at this length.
pub(crate) const SETTINGS_PRUNE_MIN: usize = 16;

/// The seed of the palette a config without `use palette` gets: the
/// design's default accent.
pub const DEFAULT_SEED: &str = strand_theme::defaults::DEFAULT_SEED;

/// The service fields a program holds from its top level for as long as
/// it runs whenever it reads them anywhere (spec.md 8.1): a stream that
/// must keep recording while the scope that shows it is closed. The
/// clipboard's history records copies made while its popup is closed; a
/// program that never reads it never records it.
pub const HELD_ANYWHERE: &[(&str, &str)] = &[("clipboard", "history")];

/// A program running on a runtime. See the module docs.
pub struct Instance {
    rt: Runtime,
    ctx: Rc<Ctx>,
    tokens: Option<Memo<TokenTable>>,
    root: Option<Scope>,
    /// What the old tree held when a hard reload tore it down, held on
    /// until the new tree has mounted and taken its own (the end of the
    /// next tick): a built-in service never stops or restarts on reload,
    /// and its streams (a Wi-Fi scan, a level meter) never switch off and
    /// on.
    bridge: RefCell<Vec<Arc<crate::lower::ServiceUses>>>,
    /// (M5) What the inspector keeps across reloads (`inspect.rs`).
    inspect: inspect::Track,
    /// (report) The cell tap and what it was last told
    /// ([`Instance::set_cell_tap`]).
    cell_tap: RefCell<report::TapState>,
    /// (history) The graphs' kept histories, across reloads.
    history: Rc<history::Histories>,
}

impl std::fmt::Debug for Instance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Instance").finish_non_exhaustive()
    }
}

impl Instance {
    /// Mount `program` on `rt` with its services and storage
    /// ([`Storage::none`] keeps nothing: `persist` cells start from their
    /// defaults and settings files are not read). The boot diff (token
    /// table first, then every surface) comes with the first
    /// [`Instance::flush`] or [`Instance::tick`].
    pub fn new(
        rt: &Runtime,
        program: Arc<Program>,
        host: Rc<dyn ServiceHost>,
        storage: Storage,
    ) -> Instance {
        Self::mount(rt, program, None, None, host, storage)
    }

    /// Mount a compiled config (with its reload identities, so later
    /// [`Instance::reload`]s keep state).
    pub fn from_build(
        rt: &Runtime,
        build: &crate::reconcile::Build,
        host: Rc<dyn ServiceHost>,
        storage: Storage,
    ) -> Instance {
        let inst = Self::mount(
            rt,
            build.program.clone(),
            Some(build.identity.clone()),
            Some(build.hashes.clone()),
            host,
            storage,
        );
        inst.inspect.compiled(build, true);
        inst
    }

    fn mount(
        rt: &Runtime,
        program: Arc<Program>,
        identity: Option<Arc<crate::reconcile::Identity>>,
        hashes: Option<Arc<crate::reconcile::Hashes>>,
        host: Rc<dyn ServiceHost>,
        storage: Storage,
    ) -> Instance {
        for svc in program.services.values() {
            host.declare(rt, svc, &program.types);
        }
        declare_blocks(rt, host.as_ref(), &program, None);
        let warnings = program.warnings.clone();
        let vm = Vm::new(program, host);
        vm.runs().declare(rt, &vm.prog);
        let theme = match storage.is_read_only() {
            true => crate::vm::theme::ThemeHost::read_only,
            false => crate::vm::theme::ThemeHost::new,
        };
        vm.set_theme(theme(rt, storage.palette_dir(), storage.config_dir.clone()));
        let ctx = Ctx::create(vm, Emitter::default(), storage, identity, hashes);
        *ctx.lock.borrow_mut() = Some(Rc::new(lock::LockTrack::new(rt)));
        // Lowering's warnings (a frozen time signal), once, in the boot
        // tick.
        ctx.notices
            .borrow_mut()
            .extend(warnings.iter().map(|d| match &d.help {
                Some(h) => format!("{} ({h})", d.message),
                None => d.message.clone(),
            }));
        let mut inst = Instance {
            rt: rt.clone(),
            ctx,
            tokens: None,
            root: None,
            bridge: RefCell::default(),
            inspect: inspect::Track::default(),
            cell_tap: RefCell::default(),
            history: Rc::default(),
        };
        inst.boot(true);
        inst
    }

    /// Mount the ctx's program. `fresh`: a boot (the token table goes
    /// first, `Instant`); otherwise a reload, which compares tables.
    fn boot(&mut self, fresh: bool) {
        let rt = self.rt.clone();
        let ctx = self.ctx.clone();
        let prog = ctx.vm.prog.clone();
        let root_env = ctx.vm.root.clone();
        *ctx.history.borrow_mut() = self.history.clone();
        let history = self.history.clone();
        // (M6) The palette, before the program mounts: its bindings read
        // `$palette.<name>` from it, and the token table is made over it.
        let c = ctx.clone();
        let palette = rt.memo(move |rt| c.current_palette(rt));
        rt.set_name(palette.id(), "palette");
        ctx.palette_memo.set(Some(palette));
        let (scope, ()) = rt.scope(|rt| {
            root_env.set_owner(rt.current_owner());
            ctx.note_env(&root_env);
            // Every file's `let`s and `state`s first: other files read
            // them as `file.name`.
            let all: Vec<Node> = prog
                .files
                .iter()
                .flat_map(|f| f.items.iter().cloned())
                .collect();
            ctx.declare(rt, &all, &root_env);
            // (history) What the graphs keep, once the file scope they
            // read is declared and before they mount: a graph of a kept
            // series binds its backlog.
            history.sync(rt, &ctx, &root_env);
            // What the top level reads, and `screens` for per-monitor bars.
            let mut services: crate::lower::ServiceUses = prog
                .files
                .iter()
                .flat_map(|f| f.services.iter().cloned())
                .collect();
            let bars = prog
                .files
                .iter()
                .flat_map(|f| f.items.iter())
                .any(|n| matches!(n, Node::Surface(s) if s.screen.is_some()));
            // Bars hold the builtin `screens` (a config's `service
            // screens` shadows it for the config's reads only).
            if bars && !prog.declares_service("screens") {
                services.insert(("screens".to_string(), None));
            } else if bars {
                ctx.hold_builtin(rt, "screens");
            }
            // A field read anywhere that must be recorded while no shown
            // scope reads it is held from the top level (a config's
            // `service` of the name shadows the rule).
            for (service, field) in HELD_ANYWHERE {
                let read = (service.to_string(), Some(field.to_string()));
                if prog.services_anywhere.contains(&read) && !prog.declares_service(service) {
                    services.insert((service.to_string(), None));
                    services.insert(read);
                }
            }
            ctx.acquire(rt, &services);
            let root_frag = ctx.em.borrow_mut().new_frag(None, None);
            for f in &prog.files {
                let items = Arc::new(f.items.clone());
                ctx.mount_nodes(rt, &items, &root_env, root_frag, None);
            }
        });
        self.root = Some(scope);
        // The token table: the boot diff starts with it (`Instant`, so the
        // first frame never shows default colours).
        let c = ctx.clone();
        ctx.storage.tokens.prepare(&rt, self.root);
        let memo = rt.memo(move |rt| c.token_table(rt));
        rt.set_name(memo.id(), "tokens");
        ctx.tokens_memo.set(Some(memo));
        let chunks: Vec<_> = prog
            .use_palette
            .iter()
            .chain(prog.use_tokens.iter())
            .copied()
            .chain(
                prog.token_sets
                    .values()
                    .flat_map(|s| s.entries.iter().map(|e| e.value)),
            )
            .chain(
                prog.components
                    .values()
                    .flat_map(|c| c.tokens.iter().map(|e| e.value)),
            )
            .collect();
        let system: Vec<_> = ["dark", "accent", "contrast"]
            .into_iter()
            .flat_map(|f| ctx.vm.host.sources_builtin(&rt, "system", Some(f)))
            .collect();
        ctx.declare_reads(&rt, memo.id(), &chunks, &root_env, &system);
        if fresh {
            match memo.get_untracked(&rt) {
                Ok(table) => ctx.em.borrow_mut().ops.insert(
                    0,
                    SceneOp::SetTokens {
                        table,
                        transition: Transition::Instant,
                    },
                ),
                Err(e) => ctx.error("tokens", e),
            }
        }
        if rt.watch(memo.id()).is_ok() {
            self.tokens = Some(memo);
        }
    }

    /// Commit a new build of the config into the running instance
    /// (design.md, "What each edit does"): nodes keep their identity
    /// (and render patches them in place, animating from their current
    /// values), state cells keep their values (a changed default adopted
    /// only where the value was never changed), handlers whose code is
    /// unchanged keep running, timers keep their countdown rescaled to
    /// the new duration. The diff comes with the next
    /// [`Instance::tick`]/[`Instance::flush`]/[`Instance::step`].
    ///
    /// While a `lock` surface is shown, a build that changes any `lock`
    /// is not committed: the report says [`EditClass::LockDeferred`] and
    /// the caller commits it again after the unlock
    /// ([`Instance::lock_shown`]).
    ///
    /// [`EditClass::LockDeferred`]: crate::reconcile::EditClass::LockDeferred
    pub fn reload(&mut self, build: &crate::reconcile::Build) -> crate::reconcile::Report {
        use crate::reconcile::{EditClass, Report};
        let rt = self.rt.clone();
        let old = self.ctx.clone();
        let old_locks = old.hashes.as_ref().map_or(0, |h| h.locks());
        if self.lock_shown() && build.hashes.locks() != old_locks {
            let mut r = Report::default();
            r.class(EditClass::LockDeferred);
            return r;
        }
        let old_table = self.tokens.and_then(|t| t.get_untracked(&rt).ok());
        let pending_ops = std::mem::take(&mut old.em.borrow_mut().ops);
        let changed_services = match &old.hashes {
            Some(h) => build.hashes.changed_services(h),
            None => Vec::new(),
        };
        let removed_services = match &old.hashes {
            Some(h) => build.hashes.removed_services(h),
            None => Vec::new(),
        };
        let host = old.vm.host.clone();
        // Only custom services whose declaration changed (or that are
        // new) restart; removed ones stop.
        for svc in build.program.services.values() {
            if changed_services.contains(&svc.name) {
                host.restart(&rt, svc, &build.program.types);
            } else {
                host.retype(&rt, svc, &build.program.types);
            }
        }
        for name in &removed_services {
            host.stop(&rt, name);
        }
        declare_blocks(
            &rt,
            host.as_ref(),
            &build.program,
            Some(old.vm.prog.as_ref()),
        );
        let em = Emitter::continuing(&old.em.borrow());
        let vm = Vm::new(build.program.clone(), host);
        if let Some(t) = old.vm.theme() {
            vm.set_theme(t);
        }
        // (lockmon) A reload never stops a command: the runs carry on.
        vm.set_runs(old.vm.runs());
        // (audit-reload-queues) Nor loses one a kept handler asks for.
        vm.set_exec_queue(old.vm.exec_queue());
        vm.runs().declare(&rt, &vm.prog);
        let ctx = Ctx::create(
            vm,
            em,
            old.storage.clone(),
            Some(build.identity.clone()),
            Some(build.hashes.clone()),
        );
        // (audit-reload-queues) The old VM's hooks (and those of VMs
        // before it a kept handler still runs on) reach the new instance.
        {
            let mut forwards = std::mem::take(&mut *old.forwards.borrow_mut());
            forwards.retain(|f| f.old.strong_count() > 0);
            let f = Rc::new(Forward {
                old: Rc::downgrade(&old.vm),
                to: RefCell::new(std::rc::Weak::new()),
            });
            let weak: std::rc::Weak<Forward> = Rc::downgrade(&f);
            let weak: std::rc::Weak<dyn VmHooks> = weak;
            old.vm.set_hooks(weak);
            forwards.push(f);
            for f in &forwards {
                *f.to.borrow_mut() = Rc::downgrade(&ctx);
            }
            *ctx.forwards.borrow_mut() = forwards;
        }
        *ctx.parked.borrow_mut() = old.parked.borrow().clone();
        *ctx.lock.borrow_mut() = old.lock.borrow().clone();
        // (report review) Kept cells keep their ids: still left out.
        *ctx.secret_cells.borrow_mut() = old.secret_cells.take();
        *ctx.cell_ends.borrow_mut() = old.cell_ends.borrow().clone();
        *ctx.pending.borrow_mut() = std::mem::take(&mut *old.pending.borrow_mut());
        *ctx.carry.borrow_mut() = Some(reload::Carry {
            old: std::mem::take(&mut *old.registry.borrow_mut()),
            old_prog: old.vm.prog.clone(),
            same_layout: old.vm.prog.types.same_layout(&build.program.types),
            report: Report::default(),
            kept_nodes: Default::default(),
            on_scene: old.em.borrow().on_scene(),
            scopes: Default::default(),
            fresh: Vec::new(),
            handover: Vec::new(),
            dropped: Vec::new(),
            surfaces: Vec::new(),
            single_bars: Default::default(),
        });
        let old_root = self.root.take();
        let old_tokens = self.tokens.take();
        self.ctx = ctx.clone();
        self.boot(false);
        let carry = ctx.carry.borrow_mut().take();
        let Some(mut carry) = carry else {
            return Report::default();
        };
        // The scene: from what render shows to the new tree.
        let reduced = {
            let old_em = old.em.borrow();
            let mut em = ctx.em.borrow_mut();
            let r = em.reduce(&old_em);
            em.free_dropped(&old_em);
            r
        };
        // Recreated surfaces have new ids: the next reload finds them
        // under those.
        if !reduced.rekeyed.is_empty() {
            let mut reg = ctx.registry.borrow_mut();
            for (id, ..) in reg.nodes.values_mut() {
                if let Some((_, new)) = reduced.rekeyed.iter().find(|(old, _)| old == id) {
                    *id = *new;
                }
            }
        }
        let mut report = std::mem::take(&mut carry.report);
        if reduced.created > 0 {
            report.class(EditClass::NodeAdded);
        }
        if reduced.removed > 0 {
            report.class(EditClass::NodeRemoved);
        }
        if reduced.patched > 0 {
            report.class(EditClass::Prop);
        }
        if reduced.surfaces > 0 {
            report.class(EditClass::Surface);
        }
        if !changed_services.is_empty() || !removed_services.is_empty() {
            report.class(EditClass::Service);
        }
        let mut ops = pending_ops;
        let new_table = self.tokens.and_then(|t| t.get_untracked(&rt).ok());
        if let Some(table) = new_table
            && Some(&table) != old_table.as_ref()
        {
            report.class(EditClass::Token);
            ops.push(SceneOp::SetTokens {
                table,
                transition: if old_table.is_some() {
                    Transition::Default
                } else {
                    Transition::Instant
                },
            });
        }
        ops.append(&mut ctx.em.borrow_mut().ops);
        ctx.em.borrow_mut().ops = ops;
        // Handlers kept with an `await` in flight run the old bytecode
        // against their old scopes: point those at the new cells.
        {
            let new_envs = ctx.registry.borrow().envs.clone();
            for (key, old_env) in &carry.old.envs {
                let (Some(o), Some(n)) = (
                    old_env.upgrade(),
                    new_envs.get(key).and_then(|w| w.upgrade()),
                ) else {
                    continue;
                };
                o.redirect(&n, &carry.old_prog, &ctx.vm.prog);
            }
        }
        // Cells nobody took: renamed or retyped (reset, with a warning),
        // waiting for a parked bar, or gone with their declaration.
        let mut left: Vec<(Rc<str>, reload::CellRec)> = carry.old.cells.drain().collect();
        left.sort_by(|a, b| a.0.cmp(&b.0));
        let parked = |key: &str| ctx.parked.borrow().iter().any(|p| key.starts_with(&**p));
        // (audit-reload-closed-state) The cells a closed popup's content
        // kept wait for it to open (`pending`, as a parked bar's do) while
        // the surface it is in is still mounted.
        let in_surface = |key: &str| {
            carry.surfaces.iter().any(|(ident, _)| {
                key.strip_prefix(&**ident)
                    .is_some_and(|r| r.starts_with(['/', '[', '#']))
            })
        };
        let waits =
            |key: &str| parked(key) || (old.closed.borrow().contains(key) && in_surface(key));
        // A file renamed in this load is one owner under both names: the
        // cells of the modules gone pair with those of the modules new
        // (decisions.md 2026-10-05, the edit table as the fuzzer reads
        // it: a module renamed in one load resets as `renamed`).
        let modules = |p: &Program| {
            p.files
                .iter()
                .map(|f| f.module.clone())
                .collect::<std::collections::HashSet<String>>()
        };
        let (old_modules, new_modules) = (modules(&carry.old_prog), modules(&ctx.vm.prog));
        let group = |owner: &str| -> String {
            match owner.rsplit_once('#') {
                Some((scope, who)) if old_modules.contains(who) != new_modules.contains(who) => {
                    format!("{scope}#\u{0}renamed module")
                }
                _ => owner.to_string(),
            }
        };
        // How many cells each owner lost: more than it gained, and some of
        // them were removed (decisions.md, removed-state-notice).
        let mut lost: HashMap<String, usize> = HashMap::new();
        for (key, _) in left.iter().filter(|(k, _)| !waits(k)) {
            *lost.entry(group(reload::cell_owner(key))).or_default() += 1;
        }
        let mut gained: HashMap<String, usize> = HashMap::new();
        for owner in &carry.fresh {
            *gained.entry(group(owner)).or_default() += 1;
        }
        for (key, rec) in left {
            if waits(&key) {
                if let Some(r) = &self.root {
                    let _ = rt.reparent(rec_holder(&rec), Some(r.id()));
                }
                ctx.pending
                    .borrow_mut()
                    .insert(key, (rec, carry.old_prog.clone()));
                continue;
            }
            // A rename is a cell its owner (the same file or component,
            // in the same place) lost while gaining another; a cell whose
            // owner gained none was removed, and goes without a word.
            let owner = group(reload::cell_owner(&key));
            let gained = gained.get(&owner).copied().unwrap_or(0);
            if gained > 0 {
                let why = if lost.get(&owner).copied().unwrap_or(0) > gained {
                    "renamed or removed"
                } else {
                    "renamed"
                };
                report.reset_cell(rec.path().to_string(), why.to_string());
            } else if let Some(why) = carry.surface_kind_change(&key) {
                report.reset_cell(rec.path().to_string(), why.to_string());
            } else if module_gone(&rec, &carry.old_prog, &ctx.vm.prog) && !rec.at_default(&rt) {
                // A file's cell whose module is gone: removed, or renamed
                // in an earlier load (the new file saved first). A value
                // the user set is lost, so say so (design.md: real
                // ambiguity resets with a warning; decisions.md, wave2-exit).
                report.reset_cell(
                    rec.path().to_string(),
                    "removed with its module".to_string(),
                );
            }
        }
        // Cells waiting since an earlier reload move to the new root, out
        // of the old one disposed below; those of a closed popup whose
        // surface went go: nothing will open them again.
        let gone: Vec<Rc<str>> = ctx
            .pending
            .borrow()
            .iter()
            .filter_map(|(k, (rec, _))| {
                if parked(k) || in_surface(k) {
                    if let Some(r) = &self.root {
                        let _ = rt.reparent(rec_holder(rec), Some(r.id()));
                    }
                    None
                } else {
                    Some(k.clone())
                }
            })
            .collect();
        for k in gone {
            let rec = ctx.pending.borrow_mut().remove(&k);
            if let Some((rec, _)) = rec {
                rec.dispose(&rt);
            }
        }
        report.finish();
        ctx.handover.borrow_mut().extend(carry.handover.drain(..));
        // The old instance goes: what it still owns (changed handlers and
        // their tasks, cells nobody kept) is disposed.
        if let Some(s) = old_root {
            s.dispose(&rt);
        }
        if let Some(t) = old_tokens {
            rt.dispose(t.id());
        }
        if let Some(p) = old.palette_memo.take() {
            rt.dispose(p.id());
        }
        old.em.borrow_mut().ops.clear();
        // Removing replaces the old cells' last writes, queued above.
        if let Some(store) = &ctx.storage.persist
            && !store.is_read_only()
        {
            for path in carry.dropped.drain(..) {
                let _ = store.remove(&path);
            }
        }
        for w in build.identity.warnings() {
            report.notices.push(w.clone());
            report.ambiguous.push(w.clone());
        }
        self.inspect_reloaded(build, &report);
        report
    }

    /// `strand reload --hard`: drop every non-persisted state and
    /// recreate every surface (the old instance is unmounted first, so
    /// persisted cells are written and read again).
    ///
    /// The lock is exempt from reload (design.md, "Lock screen"): while a
    /// `lock` is shown nothing is torn down, and the report says
    /// [`EditClass::LockDeferred`] for the caller to retry after the
    /// unlock, as [`Instance::reload`] does.
    ///
    /// [`EditClass::LockDeferred`]: crate::reconcile::EditClass::LockDeferred
    pub fn reload_hard(&mut self, build: &crate::reconcile::Build) -> crate::reconcile::Report {
        if self.lock_shown() {
            let mut r = crate::reconcile::Report::default();
            r.class(crate::reconcile::EditClass::LockDeferred);
            return r;
        }
        let host = self.ctx.vm.host.clone();
        let storage = self.ctx.storage.clone();
        let parked = std::mem::take(&mut *self.ctx.pending.borrow_mut());
        drop(parked);
        let mut prior = std::mem::take(&mut self.ctx.em.borrow_mut().ops);
        // Hold what the old tree holds across the teardown (released once
        // the new tree has taken its own: `Instance::collect`).
        self.release_bridge();
        let held: Vec<Arc<crate::lower::ServiceUses>> = self
            .ctx
            .holds
            .borrow()
            .values()
            .filter(|h| h.acquired)
            .map(|h| h.services.clone())
            .collect();
        for uses in &held {
            mount::hold_services(&*host, &self.rt, uses, true);
        }
        *self.bridge.borrow_mut() = held;
        if let Some(s) = self.root.take() {
            s.dispose(&self.rt);
        }
        if let Some(t) = self.tokens.take() {
            self.rt.dispose(t.id());
        }
        if let Some(p) = self.ctx.palette_memo.take() {
            self.rt.dispose(p.id());
        }
        // Wait (bounded) for the persisted writes the unmount queued, so
        // the new cells read them.
        if let Some(p) = &storage.persist {
            p.sync(std::time::Duration::from_secs(2));
        }
        let mut em = Emitter::continuing(&self.ctx.em.borrow());
        {
            let old = self.ctx.em.borrow();
            prior.extend(em.drop_all(&old));
        }
        let changed = match &self.ctx.hashes {
            Some(h) => build.hashes.changed_services(h),
            None => Vec::new(),
        };
        for svc in build.program.services.values() {
            if changed.contains(&svc.name) {
                host.restart(&self.rt, svc, &build.program.types);
            } else {
                host.retype(&self.rt, svc, &build.program.types);
            }
        }
        if let Some(h) = &self.ctx.hashes {
            for name in build.hashes.removed_services(h) {
                host.stop(&self.rt, &name);
            }
        }
        declare_blocks(
            &self.rt,
            host.as_ref(),
            &build.program,
            Some(self.ctx.vm.prog.as_ref()),
        );
        let vm = Vm::new(build.program.clone(), host);
        if let Some(t) = self.ctx.vm.theme() {
            vm.set_theme(t);
        }
        vm.set_runs(self.ctx.vm.runs());
        vm.runs().declare(&self.rt, &vm.prog);
        let ctx = Ctx::create(
            vm,
            em,
            storage,
            Some(build.identity.clone()),
            Some(build.hashes.clone()),
        );
        *ctx.lock.borrow_mut() = self.ctx.lock.borrow().clone();
        self.ctx = ctx.clone();
        self.boot(true);
        let mut ops = prior;
        ops.append(&mut ctx.em.borrow_mut().ops);
        ctx.em.borrow_mut().ops = ops;
        self.inspect.compiled(build, true);
        let mut r = crate::reconcile::Report::default();
        r.class(crate::reconcile::EditClass::Hard);
        r
    }

    /// True while a `lock` surface is shown (reloads that change a lock
    /// wait for the unlock): while the compositor reports the session
    /// locked, its exit playing included (`Unlocking`), never after it
    /// reported `Finished` or `Unlocked`; before
    /// any report since the lock opened, while a `lock` on the scene is
    /// not `open: false` (`lock.rs`).
    pub fn lock_shown(&self) -> bool {
        match self.ctx.lock.borrow().as_ref().map(|l| l.phase()) {
            Some(lock::Phase::Locked | lock::Phase::Leaving) => return true,
            Some(lock::Phase::Ended) => return false,
            Some(lock::Phase::Unreported) | None => {}
        }
        let em = self.ctx.em.borrow();
        em.nodes.iter().any(|(id, e)| {
            e.kind == strand_scene::NodeKind::Lock
                && em.is_on_scene(*id)
                && em.sent.get(id).and_then(|s| s.get(&SceneProp::Open))
                    != Some(&PropValue::Bool(false))
        })
    }

    /// The compositor's report on the session lock (the binary's
    /// `ToLogic::LockState`). At `Unlocking` (or an `Unlocked` with no
    /// exit before it), and at a refusal, the runtime writes each
    /// `lock`'s two-way `open` false; see `lock.rs`. The change lands with
    /// the next tick.
    pub fn set_session_lock(&self, state: SessionLock) {
        let Some(track) = self.ctx.lock.borrow().clone() else {
            return;
        };
        if state == SessionLock::Locked && track.phase() == lock::Phase::Ended {
            self.ctx.new_lock_session();
        }
        if !track.report(&self.rt, state) {
            return;
        }
        let locks: Vec<NodeId> = {
            let em = self.ctx.em.borrow();
            em.nodes
                .iter()
                .filter(|(_, e)| {
                    e.kind == strand_scene::NodeKind::Lock
                        && e.two_way.iter().any(|(p, _, _)| *p == SceneProp::Open)
                })
                .map(|(id, _)| *id)
                .collect()
        };
        for node in locks {
            if let Err(e) = self.write(node, SceneProp::Open, PropValue::Bool(false)) {
                let err = self
                    .ctx
                    .unlocated("the lock's `open` at the unlock".into(), e);
                self.ctx.errors.borrow_mut().push(err);
            }
        }
    }

    pub fn runtime(&self) -> &Runtime {
        &self.rt
    }

    pub fn vm(&self) -> &Rc<Vm> {
        &self.ctx.vm
    }

    /// (M6) The commands handlers' calls of declared actions asked for
    /// since the last call, in order (call it after a tick): the host
    /// starts each detached, off the logic thread.
    pub fn take_execs(&self) -> Vec<crate::vm::ExecRequest> {
        self.ctx.vm.take_execs()
    }

    /// (lockmon) What the host says of declared action `action`'s
    /// commands: whether one runs, and when the one running longest
    /// started (local time; `rec.started` keeps it to the minute).
    /// `rec.running` and `rec.started` read it on the next flush. An
    /// action the program does not declare is ignored.
    pub fn set_action_run(
        &self,
        action: &str,
        running: bool,
        started: Option<chrono::NaiveDateTime>,
    ) {
        self.ctx.vm.runs().set(&self.rt, action, running, started);
    }

    /// (action-error) Why declared action `action`'s last command failed,
    /// or `None` once it has not (`rec.error`, on the next flush). An action
    /// the program does not declare is ignored.
    pub fn set_action_error(&self, action: &str, error: Option<&str>) {
        self.ctx.vm.runs().set_error(&self.rt, action, error);
    }

    /// (proc-run) What the host says of declared action `action`'s run:
    /// a run starting, the lines its command printed, the status it ended
    /// with, why it failed, whether one runs, applied together on the next
    /// flush in [`RunUpdate`]'s order (the end order, spec.md 5.7). An
    /// action the program does not declare is ignored.
    ///
    /// [`RunUpdate`]: crate::vm::runs::RunUpdate
    pub fn update_action_run(&self, action: &str, update: crate::vm::runs::RunUpdate) {
        self.ctx.vm.runs().update(&self.rt, action, update);
    }

    /// (lockmon) Whether a command of `action` runs, as last set with
    /// [`Instance::set_action_run`]; `None` for an action the program
    /// does not declare.
    pub fn action_running(&self, action: &str) -> Option<bool> {
        self.ctx.vm.runs().running(&self.rt, action)
    }

    /// Advance the logic clock to `now` and end the tick.
    pub fn tick(&self, now: Duration) -> Update {
        // (history) Time slept since the last tick is a gap in what the
        // graphs keep, told before anything records after it.
        if !self.history.is_empty() {
            self.history.observe(Some(&self.rt));
        }
        let tick = self.rt.tick(now);
        self.collect(tick)
    }

    /// End the tick without moving the clock.
    pub fn flush(&self) -> Update {
        let tick = self.rt.flush();
        self.collect(tick)
    }

    /// Tells render which elements' laid-out sizes bindings read
    /// (`Prop::Watch`): it reports only those, and holds a frame for a
    /// container query's answer. An element not on the scene yet is
    /// told once it is.
    fn emit_watched(&self) {
        let watched = self.ctx.vm.take_watched();
        if watched.is_empty() {
            return;
        }
        let mut later = Vec::new();
        let mut em = self.ctx.em.borrow_mut();
        let mut seen = std::collections::HashSet::new();
        for state in watched {
            if !seen.insert(Rc::as_ptr(&state)) {
                continue;
            }
            let Some(id) = state.scene.get() else {
                // Kept while something else still holds it.
                if Rc::strong_count(&state) > 1 {
                    later.push(state);
                }
                continue;
            };
            let ours = em
                .nodes
                .get(&id)
                .is_some_and(|e| Rc::ptr_eq(&e.state, &state));
            if !ours {
                continue;
            }
            let bits = state.watch.get();
            let query = bits & NodeState::WATCH_QUERY != 0;
            // `size`, or what more is read joined by `_`: `box`,
            // `query`, `box_query`, (flex) `pointer`, `box_pointer`, ….
            let mut kw: Vec<&str> = Vec::new();
            if bits & NodeState::WATCH_BOX != 0 {
                kw.push("box");
            }
            if query {
                kw.push("query");
            }
            if bits & NodeState::WATCH_POINTER != 0 {
                kw.push("pointer");
            }
            if bits & NodeState::WATCH_SCROLL != 0 {
                kw.push("scroll");
            }
            let kw = if kw.is_empty() {
                "size".to_string()
            } else {
                kw.join("_")
            };
            em.set(
                id,
                SceneProp::Watch,
                PropValue::Keyword(kw),
                Transition::Instant,
            );
        }
        drop(em);
        for s in later {
            self.ctx.vm.watch(&s, 0);
        }
    }

    /// Let go of what a hard reload held across its teardown.
    fn release_bridge(&self) {
        let held = std::mem::take(&mut *self.bridge.borrow_mut());
        for uses in held.iter().rev() {
            mount::hold_services(&*self.ctx.vm.host, &self.rt, uses, false);
        }
    }

    fn collect(&self, tick: strand_core::Tick) -> Update {
        let mut tick = tick;
        let mut new_tokens = None;
        let mut errs = Vec::new();
        let mut diagnostics = Vec::new();
        // (list-start) The ops before the tick flushed again for a start.
        let mut first_pass = None;
        let mut recovered = Vec::new();
        loop {
            for pass in 0.. {
                // (report) The cells this tick wrote, told to the tap.
                self.tap_cells(&tick.written);
                // The new tree took its holds during the tick.
                self.release_bridge();
                for id in &tick.changed {
                    if self.tokens.is_some_and(|t| t.id() == *id) {
                        new_tokens = self.tokens.and_then(|t| t.get_untracked(&self.rt).ok());
                        continue;
                    }
                    self.emit_binding(*id);
                }
                self.ctx.settle_node_props();
                self.emit_watched();
                errs.extend(tick.errors);
                diagnostics.extend(tick.diagnostics);
                // (list-start) A list's start is its `selected_index` in
                // the tick that sets it: what reads it goes in the same
                // diff. A start that moves with what it starts stops after
                // a few.
                if pass == MAX_START_PASSES || !self.read_starts() {
                    break;
                }
                first_pass.get_or_insert(self.ctx.em.borrow().ops.len());
                tick = self.rt.flush();
            }
            // A component whose failed value is back runs on in the tick
            // that brought it. Each round ends a fault that stood, and
            // only `freeze` adds one, so the rounds end.
            let back = self.thaw_recovered();
            if back.is_empty() {
                break;
            }
            recovered.extend(back);
            tick = self.rt.flush();
        }
        self.ctx.em.borrow_mut().left_rows.clear();
        let mut ops = std::mem::take(&mut self.ctx.em.borrow_mut().ops);
        if let Some(from) = first_pass {
            starts::merge_sets(&mut ops, from);
        }
        if let Some(table) = new_tokens {
            ops.push(SceneOp::SetTokens {
                table,
                transition: Transition::Default,
            });
        }
        let kept = self.inspect_tick(&ops, self.ctx.kept.borrow_mut().drain(..).collect());
        let mut errors: Vec<RuntimeError> = self.ctx.errors.borrow_mut().drain(..).collect();
        for (id, e) in errs {
            let site = self.ctx.sites.borrow().get(&id).cloned();
            let err = match site {
                Some(site) => self.ctx.located_at(&site, id, e),
                None => self.ctx.unlocated(self.rt.name(id).to_string(), e),
            };
            errors.push(err);
        }
        // A value that failed on the way (a ratio of a service's numbers
        // before their first read, 0 / 0) and has one by the tick's end is
        // no fault.
        errors.retain(|e| self.computes(e) != Some(true));
        self.ctx.vm.clear_faults();
        Update {
            diff: SceneDiff {
                ops,
                window_asks: std::mem::take(&mut *self.ctx.window_asks.borrow_mut()),
                asks: std::mem::take(&mut *self.ctx.asks.borrow_mut()),
                ..SceneDiff::default()
            },
            errors,
            recovered,
            diagnostics: self.ctx.storage.tokens.with_notices(diagnostics),
            notices: self.ctx.notices.borrow_mut().drain(..).collect(),
            kept,
        }
    }

    fn emit_binding(&self, id: CoreId) {
        let (memo, scene, prop, site, boot) = {
            let em = self.ctx.em.borrow();
            let Some(b) = em.bindings.get(&id) else {
                return;
            };
            (b.memo, b.scene, b.prop, b.site.clone(), b.boot.clone())
        };
        match memo.get_untracked(&self.rt) {
            Ok(out) => {
                // A node named is set at the tick's end, as it is then.
                let named = out.node.is_some();
                self.ctx.name_node(scene, prop, out.node);
                if !named {
                    let t = boot.transition(out.transition);
                    self.ctx.em.borrow_mut().set(scene, prop, out.value, t);
                }
            }
            // Errors are values: the prop keeps its last good value.
            Err(e) => {
                let err = self.ctx.located_at(&site, id, e);
                self.ctx.errors.borrow_mut().push(err);
            }
        }
    }

    /// One turn of the host loop (the `strand run` logic thread): services
    /// driven by the wall clock are set to `wall` (forward or back),
    /// the logic clock moves to `now` and the tick ends. Returns the
    /// tick's update (its diff goes to render, its errors to the overlay)
    /// and when to come back if nothing else (input, a monitor hook, an IO
    /// wake) happens first.
    pub fn step(&self, now: Duration, wall: SystemTime) -> (Update, Wake) {
        // Always: the wall clock can jump back (a manual set, an NTP
        // step), and a clock reader mounted by this step (a popup opened)
        // must see the time now, not when the clock last had a reader.
        // The clock's signals skip equal values, so this is cheap.
        self.wake(wall);
        let update = self.tick(now);
        let wake = Wake {
            deadline: self.next_deadline(),
            wall: self.next_wake(),
        };
        (update, wake)
    }

    /// Whether scene ops wait for the next tick's diff: ones pushed
    /// after this tick's diff was taken (a fault's outline from
    /// [`Instance::freeze`], an external node created or removed), which
    /// the host loop steps again for at once.
    pub fn has_pending_ops(&self) -> bool {
        !self.ctx.em.borrow().ops.is_empty()
    }

    /// When the host loop must run next: the runtime's next deadline
    /// (timers, sleeping handlers) as a logic-clock time.
    pub fn next_deadline(&self) -> Option<Duration> {
        self.rt.next_deadline()
    }

    /// The next wall-clock time services need (the clock's next minute).
    pub fn next_wake(&self) -> Option<SystemTime> {
        self.ctx.vm.host.next_wake(&self.rt)
    }

    /// The wall clock reached `now` (the host loop woke for
    /// [`Instance::next_wake`]).
    pub fn wake(&self, now: SystemTime) {
        self.ctx.vm.host.wake(&self.rt, now);
    }

    /// Deliver `on <event>` to `node`, or to its nearest ancestor that
    /// handles it. Returns whether a handler got it.
    pub fn event(&self, node: NodeId, event: &str, args: Vec<Value>) -> bool {
        self.ctx.route(&self.rt, node, event, args, None)
    }

    /// (M5) [`Instance::event`] for an event a press caused: `input` (its
    /// surface and compositor serial) goes to the actions the handler
    /// calls before its first `await`, which ask an xdg-activation token
    /// with it (`strand_core::ActionCtx`; docs/architecture.md, "Handler
    /// input context").
    pub fn event_with(
        &self,
        node: NodeId,
        event: &str,
        args: Vec<Value>,
        input: Option<crate::vm::InputCtx>,
    ) -> bool {
        self.ctx.route(&self.rt, node, event, args, input)
    }

    /// (keyboard) Runs the claim numbered `handler` of `node` for `key`
    /// (`on key "ctrl+n" { … }`, as the router chose it); `args` holds the
    /// `Key` record for its `(k)`. Returns whether it ran.
    pub fn claim(
        &self,
        node: NodeId,
        handler: u32,
        key: &strand_scene::KeyInput,
        args: Vec<Value>,
        input: Option<crate::vm::InputCtx>,
    ) -> bool {
        self.ctx
            .run_claim(&self.rt, node, handler, key, args, input)
    }

    /// Render reports a node flag (`hover` and friends).
    pub fn set_flag(&self, node: NodeId, flag: NodeFlag, on: bool) {
        let state = self
            .ctx
            .em
            .borrow()
            .nodes
            .get(&node)
            .map(|e| e.state.clone());
        if let Some(s) = state {
            let sig = match flag {
                NodeFlag::Hover => s.hover,
                NodeFlag::Pressed => s.pressed,
                NodeFlag::Focused => s.focused,
                NodeFlag::Selected => s.selected,
                NodeFlag::Maximized => s.window(&self.rt).maximized,
                NodeFlag::Fullscreen => s.window(&self.rt).fullscreen,
                NodeFlag::Tiled => s.window(&self.rt).tiled,
                NodeFlag::Decorated => s.window(&self.rt).decorated,
                NodeFlag::Blank => s.blank(&self.rt),
            };
            let _ = sig.set(&self.rt, on);
        }
    }

    /// (keyboard) Render reports where `list`'s selection is
    /// (`results.selected_index`): a row's global index, or `None`; and
    /// (list-start) whether the user `moved` it since the list last
    /// started, which decides whether logic reads a changed start as the
    /// list's place in the tick it sets it ([`Instance::tick`]).
    pub fn set_selected_index(&self, list: NodeId, index: Option<u32>, moved: bool) {
        let state = self
            .ctx
            .em
            .borrow()
            .nodes
            .get(&list)
            .map(|e| e.state.clone());
        if let Some(s) = state {
            let v = index.map_or(Value::Null, |i| Value::int(i64::from(i)));
            s.list_moved.set(moved);
            let _ = s.selected_index(&self.rt).set(&self.rt, v);
        }
    }

    /// (keyboard) Render reports where a `scroll` or `list` whose position is
    /// read is scrolled to (`s.scroll_x`, `s.scroll_y`).
    pub fn set_scroll(&self, node: NodeId, x: f32, y: f32) {
        let state = self
            .ctx
            .em
            .borrow()
            .nodes
            .get(&node)
            .map(|e| e.state.clone());
        if let Some(s) = state {
            let _ = s
                .scroll_x(&self.rt)
                .set(&self.rt, Value::float(f64::from(x)));
            let _ = s
                .scroll_y(&self.rt)
                .set(&self.rt, Value::float(f64::from(y)));
        }
    }

    /// (M4) Render's window for the virtualised `list` node `list`
    /// (`ToLogic::ListWindow`): the `count` rows from global index
    /// `first` are mounted, by key, and the rest unmounted; the ops are
    /// marked `window` and `row_first` follows. A window past the end
    /// shows the list's last rows. Returns false when `list` is not a
    /// mounted virtualised list.
    pub fn set_list_window(&self, list: NodeId, first: u32, count: u32) -> bool {
        let set = self.ctx.list_windows.borrow().get(&list).cloned();
        match set {
            Some((set, _)) => {
                set(&self.rt, first as usize, count as usize);
                true
            }
            None => false,
        }
    }

    /// (M6) Render laid `node` out at `rect` (its box in its surface's
    /// coordinates, `id.box`): sets its box and its size.
    pub fn set_box(&self, node: NodeId, rect: strand_scene::LogicalRect) {
        let state = self
            .ctx
            .em
            .borrow()
            .nodes
            .get(&node)
            .map(|e| e.state.clone());
        let Some(s) = state else {
            return;
        };
        if let Some(ty) = self.ctx.vm.types().find_schema_record("Rect") {
            let f = |v: f32| Value::float(v as f64);
            let r = Value::record(ty, vec![f(rect.x), f(rect.y), f(rect.w), f(rect.h)]);
            let _ = s.rect(&self.rt).set(&self.rt, r);
        }
        self.set_size(node, rect.w, rect.h);
    }

    /// (flex) Render reports the pointer over `node` (`self.pointer`,
    /// `ToLogic::Pointer`): where it is in the node's laid-out box, or
    /// `None` once it is not over it (nor held in a press that began on
    /// it).
    pub fn set_pointer(&self, node: NodeId, at: Option<strand_scene::LogicalPoint>) {
        let state = self
            .ctx
            .em
            .borrow()
            .nodes
            .get(&node)
            .map(|e| e.state.clone());
        let Some(s) = state else {
            return;
        };
        let v = match (at, self.ctx.vm.types().find_schema_record("Point")) {
            (Some(p), Some(ty)) => {
                Value::record(ty, vec![Value::float(p.x as f64), Value::float(p.y as f64)])
            }
            _ => Value::Null,
        };
        let _ = s.pointer(&self.rt).set(&self.rt, v);
    }

    /// Render reports a node's laid-out size (`self.width`).
    pub fn set_size(&self, node: NodeId, width: f32, height: f32) {
        let state = self
            .ctx
            .em
            .borrow()
            .nodes
            .get(&node)
            .map(|e| e.state.clone());
        if let Some(s) = state {
            s.laid_out.set(true);
            let _ = s.width.set(&self.rt, Value::float(width as f64));
            let _ = s.height.set(&self.rt, Value::float(height as f64));
        }
    }

    /// A widget wrote `prop` (`value: <-> level`): write it to the bound
    /// place, outside any handler. (M6) The router opening or closing a
    /// `trigger: hover` popup writes its `open`, which the popup owns.
    pub fn write(&self, node: NodeId, prop: SceneProp, value: PropValue) -> Result<(), Error> {
        if prop == SceneProp::Open {
            let shown = {
                let em = self.ctx.em.borrow();
                let hover = em.sent.get(&node).and_then(|m| m.get(&SceneProp::Trigger))
                    == Some(&PropValue::Keyword("hover".into()));
                em.nodes.get(&node).filter(|_| hover).map(|e| e.state.open)
            };
            if let Some(shown) = shown {
                let PropValue::Bool(on) = value else {
                    return Err(Error::failed("a popup's `open` is true or false"));
                };
                self.inspect_write(node, prop, &value);
                return shown.set(&self.rt, on);
            }
        }
        let target = self.ctx.em.borrow().nodes.get(&node).and_then(|e| {
            e.two_way
                .iter()
                .find(|(p, _, _)| *p == prop)
                .map(|(_, tw, env)| (tw.clone(), env.clone()))
        });
        let Some((tw, env)) = target else {
            return Err(Error::failed(format!(
                "`{}` is not bound two-way here",
                prop.name()
            )));
        };
        self.inspect_write(node, prop, &value);
        self.note_secret_write(node, prop, &tw, &env);
        let vm = self.ctx.vm.clone();
        let v = convert::from_prop(&vm.prog.types, &tw.ty, &value)
            .ok_or_else(|| Error::failed("the written value does not fit the binding"))?;
        let indices = tw
            .indices
            .iter()
            .map(|c| self.rt.untrack(|rt| vm.eval(rt, *c, &env)))
            .collect::<Result<Vec<_>, _>>()?;
        vm.write_place(&self.rt, &tw.place, indices, &env, v)
    }

    /// (gallery) A left press on the element `on` while the `keyboard:
    /// exclusive` surface `node` is open on another surface: a click away
    /// from it, which writes its `open` false, unless the click the press
    /// would end in runs a handler that writes the state `open` is bound
    /// to. That handler decides then (`on click { menu = !menu }` on a
    /// bar's button closes the menu it opened; closing it here first
    /// would have the click open it again). (final-review) A press on the
    /// anchor of an open popup is one too, and its `on dismiss` runs.
    pub fn press_away(&self, node: NodeId, on: NodeId) -> Result<(), Error> {
        if self.click_writes_open(node, on) {
            return Ok(());
        }
        self.write(node, SceneProp::Open, PropValue::Bool(false))?;
        let popup = self.ctx.em.borrow().nodes.get(&node).map(|e| e.kind) == Some(NodeKind::Popup);
        if popup {
            self.event(node, "dismiss", Vec::new());
        }
        Ok(())
    }

    /// Whether a click on `on` runs a handler (its own, else its nearest
    /// ancestor's, as `Ctx::route` finds it, and the next one out where it
    /// calls `propagate()`; or the `on activate` of a
    /// list's row, or of an element with no `on click`) that writes the
    /// cell `node`'s two-way `open` is bound to.
    fn click_writes_open(&self, node: NodeId, on: NodeId) -> bool {
        let em = self.ctx.em.borrow();
        let bound = em.nodes.get(&node).and_then(|e| {
            let (_, tw, env) = e.two_way.iter().find(|(p, ..)| *p == SceneProp::Open)?;
            report::place_cell(tw, env)
        });
        let Some(bound) = bound else { return false };
        let mut cur = Some(on);
        let mut clicked = false;
        while let Some(e) = cur.and_then(|n| em.nodes.get(&n)) {
            for event in ["activate", "click"] {
                if clicked && event == "click" {
                    continue;
                }
                let all = e.events.get(event).map_or(&[][..], Vec::as_slice);
                let (mut runs, mut goes_on) = (false, false);
                for l in all.iter().filter(|l| l.active(&self.rt)) {
                    if self.rt.write_edge(l.site, bound).is_some() {
                        return true;
                    }
                    runs = true;
                    goes_on |= l.propagates;
                }
                clicked |= event == "click" && runs && !goes_on;
            }
            cur = e.parent.filter(|_| !e.surface);
        }
        false
    }

    /// The value of an exported `file.name` (the CLI's `strand get`), or
    /// of a field inside it (`theme.prefs.compact`).
    pub fn get(&self, path: &str) -> Result<Value, Error> {
        let at = self.path_to(path)?;
        let root = self.ctx.vm.root.clone();
        let mut v = self
            .rt
            .untrack(|rt| self.ctx.vm.read_def(rt, at.def, &root))?;
        for s in at.steps {
            v = match (s, &v) {
                (PathStep::Field(f), _) => v
                    .field(&self.ctx.vm.prog.types, &f)
                    .cloned()
                    .ok_or_else(|| Error::failed(format!("`{path}` has no field `{f}`")))?,
                // (dictionary) The entry, or null when it is absent.
                (PathStep::Key(k), Value::Dict(d)) => d.get(&k).cloned().unwrap_or(Value::Null),
                (PathStep::Key(_), _) => Value::Null,
            };
        }
        Ok(v)
    }

    /// Write an exported `state` or settings file, or a field inside one
    /// (`strand set theme.look mocha`, `strand set theme.prefs.compact
    /// true`), or (dictionary) one entry of a dictionary by its key
    /// (`strand set prefs.wallpapers.DP-1 ~/walls/a.jpg`, inserted or
    /// replaced): an ordinary write, checked against the declared type.
    pub fn set(&self, path: &str, value: Value) -> Result<(), Error> {
        let at = self.path_to(path)?;
        let prog = self.ctx.vm.prog.clone();
        if prog.def(at.def).kind == DefKind::Let {
            return Err(Error::failed(format!("`{path}` is a `let`, not state")));
        }
        if !crate::vm::value::fits(&prog.types, &at.ty, &value) {
            return Err(Error::failed(format!(
                "`{path}` is a {}, not {}",
                prog.types.show(&at.ty),
                value.show(&prog.types)
            )));
        }
        let mut indices = Vec::new();
        let segs = at
            .steps
            .into_iter()
            .map(|s| match s {
                PathStep::Field(f) => crate::lower::PlaceSeg::Field(f),
                PathStep::Key(k) => {
                    indices.push(k);
                    crate::lower::PlaceSeg::Index
                }
            })
            .collect();
        let place = crate::lower::Place {
            root: crate::lower::PlaceRoot::Def(at.def),
            segs,
        };
        let root = self.ctx.vm.root.clone();
        self.ctx
            .vm
            .write_place(&self.rt, &place, indices, &root, value)
    }

    /// `strand set theme.look mocha`: [`Instance::set`] with the value
    /// written as text and read by the target's type: an enum variant by
    /// name, `true`/`false`, a number (`int`, `float`, `px`, `%`, `deg`,
    /// `ms`/`s`), a `#rrggbb` colour, text and paths as given, `null` for
    /// an optional value. (dictionary) A whole dictionary is not set from
    /// text, and an entry is not removed (its value is never `null`):
    /// both are refused, saying what does it.
    pub fn set_text(&self, path: &str, text: &str) -> Result<(), Error> {
        let at = self.path_to(path)?;
        let prog = self.ctx.vm.prog.clone();
        let ty = &at.ty;
        if matches!(ty.non_null(), crate::ty::Ty::Dict(..)) {
            return Err(Error::failed(format!(
                "`{path}` is a dictionary, `{}`: `strand set` writes one entry, `strand set \
                 {path}.<key> <value>`",
                prog.types.show(ty)
            )));
        }
        let text = text.trim();
        if text == "null"
            && let Some(dict) = &at.dict
        {
            return Err(Error::failed(format!(
                "`{path}`: `strand set` does not remove an entry (a dictionary's values are never \
                 `null`); a handler removes it with `{dict}.remove(k)`"
            )));
        }
        let value = parse_text(&prog.types, ty, text)
            .ok_or_else(|| Error::failed(format!("`{text}` is not a {}", prog.types.show(ty))))?;
        self.set(path, value)
    }

    /// (dictionary) Where a `strand get`/`set`/`toggle` path leads: the
    /// declaration it starts with, the fields after it, and, once a step
    /// reaches a dictionary, the rest of the path as one key read by the
    /// key type (`prefs.wallpapers.DP-1`, `f.scale.org.gnome.Nautilus`,
    /// so a dotted app id is one key). A key that does not read as one,
    /// or a dictionary with no key after it in a path that goes on, is
    /// refused.
    fn path_to(&self, path: &str) -> Result<PathTo, Error> {
        use crate::ty::Ty;
        let (d, rest) = self.export(path)?;
        let prog = &self.ctx.vm.prog;
        let mut ty = prog.def(d).ty.clone();
        let mut steps = Vec::with_capacity(rest.len());
        let mut dict = None;
        let mut i = 0;
        while let Some(f) = rest.get(i) {
            match ty.non_null() {
                Ty::Dict(k, v) => {
                    let key = rest[i..].join(".");
                    let read = parse_text(&prog.types, k, &key).ok_or_else(|| {
                        let head = path.strip_suffix(&format!(".{key}")).unwrap_or(path);
                        Error::failed(format!(
                            "`{key}` is not a key of `{head}`, a {}: its keys are {}",
                            prog.types.show(&ty),
                            prog.types.show(k)
                        ))
                    })?;
                    dict = Some(
                        std::iter::once(prog.def(d).name.as_str())
                            .chain(rest[..i].iter().map(String::as_str))
                            .collect::<Vec<_>>()
                            .join("."),
                    );
                    steps.push(PathStep::Key(read));
                    ty = (**v).clone();
                    break;
                }
                Ty::Record(r) => {
                    ty = prog
                        .types
                        .record(*r)
                        .fields
                        .iter()
                        .find(|x| x.name == *f)
                        .map(|x| x.ty.clone())
                        .ok_or_else(|| Error::failed(format!("`{path}` has no field `{f}`")))?;
                    steps.push(PathStep::Field(f.clone()));
                }
                _ => return Err(Error::failed(format!("`{path}` has no field `{f}`"))),
            }
            i += 1;
        }
        Ok(PathTo {
            def: d,
            steps,
            ty,
            dict,
        })
    }

    /// The exported declaration a `file.name[.field…]` path starts with,
    /// and the fields after it.
    fn export(&self, path: &str) -> Result<(DefId, Vec<String>), Error> {
        let prog = &self.ctx.vm.prog;
        let parts: Vec<&str> = path.split('.').collect();
        for n in (2..=parts.len()).rev() {
            let head = parts[..n].join(".");
            if let Some((_, d)) = prog.exports().find(|(p, _)| *p == head)
                && matches!(
                    prog.def(d).kind,
                    DefKind::State | DefKind::Let | DefKind::Settings
                )
            {
                return Ok((d, parts[n..].iter().map(|s| s.to_string()).collect()));
            }
        }
        // Settings files are user-facing whether exported or not:
        // `theme.prefs.compact`, or `prefs.compact` when one file has a
        // settings `prefs` (design.md: `strand set prefs.compact true`).
        let settings = |module: Option<&str>, name: &str| -> Vec<DefId> {
            prog.defs
                .iter()
                .enumerate()
                .filter(|(_, d)| {
                    d.kind == DefKind::Settings
                        && d.owner.is_none()
                        && d.name == name
                        && module.is_none_or(|m| d.module == m)
                })
                .map(|(i, _)| DefId(i as u32))
                .collect()
        };
        let rest = |from: usize| parts[from..].iter().map(|s| s.to_string()).collect();
        if parts.len() >= 2
            && let [d] = settings(Some(parts[0]), parts[1])[..]
        {
            return Ok((d, rest(2)));
        }
        match settings(None, parts[0])[..] {
            [d] => Ok((d, rest(1))),
            [] => Err(Error::failed(format!(
                "nothing is exported as `{path}`: check the name, and that its file marks it `export`"
            ))),
            _ => Err(Error::failed(format!(
                "more than one file has settings `{}`: name it as `<file>.{path}`",
                parts[0]
            ))),
        }
    }

    /// Function values the VM called so far ([`crate::vm::Vm::calls`]).
    pub fn lambda_calls(&self) -> u64 {
        self.ctx.vm.calls()
    }

    /// The longest local frame (or closure capture) a handler, binding
    /// or lambda has had so far ([`crate::vm::Vm::peak_frame`]; tests
    /// and the inspector).
    pub fn peak_frame(&self) -> usize {
        self.ctx.vm.peak_frame()
    }

    /// Entries in the mounted-settings list, live or not yet pruned
    /// (tests and the inspector).
    pub fn settings_len(&self) -> usize {
        self.ctx.settings.borrow().len()
    }

    /// Live persisted cells (tests and the inspector).
    pub fn persisted_len(&self) -> usize {
        self.ctx.persisted.borrow().len()
    }

    /// A top-level `state` or `let` of a file by module and name
    /// (exported or not; tests and the inspector).
    pub fn value_of(&self, module: &str, name: &str) -> Result<Value, Error> {
        let d = self.def_of(module, name)?;
        let root = self.ctx.vm.root.clone();
        self.rt.untrack(|rt| self.ctx.vm.read_def(rt, d, &root))
    }

    /// Write a top-level `state` of a file by module and name, or a field
    /// inside it (`set_value("theme", "prefs.compact", true)`; tests and
    /// the inspector): an ordinary write, outside any handler.
    pub fn set_value(&self, module: &str, name: &str, value: Value) -> Result<(), Error> {
        let mut parts = name.split('.');
        let d = self.def_of(module, parts.next().unwrap_or(""))?;
        let place = crate::lower::Place {
            root: crate::lower::PlaceRoot::Def(d),
            segs: parts
                .map(|f| crate::lower::PlaceSeg::Field(f.to_string()))
                .collect(),
        };
        let root = self.ctx.vm.root.clone();
        self.ctx
            .vm
            .write_place(&self.rt, &place, Vec::new(), &root, value)
    }

    fn def_of(&self, module: &str, name: &str) -> Result<crate::hir::DefId, Error> {
        let prog = &self.ctx.vm.prog;
        prog.defs
            .iter()
            .position(|d| d.module == module && d.name == name && d.owner.is_none())
            .map(|i| crate::hir::DefId(i as u32))
            .ok_or_else(|| Error::failed(format!("no `{module}.{name}`")))
    }

    /// The source element a scene node instantiates: its file, its
    /// program-wide `NodeIdx` and its span (the overlay's click to
    /// `$EDITOR`, the inspector's provenance).
    pub fn origin(&self, node: NodeId) -> Option<(FileId, crate::hir::NodeIdx, Span)> {
        let em = self.ctx.em.borrow();
        em.nodes.get(&node).map(|e| (e.file, e.idx, e.span))
    }

    /// (build-ready review) A handler failing the same way again is
    /// reported once more at its next failing run, as if new: called when
    /// a `strand watch` starts, which hears no fault reported before it
    /// (decisions.md handler-fault-repeat-watch).
    pub fn report_faults_again(&self) {
        let epoch = &self.ctx.fault_epoch;
        epoch.set(epoch.get().wrapping_add(1));
    }

    /// Freeze the component instance a runtime error happened in
    /// (design.md: "a runtime fault freezes one component outlined red"):
    /// its effects, timers and handlers stop, its state is kept. Returns
    /// whether something was frozen. A reload ends it, and so does the tick
    /// in which what failed has a value again ([`Update::recovered`]):
    /// numbers a service had not read yet, a list whose keys repeated for
    /// a moment. [`Instance::thaw`] undoes it by hand. (handler-fault) A handler's error
    /// ([`RuntimeError::handler`]) is a value that ended that run only
    /// (spec.md 8.3): nothing is frozen or outlined for it.
    pub fn freeze(&self, err: &RuntimeError) -> bool {
        if err.handler {
            return false;
        }
        {
            let mut standing = self.ctx.standing.borrow_mut();
            // One a fault: (review) without a source, by where it happened.
            standing.retain(|e| match (e.source, err.source) {
                (None, None) => (e.scope, &e.what, e.span) != (err.scope, &err.what, err.span),
                (a, b) => a != b,
            });
            standing.push(err.clone());
        }
        let frozen = match err.scope {
            Some(s) if !self.rt.is_suspended(s) => self.rt.suspend(s).is_ok(),
            _ => false,
        };
        // Outlined in red: the component's top nodes, or the failing node
        // of a fault at the config's top level.
        let nodes = match err.scope {
            Some(s) => self.ctx.em.borrow().scope_nodes(s),
            None => Vec::new(),
        };
        let nodes = if nodes.is_empty() {
            err.node.into_iter().collect()
        } else {
            nodes
        };
        let mut em = self.ctx.em.borrow_mut();
        let mut outlined = self.ctx.outlined.borrow_mut();
        for n in nodes {
            if outlined.contains_key(&n) || !em.nodes.contains_key(&n) {
                continue;
            }
            let was = em
                .sent
                .get(&n)
                .and_then(|p| p.get(&SceneProp::Border))
                .cloned();
            outlined.insert(n, was);
            em.set(n, SceneProp::Border, fault_outline(), Transition::Instant);
        }
        frozen
    }

    /// (lockmon review) The scene nodes fault `err` takes out: the top
    /// nodes of the scope it freezes (every instance of the lock, for a
    /// fault in the lock's own scope: its `screens:` pick, its `state`s,
    /// its timers and handlers; one monitor's lock for a fault inside
    /// that instance, an `if`'s or a `for`'s included), else the node
    /// whose prop or handler failed. Empty for a fault at the config's
    /// top level with no node.
    pub fn fault_nodes(&self, err: &RuntimeError) -> Vec<strand_scene::NodeId> {
        let mut nodes = match err.scope {
            Some(s) => self.ctx.em.borrow().scope_nodes(s),
            None => Vec::new(),
        };
        if let Some(n) = err.node
            && !nodes.contains(&n)
        {
            nodes.push(n);
        }
        nodes
    }

    /// Whether what failed as `err` has a value now; `None` when that
    /// cannot be asked (a handler's error, a fault only a reload ends:
    /// (review) an `on change` cut for feeding itself has a value to read
    /// all along, and that value was never what failed).
    fn computes(&self, err: &RuntimeError) -> Option<bool> {
        let cut = matches!(err.error, strand_core::Error::Cycle { .. });
        let id = err.source.filter(|_| !err.handler && !cut)?;
        let memo = self.ctx.em.borrow().bindings.get(&id).map(|b| b.memo);
        if let Some(memo) = memo {
            return Some(memo.get_untracked(&self.rt).is_ok());
        }
        let probe = self.ctx.probes.borrow().get(&id).cloned()?;
        Some(self.rt.untrack(|rt| probe(rt)))
    }

    /// Thaw what [`Instance::freeze`] froze for faults that are over, and
    /// return them. A scope with another fault standing stays frozen. A
    /// parked bar (its monitor unplugged) waits until it is back, since
    /// the same scope is held for that, and so does everything while a
    /// lock is shown: a lock that failed stays with the built-in one.
    fn thaw_recovered(&self) -> Vec<RuntimeError> {
        if self.ctx.standing.borrow().is_empty() || self.lock_shown() {
            return Vec::new();
        }
        let standing = std::mem::take(&mut *self.ctx.standing.borrow_mut());
        let (over, left): (Vec<_>, Vec<_>) = standing.into_iter().partition(|e| {
            let gone = e.source.is_some_and(|id| !self.rt.exists(id));
            (gone || self.computes(e) == Some(true)) && !self.is_parked(e)
        });
        *self.ctx.standing.borrow_mut() = left;
        for e in &over {
            let held = self.ctx.standing.borrow().iter().any(|o| match e.scope {
                Some(s) => o.scope == Some(s),
                None => o.scope.is_none() && o.node == e.node,
            });
            if !held {
                self.thaw(e);
            }
        }
        over
    }

    /// True if `err` happened in a bar parked with its monitor.
    fn is_parked(&self, err: &RuntimeError) -> bool {
        let nodes = self.fault_nodes(err);
        let on_scene = self.ctx.em.borrow().on_scene();
        !nodes.is_empty() && !nodes.iter().any(|n| on_scene.contains(n))
    }

    /// Resume a scope [`Instance::freeze`] froze and take its outline off.
    pub fn thaw(&self, err: &RuntimeError) {
        self.ctx.standing.borrow_mut().retain(|e| e != err);
        if let Some(s) = err.scope {
            self.rt.resume(s);
        }
        let nodes = match err.scope {
            Some(s) => self.ctx.em.borrow().scope_nodes(s),
            None => Vec::new(),
        };
        let mut em = self.ctx.em.borrow_mut();
        let mut outlined = self.ctx.outlined.borrow_mut();
        for n in nodes.into_iter().chain(err.node) {
            if let Some(was) = outlined.remove(&n) {
                em.set(
                    n,
                    SceneProp::Border,
                    was.unwrap_or(PropValue::Unset),
                    Transition::Instant,
                );
            }
        }
    }

    /// Scene nodes outlined as faulty (tests and the inspector).
    pub fn outlined(&self) -> Vec<NodeId> {
        let mut v: Vec<NodeId> = self.ctx.outlined.borrow().keys().copied().collect();
        v.sort();
        v
    }

    // -----------------------------------------------------------------
    // Nodes outside the program (the error overlay)

    /// Create a scene node that belongs to no element of the program (the
    /// error overlay's surface and its rows): it shares the instance's
    /// ids, goes out with the next tick's diff and is kept as it is
    /// across reloads. `parent: None` makes a surface root.
    pub fn external_create(&self, kind: NodeKind, parent: Option<NodeId>, index: usize) -> NodeId {
        self.ctx
            .em
            .borrow_mut()
            .external_create(kind, parent, index)
    }

    /// Set a prop of an external node (unchanged values are not resent).
    pub fn external_set(&self, id: NodeId, prop: SceneProp, value: PropValue) {
        let mut em = self.ctx.em.borrow_mut();
        if em.external.contains_key(&id) {
            em.set(id, prop, value, Transition::Default);
        }
    }

    /// Remove an external node and its subtree.
    pub fn external_remove(&self, id: NodeId) {
        self.ctx.em.borrow_mut().external_remove(id);
    }

    /// True if `id` is an external node (input on it is the caller's).
    pub fn is_external(&self, id: NodeId) -> bool {
        self.ctx.em.borrow().external.contains_key(&id)
    }

    /// The monitor `id` is gone for good (the surface layer's
    /// `monitor_forgotten`, 30 s after an unplug): its parked bars and
    /// their state are dropped. A monitor that comes back before this
    /// gets its bars back as they were. Returns whether a bar was parked
    /// for it.
    pub fn forget_screen(&self, id: &str) -> bool {
        let fs: Vec<_> = self
            .ctx
            .forgetters
            .borrow_mut()
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .collect();
        self.ctx
            .forgetters
            .borrow_mut()
            .retain(|f| f.strong_count() > 0);
        let key = Value::text(id);
        let mut any = false;
        for f in fs {
            any |= f(&self.rt, &key);
        }
        any
    }

    /// The files the theme reads, for the watcher: wallpapers given to
    /// `material(image:)` (their link targets are watched too) and files
    /// given to `import(…)`.
    pub fn theme_files(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        self.ctx.vm.theme().map(|t| t.files()).unwrap_or_default()
    }

    /// (public-release) `path`, a wallpaper among [`Instance::theme_files`],
    /// was read as a picture. What `material(image:)` is given can be a
    /// path another program chose (`media.art`), of any file.
    pub fn theme_image_read(&self, path: &std::path::Path) -> bool {
        self.ctx.vm.theme().is_some_and(|t| t.read_image(path))
    }

    /// Whether [`Instance::theme_files`] grew since the last call (a
    /// wallpaper path changed at run time).
    pub fn take_theme_files_changed(&self) -> bool {
        self.ctx.vm.theme().is_some_and(|t| t.take_files_changed())
    }

    /// The watcher saw these files change: palettes read from them are
    /// made again (a wallpaper re-quantised only if its content changed;
    /// the old palette holds meanwhile). Returns whether any was read.
    pub fn theme_files_changed(&self, paths: &[PathBuf]) -> bool {
        self.ctx
            .vm
            .theme()
            .is_some_and(|t| t.files_changed(&self.rt, paths))
    }

    /// (M6) The local files the mounted `image`s, `svg`s and `lottie`s
    /// draw (their sources as render reads them: a relative path under
    /// the config directory), sorted, for the watcher: a saved one is
    /// drawn anew with no reload (spec.md 6.1). Computed sources count
    /// with their current value; icon names and URLs are not files.
    pub fn asset_files(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self.ctx.assets.borrow().values().cloned().collect();
        out.sort();
        out.dedup();
        out
    }

    /// Whether [`Instance::asset_files`] may have changed since the last
    /// call (a source bound, changed or unmounted).
    pub fn take_assets_changed(&self) -> bool {
        self.ctx.assets_changed.replace(false)
    }

    /// The instance's theme host (tests: wait for wallpaper jobs).
    pub fn theme(&self) -> Option<Rc<crate::vm::theme::ThemeHost>> {
        self.ctx.vm.theme()
    }

    /// `[clear]` on "file changed but runtime overlay wins": drop the
    /// runtime overlay of `field` in the settings file `file` (as its
    /// notice names it), so the file's value applies. Returns whether a
    /// mounted file had that field.
    pub fn clear_settings_overlay(&self, file: &str, field: &str) -> bool {
        if let Some(done) = self.clear_token_notice(file, field) {
            return done;
        }
        let slots: Vec<_> = self
            .ctx
            .settings
            .borrow()
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .collect();
        let mut done = false;
        for s in slots {
            if let Some(h) = &s.handle
                && (h.path().to_string_lossy() == file
                    || h.overlay_path().to_string_lossy() == file)
            {
                done |= h.clear_overlay(&self.rt, field).is_ok();
            }
        }
        done
    }

    /// The settings files the mounted program reads (for the watcher).
    pub fn settings_files(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self
            .ctx
            .settings
            .borrow()
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .filter_map(|s| s.handle.as_ref().map(|h| h.path().to_path_buf()))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// The runtime overlay files of the mounted handles on the settings
    /// file `path` (what their overlay notices name).
    pub fn settings_overlay_paths(&self, path: &std::path::Path) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self
            .ctx
            .settings
            .borrow()
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .filter_map(|s| {
                let h = s.handle.as_ref()?;
                (h.path() == path).then(|| h.overlay_path().to_path_buf())
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// What reading each settings file the mounted program reads takes
    /// (one per file), for the watcher's thread: it reads a changed file
    /// there and hands the read to [`Instance::reload_settings_with`],
    /// so a slow or hung home directory never stalls a frame.
    pub fn settings_sources(&self) -> Vec<strand_core::SettingsSources> {
        let mut out: Vec<strand_core::SettingsSources> = Vec::new();
        for s in self
            .ctx
            .settings
            .borrow()
            .iter()
            .filter_map(std::rc::Weak::upgrade)
        {
            if let Some(h) = &s.handle
                && !out.iter().any(|o| o.path() == h.path())
            {
                out.push(h.sources());
            }
        }
        out.sort_by(|a, b| a.path().cmp(b.path()));
        out
    }

    /// The watcher saw `path` change: every mounted handle on it re-reads
    /// it (core's `Settings::reload`: each field checked on its own, a
    /// syntax error keeps the last good values). Returns whether one
    /// was mounted. Reads on this thread; `strand run` reads on the
    /// watcher's ([`Instance::reload_settings_with`]).
    pub fn reload_settings(&self, path: &std::path::Path) -> bool {
        self.reload_settings_with(path, None)
    }

    /// [`Instance::reload_settings`] with the file already read
    /// elsewhere (`SettingsSources::read`); `None` reads it here.
    pub fn reload_settings_with(
        &self,
        path: &std::path::Path,
        read: Option<strand_core::SettingsRead>,
    ) -> bool {
        let slots: Vec<_> = self
            .ctx
            .settings
            .borrow()
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .collect();
        let mut any = false;
        for s in slots {
            if let Some(h) = &s.handle
                && h.path() == path
            {
                match &read {
                    Some(r) => h.reload_with(&self.rt, r.clone()),
                    None => h.reload(&self.rt),
                }
                any = true;
            }
        }
        self.ctx
            .settings
            .borrow_mut()
            .retain(|w| w.strong_count() > 0);
        any
    }

    /// `@reset` and the overlay's `[reset]`: forget the stored value of
    /// the persisted cell at `path` (`toasts.dnd`, `TopBar[<id>].expanded`)
    /// and go back to its default. A cell that is not persisted (one a
    /// reload kept over a changed default: `launcher.query: kept "fir"
    /// (default changed) [reset]`) is set to its current default.
    pub fn reset(&self, path: &str) -> Result<(), Error> {
        self.forget_kept(path);
        let mut found = false;
        {
            let cells = self.ctx.persisted.borrow();
            for (p, cell) in cells.values() {
                if p == path {
                    cell.reset(&self.rt)?;
                    found = true;
                }
            }
        }
        if !found {
            let plain: Vec<(strand_core::Signal<Value>, Value)> = self
                .ctx
                .registry
                .borrow()
                .cells
                .values()
                .filter_map(|c| match c {
                    reload::CellRec::Plain {
                        sig,
                        default,
                        path: p,
                        persisted: None,
                        ..
                    } if p == path => Some((*sig, default.clone())),
                    _ => None,
                })
                .collect();
            for (sig, default) in plain {
                sig.set(&self.rt, default)?;
                found = true;
            }
        }
        if found {
            Ok(())
        } else {
            Err(Error::failed(format!("no state cell `{path}`")))
        }
    }

    /// Scene nodes with a handler for `event`, oldest first (tests:
    /// "click the first button").
    pub fn nodes_handling(&self, event: &str) -> Vec<NodeId> {
        let em = self.ctx.em.borrow();
        let mut v: Vec<NodeId> = em
            .nodes
            .iter()
            .filter(|(_, e)| e.events.contains_key(event))
            .map(|(id, _)| *id)
            .collect();
        v.sort();
        v
    }

    /// (history) The graph histories this instance keeps, one per series
    /// (decisions.md history): what tests and diagnostics read.
    pub fn histories(&self) -> Vec<HistoryInfo> {
        self.history.infos()
    }

    /// (history) Time kept history on `clock` from now on: tests pass
    /// their own boot and awake clocks
    /// (`strand_scene::backlog::clocks` by default).
    pub fn set_history_clock(&self, clock: strand_scene::backlog::ClockFn) {
        self.history.set_clock(clock);
    }

    /// (history) Seed the kept series `key` with `points` (a glitch
    /// report's replay starts with the history the live shell had):
    /// `false` when this config keeps no such series.
    pub fn seed_history(&self, key: &str, points: &[strand_scene::BacklogPoint]) -> bool {
        self.history.seed(&self.rt, key, points)
    }

    /// Unmount everything (the instance's scope is disposed: effects,
    /// timers and handler tasks stop, services are released). Dropping
    /// the instance does the same, so a reload that builds a new instance
    /// on the same runtime leaves nothing of the old one running.
    pub fn shutdown(&mut self) {
        self.release_bridge();
        if let Some(s) = self.root.take() {
            s.dispose(&self.rt);
        }
        if let Some(t) = self.tokens.take() {
            self.rt.dispose(t.id());
        }
        if let Some(p) = self.ctx.palette_memo.take() {
            self.rt.dispose(p.id());
        }
        let lock = self.ctx.lock.borrow_mut().take();
        if let Some(l) = lock {
            l.dispose(&self.rt);
        }
        self.history.shutdown(&self.rt, &*self.ctx.vm.host);
        self.ctx.em.borrow_mut().ops.clear();
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// `rec` is a file's (module's) cell, and the new program has no module
/// of that name any more.
fn module_gone(rec: &reload::CellRec, old: &Program, new: &Program) -> bool {
    let Some((module, _)) = rec.path().split_once('.') else {
        return false;
    };
    old.files.iter().any(|f| f.module == module) && !new.files.iter().any(|f| f.module == module)
}

/// (proc-run) Declare each action block of `program` to `host`
/// ([`ServiceHost::declare_block`]), and stop the blocks of `old` (the
/// program a reload replaces) that `program` no longer has under that
/// name, as a block or a service.
fn declare_blocks(rt: &Runtime, host: &dyn ServiceHost, program: &Program, old: Option<&Program>) {
    for exec in program.execs.values() {
        if let Some(block) = &exec.fields {
            host.declare_block(rt, &exec.name, block, &program.types);
        }
    }
    let Some(old) = old else {
        return;
    };
    for exec in old.execs.values().filter(|e| e.fields.is_some()) {
        let kept = program
            .execs
            .values()
            .any(|e| e.name == exec.name && e.fields.is_some())
            || program.services.values().any(|s| s.name == exec.name);
        if !kept {
            host.stop(rt, &exec.name);
        }
    }
}
