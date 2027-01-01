//! (M4) Media feeds (architecture.md, "M4 additions"): render says which
//! fed nodes are visible ([`strand_render::Renderer::take_feed_demand`],
//! asked by [`sync`] after each paint, each diff applied and each
//! surface detach, and when a producer sends), and this keeps one
//! producer per
//! visible node: a `spectrum`'s audio level tap, whose readings (64
//! bands FFT'd on the audio thread) cross to the main thread on a
//! channel and are fed to the renderer there ([`fed`]), and a
//! `thumbnail`'s window capture (`strand_services::wm::capture`), whose
//! frames, already scaled down to the thumbnail's size on the protocol
//! thread, cross the same way. (services-round) A `thumbnail` of a
//! screen (`thumbnail screen`: its source is the `Screen`'s id, which the
//! host tells this as monitors come and go, [`Feeds::screen`]) takes one
//! frame of that monitor (`strand_services::wm::screen`) each time it is
//! shown, and keeps it while shown: a thumbnail on the screen it shows
//! would otherwise show itself, frame after frame.
//!
//! (lockmon) Stills taken before a surface covers the screen:
//!
//! - A surface whose tree holds a `thumbnail screen` takes a still of
//!   each screen it shows before it maps ([`Feeds::before_map`]): its
//!   first frame is held (at most [`HOLD`]) until they come, and its
//!   thumbnails show them, so a panel showing its own screen shows the
//!   screen as it was before the panel opened, not the panel
//!   ([`Feeds::feed_first_frame`]), and keeps showing them at any size
//!   it is given later. A
//!   thumbnail shown later than [`STILL_KEEP`] after its surface mapped
//!   (an `if` that mounts it then) takes a frame then, as before.
//! - The lock's: just before a lock is asked for, while every output
//!   still shows the desktop, a still of each screen a `thumbnail screen`
//!   inside the `lock` names is taken ([`Feeds::take_lock_stills`],
//!   bounded by [`LOCK_STILL_WAIT`]), and the lock's thumbnails show only
//!   those: never a frame taken while locked (it would show the lock).
//!   A monitor with none (plugged in while locked, or no frame in time)
//!   shows an empty thumbnail. (lock-polish) A lock surface's first frame
//!   shows them: they are fed to the thumbnails that frame draws as soon
//!   as its scene is laid out, before it paints
//!   ([`Feeds::feed_first_frame`]), not once a painted frame has
//!   shown them visible, so a lock can open on the desktop exactly as it
//!   was. Taken before the lock was asked for, they hold that frame no
//!   longer. They are dropped when the lock ends, and
//!   (oi-lock) one is dropped when its monitor goes or changes connector
//!   during the lock, so a monitor plugged in while locked never shows
//!   a still of another (or of itself from before it was unplugged).
//!
//! (oi-lock) A thumbnail fed nothing (its window gone, its screen not
//! captured, a lock still missing) reads `blank` in logic, told through
//! `ToLogic::Flag` only when it changes ([`fed`]).
//!
//! A tap lives exactly while its node is visible, so a hidden spectrum
//! costs no metering and no FFT and a hidden thumbnail no capture; one
//! whose device, window or size changes is tapped again. A spectrum that
//! loses its tap is fed silence, so it rests until it is shown and fed
//! again rather than keeping stale bars; a thumbnail keeps its last
//! frame, shown at once when it is visible again, until its window is
//! gone (its capture says so) or its source names another window (render
//! drops the frame then).
//!
//! Each tap is numbered, and what it sends carries its number: a reading
//! or frame from a tap that has since gone or been replaced (still queued
//! when its node was hidden, re-tapped or rested) is dropped, so it can
//! neither overwrite a rest nor show another window's frame.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use calloop::channel::Sender;
use strand_render::{FeedDemand, FeedKind, ThumbnailFrame};
use strand_scene::{Length, NodeId, NodeKind, Prop, PropValue, SurfaceId};
use strand_services::audio::{LevelTap, LevelTarget, tap_levels};
use strand_services::wm::capture::{
    CaptureFrame, CaptureTap, capture_window, downscale, downscaled_size,
};
use strand_services::wm::screen::{ScreenShot, capture_screen};

/// What a producer sends for its node, with its tap's number.
#[derive(Debug)]
pub(crate) enum Fed {
    /// Spectrum bands, from the audio thread.
    Bands(NodeId, u64, Vec<f32>),
    /// A thumbnail's frame (`None`: its window is gone), from the
    /// compositor protocol thread.
    Frame(NodeId, u64, Option<ThumbnailFrame>),
    /// (lockmon) A still of a screen (its connector) taken before a
    /// surface mapped, with its shot's number ([`Feeds::before_map`]).
    Still(String, u64, Option<CaptureFrame>),
}

/// (lockmon) How long a surface's first frame waits for the stills of the
/// screens it shows ([`Feeds::before_map`]).
pub(crate) const HOLD: Duration = Duration::from_millis(300);

/// (lockmon) How long after it was taken a still taken before a surface
/// mapped stands for a frame of its screen.
pub(crate) const STILL_KEEP: Duration = Duration::from_secs(2);

/// (lockmon) How long the lock request waits for the stills of the
/// screens the lock shows ([`Feeds::take_lock_stills`]).
pub(crate) const LOCK_STILL_WAIT: Duration = Duration::from_millis(500);

/// (lockmon review) The size a still is taken at, at most (scaled on the
/// screenshot thread to cover it, as a thumbnail's frame is): a
/// thumbnail drawn larger than this shows it scaled up, unless it says it
/// is larger ([`still_max`]). A 4K screen's still is then 3.5 MiB, not 32.
pub(crate) const STILL_MAX: (u32, u32) = (1280, 720);

/// (shader-children) The size the stills of a surface about to map are
/// taken at: [`STILL_MAX`], or each screen's own (no cap) when a
/// `thumbnail` under `root` is given more than that at `scale`, or a share
/// of something that is, or whose size is not known here. One that fills
/// its screen was soft otherwise, beside the sharp desktop it stood for.
/// Held [`STILL_KEEP`] at most.
pub(crate) fn still_max(tree: &strand_render::SceneTree, root: NodeId, scale: f64) -> (u32, u32) {
    // What a side given `v` comes to inside one of `of` logical pixels
    // (`None`: not known here, as a share of the screen is).
    let side = |v: Option<&PropValue>, of: Option<f64>| match v {
        Some(PropValue::Number(n) | PropValue::Length(Length::Px(n))) => Some(f64::from(*n)),
        Some(PropValue::Length(Length::Percent(p))) => of.map(|w| w * f64::from(*p) / 100.0),
        _ => of,
    };
    let given = |v: Option<&PropValue>| {
        matches!(
            v,
            Some(PropValue::Number(_) | PropValue::Length(Length::Px(_) | Length::Percent(_)))
        )
    };
    let mut stack = vec![(root, None, None)];
    while let Some((id, w, h)) = stack.pop() {
        let Some(node) = tree.get(id) else {
            continue;
        };
        let size = node.get(Prop::Size);
        let (pw, ph) = (
            node.get(Prop::Width).or(size),
            node.get(Prop::Height).or(size),
        );
        let (w, h) = (side(pw, w), side(ph, h));
        let over = |v: Option<f64>, max: u32| v.is_none_or(|v| v * scale > f64::from(max));
        if node.kind == NodeKind::Thumbnail
            && ((given(pw) && over(w, STILL_MAX.0)) || (given(ph) && over(h, STILL_MAX.1)))
        {
            return (0, 0);
        }
        stack.extend(node.children.iter().map(|c| (*c, w, h)));
    }
    STILL_MAX
}

