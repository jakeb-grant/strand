//! The surface manager against the fake compositor (strand-fake-wayland),
//! for the protocols sway 1.9 in CI lacks (the alpha modifier,
//! `ext-background-effect-v1`) and for capability combinations no one
//! compositor has. Real compositors are covered by tests/sway.rs and the
//! compositor matrix (crates/strand/tests/compositor_matrix.rs).

mod common;

use std::time::{Duration, Instant};

use common::{TestHost, WAIT, layer_spec};
use strand_fake_wayland::{Cmd, Fake, SurfaceGlobals};
use strand_scene::{CompositorCaps, NodeId, NodeKind, Scale, Size, SurfaceChange, SurfaceId};
use strand_surface::{Config, Monitor, SurfaceManager};
use wayland_client::Connection;

const PANEL: NodeId = NodeId::new(7, 0);

/// A surface manager connected to `fake`.
fn manager(fake: &Fake) -> SurfaceManager<TestHost> {
    let conn = Connection::from_socket(fake.connect()).expect("a connection to the fake");
    SurfaceManager::with_connection(conn, TestHost::default(), Config::default())
        .expect("surface manager starts")
}

/// Shows `panel Dash` (400×300, top right) and waits for its first frame.
fn show_panel(fake: &Fake, mgr: &mut SurfaceManager<TestHost>) {
    let spec = layer_spec(NodeKind::Panel, "Dash", "top_right", 400.0, 300.0);
    mgr.state_mut()
        .apply_surface_change(PANEL, SurfaceChange::Created(spec));
    let ok = mgr
        .dispatch_until(WAIT, |s| s.surfaces().iter().any(|i| i.stats.commits > 0))
        .unwrap();
    assert!(ok, "the panel never painted: {:?}", mgr.state().surfaces());
    let ok = mgr
        .dispatch_until(WAIT, |_| {
            fake.layer("strand-Dash")
                .first()
                .is_some_and(|s| s.buffer_commits > 0)
        })
        .unwrap();
    assert!(
        ok,
        "the fake never saw the panel's buffer: {:?}",
        fake.surfaces()
    );
}

/// The manager binds the M4 globals and tells the host what the
/// compositor offers once, before any surface is configured; the
/// background effect counts only with its blur capability, and a change
/// of that capability is reported again.
#[test]
fn capabilities_are_reported_once_the_globals_are_bound() {
    let fake = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&fake);
    let ok = mgr
        .dispatch_until(WAIT, |s| !s.host().caps.is_empty())
        .unwrap();
    assert!(ok, "no capabilities reported");
    // The blur capability may come in the wakeup after the first report.
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.host().caps.last().is_some_and(|c| c.background_effect)
        })
        .unwrap();
    assert!(ok, "blur never reported: {:?}", mgr.state().host().caps);
    let want = CompositorCaps {
        alpha_modifier: true,
        viewporter: true,
        single_pixel_buffer: true,
        background_effect: true,
        session_lock: false,
        data_device: false,
        hyprland: false,
    };
    assert_eq!(mgr.state().host().caps.last(), Some(&want));
    assert_eq!(mgr.state().compositor_caps(), want);
    assert!(want.delegates_poses());
    // Reported only when they change.
    let n = mgr.state().host().caps.len();
    show_panel(&fake, &mut mgr);
    assert_eq!(mgr.state().host().caps.len(), n, "no change, no report");
    // The compositor stops blurring (a setting turned off): reported.
    fake.cmd(Cmd::SetEffectCapabilities(0));
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.host().caps.last().is_some_and(|c| !c.background_effect)
        })
        .unwrap();
    assert!(ok, "the lost capability was not reported");
    assert!(!mgr.state().compositor_caps().background_effect);
    assert_eq!(mgr.state().host().caps.len(), n + 1);
}

/// A compositor with none of the optional protocols reports none, and a
/// background effect manager that cannot blur does not count.
#[test]
fn a_bare_compositor_reports_no_capabilities() {
    let bare = SurfaceGlobals {
        viewporter: false,
        single_pixel_buffer: false,
        alpha_modifier: false,
        background_effect: None,
        ..SurfaceGlobals::default()
    };
    let fake = Fake::compositor(bare);
    let mut mgr = manager(&fake);
    let ok = mgr
        .dispatch_until(WAIT, |s| !s.host().caps.is_empty())
        .unwrap();
    assert!(ok, "no capabilities reported");
    assert_eq!(mgr.state().host().caps, [CompositorCaps::default()]);
    // A panel still maps, on shm alone.
    show_panel(&fake, &mut mgr);

    let no_blur = SurfaceGlobals {
        background_effect: Some(0),
        ..SurfaceGlobals::default()
    };
    let fake = Fake::compositor(no_blur);
    let mut mgr = manager(&fake);
    let ok = mgr
        .dispatch_until(WAIT, |s| !s.host().caps.is_empty())
        .unwrap();
    assert!(ok, "no capabilities reported");
    common::pump(&mut mgr, Duration::from_millis(100));
    let caps = mgr.state().host().caps.clone();
    assert!(
        caps.iter()
            .all(|c| !c.background_effect && c.alpha_modifier),
        "{caps:?}"
    );
}

/// Paints the panel once more (new content) and waits for its commit.
fn repaint(mgr: &mut SurfaceManager<TestHost>) {
    let id = mgr.state().surfaces_of(PANEL)[0];
    let before = mgr.state().surface(id).unwrap().stats.commits;
    // A square moved: new content to paint.
    let x = before as f32 * 3.0 % 300.0;
    mgr.state_mut()
        .host_mut()
        .set_square(Some(strand_scene::LogicalRect::new(x, 10.0, 20.0, 20.0)));
    mgr.state_mut().poll();
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.surface(id).is_some_and(|i| i.stats.commits > before)
        })
        .unwrap();
    assert!(ok, "the panel did not paint again");
}

fn rounded(w: u32, h: u32, r: f32) -> strand_scene::BlurRegion {
    strand_scene::BlurRegion {
        rect: strand_scene::Rect::new(0, 0, w, h),
        radii: [r; 4],
        radius: 24.0,
    }
}

/// Waits until the fake's panel has had `n` blur regions committed.
fn wait_blur_sets(fake: &Fake, mgr: &mut SurfaceManager<TestHost>, n: usize) {
    let ok = mgr
        .dispatch_until(WAIT, |_| {
            fake.layer("strand-Dash")
                .first()
                .is_some_and(|s| s.blur_sets.len() >= n)
        })
        .unwrap();
    assert!(
        ok,
        "expected {n} blur regions: {:?}",
        fake.layer("strand-Dash")
    );
}

/// The blur ladder's first rung: a node with `blur` asks the compositor
/// to blur behind its rounded box. The region goes with the frame's
/// commit, follows the rounded corners (the corner pixel is out, the
/// edges' middles are in), is sent again only when the shape changes
/// (frames with the same shape send nothing), and is set to null once
/// nothing asks for blur.
#[test]
fn the_blur_region_follows_the_rounded_shape_and_changes_only_with_it() {
    let fake = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&fake);
    mgr.state_mut().host_mut().blur = vec![rounded(400, 300, 16.0)];
    show_panel(&fake, &mut mgr);
    wait_blur_sets(&fake, &mut mgr, 1);
    let rec = &fake.layer("strand-Dash")[0];
    let region = rec.blur.clone().expect("a blur region");
    assert!(region.contains(200, 150) && region.contains(200, 0) && region.contains(0, 150));
    assert!(!region.contains(0, 0) && !region.contains(399, 299) && !region.contains(2, 2));
    let full = 400 * 300;
    let corners = 4.0 * (16.0f64 * 16.0) * (1.0 - std::f64::consts::PI / 4.0);
    let missing = full as f64 - region.area() as f64;
    assert!(
        missing >= corners && missing < corners + 4.0 * 2.0 * 16.0,
        "the region leaves out about the corners: {missing} px (the corners are {corners})"
    );
    // The commit that carried it attached a buffer (it rode the frame).
    assert!(rec.buffer_commits >= 1);
    let id = mgr.state().surfaces_of(PANEL)[0];
    let info = mgr.state().surface(id).unwrap();
    assert!(info.blur_region.as_ref().is_some_and(|r| !r.is_empty()));
    // Frames with the same shape send nothing.
    for _ in 0..3 {
        repaint(&mut mgr);
    }
    common::pump(&mut mgr, Duration::from_millis(50));
    assert_eq!(fake.layer("strand-Dash")[0].blur_sets.len(), 1);
    assert_eq!(mgr.state().surface(id).unwrap().stats.blur_updates, 1);
    // A new radius is a new shape.
    mgr.state_mut().host_mut().blur = vec![rounded(400, 300, 4.0)];
    repaint(&mut mgr);
    wait_blur_sets(&fake, &mut mgr, 2);
    let region = fake.layer("strand-Dash")[0].blur.clone().unwrap();
    assert!(region.contains(2, 2) && !region.contains(0, 0));
    // Nothing asks for blur: null.
    mgr.state_mut().host_mut().blur.clear();
    repaint(&mut mgr);
    wait_blur_sets(&fake, &mut mgr, 3);
    let rec = &fake.layer("strand-Dash")[0];
    assert_eq!(rec.blur_sets.last(), Some(&None), "a null region");
    assert!(rec.blur.is_none());
    repaint(&mut mgr);
    common::pump(&mut mgr, Duration::from_millis(50));
    assert_eq!(fake.layer("strand-Dash")[0].blur_sets.len(), 3);
}

/// Without the blur capability nothing is sent (render draws the tint);
/// when the compositor starts blurring, the region of the last frame is
/// sent at once, with a commit of its own.
#[test]
fn no_blur_region_until_the_compositor_blurs() {
    let fake = Fake::compositor(SurfaceGlobals {
        background_effect: Some(0),
        ..SurfaceGlobals::default()
    });
    let mut mgr = manager(&fake);
    mgr.state_mut().host_mut().blur = vec![rounded(400, 300, 12.0)];
    show_panel(&fake, &mut mgr);
    repaint(&mut mgr);
    common::pump(&mut mgr, Duration::from_millis(50));
    assert!(fake.layer("strand-Dash")[0].blur_sets.is_empty());
    fake.cmd(Cmd::SetEffectCapabilities(1));
    wait_blur_sets(&fake, &mut mgr, 1);
    assert!(fake.layer("strand-Dash")[0].blur.is_some());
    // A surface whose frames ask for no blur never sends a region.
    let fake = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&fake);
    show_panel(&fake, &mut mgr);
    repaint(&mut mgr);
    common::pump(&mut mgr, Duration::from_millis(50));
    let rec = &fake.layer("strand-Dash")[0];
    assert!(rec.blur_sets.is_empty(), "{rec:?}");
    assert_eq!(mgr.state().stats().blur_updates, 0);
}

/// `panel Dash` with `scrim:` in `color` (and, with `clicks`, `keyboard:
/// exclusive` and a two-way `open`, as the launcher).
fn scrim_spec(color: Option<strand_scene::Color>, clicks: bool) -> strand_scene::SurfaceSpec {
    let mut spec = layer_spec(NodeKind::Panel, "Dash", "top_right", 400.0, 300.0);
    spec.scrim = color;
    if clicks {
        spec.keyboard = strand_scene::Keyboard::Exclusive;
        spec.open_two_way = true;
    }
    spec
}

const DIM: strand_scene::Color = strand_scene::Color::new(0.0, 0.0, 0.0, 0.3);

/// Waits until the fake has a live layer surface `ns` matching `want`.
fn wait_layer(
    fake: &Fake,
    mgr: &mut SurfaceManager<TestHost>,
    ns: &str,
    want: impl Fn(&strand_fake_wayland::SurfaceRecord) -> bool,
) -> strand_fake_wayland::SurfaceRecord {
    let ok = mgr
        .dispatch_until(WAIT, |_| {
            fake.layer(ns).iter().any(|s| !s.destroyed && want(s))
        })
        .unwrap();
    assert!(ok, "{ns}: {:?}", fake.surfaces());
    fake.layer(ns)
        .into_iter()
        .find(|s| !s.destroyed && want(s))
        .unwrap()
}

/// `scrim:` on a panel is one single-pixel buffer the viewporter scales
/// over the usable area, on its own layer surface with an empty input
/// region (clicks pass through a scrim alone), on the layer below the
/// panel's: a `top` panel rises to `overlay`, its scrim on `top` (two
/// layer surfaces on one layer stack in an order the protocol leaves
/// open). A new colour is a new pixel on the same surface (the panel
/// stays), and taking the scrim away destroys it.
#[test]
fn a_scrim_is_one_single_pixel_under_the_panel() {
    let fake = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&fake);
    mgr.state_mut()
        .apply_surface_change(PANEL, SurfaceChange::Created(scrim_spec(Some(DIM), false)));
    let rec = wait_layer(&fake, &mut mgr, "strand-Dash-scrim", |s| s.buffer.is_some());
    let a = (0.3 * f64::from(u32::MAX)).round() as u32;
    let Some(strand_fake_wayland::BufferKind::SinglePixel([0, 0, 0, got])) = rec.buffer else {
        panic!("not a black single pixel: {rec:?}");
    };
    assert!(got.abs_diff(a) < 300, "{got} vs {a}");
    assert_eq!(rec.viewport, Some((1920, 1080)));
    assert!(
        rec.input.as_ref().is_some_and(|r| r.area() == 0),
        "clicks pass through: {rec:?}"
    );
    // zwlr_layer_shell_v1: top 2, overlay 3.
    assert_eq!(rec.layer, Some(2), "the scrim on top");
    assert_eq!(
        fake.layer("strand-Dash")[0].layer,
        Some(3),
        "the panel above it"
    );
    assert!(fake.layer("strand-Dash-click-away").is_empty());
    let id = mgr.state().surfaces_of(PANEL)[0];
    let info = mgr.state().surface(id).unwrap();
    assert_eq!(info.scrim, Some(DIM));
    assert!(!info.click_away);

    // A new colour: the same surfaces, a new pixel.
    let red = strand_scene::Color::new(1.0, 0.0, 0.0, 0.5);
    mgr.state_mut().apply_surface_change(
        PANEL,
        SurfaceChange::Updated {
            spec: scrim_spec(Some(red), false),
            recreate: false,
        },
    );
    let rec = wait_layer(
        &fake,
        &mut mgr,
        "strand-Dash-scrim",
        |s| matches!(s.buffer, Some(strand_fake_wayland::BufferKind::SinglePixel([r, 0, 0, _])) if r > 0),
    );
    let Some(strand_fake_wayland::BufferKind::SinglePixel([r, _, _, a])) = rec.buffer else {
        unreachable!()
    };
    assert!(r.abs_diff(a) <= 1, "premultiplied: {r} vs {a}");
    assert_eq!(
        fake.layer("strand-Dash-scrim").len(),
        1,
        "recoloured in place"
    );
    assert_eq!(mgr.state().surfaces_of(PANEL), [id], "the panel stays");
    assert_eq!(mgr.state().surface(id).unwrap().scrim, Some(red));

    // No scrim: it goes, and the panel is back on `top`.
    mgr.state_mut().apply_surface_change(
        PANEL,
        SurfaceChange::Updated {
            spec: scrim_spec(None, false),
            recreate: false,
        },
    );
    let ok = mgr
        .dispatch_until(WAIT, |_| {
            fake.layer("strand-Dash-scrim").is_empty()
                && fake
                    .layer("strand-Dash")
                    .iter()
                    .any(|s| s.layer == Some(2) && s.buffer.is_some())
        })
        .unwrap();
    assert!(ok, "{:?}", fake.surfaces());
    let id = mgr.state().surfaces_of(PANEL)[0];
    assert_eq!(mgr.state().surface(id).unwrap().scrim, None);
}

