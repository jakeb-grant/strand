//! The render thread's entry point: applies scene diffs, keeps text layouts
//! flowing, diffs damage and implements [`Painter`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use strand_scene::time::Instant;

use strand_scene::{
    Damage, LogicalPoint, LogicalSize, NodeId, NodeKind, Prop, PropValue, Scale, Size,
    SurfaceChange, SurfaceId, SurfaceSpec,
};
use strand_text::TextKey;

use crate::anim::Animator;
use crate::flatten::{Extras, Flattened, HitBox, NodeRecord};
use crate::layout::{Boxes, ScrollState};
use crate::raster::{AtlasMirror, Raster};
use crate::tree::SceneTree;

mod apply;
mod assets;
#[cfg(feature = "gpu")]
pub(crate) mod backend;

mod facts;
mod feed;
mod frame;
mod layout_pass;
mod lists;
mod lock_settle;
mod pointer;
mod pose;
#[cfg(feature = "eval-hooks")]
mod probe;
mod specs;
mod summary;
mod surfaces;
mod swap;
mod text;
mod tooltip;
mod wake;

#[cfg(feature = "gpu")]
pub use backend::{GPU_WAIT, HAND_OFF_MOST};

pub use feed::{FeedDemand, FeedKind, THUMBNAIL_STEP};
pub use frame::PaintTimes;
pub use lists::{ListFrames, ScrollInput, ScrollKind, ScrollMove};
pub use lock_settle::LockSettle;
pub use specs::resize_share;
pub use summary::FrameSummary;
pub use text::TextBackend;
use text::{TextSlot, TextState};
use tooltip::Tooltip;
use wake::LoopWaker;

/// How many past frames' damage is kept for buffer-age widening. A buffer
/// older than this is repainted in full.
pub const DAMAGE_HISTORY: usize = 4;

/// How long a newly configured surface waits for its text before its first
/// frame (see [`Renderer::frame_deadline`]).
pub const FIRST_FRAME_TEXT_WAIT: Duration = Duration::from_millis(50);

/// (picture-swap) How long an `image` that replaces another waits for its
/// decode, the old one standing meanwhile. A 1440p JPEG for two sizes of
/// screen takes about 150 ms; past this it comes in as it is.
pub const PICTURE_SWAP_WAIT: Duration = Duration::from_secs(1);

/// How long a painted surface holds a frame that would show a text with
/// no glyphs yet (a node just added: no layout at any scale or width to
/// stand in): about one refresh at 60 Hz. Shaping takes about a
/// millisecond, so the frame usually goes out with its text instead of
/// one refresh later; past this the frame is painted without it (see
/// [`Renderer::frame_deadline`]).
pub const NEW_TEXT_WAIT: Duration = Duration::from_millis(16);

/// How long laying out a frame waits for the text worker to shape a
/// text that has no layout at any scale or width yet (a node just
/// added), before laying it out without it instead (it takes no room of
/// its own until it arrives; a list's row's by an estimate of its width,
/// its length in ems): about a third of a refresh at 60 Hz. Shaping a
/// label takes well under a millisecond, so the frame is laid out with
/// its shaped size, and nothing beside it moves a frame later (an icon
/// font's ligature, `battery_5_bar`, is one glyph but thirteen
/// characters; owner-testing.md bug 14). Only the worker is waited for,
/// never logic; a worker slower than this (a font family's first load)
/// costs the frame no more, and what is beside the text moves once, to
/// where it ends, when it arrives (decisions.md late-text-dip).
pub const ESTIMATE_WAIT: Duration = Duration::from_millis(5);

/// A surface that painted a frame this recently is in motion (an
/// animation, a stream of changes: two refreshes at 60 Hz). It never
/// holds a frame for new text: it paints at once (after laying out waits
/// up to [`ESTIMATE_WAIT`] for the worker) and glyphs the worker has not
/// shaped by then follow a frame later, so nothing else on it stalls (design.md: the renderer
/// never waits). The springs that land in M2 replace this with their own
/// in-flight state (decisions.md, wave2-exit).
pub const BUSY_WINDOW: Duration = Duration::from_millis(34);

/// How often a layout that came back incomplete (no atlas room) is asked
/// for again before waiting for other text to change or go.
pub const MAX_TEXT_RETRIES: u8 = 2;

/// How long `strand run` holds a frame for logic's answer to a container
/// query whose size changed (`when self.width < 300`): logic answers in
/// well under a millisecond, so the frame shows the settled variant; a
/// logic thread that is busy costs at most this.
pub const QUERY_WAIT: Duration = Duration::from_millis(30);

/// How long a content-sized surface holds a frame after its size changed
/// (its content grew or its text arrived) for the compositor's configure
/// at the new size: one round trip. Painting meanwhile would show a frame
/// at the old size, then the new one (a one-frame size pop).
pub const RESIZE_WAIT: Duration = Duration::from_millis(50);

/// (lock-4k) The most a lock surface's first frame waits for its text,
/// whatever the first-frame wait (`Renderer::set_first_frame_wait`), and
/// other surfaces' paints never move it (`Renderer::pause_holds`). A
/// compositor's timer for its dead-lock screen starts at the lock request
/// (Hyprland's `misc:lockdead_screen_delay`, a second) and an output with
/// no lock surface mapped by then shows it: a warm text worker answers
/// well inside this (a lock's first frames take 7 to 41 ms in the lock
/// VM), and a cold one's first lock costs at most a tenth of that second,
/// its text a frame later.
pub const LOCK_FIRST_FRAME_TEXT_WAIT: Duration = Duration::from_millis(100);

/// How far other surfaces' paints may move a first-frame or size hold
/// on in all (`Renderer::pause_holds`): a hold whose configure never
/// matches (a compositor clamping the size) still runs out while
/// another surface animates back to back.
pub(crate) const MAX_HOLD_PAUSE: Duration = Duration::from_secs(1);

/// How long an exit pose waits for frames: an exit older than this on a
/// surface no paint sampled for as long (its output asleep or covered,
/// so no frame callback comes) ends at once, so removed subtrees
/// and closing surfaces never pile up. Any exit ends after
/// `MAX_MOTION` plus this.
pub const EXIT_STALL: Duration = Duration::from_secs(1);

/// Ghosts (removed nodes playing their exit pose) one parent keeps at
/// most: a new one ends the oldest's exit.
pub const MAX_GHOSTS_PER_PARENT: usize = 8;