/// (lock-int) The size a lock's still is taken at: its screen's own (no
/// cap). A lock that opens on the desktop and plays its way out to it
/// draws its still over the whole screen, and its last frame must be the
/// desktop as it was, pixel for pixel: scaled up from [`STILL_MAX`], it
/// was soft, and the sharp desktop showing at the unlock read as a flash
/// on the owner's 1920×1200 screen. A 4K screen's still is 32 MiB, held
/// only while locked.
pub(crate) const LOCK_STILL_MAX: (u32, u32) = (0, 0);

/// (lockmon review) How long a still taken before a surface mapped may
/// take before it is given up (its thumbnails then show nothing): the
/// screenshot thread gives up itself at its own `SHOT_WAIT`, so this
/// only ends a shot whose answer never came.
pub(crate) const SHOT_GIVE_UP: Duration =
    Duration::from_secs(strand_services::wm::screen::SHOT_WAIT.as_secs() + 2);

/// What a node is fed by, and what it was tapped for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Want {
    Spectrum(u32),
    Thumbnail(String, (u32, u32)),
    /// (services-round) A screen's one frame: its connector name.
    Screen(String, (u32, u32)),
    /// (lockmon) Inside the lock, a screen's still from before the lock
    /// (its connector), or nothing: never a frame taken while locked.
    LockStill(String, (u32, u32)),
}

/// A running producer.
#[allow(dead_code)] // held for its Drop
enum Tap {
    Levels(LevelTap),
    Capture(CaptureTap),
    Shot(ScreenShot),
    /// (lockmon) A still sent at once, or nothing: no producer runs.
    Still,
    /// (lockmon) Waiting for the still its screen's shot before a
    /// surface mapped is taking: sent when it comes.
    Waiting,
}

/// The producers of the visible fed nodes.
pub(crate) struct Feeds {
    tx: Sender<Fed>,
    /// Each tapped node's want, its tap's number and its tap.
    taps: HashMap<NodeId, (Want, u64, Tap)>,
    /// The last tap's number.
    next: u64,
    /// (services-round) Each plugged monitor's connector name, by its
    /// `Screen` id.
    screens: HashMap<String, String>,
    /// (lockmon) The fed nodes inside a `lock`, as [`sync`] last saw.
    lock_nodes: HashSet<NodeId>,
    /// (lockmon) Each screen's still from just before the lock, by
    /// connector, while the lock lasts.
    lock_stills: HashMap<String, CaptureFrame>,
    /// (lockmon review) The thumbnails fed a lock's still, cleared when
    /// the lock ends.
    lock_fed: HashSet<NodeId>,
    /// (lock-polish) The thumbnails fed before their surface's first
    /// frame ([`Feeds::feed_first_frame`]) that no demand has named yet,
    /// with that surface: their taps stand until one does.
    early: HashMap<NodeId, SurfaceId>,
    /// (lockmon) Stills taken before a surface mapped, by connector, with
    /// when they came; the shots still taking them, numbered; and the
    /// surfaces whose first frame waits for them, until when.
    stills: HashMap<String, (Instant, Option<CaptureFrame>)>,
    shooting: HashMap<String, (u64, ScreenShot, Instant)>,
    held: HashMap<SurfaceId, (Instant, Vec<String>)>,
    /// (oi-lock) Whether each tapped thumbnail was last told it is
    /// `blank`, so logic hears only a change, not every frame.
    blank: HashMap<NodeId, bool>,
}

impl std::fmt::Debug for Feeds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Feeds")
            .field("taps", &self.taps.len())
            .finish_non_exhaustive()
    }
}

/// The audio device a spectrum's source names: logic sends the device's
/// id as text (`spectrum audio.sink`).
fn device(text: &str) -> Option<u32> {
    let t = text.trim();
    t.parse::<u32>().ok().or_else(|| {
        t.parse::<f64>()
            .ok()
            .filter(|v| v.fract() == 0.0 && *v >= 0.0 && *v <= u32::MAX as f64)
            .map(|v| v as u32)
    })
}

impl Feeds {
    pub(crate) fn new(tx: Sender<Fed>) -> Self {
        Self {
            tx,
            taps: HashMap::new(),
            next: 0,
            screens: HashMap::new(),
            lock_nodes: HashSet::new(),
            lock_stills: HashMap::new(),
            lock_fed: HashSet::new(),
            early: HashMap::new(),
            stills: HashMap::new(),
            shooting: HashMap::new(),
            held: HashMap::new(),
            blank: HashMap::new(),
        }
    }

    /// (oi-lock) Thumbnail `node` was fed a frame (`blank` false) or
    /// nothing (true): whether that changes what logic was last told.
    pub(crate) fn blank_changed(&mut self, node: NodeId, blank: bool) -> bool {
        self.blank.insert(node, blank) != Some(blank)
    }