/// Without single-pixel buffers the scrim is one shm pixel the viewporter
/// scales; without the viewporter too, a buffer as large as the area.
#[test]
fn a_scrim_falls_back_to_shm() {
    let fake = Fake::compositor(SurfaceGlobals {
        single_pixel_buffer: false,
        ..SurfaceGlobals::default()
    });
    let mut mgr = manager(&fake);
    mgr.state_mut()
        .apply_surface_change(PANEL, SurfaceChange::Created(scrim_spec(Some(DIM), false)));
    let rec = wait_layer(&fake, &mut mgr, "strand-Dash-scrim", |s| s.buffer.is_some());
    assert_eq!(
        rec.buffer,
        Some(strand_fake_wayland::BufferKind::Shm {
            width: 1,
            height: 1
        })
    );
    assert_eq!(rec.viewport, Some((1920, 1080)));

    let fake = Fake::compositor(SurfaceGlobals {
        single_pixel_buffer: false,
        viewporter: false,
        ..SurfaceGlobals::default()
    });
    let mut mgr = manager(&fake);
    mgr.state_mut()
        .apply_surface_change(PANEL, SurfaceChange::Created(scrim_spec(Some(DIM), false)));
    let rec = wait_layer(&fake, &mut mgr, "strand-Dash-scrim", |s| s.buffer.is_some());
    assert_eq!(
        rec.buffer,
        Some(strand_fake_wayland::BufferKind::Shm {
            width: 1920,
            height: 1080
        })
    );
}

/// A panel with a scrim and click-away gets one surface for both: the
/// click-away catcher, coloured, with its hole for the panel, on the
/// layer below it.
#[test]
fn the_scrim_is_the_click_away_catcher() {
    let fake = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&fake);
    mgr.state_mut()
        .apply_surface_change(PANEL, SurfaceChange::Created(scrim_spec(Some(DIM), true)));
    let rec = wait_layer(&fake, &mut mgr, "strand-Dash-click-away", |s| {
        s.buffer.is_some() && s.input.is_some()
    });
    assert!(
        matches!(
            rec.buffer,
            Some(strand_fake_wayland::BufferKind::SinglePixel([0, 0, 0, a])) if a > 0
        ),
        "{rec:?}"
    );
    let input = rec.input.unwrap();
    assert!(
        input.contains(10, 10) && !input.contains(1900, 100),
        "a hole for the panel"
    );
    assert_eq!(rec.layer, Some(2));
    assert!(
        fake.layer("strand-Dash-scrim").is_empty(),
        "one surface, not two"
    );
    let id = mgr.state().surfaces_of(PANEL)[0];
    let ok = mgr
        .dispatch_until(WAIT, |s| s.surface(id).is_some_and(|i| i.click_away))
        .unwrap();
    assert!(ok);
    assert_eq!(mgr.state().surface(id).unwrap().scrim, Some(DIM));
}

/// A monitor plugged in while a click-away panel is open on another one
/// gets a catcher of its own, over the whole output and with no hole: a
/// click there is a click away from the panel too.
#[test]
fn a_hotplugged_output_gets_a_click_away_catcher() {
    let fake = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&fake);
    let ok = mgr
        .dispatch_until(WAIT, |s| !s.host().monitors_added.is_empty())
        .unwrap();
    assert!(ok, "no monitor");
    let first = mgr.state().host().monitors_added[0]
        .0
        .id
        .as_str()
        .to_string();
    let mut spec = scrim_spec(None, true);
    spec.screens = strand_scene::Screens::Named(vec![first]);
    mgr.state_mut()
        .apply_surface_change(PANEL, SurfaceChange::Created(spec));
    wait_layer(&fake, &mut mgr, "strand-Dash-click-away", |s| {
        s.buffer.is_some() && s.input.is_some()
    });
    assert_eq!(fake.layer("strand-Dash-click-away").len(), 1);

    fake.cmd(Cmd::AddOutput("HOT-1", 1280, 720));
    let ok = mgr
        .dispatch_until(WAIT, |s| s.host().monitors_added.len() == 2)
        .unwrap();
    assert!(ok, "the new output never came");
    // A catcher's commit brings no event back: poll the fake.
    let mapped = || {
        fake.layer("strand-Dash-click-away")
            .iter()
            .filter(|c| c.buffer.is_some())
            .count()
    };
    let deadline = Instant::now() + WAIT;
    while mapped() < 2 && Instant::now() < deadline {
        common::pump(&mut mgr, Duration::from_millis(50));
    }
    assert_eq!(
        mapped(),
        2,
        "no catcher on the new output: {:?}",
        fake.surfaces()
    );
    let catchers = fake.layer("strand-Dash-click-away");
    assert_eq!(catchers.len(), 2, "{catchers:?}");
    assert!(
        catchers.iter().any(|c| c.input.is_none()),
        "the new one has no hole: {catchers:?}"
    );
    assert_eq!(fake.layer("strand-Dash").len(), 1, "the panel stays one");
}

/// A click-away panel the user put on `overlay` keeps its layer when it
/// gains a scrim, so its catcher moves: from the panel's layer (a
/// transparent catcher) to the one below (the scrim), and back when the
/// scrim goes. The panel itself is never made again. On sway 1.9 a
/// coloured catcher left on the panel's own layer would dim the panel.
#[test]
fn a_scrim_toggled_on_an_overlay_panel_moves_its_catcher() {
    let fake = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&fake);
    let spec = |color| {
        let mut s = scrim_spec(color, true);
        s.layer = Some(strand_scene::Layer::Overlay);
        s
    };
    mgr.state_mut()
        .apply_surface_change(PANEL, SurfaceChange::Created(spec(None)));
    // zwlr_layer_shell_v1: bottom 1, top 2, overlay 3.
    let rec = wait_layer(&fake, &mut mgr, "strand-Dash-click-away", |s| {
        s.configured.is_some()
    });
    assert_eq!(rec.layer, Some(3), "transparent, on the panel's layer");
    let panel = wait_layer(&fake, &mut mgr, "strand-Dash", |s| s.buffer.is_some());
    assert_eq!(panel.layer, Some(3));
    let id = mgr.state().surfaces_of(PANEL)[0];
    let panels = fake
        .surfaces()
        .iter()
        .filter(|s| s.namespace.as_deref() == Some("strand-Dash"))
        .count();

    // A scrim: the catcher goes one layer down, coloured.
    mgr.state_mut().apply_surface_change(
        PANEL,
        SurfaceChange::Updated {
            spec: spec(Some(DIM)),
            recreate: false,
        },
    );
    let rec = wait_layer(
        &fake,
        &mut mgr,
        "strand-Dash-click-away",
        |s| matches!(s.buffer, Some(strand_fake_wayland::BufferKind::SinglePixel([0, 0, 0, a])) if a > 0),
    );
    assert_eq!(rec.layer, Some(2), "the scrim below the panel");
    assert_eq!(
        fake.layer("strand-Dash-click-away").len(),
        1,
        "{:?}",
        fake.surfaces()
    );
    assert_eq!(
        fake.layer("strand-Dash")[0].layer,
        Some(3),
        "the panel stays"
    );
    assert_eq!(mgr.state().surfaces_of(PANEL), [id]);

    // No scrim: back on the panel's layer, transparent.
    mgr.state_mut().apply_surface_change(
        PANEL,
        SurfaceChange::Updated {
            spec: spec(None),
            recreate: false,
        },
    );
    wait_layer(&fake, &mut mgr, "strand-Dash-click-away", |s| {
        s.layer == Some(3)
            && matches!(
                s.buffer,
                Some(strand_fake_wayland::BufferKind::SinglePixel([_, _, _, 0]))
            )
    });
    assert_eq!(
        fake.layer("strand-Dash-click-away").len(),
        1,
        "{:?}",
        fake.surfaces()
    );
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.surface(id)
                .is_some_and(|i| i.click_away && i.scrim.is_none())
        })
        .unwrap();
    assert!(ok, "{:?}", mgr.state().surfaces());
    assert_eq!(
        fake.surfaces()
            .iter()
            .filter(|s| s.namespace.as_deref() == Some("strand-Dash"))
            .count(),
        panels,
        "the panel was never made again"
    );
}

/// The pose `k` of `n` on its way from `from` to rest.
fn pose_at(from: strand_scene::SurfacePose, k: u32, n: u32) -> strand_scene::SurfacePose {
    let f = 1.0 - k as f32 / n as f32;
    strand_scene::SurfacePose {
        opacity: 1.0 + (from.opacity - 1.0) * f,
        scale: 1.0 + (from.scale - 1.0) * f,
        offset: strand_scene::LogicalPoint::new(from.offset.x * f, from.offset.y * f),
    }
}

/// Compositor-animated poses (M4): a pose the painter reports goes to
/// the compositor as surface state, the alpha multiplier, the viewport's
/// destination and the layer surface's margins, frame by frame; frames
/// that drew nothing commit it with no buffer; it ends at rest (full
/// opacity, the logical size, the placed margins).
#[test]
fn poses_go_to_the_compositor_without_buffers() {
    use strand_scene::{LogicalPoint, SurfacePose};
    let fake = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&fake);
    let from = SurfacePose {
        opacity: 0.0,
        scale: 0.5,
        offset: LogicalPoint::new(100.0, 20.0),
    };
    let n = 8;
    mgr.state_mut().host_mut().poses = (0..=n).map(|k| pose_at(from, k, n)).collect();
    show_panel(&fake, &mut mgr);
    let id = mgr.state().surfaces_of(PANEL)[0];
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.host().poses.is_empty()
                && fake
                    .layer("strand-Dash")
                    .first()
                    .is_some_and(|r| r.alpha == Some(u32::MAX))
        })
        .unwrap();
    assert!(
        ok,
        "the pose never settled: {:?}",
        fake.layer("strand-Dash")
    );
    common::pump(&mut mgr, Duration::from_millis(100));
    let rec = fake.layer("strand-Dash")[0].clone();
    // One buffer (the content at rest): every later pose was a bare
    // commit.
    assert_eq!(rec.buffer_commits, 1, "{rec:?}");
    assert!(rec.commits > n as usize, "{rec:?}");
    // The first frame went out with the start pose, opacity rising after.
    assert_eq!(rec.alpha_sets.first(), Some(&0), "{rec:?}");
    assert!(
        rec.alpha_sets.windows(2).all(|w| w[1] > w[0]),
        "{:?}",
        rec.alpha_sets
    );
    assert_eq!(rec.alpha, Some(u32::MAX));
    // Half size first; at rest the logical size on the fractional path,
    // unset (the buffer scale sizes it) on the integer one.
    assert_eq!(
        rec.viewport_sets.first(),
        Some(&Some((200, 150))),
        "{rec:?}"
    );
    let fractional = mgr.state().surface(id).unwrap().fractional;
    let rest = fractional.then_some((400, 300));
    assert_eq!(rec.viewport, rest, "fractional: {fractional}");
    // `top_right`: x moves by the right margin, y by the top one; back
    // at the placed margins (0) at rest.
    assert_eq!(rec.margin, Some([0, 0, 0, 0]), "{rec:?}");
    let info = mgr.state().surface(id).unwrap();
    assert_eq!(info.pose, SurfacePose::IDENTITY);
    assert_eq!(info.stats.poses, n as u64 + 1, "{:?}", info.stats);
    assert_eq!(info.stats.commits, 1);
}

/// A pose's offset reaches the margins: mid-way through a slide the
/// compositor has the right margin shrunk by the offset and the top one
/// grown, and a spec change meanwhile (a new size) keeps them.
#[test]
fn a_pose_offset_moves_the_margins_and_survives_a_reconfigure() {
    use strand_scene::{LogicalPoint, SurfacePose};
    let fake = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&fake);
    let held = SurfacePose {
        offset: LogicalPoint::new(30.0, 12.0),
        ..SurfacePose::IDENTITY
    };
    mgr.state_mut().host_mut().poses = [held].into_iter().collect();
    show_panel(&fake, &mut mgr);
    let ok = mgr
        .dispatch_until(WAIT, |_| {
            fake.layer("strand-Dash")
                .first()
                .is_some_and(|r| r.margin == Some([12, -30, 0, 0]))
        })
        .unwrap();
    assert!(ok, "{:?}", fake.layer("strand-Dash"));
    let spec = layer_spec(NodeKind::Panel, "Dash", "top_right", 300.0, 200.0);
    mgr.state_mut().apply_surface_change(
        PANEL,
        SurfaceChange::Updated {
            spec,
            recreate: false,
        },
    );
    let ok = mgr
        .dispatch_until(WAIT, |_| {
            fake.layer("strand-Dash")
                .first()
                .is_some_and(|r| r.configured == Some((300, 200)))
        })
        .unwrap();
    assert!(ok, "{:?}", fake.layer("strand-Dash"));
    common::pump(&mut mgr, Duration::from_millis(100));
    assert_eq!(
        fake.layer("strand-Dash")[0].margin,
        Some([12, -30, 0, 0]),
        "the reconfigure kept the pose's margins"
    );
}

/// Without the alpha modifier no multiplier is ever set, though the
/// rest of a pose still goes out (render delegates nothing there, as
/// `CompositorCaps::delegates_poses` is false; this is the manager's
/// side only).
#[test]
fn no_alpha_modifier_no_multiplier() {
    use strand_scene::SurfacePose;
    let fake = Fake::compositor(SurfaceGlobals {
        alpha_modifier: false,
        ..SurfaceGlobals::default()
    });
    let mut mgr = manager(&fake);
    let half = SurfacePose {
        opacity: 0.5,
        ..SurfacePose::IDENTITY
    };
    mgr.state_mut().host_mut().poses = [half].into_iter().collect();
    show_panel(&fake, &mut mgr);
    common::pump(&mut mgr, Duration::from_millis(100));
    let rec = &fake.layer("strand-Dash")[0];
    assert_eq!(rec.alpha, None, "{rec:?}");
    assert!(rec.alpha_sets.is_empty());
}

/// An opaque region that changes on a frame that drew nothing (a
/// delegated fade settling: render claims the box only at full opacity)
/// goes out with that frame's bare commit, not only with a buffer.
#[test]
fn an_opaque_region_rides_a_bare_commit() {
    use strand_scene::SurfacePose;
    let fake = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&fake);
    show_panel(&fake, &mut mgr);
    common::pump(&mut mgr, Duration::from_millis(100));
    let id = mgr.state().surfaces_of(PANEL)[0];
    let info = mgr.state().surface(id).unwrap();
    assert!(info.opaque_region.is_empty());
    assert_eq!(info.stats.commits, 1);
    let bare = fake.layer("strand-Dash")[0].commits;
    // The fade ends: no new content, but the box is opaque now.
    let host = mgr.state_mut().host_mut();
    host.opaque = true;
    host.poses = [SurfacePose::IDENTITY].into_iter().collect();
    mgr.state_mut().poll();
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.surface(id).is_some_and(|i| !i.opaque_region.is_empty())
        })
        .unwrap();
    assert!(ok, "{:?}", mgr.state().surface(id));
    common::pump(&mut mgr, Duration::from_millis(100));
    let info = mgr.state().surface(id).unwrap();
    assert_eq!(info.stats.commits, 1, "no buffer: {:?}", info.stats);
    assert_eq!(info.stats.opaque_updates, 1, "{:?}", info.stats);
    let rec = &fake.layer("strand-Dash")[0];
    assert_eq!(rec.buffer_commits, 1, "{rec:?}");
    assert!(rec.commits > bare, "a bare commit carried it: {rec:?}");
}

