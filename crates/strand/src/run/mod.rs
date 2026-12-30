//! `strand run [dir]`: the config in `dir` (default
//! `$XDG_CONFIG_HOME/strand`) compiled and run, wired as
//! `docs/architecture.md` describes ("Threads", and the host-loop recipe
//! under Instantiation).
//!
//! - The main thread runs the surface manager and the renderer, as the
//!   demo does. Its host forwards the surface layer's monitor hooks to the
//!   logic thread as the `screens` service (`Screen.id` is the
//!   `MonitorId`; `monitor_forgotten` is `Instance::forget_screen`).
//!   Pointer input goes to the node under the pointer
//!   (`Renderer::hit`'s chain, topmost in paint order): the chain is
//!   hovered and pressed, a release clicks the innermost node both the
//!   press and the release were over, a scroll goes to the innermost
//!   node, and logic bubbles events to the nearest handler. Layout facts
//!   (`self.width`) are still per surface, `set_size` on the surface's
//!   node: layout boxes, and hits on containers that paint nothing, are
//!   M2.
//! - The compiler worker (`live.rs`) compiles saves off the logic
//!   thread; [`Shell::commit`] reloads the instance with each result
//!   (a lock edit, or a hard reload, waits while a lock is shown), puts
//!   diagnostics and reload notices on the overlay and streams the event
//!   to `strand watch`.
//! - The logic thread owns the runtime, the real service host (the
//!   services registry and its stores behind a composite host,
//!   `services::Real`; `SchemaHost::real` answers the rest, the wall
//!   clock and calendar among them; `STRAND_MOCK` selects the mock host
//!   instead) and the `Instance`, and loops on `Instance::step(now, wall)`, sending one
//!   `SceneDiff` per tick. Between steps it sleeps in a calloop loop of
//!   its own on the main thread's messages, the runtime's wake hook (an
//!   IO reply), the logic clock's next deadline and a `CLOCK_REALTIME`
//!   timerfd armed at the wall-clock wake (`TFD_TIMER_ABSTIME`, with
//!   `TFD_TIMER_CANCEL_ON_SET`): after a suspend or a clock step the
//!   clock shows the new time at once, not when a monotonic countdown
//!   runs out.
//! - SIGINT, SIGTERM and the compositor going away end the run the same
//!   way: the main thread sends [`ToLogic::Shutdown`] and joins the logic
//!   thread, which unmounts the instance and drops its stores, so
//!   debounced `persist` and settings writes reach the disk. While a
//!   session lock is asked for or held, the main thread outlives logic
//!   ending and the signals, and shows the built-in password field
//!   (`lock.rs`); the run ends after the unlock. (services-round) As
//!   greetd's greeter, a session greetd accepted (`greetd.start`) ends
//!   the run the same way: the service raises SIGTERM.

use std::cell::Cell;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use calloop::channel::{Channel, Event, Sender};
use calloop::generic::Generic;
use calloop::{EventLoop, Interest, Mode, PostAction};
use rustix::time::Timespec;
use serde_json::{Value as Json, json};
use strand_compiler::diagnostic::{Style, render, render_short};
use strand_compiler::instantiate::{Instance, NodeFlag, Storage};
use strand_compiler::reconcile::loader::Outcome;
use strand_compiler::reconcile::{Build, EditClass, Report};
use strand_compiler::vm::Value;
use strand_compiler::vm::clock::{Clock, Zone};
use strand_compiler::vm::schema_host::SchemaHost;
use strand_core::Runtime;
use strand_render::{Renderer, TextBackend};
use strand_scene::{NodeId, SceneDiff, SceneOp, SurfaceId};
use strand_services::Cells as _;
use strand_surface::{Config, SurfaceManager};
use strand_text::{FontConfig, TextWorker};

use crate::demo::clock::WallTimer;
use crate::demo::host::Host;
use crate::demo::{DemoError, FIRST_FRAME_TEXT_WAIT, apply, connection_closed};
use crate::ipc;
use crate::live::{self, FromWorker, Job, Loaded, Worker};
use crate::logging::LogConfig;
use crate::overlay::{self, Click, Overlay};
use crate::system;
use strand_watch::{CacheKind, Role};

mod drawn;
mod exec;
pub(crate) mod feeds;
mod focus;
mod gpu;
mod keeper;
pub(crate) mod kept;
mod lists;
pub(crate) mod lock;
mod logic;
mod outputs;
pub(crate) mod record;
mod request;
mod shell;
mod sleep;
mod trim;

/// (proc-keeper) The argument that starts strand as the keeper of its
/// actions' output.
pub(crate) const KEEP_ARG: &str = keeper::ARG;

/// (proc-keeper) `strand __keep`: see `keeper`.
pub(crate) fn keep() -> std::process::ExitCode {
    keeper::main()
}

pub use logic::{Live, OwnWrites, Switched, Tokens, logic};
/// The `file` element's write (a link followed, the target's mode kept),
/// which `strand export -o` shares.
pub(crate) use outputs::write_through;
#[cfg(test)]
pub(crate) use shell::{Applied, LOADS_APPLIED};
pub use trim::trim;
use trim::{Trimmer, structural};

/// (M4) How long the run's exit waits for the GPU thread to end before
/// it leaves the Wayland connection open instead (`GpuHost::shutdown`).
#[cfg(feature = "gpu")]
const GPU_SHUTDOWN: Duration = Duration::from_secs(3);

/// (review) How long the logic thread may take to write what it keeps and
/// end. One that hangs is left: a session still locked waits for the
/// strand its supervisor starts next.
const LOGIC_SHUTDOWN: Duration = Duration::from_secs(10);

