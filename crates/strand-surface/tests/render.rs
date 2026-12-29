//! End to end: the real `strand-render` renderer as the surface host on a
//! headless sway, wired the way `docs/architecture.md` ("Render loop")
//! describes, checked with grim.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{Sway, WAIT};
use strand_fake_wayland::{Fake, SurfaceGlobals};
use strand_render::{Renderer, TextBackend};
use strand_scene::{
    Color, Damage, Font, Insets, NodeId, NodeKind, PaintTarget, Painter, Prop, PropValue, Scale,
    SceneDiff, SceneOp, Size, SurfaceId, Transition,
};
use strand_surface::{Config, Monitor, SurfaceHost, SurfaceManager};
use strand_text::{FontConfig, TEST_FONT_FAMILY, TextEngine, TextWorker, test_font_path};

/// What the binary will do: forward lifecycle hooks to the renderer.
struct Host {
    renderer: Renderer,
    /// For each non-empty paint: was text still being shaped?
    text_pending_at_paint: Vec<bool>,
    /// The presentation time of every paint.
    times: Vec<Duration>,
    /// Every paint that drew: its surface, buffer age and the alpha at
    /// the buffer's centre.
    drawn: Vec<(SurfaceId, u8, u8)>,
    /// For each entry of `drawn`: the buffer size and the time it was
    /// painted for (what a failed pose assert prints).
    drawn_at: Vec<(Size, Duration)>,
}

impl Host {
    fn new(renderer: Renderer) -> Self {
        Self {
            renderer,
            text_pending_at_paint: Vec::new(),
            times: Vec::new(),
            drawn: Vec::new(),
            drawn_at: Vec::new(),
        }
    }

    /// `surface`'s paints that drew from entry `from` on, as
    /// `age/alpha WxH @ms` with the time since the first of them.
    fn trace(&self, from: usize, surface: SurfaceId) -> Vec<String> {
        let paints = self.drawn.iter().zip(&self.drawn_at).skip(from);
        let mut first = None;
        paints
            .filter(|(d, _)| d.0 == surface)
            .map(|(d, (size, time))| {
                let t0 = *first.get_or_insert(*time);
                let ms = time.saturating_sub(t0).as_secs_f64() * 1000.0;
                format!("{}/{} {}x{} @{ms:.1}", d.1, d.2, size.w, size.h)
            })
            .collect()
    }

    /// `surface`'s paints that drew from entry `from` on, as (alpha at
    /// the centre, the time the frame was painted for).
    fn alphas(&self, from: usize, surface: SurfaceId) -> Vec<(u8, Duration)> {
        let paints = self.drawn.iter().zip(&self.drawn_at).skip(from);
        paints
            .filter(|(d, _)| d.0 == surface)
            .map(|(d, (_, time))| (d.2, *time))
            .collect()
    }
}

/// Two frames sampled at least this far apart show a fade moving.
///
/// Closer ones may repeat a value: a spring barely moves in a sliver of a
/// refresh. That happens on a new surface: its first frame, with no
/// presentation feedback yet, is painted for `now`, and its second, painted
/// on the first frame callback (which sway sends before the first frame's
/// feedback), for `now` again, anywhere from a few milliseconds to a
/// refresh later: CI run 37747149738 drew `[0, 0, 40, 99, ...]`, a second
/// frame sampled within about a millisecond of the first. (Feedback from
/// other surfaces does not give the phase on headless sway, whose output
/// restarts its frame timer at an arbitrary phase after going idle;
/// decisions.md, laptop-flakes.)
const MOVES_WITHIN: Duration = Duration::from_millis(4);

/// Asserts an enter fade as painted: `frames` are a new surface's paints,
/// first on, as (centre alpha, sample time). It starts near transparent
/// and ends opaque; it never falls; between any two frames sampled at
/// least [`MOVES_WITHIN`] apart it rises until it is nearly opaque; and
/// the fade takes several refreshes of sampled time, however few frames
/// a loaded machine managed to paint in it (CI and a loaded laptop drew
/// `[0, 253, ...]`, a stall nearly as long as the fade). So a pose that
/// snaps or sticks fails, and a slow machine does not.
fn assert_fades_in(frames: &[(u8, Duration)], what: &str, trace: &[String]) {
    assert!(frames.len() >= 3, "{what}: enter frames {trace:?}");
    assert!(
        frames[0].0 < 128,
        "{what}: starts near transparent: {trace:?}"
    );
    assert_eq!(frames.last().map(|f| f.0), Some(255), "{what}: {trace:?}");
    for w in frames.windows(2) {
        let ((a, ta), (b, tb)) = (w[0], w[1]);
        assert!(tb > ta, "{what}: sampled at rising times: {trace:?}");
        assert!(b >= a, "{what}: never fades back: {trace:?}");
        if a < 250 && tb - ta >= MOVES_WITHIN {
            assert!(b > a, "{what}: fades in frame by frame: {trace:?}");
        }
    }
    let nearly = frames.iter().find(|f| f.0 >= 250).map(|f| f.1);
    let span = nearly.map_or(Duration::ZERO, |t| t - frames[0].1);
    assert!(
        span >= Duration::from_millis(50),
        "{what}: the fade plays over several refreshes: {trace:?}"
    );
}

impl Painter for Host {
    fn paint(&mut self, surface: SurfaceId, target: &mut PaintTarget<'_>) -> Damage {
        let pending = self.renderer.text_pending();
        self.times.push(target.time);
        let age = target.age;
        let damage = self.renderer.paint(surface, target);
        if !damage.is_empty() {
            self.text_pending_at_paint.push(pending);
            let (w, h) = (target.size.w, target.size.h);
            let i = ((h / 2 * w + w / 2) * 4 + 3) as usize;
            let alpha = target.pixels.get(i).copied().unwrap_or(0);
            self.drawn.push((surface, age, alpha));
            self.drawn_at.push((target.size, target.time));
        }
        damage
    }