/// While the compositor scales a surface, its surface-local coordinates
/// are the destination's: the opaque and blur regions go out scaled
/// with the pose (a 400 × 300 panel at half size claims and blurs only
/// its 200 × 150), and back at full size at rest.
#[test]
fn regions_follow_a_delegated_scale() {
    use strand_scene::SurfacePose;
    let fake = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&fake);
    let half = SurfacePose {
        scale: 0.5,
        ..SurfacePose::IDENTITY
    };
    {
        let host = mgr.state_mut().host_mut();
        host.opaque = true;
        host.blur = vec![rounded(400, 300, 16.0)];
        host.poses = [half].into_iter().collect();
    }
    show_panel(&fake, &mut mgr);
    wait_blur_sets(&fake, &mut mgr, 1);
    common::pump(&mut mgr, Duration::from_millis(100));
    let id = mgr.state().surfaces_of(PANEL)[0];
    let info = mgr.state().surface(id).unwrap();
    assert_eq!(info.pose, half);
    assert_eq!(
        info.opaque_region,
        vec![strand_scene::Rect::new(0, 0, 200, 150)],
        "{info:?}"
    );
    let rec = &fake.layer("strand-Dash")[0];
    assert_eq!(rec.viewport, Some((200, 150)), "{rec:?}");
    let blur = rec.blur.clone().expect("a blur region");
    assert!(blur.contains(100, 75) && blur.contains(100, 0) && blur.contains(0, 75));
    assert!(!blur.contains(0, 0) && !blur.contains(201, 75) && !blur.contains(100, 151));
    let corners = 4.0 * (8.0f64 * 8.0) * (1.0 - std::f64::consts::PI / 4.0);
    let missing = (200 * 150) as f64 - blur.area() as f64;
    assert!(
        (missing - corners).abs() < 4.0 * 8.0,
        "the half-size corners are left out: {missing} px (about {corners})"
    );
    // At rest: the whole box again.
    mgr.state_mut().host_mut().poses = [SurfacePose::IDENTITY].into_iter().collect();
    mgr.state_mut().poll();
    wait_blur_sets(&fake, &mut mgr, 2);
    common::pump(&mut mgr, Duration::from_millis(100));
    let info = mgr.state().surface(id).unwrap();
    assert_eq!(
        info.opaque_region,
        vec![strand_scene::Rect::new(0, 0, 400, 300)]
    );
    let blur = fake.layer("strand-Dash")[0].blur.clone().unwrap();
    assert!(blur.contains(399, 150) && blur.contains(200, 299));
}

/// A popup grab's keyboard over a `keyboard: none` bar on a compositor
/// that keeps the bar focused when it gives `exclusive` back, as the
/// fake does (sway does too, but sends the leave it owes with the next
/// grab's enter). A real focus loss after the next grab (a lock,
/// another exclusive surface) still reaches the grabbing popup; a
/// leave and enter for the bar arriving together (sway's late leave)
/// does not. (gap 31) The held leave that turns out real also tells the
/// host no Strand surface has the keys, so `keyboard` stops showing the
/// lock keys as they were when it had them.
#[test]
fn a_grabbing_popup_loses_the_keyboard_after_an_earlier_release() {
    use strand_scene::{InputEvent, LogicalRect, SurfaceSpec};
    const BAR: NodeId = NodeId::new(1, 0);
    const POPUP: NodeId = NodeId::new(2, 0);
    let fake = Fake::builder()
        .toplevel_list(false)
        .surfaces(SurfaceGlobals::default())
        .seats(1)
        .start();
    let mut mgr = manager(&fake);
    mgr.state_mut()
        .apply_surface_change(BAR, SurfaceChange::Created(common::bar_spec("Top", 36.0)));
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.surfaces_of(BAR)
                .first()
                .and_then(|id| s.surface(*id))
                .is_some_and(|i| i.stats.commits > 0)
        })
        .unwrap();
    assert!(ok, "the bar maps");
    let bar = mgr.state().surfaces_of(BAR)[0];
    fake.cmd(Cmd::KeyboardEnter("strand-Top"));
    let ok = mgr
        .dispatch_until(WAIT, |s| s.keyboard_focus() == Some(bar))
        .unwrap();
    assert!(ok, "the bar has keyboard focus");
    fake.cmd(Cmd::LockedModifiers(1 << 1));
    let caps_on = Some(strand_surface::KeyboardState {
        caps_lock: true,
        num_lock: false,
        layout: None,
        // The fake's keymap has one layout it does not name.
        layouts: vec![String::new()],
        ..Default::default()
    });
    let ok = mgr
        .dispatch_until(WAIT, |s| s.host().keyboard_states.last() == Some(&caps_on))
        .unwrap();
    assert!(ok, "caps lock: {:?}", mgr.state().host().keyboard_states);

    let popup = |open: bool| {
        let mut spec = SurfaceSpec::resolve(NodeKind::Popup, |_| None::<&strand_scene::PropValue>);
        spec.name = Some("Calendar".into());
        spec.parent = Some(BAR);
        spec.anchor_rect = Some(LogicalRect::new(100.0, 8.0, 60.0, 20.0));
        spec.width = Some(200.0);
        spec.height = Some(120.0);
        spec.open_two_way = true;
        spec.open = open;
        spec
    };
    // A key press, then a grabbing popup: it has the keys.
    let open = |mgr: &mut SurfaceManager<TestHost>, first: bool| {
        fake.cmd(Cmd::Key(1, true));
        fake.cmd(Cmd::Key(1, false));
        let n = mgr.state().host().input.len();
        let ok = mgr
            .dispatch_until(WAIT, |s| {
                s.host().input[n..]
                    .iter()
                    .any(|e| matches!(e, InputEvent::Key { .. }))
            })
            .unwrap();
        assert!(ok, "the press reached the bar");
        let change = if first {
            SurfaceChange::Created(popup(true))
        } else {
            SurfaceChange::Updated {
                spec: popup(true),
                recreate: false,
            }
        };
        // Opened by the key press (`SceneDiff::press`).
        let serial = *mgr.state().host().press_serials.last().unwrap();
        mgr.state_mut().set_popup_cause(POPUP, Some(serial));
        mgr.state_mut().apply_surface_change(POPUP, change);
        let ok = mgr
            .dispatch_until(WAIT, |s| {
                s.surfaces_of(POPUP).first().is_some_and(|p| {
                    s.host()
                        .input
                        .contains(&InputEvent::KeyboardEnter { surface: *p })
                        && s.host()
                            .input
                            .iter()
                            .rposition(|e| *e == InputEvent::KeyboardEnter { surface: *p })
                            >= Some(n)
                })
            })
            .unwrap();
        assert!(ok, "the popup has the keys: {:?}", mgr.state().host().input);
        assert!(mgr.state().holds_keyboard_for_popup(bar));
        mgr.state().surfaces_of(POPUP)[0]
    };
    let close = |mgr: &mut SurfaceManager<TestHost>| {
        mgr.state_mut().apply_surface_change(
            POPUP,
            SurfaceChange::Updated {
                spec: popup(false),
                recreate: false,
            },
        );
        let ok = mgr
            .dispatch_until(WAIT, |s| s.surfaces_of(POPUP).is_empty())
            .unwrap();
        assert!(ok, "closed");
        assert!(!mgr.state().holds_keyboard_for_popup(bar));
    };
    fn leaves_in(host: &TestHost, p: strand_scene::SurfaceId) -> usize {
        host.input
            .iter()
            .filter(|e| **e == InputEvent::KeyboardLeave { surface: p })
            .count()
    }
    let leaves = |mgr: &SurfaceManager<TestHost>, p| leaves_in(mgr.state().host(), p);

    // Opened and closed: the bar gives `exclusive` back while focused,
    // and the fake sends no leave for it.
    let _ = open(&mut mgr, true);
    close(&mut mgr);
    common::pump(&mut mgr, Duration::from_millis(50));
    assert_eq!(mgr.state().keyboard_focus(), Some(bar));

    // Sway's late leave: a leave and an enter for the bar together,
    // right after the next grab. The popup keeps the keys.
    let p = open(&mut mgr, false);
    let before = leaves(&mgr, p);
    fake.cmd(Cmd::KeyboardEnter("strand-Top"));
    common::pump(&mut mgr, Duration::from_millis(100));
    assert_eq!(mgr.state().keyboard_focus(), Some(bar));
    assert_eq!(leaves(&mgr, p), before, "{:?}", mgr.state().host().input);
    close(&mut mgr);

    // No leave owed: the next grab comes with no leave or enter, and a
    // real focus loss later reaches the grabbing popup.
    let p = open(&mut mgr, false);
    common::pump(&mut mgr, Duration::from_millis(50));
    let before = leaves(&mgr, p);
    fake.cmd(Cmd::KeyboardLeave);
    let ok = mgr
        .dispatch_until(WAIT, |s| leaves_in(s.host(), p) > before)
        .unwrap();
    assert!(
        ok,
        "the grabbing popup lost the keyboard: {:?}",
        mgr.state().host().input
    );
    assert_eq!(mgr.state().keyboard_focus(), None);
    assert_eq!(
        mgr.state().host().keyboard_states.last(),
        Some(&None),
        "no Strand surface has the keys: {:?}",
        mgr.state().host().keyboard_states
    );
}

/// Hyprland and labwc give a bar's popup the keyboard itself: the bar,
/// `exclusive` while the popup has its grab, gets it first, then a leave
/// for the bar and an enter for the popup, and the same again from a popup
/// to the one nested in it. None of them lost it: a leave closes an
/// `open: <->` popup, so a calendar a click opened closed at once. A
/// keyboard that really goes tells them all, the topmost first, and one
/// that goes to another surface of the shell tells them before that one.
#[test]
fn a_keyboard_moving_onto_a_popup_leaves_nothing() {
    use strand_scene::{InputEvent, LogicalRect, SurfaceSpec};
    const BAR: NodeId = NodeId::new(1, 0);
    const MENU: NodeId = NodeId::new(2, 0);
    const SUB: NodeId = NodeId::new(3, 0);
    const OTHER: NodeId = NodeId::new(4, 0);
    let fake = Fake::builder()
        .toplevel_list(false)
        .surfaces(SurfaceGlobals::default())
        .seats(1)
        .start();
    let mut mgr = manager(&fake);
    for (node, name) in [(BAR, "Top"), (OTHER, "Other")] {
        // It has the keyboard of its own.
        let mut spec = common::bar_spec(name, 36.0);
        spec.keyboard = strand_scene::Keyboard::OnDemand;
        mgr.state_mut()
            .apply_surface_change(node, SurfaceChange::Created(spec));
        let ok = mgr
            .dispatch_until(WAIT, |s| {
                s.surfaces_of(node)
                    .first()
                    .and_then(|id| s.surface(*id))
                    .is_some_and(|i| i.stats.commits > 0)
            })
            .unwrap();
        assert!(ok, "{name} maps");
    }
    let (bar, other) = (
        mgr.state().surfaces_of(BAR)[0],
        mgr.state().surfaces_of(OTHER)[0],
    );
    fake.cmd(Cmd::KeyboardEnter("strand-Top"));
    let ok = mgr
        .dispatch_until(WAIT, |s| s.keyboard_focus() == Some(bar))
        .unwrap();
    assert!(ok, "the bar has keyboard focus");

    // Opened by a key press on what has the keys, so with a grab; then the
    // compositor moves the keyboard onto it.
    let open = |mgr: &mut SurfaceManager<TestHost>, node, parent| {
        let n = mgr.state().host().input.len();
        fake.cmd(Cmd::Key(1, true));
        fake.cmd(Cmd::Key(1, false));
        let ok = mgr
            .dispatch_until(WAIT, |s| {
                s.host().input[n..]
                    .iter()
                    .any(|e| matches!(e, InputEvent::Key { .. }))
            })
            .unwrap();
        assert!(ok, "the press came");
        let mut spec = SurfaceSpec::resolve(NodeKind::Popup, |_| None::<&strand_scene::PropValue>);
        spec.name = Some("Menu".into());
        spec.parent = Some(parent);
        spec.anchor_rect = Some(LogicalRect::new(10.0, 8.0, 60.0, 20.0));
        spec.width = Some(200.0);
        spec.height = Some(120.0);
        spec.open_two_way = true;
        spec.open = true;
        let serial = *mgr.state().host().press_serials.last().unwrap();
        mgr.state_mut().set_popup_cause(node, Some(serial));
        mgr.state_mut()
            .apply_surface_change(node, SurfaceChange::Created(spec));
        let grabs = mgr.state().stats().grabs;
        let ok = mgr
            .dispatch_until(WAIT, |s| {
                s.surfaces_of(node)
                    .first()
                    .and_then(|id| s.surface(*id))
                    .is_some_and(|i| i.stats.commits > 0)
            })
            .unwrap();
        assert!(ok, "the popup maps");
        assert!(grabs > 0, "with a grab");
        let id = mgr.state().surfaces_of(node)[0];
        fake.cmd(Cmd::KeyboardToPopup);
        let ok = mgr
            .dispatch_until(WAIT, |s| s.keyboard_focus() == Some(id))
            .unwrap();
        assert!(ok, "the keyboard is on the popup");
        common::pump(mgr, Duration::from_millis(120));
        id
    };
    let left = |mgr: &SurfaceManager<TestHost>, n: usize| -> Vec<_> {
        mgr.state().host().input[n..]
            .iter()
            .filter_map(|e| match e {
                InputEvent::KeyboardLeave { surface } => Some(*surface),
                _ => None,
            })
            .collect()
    };
    // At a click in an `on_demand` panel sway sends a leave and an enter
    // for that same panel, with no popup open.
    fake.cmd(Cmd::KeyboardEnter("strand-Top"));
    common::pump(&mut mgr, Duration::from_millis(120));
    assert_eq!(left(&mgr, 0), [], "{:?}", mgr.state().host().input);

    // One that has the keys hears it once: as they begin to go to it, not
    // again as the compositor gives it the keyboard.
    let entered = |mgr: &SurfaceManager<TestHost>, id| {
        let on = InputEvent::KeyboardEnter { surface: id };
        let input = &mgr.state().host().input;
        input.iter().filter(|e| **e == on).count()
    };
    let menu = open(&mut mgr, MENU, BAR);
    assert_eq!(left(&mgr, 0), [], "{:?}", mgr.state().host().input);
    assert_eq!(entered(&mgr, menu), 1);
    let sub = open(&mut mgr, SUB, MENU);
    assert_eq!(left(&mgr, 0), [], "{:?}", mgr.state().host().input);
    assert_eq!(entered(&mgr, sub), 1);

    // It goes for good: all three hear it.
    let n = mgr.state().host().input.len();
    fake.cmd(Cmd::KeyboardLeave);
    let ok = mgr
        .dispatch_until(WAIT, |s| s.keyboard_focus().is_none())
        .unwrap();
    assert!(ok, "no focus left");
    assert_eq!(left(&mgr, n), [sub, menu, bar]);

    // Back, then onto the other bar: they hear it before that one does.
    fake.cmd(Cmd::KeyboardToPopup);
    let ok = mgr
        .dispatch_until(WAIT, |s| s.keyboard_focus() == Some(sub))
        .unwrap();
    assert!(ok, "the popup has it again");
    let n = mgr.state().host().input.len();
    fake.cmd(Cmd::KeyboardEnter("strand-Other"));
    let ok = mgr
        .dispatch_until(WAIT, |s| s.keyboard_focus() == Some(other))
        .unwrap();
    assert!(ok, "the other bar has it");
    assert_eq!(left(&mgr, n), [sub, menu, bar]);
    assert_eq!(
        mgr.state().host().input.last(),
        Some(&InputEvent::KeyboardEnter { surface: other })
    );

    // Leaving a popup that closes meanwhile, it leaves the one below.
    fake.cmd(Cmd::KeyboardToPopup);
    let ok = mgr
        .dispatch_until(WAIT, |s| s.keyboard_focus() == Some(sub))
        .unwrap();
    assert!(ok, "the popup has it once more");
    let n = mgr.state().host().input.len();
    fake.cmd(Cmd::KeyboardLeave);
    common::pump(&mut mgr, Duration::from_millis(10));
    mgr.state_mut()
        .apply_surface_change(SUB, SurfaceChange::Removed);
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.host().input[n..].contains(&InputEvent::KeyboardLeave { surface: menu })
        })
        .unwrap();
    assert!(ok, "the menu was left: {:?}", mgr.state().host().input);
}

