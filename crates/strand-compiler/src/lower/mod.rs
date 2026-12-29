//! Lowering: the typed HIR becomes a [`Program`] the VM runs.
//!
//! Every expression a binding, `let`, `fn`, handler or timer evaluates is
//! compiled to a [`Chunk`] of bytecode ([`code`]); the tree around them is
//! kept as a small structure ([`Node`]) the instantiator mounts: elements
//! with their props (scene props already resolved), `when` blocks, poses,
//! handlers, timers, `if`/`match`/`for` and component calls. A program is
//! plain data (`Send`), so the compiler worker can build it off the logic
//! thread.

pub mod code;
mod expr;
pub mod reads;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};

pub use code::{
    ArgMap, Chunk, ChunkId, Const, KeyedQuery, KeyedRoot, Lambda, Op, Pattern, Place, PlaceRoot,
    PlaceSeg,
};
pub use reads::{Reads, WriteTarget};
use strand_scene::{NodeKind, Prop as SceneProp};

use crate::hir::{self, DefId, DefKind, LocalId, LocalKind, NodeIdx, PoseKind, TimerKind};
use crate::schema::Schema;
use crate::source::FileId;
use crate::syntax::Span;
use crate::ty::{RecordId, Ty, TypeTable};

/// A compiled program.
#[derive(Clone, Debug, Default)]
pub struct Program {
    pub types: TypeTable,
    /// Every token path the program can read, with its type.
    pub tokens: BTreeMap<String, Ty>,
    pub chunks: Vec<Chunk>,
    pub defs: Vec<DefInfo>,
    pub locals: Vec<LocalInfo>,
    pub files: Vec<FileProgram>,
    pub components: BTreeMap<DefId, Component>,
    pub fns: BTreeMap<DefId, FnProgram>,
    pub token_sets: BTreeMap<DefId, TokenSet>,
    /// `use tokens …, palette …`.
    pub use_tokens: Option<ChunkId>,
    pub use_palette: Option<ChunkId>,
    /// Custom services (`service ppd from dbus …`), by declaration.
    pub services: BTreeMap<DefId, CustomService>,
    /// (m6-service-gaps) What any scope of the program reads of the
    /// services (every file, component, surface and body, through the
    /// `let`s and `fn`s they read): a field in
    /// `instantiate::HELD_ANYWHERE` read anywhere is held from the top
    /// level (spec.md 8.1).
    pub services_anywhere: Arc<ServiceUses>,
    /// (services-round) Every record member (field or method) the
    /// program names anywhere, as (record name, member): `n.can_reply`
    /// and `n.reply(t)` give `("Notification", "can_reply")` and
    /// `("Notification", "reply")`. What a service offers other programs
    /// may follow it (the notification server's `inline-reply`).
    pub members: BTreeSet<(String, String)>,
    /// (M6) Declared actions' commands (`action dispatch(ws: int)
    /// ["hyprctl", "dispatch", "workspace", ws]`), by declaration.
    pub execs: BTreeMap<DefId, ExecAction>,
    /// (M6) The palette extras the program reads outside templates
    /// (`$palette.mauve` in a prop): the token table holds each as the
    /// token `palette.<name>`.
    pub palette_reads: BTreeSet<String>,
    /// Keyframes by declaration.
    pub keyframes: BTreeMap<DefId, KeyframesProgram>,
    /// The `key` of keyed `state` collections (`state pins: [Pin] key
    /// app`), by declaration.
    pub state_keys: BTreeMap<DefId, Vec<String>>,
    /// The `state`s declared `persist`: what is written to one is stored,
    /// so its tokens are written as the values they have then.
    pub persisted: BTreeSet<DefId>,
    /// `let`s whose value is a chain of `.filter`/`.map`/`.take`/`.sort_by`
    /// on a keyed collection (or on another such `let`): each is one
    /// shared incremental view (`let shown = notifications.popups
    /// .filter(…).take(5)`), which a `for` over it and `shown.len` follow.
    pub let_chains: BTreeMap<DefId, Chain>,
    /// Warnings found while lowering, reported as boot-tick notices.
    /// (Until M4 a read of a time signal was one; time-bound values now
    /// travel to render symbolically, so lowering finds none today.)
    pub warnings: Vec<crate::diagnostic::Diagnostic>,
    /// Each chunk's syntactic read set, by chunk id (lambdas and called
    /// `fn`s included): what the instantiator declares with
    /// `rt.reads_from` ([`reads`]).
    pub reads: Vec<Reads>,
    /// Each chunk's assignment targets, by chunk id: what a handler
    /// running it declares with `rt.writes_to`.
    pub writes: Vec<Vec<WriteTarget>>,
    /// How many read sets [`reads::compute`] took into another: one for each
    /// call in the program, never one per chunk per chunk below it.
    pub read_unions: usize,
    /// (M6) Per conditional id (its alias index), the laid-out facts read
    /// through it, as node watch bits ([`reads::alias_watch`]): the
    /// elements it may name are measured only for those.
    pub alias_watch: BTreeMap<NodeIdx, u8>,
    /// (flex, first-read) Elements whose `pointer`, `width` or `height` is
    /// read (`self.pointer`, `isl.width`), as node watch bits:
    /// render reports them from their mount, so the first read finds
    /// them ([`reads::alias_watch`]).
    pub node_watch: BTreeMap<NodeIdx, u8>,
    /// The checked `shader` files, by path as written (M4): what a
    /// `shader` node's `Prop::Shader` carries. Set from
    /// [`crate::Compiled::shaders`] by `Build::lowered`.
    pub shaders: crate::check::shaders::Shaders,
    /// (report) Every text literal of the program's code, collected from
    /// the chunks' constants on the first [`Program::is_text_literal`]
    /// (a program never asked holds no copy).
    pub text_literals: std::sync::OnceLock<std::collections::HashSet<Box<str>>>,
}

/// A no-code service (design.md: `service ppd from dbus system
/// "net.hadess.PowerProfiles" { profile: text rw = ActiveProfile }`): what
/// a host needs to run it.
#[derive(Clone, Debug, PartialEq)]
pub struct CustomService {
    pub name: String,
    /// Its fields' record.
    pub record: RecordId,
    /// Where it reads from.
    pub source: crate::hir::SourceSpec,
    /// Its fields, in declaration order (the record's order).
    pub fields: Vec<CustomField>,
    /// (M6) Its actions (`from dbus` only), in declaration order.
    pub actions: Vec<CustomAction>,
}

/// (M6) A declared action's command: what a handler's call runs.
#[derive(Clone, Debug, PartialEq)]
pub struct ExecAction {
    pub name: String,
    /// The program first, then its arguments; each parameter is one.
    pub argv: Vec<crate::hir::ArgvPart>,
    /// (path-tilde) The parameters typed `path`, by index: a value
    /// starting with `~/` reaches the program with the home folder in
    /// place of the `~`; a bare `~` stays as written.
    pub paths: Vec<usize>,
    /// (flex) `-> T`: what its output is read as; the call is then an
    /// `Async<T>` the host answers ([`crate::vm::ExecReply`]).
    pub ret: Option<Ty>,
    /// (proc-ok) The exit statuses that are no failure (`ok 0, 2`), for a
    /// run and a `-> T` call alike: `[0]` when none are written. A signal
    /// is never one.
    pub ok: Vec<i32>,
    /// (proc-run) Its block (an action without a result only): the fields
    /// its stdout lines fill. The host serves them exactly as a `from
    /// listen` service named after the action: `backup.percent_done`
    /// reads, and `on backup.line(doc)` hears, the service host's entry
    /// `backup` (docs/architecture.md, the exec interface).
    pub fields: Option<ActionFields>,
}

/// (proc-run) An action's block: its record (in the program's type
/// table, a line's `doc`) and its fields with their key paths, as a
/// [`CustomService`]'s.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionFields {
    pub record: RecordId,
    pub fields: Vec<CustomField>,
}

/// (M6) A `from dbus` service's `action name(params) = Method`.
#[derive(Clone, Debug, PartialEq)]
pub struct CustomAction {
    pub name: String,
    /// The D-Bus method it calls.
    pub method: String,
    /// How many arguments it takes.
    pub arity: usize,
}

/// One field of a [`CustomService`].
#[derive(Clone, Debug, PartialEq)]
pub struct CustomField {
    pub name: String,
    /// The D-Bus property, or the key path in a document, it reads.
    pub key: Vec<String>,
    /// Written by the shell: sets the D-Bus property.
    pub rw: bool,
}

/// What the VM needs to know about a declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct DefInfo {
    pub name: String,
    pub kind: DefKind,
    /// The module (file stem) it is declared in.
    pub module: String,
    pub ty: Ty,
    pub exported: bool,
    /// The component or surface a nested `state`/`let` belongs to.
    pub owner: Option<DefId>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LocalInfo {
    pub name: String,
    pub kind: LocalKind,
    pub ty: Ty,
}

/// One file's top-level runtime items, in source order.
#[derive(Clone, Debug, Default)]
pub struct FileProgram {
    pub file: FileId,
    pub module: String,
    pub items: Vec<Node>,
    /// Services the file's top level reads (handlers, timers, tokens,
    /// `state` initialisers, exported `let`s): acquired for as long as the
    /// config runs. A `let` or `fn` holds nothing itself: what it reads
    /// counts for the scopes that read it ([`ServiceUses`]).
    pub services: Arc<ServiceUses>,
}