    fn wants_frame(&self, surface: SurfaceId) -> bool {
        self.renderer.wants_frame(surface)
    }

    fn opaque_region(&self, surface: SurfaceId) -> Damage {
        self.renderer.opaque_region(surface)
    }

    fn input_region(&self, surface: SurfaceId) -> Option<Vec<strand_scene::LogicalRect>> {
        self.renderer.input_region(surface)
    }
}

impl SurfaceHost for Host {
    fn surface_attached(&mut self, surface: SurfaceId, node: NodeId, _: Option<&Monitor>) {
        self.renderer.attach_surface(surface, node);
    }

    fn surface_configured(&mut self, surface: SurfaceId, size: Size, scale: Scale) {
        self.renderer.configure_surface(surface, size, scale);
    }

    fn surface_detached(&mut self, surface: SurfaceId) {
        self.renderer.detach_surface(surface);
    }

    fn frame_deadline(&self, surface: SurfaceId) -> Option<Instant> {
        self.renderer.frame_deadline(surface)
    }

    fn frame_dropped(&mut self, surface: SurfaceId) {
        self.renderer.invalidate(surface);
    }
}

const ROOT: NodeId = NodeId::new(0, 0);
const CLOCK: NodeId = NodeId::new(1, 0);
const SQUARE: NodeId = NodeId::new(2, 0);

fn rgb(c: &str) -> [u8; 3] {
    let c = Color::from_hex(c).unwrap();
    let to = |v: f32| (v * 255.0).round() as u8;
    [to(c.r), to(c.g), to(c.b)]
}

fn scene() -> SceneDiff {
    let mut d = SceneDiff::default();
    d.create(ROOT, NodeKind::Bar, None, 0);
    d.set(ROOT, Prop::Name, PropValue::Text("Top".into()));
    d.set(ROOT, Prop::Edge, PropValue::Keyword("top".into()));
    d.set(ROOT, Prop::Height, PropValue::Number(36.0));
    d.set(
        ROOT,
        Prop::Bg,
        PropValue::Color(Color::from_hex("#1e1e2e").unwrap()),
    );
    d.set(
        ROOT,
        Prop::Color,
        PropValue::Color(Color::from_hex("#ffffff").unwrap()),
    );
    d.set(
        ROOT,
        Prop::Font,
        PropValue::Font(Font {
            family: TEST_FONT_FAMILY.into(),
            size: 16.0,
            weight: 400,
        }),
    );
    d.create(CLOCK, NodeKind::Text, Some(ROOT), 0);
    d.set(CLOCK, Prop::Text, PropValue::Text("12:34".into()));
    d.set(CLOCK, Prop::X, PropValue::Number(20.0));
    d.set(CLOCK, Prop::Y, PropValue::Number(8.0));
    d.create(SQUARE, NodeKind::Box, Some(ROOT), 1);
    d.set(SQUARE, Prop::X, PropValue::Number(300.0));
    d.set(SQUARE, Prop::Y, PropValue::Number(8.0));
    d.set(SQUARE, Prop::Size, PropValue::Number(20.0));
    d.set(
        SQUARE,
        Prop::Bg,
        PropValue::Color(Color::from_hex("#f38ba8").unwrap()),
    );
    d
}

/// Applies a diff the way the binary's diff-channel callback will.
fn apply(mgr: &mut SurfaceManager<Host>, diff: SceneDiff) {
    let state = mgr.state_mut();
    let errors = state.host_mut().renderer.apply(diff);
    assert!(errors.is_empty(), "{errors:?}");
    let changes = state.host_mut().renderer.take_surface_changes();
    for (node, change) in changes {
        state.apply_surface_change(node, change);
    }
    state.poll();
}

#[test]
fn renderer_paints_a_bar_through_the_surface_manager() {
    let Some(sway) = Sway::start("renderer_paints_a_bar_through_the_surface_manager") else {
        return;
    };
    let font = std::fs::read(test_font_path()).unwrap();
    let engine = TextEngine::new(FontConfig::isolated(vec![Arc::new(font)]));
    let host = Host::new(Renderer::new(TextBackend::Inline(Box::new(engine))));
    let mut mgr = SurfaceManager::with_connection(sway.connect(), host, Config::default()).unwrap();
    apply(&mut mgr, scene());
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            let st = s.stats();
            st.commits > 0 && st.presented >= st.commits
        })
        .unwrap();
    assert!(ok, "{:?}", mgr.state().surfaces());
    let info = mgr.state().surfaces()[0].clone();
    assert_eq!(info.namespace, "strand-Top");
    assert_eq!(info.buffer_size, Size::new(1920, 36));
    // The opaque background was declared opaque.
    assert_eq!(info.stats.opaque_updates, 1);

    let shot = sway.grim("HEADLESS-1");
    let bg = rgb("#1e1e2e");
    assert_eq!(shot.rgb(1000, 18), bg);
    assert_eq!(shot.rgb(310, 18), rgb("#f38ba8"));
    // The clock's glyphs are drawn: some pixel in its box is light.
    let lit = (20..80).any(|x| (8..30).any(|y| shot.rgb(x, y)[0] > 0xc0));
    assert!(lit, "no text drawn");

    // Clock-tick-sized changes repaint only what moved, from the first
    // change on: the second buffer starts as a copy of the first frame
    // (copy-forward), so it is not painted in full.
    // Instant moves (`~ instant`): one frame each.
    for x in [500.0, 700.0, 900.0] {
        let mut d = SceneDiff::default();
        d.push(SceneOp::SetProp {
            id: SQUARE,
            prop: Prop::X,
            value: PropValue::Number(x),
            transition: Transition::Instant,
        });
        let commits = mgr.state().stats().commits;
        apply(&mut mgr, d);
        let ok = mgr
            .dispatch_until(WAIT, |s| {
                let st = s.stats();
                st.commits > commits && st.presented >= st.commits
            })
            .unwrap();
        assert!(ok);
        let damage = mgr.state().host().renderer.last_damage(info.id).unwrap();
        assert!(damage.area() <= 4 * 20 * 20, "move to {x}: {damage:?}");
    }
    std::thread::sleep(Duration::from_millis(50));
    let shot = sway.grim("HEADLESS-1");
    for x in [310, 510, 710] {
        assert_eq!(shot.rgb(x, 18), bg, "old square at {x}");
    }
    assert_eq!(shot.rgb(910, 18), rgb("#f38ba8"));
    assert!((20..80).any(|x| (8..30).any(|y| shot.rgb(x, y)[0] > 0xc0)));

    // Then it is idle: no frame callbacks pending, nothing painted.
    let before = mgr.state().stats();
    let t = Instant::now();
    mgr.dispatch(Some(Duration::from_millis(700))).unwrap();
    assert!(t.elapsed() >= Duration::from_millis(650), "woke while idle");
    assert_eq!(mgr.state().stats(), before);
}