/// (gap 31) The lock keys reported on an enter are the compositor's
/// state then, never what they were when Strand last had the keys
/// (`wl_keyboard.modifiers` goes only to the focused client): Caps Lock
/// on, the keys leave, Caps Lock goes off elsewhere, and the next enter
/// reports it off, without first saying it is on.
#[test]
fn an_enter_reports_the_lock_keys_of_now_not_of_the_last_focus() {
    use strand_surface::KeyboardState;
    const BAR: NodeId = NodeId::new(1, 0);
    let fake = Fake::builder()
        .toplevel_list(false)
        .surfaces(SurfaceGlobals::default())
        .seats(1)
        .start();
    let mut mgr = manager(&fake);
    mgr.state_mut()
        .apply_surface_change(BAR, SurfaceChange::Created(common::bar_spec("Top", 36.0)));
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.surfaces_of(BAR)
                .first()
                .and_then(|id| s.surface(*id))
                .is_some_and(|i| i.stats.commits > 0)
        })
        .unwrap();
    assert!(ok, "the bar maps");
    let caps = |on: bool| {
        Some(KeyboardState {
            caps_lock: on,
            num_lock: false,
            layout: None,
            layouts: vec![String::new()],
            ..Default::default()
        })
    };
    let wait_for = |mgr: &mut SurfaceManager<TestHost>, want: Option<KeyboardState>| {
        let ok = mgr
            .dispatch_until(WAIT, |s| s.host().keyboard_states.last() == Some(&want))
            .unwrap();
        assert!(ok, "{want:?}: {:?}", mgr.state().host().keyboard_states);
    };

    fake.cmd(Cmd::KeyboardEnter("strand-Top"));
    wait_for(&mut mgr, caps(false));
    fake.cmd(Cmd::LockedModifiers(1 << 1));
    wait_for(&mut mgr, caps(true));
    fake.cmd(Cmd::KeyboardLeave);
    wait_for(&mut mgr, None);
    // Off while another client has the keys: Strand is not told.
    fake.cmd(Cmd::LockedModifiers(0));
    common::pump(&mut mgr, Duration::from_millis(50));
    let left = mgr.state().host().keyboard_states.len();
    assert_eq!(mgr.state().host().keyboard_states.last(), Some(&None));

    fake.cmd(Cmd::KeyboardEnter("strand-Top"));
    wait_for(&mut mgr, caps(false));
    common::pump(&mut mgr, Duration::from_millis(50));
    assert_eq!(
        mgr.state().host().keyboard_states[left..],
        [caps(false)],
        "no stale state on the enter"
    );
}

/// (M4) The fake configures a surface only when its own request changes
/// (as a compositor that does not configure siblings again may): a
/// panel beside our bar is placed again when the live bar's exclusive
/// zone drops to none (`height: 0`) and when it comes back, though the
/// panel gets no configure of its own (`origin.rs`, `Surface::zone_on`).
#[test]
fn a_zone_that_drops_to_none_places_the_others_again() {
    let fake = Fake::compositor(SurfaceGlobals {
        xdg_output: true,
        ..SurfaceGlobals::default()
    });
    let mut mgr = manager(&fake);
    mgr.state_mut().apply_surface_change(
        common::BAR,
        SurfaceChange::Created(common::bar_spec("Top", 36.0)),
    );
    // On every screen: the fake sends no `wl_surface.enter`, so a
    // focused panel would never learn its output.
    let mut spec = layer_spec(NodeKind::Panel, "Dash", "top_right", 400.0, 300.0);
    spec.screens = strand_scene::Screens::All;
    mgr.state_mut()
        .apply_surface_change(PANEL, SurfaceChange::Created(spec));
    let origin = |s: &strand_surface::State<TestHost>| {
        s.surfaces_of(PANEL)
            .first()
            .and_then(|id| s.surface(*id))
            .and_then(|i| i.origin)
    };
    let wait = |mgr: &mut SurfaceManager<TestHost>, want: (i32, i32)| {
        let ok = mgr
            .dispatch_until(WAIT, |s| origin(s) == Some(want))
            .unwrap();
        assert!(
            ok,
            "the panel placed at {want:?}: {:?}, told {:?}",
            origin(mgr.state()),
            mgr.state().host().placed
        );
    };
    wait(&mut mgr, (1520, 36));
    let configures = |mgr: &SurfaceManager<TestHost>| {
        let s = mgr.state();
        s.surfaces_of(PANEL)
            .first()
            .and_then(|id| s.surface(*id))
            .map(|i| i.stats.configures)
    };
    let before = configures(&mgr);
    for (height, y) in [(0.0, 0), (36.0, 36)] {
        mgr.state_mut().apply_surface_change(
            common::BAR,
            SurfaceChange::Updated {
                spec: common::bar_spec("Top", height),
                recreate: false,
            },
        );
        wait(&mut mgr, (1520, y));
    }
    assert_eq!(configures(&mgr), before, "the panel got no configure");
}

/// (M6, the review of 66c2f03) A popup sits where its configure put it
/// on its parent: when the parent moves with no configure of the popup's
/// own (the bar's zone beside the panel dropping to none and coming
/// back), the popup is placed again with it, and the host is told, so
/// its place on the parent (`id.box`) stays right. A popup whose parent
/// has no origin (a focused panel whose output is not known: the fake
/// sends no `wl_surface.enter`) has none either, and the host is told
/// nothing for it.
#[test]
fn a_popup_moves_with_its_parent() {
    use strand_scene::{LogicalRect, SurfaceSpec};
    const POPUP: NodeId = NodeId::new(8, 0);
    let popup_of = |parent: NodeId| {
        let mut spec = SurfaceSpec::resolve(NodeKind::Popup, |_| None::<&strand_scene::PropValue>);
        spec.name = Some("Menu".into());
        spec.parent = Some(parent);
        spec.anchor_rect = Some(LogicalRect::new(10.0, 10.0, 40.0, 20.0));
        spec.width = Some(100.0);
        spec.height = Some(50.0);
        spec
    };
    let fake = Fake::compositor(SurfaceGlobals {
        xdg_output: true,
        ..SurfaceGlobals::default()
    });
    let mut mgr = manager(&fake);
    mgr.state_mut().apply_surface_change(
        common::BAR,
        SurfaceChange::Created(common::bar_spec("Top", 36.0)),
    );
    let mut spec = layer_spec(NodeKind::Panel, "Dash", "top_right", 400.0, 300.0);
    spec.screens = strand_scene::Screens::All;
    mgr.state_mut()
        .apply_surface_change(PANEL, SurfaceChange::Created(spec));
    let origin = |s: &strand_surface::State<TestHost>, n: NodeId| {
        s.surfaces_of(n)
            .first()
            .and_then(|id| s.surface(*id))
            .and_then(|i| i.origin)
    };
    let wait = |mgr: &mut SurfaceManager<TestHost>, n: NodeId, want: (i32, i32)| {
        let ok = mgr
            .dispatch_until(WAIT, |s| origin(s, n) == Some(want))
            .unwrap();
        assert!(
            ok,
            "{n:?} placed at {want:?}: {:?}, told {:?}",
            origin(mgr.state(), n),
            mgr.state().host().placed
        );
    };
    wait(&mut mgr, PANEL, (1520, 36));
    mgr.state_mut()
        .apply_surface_change(POPUP, SurfaceChange::Created(popup_of(PANEL)));
    // The fake configures a popup at (0, 0) on its parent.
    wait(&mut mgr, POPUP, (1520, 36));
    let popup = mgr.state().surfaces_of(POPUP)[0];
    for (height, y) in [(0.0, 0), (36.0, 36)] {
        mgr.state_mut().apply_surface_change(
            common::BAR,
            SurfaceChange::Updated {
                spec: common::bar_spec("Top", height),
                recreate: false,
            },
        );
        wait(&mut mgr, PANEL, (1520, y));
        wait(&mut mgr, POPUP, (1520, y));
        assert_eq!(
            mgr.state().host().placed.last(),
            Some(&(popup, (1520, y))),
            "the host is told the popup's place after its parent's"
        );
    }

    // A parent with no origin.
    const FOCUSED: NodeId = NodeId::new(9, 0);
    const ITS_POPUP: NodeId = NodeId::new(10, 0);
    mgr.state_mut().apply_surface_change(
        FOCUSED,
        SurfaceChange::Created(layer_spec(
            NodeKind::Panel,
            "Card",
            "top_left",
            200.0,
            100.0,
        )),
    );
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.surfaces_of(FOCUSED)
                .first()
                .and_then(|id| s.surface(*id))
                .is_some_and(|i| i.logical_size != (0, 0))
        })
        .unwrap();
    assert!(ok, "the focused panel is configured");
    mgr.state_mut()
        .apply_surface_change(ITS_POPUP, SurfaceChange::Created(popup_of(FOCUSED)));
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.surfaces_of(ITS_POPUP)
                .first()
                .and_then(|id| s.surface(*id))
                .is_some_and(|i| i.logical_size != (0, 0))
        })
        .unwrap();
    assert!(ok, "its popup is configured");
    assert_eq!(origin(mgr.state(), FOCUSED), None);
    assert_eq!(origin(mgr.state(), ITS_POPUP), None);
    let its = mgr.state().surfaces_of(ITS_POPUP)[0];
    assert!(
        mgr.state().host().placed.iter().all(|(id, _)| *id != its),
        "nothing told for it"
    );
}

/// (eval-r3) A popup whose size changes is repositioned (xdg_popup v3),
/// and the compositor's configure that answers it gives the new size:
/// a popup resized before its first configure (a tooltip measured again
/// in the tick it opens) is first configured at its new size, and one
/// resized once mapped is configured again at it. The fake used to
/// answer only `repositioned`, so the surface leg saw a tooltip's
/// first buffer at its first size (docs/internal/decisions.md eval-r3).
#[test]
fn a_repositioned_popup_is_configured_at_its_new_size() {
    use strand_scene::{LogicalRect, SurfaceSpec};
    const POPUP: NodeId = NodeId::new(8, 0);
    let popup = |w: f32, h: f32| {
        let mut spec = SurfaceSpec::resolve(NodeKind::Popup, |_| None::<&strand_scene::PropValue>);
        spec.name = Some("Tip".into());
        spec.parent = Some(PANEL);
        spec.anchor_rect = Some(LogicalRect::new(10.0, 10.0, 40.0, 20.0));
        spec.width = Some(w);
        spec.height = Some(h);
        spec
    };
    let fake = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&fake);
    show_panel(&fake, &mut mgr);
    let size = |s: &strand_surface::State<TestHost>| {
        s.surfaces_of(POPUP)
            .first()
            .and_then(|id| s.surface(*id))
            .filter(|i| i.configured)
            .map(|i| i.logical_size)
    };
    // Resized before the compositor configured it.
    mgr.state_mut()
        .apply_surface_change(POPUP, SurfaceChange::Created(popup(113.0, 22.0)));
    mgr.state_mut().apply_surface_change(
        POPUP,
        SurfaceChange::Updated {
            spec: popup(99.0, 21.0),
            recreate: false,
        },
    );
    let ok = mgr.dispatch_until(WAIT, |s| size(s).is_some()).unwrap();
    assert!(ok, "the popup is configured");
    assert_eq!(size(mgr.state()), Some((99, 21)), "at its new size");
    // Resized once mapped.
    mgr.state_mut().apply_surface_change(
        POPUP,
        SurfaceChange::Updated {
            spec: popup(140.0, 30.0),
            recreate: false,
        },
    );
    let ok = mgr
        .dispatch_until(WAIT, |s| size(s) == Some((140, 30)))
        .unwrap();
    assert!(
        ok,
        "configured again at its new size: {:?}",
        size(mgr.state())
    );
}

/// (m4-audit) A frame whose callback never comes (a compositor that lost
/// it: GitHub run 38064533227's replugged bar, which logic updated and
/// never painted again) does not stop the surface for good: new content
/// waits while the frame may still come, and is painted once the wait
/// has lasted `THROTTLE_GIVE_UP` (1 s), with the give-up counted. When
/// the callbacks come again (late), painting goes on as before, with no
/// further give-up.
#[test]
fn a_lost_frame_callback_does_not_stop_the_surface() {
    let fake = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&fake);
    show_panel(&fake, &mut mgr);
    repaint(&mut mgr);
    let id = mgr.state().surfaces_of(PANEL)[0];
    // Every callback asked for so far done, so the fake holds only the
    // next frame's.
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.surface(id)
                .is_some_and(|i| i.stats.frames_done == i.stats.frame_requests)
        })
        .unwrap();
    assert!(ok, "{:?}", mgr.state().surface(id));
    fake.cmd(Cmd::HoldFrames(true));
    // The fake takes the command before the next commit.
    fake.sync();
    // This frame's callback is held by the fake.
    repaint(&mut mgr);
    let stats = mgr.state().surface(id).unwrap().stats;
    assert_eq!(stats.throttle_given_up, 0, "{stats:?}");
    // New content while its callback is awaited: held, not painted.
    mgr.state_mut()
        .host_mut()
        .set_square(Some(strand_scene::LogicalRect::new(
            200.0, 50.0, 20.0, 20.0,
        )));
    mgr.state_mut().poll();
    let _ = mgr
        .dispatch_until(Duration::from_millis(200), |_| false)
        .unwrap();
    let held = mgr.state().surface(id).unwrap().stats;
    assert_eq!(held.commits, stats.commits, "{held:?}");
    assert_eq!(held.frames_done, stats.frames_done, "the callback was held");
    assert!(held.throttled > stats.throttled, "{held:?}");
    assert_eq!(held.throttle_given_up, 0);
    // No callback ever comes; the surface paints anyway.
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.surface(id)
                .is_some_and(|i| i.stats.commits > stats.commits)
        })
        .unwrap();
    let after = mgr.state().surface(id).unwrap().stats;
    assert!(ok, "never painted again: {after:?}");
    assert_eq!(after.throttle_given_up, 1, "{after:?}");
    assert_eq!(after.frames_done, stats.frames_done);
    // Callbacks come again (the held ones late): painting goes on as
    // before, each paint on its own callback, never another give-up.
    fake.cmd(Cmd::HoldFrames(false));
    for _ in 0..3 {
        repaint(&mut mgr);
    }
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.surface(id)
                .is_some_and(|i| i.stats.frames_done == i.stats.frame_requests)
        })
        .unwrap();
    let last = mgr.state().surface(id).unwrap().stats;
    assert!(ok, "a callback never came: {last:?}");
    assert!(last.frames_done >= after.frames_done + 3, "{last:?}");
    assert!(last.commits >= after.commits + 3, "{last:?}");
    assert_eq!(last.throttle_given_up, 1, "no further give-up: {last:?}");
    assert!(!mgr.state().give_up_armed(id), "{last:?}");
}

/// A fake that offers `wp_presentation`: while nothing animates the
/// manager asks for no frame callback and waits on presentation feedback
/// (`in_flight`), the path a real compositor (sway) takes.
fn presenting() -> Fake {
    Fake::compositor(SurfaceGlobals {
        presentation: true,
        ..SurfaceGlobals::default()
    })
}

/// Shows the panel on a presenting fake, paints it once more and waits
/// until every commit's feedback came; the panel's surface.
fn presented_panel(fake: &Fake, mgr: &mut SurfaceManager<TestHost>) -> SurfaceId {
    show_panel(fake, mgr);
    repaint(mgr);
    let id = mgr.state().surfaces_of(PANEL)[0];
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.surface(id)
                .is_some_and(|i| i.stats.presented + i.stats.discarded == i.stats.commits)
        })
        .unwrap();
    assert!(ok, "{:?}", mgr.state().surface(id));
    id
}

/// New content for the panel while its frame is in flight: waits until
/// its paint is refused (throttled) or made.
fn new_content(mgr: &mut SurfaceManager<TestHost>, id: SurfaceId) {
    let before = mgr.state().surface(id).unwrap().stats;
    mgr.state_mut()
        .host_mut()
        .set_square(Some(strand_scene::LogicalRect::new(
            200.0, 50.0, 20.0, 20.0,
        )));
    mgr.state_mut().poll();
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.surface(id).is_some_and(|i| {
                i.stats.throttled > before.throttled || i.stats.commits > before.commits
            })
        })
        .unwrap();
    assert!(ok, "{:?}", mgr.state().surface(id));
}

