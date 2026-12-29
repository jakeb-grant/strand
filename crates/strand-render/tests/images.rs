//! `icon` and `image` (design.md: images decode at drawn size into a
//! 32 MB LRU; icons from the freedesktop icon theme, symbolic icons
//! recoloured by `color`): offline PNGs against an icon theme made in a
//! temporary directory, so the result does not depend on the icons
//! installed on the machine.
//! Regenerate with `STRAND_BLESS=1 cargo test -p strand-render --test images`.

mod common;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use common::*;
use strand_render::Renderer;
use strand_render::image::{Fit, IMAGE_CACHE_BYTES, IconTheme, ImageKey, load};
use strand_scene::*;

const TOLERANCE: u8 = 3;

/// An X, 16 × 16, black: a symbolic icon (drawn in the node's colour).
const CLOSE_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
<path d="M3 3 L13 13 M13 3 L3 13" stroke="black" stroke-width="2.5" fill="none"/></svg>"#;

/// A full-colour scalable app icon: a green rounded square with a white dot.
const APP_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48">
<rect x="4" y="4" width="40" height="40" rx="10" fill="#98c379"/>
<circle cx="24" cy="24" r="8" fill="#ffffff"/></svg>"##;

fn write_png(path: &Path, w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) {
    let mut rgba = Vec::new();
    for y in 0..h {
        for x in 0..w {
            rgba.extend_from_slice(&f(x, y));
        }
    }
    common::write_png(path, w, h, &rgba);
}

/// The test icon theme, `StrandTest`, under a temporary
/// `XDG_DATA_DIRS`. freedesktop-icons reads the search paths once per
/// process, so every test here shares it and sets it up before the
/// first lookup.
fn theme_dir() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let root = std::env::temp_dir().join(format!("strand-icons-{}", std::process::id()));
        let theme = root.join("share/icons/StrandTest");
        std::fs::create_dir_all(theme.join("scalable/status")).unwrap();
        std::fs::create_dir_all(theme.join("scalable/apps")).unwrap();
        std::fs::create_dir_all(theme.join("16x16/devices")).unwrap();
        std::fs::write(
            theme.join("index.theme"),
            "[Icon Theme]\nName=StrandTest\nInherits=hicolor\n\
             Directories=scalable/status,scalable/apps,16x16/devices\n\n\
             [scalable/status]\nSize=16\nMinSize=8\nMaxSize=512\nType=Scalable\n\n\
             [scalable/apps]\nSize=48\nMinSize=8\nMaxSize=512\nType=Scalable\n\n\
             [16x16/devices]\nSize=16\nType=Fixed\n",
        )
        .unwrap();
        std::fs::write(
            theme.join("scalable/status/window-close-symbolic.svg"),
            CLOSE_SVG,
        )
        .unwrap();
        std::fs::write(theme.join("scalable/apps/strand-app.svg"), APP_SVG).unwrap();
        // A fixed-size bitmap: orange left half, blue right half.
        write_png(
            &theme.join("16x16/devices/battery-full.png"),
            16,
            16,
            |x, _| {
                if x < 8 {
                    [0xd1, 0x9a, 0x66, 0xff]
                } else {
                    [0x61, 0xaf, 0xef, 0xff]
                }
            },
        );
        // SAFETY: set before any thread of this test binary looks icons
        // up (the first call to `theme_dir` comes before every lookup).
        unsafe {
            std::env::set_var("XDG_DATA_DIRS", root.join("share"));
            std::env::set_var("XDG_DATA_HOME", root.join("home-share"));
            std::env::set_var("HOME", root.join("home"));
        }
        root
    })
}

fn renderer_with_theme() -> Renderer {
    theme_dir();
    let mut r = renderer();
    r.set_icon_theme_inline("StrandTest");
    r
}

fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

fn scene(photo: &str, gradient: &str) -> SceneDiff {
    let mut b = Builder::default();
    let root = b.node(
        NodeKind::Panel,
        None,
        vec![
            (Prop::Width, num(280.0)),
            (Prop::Height, num(60.0)),
            (Prop::Bg, color("#282c34")),
            (Prop::Color, color("#e5c07b")),
        ],
    );
    let row = b.node(
        NodeKind::Row,
        Some(root),
        vec![(Prop::Pad, num(8.0)), (Prop::Gap, num(8.0))],
    );
    // A symbolic icon in the inherited colour, one in its own colour.
    b.node(
        NodeKind::Icon,
        Some(row),
        vec![
            (Prop::Source, text("window-close-symbolic")),
            (Prop::Size, num(20.0)),
        ],
    );
    b.node(
        NodeKind::Icon,
        Some(row),
        vec![
            (Prop::Source, text("window-close-symbolic")),
            (Prop::Size, num(14.0)),
            (Prop::Color, color("#e06c75")),
        ],
    );
    // A full-colour icon by name through `image` (an app's icon), at 32.
    b.node(
        NodeKind::Image,
        Some(row),
        vec![(Prop::Source, text("strand-app")), (Prop::Size, num(32.0))],
    );
    // A fixed-size bitmap icon scaled up.
    b.node(
        NodeKind::Icon,
        Some(row),
        vec![
            (Prop::Source, text("battery-full")),
            (Prop::Size, num(24.0)),
        ],
    );
    // A JPEG file, covering a square with rounded corners.
    b.node(
        NodeKind::Image,
        Some(row),
        vec![
            (Prop::Source, text(photo)),
            (Prop::Size, num(36.0)),
            (Prop::Fit, PropValue::Keyword("cover".into())),
            (Prop::Radius, num(8.0)),
        ],
    );
    // A PNG file, contained (letterboxed).
    b.node(
        NodeKind::Image,
        Some(row),
        vec![
            (Prop::Source, text(gradient)),
            (Prop::Width, num(40.0)),
            (Prop::Height, num(30.0)),
        ],
    );
    // A missing icon draws nothing and breaks nothing.
    b.node(
        NodeKind::Icon,
        Some(row),
        vec![
            (Prop::Source, text("no-such-icon")),
            (Prop::Size, num(16.0)),
        ],
    );
    b.diff
}