    /// (lockmon) The connectors of the plugged screens a `thumbnail` in
    /// `root`'s subtree of `tree` shows.
    pub(crate) fn screens_under(
        &self,
        tree: &strand_render::SceneTree,
        root: NodeId,
    ) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            let Some(node) = tree.get(n) else {
                continue;
            };
            if node.kind == NodeKind::Thumbnail
                && let Some(PropValue::Text(t) | PropValue::Keyword(t)) = node.get(Prop::Source)
                && let Some(c) = self.screens.get(t)
                && !out.contains(c)
            {
                out.push(c.clone());
            }
            stack.extend(node.children.iter().copied());
        }
        out
    }

    /// (lockmon) The connectors of the plugged screens a `thumbnail`
    /// inside a `lock` of `tree` shows.
    pub(crate) fn lock_screens(&self, tree: &strand_render::SceneTree) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for root in tree.roots() {
            if tree.get(*root).is_some_and(|n| n.kind == NodeKind::Lock) {
                for c in self.screens_under(tree, *root) {
                    if !out.contains(&c) {
                        out.push(c);
                    }
                }
            }
        }
        out
    }

    /// (lock-int) Stills from before the lock are kept (the lock asked
    /// for again after `finished` keeps the first ones).
    pub(crate) fn has_lock_stills(&self) -> bool {
        !self.lock_stills.is_empty()
    }

    /// (lockmon) A lock is about to be asked for: a still of each screen
    /// in `connectors`, taken now (the desktop still shows), waiting at
    /// most `wait`. Kept until [`Feeds::lock_ended`]; a lock asked for
    /// again while they are kept (the compositor ended the lock it held)
    /// keeps the first ones.
    pub(crate) fn take_lock_stills(&mut self, connectors: &[String], wait: Duration) {
        if connectors.is_empty() || !self.lock_stills.is_empty() {
            return;
        }
        let started = Instant::now();
        let (tx, rx) = std::sync::mpsc::channel::<(String, Option<CaptureFrame>)>();
        let shots: Vec<ScreenShot> = connectors
            .iter()
            .map(|c| {
                let tx = tx.clone();
                let name = c.clone();
                capture_screen(c, LOCK_STILL_MAX, move |f| {
                    let _ = tx.send((name, f));
                })
            })
            .collect();
        drop(tx);
        let deadline = started + wait;
        let mut answered = 0;
        while answered < connectors.len() {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok((c, frame)) = rx.recv_timeout(left) else {
                break;
            };
            answered += 1;
            if let Some(f) = frame {
                self.lock_stills.insert(c, f);
            }
        }
        // Those not in yet are cancelled.
        drop(shots);
        log::info!(
            "lock: {} of {} screen stills before the lock in {} ms",
            self.lock_stills.len(),
            connectors.len(),
            started.elapsed().as_millis()
        );
    }

    /// (lockmon) The lock ended (unlocked, or the compositor refused or
    /// ended it): its stills go, from here and (lockmon review) from
    /// the thumbnails that showed them, so no later lock shows one.
    pub(crate) fn lock_ended(&mut self, renderer: &mut strand_render::Renderer) {
        self.lock_stills.clear();
        self.early.clear();
        for node in std::mem::take(&mut self.lock_fed) {
            renderer.feed_frame(node, None);
        }
        self.taps
            .retain(|_, (w, ..)| !matches!(w, Want::LockStill(..)));
    }

    /// (lock-polish) Lock surface `surface` is laid out for its first
    /// frame: each `thumbnail screen` that frame draws is fed its
    /// screen's still from before the lock now, scaled as its demand will
    /// ask (or nothing, for a screen with none), so the frame shows it.
    /// Nothing waits: the stills were taken before the lock was asked
    /// for ([`Feeds::take_lock_stills`], bounded by [`LOCK_STILL_WAIT`]),
    /// and a lock with no thumbnail feeds nothing. The tap stands for the
    /// demand that names the thumbnail once the frame is painted, so the
    /// still is not sent again. Returns the thumbnails fed, each with
    /// whether it is `blank`, for logic.
    ///
    /// (shader-review) A surface that is no lock (`lock` false) is fed the
    /// stills taken before it maps the same way, those that are in: the
    /// frame that waited for them shows them, not the one after it. One
    /// that failed feeds nothing, rather than a frame with the surface on
    /// it.
    pub(crate) fn feed_first_frame(
        &mut self,
        renderer: &mut strand_render::Renderer,
        surface: SurfaceId,
        lock: bool,
    ) -> Vec<(NodeId, bool)> {
        let mut fed = Vec::new();
        let (mut thumbnails, mut shown) = (0, 0);
        for d in renderer.first_feed_demand(surface) {
            let FeedKind::Thumbnail { window, max } = d.kind else {
                continue;
            };
            let Some(connector) = self.screens.get(&window) else {
                continue;
            };
            let (want, still) = if lock {
                let still = self.lock_stills.get(connector);
                (Want::LockStill(connector.clone(), max), still)
            } else {
                match self.stills.get(connector) {
                    Some((_, still)) if !self.shooting.contains_key(connector) => {
                        (Want::Screen(connector.clone(), max), still.as_ref())
                    }
                    _ => continue,
                }
            };
            if self.taps.get(&d.node).is_some_and(|(w, ..)| *w == want) {
                continue;
            }
            let frame = still.map(|f| scaled(f, max));
            thumbnails += 1;
            shown += usize::from(frame.is_some());
            log::debug!(
                "thumbnail {:?}: screen {connector}'s still from before its {}, \
                 before its first frame: {}",
                d.node,
                if lock { "lock" } else { "surface" },
                if frame.is_some() { "shown" } else { "none" }
            );
            let blank = frame.is_none();
            renderer.feed_frame(d.node, frame);
            self.next += 1;
            self.taps.insert(d.node, (want, self.next, Tap::Still));
            if lock {
                self.lock_fed.insert(d.node);
            }
            self.early.insert(d.node, surface);
            if self.blank_changed(d.node, blank) {
                fed.push((d.node, blank));
            }
        }
        if lock && thumbnails > 0 {
            // The VM's first-frame test reads this.
            log::info!(
                "lock: surface {}'s first frame shows {shown} of {thumbnails} screen stills",
                surface.0
            );
        }
        fed
    }

    /// (lockmon review) Lets go of the stills taken before a surface
    /// mapped once [`STILL_KEEP`] has passed, and of shots that have not
    /// answered in [`SHOT_GIVE_UP`] (their waiting thumbnails show nothing),
    /// so neither lasts until the next surface maps.
    pub(crate) fn prune(&mut self, now: Instant) {
        self.stills
            .retain(|_, (at, _)| now.saturating_duration_since(*at) < STILL_KEEP);
        let gone: Vec<String> = self
            .shooting
            .iter()
            .filter(|(_, (_, _, at))| now.saturating_duration_since(*at) >= SHOT_GIVE_UP)
            .map(|(c, _)| c.clone())
            .collect();
        for c in gone {
            log::info!(
                "screen {c}: no still before a surface mapped in {} s",
                SHOT_GIVE_UP.as_secs()
            );
            self.shooting.remove(&c);
            for (node, (want, n, tap)) in &mut self.taps {
                if matches!((&*want, &*tap), (Want::Screen(w, _), Tap::Waiting) if *w == c) {
                    let _ = self.tx.send(Fed::Frame(*node, *n, None));
                    *tap = Tap::Still;
                }
            }
        }
        let shooting = &self.shooting;
        self.held
            .retain(|_, (_, cs)| cs.iter().any(|c| shooting.contains_key(c)));
    }

    /// (lockmon review) When [`Feeds::prune`] has something to let go.
    pub(crate) fn wait(&self, now: Instant) -> Option<Duration> {
        let stills = self.stills.values().map(|(at, _)| *at + STILL_KEEP);
        let shots = self.shooting.values().map(|(_, _, at)| *at + SHOT_GIVE_UP);
        stills
            .chain(shots)
            .min()
            .map(|t| t.saturating_duration_since(now))
    }

    /// (lockmon) Surface `surface` is about to map showing the screens
    /// `connectors` in thumbnails: a still of each is taken (at most
    /// `max`, [`still_max`]), and its first frame waits for them
    /// ([`Feeds::holds`]) at most [`HOLD`].
    pub(crate) fn before_map(
        &mut self,
        surface: SurfaceId,
        connectors: Vec<String>,
        max: (u32, u32),
    ) {
        if connectors.is_empty() {
            return;
        }
        let now = Instant::now();
        self.prune(now);
        for c in &connectors {
            if self.shooting.contains_key(c) {
                continue;
            }
            self.next += 1;
            let n = self.next;
            let tx = self.tx.clone();
            let name = c.clone();
            let shot = capture_screen(c, max, move |f| {
                let _ = tx.send(Fed::Still(name, n, f));
            });
            self.shooting.insert(c.clone(), (n, shot, now));
        }
        self.held.insert(surface, (now + HOLD, connectors));
    }

    /// (lockmon) Until when `surface`'s first frame waits for the stills
    /// of its screens, if it still does at `now`.
    pub(crate) fn holds(&self, surface: SurfaceId, now: Instant) -> Option<Instant> {
        let (until, connectors) = self.held.get(&surface)?;
        (*until > now && connectors.iter().any(|c| self.shooting.contains_key(c))).then_some(*until)
    }

    /// (lockmon) `surface` went: nothing waits for it, and what was fed
    /// for a first frame it never painted is fed again for the next.
    pub(crate) fn detached(&mut self, surface: SurfaceId) {
        self.held.remove(&surface);
        for node in self.early.extract_if(|_, s| *s == surface).map(|(n, _)| n) {
            self.taps.remove(&node);
        }
    }

    /// (lockmon) A still came (`shot` its number): kept for the
    /// thumbnails shown next. False when that shot was not this
    /// screen's latest.
    fn still(&mut self, connector: String, shot: u64, frame: Option<CaptureFrame>) -> bool {
        if self
            .shooting
            .get(&connector)
            .is_none_or(|(n, ..)| *n != shot)
        {
            return false;
        }
        if let Some((.., at)) = self.shooting.remove(&connector) {
            log::debug!(
                "screen {connector}: a still before a surface mapped in {} ms ({})",
                at.elapsed().as_millis(),
                if frame.is_some() { "taken" } else { "none" }
            );
        }
        // The thumbnails waiting for it get it (none when it failed:
        // they show nothing, rather than a frame taken now).
        for (node, (want, n, tap)) in &mut self.taps {
            if let (Want::Screen(c, max), Tap::Waiting) = (&*want, &*tap)
                && *c == connector
            {
                // (oi-lock) None too: it clears a frame kept from an
                // earlier show, and the thumbnail reads `blank`.
                let _ = self.tx.send(Fed::Frame(
                    *node,
                    *n,
                    frame.as_ref().map(|f| scaled(f, *max)),
                ));
                *tap = Tap::Still;
            }
        }
        self.stills.insert(connector, (Instant::now(), frame));
        let shooting = &self.shooting;
        self.held
            .retain(|_, (_, cs)| cs.iter().any(|c| shooting.contains_key(c)));
        true
    }

    /// (services-round) Monitor `id` (a `Screen`'s id) is plugged in as
    /// `connector` (`None`: unplugged, or no connector named).
    ///
    /// (oi-lock) A lock still belongs to the monitor that was on its
    /// connector when the lock began: once that monitor goes, or moves to
    /// another connector, its still goes too, so a monitor plugged in
    /// while locked (a replug of the same one included, or another on the
    /// same port) has none and never shows a still of what was there.
    pub(crate) fn screen(&mut self, id: &str, connector: Option<&str>) {
        let old = match connector {
            Some(c) => self.screens.insert(id.to_string(), c.to_string()),
            None => self.screens.remove(id),
        };
        if let Some(old) = old
            && connector != Some(old.as_str())
            && self.lock_stills.remove(&old).is_some()
        {
            log::info!("lock: screen {old} went, and its still from before the lock with it");
        }
    }

    /// Runs producers for exactly `demand`; returns the spectra that lost
    /// theirs (to be fed silence).
    pub(crate) fn demand(&mut self, demand: Vec<FeedDemand>) -> Vec<NodeId> {
        let mut want: HashMap<NodeId, Want> = HashMap::new();
        for d in demand {
            match d.kind {
                FeedKind::Spectrum { device: text } => match device(&text) {
                    Some(id) => {
                        want.insert(d.node, Want::Spectrum(id));
                    }
                    None => log::debug!("spectrum {:?}: no audio device in {text:?}", d.node),
                },
                FeedKind::Thumbnail { window, max } => {
                    // A screen's id names no window: a `Screen` source.
                    let w = match self.screens.get(&window) {
                        Some(connector) if self.lock_nodes.contains(&d.node) => {
                            Want::LockStill(connector.clone(), max)
                        }
                        Some(connector) => Want::Screen(connector.clone(), max),
                        None => Want::Thumbnail(window, max),
                    };
                    want.insert(d.node, w);
                }
            }
        }
        let mut lost = Vec::new();
        // (lock-polish) A thumbnail fed before its surface's first frame
        // keeps its tap until a demand names it (the painted frame's).
        let early = &mut self.early;
        early.retain(|node, _| !want.contains_key(node));
        // (oi-lock) A thumbnail hidden or gone is told again when next fed.
        self.blank
            .retain(|node, _| want.contains_key(node) || early.contains_key(node));
        let stills = &self.stills;
        self.taps.retain(|node, (had, _, tap)| {
            // A thumbnail shown with a still from before its surface mapped
            // keeps it at another size once the still is let go: a frame
            // taken now would show the surface itself.
            if let (Want::Screen(c, max), Tap::Still, Some(Want::Screen(now, size))) =
                (&mut *had, &*tap, want.get(node))
                && c == now
                && !stills
                    .get(c)
                    .is_some_and(|(at, f)| f.is_some() && at.elapsed() < STILL_KEEP)
            {
                *max = *size;
            }
            let keep = want.get(node) == Some(had) || early.contains_key(node);
            if !keep && !want.contains_key(node) && matches!(had, Want::Spectrum(_)) {
                lost.push(*node);
            }
            keep
        });
        for (node, w) in want {
            if self.taps.contains_key(&node) {
                continue;
            }
            let tx = self.tx.clone();
            self.next += 1;
            let n = self.next;
            let tap = match &w {
                Want::Spectrum(dev) => {
                    log::debug!("spectrum {node:?}: metering audio device {dev}");
                    Tap::Levels(tap_levels(LevelTarget::Device(*dev), move |l| {
                        let _ = tx.send(Fed::Bands(node, n, l.bins.clone()));
                    }))
                }
                Want::Thumbnail(window, max) => {
                    log::debug!("thumbnail {node:?}: capturing window {window} at {max:?}");
                    Tap::Capture(capture_window(window, *max, move |f| {
                        let frame = f.map(|f| ThumbnailFrame {
                            width: f.width,
                            height: f.height,
                            pixels: f.pixels.clone(),
                        });
                        let _ = tx.send(Fed::Frame(node, n, frame));
                    }))
                }
                Want::LockStill(connector, max) => {
                    let still = self.lock_stills.get(connector);
                    log::debug!(
                        "thumbnail {node:?}: screen {connector}'s still from before the lock: {}",
                        if still.is_some() { "shown" } else { "none" }
                    );
                    // (lockmon review) None clears what a thumbnail kept
                    // from an earlier lock.
                    let _ = tx.send(Fed::Frame(node, n, still.map(|f| scaled(f, *max))));
                    self.lock_fed.insert(node);
                    Tap::Still
                }
                Want::Screen(connector, max)
                    if self
                        .stills
                        .get(connector)
                        .is_some_and(|(at, f)| f.is_some() && at.elapsed() < STILL_KEEP) =>
                {
                    log::debug!(
                        "thumbnail {node:?}: screen {connector}'s still from before it mapped"
                    );
                    if let Some((_, Some(f))) = self.stills.get(connector) {
                        let _ = tx.send(Fed::Frame(node, n, Some(scaled(f, *max))));
                    }
                    Tap::Still
                }
                Want::Screen(connector, _) if self.shooting.contains_key(connector) => {
                    log::debug!("thumbnail {node:?}: waiting for screen {connector}'s still");
                    Tap::Waiting
                }
                Want::Screen(connector, max) => {
                    log::debug!("thumbnail {node:?}: a frame of screen {connector} at {max:?}");
                    Tap::Shot(capture_screen(connector, *max, move |f| {
                        let frame = f.map(|f| ThumbnailFrame {
                            width: f.width,
                            height: f.height,
                            pixels: f.pixels,
                        });
                        let _ = tx.send(Fed::Frame(node, n, frame));
                    }))
                }
            };
            self.taps.insert(node, (w, n, tap));
        }
        lost.sort();
        lost
    }

    /// Whether `tap` is the running tap of `node` (what it sent is
    /// current).
    fn current(&self, node: NodeId, tap: u64) -> bool {
        self.taps.get(&node).is_some_and(|(_, n, _)| *n == tap)
    }

    /// (lock-polish) Holds `frame` as `connector`'s still from before the
    /// lock (tests: no compositor took it).
    #[cfg(test)]
    pub(crate) fn hold_lock_still(&mut self, connector: &str, frame: CaptureFrame) {
        self.lock_stills.insert(connector.to_string(), frame);
    }

    /// What each tapped node is fed by (tests).
    #[cfg(test)]
    pub(crate) fn tapped(&self) -> Vec<(NodeId, Want)> {
        let mut v: Vec<_> = self
            .taps
            .iter()
            .map(|(n, (w, ..))| (*n, w.clone()))
            .collect();
        v.sort_by_key(|(n, _)| *n);
        v
    }
}