/// (m4-audit) The give-up on the presentation path: a frame whose
/// presentation feedback never comes (no frame callback was asked for,
/// nothing animating) stops new content only for `THROTTLE_GIVE_UP`,
/// counted once. The lost feedback arriving late, for a commit no longer
/// in flight, changes nothing; later paints go on through feedback alone.
#[test]
fn a_lost_presentation_feedback_does_not_stop_the_surface() {
    let fake = presenting();
    let mut mgr = manager(&fake);
    let id = presented_panel(&fake, &mut mgr);
    let before = mgr.state().surface(id).unwrap().stats;
    fake.cmd(Cmd::HoldFeedback(true));
    fake.sync();
    // This frame's feedback is held; no callback is asked for.
    repaint(&mut mgr);
    let stats = mgr.state().surface(id).unwrap().stats;
    assert_eq!(stats.frame_requests, before.frame_requests, "{stats:?}");
    new_content(&mut mgr, id);
    let held = mgr.state().surface(id).unwrap().stats;
    assert_eq!(held.presented, stats.presented, "the feedback was held");
    assert_eq!(
        held.commits, stats.commits,
        "held while in flight: {held:?}"
    );
    assert!(held.throttled > stats.throttled, "{held:?}");
    assert!(
        mgr.state().give_up_armed(id),
        "a refused paint arms the give-up"
    );
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.surface(id)
                .is_some_and(|i| i.stats.commits > stats.commits)
        })
        .unwrap();
    let after = mgr.state().surface(id).unwrap().stats;
    assert!(ok, "never painted again: {after:?}");
    assert_eq!(after.throttle_given_up, 1, "{after:?}");
    assert_eq!(after.presented, stats.presented);
    assert_eq!(after.frame_requests, before.frame_requests);
    // The held feedback comes late (the lost commit's, and the give-up
    // paint's, which settles it); painting goes on with no give-up.
    fake.cmd(Cmd::HoldFeedback(false));
    for _ in 0..3 {
        repaint(&mut mgr);
    }
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.surface(id)
                .is_some_and(|i| i.stats.presented + i.stats.discarded == i.stats.commits)
        })
        .unwrap();
    let last = mgr.state().surface(id).unwrap().stats;
    assert!(ok, "feedback never came: {last:?}");
    assert!(last.commits >= after.commits + 3, "{last:?}");
    assert_eq!(last.throttle_given_up, 1, "no further give-up: {last:?}");
    assert_eq!(last.frame_requests, before.frame_requests, "{last:?}");
    assert!(!mgr.state().give_up_armed(id), "{last:?}");
}

/// (m4-audit) Feedback that comes late but within `THROTTLE_GIVE_UP`
/// settles the frame: the content held meanwhile is painted then, and
/// the give-up timer the refused paint armed is cancelled, so no give-up
/// is counted and nothing is painted again at the 1 s mark.
#[test]
fn late_presentation_feedback_cancels_the_give_up() {
    let fake = presenting();
    let mut mgr = manager(&fake);
    let id = presented_panel(&fake, &mut mgr);
    fake.cmd(Cmd::HoldFeedback(true));
    fake.sync();
    repaint(&mut mgr);
    let painted = Instant::now();
    let stats = mgr.state().surface(id).unwrap().stats;
    new_content(&mut mgr, id);
    let held = mgr.state().surface(id).unwrap().stats;
    assert_eq!(
        held.commits, stats.commits,
        "held while in flight: {held:?}"
    );
    assert!(held.throttled > stats.throttled, "{held:?}");
    // Every earlier frame settled through its feedback: a give-up from
    // here on can only be this held frame's.
    assert_eq!(held.throttle_given_up, 0, "{held:?}");
    assert!(
        mgr.state().give_up_armed(id),
        "a refused paint arms the give-up"
    );
    // Read until the held feedback arrives, whatever the surface makes of
    // it: the manager's own count goes up for any feedback, settled or
    // not, so a broken settle cannot hide behind a stalled runner.
    let arrived = mgr.state().stats().presented;
    fake.cmd(Cmd::HoldFeedback(false));
    let ok = mgr
        .dispatch_until(WAIT, |s| s.stats().presented > arrived)
        .unwrap();
    let read = mgr.state().surface(id).unwrap().stats;
    assert!(ok, "the held feedback never arrived: {read:?}");
    if read.throttle_given_up != 0 {
        // A runner stalled past the give-up before the feedback was read
        // (the give-up was counted first): the give-up painted instead,
        // which is the other test's case.
        eprintln!(
            "the give-up came first ({:?} after the paint); the cancel was not checked",
            painted.elapsed()
        );
        return;
    }
    // The feedback came first: it settled the frame and cancelled the
    // give-up timer...
    assert!(read.presented > stats.presented, "not settled: {read:?}");
    assert!(!mgr.state().give_up_armed(id), "not cancelled: {read:?}");
    // ...and the held content is painted for it, not by a give-up.
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.surface(id)
                .is_some_and(|i| i.stats.commits > stats.commits)
        })
        .unwrap();
    let after = mgr.state().surface(id).unwrap().stats;
    assert!(ok, "the held content was never painted: {after:?}");
    assert_eq!(
        after.throttle_given_up, 0,
        "painted by the give-up: {after:?}"
    );
    common::pump(&mut mgr, Duration::from_millis(1200));
    let quiet = mgr.state().surface(id).unwrap().stats;
    assert_eq!(quiet.throttle_given_up, 0, "{quiet:?}");
    assert_eq!(quiet.commits, after.commits, "nothing painted at 1 s");
}

/// (m4-audit) On a compositor without `ext-session-lock` (the fake offers
/// none, so nothing can lock here), an open `lock` is refused as
/// `Finished`: the host hears it, so logic stops counting the lock as
/// shown, and it is not asked again until the spec closes and reopens.
#[test]
fn a_lock_without_ext_session_lock_is_reported_finished() {
    use strand_scene::{NodeKind, Prop, PropValue, SurfaceSpec};
    use strand_surface::LockState;
    let fake = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&fake);
    assert!(!mgr.state().session_lock_supported());
    mgr.state_mut().enable_session_lock();
    let spec = |open: bool| {
        SurfaceSpec::resolve(NodeKind::Lock, |p| {
            (p == Prop::Open).then_some(PropValue::Bool(open))
        })
    };
    const LOCK: NodeId = NodeId::new(9, 0);
    let finished = |mgr: &mut SurfaceManager<TestHost>, n: usize| {
        mgr.state_mut().poll();
        let heard = mgr.dispatch_until(WAIT, |s| s.host().locks.len() >= n);
        assert!(heard.expect("dispatch"), "{:?}", mgr.state().host().locks);
        assert_eq!(mgr.state().host().locks, vec![LockState::Finished; n]);
        assert!(!mgr.state().lock_active());
    };
    mgr.state_mut()
        .apply_surface_change(LOCK, SurfaceChange::Created(spec(true)));
    finished(&mut mgr, 1);
    mgr.state_mut().poll();
    mgr.dispatch_until(Duration::from_millis(200), |_| false)
        .expect("dispatch");
    assert_eq!(mgr.state().host().locks.len(), 1, "asked once per opening");
    for open in [false, true] {
        let change = SurfaceChange::Updated {
            spec: spec(open),
            recreate: false,
        };
        mgr.state_mut().apply_surface_change(LOCK, change);
        mgr.state_mut().poll();
        mgr.dispatch_until(Duration::from_millis(50), |_| false)
            .expect("dispatch");
    }
    finished(&mut mgr, 2);
}

/// (M5) A fake with one seat (keyboard, and a pointer when `pointer`)
/// and `xdg_activation_v1` when `activation`, showing `panel Dash`.
fn seated(activation: bool, pointer: bool) -> (Fake, SurfaceManager<TestHost>, SurfaceId) {
    let fake = Fake::builder()
        .toplevel_list(false)
        .surfaces(SurfaceGlobals {
            activation,
            pointer,
            ..SurfaceGlobals::default()
        })
        .seats(1)
        .start();
    let mut mgr = manager(&fake);
    show_panel(&fake, &mut mgr);
    let id = mgr.state().surfaces_of(PANEL)[0];
    (fake, mgr, id)
}

/// (M5) Clicks the panel and returns the press's serial, as the host was
/// told it before the press itself.
fn click_panel(fake: &Fake, mgr: &mut SurfaceManager<TestHost>) -> u32 {
    use strand_scene::InputEvent;
    let n = mgr.state().host().input.len();
    fake.cmd(Cmd::Click("strand-Dash"));
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.host().input[n..].iter().any(|e| {
                matches!(
                    e,
                    InputEvent::PointerButton {
                        state: strand_surface::ButtonState::Pressed,
                        ..
                    }
                )
            })
        })
        .unwrap();
    assert!(ok, "the click reached the panel");
    *mgr.state()
        .host()
        .press_serials
        .last()
        .expect("a press serial")
}

/// A menu a click opens on a surface without the keyboard is made once
/// the keyboard is there: asked for in one go with the grab, niri leaves the
/// keys with the window, and Hyprland ends the grab of a surface the GPU
/// thread commits, whose request comes a frame late. It waits no longer
/// than a moment for a keyboard that does not come, one closed meanwhile
/// is never made and gives the keyboard back, and one opened where the
/// keyboard is waits for nothing.
#[test]
fn a_menu_opens_once_the_keyboard_is_there() {
    use strand_scene::{LogicalRect, SurfaceSpec};
    const MENU: NodeId = NodeId::new(8, 0);
    let (fake, mut mgr, panel) = seated(false, true);
    // Without the keyboard, as a bar is.
    let mut quiet = layer_spec(NodeKind::Panel, "Dash", "top_right", 400.0, 300.0);
    quiet.keyboard = strand_scene::Keyboard::None;
    mgr.state_mut().apply_surface_change(
        PANEL,
        SurfaceChange::Updated {
            spec: quiet,
            recreate: false,
        },
    );
    let menu = |open: bool| {
        let mut spec = SurfaceSpec::resolve(NodeKind::Popup, |_| None::<&strand_scene::PropValue>);
        spec.name = Some("Menu".into());
        spec.parent = Some(PANEL);
        spec.anchor_rect = Some(LogicalRect::new(10.0, 8.0, 60.0, 20.0));
        spec.width = Some(200.0);
        spec.height = Some(120.0);
        spec.open = open;
        spec
    };
    let set = |mgr: &mut SurfaceManager<TestHost>, open: bool, first: bool| {
        if open {
            let serial = click_panel(&fake, mgr);
            mgr.state_mut().set_popup_cause(MENU, Some(serial));
        }
        let change = if first {
            SurfaceChange::Created(menu(open))
        } else {
            SurfaceChange::Updated {
                spec: menu(open),
                recreate: false,
            }
        };
        mgr.state_mut().apply_surface_change(MENU, change);
    };
    let made = |mgr: &SurfaceManager<TestHost>| !mgr.state().surfaces_of(MENU).is_empty();
    let grabs = || {
        let log = fake.popup_log();
        log.iter().filter(|l| l.starts_with("grab")).count()
    };

    // Closed before the keyboard came: never made.
    set(&mut mgr, true, true);
    assert!(!made(&mgr), "{:?}", mgr.state().surfaces());
    assert!(mgr.state().holds_keyboard_for_popup(panel), "asked for");
    set(&mut mgr, false, false);
    assert!(!mgr.state().holds_keyboard_for_popup(panel));
    fake.cmd(Cmd::KeyboardEnter("strand-Dash"));
    common::pump(&mut mgr, Duration::from_millis(300));
    assert!(!made(&mgr) && grabs() == 0, "{:?}", fake.popup_log());
    fake.cmd(Cmd::KeyboardLeave);
    let ok = mgr
        .dispatch_until(WAIT, |s| s.keyboard_focus().is_none())
        .unwrap();
    assert!(ok, "the keyboard went");

    // Made, with its grab, as the keyboard comes.
    set(&mut mgr, true, false);
    common::pump(&mut mgr, Duration::from_millis(30));
    assert!(!made(&mgr) && grabs() == 0, "{:?}", fake.popup_log());
    fake.cmd(Cmd::KeyboardEnter("strand-Dash"));
    let ok = mgr
        .dispatch_until(WAIT, |s| s.keyboard_focus() == Some(panel))
        .unwrap();
    assert!(ok && made(&mgr), "made with the keyboard");
    set(&mut mgr, false, false);
    assert!(!made(&mgr));
    common::pump(&mut mgr, Duration::from_millis(50));
    assert_eq!(grabs(), 1, "{:?}", fake.popup_log());

    // Turned back as the menu closed, its leave still to come (a click on
    // the next one's button, let go of at once): waited for all the same.
    // Made at once, that leave closed it.
    assert_eq!(mgr.state().keyboard_focus(), Some(panel));
    set(&mut mgr, true, false);
    assert!(!made(&mgr), "made before the keyboard left");
    fake.cmd(Cmd::KeyboardLeave);
    fake.cmd(Cmd::KeyboardEnter("strand-Dash"));
    let ok = mgr
        .dispatch_until(WAIT, |s| !s.surfaces_of(MENU).is_empty())
        .unwrap();
    assert!(ok, "made once it is back");
    set(&mut mgr, false, false);

    // It never comes: made all the same.
    fake.cmd(Cmd::KeyboardLeave);
    let ok = mgr
        .dispatch_until(WAIT, |s| s.keyboard_focus().is_none())
        .unwrap();
    assert!(ok, "the keyboard went");
    set(&mut mgr, true, false);
    assert!(!made(&mgr));
    let ok = mgr
        .dispatch_until(WAIT, |s| !s.surfaces_of(MENU).is_empty())
        .unwrap();
    assert!(ok, "made without the keyboard");
    common::pump(&mut mgr, Duration::from_millis(50));
    assert_eq!(grabs(), 3, "{:?}", fake.popup_log());
    set(&mut mgr, false, false);

    // On its way out, as after a menu a press just closed: waited for too.
    // Made at once, the leave closed the new menu.
    fake.cmd(Cmd::KeyboardEnter("strand-Dash"));
    let ok = mgr
        .dispatch_until(WAIT, |s| s.keyboard_focus() == Some(panel))
        .unwrap();
    assert!(ok, "the keyboard is back");
    fake.cmd(Cmd::KeyboardLeave);
    set(&mut mgr, true, false);
    assert!(!made(&mgr), "made as the keyboard leaves");
    fake.cmd(Cmd::KeyboardEnter("strand-Dash"));
    let ok = mgr
        .dispatch_until(WAIT, |s| !s.surfaces_of(MENU).is_empty())
        .unwrap();
    assert!(ok, "made with the keyboard");
}

/// (final-review) So does the next menu of an `on_demand` panel that had
/// the keyboard for the last one alone, opened before the leave the
/// compositor may owe it (labwc, at a tap on a touchpad). Once none came,
/// the panel has it, and a menu waits for nothing.
#[test]
fn a_menu_waits_for_a_leave_an_on_demand_panel_is_owed() {
    let (fake, mut mgr, panel) = seated(false, true);
    let mut spec = layer_spec(NodeKind::Panel, "Dash", "top_right", 400.0, 300.0);
    spec.keyboard = strand_scene::Keyboard::OnDemand;
    let change = SurfaceChange::Updated {
        spec,
        recreate: false,
    };
    mgr.state_mut().apply_surface_change(PANEL, change);
    let close = |mgr: &mut SurfaceManager<TestHost>, node| {
        mgr.state_mut()
            .apply_surface_change(node, SurfaceChange::Removed);
    };
    let [first, second, third] = [8, 9, 10].map(|i| NodeId::new(i, 0));

    // Made `exclusive` for the first, which brings the keyboard.
    let (_, at_once) = menu_by_click(&fake, &mut mgr, first);
    assert!(!at_once, "made without the keyboard");
    fake.cmd(Cmd::KeyboardEnter("strand-Dash"));
    let ok = mgr
        .dispatch_until(WAIT, |s| s.keyboard_focus() == Some(panel))
        .unwrap();
    assert!(ok, "the keyboard came");
    // Just turned back, a leave may be on its way.
    close(&mut mgr, first);
    let (_, at_once) = menu_by_click(&fake, &mut mgr, second);
    assert!(!at_once, "made with a leave owed");
    // None came: the keyboard is the panel's.
    close(&mut mgr, second);
    common::pump(&mut mgr, Duration::from_millis(250));
    let (_, at_once) = menu_by_click(&fake, &mut mgr, third);
    assert!(at_once, "nothing to wait for");
}

