//! Live reload of a mounted instance (design.md, "What each edit does"):
//! a new build committed into the running shell keeps nodes, state and
//! handlers by identity, and its diff takes render from what it shows to
//! the new tree.

use std::rc::Rc;
use std::time::Duration;

use strand_compiler::instantiate::{Instance, SceneMirror, Storage, Update};
use strand_compiler::reconcile::{Build, EditClass, Report};
use strand_compiler::vm::Value;
use strand_compiler::vm::schema_host::SchemaHost;
use strand_compiler::{SourceMap, schema::Schema};
use strand_core::Runtime;
use strand_scene::{NodeKind, Prop, PropValue, SceneOp};

struct Shell {
    rt: Runtime,
    host: Rc<SchemaHost>,
    inst: Instance,
    scene: SceneMirror,
    build: Build,
    now: f64,
}

fn compile(prev: Option<&Build>, files: &[(&str, &str)]) -> Build {
    let mut map = SourceMap::new();
    for (name, text) in files {
        map.add(*name, text.to_string());
    }
    Build::compile(prev, map).unwrap_or_else(|d| panic!("{d:#?}"))
}

fn screens(rt: &Runtime, host: &SchemaHost, names: &[&str]) {
    let list = names
        .iter()
        .map(|n| {
            host.record(
                "Screen",
                &[
                    ("id", Value::text(format!("Mock | {n} | Display"))),
                    ("name", Value::text(*n)),
                    ("make", Value::text("Mock")),
                    ("model", Value::text(*n)),
                    ("description", Value::text("Display")),
                ],
            )
        })
        .collect();
    host.set(rt, "screens.all", Value::list(list)).unwrap();
}

fn boot(files: &[(&str, &str)]) -> Shell {
    boot_with(files, Storage::none(), &["DP-1"])
}

fn boot_with(files: &[(&str, &str)], storage: Storage, monitors: &[&str]) -> Shell {
    boot_on(files, storage, |rt, host| screens(rt, host, monitors))
}

fn boot_on(
    files: &[(&str, &str)],
    storage: Storage,
    setup: impl FnOnce(&Runtime, &SchemaHost),
) -> Shell {
    let build = compile(None, files);
    let rt = Runtime::new();
    let host = Rc::new(SchemaHost::mock(&rt, &build.program.types));
    setup(&rt, &host);
    let inst = Instance::from_build(&rt, &build, host.clone(), storage);
    let mut shell = Shell {
        rt,
        host,
        inst,
        scene: SceneMirror::new(),
        build,
        now: 0.0,
    };
    let u = shell.flush();
    assert!(u.errors.is_empty(), "{:?}", u.errors);
    shell
}

impl Shell {
    fn flush(&mut self) -> Update {
        let u = self.inst.flush();
        self.scene
            .apply(&u.diff)
            .unwrap_or_else(|e| panic!("{e}\n{:#?}", u.diff.ops));
        u
    }

    fn at(&mut self, secs: f64) -> Update {
        self.now = secs;
        let u = self.inst.tick(Duration::from_secs_f64(secs));
        self.scene
            .apply(&u.diff)
            .unwrap_or_else(|e| panic!("{e}\n{:#?}", u.diff.ops));
        u
    }

    /// Commit `files` and end the tick: the report and the diff's ops.
    fn reload(&mut self, files: &[(&str, &str)]) -> (Report, Vec<SceneOp>) {
        let build = compile(Some(&self.build), files);
        let report = self.inst.reload(&build);
        self.build = build;
        let u = self.flush();
        assert!(u.errors.is_empty(), "{:?}", u.errors);
        (report, u.diff.ops)
    }

    fn value(&self, module: &str, name: &str) -> Value {
        self.inst.value_of(module, name).unwrap()
    }

    /// The scene must look like a cold boot of the same files (on one
    /// `DP-1` monitor; the reloaded shell's state must be the defaults).
    fn assert_cold_boot(&self, files: &[(&str, &str)]) {
        self.assert_cold_boot_on(files, |rt, host| screens(rt, host, &["DP-1"]));
    }

    fn assert_cold_boot_on(
        &self,
        files: &[(&str, &str)],
        setup: impl FnOnce(&Runtime, &SchemaHost),
    ) {
        let cold = boot_on(files, Storage::none(), setup);
        assert_eq!(
            canonical(&self.scene),
            canonical(&cold.scene),
            "reloaded scene differs from a cold boot"
        );
        assert_eq!(self.scene.render_tokens(), cold.scene.render_tokens());
    }
}

/// The scene as text with its surfaces in a fixed order (the order of
/// surface roots means nothing to render).
fn canonical(scene: &SceneMirror) -> String {
    let mut blocks: Vec<String> = Vec::new();
    for line in scene.render().lines() {
        if !line.starts_with(' ') || blocks.is_empty() {
            blocks.push(String::new());
        }
        let b = blocks.last_mut().unwrap();
        b.push_str(line);
        b.push('\n');
    }
    blocks.sort();
    blocks.concat()
}

fn creates(ops: &[SceneOp]) -> usize {
    ops.iter()
        .filter(|o| matches!(o, SceneOp::Create { .. }))
        .count()
}

fn removes(ops: &[SceneOp]) -> usize {
    ops.iter()
        .filter(|o| matches!(o, SceneOp::Remove { .. }))
        .count()
}

const CLOCK: &str = "state n = 0\nbar Top {\n  edge: top; height: 32\n  row {\n    text \"a\" { color: #ff0000 }\n    Counter\n  }\n}\ncomponent Counter {\n  state open = false\n  text join(\"\", open) { on click { open = !open; n += 1 } }\n}\n";

/// Editing a prop patches the same node in place (render animates it
/// from its current value) and keeps every state cell.
#[test]
fn a_prop_edit_patches_in_place_and_keeps_state() {
    let mut shell = boot(&[("bar.strand", CLOCK)]);
    let t = shell.scene.find_text("false").unwrap();
    shell.inst.event(t, "click", Vec::new());
    shell.flush();
    assert_eq!(shell.value("bar", "n"), Value::int(1));
    let a = shell.scene.find_text("a").unwrap();
    let edited = CLOCK.replace("#ff0000", "#00ff00");
    let (report, ops) = shell.reload(&[("bar.strand", &edited)]);
    assert_eq!(report.classes, [EditClass::Prop], "{report:?}");
    assert_eq!((creates(&ops), removes(&ops)), (0, 0), "{ops:#?}");
    assert_eq!(ops.len(), 1, "{ops:#?}");
    assert!(matches!(
        &ops[0],
        SceneOp::SetProp { id, prop: Prop::Color, .. } if *id == a
    ));
    assert_eq!(shell.scene.find_text("a"), Some(a));
    assert_eq!(shell.scene.find_text("true"), Some(t), "Counter.open kept");
    assert_eq!(shell.value("bar", "n"), Value::int(1));
    assert!(report.kept.contains(&"bar.n".to_string()), "{report:?}");
    assert!(
        report.kept.contains(&"Counter.open".to_string()),
        "{report:?}"
    );
}

/// A token edit swaps the table; nothing else changes.
#[test]
fn a_token_edit_swaps_the_table() {
    let src = |c: &str| {
        format!(
            "tokens base {{ gap: {c} }}\nstate n = 2\nbar Top {{ text join(\"\", n) {{ color: $fg }} }}\n"
        )
    };
    let a = src("4px");
    let mut shell = boot(&[("bar.strand", &a)]);
    shell.inst.set_value("bar", "n", Value::int(5)).unwrap();
    shell.flush();
    let b = src("8px");
    let (report, ops) = shell.reload(&[("bar.strand", &b)]);
    assert_eq!(report.classes, [EditClass::Token], "{report:?}");
    assert!(
        ops.iter().all(|o| matches!(
            o,
            SceneOp::SetTokens {
                transition: strand_scene::Transition::Default,
                ..
            }
        )),
        "{ops:#?}"
    );
    assert_eq!(ops.len(), 1);
    assert_eq!(shell.value("bar", "n"), Value::int(5));
}

/// Adding a node creates it (its `enter` plays) and keeps its siblings;
/// removing it removes only it. Both match a cold boot.
#[test]
fn nodes_added_and_removed() {
    let mut shell = boot(&[("bar.strand", CLOCK)]);
    let before: Vec<_> = shell.scene.walk();
    let added = CLOCK.replace(
        "    Counter\n",
        "    text \"new\" { enter { opacity: 0 } }\n    Counter\n",
    );
    let (report, ops) = shell.reload(&[("bar.strand", &added)]);
    assert_eq!(report.classes, [EditClass::NodeAdded], "{report:?}");
    assert_eq!((creates(&ops), removes(&ops)), (1, 0), "{ops:#?}");
    let after = shell.scene.walk();
    assert!(before.iter().all(|id| after.contains(id)));
    shell.assert_cold_boot(&[("bar.strand", &added)]);
    let (report, ops) = shell.reload(&[("bar.strand", CLOCK)]);
    assert_eq!(report.classes, [EditClass::NodeRemoved], "{report:?}");
    assert_eq!((creates(&ops), removes(&ops)), (0, 1), "{ops:#?}");
    assert_eq!(shell.scene.walk(), before);
    shell.assert_cold_boot(&[("bar.strand", CLOCK)]);
}

/// Wrapping a node in a container keeps it (and its component's state):
/// it is moved, not recreated.
#[test]
fn wrapping_moves_a_node() {
    let mut shell = boot(&[("bar.strand", CLOCK)]);
    let t = shell.scene.find_text("false").unwrap();
    shell.inst.event(t, "click", Vec::new());
    shell.flush();
    let wrapped = CLOCK.replace("    Counter\n", "    col { Counter }\n");
    let (_, ops) = shell.reload(&[("bar.strand", &wrapped)]);
    assert_eq!((creates(&ops), removes(&ops)), (1, 0), "{ops:#?}");
    assert!(
        ops.iter()
            .any(|o| matches!(o, SceneOp::Move { id, .. } if *id == t)),
        "{ops:#?}"
    );
    assert_eq!(shell.scene.find_text("true"), Some(t));
}

/// A changed default is adopted where the value never changed, and kept
/// with a notice where it did.
#[test]
fn state_defaults_are_adopted_only_if_unchanged() {
    let src = |a: i64, b: &str| {
        format!("state a = {a}\nstate q = \"{b}\"\nbar Top {{ text join(\" \", a, q) }}\n")
    };
    let mut shell = boot(&[("launcher.strand", &src(1, ""))]);
    shell
        .inst
        .set_value("launcher", "q", Value::text("fir"))
        .unwrap();
    shell.flush();
    let (report, _) = shell.reload(&[("launcher.strand", &src(2, "x"))]);
    assert_eq!(shell.value("launcher", "a"), Value::int(2));
    assert_eq!(shell.value("launcher", "q"), Value::text("fir"));
    assert!(report.classes.contains(&EditClass::StateDefault));
    assert_eq!(
        report.notices,
        ["launcher.q: kept \"fir\" (default changed) [reset]"]
    );
    assert!(shell.scene.find_text("2 fir").is_some());
    // The notice's `[reset]`: back to the new default.
    shell.inst.reset("launcher.q").unwrap();
    shell.flush();
    assert_eq!(shell.value("launcher", "q"), Value::text("x"));
    assert!(shell.scene.find_text("2 x").is_some());
    assert!(shell.inst.reset("launcher.nope").is_err());
}

/// A renamed or retyped cell resets with a warning; the others are kept.
#[test]
fn a_renamed_or_retyped_cell_resets() {
    let mut shell = boot(&[(
        "t.strand",
        "state a = 1\nstate b = 1\nbar Top { text join(\" \", a, b) }\n",
    )]);
    shell.inst.set_value("t", "a", Value::int(7)).unwrap();
    shell.inst.set_value("t", "b", Value::int(7)).unwrap();
    shell.flush();
    let (report, _) = shell.reload(&[(
        "t.strand",
        "state a = 1\nstate c = 1\nbar Top { text join(\" \", a, c) }\n",
    )]);
    assert_eq!(shell.value("t", "a"), Value::int(7));
    assert_eq!(shell.value("t", "c"), Value::int(1));
    assert!(
        report.classes.contains(&EditClass::StateReset),
        "{report:?}"
    );
    assert_eq!(report.reset, [("t.b".to_string(), "renamed".to_string())]);
    let (report, _) = shell.reload(&[(
        "t.strand",
        "state a = false\nstate c = 1\nbar Top { text join(\" \", a, c) }\n",
    )]);
    assert_eq!(shell.value("t", "a"), Value::Bool(false));
    assert_eq!(report.reset.len(), 1, "{report:?}");
    assert!(report.reset[0].1.contains("type changed"), "{report:?}");
}

/// (removed-state-notice) A cell is renamed only to a cell its own file
/// gained: cells removed from one file while another file renames one
/// are gone without a word, and only the rename resets, with a warning
/// that is also a notice (the overlay's row is the `reload` event's).
/// The owner's shell: `notify` dropped `shown`, `grown` and `filled` in
/// the save that renamed `launcher.wide` to `out`.
#[test]
fn a_cell_removed_from_one_file_is_not_renamed_by_another() {
    let launcher = |n: &str| format!("export state {n} = false\n");
    let notify = "export state open_key = false\nexport state shown = false\n\
                  export state grown = false\nexport state filled = false\n";
    let bar = |n: &str, more: &str| {
        format!("bar Top {{ text join(\" \", launcher.{n}, notify.open_key{more}) }}\n")
    };
    let more = ", notify.shown, notify.grown, notify.filled";
    let mut shell = boot(&[
        ("launcher.strand", &launcher("wide")),
        ("notify.strand", notify),
        ("bar.strand", &bar("wide", more)),
    ]);
    shell
        .inst
        .set_value("launcher", "wide", Value::Bool(true))
        .unwrap();
    shell
        .inst
        .set_value("notify", "grown", Value::Bool(true))
        .unwrap();
    shell.flush();
    let files = [
        ("launcher.strand", launcher("out")),
        (
            "notify.strand",
            "export state open_key = false\n".to_string(),
        ),
        ("bar.strand", bar("out", "")),
    ];
    let files: Vec<(&str, &str)> = files.iter().map(|(f, s)| (*f, s.as_str())).collect();
    let (report, _) = shell.reload(&files);
    assert_eq!(
        report.reset,
        [("launcher.wide".to_string(), "renamed".to_string())],
        "{report:?}"
    );
    assert_eq!(report.notices, ["launcher.wide: reset (renamed)"]);
    assert!(report.classes.contains(&EditClass::StateReset));
    shell.assert_cold_boot(&files);
    // A cell holding a set value removed from one file while another
    // file gains a cell: nothing reset, nothing to say (the old pairing
    // by scope called `launcher.gone` renamed to `notify.extra`).
    let files = [
        (
            "launcher.strand",
            "export state out = false\nstate gone = 1\n",
        ),
        ("notify.strand", "export state open_key = false\n"),
        ("bar.strand", &*bar("out", "")),
    ];
    let (report, _) = shell.reload(&files);
    assert!(
        report.reset.is_empty() && report.notices.is_empty(),
        "a cell added alone: {report:?}"
    );
    shell
        .inst
        .set_value("launcher", "gone", Value::int(2))
        .unwrap();
    shell.flush();
    let files = [
        ("launcher.strand", "export state out = false\n"),
        (
            "notify.strand",
            "export state open_key = false\nstate extra = 1\n",
        ),
        ("bar.strand", &*bar("out", "")),
    ];
    let (report, _) = shell.reload(&files);
    assert!(
        report.reset.is_empty() && report.notices.is_empty(),
        "{report:?}"
    );
    assert!(!report.classes.contains(&EditClass::StateReset));
    shell.assert_cold_boot(&files);
}