/// A component declaration.
#[derive(Clone, Debug)]
pub struct Component {
    pub def: DefId,
    pub name: String,
    /// Parameters with their defaults (evaluated in the component's scope
    /// when the caller passes nothing).
    pub params: Vec<(LocalId, Option<ChunkId>)>,
    pub body: Body,
    /// (M6) The one element its tree is, which a call's `id:` and
    /// handlers are about.
    pub root: Option<NodeIdx>,
    /// `tokens { radius: … }` as `Name.radius` entries.
    pub tokens: Vec<TokenDef>,
}

/// A `fn`.
#[derive(Clone, Debug)]
pub struct FnProgram {
    pub params: Vec<LocalId>,
    pub body: ChunkId,
}

/// (M4) A `keyframes` block: its stops (percentages as written, each
/// with the props it sets, typed by the `node` group) and its settings
/// (`duration`, `delay`, `repeat`, `alternate`, `easing`). `play` sends
/// it, evaluated, as a `PropValue::Keyframes`.
#[derive(Clone, Debug)]
pub struct KeyframesProgram {
    pub name: String,
    pub stops: Vec<(Vec<f64>, Vec<Prop>)>,
    pub settings: Vec<Prop>,
}

/// A `tokens` set, groups flattened.
#[derive(Clone, Debug)]
pub struct TokenSet {
    pub name: String,
    pub extends: Option<DefId>,
    pub entries: Vec<TokenDef>,
}

#[derive(Clone, Debug)]
pub struct TokenDef {
    /// Without the `$`: `space.2`, `Toast.radius`.
    pub path: String,
    pub ty: Ty,
    pub value: ChunkId,
}

/// The items of a component, surface, `for` item or branch, with the
/// elements it owns (whose `hover`, `id:` names and size live in its
/// scope) and the services it reads.
#[derive(Clone, Debug, Default)]
pub struct Body {
    pub nodes: Arc<Vec<Node>>,
    /// Elements in this body (not in nested `for` items or components).
    pub owned: Arc<BTreeSet<NodeIdx>>,
    /// Services read anywhere in this body (acquired on mount).
    pub services: Arc<ServiceUses>,
}

/// What a scope reads of the services, collected by the compiler: a
/// scope holds these while it is mounted and shown. `(service, None)`
/// holds the service (it starts on its first holder); `(service,
/// Some(field))` also reads that field directly, which is what keeps a
/// `#[store(stream)]` field's stream (a Wi-Fi scan, audio levels)
/// running ([`crate::vm::ServiceHost::acquire_field`]). Every field
/// entry comes with its service's entry.
///
/// A scope's uses include those of the `let`s and `fn`s it reads,
/// transitively (a popup showing `let u = cpu.usage` holds `cpu` while
/// it is shown); a `let` or `fn` holds nothing on its own, so a service
/// read only through a `let` that nothing on screen reads stays stopped.
pub type ServiceUses = BTreeSet<(String, Option<String>)>;

/// A tree item.
#[derive(Clone, Debug)]
pub enum Node {
    Element(Element),
    /// A surface at the top of a file (a `bar` is instantiated per
    /// monitor).
    Surface(Surface),
    If {
        cond: ChunkId,
        then: Arc<Vec<Node>>,
        else_: Arc<Vec<Node>>,
        /// Where it is written (reload identity).
        file: FileId,
        span: Span,
    },
    For(For),
    /// A tree `match`: `selector` gives the index of the arm to mount
    /// (`null` for none).
    Match {
        selector: ChunkId,
        arms: Vec<Arc<Vec<Node>>>,
        file: FileId,
        span: Span,
    },
    Slot,
    State(State),
    Let {
        def: DefId,
        value: ChunkId,
    },
    Handler(Handler),
    Timer(Timer),
    /// `when cond { props }` on the enclosing element.
    When {
        cond: ChunkId,
        props: Vec<Prop>,
        /// (M6) Its `id: name`: the conditional id (its alias index) that
        /// names the element while `cond` holds.
        alias: Option<NodeIdx>,
    },
    Pose {
        kind: PoseKind,
        props: Vec<Prop>,
    },
    /// `set { $x: … }`: token overrides for the enclosing subtree.
    Set(Vec<TokenDef>),
    /// `play shake` in the tree (not a handler).
    Play(ChunkId),
}

/// A surface declaration.
#[derive(Clone, Debug)]
pub struct Surface {
    pub def: Option<DefId>,
    /// `Top` in `bar Top`.
    pub name: Option<String>,
    pub kind: NodeKind,
    /// `screen` in a `bar`: one instance per monitor.
    pub screen: Option<LocalId>,
    pub element: Element,
    pub body: Body,
}

/// What an element is.
#[derive(Clone, Debug, PartialEq)]
pub enum ElementKind {
    /// A scene node kind.
    Builtin(NodeKind),
    Component(DefId),
    /// An element the scene does not know (already reported).
    Unknown(String),
    /// (M5) A `file` output: no scene node, a file kept in step with the
    /// theme (`instantiate/outputs.rs`).
    File(Arc<FileOutput>),
}

/// (M5) A `file` element's parts, evaluated in its scope: the path, and
/// its props (the template file or the `text:` hole, the `run:` argv),
/// its own and its `when`s', in source order: of those that apply, the
/// last one of each kind wins.
#[derive(Clone, Debug, PartialEq)]
pub struct FileOutput {
    pub path: Option<ChunkId>,
    pub props: Vec<FileProp>,
}

