//! (gallery) What a shell of `examples/` slides out of an edge stays
//! against it. Rail's drawer went a pixel past its place on its spring
//! before it settled, and the window behind showed in the gap between it
//! and the rail for four frames.
//!
//! Each panel that slides out of an edge is opened alone. On its surface's
//! line of pixels along that edge, one that has been covered stays opaque
//! on every frame after. Then it is closed, and slides back.

use std::path::Path;

use strand_eval::harness::{RunOptions, run};
use strand_eval::report::png;
use strand_eval::scenario::{Place, Scenario};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}
use Edge::{Bottom, Left, Right, Top};

const NOTE: &str = r#"set notifications.popups [{"id": 1, "app": {"name": "Mail", "icon": ""}, "summary": "Field Notes", "body": "Eleven days in the sand sea", "urgency": "critical", "actions": []}]"#;

/// What a panel was drawn as: each frame's tick, the alpha along its
/// surface's edge, and how many of its pixels are opaque.
struct Drawn {
    opening: Vec<(u32, Vec<u8>)>,
    closing: Vec<usize>,
    gone: bool,
}

/// Opens a panel of `examples/<shell>` by `step`, after `first`, waits, and
/// closes it by `close`.
fn slide(what: &str, shell: &str, steps: [&str; 3], panel: &str, edge: Edge) -> Drawn {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let dir = root.join("examples").join(shell).canonicalize().unwrap();
    let [first, step, close] = steps;
    let text = format!(
        "id = \"gallery-slide\"\nabout = \"{what}\"\nconfig_dir = \"{}\"\n\
         screen = {{ width = 1000, height = 800, scale = 1.0 }}\n\n\
         === steps\n{first}\nrest\n{step}\nwait 1000\n{close}\nrest\n",
        dir.display()
    );
    // `config_dir` is for a local scenario; this one is written nowhere.
    let sc = Scenario::parse_in(&text, Path::new("gallery-slide.scn"), Place::Local)
        .unwrap_or_else(|e| panic!("{what}: {e}"));
    let opts = RunOptions {
        images: true,
        ..RunOptions::default()
    };
    let out = run(&sc, &opts).unwrap_or_else(|e| panic!("{what}: {e}"));
    let surfaces = &out.trace.surfaces;
    let shown = surfaces.iter().find(|s| s.label.contains(panel));
    let shown = shown.unwrap_or_else(|| panic!("{what}: not among {surfaces:?}"));
    // It has come to rest a second after it opened, and nothing closes it
    // sooner.
    let open_until = shown.attached + 60;
    let mut drawn = Drawn {
        opening: Vec::new(),
        closing: Vec::new(),
        gone: shown.detached.is_some(),
    };
    for f in &out.trace.frames {
        let Some(image) = f.png.get(&shown.id).and_then(|p| out.images.get(p)) else {
            continue;
        };
        let (w, h, px) = png::decode(&image.png).unwrap();
        let (w, h) = (w as usize, h as usize);
        let alpha = |x: usize, y: usize| px[(y * w + x) * 4 + 3];
        if f.k > open_until {
            drawn
                .closing
                .push(px.chunks_exact(4).filter(|p| p[3] == 255).count());
            continue;
        }
        let line = match edge {
            Left => (0..h).map(|y| alpha(0, y)).collect(),
            Right => (0..h).map(|y| alpha(w - 1, y)).collect(),
            Top => (0..w).map(|x| alpha(x, 0)).collect(),
            Bottom => (0..w).map(|x| alpha(x, h - 1)).collect(),
        };
        drawn.opening.push((f.k, line));
    }
    drawn
}

/// Where a pixel along the edge that has been covered was seen through.
fn seen_through(what: &str, lines: &[(u32, Vec<u8>)]) -> Vec<String> {
    let rest = &lines
        .last()
        .unwrap_or_else(|| panic!("{what}: not drawn"))
        .1;
    let solid = rest.iter().filter(|a| **a == 255).count();
    assert!(solid > 40, "{what}: {solid} opaque pixels there at rest");
    let mut covered: Vec<bool> = Vec::new();
    let mut seen = Vec::new();
    for (k, line) in lines {
        // A surface sized by its content changed size: its pixels are others.
        if covered.len() != line.len() {
            covered = vec![false; line.len()];
        }
        let n = covered
            .iter()
            .zip(line)
            .filter(|(c, a)| **c && **a < 255)
            .count();
        if n > 0 {
            seen.push(format!("{what}: tick {k}, {n} px seen through"));
        }
        for (c, a) in covered.iter_mut().zip(line) {
            *c |= *a == 255;
        }
    }
    seen
}

/// (panel-exit) And each slides back the way it came as it closes, less of
/// it on every frame: they vanished whole, `exit` or no `exit`, a
/// notification's last card with them.
#[test]
fn what_slides_out_of_an_edge_stays_against_it_and_slides_back() {
    let (right, top) = ("set rail.prefs.side right", "set shell.prefs.side top");
    let drawer = ["set drawer.open true", "set drawer.open false"];
    let finder = ["set rail.palette true", "set rail.palette false"];
    let note = [NOTE, "set notifications.popups []"];
    let menu = ["set shell.menu true", "set shell.menu false"];
    // The level goes by itself.
    let level = ["set audio.sink.volume 0.6", "wait 600"];
    let mut wrong = Vec::new();
    for (shell, first, [step, close], panel, edge) in [
        ("rail", "", drawer, "Drawer", Left),
        ("rail", "", finder, "Finder", Left),
        ("rail", "", note, "Cards", Left),
        ("rail", right, drawer, "Drawer", Right),
        ("rail", right, finder, "Finder", Right),
        ("rail", right, note, "Cards", Right),
        ("pocket", "", menu, "Menu", Left),
        ("pocket", "", note, "Toasts", Right),
        ("pocket", "", level, "Keys", Bottom),
        ("pocket", top, level, "Keys", Top),
    ] {
        let what = format!("{shell}'s {panel} at the {edge:?}");
        let drawn = slide(&what, shell, [first, step, close], panel, edge);
        let (opens, closes) = (drawn.opening.len(), &drawn.closing);
        assert!(opens > 5, "{what} did not slide: {opens} frames");
        wrong.extend(seen_through(&what, &drawn.opening));
        eprintln!("{what}: {opens} frames opening, {} closing", closes.len());
        if closes.len() <= 5 || !drawn.gone {
            wrong.push(format!(
                "{what}: closed in {} frames, gone: {}",
                closes.len(),
                drawn.gone
            ));
        }
        if closes.windows(2).any(|w| w[1] > w[0]) {
            wrong.push(format!("{what}: came back as it closed: {closes:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