#[derive(Debug)]
struct SurfaceState {
    root: NodeId,
    size: Size,
    scale: Scale,
    /// The scale this surface showed before its last rescale. Its text
    /// layouts are kept (drawn resampled) until every text on the surface
    /// has a layout at the new scale; then it is pruned.
    prev_scale: Option<Scale>,
    records: BTreeMap<NodeId, NodeRecord>,
    /// (dock-drag) The last frame's paint order (`Flattened::order`).
    order: Vec<NodeId>,
    /// Damage of the most recent frames, newest first.
    history: VecDeque<Damage>,
    /// False until the first paint, and after size or scale changes.
    valid: bool,
    /// Painted at least once since it was attached.
    painted: bool,
    /// Until when the first frame waits for text being shaped (set when
    /// the surface is first configured).
    wait_until: Option<Instant>,
    /// How far other surfaces' paints have moved `wait_until` on (at
    /// most [`MAX_HOLD_PAUSE`]).
    wait_paused: Duration,
    /// The current frame's estimate wait (`Renderer::await_unmeasured`):
    /// set at its first wait, cleared when the frame is painted.
    text_deadline: Option<Instant>,
    /// Some text on the surface is being shaped and has no layout for
    /// the surface's own scale and width yet.
    awaiting_text: bool,
    /// (lock-4k) Since when its first frame has been held for text
    /// (`awaiting_text` within its first-frame wait), for a lock's log.
    text_held_since: Option<Instant>,
    /// (lock-4k) When the text that held it came (`awaiting_text` turned
    /// false while held), so the log can tell that from a hold that ran
    /// out.
    text_came: Option<Instant>,
    /// Until when a painted surface holds a frame for text with no layout
    /// at all (a new node): set when such text shows up, cleared when
    /// none is left.
    new_text_until: Option<Instant>,
    /// When it last painted a frame (see [`BUSY_WINDOW`]).
    painted_at: Option<Instant>,
    /// (audit-exit-sampled) When a paint last sampled its motions,
    /// whether or not it drew anything: a delegated pose's frames damage
    /// nothing but play it. What ends an exit no frame samples
    /// ([`EXIT_STALL`]) reads this, not `painted_at`.
    sampled_at: Option<Instant>,
    dirty: bool,
    /// Fully opaque part of the last painted frame.
    opaque: Damage,
    /// Presentation time of the last painted frame (springs sample it
    /// from M2).
    time: Duration,
    /// The flattened scene for the current state, reused by `paint` after
    /// `update`; `None` once anything it depends on changes.
    cache: Option<Flattened>,
    /// (M4) The pose the last painted frame took out of the root
    /// (`Flattened::pose`), which the surface manager sets with that
    /// frame's commit ([`Renderer::delegated_pose`]). Kept apart from
    /// `cache`: what a frame's end invalidates for the next frame (a
    /// closing surface's exit ending drops its kept content) does not
    /// change the pose of the frame just painted (owner-testing.md
    /// bug 7).
    posed: Option<strand_scene::SurfacePose>,
    /// (eval-r3) The blur and input regions of the last painted frame,
    /// kept apart from `cache` for the same reason as `posed`: the
    /// surface manager asks for them after the paint, when the frame's
    /// end (an exit finishing, its ghost unmounting) has already dropped
    /// the cache for the next frame, and they must be the regions of the
    /// buffer just painted.
    painted_regions: Option<PaintedRegions>,
    /// The text slots the last flatten wanted.
    wanted: Vec<TextSlot>,
    /// The last layout pass, reused until something layout reads changes.
    boxes: Option<Boxes>,
    /// Something layout reads changed since `boxes` was computed.
    layout_dirty: bool,
    /// Hit shapes of the last painted frame, in paint order.
    hits: Vec<HitBox>,
    /// (still-pointer) `hits` moved since [`Renderer::take_hits_moved`],
    /// with the pointer on this surface.
    hits_moved: bool,
    /// A layout pass changed the size of a node a container query reads:
    /// the frame waits for logic to have seen fact batch `.0` (its
    /// answer, see [`SceneDiff::layout_seen`]) or until `.1`.
    query_hold: Option<(u64, Instant)>,
    /// A frame was held for a query since the last paint: at most one
    /// hold (one extra pass) per frame.
    query_held: bool,
    /// How far shadows reach past the root's box (from its spec).
    overhang: strand_scene::Insets,
    /// A content-sized surface whose spec asks for another size than it
    /// is configured at: the buffer size it waits for, and until when.
    size_hold: Option<(LogicalSize, Instant)>,
    /// (growth) A content-sized surface whose spec asks for a larger
    /// buffer than it has, painted before that configure comes: its box
    /// keeps the buffer's size and what it holds keeps its layout at
    /// rest, cut by it (`Renderer::lay_out_stepped`). Each size asked for
    /// awaits at most once (`awaited`): one the compositor configured at
    /// another size fills the buffer it has.
    awaits: bool,
    /// The last size it awaited.
    awaited: Option<LogicalSize>,
    /// How far other surfaces' paints have moved `size_hold` on (at most
    /// [`MAX_HOLD_PAUSE`]).
    size_paused: Duration,
    /// Something on it is moving (a spring, a pose, a glide): it wants
    /// frames until everything settles.
    animating: bool,
    /// Size springs are moving: the next frame lays out again (only the
    /// subtrees under their nearest size-stable ancestors).
    anim_layout: bool,
    /// (wave-cost) The last pass of [`Renderer::lay_out`] changed a box
    /// (or there was none).
    boxes_moved: bool,
    /// (wave-cost) This frame is laid out already ([`Renderer::kept_scene`]).
    laid_now: bool,
    /// (wave-cost) No frame before this one can show anything: only size
    /// springs move, and they will not have moved a visible step until
    /// then ([`Renderer::plan_quiet`]).
    quiet_until: Option<Instant>,
    /// (wave-cost) The last frame skipped frames: its gap is no frame
    /// period ([`crate::clock::Clocks::frame_after_gap`]).
    quiet_gap: bool,
    /// Parents whose children changed (created, removed, moved, a
    /// layout length snapped): the next layout pass glides their
    /// children from where they were (FLIP). `flip_all`: every node
    /// (a token swap).
    flip: HashSet<NodeId>,
    flip_all: bool,
    /// (owner-testing.md bug 24) The parents of the last structural
    /// change's FLIP (and `flip_all`), kept while text that change
    /// mounted is still being shaped: a layout pass that a text's
    /// arrival causes glides what it moves in them from where it was
    /// drawn too, so a box laid out without the text (or, before
    /// late-text-dip, by its estimate: a ligature's name wrapped into ten
    /// lines) and then by the shaped size does not carry that pass's
    /// offset into its glide. Cleared once every
    /// text on the surface is shaped.
    flip_open: Option<(HashSet<NodeId>, bool)>,
    /// (eval-coverage) Whether a frame painted since `flip_open` last
    /// took a structural change, and whether every text was shaped at
    /// the last flatten: the scope closes once both hold, so a pass that
    /// lays the surface out at the size the change made it ask for (a
    /// content-sized panel configured taller before the change's first
    /// frame) glides what it moves too.
    flip_drawn: bool,
    flip_settled: bool,
    /// (eval-coverage) The frame its last layout pass laid it out in
    /// (its buffer, less the overhang): a pass in another one was resized.
    laid_frame: Option<strand_scene::LogicalRect>,
    /// (bottom-osd-shrink) Its buffer's logical size at that pass.
    laid_size: Option<strand_scene::LogicalSize>,
    /// (launcher-flip-pass) The boxes the last frame drew, with the
    /// buffer's logical size they were laid out in: kept by the first
    /// layout pass after a paint (the boxes it replaced), cleared by each
    /// paint. What a pass laid out since was never drawn: a FLIP measures
    /// from these, and its clip rule reads what the clips showed in them.
    drawn_boxes: Option<(
        HashMap<NodeId, strand_scene::LogicalRect>,
        Option<strand_scene::LogicalSize>,
    )>,
    /// (launcher-flip-pass) Per node, the shift the FLIP passes laid out
    /// since the last frame gave it, and the axes they glided it on:
    /// `Some` once one ran. A later pass before the next frame glides on
    /// from that pass's boxes, which are drawn off by these. Cleared by
    /// each paint.
    flip_shifts: Option<HashMap<NodeId, layout_pass::Glided>>,
    /// A text layout for it arrived since its last layout pass.
    text_arrived: bool,
    /// Nodes first laid out since it last painted, while `flip_open`:
    /// never drawn, so a later pass's glide does not start them where
    /// an earlier pass of the same frame put them. (late-text-dip) A
    /// paint keeps those it drew nothing of (a text still being shaped,
    /// a box laid out empty), so the frame its text arrives in does not
    /// glide them from there either.
    unpainted: HashSet<NodeId>,
    /// (growth) A content-sized surface whose content's size may have
    /// stepped in a pass where size springs it holds waited to start (a
    /// preview): the first pass they have started in measures it, so the
    /// step is the one they do not spring.
    step_due: bool,
    /// (growth) A step started in the pass being laid out: its FLIP
    /// compares what it moved where it was drawn.
    step_started: bool,
    /// (growth) The boxes of the pass that started a step, laid out with
    /// its box where the last frame drew it: what its FLIP compares, so
    /// what the step's first frame moves is not taken for a change's.
    step_flip: Option<HashMap<NodeId, strand_scene::LogicalRect>>,
    /// Presentation time of the last frame it painted.
    painted_time: Option<Duration>,
    /// Nodes with motion state its last fresh frame drew. With
    /// `records`, what it shows: a node another surface showing the same
    /// root (`screens: all`) does not draw keeps its motions while this
    /// one still does.
    drawn: HashSet<NodeId>,
}