/// (M5) One prop of a `file`, under its `when`'s condition (`None`: the
/// element's own).
#[derive(Clone, Debug, PartialEq)]
pub struct FileProp {
    pub when: Option<ChunkId>,
    pub part: FilePart,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FilePart {
    /// `template:`: the template file's path.
    Template(ChunkId),
    /// `text:` that reads the theme only, compiled as a template hole.
    Text(Arc<crate::template::Template>),
    /// (live-files) `text:` that reads the scope: an ordinary chunk, its
    /// value written by spec.md 9.8's Values rule (`null`: nothing).
    Value(ChunkId),
    /// `run:`: the argv.
    Run(ChunkId),
}

#[derive(Clone, Debug)]
pub struct Element {
    pub node: NodeIdx,
    pub kind: ElementKind,
    /// The positional argument, as the prop it fills (`text x` → `text`)
    /// or a component's first parameter.
    pub arg: Option<Prop>,
    /// Props (for a component: named arguments).
    pub props: Vec<Prop>,
    pub children: Arc<Vec<Node>>,
    /// The `id:` name, if any.
    pub id: Option<LocalId>,
    /// The `screen`/`index` names the element brings into scope.
    pub scope: Vec<LocalId>,
    pub span: Span,
    pub file: FileId,
    /// For a surface element (`popup`, `panel`, a `bar`): the services its
    /// children read, held only while it is shown. A nested surface's
    /// reads do not count for the body around it. (live-files) For a
    /// `file`: the services its chunks read, which it waits on (its
    /// enclosing scope holds them).
    pub services: Option<Arc<ServiceUses>>,
    /// (M6) For a component call: its handlers, which are its root
    /// element's and run in the caller's scope.
    pub call_handlers: Arc<Vec<Node>>,
}

/// A prop binding.
#[derive(Clone, Debug)]
pub struct Prop {
    pub name: String,
    /// The scene prop; `None` for compiler-only props (`id`) and
    /// component arguments.
    pub prop: Option<SceneProp>,
    /// The type the prop expects (for converting values).
    pub ty: Ty,
    pub value: ChunkId,
    /// `<->`: where widget writes go.
    pub two_way: Option<TwoWay>,
    /// `~ …`.
    pub transition: Option<ChunkId>,
    pub sub: Vec<Prop>,
}

/// The target of a two-way binding.
#[derive(Clone, Debug)]
pub struct TwoWay {
    pub place: Place,
    /// One chunk per `Index` segment of the place, after the item's for
    /// a [`PlaceRoot::Item`] place.
    pub indices: Vec<ChunkId>,
    /// The type of the target (for converting written values).
    pub ty: Ty,
}

#[derive(Clone, Debug)]
pub struct For {
    pub binding: LocalId,
    pub iter: ChunkId,
    /// `xs.filter(…).take(5)` on a keyed collection: the steps, so the
    /// loop follows core's incremental views instead of comparing whole
    /// lists (design.md: they "update incrementally and keep keys").
    pub chain: Option<Chain>,
    pub key: ForKey,
    pub body: Body,
    pub file: FileId,
    pub span: Span,
}

/// A chain of list steps on a keyed collection.
#[derive(Clone, Debug)]
pub struct Chain {
    pub root: ChainRoot,
    /// Each step with its argument's chunk (a lambda, or `take`'s count),
    /// in source order.
    pub steps: Vec<(ChainOp, ChunkId)>,
}

/// Where a [`Chain`] starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChainRoot {
    /// A keyed `state`.
    Def(DefId),
    /// A service's keyed field: service and field.
    Service(String, String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChainOp {
    Filter,
    Map,
    Take,
    SortBy,
    /// `.fuzzy(query, by)`: the step's chunk is `by`.
    Fuzzy {
        query: ChunkId,
        /// The `Match<T>` it makes.
        record: RecordId,
    },
}

/// The `Match<T>` the list method `.fuzzy` makes, called on `receiver` and
/// giving `result`; none for a method of that name on anything but a list
/// (a service's or record's own).
pub(crate) fn fuzzy_record(receiver: &Ty, name: &str, result: &Ty) -> Option<RecordId> {
    if name != "fuzzy" {
        return None;
    }
    receiver.non_null().list_elem()?;
    match result.non_null().list_elem()?.0 {
        Ty::Record(r) => Some(*r),
        _ => None,
    }
}

/// How a `for` item is identified.
#[derive(Clone, Debug)]
pub enum ForKey {
    /// `key e`, evaluated with the binding in scope.
    Expr(ChunkId),
    /// The item record's own key field path.
    Path(Vec<String>),
    /// The value itself.
    Value,
}

#[derive(Clone, Debug)]
pub struct State {
    pub def: DefId,
    pub init: StateInit,
    pub persist: bool,
    /// `@reset`: a reload starts it from its default instead of keeping
    /// its value (a persisted one forgets what it stored).
    pub reset: bool,
}

#[derive(Clone, Debug)]
pub enum StateInit {
    Value(ChunkId),
    /// A settings file: its record and each field's default.
    Settings {
        path: String,
        record: RecordId,
        fields: Vec<Option<ChunkId>>,
    },
}

#[derive(Clone, Debug)]
pub struct Handler {
    pub event: Event,
    /// (keyboard) `on key "ctrl+n", "down"`: the patterns it claims.
    pub keys: Vec<strand_scene::KeyPattern>,
    /// (keyboard) The condition of the `when` it is written in.
    pub when: Option<ChunkId>,
    pub params: Vec<LocalId>,
    pub body: ChunkId,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum Event {
    /// `on click` and friends, on the enclosing element.
    Element(String),
    /// `on notifications.received(n)`.
    Service { service: String, event: String },
    /// `on change a, b [after T]`: each target's value chunk and, for a
    /// field of a keyed item (`audio.sink.volume`), the chunk giving the
    /// item whose identity re-baselines the handler.
    Change {
        targets: Vec<(ChunkId, Option<ChunkId>)>,
        debounce: Option<ChunkId>,
        /// (flex) Every target is a node's input state (`self.pointer`,
        /// `grip.pressed`, `hover`): it runs as an input handler, whose
        /// writes the 30 writes/s guard does not count (spec.md 8.7).
        input: bool,
    },
}

#[derive(Clone, Debug)]
pub struct Timer {
    pub kind: TimerKind,
    pub duration: ChunkId,
    pub while_: Option<ChunkId>,
    pub body: ChunkId,
    pub file: FileId,
    pub span: Span,
}

impl Program {
    /// (report) Whether `text` is written out in the config's files: a
    /// text constant of any chunk (a literal, a `match` arm's pattern, a
    /// default). A glitch report keeps a text of the config's own state
    /// only when it is one (docs/architecture.md, "Glitch reports",
    /// Redaction).
    pub fn is_text_literal(&self, text: &str) -> bool {
        self.text_literals
            .get_or_init(|| {
                self.chunks
                    .iter()
                    .flat_map(|c| &c.consts)
                    .filter_map(|k| match k {
                        Const::Text(t) => Some(Box::from(t.as_str())),
                        _ => None,
                    })
                    .collect()
            })
            .contains(text)
    }

    /// (M6) Whether the config declares a `service` named `name`, which
    /// shadows a builtin one of that name (spec.md 4.2).
    pub fn declares_service(&self, name: &str) -> bool {
        self.services.values().any(|s| s.name == name)
    }

    pub fn chunk(&self, id: ChunkId) -> &Chunk {
        &self.chunks[id as usize]
    }

    pub fn def(&self, id: DefId) -> &DefInfo {
        &self.defs[id.0 as usize]
    }

    /// The name a component or surface is shown and kept by: (M6)
    /// `tray.Row` for a component another file has a `Row` of too
    /// (spec.md 4.2), else its name.
    pub fn owner_name(&self, id: DefId) -> String {
        match self.components.get(&id) {
            Some(c) => c.name.clone(),
            None => self.def(id).name.clone(),
        }
    }

    /// (M6) What a reload matches a component or surface by: a
    /// component by its file and name (`tray.Row`), shared or not, so a
    /// name becoming shared (or unique again) keeps its state; a surface
    /// by its name, which is the config's alone.
    pub fn owner_key(&self, id: DefId) -> String {
        let d = self.def(id);
        match d.kind {
            DefKind::Component => format!("{}.{}", d.module, d.name),
            _ => d.name.clone(),
        }
    }

    /// The read set of `chunk` (empty for an unknown chunk).
    pub fn reads(&self, chunk: ChunkId) -> &Reads {
        static EMPTY: std::sync::LazyLock<Reads> = std::sync::LazyLock::new(Reads::default);
        self.reads.get(chunk as usize).unwrap_or(&EMPTY)
    }

    /// The write targets of `chunk`.
    pub fn writes(&self, chunk: ChunkId) -> &[WriteTarget] {
        self.writes.get(chunk as usize).map_or(&[], Vec::as_slice)
    }

    pub fn local(&self, id: LocalId) -> &LocalInfo {
        &self.locals[id.0 as usize]
    }

    /// `file.name` paths of exported values (the CLI's names).
    pub fn exports(&self) -> impl Iterator<Item = (String, DefId)> + '_ {
        self.defs
            .iter()
            .enumerate()
            .filter(|(_, d)| d.exported)
            .map(|(i, d)| (format!("{}.{}", d.module, d.name), DefId(i as u32)))
    }
}

/// Lowers a checked program against the schema it was checked with.
pub fn lower(program: &hir::Program, schema: &Schema) -> Program {
    let mut l = Lowerer {
        hir: program,
        schema,
        out: Program {
            types: program.types.clone(),
            tokens: program.tokens.clone(),
            ..Program::default()
        },
        file: FileId(0),
        owned: Vec::new(),
        id_body: Vec::new(),
        services: Vec::new(),
        frame_chunks: Vec::new(),
        pending: Vec::new(),
        let_values: BTreeMap::new(),
        elem: None,
        let_exprs: BTreeMap::new(),
        frame: 0,
        whole_async_call: false,
    };
    for d in &program.defs {
        let module = program
            .files
            .iter()
            .find(|f| f.file == d.file)
            .map(|f| f.name.clone())
            .unwrap_or_default();
        l.out.defs.push(DefInfo {
            name: d.name.clone(),
            kind: d.kind.clone(),
            module,
            ty: d.ty.clone(),
            exported: d.exported,
            owner: d.owner,
        });
    }
    for loc in &program.locals {
        l.out.locals.push(LocalInfo {
            name: loc.name.clone(),
            kind: loc.kind,
            ty: loc.ty.clone(),
        });
    }
    for f in &program.files {
        for item in &f.items {
            collect_keys(item, &mut l.out.state_keys, &mut l.let_exprs);
        }
    }
    for f in &program.files {
        l.file = f.file;
        let mut fp = FileProgram {
            file: f.file,
            module: f.name.clone(),
            items: Vec::new(),
            services: Arc::default(),
        };
        l.begin_body();
        for item in &f.items {
            l.item(item, &mut fp.items);
        }
        for el in &f.outputs {
            let e = l.element(el);
            fp.items.push(Node::Element(e));
        }
        fp.services = l.end_body(Vec::new(), false).services;
        l.out.files.push(fp);
    }
    reads::compute(&mut l.out);
    reads::alias_watch(&mut l.out);
    l.resolve_services();
    l.out.services_anywhere = Arc::new(services_anywhere(&l.out));
    l.out.members = program
        .refs
        .iter()
        .filter_map(|r| match &r.target {
            hir::Target::Field(rec, name) => {
                Some((program.types.record(*rec).name.clone(), name.clone()))
            }
            _ => None,
        })
        .collect();
    l.out
}

impl Program {
    /// (services-round) The program names `record`'s `member` somewhere
    /// ([`Program::members`]).
    pub fn names_member(&self, record: &str, member: &str) -> bool {
        self.members
            .contains(&(record.to_string(), member.to_string()))
    }
}

/// What every scope of `prog` reads of the services, together.
fn services_anywhere(prog: &Program) -> ServiceUses {
    let mut all = ServiceUses::new();
    for f in &prog.files {
        all.extend(f.services.iter().cloned());
        nodes_uses(&f.items, &mut all);
    }
    for c in prog.components.values() {
        body_uses(&c.body, &mut all);
    }
    all
}

fn body_uses(b: &Body, all: &mut ServiceUses) {
    all.extend(b.services.iter().cloned());
    nodes_uses(&b.nodes, all);
}

/// Adds the uses of every scope in `nodes` (as [`patch_nodes`] visits
/// them) to `all`.
fn nodes_uses(nodes: &[Node], all: &mut ServiceUses) {
    fn element(e: &Element, all: &mut ServiceUses) {
        if let Some(s) = &e.services {
            all.extend(s.iter().cloned());
        }
        nodes_uses(&e.children, all);
    }
    for n in nodes {
        match n {
            Node::Element(e) => element(e, all),
            Node::Surface(s) => {
                element(&s.element, all);
                body_uses(&s.body, all);
            }
            Node::If { then, else_, .. } => {
                nodes_uses(then, all);
                nodes_uses(else_, all);
            }
            Node::For(f) => body_uses(&f.body, all),
            Node::Match { arms, .. } => {
                for a in arms {
                    nodes_uses(a, all);
                }
            }
            _ => {}
        }
    }
}

pub(crate) struct Lowerer<'a> {
    pub(crate) hir: &'a hir::Program,
    pub(crate) schema: &'a Schema,
    pub(crate) out: Program,
    pub(crate) file: FileId,
    /// Elements of the bodies being lowered, innermost last.
    owned: Vec<BTreeSet<NodeIdx>>,
    /// (M6) The index in `owned` of the component or surface body being
    /// lowered: its conditional ids belong to it (read anywhere in it).
    id_body: Vec<usize>,
    /// Services read by the bodies being lowered, innermost last.
    pub(crate) services: Vec<ServiceUses>,
    /// The chunks lowered in each frame of `services`: their reads (the
    /// `let`s and `fn`s they read included, transitively) also count for
    /// the frame, once every chunk is lowered ([`Lowerer::resolve_services`]).
    frame_chunks: Vec<Vec<ChunkId>>,
    /// Every frame made into a scope's uses, with its chunks. Weak, so
    /// each address stays unique until the frames are resolved.
    pending: Vec<(Weak<ServiceUses>, Vec<ChunkId>)>,
    /// Each `let`'s value chunk.
    let_values: BTreeMap<DefId, ChunkId>,
    /// The schema of the element whose children are being lowered, for
    /// its `when` and pose props.
    elem: Option<&'a crate::schema::ElementSchema>,
    /// Every `let`'s value, for chains through `let`s.
    let_exprs: BTreeMap<DefId, &'a hir::Expr>,
    /// Inside a handler, timer, `fn` or lambda body (its locals live in
    /// the VM's frame, not in a scope): an async service call there is
    /// fetched in place ([`Op::FetchMethod`]) instead of a scope's load
    /// ([`Op::AsyncSite`]).
    pub(crate) frame: u32,
    /// Lowering an [`Op::AsyncSite`]'s own chunk: the call itself is
    /// lowered as a plain call there.
    pub(crate) whole_async_call: bool,
}

impl Lowerer<'_> {
    fn item(&mut self, item: &hir::Item, out: &mut Vec<Node>) {
        match item {
            hir::Item::Component(c) => {
                // Defaults, tokens and body read services for the
                // component, which acquires them when mounted.
                self.begin_body();
                self.id_body.push(self.owned.len() - 1);
                let mut params: Vec<(LocalId, Option<ChunkId>)> = c
                    .params
                    .iter()
                    .map(|p| (p.local, p.default.as_ref().map(|d| self.expr_chunk(d))))
                    .collect();
                // (M6) Its `screen`, which its callers pass.
                params.extend(c.screen.map(|l| (l, None)));
                // Paths already carry the component's name (`Toast.radius`).
                let tokens = c.tokens.iter().map(|t| self.token_def(t)).collect();
                let nodes = self.nodes(&c.body);
                let root = single_root(&nodes);
                self.id_body.pop();
                let body = self.end_body(nodes, false);
                self.out.components.insert(
                    c.def,
                    Component {
                        def: c.def,
                        // (M6) `tray.Row` when another file has a `Row`:
                        // reload identity and the inspector tell them apart.
                        name: self.hir.qualified_name(c.def),
                        params,
                        body,
                        root,
                        tokens,
                    },
                );
            }
            hir::Item::Surface(s) => {
                self.begin_body();
                self.id_body.push(self.owned.len() - 1);
                let element = self.element(&s.element);
                self.id_body.pop();
                // Its `open` binding is read while it is closed too (it
                // is what opens it): its reads count for the file's top
                // level, not only for the surface while shown (design.md's
                // toasts panel opens on `notifications.popups`).
                if let Some(open) = element.props.iter().find(|p| p.name == "open")
                    && let Some(n) = self.frame_chunks.len().checked_sub(2)
                {
                    self.frame_chunks[n].push(open.value);
                }
                // A top-level surface holds what its props and children
                // read while it is shown.
                if let (Some(own), Some(top)) = (&element.services, self.services.last_mut()) {
                    top.extend(own.iter().cloned());
                }
                let body = self.end_body(Vec::new(), false);
                let kind = match &element.kind {
                    ElementKind::Builtin(k) => *k,
                    _ => NodeKind::Panel,
                };
                // (flex) A bar's, a lock's, and a panel's or OSD's on
                // more than the focused monitor: the checker bound it.
                let screen = (kind != NodeKind::Popup)
                    .then(|| self.scope_local(s.element.span, "screen"))
                    .flatten();
                out.push(Node::Surface(Surface {
                    def: s.def,
                    name: s.def.map(|d| self.hir.def(d).name.clone()),
                    kind,
                    screen,
                    element,
                    body,
                }));
            }
            hir::Item::State(s) => out.push(Node::State(self.state(s))),
            hir::Item::Let(l) => out.push(self.let_node(l)),
            hir::Item::Fn(f) => {
                // A `fn` holds nothing: its callers read what it reads.
                self.push_frame();
                let body = self.fn_chunk(&f.body);
                self.discard_frame();
                self.out.fns.insert(
                    f.def,
                    FnProgram {
                        params: f.params.clone(),
                        body,
                    },
                );
            }
            hir::Item::Tokens(t) => {
                let entries = t.entries.iter().map(|e| self.token_def(e)).collect();
                self.out.token_sets.insert(
                    t.def,
                    TokenSet {
                        name: self.hir.def(t.def).name.clone(),
                        extends: t.extends,
                        entries,
                    },
                );
            }
            hir::Item::Use(u) => {
                if let Some(t) = &u.tokens {
                    self.out.use_tokens = Some(self.expr_chunk(t));
                }
                if let Some(p) = &u.palette {
                    self.out.use_palette = Some(self.expr_chunk(p));
                }
            }
            hir::Item::Service(s) => {
                if let (DefKind::Service(record), Some(source)) =
                    (&self.hir.def(s.def).kind, s.spec.clone())
                {
                    self.out.services.insert(
                        s.def,
                        CustomService {
                            name: self.hir.def(s.def).name.clone(),
                            record: *record,
                            source,
                            fields: s
                                .fields
                                .iter()
                                .map(|f| CustomField {
                                    name: f.name.clone(),
                                    key: f.key.clone(),
                                    rw: f.rw,
                                })
                                .collect(),
                            actions: s
                                .actions
                                .iter()
                                .map(|a| CustomAction {
                                    name: a.name.clone(),
                                    method: a.method.clone(),
                                    arity: a.params.len(),
                                })
                                .collect(),
                        },
                    );
                }
            }
            hir::Item::Keyframes(k) => {
                let node = self.schema.groups.get("node");
                let stops = k
                    .stops
                    .iter()
                    .map(|s| (s.at.clone(), self.props(&s.props, node)))
                    .collect();
                let settings = self.props(&k.props, None);
                self.out.keyframes.insert(
                    k.def,
                    KeyframesProgram {
                        name: self.hir.def(k.def).name.clone(),
                        stops,
                        settings,
                    },
                );
            }
            hir::Item::Handler(h) => out.push(Node::Handler(self.handler(h))),
            hir::Item::Timer(t) => out.push(Node::Timer(self.timer(t))),
            hir::Item::Action(a) => {
                self.out.execs.insert(
                    a.def,
                    ExecAction {
                        name: self.hir.def(a.def).name.clone(),
                        argv: a.argv.clone(),
                        // (proc-list) A `[path]`'s items too, each.
                        paths: match &self.hir.def(a.def).ty {
                            Ty::Fn(sig) => sig
                                .params
                                .iter()
                                .enumerate()
                                .filter(|(_, p)| match &p.ty {
                                    Ty::List(t, _) => **t == Ty::PATH,
                                    t => *t == Ty::PATH,
                                })
                                .map(|(i, _)| i)
                                .collect(),
                            _ => Vec::new(),
                        },
                        ok: a.ok.clone(),
                        fields: a.fields.as_ref().map(|b| ActionFields {
                            record: b.record,
                            fields: b
                                .fields
                                .iter()
                                .map(|f| CustomField {
                                    name: f.name.clone(),
                                    key: f.key.clone(),
                                    rw: f.rw,
                                })
                                .collect(),
                        }),
                        ret: match &self.hir.def(a.def).ty {
                            Ty::Fn(sig) => match &sig.ret {
                                Ty::Async(t) => Some((**t).clone()),
                                _ => None,
                            },
                            _ => None,
                        },
                    },
                );
            }
            hir::Item::Enum(_) | hir::Item::Type(_) | hir::Item::Permit(_) => {}
        }
    }