/// (final-review) A menu closed with the keyboard on it gives it back to an
/// `on_demand` panel a moment later. The next menu, opened before, waits for
/// that and asks for nothing: made `exclusive` for it and turned back, the
/// panel lost the keyboard at the choice made there, and closed (labwc).
#[test]
fn a_menu_waits_for_the_keyboard_the_last_one_gives_back() {
    let (fake, mut mgr, panel) = seated(false, true);
    let mut spec = layer_spec(NodeKind::Panel, "Dash", "top_right", 400.0, 300.0);
    spec.keyboard = strand_scene::Keyboard::OnDemand;
    let change = SurfaceChange::Updated {
        spec,
        recreate: false,
    };
    mgr.state_mut().apply_surface_change(PANEL, change);
    fake.cmd(Cmd::KeyboardEnter("strand-Dash"));
    let ok = mgr
        .dispatch_until(WAIT, |s| s.keyboard_focus() == Some(panel))
        .unwrap();
    assert!(ok, "the panel has the keyboard");
    let before = fake.layer("strand-Dash")[0].keyboard_asks.len();
    let (menu, at_once) = menu_by_click(&fake, &mut mgr, NodeId::new(8, 0));
    assert!(at_once, "nothing to wait for");
    // Its grab reaches the compositor.
    common::pump(&mut mgr, Duration::from_millis(50));
    fake.cmd(Cmd::KeyboardToPopup);
    let ok = mgr
        .dispatch_until(WAIT, |s| s.keyboard_focus() == Some(menu))
        .unwrap();
    assert!(ok, "the menu has it");
    mgr.state_mut()
        .apply_surface_change(NodeId::new(8, 0), SurfaceChange::Removed);
    let (_, at_once) = menu_by_click(&fake, &mut mgr, NodeId::new(9, 0));
    assert!(!at_once, "made before the keyboard is back");
    common::pump(&mut mgr, Duration::from_millis(50));
    let asked = &fake.layer("strand-Dash")[0].keyboard_asks[before..];
    assert_eq!(asked, [] as [u32; 0]);
}

/// (final-review) A panel's `keyboard: on_demand` is `exclusive`, with a
/// catcher, where the compositor takes the keyboard back from an `on_demand`
/// surface (sway), if losing it closes the panel. Any other asks as it says,
/// and so does this one on another compositor.
#[test]
fn an_on_demand_panel_is_exclusive_where_the_keyboard_is_taken_back() {
    use strand_scene::Keyboard;
    const CATCHER: &str = "strand-Dash-click-away";
    let (none, exclusive, on_demand) = (0, 1, 2);
    for (takes_keyboard_back, two_way, keyboard, asks) in [
        (true, true, Keyboard::OnDemand, exclusive),
        (true, false, Keyboard::OnDemand, on_demand),
        (true, true, Keyboard::None, none),
        (false, true, Keyboard::OnDemand, on_demand),
    ] {
        let fake = Fake::builder()
            .surfaces(SurfaceGlobals::default())
            .seats(1)
            .start();
        let config = Config {
            takes_keyboard_back,
            ..Config::default()
        };
        let conn = Connection::from_socket(fake.connect()).unwrap();
        let mut mgr = SurfaceManager::with_connection(conn, TestHost::default(), config).unwrap();
        let mut spec = layer_spec(NodeKind::Panel, "Dash", "top_right", 400.0, 300.0);
        spec.keyboard = keyboard;
        spec.open_two_way = two_way;
        mgr.state_mut()
            .apply_surface_change(PANEL, SurfaceChange::Created(spec));
        wait_layer(&fake, &mut mgr, "strand-Dash", |l| l.configured.is_some());
        let layer = &fake.layer("strand-Dash")[0];
        let what = format!("{takes_keyboard_back} {two_way} {keyboard:?}");
        assert_eq!(layer.keyboard_asks.last(), Some(&asks), "{what}");
        assert_eq!(fake.layer(CATCHER).len(), usize::from(asks == 1), "{what}");

        // One that opens with the keyboard closes it, also where the
        // compositor leaves the keyboard with the first (sway 1.9).
        const LAUNCHER: NodeId = NodeId::new(9, 0);
        let panel = mgr.state().surfaces_of(PANEL)[0];
        fake.cmd(Cmd::KeyboardEnter("strand-Dash"));
        let ok = mgr.dispatch_until(WAIT, |s| s.keyboard_focus() == Some(panel));
        assert!(ok.unwrap(), "{what}: the panel has the keyboard");
        let mut spec = layer_spec(NodeKind::Panel, "Launcher", "top", 400.0, 300.0);
        spec.keyboard = Keyboard::Exclusive;
        spec.open_two_way = true;
        mgr.state_mut()
            .apply_surface_change(LAUNCHER, SurfaceChange::Created(spec));
        let away: Vec<_> = (mgr.state().host().input.iter())
            .filter_map(|e| match e {
                strand_scene::InputEvent::ClickAway { surface } => Some(*surface),
                _ => None,
            })
            .collect();
        assert_eq!(away, vec![panel; usize::from(asks == 1)], "{what}");
    }
}

/// (final-review) The keyboard leaves a panel at a press on another of the
/// shell's surfaces (niri): the panel hears of it once the click is over, as
/// it may be on the button that closes the panel, which opened it again.
/// After a second it hears of it all the same: a release may never come.
#[test]
fn a_press_on_the_bar_leaves_the_panel_until_its_release() {
    use strand_scene::InputEvent;
    const BAR: NodeId = NodeId::new(9, 0);
    let (fake, mut mgr, panel) = seated(false, true);
    let bar = layer_spec(NodeKind::Bar, "Bar", "bottom", 1920.0, 30.0);
    mgr.state_mut()
        .apply_surface_change(BAR, SurfaceChange::Created(bar));
    wait_layer(&fake, &mut mgr, "strand-Bar", |l| l.configured.is_some());
    let left = |mgr: &SurfaceManager<TestHost>| {
        let gone = |e: &&InputEvent| matches!(e, InputEvent::KeyboardLeave { .. });
        mgr.state().host().input.iter().filter(gone).count()
    };
    let enter = |mgr: &mut SurfaceManager<TestHost>| {
        fake.cmd(Cmd::KeyboardEnter("strand-Dash"));
        let ok = mgr.dispatch_until(WAIT, |s| s.keyboard_focus() == Some(panel));
        assert!(ok.unwrap(), "the panel has the keyboard");
    };
    for (on, waits) in [("strand-Bar", true), ("strand-Dash", false)] {
        enter(&mut mgr);
        let before = left(&mgr);
        fake.cmd(Cmd::Press(on));
        fake.cmd(Cmd::KeyboardLeave);
        common::pump(&mut mgr, Duration::from_millis(200));
        assert_eq!(left(&mgr) == before, waits, "a press on {on}");
        fake.cmd(Cmd::Release);
        let ok = mgr.dispatch_until(WAIT, |s| s.keyboard_focus().is_none());
        assert!(ok.unwrap(), "left after the release on {on}");
        assert_eq!(left(&mgr), before + 1);
    }
    enter(&mut mgr);
    fake.cmd(Cmd::Press("strand-Bar"));
    fake.cmd(Cmd::KeyboardLeave);
    let ok = mgr.dispatch_until(WAIT, |s| s.keyboard_focus().is_none());
    assert!(ok.unwrap(), "left with no release");
}

/// (final-review) A panel that changes its size says nothing of its keyboard
/// again: labwc takes it from an `on_demand` one that does, which closed it.
#[test]
fn a_size_change_asks_for_no_keyboard_again() {
    let (fake, mut mgr, _) = seated(false, true);
    let mut spec = layer_spec(NodeKind::Panel, "Dash", "top_right", 400.0, 300.0);
    let mut set = |mgr: &mut SurfaceManager<TestHost>, height: f32, keyboard| {
        spec.height = Some(height);
        spec.keyboard = keyboard;
        let change = SurfaceChange::Updated {
            spec: spec.clone(),
            recreate: false,
        };
        mgr.state_mut().apply_surface_change(PANEL, change);
        let size = (400, height as u32);
        wait_layer(&fake, mgr, "strand-Dash", |l| l.configured == Some(size));
        fake.layer("strand-Dash")[0].keyboard_asks.clone()
    };
    use strand_scene::Keyboard::{Exclusive, OnDemand};
    let first = set(&mut mgr, 310.0, OnDemand);
    assert_eq!(first.last(), Some(&2));
    assert_eq!(set(&mut mgr, 320.0, OnDemand), first);
    assert_eq!(set(&mut mgr, 330.0, Exclusive).last(), Some(&1));
}

/// A menu of the panel [`seated`] shows, opened by a click on it, and
/// whether it was made without waiting for the keyboard.
fn menu_by_click(
    fake: &Fake,
    mgr: &mut SurfaceManager<TestHost>,
    node: NodeId,
) -> (SurfaceId, bool) {
    use strand_scene::{LogicalRect, SurfaceSpec};
    let mut spec = SurfaceSpec::resolve(NodeKind::Popup, |_| None::<&strand_scene::PropValue>);
    spec.name = Some("Menu".into());
    spec.parent = Some(PANEL);
    spec.anchor_rect = Some(LogicalRect::new(10.0, 8.0, 60.0, 20.0));
    spec.width = Some(200.0);
    spec.height = Some(120.0);
    spec.open = true;
    let serial = click_panel(fake, mgr);
    mgr.state_mut().set_popup_cause(node, Some(serial));
    mgr.state_mut()
        .apply_surface_change(node, SurfaceChange::Created(spec));
    let at_once = !mgr.state().surfaces_of(node).is_empty();
    let ok = mgr
        .dispatch_until(WAIT, |s| !s.surfaces_of(node).is_empty())
        .unwrap();
    assert!(ok, "the menu is made");
    (mgr.state().surfaces_of(node)[0], at_once)
}

/// (final-review) A panel that has the keyboard of its own is asked nothing
/// for a menu: turned `exclusive` and back it would lose the keyboard to a
/// window, and close by the choice made in the menu. One without it is.
#[test]
fn a_menu_asks_nothing_of_a_panel_that_has_the_keyboard() {
    use strand_scene::Keyboard;
    const MENU: NodeId = NodeId::new(8, 0);
    let (none, exclusive, on_demand) = (0, 1, 2);
    for (keyboard, has_it, asks) in [
        (Keyboard::OnDemand, true, vec![]),
        (Keyboard::OnDemand, false, vec![exclusive, on_demand]),
        (Keyboard::Exclusive, true, vec![]),
        (Keyboard::None, true, vec![exclusive, none]),
    ] {
        let (fake, mut mgr, panel) = seated(false, true);
        let mut spec = layer_spec(NodeKind::Panel, "Dash", "top_right", 400.0, 300.0);
        spec.keyboard = keyboard;
        mgr.state_mut().apply_surface_change(
            PANEL,
            SurfaceChange::Updated {
                spec,
                recreate: false,
            },
        );
        if has_it {
            fake.cmd(Cmd::KeyboardEnter("strand-Dash"));
            let ok = mgr
                .dispatch_until(WAIT, |s| s.keyboard_focus() == Some(panel))
                .unwrap();
            assert!(ok, "the panel has the keyboard");
        }
        common::pump(&mut mgr, Duration::from_millis(50));
        let before = fake.layer("strand-Dash")[0].keyboard_asks.len();
        let (_, at_once) = menu_by_click(&fake, &mut mgr, MENU);
        assert_eq!(at_once, has_it, "{keyboard:?}");
        mgr.state_mut()
            .apply_surface_change(MENU, SurfaceChange::Removed);
        common::pump(&mut mgr, Duration::from_millis(50));
        let asked = &fake.layer("strand-Dash")[0].keyboard_asks[before..];
        assert_eq!(asked, asks, "{keyboard:?}, with the keyboard: {has_it}");
    }
}

/// (review) A mouse unplugged while it is over the panel leaves it: the
/// compositor sends no leave for a pointer that is gone, and what was under
/// it stayed hovered.
#[test]
fn an_unplugged_pointer_leaves_what_it_was_over() {
    use strand_scene::InputEvent;
    let (fake, mut mgr, id) = seated(false, true);
    click_panel(&fake, &mut mgr);
    let left = InputEvent::PointerLeave { surface: id };
    assert!(!mgr.state().host().input.contains(&left));
    fake.cmd(Cmd::UnplugPointer);
    let ok = mgr
        .dispatch_until(WAIT, |s| s.host().input.contains(&left))
        .unwrap();
    assert!(ok, "no leave: {:?}", mgr.state().host().input);
}

/// (final-review) An unplugged keyboard leaves the surface that had it: the
/// compositor sends no leave, and the next keyboard may enter a window, so
/// the panel went on as if it had the keys.
#[test]
fn an_unplugged_keyboard_leaves_the_surface_it_was_on() {
    use strand_scene::InputEvent;
    let (fake, mut mgr, id) = seated(false, true);
    fake.cmd(Cmd::KeyboardEnter("strand-Dash"));
    let entered = InputEvent::KeyboardEnter { surface: id };
    let on = |s: &strand_surface::State<TestHost>| s.host().input.contains(&entered);
    assert!(mgr.dispatch_until(WAIT, on).unwrap());
    let left = InputEvent::KeyboardLeave { surface: id };
    assert!(!mgr.state().host().input.contains(&left));
    fake.cmd(Cmd::UnplugKeyboard);
    let ok = mgr
        .dispatch_until(WAIT, |s| s.host().input.contains(&left))
        .unwrap();
    assert!(ok, "no leave: {:?}", mgr.state().host().input);
}

/// (final-review) So does one unplugged under a menu: the panel went on as
/// the one with the keyboard, and the menu was told it had the keys again.
#[test]
fn a_keyboard_unplugged_under_a_menu_leaves_both() {
    use strand_scene::InputEvent;
    let (fake, mut mgr, panel) = seated(false, true);
    fake.cmd(Cmd::KeyboardEnter("strand-Dash"));
    let ok = mgr
        .dispatch_until(WAIT, |s| s.keyboard_focus() == Some(panel))
        .unwrap();
    assert!(ok, "the panel has the keyboard");
    let (menu, _) = menu_by_click(&fake, &mut mgr, NodeId::new(8, 0));
    let enter = InputEvent::KeyboardEnter { surface: menu };
    assert!(mgr.state().host().input.contains(&enter));
    let n = mgr.state().host().input.len();
    fake.cmd(Cmd::UnplugKeyboard);
    let ok = mgr
        .dispatch_until(WAIT, |s| s.keyboard_focus().is_none())
        .unwrap();
    assert!(ok, "still on {:?}", mgr.state().keyboard_focus());
    common::pump(&mut mgr, Duration::from_millis(50));
    let told = &mgr.state().host().input[n..];
    for surface in [menu, panel] {
        let left = InputEvent::KeyboardLeave { surface };
        assert!(told.contains(&left), "{told:?}");
    }
    assert!(!told.contains(&enter), "{told:?}");
}

/// Asks a token for `serial` on `id` and dispatches until it is answered.
fn token(mgr: &mut SurfaceManager<TestHost>, id: SurfaceId, serial: u32) -> Option<String> {
    let got = std::rc::Rc::new(std::cell::RefCell::new(None));
    let put = got.clone();
    mgr.state_mut()
        .activation_token(id, serial, move |t| *put.borrow_mut() = Some(t));
    let ok = mgr
        .dispatch_until(WAIT, |_| got.borrow().is_some())
        .unwrap();
    assert!(ok, "the token request was never answered");
    got.borrow_mut().take().flatten()
}

/// (M5, S-platform) A token is asked with the serial of the press that
/// came (a pointer button's, then a key's), the seat it came from and
/// the surface it landed on, and the compositor's answer is handed back.
#[test]
fn an_activation_token_comes_from_the_clicked_surface() {
    let (fake, mut mgr, id) = seated(true, true);
    assert!(mgr.state().activation_supported());
    let serial = click_panel(&fake, &mut mgr);
    assert_eq!(token(&mut mgr, id, serial).as_deref(), Some("fake-token-1"));
    let asked = fake.activation_requests();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].serial, Some(serial));
    assert!(asked[0].seat, "the seat the press came from");
    assert_eq!(asked[0].surface.as_deref(), Some("strand-Dash"));

    // A key press on the panel: its serial is tracked as the button's.
    fake.cmd(Cmd::KeyboardEnter("strand-Dash"));
    let before = mgr.state().host().press_serials.len();
    fake.cmd(Cmd::Key(1, true));
    let ok = mgr
        .dispatch_until(WAIT, |s| s.host().press_serials.len() > before)
        .unwrap();
    assert!(ok, "the key press's serial reached the host");
    let key = *mgr.state().host().press_serials.last().unwrap();
    assert_ne!(key, serial);
    assert_eq!(token(&mut mgr, id, key).as_deref(), Some("fake-token-2"));
    let asked = fake.activation_requests();
    assert_eq!(asked[1].serial, Some(key), "{asked:?}");
    assert!(asked[1].seat);
    assert_eq!(asked[1].surface.as_deref(), Some("strand-Dash"));
    assert_eq!(mgr.state().activation_tokens_issued(), 2);
}