/// (eval-r3) What a painted frame asks the compositor for, besides its
/// opaque region and pose (see `SurfaceState::painted_regions`).
#[derive(Clone, Debug, Default)]
struct PaintedRegions {
    blur: Vec<strand_scene::BlurRegion>,
    input: Vec<strand_scene::LogicalRect>,
    root_paints: bool,
    /// (growth) A content-sized surface's box drawn inside its buffer
    /// short of filling it ([`Renderer::placed_root`]): where it takes
    /// the pointer.
    placed: Option<strand_scene::LogicalRect>,
}

impl SurfaceState {
    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.cache = None;
        self.quiet_until = None;
    }

    /// (wave-cost) A size that stays inside a box of fixed size changed:
    /// its next frame lays that box out again, and keeps the scene if no
    /// box moved ([`Renderer::kept_scene`]).
    fn mark_sized(&mut self) {
        self.dirty = true;
        self.anim_layout = true;
        self.quiet_until = None;
    }

    /// Something layout reads changed: lay out again before painting.
    fn mark_layout(&mut self) {
        self.mark_dirty();
        self.layout_dirty = true;
    }

    /// Holds the next frame for logic's answer to fact batch `seq` (a
    /// container query's size changed), once per frame, and only on a
    /// surface that is idle: one in motion (a size animating) paints on,
    /// and the answer lands a frame later, so logic never sits on the
    /// path of an animation (design.md: the renderer never waits).
    fn hold_for_query(&mut self, seq: u64, wait: Duration, window: Duration) {
        let now = Instant::now();
        let idle = self
            .painted_at
            .is_none_or(|t| now.saturating_duration_since(t) >= window);
        if !wait.is_zero() && !self.query_held && idle {
            self.query_hold = Some((seq, now + wait));
            self.query_held = true;
        }
    }

    /// The width its box has in the buffer the compositor configured, in
    /// logical pixels (`None`: not configured yet).
    fn given_width(&self) -> Option<f32> {
        let o = self.overhang;
        (self.size != Size::default())
            .then(|| self.scale.logical_size(self.size).w - o.left - o.right)
    }

    /// Takes a new size and scale; returns true if the scale changed.
    fn resize(&mut self, size: Size, scale: Scale) -> bool {
        if self.size == size && self.scale == scale {
            return false;
        }
        let rescaled = self.scale != scale;
        if rescaled && self.size != Size::default() && self.prev_scale.is_none() {
            self.prev_scale = Some(self.scale);
        }
        self.size = size;
        self.scale = scale;
        self.valid = false;
        self.mark_layout();
        rescaled
    }
}