    fn begin_body(&mut self) {
        self.owned.push(BTreeSet::new());
        self.push_frame();
    }

    /// Opens a frame collecting the services the chunks lowered in it
    /// read.
    fn push_frame(&mut self) {
        self.services.push(BTreeSet::new());
        self.frame_chunks.push(Vec::new());
    }

    /// Closes a frame into a scope's uses. `merge`: they also count for
    /// the frame around it.
    fn pop_frame(&mut self, merge: bool) -> Arc<ServiceUses> {
        let services = self.services.pop().unwrap_or_default();
        let chunks = self.frame_chunks.pop().unwrap_or_default();
        if merge {
            if let Some(outer) = self.services.last_mut() {
                outer.extend(services.iter().cloned());
            }
            if let Some(outer) = self.frame_chunks.last_mut() {
                outer.extend(chunks.iter().copied());
            }
        }
        let services = Arc::new(services);
        self.pending.push((Arc::downgrade(&services), chunks));
        services
    }

    /// Closes a frame whose reads count for no scope of its own (a `let`
    /// or `fn`: its readers hold what it reads).
    fn discard_frame(&mut self) {
        self.services.pop();
        self.frame_chunks.pop();
    }

    /// Ends a body. `merge`: its services also count for the body around
    /// it (a `for` item's are its component's); a component's or
    /// surface's do not count for the file declaring it.
    fn end_body(&mut self, nodes: Vec<Node>, merge: bool) -> Body {
        let owned = self.owned.pop().unwrap_or_default();
        let services = self.pop_frame(merge);
        Body {
            nodes: Arc::new(nodes),
            owned: Arc::new(owned),
            services,
        }
    }