fn gradient_png() -> String {
    let path = theme_dir().join("gradient.png");
    if !path.exists() {
        write_png(&path, 64, 32, |x, _| {
            let v = (x * 4) as u8;
            [v, 255 - v, 128, 255]
        });
    }
    path.to_string_lossy().into_owned()
}

fn show(r: &mut Renderer, diff: SceneDiff) -> Buffer {
    assert!(r.apply(diff).is_empty());
    let root = r.tree().roots()[0];
    r.attach_surface(SurfaceId(1), root);
    r.configure_surface(SurfaceId(1), Size::new(280, 60), Scale::ONE);
    let mut buf = Buffer::new(280, 60, Scale::ONE);
    buf.paint(r, SurfaceId(1), 0);
    buf
}

#[test]
fn icons_and_images_at_drawn_size() {
    let mut r = renderer_with_theme();
    let buf = show(&mut r, scene(&fixture("halves.jpg"), &gradient_png()));
    let boxes = r.boxes(SurfaceId(1)).unwrap().rects.clone();
    let mut nodes: Vec<(NodeId, LogicalRect)> = boxes.into_iter().collect();
    nodes.sort_by_key(|(n, _)| n.index);
    let rect = |i: usize| nodes.iter().find(|(n, _)| n.index as usize == i).unwrap().1;
    let px =
        |b: LogicalRect, fx: f32, fy: f32| buf.px((b.x + b.w * fx) as u32, (b.y + b.h * fy) as u32);
    // The symbolic X at its centre is the inherited colour (#e5c07b).
    let x = px(rect(2), 0.5, 0.5);
    assert!(x[2] > 0xd0 && x[1] > 0xa0 && x[0] < 0x90, "{x:?}");
    // ... and the second in its own colour (#e06c75).
    let x2 = px(rect(3), 0.5, 0.5);
    assert!(x2[2] > 0xc0 && x2[1] < 0x90, "{x2:?}");
    // The app icon keeps its colours: green body, white dot.
    let body = px(rect(4), 0.2, 0.5);
    assert!(body[1] > body[2] && body[1] > body[0], "{body:?}");
    assert!(px(rect(4), 0.5, 0.5)[0] > 0xf0);
    // The bitmap scaled to 24: orange then blue.
    assert!(px(rect(5), 0.2, 0.5)[2] > 0xc0);
    assert!(px(rect(5), 0.8, 0.5)[0] > 0xc0);
    // The JPEG covering a square: red on the left, blue on the right
    // (2:1 cropped to its middle).
    let (l, rr) = (px(rect(6), 0.2, 0.5), px(rect(6), 0.8, 0.5));
    assert!(l[2] > 0xc0 && rr[0] > 0xc0, "{l:?} {rr:?}");
    // The PNG contained: 40 × 30 holds a 2:1 image as 40 × 20, bands
    // of panel above and below.
    assert_eq!(px(rect(7), 0.5, 0.05), [0x34, 0x2c, 0x28, 0xff]);
    assert_ne!(px(rect(7), 0.5, 0.5), [0x34, 0x2c, 0x28, 0xff]);
    assert!(r.image_bytes() > 0 && r.image_bytes() <= IMAGE_CACHE_BYTES);
    assert_matches_ref("images_icons", &buf, TOLERANCE);
}

/// At 2× everything is decoded at twice the size: sharp, not scaled up.
#[test]
fn icons_are_decoded_for_the_scale() {
    theme_dir();
    let theme = IconTheme::named("StrandTest");
    let key = |w| ImageKey {
        source: "window-close-symbolic".into(),
        icon: true,
        w,
        h: w,
        fit: Fit::Contain,
        scale: (w / 16) as u16,
        frame: 0,
    };
    let one = load(&key(16), &theme).unwrap();
    let two = load(&key(32), &theme).unwrap();
    assert!(one.symbolic && two.symbolic);
    assert_eq!((one.pixmap.width(), two.pixmap.width()), (16, 32));
    // The stroke is about 2.5 px at 1× and 5 px at 2×.
    let ink = |p: &vello_cpu::Pixmap| p.data().iter().filter(|c| c.a > 128).count();
    let (a, b) = (ink(&one.pixmap), ink(&two.pixmap));
    assert!(b > 3 * a && b < 5 * a, "{a} {b}");
}