/// Retained scene, damage tracking and painting for every surface.
#[derive(Debug)]
pub struct Renderer {
    tree: SceneTree,
    surfaces: BTreeMap<SurfaceId, SurfaceState>,
    text: TextBackend,
    /// Text per node, scale and line box width: a node shown on outputs of
    /// different scales or widths keeps one layout for each.
    texts: HashMap<TextSlot, TextState>,
    pending: HashMap<TextKey, TextSlot>,
    next_key: u64,
    /// Scales text was requested at whose atlases may still exist.
    text_scales: BTreeSet<Scale>,
    atlas: AtlasMirror,
    raster: Raster,
    last_damage: HashMap<SurfaceId, Damage>,
    /// Resolved spec of every surface-kind node, as of the last `apply`.
    specs: BTreeMap<NodeId, SurfaceSpec>,
    surface_changes: Vec<(NodeId, SurfaceChange)>,
    first_frame_wait: Duration,
    /// (wave-cost) A host whose loop keeps real time: frames that cannot
    /// show anything are not asked for ([`Renderer::set_quiet_frames`]).
    quiet_frames: bool,
    /// (wave-cost) Where `QUIET_GRID` counts from.
    quiet_epoch: Instant,
    /// (wave-cost) [`Renderer::flattens`].
    flattens: u64,
    new_text_wait: Duration,
    estimate_wait: Duration,
    estimate_waits: u64,
    /// Estimate waits opened: one a surface's frame (see
    /// [`Renderer::estimate_windows`]).
    estimate_windows: u64,
    estimate_waited: Duration,
    busy_window: Duration,
    /// (owner-testing.md bug 9) Per surface node whose sizes spring:
    /// the shadows' reach its overhang keeps until they settle.
    held_reach: HashMap<NodeId, strand_scene::Insets>,
    /// Scroll offsets and list row heights, by `scroll`/`list` node.
    scrolls: HashMap<NodeId, ScrollState>,
    /// (M4) List windows asked of logic, touchpad scrolls, gap stats
    /// (`lists.rs`).
    lists: lists::Lists,
    /// Layout passes run (tests: paint-only changes run none).
    layout_passes: u64,
    /// Where the last paint spent its time.
    paint_times: PaintTimes,
    /// (perf-bench) Time spent laying out so far ([`PaintTimes::layout`]
    /// is this frame's share).
    layout_spent: Duration,
    /// Laid-out sizes not yet handed to logic (`self.width`), and the
    /// last size each surface laid a watched node out at (a node shown on
    /// two surfaces of different sizes reports a change of either, never
    /// flip-flops between them).
    facts: Vec<(NodeId, strand_scene::LogicalRect)>,
    facts_sent: HashMap<(SurfaceId, NodeId), strand_scene::LogicalRect>,
    /// (flex) The pointer over the nodes logic reads `pointer` of
    /// (`pointer.rs`).
    pointing: pointer::Pointing,
    /// (M6) A surface was placed since facts were last taken: the
    /// popups' own boxes are reported then, once every surface moved
    /// with it is placed too ([`Renderer::take_layout_facts`]).
    placed_dirty: bool,
    /// Fact batches handed out ([`Renderer::layout_seq`]).
    facts_seq: u64,
    /// How long a frame waits for logic's answer to a container query
    /// (zero: never; no logic thread offline).
    query_wait: Duration,
    /// Text slots content sizing of surfaces asks for (kept by pruning).
    spec_wanted: HashMap<NodeId, Vec<TextSlot>>,
    /// Surface nodes whose content size or overhang may have changed.
    spec_dirty: BTreeSet<NodeId>,
    /// Surface nodes sized by their content (as of the last refresh),
    /// with the axes it sizes (width, height).
    content_sized: BTreeMap<NodeId, (bool, bool)>,
    /// How long a content-sized surface holds a frame for the configure
    /// at its new size (zero: never; offline there is no compositor).
    resize_wait: Duration,
    /// The logical size of the output each surface is on, when known: a
    /// content-sized surface is never larger (see [`Renderer::set_surface_bounds`]).
    bounds: HashMap<SurfaceId, LogicalSize>,
    /// (window) The axes on which the compositor's last configure of a
    /// `window` root gave it a size (tiled, maximized, resized by hand):
    /// there it fills what it was given, asks for nothing and springs
    /// nothing ([`Renderer::set_window_sized`]).
    window_sized: HashMap<NodeId, (bool, bool)>,
    /// (window-edge) `window` roots the compositor frames (tiled,
    /// maximized or fullscreen): their buffer is their box, with no
    /// shadow overhang ([`Renderer::set_window_framed`]).
    window_framed: HashSet<NodeId>,
    /// (window) Window roots the compositor stopped sizing on an axis:
    /// the next step of their box is taken at once (the compositor
    /// configured their own size already), not sprung from its size.
    window_let_go: HashSet<NodeId>,
    /// Every spring, pose and glide.
    anim: Animator,
    /// `reduced_motion` as the host set it ([`Renderer::set_reduced_motion`]).
    reduced_motion: bool,
    /// Surfaces whose closing pose finished: their spec reports them
    /// closed until they open again.
    closed: HashSet<NodeId>,
    /// (launcher-reopen) Surface nodes that painted a frame: opened
    /// again, what they kept while closed enters again.
    was_shown: HashSet<NodeId>,
    /// Content-sized surface nodes whose spec was held at a larger size
    /// than their content while something on them moved: they shrink
    /// once nothing does (see [`Renderer::release_holds`]).
    held: BTreeSet<NodeId>,
    /// (centred-surface) Roots whose surface spans the output on the axis
    /// it is centred on: laid out at their content's size inside it, for
    /// good (`held` is a shrink still to come).
    spanned: BTreeSet<NodeId>,
    /// (kept-size) The largest size each panel's namespace has had.
    kept: BTreeMap<String, (f32, f32)>,
    /// A kept size grew since [`Renderer::take_kept_sizes`].
    kept_changed: bool,
    /// (shadow-buffer) Surface nodes whose overhang is held past their
    /// shadows' reach at rest while a shadow on them springs: they
    /// shrink to it once their shadows settle (see
    /// [`Renderer::hold_shadow_reach`]).
    shadow_held: BTreeSet<NodeId>,
    /// (shadow-buffer) Per panel or OSD surface node: the room its buffer
    /// keeps past its box for shadows and fillets, and (moves painted) for
    /// its own moves, before its edges cap it; each only grows, until a
    /// reload (see [`Renderer::reserve_reach`]).
    reserved: HashMap<NodeId, (strand_scene::Insets, strand_scene::Insets)>,
    /// See [`EXIT_STALL`].
    exit_stall: Duration,
    /// Content logic removed from a surface playing its closing pose (a
    /// popup unmounts its content when it closes), by surface node: kept
    /// as ghosts, drawn at rest, until the surface closes or opens again.
    closing_content: BTreeMap<NodeId, Vec<NodeId>>,
    /// (panel-exit) Surface nodes with no closing pose of their own that
    /// stay up while what they hold leaves ([`Renderer::leave_by_content`]),
    /// until they close or open again.
    leaving: BTreeSet<NodeId>,
    /// (lock-int) Lock nodes that closed after their exit played and have
    /// not opened since, each with the surfaces that have drawn its
    /// settled frame since: the exit's end, what has an `exit` pose gone
    /// and what has none (the still) drawn as it was. Such a surface
    /// paints nothing more until it goes ([`Renderer::lock_frozen`]), and
    /// what the lock kept for its exit stays mounted while a surface
    /// shows it, so a frame one must draw (a new size, a renewed surface,
    /// anything that makes it repaint in full) is that end too, never the
    /// lock's background alone. It lasts until the lock opens again or
    /// the lock session ends ([`Renderer::lock_session_ended`]).
    lock_settled: BTreeMap<NodeId, BTreeSet<SurfaceId>>,
    /// (lock-int) Surfaces whose next painted frame settles them before
    /// a lock's stills ([`Renderer::settle_for_lock`]).
    lock_settle: BTreeSet<SurfaceId>,
    /// Surface nodes the diff being applied closes (`open: false`).
    closing_now: BTreeSet<NodeId>,
    /// Nodes the diff being applied creates on a surface not shown: if
    /// the same diff opens that surface (the first toast and `open:
    /// shown.len > 0`), they play their `enter` pose on its first frame.
    born: Vec<NodeId>,
    /// Surface nodes that opened (reported closed, then open) and have
    /// not painted a clocked frame yet: nodes created under them in the
    /// meantime (a second toast in the configure round trip) enter too.
    opening: BTreeSet<NodeId>,
    /// Nodes laid out by the last layout step (tests: a size spring lays
    /// out only the subtree under its nearest size-stable ancestor).
    laid_out_nodes: usize,
    /// Theme swaps: palette roots in flight, crossfades (`swap.rs`).
    swap: swap::Swap,
    /// What flattening reads besides the tree (compositor blur, widget
    /// state, images).
    extras: Extras,
    /// The tooltip waiting to show or shown (`tooltip: expr`).
    tooltip: Option<Tooltip>,
    tooltip_delay: Duration,
    /// (M6) When the host's input router wants its next tick
    /// ([`Renderer::set_input_wake`]).
    input_wake: Option<Instant>,
    /// Tooltips shown so far (their overlay ids' generation).
    tooltip_seq: u32,
    /// Wakes the render loop from another thread (the text worker's
    /// waker), so a tooltip shows when its delay ends.
    waker: Option<LoopWaker>,
    /// One timer thread for the render loop's own wakes (a tooltip's
    /// delay, a stalled exit's end: [`Renderer::next_wake`]), re-armed
    /// with the earliest due time and cancelled with `None` (started on
    /// first use).
    timer: Option<std::sync::mpsc::Sender<Option<Instant>>>,
    /// The due time last sent to `timer`.
    timer_due: Option<Instant>,
    /// (M4) Per-surface clocks: nodes reading time each surface drew.
    clocks: crate::clock::Clocks,
    /// (M5, S-inspect) The highlight and damage flash asked for
    /// (`crate::inspect`).
    pub(crate) inspect: crate::inspect::Inspect,
    /// (M5, S-tools) Frame timing for `frame_summary` (`summary.rs`).
    frame_stats: summary::FrameStats,
    /// The time the renderer's own timers read in place of the wall
    /// clock ([`Renderer::set_now`]): a host on a virtual clock's.
    clock: Option<Instant>,
    /// Layouts inline shaping delivered at once since the last
    /// [`Renderer::take_inline_shaped`].
    inline_shaped: u32,
    /// (M4) The GPU backend: promotion, the device, lowering, passes.
    #[cfg(feature = "gpu")]
    gpu: backend::GpuState,
    /// (eval-sandbox) The frame trace and the text hold
    /// (`crate::probe`).
    #[cfg(feature = "eval-hooks")]
    probe: crate::probe::Probe,
}