/// (removed-state-notice) A file that lost more cells than it gained
/// removed some of them, and Strand cannot tell which: each is reset as
/// `renamed or removed`, never only `renamed`.
#[test]
fn more_cells_lost_than_gained_are_renamed_or_removed() {
    let mut shell = boot(&[(
        "t.strand",
        "state a = 1\nstate b = 1\nstate c = 1\nbar Top { text join(\" \", a, b, c) }\n",
    )]);
    let files = [(
        "t.strand",
        "state a = 1\nstate d = 1\nbar Top { text join(\" \", a, d) }\n",
    )];
    let (report, _) = shell.reload(&files);
    let why = "renamed or removed".to_string();
    assert_eq!(
        report.reset,
        [("t.b".to_string(), why.clone()), ("t.c".to_string(), why)],
        "{report:?}"
    );
    assert_eq!(
        report.notices,
        [
            "t.b: reset (renamed or removed)",
            "t.c: reset (renamed or removed)"
        ]
    );
    shell.assert_cold_boot(&files);
}

/// (removed-state-notice) A file renamed in one load is one owner under
/// both names: its cells reset as `renamed`, set or at their default
/// (decisions.md 2026-10-05, the edit table as the fuzzer reads it), and
/// when the new file has fewer cells, as `renamed or removed`.
#[test]
fn a_module_renamed_in_one_load_resets_as_renamed() {
    let bar = |m: &str| format!("bar Top {{ text join(\" \", {m}.a, {m}.b) }}\n");
    let cells = "export state a = 1\nexport state b = 2\n";
    let mut shell = boot(&[("cells.strand", cells), ("bar.strand", &bar("cells"))]);
    shell.inst.set_value("cells", "a", Value::int(7)).unwrap();
    shell.flush();
    let files = [("store.strand", cells), ("bar.strand", &*bar("store"))];
    let (report, _) = shell.reload(&files);
    let renamed = |c: &str| (c.to_string(), "renamed".to_string());
    assert_eq!(
        report.reset,
        [renamed("cells.a"), renamed("cells.b")],
        "{report:?}"
    );
    assert_eq!(
        report.notices,
        ["cells.a: reset (renamed)", "cells.b: reset (renamed)"]
    );
    shell.assert_cold_boot(&files);
    // Renamed to a file with one cell of the two.
    let mut shell = boot(&[("cells.strand", cells), ("bar.strand", &bar("cells"))]);
    let files = [
        ("store.strand", "export state a = 1\n"),
        ("bar.strand", "bar Top { text join(\" \", store.a) }\n"),
    ];
    let (report, _) = shell.reload(&files);
    let why = "renamed or removed".to_string();
    assert_eq!(
        report.reset,
        [
            ("cells.a".to_string(), why.clone()),
            ("cells.b".to_string(), why)
        ],
        "{report:?}"
    );
    shell.assert_cold_boot(&files);
}

/// (removed-state-notice) A cell whose value no longer fits its type (an
/// enum's variant removed) resets with a notice, so the overlay's row is
/// in the `reload` event's `notices` too.
#[test]
fn a_value_that_no_longer_fits_is_reset_with_a_notice() {
    let src = |variants: &str, other: &str| {
        format!(
            "enum Mode {{ {variants} }}\nstate m: Mode = a\n\
             bar Top {{ text m == {other} ? \"B\" : \"A\" {{ on click {{ m = {other} }} }} }}\n"
        )
    };
    let mut shell = boot(&[("t.strand", &src("a, b, c", "b"))]);
    click_text(&mut shell, "A");
    assert!(shell.scene.find_text("B").is_some());
    let files = [("t.strand", src("a, c", "c"))];
    let files: Vec<(&str, &str)> = files.iter().map(|(f, s)| (*f, s.as_str())).collect();
    let (report, _) = shell.reload(&files);
    assert_eq!(
        report.reset,
        [("t.m".to_string(), "value does not fit".to_string())],
        "{report:?}"
    );
    assert_eq!(report.notices, ["t.m: reset (value does not fit)"]);
    assert!(report.classes.contains(&EditClass::StateReset));
    shell.assert_cold_boot(&files);
}

/// A module renamed in two loads (the new file first, then the use
/// sites with the old file gone): the second load drops the old module's
/// cells, and those holding a value the user set are reported reset.
#[test]
fn cells_removed_with_their_module_are_reported_when_set() {
    let bar = |m: &str| format!("bar Top {{ text join(\" \", {m}.a, {m}.b) }}\n");
    let cells = "export state a = 1\nexport state b = 2\n";
    let mut shell = boot(&[("cells.strand", cells), ("bar.strand", &bar("cells"))]);
    shell.inst.set_value("cells", "a", Value::int(7)).unwrap();
    shell.flush();
    // The new file alone: a module added beside the old one.
    let (report, _) = shell.reload(&[
        ("cells.strand", cells),
        ("store.strand", cells),
        ("bar.strand", &bar("cells")),
    ]);
    assert!(report.reset.is_empty(), "{report:?}");
    // Then the old one gone with the use sites moved.
    let files = [("store.strand", cells), ("bar.strand", &*bar("store"))];
    let (report, _) = shell.reload(&files);
    assert_eq!(
        report.reset,
        [("cells.a".to_string(), "removed with its module".to_string())],
        "only the cell holding a set value: {report:?}"
    );
    assert!(report.classes.contains(&EditClass::StateReset));
    shell.assert_cold_boot(&files);
}

/// `@reset` on a declaration resets that cell at the reload.
#[test]
fn at_reset_resets_one_cell() {
    let mut shell = boot(&[(
        "t.strand",
        "state a = 1\nstate b = 1\nbar Top { text join(\" \", a, b) }\n",
    )]);
    shell.inst.set_value("t", "a", Value::int(7)).unwrap();
    shell.inst.set_value("t", "b", Value::int(7)).unwrap();
    shell.flush();
    let (report, _) = shell.reload(&[(
        "t.strand",
        "@reset state a = 1\nstate b = 1\nbar Top { text join(\" \", a, b) }\n",
    )]);
    assert_eq!(shell.value("t", "a"), Value::int(1));
    assert_eq!(shell.value("t", "b"), Value::int(7));
    assert_eq!(report.reset, [("t.a".to_string(), "@reset".to_string())]);
}

/// `on change` never fires on reload, even when a reload changes the
/// value it watches (an adopted default).
#[test]
fn on_change_does_not_fire_on_reload() {
    let src = |d: i64| {
        format!(
            "state a = {d}\nstate fired = 0\non change a {{ fired += 1 }}\nbar Top {{ text join(\" \", a, fired) }}\n"
        )
    };
    let mut shell = boot(&[("t.strand", &src(1))]);
    shell.reload(&[("t.strand", &src(2))]);
    shell.flush();
    assert_eq!(shell.value("t", "a"), Value::int(2));
    assert_eq!(shell.value("t", "fired"), Value::int(0));
    shell.inst.set_value("t", "a", Value::int(3)).unwrap();
    shell.flush();
    assert_eq!(shell.value("t", "fired"), Value::int(1));
}

/// (audit-reload-show) `on show` runs when a surface opens, not when a
/// reload keeps it shown: an open panel and an always-shown bar keep
/// what their `on show` would reset. A real close and open after the
/// reload still runs it.
#[test]
fn on_show_does_not_fire_when_a_reload_keeps_the_surface_shown() {
    let panel = |t: &str| {
        format!(
            "export state o = true\nstate shows = 0\npanel P {{\n  open: <-> o\n  on show {{ shows += 1 }}\n  text \"{t}\"\n}}\n"
        )
    };
    let mut shell = boot(&[("p.strand", &panel("a"))]);
    shell.flush();
    assert_eq!(shell.value("p", "shows"), Value::int(1));
    shell.reload(&[("p.strand", &panel("b"))]);
    shell.flush();
    assert_eq!(shell.scene.texts(), ["b"]);
    assert_eq!(
        shell.value("p", "shows"),
        Value::int(1),
        "a reload is not an opening"
    );
    shell.inst.set_value("p", "o", Value::Bool(false)).unwrap();
    shell.flush();
    shell.inst.set_value("p", "o", Value::Bool(true)).unwrap();
    shell.flush();
    assert_eq!(shell.value("p", "shows"), Value::int(2));

    let bar = |t: &str| {
        format!("state shows = 0\nbar Top {{\n  on show {{ shows += 1 }}\n  text \"{t}\"\n}}\n")
    };
    let mut shell = boot(&[("b.strand", &bar("a"))]);
    shell.flush();
    assert_eq!(shell.value("b", "shows"), Value::int(1));
    shell.reload(&[("b.strand", &bar("b"))]);
    shell.flush();
    assert_eq!(
        shell.value("b", "shows"),
        Value::int(1),
        "a reload is not an opening"
    );
}

/// (audit-reload-show) A surface the reload adds, or one that was closed
/// before it and is open after it, does open: its `on show` runs.
#[test]
fn on_show_fires_for_a_surface_a_reload_opens() {
    let src = "export state o = false\nstate shows = 0\npanel P {\n  open: <-> o\n  on show { shows += 1 }\n  text \"a\"\n}\n";
    let mut shell = boot(&[("p.strand", src)]);
    shell.flush();
    assert_eq!(shell.value("p", "shows"), Value::int(0));
    // An unchanged cell adopts its new default: closed before, open after.
    let opened = src.replace("state o = false", "state o = true");
    shell.reload(&[("p.strand", &opened)]);
    shell.flush();
    assert_eq!(shell.value("p", "o"), Value::Bool(true));
    assert_eq!(shell.value("p", "shows"), Value::int(1));

    let one = "state shows = 0\nbar Top {\n  text \"a\"\n}\n";
    let two = format!("{one}bar Bottom {{\n  on show {{ shows += 1 }}\n  text \"b\"\n}}\n");
    let mut shell = boot(&[("b.strand", one)]);
    shell.reload(&[("b.strand", &two)]);
    shell.flush();
    assert_eq!(shell.value("b", "shows"), Value::int(1), "a new bar opens");
}

/// A handler whose code changed is restarted: its in-flight `await` is
/// cancelled and reported. An unchanged one keeps running.
#[test]
fn handler_restart_cancels_its_await() {
    let src = |x: i64| {
        format!(
            "state a = 0\nstate b = 0\nbar Top {{\n  box {{ on click {{ await sleep(1s); a = {x} }} }}\n  row {{ on click {{ await sleep(1s); b = 1 }} }}\n}}\n"
        )
    };
    let mut shell = boot(&[("t.strand", &src(1))]);
    let b = shell.scene.of_kind(NodeKind::Box)[0];
    let r = shell.scene.of_kind(NodeKind::Row)[0];
    shell.inst.event(b, "click", Vec::new());
    shell.inst.event(r, "click", Vec::new());
    shell.at(0.5);
    let (report, _) = shell.reload(&[("t.strand", &src(2))]);
    assert_eq!(report.restarted, 1, "{report:?}");
    assert_eq!(report.cancelled, 1, "{report:?}");
    assert!(report.classes.contains(&EditClass::Handler));
    // Said in the notices, the overlay's rows and `strand watch`'s.
    assert_eq!(
        report.notices,
        ["1 handler restarted: 1 in-flight `await` cancelled"]
    );
    shell.at(2.0);
    assert_eq!(shell.value("t", "a"), Value::int(0), "cancelled");
    assert_eq!(shell.value("t", "b"), Value::int(1), "kept running");
    // The restarted handler runs its new code.
    shell.inst.event(b, "click", Vec::new());
    shell.at(2.0);
    shell.at(3.0);
    assert_eq!(shell.value("t", "a"), Value::int(2));
}

/// (audit-reload-layout) An unchanged handler awaiting across a reload
/// that renumbers the types (one declared above the one it reads) is
/// restarted with the notice: its old bytecode and table would read the
/// new program's values by the old ids (an out-of-bounds index, or
/// another type's fields).
#[test]
fn a_kept_handler_restarts_when_the_types_are_renumbered() {
    let src = "type P { n: int }\nstate p = P(n: 1)\nstate out = 0\nbar Top {\n  box { on click { await sleep(1s); out = p.n } }\n  row { on click { await sleep(1s); p = P(n: 2) } }\n}\n";
    let mut shell = boot(&[("t.strand", src)]);
    let b = shell.scene.of_kind(NodeKind::Box)[0];
    let r = shell.scene.of_kind(NodeKind::Row)[0];
    shell.inst.event(b, "click", Vec::new());
    shell.inst.event(r, "click", Vec::new());
    shell.at(0.5);
    let renumbered = format!("type A {{ x: int }}\n{src}");
    let (report, _) = shell.reload(&[("t.strand", &renumbered)]);
    assert_eq!(report.restarted, 2, "{report:?}");
    assert_eq!(report.cancelled, 2, "{report:?}");
    let u = shell.at(2.0);
    assert!(u.errors.is_empty(), "{:?}", u.errors);
    assert_eq!(shell.value("t", "out"), Value::int(0), "cancelled");
    // The restarted handlers run on the new program's types.
    shell.inst.event(r, "click", Vec::new());
    shell.at(2.0);
    shell.at(3.0);
    shell.inst.event(b, "click", Vec::new());
    shell.at(3.0);
    let u = shell.at(4.0);
    assert!(u.errors.is_empty(), "{:?}", u.errors);
    assert_eq!(shell.value("t", "out"), Value::int(2));
}

/// (audit-reload-layout) An edit that leaves the types as they were
/// still hands an unchanged handler's `await` over.
#[test]
fn a_kept_handler_keeps_its_await_when_the_types_stay() {
    let src = |t: &str| {
        format!(
            "type P {{ n: int }}\nstate p = P(n: 1)\nstate out = 0\nbar Top {{\n  box {{ on click {{ await sleep(1s); out = p.n }} }}\n  text \"{t}\"\n}}\n"
        )
    };
    let mut shell = boot(&[("t.strand", &src("a"))]);
    let b = shell.scene.of_kind(NodeKind::Box)[0];
    shell.inst.event(b, "click", Vec::new());
    shell.at(0.5);
    let (report, _) = shell.reload(&[("t.strand", &src("b"))]);
    assert_eq!(report.restarted, 0, "{report:?}");
    assert_eq!(report.cancelled, 0, "{report:?}");
    shell.at(2.0);
    assert_eq!(shell.value("t", "out"), Value::int(1), "kept running");
}