/// Decoded images stay within `IMAGE_CACHE_BYTES` (32 MB) however many
/// are drawn: the least recently drawn go first.
#[test]
fn the_image_cache_holds_its_budget() {
    let mut r = renderer_with_theme();
    let mut b = Builder::default();
    let root = b.node(
        NodeKind::Panel,
        None,
        vec![(Prop::Width, num(600.0)), (Prop::Height, num(600.0))],
    );
    let photo = fixture("halves.jpg");
    // More 512-wide decodes (0.5 to 1 MB each) of the same file than the
    // budget holds, stacked.
    let n = 2 * (IMAGE_CACHE_BYTES >> 20) as u32 + 4;
    for i in 0..n {
        b.node(
            NodeKind::Image,
            Some(root),
            vec![
                (Prop::Source, text(&photo)),
                (Prop::Place, PropValue::Keyword("absolute".into())),
                (Prop::Width, num(512.0 - i as f32)),
                (Prop::Height, num(512.0)),
            ],
        );
    }
    assert!(r.apply(b.diff).is_empty());
    r.attach_surface(SurfaceId(1), root);
    r.configure_surface(SurfaceId(1), Size::new(600, 600), Scale::ONE);
    let mut buf = Buffer::new(600, 600, Scale::ONE);
    buf.paint(&mut r, SurfaceId(1), 0);
    // One frame needs all of them: kept while drawn. After the frame a
    // new image pushes the oldest out.
    assert!(r.image_bytes() > IMAGE_CACHE_BYTES, "kept while drawn");
    let mut d = SceneDiff::new();
    for i in 0..n {
        d.push(SceneOp::Remove {
            id: NodeId::new(i + 1, 0),
            window: false,
        });
    }
    r.apply(d);
    buf.paint(&mut r, SurfaceId(1), 1);
    let mut d = SceneDiff::new();
    d.create(NodeId::new(n + 20, 0), NodeKind::Image, Some(root), 0)
        .set(NodeId::new(n + 20, 0), Prop::Source, text(&photo))
        .set(NodeId::new(n + 20, 0), Prop::Size, num(100.0));
    r.apply(d);
    buf.paint(&mut r, SurfaceId(1), 1);
    assert!(
        r.image_bytes() <= IMAGE_CACHE_BYTES,
        "{} bytes",
        r.image_bytes()
    );
}

/// A launcher of 300 apps at 2× (48 px icons drawn at 96 px, 36 kB
/// each, from 256 px PNGs) scrolled from top to bottom, closed and
/// opened again, then scrolled back: every icon was decoded once, and
/// none again (decisions.md, m5-speed-caches: the 6 MB cache held about
/// 170 of them, so a reopened launcher decoded its first rows again and
/// they popped in late).
#[test]
fn a_reopened_launcher_decodes_no_icon_again() {
    use std::time::Instant;
    use strand_render::image::{ImageBackend, ImageStore};
    const APPS: usize = 300;
    const ROWS: usize = 12;
    let dir = theme_dir().join("launcher-apps");
    std::fs::create_dir_all(&dir).unwrap();
    let keys: Vec<ImageKey> = (0..APPS)
        .map(|i| {
            let path = dir.join(format!("app{i}.png"));
            if !path.exists() {
                let tint = (i * 37 % 256) as u8;
                write_png(&path, 256, 256, |x, y| {
                    [tint, (x as u8) ^ tint, (y as u8).wrapping_add(tint), 255]
                });
            }
            ImageKey {
                source: path.to_string_lossy().into_owned(),
                icon: false,
                w: 96,
                h: 96,
                fit: Fit::Contain,
                scale: 2,
                frame: 0,
            }
        })
        .collect();
    let mut s = ImageStore::new(ImageBackend::Inline(IconTheme::named("StrandTest")));
    let surface = SurfaceId(1);
    // Scrolls a window of ROWS rows over `order`, one row a frame,
    // counting the decodes each frame asks for.
    let scroll = |s: &mut ImageStore, firsts: &mut dyn Iterator<Item = usize>| {
        let (mut decodes, start) = (0, Instant::now());
        for first in firsts {
            let window = &keys[first..first + ROWS];
            decodes += window.iter().filter(|k| s.get(k).is_none()).count();
            s.want(surface, window, false);
        }
        (decodes, start.elapsed())
    };
    let (first_pass, _) = scroll(&mut s, &mut (0..=APPS - ROWS));
    assert_eq!(first_pass, APPS, "each icon decoded once");
    assert!(s.bytes() <= IMAGE_CACHE_BYTES);
    // Closed, then opened again at the top and scrolled back down.
    s.forget(surface);
    let (again, took) = scroll(&mut s, &mut (0..=APPS - ROWS));
    eprintln!("reopened launcher: {again} icons decoded again in {took:?}");
    assert_eq!(again, 0, "a reopened launcher decodes no icon again");
}