    fn body(&mut self, nodes: &[hir::Node]) -> Body {
        self.begin_body();
        let lowered = self.nodes(nodes);
        self.end_body(lowered, true)
    }

    /// The element-scope local `name` bound at the element spanning `span`.
    fn scope_local(&self, span: Span, name: &str) -> Option<LocalId> {
        self.hir
            .locals
            .iter()
            .position(|l| {
                l.kind == LocalKind::ElementScope
                    && l.file == self.file
                    && l.name == name
                    && span.start <= l.span.start
                    && l.span.end <= span.end
            })
            .map(|i| LocalId(i as u32))
    }

    fn nodes(&mut self, nodes: &[hir::Node]) -> Vec<Node> {
        let mut out = Vec::new();
        for n in nodes {
            if let Some(n) = self.node(n) {
                out.push(n);
            }
        }
        out
    }

    fn node(&mut self, n: &hir::Node) -> Option<Node> {
        Some(match n {
            hir::Node::Element(e) => Node::Element(self.element(e)),
            hir::Node::When(w) => Node::When {
                cond: self.expr_chunk(&w.cond),
                props: self.props(&w.props, self.elem),
                alias: self.when_alias(w),
            },
            hir::Node::If(i) => Node::If {
                cond: self.expr_chunk(&i.cond),
                then: Arc::new(self.nodes(&i.then)),
                else_: Arc::new(self.nodes(&i.else_)),
                file: self.file,
                span: i.span,
            },
            hir::Node::For(f) => {
                let iter = self.expr_chunk(&f.iter);
                let chain = self.chain(&f.iter);
                let key = match &f.key {
                    Some(k) => ForKey::Expr(self.expr_chunk(k)),
                    None => match self.root_key(&f.iter) {
                        Some(path) => ForKey::Path(path),
                        None => match f.iter.ty.list_elem().map(|(t, _)| t.non_null().clone()) {
                            Some(Ty::Record(r)) => match &self.hir.types.record(r).key {
                                Some(path) => ForKey::Path(path.clone()),
                                None => ForKey::Value,
                            },
                            _ => ForKey::Value,
                        },
                    },
                };
                Node::For(For {
                    binding: f.binding,
                    iter,
                    chain,
                    key,
                    body: self.body(&f.body),
                    file: self.file,
                    span: f.span,
                })
            }
            hir::Node::Match(m) => {
                let pats: Vec<&hir::Pattern> = m.arms.iter().map(|(p, _)| p).collect();
                let selector = self.match_selector(&m.scrutinee, &pats);
                let arms = m
                    .arms
                    .iter()
                    .map(|(_, body)| Arc::new(self.nodes(body)))
                    .collect();
                Node::Match {
                    selector,
                    arms,
                    file: self.file,
                    span: m.span,
                }
            }
            hir::Node::Handler(h) => Node::Handler(self.handler(h)),
            hir::Node::Timer(t) => Node::Timer(self.timer(t)),
            hir::Node::Pose(p) => Node::Pose {
                kind: p.kind,
                props: self.props(&p.props, self.elem),
            },
            hir::Node::Slot(_) => Node::Slot,
            hir::Node::Set(defs, _) => Node::Set(defs.iter().map(|d| self.token_def(d)).collect()),
            // (M4) `#needle { … }` inside an `svg`: an `svg_part` child.
            hir::Node::Selector(sel) => Node::Element(self.svg_part(sel)),
            hir::Node::Play(e) => Node::Play(self.expr_chunk(e)),
            hir::Node::State(s) => Node::State(self.state(s)),
            hir::Node::Let(l) => self.let_node(l),
        })
    }

    /// A `let`; one whose value is a keyed chain is also noted as a view.
    fn let_node(&mut self, l: &hir::LetDecl) -> Node {
        // A `let` holds nothing: the scopes reading it hold what it reads
        // ([`Lowerer::resolve_services`]). An exported one is also read
        // from outside (`strand get`), so the scope declaring it holds it.
        self.push_frame();
        let value = self.expr_chunk(&l.value);
        let chain = self.chain(&l.value);
        self.discard_frame();
        if let Some(chain) = chain {
            self.out.let_chains.insert(l.def, chain);
        }
        self.let_values.insert(l.def, value);
        if self.hir.def(l.def).exported
            && let Some(top) = self.frame_chunks.last_mut()
        {
            top.push(value);
        }
        Node::Let { def: l.def, value }
    }

    /// `d` is a `let` whose value is a keyed chain ([`Program::let_chains`]).
    pub(crate) fn is_view(&self, d: DefId) -> bool {
        self.view_depth(d, 0)
    }

    fn view_depth(&self, d: DefId, depth: usize) -> bool {
        if depth > 64 || self.hir.def(d).kind != DefKind::Let {
            return false;
        }
        let Some(e) = self.let_exprs.get(&d) else {
            return false;
        };
        matches!(self.chain_shape(e, depth + 1), Some((_, n, via_let)) if n > 0 || via_let)
    }

