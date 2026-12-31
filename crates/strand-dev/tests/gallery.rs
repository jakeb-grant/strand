//! The gallery's shells (`examples/`, decisions.md gallery) check: each
//! folder is one config a reader copies whole, so it has no error and no
//! warning, and every file in it is formatted.
//!
//! The checks are the language server's, offline, as the guide's are
//! (guide.rs says which two of `strand check`'s that leaves out). The
//! wheel's handlers run too, on the mock services: a step they get wrong
//! is no error to a check.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use strand_compiler::diagnostic::{Style, render};
use strand_compiler::instantiate::inspect::{node_ref, parse_node_ref};
use strand_compiler::instantiate::{Instance, Storage};
use strand_compiler::source::find_files;
use strand_compiler::vm::Value;
use strand_compiler::vm::schema_host::SchemaHost;
use strand_compiler::{SourceMap, lower};
use strand_core::Runtime;
use strand_dev::workspace::{Analysis, ConfigKey, Input};
use strand_scene::NodeId;

fn examples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

/// What is wrong with the config in `dir`, a line or a rendered
/// diagnostic each; empty when nothing is.
fn faults(dir: &Path) -> Vec<String> {
    let found = find_files(dir).unwrap();
    let mut faults: Vec<String> = found
        .errors
        .iter()
        .map(|(p, e)| format!("{}: {e}", p.display()))
        .collect();
    if found.files.is_empty() {
        faults.push(format!("{} holds no .strand file", dir.display()));
    }
    let mut inputs = Vec::new();
    for p in &found.files {
        let text = std::fs::read_to_string(p).unwrap();
        match strand_compiler::fmt::format(&text) {
            Ok(formatted) if formatted == text => {}
            Ok(_) => faults.push(format!("`strand fmt` would change {}", p.display())),
            Err(e) => faults.push(format!("{} does not format: {e:?}", p.display())),
        }
        inputs.push(Input::new(
            format!("file://{}", p.display()),
            p.display().to_string(),
            text.into(),
        ));
    }
    let an = Analysis::offline(
        ConfigKey::Dir(dir.to_path_buf()),
        inputs,
        strand_dev::server::schema(),
    );
    if !an.compiled.diagnostics.is_empty() {
        faults.push(render(&an.compiled.diagnostics, &an.map, Style::Plain));
    }
    faults
}

#[test]
fn every_shell_of_the_gallery_checks() {
    let mut shells: Vec<PathBuf> = std::fs::read_dir(examples())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    shells.sort();
    assert!(!shells.is_empty(), "examples/ holds no shell");
    let faults: Vec<String> = shells.iter().flat_map(|d| faults(d)).collect();
    assert!(faults.is_empty(), "{}", faults.join("\n"));
}

/// A pointer click on a list's row runs its `on click` and its
/// `on activate`: a row with the same body in both does it twice, as the
/// desktop's tray menu did (an app's check mark went on and off again).
#[test]
fn no_row_does_the_same_on_click_and_on_activate() {
    let mut twice = Vec::new();
    let mut dirs = vec![examples()];
    while let Some(dir) = dirs.pop() {
        for path in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "strand") {
                let text = std::fs::read_to_string(&path).unwrap();
                let lines: Vec<&str> = text.lines().map(str::trim).collect();
                for (i, pair) in lines.windows(2).enumerate() {
                    let click = pair.iter().find_map(|l| l.strip_prefix("on click "));
                    let activate = pair.iter().find_map(|l| l.strip_prefix("on activate "));
                    if click.is_some() && click == activate {
                        twice.push(format!("{}:{}", path.display(), i + 1));
                    }
                }
            }
        }
    }
    assert!(twice.is_empty(), "{twice:?}");
}