/// With a text worker, images decode on a worker too and the frame that
/// follows the delivery draws them.
#[test]
fn a_worker_decodes_off_the_render_thread() {
    use strand_text::{FontConfig, TextWorker, test_font_path};
    theme_dir();
    let data = std::fs::read(test_font_path()).unwrap();
    let woken = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w2 = woken.clone();
    let worker = TextWorker::spawn_with_waker(
        FontConfig::isolated(vec![std::sync::Arc::new(data)]),
        Some(Box::new(move || {
            w2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })),
    )
    .unwrap();
    let mut r = Renderer::new(strand_render::TextBackend::Worker(worker));
    let mut b = Builder::default();
    let root = b.node(
        NodeKind::Panel,
        None,
        vec![(Prop::Width, num(40.0)), (Prop::Height, num(40.0))],
    );
    b.node(
        NodeKind::Image,
        Some(root),
        vec![
            (Prop::Source, text(&fixture("halves.jpg"))),
            (Prop::Size, num(40.0)),
        ],
    );
    assert!(r.apply(b.diff).is_empty());
    r.attach_surface(SurfaceId(1), root);
    r.configure_surface(SurfaceId(1), Size::new(40, 40), Scale::ONE);
    let mut buf = Buffer::new(40, 40, Scale::ONE);
    buf.paint(&mut r, SurfaceId(1), 0);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while r.image_bytes() == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
        r.update();
    }
    assert!(r.image_bytes() > 0, "decoded");
    assert!(
        woken.load(std::sync::atomic::Ordering::SeqCst) > 0,
        "woke the loop"
    );
    use strand_scene::Painter;
    // A frame is wanted to draw it, unless the decode was so quick that
    // the first frame's paint already took it in and drew it.
    let drawn_first = buf.px(5, 20)[2] > 0xc0;
    assert!(r.wants_frame(SurfaceId(1)) || drawn_first);
    buf.paint(&mut r, SurfaceId(1), 1);
    assert!(buf.px(5, 20)[2] > 0xc0, "drawn: {:?}", buf.px(5, 20));
}

/// With the worker, an image whose box springs to a new size keeps
/// drawing its last decode, scaled into the box, on every frame of the
/// spring; the sizes it passes through are never decoded, and the size
/// it rests at is.
#[test]
fn a_springing_image_draws_its_last_decode_scaled() {
    use std::time::Duration;
    use strand_text::{FontConfig, TextWorker, test_font_path};
    theme_dir();
    let data = std::fs::read(test_font_path()).unwrap();
    let worker =
        TextWorker::spawn_with_waker(FontConfig::isolated(vec![std::sync::Arc::new(data)]), None)
            .unwrap();
    let mut r = Renderer::new(strand_render::TextBackend::Worker(worker));
    let mut b = Builder::default();
    let root = b.node(
        NodeKind::Panel,
        None,
        vec![
            (Prop::Width, num(100.0)),
            (Prop::Height, num(40.0)),
            (Prop::Bg, color("#000000")),
        ],
    );
    let img = b.node(
        NodeKind::Image,
        Some(root),
        vec![
            (Prop::Source, text(&fixture("halves.jpg"))),
            (Prop::Fit, PropValue::Keyword("fill".into())),
            (Prop::Width, num(40.0)),
            (Prop::Height, num(40.0)),
        ],
    );
    assert!(r.apply(b.diff).is_empty());
    r.attach_surface(SurfaceId(1), root);
    r.configure_surface(SurfaceId(1), Size::new(100, 40), Scale::ONE);
    let mut buf = Buffer::new(100, 40, Scale::ONE);
    let mut t = Duration::from_secs(1);
    let wait = |r: &mut Renderer, bytes: usize| {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while r.image_bytes() < bytes && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            r.update();
        }
    };
    buf.paint_at(&mut r, SurfaceId(1), 0, t);
    wait(&mut r, 40 * 40 * 4);
    t += Duration::from_millis(16);
    buf.paint_at(&mut r, SurfaceId(1), 1, t);
    assert!(buf.px(5, 20)[2] > 0xc0, "drawn: {:?}", buf.px(5, 20));

    let mut d = SceneDiff::new();
    d.set(img, Prop::Width, num(80.0));
    assert!(r.apply(d).is_empty());
    let mut frames = 0;
    use strand_scene::Painter;
    while r.wants_frame(SurfaceId(1)) && frames < 200 {
        t += Duration::from_millis(16);
        buf.paint_at(&mut r, SurfaceId(1), 1, t);
        r.update();
        frames += 1;
        // Red on the left, and blue reaching past the old 40 px once the
        // box has grown: the 40 px decode, stretched.
        let left = buf.px(3, 20);
        assert!(
            left[2] > 0xc0 && left[2] > left[0] + 0x40,
            "frame {frames}: {left:?}"
        );
        let w = r.boxes(SurfaceId(1)).unwrap().rects[&img].w;
        if w > 50.0 {
            let right = buf.px((w - 3.0) as u32, 20);
            assert!(right[0] > 0xc0, "frame {frames} at {w}: {right:?}");
        }
    }
    assert!(frames > 5, "it sprang over {frames} frames");
    // At rest: the 80 px decode arrives, and only it was decoded.
    wait(&mut r, (40 * 40 + 80 * 40) * 4);
    assert_eq!(r.image_bytes(), (40 * 40 + 80 * 40) * 4);
    t += Duration::from_millis(16);
    buf.paint_at(&mut r, SurfaceId(1), 1, t);
    assert!(buf.px(77, 20)[0] > 0xc0, "{:?}", buf.px(77, 20));
    assert!(buf.px(3, 20)[2] > 0xc0);
}