/// (audit-reload-queues) A handler kept with an `await` in flight still
/// runs on the replaced VM: the declared actions it calls afterwards go
/// to the queue the host takes from, and an `await` of one's result
/// resumes when it is answered.
#[test]
fn a_kept_handler_calls_its_actions_after_a_reload() {
    let src = |t: &str| {
        format!(
            "permit exec \"true\"\npermit exec \"calc\"\naction ping() [\"true\"]\naction calc() -> text [\"calc\"]\nstate out = \"\"\nbar Top {{\n  box {{ on click {{ await sleep(1s); ping(); out = await calc() }} }}\n  text \"{t}\"\n}}\n"
        )
    };
    let mut shell = boot(&[("t.strand", &src("a"))]);
    let b = shell.scene.of_kind(NodeKind::Box)[0];
    shell.inst.event(b, "click", Vec::new());
    shell.at(0.5);
    let (report, _) = shell.reload(&[("t.strand", &src("b"))]);
    assert_eq!(report.restarted, 0, "{report:?}");
    shell.at(2.0);
    let execs = shell.inst.take_execs();
    let names: Vec<&str> = execs.iter().map(|e| e.action.as_str()).collect();
    assert_eq!(names, ["ping", "calc"], "{execs:?}");
    execs[1]
        .reply
        .as_ref()
        .expect("a reply slot")
        .answer(Ok(Value::text("42")));
    shell.at(2.1);
    assert_eq!(shell.value("t", "out"), Value::text("42"));
}

/// (audit-reload-queues) A kept handler's `play` after a reload reaches
/// the tree the host now shows, its keyframes found in the new program
/// though another block declared above moved their id.
#[test]
fn a_kept_handler_plays_on_the_new_tree_after_a_reload() {
    let src = |extra: &str| {
        format!(
            "{extra}keyframes shake {{ 0%, 100% {{ x: 0 }}; 50% {{ x: 4 }} }}\nbar Top {{\n  box {{ on click {{ await sleep(1s); play shake }} }}\n}}\n"
        )
    };
    let mut shell = boot(&[("t.strand", &src(""))]);
    let b = shell.scene.of_kind(NodeKind::Box)[0];
    shell.inst.event(b, "click", Vec::new());
    shell.at(0.5);
    let moved = src("keyframes pulse { 0% { scale: 1 }; 100% { scale: 1.1 } }\n");
    let (report, _) = shell.reload(&[("t.strand", &moved)]);
    assert_eq!(report.restarted, 0, "{report:?}");
    assert!(shell.scene.prop(b, Prop::Play).is_none());
    let u = shell.at(2.0);
    assert!(u.errors.is_empty(), "{:?}", u.errors);
    let Some(PropValue::Keyframes(k)) = shell.scene.prop(b, Prop::Play) else {
        panic!("the kept handler's play was lost");
    };
    assert_eq!(k.name, "shake");
}

/// (audit-reload-same-names) Two files may each have a top-level `state`
/// of one name: a handler kept across a reload writes its own file's
/// cell, not the one of the file declared last.
#[test]
fn a_kept_handler_writes_its_own_files_cell_of_a_shared_name() {
    let a = "state open = false\nbar A {\n  box { on click { await sleep(1s); open = true } }\n}\n";
    let b = |t: &str| format!("state open = false\nbar B {{\n  text \"{t}\"\n}}\n");
    let mut shell = boot(&[("a.strand", a), ("b.strand", &b("b"))]);
    let bx = shell.scene.of_kind(NodeKind::Box)[0];
    shell.inst.event(bx, "click", Vec::new());
    shell.at(0.5);
    let (report, _) = shell.reload(&[("a.strand", a), ("b.strand", &b("b2"))]);
    assert_eq!(report.restarted, 0, "{report:?}");
    shell.at(2.0);
    assert_eq!(shell.value("a", "open"), Value::Bool(true));
    assert_eq!(shell.value("b", "open"), Value::Bool(false));
}

/// A timer's duration edit rescales the remaining time.
#[test]
fn timer_duration_rescales() {
    let src = |d: &str| {
        format!(
            "state done = false\nafter {d} {{ done = true }}\nbar Top {{ text join(\"\", done) }}\n"
        )
    };
    let mut shell = boot(&[("t.strand", &src("10s"))]);
    shell.at(5.0);
    let (report, _) = shell.reload(&[("t.strand", &src("20s"))]);
    assert!(report.classes.contains(&EditClass::Timer), "{report:?}");
    // Half of 10 s left → half of 20 s left: fires at 15 s.
    shell.at(14.9);
    assert_eq!(shell.value("t", "done"), Value::Bool(false));
    shell.at(15.0);
    assert_eq!(shell.value("t", "done"), Value::Bool(true));
}

/// A surface's layer change recreates only that surface.
#[test]
fn a_surface_layer_change_recreates_only_it() {
    let src = |layer: &str| {
        format!("bar Top {{ text \"bar\" }}\npanel P {{ layer: {layer}; text \"panel\" }}\n")
    };
    let mut shell = boot(&[("t.strand", &src("top"))]);
    let bar = shell.scene.of_kind(NodeKind::Bar)[0];
    let panel = shell.scene.of_kind(NodeKind::Panel)[0];
    let (report, ops) = shell.reload(&[("t.strand", &src("overlay"))]);
    assert!(report.classes.contains(&EditClass::Surface), "{report:?}");
    assert!(
        ops.iter()
            .any(|o| matches!(o, SceneOp::Remove { id, .. } if *id == panel)),
        "{ops:#?}"
    );
    assert_eq!(shell.scene.of_kind(NodeKind::Bar), [bar]);
    assert_ne!(shell.scene.of_kind(NodeKind::Panel), [panel]);
    shell.assert_cold_boot(&[("t.strand", &src("overlay"))]);
}

/// A surface's namespace (`name`) or kind (panel → osd) changes
/// recreate only it, with its state kept (design.md, "What each edit
/// does": state kept, yes); a layer change does too.
#[test]
fn a_surface_namespace_or_kind_change_recreates_only_it_with_its_state() {
    let src = |kind: &str, name: &str, layer: &str| {
        format!(
            "bar Top {{ text \"bar\" }}\n{kind} {name} {{\n  layer: {layer}\n  state n = 0\n  text join(\"\", \"n\", n) {{ on click {{ n += 1 }} }}\n}}\n"
        )
    };
    let first = src("panel", "P", "top");
    let mut shell = boot(&[("t.strand", &first)]);
    let bar = shell.scene.of_kind(NodeKind::Bar)[0];
    let t = shell.scene.find_text("n0").unwrap();
    shell.inst.event(t, "click", Vec::new());
    shell.flush();
    assert!(shell.scene.find_text("n1").is_some());
    let surface = |s: &Shell| -> strand_scene::NodeId {
        s.scene
            .roots()
            .iter()
            .copied()
            .find(|r| *r != bar)
            .expect("the second surface")
    };
    for (kind, name, layer) in [
        ("panel", "Q", "top"),
        ("panel", "Q", "overlay"),
        ("osd", "Q", "overlay"),
    ] {
        let before = surface(&shell);
        let next = src(kind, name, layer);
        let (report, ops) = shell.reload(&[("t.strand", &next)]);
        assert!(
            report.classes.contains(&EditClass::Surface),
            "{kind} {name} {layer}: {report:?}"
        );
        assert!(report.reset.is_empty(), "{report:?}");
        assert!(
            ops.iter()
                .any(|o| matches!(o, SceneOp::Remove { id, .. } if *id == before)),
            "{kind} {name} {layer}: {ops:#?}"
        );
        assert_ne!(surface(&shell), before, "recreated");
        assert_eq!(shell.scene.of_kind(NodeKind::Bar), [bar], "the bar is kept");
        assert!(
            shell.scene.find_text("n1").is_some(),
            "{kind} {name} {layer}: the state is kept\n{}",
            shell.scene.render()
        );
    }
    assert_eq!(shell.scene.of_kind(NodeKind::Osd).len(), 1);
}

/// A surface changed between `bar` (one per monitor) and a single
/// surface keeps its state when the bar has one instance (one monitor:
/// nothing to guess); on several monitors, which one's state would the
/// single surface keep? Those cells are reset, with a warning, never
/// dropped silently.
#[test]
fn a_bar_turned_panel_reports_its_state_reset() {
    let src = |kind: &str| {
        format!(
            "{kind} Top {{\n  state n = 0\n  text join(\"\", \"n\", n) {{ on click {{ n += 1 }} }}\n}}\n"
        )
    };
    // One monitor: the bar's only instance and the panel trade state.
    let mut shell = boot(&[("t.strand", &src("bar"))]);
    let t = shell.scene.find_text("n0").unwrap();
    shell.inst.event(t, "click", Vec::new());
    shell.flush();
    let (report, _) = shell.reload(&[("t.strand", &src("panel"))]);
    assert!(report.reset.is_empty(), "{report:?}");
    assert!(
        !report.classes.contains(&EditClass::StateReset),
        "{report:?}"
    );
    assert!(
        shell.scene.find_text("n1").is_some(),
        "{}",
        shell.scene.render()
    );
    assert_eq!(shell.scene.of_kind(NodeKind::Panel).len(), 1);
    let t = shell.scene.find_text("n1").unwrap();
    shell.inst.event(t, "click", Vec::new());
    shell.flush();
    let (report, _) = shell.reload(&[("t.strand", &src("bar"))]);
    assert!(report.reset.is_empty(), "{report:?}");
    assert!(
        shell.scene.find_text("n2").is_some(),
        "{}",
        shell.scene.render()
    );
    assert_eq!(shell.scene.of_kind(NodeKind::Bar).len(), 1);

    // Two monitors: reset, with a warning.
    let mut shell = boot_with(
        &[("t.strand", &src("bar"))],
        Storage::none(),
        &["DP-1", "DP-2"],
    );
    let t = shell.scene.find_text("n0").unwrap();
    shell.inst.event(t, "click", Vec::new());
    shell.flush();
    let (report, _) = shell.reload(&[("t.strand", &src("panel"))]);
    assert!(
        report.classes.contains(&EditClass::StateReset),
        "{report:?}"
    );
    assert_eq!(report.reset.len(), 2, "{report:?}");
    assert!(report.reset[0].0.ends_with(".n"), "{report:?}");
    assert!(report.reset[0].1.contains("bar"), "{report:?}");
    assert!(shell.scene.find_text("n0").is_some());
    // And back onto two monitors: the panel's cell cannot be one
    // monitor's either.
    let t = shell.scene.find_text("n0").unwrap();
    shell.inst.event(t, "click", Vec::new());
    shell.flush();
    let (report, _) = shell.reload(&[("t.strand", &src("bar"))]);
    assert_eq!(report.reset.len(), 1, "{report:?}");
    assert_eq!(shell.scene.texts(), ["n0", "n0"]);
}

/// Per-monitor bars keep their own state across a reload.
#[test]
fn per_monitor_state_survives_a_reload() {
    let src = |c: &str| {
        format!(
            "bar Top {{\n  state open = false\n  text join(\"\", open) {{ color: {c}; on click {{ open = !open }} }}\n}}\n"
        )
    };
    let mut shell = boot_with(
        &[("t.strand", &src("#ff0000"))],
        Storage::none(),
        &["DP-1", "DP-2"],
    );
    let t = shell.scene.of_kind(NodeKind::Text)[1];
    shell.inst.event(t, "click", Vec::new());
    shell.flush();
    assert_eq!(shell.scene.texts(), ["false", "true"]);
    let (report, ops) = shell.reload(&[("t.strand", &src("#00ff00"))]);
    assert_eq!((creates(&ops), removes(&ops)), (0, 0), "{ops:#?}");
    assert_eq!(shell.scene.texts(), ["false", "true"]);
    assert_eq!(report.classes, [EditClass::Prop]);
}

/// A bar parked by an unplug keeps its state through a reload and gets
/// it back when its monitor returns.
#[test]
fn a_parked_bar_keeps_its_state_through_a_reload() {
    let src = |c: &str| {
        format!(
            "bar Top {{\n  state open = false\n  text join(\"\", open) {{ color: {c}; on click {{ open = !open }} }}\n}}\n"
        )
    };
    let mut shell = boot_with(
        &[("t.strand", &src("#ff0000"))],
        Storage::none(),
        &["DP-1", "DP-2"],
    );
    let t = shell.scene.of_kind(NodeKind::Text)[1];
    shell.inst.event(t, "click", Vec::new());
    shell.flush();
    screens(&shell.rt, &shell.host, &["DP-1"]);
    shell.flush();
    assert_eq!(shell.scene.texts(), ["false"]);
    shell.reload(&[("t.strand", &src("#00ff00"))]);
    screens(&shell.rt, &shell.host, &["DP-1", "DP-2"]);
    shell.flush();
    assert_eq!(shell.scene.texts(), ["false", "true"]);
}

/// (audit-reload-closed-state) A cell waiting for a parked bar outlives
/// the reload after the one that kept it: each reload moves it to its
/// own root.
#[test]
fn a_parked_bar_keeps_its_state_through_two_reloads() {
    let src = |c: &str| {
        format!(
            "bar Top {{\n  state open = false\n  text join(\"\", open) {{ color: {c}; on click {{ open = !open }} }}\n}}\n"
        )
    };
    let mut shell = boot_with(
        &[("t.strand", &src("#ff0000"))],
        Storage::none(),
        &["DP-1", "DP-2"],
    );
    let t = shell.scene.of_kind(NodeKind::Text)[1];
    shell.inst.event(t, "click", Vec::new());
    shell.flush();
    screens(&shell.rt, &shell.host, &["DP-1"]);
    shell.flush();
    shell.reload(&[("t.strand", &src("#00ff00"))]);
    shell.reload(&[("t.strand", &src("#0000ff"))]);
    screens(&shell.rt, &shell.host, &["DP-1", "DP-2"]);
    shell.flush();
    assert_eq!(shell.scene.texts(), ["false", "true"]);
}