/// With the real text worker, the first frame waits for its text (up to
/// the renderer's first-frame wait) instead of going out without it.
#[test]
fn first_frame_waits_for_its_text() {
    let Some(sway) = Sway::start("first_frame_waits_for_its_text") else {
        return;
    };
    let font = std::fs::read(test_font_path()).unwrap();
    let (ping, ping_source) = calloop::ping::make_ping().unwrap();
    let worker = TextWorker::spawn_with_waker(
        FontConfig::isolated(vec![Arc::new(font)]),
        Some(Box::new(move || ping.ping())),
    )
    .unwrap();
    let mut renderer = Renderer::new(TextBackend::Worker(worker));
    // Long enough that only the text's arrival can end the hold here.
    let wait = Duration::from_millis(800);
    renderer.set_first_frame_wait(wait);
    let mut mgr =
        SurfaceManager::with_connection(sway.connect(), Host::new(renderer), Config::default())
            .unwrap();
    // The binary's wiring: text delivered → `update`, then `poll`.
    mgr.loop_handle()
        .insert_source(ping_source, |_, _, state| {
            state.host_mut().renderer.update();
            state.poll();
        })
        .unwrap();
    let t = Instant::now();
    apply(&mut mgr, scene());
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            let st = s.stats();
            st.commits > 0 && st.presented + st.discarded >= st.commits
        })
        .unwrap();
    assert!(ok, "{:?}", mgr.state().surfaces());
    let first_commit = t.elapsed();
    let host = mgr.state().host();
    assert_eq!(
        host.text_pending_at_paint.first(),
        Some(&false),
        "the first frame went out while its text was being shaped"
    );
    assert_eq!(mgr.state().stats().commits, 1, "{:?}", mgr.state().stats());
    let shot = sway.grim("HEADLESS-1");
    let lit = (20..80).any(|x| (8..30).any(|y| shot.rgb(x, y)[0] > 0xc0));
    assert!(lit, "no text in the first frame");

    // The hold's deadline timer was cancelled by the paint: nothing wakes
    // the loop when it would have fired.
    let before = mgr.state().stats();
    let t = Instant::now();
    mgr.dispatch(Some(wait + Duration::from_millis(200)))
        .unwrap();
    assert!(
        t.elapsed() >= wait + Duration::from_millis(150),
        "woke after {:?}",
        t.elapsed()
    );
    assert_eq!(mgr.state().stats(), before);
    let mut gates = strand_test_support::gate::Gates::default();
    gates.check(first_commit < wait, || {
        format!("held until the deadline: {first_commit:?}")
    });
    gates.hold();
}

/// A spring runs one frame per refresh, sampled at predicted presentation
/// times, and once it settles the surface is truly idle: no frame
/// callbacks, no commits, no wakeups.
#[test]
fn springs_run_at_the_refresh_rate_then_the_surface_is_idle() {
    let Some(sway) = Sway::start("springs_run_at_the_refresh_rate_then_the_surface_is_idle") else {
        return;
    };
    let font = std::fs::read(test_font_path()).unwrap();
    let engine = TextEngine::new(FontConfig::isolated(vec![Arc::new(font)]));
    let host = Host::new(Renderer::new(TextBackend::Inline(Box::new(engine))));
    let mut mgr = SurfaceManager::with_connection(sway.connect(), host, Config::default()).unwrap();
    apply(&mut mgr, scene());
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            let st = s.stats();
            st.commits > 0 && st.presented >= st.commits
        })
        .unwrap();
    assert!(ok);
    let id = mgr.state().surfaces()[0].id;
    let before = mgr.state().stats();
    let painted = mgr.state().host().times.len();
    // `$motion.spatial` (the design's spring: no theme here) moves the
    // square and `$motion.effects` fades its colour.
    let mut d = SceneDiff::default();
    d.set(SQUARE, Prop::X, PropValue::Number(1200.0)).set(
        SQUARE,
        Prop::Bg,
        PropValue::Color(Color::from_hex("#89b4fa").unwrap()),
    );
    apply(&mut mgr, d);
    assert!(
        mgr.state().host().renderer.animating(id) || mgr.state().host().renderer.wants_frame(id)
    );
    let ok = mgr
        .dispatch_until(Duration::from_secs(5), |s| {
            !s.host().renderer.animating(id) && s.stats().presented >= s.stats().commits
        })
        .unwrap();
    assert!(ok, "never settled");
    let after = mgr.state().stats();
    let frames = after.commits - before.commits;
    assert!((8..=90).contains(&frames), "{frames} frames for one spring");
    // Each frame waited for the previous one's callback.
    assert!(after.frame_requests - before.frame_requests >= frames - 1);
    // Springs sampled increasing presentation times, about a refresh
    // apart (headless sway runs at 60 Hz): most frame-to-frame steps are
    // within a quarter of a refresh of it.
    let times = &mgr.state().host().times[painted..];
    assert!(times.windows(2).all(|w| w[0] < w[1]), "{times:?}");
    let refresh = Duration::from_micros(16_667);
    let steps: Vec<Duration> = times.windows(2).map(|w| w[1] - w[0]).collect();
    let near = steps
        .iter()
        .filter(|d| d.abs_diff(refresh) <= refresh / 4)
        .count();
    assert!(
        near * 4 >= steps.len() * 3,
        "{near} of {} steps near {refresh:?}: {steps:?}",
        steps.len()
    );
    let span = *times.last().unwrap() - times[0];
    assert!(
        span >= Duration::from_millis(100),
        "{span:?} over {} frames",
        times.len()
    );
    let frames = times.len();
    std::thread::sleep(Duration::from_millis(50));
    let shot = sway.grim("HEADLESS-1");
    assert_eq!(shot.rgb(1210, 18), rgb("#89b4fa"));
    assert_eq!(shot.rgb(310, 18), rgb("#1e1e2e"));

    // Settled: true idle. Nothing is requested, committed or painted, and
    // the loop does not wake.
    let idle = mgr.state().stats();
    let paints = mgr.state().host().times.len();
    let t = Instant::now();
    mgr.dispatch(Some(Duration::from_millis(700))).unwrap();
    assert!(t.elapsed() >= Duration::from_millis(650), "woke while idle");
    assert_eq!(mgr.state().stats(), idle);
    assert_eq!(mgr.state().host().times.len(), paints);
    assert!(!mgr.state().host().renderer.wants_frame(id));
    let mut gates = strand_test_support::gate::Gates::default();
    gates.check(span <= Duration::from_secs(3), || {
        format!("{span:?} over {frames} frames")
    });
    gates.hold();
}