/// (eval-coverage-3) A rotated, rounded image's corners reach past its
/// untransformed box. A frame that repaints only a strip there (the box
/// above it changing colour) draws them as a full repaint does: the
/// image's clip group is bounded where it draws on the surface, so the
/// raster no longer skips it in that strip.
#[test]
fn a_rotated_image_redraws_its_corners_in_a_strip_beside_it() {
    let build = |above: &str| {
        let mut b = Builder::default();
        let root = b.node(
            NodeKind::Panel,
            None,
            vec![
                (Prop::Width, num(120.0)),
                (Prop::Height, num(60.0)),
                (Prop::Bg, color("#000000")),
            ],
        );
        let strip = b.node(
            NodeKind::Box,
            Some(root),
            vec![
                (Prop::Place, PropValue::Keyword("absolute".into())),
                (Prop::X, num(20.0)),
                (Prop::Y, num(12.0)),
                (Prop::Width, num(80.0)),
                (Prop::Height, num(8.0)),
                (Prop::Bg, color(above)),
            ],
        );
        b.node(
            NodeKind::Image,
            Some(root),
            vec![
                (Prop::Place, PropValue::Keyword("absolute".into())),
                (Prop::X, num(30.0)),
                (Prop::Y, num(20.0)),
                (Prop::Width, num(60.0)),
                (Prop::Height, num(24.0)),
                (Prop::Radius, num(4.0)),
                (Prop::Fit, PropValue::Keyword("fill".into())),
                (Prop::Source, text(&gradient_png())),
                (Prop::Rotate, PropValue::Angle(12.0)),
            ],
        );
        (b.diff, strip)
    };
    let (diff, strip) = build("#202020");
    let mut r = renderer_with_theme();
    let mut buf = show(&mut r, diff);
    // The decode lands: drawn once more, in full.
    buf.paint(&mut r, SurfaceId(1), 0);
    let mut d = SceneDiff::new();
    d.set(strip, Prop::Bg, color("#404040"));
    assert!(r.apply(d).is_empty());
    let damage = buf.paint(&mut r, SurfaceId(1), 1);
    let b = damage.bounds().unwrap();
    assert!(b.y + b.h as i32 <= 21, "only the strip repaints: {b:?}");
    let mut fresh = renderer_with_theme();
    let mut full = show(&mut fresh, build("#404040").0);
    full.paint(&mut fresh, SurfaceId(1), 0);
    let differ = (0..60u32)
        .flat_map(|y| (0..120u32).map(move |x| (x, y)))
        .filter(|&(x, y)| buf.px(x, y) != full.px(x, y))
        .count();
    assert_eq!(differ, 0, "the partial repaint differs from a full one");
}

/// A name the theme lacks falls back to its symbolic variant, then to
/// generic names (`window-close-tab` → `window-close` →
/// `window-close-symbolic`), as GTK does.
#[test]
fn icon_lookup_falls_back_to_symbolic_and_generic_names() {
    theme_dir();
    let theme = IconTheme::named("StrandTest");
    let key = |s: &str| ImageKey {
        source: s.into(),
        icon: true,
        w: 16,
        h: 16,
        fit: Fit::Contain,
        scale: 1,
        frame: 0,
    };
    for name in [
        "window-close",
        "window-close-tab",
        "window-close-tab-symbolic",
    ] {
        let d = load(&key(name), &theme).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(d.symbolic, "{name} found the symbolic icon");
    }
    assert!(load(&key("battery-full-charging"), &theme).is_ok());
    assert!(load(&key("nothing-like-this"), &theme).is_err());
}