/// Starts the image worker, waking the render loop through `waker`.
fn spawn_images(waker: Option<strand_text::Waker>) -> std::io::Result<crate::image::ImageWorker> {
    crate::image::ImageWorker::spawn(crate::image::IconTheme::system(), waker)
}

/// The image backend for `text`: with a text worker, images decode on a
/// worker of their own (`spawn`) that wakes the render loop through the
/// same waker; one that cannot start leaves them inline, with its error.
fn image_backend(
    text: &TextBackend,
    spawn: impl FnOnce(Option<strand_text::Waker>) -> std::io::Result<crate::image::ImageWorker>,
) -> (crate::image::ImageBackend, Option<std::io::Error>) {
    let inline = || crate::image::ImageBackend::Inline(crate::image::IconTheme::system());
    match text {
        TextBackend::Worker(w) => match spawn(w.waker()) {
            Ok(worker) => (crate::image::ImageBackend::Worker(worker), None),
            Err(e) => (inline(), Some(e)),
        },
        TextBackend::Inline(_) => (inline(), None),
    }
}

/// How long the pointer rests on a node before its `tooltip` shows.
pub const TOOLTIP_DELAY: Duration = Duration::from_millis(600);

impl Renderer {
    /// A renderer for tests and offline tools: with a text worker, one
    /// whose image worker could not start decodes inline on the render
    /// thread. The shell uses [`Renderer::try_new`], which refuses
    /// instead.
    pub fn new(text: TextBackend) -> Self {
        let (images, _) = image_backend(&text, spawn_images);
        Self::with_images(text, images)
    }

    /// [`Renderer::new`] for the shell: with a text worker, an image
    /// worker that cannot start is an error, as the text worker's is,
    /// since file reads and decodes must stay off the render thread.
    pub fn try_new(text: TextBackend) -> std::io::Result<Self> {
        match image_backend(&text, spawn_images) {
            (_, Some(e)) => Err(e),
            (images, None) => Ok(Self::with_images(text, images)),
        }
    }

    fn with_images(text: TextBackend, images: crate::image::ImageBackend) -> Self {
        let extras = Extras {
            images: crate::image::ImageStore::new(images),
            ..Extras::default()
        };
        let waker = match &text {
            TextBackend::Worker(w) => w
                .waker()
                .map(|w| LoopWaker(Arc::new(std::sync::Mutex::new(w)))),
            TextBackend::Inline(_) => None,
        };
        Self {
            tree: SceneTree::new(),
            surfaces: BTreeMap::new(),
            text,
            texts: HashMap::new(),
            pending: HashMap::new(),
            next_key: 1,
            text_scales: BTreeSet::new(),
            atlas: AtlasMirror::default(),
            raster: Raster::default(),
            last_damage: HashMap::new(),
            specs: BTreeMap::new(),
            surface_changes: Vec::new(),
            first_frame_wait: FIRST_FRAME_TEXT_WAIT,
            quiet_frames: false,
            quiet_epoch: Instant::now(),
            flattens: 0,
            new_text_wait: NEW_TEXT_WAIT,
            estimate_wait: ESTIMATE_WAIT,
            estimate_waited: Duration::ZERO,
            estimate_waits: 0,
            estimate_windows: 0,
            busy_window: BUSY_WINDOW,
            held_reach: HashMap::new(),
            scrolls: HashMap::new(),
            lists: lists::Lists::default(),
            layout_passes: 0,
            paint_times: PaintTimes::default(),
            layout_spent: Duration::ZERO,
            facts: Vec::new(),
            facts_sent: HashMap::new(),
            pointing: Default::default(),
            placed_dirty: false,
            facts_seq: 0,
            query_wait: Duration::ZERO,
            spec_wanted: HashMap::new(),
            spec_dirty: BTreeSet::new(),
            content_sized: BTreeMap::new(),
            bounds: HashMap::new(),
            window_sized: HashMap::new(),
            window_framed: HashSet::new(),
            window_let_go: HashSet::new(),
            resize_wait: Duration::ZERO,
            anim: Animator::default(),
            reduced_motion: false,
            closed: HashSet::new(),
            was_shown: HashSet::new(),
            held: BTreeSet::new(),
            spanned: BTreeSet::new(),
            kept: BTreeMap::new(),
            kept_changed: false,
            shadow_held: BTreeSet::new(),
            reserved: HashMap::new(),
            exit_stall: EXIT_STALL,
            closing_content: BTreeMap::new(),
            leaving: BTreeSet::new(),
            lock_settled: BTreeMap::new(),
            lock_settle: BTreeSet::new(),
            closing_now: BTreeSet::new(),
            born: Vec::new(),
            opening: BTreeSet::new(),
            laid_out_nodes: 0,
            swap: swap::Swap::default(),
            extras,
            tooltip: None,
            tooltip_delay: TOOLTIP_DELAY,
            input_wake: None,
            tooltip_seq: 0,
            timer: None,
            timer_due: None,
            waker,
            clocks: crate::clock::Clocks::default(),
            inspect: Default::default(),
            frame_stats: Default::default(),
            clock: None,
            inline_shaped: 0,
            #[cfg(feature = "gpu")]
            gpu: backend::GpuState::default(),
            #[cfg(feature = "eval-hooks")]
            probe: Default::default(),
        }
    }