/// A monitor as the `screens` service shows it (plain data: it crosses
/// threads).
#[derive(Clone, Debug, PartialEq)]
pub struct ScreenInfo {
    /// The `MonitorId` (make, model and description).
    pub id: String,
    /// The connector (`DP-1`), or the id when the compositor gives none.
    pub name: String,
    pub make: String,
    pub model: String,
    pub description: String,
    pub scale: f64,
    /// Logical size, when known.
    pub width: f64,
    pub height: f64,
    /// (screen-position) Its place in the compositor's layout, logical
    /// pixels (xdg-output's logical position), 0 while unknown.
    pub x: f64,
    pub y: f64,
}

/// (screen-position) `screens.all`'s order: left to right by `x`, the
/// screens at one `x` top to bottom by `y`, and screens at one place
/// (or none known) as they came (a stable sort: plug order).
pub(crate) fn layout_order(screens: &mut [ScreenInfo]) {
    screens.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
}

/// An input event on a node, as render resolved it (the node under the
/// pointer). One variant per kind of event, each with its own payload:
/// M2 adds keyboard input (`Key`, `Text`, `Activate`, for
/// `keyboard: on_demand | exclusive` and the launcher) and M4 `Drop`
/// (`on drop(p: T, at: int)`) as new variants, so the render → logic
/// message stays the same.
#[derive(Clone, Debug, PartialEq)]
pub enum NodeEvent {
    /// A left click (`on click`).
    Click,
    /// A right click (`on secondary`).
    Secondary,
    /// A scroll in logical pixels, positive down and right
    /// (`on scroll(dy, dx)`).
    Scroll { dy: f64, dx: f64 },
    /// A middle click (`on middle`).
    Middle,
    /// A list row chosen with Enter (`on activate`).
    Activate,
    /// (keyboard) Return or space on a focused node: its `on activate`, else
    /// its `on click`.
    Press,
    /// A key pressed while the node has focus (`on key(k)`).
    Key {
        name: String,
        text: String,
        modifiers: strand_scene::Modifiers,
        repeat: bool,
    },
    /// (keyboard) A key let go while the node has focus (`on
    /// key_release(k)`).
    KeyRelease {
        name: String,
        text: String,
        modifiers: strand_scene::Modifiers,
    },
    /// (keyboard) A key the node claimed, for its claim numbered `handler`
    /// alone (`on key "ctrl+n"`; `Instance::claim`).
    Claim {
        handler: u32,
        key: strand_scene::KeyInput,
    },
    /// Escape or a click away closed a popup (`on dismiss`).
    Dismiss,
    /// (M4) Something dropped on the node at insertion index `at`
    /// (`on drop(p, at)`): a `drag:` source's node, whose value the
    /// instance holds, or another program's files, app or text. Its
    /// arguments need the instance: `lists::drop_args`. (M6) `hidden`:
    /// a windowed list's rows render could not see, among which logic
    /// leaves out a copy of the dragged item (`Instance::drop_at`).
    Drop {
        payload: strand_scene::DropPayload,
        at: u32,
        hidden: Option<strand_render::HiddenRows>,
    },
}

impl NodeEvent {
    /// The `on` event name it is delivered as.
    pub fn name(&self) -> &'static str {
        match self {
            NodeEvent::Click => "click",
            NodeEvent::Secondary => "secondary",
            NodeEvent::Scroll { .. } => "scroll",
            NodeEvent::Middle => "middle",
            NodeEvent::Activate => "activate",
            // `Instance::event` makes it `activate` or `click`.
            NodeEvent::Press => "press",
            NodeEvent::Key { .. } | NodeEvent::Claim { .. } => "key",
            NodeEvent::KeyRelease { .. } => "key_release",
            NodeEvent::Dismiss => "dismiss",
            NodeEvent::Drop { .. } => "drop",
        }
    }

    /// The handler's arguments (`Key` records are made by the service
    /// host: [`NodeEvent::args_with`]).
    pub fn args(&self) -> Vec<Value> {
        match self {
            NodeEvent::Scroll { dy, dx } => vec![Value::float(*dy), Value::float(*dx)],
            _ => Vec::new(),
        }
    }

    /// The handler's arguments, a `Key` record made by `host`.
    pub fn args_with(&self, host: &SchemaHost) -> Vec<Value> {
        match self {
            NodeEvent::Key {
                name,
                text,
                modifiers,
                repeat,
            } => vec![key_record(host, name, text, *modifiers, *repeat)],
            NodeEvent::KeyRelease {
                name,
                text,
                modifiers,
            } => vec![key_record(host, name, text, *modifiers, false)],
            NodeEvent::Claim { key, .. } => vec![key_record(
                host,
                &key.name,
                &key.text,
                key.modifiers,
                key.repeat,
            )],
            e => e.args(),
        }
    }
}

/// The `Key` record `k` of a key handler.
fn key_record(
    host: &SchemaHost,
    name: &str,
    text: &str,
    m: strand_scene::Modifiers,
    repeat: bool,
) -> Value {
    host.record(
        "Key",
        &[
            ("name", Value::text(name)),
            ("text", Value::text(text)),
            ("ctrl", Value::Bool(m.ctrl)),
            ("shift", Value::Bool(m.shift)),
            ("alt", Value::Bool(m.alt)),
            ("logo", Value::Bool(m.logo)),
            ("repeat", Value::Bool(repeat)),
        ],
    )
}