/// design.md, "Change sources": icons are a cache the icon theme's
/// changes invalidate. An icon missing from the theme draws nothing and
/// that miss is remembered (no lookup per frame); once it is installed
/// and the theme is reported changed (`index.theme`, the watcher's
/// `CacheKind::Icons`), the renderer looks it up afresh and draws it.
#[test]
fn an_icon_theme_change_redraws_icons_looked_up_afresh() {
    let dir = theme_dir();
    let mut r = renderer_with_theme();
    let mut b = Builder::default();
    let root = b.node(
        NodeKind::Panel,
        None,
        vec![
            (Prop::Width, num(40.0)),
            (Prop::Height, num(40.0)),
            (Prop::Bg, color("#000000")),
        ],
    );
    b.node(
        NodeKind::Image,
        Some(root),
        vec![
            (Prop::Source, text("strand-installed-later")),
            (Prop::Size, num(40.0)),
        ],
    );
    assert!(r.apply(b.diff).is_empty());
    r.attach_surface(SurfaceId(1), root);
    r.configure_surface(SurfaceId(1), Size::new(40, 40), Scale::ONE);
    let mut buf = Buffer::new(40, 40, Scale::ONE);
    buf.paint(&mut r, SurfaceId(1), 0);
    let body = |buf: &Buffer| buf.px(8, 20);
    assert_eq!(body(&buf), [0, 0, 0, 0xff], "missing: nothing drawn");

    let file = dir.join("share/icons/StrandTest/scalable/apps/strand-installed-later.svg");
    std::fs::write(&file, APP_SVG).unwrap();
    buf.paint(&mut r, SurfaceId(1), 1);
    assert_eq!(body(&buf), [0, 0, 0, 0xff], "the miss is remembered");

    r.icons_changed();
    use strand_scene::Painter;
    assert!(r.wants_frame(SurfaceId(1)), "the icon's surface repaints");
    buf.paint(&mut r, SurfaceId(1), 2);
    let px = body(&buf);
    assert!(
        px[1] > px[0] && px[1] > px[2] && px[1] > 0x80,
        "drawn: {px:?}"
    );

    // Removed and reported again: gone.
    std::fs::remove_file(&file).unwrap();
    r.icons_changed();
    buf.paint(&mut r, SurfaceId(1), 3);
    assert_eq!(body(&buf), [0, 0, 0, 0xff], "removed");
}

/// (png-aspect) A source reduced before it is resampled keeps its aspect:
/// `decode_png` reduces a PNG drawn at half its size or less by a whole
/// factor `f`, and the JPEG decoder scales its IDCT by 1/2, 1/4 or 1/8;
/// either rounds a side that the factor does not divide up to a whole
/// pixel holding a part block. Read as whole, a 60 × 40 PNG reduced by 3
/// for a 16 × 12 box was 20 × 14 and drawn 16 × 11.2 instead of
/// 16 × 10.7 (decisions.md eval-coverage-3). Through `load`, the path
/// every image takes: at every box size from 4 to 40 px a side and the
/// sizes a JPEG reduces at, a source contained in its box is drawn at
/// its placement's size within half a pixel a side (its short side the
/// alpha across the long side's middle, its long side the alpha's area
/// over that), and the source size the
/// decode reports has the source's aspect, so a decode standing in for
/// another box is placed by it.
#[test]
fn a_reduced_image_keeps_its_aspect() {
    let theme = IconTheme::named("StrandTest");
    let mut sources: Vec<(String, f64, f64)> = Vec::new();
    for (w, h) in [(60u32, 40u32), (61, 37), (97, 13), (13, 97), (250, 9)] {
        let path = theme_dir().join(format!("aspect-{w}x{h}.png"));
        write_png(&path, w, h, |_, _| [0x40, 0x80, 0xc0, 0xff]);
        sources.push((path.to_string_lossy().into_owned(), w as f64, h as f64));
    }
    for (name, w, h) in [
        ("aspect-100x60.jpg", 100.0, 60.0),
        ("aspect-61x37.jpg", 61.0, 37.0),
    ] {
        sources.push((fixture(name), w, h));
    }
    let mut worst = (0.0f64, String::new());
    for (src, sw, sh) in &sources {
        for bw in 4..=40u32 {
            for bh in 4..=40u32 {
                let key = ImageKey {
                    source: src.clone(),
                    icon: false,
                    w: bw,
                    h: bh,
                    fit: Fit::Contain,
                    scale: 1,
                    frame: 0,
                };
                let d = load(&key, &theme).unwrap();
                let (rw, rh) = d.source;
                assert!(
                    (rw / rh - sw / sh).abs() < 1e-9 * (sw / sh),
                    "{src} at {bw}x{bh}: reported {rw}x{rh}"
                );
                let k = (bw as f64 / sw).min(bh as f64 / sh);
                let (ew, eh) = (sw * k, sh * k);
                let (pw, ph) = (d.pixmap.width() as usize, d.pixmap.height() as usize);
                assert_eq!((pw, ph), (bw as usize, bh as usize));
                let px = d.pixmap.data();
                let a = |x: usize, y: usize| px[y * pw + x].a as f64 / 255.0;
                // The short side down (or across) the long side's middle
                // line, which the content covers whole; the long side
                // from the area.
                let area: f64 = (0..ph)
                    .flat_map(|y| (0..pw).map(move |x| (x, y)))
                    .map(|(x, y)| a(x, y))
                    .sum();
                let (across, down) = if ew >= eh {
                    let down: f64 = (0..ph).map(|y| a(pw / 2, y)).sum();
                    (area / down, down)
                } else {
                    let across: f64 = (0..pw).map(|x| a(x, ph / 2)).sum();
                    (across, area / across)
                };
                for (got, want, side) in [(across, ew, "width"), (down, eh, "height")] {
                    let off = (got - want).abs();
                    if off > worst.0 {
                        worst = (
                            off,
                            format!("{src} at {bw}x{bh}: {side} {got:.3} for {want:.3}"),
                        );
                    }
                }
            }
        }
    }
    assert!(worst.0 <= 0.5, "drawn off its aspect: {}", worst.1);
}