/// (lockmon) A still scaled down to cover `max`, as a thumbnail's frame.
/// (lock-4k) A still that covers `max` at its own size (every lock's:
/// its demand is its screen's size) is shared, not copied: a still is
/// tight premultiplied BGRA already, so `downscale` would copy it byte
/// for byte, 33 MB at 3840 × 2160, twice per monitor on the lock's
/// first frame.
fn scaled(f: &CaptureFrame, max: (u32, u32)) -> ThumbnailFrame {
    if downscaled_size(f.width, f.height, max) == (f.width, f.height) {
        return ThumbnailFrame {
            width: f.width,
            height: f.height,
            pixels: f.pixels.clone(),
        };
    }
    let f = downscale(&f.pixels, f.width, f.height, f.width * 4, false, max);
    ThumbnailFrame {
        width: f.width,
        height: f.height,
        pixels: f.pixels,
    }
}

/// Runs producers for the fed nodes visible now, if that changed (after
/// a paint, a diff applied, a surface detached, or a producer sent
/// something): the spectra that lost theirs are fed silence.
pub(crate) fn sync(renderer: &mut strand_render::Renderer, feeds: &mut Feeds) {
    if let Some(demand) = renderer.take_feed_demand() {
        let tree = renderer.tree();
        feeds.lock_nodes = demand
            .iter()
            .map(|d| d.node)
            .filter(|n| {
                tree.root_of(*n)
                    .and_then(|r| tree.get(r))
                    .is_some_and(|r| r.kind == NodeKind::Lock)
            })
            .collect();
        for node in feeds.demand(demand) {
            renderer.feed(node, &[]);
        }
    }
}