    /// The root expression of `e`'s chain, its number of steps and whether
    /// the root is a view `let`, if `e` is a keyed chain.
    fn chain_shape<'e>(
        &self,
        e: &'e hir::Expr,
        depth: usize,
    ) -> Option<(&'e hir::Expr, usize, bool)> {
        let mut n = 0;
        let mut cur = e;
        while let hir::ExprKind::Call {
            callee: hir::Callee::Method { receiver, name, .. },
            args,
        } = &cur.kind
        {
            let shaped = match name.as_str() {
                "filter" | "map" | "take" | "sort_by" => args.len() == 1,
                "fuzzy" => args.len() == 2,
                _ => false,
            };
            if !shaped {
                return None;
            }
            n += 1;
            cur = receiver;
        }
        if !matches!(cur.ty, Ty::List(_, true)) {
            return None;
        }
        match &cur.kind {
            hir::ExprKind::Def(d) => match self.hir.def(*d).kind {
                DefKind::State => (n > 0).then_some((cur, n, false)),
                DefKind::Let if self.view_depth(*d, depth) => Some((cur, n, true)),
                _ => None,
            },
            hir::ExprKind::Field {
                base,
                optional: false,
                ..
            } if matches!(base.kind, hir::ExprKind::Service(_)) => {
                (n > 0).then_some((cur, n, false))
            }
            _ => None,
        }
    }

    /// (M6) A `when`'s `id: name` (a conditional id): its alias index,
    /// owned by the component or surface body around it.
    fn when_alias(&mut self, w: &hir::When) -> Option<NodeIdx> {
        let p = w.props.iter().find(|p| p.name == "id")?;
        let hir::ExprKind::Local(l) = p.value.kind else {
            return None;
        };
        let hir::LocalKind::NodeAlias(n) = self.hir.local(l).kind else {
            return None;
        };
        let at = self.id_body.last().copied().unwrap_or(0);
        if let Some(set) = self.owned.get_mut(at) {
            set.insert(n);
        }
        Some(n)
    }

    fn element(&mut self, e: &hir::Element) -> Element {
        if let Some(top) = self.owned.last_mut() {
            top.insert(e.node);
        }
        if matches!(&e.kind, hir::ElementKind::Builtin(k) if k == "file") {
            return self.file_output(e);
        }
        let (kind, schema) = match &e.kind {
            hir::ElementKind::Builtin(name) => match NodeKind::from_name(name) {
                Some(k) => (ElementKind::Builtin(k), self.schema.element(name)),
                None => (ElementKind::Unknown(name.clone()), None),
            },
            hir::ElementKind::Component(d) => (ElementKind::Component(*d), None),
            hir::ElementKind::Unknown(n) => (ElementKind::Unknown(n.clone()), None),
        };
        let arg = e.arg.as_ref().map(|a| {
            let (name, prop) = match &kind {
                // The schema names the prop a positional fills.
                ElementKind::Builtin(_) => {
                    let name = schema.and_then(|s| s.arg_prop.clone()).unwrap_or_default();
                    let prop = SceneProp::from_name(&name);
                    (name, prop)
                }
                ElementKind::Component(d) => (self.first_param(*d), None),
                ElementKind::Unknown(_) | ElementKind::File(_) => (String::new(), None),
            };
            let ty = schema.and_then(|s| s.arg.clone()).unwrap_or(a.ty.clone());
            Prop {
                name,
                prop,
                ty,
                value: self.expr_chunk(a),
                two_way: None,
                transition: None,
                sub: Vec::new(),
            }
        });
        let mut props = self.props(&e.props, schema);
        // (M6) A call passes the `screen` in scope to a component that
        // reads it (spec.md 5.2).
        if let (ElementKind::Component(_), Some(&l)) = (&kind, self.hir.call_screens.get(&e.node)) {
            let local = self.hir.local(l);
            let value = hir::Expr {
                kind: hir::ExprKind::Local(l),
                ty: local.ty.clone(),
                span: e.span,
            };
            props.push(Prop {
                name: local.name.clone(),
                prop: None,
                ty: value.ty.clone(),
                value: self.expr_chunk(&value),
                two_way: None,
                transition: None,
                sub: Vec::new(),
            });
        }
        let scope = match schema {
            Some(s) => s
                .scope
                .iter()
                .filter_map(|(n, _)| self.scope_local(e.span, n))
                .collect(),
            None => Vec::new(),
        };
        let surface = matches!(kind, ElementKind::Builtin(k) if k.is_surface());
        if surface {
            self.push_frame();
        }
        let outer = std::mem::replace(&mut self.elem, schema);
        let mut children = self.nodes(&e.children);
        self.elem = outer;
        // (m6-owner-fixes, G-b) `open:` on a `trigger: hover` popup holds
        // it open (spec.md 6.3): the router's, as `hold`, while the
        // popup's `open` stays the router's to write.
        if matches!(kind, ElementKind::Builtin(NodeKind::Popup)) && self.hover_trigger(&e.props) {
            let hold = |p: &mut Prop| {
                if p.prop == Some(SceneProp::Open) {
                    p.prop = Some(SceneProp::Hold);
                }
            };
            props.iter_mut().for_each(hold);
            for c in children.iter_mut() {
                if let Node::When { props, .. } = c {
                    props.iter_mut().for_each(hold);
                }
            }
        }
        // (M6) A call's handlers are its root element's, not children
        // for its `slot`.
        let call_handlers = if matches!(kind, ElementKind::Component(_))
            && children.iter().any(|n| matches!(n, Node::Handler(_)))
        {
            let (h, rest) = children
                .into_iter()
                .partition(|n| matches!(n, Node::Handler(_)));
            children = rest;
            Arc::new(h)
        } else {
            Arc::default()
        };
        let children = Arc::new(children);
        let services = surface.then(|| self.pop_frame(false));
        Element {
            node: e.node,
            kind,
            arg,
            props,
            children,
            id: e.id,
            scope,
            span: e.span,
            file: self.file,
            services,
            call_handlers,
        }
    }

    /// (M5) A `file` element: its parts as chunks, its `text:` as the
    /// checker compiled it, its `when`s' props under their conditions,
    /// all in source order.
    fn file_output(&mut self, e: &hir::Element) -> Element {
        // (live-files) Its own frame: the services its chunks read (text,
        // path, `run:`, `when`s) are the ones it waits on; merged into the
        // enclosing frame, which holds them.
        self.push_frame();
        let mut props: Vec<(u32, FileProp)> = Vec::new();
        let part = |l: &mut Self, p: &hir::Prop| match p.name.as_str() {
            "template" => Some(FilePart::Template(l.expr_chunk(&p.value))),
            "run" => Some(FilePart::Run(l.expr_chunk(&p.value))),
            "text" => Some(
                match l
                    .hir
                    .file_texts
                    .iter()
                    .find(|(k, _)| *k == (l.file, p.value.span))
                {
                    Some((_, t)) => FilePart::Text(t.clone()),
                    None => FilePart::Value(l.expr_chunk(&p.value)),
                },
            ),
            _ => None,
        };
        for p in &e.props {
            if let Some(part) = part(self, p) {
                props.push((p.span.start, FileProp { when: None, part }));
            }
        }
        for c in &e.children {
            let hir::Node::When(w) = c else { continue };
            let cond = self.expr_chunk(&w.cond);
            for p in &w.props {
                if let Some(part) = part(self, p) {
                    props.push((
                        p.span.start,
                        FileProp {
                            when: Some(cond),
                            part,
                        },
                    ));
                }
            }
        }
        props.sort_by_key(|(at, _)| *at);
        let out = FileOutput {
            path: e.arg.as_ref().map(|a| self.expr_chunk(a)),
            props: props.into_iter().map(|(_, p)| p).collect(),
        };
        let services = self.pop_frame(true);
        Element {
            node: e.node,
            kind: ElementKind::File(Arc::new(out)),
            arg: None,
            props: Vec::new(),
            children: Arc::new(Vec::new()),
            id: None,
            scope: Vec::new(),
            span: e.span,
            file: self.file,
            // What it waits on (spec.md 9.7, "Pending").
            services: Some(services),
            call_handlers: Arc::default(),
        }
    }

    /// (M4) An `svg`'s `#id { … }` block: a `svg_part` child carrying
    /// the id it selects as `name` and its props (checked against the
    /// `svg`'s), which render applies to that layer.
    fn svg_part(&mut self, sel: &hir::Selector) -> Element {
        if let Some(top) = self.owned.last_mut() {
            top.insert(sel.node);
        }
        let name = hir::Expr {
            kind: hir::ExprKind::Text(sel.name.clone()),
            ty: Ty::TEXT,
            span: sel.span,
        };
        let arg = Prop {
            name: "name".into(),
            prop: Some(SceneProp::Name),
            ty: Ty::TEXT,
            value: self.expr_chunk(&name),
            two_way: None,
            transition: None,
            sub: Vec::new(),
        };
        let props = self.props(&sel.props, self.elem);
        Element {
            node: sel.node,
            kind: ElementKind::Builtin(NodeKind::SvgPart),
            arg: Some(arg),
            props,
            children: Arc::new(Vec::new()),
            id: None,
            scope: Vec::new(),
            span: sel.span,
            file: self.file,
            services: None,
            call_handlers: Arc::default(),
        }
    }

    /// `root.filter(…).map(…).take(n).sort_by(…)` (one step at least) on
    /// a keyed `state` or a service's keyed field, or any such chain (none
    /// at all included) on a view `let` ([`Program::let_chains`]).
    fn chain(&mut self, e: &hir::Expr) -> Option<Chain> {
        self.chain_shape(e, 0)?;
        let mut steps = Vec::new();
        let mut cur = e;
        while let hir::ExprKind::Call {
            callee: hir::Callee::Method { receiver, name, .. },
            args,
        } = &cur.kind
        {
            let op = match name.as_str() {
                "filter" => Some(ChainOp::Filter),
                "map" => Some(ChainOp::Map),
                "take" => Some(ChainOp::Take),
                "fuzzy" => None,
                _ => Some(ChainOp::SortBy),
            };
            steps.push((op, args, fuzzy_record(&receiver.ty, name, &cur.ty)));
            cur = receiver;
        }
        let root = match &cur.kind {
            hir::ExprKind::Def(d) => ChainRoot::Def(*d),
            hir::ExprKind::Field { base, name, .. } => match &base.kind {
                hir::ExprKind::Service(s) => ChainRoot::Service(s.clone(), name.clone()),
                _ => return None,
            },
            _ => return None,
        };
        steps.reverse();
        let mut lowered = Vec::with_capacity(steps.len());
        for (op, args, record) in steps {
            lowered.push(match op {
                Some(op) => (op, self.expr_chunk(&args[0].value)),
                None => {
                    // By parameter: `xs.fuzzy(by: f, query: q)` may swap them.
                    let at = |i: usize| {
                        args.iter()
                            .enumerate()
                            .find(|(n, a)| a.param.unwrap_or(*n) == i)
                            .map_or(&args[i], |(_, a)| a)
                    };
                    let query = self.expr_chunk(&at(0).value);
                    let by = self.expr_chunk(&at(1).value);
                    let record = record?;
                    (ChainOp::Fuzzy { query, record }, by)
                }
            });
        }
        Some(Chain {
            root,
            steps: lowered,
        })
    }

    fn first_param(&self, d: DefId) -> String {
        // Components are lowered in file order, a call may come first: read
        // the HIR's parameter.
        for f in &self.hir.files {
            for item in &f.items {
                if let hir::Item::Component(c) = item
                    && c.def == d
                {
                    return c
                        .params
                        .first()
                        .map(|p| self.hir.local(p.local).name.clone())
                        .unwrap_or_default();
                }
            }
        }
        String::new()
    }

    fn props(
        &mut self,
        props: &[hir::Prop],
        schema: Option<&crate::schema::ElementSchema>,
    ) -> Vec<Prop> {
        props
            .iter()
            .filter(|p| p.name != "id")
            .map(|p| {
                let ty = schema
                    .and_then(|s| s.prop(&p.name))
                    .map_or_else(|| p.value.ty.clone(), |s| s.ty.clone());
                self.prop(p, ty)
            })
            .collect()
    }

    /// (m6-owner-fixes) Whether `props` hold `trigger: hover`, as
    /// written (the checker refuses any other form).
    fn hover_trigger(&self, props: &[hir::Prop]) -> bool {
        props.iter().any(|p| {
            p.name == "trigger"
                && matches!(p.value.kind, hir::ExprKind::Variant(en, v)
                    if self.hir.types.enum_(en).variants.get(v as usize).is_some_and(|n| n == "hover"))
        })
    }

    fn prop(&mut self, p: &hir::Prop, ty: Ty) -> Prop {
        let two_way = if p.two_way {
            let mut indices = Vec::new();
            self.two_way_place(&p.value, &mut indices)
                .map(|place| TwoWay {
                    place,
                    indices,
                    ty: p.value.ty.clone(),
                })
        } else {
            None
        };
        let sub = p
            .sub
            .iter()
            .map(|s| {
                let t = s.value.ty.clone();
                self.prop(s, t)
            })
            .collect();
        Prop {
            name: p.name.clone(),
            prop: SceneProp::from_name(&p.name),
            ty,
            value: self.expr_chunk(&p.value),
            two_way,
            transition: p.transition.as_ref().map(|t| self.expr_chunk(t)),
            sub,
        }
    }

    fn state(&mut self, s: &hir::StateDecl) -> State {
        let init = match &s.init {
            hir::StateInit::Value { value, .. } => StateInit::Value(self.expr_chunk(value)),
            hir::StateInit::File { path, fields, .. } => {
                let record = match &self.hir.def(s.def).ty {
                    Ty::Record(r) => *r,
                    _ => RecordId(0),
                };
                StateInit::Settings {
                    path: path.clone(),
                    record,
                    fields: fields
                        .iter()
                        .map(|f| f.default.as_ref().map(|d| self.expr_chunk(d)))
                        .collect(),
                }
            }
        };
        if s.persist {
            self.out.persisted.insert(s.def);
        }
        State {
            def: s.def,
            init,
            persist: s.persist,
            reset: s.reset,
        }
    }

    fn token_def(&mut self, t: &hir::TokenDef) -> TokenDef {
        let path = t.path.clone();
        let ty = self
            .hir
            .tokens
            .get(&path)
            .cloned()
            .unwrap_or(t.value.ty.clone());
        TokenDef {
            path,
            ty,
            value: self.expr_chunk(&t.value),
        }
    }

    fn handler(&mut self, h: &hir::Handler) -> Handler {
        let event = match &h.event {
            hir::Event::Element(n) => Event::Element(n.clone()),
            hir::Event::Service { service, event } => {
                if let Some(s) = self.services.last_mut() {
                    s.insert((service.clone(), None));
                }
                Event::Service {
                    service: service.clone(),
                    event: event.clone(),
                }
            }
            hir::Event::Change { targets, debounce } => Event::Change {
                input: !targets.is_empty() && targets.iter().all(|t| self.input_state(t)),
                targets: targets
                    .iter()
                    .map(|t| {
                        // A field of a keyed record re-baselines when the
                        // record switches (`audio.sink.volume` on a sink
                        // switch), unless the field is the key or holds it
                        // (`clipboard.history.first?.id`, `hits.first?.app`
                        // under `key app.id`): a switch changes it, which is
                        // what it watches.
                        let key = match &t.kind {
                            hir::ExprKind::Field { base, name, .. }
                                if matches!(base.ty.non_null(), Ty::Record(r)
                                    if self.hir.types.record(*r).key.as_ref()
                                        .is_some_and(|k| k.first() != Some(name))) =>
                            {
                                Some(self.expr_chunk(base))
                            }
                            _ => None,
                        };
                        (self.expr_chunk(t), key)
                    })
                    .collect(),
                debounce: debounce.as_ref().map(|d| self.expr_chunk(d)),
            },
        };
        Handler {
            event,
            keys: h.keys.clone(),
            when: h.when.as_ref().map(|c| self.expr_chunk(c)),
            params: h.params.clone(),
            body: self.stmts_chunk(&h.body, h.span),
            span: h.span,
        }
    }

    /// (flex) Whether `e` reads a node's input state: `hover`,
    /// `pressed`, `pointer`, `focused`, `selected`, `selected_index`,
    /// `scroll_x` or `scroll_y` of `self` or an id,
    /// or a field of it (`self.pointer.x`). An `on change` of only such
    /// state is input, as `on click` is.
    fn input_state(&self, e: &hir::Expr) -> bool {
        let node = self.hir.types.find_schema_record("Node");
        let mut cur = e;
        loop {
            let hir::ExprKind::Field { base, name, .. } = &cur.kind else {
                return false;
            };
            if node.is_some() && matches!(base.ty.non_null(), Ty::Record(r) if Some(*r) == node) {
                return matches!(
                    name.as_str(),
                    "hover"
                        | "pressed"
                        | "pointer"
                        | "focused"
                        | "selected"
                        | "selected_index"
                        | "scroll_x"
                        | "scroll_y"
                );
            }
            cur = base;
        }
    }

    fn timer(&mut self, t: &hir::Timer) -> Timer {
        Timer {
            kind: t.kind,
            duration: self.expr_chunk(&t.duration),
            while_: t.while_.as_ref().map(|w| self.expr_chunk(w)),
            body: self.stmts_chunk(&t.body, t.span),
            file: self.file,
            span: t.span,
        }
    }

    /// The `key` of the keyed `state` a list expression derives from
    /// (`pins`, `pins.filter(…)`, `pins.take(3)`), if any.
    fn root_key(&self, e: &hir::Expr) -> Option<Vec<String>> {
        match &e.kind {
            hir::ExprKind::Def(d) => match self.out.state_keys.get(d) {
                Some(k) => Some(k.clone()),
                None if self.is_view(*d) => self.let_exprs.get(d).and_then(|e| self.root_key(e)),
                None => None,
            },
            hir::ExprKind::Call {
                callee: hir::Callee::Method { receiver, name, .. },
                ..
            } if matches!(
                name.as_str(),
                "filter" | "take" | "skip" | "sort_by" | "reverse"
            ) =>
            {
                self.root_key(receiver)
            }
            // A `Match<T>` holds its item: `item.<key>`.
            hir::ExprKind::Call {
                callee: hir::Callee::Method { receiver, name, .. },
                ..
            } if name == "fuzzy" => self
                .root_key(receiver)
                .map(|path| std::iter::once("item".to_string()).chain(path).collect()),
            _ => None,
        }
    }

    /// (dictionary) The path of the field `xs.get(k)` finds an item of
    /// `e` by: the `key` of the keyed `state` it derives from, through
    /// any `let` and the steps that keep items (`filter`, `take`, `skip`,
    /// `sort_by`, `reverse`; `fuzzy`'s `Match<T>` by `item.<key>`), as
    /// the checker typed `k` (`check::Checker::key_path_of`). `None`: by
    /// the item's own identity (a keyed record's `key`).
    pub(crate) fn get_key(&self, e: &hir::Expr, depth: usize) -> Option<Vec<String>> {
        if depth > 64 {
            return None;
        }
        match &e.kind {
            hir::ExprKind::Def(d) => match self.out.state_keys.get(d) {
                Some(k) => Some(k.clone()),
                None => self
                    .let_exprs
                    .get(d)
                    .and_then(|e| self.get_key(e, depth + 1)),
            },
            hir::ExprKind::Call {
                callee: hir::Callee::Method { receiver, name, .. },
                ..
            } if matches!(
                name.as_str(),
                "filter" | "take" | "skip" | "sort_by" | "reverse"
            ) =>
            {
                self.get_key(receiver, depth + 1)
            }
            hir::ExprKind::Call {
                callee: hir::Callee::Method { receiver, name, .. },
                ..
            } if name == "fuzzy" => self
                .get_key(receiver, depth + 1)
                .or_else(|| match receiver.ty.non_null().list_elem() {
                    Some((Ty::Record(r), _)) => self.hir.types.record(*r).key.clone(),
                    _ => None,
                })
                .map(|path| std::iter::once("item".to_string()).chain(path).collect()),
            _ => None,
        }
    }

    pub(crate) fn add_chunk(&mut self, c: Chunk) -> ChunkId {
        self.out.chunks.push(c);
        let id = self.out.chunks.len() as ChunkId - 1;
        if let Some(top) = self.frame_chunks.last_mut() {
            top.push(id);
        }
        id
    }

    /// Adds to every scope's uses what its chunks read through `let`s
    /// and `fn`s ([`ServiceUses`]), once [`reads::compute`] has run.
    fn resolve_services(&mut self) {
        let prog = &self.out;
        let mut lets: BTreeMap<DefId, ServiceUses> = BTreeMap::new();
        let mut resolved: std::collections::HashMap<usize, ServiceUses> =
            std::collections::HashMap::new();
        // The weak references keep every address unique until the end.
        let pending = std::mem::take(&mut self.pending);
        for (weak, chunks) in &pending {
            let mut uses = ServiceUses::new();
            for &c in chunks {
                chunk_uses(prog, &self.let_values, &mut lets, c, &mut uses);
            }
            if !uses.is_empty() {
                resolved.insert(weak.as_ptr() as usize, uses);
            }
        }
        if resolved.is_empty() {
            return;
        }
        let patch = |s: &mut Arc<ServiceUses>| {
            if let Some(more) = resolved.get(&(Arc::as_ptr(s) as usize)) {
                Arc::make_mut(s).extend(more.iter().cloned());
            }
        };
        let out = &mut self.out;
        for f in &mut out.files {
            patch(&mut f.services);
            patch_nodes(&mut f.items, &patch);
        }
        for c in out.components.values_mut() {
            patch_body(&mut c.body, &patch);
        }
        drop(pending);
    }
}

