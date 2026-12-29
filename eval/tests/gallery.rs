//! (gallery) What a shell of `examples/` slides out of an edge stays
//! against it. Rail's drawer went a pixel past its place on its spring
//! before it settled, and the window behind showed in the gap between it
//! and the rail for four frames.
//!
//! Each panel that slides out of an edge is opened alone. On its surface's
//! line of pixels along that edge, one that has been covered stays opaque
//! on every frame after.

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

/// Opens a panel of `examples/<shell>` by `step`, after `first`, and says
/// how many frames it was drawn on and what was seen through at `edge`.
fn slide(shell: &str, first: &str, step: &str, panel: &str, edge: Edge) -> (usize, Vec<String>) {
    let what = format!("{shell}'s {panel} at the {edge:?}");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let dir = root.join("examples").join(shell).canonicalize().unwrap();
    let text = format!(
        "id = \"gallery-slide\"\nabout = \"{what}\"\nconfig_dir = \"{}\"\n\
         screen = {{ width = 1000, height = 800, scale = 1.0 }}\n\n\
         === steps\n{first}\nrest\n{step}\nrest\n",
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
    let id = surfaces.iter().find(|s| s.label.contains(panel));
    let id = id
        .unwrap_or_else(|| panic!("{what}: not among {surfaces:?}"))
        .id;
    let lines: Vec<(u32, Vec<u8>)> = out
        .trace
        .frames
        .iter()
        .filter_map(|f| Some((f.k, out.images.get(f.png.get(&id)?)?)))
        .map(|(k, image)| {
            let (w, h, px) = png::decode(&image.png).unwrap();
            let (w, h) = (w as usize, h as usize);
            let alpha = |x: usize, y: usize| px[(y * w + x) * 4 + 3];
            let line = match edge {
                Left => (0..h).map(|y| alpha(0, y)).collect(),
                Right => (0..h).map(|y| alpha(w - 1, y)).collect(),
                Top => (0..w).map(|x| alpha(x, 0)).collect(),
                Bottom => (0..w).map(|x| alpha(x, h - 1)).collect(),
            };
            (k, line)
        })
        .collect();
    let rest = &lines
        .last()
        .unwrap_or_else(|| panic!("{what}: not drawn"))
        .1;
    let solid = rest.iter().filter(|a| **a == 255).count();
    assert!(solid > 40, "{what}: {solid} opaque pixels there at rest");
    let mut covered: Vec<bool> = Vec::new();
    let mut seen = Vec::new();
    for (k, line) in &lines {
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
    (lines.len(), seen)
}

#[test]
fn what_slides_out_of_an_edge_stays_against_it() {
    let mut seen = Vec::new();
    for (shell, first, step, panel, edge) in [
        ("rail", "", "set drawer.open true", "Drawer", Left),
        ("rail", "", "set rail.palette true", "Finder", Left),
        ("rail", "", NOTE, "Cards", Left),
        (
            "rail",
            "set rail.prefs.side right",
            "set drawer.open true",
            "Drawer",
            Right,
        ),
        (
            "rail",
            "set rail.prefs.side right",
            "set rail.palette true",
            "Finder",
            Right,
        ),
        ("rail", "set rail.prefs.side right", NOTE, "Cards", Right),
        ("pocket", "", "set shell.menu true", "Menu", Left),
        ("pocket", "", NOTE, "Toasts", Right),
        ("pocket", "", "set audio.sink.volume 0.6", "Keys", Bottom),
        (
            "pocket",
            "set shell.prefs.side top",
            "set audio.sink.volume 0.6",
            "Keys",
            Top,
        ),
    ] {
        let (frames, through) = slide(shell, first, step, panel, edge);
        assert!(
            frames > 5,
            "{shell}'s {panel} did not slide: {frames} frames"
        );
        eprintln!(
            "{shell} {panel} {edge:?}: {frames} frames, seen through on {}",
            through.len()
        );
        seen.extend(through);
    }
    assert!(seen.is_empty(), "{}", seen.join("\n"));
}