const PANEL: NodeId = NodeId::new(20, 0);

/// Dispatches until `done`, waking the way the binary does: when a
/// paint leaves surface changes behind (`has_surface_changes`), the
/// host runs `update` and hands them to the manager.
fn run_until(
    mgr: &mut SurfaceManager<Host>,
    timeout: Duration,
    mut done: impl FnMut(&strand_surface::State<Host>) -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let state = mgr.state_mut();
        if state.host().renderer.has_surface_changes() {
            state.host_mut().renderer.update();
            for (node, change) in state.host_mut().renderer.take_surface_changes() {
                state.apply_surface_change(node, change);
            }
            state.poll();
        }
        if done(mgr.state()) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        mgr.dispatch(Some(Duration::from_millis(5))).unwrap();
    }
}

/// A panel whose `open` toggles plays its poses on screen: each open
/// makes a new surface (a fresh buffer: age 0) that fades and scales in
/// over several frames; each close plays the exit (the mirrored enter)
/// and then the surface is destroyed, with no other input.
#[test]
fn a_toggling_panel_plays_its_poses_and_goes_away() {
    let Some(sway) = Sway::start("a_toggling_panel_plays_its_poses_and_goes_away") else {
        return;
    };
    let font = std::fs::read(test_font_path()).unwrap();
    let engine = TextEngine::new(FontConfig::isolated(vec![Arc::new(font)]));
    let host = Host::new(Renderer::new(TextBackend::Inline(Box::new(engine))));
    let mut mgr = SurfaceManager::with_connection(sway.connect(), host, Config::default()).unwrap();
    let mut d = SceneDiff::default();
    d.create(PANEL, NodeKind::Panel, None, 0)
        .set(PANEL, Prop::Name, PropValue::Text("Pop".into()))
        .set(PANEL, Prop::Width, PropValue::Number(240.0))
        .set(PANEL, Prop::Height, PropValue::Number(120.0))
        .set(
            PANEL,
            Prop::Bg,
            PropValue::Color(Color::from_hex("#89b4fa").unwrap()),
        )
        .set(PANEL, Prop::Open, PropValue::Bool(false))
        .set(
            PANEL,
            Prop::Enter,
            PropValue::Pose(vec![
                (Prop::Opacity, PropValue::Number(0.0)),
                (Prop::Scale, PropValue::Number(0.9)),
            ]),
        );
    apply(&mut mgr, d);
    mgr.dispatch(Some(Duration::from_millis(50))).unwrap();
    assert!(mgr.state().surfaces_of(PANEL).is_empty(), "closed");
    for round in 0..2 {
        let opened = mgr.state().host().drawn.len();
        let mut d = SceneDiff::default();
        d.set(PANEL, Prop::Open, PropValue::Bool(true));
        apply(&mut mgr, d);
        let mut id = None;
        let ok = run_until(&mut mgr, Duration::from_secs(5), |s| {
            id = s.surfaces_of(PANEL).first().copied();
            id.is_some_and(|id| {
                s.host().drawn[opened..].iter().any(|p| p.0 == id)
                    && !s.host().renderer.wants_frame(id)
                    && s.stats().presented >= s.stats().commits
            })
        });
        assert!(ok, "round {round}: never settled open");
        // (The manager keeps a node's surface id across re-creations.)
        let id = id.unwrap();
        let host = mgr.state().host();
        let trace = host.trace(opened, id);
        let first = host.drawn[opened..].iter().find(|p| p.0 == id);
        assert_eq!(first.map(|p| p.1), Some(0), "a fresh buffer: {trace:?}");
        let what = format!("round {round}");
        assert_fades_in(&host.alphas(opened, id), &what, &trace);
        std::thread::sleep(Duration::from_millis(50));
        let shot = sway.grim("HEADLESS-1");
        assert_eq!(
            shot.rgb(960, 540),
            rgb("#89b4fa"),
            "round {round}: on screen"
        );

        let before = mgr.state().host().drawn.len();
        let mut d = SceneDiff::default();
        d.set(PANEL, Prop::Open, PropValue::Bool(false));
        apply(&mut mgr, d);
        assert_eq!(
            mgr.state().surfaces_of(PANEL),
            vec![id],
            "stays for its exit"
        );
        let ok = run_until(&mut mgr, Duration::from_secs(5), |s| {
            s.surfaces_of(PANEL).is_empty()
        });
        assert!(ok, "round {round}: never destroyed after its exit");
        let exit: Vec<u8> = mgr.state().host().drawn[before..]
            .iter()
            .filter(|p| p.0 == id)
            .map(|p| p.2)
            .collect();
        let exit_trace = mgr.state().host().trace(before, id);
        assert!(exit.len() >= 3, "round {round}: exit frames {exit_trace:?}");
        assert!(
            exit.windows(2).all(|w| w[1] <= w[0]) && exit[0] < 255,
            "fades out: {exit_trace:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
        mgr.dispatch(Some(Duration::from_millis(20))).unwrap();
        let shot = sway.grim("HEADLESS-1");
        assert_ne!(shot.rgb(960, 540), rgb("#89b4fa"), "round {round}: gone");
    }
}

const CARD: NodeId = NodeId::new(21, 0);

/// `panel Pop` as Rail's palette is written: no pose and no `bg` of its
/// own, a card in it with an `exit`, and a two-way `open`.
fn palette(keyboard: &str, scrim: bool) -> SceneDiff {
    let mut d = SceneDiff::default();
    d.create(PANEL, NodeKind::Panel, None, 0)
        .set(PANEL, Prop::Name, PropValue::Text("Pop".into()))
        .set(PANEL, Prop::Width, PropValue::Number(240.0))
        .set(PANEL, Prop::Height, PropValue::Number(120.0))
        .set(PANEL, Prop::Keyboard, PropValue::Keyword(keyboard.into()))
        .set(PANEL, Prop::Layer, PropValue::Keyword("overlay".into()))
        .set(
            PANEL,
            Prop::TwoWay,
            PropValue::List(vec![PropValue::Keyword("open".into())]),
        )
        .set(PANEL, Prop::Open, PropValue::Bool(false))
        .create(CARD, NodeKind::Col, Some(PANEL), 0)
        .set(CARD, Prop::Width, PropValue::Number(240.0))
        .set(CARD, Prop::Height, PropValue::Number(120.0))
        .set(
            CARD,
            Prop::Bg,
            PropValue::Color(Color::from_hex("#89b4fa").unwrap()),
        )
        .set(
            CARD,
            Prop::Exit,
            PropValue::Pose(vec![(Prop::Opacity, PropValue::Number(0.0))]),
        );
    if scrim {
        d.set(
            PANEL,
            Prop::Scrim,
            PropValue::Color(Color::new(0.0, 0.0, 0.0, 0.3)),
        );
    }
    d
}

fn set_open(mgr: &mut SurfaceManager<Host>, open: bool) {
    let mut d = SceneDiff::default();
    d.set(PANEL, Prop::Open, PropValue::Bool(open));
    apply(mgr, d);
}

/// Shows [`palette`] on the fake compositor and waits until it rests.
fn show_palette(fake: &Fake, keyboard: &str, scrim: bool) -> (SurfaceManager<Host>, SurfaceId) {
    let font = std::fs::read(test_font_path()).unwrap();
    let engine = TextEngine::new(FontConfig::isolated(vec![Arc::new(font)]));
    let host = Host::new(Renderer::new(TextBackend::Inline(Box::new(engine))));
    let conn = wayland_client::Connection::from_socket(fake.connect()).unwrap();
    let mut mgr = SurfaceManager::with_connection(conn, host, Config::default()).unwrap();
    apply(&mut mgr, palette(keyboard, scrim));
    set_open(&mut mgr, true);
    let mut id = None;
    let ok = run_until(&mut mgr, WAIT, |s| {
        id = s.surfaces_of(PANEL).first().copied();
        id.is_some_and(|id| {
            s.host().drawn.iter().any(|p| p.0 == id) && !s.host().renderer.wants_frame(id)
        })
    });
    assert!(ok, "never settled open: {:?}", fake.surfaces());
    run_until(&mut mgr, Duration::from_millis(50), |_| false);
    assert_eq!(made(fake), 1, "one surface shows it");
    (mgr, id.unwrap())
}

/// How many layer surfaces the panel has had, gone or not.
fn made(fake: &Fake) -> usize {
    fake.surfaces()
        .iter()
        .filter(|s| s.namespace.as_deref() == Some("strand-Pop"))
        .count()
}

/// A panel with no pose of its own stays up while its card leaves
/// (decisions.md panel-exit), on the layer surface it has: also one with
/// `keyboard: exclusive` and a scrim, whose click-away catcher has nothing
/// left to catch once it closes. A new surface would show nothing of the
/// exit, and the panel would go at once.
#[test]
fn a_closing_palette_plays_its_exit_on_the_surface_it_has() {
    let mut wrong = Vec::new();
    for (keyboard, scrim) in [
        ("none", true),
        ("on_demand", true),
        ("exclusive", false),
        ("exclusive", true),
    ] {
        let fake = Fake::compositor(SurfaceGlobals::default());
        let (mut mgr, id) = show_palette(&fake, keyboard, scrim);
        let before = mgr.state().host().drawn.len();
        let closed = Instant::now();
        set_open(&mut mgr, false);
        let ok = run_until(&mut mgr, WAIT, |s| s.surfaces_of(PANEL).is_empty());
        assert!(ok, "never closed");
        let took = closed.elapsed();
        run_until(&mut mgr, Duration::from_millis(50), |_| false);
        let (exit, made) = (mgr.state().host().trace(before, id), made(&fake));
        eprintln!(
            "keyboard {keyboard}, scrim {scrim}: {made} surfaces made, gone after {took:?}, \
             {} frames of its exit: {exit:?}",
            exit.len()
        );
        if made != 1 || exit.len() < 3 {
            wrong.push(format!(
                "keyboard {keyboard}, scrim {scrim}: {made} surfaces made, {} frames of its \
                 exit, gone after {took:?}",
                exit.len()
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Opened again while its card leaves, such a panel keeps its layer
/// surface too, and the card comes back on it.
#[test]
fn a_palette_opened_again_halfway_keeps_its_surface() {
    let mut wrong = Vec::new();
    for keyboard in ["none", "exclusive"] {
        let fake = Fake::compositor(SurfaceGlobals::default());
        let (mut mgr, id) = show_palette(&fake, keyboard, false);
        let before = mgr.state().host().drawn.len();
        set_open(&mut mgr, false);
        let ok = run_until(&mut mgr, WAIT, |s| {
            s.host().drawn[before..]
                .iter()
                .any(|p| p.0 == id && p.2 < 200)
        });
        assert!(ok, "keyboard {keyboard}: its exit never began");
        run_until(&mut mgr, Duration::ZERO, |_| false);
        assert_eq!(made(&fake), 1, "keyboard {keyboard}: closing");
        set_open(&mut mgr, true);
        let ok = run_until(&mut mgr, WAIT, |s| {
            s.host()
                .drawn
                .last()
                .is_some_and(|p| p.0 == id && p.2 == 255)
                && !s.host().renderer.wants_frame(id)
        });
        let trace = mgr.state().host().trace(before, id);
        assert!(ok, "keyboard {keyboard}: never came back: {trace:?}");
        run_until(&mut mgr, Duration::from_millis(50), |_| false);
        eprintln!(
            "keyboard {keyboard}: {} surfaces made, frames {trace:?}",
            made(&fake)
        );
        if made(&fake) != 1 {
            wrong.push(format!(
                "keyboard {keyboard}: {} surfaces made",
                made(&fake)
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

const TOASTS: NodeId = NodeId::new(30, 0);
const STACK: NodeId = NodeId::new(31, 0);
const TOAST: NodeId = NodeId::new(32, 0);

/// The design's toasts with one toast at a time: the diff that creates
/// the toast opens the content-sized panel, and the toast still fades in
/// over several frames; the diff that removes it closes the panel, and
/// the toast fades out before the surface is destroyed.
#[test]
fn a_lone_toast_plays_its_poses_as_its_panel_opens_and_closes() {
    let Some(sway) = Sway::start("a_lone_toast_plays_its_poses_as_its_panel_opens_and_closes")
    else {
        return;
    };
    let font = std::fs::read(test_font_path()).unwrap();
    let engine = TextEngine::new(FontConfig::isolated(vec![Arc::new(font)]));
    let host = Host::new(Renderer::new(TextBackend::Inline(Box::new(engine))));
    let mut mgr = SurfaceManager::with_connection(sway.connect(), host, Config::default()).unwrap();
    let mut d = SceneDiff::default();
    d.create(TOASTS, NodeKind::Panel, None, 0)
        .set(TOASTS, Prop::Name, PropValue::Text("Toasts".into()))
        .set(TOASTS, Prop::Open, PropValue::Bool(false))
        .create(STACK, NodeKind::Col, Some(TOASTS), 0)
        .set(STACK, Prop::Width, PropValue::Number(240.0));
    apply(&mut mgr, d);
    mgr.dispatch(Some(Duration::from_millis(50))).unwrap();
    assert!(mgr.state().surfaces_of(TOASTS).is_empty(), "closed");
    for round in 0..2 {
        let opened = mgr.state().host().drawn.len();
        let toast = NodeId::new(TOAST.index + round, 0);
        let mut d = SceneDiff::default();
        d.create(toast, NodeKind::Col, Some(STACK), 0)
            .set(toast, Prop::Height, PropValue::Number(120.0))
            .set(
                toast,
                Prop::Bg,
                PropValue::Color(Color::from_hex("#f38ba8").unwrap()),
            )
            .set(
                toast,
                Prop::Enter,
                PropValue::Pose(vec![(Prop::Opacity, PropValue::Number(0.0))]),
            )
            .set(
                toast,
                Prop::Exit,
                PropValue::Pose(vec![
                    (Prop::Opacity, PropValue::Number(0.0)),
                    (Prop::X, PropValue::Number(40.0)),
                ]),
            )
            .set(TOASTS, Prop::Open, PropValue::Bool(true));
        apply(&mut mgr, d);
        let mut id = None;
        let ok = run_until(&mut mgr, Duration::from_secs(5), |s| {
            id = s.surfaces_of(TOASTS).first().copied();
            id.is_some_and(|id| {
                s.host().drawn[opened..].iter().any(|p| p.0 == id)
                    && !s.host().renderer.wants_frame(id)
                    && s.stats().presented >= s.stats().commits
            })
        });
        assert!(ok, "round {round}: never settled open");
        let id = id.unwrap();
        // (A repeated starting value: see `MOVES_WITHIN`.)
        let host = mgr.state().host();
        let what = format!("round {round}");
        assert_fades_in(&host.alphas(opened, id), &what, &host.trace(opened, id));
        std::thread::sleep(Duration::from_millis(50));
        let shot = sway.grim("HEADLESS-1");
        assert_eq!(shot.rgb(960, 540), rgb("#f38ba8"), "round {round}: shown");

        let before = mgr.state().host().drawn.len();
        let mut d = SceneDiff::default();
        d.push(SceneOp::Remove {
            id: toast,
            window: false,
        });
        d.set(TOASTS, Prop::Open, PropValue::Bool(false));
        apply(&mut mgr, d);
        assert_eq!(
            mgr.state().surfaces_of(TOASTS),
            vec![id],
            "stays while the toast leaves"
        );
        let ok = run_until(&mut mgr, Duration::from_secs(5), |s| {
            s.surfaces_of(TOASTS).is_empty()
        });
        assert!(ok, "round {round}: never closed after the exit");
        let exit: Vec<u8> = mgr.state().host().drawn[before..]
            .iter()
            .filter(|p| p.0 == id)
            .map(|p| p.2)
            .collect();
        let exit_trace = mgr.state().host().trace(before, id);
        assert!(exit.len() >= 3, "round {round}: exit frames {exit_trace:?}");
        assert!(
            exit.windows(2).all(|w| w[1] <= w[0]) && exit[0] < 255,
            "fades out: {exit_trace:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
        mgr.dispatch(Some(Duration::from_millis(20))).unwrap();
        let shot = sway.grim("HEADLESS-1");
        assert_ne!(shot.rgb(960, 540), rgb("#f38ba8"), "round {round}: gone");
    }
}

/// (M6, decisions.md m6-w2-surface) Render's specs placed: a shadowed
/// layer surface's margin is never negative on a side it is anchored
/// to, so its buffer never passes its output's edge (Hyprland keeps a
/// popup on the monitor at its parent's buffer origin), while its box
/// stays where its own margin puts it. A floating bar, a flush bar, a
/// corner panel and a centred panel, each with a 24 px shadow.
#[test]
fn shadowed_layer_surfaces_stay_inside_their_anchored_edges() {
    use strand_scene::{Shadow, SurfaceChange};
    let shadow = PropValue::Shadow(vec![Shadow {
        x: 0.0,
        y: 6.0,
        blur: 24.0,
        spread: 0.0,
        color: Color::BLACK.with_alpha(0.35),
    }]);
    let margin = |m: [f32; 4]| PropValue::List(m.map(PropValue::Number).to_vec());
    let kw = |k: &str| PropValue::Keyword(k.into());
    let n = NodeId::new;
    let mut d = SceneDiff::new();
    d.create(n(1, 0), NodeKind::Bar, None, 0)
        .set(n(1, 0), Prop::Name, PropValue::Text("Floating".into()))
        .set(n(1, 0), Prop::Height, PropValue::Number(36.0))
        .set(n(1, 0), Prop::Margin, margin([4.0, 4.0, 0.0, 4.0]))
        .set(n(1, 0), Prop::Shadow, shadow.clone())
        .create(n(2, 0), NodeKind::Bar, None, 1)
        .set(n(2, 0), Prop::Name, PropValue::Text("Flush".into()))
        .set(n(2, 0), Prop::Edge, kw("bottom"))
        .set(n(2, 0), Prop::Height, PropValue::Number(30.0))
        .set(n(2, 0), Prop::Shadow, shadow.clone())
        .create(n(3, 0), NodeKind::Panel, None, 2)
        .set(n(3, 0), Prop::Name, PropValue::Text("Corner".into()))
        .set(n(3, 0), Prop::Anchor, kw("top_right"))
        .set(n(3, 0), Prop::Margin, margin([48.0, 4.0, 0.0, 0.0]))
        .set(n(3, 0), Prop::Width, PropValue::Number(300.0))
        .set(n(3, 0), Prop::Height, PropValue::Number(100.0))
        .set(n(3, 0), Prop::Shadow, shadow.clone())
        .create(n(4, 0), NodeKind::Panel, None, 3)
        .set(n(4, 0), Prop::Name, PropValue::Text("Centred".into()))
        .set(n(4, 0), Prop::Width, PropValue::Number(300.0))
        .set(n(4, 0), Prop::Height, PropValue::Number(100.0))
        .set(n(4, 0), Prop::Shadow, shadow);
    let font = std::fs::read(test_font_path()).unwrap();
    let engine = TextEngine::new(FontConfig::isolated(vec![Arc::new(font)]));
    let mut r = Renderer::new(TextBackend::Inline(Box::new(engine)));
    assert!(r.apply(d).is_empty());
    let mut specs = std::collections::HashMap::new();
    for (node, change) in r.take_surface_changes() {
        if let SurfaceChange::Created(s) | SurfaceChange::Updated { spec: s, .. } = change {
            specs.insert(node, s);
        }
    }
    for (node, own) in [
        (n(1, 0), [4, 4, 0, 4]),
        (n(2, 0), [0, 0, 0, 0]),
        (n(3, 0), [48, 4, 0, 0]),
        (n(4, 0), [0, 0, 0, 0]),
    ] {
        let spec = &specs[&node];
        let config = strand_surface::layer_config(spec).unwrap();
        let a = config.anchors;
        let anchored = [a.top, a.right, a.bottom, a.left];
        for side in 0..4 {
            if anchored[side] {
                assert!(
                    config.margin[side] >= 0,
                    "{}: margin {:?} passes an anchored edge (overhang {:?})",
                    spec.namespace(),
                    config.margin,
                    config.overhang
                );
                // The box keeps its place: margin plus overhang is the
                // surface's own margin.
                assert_eq!(
                    config.margin[side] + config.overhang[side],
                    own[side],
                    "{}",
                    spec.namespace()
                );
            }
        }
    }
    // The centred panel, anchored nowhere, keeps all of its shadow.
    let c = strand_surface::layer_config(&specs[&n(4, 0)]).unwrap();
    assert!(c.overhang.iter().all(|o| *o > 0), "{:?}", c.overhang);
}

const ISLE_BAR: NodeId = NodeId::new(40, 0);
const ISLE_ANCHOR: NodeId = NodeId::new(41, 0);
const ISLE_POPUP: NodeId = NodeId::new(42, 0);
const ISLE_CARD: NodeId = NodeId::new(43, 0);
const ISLE_PANEL: NodeId = NodeId::new(44, 0);
const ISLE_PANEL_CARD: NodeId = NodeId::new(45, 0);

/// (m6-owner-fixes, owner-testing.md gap 26) `attach: top` keeps a set
/// margin, so a negative one takes an attached surface over its bar to
/// the screen's edge, where its fillets meet: on headless sway, under a
/// 36 px top bar, a popup of the bar with `attach: top; margin: -36, 0,
/// 0` and an overlay panel with the same are drawn from y 0, over the
/// bar, their corners on the edge square and a concave fillet of their
/// radius beside each (filled along the edge, the bar showing through by
/// the box's side). Before, `attach:` made the gap 0 whatever the
/// margin, so both opened below the bar at y 36.
#[test]
fn attached_surfaces_with_a_negative_margin_grow_out_of_the_screens_edge() {
    let Some(sway) =
        Sway::start("attached_surfaces_with_a_negative_margin_grow_out_of_the_screens_edge")
    else {
        return;
    };
    let font = std::fs::read(test_font_path()).unwrap();
    let engine = TextEngine::new(FontConfig::isolated(vec![Arc::new(font)]));
    let host = Host::new(Renderer::new(TextBackend::Inline(Box::new(engine))));
    let mut mgr = SurfaceManager::with_connection(sway.connect(), host, Config::default()).unwrap();
    let kw = |k: &str| PropValue::Keyword(k.into());
    let num = PropValue::Number;
    let over = || PropValue::List(vec![num(-36.0), num(0.0), num(0.0)]);
    let bg = |c: &str| PropValue::Color(Color::from_hex(c).unwrap());
    let mut d = SceneDiff::default();
    d.create(ISLE_BAR, NodeKind::Bar, None, 0)
        .set(ISLE_BAR, Prop::Name, PropValue::Text("Top".into()))
        .set(ISLE_BAR, Prop::Edge, kw("top"))
        .set(ISLE_BAR, Prop::Height, num(36.0))
        .set(ISLE_BAR, Prop::Bg, bg("#1e1e2e"))
        .set(
            ISLE_BAR,
            Prop::Pad,
            PropValue::Insets(Insets {
                left: 400.0,
                ..Insets::default()
            }),
        )
        // The popup's anchor: 100 wide at x 400, so the popup's box is
        // centred at 450.
        .create(ISLE_ANCHOR, NodeKind::Box, Some(ISLE_BAR), 0)
        .set(ISLE_ANCHOR, Prop::Width, num(100.0))
        .set(ISLE_ANCHOR, Prop::Height, num(20.0))
        .create(ISLE_POPUP, NodeKind::Popup, Some(ISLE_ANCHOR), 0)
        .set(ISLE_POPUP, Prop::Open, PropValue::Bool(true))
        .set(ISLE_POPUP, Prop::Attach, kw("top"))
        .set(ISLE_POPUP, Prop::Margin, over())
        .set(ISLE_POPUP, Prop::Width, num(200.0))
        .set(ISLE_POPUP, Prop::Height, num(80.0))
        .create(ISLE_CARD, NodeKind::Box, Some(ISLE_POPUP), 0)
        .set(ISLE_CARD, Prop::Width, num(200.0))
        .set(ISLE_CARD, Prop::Height, num(80.0))
        .set(ISLE_CARD, Prop::Bg, bg("#f38ba8"))
        .set(ISLE_CARD, Prop::Radius, num(14.0))
        // A panel above the bar (`overlay`), centred at the top: past
        // the bar's exclusive zone unless its margin takes it over.
        .create(ISLE_PANEL, NodeKind::Panel, None, 1)
        .set(ISLE_PANEL, Prop::Name, PropValue::Text("Isle".into()))
        .set(ISLE_PANEL, Prop::Layer, kw("overlay"))
        .set(ISLE_PANEL, Prop::Anchor, kw("top"))
        .set(ISLE_PANEL, Prop::Attach, kw("top"))
        .set(ISLE_PANEL, Prop::Margin, over())
        .set(ISLE_PANEL, Prop::Width, num(200.0))
        .set(ISLE_PANEL, Prop::Height, num(80.0))
        .create(ISLE_PANEL_CARD, NodeKind::Box, Some(ISLE_PANEL), 0)
        .set(ISLE_PANEL_CARD, Prop::Width, num(200.0))
        .set(ISLE_PANEL_CARD, Prop::Height, num(80.0))
        .set(ISLE_PANEL_CARD, Prop::Bg, bg("#a6e3a1"))
        .set(ISLE_PANEL_CARD, Prop::Radius, num(14.0));
    apply(&mut mgr, d);
    let ok = run_until(&mut mgr, WAIT, |s| {
        let shown = |node| {
            s.surfaces_of(node)
                .first()
                .and_then(|id| s.surface(*id))
                .is_some_and(|i| i.stats.commits > 0)
        };
        shown(ISLE_BAR)
            && shown(ISLE_POPUP)
            && shown(ISLE_PANEL)
            && s.stats().presented >= s.stats().commits
    });
    assert!(ok, "{:?}", mgr.state().surfaces());
    std::thread::sleep(Duration::from_millis(50));
    mgr.dispatch(Some(Duration::from_millis(20))).unwrap();
    let shot = sway.grim("HEADLESS-1");
    let bar = rgb("#1e1e2e");
    assert_eq!(shot.rgb(1500, 18), bar, "the bar");
    for (what, colour, x0) in [
        ("the popup", rgb("#f38ba8"), 350u32),
        ("the panel", rgb("#a6e3a1"), 860),
    ] {
        let (mid, x1) = (x0 + 100, x0 + 200);
        assert_eq!(shot.rgb(mid, 0), colour, "{what} reaches the screen's edge");
        assert_eq!(shot.rgb(mid, 18), colour, "{what} covers the bar");
        assert_eq!(shot.rgb(mid, 79), colour, "{what} is 80 tall");
        assert_ne!(shot.rgb(mid, 81), colour, "{what} ends at 80");
        assert_eq!(shot.rgb(x0, 0), colour, "{what}: square on the edge");
        assert_eq!(shot.rgb(x1 - 1, 0), colour, "{what}: square on the edge");
        assert_ne!(shot.rgb(x0, 79), colour, "{what}: round away from it");
        // The fillets: filled along the edge past the box's sides, the
        // bar showing through by them (concave), nothing below them.
        assert_eq!(shot.rgb(x0 - 4, 0), colour, "{what}: the left fillet");
        assert_eq!(shot.rgb(x1 + 3, 0), colour, "{what}: the right fillet");
        assert_eq!(shot.rgb(x0 - 12, 10), bar, "{what}: concave on the left");
        assert_eq!(shot.rgb(x1 + 11, 10), bar, "{what}: concave on the right");
        assert_eq!(
            shot.rgb(x0 - 4, 20),
            bar,
            "{what}: nothing below the fillet"
        );
    }
}