/// What the main thread tells the logic thread.
#[derive(Clone, Debug, PartialEq)]
pub enum ToLogic {
    /// The plugged-in monitors, in plug order (the first counts as
    /// focused while the compositor names none: `focus.rs`).
    Screens(Vec<ScreenInfo>),
    /// A monitor unplugged 30 s ago did not come back.
    Forget(String),
    /// An input event on a node (`on click`, `on scroll(dy, dx)`, …),
    /// delivered to its nearest handler; (M5) `input` is the press that
    /// caused it, its surface and compositor serial (none for a scroll,
    /// a drop or a dismiss with no press of its own), which the
    /// handler's actions ask an xdg-activation token with
    /// (`Instance::event_with`).
    Event {
        node: NodeId,
        event: NodeEvent,
        input: Option<strand_compiler::vm::InputCtx>,
    },
    /// A surface's node is hovered or pressed (`on`) or no longer.
    Flag {
        node: NodeId,
        flag: NodeFlag,
        on: bool,
    },
    /// A surface's logical size.
    Size {
        node: NodeId,
        width: f32,
        height: f32,
    },
    /// Laid-out boxes that changed (`self.width`, container queries,
    /// (M6) `id.box`): `(node, box)` in its surface's logical pixels
    /// (`Renderer::take_layout_facts`), as fact batch `seq`
    /// (`Renderer::layout_seq`); the next diff echoes it as
    /// `SceneDiff::layout_seen`, even with no ops, which releases a frame
    /// render held for a container query's answer.
    Layout {
        seq: u64,
        sizes: Vec<(NodeId, strand_scene::LogicalRect)>,
    },
    /// (flex) The pointer over nodes whose `pointer` logic reads
    /// (`Renderer::take_pointer_facts`), once a frame while it moves:
    /// where it is in each node's laid-out box, or `None` once it is not
    /// over it.
    Pointer(Vec<(NodeId, Option<strand_scene::LogicalPoint>)>),
    /// (keyboard) Where the `scroll`s and `list`s logic reads the position of
    /// are (`Renderer::take_scroll_facts`), once a frame while one moves:
    /// `(node, x, y)`.
    Scroll(Vec<(NodeId, f32, f32)>),
    /// A widget or the surface wrote a two-way prop: an `input`'s
    /// `text`, a surface's `open` (Escape, click-away, focus loss, Right
    /// on a row holding a submenu); (M6) `input` is the press that
    /// caused it, as an event's is.
    Write {
        node: NodeId,
        prop: strand_scene::Prop,
        value: strand_scene::PropValue,
        input: Option<strand_compiler::vm::InputCtx>,
    },
    /// (gallery) A press on `on` beside the open exclusive surface `node`:
    /// `Instance::press_away` closes it, unless the click is a button of
    /// it (`Intent::PressAway`); `input` is that press.
    PressAway {
        node: NodeId,
        on: NodeId,
        input: Option<strand_compiler::vm::InputCtx>,
    },
    /// The rows a virtualised `list` wants mounted: its view plus
    /// overscan, as global row indexes (`Renderer::take_list_windows`),
    /// applied with `Instance::set_list_window`.
    ListWindow {
        list: NodeId,
        first: u32,
        count: u32,
    },
    /// (keyboard) Where a `list`'s selection is, and (list-start) whether
    /// the user moved it since the list last started
    /// (`Instance::set_selected_index`).
    SelectedIndex {
        list: NodeId,
        index: Option<u32>,
        moved: bool,
    },
    /// A notice from the main thread for `strand watch` (the blur
    /// fallback's reason, decisions.md m4-surface-w1).
    Notice(String),
    /// (M4) The `blur` boxes of a surface the compositor does not blur
    /// behind, as its frame first asks for them (and again when they
    /// change): each node, its kind and whether it draws the tint
    /// fallback (`blur_fallback: none`: nothing); the surface's
    /// namespace; why (`caps::blur_missing`). Logic names each node's
    /// place in the source in a `strand watch` notice.
    BlurFallback {
        surface: String,
        nodes: Vec<(NodeId, strand_scene::NodeKind, bool)>,
        why: String,
    },
    /// (M4) Why the GPU is or is not drawing, when it changes while a
    /// frame shows a `shader` node (`Renderer::gpu_status`): logged once
    /// per reason, a `strand watch` notice, kept for `strand report`.
    GpuStatus(strand_scene::GpuStatus),
    /// The session lock as the compositor reports it
    /// (`Instance::set_session_lock`).
    LockState(strand_compiler::instantiate::SessionLock),
    /// The lock's watchdog: logic answers by taking it (`lock.rs`).
    Beat(u64),
    /// (M5) Main's answer to a [`ToMain::Snapshot`].
    Snapshot(Snapshot),
    /// (M5) Pick mode, from main (S-inspect): a click picked a node, or
    /// pick mode ended without logic asking.
    Picked(PickEvent),
    /// (report review) A press, recorded, hit `node` (sent before the
    /// press's events): logic keeps its identity for a report.
    Hit(NodeId),
    /// The run is over (a signal, the compositor gone): unmount, flush
    /// what is kept and end.
    Shutdown,
}

/// (M5) A services' request for an xdg-activation token, to the main
/// thread: the press's surface and serial, and where the token goes.
#[derive(Debug)]
pub struct TokenAsk {
    surface: u32,
    serial: u32,
    answer: strand_services::activation::TokenAnswer,
}

/// (M5) The token asks waiting for the main thread: a queue and a ping
/// rather than a calloop channel of their own (a channel's generic
/// source costs about 11 KB of `.text`; decisions.md m5-platform).
pub(crate) type TokenAsks = std::sync::Arc<std::sync::Mutex<Vec<TokenAsk>>>;

/// (M5) The services' token source: each ask queued on `asks`, main
/// woken by `wake`, and answered when main drains the queue
/// ([`take_token_asks`]); main gone, the queue and the answers in it
/// are dropped and the futures answer `None`.
pub(crate) fn token_source(
    asks: TokenAsks,
    wake: calloop::ping::Ping,
) -> strand_services::activation::TokenSource {
    std::sync::Arc::new(move |surface, serial| {
        let (answer, token) = strand_services::activation::token_reply();
        if let Ok(mut q) = asks.lock() {
            q.push(TokenAsk {
                surface,
                serial,
                answer,
            });
        }
        wake.ping();
        token
    })
}

/// (M5) The asks queued so far, taken.
pub(crate) fn take_token_asks(asks: &TokenAsks) -> Vec<TokenAsk> {
    asks.lock()
        .map(|mut q| std::mem::take(&mut *q))
        .unwrap_or_default()
}