/// (M5, S-platform) Without `xdg_activation_v1` there is no token, and
/// no wait for one: the caller hears `None` before the call returns.
#[test]
fn no_activation_protocol_means_no_token_and_no_wait() {
    let (fake, mut mgr, id) = seated(false, true);
    assert!(!mgr.state().activation_supported());
    let serial = click_panel(&fake, &mut mgr);
    let got = std::rc::Rc::new(std::cell::Cell::new(None));
    let put = got.clone();
    mgr.state_mut()
        .activation_token(id, serial, move |t| put.set(Some(t)));
    assert_eq!(got.take(), Some(None), "answered at once, with no token");
    assert!(fake.activation_requests().is_empty());
}

/// (M5, S-platform) A compositor that never answers a token request:
/// the request is given up after five seconds by its own timer, with no
/// later request to sweep it (its caller hears `None`, nothing is left
/// waiting), and an answer to a later one still arrives.
#[test]
fn an_unanswered_token_is_given_up_on_its_own() {
    let (fake, mut mgr, id) = seated(true, true);
    let serial = click_panel(&fake, &mut mgr);
    fake.cmd(Cmd::HoldTokens(true));
    fake.sync();
    let got = std::rc::Rc::new(std::cell::Cell::new(None));
    let put = got.clone();
    let asked = std::time::Instant::now();
    mgr.state_mut()
        .activation_token(id, serial, move |t| put.set(Some(t)));
    let ok = mgr
        .dispatch_until(Duration::from_secs(10), |s| {
            s.activation_tokens_waiting() == 0
        })
        .unwrap();
    assert!(ok, "the unanswered token was never given up");
    let took = asked.elapsed();
    assert!(took >= Duration::from_secs(5), "{took:?}");
    assert_eq!(got.take(), Some(None), "its caller heard no token");
    assert_eq!(fake.activation_requests().len(), 1, "it was asked");

    fake.cmd(Cmd::HoldTokens(false));
    fake.sync();
    assert_eq!(token(&mut mgr, id, serial).as_deref(), Some("fake-token-2"));
    assert_eq!(mgr.state().activation_tokens_waiting(), 0);
}

/// Dispatches in short slices until `done` (a fake in vblank mode sends
/// nothing back after a commit to end a longer dispatch); whether it was.
fn pump_until(mgr: &mut SurfaceManager<TestHost>, done: impl Fn() -> bool) -> bool {
    let end = Instant::now() + WAIT;
    while Instant::now() < end {
        mgr.dispatch(Some(Duration::from_millis(5))).unwrap();
        if done() {
            return true;
        }
    }
    false
}

/// Indices of the buffer commits in `fake`'s log.
fn buffer_commits(fake: &Fake) -> Vec<usize> {
    fake.commits()
        .iter()
        .enumerate()
        .filter(|(_, c)| matches!(c.buffer, Some(Some(_))))
        .map(|(i, _)| i)
        .collect()
}

/// (eval-surface-leg) A fake in vblank mode shows commits only at the
/// refreshes it is sent: a frame after a shown one waits for the next
/// refresh (its feedback is held until then), every commit is logged with
/// what it leaves and the refresh that showed it, and a buffer the
/// manager replaced before a refresh (its give-up after a lost one) is
/// never shown.
#[test]
fn a_vblank_fake_shows_commits_at_its_refreshes() {
    let fake = Fake::compositor(SurfaceGlobals {
        presentation: true,
        vblank: true,
        ..SurfaceGlobals::default()
    });
    let mut mgr = manager(&fake);
    let spec = layer_spec(NodeKind::Panel, "Dash", "top_right", 400.0, 300.0);
    mgr.state_mut()
        .apply_surface_change(PANEL, SurfaceChange::Created(spec));
    assert!(pump_until(&mut mgr, || !buffer_commits(&fake).is_empty()));
    let refresh = Duration::from_nanos(16_666_667);
    let vblank = |seq: u64| {
        fake.cmd(Cmd::Vblank {
            time: Duration::from_secs(5) + refresh * seq as u32,
            refresh,
            seq,
        });
        fake.sync();
    };
    let first = buffer_commits(&fake);
    assert_eq!(first.len(), 1, "{:?}", fake.commits());
    let c = &fake.commits()[first[0]];
    assert_eq!(c.buffer_scale, 1);
    assert!(c.feedback, "the manager asks for feedback");
    assert_eq!(c.vblank, None, "shown before any refresh");
    assert!(!c.damage.is_empty(), "its damage is logged");
    vblank(1);
    assert_eq!(fake.commits()[first[0]].vblank, Some(1));

    // A frame after a shown one, then one that waits for the refresh.
    let square = |x: f32| Some(strand_scene::LogicalRect::new(x, 10.0, 20.0, 20.0));
    let frame = |mgr: &mut SurfaceManager<TestHost>, x: f32| {
        mgr.state_mut().host_mut().set_square(square(x));
        mgr.state_mut().poll();
    };
    frame(&mut mgr, 40.0);
    let ok = pump_until(&mut mgr, || buffer_commits(&fake).len() > 1);
    assert!(ok, "no frame after a shown one");
    frame(&mut mgr, 60.0);
    mgr.dispatch_until(Duration::from_millis(300), |_| false)
        .unwrap();
    assert_eq!(buffer_commits(&fake).len(), 2, "painted before the refresh");
    vblank(2);
    let ok = pump_until(&mut mgr, || buffer_commits(&fake).len() > 2);
    assert!(ok, "no frame after the refresh");
    let log = fake.commits();
    let b = buffer_commits(&fake);
    assert_eq!((log[b[1]].vblank, log[b[1]].superseded), (Some(2), false));
    assert_eq!(log[b[2]].vblank, None);

    // The next refresh is lost: the manager gives up waiting and paints
    // again, and only the last buffer is shown at the refresh after.
    frame(&mut mgr, 80.0);
    let ok = pump_until(&mut mgr, || buffer_commits(&fake).len() > 3);
    assert!(ok, "the manager never gave up on the lost refresh");
    vblank(3);
    let log = fake.commits();
    let b = buffer_commits(&fake);
    assert_eq!((log[b[2]].vblank, log[b[2]].superseded), (Some(3), true));
    assert_eq!((log[b[3]].vblank, log[b[3]].superseded), (Some(3), false));
}

/// (report) A glitch report's frame of a CPU surface is its newest
/// committed buffer, copied: the size the compositor holds and the
/// pixels painted last (the square moved in by the newest frame); the
/// refresh is the presentation feedback's, unknown without it.
#[test]
fn the_newest_committed_frame_is_copied_and_its_refresh_known() {
    use common::{BLUE, RED};
    let fake = presenting();
    let mut mgr = manager(&fake);
    let id = presented_panel(&fake, &mut mgr);
    new_content(&mut mgr, id);
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.surface(id)
                .is_some_and(|i| i.stats.presented + i.stats.discarded == i.stats.commits)
        })
        .unwrap();
    assert!(ok, "{:?}", mgr.state().surface(id));
    let info = mgr.state().surface(id).unwrap();
    let f = mgr.state_mut().frame_pixels(id).expect("a committed frame");
    assert_eq!(
        (f.width, f.height),
        (info.buffer_size.w, info.buffer_size.h)
    );
    assert_eq!(f.stride, f.width * 4);
    assert_eq!(f.rgba.len(), (f.width * f.height * 4) as usize);
    let rgb = |x, y| {
        let p = f.pixel(x, y).unwrap();
        [p[0], p[1], p[2]]
    };
    assert_eq!(rgb(0, 0), BLUE, "the background, as RGBA");
    assert_eq!(rgb(205, 55), RED, "the square the newest frame drew");
    assert_eq!(
        mgr.state().refresh(id),
        Some(Duration::from_nanos(16_666_666))
    );
    assert_eq!(mgr.state_mut().frame_pixels(SurfaceId(9_999)), None);
    // No presentation: the refresh is not known.
    let bare = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&bare);
    show_panel(&bare, &mut mgr);
    let id = mgr.state().surfaces_of(PANEL)[0];
    assert!(mgr.state_mut().frame_pixels(id).is_some());
    assert_eq!(mgr.state().refresh(id), None);
}

/// (oi-window) A `window` on the fake compositor: its first commit is
/// answered with a floating compositor's configure (no size, focused,
/// every capability), which it acks and paints at the size it asks for,
/// with its title, app id and window geometry; a configure that tiles it
/// at another size lays it out there (sized on both axes, told to the
/// host); what it asks (a maximize, a fullscreen) is recorded, not
/// answered; the compositor's close is its click away.
#[test]
fn a_window_on_the_fake_is_configured_acked_and_closed() {
    use strand_fake_wayland::WindowConfigure;
    use strand_scene::WindowAsk;
    use strand_surface::InputEvent;
    const WIN: NodeId = NodeId::new(9, 0);
    const APP: &str = "strand-Probe";
    let fake = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&fake);
    let spec = common::window_spec("Probe", "Probe window", 300.0, 200.0);
    mgr.state_mut()
        .apply_surface_change(WIN, SurfaceChange::Created(spec));
    let painted = |fake: &Fake, w: i32, h: i32| {
        fake.windows(APP).first().is_some_and(|r| {
            r.buffer
                == Some(strand_fake_wayland::BufferKind::Shm {
                    width: w,
                    height: h,
                })
                && r.toplevel
                    .as_ref()
                    .is_some_and(|t| t.geometry == Some((0, 0, w, h)))
        })
    };
    let ok = mgr
        .dispatch_until(WAIT, |_| painted(&fake, 300, 200))
        .unwrap();
    assert!(ok, "the window never painted: {:?}", fake.windows(APP));
    let rec = fake.windows(APP).remove(0);
    let t = rec.toplevel.expect("a toplevel");
    assert_eq!(t.title.as_deref(), Some("Probe window"));
    assert_eq!(t.configures.len(), 1, "{t:?}");
    let (serial, first) = t.configures[0];
    assert_eq!(first, WindowConfigure::default());
    assert!(t.acked.contains(&serial), "{t:?}");
    let state = mgr.state().toplevel_state(WIN).expect("configured");
    assert_eq!((state.size, state.sized), ((300, 200), (false, false)));
    assert!(state.activated && state.can_maximize && state.can_fullscreen);

    // Tiled at 500×400: laid out there, the host told.
    fake.cmd(Cmd::ConfigureWindow {
        app_id: APP.into(),
        configure: WindowConfigure {
            size: (500, 400),
            tiled: true,
            ..WindowConfigure::default()
        },
    });
    let ok = mgr
        .dispatch_until(WAIT, |_| painted(&fake, 500, 400))
        .unwrap();
    assert!(
        ok,
        "the tiled window never painted: {:?}",
        fake.windows(APP)
    );
    let state = mgr.state().toplevel_state(WIN).expect("configured");
    assert_eq!((state.size, state.sized), ((500, 400), (true, true)));
    assert!(state.tiled);
    let told = mgr.state().host().window_states.last().map(|(_, s)| *s);
    assert_eq!(told, Some(state));
    let t = fake.windows(APP).remove(0).toplevel.expect("a toplevel");
    assert_eq!(t.acked.len(), 2, "{t:?}");

    // Its asks reach the compositor, which leaves them unanswered.
    mgr.state_mut().window_ask(WIN, WindowAsk::Maximize, None);
    mgr.state_mut().window_ask(WIN, WindowAsk::Fullscreen, None);
    // (The fake answers nothing: polled, not waited on an event.)
    let asked = || {
        fake.windows(APP)
            .first()
            .and_then(|r| r.toplevel.as_ref())
            .is_some_and(|t| t.asks == ["maximize", "fullscreen"])
    };
    let deadline = Instant::now() + WAIT;
    while !asked() && Instant::now() < deadline {
        mgr.dispatch(Some(Duration::from_millis(20))).unwrap();
    }
    assert!(asked(), "the asks never came: {:?}", fake.windows(APP));

    // The compositor's close: its click away.
    let id = mgr.state().surfaces_of(WIN)[0];
    fake.cmd(Cmd::CloseWindow(APP.into()));
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.host()
                .input
                .contains(&InputEvent::ClickAway { surface: id })
        })
        .unwrap();
    assert!(ok, "the close never came: {:?}", mgr.state().host().input);
    let t = fake.windows(APP).remove(0).toplevel.expect("a toplevel");
    assert_eq!(t.closed, 1);
}

/// (oi-window) With `window_configure_on_cmd` (the eval surface leg's
/// fake), a window's first configure waits for the compositor's word for
/// its app id: none, no configure and nothing painted; then the one
/// given, here maximised at 640×480, which it is first painted at.
#[test]
fn a_windows_first_configure_can_wait_for_the_compositors_word() {
    use strand_fake_wayland::WindowConfigure;
    const WIN: NodeId = NodeId::new(9, 0);
    const APP: &str = "strand-Probe";
    let fake = Fake::compositor(SurfaceGlobals {
        window_configure_on_cmd: true,
        ..SurfaceGlobals::default()
    });
    let mut mgr = manager(&fake);
    let spec = common::window_spec("Probe", "Probe", 300.0, 200.0);
    mgr.state_mut()
        .apply_surface_change(WIN, SurfaceChange::Created(spec));
    // Its first commit, unanswered.
    let ok = mgr
        .dispatch_until(WAIT, |_| {
            fake.windows(APP).first().is_some_and(|r| r.commits > 0)
        })
        .unwrap();
    assert!(ok, "no first commit: {:?}", fake.surfaces());
    mgr.dispatch_until(Duration::from_millis(200), |_| false)
        .unwrap();
    let rec = fake.windows(APP).remove(0);
    assert_eq!(rec.buffer, None);
    assert_eq!(rec.toplevel.map(|t| t.configures.len()), Some(0));
    assert_eq!(mgr.state().toplevel_state(WIN), None);

    fake.cmd(Cmd::ConfigureWindow {
        app_id: APP.into(),
        configure: WindowConfigure {
            size: (640, 480),
            maximized: true,
            ..WindowConfigure::default()
        },
    });
    let ok = mgr
        .dispatch_until(WAIT, |_| {
            fake.windows(APP).first().is_some_and(|r| {
                r.buffer
                    == Some(strand_fake_wayland::BufferKind::Shm {
                        width: 640,
                        height: 480,
                    })
            })
        })
        .unwrap();
    assert!(ok, "never painted maximised: {:?}", fake.windows(APP));
    let rec = fake.windows(APP).remove(0);
    assert_eq!(rec.buffer_commits, 1, "first painted at 640×480");
    let state = mgr.state().toplevel_state(WIN).expect("configured");
    assert!(state.maximized && state.sized == (true, true));
}