    /// How long a cached shadow or gradient nothing draws lives
    /// (30 s; tests shorten it).
    pub fn set_paint_cache_idle(&mut self, idle: Duration) {
        self.raster.set_idle_free(idle);
    }

    /// (M4) The offscreen group cache: bytes kept, groups drawn so far,
    /// and groups kept (`crate::offscreen`).
    pub fn offscreen_cache(&self) -> (usize, u64, usize) {
        let o = self.raster.offscreen();
        (o.bytes(), o.builds(), o.len())
    }

    /// (m6-owner-fixes, owner-testing.md bug 17) Turns the CPU raster's
    /// fade layers on (the default) or off: an opacity group whose content
    /// only moves is rastered once and composited at its opacity
    /// (`crate::offscreen`'s `fade`). Off, every frame rasters it whole
    /// (tests compare the two).
    pub fn set_fade_layers(&mut self, on: bool) {
        self.raster.set_fade_layers(on);
    }

    /// (m6-owner-fixes, bug 17) Fade layers built so far, and groups
    /// drawn from one (built or reused).
    pub fn fade_layers(&self) -> (u64, u64) {
        let o = self.raster.offscreen();
        (o.fade_builds(), o.fade_draws())
    }

    /// (shadow-redraw) Fade layers rastered uncached so far, only where
    /// their frame repainted (a layered group whose layer is neither
    /// cached nor kept).
    pub fn fade_passes(&self) -> u64 {
        self.raster.offscreen().fade_passes()
    }

    /// (M4) Notices for CPU fallbacks drawn in place of GPU effects (a
    /// still aurora, particles capped at 1,000), each once a run: the host
    /// logs them and sends them to `strand watch`.
    pub fn take_effect_notices(&mut self) -> Vec<String> {
        self.extras.fallbacks.take()
    }

    /// (M4) Pixmaps the raster nodes drew so far, and their bytes kept.
    pub fn raster_nodes(&self) -> (u64, usize) {
        (self.extras.rasters.builds(), self.extras.rasters.bytes())
    }

    /// (blur-ready) Wall-clock time spent so far drawing offscreen groups
    /// and raster nodes' pixmaps (advisory: measurements of a frame's
    /// parts read it).
    pub fn build_times(&self) -> (Duration, Duration) {
        (
            self.raster.offscreen().build_time(),
            self.extras.rasters.build_time(),
        )
    }

    /// Decodes images and icons inline with icons from `theme` (offline
    /// renders and tests; a worker-backed renderer decodes off-thread).
    pub fn set_icon_theme_inline(&mut self, theme: &str) {
        self.extras
            .images
            .set_backend(crate::image::ImageBackend::Inline(
                crate::image::IconTheme::named(theme),
            ));
    }

    /// The icon theme changed (`index.theme`, a theme installed or
    /// switched, an icon added: the watcher's `CacheKind::Icons`): the
    /// shared lookup ([`strand_icons::invalidate`]) and every icon decode
    /// are forgotten, and the surfaces drawing icons repaint with them
    /// looked up afresh.
    pub fn icons_changed(&mut self) {
        strand_icons::invalidate();
        for id in self.extras.images.invalidate_icons() {
            if let Some(s) = self.surfaces.get_mut(&id) {
                // Painted whole: the frame's records hash a decode by its
                // pixmap's address, which the new decode of the same name
                // may reuse once the old one is dropped (a config icon
                // replacing a theme icon drew no damage).
                s.valid = false;
                s.mark_dirty();
            }
        }
    }

    /// The installed fonts changed (a fontconfig directory: the watcher's
    /// `CacheKind::Fonts`): the text engine looks them up afresh and every
    /// text is shaped again (the old frame stays on screen until the new
    /// text is in, as for a first frame).
    pub fn fonts_changed(&mut self) {
        match &mut self.text {
            TextBackend::Worker(w) => {
                // Its reset layout (key 0) arrives through `update`, which
                // forgets every layout and asks again. A gone worker keeps
                // the last layouts (as `update` does).
                let _ = w.reload_fonts();
            }
            TextBackend::Inline(engine) => {
                engine.reload_fonts();
                self.reset_text();
            }
        }
    }

    /// Text layouts or image decodes are on their workers: a frame
    /// painted now is not the last one its content asks for (the
    /// arrival repaints).
    pub fn work_pending(&self) -> bool {
        self.text_pending() || self.extras.images.pending() > 0
    }

    /// Bytes of decoded images held (at most
    /// [`crate::image::IMAGE_CACHE_BYTES`] beyond what one frame draws).
    pub fn image_bytes(&self) -> usize {
        self.extras.images.bytes()
    }

    /// The compositor blurs behind surfaces (`ext-background-effect-v1`,
    /// M4): `blur` stops drawing its tint fallback (alpha + 0.15).
    pub fn set_compositor_blur(&mut self, on: bool) {
        if self.extras.compositor_blur != on {
            self.extras.compositor_blur = on;
            for s in self.surfaces.values_mut() {
                s.mark_dirty();
            }
        }
    }

    /// (M4) The pointer on `surface` (`Router::pointer`; `None` once it
    /// left): `parallax` and `tilt` follow it, so a surface drawing them
    /// repaints when it moves.
    pub fn set_pointer(&mut self, surface: SurfaceId, at: Option<strand_scene::LogicalPoint>) {
        let Some(root) = self.surfaces.get(&surface).map(|s| s.root) else {
            return;
        };
        let changed = match at {
            Some(p) => self.extras.pointers.insert(root, p) != Some(p),
            None => self.extras.pointers.remove(&root).is_some(),
        };
        let tree = &self.tree;
        // (M4) A pass that reads the pointer (a shader's
        // `strand.pointer`, glass's highlight) follows it too.
        #[cfg(feature = "gpu")]
        let reads = self.gpu.pointer_users.contains(&surface);
        #[cfg(not(feature = "gpu"))]
        let reads = false;
        if changed
            && (reads || self.anim.leans(|id| tree.root_of(id) == Some(root)))
            && let Some(s) = self.surfaces.get_mut(&surface)
        {
            s.mark_dirty();
        }
    }