/// What chunk `c` reads of the services, through the `let`s it reads
/// too (each `let`'s closure memoised in `lets`).
fn chunk_uses(
    prog: &Program,
    let_values: &BTreeMap<DefId, ChunkId>,
    lets: &mut BTreeMap<DefId, ServiceUses>,
    c: ChunkId,
    out: &mut ServiceUses,
) {
    let Some(r) = prog.reads.get(c as usize) else {
        return;
    };
    add_uses(out, &r.services);
    for d in &r.defs {
        if let Some(u) = let_uses(prog, let_values, lets, *d, &mut BTreeSet::new()) {
            out.extend(u.iter().cloned());
        }
    }
}

/// The services `let` `d` reads, through the `let`s it reads.
fn let_uses<'m>(
    prog: &Program,
    let_values: &BTreeMap<DefId, ChunkId>,
    lets: &'m mut BTreeMap<DefId, ServiceUses>,
    d: DefId,
    visiting: &mut BTreeSet<DefId>,
) -> Option<&'m ServiceUses> {
    let &value = let_values.get(&d)?;
    if !lets.contains_key(&d) {
        if !visiting.insert(d) {
            // A cycle (already reported by the checker): stop here.
            return None;
        }
        let mut uses = ServiceUses::new();
        if let Some(r) = prog.reads.get(value as usize) {
            add_uses(&mut uses, &r.services);
            for &dd in &r.defs {
                if let Some(u) = let_uses(prog, let_values, lets, dd, visiting) {
                    uses.extend(u.iter().cloned());
                }
            }
        }
        visiting.remove(&d);
        lets.insert(d, uses);
    }
    lets.get(&d)
}