#[test]
fn a_shell_with_a_fault_is_told() {
    let dir = std::env::temp_dir().join(format!("strand-gallery-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("parts")).unwrap();
    std::fs::write(dir.join("shell.strand"), "bar Top { edge: top; Clock }\n").unwrap();
    // Only in a subfolder, so it is read too.
    std::fs::write(
        dir.join("parts/clock.strand"),
        "component Clock {\n  text clocc.time\n}\n",
    )
    .unwrap();
    let told = faults(&dir).join("\n");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(told.contains("clocc"), "{told}");
}

/// The shell in `examples/<name>`, on one monitor showing the second of
/// three workspaces, with the volume at half and a song on.
fn boot(name: &str) -> (Runtime, Rc<SchemaHost>, Instance) {
    let dir = examples().join(name);
    let mut map = SourceMap::new();
    for p in find_files(&dir).unwrap().files {
        let text = std::fs::read_to_string(&p).unwrap();
        map.add(p.strip_prefix(&dir).unwrap().display().to_string(), text);
    }
    let schema = strand_dev::server::schema();
    let compiled = strand_compiler::compile_with(&map, &schema);
    assert_eq!(compiled.errors(), 0, "{name}: {:#?}", compiled.diagnostics);
    let program = Arc::new(lower::lower(&compiled.program, &schema));
    let rt = Runtime::new();
    let host = Rc::new(SchemaHost::mock(&rt, &program.types));
    let screen = host.record(
        "Screen",
        &[
            ("name", Value::text("DP-1")),
            ("width", Value::float(1280.0)),
            ("height", Value::float(800.0)),
        ],
    );
    let workspace = |id: i64| {
        host.record(
            "Workspace",
            &[
                ("id", Value::int(id)),
                ("name", Value::text(id.to_string())),
                ("active", Value::Bool(id == 2)),
                ("focused", Value::Bool(id == 2)),
                ("screen", Value::text("DP-1")),
            ],
        )
    };
    for (path, value) in [
        ("screens.all", Value::list(vec![screen.clone()])),
        ("screens.focused", screen),
        (
            "workspaces.all",
            Value::list(vec![workspace(1), workspace(2), workspace(3)]),
        ),
        ("audio.sink.volume", Value::float(0.5)),
        ("media.title", Value::text("Song")),
    ] {
        host.set(&rt, path, value)
            .unwrap_or_else(|e| panic!("{name}: {path}: {e}"));
    }
    let inst = Instance::new(&rt, program, host.clone(), Storage::none());
    inst.flush();
    host.take_actions();
    (rt, host, inst)
}

/// What the shell did when each node with a wheel handler was scrolled by
/// `turns` in turn: how far the volume went, and the actions called.
fn scrolled(name: &str, turns: &[f64]) -> (Vec<f64>, Vec<String>) {
    let (rt, host, inst) = boot(name);
    let volume = || {
        let v = host.get(&rt, "audio.sink.volume").unwrap();
        v.as_f64().unwrap()
    };
    let mut moved = Vec::new();
    let mut actions = Vec::new();
    for node in inst.nodes_handling("scroll") {
        host.set(&rt, "audio.sink.volume", Value::float(0.5))
            .unwrap();
        inst.flush();
        for dy in turns {
            inst.event(node, "scroll", vec![Value::float(*dy), Value::float(0.0)]);
            let u = inst.flush();
            assert!(u.errors.is_empty(), "{name}: {:?}", u.errors);
        }
        if (volume() - 0.5).abs() > 1e-6 {
            moved.push(volume() - 0.5);
        }
        actions.extend(host.take_actions().into_iter().map(|a| a.name));
    }
    (moved, actions)
}

/// The wheel's `dy` counts notches (1 a click), and a touchpad sends
/// fractions of one. So one notch is one step in every shell, and the
/// same distance in small parts is the same step, once: a handler that
/// took 15 for a notch (the Desktop shell) hardly moved, and one that
/// took a step for every event (Rail, the island's workspaces) ran away
/// under a touchpad.
#[test]
fn a_notch_of_the_wheel_is_one_step_and_a_fraction_is_not() {
    for (name, step, steps) in [
        ("desktop", 0.05, vec!["focus"]),
        ("rail", 0.05, vec!["next", "focus"]),
        ("island", 0.05, vec!["focus"]),
        ("pocket", 0.05, vec![]),
    ] {
        let (notch, actions) = scrolled(name, &[1.0]);
        assert!(!notch.is_empty(), "{name}: the wheel sets no volume");
        for by in &notch {
            assert!((by + step).abs() < 1e-6, "{name}: a notch moved it {by}");
        }
        let count = |all: &[String], what: &str| all.iter().filter(|a| a.as_str() == what).count();
        for what in &steps {
            assert!(count(&actions, what) > 0, "{name}: {what}: {actions:?}");
        }
        // Eight parts of a notch (0.125 is exact in binary).
        let (parts, same) = scrolled(name, &[0.125; 8]);
        assert_eq!(parts.len(), notch.len(), "{name}");
        for (a, b) in parts.iter().zip(&notch) {
            assert!((a - b).abs() < 1e-6, "{name}: {a} in parts, {b} at once");
        }
        for what in &steps {
            assert_eq!(count(&same, what), count(&actions, what), "{name}: {what}");
        }
        // Half a notch is no step.
        let (_, none) = scrolled(name, &[0.125; 4]);
        for what in &steps {
            assert_eq!(count(&none, what), 0, "{name}: {what}: {none:?}");
        }
    }
}

/// niri says no window has the focus while a panel has the keyboard. The
/// rail's map, its drawer and its palette go on with the window that had
/// it, until another one does.
#[test]
fn rail_keeps_the_window_in_use_while_a_panel_has_the_keyboard() {
    let (rt, host, inst) = boot("rail");
    let window = |id: &str| {
        host.record(
            "Window",
            &[("id", Value::text(id)), ("title", Value::text(id))],
        )
    };
    for (focused, current) in [
        (window("a"), "a"),
        (Value::Null, "a"),
        (window("b"), "b"),
        (Value::Null, "b"),
    ] {
        host.set(&rt, "windows.focused", focused).unwrap();
        let u = inst.flush();
        assert!(u.errors.is_empty(), "{:?}", u.errors);
        assert_eq!(inst.get("line.current").unwrap(), Value::text(current));
    }
}

/// The rail's map lists a workspace's windows from left to right as they
/// are on the screen, then down, however the compositor lists them. niri's
/// are in its strip's order already, and those out of sight have no place.
#[test]
fn rails_map_is_in_the_order_of_the_screen() {
    let (rt, host, inst) = boot("rail");
    let window = |id: &str, (x, y): (f64, f64)| {
        let rect = host.record(
            "Rect",
            &[
                ("x", Value::float(x)),
                ("y", Value::float(y)),
                ("width", Value::float(900.0)),
                ("height", Value::float(500.0)),
            ],
        );
        host.record(
            "Window",
            &[
                ("id", Value::text(id)),
                ("app_id", Value::text(id)),
                ("rect", rect),
            ],
        )
    };
    let windows = vec![
        window("q", (993.0, 542.0)),
        window("w", (76.0, 14.0)),
        window("z", (993.0, 14.0)),
    ];
    let all = host.record(
        "Workspace",
        &[
            ("id", Value::int(2)),
            ("name", Value::text("2")),
            ("active", Value::Bool(true)),
            ("focused", Value::Bool(true)),
            ("occupied", Value::Bool(true)),
            ("screen", Value::text("DP-1")),
            ("windows", Value::list(windows)),
        ],
    );
    host.set(&rt, "workspaces.all", Value::list(vec![all]))
        .unwrap();
    for (wm, order) in [("Hyprland", ["W", "Z", "Q"]), ("niri", ["Q", "W", "Z"])] {
        host.set(&rt, "wm.name", Value::text(wm)).unwrap();
        let u = inst.flush();
        assert!(u.errors.is_empty(), "{:?}", u.errors);
        let map = inst.dump(None).unwrap().to_string();
        let at = order.map(|w| {
            map.find(&format!("\"{w}\""))
                .unwrap_or_else(|| panic!("{wm}: no {w} in {map}"))
        });
        assert!(at.is_sorted(), "{wm}: {order:?} at {at:?}");
    }
}

/// Pocket's poster is numbered, and arranged, by the workspace's own name,
/// as its bar is. sway and Hyprland list only the workspaces in use, so by
/// its place in the list workspace 2 was "Workspace 1" once 1 was empty.
#[test]
fn pockets_poster_goes_by_the_workspaces_name() {
    let (rt, host, inst) = boot("pocket");
    let poster = || inst.dump(None).unwrap().to_string();
    let all = poster();
    assert!(all.contains("\"Workspace 2\""), "{all}");
    let workspace = |name: &str| {
        host.record(
            "Workspace",
            &[
                ("id", Value::int(2)),
                ("name", Value::text(name)),
                ("active", Value::Bool(true)),
                ("focused", Value::Bool(true)),
                ("screen", Value::text("DP-1")),
            ],
        )
    };
    for (name, says) in [("2", "\"Workspace 2\""), ("web", "\"Workspace web\"")] {
        host.set(&rt, "workspaces.all", Value::list(vec![workspace(name)]))
            .unwrap();
        let u = inst.flush();
        assert!(u.errors.is_empty(), "{:?}", u.errors);
        let now = poster();
        assert!(now.contains(says), "{name}: {now}");
        assert!(!now.contains("\"Workspace 1\""), "{name}: {now}");
    }
}

/// Every monitor's bar has the tray's icons, and an item's menu is one:
/// it opens on the monitor its icon was pressed on, not on all of them.
/// A click on the icon closes it again, and one on another monitor's
/// takes it there.
#[test]
fn a_tray_menu_opens_on_the_monitor_it_was_asked_for_on() {
    for name in ["desktop", "pocket"] {
        let (rt, host, inst) = boot(name);
        let set = |path: &str, v: Value| {
            host.set(&rt, path, v).unwrap();
            let u = inst.flush();
            assert!(u.errors.is_empty(), "{name}: {:?}", u.errors);
        };
        let screen = |n: &str| {
            let size = Value::float(1280.0);
            let of = [
                ("id", Value::text(n)),
                ("name", Value::text(n)),
                ("width", size.clone()),
                ("height", size),
                ("scale", Value::float(1.0)),
            ];
            host.record("Screen", &of)
        };
        set(
            "screens.all",
            Value::list(vec![screen("DP-1"), screen("DP-2")]),
        );
        let opened = |on: bool| {
            let entry = [("id", Value::int(1)), ("label", Value::text("Quit"))];
            let menu = host.record(
                "TrayMenu",
                &[
                    (
                        "items",
                        Value::list(vec![host.record("TrayMenuItem", &entry)]),
                    ),
                    ("opened", Value::Bool(on)),
                ],
            );
            let item = host.record("TrayItem", &[("id", Value::text("app")), ("menu", menu)]);
            set("tray.items", Value::list(vec![item]));
        };
        let shown = || {
            let dump = inst.dump(None).unwrap();
            let nodes = dump["nodes"].as_array().unwrap();
            let open = |n: &&serde_json::Value| {
                n["kind"] == "popup" && n["props"]["open"].to_string().contains("true")
            };
            nodes.iter().filter(open).count()
        };
        let press = |node, event: &str| {
            inst.event(node, event, Vec::new());
            let u = inst.flush();
            assert!(u.errors.is_empty(), "{name}: {:?}", u.errors);
            let called = host.take_actions();
            called.into_iter().map(|a| a.name).collect::<Vec<_>>()
        };
        opened(false);
        let mut icons = inst.nodes_handling("secondary");
        icons.retain(|n| press(*n, "secondary").iter().any(|a| a == "open"));
        assert_eq!(icons.len(), 2, "{name}: an icon on each monitor");
        press(icons[0], "secondary");
        opened(true);
        assert_eq!(shown(), 1, "{name}: open on one monitor");
        press(icons[0], "click");
        assert_eq!(shown(), 0, "{name}: a click on its icon closes it");
        press(icons[0], "click");
        assert_eq!(shown(), 1, "{name}: and opens it");
        press(icons[1], "secondary");
        opened(false);
        assert_eq!(shown(), 0, "{name}: the app closed it");
    }
}

/// The node of `inst` its dump shows as `is`, and `up` parents above it.
fn node(inst: &Instance, is: impl Fn(&serde_json::Value) -> bool, up: usize) -> NodeId {
    let dump = inst.dump(None).unwrap();
    let nodes = dump["nodes"].as_array().unwrap();
    let mut n = nodes.iter().find(|n| is(n)).expect("the node");
    for _ in 0..up {
        n = nodes.iter().find(|p| p["id"] == n["parent"]).unwrap();
    }
    parse_node_ref(n["id"].as_str().unwrap()).unwrap()
}

/// (final-review) The menu of an icon that another icon's takes the place
/// of, on another monitor, is closed: left open, the next click on its icon
/// opened the menu in place of the app. The same icon's moves there.
#[test]
fn a_tray_menu_left_for_another_is_closed() {
    for name in ["desktop", "pocket"] {
        let (rt, host, inst) = boot(name);
        let flush = || {
            let u = inst.flush();
            assert!(u.errors.is_empty(), "{name}: {:?}", u.errors);
        };
        let set = |path: &str, v: Value| {
            host.set(&rt, path, v).unwrap();
            flush();
        };
        let screens = ["DP-1", "DP-2"].map(|n| {
            let size = Value::float(1280.0);
            let of = [
                ("id", Value::text(n)),
                ("name", Value::text(n)),
                ("width", size.clone()),
                ("height", size),
                ("scale", Value::float(1.0)),
            ];
            host.record("Screen", &of)
        });
        set("screens.all", Value::list(screens.to_vec()));
        let opened = |on: bool| {
            let items = ["a", "b"].map(|id| {
                let menu = host.record("TrayMenu", &[("opened", Value::Bool(on))]);
                host.record("TrayItem", &[("id", Value::text(id)), ("menu", menu)])
            });
            set("tray.items", Value::list(items.to_vec()));
        };
        let press = |node| {
            inst.event(node, "secondary", Vec::new());
            flush();
            host.take_actions()
        };
        opened(false);
        let mut icons = inst.nodes_handling("secondary");
        icons.retain(|n| press(*n).iter().any(|a| a.name == "open"));
        assert_eq!(icons.len(), 4, "{name}: two icons on each monitor");
        let mut closed = 0;
        for other in &icons[1..] {
            press(icons[0]);
            opened(true);
            let icon = node_ref(icons[0]);
            let popup = node(&inst, |n| n["kind"] == "popup" && n["parent"] == *icon, 0);
            // Its press is a click away from the menu that is open.
            inst.press_away(popup, *other).unwrap();
            inst.event(*other, "secondary", Vec::new());
            flush();
            closed += usize::from(host.take_actions().iter().any(|a| a.name == "close"));
            opened(false);
            host.take_actions();
        }
        assert_eq!(closed, 2, "{name}: all but the same app's");
    }
}

/// (final-review) A click on nothing closes the Desktop's launcher: between
/// two apps as beside them, and not in its search field.
#[test]
fn a_click_on_nothing_closes_the_launcher() {
    let (_rt, _host, inst) = boot("desktop");
    let open = |on: bool| {
        inst.set("launcher.open", Value::Bool(on)).unwrap();
        inst.flush();
    };
    open(true);
    let search = |n: &serde_json::Value| {
        n["props"]["placeholder"]
            .to_string()
            .contains("Search apps")
    };
    let [field, card, beside] = [1, 2, 3].map(|up| node(&inst, search, up));
    for (on, closes) in [(card, true), (beside, true), (field, false)] {
        open(true);
        inst.event(on, "click", Vec::new());
        inst.flush();
        assert_eq!(
            inst.get("launcher.open").unwrap(),
            Value::Bool(!closes),
            "{on:?}"
        );
    }
}

/// What opens out of the island (the launcher, a notification, a password)
/// fades in over it, and only then does the island hide. It hid at once, so
/// the workspaces or the song it was showing went out in a single frame
/// and left an empty card.
#[test]
fn the_island_stays_until_what_opens_out_of_it_has_faded_in() {
    let (_rt, _host, inst) = boot("island");
    let opacity = || {
        let dump = inst.dump(None).unwrap();
        let nodes = dump["nodes"].as_array().unwrap();
        let shape = nodes.iter().find(|n| {
            n["kind"] == "stack"
                && n["props"]["cursor"] == "pointer"
                && n["props"]["blur"].is_string()
        });
        shape.expect("the island")["props"]["opacity"].clone()
    };
    let at = |ms: u64| {
        let u = inst.tick(Duration::from_millis(ms));
        assert!(u.errors.is_empty(), "{:?}", u.errors);
    };
    at(3000);
    assert_eq!(opacity(), "1");
    inst.set("launcher.open", Value::Bool(true)).unwrap();
    inst.flush();
    assert_eq!(opacity(), "1", "it hid before the launcher had faded in");
    at(3040);
    assert_eq!(opacity(), "1");
    at(3200);
    assert_eq!(opacity(), "0", "it shows through the launcher's glass");
    // Closed, it is back as soon as the launcher has folded away.
    inst.set("launcher.open", Value::Bool(false)).unwrap();
    inst.flush();
    at(3300);
    assert_eq!(opacity(), "0");
    at(4000);
    assert_eq!(opacity(), "1");
}