/// (stand-in-fit) While its box springs, a `fit: cover` image stands in
/// with a decode that holds what its box shows, placed by its own fit:
/// here its own last decode, not a newer thumbnail of the same file
/// whose wide crop holds only the middle rows (drawn, the raster padded
/// its edge rows out over the box's top and bottom).
#[test]
fn a_springing_cover_image_stands_in_with_a_decode_that_covers_it() {
    use std::time::Duration;
    let path = theme_dir().join("bands.png");
    if !path.exists() {
        // Red on top, green in the middle, blue below.
        write_png(&path, 60, 60, |_, y| match y {
            0..15 => [255, 0, 0, 255],
            15..45 => [0, 255, 0, 255],
            _ => [0, 0, 255, 255],
        });
    }
    let source = path.to_string_lossy().into_owned();
    let mut r = renderer_with_theme();
    let mut b = Builder::default();
    let root = b.node(
        NodeKind::Panel,
        None,
        vec![
            (Prop::Width, num(200.0)),
            (Prop::Height, num(80.0)),
            (Prop::Bg, color("#000000")),
        ],
    );
    let row = b.node(NodeKind::Row, Some(root), vec![(Prop::Gap, num(10.0))]);
    let cover = || PropValue::Keyword("cover".into());
    let art = b.node(
        NodeKind::Image,
        Some(row),
        vec![
            (Prop::Source, text(&source)),
            (Prop::Fit, cover()),
            (Prop::Width, num(40.0)),
            (Prop::Height, num(40.0)),
        ],
    );
    // Decoded after the art: the newest decode of the file.
    b.node(
        NodeKind::Image,
        Some(row),
        vec![
            (Prop::Source, text(&source)),
            (Prop::Fit, cover()),
            (Prop::Width, num(80.0)),
            (Prop::Height, num(16.0)),
        ],
    );
    assert!(r.apply(b.diff).is_empty());
    r.attach_surface(SurfaceId(1), root);
    r.configure_surface(SurfaceId(1), Size::new(200, 80), Scale::ONE);
    let mut buf = Buffer::new(200, 80, Scale::ONE);
    let mut t = Duration::from_secs(1);
    buf.paint_at(&mut r, SurfaceId(1), 0, t);
    let red = |p: [u8; 4]| p[2] > 0xc0 && p[1] < 0x40 && p[0] < 0x40;
    let blue = |p: [u8; 4]| p[0] > 0xc0 && p[1] < 0x40 && p[2] < 0x40;
    let a = r.boxes(SurfaceId(1)).unwrap().rects[&art];
    let (cx, top, bottom) = ((a.x + 20.0) as u32, a.y as u32 + 1, (a.y + 38.0) as u32);
    assert!(
        red(buf.px(cx, top)) && blue(buf.px(cx, bottom)),
        "at rest, box {a:?}: {:?} {:?}",
        buf.px(cx, top),
        buf.px(cx, bottom)
    );

    let mut d = SceneDiff::new();
    d.set(art, Prop::Width, num(70.0));
    d.set(art, Prop::Height, num(70.0));
    assert!(r.apply(d).is_empty());
    let (mut frames, mut stood_in) = (0, 0);
    while r.wants_frame(SurfaceId(1)) && frames < 200 {
        t += Duration::from_millis(5);
        buf.paint_at(&mut r, SurfaceId(1), 0, t);
        frames += 1;
        let a = r.boxes(SurfaceId(1)).unwrap().rects[&art];
        let (cx, bottom) = ((a.x + a.w / 2.0) as u32, (a.y + a.h) as u32);
        // The box's top and bottom rows are the file's own: red, blue.
        let (top, low) = (buf.px(cx, a.y as u32 + 1), buf.px(cx, bottom - 2));
        assert!(
            red(top) && blue(low),
            "frame {frames}, box {a:?}: top {top:?}, bottom {low:?}"
        );
        if a.w > 41.0 && a.w < 69.0 {
            stood_in += 1;
        }
    }
    assert!(stood_in > 3, "it sprang over {stood_in} frames");
}