    /// (M4) Where `surface` lies on its output (`None`: not known), from
    /// the surface manager's placement (`SurfaceHost::surface_placed`):
    /// a shared-element morph into a node on it can start from a box last
    /// drawn on another surface of the same output. A surface given no
    /// output name (a popup) takes its parent surface's, looked up again
    /// whenever any surface is placed, moves or goes: a popup placed
    /// before its parent gets an output once the parent is placed, and
    /// follows it to another monitor.
    pub fn set_surface_origin(
        &mut self,
        surface: SurfaceId,
        origin: Option<(Option<String>, strand_scene::LogicalPoint)>,
    ) {
        let Some(root) = self.surfaces.get(&surface).map(|s| s.root) else {
            return;
        };
        match origin {
            Some(o) => {
                self.extras.placed.insert(root, o);
            }
            None => {
                self.extras.placed.remove(&root);
            }
        }
        self.resolve_origins();
        // (M6) A popup's `id.box` is its place in its parent: reported
        // when facts are next taken, so a parent and the popups the
        // surface manager places again with it report one box, not a
        // stale one in between.
        self.placed_dirty = true;
    }

    /// Rebuilds `extras.origins` from what the host placed, each surface
    /// with no output of its own taking the nearest placed ancestor
    /// surface's (a popup of a popup walks up to the layer surface).
    pub(crate) fn resolve_origins(&mut self) {
        let tree = &self.tree;
        let placed = &self.extras.placed;
        let output_of = |root: NodeId| -> Option<String> {
            let mut at = root;
            // A surface tree is shallow; the bound only guards a cycle.
            for _ in 0..16 {
                if let Some(o) = placed.get(&at).and_then(|(o, _)| o.clone()) {
                    return Some(o);
                }
                let parent = tree.get(at)?.parent?;
                at = tree.root_of(parent)?;
            }
            None
        };
        self.extras.origins = placed
            .iter()
            .filter_map(|(root, (_, at))| {
                let output = output_of(*root)?;
                Some((*root, crate::flatten::SurfaceOrigin { output, at: *at }))
            })
            .collect();
    }

    /// (M4) Where `surface` lies on its output, as last set.
    pub fn surface_origin(&self, surface: SurfaceId) -> Option<&crate::flatten::SurfaceOrigin> {
        let root = self.surfaces.get(&surface)?.root;
        self.extras.origins.get(&root)
    }

    /// Hover, press, focus, carets and slider drags as the input router
    /// last set them.
    pub fn widgets(&self) -> &crate::widgets::Widgets {
        &self.extras.widgets
    }

    /// Repaints the surfaces showing `node`.
    fn mark_node_dirty(&mut self, node: NodeId) {
        let root = self.tree.root_of(node);
        for s in self.surfaces.values_mut() {
            if Some(s.root) == root {
                s.mark_dirty();
            }
        }
    }

    /// `node`'s input `flag` (see [`crate::InputScene::set_flag`]).
    pub fn set_widget_flag(&mut self, node: NodeId, flag: crate::Flag, on: bool) {
        let w = &mut self.extras.widgets;
        let set = match flag {
            crate::Flag::Hover => &mut w.hovered,
            crate::Flag::Pressed => &mut w.pressed,
            crate::Flag::Focused => &mut w.focused,
            crate::Flag::Selected => return,
        };
        let changed = if on {
            set.insert(node)
        } else {
            set.remove(&node)
        };
        // Only widgets draw these states.
        let draws = self.tree.get(node).is_some_and(|n| {
            matches!(
                n.kind,
                NodeKind::Button | NodeKind::Slider | NodeKind::Input | NodeKind::Segmented
            )
        });
        if changed && draws {
            self.mark_node_dirty(node);
        }
        // (caret) Focus gained or lost: the caret shows at once when it
        // comes back.
        if changed && flag == crate::Flag::Focused {
            self.anim.blinks.restart(node);
        }
        // (m6-owner-fixes) A press held on a `trigger: hover` popup takes
        // its input region to its whole box (`input_region`): a frame
        // commits it. So on a surface whose region is its box alone (a
        // spanned or kept-size panel), or a frame painted during the hold
        // leaves the whole buffer taking clicks after the release.
        if changed && flag == crate::Flag::Pressed {
            let asks =
                self.specs.get(&node).is_some_and(|sp| sp.hover_trigger) || self.hit_through(node);
            for s in self.surfaces.values_mut() {
                if s.root == node
                    && (asks
                        || s.painted_regions
                            .as_ref()
                            .is_some_and(|p| p.placed.is_some()))
                {
                    s.dirty = true;
                }
            }
        }
        if changed && matches!(flag, crate::Flag::Hover | crate::Flag::Pressed) {
            self.refresh_tooltip();
        }
    }

    /// An `input`'s caret and selection (`None`: at the end of its text).
    /// (caret) Every call is a key or a pointer at work in the input, so
    /// its caret shows again and its blink restarts, also where the caret
    /// stays (Left at the start).
    pub fn set_caret(&mut self, node: NodeId, caret: Option<crate::widgets::Caret>) {
        let w = &mut self.extras.widgets;
        let old = match caret {
            Some(c) => w.carets.insert(node, c),
            None => w.carets.remove(&node),
        };
        if old != caret {
            self.mark_node_dirty(node);
        }
        self.restart_caret_blink(node);
    }

    /// (caret) `input`'s caret shows again at once and its blink starts
    /// anew: a key its surface took (one that edits or moves nothing
    /// too: an arrow through a `nav:` list, a copy), a caret move, the
    /// keyboard back on its surface. Asks for a frame only while carets
    /// blink: a hidden caret shows in it, and it starts the blink.
    pub fn restart_caret_blink(&mut self, input: NodeId) {
        self.anim.blinks.restart(input);
        if !self.anim.blinks.steady() && !self.anim.reduced() {
            self.mark_node_dirty(input);
        }
    }

    /// (caret) Holds every `input`'s caret steady (`false`) or lets it
    /// blink (`true`, the default): the evaluation sandbox holds it
    /// steady, so its recordings and rests do not depend on the blink's
    /// phase, as a frame at time zero and `reduced_motion` do.
    pub fn set_caret_blink(&mut self, on: bool) {
        self.anim.blinks.set_steady(!on);
        for s in self.surfaces.values_mut() {
            s.mark_dirty();
        }
    }

    /// A slider's value while dragged; `None` ends the drag (it draws its
    /// `value` again).
    pub fn set_drag(&mut self, slider: NodeId, value: Option<f32>) {
        let w = &mut self.extras.widgets;
        let old = match value {
            Some(v) => w.drags.insert(slider, v),
            None => w.drags.remove(&slider),
        };
        if old != value {
            self.mark_node_dirty(slider);
        }
    }