/// (M5) What logic tells or asks the main thread (docs/architecture.md,
/// "M5 interfaces": the snapshot hop and the inspector's messages).
/// The channel carrying these is wired (S-tools' `report`); S-inspect's
/// layouts, highlight, flash and pick mode reuse it (handled on main by
/// `crate::ipc::inspect`).
#[derive(Clone, Debug, PartialEq)]
pub enum ToMain {
    /// Main answers from its own state between frames with
    /// [`ToLogic::Snapshot`] carrying `reply`, and never waits on logic.
    Snapshot {
        kind: SnapshotKind,
        reply: SnapshotId,
    },
    /// `inspect.highlight{id?}`: outline a node (none: no outline);
    /// main calls `Renderer::set_highlight`, which outlines it on every
    /// surface showing it. Logic names nodes only: it never learns a
    /// `SurfaceId` (decisions.md m5-w0-harden).
    Highlight(Option<NodeId>),
    /// `inspect.flash{on}`: main calls `Renderer::set_damage_flash`.
    DamageFlash(bool),
    /// `inspect.pick{on}`, and `false` when the asking IPC client goes:
    /// the router's pick-mode hook on or off. A pick arrives later, on a
    /// click, as [`ToLogic::Picked`]. `seq` counts logic's `PickMode`
    /// messages; main's [`PickEvent::Picked`] and [`PickEvent::Ended`]
    /// carry back the last one it acted on, so logic ignores a pick or
    /// an end that a newer `PickMode` overtook (the socket and this channel are separate sources).
    PickMode { on: bool, seq: u64 },
    /// (report) `system.replay` changed: main drops its input ring
    /// (`false`) or starts one empty (`true`), as logic does its own.
    Recording(bool),
    /// (services-round) An admin password dialog or a login screen came
    /// (`true`) or went: main's input ring pauses meanwhile, as for a
    /// lock.
    Secret(bool),
    /// (screens-focus) The monitor (its `Screen.id`) the compositor names
    /// as focused, which `screens.focused` is: main places the surfaces
    /// that follow the focus (`SurfaceSpec::follows_focus`: a `screens:`
    /// that is `focused`, the lock's single instance) on it
    /// (`State::set_focused_monitor`). `None` while the compositor names
    /// none (`screens.focused` is then the first monitor): the
    /// compositor places them.
    FocusedScreen(Option<String>),
}

/// (M5) What main tells logic about pick mode ([`ToLogic::Picked`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickEvent {
    /// A click in pick mode, on `surface`: the node under it
    /// (`Renderer::pick`; none: nothing pickable there).
    /// `seq` is the [`ToMain::PickMode`] main was in, so logic drops a
    /// pick that a newer `inspect.pick` overtook (it belongs to the
    /// pick mode before, never to the new owner).
    Picked {
        surface: SurfaceId,
        node: Option<NodeId>,
        seq: u64,
    },
    /// Pick mode ended on main's side (a surface unmapped, a lock
    /// started), so logic tells the client that asked; `seq` is the
    /// last [`ToMain::PickMode`]'s main acted on (stale when logic has
    /// sent a newer one since).
    Ended { seq: u64 },
}

/// (M5) Which snapshot logic asks main for.
#[derive(Clone, Debug, PartialEq)]
pub enum SnapshotKind {
    /// `strand report`: the compositor's globals with versions, outputs
    /// and scales, frame summaries, GPU status, its reason and
    /// lost-device count, promotion reasons (S-tools).
    Report,
    /// The inspector: a node's layout on each surface showing it (main
    /// resolves them with `Renderer::surfaces_of(node)` and answers with
    /// `Renderer::node_layout(surface, node)` for each; none when no
    /// surface shows it; S-inspect).
    Layout { node: NodeId },
    /// (report) `strand report words…`: main's part of a glitch report
    /// (`report::bundle::main_bundle`): `data` is [`SnapshotKind::Report`]'s,
    /// [`Snapshot::bundle`] the ring, the frames, the files drawn and the
    /// surfaces' slots.
    Bundle,
}

/// (M5) Which [`ToMain::Snapshot`] an answer is for (logic's numbering).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SnapshotId(pub u64);

/// (M5) Main's answer to a [`ToMain::Snapshot`]: the snapshot as the
/// JSON its IPC answer carries.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub reply: SnapshotId,
    pub data: Json,
    /// (report) Main's part of a glitch report, for
    /// [`SnapshotKind::Bundle`].
    pub bundle: Option<Box<crate::report::bundle::MainBundle>>,
}

/// The `screens` service fields for `screens`, `focused` naming the
/// one with the keyboard focus by its connector (`Screen.name`); while
/// it is `None` or names none of them, the first (`focus.rs`).
pub(crate) fn set_screens(
    rt: &Runtime,
    host: &SchemaHost,
    screens: &[ScreenInfo],
    focused: Option<&str>,
) {
    let at = focus::focused_index(screens, focused);
    let records: Vec<Value> = screens
        .iter()
        .enumerate()
        .map(|(i, s)| {
            host.record(
                "Screen",
                &[
                    ("id", Value::text(s.id.as_str())),
                    ("name", Value::text(s.name.as_str())),
                    ("make", Value::text(s.make.as_str())),
                    ("model", Value::text(s.model.as_str())),
                    ("description", Value::text(s.description.as_str())),
                    ("scale", Value::float(s.scale)),
                    ("width", Value::float(s.width)),
                    ("height", Value::float(s.height)),
                    ("x", Value::float(s.x)),
                    ("y", Value::float(s.y)),
                    ("focused", Value::Bool(Some(i) == at)),
                ],
            )
        })
        .collect();
    let focused = at
        .and_then(|i| records.get(i))
        .cloned()
        .unwrap_or(Value::Null);
    if let Err(e) = host.set(rt, "screens.all", Value::list(records)) {
        log::error!("screens.all: {e}");
    }
    if let Err(e) = host.set(rt, "screens.focused", focused) {
        log::error!("screens.focused: {e}");
    }
}