/// Bands or a frame arrived for a node: it repaints. A producer whose
/// node is no longer visible with no paint since (its surface detached,
/// the others idle) is stopped here, at its first send; what it sent, and
/// anything else from a tap that is no longer its node's, is dropped
/// without a repaint.
///
/// (oi-lock) A thumbnail fed nothing reads `blank` (`t.blank`), and one
/// fed a frame no longer does: logic is told when that changes.
pub(super) fn fed(state: &mut strand_surface::State<crate::demo::host::Host>, fed: Fed) {
    let host = state.host_mut();
    let Some(feeds) = &mut host.feeds else {
        return;
    };
    let Some(told) = deliver(&mut host.renderer, feeds, fed) else {
        return;
    };
    for (node, blank) in told {
        host.thumbnail_blank(node, blank);
    }
    state.poll();
}

/// [`fed`] without the repaint: syncs the taps, then feeds `fed` to its
/// node if its tap is still the node's; `None` when it was dropped, else
/// the thumbnails whose `blank` changed.
fn deliver(
    renderer: &mut strand_render::Renderer,
    feeds: &mut Feeds,
    fed: Fed,
) -> Option<Vec<(NodeId, bool)>> {
    sync(renderer, feeds);
    let mut told = Vec::new();
    let current = match fed {
        // (lockmon) The surfaces it held paint now, with it.
        Fed::Still(connector, shot, frame) => {
            let waits = |(_, cs): &(Instant, Vec<String>)| cs.contains(&connector);
            let held = feeds.held.iter().filter(|(_, h)| waits(h));
            let held: Vec<SurfaceId> = held.map(|(s, _)| *s).collect();
            let current = feeds.still(connector, shot, frame);
            for surface in held.into_iter().filter(|_| current) {
                told.extend(feeds.feed_first_frame(renderer, surface, false));
            }
            current
        }
        Fed::Bands(node, tap, bands) => {
            let current = feeds.current(node, tap);
            if current {
                renderer.feed(node, &bands);
            }
            current
        }
        Fed::Frame(node, tap, frame) => {
            let current = feeds.current(node, tap);
            if current {
                let blank = frame.is_none();
                renderer.feed_frame(node, frame);
                if feeds.blank_changed(node, blank) {
                    told.push((node, blank));
                }
            }
            current
        }
    };
    current.then_some(told)
}

#[cfg(test)]
mod tests {
    use super::*;
    use strand_scene::SceneDiff;

    fn spectrum(node: u32, device: &str) -> FeedDemand {
        FeedDemand {
            node: NodeId::new(node, 0),
            kind: FeedKind::Spectrum {
                device: device.into(),
            },
        }
    }

    fn thumbnail(node: u32, window: &str, max: (u32, u32)) -> FeedDemand {
        FeedDemand {
            node: NodeId::new(node, 0),
            kind: FeedKind::Thumbnail {
                window: window.into(),
                max,
            },
        }
    }

    /// (lock-4k) A still that covers its demand at its own size (a
    /// lock's: its screen's size, or no demand, or more than the still)
    /// is shared with the thumbnail, not copied; a smaller demand is
    /// scaled down as before.
    #[test]
    fn a_still_at_its_own_size_is_shared_not_copied() {
        let (w, h) = (8u32, 6u32);
        let f = CaptureFrame {
            width: w,
            height: h,
            pixels: (0..w * h * 4).map(|i| i as u8).collect(),
        };
        for max in [(w, h), (0, 0), (w * 2, h * 3), (w, 1)] {
            let t = scaled(&f, max);
            assert_eq!((t.width, t.height), (w, h), "{max:?}");
            assert!(
                std::sync::Arc::ptr_eq(&t.pixels, &f.pixels),
                "{max:?}: copied"
            );
        }
        let t = scaled(&f, (4, 3));
        let d = downscale(&f.pixels, w, h, w * 4, false, (4, 3));
        assert_eq!((t.width, t.height), (4, 3));
        assert_eq!(&t.pixels[..], &d.pixels[..]);
    }

    #[test]
    fn taps_follow_the_visible_spectra() {
        let (tx, _rx) = calloop::channel::channel();
        let mut f = Feeds::new(tx);
        let (a, b) = (NodeId::new(1, 0), NodeId::new(2, 0));
        let s = Want::Spectrum;
        assert_eq!(f.demand(vec![spectrum(1, "40"), spectrum(2, "41.0")]), []);
        assert_eq!(f.tapped(), [(a, s(40)), (b, s(41))]);
        // The first's device changed: tapped again, not rested.
        assert_eq!(f.demand(vec![spectrum(1, "42"), spectrum(2, "41")]), []);
        assert_eq!(f.tapped(), [(a, s(42)), (b, s(41))]);
        // The second hidden: its tap goes and it rests.
        assert_eq!(f.demand(vec![spectrum(1, "42")]), [b]);
        assert_eq!(f.tapped(), [(a, s(42))]);
        // A source that names no device is not tapped.
        assert_eq!(f.demand(vec![spectrum(1, ""), spectrum(2, "-1")]), [a]);
        assert_eq!(f.tapped(), []);
    }