/// Adds reads of service fields as uses: each with its service's entry.
fn add_uses(out: &mut ServiceUses, reads: &BTreeSet<(String, Option<String>)>) {
    for (s, f) in reads {
        out.insert((s.clone(), None));
        if f.is_some() {
            out.insert((s.clone(), f.clone()));
        }
    }
}

fn patch_body(b: &mut Body, patch: &impl Fn(&mut Arc<ServiceUses>)) {
    patch(&mut b.services);
    patch_nodes(Arc::<Vec<Node>>::make_mut(&mut b.nodes), patch);
}

/// Applies `patch` to the uses of every scope in `nodes`.
fn patch_nodes(nodes: &mut [Node], patch: &impl Fn(&mut Arc<ServiceUses>)) {
    fn element(e: &mut Element, patch: &impl Fn(&mut Arc<ServiceUses>)) {
        if let Some(s) = &mut e.services {
            patch(s);
        }
        patch_nodes(Arc::<Vec<Node>>::make_mut(&mut e.children), patch);
    }
    for n in nodes {
        match n {
            Node::Element(e) => element(e, patch),
            Node::Surface(s) => {
                element(&mut s.element, patch);
                patch_body(&mut s.body, patch);
                // A top-level surface holds what its element holds.
                if let Some(own) = &s.element.services {
                    let own = own.clone();
                    Arc::make_mut(&mut s.body.services).extend(own.iter().cloned());
                }
            }
            Node::If { then, else_, .. } => {
                patch_nodes(Arc::<Vec<Node>>::make_mut(then), patch);
                patch_nodes(Arc::<Vec<Node>>::make_mut(else_), patch);
            }
            Node::For(f) => patch_body(&mut f.body, patch),
            Node::Match { arms, .. } => {
                for a in arms {
                    patch_nodes(Arc::<Vec<Node>>::make_mut(a), patch);
                }
            }
            _ => {}
        }
    }
}

/// The keys of keyed `state`s and the value of every `let`.
fn collect_keys<'a>(
    item: &'a hir::Item,
    out: &mut BTreeMap<DefId, Vec<String>>,
    lets: &mut BTreeMap<DefId, &'a hir::Expr>,
) {
    fn state(s: &hir::StateDecl, out: &mut BTreeMap<DefId, Vec<String>>) {
        if let hir::StateInit::Value { key: Some(k), .. } = &s.init {
            out.insert(s.def, k.clone());
        }
    }
    fn nodes<'a>(
        ns: &'a [hir::Node],
        out: &mut BTreeMap<DefId, Vec<String>>,
        lets: &mut BTreeMap<DefId, &'a hir::Expr>,
    ) {
        for n in ns {
            match n {
                hir::Node::State(s) => state(s, out),
                hir::Node::Let(l) => {
                    lets.insert(l.def, &l.value);
                }
                hir::Node::Element(e) => nodes(&e.children, out, lets),
                hir::Node::If(i) => {
                    nodes(&i.then, out, lets);
                    nodes(&i.else_, out, lets);
                }
                hir::Node::For(f) => nodes(&f.body, out, lets),
                hir::Node::Match(m) => {
                    for (_, b) in &m.arms {
                        nodes(b, out, lets);
                    }
                }
                _ => {}
            }
        }
    }
    match item {
        hir::Item::State(s) => state(s, out),
        hir::Item::Let(l) => {
            lets.insert(l.def, &l.value);
        }
        hir::Item::Component(c) => nodes(&c.body, out, lets),
        hir::Item::Surface(s) => nodes(&s.element.children, out, lets),
        _ => {}
    }
}

/// (M6) The one element a component's lowered tree is: exactly one
/// element and nothing else that renders.
fn single_root(nodes: &[Node]) -> Option<NodeIdx> {
    let mut root = None;
    for n in nodes {
        match n {
            Node::Element(e) => {
                if root.is_some() {
                    return None;
                }
                root = Some(e.node);
            }
            Node::Surface(_) | Node::If { .. } | Node::For(_) | Node::Match { .. } | Node::Slot => {
                return None;
            }
            _ => {}
        }
    }
    root
}

#[cfg(test)]
mod tests {
    /// The hidden argument is the list method's: a service or record with a
    /// method of that name, giving records too, gets what it was called with.
    #[test]
    fn only_the_list_method_takes_a_record() {
        use crate::ty::{RecordId, Ty};
        let rec = Ty::Record(RecordId(7));
        let list = Ty::List(Box::new(rec.clone()), false);
        let text_list = Ty::List(Box::new(Ty::TEXT), false);
        let loading = Ty::Async(Box::new(text_list.clone()));
        let made = Ty::Async(Box::new(list.clone()));
        let some = Some(RecordId(7));
        assert_eq!(super::fuzzy_record(&text_list, "fuzzy", &list), some);
        assert_eq!(
            super::fuzzy_record(
                &text_list.clone().optional(),
                "fuzzy",
                &list.clone().optional()
            ),
            some
        );
        assert_eq!(super::fuzzy_record(&loading, "fuzzy", &made), some);
        assert_eq!(
            super::fuzzy_record(&rec, "fuzzy", &list),
            None,
            "a record's"
        );
        assert_eq!(
            super::fuzzy_record(&Ty::Unit, "fuzzy", &list),
            None,
            "a service's"
        );
        assert_eq!(super::fuzzy_record(&text_list, "other", &list), None);
    }

    use super::*;
    use crate::SourceMap;

    fn lower_src(src: &str) -> Program {
        let mut map = SourceMap::new();
        map.add("t.strand", src.to_string());
        let c = crate::compile(&map);
        assert_eq!(c.errors(), 0, "{:?}", c.diagnostics);
        lower(&c.program, Schema::builtin())
    }

    #[test]
    fn bindings_compile_to_bytecode() {
        let p = lower_src("state a = 1\nlet b = a + 2 > 3 && true\n");
        let FileProgram { items, .. } = &p.files[0];
        let Node::Let { value, .. } = &items[1] else {
            panic!("{items:?}")
        };
        let ops = &p.chunk(*value).ops;
        assert!(matches!(ops[0], Op::Def(_)), "{ops:?}");
        assert!(ops.iter().any(|o| matches!(o, Op::AndJump(_))), "{ops:?}");
    }

    #[test]
    fn a_bar_knows_its_screen_and_owned_nodes() {
        let p = lower_src("bar Top { text screen.name }\n");
        let Node::Surface(s) = &p.files[0].items[0] else {
            panic!()
        };
        assert_eq!(s.kind, NodeKind::Bar);
        assert_eq!(s.name.as_deref(), Some("Top"));
        assert!(s.screen.is_some());
        assert_eq!(s.body.owned.len(), 2);
    }

    #[test]
    fn handlers_with_await_are_coroutines() {
        let p = lower_src("state x = 0\nbar B { box { on click { await sleep(1s); x = 1 } } }\n");
        assert!(p.chunks.iter().any(|c| c.awaits));
    }
}