/// (audit-reload-parked) A bar its own `screens:` pick parked, which a
/// reload's program picks again, is created anew with all its props
/// (render removed it at park) and opens: its `on show` runs.
#[test]
fn a_bar_parked_by_its_pick_comes_back_on_a_reload() {
    let src = |pick: &str| {
        format!(
            "state only = false\nstate shows = 0\nbar Top {{\n  screens: {pick}\n  on show {{ shows += 1 }}\n  text \"x\" {{ on click {{ only = true }} }}\n}}\n"
        )
    };
    let a = src("only ? [\"DP-1\"] : [\"DP-1\", \"DP-2\"]");
    let mut shell = boot_with(&[("t.strand", &a)], Storage::none(), &["DP-1", "DP-2"]);
    assert_eq!(shell.scene.of_kind(NodeKind::Bar).len(), 2);
    let t = shell.scene.of_kind(NodeKind::Text)[0];
    assert!(shell.inst.event(t, "click", Vec::new()));
    shell.flush();
    assert_eq!(shell.scene.of_kind(NodeKind::Bar).len(), 1);
    assert_eq!(shell.value("t", "shows"), Value::int(2));
    let (_, ops) = shell.reload(&[("t.strand", &src("[\"DP-1\", \"DP-2\"]"))]);
    assert_eq!(shell.scene.of_kind(NodeKind::Bar).len(), 2, "{ops:#?}");
    assert_eq!(shell.scene.texts(), ["x", "x"]);
    assert!(
        ops.iter().any(|op| matches!(
            op,
            SceneOp::Create {
                kind: NodeKind::Bar,
                ..
            }
        )),
        "{ops:#?}"
    );
    shell.flush();
    assert_eq!(
        shell.value("t", "shows"),
        Value::int(3),
        "the bar opened again"
    );
}

/// While a lock is shown, an edit to it waits for the unlock.
#[test]
fn a_lock_edit_is_deferred_while_shown() {
    let src = |s: &str| format!("lock L {{ on key(k) {{ auth.submit(k.name) }}; text \"{s}\" }}\n");
    let mut shell = boot(&[("t.strand", &src("a"))]);
    assert!(shell.inst.lock_shown());
    let build = compile(Some(&shell.build), &[("t.strand", &src("b"))]);
    let report = shell.inst.reload(&build);
    assert_eq!(report.classes, [EditClass::LockDeferred]);
    shell.flush();
    assert_eq!(shell.scene.texts(), ["a"]);
}

/// A hard reload while a lock is shown tears nothing down: the lock
/// keeps its node and state, and the reload waits for the unlock.
#[test]
fn a_hard_reload_is_deferred_while_a_lock_is_shown() {
    let src = "lock L {\n  state n = 0\n  on click { n += 1 }\n  on key(k) { auth.submit(k.name) }\n  text join(\"\", n)\n}\n";
    let mut shell = boot(&[("t.strand", src)]);
    assert!(shell.inst.lock_shown());
    let lock = shell.scene.of_kind(NodeKind::Lock)[0];
    shell.inst.event(lock, "click", Vec::new());
    shell.flush();
    assert_eq!(shell.scene.texts(), ["1"]);
    let build = compile(Some(&shell.build), &[("t.strand", src)]);
    let report = shell.inst.reload_hard(&build);
    assert_eq!(report.classes, [EditClass::LockDeferred]);
    shell.flush();
    assert_eq!(shell.scene.of_kind(NodeKind::Lock), [lock]);
    assert_eq!(shell.scene.texts(), ["1"]);
}

/// `strand reload --hard` drops non-persisted state and recreates every
/// surface.
#[test]
fn a_hard_reload_drops_state_and_recreates_surfaces() {
    let mut shell = boot(&[("bar.strand", CLOCK)]);
    let bar = shell.scene.of_kind(NodeKind::Bar)[0];
    shell.inst.set_value("bar", "n", Value::int(4)).unwrap();
    shell.flush();
    let theme = shell.inst.theme().unwrap();
    let build = compile(Some(&shell.build), &[("bar.strand", CLOCK)]);
    let report = shell.inst.reload_hard(&build);
    assert_eq!(report.classes, [EditClass::Hard]);
    // The theme host (its quantiser, its palette writer) is kept: a
    // wallpaper being quantised is not started again.
    assert!(std::rc::Rc::ptr_eq(&theme, &shell.inst.theme().unwrap()));
    drop(theme);
    shell.flush();
    assert_eq!(shell.value("bar", "n"), Value::int(0));
    assert_ne!(shell.scene.of_kind(NodeKind::Bar), [bar]);
    shell.assert_cold_boot(&[("bar.strand", CLOCK)]);
}

/// A persisted cell is handed over: its value is kept and its file
/// still written by the new program's cell.
#[test]
fn persisted_cells_are_kept() {
    let dir = std::env::temp_dir().join(format!("strand-reload-persist-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let src = |d: i64, c: &str| {
        format!("state a = {d} persist\nbar Top {{ text join(\"\", a) {{ color: {c} }} }}\n")
    };
    let storage = Storage::in_dirs(dir.join("state"), dir.join("config"));
    let mut shell = boot_with(&[("t.strand", &src(1, "#ff0000"))], storage, &["DP-1"]);
    shell.inst.set_value("t", "a", Value::int(5)).unwrap();
    shell.flush();
    let (report, _) = shell.reload(&[("t.strand", &src(1, "#00ff00"))]);
    assert_eq!(shell.value("t", "a"), Value::int(5));
    assert!(report.reset.is_empty(), "{report:?}");
    let (report, _) = shell.reload(&[("t.strand", &src(2, "#00ff00"))]);
    assert_eq!(shell.value("t", "a"), Value::int(5));
    assert_eq!(report.notices, ["t.a: kept 5 (default changed) [reset]"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The design's shells survive a chain of reloads into one another
/// without a mirror inconsistency, and each lands on a cold boot's scene.
#[test]
fn reloads_land_on_a_cold_boot() {
    let steps: [&str; 4] = [
        CLOCK,
        "bar Top { row { text \"x\"; box {} } }\n",
        "bar Top { col { box {}; text \"x\" } }\npanel P { text \"p\" }\n",
        CLOCK,
    ];
    let mut shell = boot(&[("bar.strand", steps[0])]);
    for s in &steps[1..] {
        shell.reload(&[("bar.strand", s)]);
        shell.assert_cold_boot(&[("bar.strand", s)]);
    }
    let _ = Schema::builtin();
    let _ = PropValue::Unset;
}

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path).unwrap()
}

/// The design's desktop on the mock: two monitors, workspaces, a window,
/// a battery, a sink, two notifications.
fn desktop(rt: &Runtime, host: &SchemaHost) {
    screens(rt, host, &["DP-1", "HDMI-A-1"]);
    let ws = |id: i64, screen: &str, focused: bool| {
        host.record(
            "Workspace",
            &[
                ("id", Value::int(id)),
                ("name", Value::text(id.to_string())),
                ("screen", Value::text(screen)),
                ("focused", Value::Bool(focused)),
                ("occupied", Value::Bool(true)),
            ],
        )
    };
    host.set(
        rt,
        "workspaces.all",
        Value::list(vec![
            ws(1, "DP-1", true),
            ws(2, "DP-1", false),
            ws(3, "HDMI-A-1", false),
        ]),
    )
    .unwrap();
    host.set(rt, "battery.present", Value::Bool(true)).unwrap();
    host.set(rt, "battery.percent", Value::float(0.42)).unwrap();
    let n = |id: i64, summary: &str| {
        let app = host.record("NotificationApp", &[("name", Value::text("Mail"))]);
        host.record(
            "Notification",
            &[
                ("id", Value::int(id)),
                ("app", app),
                ("summary", Value::text(summary)),
                ("urgency", host.variant("Urgency", "normal")),
            ],
        )
    };
    host.set(
        rt,
        "notifications.popups",
        Value::list(vec![n(1, "a"), n(2, "b")]),
    )
    .unwrap();
}

/// A small deterministic generator (xorshift).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// One random edit of `text`: a line deleted, duplicated or swapped
/// with the next, a number or a colour changed.
fn mutate(text: &str, rng: &mut Rng) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let i = rng.below(lines.len());
    match rng.below(5) {
        0 => {
            lines.remove(i);
        }
        1 => {
            let l = lines[i].clone();
            lines.insert(i, l);
        }
        2 if i + 1 < lines.len() => lines.swap(i, i + 1),
        3 => {
            let digits: Vec<usize> = lines[i]
                .char_indices()
                .filter(|(_, c)| c.is_ascii_digit())
                .map(|(k, _)| k)
                .collect();
            if !digits.is_empty() {
                let k = digits[rng.below(digits.len())];
                let d = (b'0' + rng.below(10) as u8) as char;
                lines[i].replace_range(k..k + 1, &d.to_string());
            }
        }
        _ => {
            if let Some(k) = lines[i].find('#') {
                let hex = "0123456789abcdef";
                let end = (k + 7).min(lines[i].len());
                if lines[i][k + 1..end].chars().all(|c| c.is_ascii_hexdigit()) {
                    let c: String = (0..end - k - 1)
                        .map(|_| hex.as_bytes()[rng.below(16)] as char)
                        .collect();
                    lines[i].replace_range(k + 1..end, &c);
                }
            }
        }
    }
    lines.join("\n") + "\n"
}

fn as_refs(f: &[(String, String)]) -> Vec<(&str, &str)> {
    f.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect()
}

/// Random edits of the design's shells, each committed live: the mirror
/// never sees an inconsistent diff, nothing panics, and every reload
/// lands on the scene and tokens a cold boot of the same files shows.
#[test]
fn random_edits_land_on_a_cold_boot() {
    let names = [
        "theme.strand",
        "bar.strand",
        "launcher.strand",
        "toasts.strand",
        "osd.strand",
    ];
    let mut files: Vec<(String, String)> =
        names.iter().map(|n| (n.to_string(), fixture(n))).collect();
    let refs = |f: &[(String, String)]| -> Vec<(String, String)> { f.to_vec() };
    let mut shell = boot_on(&as_refs(&files), Storage::none(), desktop);
    let mut rng = Rng(0x5eed_1234_abcd_ef01);
    let iterations = std::env::var("STRAND_RELOAD_FUZZ")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150);
    let mut committed = 0;
    for _ in 0..iterations {
        let mut next = refs(&files);
        let f = rng.below(next.len());
        next[f].1 = mutate(&next[f].1, &mut rng);
        let mut map = SourceMap::new();
        for (n, t) in &next {
            map.add(n.as_str(), t.clone());
        }
        let Ok(build) = Build::compile(Some(&shell.build), map) else {
            continue;
        };
        shell.inst.reload(&build);
        shell.build = build;
        shell.flush();
        // No blank frame: the bars are still there.
        assert!(!shell.scene.roots().is_empty(), "a blank frame");
        files = next;
        committed += 1;
        shell.assert_cold_boot_on(&as_refs(&files), desktop);
    }
    eprintln!("{committed} of {iterations} random edits committed");
    assert!(
        committed > iterations / 10,
        "only {committed} edits compiled"
    );
}

/// A runtime fault freezes its component outlined in red; the fixing
/// reload takes the outline off and runs the new code.
#[test]
fn a_fault_outlines_its_component_until_the_fixing_reload() {
    let src = |d: &str| {
        format!(
            "state zero = 0\ncomponent Faulty() {{\n  row {{ text pct(10 / {d}) }}\n}}\nbar B {{ text \"ok\"; Faulty }}\n"
        )
    };
    let build = compile(None, &[("t.strand", &src("zero"))]);
    let rt = Runtime::new();
    let host = Rc::new(SchemaHost::mock(&rt, &build.program.types));
    screens(&rt, &host, &["DP-1"]);
    let inst = Instance::from_build(&rt, &build, host.clone(), Storage::none());
    let mut shell = Shell {
        rt,
        host,
        inst,
        scene: SceneMirror::new(),
        build,
        now: 0.0,
    };
    let u = shell.flush();
    assert_eq!(u.errors.len(), 1, "{:?}", u.errors);
    assert!(shell.inst.freeze(&u.errors[0]));
    shell.flush();
    let row = shell.scene.of_kind(NodeKind::Row)[0];
    assert_eq!(shell.inst.outlined(), [row]);
    assert!(matches!(
        shell.scene.prop(row, Prop::Border),
        Some(PropValue::Border(b)) if b.width == 2.0
    ));
    let ok = shell.scene.find_text("ok").unwrap();
    assert_eq!(
        shell.scene.prop(ok, Prop::Border),
        None,
        "only the component"
    );
    let (_, _) = shell.reload(&[("t.strand", &src("2"))]);
    assert_eq!(shell.scene.prop(row, Prop::Border), None);
    assert!(shell.scene.find_text("500%").is_some());
}

/// Nodes made outside the program (the overlay) stay as they are across
/// reloads, hard ones included.
#[test]
fn external_nodes_survive_reloads() {
    let mut shell = boot(&[("bar.strand", CLOCK)]);
    let panel = shell.inst.external_create(NodeKind::Panel, None, 0);
    let text = shell.inst.external_create(NodeKind::Text, Some(panel), 0);
    shell.inst.external_set(
        text,
        Prop::Text,
        PropValue::Text("bar.strand:3: oops".into()),
    );
    shell.flush();
    assert!(shell.inst.is_external(text));
    let edited = CLOCK.replace("#ff0000", "#00ff00");
    let (_, ops) = shell.reload(&[("bar.strand", &edited)]);
    assert!(
        ops.iter()
            .all(|o| !matches!(o, SceneOp::Remove { id, .. } if *id == panel))
    );
    assert_eq!(shell.scene.find_text("bar.strand:3: oops"), Some(text));
    let build = compile(Some(&shell.build), &[("bar.strand", CLOCK)]);
    shell.inst.reload_hard(&build);
    shell.flush();
    assert_eq!(shell.scene.find_text("bar.strand:3: oops"), Some(text));
    shell.inst.external_remove(panel);
    shell.flush();
    assert_eq!(shell.scene.find_text("bar.strand:3: oops"), None);
    assert_eq!(
        shell.scene.of_kind(NodeKind::Panel),
        Vec::<strand_scene::NodeId>::new()
    );
}

/// A custom service whose declaration changed is reported (only it
/// restarts; the rest of the shell, and its state, stay).
#[test]
fn a_changed_service_declaration_restarts_only_it() {
    let src = |field: &str| {
        format!(
            "service ppd from dbus system \"net.hadess.PowerProfiles\" {{ {field}: text rw = ActiveProfile }}\nstate n = 0\nbar Top {{ text join(\" \", ppd.{field} ?? \"\", n) }}\n"
        )
    };
    let mut shell = boot(&[("t.strand", &src("profile"))]);
    shell.inst.set_value("t", "n", Value::int(3)).unwrap();
    shell.flush();
    let (report, _) = shell.reload(&[("t.strand", &src("mode"))]);
    assert!(report.classes.contains(&EditClass::Service), "{report:?}");
    assert_eq!(shell.value("t", "n"), Value::int(3));
    let (report, _) = shell.reload(&[("t.strand", &src("mode").replace("= 0", "= 0 "))]);
    assert!(!report.classes.contains(&EditClass::Service), "{report:?}");
    // Its declaration deleted: the service stops, its fields gone.
    use strand_compiler::vm::host::ServiceHost;
    assert!(shell.host.read(&shell.rt, "ppd", "mode").is_ok());
    let (report, _) =
        shell.reload(&[("t.strand", "state n = 0\nbar Top { text join(\" \", n) }\n")]);
    assert!(report.classes.contains(&EditClass::Service), "{report:?}");
    assert!(shell.host.read(&shell.rt, "ppd", "mode").is_err());
    assert_eq!(shell.value("t", "n"), Value::int(3));
}