/// A wallpaper on a 5K output: a `fit: cover` picture of the box's own
/// shape fills it from edge to edge, also where the box is longer than
/// the 4096 pixels a side is decoded at (a decode cut off there has no
/// more columns, and the raster padded its last one over the rest).
#[test]
fn a_cover_image_fills_a_box_longer_than_its_decode() {
    /// Stripes over the picture's width, each its own shade of red.
    const STRIPES: u32 = 16;
    let shade = |i: u32| (i * 15 + 10) as u8;
    let mut wrong = Vec::new();
    // Each box, and a picture of its shape.
    for ((bw, bh), (w, h)) in [
        ((3840, 2160), (160, 90)),
        ((5120, 1440), (320, 90)),
        ((5120, 2880), (160, 90)),
    ] {
        let path = theme_dir().join(format!("stripes-{bw}x{bh}.png"));
        write_png(&path, w, h, |x, _| [shade(x * STRIPES / w), 0, 0, 255]);
        let mut r = renderer_with_theme();
        let mut b = Builder::default();
        let root = b.node(
            NodeKind::Panel,
            None,
            vec![
                (Prop::Width, num(bw as f32)),
                (Prop::Height, num(bh as f32)),
            ],
        );
        b.node(
            NodeKind::Image,
            Some(root),
            vec![
                (Prop::Source, text(&path.to_string_lossy())),
                (Prop::Fit, PropValue::Keyword("cover".into())),
                (Prop::Width, num(bw as f32)),
                (Prop::Height, num(bh as f32)),
            ],
        );
        assert!(r.apply(b.diff).is_empty());
        r.attach_surface(SurfaceId(1), root);
        r.configure_surface(SurfaceId(1), Size::new(bw, bh), Scale::ONE);
        let mut buf = Buffer::new(bw, bh, Scale::ONE);
        buf.paint(&mut r, SurfaceId(1), 0);
        // The stripe drawn at the middle of where each one goes.
        let drawn: Vec<u32> = (0..STRIPES)
            .map(|i| {
                let red = buf.px((2 * i + 1) * bw / (2 * STRIPES), bh / 2)[2];
                (0..STRIPES)
                    .min_by_key(|s| shade(*s).abs_diff(red))
                    .unwrap()
            })
            .collect();
        // How far in from each side the row is its edge pixel's colour.
        let row = |x: u32| buf.px(x, bh / 2)[2];
        let same = |a: u8, b: u8| a.abs_diff(b) <= 2;
        let left = (0..bw).take_while(|x| same(row(*x), row(0))).count();
        let right = (0..bw)
            .rev()
            .take_while(|x| same(row(*x), row(bw - 1)))
            .count();
        eprintln!("{bw}x{bh}: stripes {drawn:?}, edge colours {left} and {right} px wide");
        if drawn != (0..STRIPES).collect::<Vec<_>>() {
            wrong.push(format!(
                "{bw}x{bh}: the stripes drawn are {drawn:?}; one is {} px wide, and the edge \
                 colours are {left} and {right} px",
                bw / STRIPES
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A key for the file `name` holding `data`, in a 300 px box.
fn stranger(name: &str, data: &[u8]) -> ImageKey {
    let dir = std::env::temp_dir().join(format!("strand-stranger-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, data).unwrap();
    ImageKey {
        source: path.to_str().unwrap().into(),
        icon: false,
        w: 300,
        h: 300,
        fit: Fit::Cover,
        scale: 1,
        frame: 0,
    }
}

/// [`load`] on a thread like the image worker's, within `limit`.
fn load_within(key: ImageKey, limit: std::time::Duration) -> Option<Result<(), String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = load(&key, &IconTheme::system());
        let _ = tx.send(r.map(drop).map_err(|e| e.to_string()));
    });
    rx.recv_timeout(limit).ok()
}

/// (review) 128 bytes that say they are a progressive JPEG of 32768 by
/// 32768. The decoder keeps every coefficient of one, 6 GiB here, and only
/// the size it is scaled to was held to a bound.
#[test]
fn a_huge_progressive_jpeg_is_refused_before_it_is_decoded() {
    let mut j = vec![0xff, 0xd8, 0xff, 0xdb, 0, 0x43, 0];
    j.extend([1; 64]);
    j.extend([0xff, 0xc2, 0, 0x11, 8, 0x80, 0, 0x80, 0, 3]);
    j.extend([1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0]);
    j.extend([0xff, 0xc4, 0, 0x14, 0, 1]);
    j.extend([0; 16]);
    j.extend([0xff, 0xda, 0, 0x0c, 3, 1, 0, 2, 0, 3, 0, 0, 0, 0]);
    j.extend([0xff, 0xd9]);
    assert_eq!(j.len(), 128);
    let r = load(&stranger("bomb.jpg", &j), &IconTheme::system());
    assert!(
        matches!(r, Err(strand_render::image::ImageError::TooLarge)),
        "{:?}",
        r.map(drop)
    );
}

/// (review) An SVG nested deeper than a thread's stack holds: parsing it
/// ended the whole process.
#[test]
fn a_deeply_nested_svg_is_refused() {
    let deep = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\">{}{}</svg>",
        "<g>".repeat(200_000),
        "</g>".repeat(200_000)
    );
    let r = load_within(
        stranger("deep.svg", deep.as_bytes()),
        std::time::Duration::from_secs(20),
    );
    assert!(matches!(r, Some(Err(_))), "{r:?}");
}

/// (review) An SVG filter asked for four billion octaves of noise: the one
/// thread that decodes pictures never came back.
#[test]
fn an_endless_svg_filter_is_refused() {
    let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"100\"><filter id=\"f\"><feTurbulence baseFrequency=\"0.1\" numOctaves=\"4294967295\"/></filter><rect width=\"100\" height=\"100\" filter=\"url(#f)\"/></svg>";
    let r = load_within(
        stranger("noise.svg", svg.as_bytes()),
        std::time::Duration::from_secs(20),
    );
    assert!(r.is_some(), "still drawing after 20 s");
}