/// (integrate) A window's move or resize hands the press that asked it
/// to the compositor, whose grab then owns the button: sway, niri and
/// labwc send the window a leave at once, but Hyprland sends the
/// button's release when the move ends, on the spot of the window the
/// press was on (it moved with the pointer), which strand would take as
/// the end of its press there, a click (the compositor matrix's
/// Hyprland log, GitHub run 40303477902). The surface manager ends the
/// press for strand as a leave does, once per ask, on a compositor (this
/// fake) that sends nothing back.
#[test]
fn a_press_handed_to_the_compositor_ends_for_strand() {
    use strand_scene::{Anchor, InputEvent, WindowAsk};
    const BAR: NodeId = NodeId::new(1, 0);
    const WIN: NodeId = NodeId::new(3, 0);
    let fake = Fake::builder()
        .toplevel_list(false)
        .surfaces(SurfaceGlobals::default())
        .seats(1)
        .start();
    let mut mgr = manager(&fake);
    mgr.state_mut()
        .apply_surface_change(BAR, SurfaceChange::Created(common::bar_spec("Top", 36.0)));
    mgr.state_mut().apply_surface_change(
        WIN,
        SurfaceChange::Created(common::window_spec("Probe", "Probe", 400.0, 300.0)),
    );
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            !s.surfaces_of(WIN).is_empty()
                && s.surfaces_of(BAR)
                    .first()
                    .and_then(|id| s.surface(*id))
                    .is_some_and(|i| i.stats.commits > 0)
        })
        .unwrap();
    assert!(ok, "the bar maps and the window is made");
    let win = mgr.state().surfaces_of(WIN)[0];
    // A press (a key's: the fake has no pointer) gives the seat a serial.
    fake.cmd(Cmd::KeyboardEnter("strand-Top"));
    fake.cmd(Cmd::Key(1, true));
    let ok = mgr
        .dispatch_until(WAIT, |s| {
            s.host()
                .input
                .iter()
                .any(|e| matches!(e, InputEvent::Key { .. }))
        })
        .unwrap();
    assert!(ok, "the press reached the bar");
    for (ask, said) in [
        (WindowAsk::Move, "move "),
        (WindowAsk::Resize(Anchor::BottomRight), "resize "),
    ] {
        let n = mgr.state().host().input.len();
        mgr.state_mut().window_ask(WIN, ask, None);
        let asked = |fake: &Fake| {
            fake.windows("strand-Probe")
                .first()
                .and_then(|w| w.toplevel.as_ref())
                .is_some_and(|t| t.asks.iter().any(|a| a.starts_with(said)))
        };
        // The fake answers an ask with nothing, so it is watched itself.
        let deadline = Instant::now() + WAIT;
        while !asked(&fake) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(asked(&fake), "the compositor was asked to {said}");
        let leaves = mgr.state().host().input[n..]
            .iter()
            .filter(|e| matches!(e, InputEvent::PointerLeave { surface } if *surface == win))
            .count();
        assert_eq!(leaves, 1, "{ask:?} ends strand's press once");
    }
}

/// The real renderer as the surface host, set up as the binary sets it up
/// on Hyprland: poses delegated, but scales and moves painted.
struct Hypr {
    renderer: strand_render::Renderer,
}

impl strand_scene::Painter for Hypr {
    fn paint(
        &mut self,
        surface: SurfaceId,
        target: &mut strand_scene::PaintTarget<'_>,
    ) -> strand_scene::Damage {
        self.renderer.paint(surface, target)
    }

    fn wants_frame(&self, surface: SurfaceId) -> bool {
        self.renderer.wants_frame(surface)
    }

    fn opaque_region(&self, surface: SurfaceId) -> strand_scene::Damage {
        self.renderer.opaque_region(surface)
    }

    fn surface_pose(&self, surface: SurfaceId) -> Option<strand_scene::SurfacePose> {
        self.renderer.delegated_pose(surface)
    }

    fn input_region(&self, surface: SurfaceId) -> Option<Vec<strand_scene::LogicalRect>> {
        self.renderer.input_region(surface)
    }
}

impl strand_surface::SurfaceHost for Hypr {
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

    fn compositor_caps(&mut self, caps: &CompositorCaps) {
        self.renderer.set_compositor_poses(caps.delegates_poses());
        self.renderer.set_compositor_pose_scale(false);
        self.renderer.set_compositor_pose_offset(false);
    }
}

/// Hands the renderer's surface changes to the manager, as the binary's
/// loop does, until `done` or `timeout`.
fn run_hypr(
    mgr: &mut SurfaceManager<Hypr>,
    timeout: Duration,
    mut done: impl FnMut(&strand_surface::State<Hypr>) -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let state = mgr.state_mut();
        state.host_mut().renderer.update();
        if state.host().renderer.has_surface_changes() {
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

/// (centred-surface, shadow-buffer, m4-surface-w2) Hyprland animates the
/// box of a mapped layer surface on every `set_size`, `set_margin`,
/// `set_anchor` or `set_exclusive_zone` and draws the current buffer
/// there, so once configured a surface asks for nothing again: an island
/// with an exclusive zone and an entering slide, and a two-way launcher
/// (so with a click-away catcher) whose shadowed card springs its width,
/// then its height past its row's top, opened, closed and opened again,
/// on an output the manager never learns (no `xdg_output`, no
/// `wl_surface.enter`). Both openings ask for the same, stretched along
/// the top edge, and the first configure carries the output's width.
#[test]
fn a_mapped_layer_surface_sends_no_layer_state_after_its_first_configure() {
    use strand_scene::{Insets, Painter, Prop, PropValue, SceneDiff, SceneOp, Shadow, Transition};
    const ISLAND: NodeId = NodeId::new(40, 0);
    const PILL: NodeId = NodeId::new(41, 0);
    const LAUNCHER: NodeId = NodeId::new(42, 0);
    const ROW: NodeId = NodeId::new(43, 0);
    const CARD: NodeId = NodeId::new(44, 0);
    let fake = Fake::compositor(SurfaceGlobals::default());
    let conn = Connection::from_socket(fake.connect()).expect("a connection to the fake");
    let font = std::fs::read(strand_text::test_font_path()).unwrap();
    let engine = strand_text::TextEngine::new(strand_text::FontConfig::isolated(vec![
        std::sync::Arc::new(font),
    ]));
    let host = Hypr {
        renderer: strand_render::Renderer::new(strand_render::TextBackend::Inline(Box::new(
            engine,
        ))),
    };
    let mut mgr = SurfaceManager::with_connection(conn, host, Config::default()).unwrap();
    let shadow = PropValue::Shadow(vec![Shadow {
        x: 0.0,
        y: 6.0,
        blur: 18.0,
        spread: 0.0,
        color: strand_scene::Color::from_hex("#00000048").unwrap(),
    }]);
    let bg = PropValue::Color(strand_scene::Color::from_hex("#1e1e2e").unwrap());
    let top = |t: f32| {
        PropValue::Insets(Insets {
            top: t,
            ..Insets::default()
        })
    };
    let kw = |k: &str| PropValue::Keyword(k.into());
    let mut d = SceneDiff::default();
    d.create(ISLAND, NodeKind::Panel, None, 0)
        .set(ISLAND, Prop::Name, PropValue::Text("Island".into()))
        .set(ISLAND, Prop::Anchor, kw("top"))
        .set(ISLAND, Prop::Margin, top(6.0))
        .set(ISLAND, Prop::Exclusive, PropValue::Number(34.0))
        .set(
            ISLAND,
            Prop::Enter,
            PropValue::Pose(vec![
                (Prop::Y, PropValue::Number(-14.0)),
                (Prop::Opacity, PropValue::Number(0.0)),
            ]),
        );
    d.create(PILL, NodeKind::Box, Some(ISLAND), 0)
        .set(PILL, Prop::Width, PropValue::Number(508.0))
        .set(PILL, Prop::Height, PropValue::Number(32.0))
        .set(PILL, Prop::Bg, bg.clone())
        .set(PILL, Prop::Shadow, shadow.clone());
    d.create(LAUNCHER, NodeKind::Panel, None, 1)
        .set(LAUNCHER, Prop::Name, PropValue::Text("Launcher".into()))
        .set(LAUNCHER, Prop::Layer, kw("overlay"))
        .set(LAUNCHER, Prop::Anchor, kw("top"))
        .set(LAUNCHER, Prop::Margin, top(-34.0))
        .set(LAUNCHER, Prop::Keyboard, kw("exclusive"))
        .set(LAUNCHER, Prop::Open, PropValue::Bool(false))
        .set(LAUNCHER, Prop::TwoWay, PropValue::List(vec![kw("open")]))
        .set(
            LAUNCHER,
            Prop::Exit,
            PropValue::Pose(vec![(Prop::Opacity, PropValue::Number(0.0))]),
        );
    d.create(ROW, NodeKind::Row, Some(LAUNCHER), 0)
        .set(ROW, Prop::Width, PropValue::Number(640.0))
        .set(ROW, Prop::Height, PropValue::Number(348.0))
        .set(ROW, Prop::Justify, kw("center"))
        .set(ROW, Prop::Align, kw("start"));
    d.create(CARD, NodeKind::Col, Some(ROW), 0)
        .set(CARD, Prop::Bg, bg)
        .set(CARD, Prop::Shadow, shadow);
    let spring = |d: &mut SceneDiff, prop: Prop, v: f32| {
        d.push(SceneOp::SetProp {
            id: CARD,
            prop,
            value: PropValue::Number(v),
            transition: Transition::Spring {
                stiffness: 1600.0,
                damping: 1.0,
            },
        });
    };
    spring(&mut d, Prop::Width, 508.0);
    spring(&mut d, Prop::Height, 32.0);
    let errors = mgr.state_mut().host_mut().renderer.apply(d);
    assert!(errors.is_empty(), "{errors:?}");
    mgr.state_mut().poll();
    let still = |s: &strand_surface::State<Hypr>, node: NodeId| {
        let ids = s.surfaces_of(node);
        !ids.is_empty()
            && ids.iter().all(|id| {
                s.surfaces()
                    .iter()
                    .any(|i| i.id == *id && i.stats.commits > 0)
                    && !s.host().renderer.wants_frame(*id)
            })
    };
    assert!(
        run_hypr(&mut mgr, WAIT, |s| still(s, ISLAND)),
        "the island never settled"
    );
    let step = |mgr: &mut SurfaceManager<Hypr>, f: &dyn Fn(&mut SceneDiff)| {
        let mut d = SceneDiff::default();
        f(&mut d);
        let errors = mgr.state_mut().host_mut().renderer.apply(d);
        assert!(errors.is_empty(), "{errors:?}");
        mgr.state_mut().poll();
        run_hypr(mgr, Duration::from_millis(120), |_| false);
    };
    for round in 0..2 {
        step(&mut mgr, &|d| {
            d.set(LAUNCHER, Prop::Open, PropValue::Bool(true));
            spring(d, Prop::Width, 640.0);
        });
        step(&mut mgr, &|d| spring(d, Prop::Height, 348.0));
        assert!(
            run_hypr(&mut mgr, WAIT, |s| still(s, LAUNCHER)),
            "round {round}: the launcher never settled open: {:?} {:?} {:?}",
            mgr.state().surfaces_of(LAUNCHER),
            mgr.state()
                .surfaces_of(LAUNCHER)
                .iter()
                .map(|id| mgr.state().host().renderer.wants_frame(*id))
                .collect::<Vec<_>>(),
            mgr.state().surfaces()
        );
        step(&mut mgr, &|d| spring(d, Prop::Height, 32.0));
        step(&mut mgr, &|d| spring(d, Prop::Width, 508.0));
        step(&mut mgr, &|d| {
            d.set(LAUNCHER, Prop::Open, PropValue::Bool(false));
        });
        assert!(
            run_hypr(&mut mgr, WAIT, |s| s.surfaces_of(LAUNCHER).is_empty()),
            "round {round}: the launcher never went"
        );
    }
    let records = fake.surfaces();
    let logs = |ns: &str| -> Vec<Vec<String>> {
        records
            .iter()
            .filter(|r| r.namespace.as_deref() == Some(ns))
            .map(|r| r.layer_log.clone())
            .collect()
    };
    for ns in ["strand-Island", "strand-Launcher"] {
        for log in logs(ns) {
            let first = log.iter().position(|e| e.starts_with("configure"));
            let after = first.map_or(&[][..], |i| &log[i..]);
            assert!(
                after.iter().all(|e| e.starts_with("configure")),
                "{ns} asked for layer state after its first configure: {log:?}"
            );
        }
    }
    let launcher = logs("strand-Launcher");
    assert_eq!(launcher.len(), 2, "one surface per opening: {launcher:?}");
    assert_eq!(launcher[0], launcher[1], "both openings ask the same");
    let configure = launcher[0].iter().find(|e| e.starts_with("configure"));
    assert!(
        configure.is_some_and(|c| c.starts_with("configure 1920x")),
        "stretched to the output from its first configure: {launcher:?}"
    );
}

/// (window-edge) A window whose shadows reach past its box (19 px on
/// its left, as the owner's Upkeep window's glow did) commits that
/// overhang while it floats: its buffer the box plus it, its window
/// geometry the box inside it. Framed by the compositor (Hyprland's
/// configure: maximized and tiled on every edge, at its tile's size),
/// its buffer is its box at once, its window geometry at (0, 0) and its
/// input region the whole of it: Hyprland draws a toplevel's buffer from
/// its corner whatever the geometry's offset, so an overhang showed as a
/// transparent strip inside its border. Floating again, the overhang
/// comes back.
#[test]
fn a_framed_window_commits_its_box_alone() {
    use strand_fake_wayland::{BufferKind, WindowConfigure};
    use strand_scene::Insets;
    const WIN: NodeId = NodeId::new(9, 0);
    const APP: &str = "strand-Upkeep";
    let fake = Fake::compositor(SurfaceGlobals::default());
    let mut mgr = manager(&fake);
    let mut spec = common::window_spec("Upkeep", "Upkeep", 300.0, 200.0);
    spec.overhang = Insets {
        top: 4.0,
        right: 6.0,
        bottom: 8.0,
        left: 19.0,
    };
    mgr.state_mut()
        .apply_surface_change(WIN, SurfaceChange::Created(spec));
    let committed = |fake: &Fake, buffer: (i32, i32), geometry: (i32, i32, i32, i32)| {
        fake.windows(APP).first().is_some_and(|r| {
            r.buffer
                == Some(BufferKind::Shm {
                    width: buffer.0,
                    height: buffer.1,
                })
                && r.toplevel
                    .as_ref()
                    .is_some_and(|t| t.geometry == Some(geometry))
        })
    };
    // Floating at its own size: the box inside its overhang.
    let ok = mgr
        .dispatch_until(WAIT, |_| committed(&fake, (325, 212), (19, 4, 300, 200)))
        .unwrap();
    assert!(ok, "the floating window: {:?}", fake.windows(APP));
    let input = fake.windows(APP)[0].input.clone().expect("an input region");
    assert!(
        !input.contains(18, 100) && input.contains(19, 100),
        "{input:?}"
    );

    // Hyprland's configure: maximized, tiled, at its tile's size.
    let framed = WindowConfigure {
        size: (1238, 638),
        maximized: true,
        tiled: true,
        ..WindowConfigure::default()
    };
    fake.cmd(Cmd::ConfigureWindow {
        app_id: APP.into(),
        configure: framed,
    });
    let ok = mgr
        .dispatch_until(WAIT, |_| committed(&fake, (1238, 638), (0, 0, 1238, 638)))
        .unwrap();
    assert!(ok, "the framed window: {:?}", fake.windows(APP));
    // `None`: the whole surface.
    let input = fake.windows(APP)[0].input.clone();
    assert!(
        input
            .as_ref()
            .is_none_or(|i| i.contains(0, 0) && i.contains(1237, 637)),
        "{input:?}"
    );
    let state = mgr.state().toplevel_state(WIN).expect("configured");
    assert!(state.framed() && state.size == (1238, 638), "{state:?}");
    // Tiled on its own, or fullscreen, frames it too.
    for configure in [
        WindowConfigure {
            size: (900, 500),
            tiled: true,
            ..WindowConfigure::default()
        },
        WindowConfigure {
            size: (1920, 1080),
            fullscreen: true,
            ..WindowConfigure::default()
        },
    ] {
        fake.cmd(Cmd::ConfigureWindow {
            app_id: APP.into(),
            configure,
        });
        let (w, h) = (configure.size.0 as i32, configure.size.1 as i32);
        let ok = mgr
            .dispatch_until(WAIT, |_| committed(&fake, (w, h), (0, 0, w, h)))
            .unwrap();
        assert!(ok, "{configure:?}: {:?}", fake.windows(APP));
    }

    // Floating again, at its own size: its overhang is back.
    fake.cmd(Cmd::ConfigureWindow {
        app_id: APP.into(),
        configure: WindowConfigure::default(),
    });
    let ok = mgr
        .dispatch_until(WAIT, |_| committed(&fake, (325, 212), (19, 4, 300, 200)))
        .unwrap();
    assert!(ok, "floating again: {:?}", fake.windows(APP));
}