/// A reload that renumbers the enums a kept custom service's fields
/// name (types declared before it, then removed) re-types it: its value
/// is of the new program's enum, with no `service` edit reported.
#[test]
fn a_kept_service_is_retyped_when_its_enum_moves() {
    use strand_compiler::vm::host::ServiceHost;
    let src = |extra: &str| {
        format!(
            "{extra}enum Mode {{ slow, fast }}\nservice m from dbus system \"x.Mode\" {{ mode: Mode = Mode }}\nbar Top {{ text m.mode == fast ? \"f\" : \"s\" }}\n"
        )
    };
    let mut shell = boot(&[("t.strand", &src(""))]);
    for extra in ["enum Aaa { a }\nenum Bbb { b }\n", ""] {
        let (report, _) = shell.reload(&[("t.strand", &src(extra))]);
        assert!(!report.classes.contains(&EditClass::Service), "{report:?}");
        let mode = shell.build.program.types.find_enum("Mode").unwrap();
        assert_eq!(
            shell.host.read(&shell.rt, "m", "mode").unwrap(),
            Value::Enum(mode, 0),
            "after {extra:?}"
        );
    }
}

/// A 2,000-row keyed list survives a prop edit of its item template:
/// every row kept (no create, no remove), each patched once.
#[test]
fn a_long_list_is_patched_in_place() {
    let src = |o: &str| {
        let mut s = String::from("type Row { id: int; label: text }\nstate rows: [Row] key id = [");
        for i in 0..2000 {
            s.push_str(&format!("Row(id: {i}, label: \"r{i}\"), "));
        }
        s.push_str(&format!(
            "]\nbar B {{ col {{ for r in rows {{ text r.label {{ opacity: {o} }} }} }} }}\n"
        ));
        s
    };
    let mut shell = boot(&[("t.strand", &src("0.5"))]);
    let before = shell.scene.walk();
    let (report, ops) = shell.reload(&[("t.strand", &src("0.75"))]);
    assert_eq!(report.classes, [EditClass::Prop], "{report:?}");
    assert_eq!((creates(&ops), removes(&ops)), (0, 0));
    assert_eq!(ops.len(), 2000);
    assert_eq!(shell.scene.walk(), before);
}

/// One `export state` of the state fuzzer's model.
#[derive(Clone, Debug, PartialEq)]
struct FuzzCell {
    name: String,
    text: bool,
    default: i64,
}

impl FuzzCell {
    fn default_value(&self) -> Value {
        if self.text {
            Value::text(format!("s{}", self.default))
        } else {
            Value::int(self.default)
        }
    }
}

fn fuzz_cells_src(cells: &[FuzzCell]) -> String {
    cells
        .iter()
        .map(|c| match c.text {
            true => format!("export state {} = \"s{}\"\n", c.name, c.default),
            false => format!("export state {} = {}\n", c.name, c.default),
        })
        .collect()
}

fn fuzz_bar_src(cells: &[FuzzCell]) -> String {
    let names: Vec<String> = cells.iter().map(|c| format!("cells.{}", c.name)).collect();
    format!("bar Top {{\n  text join(\" \", {})\n}}\n", names.join(", "))
}