/// The persist and settings stores in strand's state directory
/// (`$STRAND_STATE_DIR`, else `$XDG_STATE_HOME/strand`). With no state
/// directory (none of `STRAND_STATE_DIR`, `XDG_STATE_HOME` and `HOME`
/// absolute),
/// persisted state is not kept, but settings files are still read from
/// and written to the config directory, their overlays (for read-only
/// files) kept in a temporary directory for this run.
pub fn storage(dir: &Path) -> Storage {
    storage_or(dir, Storage::from_env(dir))
}

fn storage_or(dir: &Path, found: Result<Storage, strand_core::PersistError>) -> Storage {
    match found {
        Ok(s) => s,
        Err(e) => {
            let overlays = std::env::temp_dir().join(format!("strand-{}", std::process::id()));
            log::warn!(
                "persist store: {e}: persisted state is not kept across restarts; \
                 settings overlays go to {}",
                overlays.display()
            );
            Storage {
                persist: None,
                settings: Some(strand_core::SettingsStore::new(overlays.join("settings"))),
                config_dir: Some(dir.to_path_buf()),
                // Token overlays are kept in memory for this run.
                tokens: Default::default(),
            }
        }
    }
}

/// SIGINT and SIGTERM as a file descriptor: blocked in the calling thread
/// (and so in every thread it starts afterwards) and read from a
/// `signalfd`, so the main loop ends the run in order instead of the
/// process dying with writes in flight. A mask survives `exec`: every
/// program strand starts clears it (`strand_services::child::restore_in_child`).
fn signal_fd() -> io::Result<OwnedFd> {
    // SAFETY: `sigset_t` is plain data; `sigemptyset` initialises it.
    let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: `set` is a valid `sigset_t`; the calls only write to it and
    // to this thread's signal mask, and `signalfd` returns a new fd or -1.
    let fd = unsafe {
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::sigaddset(&mut set, libc::SIGTERM);
        let rc = libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        libc::signalfd(-1, &set, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC)
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a new descriptor owned by nothing else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The signal numbers waiting on a signalfd.
fn read_signals(fd: BorrowedFd<'_>) -> Vec<i32> {
    let mut out = Vec::new();
    loop {
        let mut info = [0u8; std::mem::size_of::<libc::signalfd_siginfo>()];
        match rustix::io::read(fd, &mut info) {
            Ok(n) if n == info.len() => {
                // `ssi_signo` is the first field (a u32).
                out.push(u32::from_ne_bytes([info[0], info[1], info[2], info[3]]) as i32);
            }
            _ => return out,
        }
    }
}

/// A cache source changed, on the watcher's thread: the shared icon
/// lookups and the apps service are told at once; the result is what the
/// renderer drops ([`caches_changed`]). An app installed with its icon
/// (`~/.local/share/icons/hicolor/256x256/apps/foo.png`, deeper than the
/// icon directories' one-level watch, `icon-theme.cache` untouched)
/// counts as an icon change too: a miss remembered for that name is
/// forgotten, by the apps service and the renderer alike.
fn cache_changed(kind: CacheKind) -> CacheKind {
    match kind {
        CacheKind::Apps | CacheKind::Icons => {
            // Before the apps service looks its icons up again.
            strand_icons::invalidate();
            strand_services::apps::changed();
            CacheKind::Icons
        }
        CacheKind::Fonts => CacheKind::Fonts,
    }
}

/// A cache source changed: the renderer drops what it no longer holds
/// true (icons looked up afresh, text shaped again) and its surfaces
/// repaint.
fn caches_changed(state: &mut strand_surface::State<Host>, kind: CacheKind) {
    let r = &mut state.host_mut().renderer;
    match kind {
        CacheKind::Icons => r.icons_changed(),
        CacheKind::Fonts => r.fonts_changed(),
        CacheKind::Apps => return,
    }
    crate::demo::text_ready(state);
}

/// Why the main loop ended.
enum End {
    /// The compositor went away, or a signal asked us to stop.
    Done,
    /// The logic thread hung up first.
    LogicEnded,
    Failed(DemoError),
}

/// Why `dir` cannot be run as a config directory, in the user's words
/// (`strand run: …`, `strand check: …`), with the command that makes one;
/// `None` when it is a directory.
pub(crate) fn not_a_config_dir(dir: &Path) -> Option<String> {
    if dir.is_dir() {
        return None;
    }
    let shown = dir.display();
    Some(if dir.exists() {
        format!("{shown} is not a directory")
    } else if dir.extension().is_some_and(|x| x == "strand") {
        // The name of a file, mistyped: a folder of that name helps nobody.
        format!("{shown} does not exist")
    } else {
        format!("{shown} does not exist; `strand new {shown}` writes a starter shell there")
    })
}

/// The boot found no config to run, and no problem that the overlay
/// shows instead: no build, or one made of no file (an empty config
/// directory compiles, to nothing).
fn nothing_to_run(boot: &Outcome) -> bool {
    boot.errors() == 0
        && boot.unreadable.is_empty()
        && boot.build.as_ref().is_none_or(|b| b.sources.is_empty())
}

/// Run the config in `dir` until the compositor goes away or SIGINT or
/// SIGTERM arrives (then `Ok`, after the logic thread has flushed and
/// ended), or until the logic thread fails.
///
/// (review) Started again with the session locked and the config directory
/// gone, it still takes the lock back, on an empty config: the compositor
/// keeps the session locked whatever is wrong here, and the built-in
/// password field is the way out. It ends once that has unlocked.
pub fn run(dir: &Path, log: &LogConfig) -> Result<(), DemoError> {
    let missing = not_a_config_dir(dir);
    let empty;
    let dir = match &missing {
        None => dir,
        Some(why) => {
            let Some(at) = lock::left_locked() else {
                return Err(DemoError::Config(why.clone()));
            };
            log::error!("{why}, and the session is locked: only the built-in password field runs");
            empty = at?;
            &empty
        }
    };
    // Before any thread starts, so every thread has the signals blocked.
    let signals = signal_fd()?;
    // (M6, the owner's ruling of 2026-10-14) Icon names are looked up in
    // the config's `icons/` folder before the icon theme, by the renderer
    // and the `apps` service alike: set before either looks one up.
    strand_icons::set_config_icons(Some(live::config_icons_dir(dir)));
    // (M4) A tray action sends the press's point only when an input
    // event's handler calls it; a timer's or IPC's sends (0,0).
    strand_services::tray::set_input_probe(strand_compiler::vm::in_input_handler);
    // (services-round) Run as greetd's greeter, a session greetd accepted
    // ends the run: greetd starts it once its greeter has exited. As
    // SIGTERM does, through `signals`, so the run ends in order.
    strand_services::greetd::configure(Some(strand_services::greetd::GreetdConfig {
        socket: None,
        server_uid: None,
        started: Some(std::sync::Arc::new(|| {
            // SAFETY: kill(2) on this process with a valid signal; every
            // thread blocks SIGTERM, so `signals` reads it.
            unsafe {
                libc::kill(libc::getpid(), libc::SIGTERM);
            }
        })),
    }));
    // The watcher, then the first load (a config broken at boot runs its
    // last good version), then the compiler worker for every later save.
    let (worker_tx, worker_rx) = calloop::channel::channel::<FromWorker>();
    let (compiler, boot) = Worker::spawn(dir, live::cache_dir(), worker_tx)?;
    if nothing_to_run(&boot) {
        log::warn!("{}: nothing to run yet: no .strand file", dir.display());
    }
    let drawn = drawn::Drawn::default();
    let mut live = Live {
        worker: Some(worker_rx),
        jobs: Some(compiler.jobs()),
        socket: ipc::socket_path(),
        buses: Some(strand_services::Buses::default()),
        icon_theme_switched: None,
        requests_to: None,
        events_to: None,
        own_writes: compiler.own_write_hook(),
        to_main: None,
        tokens: None,
        drawn: Some(drawn.clone()),
    };
    let (ping, ping_source) = calloop::ping::make_ping()?;
    let wake = ping.clone();
    let worker = TextWorker::spawn_with_waker(
        FontConfig::default(),
        Some(Box::new(move || {
            lock::faults::text_waker();
            ping.ping()
        })),
    )
    .map_err(DemoError::Text)?;
    let mut renderer = Renderer::try_new(TextBackend::Worker(worker)).map_err(DemoError::Io)?;
    renderer.set_first_frame_wait(FIRST_FRAME_TEXT_WAIT);
    renderer.set_quiet_frames(true);
    // (caret) A mock desktop is a test's or a headless shot's: a focused
    // input's caret holds steady there, so a screenshot taken a while
    // after the last key shows it whatever the blink's phase.
    if crate::mock::requested().is_some() {
        renderer.set_caret_blink(false);
    }
    #[cfg(feature = "gpu")]
    gpu::configure(&mut renderer);
    // (kept-size) A panel maps at the size it will need.
    let kept_file = kept::KeptFile::of(dir);
    renderer.set_kept_sizes(kept_file.load());
    // Apps, icons and fonts are caches their directories' changes
    // invalidate (design.md, "Change sources"): the watcher (on the
    // compiler worker) reports them; the renderer's caches are dropped on
    // this thread, the apps service is told directly.
    let (caches_tx, caches_rx) = calloop::channel::channel::<CacheKind>();
    let icons_tx = caches_tx.clone();
    // The config's `icons/` folder (set at the start of `run`): a file
    // added, removed or edited there invalidates the icons like a theme
    // change.
    let _ = compiler.jobs().send(Job::Caches {
        sources: live::cache_sources()
            .into_iter()
            .chain([live::config_icons_source(dir)])
            .collect(),
        changed: live::CacheSink(Box::new(move |kind| {
            let _ = caches_tx.send(cache_changed(kind));
        })),
    });
    // (M6) A local file an `image`, `svg` or `lottie` draws, saved: render
    // reads it again (`Renderer::assets_changed`), with no reload.
    let (assets_tx, assets_rx) = calloop::channel::channel::<Vec<PathBuf>>();
    let _ = compiler
        .jobs()
        .send(Job::Assets(live::AssetSink(Box::new(move |paths| {
            let _ = assets_tx.send(paths);
        }))));
    // The portal's icon theme switching (followed by the logic thread's
    // services) invalidates like an `index.theme` change.
    live.icon_theme_switched = Some(Switched(Box::new(move || {
        let _ = icons_tx.send(CacheKind::Icons);
    })));
    let (to_logic, from_main) = calloop::channel::channel::<ToLogic>();
    // (M5) The snapshot hop: main answers from its own state between
    // frames (`strand report`).
    let (to_main, from_logic) = calloop::channel::channel::<ToMain>();
    live.to_main = Some(to_main);
    // (M5) xdg-activation tokens: the services ask from the logic
    // thread, main asks the compositor and answers (`State::
    // activation_token`).
    let token_asks = TokenAsks::default();
    let (token_ping, token_rx) = calloop::ping::make_ping()?;
    live.tokens = Some(Tokens(token_source(token_asks.clone(), token_ping)));
    // (M4) The GPU thread's replies wake the loop; the loop pumps them
    // after every dispatch (`run/gpu.rs`).
    #[cfg(feature = "gpu")]
    let (gpu_ping, gpu_ping_source) = calloop::ping::make_ping()?;
    #[cfg(feature = "gpu")]
    let mut gpu = gpu::GpuHost::new(gpu_ping);
    let mut gpu_status = gpu::StatusForward::default();
    let takes_keyboard_back = matches!(
        strand_services::wm::detect(),
        Some(strand_services::wm::Backend::Sway { .. })
    );
    let mut host = Host::new(renderer, log.damage)
        .forwarding(to_logic.clone())
        .takes_keyboard_back(takes_keyboard_back)
        .waking(wake);
    host.kept_file = Some(kept_file);
    // (M4) Spectrum bands from the audio thread and window frames from
    // the compositor thread, for the visible spectra and thumbnails.
    let (feeds_tx, feeds_rx) = calloop::channel::channel::<feeds::Fed>();
    host.feeds = Some(feeds::Feeds::new(feeds_tx));
    let config = Config {
        takes_keyboard_back,
        ..Config::default()
    };
    let mut mgr = SurfaceManager::connect(host, config)?;
    let handle = mgr.loop_handle();
    handle
        .insert_source(ping_source, |_, _, state| crate::demo::text_ready(state))
        .map_err(|e| DemoError::Io(io::Error::other(e.error)))?;
    #[cfg(feature = "gpu")]
    handle
        .insert_source(gpu_ping_source, |_, _, _| {})
        .map_err(|e| DemoError::Io(io::Error::other(e.error)))?;
    handle
        .insert_source(caches_rx, |event, _, state| {
            if let Event::Msg(kind) = event {
                caches_changed(state, kind);
            }
        })
        .map_err(|e| DemoError::Io(io::Error::other(e.error)))?;
    handle
        .insert_source(assets_rx, |event, _, state| {
            if let Event::Msg(paths) = event {
                state.host_mut().renderer.assets_changed(&paths);
                crate::demo::text_ready(state);
            }
        })
        .map_err(|e| DemoError::Io(io::Error::other(e.error)))?;
    handle
        .insert_source(feeds_rx, |event, _, state| {
            if let Event::Msg(fed) = event {
                feeds::fed(state, fed);
            }
        })
        .map_err(|e| DemoError::Io(io::Error::other(e.error)))?;
    // `auth`'s unlocks reach the surface manager, which may then lock
    // (not under the mock, whose host has no `auth`).
    let mocked = crate::mock::requested().is_some();
    let mut guard = lock::Guard::wire(&handle, mgr.state_mut(), mocked)?;
    for why in lock::start_notices(mgr.state().session_lock_supported(), mocked) {
        log::warn!("{why}");
        let _ = to_logic.send(ToLogic::Notice(why.into()));
    }
    let signalled = Rc::new(Cell::new(false));
    let flag = Rc::clone(&signalled);
    handle
        .insert_source(
            Generic::new(signals, Interest::READ, Mode::Level),
            move |_, fd, _| {
                for sig in read_signals(fd.as_fd()) {
                    log::info!("signal {sig}: shutting down");
                    flag.set(true);
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| DemoError::Io(io::Error::other(e.error)))?;
    handle
        .insert_source(token_rx, move |_, _, state| {
            for ask in take_token_asks(&token_asks) {
                state.activation_token(SurfaceId(ask.surface), ask.serial, move |t| {
                    ask.answer.send(t)
                });
            }
        })
        .map_err(|e| DemoError::Io(io::Error::other(e.error)))?;
    let answer = to_logic.clone();
    handle
        .insert_source(from_logic, move |event, _, state| {
            match event {
                Event::Msg(ToMain::Snapshot {
                    kind: SnapshotKind::Report,
                    reply,
                }) => {
                    let data = crate::report::main_part(state);
                    let _ = answer.send(ToLogic::Snapshot(Snapshot {
                        reply,
                        data,
                        bundle: None,
                    }));
                }
                // (report) A glitch report: the diagnostics and main's
                // part, copied between frames.
                Event::Msg(ToMain::Snapshot {
                    kind: SnapshotKind::Bundle,
                    reply,
                }) => {
                    let data = crate::report::main_part(state);
                    let bundle = crate::report::bundle::main_bundle(state);
                    let _ = answer.send(ToLogic::Snapshot(Snapshot {
                        reply,
                        data,
                        bundle: Some(Box::new(bundle)),
                    }));
                }
                Event::Msg(ToMain::Recording(on)) => {
                    state
                        .host_mut()
                        .recorder
                        .set_on(on, strand_core::flight::now_ns());
                }
                Event::Msg(ToMain::Secret(on)) => {
                    state
                        .host_mut()
                        .recorder
                        .secret(strand_core::flight::now_ns(), on);
                }
                // (screens-focus) Logic names a monitor it heard of from
                // main: plugged in, or unplugged less than 30 s ago.
                Event::Msg(ToMain::FocusedScreen(id)) => {
                    let monitor = id.and_then(|id| {
                        state
                            .monitors()
                            .into_iter()
                            .chain(state.remembered_monitors())
                            .find(|m| m.id.as_str() == id)
                            .map(|m| m.id)
                    });
                    state.set_focused_monitor(monitor);
                }
                // (M5, S-inspect) Layouts, the outline, the flash and
                // pick mode.
                Event::Msg(msg) => crate::ipc::inspect::on_main(state, msg, &answer),
                Event::Closed => {}
            }
        })
        .map_err(|e| DemoError::Io(io::Error::other(e.error)))?;
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    let storage = storage(dir);
    compiler.register_own_writes(&storage);
    let logic = std::thread::Builder::new()
        .name("strand-logic".into())
        .spawn(move || logic(boot, storage, from_main, tx, live))?;
    let hung_up = Rc::new(Cell::new(false));
    let flag = Rc::clone(&hung_up);
    // A structural diff applied: the main thread trims once quiet too.
    let shaped = Rc::new(Cell::new(false));
    let shape = Rc::clone(&shaped);
    handle
        .insert_source(rx, move |event, _, state| match event {
            Event::Msg(diff) => {
                if structural(&diff) {
                    shape.set(true);
                }
                apply(state, diff);
                drawn.took();
            }
            Event::Closed => flag.set(true),
        })
        .map_err(|e| DemoError::Io(io::Error::other(e.error)))?;
    // The main thread's frees (frames, layouts, surfaces) are returned
    // to the system once it has been quiet a moment too ([`trim`]).
    let mut trimmer = Trimmer::default();
    let end = loop {
        let now = Instant::now();
        // While a lock is asked for or held, logic ending and the signals
        // leave it up with the built-in password field; the run ends
        // after the unlock.
        guard.check(
            mgr.state_mut(),
            now,
            hung_up.get(),
            signalled.get(),
            &to_logic,
        );
        // (M5) A lock asked for ends pick mode and the outline.
        crate::ipc::inspect::lock_guard(mgr.state_mut());
        let held = guard.holds(mgr.state());
        if let Some(why) = missing.as_ref().filter(|_| !held) {
            break End::Failed(DemoError::Config(why.clone()));
        }
        if signalled.get() && !held {
            break End::Done;
        }
        if hung_up.get() && !held {
            break End::LogicEnded;
        }
        if shaped.take() {
            trimmer.arm(now);
        }
        trimmer.run(now);
        trimmer.settle(now, mgr.state().host().renderer.in_motion());
        // (lockmon review) Stills from before a surface mapped go once
        // they are old.
        if let Some(f) = &mut mgr.state_mut().host_mut().feeds {
            f.prune(now);
        }
        let stills = mgr.state().host().feeds.as_ref().and_then(|f| f.wait(now));
        let wait = [trimmer.wait(now), guard.wait(now, mgr.state()), stills]
            .into_iter()
            .flatten()
            .min();
        // (M4) A GPU thread that is ending is joined at a short poll.
        #[cfg(feature = "gpu")]
        let wait = [wait, gpu.wait(&mgr.state().host().renderer)]
            .into_iter()
            .flatten()
            .min();
        match mgr.dispatch(wait) {
            Ok(()) => {}
            // (review) It may have closed this connection only (a client
            // that stopped reading for a while) and run on with the session
            // locked: a failure, so the supervisor starts strand again,
            // which takes the lock back with the built-in field. One that
            // did end leaves no session to start it in.
            Err(e) if connection_closed(&e) && guard.holds(mgr.state()) => {
                log::error!("the compositor closed the connection while locked: {e}");
                break End::Failed(e.into());
            }
            Err(e) if connection_closed(&e) => {
                log::info!("the compositor went away: {e}");
                break End::Done;
            }
            Err(e) => break End::Failed(e.into()),
        }
        // (m6-owner-fixes, B-d) The batch's events are in.
        mgr.state_mut().host_mut().settle_rebase();
        // (report) The lock's gap and the refresh periods.
        record::after_dispatch(mgr.state_mut());
        #[cfg(feature = "gpu")]
        gpu.pump(mgr.state_mut());
        gpu_status.send(&mgr.state().host().renderer, &to_logic);
    };
    // (M4) The GPU thread ends before `mgr` drops: a presented surface's
    // swapchain was made on the manager's display and `wl_surface`, and
    // the thread drops it as it ends. One that does not end in time (a
    // hung driver) keeps the connection: the manager is leaked, not
    // dropped under it, and the process exits soon after.
    #[cfg(feature = "gpu")]
    let gpu_left = !gpu.shutdown(GPU_SHUTDOWN);
    #[cfg(feature = "gpu")]
    if gpu_left {
        log::warn!(
            "GPU: the thread did not end within {} s; the Wayland connection is left open",
            GPU_SHUTDOWN.as_secs()
        );
        std::mem::forget(mgr);
    }
    let _ = to_logic.send(ToLogic::Shutdown);
    let limit = Instant::now() + LOGIC_SHUTDOWN;
    while !logic.is_finished() {
        if Instant::now() >= limit {
            exit_beside_thread(&Err(DemoError::Logic("did not end".into())));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let joined = logic.join();
    let compiler = within(limit, || compiler.join());
    match &compiler {
        Some(Err(_)) => log::error!("the compiler worker or the file watcher panicked"),
        None => log::error!("the compiler worker or the file watcher did not end"),
        Some(Ok(())) => {}
    }
    let result = match (end, joined) {
        (_, Err(_)) => Err(DemoError::Logic("panicked".into())),
        (End::Failed(e), _) => Err(e),
        (_, Ok(Err(e))) => Err(DemoError::Logic(e)),
        (End::LogicEnded, Ok(Ok(()))) => Err(DemoError::Logic("ended".into())),
        (End::Done, Ok(Ok(()))) => Ok(()),
    };
    #[cfg(feature = "gpu")]
    if gpu_left {
        exit_beside_thread(&result);
    }
    if compiler.is_none() {
        exit_beside_thread(&result);
    }
    result
}

/// (review) What `f` gives, on a thread of its own, or `None` when it has not
/// by `limit`: a config on a network folder that has gone holds whoever
/// reads it, and a strand that waits for good is not started again.
fn within<T: Send + 'static>(limit: Instant, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (done, told) = std::sync::mpsc::channel();
    let thread = std::thread::Builder::new().name("strand-ending".into());
    if let Err(e) = thread.spawn(move || done.send(f())) {
        log::warn!("no thread to end the compiler on: {e}");
    }
    told.recv_timeout(limit.saturating_duration_since(Instant::now()))
        .ok()
}

/// (gpu-first) Ends the process while the GPU thread is still running
/// (a driver still compiling the warm device's pipelines at a SIGTERM
/// soon after boot, or a hung one), once the logic thread has flushed
/// and ended, or while a hung logic thread is. A normal exit runs the C
/// library's exit handlers and the driver's static destructors
/// (lavapipe's LLVM) under that thread, which crashes the process;
/// `_exit` skips them. `strand run` is the only caller, and the process
/// ends right after it anyway.
fn exit_beside_thread(result: &Result<(), DemoError>) -> ! {
    use std::io::Write;
    if let Err(e) = result {
        crate::logging::to_stderr(&format!("strand run: {e}\n"));
    }
    log::logger().flush();
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    // SAFETY: `_exit` only ends the process; nothing after it runs, and
    // every thread whose work must reach the disk (logic, compiler) has
    // been joined above, or will not end.
    unsafe { libc::_exit(i32::from(result.is_err())) }
}

#[cfg(test)]
pub(crate) mod tests;