    /// The byte offset in `input`'s text nearest to the surface-logical
    /// point `at`, as its last frame drew it.
    pub fn caret_at(&self, surface: SurfaceId, input: NodeId, at: LogicalPoint) -> Option<usize> {
        let s = self.surfaces.get(&surface)?;
        let text = match self.tree.get(input)?.get(Prop::Text) {
            Some(PropValue::Text(t)) => t.as_str(),
            _ => "",
        };
        let Some((l, x0)) = s.cache.as_ref().and_then(|f| f.inputs.get(&input)) else {
            // Nothing typed (or not drawn yet): the start.
            return Some(0);
        };
        let shown = crate::flatten::caret_index(l, at.x - x0);
        let password = matches!(
            self.tree.get(input)?.get(Prop::InputType),
            Some(PropValue::Keyword(k)) if k == "password"
        );
        if !password {
            return Some(shown.min(text.len()));
        }
        // Bullets: one per character.
        let i = shown / '•'.len_utf8();
        Some(text.char_indices().nth(i).map_or(text.len(), |(b, _)| b))
    }

    /// Bytes of cached gradient and shadow pixmaps (at most
    /// [`crate::PAINT_CACHE_BYTES`] plus what one frame needs), with the
    /// sliced shadows' corner tiles held uncached (at most 4 MB plus one
    /// frame's), and how many were built so far.
    pub fn paint_cache(&self) -> (usize, u64) {
        let c = self.raster.cache();
        (c.bytes(), c.builds())
    }

    /// Pixels of blurred shadow rendered so far: shadow pixmaps and slice
    /// tiles built, and the extents of shadows drawn directly (tests: a
    /// box whose size springs renders none after its first frame;
    /// decisions.md, shadow-slice).
    pub fn blurred_shadow_px(&self) -> u64 {
        self.raster.cache().blurred()
    }

    /// `reduced_motion` (from the system or a setting): every spring,
    /// pose and glide snaps. The global token `motion.reduced: true` turns
    /// it on too.
    pub fn set_reduced_motion(&mut self, on: bool) {
        self.reduced_motion = on;
        self.refresh_reduced();
    }

    /// True while motion is reduced (by the host or the token table).
    pub fn reduced_motion(&self) -> bool {
        self.anim.reduced()
    }

    fn refresh_reduced(&mut self) {
        let token = matches!(
            self.tree.tokens.get("motion.reduced"),
            Some(PropValue::Bool(true))
        );
        let on = self.reduced_motion || token;
        if on != self.anim.reduced() {
            // Time signals stop at `t = 0` (or run again): every surface
            // flattens afresh (one frame each).
            for s in self.surfaces.values_mut() {
                s.mark_dirty();
            }
        }
        if on && !self.anim.reduced() {
            // Springs in flight snap at the next frame: sizes too, which
            // only a layout pass lets go of.
            for s in self.surfaces.values_mut() {
                if self.anim.busy(&self.tree, s.root) {
                    s.mark_layout();
                }
            }
        }
        self.anim.set_reduced(on);
    }

    /// Nodes laid out by the last layout step of any surface.
    pub fn last_layout_nodes(&self) -> usize {
        self.laid_out_nodes
    }

    /// True while something on `surface` is moving (springs unsettled):
    /// it wants frames until it settles.
    pub fn animating(&self, surface: SurfaceId) -> bool {
        self.surfaces.get(&surface).is_some_and(|s| s.animating)
    }

    /// True while any surface is moving: frames are still to come.
    pub fn in_motion(&self) -> bool {
        self.surfaces.values().any(|s| s.animating)
    }

    /// True if the surface node `root` is on screen with a clock: a
    /// change there animates (a frame at time zero, offline, snaps).
    fn shown(&self, root: Option<NodeId>) -> bool {
        root.is_some_and(|r| {
            self.surfaces
                .values()
                .any(|s| s.root == r && s.painted && s.painted_time.is_some_and(|t| !t.is_zero()))
        })
    }

    /// The time the renderer's own timers (a tooltip's delay, a capped
    /// clock's ticks) are measured by: the wall clock, or the virtual
    /// time a host pins ([`Renderer::set_now`]).
    fn now(&self) -> Instant {
        if let Some(now) = self.clock {
            return now;
        }
        Instant::now()
    }

    /// Reads `now` in place of the wall clock in the renderer's own
    /// timers (`None`: the wall clock again): a tooltip's delay and a
    /// capped clock's ticks (`effect shimmer`, a raster rate) run on the
    /// time of a host that runs on a virtual clock, the evaluation
    /// sandbox's and the web host's, and [`Renderer::next_wake`]
    /// answers on it (docs/internal/decisions.md eval-sandbox, live-examples).
    pub fn set_now(&mut self, now: Option<Instant>) {
        self.clock = now;
    }

    /// How many layouts inline shaping delivered at once since the last
    /// call. A text worker wakes the render loop for every layout it
    /// delivers (the host then runs [`Renderer::update`]); with inline
    /// shaping nothing wakes it, so a host that shapes inline (the
    /// evaluation sandbox, the web host) wakes its loop for these.
    pub fn take_inline_shaped(&mut self) -> u32 {
        std::mem::take(&mut self.inline_shaped)
    }

    /// The surfaces showing surface node `root` lay out again.
    fn mark_layout_of(&mut self, root: NodeId) {
        for s in self.surfaces.values_mut() {
            if s.root == root {
                s.mark_layout();
            }
        }
    }

    /// The children of `parent` change place: the next layout of its
    /// surfaces glides them (FLIP).
    fn flip(&mut self, parent: Option<NodeId>) {
        let Some(p) = parent else { return };
        let root = self.tree.root_of(p);
        for s in self.surfaces.values_mut() {
            if Some(s.root) == root {
                s.flip.insert(p);
            }
        }
    }

    /// Something on surface node `id` moves or is about to (a spring, a
    /// pose, a glide still to start).
    fn moving(&self, id: NodeId) -> bool {
        self.anim.busy(&self.tree, id)
            || self
                .surfaces
                .values()
                .any(|s| s.root == id && (s.animating || s.flip_all || !s.flip.is_empty()))
    }

    /// (M4) Why the GPU is not drawing: this build has no GPU backend.
    #[cfg(not(feature = "gpu"))]
    pub fn gpu_status(&self) -> strand_scene::GpuStatus {
        strand_scene::GpuStatus::Unavailable {
            reason: strand_scene::GpuStatus::NOT_BUILT.into(),
        }
    }

    /// (M4) The GPU is never turned off in a build without it.
    #[cfg(not(feature = "gpu"))]
    pub fn gpu_off(&self) -> bool {
        false
    }

    /// (M5) No device is ever lost in a build without the GPU.
    #[cfg(not(feature = "gpu"))]
    pub fn gpu_lost_devices(&self) -> u32 {
        0
    }

    /// (M4) True while a surface shows a `shader` node (logic hears the
    /// status only then).
    #[cfg(not(feature = "gpu"))]
    pub fn gpu_in_demand(&self) -> bool {
        self.surfaces.values().any(|s| {
            s.records.keys().any(|id| {
                self.tree
                    .get(*id)
                    .is_some_and(|n| n.kind == NodeKind::Shader)
            })
        })
    }

    /// The retained tree, read-only (inspector, tests).
    pub fn tree(&self) -> &SceneTree {
        &self.tree
    }
}

#[cfg(test)]
mod tests;