/// design.md, "How reload is tested": random state written before each
/// random edit (defaults changed, cells renamed across both files,
/// retyped, moved, broken saves, renames saved one file at a time),
/// routed through the loader so broken and partial saves are held back
/// and land with the fix. After every commit each cell holds exactly
/// what the table says: kept; the new default where it still held the
/// old one; reset when renamed or retyped. No surface leaks, nothing is
/// ever blank.
#[test]
fn random_state_edits_follow_the_table() {
    use strand_compiler::reconcile::loader::Loader;
    let dir = std::env::temp_dir().join(format!("strand-state-fuzz-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (cells_path, bar_path) = (dir.join("cells.strand"), dir.join("bar.strand"));
    let pool = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let mut model: Vec<FuzzCell> = (0..4)
        .map(|i| FuzzCell {
            name: pool[i].to_string(),
            text: i % 2 == 1,
            default: i as i64,
        })
        .collect();
    std::fs::write(&cells_path, fuzz_cells_src(&model)).unwrap();
    std::fs::write(&bar_path, fuzz_bar_src(&model)).unwrap();
    let mut loader = Loader::new(&dir, Schema::builtin().clone(), None);
    let build = loader.boot().build.expect("the first config compiles");
    let rt = Runtime::new();
    let host = Rc::new(SchemaHost::mock(&rt, &build.program.types));
    screens(&rt, &host, &["DP-1"]);
    let inst = Instance::from_build(&rt, &build, host.clone(), Storage::none());
    let mut shell = Shell {
        rt,
        host,
        inst,
        scene: SceneMirror::new(),
        build,
        now: 0.0,
    };
    shell.flush();
    let mut rng = Rng(0x0dd_ba11_cafe_f00d);
    let iterations = std::env::var("STRAND_STATE_FUZZ")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(120);
    let (mut committed, mut held, mut resets) = (0, 0, 0);
    for round in 0..iterations {
        // Random state.
        for _ in 0..1 + rng.below(3) {
            let c = &model[rng.below(model.len())];
            let v = match c.text {
                true => Value::text(format!("s{}", rng.below(6))),
                false => Value::int(rng.below(6) as i64),
            };
            shell.inst.set_value("cells", &c.name, v).unwrap();
        }
        shell.flush();
        let before: Vec<Value> = model
            .iter()
            .map(|c| shell.value("cells", &c.name))
            .collect();
        // A random edit of the model.
        let mut next = model.clone();
        let i = rng.below(next.len());
        let mut partial = false;
        let mut broken = false;
        match rng.below(6) {
            0 => next[i].default = rng.below(6) as i64,
            1 | 2 => {
                let free: Vec<&str> = pool
                    .iter()
                    .copied()
                    .filter(|n| !next.iter().any(|c| c.name == *n))
                    .collect();
                next[i].name = free[rng.below(free.len())].to_string();
                partial = rng.below(2) == 0;
            }
            3 => {
                next[i].text = !next[i].text;
                next[i].default = rng.below(6) as i64;
            }
            4 => {
                let j = rng.below(next.len());
                next.swap(i, j);
            }
            _ => broken = true,
        }
        if !broken && next == model {
            continue;
        }
        let outcome = if broken {
            std::fs::write(&cells_path, fuzz_cells_src(&model) + "export state = \n").unwrap();
            loader.changed([(cells_path.clone(), true)])
        } else if partial {
            // The rename saved in cells.strand alone breaks bar.strand:
            // held back; the second file's save lands both.
            std::fs::write(&cells_path, fuzz_cells_src(&next)).unwrap();
            let first = loader.changed([(cells_path.clone(), true)]);
            assert!(
                first.build.is_none(),
                "round {round}: a partial rename committed"
            );
            assert_eq!(first.held, std::slice::from_ref(&cells_path));
            held += 1;
            std::fs::write(&bar_path, fuzz_bar_src(&next)).unwrap();
            loader.changed([(bar_path.clone(), true)])
        } else {
            std::fs::write(&cells_path, fuzz_cells_src(&next)).unwrap();
            std::fs::write(&bar_path, fuzz_bar_src(&next)).unwrap();
            loader.changed([(cells_path.clone(), true), (bar_path.clone(), true)])
        };
        let Some(build) = outcome.build else {
            assert!(
                broken || outcome.committed.is_empty(),
                "round {round}: {:?}",
                outcome.diagnostics
            );
            assert!(broken, "round {round}: nothing committed");
            held += 1;
            // Held back: the running shell and its state are untouched.
            for (c, v) in model.iter().zip(&before) {
                assert_eq!(&shell.value("cells", &c.name), v, "round {round}");
            }
            // The fix (the model as it was) lands, changing nothing.
            std::fs::write(&cells_path, fuzz_cells_src(&model)).unwrap();
            let fixed = loader.changed([(cells_path.clone(), true)]);
            assert!(fixed.diagnostics.is_empty(), "round {round}");
            assert!(fixed.held.is_empty(), "round {round}");
            if let Some(b) = fixed.build {
                shell.inst.reload(&b);
                shell.build = b;
                shell.flush();
            }
            continue;
        };
        let report = shell.inst.reload(&build);
        shell.build = build;
        let u = shell.flush();
        assert!(u.errors.is_empty(), "round {round}: {:?}", u.errors);
        committed += 1;
        // The table.
        for c in &next {
            let old = model
                .iter()
                .position(|o| o.name == c.name && o.text == c.text);
            let want = match old {
                Some(k) if model[k].default == c.default => before[k].clone(),
                Some(k) if before[k] == model[k].default_value() => c.default_value(),
                Some(k) => before[k].clone(),
                None => {
                    resets += 1;
                    c.default_value()
                }
            };
            assert_eq!(
                shell.value("cells", &c.name),
                want,
                "round {round}: `{}` after {model:?} -> {next:?}\n{report:?}",
                c.name
            );
        }
        if next
            .iter()
            .any(|c| !model.iter().any(|o| o.name == c.name && o.text == c.text))
        {
            assert!(!report.reset.is_empty(), "round {round}: {report:?}");
        }
        // One bar, nothing leaked, never blank.
        assert_eq!(shell.scene.roots().len(), 1, "round {round}");
        assert_eq!(shell.scene.of_kind(NodeKind::Bar).len(), 1, "round {round}");
        model = next;
    }
    eprintln!("{committed} committed, {held} held back, {resets} cells reset");
    assert!(committed > iterations / 3 && held > 0 && resets > 0);
    let _ = std::fs::remove_dir_all(dir);
}

/// A popup's content is unmounted when it closes, its components' cells
/// kept and bound again when it opens (instantiate.rs,
/// `popup_content_unmounts_when_closed_and_keeps_its_state`): a reload
/// with it open again takes those cells over like any others.
#[test]
fn a_reopened_popup_keeps_its_state_across_a_reload() {
    let src = "export state p = false\ncomponent Cal {\n  state month = 1\n  text join(\" \", \"M\", month)\n  box { on click { month += 1 } }\n}\nbar B { popup { open: <-> p; Cal } }\n";
    let mut shell = boot(&[("cal.strand", src)]);
    shell.inst.set("cal.p", Value::Bool(true)).unwrap();
    shell.flush();
    let inc = shell.scene.of_kind(NodeKind::Box)[0];
    assert!(shell.inst.event(inc, "click", Vec::new()));
    shell.flush();
    shell.inst.set("cal.p", Value::Bool(false)).unwrap();
    shell.flush();
    assert!(shell.scene.texts().is_empty());
    shell.inst.set("cal.p", Value::Bool(true)).unwrap();
    shell.flush();
    assert_eq!(shell.scene.texts(), ["M 2"]);
    let edited = src.replace("\"M\"", "\"Month\"");
    let (report, _) = shell.reload(&[("cal.strand", &edited)]);
    assert_eq!(shell.scene.texts(), ["Month 2"], "{report:?}");
    // Closed and opened again after the reload: still kept.
    shell.inst.set("cal.p", Value::Bool(false)).unwrap();
    shell.flush();
    shell.inst.set("cal.p", Value::Bool(true)).unwrap();
    shell.flush();
    assert_eq!(shell.scene.texts(), ["Month 2"]);
}

const CLOSED_CAL: &str = "export state p = false\ncomponent Cal {\n  state month = 1\n  text join(\" \", \"M\", month)\n  box { on click { month += 1 } }\n}\nbar B { popup { open: <-> p; Cal } }\n";

/// Boot [`CLOSED_CAL`], open the popup, advance the month to 2 and close
/// it again.
fn closed_cal_at_month_two() -> Shell {
    let mut shell = boot(&[("cal.strand", CLOSED_CAL)]);
    shell.inst.set("cal.p", Value::Bool(true)).unwrap();
    shell.flush();
    let inc = shell.scene.of_kind(NodeKind::Box)[0];
    assert!(shell.inst.event(inc, "click", Vec::new()));
    shell.flush();
    shell.inst.set("cal.p", Value::Bool(false)).unwrap();
    shell.flush();
    assert!(shell.scene.texts().is_empty());
    shell
}

/// (audit-reload-closed-state) A reload while a popup is closed keeps
/// the `state`s its content kept on closing: they wait for it to open,
/// through later reloads too.
#[test]
fn a_closed_popup_keeps_its_state_across_a_reload() {
    let mut shell = closed_cal_at_month_two();
    let edited = CLOSED_CAL.replace("\"M\"", "\"Month\"");
    let (report, _) = shell.reload(&[("cal.strand", &edited)]);
    assert!(report.reset.is_empty(), "{report:?}");
    let again = edited.replace("\"Month\"", "\"Mo\"");
    shell.reload(&[("cal.strand", &again)]);
    shell.inst.set("cal.p", Value::Bool(true)).unwrap();
    let u = shell.flush();
    assert_eq!(shell.scene.texts(), ["Mo 2"], "{report:?}");
    assert!(u.notices.is_empty(), "{:?}", u.notices);
}

/// (audit-reload-closed-state) A closed popup's kept `state` whose type
/// changed, or that `@reset` names, starts from its default when the
/// popup opens, and that tick's notices say it was reset.
#[test]
fn a_closed_popups_retyped_or_reset_state_resets_with_a_notice() {
    for (edit, why, text) in [
        (
            CLOSED_CAL.replace("state month = 1", "state month = 1.0"),
            "type changed",
            "M 1",
        ),
        (
            CLOSED_CAL.replace("state month = 1", "@reset state month = 1"),
            "@reset",
            "M 1",
        ),
    ] {
        let mut shell = closed_cal_at_month_two();
        let (report, _) = shell.reload(&[("cal.strand", &edit)]);
        assert!(report.reset.is_empty(), "{report:?}");
        shell.inst.set("cal.p", Value::Bool(true)).unwrap();
        let u = shell.flush();
        assert_eq!(shell.scene.texts(), [text]);
        assert!(
            u.notices
                .iter()
                .any(|n| n.contains("month: reset (") && n.contains(why)),
            "{:?}",
            u.notices
        );
    }
}

/// (audit-reload-closed-state) The cells kept for a closed popup go when
/// a reload removes the surface it is in: the surface added back starts
/// from its defaults.
#[test]
fn a_closed_popups_kept_state_goes_with_its_surface() {
    let mut shell = closed_cal_at_month_two();
    let without = CLOSED_CAL.replace("bar B { popup { open: <-> p; Cal } }\n", "");
    shell.reload(&[("cal.strand", &without)]);
    shell.reload(&[("cal.strand", CLOSED_CAL)]);
    shell.inst.set("cal.p", Value::Bool(true)).unwrap();
    shell.flush();
    assert_eq!(shell.scene.texts(), ["M 1"]);
}

/// (audit-popup-row-cells) A reload while a popup is closed keeps its
/// `for` rows' states waiting for it to open; a row whose key then
/// leaves the data loses them at the popup's next close, as one whose key
/// leaves without a reload does, while a row whose key stayed keeps its
/// own.
#[test]
fn a_closed_popups_waiting_rows_whose_key_left_free_their_cells() {
    let src = "export state p = false\n\
               export state ks = [1, 2]\n\
               component Row {\n\
                 state taps = 0\n\
                 text join(\" \", \"row\", taps)\n\
                 box { on click { taps += 1 } }\n\
               }\n\
               bar B { popup { open: <-> p; for k in ks key k { Row } } }\n";
    let mut shell = boot(&[("rows.strand", src)]);
    let open = |shell: &mut Shell, on: bool| {
        shell.inst.set("rows.p", Value::Bool(on)).unwrap();
        shell.flush();
    };
    let keys = |shell: &mut Shell, ks: &[i64]| {
        let ks = ks.iter().map(|&k| Value::int(k)).collect();
        shell.inst.set("rows.ks", Value::list(ks)).unwrap();
        shell.flush();
    };
    // Row 1 tapped once, row 2 twice.
    open(&mut shell, true);
    let taps = shell.scene.of_kind(NodeKind::Box);
    for (b, n) in taps.into_iter().zip([1, 2]) {
        for _ in 0..n {
            assert!(shell.inst.event(b, "click", Vec::new()));
            shell.flush();
        }
    }
    assert_eq!(shell.scene.texts(), ["row 1", "row 2"]);
    open(&mut shell, false);

    let edited = src.replace("\"row\"", "\"Row\"");
    let (report, _) = shell.reload(&[("rows.strand", &edited)]);
    assert!(report.reset.is_empty(), "{report:?}");
    // Key 1 leaves while the popup is closed; it opens and closes.
    keys(&mut shell, &[2]);
    open(&mut shell, true);
    assert_eq!(shell.scene.texts(), ["Row 2"]);
    open(&mut shell, false);
    // Key 1 comes back: its state went; key 2 kept its own.
    keys(&mut shell, &[1, 2]);
    open(&mut shell, true);
    assert_eq!(
        shell.scene.texts(),
        ["Row 0", "Row 2"],
        "a dropped key's waiting state came back"
    );
}

/// (M6, the review of the owner's ruling) On the schema host, a config
/// `service screens` or `service system` shadows the builtin for the
/// config's reads only: the bars still mount on the builtin `screens`
/// and the built-in palette reads the builtin `system` (boot asserts no
/// runtime error). A reload that drops the declaration stops it, and the
/// builtin of that name is back.
#[test]
fn a_shadowing_service_leaves_the_runtimes_reads_and_stops_on_reload() {
    let shadow = "service screens from file \"/tmp/s.json\" { n: int }\n\
        service system from file \"/tmp/y.json\" { up: int }\n\
        bar B { text join(\" \", \"n\", screens.n, system.up) }\n";
    let mut shell = boot(&[("bar.strand", shadow)]);
    assert!(
        shell.scene.find_text("n 0 0").is_some(),
        "{:?}",
        shell.scene.texts()
    );
    shell.reload(&[(
        "bar.strand",
        "bar B { text join(\" \", \"n\", screens.all.len, system.dark) }\n",
    )]);
    assert!(
        shell.scene.find_text("n 1 false").is_some(),
        "{:?}",
        shell.scene.texts()
    );
}

/// (M6, spec.md 4.2) Two files' components named `Row`, each file's
/// surfaces calling their own and a third calling `b.Row`: each call
/// shows its own file's component, the two keep their state apart
/// through a reload of one of them, and the report names them `a.Row`
/// and `b.Row`.
#[test]
fn same_named_components_in_two_files_stay_apart() {
    let row = |s: &str| {
        format!(
            "component Row {{\n  state open = false\n  text open ? \"{s} open\" : \"{s}\" {{ on click {{ open = !open }} }}\n}}\n"
        )
    };
    let a = format!("{}bar A {{ Row }}\n", row("a"));
    let b = format!("{}bar B {{ Row }}\n", row("b"));
    let c = "bar C { b.Row }\n";
    let mut shell = boot(&[("a.strand", &a), ("b.strand", &b), ("c.strand", c)]);
    let t = shell.scene.find_text("a").unwrap();
    shell.inst.event(t, "click", Vec::new());
    shell.flush();
    assert!(shell.scene.find_text("a open").is_some());
    // `b`'s `Row` shown twice (in `B` and in `C`), still shut.
    let edited = b.replace("\"b\"", "\"bee\"");
    let (report, _) = shell.reload(&[("a.strand", &a), ("b.strand", &edited), ("c.strand", c)]);
    assert!(
        shell.scene.find_text("a open").is_some(),
        "a.Row's state kept"
    );
    assert!(shell.scene.find_text("bee").is_some());
    assert!(shell.scene.find_text("b").is_none());
    assert!(
        report.kept.iter().any(|k| k == "a.Row.open")
            && report.kept.iter().any(|k| k == "b.Row.open"),
        "{report:?}"
    );
}

/// (Review major 2) A name that becomes shared (another file declares a
/// `Row` and an `Item` in a reload) costs the file nobody edited
/// nothing: `a`'s `Row` keeps its persisted `open` (moved on disk from
/// `Row.open` to `a.Row.open`) and its plain `hits`, and `a`'s
/// `state sel: Item?` its value; deleting the other file again moves the
/// path back. A cold boot reads either path.
#[test]
fn a_name_becoming_shared_keeps_the_unedited_files_state() {
    let dir = std::env::temp_dir().join(format!("strand-reload-shared-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let a = "type Item { n: int }\nstate sel: Item? = null\n\
component Row {\n  state open = false persist\n  state hits = 0\n  \
text join(\"\", open ? \"a open \" : \"a shut \", hits) {\n    \
on click { open = !open; hits = hits + 1; sel = Item(n: 7) }\n  }\n}\n\
bar A { Row; text sel == null ? \"none\" : join(\"\", \"sel \", sel?.n) }\n";
    let b = "type Item { m: text }\ncomponent Row {\n  state open = true persist\n  \
text open ? \"b open\" : \"b shut\"\n}\nbar B { Row }\n";
    let storage = Storage::in_dirs(dir.join("state"), dir.join("config"));
    let store = storage.persist.clone().unwrap();
    let on_disk = |path: &str| {
        assert!(store.sync(Duration::from_secs(5)));
        store.load(path).unwrap().is_some()
    };
    // (Re-review minor 4) A reload writes nothing on the logic thread:
    // a kept cell's live value goes to its new path through its own
    // queued writes, never a synchronous move of what is on disk.
    use std::sync::atomic::{AtomicUsize, Ordering};
    let logic = std::thread::current().id();
    let sync_writes = std::sync::Arc::new(AtomicUsize::new(0));
    let seen = sync_writes.clone();
    store.on_written(move |w| {
        if std::thread::current().id() == logic && w.content.is_some() {
            seen.fetch_add(1, Ordering::SeqCst);
        }
    });
    let mut shell = boot_with(&[("a.strand", a)], storage.clone(), &["DP-1"]);
    let t = shell.scene.find_text("a shut 0").unwrap();
    shell.inst.event(t, "click", Vec::new());
    shell.flush();
    shell.at(1.0);
    assert!(on_disk("Row.open"));
    let shown = |shell: &Shell| {
        assert!(shell.scene.find_text("a open 1").is_some(), "Row's cells");
        assert!(shell.scene.find_text("sel 7").is_some(), "sel");
    };
    shown(&shell);
    // `b.strand` arrives with its own `Row` and `Item`.
    let (report, _) = shell.reload(&[("a.strand", a), ("b.strand", b)]);
    shown(&shell);
    assert!(shell.scene.find_text("b open").is_some());
    assert!(report.reset.is_empty(), "{report:?}");
    shell.at(2.0);
    assert!(on_disk("a.Row.open") && !on_disk("Row.open"));
    // And goes again.
    let (report, _) = shell.reload(&[("a.strand", a)]);
    assert_eq!(sync_writes.load(Ordering::SeqCst), 0);
    shown(&shell);
    assert!(report.reset.is_empty(), "{report:?}");
    shell.at(3.0);
    assert!(on_disk("Row.open") && !on_disk("a.Row.open"));
    drop(shell);
    // Cold boots: shared, the bare path is read (and moved) when no other
    // `Row` has an `open`; unique again, the qualified one.
    let b2 = b
        .replace("state open = true persist", "state lit = true persist")
        .replace("open ?", "lit ?");
    let shell = boot_with(
        &[("a.strand", a), ("b.strand", &b2)],
        storage.clone(),
        &["DP-1"],
    );
    assert!(shell.scene.find_text("a open 0").is_some());
    assert!(on_disk("a.Row.open") && !on_disk("Row.open"));
    drop(shell);
    let shell = boot_with(&[("a.strand", a)], storage, &["DP-1"]);
    assert!(shell.scene.find_text("a open 0").is_some());
    assert!(on_disk("Row.open") && !on_disk("a.Row.open"));
    drop(shell);
    let _ = std::fs::remove_dir_all(&dir);
}

/// (Review major 2, the other way) A component or type whose name is
/// unique, moved to another file, keeps its state as before the same-name
/// rules: its cells, and values of the type, wherever they are held.
#[test]
fn a_unique_component_or_type_moved_to_another_file_keeps_its_state() {
    let row = "type Item { n: int }\ncomponent Row {\n  state hits = 0\n  \
text join(\"\", \"hits \", hits) { on click { hits = hits + 1 } }\n}\n";
    let bar = "state sel: Item? = null\n\
bar A {\n  Row\n  text sel == null ? \"none\" : join(\"\", \"sel \", sel?.n) { on click { sel = Item(n: 7) } }\n}\n";
    let mut shell = boot(&[("a.strand", row), ("c.strand", bar)]);
    for t in ["hits 0", "none"] {
        let t = shell.scene.find_text(t).unwrap();
        shell.inst.event(t, "click", Vec::new());
        shell.flush();
    }

    let (report, _) = shell.reload(&[("b.strand", row), ("c.strand", bar)]);
    assert!(shell.scene.find_text("hits 1").is_some(), "{report:?}");
    assert!(shell.scene.find_text("sel 7").is_some(), "{report:?}");
    assert!(report.reset.is_empty(), "{report:?}");
}

/// (Re-review major 2) Moving a component by pasting it into another
/// file and then cutting it from its own keeps its state, as a move did
/// before the same-name rules: through the paste (the name now shared,
/// `a`'s calls still `a`'s) and the cut (`a`'s calls now `c`'s `Row`),
/// `open` (persisted) and `hits` survive, the persisted value follows
/// from `Row.open` to `a.Row.open` and back to `Row.open`, and no copy is
/// left behind.
#[test]
fn a_component_pasted_then_cut_keeps_its_state() {
    let dir = std::env::temp_dir().join(format!("strand-reload-paste-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let row = "component Row {\n  state open = false persist\n  state hits = 0\n  row {\n    \
text join(\"\", open ? \"open \" : \"shut \", hits) {\n      on click { open = !open; hits = hits + 1 }\n    }\n    \
for i in [1] key i {\n      state deep = 0\n      text join(\"\", \"deep \", deep) { on click { deep = deep + 1 } }\n    }\n  }\n}\n";
    let bar = "bar A { Row }\n";
    let a = format!("{row}{bar}");
    let storage = Storage::in_dirs(dir.join("state"), dir.join("config"));
    let store = storage.persist.clone().unwrap();
    let on_disk = |path: &str| {
        assert!(store.sync(Duration::from_secs(5)));
        store.load(path).unwrap().is_some()
    };
    // (Re-review minor 4) A reload writes nothing on the logic thread:
    // a kept cell's live value goes to its new path through its own
    // queued writes, never a synchronous per-instance move.
    use std::sync::atomic::{AtomicUsize, Ordering};
    let logic = std::thread::current().id();
    let sync_writes = std::sync::Arc::new(AtomicUsize::new(0));
    let seen = sync_writes.clone();
    store.on_written(move |w| {
        if std::thread::current().id() == logic && w.content.is_some() {
            seen.fetch_add(1, Ordering::SeqCst);
        }
    });
    let mut shell = boot_with(&[("a.strand", &a)], storage.clone(), &["DP-1"]);
    for t in ["shut 0", "deep 0"] {
        let t = shell.scene.find_text(t).unwrap();
        shell.inst.event(t, "click", Vec::new());
        shell.flush();
    }
    shell.at(1.0);
    assert!(on_disk("Row.open"));
    // Paste.
    let (report, _) = shell.reload(&[("a.strand", &a), ("c.strand", row)]);
    assert_eq!(sync_writes.load(Ordering::SeqCst), 0);
    assert!(shell.scene.find_text("open 1").is_some(), "{report:?}");
    assert!(
        shell.scene.find_text("deep 1").is_some(),
        "a list item's state too: {report:?}"
    );
    assert!(report.reset.is_empty(), "{report:?}");
    shell.at(2.0);
    assert!(on_disk("a.Row.open") && !on_disk("Row.open") && !on_disk("c.Row.open"));
    // Cut.
    let (report, _) = shell.reload(&[("a.strand", bar), ("c.strand", row)]);
    assert_eq!(sync_writes.load(Ordering::SeqCst), 0);
    assert!(shell.scene.find_text("open 1").is_some(), "{report:?}");
    assert!(
        shell.scene.find_text("deep 1").is_some(),
        "a list item's state too: {report:?}"
    );
    assert!(report.reset.is_empty(), "{report:?}");
    shell.at(3.0);
    assert!(on_disk("Row.open") && !on_disk("a.Row.open") && !on_disk("c.Row.open"));
    // Still live, and what a cold boot reads.
    let t = shell.scene.find_text("open 1").unwrap();
    shell.inst.event(t, "click", Vec::new());
    shell.flush();
    assert!(shell.scene.find_text("shut 2").is_some());
    let t = shell.scene.find_text("shut 2").unwrap();
    shell.inst.event(t, "click", Vec::new());
    shell.flush();
    shell.at(4.0);
    drop(shell);
    let shell = boot_with(&[("a.strand", bar), ("c.strand", row)], storage, &["DP-1"]);
    assert!(shell.scene.find_text("open 0").is_some());
    assert!(on_disk("Row.open") && !on_disk("a.Row.open") && !on_disk("c.Row.open"));
    drop(shell);
    let _ = std::fs::remove_dir_all(&dir);
}

/// (Re-review minor 3) A settings file's field of a unique enum keeps
/// its value when the enum moves to another file, with no "type
/// changed" notice; a reload after that keeps it too.
#[test]
fn a_settings_field_of_a_moved_enum_keeps_its_value() {
    let dir = std::env::temp_dir().join(format!("strand-reload-settings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("config")).unwrap();
    std::fs::write(dir.join("config/prefs.toml"), "look = \"dark\"\n").unwrap();
    let kind = "enum Look { light, dark }\n";
    let bar = "state prefs from \"prefs.toml\" { look: Look = light }\n\
bar A { text prefs.look == dark ? \"dark\" : \"light\" }\n";
    let storage = Storage::in_dirs(dir.join("state"), dir.join("config"));
    let a = format!("{kind}{bar}");
    let mut shell = boot_with(&[("a.strand", &a)], storage, &["DP-1"]);
    assert!(shell.scene.find_text("dark").is_some());
    for files in [
        vec![("a.strand", bar), ("b.strand", kind)],
        vec![("a.strand", bar), ("b.strand", kind)],
        vec![("a.strand", a.as_str())],
    ] {
        let build = compile(Some(&shell.build), &files);
        let report = shell.inst.reload(&build);
        shell.build = build;
        let mut diags = shell.flush().diagnostics;
        diags.extend(shell.at(shell.now + 0.1).diagnostics);
        assert!(shell.scene.find_text("dark").is_some(), "{report:?}");
        assert!(
            diags
                .iter()
                .all(|d| !format!("{d:?}").contains("TypeChanged")),
            "{diags:?}"
        );
        assert!(
            report.notices.iter().all(|n| !n.contains("type")) && report.reset.is_empty(),
            "{report:?}"
        );
    }
    drop(shell);
    let _ = std::fs::remove_dir_all(&dir);
}

/// (Re-review minor 5) A cold boot that moves a persisted value back
/// to its bare path (`a.Row.open`, from while the name was shared, to
/// `Row.open`) removes an older copy at the bare path when the newer
/// value is the default, so the older one never comes back.
#[test]
fn a_newer_default_value_replaces_an_older_copy_on_a_cold_boot() {
    let dir = std::env::temp_dir().join(format!("strand-reload-older-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let row = |s: &str| {
        format!(
            "component Row {{\n  state open = false persist\n  \
text open ? \"{s} open\" : \"{s} shut\" {{ on click {{ open = !open }} }}\n}}\n"
        )
    };
    let a = format!("{}bar A {{ Row }}\n", row("a"));
    let b = format!("{}bar B {{ Row }}\n", row("b"));
    let storage = Storage::in_dirs(dir.join("state"), dir.join("config"));
    let store = storage.persist.clone().unwrap();
    let click = |shell: &mut Shell, t: &str| {
        let n = shell.scene.find_text(t).unwrap();
        shell.inst.event(n, "click", Vec::new());
        shell.flush();
    };
    // Unique: `Row.open` is true.
    let mut shell = boot_with(&[("a.strand", &a)], storage.clone(), &["DP-1"]);
    click(&mut shell, "a shut");
    shell.at(1.0);
    drop(shell);
    // Shared, with `b`'s `Row` also having an `open`: the bare copy is
    // not moved (it could be `b`'s), and `a.Row.open` is written back to
    // its default.
    let mut shell = boot_with(
        &[("a.strand", &a), ("b.strand", &b)],
        storage.clone(),
        &["DP-1"],
    );
    click(&mut shell, "a shut");
    shell.at(1.0);
    click(&mut shell, "a open");
    shell.at(2.0);
    drop(shell);
    assert!(store.sync(Duration::from_secs(5)));
    assert!(store.load("Row.open").unwrap().is_some());
    assert!(store.load("a.Row.open").unwrap().is_some());
    // Unique again: the newer value (the default) stands.
    let shell = boot_with(&[("a.strand", &a)], storage, &["DP-1"]);
    assert!(
        shell.scene.find_text("a shut").is_some(),
        "{}",
        shell.scene.render()
    );
    assert!(store.sync(Duration::from_secs(5)));
    assert!(store.load("a.Row.open").unwrap().is_none());
    drop(shell);
    let _ = std::fs::remove_dir_all(&dir);
}

/// (Re-review minor 6) A bar parked by an unplug while its component
/// moves to another file gets the component's state back when its
/// monitor returns.
#[test]
fn a_parked_bar_keeps_a_moved_components_state() {
    let row = "component Row {\n  state open = false\n  \
text join(\"\", open) { on click { open = !open } }\n}\n";
    let bar = "bar Top { Row }\n";
    let mut shell = boot_with(
        &[("a.strand", row), ("t.strand", bar)],
        Storage::none(),
        &["DP-1", "DP-2"],
    );
    let t = shell.scene.of_kind(NodeKind::Text)[1];
    shell.inst.event(t, "click", Vec::new());
    shell.flush();
    assert_eq!(shell.scene.texts(), ["false", "true"]);
    screens(&shell.rt, &shell.host, &["DP-1"]);
    shell.flush();
    shell.reload(&[("b.strand", row), ("t.strand", bar)]);
    screens(&shell.rt, &shell.host, &["DP-1", "DP-2"]);
    shell.flush();
    assert_eq!(shell.scene.texts(), ["false", "true"]);
}

/// A component whose body holds a list item's `state`, its texts led by
/// `s`.
fn deep_row(s: &str) -> String {
    format!(
        "component Row {{\n  row {{\n    for i in [1] key i {{\n      state deep = 0\n      \
text join(\"\", \"{s} deep \", deep) {{ on click {{ deep = deep + 1 }} }}\n    }}\n  }}\n}}\n"
    )
}

fn click_text(shell: &mut Shell, t: &str) {
    let n = shell
        .scene
        .find_text(t)
        .unwrap_or_else(|| panic!("no {t:?} in {:?}", shell.scene.texts()));
    shell.inst.event(n, "click", Vec::new());
    shell.flush();
}

/// (Third review) Undoing a paste (a copy of `a`'s `Row` pasted into
/// `c.strand`, then deleted from it) keeps `a`'s own body state: the
/// survivor's body is never handed the deleted copy's identity.
#[test]
fn undoing_a_paste_keeps_the_originals_state() {
    let row = deep_row("a");
    let a = format!("{row}bar A {{ Row }}\n");
    let mut shell = boot(&[("a.strand", &a)]);
    click_text(&mut shell, "a deep 0");
    shell.reload(&[("a.strand", &a), ("c.strand", &row)]);
    assert!(shell.scene.find_text("a deep 1").is_some());
    let (report, _) = shell.reload(&[("a.strand", &a)]);
    assert!(
        shell.scene.find_text("a deep 1").is_some(),
        "{:?} {report:?}",
        shell.scene.texts()
    );
}

/// (Third review) Deleting one of two separate same-named components in
/// use keeps the other's body state.
#[test]
fn deleting_one_of_two_components_in_use_keeps_the_others_state() {
    let menu = format!("{}bar M {{ Row }}\n", deep_row("menu"));
    let bar = format!("{}bar B {{ Row }}\n", deep_row("bar"));
    let mut shell = boot(&[("menu.strand", &menu), ("bar.strand", &bar)]);
    click_text(&mut shell, "bar deep 0");
    let (report, _) = shell.reload(&[("menu.strand", "bar M { Row }\n"), ("bar.strand", &bar)]);
    assert!(
        shell.scene.find_text("bar deep 1").is_some(),
        "{:?} {report:?}",
        shell.scene.texts()
    );
}

/// (Third review) A save that renames `a`'s `Row` (to `Tile`) while
/// `c`'s `Row` is in use is no move: `c`'s body state is kept.
#[test]
fn a_rename_beside_a_same_named_component_keeps_its_state() {
    let a = format!("{}bar A {{ Row }}\n", deep_row("a"));
    let c = format!("{}bar C {{ Row }}\n", deep_row("c"));
    let mut shell = boot(&[("a.strand", &a), ("c.strand", &c)]);
    click_text(&mut shell, "c deep 0");
    let renamed = a.replace("Row", "Tile");
    let (report, _) = shell.reload(&[("a.strand", &renamed), ("c.strand", &c)]);
    assert!(
        shell.scene.find_text("c deep 1").is_some(),
        "{:?} {report:?}",
        shell.scene.texts()
    );
}

/// The patterns `node` claims now, as written.
fn claims_of(shell: &Shell, node: strand_scene::NodeId) -> Vec<String> {
    match shell.scene.prop(node, Prop::KeyClaims) {
        Some(strand_scene::PropValue::KeyClaims(c)) => c
            .iter()
            .flat_map(|c| c.patterns.iter().map(|p| p.written().to_string()))
            .collect(),
        _ => Vec::new(),
    }
}

/// (keyboard) A node's claims survive a reload that does not touch them,
/// follow one that does (a pattern edited, a claim added, wrapped in a
/// `when`, removed), and a `when` still flips them afterwards; each is
/// what a cold boot would send.
#[test]
fn key_claims_follow_a_reload_and_a_when() {
    let src = |claim: &str, label: &str| {
        format!("export state on = false\nbar Top {{\n  {claim}\n  text \"{label}\"\n}}\n")
    };
    let start = src("on key \"a\" { }", "x");
    let mut shell = boot(&[("bar.strand", &start)]);
    let bar = shell.scene.roots()[0];
    assert_eq!(claims_of(&shell, bar), ["a"]);
    // An edit elsewhere keeps them.
    let other = src("on key \"a\" { }", "y");
    let (_, ops) = shell.reload(&[("bar.strand", &other)]);
    assert_eq!(claims_of(&shell, bar), ["a"]);
    assert!(
        !ops.iter().any(|o| matches!(
            o,
            SceneOp::SetProp {
                prop: Prop::KeyClaims,
                ..
            }
        )),
        "{ops:#?}"
    );
    // A pattern edited, another claim added.
    let edited = src("on key \"b\" { }\n  on key \"c\", \"d\" { }", "y");
    shell.reload(&[("bar.strand", &edited)]);
    assert_eq!(claims_of(&shell, bar), ["b", "c", "d"]);
    shell.assert_cold_boot(&[("bar.strand", &edited)]);
    // In a `when`, false: none active; and it flips.
    let guarded = src("when on { on key \"e\" { } }", "y");
    shell.reload(&[("bar.strand", &guarded)]);
    assert_eq!(claims_of(&shell, bar), Vec::<String>::new());
    shell.assert_cold_boot(&[("bar.strand", &guarded)]);
    shell
        .inst
        .set_value("bar", "on", Value::Bool(true))
        .unwrap();
    shell.flush();
    assert_eq!(claims_of(&shell, bar), ["e"]);
    // Removed: a reload's new instance sends none, and the node has none.
    let gone = src("", "y");
    shell.reload(&[("bar.strand", &gone)]);
    assert_eq!(claims_of(&shell, bar), Vec::<String>::new());
}

/// (keyboard) A key the router sent for a claim's number before a reload
/// renumbered the claims is spent: the claim now at that number is not of it,
/// so it does not run.
#[test]
fn a_stale_claim_number_after_a_reload_spends_the_key() {
    let src = |first: &str, second: &str| {
        format!(
            "export state a = 0\nexport state b = 0\nbar Top {{\n  on key \"{first}\" {{ a += 1 }}\n  on key \"{second}\" {{ b += 1 }}\n  text \"x\"\n}}\n"
        )
    };
    let start = src("a", "b");
    let mut shell = boot(&[("bar.strand", &start)]);
    let bar = shell.scene.roots()[0];
    let key = strand_scene::KeyInput {
        name: "a".into(),
        text: "a".into(),
        state: strand_scene::ButtonState::Pressed,
        repeat: false,
        modifiers: Default::default(),
        time: 0,
        latin: None,
    };
    assert!(shell.inst.claim(bar, 0, &key, Vec::new(), None));
    shell.flush();
    assert_eq!(shell.value("bar", "a"), Value::int(1));
    let swapped = src("b", "a");
    shell.reload(&[("bar.strand", &swapped)]);
    assert!(!shell.inst.claim(bar, 0, &key, Vec::new(), None));
    shell.flush();
    assert_eq!(shell.value("bar", "a"), Value::int(1), "spent");
    assert_eq!(shell.value("bar", "b"), Value::int(0));
    // The claim that is of it still runs.
    assert!(shell.inst.claim(bar, 1, &key, Vec::new(), None));
    shell.flush();
    assert_eq!(shell.value("bar", "b"), Value::int(1));
}

/// (dictionary) A reload keeps a dictionary `state` by its entries: an
/// enum key is translated by its variant's name, and the entries are put
/// back in the new program's key order (the variants' new declaration
/// order).
#[test]
fn a_reload_keeps_a_dictionary_in_the_new_key_order() {
    let src = |variants: &str| {
        format!(
            "enum U {{ {variants} }}\nstate m: [U: int] = []\nbar Top {{\n  text m.entries.map(e => join(\"=\", e.key, e.value)).join(\",\")\n  box {{ on click {{ m[high] = 2; m[low] = 1 }} }}\n}}\n"
        )
    };
    let mut shell = boot(&[("keys.strand", &src("low, high"))]);
    let b = shell.inst.nodes_handling("click")[0];
    shell.inst.event(b, "click", Vec::new());
    shell.flush();
    assert!(shell.scene.find_text("low=1,high=2").is_some());
    let (report, _) = shell.reload(&[("keys.strand", &src("high, low"))]);
    assert!(report.notices.is_empty(), "{:?}", report.notices);
    assert!(
        shell.scene.find_text("high=2,low=1").is_some(),
        "{}",
        shell.scene.render()
    );
}

/// (dictionary) A reload that removes a variant of a dictionary's key
/// enum drops the entries it keyed and keeps the rest, with one line on
/// the overlay naming the cell; nothing resets. A persisted dictionary
/// keeps the same entries in its store, so a restart has them too.
#[test]
fn an_enum_key_variant_removed_drops_its_entries_with_a_note() {
    let src = |variants: &str, persist: &str| {
        let writes = variants
            .split(", ")
            .map(|v| format!("m[{v}] = {}", v.len()))
            .collect::<Vec<_>>()
            .join("; ");
        format!(
            "enum U {{ {variants} }}\nstate m: [U: int] = []{persist}\nbar Top {{\n  text m.entries.map(e => join(\"=\", e.key, e.value)).join(\",\")\n  box {{ on click {{ {writes} }} }}\n}}\n"
        )
    };
    for persist in ["", " persist"] {
        let dir = std::env::temp_dir().join(format!(
            "strand-reload-dict-{}-{}",
            std::process::id(),
            persist.len()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let storage = Storage::in_dirs(dir.join("state"), dir.join("config"));
        let first = src("low, mid, high", persist);
        let mut shell = boot_with(&[("t.strand", &first)], storage.clone(), &["DP-1"]);
        let b = shell.inst.nodes_handling("click")[0];
        shell.inst.event(b, "click", Vec::new());
        shell.flush();
        // Past the persist debounce: the store holds the three entries.
        shell.at(1.0);
        assert!(shell.scene.find_text("low=3,mid=3,high=4").is_some());
        let second = src("high, low", persist);
        let (report, _) = shell.reload(&[("t.strand", &second)]);
        assert_eq!(
            report.notices,
            ["t.m: dropped 1 entry (key no longer in U)"],
            "{persist}"
        );
        assert!(report.reset.is_empty(), "{persist}: {report:?}");
        assert!(
            shell.scene.find_text("high=4,low=3").is_some(),
            "{persist}: {}",
            shell.scene.render()
        );
        let u = shell.at(2.0);
        assert!(
            u.notices.is_empty(),
            "{persist}: said once: {:?}",
            u.notices
        );
        assert!(
            shell.scene.find_text("high=4,low=3").is_some(),
            "{persist}: after the old cell went: {}",
            shell.scene.render()
        );
        drop(shell);
        if !persist.is_empty() {
            let shell = boot_with(&[("t.strand", &second)], storage.clone(), &["DP-1"]);
            assert!(
                shell.scene.find_text("high=4,low=3").is_some(),
                "after a restart: {}",
                shell.scene.render()
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// (dictionary) A settings dictionary with no settings store (its fields
/// plain cells, as in `strand check`'s run) keeps its entries through a
/// reload, dropping those whose enum key the reload removed with the same
/// line a kept `state` gives.
#[test]
fn a_settings_dictionary_without_a_store_drops_entries_with_a_note() {
    let src = |variants: &str| {
        let writes = variants
            .split(", ")
            .map(|v| format!("prefs.m[{v}] = {}", v.len()))
            .collect::<Vec<_>>()
            .join("; ");
        format!(
            "enum U {{ {variants} }}\nstate prefs from \"p.toml\" {{ m: [U: int] = [] }}\nbar Top {{\n  text prefs.m.entries.map(e => join(\"=\", e.key, e.value)).join(\",\")\n  box {{ on click {{ {writes} }} }}\n}}\n"
        )
    };
    let mut shell = boot(&[("t.strand", &src("low, mid, high"))]);
    let b = shell.inst.nodes_handling("click")[0];
    shell.inst.event(b, "click", Vec::new());
    shell.flush();
    assert!(shell.scene.find_text("low=3,mid=3,high=4").is_some());
    let (report, _) = shell.reload(&[("t.strand", &src("high, low"))]);
    assert_eq!(
        report.notices,
        ["t.prefs.m: dropped 1 entry (key no longer in U)"]
    );
    assert!(
        shell.scene.find_text("high=4,low=3").is_some(),
        "{}",
        shell.scene.render()
    );
}

/// (dictionary) An entry a reload changes (an adopted default) is a
/// reload write: `on change m[k]` takes it as its baseline and does not
/// fire; a handler's write after it does.
#[test]
fn a_reload_write_is_the_baseline_for_on_change_of_an_entry() {
    let src = |d: i64| {
        format!(
            "state m: [text: int] = [\"a\": {d}]\nstate fired = 0\non change m[\"a\"] {{ fired += 1 }}\nbar Top {{\n  text join(\" \", m[\"a\"] ?? 0, fired)\n  box {{ on click {{ m[\"a\"] = 7 }} }}\n}}\n"
        )
    };
    let mut shell = boot(&[("t.strand", &src(1))]);
    assert!(shell.scene.find_text("1 0").is_some());
    let (report, _) = shell.reload(&[("t.strand", &src(2))]);
    assert!(report.classes.contains(&EditClass::StateDefault));
    shell.flush();
    assert!(
        shell.scene.find_text("2 0").is_some(),
        "{}",
        shell.scene.render()
    );
    let b = shell.inst.nodes_handling("click")[0];
    shell.inst.event(b, "click", Vec::new());
    shell.flush();
    assert!(
        shell.scene.find_text("7 1").is_some(),
        "{}",
        shell.scene.render()
    );
}

/// (dictionary) A settings file's fields keep their values through a
/// reload that changes a config enum: each value the handle holds (the
/// file's layer, the cell) is carried into the new program by name, so an
/// enum field and an enum key follow their variant to its new place, and
/// an entry whose variant is gone is dropped with the reload's note. The
/// file still names the old variant, so its next read says so and keeps
/// the field's last good value.
#[test]
fn a_settings_file_keeps_its_enums_by_name_through_a_reload() {
    let dir = std::env::temp_dir().join(format!(
        "strand-reload-settings-enum-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("config")).unwrap();
    let file = dir.join("config/p.toml");
    std::fs::write(&file, "e = \"high\"\n[m]\nlow = 3\nmid = 3\nhigh = 4\n").unwrap();
    let storage = Storage::in_dirs(dir.join("state"), dir.join("config"));
    let src = |variants: &str| {
        format!(
            "enum U {{ {variants} }}\nstate prefs from \"p.toml\" {{ m: [U: int] = []; e: U = low }}\nbar Top {{\n  text prefs.m.entries.map(e => join(\"=\", e.key, e.value)).join(\",\")\n  text join(\"=\", prefs.e)\n}}\n"
        )
    };
    let mut shell = boot_with(&[("t.strand", &src("low, mid, high"))], storage, &["DP-1"]);
    assert_eq!(shell.scene.texts(), ["low=3,mid=3,high=4", "high"]);
    let (report, _) = shell.reload(&[("t.strand", &src("high, low"))]);
    assert_eq!(
        report.notices,
        ["t.prefs.m: dropped 1 entry (key no longer in U)"]
    );
    assert_eq!(shell.scene.texts(), ["high=4,low=3", "high"]);
    let u = shell.at(1.0);
    assert!(u.diagnostics.is_empty(), "{:?}", u.diagnostics);
    // The file is read again (the user saved it): `mid` is no `U` now.
    assert!(shell.inst.reload_settings(&file));
    let u = shell.flush();
    let said: Vec<String> = u
        .diagnostics
        .iter()
        .filter_map(|d| match d {
            strand_core::Diagnostic::Settings(n) => Some(n.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].ends_with(
            "p.toml: m: key \"mid\": expected one of high, low; keeping its last good value"
        ),
        "{said:?}"
    );
    assert_eq!(shell.scene.texts(), ["high=4,low=3", "high"]);
    drop(shell);
    let _ = std::fs::remove_dir_all(&dir);
}

/// (service-ready) `after 0s while svc.ready`, the one-shot form: it runs
/// once when the service has answered, not again on a reload, nor when
/// the service drops out and comes back. `on change battery.ready` runs
/// for each real change, never for the boot value or a reload.
#[test]
fn a_one_shot_on_ready_runs_once_and_not_on_reload() {
    let src = |sep: &str| {
        format!(
            "state runs = 0\nstate flips = 0\nafter 0s while battery.ready {{ runs += 1 }}\non change battery.ready {{ flips += 1 }}\nbar Top {{ text join(\"{sep}\", runs, flips, battery.ready) }}\n"
        )
    };
    let mut shell = boot_on(&[("t.strand", &src(" "))], Storage::none(), |rt, host| {
        screens(rt, host, &["DP-1"]);
        host.set_ready(rt, "battery", false).unwrap();
    });
    shell.at(0.5);
    assert_eq!(shell.scene.texts(), ["0 0 false"]);
    shell.host.set_ready(&shell.rt, "battery", true).unwrap();
    shell.at(1.0);
    shell.at(1.1);
    assert_eq!(shell.scene.texts(), ["1 1 true"]);
    shell.reload(&[("t.strand", &src(", "))]);
    shell.at(2.0);
    assert_eq!(shell.scene.texts(), ["1, 1, true"], "a reload runs nothing");
    shell.host.set_ready(&shell.rt, "battery", false).unwrap();
    shell.at(3.0);
    shell.host.set_ready(&shell.rt, "battery", true).unwrap();
    shell.at(4.0);
    shell.at(4.1);
    assert_eq!(shell.scene.texts(), ["1, 3, true"], "one-shot; each flip");
}

/// A keyed list a service reports at boot (`SchemaHost::set_initial`) is
/// a baseline for `on change`, as the real host's boot report is; a
/// later `set` fires.
#[test]
fn a_keyed_boot_report_is_a_baseline() {
    let src = "state fired = 0\non change notifications.popups { fired += 1 }\nbar Top { text join(\" \", notifications.popups.count(n => true), fired) }\n";
    let mut shell = boot(&[("t.strand", src)]);
    shell.at(0.5);
    let host = shell.host.clone();
    let n = |id: i64| {
        host.record(
            "Notification",
            &[("id", Value::int(id)), ("summary", Value::text("hi"))],
        )
    };
    let list = Value::list(vec![n(1), n(2)]);
    shell
        .host
        .set_initial(&shell.rt, "notifications.popups", list)
        .unwrap();
    shell.at(1.0);
    shell.at(1.1);
    assert_eq!(
        shell.scene.texts(),
        ["2 0"],
        "the boot report is a baseline"
    );
    let list = Value::list(vec![n(1)]);
    shell
        .host
        .set(&shell.rt, "notifications.popups", list)
        .unwrap();
    shell.at(2.0);
    assert_eq!(shell.scene.texts(), ["1 1"]);
}

/// (review) A saved value kept by a reload that changes its type is saved
/// as the new type from then on: a variant or a field the reload added
/// reaches the file, and an enum whose place moved is found.
#[test]
fn a_kept_value_is_saved_as_the_reloads_type() {
    let cases = [
        // A variant added.
        (
            "enum L { a, b }\nstate l: L = a persist\nbar T { text l == b ? \"B\" : \"A\" {} }\n",
            "enum L { a, b, c }\nstate l: L = a persist\nbar T { text l == c ? \"new\" : \"old\" { on click { l = c } } }\n",
        ),
        // A field added to a list's type while the list is empty.
        (
            "type D { t: text }\nstate l: [D] = [] persist\nbar T { text l.len == 0 ? \"old\" : \"some\" }\n",
            "type D { t: text; done: bool }\nstate l: [D] = [] persist\nbar T { text l.any(d => d.done) ? \"new\" : \"old\" { on click { l = [D(t: \"x\", done: true)] } } }\n",
        ),
        // Another enum declared before it.
        (
            "enum V { list, grid }\nstate l: V? = null persist\nbar T { text l == grid ? \"new\" : \"old\" }\n",
            "enum S { small, large }\nenum V { list, grid }\nstate l: V? = null persist\nbar T { text l == grid ? \"new\" : \"old\" { on click { l = grid } } }\n",
        ),
    ];
    for (i, (first, next)) in cases.iter().enumerate() {
        let dir =
            std::env::temp_dir().join(format!("strand-reload-type-{}-{i}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let storage = Storage::in_dirs(dir.join("state"), dir.join("config"));
        let mut shell = boot_with(&[("t.strand", first)], storage.clone(), &["DP-1"]);
        shell.reload(&[("t.strand", next)]);
        click_text(&mut shell, "old");
        assert!(shell.scene.find_text("new").is_some(), "{i}");
        // Past the persist debounce.
        shell.at(1.0);
        drop(shell);
        let shell = boot_with(&[("t.strand", next)], storage, &["DP-1"]);
        assert!(
            shell.scene.find_text("new").is_some(),
            "{i}: {:?}",
            shell.scene.texts()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// (final-review) A reload that changes the type of a field resets a state
/// whose items hold the old one's value, with a line that says so. They
/// kept it (a number in a `text`), and the list was lost at the next start.
#[test]
fn a_fields_changed_type_resets_the_list_that_holds_it() {
    let config = |ty: &str, x: &str| {
        format!(
            "type D {{ t: text; n: {ty} }}\nexport state l: [D] = []\nbar T {{ text \"add\" {{ on click {{ l = [D(t: \"x\", n: {x})] }} }} }}\n"
        )
    };
    let len = |shell: &Shell| match shell.inst.get("shell.l").unwrap() {
        Value::List(l) => l.len(),
        v => panic!("{v:?}"),
    };
    let mut shell = boot(&[("shell.strand", &config("int", "1"))]);
    click_text(&mut shell, "add");
    assert_eq!(len(&shell), 1);
    // A type the value fits keeps it.
    shell.reload(&[("shell.strand", &config("float", "1"))]);
    assert_eq!(len(&shell), 1);
    let report = shell.reload(&[("shell.strand", &config("text", "\"1\""))]);
    assert_eq!(len(&shell), 0, "{report:?}");
}

/// (final-review) A list in a settings file whose items' type is changed and
/// changed back is read from the file again: it stayed empty until a restart.
#[test]
fn a_settings_list_comes_back_with_its_type() {
    let config = |ty: &str| {
        format!(
            "type D {{ t: text; n: {ty} }}\nstate prefs from \"prefs.toml\" {{ l: [D] = [] }}\nbar T {{ text \"has \" + num(prefs.l.len) }}\n"
        )
    };
    let dir = std::env::temp_dir().join(format!("strand-reload-back-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("config")).unwrap();
    let file = dir.join("config/prefs.toml");
    let saved = "[[l]]\nt = \"x\"\nn = 1\n";
    std::fs::write(&file, saved).unwrap();
    let storage = Storage::in_dirs(dir.join("state"), dir.join("config"));
    let mut shell = boot_with(&[("shell.strand", &config("int"))], storage, &["DP-1"]);
    shell.flush();
    assert_eq!(shell.scene.texts(), ["has 1"]);
    shell.reload(&[("shell.strand", &config("text"))]);
    shell.flush();
    assert_eq!(shell.scene.texts(), ["has 0"]);
    shell.reload(&[("shell.strand", &config("int"))]);
    shell.flush();
    assert_eq!(shell.scene.texts(), ["has 1"]);
    drop(shell);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), saved);
    let _ = std::fs::remove_dir_all(&dir);
}

/// (review) The same for a state in a popup that was closed at the reload,
/// whose cell waits for it to open: what is set then is saved, and the cell
/// that waited does not hold its file until the next reload.
#[test]
fn a_closed_popups_value_is_saved_as_the_reloads_type() {
    let config = |types: &str, set: &str| {
        format!(
            "export state p = false\n{types}\ncomponent C {{\n  state l: V? = null persist\n  text l == grid ? \"new\" : \"old\" {{ on click {{ l = {set} }} }}\n}}\nbar T {{ popup {{ open: <-> p; C }} }}\n"
        )
    };
    let first = config("enum V { list, grid }", "list");
    let next = config("enum S { small, large }\nenum V { list, grid }", "grid");
    let dir = std::env::temp_dir().join(format!("strand-reload-closed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let storage = Storage::in_dirs(dir.join("state"), dir.join("config"));
    let show = |shell: &mut Shell, on: bool| {
        shell.inst.set("cal.p", Value::Bool(on)).unwrap();
        shell.flush();
    };
    let mut shell = boot_with(&[("cal.strand", &first)], storage.clone(), &["DP-1"]);
    show(&mut shell, true);
    show(&mut shell, false);
    shell.reload(&[("cal.strand", &next)]);
    show(&mut shell, true);
    click_text(&mut shell, "old");
    assert!(shell.scene.find_text("new").is_some());
    // Past the persist debounce.
    shell.at(1.0);
    drop(shell);
    let mut shell = boot_with(&[("cal.strand", &next)], storage, &["DP-1"]);
    show(&mut shell, true);
    assert!(
        shell.scene.find_text("new").is_some(),
        "{:?}",
        shell.scene.texts()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