    #[test]
    fn captures_follow_the_visible_thumbnails() {
        let (tx, _rx) = calloop::channel::channel();
        let mut f = Feeds::new(tx);
        let (a, b) = (NodeId::new(1, 0), NodeId::new(2, 0));
        let t = |w: &str, m| Want::Thumbnail(w.into(), m);
        assert_eq!(
            f.demand(vec![
                thumbnail(1, "w1", (128, 64)),
                thumbnail(2, "w2", (64, 64))
            ]),
            []
        );
        assert_eq!(
            f.tapped(),
            [(a, t("w1", (128, 64))), (b, t("w2", (64, 64)))]
        );
        // A new size: captured again at it.
        f.demand(vec![
            thumbnail(1, "w1", (192, 64)),
            thumbnail(2, "w2", (64, 64)),
        ]);
        assert_eq!(
            f.tapped(),
            [(a, t("w1", (192, 64))), (b, t("w2", (64, 64)))]
        );
        // Hidden: its capture goes, and it is not fed silence.
        assert_eq!(f.demand(vec![thumbnail(1, "w1", (192, 64))]), []);
        assert_eq!(f.tapped(), [(a, t("w1", (192, 64)))]);
        // A spectrum and a thumbnail side by side.
        assert_eq!(f.demand(vec![spectrum(2, "40")]), []);
        assert_eq!(f.tapped(), [(b, Want::Spectrum(40))]);
    }

    /// (services-round) A thumbnail whose source is a plugged monitor's
    /// `Screen` id takes a frame of that monitor by its connector; one
    /// shown again takes another; an unplugged one's id names a window
    /// again (none, so nothing is captured).
    #[test]
    fn a_screens_thumbnail_takes_a_frame_of_its_monitor() {
        let (tx, _rx) = calloop::channel::channel();
        let mut f = Feeds::new(tx);
        let a = NodeId::new(1, 0);
        f.screen("Dell U2720Q", Some("DP-1"));
        f.screen("BOE 0x0bca", Some("eDP-1"));
        f.demand(vec![thumbnail(1, "Dell U2720Q", (320, 180))]);
        assert_eq!(f.tapped(), [(a, Want::Screen("DP-1".into(), (320, 180)))]);
        let first = f.taps[&a].1;
        // Hidden, then shown again: a new frame.
        f.demand(vec![]);
        f.demand(vec![thumbnail(1, "Dell U2720Q", (320, 180))]);
        assert_ne!(f.taps[&a].1, first);
        // Moved to another port: the frame of its new connector.
        f.screen("Dell U2720Q", Some("DP-2"));
        f.demand(vec![]);
        f.demand(vec![thumbnail(1, "Dell U2720Q", (320, 180))]);
        assert_eq!(f.tapped(), [(a, Want::Screen("DP-2".into(), (320, 180)))]);
        f.screen("Dell U2720Q", None);
        f.demand(vec![]);
        f.demand(vec![thumbnail(1, "Dell U2720Q", (320, 180))]);
        assert_eq!(
            f.tapped(),
            [(a, Want::Thumbnail("Dell U2720Q".into(), (320, 180)))]
        );
    }

    /// A 4×2 still, every pixel `v`.
    fn still(v: u8) -> CaptureFrame {
        CaptureFrame {
            width: 4,
            height: 2,
            pixels: vec![v; 4 * 2 * 4].into(),
        }
    }

    /// The frames sent so far: (node, its size).
    fn frames(rx: &calloop::channel::Channel<Fed>) -> Vec<(NodeId, Option<(u32, u32)>)> {
        let mut out = Vec::new();
        while let Ok(f) = rx.try_recv() {
            if let Fed::Frame(node, _, frame) = f {
                out.push((node, frame.map(|f| (f.width, f.height))));
            }
        }
        out
    }

    /// (lockmon) A `thumbnail screen` inside the lock shows that screen's
    /// still from before the lock, scaled to it, and never takes a frame
    /// while locked: a screen with no still (plugged in while locked)
    /// shows nothing. The stills go when the lock ends; a lock asked for
    /// again while they are kept keeps the first ones.
    #[test]
    fn a_lock_thumbnail_shows_the_still_from_before_the_lock() {
        let (tx, rx) = calloop::channel::channel();
        let mut f = Feeds::new(tx);
        let (a, b) = (NodeId::new(1, 0), NodeId::new(2, 0));
        f.screen("Dell", Some("DP-1"));
        f.screen("BOE", Some("eDP-1"));
        f.lock_stills.insert("DP-1".into(), still(9));
        f.take_lock_stills(&["DP-1".into()], Duration::ZERO);
        assert_eq!(f.lock_stills["DP-1"].pixels[0], 9, "the first kept");
        f.lock_nodes = [a, b].into_iter().collect();
        f.demand(vec![
            thumbnail(1, "Dell", (2, 1)),
            thumbnail(2, "BOE", (2, 1)),
        ]);
        assert_eq!(
            f.tapped(),
            [
                (a, Want::LockStill("DP-1".into(), (2, 1))),
                (b, Want::LockStill("eDP-1".into(), (2, 1)))
            ]
        );
        assert!(f.taps.values().all(|(_, _, t)| matches!(t, Tap::Still)));
        let mut sent = frames(&rx);
        sent.sort_by_key(|(n, _)| *n);
        assert_eq!(
            sent,
            [(a, Some((2, 1))), (b, None)],
            "eDP-1's thumbnail is cleared, not left as it was"
        );
        let (mut r, _) = spectrum_scene();
        f.lock_ended(&mut r);
        assert!(f.lock_stills.is_empty());
        assert_eq!(f.tapped(), [], "the next lock feeds them again");
        // (lockmon review) The next lock with no still of DP-1 (its shot
        // failed): its thumbnail is fed nothing, which clears the first
        // lock's frame, never shows it again.
        f.take_lock_stills(&[], Duration::ZERO);
        f.demand(vec![thumbnail(1, "Dell", (2, 1))]);
        assert_eq!(frames(&rx), [(a, None)]);
    }

    /// (oi-lock) A still belongs to the monitor on its connector when the
    /// lock began: a monitor plugged in while locked has none, and so
    /// has one that took the port of a monitor unplugged while locked,
    /// or the same monitor plugged back (it reads `blank`, never a still
    /// of what that port showed before). A monitor that only changed
    /// (its scale) keeps its still.
    #[test]
    fn a_monitor_plugged_in_while_locked_has_no_still() {
        let (tx, rx) = calloop::channel::channel();
        let mut f = Feeds::new(tx);
        let (a, b) = (NodeId::new(1, 0), NodeId::new(2, 0));
        f.screen("Dell", Some("DP-1"));
        f.screen("BOE", Some("eDP-1"));
        f.lock_stills.insert("DP-1".into(), still(9));
        f.lock_stills.insert("eDP-1".into(), still(8));
        f.lock_nodes = [a, b].into_iter().collect();
        // A change that keeps the connector keeps the still.
        f.screen("BOE", Some("eDP-1"));
        assert!(f.lock_stills.contains_key("eDP-1"));
        // Dell unplugged, then another monitor on its port.
        f.screen("Dell", None);
        assert!(!f.lock_stills.contains_key("DP-1"));
        f.screen("LG", Some("DP-1"));
        f.demand(vec![thumbnail(1, "LG", (2, 1))]);
        assert_eq!(frames(&rx), [(a, None)], "not Dell's still");
        // BOE moved to another port: its old port's still goes with it.
        f.screen("BOE", Some("DP-2"));
        assert!(f.lock_stills.is_empty());
        f.demand(vec![
            thumbnail(1, "LG", (2, 1)),
            thumbnail(2, "BOE", (2, 1)),
        ]);
        assert_eq!(frames(&rx), [(b, None)]);
        // What logic is told: a change only.
        assert!(f.blank_changed(a, true));
        assert!(!f.blank_changed(a, true), "told once");
        assert!(f.blank_changed(a, false), "a frame came");
        f.demand(vec![thumbnail(2, "BOE", (2, 1))]);
        assert!(f.blank_changed(a, false), "hidden: told again when fed");
    }

    /// (shader-children) The stills of a surface are taken at
    /// `STILL_MAX`, and at their screens' own size when a thumbnail in it
    /// is given more, or a share of what holds it.
    #[test]
    fn a_thumbnail_larger_than_the_still_has_it_at_the_screens_size() {
        let px = |n| PropValue::Number(n);
        for (width, scale, max) in [
            (px(640.0), 1.0, STILL_MAX),
            (px(1280.0), 1.0, STILL_MAX),
            (px(1280.0), 1.5, (0, 0)),
            (px(1920.0), 1.0, (0, 0)),
            (PropValue::Length(Length::Percent(100.0)), 1.0, (0, 0)),
        ] {
            let (panel, shot) = (NodeId::new(1, 0), NodeId::new(2, 0));
            let mut diff = SceneDiff::default();
            diff.create(panel, NodeKind::Panel, None, 0);
            diff.create(shot, NodeKind::Thumbnail, Some(panel), 0);
            diff.set(shot, Prop::Width, width.clone());
            let mut tree = strand_render::SceneTree::new();
            assert!(tree.apply(diff).is_empty());
            assert_eq!(still_max(&tree, panel, scale), max, "{width:?} at {scale}");
        }
    }

    /// A share of a card of a fixed size is no larger than the card: an
    /// overview's `thumbnail s { width: 100%; height: 100% }` keeps
    /// `STILL_MAX`.
    #[test]
    fn a_share_of_a_small_card_keeps_the_small_still() {
        let (panel, card, shot) = (NodeId::new(1, 0), NodeId::new(2, 0), NodeId::new(3, 0));
        let mut diff = SceneDiff::default();
        diff.create(panel, NodeKind::Panel, None, 0);
        diff.create(card, NodeKind::Stack, Some(panel), 0);
        diff.set(card, Prop::Width, PropValue::Number(320.0));
        diff.set(card, Prop::Height, PropValue::Number(180.0));
        diff.create(shot, NodeKind::Thumbnail, Some(card), 0);
        diff.set(shot, Prop::Width, PropValue::Length(Length::Percent(100.0)));
        diff.set(
            shot,
            Prop::Height,
            PropValue::Length(Length::Percent(100.0)),
        );
        let mut tree = strand_render::SceneTree::new();
        assert!(tree.apply(diff).is_empty());
        assert_eq!(still_max(&tree, panel, 1.5), STILL_MAX);
    }

    /// (oi-lock) A still from before a surface mapped that failed feeds
    /// its waiting thumbnail nothing, which clears a frame kept from an
    /// earlier show (it is `blank`), as does a shot given up.
    #[test]
    fn a_failed_still_feeds_its_thumbnail_nothing() {
        let (tx, rx) = calloop::channel::channel();
        let mut f = Feeds::new(tx);
        let a = NodeId::new(1, 0);
        f.screen("Dell", Some("DP-1"));
        f.before_map(SurfaceId(4), vec!["DP-1".into()], STILL_MAX);
        let shot = f.shooting["DP-1"].0;
        f.demand(vec![thumbnail(1, "Dell", (2, 1))]);
        assert!(f.still("DP-1".into(), shot, None));
        assert_eq!(frames(&rx), [(a, None)]);
        f.demand(vec![]);
        f.stills.clear();
        f.before_map(SurfaceId(4), vec!["DP-1".into()], STILL_MAX);
        f.demand(vec![thumbnail(1, "Dell", (2, 1))]);
        f.prune(Instant::now() + SHOT_GIVE_UP);
        assert_eq!(frames(&rx), [(a, None)], "given up");
    }

    /// (lockmon review) A still from before a surface mapped goes once
    /// `STILL_KEEP` has passed, without another surface mapping; a shot
    /// that never answers is given up, and the thumbnail waiting for it
    /// shows nothing rather than waiting for ever.
    #[test]
    fn stills_and_shots_are_let_go_in_time() {
        let (tx, _rx) = calloop::channel::channel();
        let mut f = Feeds::new(tx);
        let a = NodeId::new(1, 0);
        let s = SurfaceId(4);
        f.screen("Dell", Some("DP-1"));
        f.before_map(s, vec!["DP-1".into()], STILL_MAX);
        let now = Instant::now();
        f.demand(vec![thumbnail(1, "Dell", (2, 1))]);
        assert!(matches!(f.taps[&a].2, Tap::Waiting));
        assert!(f.wait(now).is_some_and(|w| w <= SHOT_GIVE_UP));
        f.prune(now + SHOT_GIVE_UP);
        assert!(f.shooting.is_empty());
        assert!(matches!(f.taps[&a].2, Tap::Still), "no longer waiting");
        assert_eq!(f.holds(s, now), None);
        f.stills.insert("DP-1".into(), (now, Some(still(3))));
        assert!(f.wait(now).is_some_and(|w| w <= STILL_KEEP));
        f.prune(now + STILL_KEEP);
        assert!(f.stills.is_empty(), "let go without another map");
        assert_eq!(f.wait(now), None);
    }

    /// (lockmon) A surface showing a screen in a thumbnail holds its
    /// first frame for that screen's still (at most `HOLD`); the still
    /// stands for the frame its thumbnail shows, not one taken after the
    /// surface mapped (a thumbnail shown before it came waits for it),
    /// until `STILL_KEEP` has passed.
    #[test]
    fn a_still_from_before_a_surface_mapped_is_what_its_thumbnail_shows() {
        let (tx, rx) = calloop::channel::channel();
        let mut f = Feeds::new(tx);
        let a = NodeId::new(1, 0);
        let s = SurfaceId(4);
        f.screen("Dell", Some("DP-1"));
        let now = Instant::now();
        f.before_map(s, vec!["DP-1".into()], STILL_MAX);
        assert!(
            f.holds(s, now)
                .is_some_and(|t| t <= now + HOLD + Duration::from_millis(50))
        );
        assert_eq!(
            f.holds(s, now + HOLD + Duration::from_millis(50)),
            None,
            "bounded"
        );
        let shot = f.shooting["DP-1"].0;
        // Shown before the still came (the hold ran out): it waits for
        // it rather than taking a frame of the surface now.
        f.demand(vec![thumbnail(1, "Dell", (2, 1))]);
        assert!(matches!(f.taps[&a].2, Tap::Waiting));
        assert!(
            !f.still("DP-1".into(), shot + 1, Some(still(1))),
            "another shot's"
        );
        assert!(f.still("DP-1".into(), shot, Some(still(7))));
        assert_eq!(f.holds(s, now), None, "it came");
        assert!(matches!(f.taps[&a].2, Tap::Still));
        assert_eq!(frames(&rx), [(a, Some((2, 1)))]);
        // Shown again within `STILL_KEEP`: the still at once.
        f.demand(vec![]);
        f.demand(vec![thumbnail(1, "Dell", (4, 2))]);
        assert!(matches!(f.taps[&a].2, Tap::Still));
        assert_eq!(frames(&rx), [(a, Some((4, 2)))]);
        // Too old: a frame is taken again.
        f.demand(vec![]);
        if let Some((at, _)) = f.stills.get_mut("DP-1") {
            *at = Instant::now() - STILL_KEEP;
        }
        f.demand(vec![thumbnail(1, "Dell", (4, 2))]);
        assert!(matches!(f.taps[&a].2, Tap::Shot(_)));
        // Its surface gone: nothing waits for it.
        f.before_map(s, vec!["DP-1".into()], STILL_MAX);
        f.detached(s);
        assert_eq!(f.holds(s, Instant::now()), None);
    }

    /// A thumbnail whose size changes while it is shown (its own, or what
    /// a `filter: blur` adds to it) keeps the picture from before its
    /// surface mapped, however long ago that was: one taken now would show
    /// the surface itself.
    #[test]
    fn a_shown_thumbnail_that_changes_size_never_takes_its_own_surface() {
        let (tx, rx) = calloop::channel::channel();
        let mut f = Feeds::new(tx);
        let a = NodeId::new(1, 0);
        f.screen("Dell", Some("DP-1"));
        f.before_map(SurfaceId(4), vec!["DP-1".into()], STILL_MAX);
        let shot = f.shooting["DP-1"].0;
        assert!(f.still("DP-1".into(), shot, Some(still(7))));
        f.demand(vec![thumbnail(1, "Dell", (2, 1))]);
        assert_eq!(frames(&rx), [(a, Some((2, 1)))]);
        f.prune(Instant::now() + STILL_KEEP);
        f.demand(vec![thumbnail(1, "Dell", (4, 2))]);
        assert!(
            !matches!(f.taps[&a].2, Tap::Shot(_)),
            "the screen is captured again, with the surface on it"
        );
    }

    /// A panel holding one `spectrum` of device 40, on surface 1.
    fn spectrum_scene() -> (strand_render::Renderer, NodeId) {
        use strand_scene::{NodeKind, Prop, PropValue, SceneDiff, SurfaceId};
        let font = std::fs::read(strand_text::test_font_path()).unwrap();
        let fonts = strand_text::FontConfig::isolated(vec![std::sync::Arc::new(font)]);
        let engine = strand_text::TextEngine::new(fonts);
        let mut r =
            strand_render::Renderer::new(strand_render::TextBackend::Inline(Box::new(engine)));
        let (root, node) = (NodeId::new(1, 0), NodeId::new(2, 0));
        let mut d = SceneDiff::default();
        d.create(root, NodeKind::Panel, None, u32::MAX);
        d.set(root, Prop::Width, PropValue::Number(80.0));
        d.set(root, Prop::Height, PropValue::Number(40.0));
        d.create(node, NodeKind::Spectrum, Some(root), u32::MAX);
        d.set(node, Prop::Source, PropValue::Text("40".into()));
        d.set(node, Prop::Width, PropValue::Number(64.0));
        d.set(node, Prop::Height, PropValue::Number(32.0));
        assert!(r.apply(d).is_empty());
        r.attach_surface(SurfaceId(1), root);
        paint(&mut r);
        (r, node)
    }

    /// A panel's first frame, held for its screen's still, shows it: not
    /// an empty thumbnail, nor on a second opening the picture of the
    /// first.
    #[test]
    fn a_panels_first_frame_shows_its_still() {
        use strand_scene::{PaintTarget, Painter, Scale, Size};
        let font = std::fs::read(strand_text::test_font_path()).unwrap();
        let fonts = strand_text::FontConfig::isolated(vec![std::sync::Arc::new(font)]);
        let engine = strand_text::TextEngine::new(fonts);
        let mut r =
            strand_render::Renderer::new(strand_render::TextBackend::Inline(Box::new(engine)));
        let (root, node) = (NodeId::new(1, 0), NodeId::new(2, 0));
        let mut d = SceneDiff::default();
        d.create(root, NodeKind::Panel, None, u32::MAX);
        d.set(root, Prop::Width, PropValue::Number(80.0));
        d.set(root, Prop::Height, PropValue::Number(40.0));
        d.create(node, NodeKind::Thumbnail, Some(root), u32::MAX);
        d.set(node, Prop::Source, PropValue::Text("Dell".into()));
        d.set(node, Prop::Width, PropValue::Number(80.0));
        d.set(node, Prop::Height, PropValue::Number(40.0));
        assert!(r.apply(d).is_empty());
        let (tx, rx) = calloop::channel::channel();
        let mut f = Feeds::new(tx);
        f.screen("Dell", Some("DP-1"));
        let mut first = Vec::new();
        for (surface, v) in [(SurfaceId(1), 200), (SurfaceId(2), 100)] {
            r.attach_surface(surface, root);
            f.before_map(surface, vec!["DP-1".into()], STILL_MAX);
            let size = Size::new(80, 40);
            r.configure_surface(surface, size, Scale::ONE);
            let shot = f.shooting["DP-1"].0;
            assert!(
                deliver(
                    &mut r,
                    &mut f,
                    Fed::Still("DP-1".into(), shot, Some(still(v)))
                )
                .is_some()
            );
            for frame in 0..3 {
                let mut px = vec![0u8; 80 * 40 * 4];
                let mut t = PaintTarget::new(&mut px, size, 320, Scale::ONE, 0).unwrap();
                r.paint(surface, &mut t);
                if frame == 0 {
                    first.push(px[(20 * 80 + 40) * 4]);
                }
                sync(&mut r, &mut f);
                while let Ok(fed) = rx.try_recv() {
                    deliver(&mut r, &mut f, fed);
                }
            }
            r.detach_surface(surface);
            sync(&mut r, &mut f);
        }
        assert_eq!(first, [200, 100], "each opening's first frame");
    }

    fn paint(r: &mut strand_render::Renderer) {
        use strand_scene::{PaintTarget, Painter, Scale, Size, SurfaceId};
        let size = Size::new(80, 40);
        let mut px = vec![0u8; (size.w * size.h * 4) as usize];
        let mut t = PaintTarget::new(&mut px, size, size.w * 4, Scale::ONE, 1).unwrap();
        r.paint(SurfaceId(1), &mut t);
    }

    /// What a spectrum's old tap sent (still queued when it was re-tapped
    /// or rested) is dropped: it neither overwrites the rest nor
    /// repaints.
    #[test]
    fn a_spectrum_drops_what_its_old_tap_sent() {
        use strand_scene::{Prop, PropValue, SceneDiff, SurfaceId};
        let (mut r, node) = spectrum_scene();
        let (tx, _rx) = calloop::channel::channel();
        let mut f = Feeds::new(tx);
        sync(&mut r, &mut f);
        assert_eq!(f.tapped(), [(node, Want::Spectrum(40))]);
        let first = f.taps[&node].1;
        let loud = vec![1.0; 64];
        assert!(deliver(&mut r, &mut f, Fed::Bands(node, first, loud.clone())).is_some());
        assert!(!r.spectrum_at_rest(node), "fed");
        // Another device: tapped again, and the old tap's bands dropped.
        let mut d = SceneDiff::default();
        d.set(node, Prop::Source, PropValue::Text("41".into()));
        assert!(r.apply(d).is_empty());
        paint(&mut r);
        sync(&mut r, &mut f);
        let second = f.taps[&node].1;
        assert_ne!(first, second);
        assert!(deliver(&mut r, &mut f, Fed::Bands(node, first, loud.clone())).is_none());
        assert!(deliver(&mut r, &mut f, Fed::Bands(node, second, loud.clone())).is_some());
        // Its surface detached: the tap goes and it rests; bands still
        // queued from that tap leave it resting.
        r.detach_surface(SurfaceId(1));
        assert!(deliver(&mut r, &mut f, Fed::Bands(node, second, loud)).is_none());
        assert_eq!(f.tapped(), []);
        assert!(r.spectrum_at_rest(node), "rests, not stale bars");
    }
}
