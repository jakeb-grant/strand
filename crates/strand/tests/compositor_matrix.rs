//! The compositor matrix (M3 exit: "runs on Hyprland, niri and sway"):
//! the `workspaces`, `windows` and `wm` stores, and design.md's bar in
//! `strand run`, against a live compositor that someone else started:
//! `scripts/compositor-matrix.sh` (sway headless; Hyprland on a virtual
//! KMS device; niri nested in headless sway), which the CI job
//! `compositors` runs in an Arch Linux container for all three.
//!
//! What the compositor itself reports (`swaymsg -r`, `hyprctl -j`,
//! `niri msg --json`) is the truth both tests compare against: the
//! workspaces of the output in the compositor's own order, which one is
//! focused and which hold windows, and the focused window. The stores
//! must say exactly that, through switches made from outside, a real
//! window, its title change, `ws.focus()`, the compositor's reload
//! (`wm.config_reloaded`) and `win.close()`; the bar must draw it (one
//! dot per workspace, the focused one the accent pill, occupied dots
//! darker than empty ones, the focused window's title), and a click on
//! a dot must switch the compositor.
//!
//! With a second output (scripts/compositor-matrix.sh makes one for sway
//! and Hyprland; nested niri has one), the stores must agree on every
//! output and on which one has the focus, through a switch to the other
//! output from outside, a window there, `ws.focus()` and `win.focus()`
//! across outputs, and (screens-focus) so must the focused screen the
//! binary's `screens.focused` follows (`wm::follow_focused_screen`, also
//! checked at boot with one output); and each output's bar must draw that
//! output's workspaces and take its own clicks.

//! labwc (`STRAND_MATRIX=labwc`) is the matrix's compositor without an
//! IPC adapter: no CLI reports its state, so the two tests above skip it
//! and `the_stores_follow_a_compositor_without_ipc` runs instead, with the
//! test windows' own `xdg_toplevel` configures (activated or not) and
//! close requests as the truth, and the workspaces labwc reports over
//! `ext-workspace-v1`.
//!
//! On all four, `window_state_actions_follow_the_compositor` turns a
//! window's fullscreen and maximize on and off through the `windows` store
//! and checks the compositor's report and the window's own configures.
//! (lockmon) On all four, too, `a_window_is_placed_and_moved_by_the_stores`
//! checks `win.rect` and `win.move_to(ws)`, (ws-move)
//! `a_workspace_is_moved_to_another_screen` `ws.move_to(screen)`,
//! `modes_and_layouts_follow_the_compositor`
//! `wm.mode` and the keyboard layouts, and
//! `idle_follows_the_compositor_and_a_surface_holds_it_awake` `idle.after`
//! and a panel's `inhibit_idle`, each against the compositor's own report
//! (labwc: the documented fallbacks).
//! (oi-window) On all four, `a_window_moves_and_resizes_from_its_own_press`
//! drags a `window` of strand's own by `w.move()` and `w.resize(edge)`
//! from a held virtual-pointer press, against the compositor's report and
//! what it shows.
//! (final-review) On all four, `a_menu_opened_by_a_click_stays_and_takes_keys`
//! clicks a popup open, types in it and closes it.
//! (outputs-matrix) On all four, `the_outputs_service_follows_the_live_compositor`
//! checks `strand run`'s `outputs`: `outputs.all` against the
//! compositor's own outputs (labwc: against the shell's `screens`),
//! `Output.id` against `Screen.id`, a move from outside, and with a second
//! output `outputs.apply` moving it and back.
//!
//! Environment: `STRAND_MATRIX` names the compositor (`sway`, `hyprland`
//! or `niri`); `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR` and its IPC variable
//! (`SWAYSOCK`, `HYPRLAND_INSTANCE_SIGNATURE`, `NIRI_SOCKET`) point at
//! it; `STRAND_MATRIX_NIRI_CONFIG` is the config file niri watches (the
//! reload edits it); `STRAND_MATRIX_OUTPUTS` is how many outputs the
//! script set up (checked). Without `STRAND_MATRIX` the tests print that
//! they were skipped.
//! Screenshots go to `$STRAND_SHOTS` when it is set.

mod support;

#[allow(dead_code)]
#[path = "../../strand-services/tests/common/window.rs"]
mod window;

use std::cell::RefCell;
use std::fmt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;
use strand_core::Runtime;
use strand_services::outputs::OutputChange;
use strand_services::testing::PrivateBus;
use strand_services::wm::{
    self, WindowAction, WindowItem, WmAction, WmConfig, WmError, WmRequest, WorkspaceAction,
    WorkspaceItem,
};
use strand_services::{Applied, Builtin, Buses, Cells, Data, Services, ToData};
use window::TestWindow;

const FILES: [(&str, &str); 2] = [
    (
        "theme.strand",
        include_str!("../../strand-compiler/tests/fixtures/theme.strand"),
    ),
    (
        "bar.strand",
        include_str!("../../strand-compiler/tests/fixtures/bar.strand"),
    ),
];

/// The bar's vertical middle: 8 px margin, 36 px high.
const BAR_Y: usize = 26;
/// The first workspace dot's left edge: the bar's 8 px margin and the
/// split's 12 px padding.
const DOTS_X: usize = 20;
/// How long a state may take to show.
const PATIENCE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Sway,
    Hyprland,
    Niri,
}

/// The compositor under test, and its output the bar is checked on.
struct Live {
    kind: Kind,
    output: String,
    /// The output's logical size.
    w: u32,
    h: u32,
    socket: PathBuf,
}

/// One enabled output as the compositor reports it, in layout (logical)
/// coordinates.
#[derive(Clone, Debug, PartialEq)]
struct Output {
    name: String,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    focused: bool,
}

/// One workspace as the compositor reports it.
#[derive(Clone, Debug, PartialEq)]
struct RealWs {
    name: String,
    focused: bool,
    occupied: bool,
}

/// The compositor's state on the output under test.
#[derive(Clone, Debug, PartialEq)]
struct Real {
    workspaces: Vec<RealWs>,
    /// `(app_id, title)` of the focused window.
    window: Option<(String, String)>,
    /// The focused workspace's name (`workspaces.focused`), on any output.
    focused: Option<String>,
}

/// `STRAND_MATRIX` names a compositor with no IPC adapter (labwc).
fn without_ipc() -> bool {
    std::env::var("STRAND_MATRIX").is_ok_and(|m| m == "labwc")
}

fn live() -> Option<Live> {
    if without_ipc() {
        eprintln!(
            "\n*** labwc has no IPC to compare with: this test is for sway, niri and Hyprland; \
             the_stores_follow_a_compositor_without_ipc covers labwc ***\n"
        );
        return None;
    }
    let kind = match std::env::var("STRAND_MATRIX").ok()?.as_str() {
        "sway" => Kind::Sway,
        "hyprland" => Kind::Hyprland,
        "niri" => Kind::Niri,
        other => panic!("STRAND_MATRIX={other}: sway, hyprland, niri or labwc"),
    };
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
    let display = std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY");
    let socket = runtime.join(display);
    let mut live = Live {
        kind,
        output: String::new(),
        w: 0,
        h: 0,
        socket,
    };
    let outputs = live.outputs();
    let o = outputs
        .iter()
        .find(|o| o.focused)
        .or(outputs.first())
        .expect("an output")
        .clone();
    live.output = o.name;
    live.w = o.w;
    live.h = o.h;
    let all: Vec<String> = outputs
        .iter()
        .map(|o| format!("{} {}x{}+{}+{}", o.name, o.w, o.h, o.x, o.y))
        .collect();
    eprintln!(
        "matrix: {kind:?} on {} ({}x{}); outputs: {}",
        live.output,
        live.w,
        live.h,
        all.join(", ")
    );
    Some(live)
}

fn skipped(what: &str) {
    if without_ipc() {
        // `live()` said why.
        eprintln!("{what}: skipped on labwc");
        return;
    }
    eprintln!(
        "\n*** SKIPPED: STRAND_MATRIX is not set; {what} did not run (scripts/compositor-matrix.sh) ***\n"
    );
}

fn run(program: &str, args: &[&str]) -> String {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("{program}: {e}"));
    assert!(
        out.status.success(),
        "{program} {args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// `hyprctl dispatch ARGS…`, its reply whatever its exit status (a
/// refused dispatch is read from the reply).
fn hyprctl_dispatch(args: &[String]) -> String {
    let out = Command::new("hyprctl")
        .arg("dispatch")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("hyprctl: {e}"));
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The `hyprctl dispatch` arguments that switch to workspace `name`.
/// Hyprland's current syntax (`lua`): with a Lua config (0.55 on) the
/// argument is evaluated as `return hl.dispatch(<argument>)`, so it is a
/// dispatcher object, `hl.dsp.focus({ workspace = "…" })`
/// (`dispatchRequest` in `src/debug/HyprCtl.cpp` and `hlFocus` in
/// `src/config/lua/bindings/LuaBindingsDispatchers.cpp`, 0.56.2).
/// Otherwise the classic dispatcher and argument (`workspace 3`), which a
/// hyprlang config still takes.
fn hypr_focus_workspace(name: &str, lua: bool) -> Vec<String> {
    if lua {
        vec![format!(
            "hl.dsp.focus({{ workspace = {} }})",
            lua_string(name)
        )]
    } else {
        vec!["workspace".into(), name.into()]
    }
}

/// A Lua string literal.
fn lua_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Whether Hyprland refused a Lua-form dispatch because its config is
/// hyprlang: it read `hl.dsp.focus({` as a dispatcher name it does not
/// have (HyprCtl.cpp `dispatchRequest`). Unverified: the exact reply
/// comes from reading 0.56.2's source only; no matrix leg runs a
/// hyprlang-config Hyprland (GitHub's runs a Lua config), so the
/// fallback in `Live::switch` has never run (decisions.md m5-infra).
fn hypr_wants_classic(reply: &str) -> bool {
    reply.trim() == "Invalid dispatcher"
}

/// Whether a dispatch reply is a success: Hyprland answers `ok`, a Lua
/// error (`error: [string "return hl.dispatch(…)"]…`, with a note when the
/// form was classic) or `Invalid dispatcher`.
fn hypr_dispatch_ok(reply: &str) -> bool {
    let r = reply.trim();
    !(r.is_empty()
        || hypr_wants_classic(r)
        || r.starts_with("error")
        || r.contains("dispatch in lua is a shorthand"))
}

/// Not a compositor test: the Hyprland dispatch and option forms the
/// matrix sends, and how it reads their answers.
#[test]
fn hyprland_dispatch_forms_use_the_current_syntax_first() {
    assert_eq!(
        hypr_focus_workspace("2", true),
        ["hl.dsp.focus({ workspace = \"2\" })"]
    );
    assert_eq!(
        hypr_focus_workspace("a \"b\"", true),
        ["hl.dsp.focus({ workspace = \"a \\\"b\\\"\" })"]
    );
    assert_eq!(hypr_focus_workspace("2", false), ["workspace", "2"]);
    assert!(hypr_wants_classic("Invalid dispatcher\n"));
    assert!(!hypr_wants_classic("ok"));
    assert_eq!(
        hypr_set_option("misc", "focus_on_activate", "true", true),
        ["eval", "hl.config({ misc = { focus_on_activate = true } })"]
    );
    assert_eq!(
        hypr_set_option("misc", "focus_on_activate", "false", false),
        ["keyword", "misc:focus_on_activate", "false"]
    );
    assert!(hypr_wants_eval(
        "keyword can't work with non-legacy parsers. Use eval.\n"
    ));
    assert!(hypr_wants_eval("unknown request\n"));
    assert_eq!(
        hypr_place_monitor("STRAND-2", "1280x720@60", (1780, 0), 1.0, true),
        [
            "eval",
            "hl.monitor({ output = \"STRAND-2\", mode = \"1280x720@60\", position = \"1780x0\", \
             scale = 1 })"
        ]
    );
    assert_eq!(
        hypr_place_monitor("STRAND-2", "1280x720@60", (1780, 0), 1.5, false),
        ["keyword", "monitor", "STRAND-2,1280x720@60,1780x0,1.5"]
    );
    assert!(!hypr_wants_eval("ok"));
    let on = r#"{"option": "misc:focus_on_activate", "bool": true, "set": true }"#;
    assert!(hypr_option_is(on, true) && !hypr_option_is(on, false));
    assert!(hypr_option_is(
        r#"{"option": "x", "int": 0, "set": false }"#,
        false
    ));
    assert!(!hypr_option_is("no such option", true));
    assert!(hypr_dispatch_ok("ok"));
    assert!(!hypr_dispatch_ok("Invalid dispatcher"));
    assert!(!hypr_dispatch_ok(
        "error: [string \"return hl.dispatch(workspace 2)\"]:1: ')' expected near '2'\n\n \
         → Note: dispatch in lua is a shorthand for hl.dispatch(...), your syntax might need to \
         be updated."
    ));
    assert!(!hypr_dispatch_ok(""));
}

fn json(program: &str, args: &[&str]) -> Value {
    let text = run(program, args);
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{program} {args:?}: {e}: {text}"))
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

impl Live {
    /// The enabled outputs, left to right (then top to bottom), in layout
    /// coordinates, and which one has the focus.
    fn outputs(&self) -> Vec<Output> {
        let int = |v: &Value| v.as_f64().unwrap_or(0.0).round() as i32;
        let mut all: Vec<Output> = match self.kind {
            Kind::Sway => json("swaymsg", &["-t", "get_outputs", "-r"])
                .as_array()
                .into_iter()
                .flatten()
                .filter(|o| o["active"] != false)
                .map(|o| {
                    let r = &o["rect"];
                    Output {
                        name: text(&o["name"]),
                        x: int(&r["x"]),
                        y: int(&r["y"]),
                        w: int(&r["width"]) as u32,
                        h: int(&r["height"]) as u32,
                        focused: o["focused"] == true,
                    }
                })
                .collect(),
            Kind::Hyprland => json("hyprctl", &["-j", "monitors"])
                .as_array()
                .into_iter()
                .flatten()
                .filter(|m| m["disabled"] != true)
                .map(|m| {
                    // `width`/`height` are the mode's pixels; `x`/`y` are
                    // already logical.
                    let s = m["scale"].as_f64().unwrap_or(1.0).max(0.1);
                    let logical = |v: &Value| (v.as_f64().unwrap_or(0.0) / s).round() as u32;
                    Output {
                        name: text(&m["name"]),
                        x: int(&m["x"]),
                        y: int(&m["y"]),
                        w: logical(&m["width"]),
                        h: logical(&m["height"]),
                        focused: m["focused"] == true,
                    }
                })
                .collect(),
            Kind::Niri => {
                let focused = json("niri", &["msg", "--json", "focused-output"]);
                json("niri", &["msg", "--json", "outputs"])
                    .as_object()
                    .into_iter()
                    .flat_map(|m| m.values())
                    .filter(|o| !o["logical"].is_null())
                    .map(|o| {
                        let l = &o["logical"];
                        Output {
                            name: text(&o["name"]),
                            x: int(&l["x"]),
                            y: int(&l["y"]),
                            w: int(&l["width"]) as u32,
                            h: int(&l["height"]) as u32,
                            focused: focused["name"] == o["name"],
                        }
                    })
                    .collect()
            }
        };
        all.sort_by_key(|o| (o.x, o.y));
        all
    }

    /// Where `(x, y)` on output `name` is for a virtual pointer's absolute
    /// motion, which spans the whole layout: the point and the layout's
    /// extent, as `motion_absolute` takes them.
    fn layout_point(&self, name: &str, x: u32, y: u32) -> (u32, u32, u32, u32) {
        let outs = self.outputs();
        let left = outs.iter().map(|o| o.x).min().unwrap_or(0);
        let top = outs.iter().map(|o| o.y).min().unwrap_or(0);
        let right = outs.iter().map(|o| o.x + o.w as i32).max().unwrap_or(0);
        let bottom = outs.iter().map(|o| o.y + o.h as i32).max().unwrap_or(0);
        let o = outs
            .iter()
            .find(|o| o.name == name)
            .unwrap_or_else(|| panic!("no output {name}: {outs:?}"));
        (
            (o.x - left) as u32 + x,
            (o.y - top) as u32 + y,
            (right - left) as u32,
            (bottom - top) as u32,
        )
    }

    /// The compositor's own report, for the output under test.
    fn real(&self) -> Real {
        self.real_on(&self.output)
    }

    /// The compositor's own report, for output `output`.
    fn real_on(&self, output: &str) -> Real {
        match self.kind {
            Kind::Sway => {
                let tree = json("swaymsg", &["-t", "get_tree", "-r"]);
                let mut workspaces = Vec::new();
                let mut window = None;
                fn walk(n: &Value, count: &mut usize, window: &mut Option<(String, String)>) {
                    let leaf = n["pid"].is_number();
                    if leaf {
                        *count += 1;
                        if n["focused"] == true {
                            *window = Some((text(&n["app_id"]), text(&n["name"])));
                        }
                    }
                    for key in ["nodes", "floating_nodes"] {
                        for c in n[key].as_array().into_iter().flatten() {
                            walk(c, count, window);
                        }
                    }
                }
                let focused_ws = json("swaymsg", &["-t", "get_workspaces", "-r"])
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|w| w["focused"] == true)
                    .map(|w| text(&w["name"]));
                for o in tree["nodes"].as_array().into_iter().flatten() {
                    for ws in o["nodes"].as_array().into_iter().flatten() {
                        if ws["type"] != "workspace" {
                            continue;
                        }
                        let mut count = 0;
                        walk(ws, &mut count, &mut window);
                        if text(&o["name"]) != output {
                            continue;
                        }
                        let name = text(&ws["name"]);
                        workspaces.push((
                            ws["num"].as_i64().unwrap_or(i64::MAX),
                            RealWs {
                                focused: focused_ws.as_deref() == Some(name.as_str()),
                                name,
                                occupied: count > 0,
                            },
                        ));
                    }
                }
                workspaces.sort_by_key(|(num, _)| *num);
                Real {
                    workspaces: workspaces.into_iter().map(|(_, w)| w).collect(),
                    window,
                    focused: focused_ws,
                }
            }
            Kind::Hyprland => {
                let all = json("hyprctl", &["-j", "workspaces"]);
                let active = json("hyprctl", &["-j", "activeworkspace"]);
                let win = json("hyprctl", &["-j", "activewindow"]);
                let mut workspaces: Vec<(i64, RealWs)> = all
                    .as_array()
                    .into_iter()
                    .flatten()
                    // Special workspaces (`special:…`, negative ids) are
                    // not listed; named ones (negative ids too) are.
                    .filter(|w| {
                        let name = text(&w["name"]);
                        !(name == "special" || name.starts_with("special:"))
                    })
                    .filter(|w| text(&w["monitor"]) == output)
                    .enumerate()
                    .map(|(i, w)| {
                        // 0.57 names a workspace by `address` and writes
                        // `id` only for a numbered one (hypr-057): one
                        // without goes after them, in the reply's order.
                        let key = w["id"].as_i64().unwrap_or(-1337 - i as i64);
                        let same = match (w.get("address"), active.get("address")) {
                            (Some(a), Some(b)) => a == b,
                            _ => w["id"] == active["id"],
                        };
                        (
                            key,
                            RealWs {
                                name: text(&w["name"]),
                                focused: same,
                                occupied: w["windows"].as_u64().unwrap_or(0) > 0,
                            },
                        )
                    })
                    .collect();
                // Numbered ones by number, then named ones as created.
                workspaces.sort_by_key(|(id, _)| (*id < 0, id.unsigned_abs()));
                let window = win
                    .get("address")
                    .is_some()
                    .then(|| (text(&win["class"]), text(&win["title"])));
                Real {
                    workspaces: workspaces.into_iter().map(|(_, w)| w).collect(),
                    window,
                    focused: active.get("name").map(text),
                }
            }
            Kind::Niri => {
                let all = json("niri", &["msg", "--json", "workspaces"]);
                let win = json("niri", &["msg", "--json", "focused-window"]);
                let name = |w: &Value| {
                    w["name"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| w["idx"].as_u64().unwrap_or(0).to_string())
                };
                let focused = all
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|w| w["is_focused"] == true)
                    .map(name);
                let mut workspaces: Vec<(u64, RealWs)> = all
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|w| text(&w["output"]) == output)
                    .map(|w| {
                        (
                            w["idx"].as_u64().unwrap_or(0),
                            RealWs {
                                name: name(w),
                                focused: w["is_focused"] == true,
                                occupied: !w["active_window_id"].is_null(),
                            },
                        )
                    })
                    .collect();
                workspaces.sort_by_key(|(idx, _)| *idx);
                let window = (!win.is_null()).then(|| (text(&win["app_id"]), text(&win["title"])));
                Real {
                    workspaces: workspaces.into_iter().map(|(_, w)| w).collect(),
                    window,
                    focused,
                }
            }
        }
    }

    /// Switches to the workspace named `name` from outside (the
    /// compositor's own CLI).
    fn switch(&self, name: &str) {
        match self.kind {
            Kind::Sway => drop(run("swaymsg", &["workspace", name])),
            Kind::Hyprland => {
                // Hyprland's current syntax first (a Lua config, 0.55 on),
                // the classic one only when a hyprlang Hyprland refuses it
                // (`hypr_wants_classic`; that branch is unverified: no leg
                // runs a hyprlang config).
                let mut reply = hyprctl_dispatch(&hypr_focus_workspace(name, true));
                if hypr_wants_classic(&reply) {
                    reply = hyprctl_dispatch(&hypr_focus_workspace(name, false));
                }
                assert!(
                    hypr_dispatch_ok(&reply),
                    "hyprctl dispatch to workspace {name}: {reply}"
                );
            }
            Kind::Niri => drop(run("niri", &["msg", "action", "focus-workspace", name])),
        }
    }

    /// Makes the compositor reload its configuration.
    fn reload(&self) {
        match self.kind {
            Kind::Sway => drop(run("swaymsg", &["reload"])),
            Kind::Hyprland => drop(run("hyprctl", &["reload"])),
            // niri reloads a config file it watches when the file
            // changes (every version); `load-config-file` is newer.
            Kind::Niri => match std::env::var_os("STRAND_MATRIX_NIRI_CONFIG") {
                Some(path) => {
                    let mut text = std::fs::read_to_string(&path).unwrap();
                    text.push_str("// reloaded by the compositor matrix\n");
                    std::fs::write(&path, text).unwrap();
                }
                None => drop(run("niri", &["msg", "action", "load-config-file"])),
            },
        }
    }

    /// `wm.name` for it.
    fn name(&self) -> &'static str {
        match self.kind {
            Kind::Sway => "sway",
            Kind::Hyprland => "Hyprland",
            Kind::Niri => "niri",
        }
    }

    /// The workspace to switch to that is not the focused one, on the
    /// output under test: niri's empty one (it always keeps one, and its
    /// names are indices on the focused output); for sway and Hyprland a
    /// new one, made by switching to it, named by the first number no
    /// output uses (workspace 2 may already be another output's, and
    /// switching to it would move the focus there).
    fn other(&self, real: &Real) -> String {
        if self.kind == Kind::Niri {
            let empty = real
                .workspaces
                .iter()
                .find(|w| !w.occupied && !w.focused)
                .expect("niri's empty workspace");
            return empty.name.clone();
        }
        let used: Vec<String> = self
            .outputs()
            .iter()
            .flat_map(|o| self.real_on(&o.name).workspaces)
            .map(|w| w.name)
            .collect();
        let mut n = 2;
        while used.contains(&n.to_string()) {
            n += 1;
        }
        n.to_string()
    }
}

impl fmt::Display for Real {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for w in &self.workspaces {
            write!(
                f,
                "[{}{}{}] ",
                w.name,
                if w.focused { " focused" } else { "" },
                if w.occupied { " occupied" } else { "" }
            )?;
        }
        write!(
            f,
            "window: {:?} focused workspace: {:?}",
            self.window, self.focused
        )
    }
}

/// Polls `f` until it is `Ok`, at most [`PATIENCE`]; the last `Err`
/// explains a timeout.
fn until(what: &str, mut f: impl FnMut() -> Result<(), String>) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let r = f();
        match r {
            Ok(()) => return,
            Err(e) if Instant::now() >= deadline => panic!("never: {what}\n{e}"),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

// ---- the stores ----------------------------------------------------------

/// What the stores say about the output under test, in their order.
fn stored(b: &Builtin, rt: &Runtime, live: &Live) -> Result<Real, String> {
    stored_on(b, rt, &live.output)
}

/// What the stores say about output `output`, in their order.
fn stored_on(b: &Builtin, rt: &Runtime, output: &str) -> Result<Real, String> {
    let ws = b
        .workspaces
        .cells()
        .snapshot(rt)
        .map_err(|e| format!("{e:?}"))?;
    let win = b
        .windows
        .cells()
        .snapshot(rt)
        .map_err(|e| format!("{e:?}"))?;
    Ok(Real {
        workspaces: ws
            .all
            .iter()
            .filter(|w| w.screen == output)
            .map(|w| RealWs {
                name: w.name.clone(),
                focused: w.focused,
                occupied: w.occupied,
            })
            .collect(),
        window: win.focused.map(|w| (w.app_id, w.title)),
        focused: ws.focused.map(|w| w.name),
    })
}

/// The compositor has reached the state `want` asks for and the stores
/// agree with it (polled: either may lag). An action is fire-and-forget,
/// so agreement alone can still be the state before it: `want` is what
/// tells the two apart.
fn agree(
    rt: &Runtime,
    s: &Services,
    b: &Builtin,
    live: &Live,
    what: &str,
    want: impl Fn(&Real) -> bool,
) -> Real {
    let mut last = None;
    until(what, || {
        s.pump(rt);
        rt.flush();
        let real = live.real();
        let ours = stored(b, rt, live)?;
        last = Some(real.clone());
        if !want(&real) {
            Err(format!(
                "compositor not there yet: {real}\nstores:     {ours}"
            ))
        } else if ours == real {
            Ok(())
        } else {
            Err(format!("compositor: {real}\nstores:     {ours}"))
        }
    });
    let real = last.unwrap_or_else(|| live.real());
    eprintln!("matrix: {what}: {real}");
    real
}

/// `Real::window` for a focused window `app_id` titled `title`.
fn focused(app_id: &str, title: &str) -> Option<(String, String)> {
    Some((app_id.into(), title.into()))
}

/// The workspace `name` is focused.
fn on(real: &Real, name: &str) -> bool {
    real.workspaces.iter().any(|w| w.name == name && w.focused)
}

fn workspace_named(b: &Builtin, rt: &Runtime, name: &str) -> WorkspaceItem {
    let s = b.workspaces.cells().snapshot(rt).unwrap();
    s.all.into_iter().find(|w| w.name == name).unwrap()
}

#[test]
fn the_stores_report_the_live_compositor() {
    let Some(live) = live() else {
        skipped("the live compositor stores test");
        return;
    };
    let rt = Runtime::new();
    let wakes = Arc::new(AtomicU32::new(0));
    let w = wakes.clone();
    // The real detection path (`WmConfig::from_env`): no `configure`.
    let s = Services::new(&rt, Buses::none(), move || {
        w.fetch_add(1, Ordering::SeqCst);
    });
    let b = Builtin::register(&s, &rt);
    let events: Rc<RefCell<Vec<Applied>>> = Rc::default();
    let e = events.clone();
    b.wm.dynamic()
        .observe(Box::new(move |_, x| e.borrow_mut().push(x.clone())));
    b.workspaces.acquire(&rt);
    b.windows.acquire(&rt);
    b.wm.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)), "the first read");
    // (screens-focus) The focused screen `screens.focused` follows.
    let focus = FocusHeard::follow(&s);
    until("wm.name", || {
        s.pump(&rt);
        rt.flush();
        let name = b.wm.cells().snapshot(&rt).map(|w| w.name);
        match name {
            Ok(n) if n == live.name() => Ok(()),
            other => Err(format!("{other:?}")),
        }
    });
    let boot = agree(&rt, &s, &b, &live, "boot", |r| {
        r.workspaces.iter().any(|w| w.focused)
    });
    assert!(boot.workspaces.iter().any(|w| w.focused), "{boot}");
    focus.agrees(&live, "boot");

    // A real window on the focused workspace.
    let win = TestWindow::open(&live.socket, "strand-matrix", "matrix one");
    let real = agree(&rt, &s, &b, &live, "a window", |r| {
        r.window == focused("strand-matrix", "matrix one")
    });
    assert_eq!(
        real.window,
        Some(("strand-matrix".into(), "matrix one".into()))
    );
    let home = real
        .workspaces
        .iter()
        .find(|w| w.focused)
        .expect("a focused workspace")
        .name
        .clone();
    let window = b
        .windows
        .cells()
        .snapshot(&rt)
        .unwrap()
        .all
        .into_iter()
        .find(|w| w.app_id == "strand-matrix")
        .expect("the window in windows.all");
    assert_eq!(
        window.workspace,
        Some(workspace_named(&b, &rt, &home).id),
        "the window's workspace"
    );

    // Its title changes.
    win.set_title("matrix two");
    let real = agree(&rt, &s, &b, &live, "the title", |r| {
        r.window == focused("strand-matrix", "matrix two")
    });
    assert_eq!(
        real.window,
        Some(("strand-matrix".into(), "matrix two".into()))
    );

    // `win.focus()`: a second window takes the focus, the first gets it
    // back through the store.
    let second = TestWindow::open(&live.socket, "strand-matrix-two", "matrix three");
    let real = agree(&rt, &s, &b, &live, "a second window", |r| {
        r.window == focused("strand-matrix-two", "matrix three")
    });
    assert_eq!(
        real.window,
        Some(("strand-matrix-two".into(), "matrix three".into()))
    );
    let first = b
        .windows
        .cells()
        .snapshot(&rt)
        .unwrap()
        .all
        .into_iter()
        .find(|w| w.app_id == "strand-matrix")
        .expect("the first window");
    b.windows
        .act(&rt, WindowAction::Focus { item: first })
        .unwrap();
    let real = agree(&rt, &s, &b, &live, "win.focus()", |r| {
        r.window == focused("strand-matrix", "matrix two")
    });
    assert_eq!(
        real.window,
        Some(("strand-matrix".into(), "matrix two".into()))
    );
    drop(second);
    let real = agree(&rt, &s, &b, &live, "the second window gone", |r| {
        r.window == focused("strand-matrix", "matrix two")
    });
    assert_eq!(
        real.window,
        Some(("strand-matrix".into(), "matrix two".into()))
    );

    // A switch from outside, to an empty workspace.
    let other = live.other(&real);
    live.switch(&other);
    let real = agree(&rt, &s, &b, &live, "switched from outside", |r| {
        on(r, &other) && r.window.is_none()
    });
    assert!(
        real.workspaces.iter().any(|w| w.name == other && w.focused),
        "{real}"
    );
    assert_eq!(real.window, None);

    // `ws.focus()` back to the window's workspace.
    let item = workspace_named(&b, &rt, &home);
    b.workspaces
        .act(&rt, WorkspaceAction::Focus { item })
        .unwrap();
    let real = agree(&rt, &s, &b, &live, "ws.focus()", |r| on(r, &home));
    assert!(
        real.workspaces.iter().any(|w| w.name == home && w.focused),
        "{real}"
    );

    // Hyprland: a named workspace (a negative id) is focused by
    // `name:<name>`, in the Lua dialect too (`hl.dsp.focus({ workspace =
    // "name:matrix" })`): one made from outside, holding a window so it
    // lives on, then `ws.focus()` away from it and back.
    if live.kind == Kind::Hyprland {
        live.switch("name:matrix");
        let named = TestWindow::open(&live.socket, "strand-matrix-named", "matrix named");
        let real = agree(&rt, &s, &b, &live, "a named workspace", |r| {
            r.workspaces
                .iter()
                .any(|w| w.name == "matrix" && w.focused && w.occupied)
        });
        assert!(
            real.workspaces
                .iter()
                .any(|w| w.name == "matrix" && w.focused && w.occupied),
            "{real}"
        );
        let item = workspace_named(&b, &rt, &home);
        b.workspaces
            .act(&rt, WorkspaceAction::Focus { item })
            .unwrap();
        agree(
            &rt,
            &s,
            &b,
            &live,
            "ws.focus() off the named workspace",
            |r| on(r, &home),
        );
        let item = workspace_named(&b, &rt, "matrix");
        b.workspaces
            .act(&rt, WorkspaceAction::Focus { item })
            .unwrap();
        let real = agree(
            &rt,
            &s,
            &b,
            &live,
            "ws.focus() on the named workspace",
            |r| on(r, "matrix"),
        );
        assert!(
            real.workspaces
                .iter()
                .any(|w| w.name == "matrix" && w.focused),
            "{real}"
        );
        drop(named);
        let item = workspace_named(&b, &rt, &home);
        b.workspaces
            .act(&rt, WorkspaceAction::Focus { item })
            .unwrap();
        let real = agree(&rt, &s, &b, &live, "back from the named workspace", |r| {
            on(r, &home)
        });
        assert!(
            real.workspaces.iter().any(|w| w.name == home && w.focused),
            "{real}"
        );
    }

    // The compositor's reload is `wm.config_reloaded`.
    events.borrow_mut().clear();
    live.reload();
    until("wm.config_reloaded", || {
        s.pump(&rt);
        rt.flush();
        let heard = events
            .borrow()
            .iter()
            .any(|a| matches!(a, Applied::Event { event: 0, .. }));
        if heard {
            Ok(())
        } else {
            Err(format!("wm events: {:?}", events.borrow()))
        }
    });
    // `failed`: niri says the config loaded; Hyprland and sway do not say.
    let failed = match live.kind {
        Kind::Niri => Data::Bool(false),
        Kind::Sway | Kind::Hyprland => Data::Null,
    };
    for e in events.borrow().iter() {
        if let Applied::Event { event: 0, args } = e {
            assert_eq!(
                args,
                std::slice::from_ref(&failed),
                "config_reloaded's failed"
            );
        }
    }

    // `win.close()`: the compositor asks the client.
    let window = b
        .windows
        .cells()
        .snapshot(&rt)
        .unwrap()
        .all
        .into_iter()
        .find(|w| w.app_id == "strand-matrix")
        .expect("the window");
    b.windows
        .act(&rt, WindowAction::Close { item: window })
        .unwrap();
    until("the window closed", || {
        if win.closed.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err("not asked to close".into())
        }
    });
    drop(win);
    let real = agree(&rt, &s, &b, &live, "closed", |r| r.window.is_none());
    assert_eq!(real.window, None);

    // Nothing changes: nothing wakes the logic thread.
    std::thread::sleep(Duration::from_millis(500));
    s.pump(&rt);
    let before = wakes.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        before,
        "an idle {:?} woke the host",
        live.kind
    );
    s.shutdown();
}

/// A compositor without an IPC adapter (labwc): the standard protocols
/// alone. `windows.focused` and the window actions come from
/// `zwlr_foreign_toplevel_management_v1`, workspaces and `ws.focus()`
/// from `ext-workspace-v1`. The truth is each test window's own view (the
/// compositor's `xdg_toplevel` configures say whether it is activated;
/// `close` reaches it) and the workspace state labwc sends.
#[test]
fn the_stores_follow_a_compositor_without_ipc() {
    if !without_ipc() {
        if std::env::var_os("STRAND_MATRIX").is_some() {
            eprintln!("the no-IPC stores test runs on labwc only");
        } else {
            skipped("the no-IPC stores test");
        }
        return;
    }
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
    let socket = runtime.join(std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY"));
    let rt = Runtime::new();
    let wakes = Arc::new(AtomicU32::new(0));
    let w = wakes.clone();
    // The real detection path (`WmConfig::from_env`): no adapter is found.
    let s = Services::new(&rt, Buses::none(), move || {
        w.fetch_add(1, Ordering::SeqCst);
    });
    let b = Builtin::register(&s, &rt);
    b.workspaces.acquire(&rt);
    b.windows.acquire(&rt);
    b.wm.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)), "the first read");
    let pump = || {
        s.pump(&rt);
        rt.flush();
    };
    until("wm.name", || {
        pump();
        match b.wm.cells().snapshot(&rt).map(|w| w.name) {
            Ok(n) if n == "labwc" => Ok(()),
            other => Err(format!("{other:?}")),
        }
    });
    let focused = || -> Option<(String, String)> {
        let w = b.windows.cells().snapshot(&rt).ok()?;
        w.focused.map(|f| (f.app_id, f.title))
    };
    let window = |app: &str| {
        b.windows
            .cells()
            .snapshot(&rt)
            .unwrap()
            .all
            .into_iter()
            .find(|w| w.app_id == app)
            .unwrap_or_else(|| panic!("{app} in windows.all"))
    };
    // `windows.focused` is the window the compositor activated, and only
    // it (the client's own view).
    let focus_is = |what: &str, wins: &[(&TestWindow, &str, &str)], app: &str| {
        until(what, || {
            pump();
            let f = focused();
            let activated: Vec<&str> = wins
                .iter()
                .filter(|(w, _, _)| w.activated.load(Ordering::SeqCst))
                .map(|(_, a, _)| *a)
                .collect();
            let title = wins.iter().find(|(_, a, _)| *a == app).map(|(_, _, t)| *t);
            if f.as_ref().map(|(a, t)| (a.as_str(), t.as_str())) == title.map(|t| (app, t))
                && activated == [app]
            {
                Ok(())
            } else {
                Err(format!(
                    "windows.focused {f:?}; activated by the compositor: {activated:?}"
                ))
            }
        });
        eprintln!("matrix: {what}: {app} focused");
    };

    let first = TestWindow::open(&socket, "strand-matrix", "matrix one");
    focus_is(
        "a window",
        &[(&first, "strand-matrix", "matrix one")],
        "strand-matrix",
    );
    first.set_title("matrix two");
    focus_is(
        "the title",
        &[(&first, "strand-matrix", "matrix two")],
        "strand-matrix",
    );
    let second = TestWindow::open(&socket, "strand-matrix-two", "matrix three");
    let both = [
        (&first, "strand-matrix", "matrix two"),
        (&second, "strand-matrix-two", "matrix three"),
    ];
    focus_is("a second window", &both, "strand-matrix-two");
    assert!(
        window("strand-matrix").workspace.is_none(),
        "the protocols place no window"
    );

    // `win.focus()`: the first window back, through the store.
    b.windows
        .act(
            &rt,
            WindowAction::Focus {
                item: window("strand-matrix"),
            },
        )
        .unwrap();
    focus_is("win.focus()", &both, "strand-matrix");

    // Workspaces over ext-workspace-v1 (labwc's `desktops` in rc.xml): one
    // output, so the one active workspace is focused; `ws.focus()` to the
    // other and back.
    let workspaces = || b.workspaces.cells().snapshot(&rt).unwrap();
    until("two workspaces", || {
        pump();
        let ws = workspaces();
        if ws.all.len() >= 2 && ws.focused.is_some() {
            Ok(())
        } else {
            Err(format!("{:?}", ws.all))
        }
    });
    let home = workspaces().focused.unwrap();
    let other = workspaces()
        .all
        .into_iter()
        .find(|w| w.id != home.id)
        .unwrap();
    b.workspaces
        .act(
            &rt,
            WorkspaceAction::Focus {
                item: other.clone(),
            },
        )
        .unwrap();
    until("ws.focus()", || {
        pump();
        let ws = workspaces();
        match ws.focused {
            Some(f) if f.id == other.id && f.active => Ok(()),
            f => Err(format!("focused {f:?}")),
        }
    });
    eprintln!("matrix: ws.focus(): {} focused", other.name);
    b.workspaces
        .act(&rt, WorkspaceAction::Focus { item: home.clone() })
        .unwrap();
    until("ws.focus() back", || {
        pump();
        match workspaces().focused {
            Some(f) if f.id == home.id => Ok(()),
            f => Err(format!("focused {f:?}")),
        }
    });

    // `win.close()`: the compositor asks the client.
    b.windows
        .act(
            &rt,
            WindowAction::Close {
                item: window("strand-matrix-two"),
            },
        )
        .unwrap();
    until("the window closed", || {
        pump();
        let gone = b
            .windows
            .cells()
            .snapshot(&rt)
            .is_ok_and(|w| w.all.iter().all(|x| x.app_id != "strand-matrix-two"));
        if second.closed.load(Ordering::SeqCst) && gone {
            Ok(())
        } else {
            Err(format!(
                "asked: {}; gone from the store: {gone}",
                second.closed.load(Ordering::SeqCst)
            ))
        }
    });
    drop(second);

    // Nothing changes: nothing wakes the logic thread.
    std::thread::sleep(Duration::from_millis(500));
    s.pump(&rt);
    let before = wakes.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        before,
        "an idle labwc woke the host"
    );
    drop(first);
    s.shutdown();
}

// ---- window state actions ----------------------------------------------------

/// What the compositor itself says about the test window `app`:
/// `(maximized, fullscreen)`, or `None` when its IPC does not say.
/// sway: `fullscreen_mode` (no maximize); Hyprland: `j/clients`'
/// `fullscreen` mode (1 maximized, 2 fullscreen). niri's IPC reports
/// neither and labwc has no IPC: there the compositor's own word is the
/// `xdg_toplevel` configure it sends the window.
fn compositor_says(kind: &str, app: &str) -> Option<(bool, bool)> {
    match kind {
        "sway" => {
            fn find(n: &Value, app: &str) -> Option<i64> {
                if n["app_id"] == app {
                    return n["fullscreen_mode"].as_i64();
                }
                ["nodes", "floating_nodes"]
                    .iter()
                    .filter_map(|k| n[*k].as_array())
                    .flatten()
                    .find_map(|c| find(c, app))
            }
            let mode = find(&json("swaymsg", &["-t", "get_tree", "-r"]), app)?;
            Some((false, mode != 0))
        }
        "hyprland" => {
            let clients = json("hyprctl", &["-j", "clients"]);
            let c = clients
                .as_array()?
                .iter()
                .find(|c| c["class"] == app)?
                .clone();
            let mode = c["fullscreen"].as_i64()?;
            Some((mode == 1, mode & 2 != 0))
        }
        _ => None,
    }
}

/// The reply to `action` from a `wm::run` of its own (the stores log a
/// failed action, they do not return it), once that run shows `app`'s
/// window: the window's id there is the stores' (the same adapter).
fn reply_to(app: &str, action: impl FnOnce(String) -> WmAction) -> Result<(), WmError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mirror = Arc::new(std::sync::Mutex::new(wm::Mirror::default()));
        let m = mirror.clone();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let service = tokio::spawn(wm::run(
            WmConfig::from_env(None),
            move |batch: Vec<wm::WmChange>| {
                let mut m = m.lock().unwrap();
                for c in &batch {
                    m.apply(c).unwrap();
                }
            },
            rx,
        ));
        let deadline = Instant::now() + PATIENCE;
        let id = loop {
            let found = mirror
                .lock()
                .unwrap()
                .window_by_app(app)
                .map(|w| w.id.clone());
            if let Some(id) = found {
                break id;
            }
            assert!(Instant::now() < deadline, "{app} never showed in wm::run");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let (req, reply) = WmRequest::new(action(id));
        tx.send(req).unwrap();
        let out = tokio::time::timeout(PATIENCE, reply).await.unwrap();
        service.abort();
        out
    })
}

/// `win.fullscreen()` and `win.maximize()` through the `windows` store,
/// on and off, against the compositor's own truth ([`compositor_says`])
/// and the window's own view (its configures), on every compositor of the
/// matrix: fullscreen everywhere; maximize on Hyprland (its maximized
/// fullscreen mode), niri (maximize-to-edges) and labwc (the wlr
/// protocol); `Unsupported` on sway, which has no maximize, and nothing
/// changes there.
#[test]
fn window_state_actions_follow_the_compositor() {
    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        skipped("the window state actions test");
        return;
    };
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
    let socket = runtime.join(std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY"));
    let rt = Runtime::new();
    let s = Services::new(&rt, Buses::none(), || {});
    let b = Builtin::register(&s, &rt);
    b.workspaces.acquire(&rt);
    b.windows.acquire(&rt);
    b.wm.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)), "the first read");
    const APP: &str = "strand-winstate";
    let win = TestWindow::open(&socket, APP, "window state");
    let item = || {
        s.pump(&rt);
        rt.flush();
        b.windows
            .cells()
            .snapshot(&rt)
            .ok()
            .and_then(|w| w.all.into_iter().find(|w| w.app_id == APP))
    };
    until("the window in windows.all", || {
        item().map(|_| ()).ok_or_else(|| "not yet".to_string())
    });
    // One state, three views: the store's, the compositor's, the window's.
    let check = |what: &str, maximized: bool, fullscreen: bool| {
        until(what, || {
            let w = item().ok_or("the window is gone")?;
            let ours = (w.maximized, w.fullscreen);
            let client = (
                // Hyprland tells every xdg toplevel it is maximized when
                // it maps (to keep client decorations off,
                // src/protocols/XDGShell.cpp at v0.56.2), so there the
                // window's own maximized says nothing; its IPC does.
                if kind == "hyprland" {
                    maximized
                } else {
                    win.maximized.load(Ordering::SeqCst)
                },
                win.fullscreen.load(Ordering::SeqCst),
            );
            let theirs = compositor_says(&kind, APP).unwrap_or(client);
            let want = (maximized, fullscreen);
            if ours == want && theirs == want && client == want {
                Ok(())
            } else {
                Err(format!(
                    "want {want:?}; windows.all {ours:?}; {kind} {theirs:?}; the window {client:?}"
                ))
            }
        });
        eprintln!("matrix: {what}: maximized {maximized}, fullscreen {fullscreen}");
    };
    check("before", false, false);
    let act = |action: fn(WindowItem) -> WindowAction| {
        let w = item().expect("the window");
        b.windows.act(&rt, action(w)).unwrap();
    };

    // `win.fullscreen()`: on, then off.
    act(|item| WindowAction::Fullscreen { item });
    check("win.fullscreen()", false, true);
    act(|item| WindowAction::Fullscreen { item });
    check("win.fullscreen() again", false, false);

    // `win.maximize()`.
    if kind == "sway" {
        assert!(
            matches!(
                reply_to(APP, WmAction::MaximizeWindow),
                Err(WmError::Unsupported(_))
            ),
            "sway has no maximize"
        );
        act(|item| WindowAction::Maximize { item });
        std::thread::sleep(Duration::from_millis(500));
        check("win.maximize() on sway changes nothing", false, false);
    } else {
        act(|item| WindowAction::Maximize { item });
        check("win.maximize()", true, false);
        act(|item| WindowAction::Maximize { item });
        check("win.maximize() again", false, false);
    }
    // Both replies from the compositor's own path: `Ok`.
    assert_eq!(reply_to(APP, WmAction::FullscreenWindow), Ok(()));
    check("win.fullscreen() by request", false, true);
    assert_eq!(reply_to(APP, WmAction::FullscreenWindow), Ok(()));
    check("and back", false, false);
    drop(win);
    s.shutdown();
}

/// (window) A `window` in `strand run` is a toplevel of the compositor
/// on all four: the `windows` store (the compositor's report, or labwc's
/// foreign-toplevel list) shows it with the app id and title its config
/// gives; the compositor's close (`win.close()` through the store)
/// writes its `open: <-> shown` false and it goes; `strand toggle`
/// opens it again.
#[test]
fn a_strand_window_is_a_toplevel_of_the_compositor() {
    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        skipped("the strand window test");
        return;
    };
    const SRC: &str = "export state shown = true\n\
        window Probe { open: <-> shown; title: \"Strand probe\"; width: 320; height: 200\n\
          text \"probe\"\n\
        }\n";
    const APP: &str = "strand-Probe";
    let rt = Runtime::new();
    let s = Services::new(&rt, Buses::none(), || {});
    let b = Builtin::register(&s, &rt);
    b.windows.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)), "the first read");
    let item = || {
        s.pump(&rt);
        rt.flush();
        b.windows
            .cells()
            .snapshot(&rt)
            .ok()
            .and_then(|w| w.all.into_iter().find(|w| w.app_id == APP))
    };
    let dir = std::env::temp_dir().join(format!("strand-matrix-window-{}", std::process::id()));
    let sock = dir.join("strand.sock");
    let (strand, log, _bus) = launch_strand(
        &dir,
        &[("probe.strand", SRC)],
        &[("STRAND_SOCKET", sock.clone().into_os_string())],
    );
    let mut strand = strand;
    let log_text = || std::fs::read_to_string(&log).unwrap_or_default();
    let cli = |args: &[&str]| -> Option<String> {
        let out = Command::new(env!("CARGO_BIN_EXE_strand"))
            .args(args)
            .env("STRAND_SOCKET", &sock)
            .stdin(Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    };
    let mut alive = || {
        if let Ok(Some(status)) = strand.0.try_wait() {
            panic!("strand exited ({status}): {}", log_text());
        }
    };
    until("the window in windows.all", || {
        alive();
        match item() {
            Some(w) if w.title == "Strand probe" => Ok(()),
            other => Err(format!("{other:?}\n{}", log_text())),
        }
    });
    eprintln!("matrix: {kind}: strand's window is a toplevel");
    until("shown is true", || match cli(&["get", "probe.shown"]) {
        Some(v) if v == "true" => Ok(()),
        other => Err(format!("{other:?}")),
    });
    // The compositor closes it: `open` is written false and it goes.
    let w = item().expect("the window");
    b.windows.act(&rt, WindowAction::Close { item: w }).unwrap();
    until("closed by the compositor", || {
        alive();
        let gone = item().is_none();
        match cli(&["get", "probe.shown"]) {
            Some(v) if v == "false" && gone => Ok(()),
            other => Err(format!("shown {other:?}, gone {gone}\n{}", log_text())),
        }
    });
    eprintln!("matrix: {kind}: the compositor's close wrote open false");
    // Opened again from the CLI.
    assert!(cli(&["toggle", "probe.shown"]).is_some(), "{}", log_text());
    until("open again", || {
        alive();
        item()
            .map(|_| ())
            .ok_or_else(|| format!("not yet\n{}", log_text()))
    });
    drop(strand);
    s.shutdown();
}

/// (lockmon) A window's workspace (by name) and place, `[x, y, width,
/// height]` on its screen, as the compositor itself reports them: sway's
/// tree (the container's rect less its output's), Hyprland's `j/clients`
/// (`at` less its monitor's origin, and `size`), niri's `windows` (a
/// floating tile's position in its workspace's view plus the window's
/// offset in it, and its size; a tiled window has none). `None` when the
/// window is not in the report.
fn compositor_window(kind: Kind, app: &str) -> Option<(String, Option<[i64; 4]>)> {
    let int = |v: &Value| v.as_i64().unwrap_or(0);
    match kind {
        Kind::Sway => {
            fn walk(
                n: &Value,
                app: &str,
                origin: (i64, i64),
                ws: &str,
            ) -> Option<(String, Option<[i64; 4]>)> {
                let int = |v: &Value| v.as_i64().unwrap_or(0);
                let origin = if n["type"] == "output" {
                    (int(&n["rect"]["x"]), int(&n["rect"]["y"]))
                } else {
                    origin
                };
                let ws = if n["type"] == "workspace" {
                    n["name"].as_str().unwrap_or_default()
                } else {
                    ws
                };
                if n["app_id"] == app {
                    let r = &n["rect"];
                    return Some((
                        ws.to_string(),
                        Some([
                            int(&r["x"]) - origin.0,
                            int(&r["y"]) - origin.1,
                            int(&r["width"]),
                            int(&r["height"]),
                        ]),
                    ));
                }
                ["nodes", "floating_nodes"]
                    .iter()
                    .filter_map(|k| n[*k].as_array())
                    .flatten()
                    .find_map(|c| walk(c, app, origin, ws))
            }
            walk(&json("swaymsg", &["-t", "get_tree", "-r"]), app, (0, 0), "")
        }
        Kind::Hyprland => {
            let clients = json("hyprctl", &["-j", "clients"]);
            let c = clients.as_array()?.iter().find(|c| c["class"] == app)?;
            let monitors = json("hyprctl", &["-j", "monitors"]);
            let m = monitors
                .as_array()
                .into_iter()
                .flatten()
                .find(|m| m["id"] == c["monitor"]);
            let (mx, my) = m.map_or((0, 0), |m| (int(&m["x"]), int(&m["y"])));
            let (at, size) = (&c["at"], &c["size"]);
            let rect = (at.is_array() && size.is_array()).then(|| {
                [
                    int(&at[0]) - mx,
                    int(&at[1]) - my,
                    int(&size[0]),
                    int(&size[1]),
                ]
            });
            Some((text(&c["workspace"]["name"]), rect))
        }
        Kind::Niri => {
            let windows = json("niri", &["msg", "--json", "windows"]);
            let w = windows.as_array()?.iter().find(|w| w["app_id"] == app)?;
            let workspaces = json("niri", &["msg", "--json", "workspaces"]);
            let ws = workspaces
                .as_array()
                .into_iter()
                .flatten()
                .find(|ws| ws["id"] == w["workspace_id"])
                .map(|ws| {
                    ws["name"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| ws["idx"].as_u64().unwrap_or(0).to_string())
                })
                .unwrap_or_default();
            let pair = |key: &str| -> Option<(f64, f64)> {
                let v = w["layout"].get(key)?.as_array()?;
                Some((v.first()?.as_f64()?, v.get(1)?.as_f64()?))
            };
            let rect = pair("tile_pos_in_workspace_view").and_then(|(tx, ty)| {
                let (ox, oy) = pair("window_offset_in_tile").unwrap_or((0.0, 0.0));
                let (ww, wh) = pair("window_size")?;
                Some([
                    (tx + ox).round() as i64,
                    (ty + oy).round() as i64,
                    ww.round() as i64,
                    wh.round() as i64,
                ])
            });
            Some((ws, rect))
        }
    }
}

/// (lockmon) What the stores say of `app`'s window: its workspace's name
/// (`?` when `workspaces.all` has no workspace of its id) and its
/// `rect`.
fn stored_window(b: &Builtin, rt: &Runtime, app: &str) -> Option<(String, Option<[i64; 4]>)> {
    let win = b
        .windows
        .cells()
        .snapshot(rt)
        .ok()?
        .all
        .into_iter()
        .find(|w| w.app_id == app)?;
    let ws = b
        .workspaces
        .cells()
        .snapshot(rt)
        .ok()?
        .all
        .into_iter()
        .find(|w| Some(w.id) == win.workspace)
        .map_or_else(|| "?".to_string(), |w| w.name);
    let rect = win
        .rect
        .map(|r| [r.x, r.y, r.width, r.height].map(|v| v.round() as i64));
    Some((ws, rect))
}

/// (lockmon) `win.rect` and `win.move_to(ws)` on every compositor of the
/// matrix. With an IPC (sway, Hyprland, niri) the window's place in the
/// stores is the compositor's own report ([`compositor_window`]): a
/// tiled window has a place on sway and Hyprland, and none on niri (its
/// columns scroll); `win.move_to(ws)` moves it to another workspace with
/// the focus staying where it is, and a request through the adapter
/// (Hyprland's Lua `hl.dsp.window.move` on 0.55 on, `movetoworkspacesilent`
/// before) moves it back. labwc has no IPC: the window has no place, and
/// a move is `Unsupported` (the standard protocols cannot move a window
/// to a workspace).
#[test]
fn a_window_is_placed_and_moved_by_the_stores() {
    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        skipped("the window place and move test");
        return;
    };
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
    let socket = runtime.join(std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY"));
    let rt = Runtime::new();
    let s = Services::new(&rt, Buses::none(), || {});
    let b = Builtin::register(&s, &rt);
    b.workspaces.acquire(&rt);
    b.windows.acquire(&rt);
    b.wm.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)), "the first read");
    const APP: &str = "strand-moved";
    let win = TestWindow::open(&socket, APP, "moved");
    let item = || {
        s.pump(&rt);
        rt.flush();
        b.windows
            .cells()
            .snapshot(&rt)
            .ok()
            .and_then(|w| w.all.into_iter().find(|w| w.app_id == APP))
    };
    until("the window in windows.all", || {
        item().map(|_| ()).ok_or_else(|| "not yet".to_string())
    });

    let Some(live) = live() else {
        // labwc: no place, and no move.
        assert_eq!(item().expect("the window").rect, None, "{kind}");
        assert!(
            matches!(
                reply_to(APP, |window| WmAction::MoveWindow {
                    window,
                    workspace: 1
                }),
                Err(WmError::Unsupported(_))
            ),
            "{kind} cannot move a window to a workspace"
        );
        drop(win);
        s.shutdown();
        return;
    };

    // The window, the stores and the compositor agreeing on its
    // workspace `ws` and its place.
    let placed = |what: &str, ws: &str| {
        let mut last = None;
        until(what, || {
            s.pump(&rt);
            rt.flush();
            let theirs =
                compositor_window(live.kind, APP).ok_or("not in the compositor's report")?;
            let ours = stored_window(&b, &rt, APP).ok_or("not in the stores")?;
            last = Some(theirs.clone());
            if theirs.0 != ws {
                Err(format!("{kind} has it on {theirs:?}, not on {ws}"))
            } else if ours != theirs {
                Err(format!("{kind}: {theirs:?}; the stores: {ours:?}"))
            } else {
                Ok(())
            }
        });
        let (_, rect) = last.expect("a report");
        eprintln!("matrix: {what}: on {ws}, rect {rect:?}");
        rect
    };
    let real = live.real();
    let home = real.focused.clone().expect("a focused workspace");
    let rect = placed("the window opened", &home);
    let on_the_output = |rect: Option<[i64; 4]>| {
        let [x, y, w, h] = rect.expect("a tiled window's place");
        assert!(
            w > 0 && h > 0 && x >= 0 && y >= 0 && x + w <= live.w as i64 && y + h <= live.h as i64,
            "{kind}: {rect:?} on a {}x{} output",
            live.w,
            live.h
        );
    };
    if live.kind == Kind::Niri {
        // A tiled niri window has a place while its workspace's view shows
        // it, since 26.12; before, none. Floating, it has one always, and
        // tiled again what it had.
        if rect.is_some() {
            on_the_output(rect);
        }
        let windows = json("niri", &["msg", "--json", "windows"]);
        let id = windows
            .as_array()
            .into_iter()
            .flatten()
            .find(|w| w["app_id"] == APP)
            .and_then(|w| w["id"].as_u64())
            .expect("niri's id for the window")
            .to_string();
        let float = || {
            run(
                "niri",
                &["msg", "action", "toggle-window-floating", "--id", &id],
            )
        };
        float();
        let mut floated = None;
        until("the floating window placed", || {
            s.pump(&rt);
            rt.flush();
            let theirs = compositor_window(live.kind, APP).ok_or("gone")?;
            let ours = stored_window(&b, &rt, APP).ok_or("not in the stores")?;
            floated = theirs.1;
            if theirs.1.is_some() && ours == theirs {
                Ok(())
            } else {
                Err(format!("niri: {theirs:?}; the stores: {ours:?}"))
            }
        });
        eprintln!("matrix: floating on niri: rect {floated:?}");
        float();
        assert_eq!(placed("tiled again", &home), rect, "tiled as it was");
        // Scrolled out of the view by windows opened after it, it has no
        // place, in the stores as in niri's report.
        let columns: Vec<_> = ["strand-column-1", "strand-column-2", "strand-column-3"]
            .map(|app| {
                let win = TestWindow::open(&socket, app, app);
                until("a column opened", || {
                    compositor_window(live.kind, app)
                        .map(|_| ())
                        .ok_or_else(|| format!("no {app}"))
                });
                win
            })
            .into();
        assert_eq!(placed("scrolled out of view", &home), None, "out of view");
        drop(columns);
        until("the columns gone", || {
            let left = ["strand-column-1", "strand-column-2", "strand-column-3"]
                .map(|app| compositor_window(live.kind, app));
            if left.iter().all(Option::is_none) {
                Ok(())
            } else {
                Err(format!("{left:?}"))
            }
        });
        assert_eq!(placed("in view again", &home), rect, "in view as it was");
    } else {
        on_the_output(rect);
    }

    // Another workspace, kept by a window of its own, then back home.
    let other = live.other(&real);
    live.switch(&other);
    until("the other workspace focused", || {
        let r = live.real();
        if r.focused.as_deref() == Some(other.as_str()) {
            Ok(())
        } else {
            Err(format!("{r}"))
        }
    });
    let keeper = TestWindow::open(&socket, "strand-keeper", "keeper");
    until(
        "the keeper on the other workspace",
        || match compositor_window(live.kind, "strand-keeper") {
            Some((ws, _)) if ws == other => Ok(()),
            got => Err(format!("{got:?}")),
        },
    );
    live.switch(&home);
    until("home focused again, in the stores too", || {
        s.pump(&rt);
        rt.flush();
        let r = live.real();
        let ours = stored(&b, &rt, &live)?;
        if r.focused.as_deref() == Some(home.as_str()) && ours.focused == r.focused {
            Ok(())
        } else {
            Err(format!("compositor: {r}\nstores:     {ours}"))
        }
    });

    // `win.move_to(ws)` through the store: moved, the focus staying home.
    until("the other workspace in the stores", || {
        s.pump(&rt);
        rt.flush();
        let all = b
            .workspaces
            .cells()
            .snapshot(&rt)
            .map_err(|e| format!("{e:?}"))?;
        all.all
            .iter()
            .any(|w| w.name == other)
            .then_some(())
            .ok_or_else(|| format!("{:?}", all.all.iter().map(|w| &w.name).collect::<Vec<_>>()))
    });
    let ws = workspace_named(&b, &rt, &other);
    b.windows
        .act(
            &rt,
            WindowAction::MoveTo {
                item: item().expect("the window"),
                ws,
            },
        )
        .unwrap();
    placed("win.move_to(other)", &other);
    until("the focus stayed home", || {
        s.pump(&rt);
        rt.flush();
        let r = live.real();
        let ours = stored(&b, &rt, &live)?;
        if r.focused.as_deref() == Some(home.as_str()) && ours.focused == r.focused {
            Ok(())
        } else {
            Err(format!("compositor: {r}\nstores:     {ours}"))
        }
    });

    // Back by a request of the adapter's own: `Ok`.
    let home_id = workspace_named(&b, &rt, &home).id;
    assert_eq!(
        reply_to(APP, move |window| WmAction::MoveWindow {
            window,
            workspace: home_id
        }),
        Ok(())
    );
    placed("moved back by request", &home);
    drop(keeper);
    drop(win);
    s.shutdown();
}

/// (ws-move) A request of the adapter's own, once it has read the
/// compositor (any workspace in its state).
fn wm_reply(action: WmAction) -> Result<(), WmError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mirror = Arc::new(std::sync::Mutex::new(wm::Mirror::default()));
        let m = mirror.clone();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let service = tokio::spawn(wm::run(
            WmConfig::from_env(None),
            move |batch: Vec<wm::WmChange>| {
                let mut m = m.lock().unwrap();
                for c in &batch {
                    m.apply(c).unwrap();
                }
            },
            rx,
        ));
        let deadline = Instant::now() + PATIENCE;
        while mirror.lock().unwrap().workspaces.is_empty() {
            assert!(Instant::now() < deadline, "wm::run never read workspaces");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (req, reply) = WmRequest::new(action);
        tx.send(req).unwrap();
        let out = tokio::time::timeout(PATIENCE, reply).await.unwrap();
        service.abort();
        out
    })
}

/// (ws-move) `ws.move_to(screen)` through the `workspaces` store against
/// the compositor's own report. With two outputs (sway, Hyprland): a
/// workspace kept by a window moves to the other output, the focus
/// staying on the workspace that had it; the same move again is `Ok` and
/// changes nothing; the focused workspace moves with the focus, and both
/// come back. niri's matrix has one output: its request is sent as the
/// adapter writes it and niri takes it, and a move to the output a
/// workspace is on is `Ok`. Everywhere an output that is not there is
/// `UnknownScreen`; labwc, without an adapter, `Unsupported`.
#[test]
fn a_workspace_is_moved_to_another_screen() {
    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        skipped("the workspace move test");
        return;
    };
    let Some(live) = live() else {
        assert!(
            matches!(
                wm_reply(WmAction::MoveWorkspace {
                    workspace: 1,
                    screen: "HEADLESS-1".into()
                }),
                Err(WmError::Unsupported(_))
            ),
            "{kind} cannot move a workspace"
        );
        return;
    };
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
    let socket = runtime.join(std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY"));
    let rt = Runtime::new();
    let s = Services::new(&rt, Buses::none(), || {});
    let b = Builtin::register(&s, &rt);
    b.workspaces.acquire(&rt);
    b.windows.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)), "the first read");
    let real = live.real();
    let home = real.focused.clone().expect("a focused workspace");
    let home_id = || {
        s.pump(&rt);
        rt.flush();
        workspace_named(&b, &rt, &home).id
    };
    assert_eq!(
        wm_reply(WmAction::MoveWorkspace {
            workspace: home_id(),
            screen: "NOPE-9".into()
        }),
        Err(WmError::UnknownScreen("NOPE-9".into())),
        "{kind}"
    );
    let move_to = |name: &str, screen: &str| {
        s.pump(&rt);
        rt.flush();
        b.workspaces
            .act(
                &rt,
                WorkspaceAction::MoveTo {
                    item: workspace_named(&b, &rt, name),
                    screen: wm::ScreenName(screen.into()),
                },
            )
            .unwrap();
    };
    // Where the compositor and the stores have workspace `name`.
    let on = |what: &str, name: &str, screen: &str, focused: &str| {
        until(what, || {
            s.pump(&rt);
            rt.flush();
            let theirs = live.real_on(screen);
            let ours = stored_on(&b, &rt, screen)?;
            let all = live.real();
            if !theirs.workspaces.iter().any(|w| w.name == name) {
                Err(format!("{kind}: {name} is not on {screen}: {theirs}"))
            } else if all.focused.as_deref() != Some(focused) {
                Err(format!("{kind}: the focus is not on {focused}: {all}"))
            } else if !ours.workspaces.iter().any(|w| w.name == name)
                || ours.focused.as_deref() != Some(focused)
            {
                Err(format!("{kind}: {theirs}\nthe stores: {ours}"))
            } else {
                Ok(())
            }
        });
        eprintln!(
            "matrix: {what}: {}",
            live.outputs()
                .iter()
                .map(|o| format!("{}: {}", o.name, live.real_on(&o.name)))
                .collect::<Vec<_>>()
                .join(" | ")
        );
    };

    let Some(there) = second_output(&live) else {
        // niri: one output. The adapter's request, as niri takes it.
        if live.kind == Kind::Niri {
            let id = json("niri", &["msg", "--json", "workspaces"])
                .as_array()
                .into_iter()
                .flatten()
                .find(|w| w["is_focused"] == true)
                .and_then(|w| w["id"].as_u64())
                .expect("niri's focused workspace");
            let request = serde_json::json!({"Action": {"MoveWorkspaceToMonitor": {
                "output": live.output, "reference": {"Id": id},
            }}});
            let reply = niri_request(&request);
            assert!(
                reply.get("Ok").is_some(),
                "niri: {request} answered {reply}"
            );
        }
        move_to(&home, &live.output);
        on("moved to its own output", &home, &live.output, &home);
        assert_eq!(
            wm_reply(WmAction::MoveWorkspace {
                workspace: home_id(),
                screen: live.output.clone()
            }),
            Ok(()),
            "{kind}: already there"
        );
        s.shutdown();
        return;
    };

    // Another workspace, kept by a window, then the focus home again.
    let other = live.other(&real);
    live.switch(&other);
    until("the other workspace focused", || {
        let r = live.real();
        if r.focused.as_deref() == Some(other.as_str()) {
            Ok(())
        } else {
            Err(format!("{r}"))
        }
    });
    let keeper = TestWindow::open(&socket, "strand-ws-keeper", "keeper");
    until(
        "the keeper on the other workspace",
        || match compositor_window(live.kind, "strand-ws-keeper") {
            Some((ws, _)) if ws == other => Ok(()),
            got => Err(format!("{got:?}")),
        },
    );
    live.switch(&home);
    on("home again", &other, &live.output, &home);

    move_to(&other, &there);
    on("ws.move_to(there)", &other, &there, &home);
    let after: Vec<Real> = live
        .outputs()
        .iter()
        .map(|o| live.real_on(&o.name))
        .collect();
    let other_id = workspace_named(&b, &rt, &other).id;
    assert_eq!(
        wm_reply(WmAction::MoveWorkspace {
            workspace: other_id,
            screen: there.clone()
        }),
        Ok(()),
        "{kind}: the same move again"
    );
    std::thread::sleep(Duration::from_millis(300));
    let again: Vec<Real> = live
        .outputs()
        .iter()
        .map(|o| live.real_on(&o.name))
        .collect();
    assert_eq!(
        again, after,
        "{kind}: the same move again changed something"
    );
    assert_eq!(
        compositor_window(live.kind, "strand-ws-keeper").map(|(ws, _)| ws),
        Some(other.clone()),
        "{kind}: the window went with its workspace"
    );

    // The focused workspace: the focus goes with it.
    move_to(&home, &there);
    on("the focused one moved", &home, &there, &home);
    move_to(&home, &live.output);
    on("the focused one back", &home, &live.output, &home);
    move_to(&other, &live.output);
    on("the other one back", &other, &live.output, &home);
    drop(keeper);
    s.shutdown();
}

/// (ws-shown) The workspace each output that is on shows, by output name,
/// as the compositor says it (`swaymsg -t get_outputs`' `current_workspace`,
/// `hyprctl -j monitors`' `activeWorkspace`; niri's `is_active`).
fn shown_by(kind: Kind) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = match kind {
        Kind::Sway => json("swaymsg", &["-t", "get_outputs", "-r"])
            .as_array()
            .into_iter()
            .flatten()
            .filter(|o| o["active"] != false)
            .map(|o| (text(&o["name"]), text(&o["current_workspace"])))
            .collect(),
        Kind::Hyprland => json("hyprctl", &["-j", "monitors"])
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| m["disabled"] != true)
            .map(|m| (text(&m["name"]), text(&m["activeWorkspace"]["name"])))
            .collect(),
        Kind::Niri => json("niri", &["msg", "--json", "workspaces"])
            .as_array()
            .into_iter()
            .flatten()
            .filter(|w| w["is_active"] == true)
            .map(|w| {
                let name = w["name"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| w["idx"].as_u64().unwrap_or(0).to_string());
                (text(&w["output"]), name)
            })
            .collect(),
    };
    all.sort();
    all
}

/// (ws-shown) The workspaces the `workspaces` store reads as shown
/// (`active`), by screen, sorted as [`shown_by`].
fn stored_shown(b: &Builtin, rt: &Runtime) -> Result<Vec<(String, String)>, String> {
    let ws = b
        .workspaces
        .cells()
        .snapshot(rt)
        .map_err(|e| format!("{e:?}"))?;
    let mut all: Vec<(String, String)> = ws
        .all
        .iter()
        .filter(|w| w.active)
        .map(|w| (w.screen.clone(), w.name.clone()))
        .collect();
    all.sort();
    Ok(all)
}

/// (ws-shown) Turns output `name` off or on with the compositor's own
/// command, as a lid switch bound in its config does: `swaymsg output …
/// disable`/`enable`, Hyprland's monitor rule (`keyword monitor …,disable`,
/// else `eval` of `hl.monitor({ …, disabled = true })`; back on, the rule
/// it had, `was`: `j/monitors all`'s entry), `niri msg output … off`/`on`.
fn switch_from_outside(kind: Kind, name: &str, on: bool, was: &Value) {
    match kind {
        Kind::Sway => drop(run(
            "swaymsg",
            &["output", name, if on { "enable" } else { "disable" }],
        )),
        Kind::Niri => drop(run(
            "niri",
            &["msg", "output", name, if on { "on" } else { "off" }],
        )),
        Kind::Hyprland => {
            let rate = (was["refreshRate"].as_f64().unwrap_or(60.0) * 1000.0).round() / 1000.0;
            let mode = format!("{}x{}@{rate}", num(&was["width"]), num(&was["height"]));
            let (x, y) = (num(&was["x"]), num(&was["y"]));
            let scale = was["scale"].as_f64().unwrap_or(1.0);
            let classic: Vec<String> = match on {
                true => hypr_place_monitor(name, &mode, (x, y), scale, false),
                false => vec![
                    "keyword".into(),
                    "monitor".into(),
                    format!("{name},disable"),
                ],
            };
            let mut said = hyprctl_said(&classic);
            if hypr_wants_eval(&said) {
                let lua = match on {
                    true => format!(
                        "hl.monitor({{ output = {}, disabled = false, mode = {}, position = {}, scale = {scale} }})",
                        lua_string(name),
                        lua_string(&mode),
                        lua_string(&format!("{x}x{y}"))
                    ),
                    false => format!(
                        "hl.monitor({{ output = {}, disabled = true }})",
                        lua_string(name)
                    ),
                };
                said = hyprctl_said(&["eval".into(), lua]);
            }
            eprintln!("matrix: {name} on: {on}: hyprctl said {said:?}");
        }
    }
}

/// (ws-shown) Puts the focus on output `name`, so a workspace switched
/// to next is made there: `swaymsg focus output`, Hyprland's
/// `hl.dsp.focus({ monitor = … })` (else the classic `focusmonitor`),
/// `niri msg action focus-monitor`.
fn focus_monitor(kind: Kind, name: &str) {
    match kind {
        Kind::Sway => drop(run("swaymsg", &["focus", "output", name])),
        Kind::Niri => drop(run("niri", &["msg", "action", "focus-monitor", name])),
        Kind::Hyprland => {
            let mut reply = hyprctl_dispatch(&[format!(
                "hl.dsp.focus({{ monitor = {} }})",
                lua_string(name)
            )]);
            if hypr_wants_classic(&reply) {
                reply = hyprctl_dispatch(&["focusmonitor".into(), name.into()]);
            }
            assert!(
                hypr_dispatch_ok(&reply),
                "hyprctl dispatch to monitor {name}: {reply}"
            );
        }
    }
}

/// (ws-shown) Output `name`'s entry in `hyprctl -j monitors all` (null
/// elsewhere).
fn hypr_monitor(kind: Kind, name: &str) -> Value {
    if kind != Kind::Hyprland {
        return Value::Null;
    }
    json("hyprctl", &["-j", "monitors", "all"])
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["name"] == name)
        .cloned()
        .unwrap_or(Value::Null)
}

/// (ws-shown) One workspace is shown per screen, the one the compositor
/// shows there, after a screen showing a workspace kept by a window is
/// turned off and the compositor moves that workspace to a screen that
/// already shows its own (a laptop docked with its lid shut): turned off
/// with the compositor's own command, as a lid switch does, then (where
/// the compositor offers `zwlr_output_manager_v1`) with `outputs.apply`,
/// and each time on again. Needs two outputs (sway, Hyprland).
#[test]
fn one_workspace_is_shown_per_screen_after_a_screen_goes_off() {
    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        skipped("the shown-workspace test");
        return;
    };
    let Some(live) = live() else {
        return;
    };
    let Some(there) = second_output(&live) else {
        return;
    };
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
    let socket = runtime.join(std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY"));
    let managed = registry(&socket)
        .iter()
        .any(|i| i == "zwlr_output_manager_v1");
    let rt = Runtime::new();
    let s = Services::new(&rt, Buses::none(), || {});
    let b = Builtin::register(&s, &rt);
    b.workspaces.acquire(&rt);
    b.windows.acquire(&rt);
    if managed {
        b.outputs.acquire(&rt);
    }
    assert!(s.wait_ready(&rt, Duration::from_secs(10)), "the first read");
    let real = live.real();
    let home = real.focused.clone().expect("a focused workspace");
    let was = hypr_monitor(live.kind, &there);
    // What to put back for the tests after this one: every monitor's
    // place (Hyprland places a monitor turned on again `auto`, moving
    // the others) and the workspace each shows.
    let places: Vec<(String, Value)> = live
        .outputs()
        .iter()
        .map(|o| (o.name.clone(), hypr_monitor(live.kind, &o.name)))
        .collect();
    let shown_at_start = shown_by(live.kind);
    // A failure while `there` is off leaves it on again for the tests
    // after this one (Hyprland: every monitor at its place).
    let (k, there_on) = (live.kind, there.as_str());
    let _back_on = OnPanic(|| match k {
        Kind::Hyprland => {
            for (name, m) in places.iter().filter(|(_, m)| !m.is_null()) {
                switch_from_outside(k, name, true, m);
            }
        }
        Kind::Sway => run_quietly("swaymsg", &["output", there_on, "enable"]),
        Kind::Niri => run_quietly("niri", &["msg", "output", there_on, "on"]),
    });

    // `other`, kept by a window, shown on `there`; the focus at home.
    let other = live.other(&real);
    live.switch(&other);
    until("the other workspace focused", || {
        let r = live.real();
        match r.focused.as_deref() == Some(other.as_str()) {
            true => Ok(()),
            false => Err(format!("{r}")),
        }
    });
    let keeper = TestWindow::open(&socket, "strand-ws-shown", "keeper");
    until(
        "the keeper on the other workspace",
        || match compositor_window(live.kind, "strand-ws-shown") {
            Some((ws, _)) if ws == other => Ok(()),
            got => Err(format!("{got:?}")),
        },
    );
    live.switch(&home);
    let show_other_there = |what: &str| {
        until(&format!("{other} in the store"), || {
            s.pump(&rt);
            rt.flush();
            match stored_shown(&b, &rt)?.is_empty() {
                true => Err("nothing shown".into()),
                false => Ok(()),
            }
        });
        b.workspaces
            .act(
                &rt,
                WorkspaceAction::MoveTo {
                    item: workspace_named(&b, &rt, &other),
                    screen: wm::ScreenName(there.clone()),
                },
            )
            .unwrap();
        until(&format!("{other} on {there}"), || {
            match live
                .real_on(&there)
                .workspaces
                .iter()
                .any(|w| w.name == other)
            {
                true => Ok(()),
                false => Err(format!("{kind}: {}", live.real_on(&there))),
            }
        });
        // Shown there: focused (which shows it), then the focus home.
        live.switch(&other);
        until(&format!("{other} focused on {there}"), || {
            let r = live.real();
            match r.focused.as_deref() == Some(other.as_str()) {
                true => Ok(()),
                false => Err(format!("{r}")),
            }
        });
        live.switch(&home);
        until(what, || {
            let shown = shown_by(live.kind);
            let want = [
                (live.output.clone(), home.clone()),
                (there.clone(), other.clone()),
            ];
            match want.iter().all(|w| shown.contains(w)) {
                true => Ok(()),
                false => Err(format!("{kind}: {shown:?}")),
            }
        });
    };
    // The store reads as shown what the compositor shows, one per screen.
    let agree = |what: &str| {
        until(what, || {
            s.pump(&rt);
            rt.flush();
            let theirs = shown_by(live.kind);
            let ours = stored_shown(&b, &rt)?;
            match ours == theirs {
                true => Ok(()),
                false => Err(format!("{kind}: shown {theirs:?}\nthe store: {ours:?}")),
            }
        });
        eprintln!("matrix: {what}: {:?}", shown_by(live.kind));
    };
    let on_is = |on: bool| {
        until(&format!("{there} on: {on}"), || {
            let shown = shown_by(live.kind);
            match shown.iter().any(|(o, _)| *o == there) == on {
                true => Ok(()),
                false => Err(format!("{kind}: {shown:?}")),
            }
        })
    };
    show_other_there("the other workspace on the second output");
    agree("both outputs on");

    // As a lid switch does: the compositor's own command.
    switch_from_outside(live.kind, &there, false, &was);
    on_is(false);
    agree(&format!("{there} turned off from outside"));
    switch_from_outside(live.kind, &there, true, &was);
    on_is(true);
    agree(&format!("{there} turned on from outside"));

    // `outputs.apply`.
    if managed {
        show_other_there("the other workspace on the second output again");
        agree("both outputs on again");
        for on in [false, true] {
            let change = OutputChange {
                enabled: Some(on),
                ..OutputChange::of(there.clone())
            };
            let list = Data::List(vec![change.to_data()]);
            b.outputs
                .dynamic()
                .action(&rt, "apply", None, &[list], Default::default())
                .unwrap();
            rt.flush();
            on_is(on);
            agree(&format!("{there} turned on: {on} with outputs.apply"));
        }
    }
    drop(keeper);
    s.shutdown();
    // Back as it was, for the tests after this one.
    if live.kind == Kind::Hyprland {
        for (name, m) in places.iter().filter(|(_, m)| !m.is_null()) {
            switch_from_outside(live.kind, name, true, m);
        }
        until("the monitors back in their places", || {
            let now = live.outputs();
            let back = places.iter().all(|(name, m)| {
                now.iter().any(|o| {
                    o.name == *name && (o.x as i64, o.y as i64) == (num(&m["x"]), num(&m["y"]))
                })
            });
            match back {
                true => Ok(()),
                false => Err(format!(
                    "{kind}: {:?}",
                    now.iter().map(|o| (&o.name, o.x, o.y)).collect::<Vec<_>>()
                )),
            }
        });
    }
    for (output, ws) in shown_at_start.iter().filter(|(_, ws)| **ws != home) {
        focus_monitor(live.kind, output);
        live.switch(ws);
    }
    live.switch(&home);
    until("the workspaces shown at the start", || {
        match shown_by(live.kind) == shown_at_start {
            true => Ok(()),
            false => Err(format!(
                "{kind}: {:?}, at the start {shown_at_start:?}",
                shown_by(live.kind)
            )),
        }
    });
}

/// (ws-move) One request on niri's socket and its reply.
fn niri_request(request: &Value) -> Value {
    use std::io::{BufRead, Write};
    let path = std::env::var_os("NIRI_SOCKET").expect("NIRI_SOCKET");
    let mut stream = std::os::unix::net::UnixStream::connect(path).unwrap();
    stream.write_all(format!("{request}\n").as_bytes()).unwrap();
    let mut line = String::new();
    std::io::BufReader::new(stream)
        .read_line(&mut line)
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

// ---- a window's own move and resize -----------------------------------------

/// (oi-window) The colour [`DRAG_SRC`]'s window fills itself with, near
/// nothing else on the matrix's desktops.
const DRAG_BG: [u8; 3] = [0xc0, 0x30, 0x8a];

/// (oi-window) A window whose whole content is one press target: a press
/// asks `w.move()`, or `w.resize(bottom_right)` once `resizing` is set,
/// from `on change area.pressed` while it is held (decisions.md
/// "## window"), and counts its asks. It opens at a fixed size (its
/// minimum its maximum), which every compositor of the matrix floats
/// (sway's and Hyprland's rule for a fixed-size window, labwc's way with
/// every window; niri is floated from outside), and is let go of that
/// size once floating, so it can be resized.
const DRAG_SRC: &str = "export state shown = true\n\
    export state fixed = true\n\
    export state resizing = false\n\
    export state asks = 0\n\
    window Drag { id: w; open: <-> shown; title: \"Strand drag\"; decorations: none\n\
      width: 320; height: 240; bg: #c0308a\n\
      min_width: fixed ? 320 : 0; max_width: fixed ? 320 : 0\n\
      min_height: fixed ? 240 : 0; max_height: fixed ? 240 : 0\n\
      box { id: area; width: 100%; height: 100%\n\
        on change area.pressed {\n\
          if area.pressed {\n\
            asks += 1\n\
            if resizing { w.resize(bottom_right) } else { w.move() }\n\
          }\n\
        }\n\
      }\n\
    }\n";
const DRAG_APP: &str = "strand-Drag";

/// (oi-window) Whether the compositor says `app`'s window floats (`None`:
/// it is not in its report).
fn compositor_floats(kind: Kind, app: &str) -> Option<bool> {
    match kind {
        Kind::Sway => {
            fn find(n: &Value, app: &str) -> Option<bool> {
                if n["app_id"] == app {
                    return Some(n["type"] == "floating_con");
                }
                ["nodes", "floating_nodes"]
                    .iter()
                    .filter_map(|k| n[*k].as_array())
                    .flatten()
                    .find_map(|c| find(c, app))
            }
            find(&json("swaymsg", &["-t", "get_tree", "-r"]), app)
        }
        Kind::Hyprland => json("hyprctl", &["-j", "clients"])
            .as_array()?
            .iter()
            .find(|c| c["class"] == app)?["floating"]
            .as_bool(),
        Kind::Niri => json("niri", &["msg", "--json", "windows"])
            .as_array()?
            .iter()
            .find(|w| w["app_id"] == app)?["is_floating"]
            .as_bool(),
    }
}

/// (oi-window) Floats `app`'s window from outside, by the compositor's
/// own CLI: sway's `floating enable`, niri's `toggle-window-floating`,
/// Hyprland's `hl.dsp.window.float` (`dsp_floatWindow` in
/// LuaBindingsDispatchers.cpp, 0.56.2; the classic `setfloating` when a
/// hyprlang Hyprland refuses it).
fn float_window(kind: Kind, app: &str) {
    match kind {
        Kind::Sway => drop(run(
            "swaymsg",
            &[&format!("[app_id=\"{app}\"]"), "floating", "enable"],
        )),
        Kind::Niri => {
            let id = json("niri", &["msg", "--json", "windows"])
                .as_array()
                .into_iter()
                .flatten()
                .find(|w| w["app_id"] == app)
                .and_then(|w| w["id"].as_u64())
                .expect("niri's id for the window")
                .to_string();
            drop(run(
                "niri",
                &["msg", "action", "toggle-window-floating", "--id", &id],
            ));
        }
        Kind::Hyprland => {
            let clients = json("hyprctl", &["-j", "clients"]);
            let address = clients
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| c["class"] == app)
                .map(|c| text(&c["address"]))
                .expect("Hyprland's address for the window");
            let window = lua_string(&format!("address:{address}"));
            let mut reply = hyprctl_dispatch(&[format!(
                "hl.dsp.window.float({{ action = \"enable\", window = {window} }})"
            )]);
            if hypr_wants_classic(&reply) {
                reply = hyprctl_dispatch(&["setfloating".into(), format!("address:{address}")]);
            }
            assert!(hypr_dispatch_ok(&reply), "float {app}: {reply}");
        }
    }
}

/// (oi-window) The box, `[x, y, w, h]` in layout coordinates, of the
/// pixels near `colour` on `outputs` as grim captures them (an output
/// with no name: the whole layout, labwc's one output).
fn drawn_box(outputs: &[Output], dir: &std::path::Path, colour: [u8; 3]) -> Option<[i64; 4]> {
    let mut b: Option<[i64; 4]> = None;
    for o in outputs {
        let img = grab((!o.name.is_empty()).then_some(o.name.as_str()), dir)?;
        for y in 0..img.h {
            for x in 0..img.w {
                if dist(img.px(x, y), colour) > 24 {
                    continue;
                }
                let (x, y) = (i64::from(o.x) + x as i64, i64::from(o.y) + y as i64);
                b = Some(match b {
                    None => [x, y, x + 1, y + 1],
                    Some([x0, y0, x1, y1]) => [x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1)],
                });
            }
        }
    }
    b.map(|[x0, y0, x1, y1]| [x0, y0, x1 - x0, y1 - y0])
}

/// (oi-window) `a` is `b` within `tol` px on every side.
fn near(a: [i64; 4], b: [i64; 4], tol: i64) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() <= tol)
}

/// (oi-window) A `strand` of the test's own, its control socket and log:
/// read and set with the CLI (the window drag test's and, outputs-matrix,
/// the outputs test's).
struct Driven {
    strand: Proc,
    log: PathBuf,
    sock: PathBuf,
}

impl Driven {
    fn log_text(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn alive(&mut self) {
        if let Ok(Some(status)) = self.strand.0.try_wait() {
            panic!("strand exited ({status}): {}", self.log_text());
        }
    }

    /// `strand ARGS…` on its socket: its output, `None` when it failed.
    fn cli(&self, args: &[&str]) -> Option<String> {
        let out = Command::new(env!("CARGO_BIN_EXE_strand"))
            .args(args)
            .env("STRAND_SOCKET", &self.sock)
            .stdin(Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    }

    /// (outputs-matrix) `strand get --json PATH`'s value as JSON (a list
    /// of records as an array of objects), `None` when it failed.
    fn value(&self, path: &str) -> Option<Value> {
        let answer: Value = serde_json::from_str(&self.cli(&["get", "--json", path])?).ok()?;
        Some(answer["value"].clone())
    }

    /// `path` (`drag.fixed`) reads `want`.
    fn reads(&mut self, path: &str, want: &str) {
        until(&format!("{path} is {want}"), || {
            self.alive();
            match self.cli(&["get", path]) {
                Some(v) if v == want => Ok(()),
                other => Err(format!("{other:?}\n{}", self.log_text())),
            }
        });
    }
}

/// (final-review) A green button and the blue menu it opens, a field in it.
const MENU_SRC: &str = "export state menu = false\n\
    export state typed = \"\"\n\
    panel Top { anchor: top; width: 300; height: 48; bg: #204060\n\
      box { width: 200; height: 40; bg: #20c050\n\
        on click { menu = !menu }\n\
        popup { open: <-> menu; width: 260; height: 160; bg: #3050e0\n\
          input { width: 200; focus: true; text: <-> typed }\n\
        }\n\
      }\n\
    }\n";

/// (final-review) A `strand` of the test's own with a pointer and a keyboard
/// to use it by.
struct Clicked {
    d: Driven,
    dir: PathBuf,
    outputs: Vec<Output>,
    /// The layout: its left, top, width and height.
    layout: (i64, i64, u32, u32),
    pointer: support::pointer::Pointer,
    keyboard: support::keyboard::Keyboard,
    _bus: Option<PrivateBus>,
}

impl Clicked {
    /// Runs `src` as `menu.strand`. `None` where the compositor `kind` takes
    /// no virtual pointer or keyboard, unless a click is required.
    fn start(kind: &str, src: &str) -> Option<Self> {
        let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
        let socket = runtime.join(std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY"));
        let globals = registry(&socket);
        let missing: Vec<_> = [
            "zwlr_virtual_pointer_manager_v1",
            "zwp_virtual_keyboard_manager_v1",
        ]
        .into_iter()
        .filter(|g| !globals.iter().any(|i| i == g))
        .collect();
        if !missing.is_empty() {
            let msg = format!("matrix: {kind} offers no {missing:?}: no menu is clicked here");
            assert!(
                !click_required(),
                "{msg} (STRAND_MATRIX_REQUIRE_CLICK is set)"
            );
            eprintln!("{msg}");
            return None;
        }
        static RUNS: AtomicU32 = AtomicU32::new(0);
        let run = RUNS.fetch_add(1, Ordering::Relaxed);
        let name = format!("strand-matrix-menu-{}-{run}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let sock = dir.join("strand.sock");
        let (strand, log, _bus) = launch_strand(
            &dir,
            &[("menu.strand", src)],
            &[
                ("STRAND_SOCKET", sock.clone().into_os_string()),
                ("STRAND_LOG", "debug".into()),
            ],
        );
        let outputs = match &live() {
            Some(l) => l.outputs(),
            None => {
                let img = grab(None, &dir).expect("grim on labwc");
                vec![Output {
                    name: String::new(),
                    x: 0,
                    y: 0,
                    w: img.w as u32,
                    h: img.h as u32,
                    focused: true,
                }]
            }
        };
        let span = |low: fn(&Output) -> i64, size: fn(&Output) -> i64| {
            let from = outputs.iter().map(low).min().unwrap_or(0);
            let to = outputs.iter().map(|o| low(o) + size(o)).max().unwrap_or(0);
            (from, (to - from) as u32)
        };
        let (left, w) = span(|o| i64::from(o.x), |o| i64::from(o.w));
        let (top, h) = span(|o| i64::from(o.y), |o| i64::from(o.h));
        Some(Self {
            d: Driven { strand, log, sock },
            layout: (left, top, w, h),
            pointer: support::pointer::Pointer::new(&socket),
            keyboard: support::keyboard::Keyboard::new(&socket, &dir),
            dir,
            outputs,
            _bus,
        })
    }

    /// The middle of what is drawn in `colour`, once it is, in the layout.
    fn middle_of(&mut self, what: &str, colour: [u8; 3]) -> (u32, u32) {
        let mut found = None;
        until(&format!("{what} drawn"), || {
            self.d.alive();
            found = drawn_box(&self.outputs, &self.dir, colour);
            found
                .map(|_| ())
                .ok_or_else(|| format!("not drawn\n{}", self.d.log_text()))
        });
        let [x, y, w, h] = found.expect("drawn");
        let (left, top, ..) = self.layout;
        ((x + w / 2 - left) as u32, (y + h / 2 - top) as u32)
    }

    fn click(&mut self, (x, y): (u32, u32)) {
        let (_, _, w, h) = self.layout;
        self.pointer.click(x, y, w, h);
    }

    /// A click held for `ms`, as a hand's is: about a tenth of a second.
    fn click_for(&mut self, (x, y): (u32, u32), ms: u64) {
        let (_, _, w, h) = self.layout;
        self.pointer.press(x, y, w, h);
        std::thread::sleep(Duration::from_millis(ms));
        self.pointer.release();
    }

    /// `path` is `want`, and still is once whatever would change it has.
    fn stays(&mut self, path: &str, want: &str) {
        self.d.reads(path, want);
        std::thread::sleep(Duration::from_millis(700));
        let now = self.d.cli(&["get", path]);
        assert_eq!(now.as_deref(), Some(want), "{path}\n{}", self.d.log_text());
    }
}

/// (final-review) A popup opened by a click, on every compositor of the
/// matrix: it stays (Hyprland and labwc take the keyboard from its panel to
/// give it to the popup, which closed it as a click away), what is typed
/// reaches the field in it (niri sent it nowhere), Escape closes it, and a
/// second click on its button does.
#[test]
fn a_menu_opened_by_a_click_stays_and_takes_keys() {
    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        skipped("the popup click test");
        return;
    };
    let Some(mut c) = Clicked::start(&kind, MENU_SRC) else {
        return;
    };
    let (x, y) = c.middle_of("the button", [0x20, 0xc0, 0x50]);
    // A pointer just made may reach no surface with its first button: it is
    // over the button a moment before.
    let (_, _, w, h) = c.layout;
    c.pointer.motion(x + 5, y, w, h);
    std::thread::sleep(Duration::from_millis(300));

    for closed_by in ["Escape", "a second click"] {
        c.click((x, y));
        c.middle_of("the menu", [0x30, 0x50, 0xe0]);
        c.stays("menu.menu", "true");
        assert!(c.d.cli(&["set", "menu.typed", ""]).is_some());
        c.keyboard.type_text("ab");
        c.d.reads("menu.typed", "ab");
        if closed_by == "Escape" {
            c.keyboard.press("Escape");
        } else {
            c.click((x, y));
        }
        eprintln!("matrix: {kind}: the menu took its keys, closed by {closed_by}");
        c.d.reads("menu.menu", "false");
        until("the menu gone", || {
            match drawn_box(&c.outputs, &c.dir, [0x30, 0x50, 0xe0]) {
                None => Ok(()),
                Some(b) => Err(format!("still drawn {b:?}\n{}", c.d.log_text())),
            }
        });
    }
}

/// (final-review) A panel's two menus, on every compositor of the matrix: a
/// quick click on the second one's button as the first is open leaves the
/// second open (niri was still taking the keyboard from the first, which
/// closed it; at 1 ms it has not begun to), and a choice made in it closes the menu and not the panel (a
/// panel with no `keyboard:` of its own lost the one it had for the menu).
#[test]
fn a_panels_menus_take_turns_and_leave_it_open() {
    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        skipped("the test of a panel's menus");
        return;
    };
    for keyboard in ["none", "on_demand", "exclusive"] {
        let src = format!(
            "export state p = false\n\
             export state a = false\n\
             export state b = false\n\
             panel Dash {{ open: <-> p; keyboard: {keyboard}; anchor: top; width: 600; height: 48; bg: #204060\n\
               row {{ gap: 300\n\
                 box {{ width: 100; height: 40; bg: #20c050; on click {{ a = !a }}\n\
                   popup {{ open: <-> a; width: 120; height: 100; bg: #3050e0 }}\n\
                 }}\n\
                 box {{ width: 100; height: 40; bg: #c0a020; on click {{ b = !b }}\n\
                   popup {{ open: <-> b; width: 120; height: 100\n\
                     box {{ width: 120; height: 100; bg: #c03080; on click {{ b = false }} }}\n\
                   }}\n\
                 }}\n\
               }}\n\
             }}\n"
        );
        let Some(mut c) = Clicked::start(&kind, &src) else {
            return;
        };
        until("the panel is asked for", || {
            c.d.alive();
            let ok = c.d.cli(&["set", "menu.p", "true"]).is_some();
            ok.then_some(()).ok_or_else(|| c.d.log_text())
        });
        let first = c.middle_of("the first button", [0x20, 0xc0, 0x50]);
        let second = c.middle_of("the second button", [0xc0, 0xa0, 0x20]);
        let (_, _, w, h) = c.layout;
        c.pointer.motion(first.0 + 5, first.1, w, h);
        std::thread::sleep(Duration::from_millis(300));
        for held in [1, 8, 45] {
            c.click(first);
            c.middle_of("the first menu", [0x30, 0x50, 0xe0]);
            c.stays("menu.a", "true");
            // Hyprland keeps the click that ends a menu: the next one counts,
            // once the pointer has moved.
            for moved in [0, 3] {
                c.pointer.press(second.0 + moved, second.1, w, h);
                std::thread::sleep(Duration::from_millis(held));
                c.pointer.release();
                std::thread::sleep(Duration::from_millis(500));
                if kind != "hyprland" || c.d.cli(&["get", "menu.b"]).as_deref() == Some("true") {
                    break;
                }
            }
            c.stays("menu.b", "true");
            c.d.reads("menu.a", "false");
            let entry = c.middle_of("the second menu", [0xc0, 0x30, 0x80]);
            c.click(entry);
            c.d.reads("menu.b", "false");
            c.stays("menu.p", "true");
            eprintln!("matrix: {kind}: `keyboard: {keyboard}`, held {held} ms: the panel stays");
        }
    }
}

/// (final-review) A panel opened by a click while another program's window
/// has the keyboard, on every compositor of the matrix: it stays (sway gives
/// an `on_demand` one the keyboard and takes it back at once, which closed
/// it as a click away), and stays as it is used and changes size (sway
/// arranges its layers then). One that takes the keyboard has it from the
/// start and closes at a click on the window, at a click on its button, held
/// for any time, and as another panel or a launcher opens, which stays. A
/// menu opened from the bar over it takes the keys.
#[test]
fn a_panel_opened_over_a_window_stays() {
    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        skipped("the test of a panel over a window");
        return;
    };
    // All on one monitor: `focused` goes with the clicks on the window.
    let on = live().and_then(|l| Some(format!("{:?}", l.outputs().first()?.name)));
    let on = on.unwrap_or("all".into());
    for keyboard in ["on_demand", "exclusive", "none"] {
        let name = format!("strand-matrix-app-{}-{keyboard}", std::process::id());
        let app_dir = std::env::temp_dir().join(name);
        let app_src = "window App { open: true; width: 500; height: 400; bg: #c03080 }\n";
        let sock = app_dir.join("strand.sock").into_os_string();
        let (_app, _, _bus) = launch_strand(
            &app_dir,
            &[("app.strand", app_src)],
            &[("STRAND_SOCKET", sock)],
        );
        let src = format!(
            "export state p = false\n\
             export state tall = false\n\
             export state typed = \"\"\n\
             export state q = false\n\
             export state launch = false\n\
             export state m = false\n\
             export state mtyped = \"\"\n\
             bar Top {{ screens: {on}; edge: top; height: 48; bg: #204060\n\
               row {{ gap: 50\n\
                 box {{ width: 100; height: 40; bg: #20c050; on click {{ p = !p }} }}\n\
                 box {{ width: 100; height: 40; bg: #c0a020; on click {{ q = !q }} }}\n\
                 box {{ width: 100; height: 40; bg: #a04040; on click {{ m = !m }}\n\
                   popup {{ open: <-> m; width: 120; height: 100; bg: #40a0a0\n\
                     input {{ width: 100; focus: true; text: <-> mtyped }}\n\
                   }}\n\
                 }}\n\
               }}\n\
             }}\n\
             panel Other {{ screens: {on}; open: <-> q; keyboard: {keyboard}; anchor: bottom_right; layer: overlay\n\
               box {{ width: 200; height: 100; bg: #80e0e0 }}\n\
             }}\n\
             panel Launcher {{ screens: {on}; open: <-> launch; keyboard: exclusive; anchor: bottom; layer: overlay\n\
               box {{ width: 200; height: 100; bg: #e0e080 }}\n\
             }}\n\
             panel Control {{ screens: {on}; open: <-> p; keyboard: {keyboard}; anchor: top_right; layer: overlay\n\
               box {{ width: 200; height: tall ? 240 : 160; bg: #3050e0; on click {{ tall = !tall }}\n\
                 input {{ width: 100; focus: true; text: <-> typed }}\n\
               }}\n\
             }}\n"
        );
        let Some(mut c) = Clicked::start(&kind, &src) else {
            return;
        };
        let app = c.middle_of("the window", [0xc0, 0x30, 0x80]);
        let button = c.middle_of("the button", [0x20, 0xc0, 0x50]);
        c.click(app);
        std::thread::sleep(Duration::from_millis(300));
        let (_, _, w, h) = c.layout;
        c.pointer.motion(button.0 + 5, button.1, w, h);
        std::thread::sleep(Duration::from_millis(300));

        c.click(button);
        let panel = c.middle_of("the panel", [0x30, 0x50, 0xe0]);
        c.stays("menu.p", "true");
        let keys = keyboard != "none";
        if keys {
            c.keyboard.type_text("ab");
            c.d.reads("menu.typed", "ab");
        }
        for tall in ["true", "false"] {
            c.click(panel);
            c.d.reads("menu.tall", tall);
            c.stays("menu.p", "true");
        }
        if keys {
            c.keyboard.type_text("cd");
            c.d.reads("menu.typed", "abcd");
            c.click(app);
            c.stays("menu.p", "false");
        }
        // Its button closes it too, however long it is held, and it opens
        // again.
        for held in [90, 5] {
            if keys || held == 5 {
                c.click_for(button, held);
                c.stays("menu.p", "true");
            }
            c.click_for(button, held);
            c.stays("menu.p", "false");
        }
        // Another panel or a launcher opened over it, by a click or by a
        // shortcut, stays, and it closes. (Of two `exclusive` ones niri
        // leaves the keyboard with the first, and Hyprland gives a click
        // that closes one no release.)
        let other = c.middle_of("the other button", [0xc0, 0xa0, 0x20]);
        for (path, clicked) in [("q", true), ("q", false), ("launch", false)] {
            if keyboard != "on_demand" {
                break;
            }
            let path = &format!("menu.{path}");
            c.click(button);
            c.stays("menu.p", "true");
            if clicked {
                c.click_for(other, 90);
            } else {
                assert!(c.d.cli(&["set", path, "true"]).is_some(), "set {path}");
            }
            c.stays(path, "true");
            c.d.reads("menu.p", "false");
            assert!(c.d.cli(&["set", path, "false"]).is_some(), "set {path}");
            c.stays(path, "false");
        }
        if keyboard == "on_demand" {
            let menus = c.middle_of("the menu's button", [0xa0, 0x40, 0x40]);
            c.click(button);
            c.stays("menu.p", "true");
            c.click_for(menus, 90);
            c.middle_of("the bar's menu", [0x40, 0xa0, 0xa0]);
            c.stays("menu.m", "true");
            c.d.reads("menu.p", "false");
            c.keyboard.type_text("ef");
            c.d.reads("menu.mtyped", "ef");
            c.keyboard.press("Escape");
            c.d.reads("menu.m", "false");
        }
        eprintln!("matrix: {kind}: `keyboard: {keyboard}`: the panel stays over a window");
        let _ = std::fs::remove_dir_all(&app_dir);
    }
}

/// (oi-window) `w.move()` and `w.resize(bottom_right)` against every
/// compositor of the matrix, on a floating `window` of strand's own: a
/// press held on it (a virtual pointer's) asks the compositor's
/// interactive move or resize with that press's serial, the pointer then
/// drags it and lets go. The compositor's own report (sway's tree,
/// Hyprland's `j/clients`, niri's `windows`; labwc has none) and what it
/// shows (grim) must have the window moved by the drag, then sized by it
/// from its bottom-right corner, its top-left kept; what it shows is
/// strand's own buffer, so the resize's configure was taken and drawn.
#[test]
fn a_window_moves_and_resizes_from_its_own_press() {
    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        skipped("the window move and resize test");
        return;
    };
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
    let socket = runtime.join(std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY"));
    if !registry(&socket)
        .iter()
        .any(|i| i == "zwlr_virtual_pointer_manager_v1")
    {
        let msg = format!(
            "matrix: {kind} offers no zwlr_virtual_pointer_manager_v1: a window's move and \
             resize are not tested here"
        );
        assert!(
            !click_required(),
            "{msg} (STRAND_MATRIX_REQUIRE_CLICK is set)"
        );
        eprintln!("{msg}");
        return;
    }
    // labwc: no IPC, so what it shows is its word.
    let live = live();
    let dir = std::env::temp_dir().join(format!("strand-matrix-drag-{}", std::process::id()));
    let sock = dir.join("strand.sock");
    // `debug`: a failure shows each press, release, enter and leave the
    // compositor gave strand, and each move or resize handed to it.
    let (strand, log, _bus) = launch_strand(
        &dir,
        &[("drag.strand", DRAG_SRC)],
        &[
            ("STRAND_SOCKET", sock.clone().into_os_string()),
            ("STRAND_LOG", "debug".into()),
        ],
    );
    let mut d = Driven { strand, log, sock };
    let outputs = match &live {
        Some(l) => l.outputs(),
        None => {
            let img = grab(None, &dir).expect("grim on labwc");
            vec![Output {
                name: String::new(),
                x: 0,
                y: 0,
                w: img.w as u32,
                h: img.h as u32,
                focused: true,
            }]
        }
    };
    let ipc = |live: &Option<Live>| -> Option<[i64; 4]> {
        compositor_window(live.as_ref()?.kind, DRAG_APP)?.1
    };
    until("the window drawn", || {
        d.alive();
        drawn_box(&outputs, &dir, DRAG_BG)
            .map(|_| ())
            .ok_or_else(|| format!("not drawn\n{}", d.log_text()))
    });
    if let Some(l) = &live {
        if compositor_floats(l.kind, DRAG_APP) != Some(true) {
            float_window(l.kind, DRAG_APP);
        }
        until("the window floats", || {
            match compositor_floats(l.kind, DRAG_APP) {
                Some(true) => Ok(()),
                other => Err(format!("{other:?}\n{}", on_screen(&kind))),
            }
        });
    }
    // Let go of its fixed size: it stays floating, and can be resized.
    assert!(
        d.cli(&["set", "drag.fixed", "false"]).is_some(),
        "{}",
        d.log_text()
    );
    d.reads("drag.fixed", "false");
    // Where it is drawn and where the compositor says it is, alike in two
    // looks a moment apart.
    let settled = |d: &mut Driven, what: &str| -> ([i64; 4], Option<[i64; 4]>) {
        let mut last = None;
        until(what, || {
            d.alive();
            std::thread::sleep(Duration::from_millis(150));
            let seen = (
                drawn_box(&outputs, &dir, DRAG_BG).ok_or("not drawn")?,
                ipc(&live),
            );
            if last == Some(seen) {
                return Ok(());
            }
            last = Some(seen);
            Err(format!("drawn {:?}, {kind} says {:?}", seen.0, seen.1))
        });
        let seen = last.expect("a look");
        eprintln!(
            "matrix: {kind}: {what}: drawn {:?}, {kind} says {:?}",
            seen.0, seen.1
        );
        seen
    };
    let (b0, r0) = settled(&mut d, "the floating window");
    if live.is_some() {
        assert!(
            r0.is_some(),
            "{kind} reports no place for a floating window"
        );
    }

    // The virtual pointer (its first button may reach no surface: one on
    // the desktop, away from the window, first; not on labwc, where a
    // button on the desktop opens its root menu, which takes the next).
    let left = outputs.iter().map(|o| i64::from(o.x)).min().unwrap_or(0);
    let top = outputs.iter().map(|o| i64::from(o.y)).min().unwrap_or(0);
    let right = outputs
        .iter()
        .map(|o| i64::from(o.x) + i64::from(o.w))
        .max()
        .unwrap_or(0);
    let bottom = outputs
        .iter()
        .map(|o| i64::from(o.y) + i64::from(o.h))
        .max()
        .unwrap_or(0);
    let at = |x: i64, y: i64| {
        (
            (x - left).max(0) as u32,
            (y - top).max(0) as u32,
            (right - left) as u32,
            (bottom - top) as u32,
        )
    };
    let mut pointer = support::pointer::Pointer::new(&socket);
    let home = outputs
        .iter()
        .find(|o| {
            let (cx, cy) = (b0[0] + b0[2] / 2, b0[1] + b0[3] / 2);
            cx >= i64::from(o.x)
                && cx < i64::from(o.x) + i64::from(o.w)
                && cy >= i64::from(o.y)
                && cy < i64::from(o.y) + i64::from(o.h)
        })
        .cloned()
        .unwrap_or_else(|| outputs[0].clone());
    let (x, y, w, h) = at(
        i64::from(home.x) + 8,
        i64::from(home.y) + i64::from(home.h) - 8,
    );
    if live.is_some() {
        pointer.click(x, y, w, h);
    } else {
        pointer.motion(x, y, w, h);
    }
    std::thread::sleep(Duration::from_millis(200));

    // A press held at `from` until strand has asked (its `asks`-th ask),
    // then the pointer dragged by `by` from where the compositor's grab
    // began, then let go. The grab begins when the compositor takes the
    // ask, which nothing shows until the pointer moves, so no wait orders
    // the two: the pointer goes a tenth of `by` at a time, the window
    // looked at while it rests, until the window (drawn as `pre` before
    // the press) has moved (with `resize`, changed size). The grab began
    // where the pointer is less that change, at whichever step it began;
    // the pointer then goes on to there plus `by`, and lets go.
    let mut drag = |d: &mut Driven,
                    pre: [i64; 4],
                    from: (i64, i64),
                    by: (i64, i64),
                    asks: u32,
                    resize: bool| {
        // A pixel off first, as a hand never presses where a drag
        // let go without moving: Hyprland gives the pointer back to
        // the window it just moved (its leave came after the release)
        // only on a motion, and a press with no motion before it
        // reaches no window.
        let (x, y, w, h) = at(from.0 + 1, from.1);
        pointer.motion(x, y, w, h);
        let (x, y, w, h) = at(from.0, from.1);
        pointer.press(x, y, w, h);
        d.reads("drag.asks", &asks.to_string());
        let mut now = from;
        let mut began = None;
        for i in 1..=10 {
            now = (from.0 + by.0 * i / 10, from.1 + by.1 * i / 10);
            let (x, y, w, h) = at(now.0, now.1);
            pointer.motion(x, y, w, h);
            let (b, _) = settled(d, &format!("the drag's step {i}"));
            let change = if resize {
                (b[2] - pre[2], b[3] - pre[3])
            } else {
                (b[0] - pre[0], b[1] - pre[1])
            };
            if change != (0, 0) {
                began = Some((now.0 - change.0, now.1 - change.1));
                break;
            }
        }
        let Some(began) = began else {
            panic!(
                "the window never {} while the press was dragged by {by:?}\n{}",
                if resize { "changed size" } else { "moved" },
                d.log_text()
            );
        };
        eprintln!("matrix: {kind}: the grab began at {began:?} (the press at {from:?})");
        let to = (began.0 + by.0, began.1 + by.1);
        let start = now;
        for i in 1..=10 {
            let (x, y, w, h) = at(
                start.0 + (to.0 - start.0) * i / 10,
                start.1 + (to.1 - start.1) * i / 10,
            );
            pointer.motion(x, y, w, h);
            std::thread::sleep(Duration::from_millis(30));
        }
        pointer.release();
    };
    let centre = |b: [i64; 4]| (b[0] + b[2] / 2, b[1] + b[3] / 2);

    // `w.move()`: toward the middle of its output, so it stays on it.
    let mid = (
        i64::from(home.x) + i64::from(home.w) / 2,
        i64::from(home.y) + i64::from(home.h) / 2,
    );
    let (cx, cy) = centre(b0);
    let by = (
        if cx <= mid.0 { 90 } else { -90 },
        if cy <= mid.1 { 60 } else { -60 },
    );
    drag(&mut d, b0, (cx, cy), by, 1, false);
    let shifted = |b: [i64; 4]| [b[0] + by.0, b[1] + by.1, b[2], b[3]];
    let want = (shifted(b0), r0.map(shifted));
    until("moved by the drag", || {
        d.alive();
        let seen = (
            drawn_box(&outputs, &dir, DRAG_BG).ok_or("not drawn")?,
            ipc(&live),
        );
        let ok = near(seen.0, want.0, 6)
            && match (seen.1, want.1) {
                (Some(a), Some(b)) => near(a, b, 6),
                (None, None) => true,
                _ => false,
            };
        if ok {
            Ok(())
        } else {
            Err(format!(
                "want drawn {:?}, {kind} {:?}; drawn {:?}, {kind} says {:?}\n{}",
                want.0,
                want.1,
                seen.0,
                seen.1,
                d.log_text()
            ))
        }
    });
    let (b1, r1) = settled(&mut d, "moved");
    let pointer_log = |d: &Driven| {
        d.log_text()
            .lines()
            .filter(|l| l.contains("pointer: ") || l.contains("handed to the compositor"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    eprintln!(
        "matrix: {kind}: what strand heard of the pointer by the move's end:\n{}",
        pointer_log(&d)
    );

    // `w.resize(bottom_right)`: smaller by the drag, its top-left kept
    // (smaller, so it stays on its output whatever the compositor gave).
    assert!(
        d.cli(&["set", "drag.resizing", "true"]).is_some(),
        "{}",
        d.log_text()
    );
    d.reads("drag.resizing", "true");
    let by = (-60, -40);
    drag(&mut d, b1, centre(b1), by, 2, true);
    let sized = |b: [i64; 4]| [b[0], b[1], b[2] + by.0, b[3] + by.1];
    let want = (sized(b1), r1.map(sized));
    until("resized by the drag", || {
        d.alive();
        let seen = (
            drawn_box(&outputs, &dir, DRAG_BG).ok_or("not drawn")?,
            ipc(&live),
        );
        let ok = near(seen.0, want.0, 6)
            && match (seen.1, want.1) {
                (Some(a), Some(b)) => near(a, b, 6),
                (None, None) => true,
                _ => false,
            };
        if ok {
            Ok(())
        } else {
            Err(format!(
                "want drawn {:?}, {kind} {:?}; drawn {:?}, {kind} says {:?}\n{}",
                want.0,
                want.1,
                seen.0,
                seen.1,
                d.log_text()
            ))
        }
    });
    settled(&mut d, "resized");
    drop(d);
}

/// (lockmon) A `wm::run` of the test's own, for what the stores give
/// only to a reader that shows it (`wm.mode`, `keyboard.layout` and
/// `keyboard.layouts` are streams): its mirror, and its requests'
/// replies.
struct OwnWm {
    tokio: tokio::runtime::Runtime,
    mirror: Arc<std::sync::Mutex<wm::Mirror>>,
    tx: tokio::sync::mpsc::UnboundedSender<WmRequest>,
    service: tokio::task::JoinHandle<()>,
}

impl OwnWm {
    fn start() -> OwnWm {
        let tokio = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let mirror = Arc::new(std::sync::Mutex::new(wm::Mirror::default()));
        let m = mirror.clone();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let service = tokio.spawn(async move {
            let _ = wm::run(
                WmConfig::from_env(None),
                move |batch: Vec<wm::WmChange>| {
                    let mut m = m.lock().unwrap();
                    for c in &batch {
                        m.apply(c).unwrap();
                    }
                },
                rx,
            )
            .await;
        });
        OwnWm {
            tokio,
            mirror,
            tx,
            service,
        }
    }

    /// Polls until `f` holds of the mirror; the mirror explains a
    /// timeout.
    fn until(&self, what: &str, f: impl Fn(&wm::Mirror) -> bool) {
        until(what, || {
            let m = self.mirror.lock().unwrap();
            if f(&m) {
                Ok(())
            } else {
                Err(format!(
                    "mode {:?}, layout {:?}, layouts {:?}, sources {:?}",
                    m.mode, m.keyboard_layout, m.keyboard_layouts, m.sources
                ))
            }
        });
    }

    fn mirror(&self) -> wm::Mirror {
        self.mirror.lock().unwrap().clone()
    }

    /// The adapter's reply to `action`.
    fn ask(&self, action: WmAction) -> Result<(), WmError> {
        let (req, reply) = WmRequest::new(action);
        self.tx.send(req).unwrap();
        self.tokio
            .block_on(async { tokio::time::timeout(PATIENCE, reply).await })
            .expect("a reply in time")
    }
}

impl Drop for OwnWm {
    fn drop(&mut self) {
        self.service.abort();
    }
}

/// (lockmon) `wm.mode`, `keyboard.layout` and `keyboard.layouts`, and
/// `keyboard.set_layout(i)` / `next_layout()`, on every compositor of the
/// matrix, against its own report: sway's binding mode (the matrix
/// config's `matrix` mode, entered and left) and its first keyboard's
/// layouts (`get_inputs`, of a virtual keyboard naming two plugged in,
/// since a headless sway has no devices);
/// niri, which has no modes, its `keyboard-layouts` (the matrix config's
/// `us,de`), switched both ways; Hyprland's default submap (null) and its
/// main keyboard's active keymap (`j/devices`). labwc has no IPC: no
/// mode, no layouts, and a switch is `Unsupported`.
#[test]
fn modes_and_layouts_follow_the_compositor() {
    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        skipped("the mode and layout test");
        return;
    };
    let own = OwnWm::start();
    own.until("the first state", |m| !m.workspaces.is_empty());
    let Some(live) = live() else {
        let m = own.mirror();
        assert_eq!(m.mode, None, "{kind}");
        assert_eq!(m.keyboard_layout, None, "{kind}");
        assert!(m.keyboard_layouts.is_empty(), "{kind}");
        assert!(
            matches!(
                own.ask(WmAction::SwitchLayout(wm::LayoutSwitch::Next)),
                Err(WmError::Unsupported(_))
            ),
            "{kind} cannot switch layouts"
        );
        return;
    };
    own.until("connected", |m| m.sources.connected);
    // Every compositor starts in its default mode: none.
    assert_eq!(own.mirror().mode, None, "{kind}");
    match live.kind {
        Kind::Sway => {
            run("swaymsg", &["mode", "matrix"]);
            own.until("sway's matrix mode", |m| {
                m.mode.as_deref() == Some("matrix")
            });
            run("swaymsg", &["mode", "default"]);
            own.until("sway's default mode", |m| m.mode.is_none());
            // (lockmon review) A headless sway has no keyboard: one is
            // plugged in (a virtual keyboard whose keymap names two
            // layouts), so the layouts compared are sway's own, not two
            // empty lists. A virtual keyboard's keymap comes after its
            // `added` event and sway sends no `xkb_keymap` for it, so a
            // connection made once sway lists its layouts reads them
            // (`get_inputs`), as at a session's start.
            let dir = tempfile::tempdir().expect("a keymap dir");
            let _keyboard = support::keyboard::Keyboard::with_layouts(
                &live.socket,
                dir.path(),
                &["English (US)", "German"],
            );
            // The first keyboard that names layouts (sway may put a null
            // in), as the adapter reads `get_inputs`.
            let sways = || -> Vec<String> {
                let inputs = json("swaymsg", &["-t", "get_inputs", "-r"]);
                inputs
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|i| i["type"] == "keyboard")
                    .map(|i| {
                        i["xkb_layout_names"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|n| n.as_str().map(str::to_string))
                            .collect::<Vec<_>>()
                    })
                    .find(|n| !n.is_empty())
                    .unwrap_or_default()
            };
            until("sway's keyboard names its layouts", || {
                let n = sways();
                (!n.is_empty())
                    .then_some(())
                    .ok_or_else(|| format!("sway lists no layouts: {n:?}"))
            });
            let names = sways();
            assert_eq!(names, ["English (US)", "German"], "sway's own report");
            let fresh = OwnWm::start();
            fresh.until("sway's layouts", |m| m.keyboard_layouts == names);
            drop(fresh);
            eprintln!("matrix: sway's layouts: {names:?}");
        }
        Kind::Niri => {
            let niri = || {
                let l = json("niri", &["msg", "--json", "keyboard-layouts"]);
                let names: Vec<String> = l["names"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(text)
                    .collect();
                let idx = l["current_idx"].as_u64().unwrap_or(0) as usize;
                (names, idx)
            };
            let (names, idx) = niri();
            assert_eq!(names.len(), 2, "the matrix config's us,de: {names:?}");
            own.until("niri's layouts", |m| {
                m.keyboard_layouts == names && m.keyboard_layout.as_ref() == names.get(idx)
            });
            for to in [
                wm::LayoutSwitch::Index(1),
                wm::LayoutSwitch::Next,
                wm::LayoutSwitch::Next,
            ] {
                let want = match to {
                    wm::LayoutSwitch::Index(i) => i as usize,
                    _ => (niri().1 + 1) % names.len(),
                };
                assert_eq!(own.ask(WmAction::SwitchLayout(to)), Ok(()), "{to:?}");
                until("niri switched", || {
                    let (_, now) = niri();
                    (now == want)
                        .then_some(())
                        .ok_or_else(|| format!("niri is on {now}, not {want}"))
                });
                own.until("the switch in keyboard.layout", |m| {
                    m.keyboard_layout.as_ref() == names.get(want)
                });
                eprintln!("matrix: niri's layout {to:?}: {:?}", names.get(want));
            }
            assert_eq!(own.mirror().mode, None, "niri has no modes");
        }
        Kind::Hyprland => {
            let devices = json("hyprctl", &["-j", "devices"]);
            let keyboards: Vec<&Value> = devices["keyboards"]
                .as_array()
                .into_iter()
                .flatten()
                .collect();
            let keyboard = keyboards
                .iter()
                .find(|k| k["main"] == true)
                .or(keyboards.first());
            let want = keyboard
                .map(|k| text(&k["active_keymap"]))
                .filter(|l| !l.is_empty());
            // (lockmon review) Where Hyprland has a keyboard, it names a
            // layout: the comparison is not `None == None`.
            if keyboard.is_some() {
                assert!(
                    want.is_some(),
                    "Hyprland's keyboard names no layout: {devices}"
                );
            }
            own.until("Hyprland's main keyboard's layout", |m| {
                m.keyboard_layout == want
            });
            eprintln!("matrix: Hyprland's layout: {want:?}");
        }
    }
}

/// (lockmon) `idle.after(t)` and a surface's `inhibit_idle` on every
/// compositor of the matrix. Where `ext_idle_notifier_v1` is offered,
/// the seat (no input reaches a headless compositor) is idle after
/// 300 ms; a panel with `inhibit_idle: true` holds a timeout read while
/// it shows back, and turned off in place lets the seat go idle again.
/// A compositor without `zwp_idle_inhibit_manager_v1` gets no inhibitor
/// and goes idle anyway; one without the notifier is `available: false`
/// and never idle (the documented fallbacks).
#[test]
fn idle_follows_the_compositor_and_a_surface_holds_it_awake() {
    use strand_scene::{NodeId, NodeKind, Prop, PropValue, SurfaceChange, SurfaceSpec};
    use strand_surface::{Config, SurfaceManager};
    use wayland_client::Connection;

    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        skipped("the idle test");
        return;
    };
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
    let socket = runtime.join(std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY"));
    let offered = registry(&socket);
    let has = |i: &str| offered.iter().any(|o| o == i);
    let rt = Runtime::new();
    let s = Services::new(&rt, Buses::none(), || {});
    let b = Builtin::register(&s, &rt);
    let d = b.idle.dynamic();
    b.idle.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)), "the first read");
    let after = |t: Duration| -> bool {
        s.pump(&rt);
        rt.flush();
        match d.call(&rt, "after", &[Data::Duration(t)]) {
            Some(Ok(Data::Bool(b))) => b,
            other => panic!("idle.after: {other:?}"),
        }
    };
    let available = || {
        s.pump(&rt);
        rt.flush();
        b.idle.cells().available.get_untracked(&rt)
    };
    if !has("ext_idle_notifier_v1") {
        until("idle unavailable", || match available() {
            Ok(false) if b.idle.starts() > 0 => Ok(()),
            got => Err(format!("available: {got:?}")),
        });
        assert!(!after(Duration::from_millis(1)), "{kind}: never idle");
        eprintln!("matrix: {kind} offers no ext_idle_notifier_v1: idle.after is false");
        b.idle.release(&rt);
        s.shutdown();
        return;
    }
    until("idle available", || match available() {
        Ok(true) => Ok(()),
        got => Err(format!("available: {got:?}")),
    });
    let short = Duration::from_millis(300);
    let started = Instant::now();
    assert!(!after(short), "{kind}: idle before its first notification");
    until("idle after 300 ms", || {
        after(short).then_some(()).ok_or_else(|| "not idle".into())
    });
    assert!(started.elapsed() >= short, "{:?}", started.elapsed());
    eprintln!("matrix: {kind} went idle after {:?}", started.elapsed());

    // `panel Caffeine { inhibit_idle: true; 40 × 40 }`.
    let inhibits = has("zwp_idle_inhibit_manager_v1");
    let stream = std::os::unix::net::UnixStream::connect(&socket).expect("the compositor");
    let conn = Connection::from_socket(stream).expect("a connection");
    let mut mgr = SurfaceManager::with_connection(conn, BlueHost::default(), Config::default())
        .expect("the surface manager starts");
    const CAFFEINE: NodeId = NodeId::new(10, 0);
    let props: std::collections::HashMap<Prop, PropValue> = [
        (Prop::Name, PropValue::Text("Caffeine".into())),
        (Prop::Anchor, PropValue::Keyword("top_left".into())),
        (Prop::Width, PropValue::Number(40.0)),
        (Prop::Height, PropValue::Number(40.0)),
    ]
    .into_iter()
    .collect();
    let spec = |inhibit: bool| {
        let mut spec = SurfaceSpec::resolve(NodeKind::Panel, |p| props.get(&p));
        spec.inhibit_idle = inhibit;
        spec
    };
    mgr.state_mut()
        .apply_surface_change(CAFFEINE, SurfaceChange::Created(spec(true)));
    let ok = mgr
        .dispatch_until(PATIENCE, |s| {
            // Its inhibitor comes once the compositor answers its first
            // frame (strand-surface's idle.rs).
            s.surfaces()
                .iter()
                .any(|i| i.node == CAFFEINE && i.stats.commits > 0 && i.inhibits_idle == inhibits)
        })
        .expect("dispatch");
    assert!(ok, "{kind}: the panel: {:?}", mgr.state().surfaces());
    let shown = |mgr: &SurfaceManager<BlueHost>| {
        mgr.state()
            .surfaces()
            .iter()
            .find(|i| i.node == CAFFEINE)
            .map(|i| i.inhibits_idle)
    };
    assert_eq!(shown(&mgr), Some(inhibits), "{kind}: {offered:?}");
    // Its first frames shown, so the compositor counts it as visible.
    let _ = mgr.dispatch_until(Duration::from_millis(300), |_| false);
    // A timeout first read now, while the panel shows.
    let held = Duration::from_millis(400);
    if inhibits {
        let until_t = Instant::now() + held * 4;
        while Instant::now() < until_t {
            let _ = mgr.dispatch_until(Duration::from_millis(50), |_| false);
            assert!(!after(held), "{kind}: idle while a shown panel inhibits it");
        }
        eprintln!("matrix: {kind} held idle back for {:?}", held * 4);
    } else {
        eprintln!("matrix: {kind} offers no zwp_idle_inhibit_manager_v1: no inhibitor");
    }

    // Off in place: no inhibitor, and the seat goes idle.
    mgr.state_mut().apply_surface_change(
        CAFFEINE,
        SurfaceChange::Updated {
            spec: spec(false),
            recreate: false,
        },
    );
    assert_eq!(shown(&mgr), Some(false), "{kind}");
    until("idle without the inhibitor", || {
        let _ = mgr.dispatch_until(Duration::from_millis(20), |_| false);
        after(held).then_some(()).ok_or_else(|| "not idle".into())
    });
    mgr.state_mut()
        .apply_surface_change(CAFFEINE, SurfaceChange::Removed);
    let _ = mgr.dispatch_until(Duration::from_millis(100), |_| false);
    b.idle.release(&rt);
    s.shutdown();
}

/// (M4) `thumbnail w`'s capture, live: a tap on a real window through
/// `wm::capture` gets frames of it over the compositor's
/// ext-image-copy-capture, scaled down to cover the size asked for, in
/// the window's own colour (a capture of the wrong buffer, read before
/// `ready`, or all zeros fails it).
/// Skipped (with a message) on a niri before 26.12, which offers no
/// ext-image-copy-capture of toplevels; any other compositor without the
/// globals fails.
#[test]
fn a_window_is_captured_for_its_thumbnail() {
    use strand_services::wm::capture::{CaptureFrame, capture_window};
    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        skipped("the thumbnail capture test");
        return;
    };
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
    let socket = runtime.join(std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY"));
    let globals = {
        use wayland_client::Connection;
        use wayland_client::globals::registry_queue_init;
        let conn =
            Connection::from_socket(std::os::unix::net::UnixStream::connect(&socket).unwrap())
                .unwrap();
        let (globals, _queue) = registry_queue_init::<support::pointer::Client>(&conn).unwrap();
        globals
            .contents()
            .with_list(|l| l.iter().map(|g| g.interface.clone()).collect::<Vec<_>>())
    };
    let has = |i: &str| globals.iter().any(|g| g == i);
    if !(has("ext_image_copy_capture_manager_v1")
        && has("ext_foreign_toplevel_image_capture_source_manager_v1"))
    {
        // Only niri before 26.12 is known to offer none; anywhere else a
        // missing global is a regression the matrix must not pass.
        assert_eq!(
            kind, "niri",
            "{kind} offers no ext-image-copy-capture of toplevels (globals: {globals:?}); \
             only niri may skip the thumbnail test"
        );
        eprintln!(
            "\n*** {kind} offers no ext-image-copy-capture of toplevels: thumbnails skipped ***\n"
        );
        return;
    }
    const APP: &str = "strand-thumb";
    // An opaque colour no compositor background or border shares.
    const RGBA: [u8; 4] = [0x2a, 0x9d, 0x5c, 0xff];
    let _win = TestWindow::open_filled(&socket, APP, "thumbnail", RGBA);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mirror = Arc::new(std::sync::Mutex::new(wm::Mirror::default()));
        let m = mirror.clone();
        let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let service = tokio::spawn(wm::run(
            WmConfig::from_env(None),
            move |batch: Vec<wm::WmChange>| {
                let mut m = m.lock().unwrap();
                for c in &batch {
                    m.apply(c).unwrap();
                }
            },
            rx,
        ));
        let deadline = Instant::now() + PATIENCE;
        let id = loop {
            let found = mirror
                .lock()
                .unwrap()
                .window_by_app(APP)
                .map(|w| w.id.clone());
            if let Some(id) = found {
                break id;
            }
            assert!(Instant::now() < deadline, "{APP} never showed in wm::run");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let (tx, frames) = std::sync::mpsc::channel::<CaptureFrame>();
        let tap = capture_window(&id, (16, 16), move |f| {
            if let Some(f) = f {
                let _ = tx.send(f.clone());
            }
        });
        // A pixel as straight RGBA (frames are premultiplied BGRA; the
        // window is opaque).
        let at = |f: &CaptureFrame, x: u32, y: u32| -> [u8; 4] {
            let i = ((y * f.width + x) * 4) as usize;
            let p = &f.pixels[i..i + 4];
            [p[2], p[1], p[0], p[3]]
        };
        let centre = |f: &CaptureFrame| at(f, f.width / 2, f.height / 2);
        let near = |a: [u8; 4], b: [u8; 4]| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 3);
        // The window fills the size its compositor configures (a tile),
        // so the frame's centre is the window's own colour on every
        // compositor (its whole box, its buffer covering it).
        let coloured = |f: &CaptureFrame| near(centre(f), RGBA);
        // The first frame may come before the window's buffer is shown
        // (a compositor may capture the toplevel before its first
        // commit lands): the colour must arrive within the patience.
        let deadline = Instant::now() + PATIENCE;
        let mut last = None;
        let frame = loop {
            while let Ok(f) = frames.try_recv() {
                last = Some(f);
            }
            if let Some(f) = last.as_ref().filter(|f| f.width > 0 && coloured(f)) {
                break f.clone();
            }
            assert!(
                Instant::now() < deadline,
                "no frame of {APP} in its colour from {kind}: last (w, h, centre) {:?}",
                last.as_ref().map(|f| (f.width, f.height, centre(f)))
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        eprintln!(
            "matrix: {kind} captured {APP} at {}x{}",
            frame.width, frame.height
        );
        assert!(frame.width >= 1 && frame.height >= 1);
        assert!(
            frame.width.min(frame.height) <= 16,
            "scaled down to cover 16 x 16: {}x{}",
            frame.width,
            frame.height
        );
        assert_eq!(
            frame.pixels.len(),
            (frame.width * frame.height * 4) as usize
        );
        // The window is still now. Asked for anew at another size, as a
        // thumbnail in a panel that opens is, it comes again: the
        // compositor may keep a session's later frames until the window
        // changes.
        tokio::time::sleep(Duration::from_millis(500)).await;
        drop(tap);
        let (tx, frames) = std::sync::mpsc::channel::<CaptureFrame>();
        let tap = capture_window(&id, (32, 32), move |f| {
            if let Some(f) = f {
                let _ = tx.send(f.clone());
            }
        });
        let deadline = Instant::now() + PATIENCE;
        while !frames.try_iter().any(|f| coloured(&f)) {
            assert!(
                Instant::now() < deadline,
                "{kind} gave no frame of {APP}, a still window, to a later tap"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        drop(tap);
        service.abort();
    });
}

// ---- the bar ---------------------------------------------------------------

struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Img {
    w: usize,
    h: usize,
    rgb: Vec<u8>,
}

impl Img {
    fn ppm(ppm: &[u8]) -> Option<Img> {
        let mut nl = ppm.iter().enumerate().filter(|(_, b)| **b == b'\n');
        let (a, b, c) = (nl.next()?.0, nl.next()?.0, nl.next()?.0);
        let dims = std::str::from_utf8(&ppm[a + 1..b]).ok()?;
        let mut it = dims.split_whitespace().map(|v| v.parse::<usize>().ok());
        let (w, h) = (it.next()??, it.next()??);
        Some(Img {
            w,
            h,
            rgb: ppm.get(c + 1..c + 1 + w * h * 3)?.to_vec(),
        })
    }

    fn px(&self, x: usize, y: usize) -> [u8; 3] {
        if x >= self.w || y >= self.h {
            return [0; 3];
        }
        let i = (y * self.w + x) * 3;
        [self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]]
    }
}

fn dist(a: [u8; 3], b: [u8; 3]) -> i32 {
    (0..3).map(|i| (a[i] as i32 - b[i] as i32).abs()).sum()
}

/// The accent: clearly blue (the theme's accent on the light surface).
fn blue(p: [u8; 3]) -> bool {
    p[2] as i32 - p[0] as i32 > 40 && p[2] > 110
}

/// One workspace as the bar draws it.
#[derive(Clone, Debug, PartialEq)]
struct Drawn {
    focused: bool,
    occupied: bool,
}

/// The bar as drawn: its dots (left to right), whether a title follows
/// them, and each dot's left edge; `Err` while a dot is between sizes
/// (entering) or the dots cannot be read.
fn drawn(img: &Img) -> Result<(Vec<Drawn>, bool, Vec<usize>), String> {
    let bg = img.px(DOTS_X - 4, BAR_Y);
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut start = None;
    let mut x = DOTS_X - 2;
    loop {
        let on = dist(img.px(x, BAR_Y), bg) > 30;
        match (on, start) {
            (true, None) => start = Some(x),
            (false, Some(s)) => {
                runs.push((s, x));
                start = None;
            }
            (false, None) => {
                // More than the dots' 4 px gap since the last one: the
                // row ended.
                let last = runs.last().map_or(DOTS_X, |r| r.1);
                if x > last + 8 {
                    break;
                }
            }
            _ => {}
        }
        x += 1;
        if x > DOTS_X + 600 {
            return Err("no end to the dots".into());
        }
    }
    let mut dots = Vec::new();
    // Empty dots are $fg.alpha(0.25), occupied ones $fg.muted
    // ($fg.alpha(0.65)): further from the bar's background.
    let mut contrast = Vec::new();
    for &(a, b) in &runs {
        let w = b - a;
        let centre = img.px((a + b) / 2, BAR_Y);
        match w {
            6..=11 => {
                dots.push(Drawn {
                    focused: false,
                    occupied: false,
                });
                contrast.push(Some(dist(centre, bg)));
            }
            19..=29 if blue(centre) => {
                dots.push(Drawn {
                    focused: true,
                    occupied: false,
                });
                contrast.push(None);
            }
            _ => return Err(format!("a dot {w} px wide at x {a}: {runs:?}")),
        }
    }
    if contrast.iter().any(Option::is_some) {
        // A dot's contrast over the full `$fg`'s is its alpha: 0.25 empty,
        // 0.65 occupied, cut midway. `$fg` is the clock's ink: the pixel
        // of the centred clock furthest from the background.
        let mut ink = 0;
        for y in BAR_Y - 8..BAR_Y + 8 {
            for x in img.w / 2 - 120..img.w / 2 + 120 {
                let p = img.px(x, y);
                if !blue(p) {
                    ink = ink.max(dist(p, bg));
                }
            }
        }
        if ink < 150 {
            return Err(format!("no clock ink to weigh the dots by ({ink})"));
        }
        for (d, c) in dots.iter_mut().zip(&contrast) {
            if let Some(c) = c {
                d.occupied = *c as f32 / ink as f32 > 0.45;
            }
        }
    }
    // A title: ink right of the dots (after the 12 px gap).
    let from = runs.last().map_or(DOTS_X, |r| r.1) + 6;
    let mut ink = 0;
    for y in BAR_Y - 8..BAR_Y + 8 {
        for x in from..from + 160 {
            if dist(img.px(x, y), img.px(from - 3, BAR_Y)) > 60 {
                ink += 1;
            }
        }
    }
    Ok((dots, ink > 30, runs.iter().map(|r| r.0).collect()))
}

/// What the bar should draw for `real`. A focused dot's occupancy is not
/// drawn (the pill is the accent either way).
fn expected(real: &Real) -> (Vec<Drawn>, bool) {
    (
        real.workspaces
            .iter()
            .map(|w| Drawn {
                focused: w.focused,
                occupied: w.occupied && !w.focused,
            })
            .collect(),
        real.window.as_ref().is_some_and(|(_, t)| !t.is_empty()),
    )
}

/// `strand run` with the shell `files` and the extra environment `envs`,
/// in a home of its own under `dir`: the process, its log and the bus
/// its services use.
fn launch_strand(
    dir: &std::path::Path,
    files: &[(&str, &str)],
    envs: &[(&str, std::ffi::OsString)],
) -> (Proc, PathBuf, Option<PrivateBus>) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    let home = dir.join("home");
    let config = home.join(".config/strand");
    std::fs::create_dir_all(&config).unwrap();
    for (name, text) in files {
        std::fs::write(config.join(name), text).unwrap();
    }
    // The bar's other services (the tray, the portal) on a bus of
    // their own; battery and audio have no daemon here and stay at
    // their defaults.
    let bus = PrivateBus::start();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_strand"));
    cmd.arg("run")
        .arg(&config)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("PIPEWIRE_RUNTIME_DIR", dir.join("no-pipewire"))
        .env_remove("PIPEWIRE_REMOTE")
        .env_remove("STRAND_MOCK")
        .envs(envs.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null());
    match &bus {
        Some(bus) => drop(cmd.envs(bus.env())),
        None => drop(
            cmd.env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
                .env("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/nonexistent"),
        ),
    }
    let log = dir.join("strand.log");
    cmd.stderr(std::fs::File::create(&log).unwrap());
    (Proc(cmd.spawn().unwrap()), log, bus)
}

struct Bar<'a> {
    live: &'a Live,
    dir: PathBuf,
    log: PathBuf,
    shots: Option<PathBuf>,
    n: u32,
    strand: Proc,
    _bus: Option<PrivateBus>,
}

impl<'a> Bar<'a> {
    /// `strand run` with design.md's bar (one instance per output) in a
    /// home of its own under `dir`.
    fn launch(live: &'a Live, dir: &std::path::Path) -> Self {
        Self::launch_shell(live, dir, &FILES, &[])
    }

    /// `strand run` with the shell `files` and the extra environment
    /// `envs`, in a home of its own under `dir`.
    fn launch_shell(
        live: &'a Live,
        dir: &std::path::Path,
        files: &[(&str, &str)],
        envs: &[(&str, std::ffi::OsString)],
    ) -> Self {
        let (strand, log, bus) = launch_strand(dir, files, envs);
        Bar {
            live,
            dir: dir.to_path_buf(),
            log,
            shots: std::env::var_os("STRAND_SHOTS").map(PathBuf::from),
            n: 0,
            strand,
            _bus: bus,
        }
    }

    fn log_text(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// Output `output` as grim captures it.
    fn shot(&self, output: &str) -> Option<Img> {
        let path = self.dir.join("shot.ppm");
        let ok = Command::new("grim")
            .args(["-t", "ppm", "-o", output])
            .arg(&path)
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            return None;
        }
        Img::ppm(&std::fs::read(&path).ok()?)
    }

    fn keep(&mut self, output: &str, name: &str) {
        let Some(dir) = &self.shots else {
            return;
        };
        self.n += 1;
        let _ = std::fs::create_dir_all(dir);
        let kind = format!("{:?}", self.live.kind).to_lowercase();
        // The output in the name when it is not the one under test.
        let name = if output == self.live.output {
            name.to_string()
        } else {
            format!("{name}-{output}")
        };
        let _ = Command::new("grim")
            .args(["-t", "png", "-o", output])
            .arg(dir.join(format!("matrix-{kind}-{:02}-{name}.png", self.n)))
            .status();
    }

    /// The bar on the output under test draws the compositor's state.
    fn shows(&mut self, what: &str) -> (Real, Vec<usize>) {
        let output = self.live.output.clone();
        self.shows_on(&output, what)
    }

    /// The bar on `output` draws the compositor's state for that output
    /// (twice in a row, so a dot mid-animation does not count): that
    /// state and the dots' left edges.
    fn shows_on(&mut self, output: &str, what: &str) -> (Real, Vec<usize>) {
        let mut seen = 0;
        let mut last = None;
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Ok(Some(status)) = self.strand.0.try_wait() {
                panic!("strand exited ({status}): {}", self.log_text());
            }
            let real = self.live.real_on(output);
            let want = expected(&real);
            let got = match self.shot(output) {
                Some(img) => drawn(&img),
                None => Err("grim failed".into()),
            };
            match got {
                Ok((dots, title, xs)) if (&dots, title) == (&want.0, want.1) => {
                    seen += 1;
                    if seen == 2 {
                        eprintln!("matrix: the bar on {output} shows {what}: {real}");
                        self.keep(output, what);
                        return (real, xs);
                    }
                }
                other => {
                    seen = 0;
                    last = Some(format!(
                        "compositor: {real}\nwant: {want:?}\ndrawn: {other:?}"
                    ));
                }
            }
            if Instant::now() >= deadline {
                self.keep(output, &format!("{what}-timeout"));
                panic!(
                    "never: the bar on {output} shows {what}\n{}\n{}",
                    last.unwrap_or_default(),
                    self.log_text()
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Whether the bar's click must be tested (`STRAND_MATRIX_REQUIRE_CLICK`
/// set and not `0`, as in CI): without a virtual pointer the test fails
/// instead of skipping the click.
fn click_required() -> bool {
    std::env::var("STRAND_MATRIX_REQUIRE_CLICK").is_ok_and(|v| !v.is_empty() && v != "0")
}

/// Whether the compositor offers `interface`.
fn offers(live: &Live, interface: &str) -> bool {
    use wayland_client::Connection;
    use wayland_client::globals::registry_queue_init;
    let Ok(stream) = std::os::unix::net::UnixStream::connect(&live.socket) else {
        return false;
    };
    let Ok(conn) = Connection::from_socket(stream) else {
        return false;
    };
    let Ok((globals, _queue)) = registry_queue_init::<support::pointer::Client>(&conn) else {
        return false;
    };
    globals
        .contents()
        .with_list(|l| l.iter().any(|g| g.interface == interface))
}

/// A virtual pointer, when the compositor offers one; `None` (and a
/// message) when it does not and the click is not required, a failure
/// when it is.
fn pointer(live: &Live) -> Option<support::pointer::Pointer> {
    if offers(live, "zwlr_virtual_pointer_manager_v1") {
        let mut pointer = support::pointer::Pointer::new(&live.socket);
        // (A new virtual pointer's first button may reach no surface: one
        // on the desktop of the output under test first.)
        let (x, y, w, h) = live.layout_point(&live.output, live.w / 2, live.h - 40);
        pointer.click(x, y, w, h);
        std::thread::sleep(Duration::from_millis(200));
        return Some(pointer);
    }
    // CI (scripts/compositor-matrix-ci.sh) requires the click: a
    // compositor that stops offering the protocol fails there.
    let msg = format!(
        "matrix: {:?} offers no zwlr_virtual_pointer_manager_v1: the click is not tested here",
        live.kind
    );
    assert!(
        !click_required(),
        "{msg} (STRAND_MATRIX_REQUIRE_CLICK is set)"
    );
    eprintln!("{msg}");
    None
}

/// Clicks `(x, y)` on output `output`, then moves the pointer off the bar
/// onto that output's desktop (staying on the output: with the focus
/// following the mouse, crossing to another output would move the focus).
fn click_on(pointer: &mut support::pointer::Pointer, live: &Live, output: &str, x: u32, y: u32) {
    let (px, py, w, h) = live.layout_point(output, x, y);
    pointer.click(px, py, w, h);
    move_away(pointer, live, output);
}

/// The pointer to `output`'s lower middle, off what is under test.
fn move_away(pointer: &mut support::pointer::Pointer, live: &Live, output: &str) {
    let o = live
        .outputs()
        .into_iter()
        .find(|o| o.name == output)
        .unwrap_or_else(|| panic!("no output {output}"));
    let (px, py, w, h) = live.layout_point(output, o.w / 2, o.h - 40);
    pointer.motion(px, py, w, h);
}

#[test]
fn the_design_bar_shows_the_live_compositor() {
    let Some(live) = live() else {
        skipped("the live compositor bar test");
        return;
    };
    let dir = std::env::temp_dir().join(format!("strand-matrix-{}", std::process::id()));

    // A window first: its workspace occupied and focused, its title in
    // the bar.
    let _window = TestWindow::open(&live.socket, "strand-matrix", "a matrix window");
    until("the window", || {
        let real = live.real();
        if real.window.is_some() {
            Ok(())
        } else {
            Err(format!("{real}"))
        }
    });
    let mut bar = Bar::launch(&live, &dir);
    let (real, _) = bar.shows("a-window");
    let home_ws = real
        .workspaces
        .iter()
        .position(|w| w.focused)
        .expect("a focused workspace");

    // A switch from outside: the pill moves, the title goes.
    let other = live.other(&real);
    live.switch(&other);
    let (real, xs) = bar.shows("switched");
    assert!(real.window.is_none(), "{real}");

    // A click on the window's workspace's dot switches the compositor
    // (`ws.focus()`), when it has a virtual pointer to click with.
    if let Some(mut pointer) = pointer(&live) {
        let x = xs[home_ws] as u32 + 4;
        click_on(&mut pointer, &live, &live.output, x, BAR_Y as u32);
        let (real, _) = bar.shows("clicked");
        assert!(real.workspaces[home_ws].focused, "{real}");
    }
    drop(bar);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- xdg-activation (M5, S-platform) -----------------------------------------

/// The launch test's shell: one red button per app at the top-left of
/// every output, which launches it.
const LAUNCH_SHELL: &str = r#"bar Launch {
  edge: top; height: 40
  row {
    for a in apps.all {
      box { width: 200; height: 40; bg: #ff0000; on click { a.launch() } }
    }
  }
}
"#;

/// Set (to a directory) only in the environment of the `strand` the
/// launch test starts, so only the app it launches runs
/// `activation_helper`'s body.
const HELPER_DIR: &str = "STRAND_MATRIX_ACTIVATION_HELPER";

/// Waits (at most 60 s) for `path` to exist; false at once when its
/// directory is gone (the test that made it has ended: the activation
/// helper must not outlive it with its window mapped, which covered the
/// next tests' pixels, m6-integration-w1).
fn wait_file(path: &std::path::Path) -> bool {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !path.exists() {
        if Instant::now() >= deadline || path.parent().is_some_and(|d| !d.exists()) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// Whether process `pid` has ended (a zombie counts: nothing reaps an
/// orphan in the CI container).
fn ended(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat
            .rsplit_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with(['Z', 'X'])),
    }
}

/// The app the launch test launched, ended with the test, passed or not:
/// told `done`, waited for by its pid (from its `env` file) and killed
/// should it linger, before its directory goes. A helper that missed
/// `done` (the directory was removed within its 20 ms poll) kept its
/// window mapped for its 60 s wait, over the next tests' pixels: niri's
/// wallpaper "never showed" (m6-integration-w1).
struct Launched {
    dir: PathBuf,
    helper: PathBuf,
    pid: Option<i32>,
}

impl Launched {
    /// Says `done` and waits for the app to exit; false (and the app
    /// killed) when it is still running after [`PATIENCE`].
    fn end(&mut self) -> bool {
        let _ = std::fs::write(self.helper.join("done"), "");
        let Some(pid) = self.pid.take() else {
            return true;
        };
        let deadline = Instant::now() + PATIENCE;
        while !ended(pid) {
            if Instant::now() >= deadline {
                if let Some(p) = rustix::process::Pid::from_raw(pid) {
                    let _ = rustix::process::kill_process(p, rustix::process::Signal::KILL);
                }
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }
}

impl Drop for Launched {
    fn drop(&mut self) {
        self.end();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The app `a_launched_app_is_activated_with_its_token` launches (this
/// test binary, run by `apps.launch` with `--exact` this test): nothing
/// unless `HELPER_DIR` is set. It says which activation variables it
/// got (`env`), maps a window, and on the test's word activates it with
/// a token nobody issued (`go-bogus`), then with its own (`go`).
#[test]
fn activation_helper() {
    let Some(dir) = std::env::var_os(HELPER_DIR).map(PathBuf::from) else {
        return;
    };
    let token = std::env::var("XDG_ACTIVATION_TOKEN").unwrap_or_default();
    let startup = std::env::var("DESKTOP_STARTUP_ID").unwrap_or_default();
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    let socket = runtime.join(std::env::var_os("WAYLAND_DISPLAY").unwrap());
    let window = TestWindow::open(&socket, "strand-activated", "launched");
    std::fs::write(
        dir.join("env.tmp"),
        format!("{token}\n{startup}\n{}\n", std::process::id()),
    )
    .unwrap();
    std::fs::rename(dir.join("env.tmp"), dir.join("env")).unwrap();
    for (go, with) in [("go-bogus", "strand-no-such-token"), ("go", token.as_str())] {
        if !wait_file(&dir.join(go)) {
            return;
        }
        assert!(window.activate(with));
        std::fs::write(dir.join(format!("{go}-sent")), "").unwrap();
    }
    wait_file(&dir.join("done"));
}

/// (M5, S-platform) A click on a launcher in `strand run` launches the
/// app with an xdg-activation token for that click (and never the token
/// strand itself was started with), and the compositor focuses the
/// app's window when it activates with it, though another window took
/// the focus in between; a token nobody issued does not. The
/// compositor's activation policy is set to focus where it has one
/// (sway's `focus_on_window_activation focus`, Hyprland's
/// `misc:focus_on_activate`; niri focuses on a valid token).
#[test]
fn a_launched_app_is_activated_with_its_token() {
    let Some(live) = live() else {
        skipped("the xdg-activation launch test");
        return;
    };
    if !offers(&live, "xdg_activation_v1") {
        eprintln!(
            "matrix: {:?} offers no xdg_activation_v1: activation is not tested here",
            live.kind
        );
        return;
    }
    let Some(mut pointer) = pointer(&live) else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("strand-matrix-act-{}", std::process::id()));
    let helper = dir.join("helper");
    let apps = dir.join("data/applications");
    let exe = std::env::current_exe().unwrap();
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Activated\nExec={} --exact activation_helper --nocapture --test-threads=1\n",
        exe.display()
    );
    // Policy: focus on a valid activation (the default restored when
    // the test ends, passed or not).
    let _policy = match live.kind {
        Kind::Sway => Policy::set("swaymsg", ["focus_on_window_activation"], "focus", "urgent"),
        Kind::Hyprland => Policy::hyprland("misc", "focus_on_activate", "true", "false"),
        Kind::Niri => None,
    };
    let mut app = Launched {
        dir: dir.clone(),
        helper: helper.clone(),
        pid: None,
    };
    let mut bar = Bar::launch_shell(
        &live,
        &dir.join("strand"),
        &[("launch.strand", LAUNCH_SHELL)],
        &[
            (HELPER_DIR, helper.clone().into()),
            ("XDG_DATA_HOME", dir.join("data").into()),
            ("XDG_DATA_DIRS", dir.join("no-system-data").into()),
            // strand's own token: spent, never an app's.
            ("XDG_ACTIVATION_TOKEN", "strand-own-stale".into()),
        ],
    );
    std::fs::create_dir_all(&helper).unwrap();
    std::fs::create_dir_all(&apps).unwrap();
    std::fs::write(apps.join("activated.desktop"), entry).unwrap();
    // The button drawn (red at its middle).
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Ok(Some(status)) = bar.strand.0.try_wait() {
            panic!("strand exited ({status}): {}", bar.log_text());
        }
        if bar
            .shot(&live.output)
            .is_some_and(|img| dist(img.px(100, 20), [255, 0, 0]) < 60)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "never: the launcher drawn\n{}",
            bar.log_text()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    bar.keep(&live.output, "launcher");
    // The pointer stays until the app has its token: wlroots gives a
    // token that activates nothing once the clicked surface has neither
    // the pointer nor the keyboard.
    let (px, py, w, h) = live.layout_point(&live.output, 100, 20);
    pointer.click(px, py, w, h);
    assert!(
        wait_file(&helper.join("env")),
        "the app never started\n{}",
        bar.log_text()
    );
    move_away(&mut pointer, &live, &live.output);
    let env = std::fs::read_to_string(helper.join("env")).unwrap();
    let mut lines = env.lines();
    let (token, startup) = (lines.next().unwrap_or(""), lines.next().unwrap_or(""));
    app.pid = lines.next().and_then(|p| p.parse().ok());
    assert!(app.pid.is_some(), "the app's pid: {env:?}");
    eprintln!(
        "matrix: {:?} launched the app with token {token:?}",
        live.kind
    );
    assert!(
        !token.is_empty(),
        "no XDG_ACTIVATION_TOKEN\n{}",
        bar.log_text()
    );
    assert_ne!(token, "strand-own-stale", "strand's own token passed on");
    assert_eq!(startup, token, "DESKTOP_STARTUP_ID is the same token");
    let launched = focused("strand-activated", "launched");
    until("the launched window mapped", || {
        let real = live.real();
        (real.window == launched)
            .then_some(())
            .ok_or(format!("{real}"))
    });
    // Another window takes the focus.
    let other = TestWindow::open(&live.socket, "strand-other", "other");
    let elsewhere = focused("strand-other", "other");
    until("the other window focused", || {
        let real = live.real();
        (real.window == elsewhere)
            .then_some(())
            .ok_or(format!("{real}"))
    });
    // A token nobody issued: nothing moves.
    std::fs::write(helper.join("go-bogus"), "").unwrap();
    assert!(wait_file(&helper.join("go-bogus-sent")));
    std::thread::sleep(Duration::from_millis(1000));
    let real = live.real();
    assert_eq!(
        real.window, elsewhere,
        "a bogus token moved the focus: {real}"
    );
    // The launch's token: the app's window comes forward.
    std::fs::write(helper.join("go"), "").unwrap();
    assert!(wait_file(&helper.join("go-sent")));
    until("the launched window activated with its token", || {
        let real = live.real();
        (real.window == launched)
            .then_some(())
            .ok_or(format!("{real}"))
    });
    bar.keep(&live.output, "activated");
    drop(other);
    // The app ends here, its window with it: none is left to the next
    // tests.
    assert!(
        app.end(),
        "the launched app was still running {PATIENCE:?} after `done`"
    );
    until("the launched window closed", || {
        let real = live.real();
        (real.window.is_none() && real.workspaces.iter().all(|w| !w.occupied))
            .then_some(())
            .ok_or(format!("{real}"))
    });
    drop(bar);
}

/// A compositor setting the activation test changes, put back on drop.
struct Policy {
    program: &'static str,
    /// The arguments that put the setting back.
    back: Vec<String>,
}

impl Policy {
    fn set(
        program: &'static str,
        args: impl IntoIterator<Item = &'static str>,
        to: &'static str,
        back: &'static str,
    ) -> Option<Policy> {
        let args: Vec<&'static str> = args.into_iter().collect();
        let out = Command::new(program)
            .args(&args)
            .arg(to)
            .stdin(Stdio::null())
            .output();
        eprintln!("matrix: {program} {args:?} {to}: {out:?}");
        let back = args.iter().chain([&back]).map(|a| a.to_string()).collect();
        Some(Policy { program, back })
    }

    /// Hyprland's `section:option` set to `to` (a Lua or hyprlang
    /// literal, `true` or `false`), and checked to have taken: a Lua
    /// config (0.55 and 0.56) refuses `hyprctl keyword` with an exit
    /// status of 0, and 0.57 has no `keyword` ("keyword can't work with
    /// non-legacy parsers. Use eval." and "unknown request", the first
    /// left the activation test running under the default policy on
    /// every m5-platform CI run), so the setting goes through `eval` as
    /// `hl.config({ section = { option = to } })` there, and
    /// `getoption` proves it either way.
    fn hyprland(
        section: &str,
        option: &str,
        to: &'static str,
        back: &'static str,
    ) -> Option<Policy> {
        let name = format!("{section}:{option}");
        let mut args = hypr_set_option(section, option, to, false);
        let mut said = hyprctl_said(&args);
        if hypr_wants_eval(&said) {
            args = hypr_set_option(section, option, to, true);
            said = hyprctl_said(&args);
        }
        eprintln!("matrix: hyprctl {args:?}: {said:?}");
        let got = hyprctl_said(&["-j".into(), "getoption".into(), name.clone()]);
        assert!(
            hypr_option_is(&got, to == "true"),
            "hyprctl {args:?} did not set {name} to {to}: it said {said:?}, getoption says {got:?}"
        );
        let lua = args[0] == "eval";
        Some(Policy {
            program: "hyprctl",
            back: hypr_set_option(section, option, back, lua),
        })
    }
}

/// The `hyprctl` arguments that set `section:option` to `to`: the Lua
/// form through `eval`, or hyprlang's `keyword`.
fn hypr_set_option(section: &str, option: &str, to: &str, lua: bool) -> Vec<String> {
    if lua {
        vec![
            "eval".into(),
            format!("hl.config({{ {section} = {{ {option} = {to} }} }})"),
        ]
    } else {
        vec!["keyword".into(), format!("{section}:{option}"), to.into()]
    }
}

/// (outputs-matrix) The `hyprctl` arguments that put monitor `name` at
/// `(x, y)`, keeping its mode (`1280x720@60`) and scale: hyprlang's
/// `keyword monitor` rule, or the Lua form through `eval`,
/// `hl.monitor({ output = …, mode = …, position = "XxY", scale = … })`,
/// as scripts/compositor-matrix.sh writes the config's rule.
fn hypr_place_monitor(
    name: &str,
    mode: &str,
    (x, y): (i64, i64),
    scale: f64,
    lua: bool,
) -> Vec<String> {
    if lua {
        vec![
            "eval".into(),
            format!(
                "hl.monitor({{ output = {}, mode = {}, position = {}, scale = {scale} }})",
                lua_string(name),
                lua_string(mode),
                lua_string(&format!("{x}x{y}"))
            ),
        ]
    } else {
        vec![
            "keyword".into(),
            "monitor".into(),
            format!("{name},{mode},{x}x{y},{scale}"),
        ]
    }
}

/// Whether a `hyprctl keyword` reply is a Lua config's refusal (0.55
/// and 0.56), or 0.57's, which has no `keyword` request at all (it went
/// with hyprlang, #15539: `unknown request`).
fn hypr_wants_eval(reply: &str) -> bool {
    reply.contains("non-legacy") || reply.contains("Use eval") || reply.trim() == "unknown request"
}

/// Whether `hyprctl -j getoption`'s answer is a bool or int option that
/// is `on`: 0.56.2 answers `{"option": …, "bool": true, "set": …}` or
/// `"int": 1` (`HyprCtl.cpp`'s option formats).
fn hypr_option_is(answer: &str, on: bool) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(answer) else {
        return false;
    };
    if let Some(b) = v.get("bool").and_then(Value::as_bool) {
        return b == on;
    }
    if let Some(i) = v.get("int").and_then(Value::as_i64) {
        return (i != 0) == on;
    }
    false
}

/// `hyprctl ARGS…`'s stdout and stderr, whatever its exit status.
fn hyprctl_said(args: &[String]) -> String {
    match Command::new("hyprctl")
        .args(args)
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) => format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
        Err(e) => format!("hyprctl: {e}"),
    }
}

/// Runs its closure when dropped while the test panics: what the test
/// changed in the compositor the matrix tests share (an output made, a
/// monitor turned off) is put back, so one failure does not fail the
/// tests after it. The closure must not panic (a panic while unwinding
/// aborts): it runs commands and ignores how they end.
struct OnPanic<F: FnMut()>(F);

impl<F: FnMut()> Drop for OnPanic<F> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            (self.0)();
        }
    }
}

/// Runs `program ARGS…` and ignores how it ends (an [`OnPanic`] undo).
fn run_quietly(program: &str, args: &[&str]) {
    let said = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output();
    eprintln!(
        "matrix: put back: {program} {args:?}: {:?}",
        said.map(|o| o.status)
    );
}

impl Drop for Policy {
    fn drop(&mut self) {
        let _ = Command::new(self.program)
            .args(&self.back)
            .stdin(Stdio::null())
            .output();
    }
}

// ---- a second output ---------------------------------------------------------

/// The outputs, checked against `STRAND_MATRIX_OUTPUTS` (how many
/// scripts/compositor-matrix.sh set up) when it is set.
fn expected_outputs(live: &Live) -> Vec<Output> {
    let outs = live.outputs();
    if let Some(n) = std::env::var("STRAND_MATRIX_OUTPUTS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    {
        assert_eq!(outs.len(), n, "STRAND_MATRIX_OUTPUTS={n}: {outs:?}");
    }
    outs
}

/// The other output than the one under test, or `None` (and a message)
/// with one output.
fn second_output(live: &Live) -> Option<String> {
    let outs = expected_outputs(live);
    let second = outs.iter().find(|o| o.name != live.output);
    if second.is_none() {
        eprintln!(
            "matrix: {:?} has one output ({}): the second-output checks did not run",
            live.kind, live.output
        );
    }
    second.map(|o| o.name.clone())
}

/// (screens-focus) What the binary's `screens.focused` follows
/// (`wm::follow_focused_screen`), as last heard, while it lives.
struct FocusHeard {
    last: Arc<std::sync::Mutex<Option<Option<String>>>>,
    _follower: wm::FocusFollower,
}

impl FocusHeard {
    fn follow(s: &Services) -> FocusHeard {
        let last: Arc<std::sync::Mutex<Option<Option<String>>>> = Arc::default();
        let l = last.clone();
        let follower = wm::follow_focused_screen(s, move |named| {
            *l.lock().unwrap() = Some(named);
        });
        FocusHeard {
            last,
            _follower: follower,
        }
    }

    /// It names the compositor's focused output.
    fn agrees(&self, live: &Live, what: &str) {
        until(&format!("{what}: the focused screen followed"), || {
            let want = focused_output(live);
            let now = self.last.lock().unwrap().clone();
            if now.as_ref() == Some(&want) {
                Ok(())
            } else {
                Err(format!("compositor {want:?}, follower {now:?}"))
            }
        })
    }
}

/// The compositor's focused output.
fn focused_output(live: &Live) -> Option<String> {
    live.outputs()
        .into_iter()
        .find(|o| o.focused)
        .map(|o| o.name)
}

/// The stores agree with the compositor on every output: each output's
/// workspaces, the focused window and workspace, and which output has the
/// focus (the focused workspace's `screen`). Each output's report.
fn agree_all(
    rt: &Runtime,
    s: &Services,
    b: &Builtin,
    live: &Live,
    what: &str,
) -> Vec<(String, Real)> {
    let mut last = Vec::new();
    until(what, || {
        s.pump(rt);
        rt.flush();
        let outs = live.outputs();
        let mut all = Vec::new();
        for o in &outs {
            let real = live.real_on(&o.name);
            let ours = stored_on(b, rt, &o.name)?;
            if ours != real {
                return Err(format!(
                    "{0}: compositor: {real}\n{0}: stores:     {ours}",
                    o.name
                ));
            }
            all.push((o.name.clone(), real));
        }
        let screen = outs.iter().find(|o| o.focused).map(|o| o.name.clone());
        let ours = b
            .workspaces
            .cells()
            .snapshot(rt)
            .map_err(|e| format!("{e:?}"))?
            .focused
            .map(|w| w.screen);
        if ours != screen {
            return Err(format!(
                "the focused output: compositor {screen:?}, stores {ours:?}"
            ));
        }
        last = all;
        Ok(())
    });
    for (o, real) in &last {
        eprintln!("matrix: {what}: {o}: {real}");
    }
    last
}

/// The first workspace the compositor lists on `output` (a new output
/// has one).
fn shown_on(all: &[(String, Real)], output: &str) -> String {
    let (_, real) = all
        .iter()
        .find(|(o, _)| o == output)
        .unwrap_or_else(|| panic!("no report for {output}"));
    real.workspaces
        .first()
        .unwrap_or_else(|| panic!("{output} has no workspace: {real}"))
        .name
        .clone()
}

#[test]
fn the_stores_report_every_output() {
    let Some(live) = live() else {
        skipped("the live compositor second-output stores test");
        return;
    };
    let Some(second) = second_output(&live) else {
        return;
    };
    let first = live.output.clone();
    let rt = Runtime::new();
    let s = Services::new(&rt, Buses::none(), || {});
    let b = Builtin::register(&s, &rt);
    b.workspaces.acquire(&rt);
    b.windows.acquire(&rt);
    b.wm.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)), "the first read");
    // (screens-focus) What the binary's `screens.focused` follows: the
    // compositor's focused output too.
    let heard = FocusHeard::follow(&s);
    let follows = |what: &str| heard.agrees(&live, what);
    let boot = agree_all(&rt, &s, &b, &live, "boot, every output");
    follows("boot");
    let home = boot
        .iter()
        .find(|(o, _)| *o == first)
        .and_then(|(_, r)| r.workspaces.iter().find(|w| w.focused))
        .expect("a focused workspace on the output under test")
        .name
        .clone();
    let there = shown_on(&boot, &second);

    // The focus moves to the second output from outside (a switch to the
    // workspace it shows).
    live.switch(&there);
    agree_all(&rt, &s, &b, &live, "the second output focused from outside");
    assert_eq!(focused_output(&live).as_deref(), Some(second.as_str()));
    follows("the second output focused from outside");

    // A window opens there: its workspace is the second output's.
    let win = TestWindow::open(&live.socket, "strand-matrix-second", "on the second output");
    let all = agree_all(&rt, &s, &b, &live, "a window on the second output");
    let (_, real) = all.iter().find(|(o, _)| *o == second).unwrap();
    assert!(
        real.workspaces
            .iter()
            .any(|w| w.name == there && w.occupied),
        "{real}"
    );
    let window = b
        .windows
        .cells()
        .snapshot(&rt)
        .unwrap()
        .all
        .into_iter()
        .find(|w| w.app_id == "strand-matrix-second")
        .expect("the window in windows.all");
    let ws = workspace_named(&b, &rt, &there);
    assert_eq!(window.workspace, Some(ws.id), "the window's workspace");
    assert_eq!(ws.screen, second, "the window's workspace's screen");

    // `ws.focus()` on the first output's workspace moves the focus back.
    let item = workspace_named(&b, &rt, &home);
    b.workspaces
        .act(&rt, WorkspaceAction::Focus { item })
        .unwrap();
    agree_all(&rt, &s, &b, &live, "ws.focus() on the first output");
    assert_eq!(focused_output(&live).as_deref(), Some(first.as_str()));
    follows("ws.focus() on the first output");

    // `win.focus()` on the window there moves it to the second output.
    b.windows
        .act(&rt, WindowAction::Focus { item: window })
        .unwrap();
    let all = agree_all(&rt, &s, &b, &live, "win.focus() on the second output");
    assert_eq!(focused_output(&live).as_deref(), Some(second.as_str()));
    follows("win.focus() on the second output");
    let (_, real) = all.iter().find(|(o, _)| *o == second).unwrap();
    assert_eq!(
        real.window,
        Some((
            "strand-matrix-second".to_string(),
            "on the second output".to_string()
        ))
    );

    // It closes; back on the first output.
    drop(win);
    agree_all(&rt, &s, &b, &live, "the window closed");
    let item = workspace_named(&b, &rt, &home);
    b.workspaces
        .act(&rt, WorkspaceAction::Focus { item })
        .unwrap();
    agree_all(&rt, &s, &b, &live, "back on the first output");
    s.shutdown();
}

#[test]
fn the_design_bar_is_on_every_output() {
    let Some(live) = live() else {
        skipped("the live compositor second-output bar test");
        return;
    };
    let Some(second) = second_output(&live) else {
        return;
    };
    let first = live.output.clone();
    let dir = std::env::temp_dir().join(format!("strand-matrix-two-{}", std::process::id()));
    let focused_on = |output: &str| {
        until(&format!("the focus on {output}"), || {
            match focused_output(&live) {
                Some(o) if o == output => Ok(()),
                other => Err(format!("focused: {other:?}")),
            }
        })
    };
    let focused_ws = |output: &str| -> String {
        let real = live.real_on(output);
        real.workspaces
            .iter()
            .find(|w| w.focused)
            .unwrap_or_else(|| panic!("no focused workspace on {output}: {real}"))
            .name
            .clone()
    };

    // An occupied workspace on each output, and the second output showing
    // another, empty one. Moving the pointer onto an output's bar focuses
    // the workspace that output shows (sway and Hyprland: the focus
    // follows the mouse), so only a click on a dot it does not show
    // proves that the bar took the click.
    let _a = TestWindow::open(&live.socket, "strand-matrix", "first output");
    until("the first window", || match live.real().window {
        Some(_) => Ok(()),
        None => Err(format!("{}", live.real())),
    });
    let home = focused_ws(&first);
    let there = live.real_on(&second).workspaces[0].name.clone();
    live.switch(&there);
    focused_on(&second);
    let _c = TestWindow::open(&live.socket, "strand-matrix-second", "second output");
    until("the second window", || match live.real_on(&second).window {
        Some((app, _)) if app == "strand-matrix-second" => Ok(()),
        other => Err(format!("{other:?}")),
    });
    let shown_second = live.other(&live.real_on(&second));
    live.switch(&shown_second);
    live.switch(&home);
    focused_on(&first);

    // Each output's bar draws that output's workspaces; both the title.
    let mut bar = Bar::launch(&live, &dir);
    let (real, _) = bar.shows_on(&first, "two-outputs");
    assert!(
        real.workspaces.iter().any(|w| w.name == home && w.focused),
        "{real}"
    );
    let (real, xs) = bar.shows_on(&second, "two-outputs");
    let i_there = real
        .workspaces
        .iter()
        .position(|w| w.name == there)
        .unwrap_or_else(|| panic!("{there} on {second}: {real}"));
    assert!(
        real.workspaces[i_there].occupied && !real.workspaces[i_there].focused,
        "{real}"
    );
    assert!(
        real.workspaces.iter().any(|w| w.name == shown_second),
        "{real}"
    );

    let Some(mut pointer) = pointer(&live) else {
        // No click: a switch from outside moves the pill between bars.
        live.switch(&there);
        let (real, _) = bar.shows_on(&second, "two-switched");
        assert!(real.workspaces[i_there].focused, "{real}");
        drop(bar);
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };

    // A click on the second output's bar, on the workspace it does not
    // show: that output and that workspace take the focus.
    click_on(
        &mut pointer,
        &live,
        &second,
        xs[i_there] as u32 + 4,
        BAR_Y as u32,
    );
    let (real, _) = bar.shows_on(&second, "two-clicked-second");
    assert!(real.workspaces[i_there].focused, "{real}");
    assert_eq!(focused_output(&live).as_deref(), Some(second.as_str()));
    let (real, _) = bar.shows_on(&first, "two-clicked-second");
    assert!(real.workspaces.iter().all(|w| !w.focused), "{real}");

    // The same on the first output: it shows a new, empty workspace, the
    // focus is on the second output, and a click on the first output's
    // occupied workspace focuses it.
    live.switch(&home);
    focused_on(&first);
    let shown_first = live.other(&live.real_on(&first));
    live.switch(&shown_first);
    live.switch(&there);
    focused_on(&second);
    let (real, xs) = bar.shows_on(&first, "two-switched");
    let i_home = real
        .workspaces
        .iter()
        .position(|w| w.name == home)
        .unwrap_or_else(|| panic!("{home} on {first}: {real}"));
    assert!(!real.workspaces[i_home].focused, "{real}");
    click_on(
        &mut pointer,
        &live,
        &first,
        xs[i_home] as u32 + 4,
        BAR_Y as u32,
    );
    let (real, _) = bar.shows_on(&first, "two-clicked-first");
    assert!(real.workspaces[i_home].focused, "{real}");
    assert_eq!(focused_output(&live).as_deref(), Some(first.as_str()));
    let (real, _) = bar.shows_on(&second, "two-clicked-first");
    assert!(real.workspaces.iter().all(|w| !w.focused), "{real}");
    drop(bar);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- reading the bar offline -------------------------------------------------

/// The light theme as sway draws it: the bar's background, `$fg` and the
/// accent (measured from matrix-sway-02-switched.png).
const SHOT_BG: [u8; 3] = [226, 225, 230];
const SHOT_FG: [u8; 3] = [26, 26, 31];
const SHOT_ACCENT: [u8; 3] = [122, 162, 247];

/// `$fg.alpha(a)` over the bar's background.
fn over(a: f32) -> [u8; 3] {
    let mut p = [0; 3];
    for i in 0..3 {
        p[i] = (SHOT_BG[i] as f32 + a * (SHOT_FG[i] as f32 - SHOT_BG[i] as f32)).round() as u8;
    }
    p
}

/// A bar 800 px wide: the centred clock in `$fg`, and `dots` (width,
/// colour) from the first dot's edge, 4 px apart, 8 px high.
fn synthetic(dots: &[(usize, [u8; 3])]) -> Img {
    let (w, h) = (800, 52);
    let mut img = Img {
        w,
        h,
        rgb: SHOT_BG.repeat(w * h),
    };
    let mut fill = |x0: usize, x1: usize, y0: usize, y1: usize, c: [u8; 3]| {
        for y in y0..y1 {
            for x in x0..x1 {
                let i = (y * w + x) * 3;
                img.rgb[i..i + 3].copy_from_slice(&c);
            }
        }
    };
    // The clock: a few glyph stems.
    for k in 0..8 {
        let x = w / 2 - 40 + k * 10;
        fill(x, x + 2, BAR_Y - 6, BAR_Y + 6, SHOT_FG);
    }
    let mut x = DOTS_X;
    for &(dw, c) in dots {
        fill(x, x + dw, BAR_Y - 4, BAR_Y + 4, c);
        x += dw + 4;
    }
    img
}

#[test]
fn a_lone_empty_dot_beside_the_pill_reads_empty() {
    // niri's trailing empty workspace beside the focused one.
    let img = synthetic(&[(24, SHOT_ACCENT), (8, over(0.25))]);
    let (dots, title, _) = drawn(&img).unwrap();
    assert!(!title);
    assert_eq!(
        dots,
        vec![
            Drawn {
                focused: true,
                occupied: false
            },
            Drawn {
                focused: false,
                occupied: false
            },
        ]
    );
}

#[test]
fn a_lone_occupied_dot_beside_the_pill_reads_occupied() {
    let img = synthetic(&[(24, SHOT_ACCENT), (8, over(0.65))]);
    let (dots, _, _) = drawn(&img).unwrap();
    assert_eq!(
        dots[1],
        Drawn {
            focused: false,
            occupied: true
        }
    );
}

#[test]
fn occupied_and_empty_dots_are_told_apart() {
    let img = synthetic(&[
        (8, over(0.65)),
        (24, SHOT_ACCENT),
        (8, over(0.25)),
        (8, over(0.65)),
    ]);
    let (dots, _, _) = drawn(&img).unwrap();
    let occupied: Vec<bool> = dots.iter().map(|d| d.occupied).collect();
    assert_eq!(occupied, [true, false, false, true]);
    let focused: Vec<bool> = dots.iter().map(|d| d.focused).collect();
    assert_eq!(focused, [false, true, false, false]);
}

// ---- surfaces: capabilities, the blur region, scrims, Hyprland's rules ------

/// A surface host that paints every surface the test blue (or as
/// `fills` says) and asks for the blur region it is given, recording the
/// capabilities reported.
#[derive(Default)]
struct BlueHost {
    caps: Vec<strand_scene::CompositorCaps>,
    blur: Vec<strand_scene::BlurRegion>,
    fills: std::collections::HashMap<strand_scene::SurfaceId, Fill>,
    /// (M4) The compositor pose each surface reports
    /// (`Painter::surface_pose`).
    poses: std::collections::HashMap<strand_scene::SurfaceId, strand_scene::SurfacePose>,
}

/// How [`BlueHost`] paints a surface other than blue.
#[derive(Copy, Clone, PartialEq)]
enum Fill {
    /// Black and white columns three pixels wide: sharp unless blurred.
    /// Not two: Hyprland's dual Kawase blur (size 8, one pass) samples
    /// 8 px apart going down and 2 and 4 half-resolution px apart going
    /// up, all whole periods of 2 px columns, so it leaves them at half
    /// their contrast (decisions.md, m4-surface-w2). A 6 px period is
    /// not a divisor of those offsets and blurs to under 4 %.
    Stripes,
    /// White at 60 % (above Hyprland's `ignore_alpha 0.5`).
    Glass,
    /// Opaque white.
    White,
}

impl strand_scene::Painter for BlueHost {
    fn paint(
        &mut self,
        id: strand_scene::SurfaceId,
        target: &mut strand_scene::PaintTarget<'_>,
    ) -> strand_scene::Damage {
        let (w, stride) = (target.size.w as usize, target.stride as usize);
        let fill = self.fills.get(&id).copied();
        for row in target.pixels.chunks_exact_mut(stride) {
            for (x, px) in row[..w * 4].chunks_exact_mut(4).enumerate() {
                // ARGB8888, little-endian, premultiplied.
                px.copy_from_slice(&match fill {
                    // The blue of the surface tests.
                    None => [0xe0, 0x60, 0x20, 0xff],
                    Some(Fill::Stripes) if (x / 3) % 2 == 0 => [0, 0, 0, 0xff],
                    Some(Fill::Stripes) => [0xff; 4],
                    Some(Fill::Glass) => [0x99; 4],
                    Some(Fill::White) => [0xff; 4],
                });
            }
        }
        strand_scene::Damage::full(target.size)
    }

    fn wants_frame(&self, _: strand_scene::SurfaceId) -> bool {
        false
    }

    fn blur_region(&self, _: strand_scene::SurfaceId) -> Vec<strand_scene::BlurRegion> {
        self.blur.clone()
    }

    fn surface_pose(&self, id: strand_scene::SurfaceId) -> Option<strand_scene::SurfacePose> {
        self.poses.get(&id).copied()
    }
}

impl strand_surface::SurfaceHost for BlueHost {
    fn compositor_caps(&mut self, caps: &strand_scene::CompositorCaps) {
        self.caps.push(*caps);
    }
}

/// The interfaces the compositor at `socket` offers.
fn registry(socket: &std::path::Path) -> Vec<String> {
    use wayland_client::Connection;
    use wayland_client::globals::registry_queue_init;
    let stream = std::os::unix::net::UnixStream::connect(socket).expect("the compositor");
    let conn = Connection::from_socket(stream).expect("a connection");
    let (globals, _queue) =
        registry_queue_init::<support::pointer::Client>(&conn).expect("the registry");
    globals
        .contents()
        .with_list(|l| l.iter().map(|g| g.interface.clone()).collect())
}

/// A PNG of `output` (or the whole layout) in `$STRAND_SHOTS`, named
/// `matrix-<kind>-<name>.png`, for a failure's record.
fn shoot(kind: &str, output: Option<&str>, name: &str) {
    let Some(shots) = std::env::var_os("STRAND_SHOTS") else {
        return;
    };
    let mut cmd = Command::new("grim");
    if let Some(o) = output {
        cmd.args(["-o", o]);
    }
    let _ = cmd
        .arg(PathBuf::from(shots).join(format!("matrix-{kind}-{name}.png")))
        .status();
}

/// The windows and layer surfaces the compositor `kind` says it shows,
/// as its own CLI prints them (labwc has none), for a failure's message.
fn on_screen(kind: &str) -> String {
    let asks: &[(&str, &[&str])] = match kind {
        "niri" => &[("niri", &["msg", "windows"]), ("niri", &["msg", "layers"])],
        "sway" => &[("swaymsg", &["-t", "get_tree"])],
        "hyprland" => &[("hyprctl", &["clients"]), ("hyprctl", &["layers"])],
        _ => &[],
    };
    asks.iter()
        .map(|(program, args)| {
            let out = Command::new(program)
                .args(*args)
                .stdin(Stdio::null())
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_else(|e| format!("({e})"));
            format!("$ {program} {}\n{out}", args.join(" "))
        })
        .collect()
}

/// The whole layout as grim captures it (labwc has one output), or one
/// output.
fn grab(output: Option<&str>, dir: &std::path::Path) -> Option<Img> {
    let path = dir.join("surfaces.ppm");
    let mut cmd = Command::new("grim");
    cmd.args(["-t", "ppm"]);
    if let Some(o) = output {
        cmd.args(["-o", o]);
    }
    let ok = cmd
        .arg(&path)
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return None;
    }
    Img::ppm(&std::fs::read(&path).ok()?)
}

/// M4's surface protocols against each compositor (labwc included):
/// the capabilities the surface manager reports are the registry's (the
/// background effect only where it is offered); where the compositor
/// blurs, a panel's rounded blur region is sent; a panel's scrim dims a
/// wallpaper surface beneath it and not the panel, and so does a scrim on
/// a panel's popup (neither the panel nor the popup), and one on the
/// popup of a bar whose shadow reaches past its exclusive zone (not the
/// shadow); and on Hyprland the layer rules
/// `strand compositor-rules` prints (the rule turning layer animations
/// off included) evaluate without errors and blur the surface they name.
#[test]
fn surfaces_meet_the_live_compositor() {
    use strand_scene::{
        BlurRegion, Color, NodeId, NodeKind, Prop, PropValue, Rect, SurfaceChange, SurfaceSpec,
    };
    use strand_surface::{Config, SurfaceManager};
    use wayland_client::Connection;

    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        eprintln!(
            "\n*** SKIPPED: STRAND_MATRIX is not set; surfaces_meet_the_live_compositor did not \
             run (scripts/compositor-matrix.sh) ***\n"
        );
        return;
    };
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
    let socket = runtime.join(std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY"));
    // The output under test (labwc: its only one, the whole layout).
    let live = live();
    let output = live.as_ref().map(|l| l.output.clone());
    let (ow, oh) = match &live {
        Some(l) => (l.w as usize, l.h as usize),
        None => {
            let img = grab(None, &std::env::temp_dir()).expect("grim");
            (img.w, img.h)
        }
    };
    let dir = tempfile::tempdir().expect("a temporary directory");

    let stream = std::os::unix::net::UnixStream::connect(&socket).expect("the compositor");
    let conn = Connection::from_socket(stream).expect("a connection");
    let mut mgr = SurfaceManager::with_connection(conn, BlueHost::default(), Config::default())
        .expect("the surface manager starts");
    let ok = mgr
        .dispatch_until(PATIENCE, |s| !s.host().caps.is_empty())
        .expect("dispatch");
    assert!(ok, "{kind}: no capabilities reported");
    // The blur capability comes with the manager's first event.
    let _ = mgr.dispatch_until(Duration::from_millis(500), |_| false);
    let caps = mgr.state().compositor_caps();
    let offered = registry(&socket);
    let has = |i: &str| offered.iter().any(|o| o == i);
    eprintln!("matrix: {kind} reports {caps:?}");
    assert_eq!(caps.alpha_modifier, has("wp_alpha_modifier_v1"), "{kind}");
    // (M4) Hyprland is known by its own globals, on Hyprland only.
    assert_eq!(caps.hyprland, kind == "hyprland", "{kind}: {offered:?}");
    assert_eq!(caps.viewporter, has("wp_viewporter"), "{kind}");
    assert_eq!(
        caps.single_pixel_buffer,
        has("wp_single_pixel_buffer_manager_v1"),
        "{kind}"
    );
    assert_eq!(
        caps.session_lock,
        has("ext_session_lock_manager_v1"),
        "{kind}"
    );
    assert_eq!(caps.data_device, has("wl_data_device_manager"), "{kind}");
    assert!(
        !caps.background_effect || has("ext_background_effect_manager_v1"),
        "{kind}: blur without the protocol"
    );
    assert_eq!(mgr.state().host().caps.last(), Some(&caps));

    // A wallpaper of our own on the background layer, so the scrim has
    // something to dim (the matrix's desktops are black on some).
    const WALL: NodeId = NodeId::new(8, 0);
    let wall: std::collections::HashMap<Prop, PropValue> = [
        (Prop::Name, PropValue::Text("Wall".into())),
        (Prop::Layer, PropValue::Keyword("background".into())),
        (Prop::Width, PropValue::Number(ow as f32)),
        (Prop::Height, PropValue::Number(oh as f32)),
    ]
    .into_iter()
    .collect();
    mgr.state_mut().apply_surface_change(
        WALL,
        SurfaceChange::Created(SurfaceSpec::resolve(NodeKind::Panel, |p| wall.get(&p))),
    );
    let ok = mgr
        .dispatch_until(PATIENCE, |s| {
            s.surfaces()
                .iter()
                .any(|i| i.node == WALL && i.stats.commits > 0)
        })
        .expect("dispatch");
    assert!(ok, "{kind}: the wallpaper: {:?}", mgr.state().surfaces());
    let deadline = Instant::now() + PATIENCE;
    let before = loop {
        let _ = mgr.dispatch_until(Duration::from_millis(100), |_| false);
        let img = grab(output.as_deref(), dir.path()).expect("grim");
        let got = img.px(ow / 4, oh * 3 / 4);
        if dist(got, [0x20, 0x60, 0xe0]) <= 9 {
            break img;
        }
        if Instant::now() >= deadline {
            shoot(&kind, output.as_deref(), "surfaces-no-wallpaper");
            panic!(
                "{kind}: the wallpaper never showed: ({}, {}) of the {}x{} grab is {got:?}, \
                 not [32, 96, 224]\nsurfaces: {:?}\n{}",
                ow / 4,
                oh * 3 / 4,
                img.w,
                img.h,
                mgr.state().surfaces(),
                on_screen(&kind)
            );
        }
    };
    // `panel Matrix { anchor: top_right; 300 × 200; scrim: black 30 % }`,
    // asking for blur behind its box with 16 px corners.
    const PANEL: NodeId = NodeId::new(9, 0);
    let props: std::collections::HashMap<Prop, PropValue> = [
        (Prop::Name, PropValue::Text("Matrix".into())),
        (Prop::Anchor, PropValue::Keyword("top_right".into())),
        (Prop::Width, PropValue::Number(300.0)),
        (Prop::Height, PropValue::Number(200.0)),
        (
            Prop::Scrim,
            PropValue::Color(Color::new(0.0, 0.0, 0.0, 0.3)),
        ),
    ]
    .into_iter()
    .collect();
    let spec = SurfaceSpec::resolve(NodeKind::Panel, |p| props.get(&p));
    mgr.state_mut().host_mut().blur = vec![BlurRegion {
        rect: Rect::new(0, 0, 300, 200),
        radii: [16.0; 4],
        radius: 24.0,
    }];
    mgr.state_mut()
        .apply_surface_change(PANEL, SurfaceChange::Created(spec));
    let ok = mgr
        .dispatch_until(PATIENCE, |s| {
            s.surfaces()
                .iter()
                .any(|i| i.node == PANEL && i.stats.commits > 0 && i.scrim.is_some())
        })
        .expect("dispatch");
    assert!(
        ok,
        "{kind}: the panel and its scrim: {:?}",
        mgr.state().surfaces()
    );
    let id = mgr.state().surfaces_of(PANEL)[0];
    if caps.background_effect {
        let info = mgr.state().surface(id).expect("the panel");
        let region = info.blur_region.expect("a blur region was sent");
        assert!(
            region.len() > 1,
            "{kind}: rounded corners are bands: {region:?}"
        );
        assert!(region.contains(&(0, 16, 300, 168)), "{kind}: {region:?}");
        eprintln!("matrix: {kind} blurs: {} rectangles", region.len());
    } else {
        eprintln!("matrix: {kind} does not blur: the tint fallback stays");
    }

    // The scrim dims a desktop pixel far from the panel; the panel itself
    // keeps its blue.
    let (sx, sy) = (ow / 4, oh * 3 / 4);
    let (px, py) = (ow - 150, 120);
    let base = before.px(sx, sy);
    let want = base.map(|c| (f32::from(c) * 0.7).round() as u8);
    let deadline = Instant::now() + PATIENCE;
    loop {
        let _ = mgr.dispatch_until(Duration::from_millis(100), |_| false);
        let img = grab(output.as_deref(), dir.path()).expect("grim");
        let (got, panel) = (img.px(sx, sy), img.px(px, py));
        if dist(got, want) <= 9 && dist(panel, [0x20, 0x60, 0xe0]) <= 9 {
            eprintln!("matrix: {kind}: the scrim dims {base:?} to {got:?}; the panel is {panel:?}");
            break;
        }
        if Instant::now() >= deadline {
            shoot(&kind, output.as_deref(), "surfaces-failed");
            panic!(
                "{kind}: the desktop at ({sx}, {sy}) is {got:?} (was {base:?}, want {want:?}); \
                 the panel at ({px}, {py}) is {panel:?}"
            );
        }
    }
    shoot(&kind, output.as_deref(), "surfaces-scrim");
    mgr.state_mut()
        .apply_surface_change(PANEL, SurfaceChange::Removed);
    mgr.state_mut().host_mut().blur.clear();

    // `panel Host { anchor: top_right; 300 × 200; popup { scrim: black
    // 30 % } }`: the popup's scrim goes on the layer below the panel (which
    // rises to `overlay` for it), so on a compositor that stacks the newer
    // of two surfaces on one layer on top the scrim still dims neither.
    const HOST: NodeId = NodeId::new(10, 0);
    const MENU: NodeId = NodeId::new(11, 0);
    let host: std::collections::HashMap<Prop, PropValue> = [
        (Prop::Name, PropValue::Text("Host".into())),
        (Prop::Anchor, PropValue::Keyword("top_right".into())),
        (Prop::Width, PropValue::Number(300.0)),
        (Prop::Height, PropValue::Number(200.0)),
    ]
    .into_iter()
    .collect();
    mgr.state_mut().apply_surface_change(
        HOST,
        SurfaceChange::Created(SurfaceSpec::resolve(NodeKind::Panel, |p| host.get(&p))),
    );
    let mut menu = SurfaceSpec::resolve(NodeKind::Popup, |_| None::<&PropValue>);
    menu.name = Some("Menu".into());
    menu.parent = Some(HOST);
    menu.anchor_rect = Some(strand_scene::LogicalRect::new(100.0, 150.0, 60.0, 20.0));
    menu.width = Some(200.0);
    menu.height = Some(120.0);
    menu.scrim = Some(Color::new(0.0, 0.0, 0.0, 0.3));
    mgr.state_mut()
        .apply_surface_change(MENU, SurfaceChange::Created(menu));
    let ok = mgr
        .dispatch_until(PATIENCE, |s| {
            s.surfaces()
                .iter()
                .any(|i| i.node == MENU && i.stats.commits > 0 && i.scrim.is_some())
        })
        .expect("dispatch");
    assert!(
        ok,
        "{kind}: the panel's popup and its scrim: {:?}",
        mgr.state().surfaces()
    );
    let host_id = mgr.state().surfaces_of(HOST)[0];
    assert_eq!(
        mgr.state().surface(host_id).and_then(|i| i.layer),
        Some(strand_scene::Layer::Overlay),
        "{kind}: the panel rises for its popup's scrim"
    );
    // The popup opens below its anchor, past the panel's bottom edge.
    let (hx, hy) = (ow - 150, 60);
    let (mx, my) = (ow - 170, 260);
    let deadline = Instant::now() + PATIENCE;
    loop {
        let _ = mgr.dispatch_until(Duration::from_millis(100), |_| false);
        let img = grab(output.as_deref(), dir.path()).expect("grim");
        let (got, panel, popup) = (img.px(sx, sy), img.px(hx, hy), img.px(mx, my));
        let blue = [0x20, 0x60, 0xe0];
        if dist(got, want) <= 9 && dist(panel, blue) <= 9 && dist(popup, blue) <= 9 {
            eprintln!(
                "matrix: {kind}: a popup's scrim dims {base:?} to {got:?}; \
                 the panel is {panel:?}, the popup {popup:?}"
            );
            break;
        }
        if Instant::now() >= deadline {
            shoot(&kind, output.as_deref(), "popup-scrim-failed");
            panic!(
                "{kind}: a popup's scrim: the desktop at ({sx}, {sy}) is {got:?} (want {want:?}); \
                 the panel at ({hx}, {hy}) is {panel:?}; the popup at ({mx}, {my}) is {popup:?}"
            );
        }
    }
    for node in [MENU, HOST] {
        mgr.state_mut()
            .apply_surface_change(node, SurfaceChange::Removed);
    }

    // `bar Shade { edge: top; height: 30 }` with a 10 px shadow below
    // it, past its exclusive zone, and `popup { scrim: black 30 % }`:
    // the shadow is in the usable area the scrim covers, so the scrim
    // goes on the layer below the bar (which rises to `overlay`) and the
    // shadow strip keeps its blue on every compositor.
    const SHADE: NodeId = NodeId::new(12, 0);
    const TIP: NodeId = NodeId::new(13, 0);
    let shade: std::collections::HashMap<Prop, PropValue> = [
        (Prop::Name, PropValue::Text("Shade".into())),
        (Prop::Edge, PropValue::Keyword("top".into())),
        (Prop::Height, PropValue::Number(30.0)),
    ]
    .into_iter()
    .collect();
    let mut bar = SurfaceSpec::resolve(NodeKind::Bar, |p| shade.get(&p));
    bar.overhang.bottom = 10.0;
    mgr.state_mut()
        .apply_surface_change(SHADE, SurfaceChange::Created(bar));
    let mut tip = SurfaceSpec::resolve(NodeKind::Popup, |_| None::<&PropValue>);
    tip.name = Some("Tip".into());
    tip.parent = Some(SHADE);
    tip.anchor_rect = Some(strand_scene::LogicalRect::new(100.0, 5.0, 60.0, 20.0));
    tip.width = Some(200.0);
    tip.height = Some(120.0);
    tip.scrim = Some(Color::new(0.0, 0.0, 0.0, 0.3));
    mgr.state_mut()
        .apply_surface_change(TIP, SurfaceChange::Created(tip));
    let ok = mgr
        .dispatch_until(PATIENCE, |s| {
            s.surfaces()
                .iter()
                .any(|i| i.node == TIP && i.stats.commits > 0 && i.scrim.is_some())
        })
        .expect("dispatch");
    assert!(
        ok,
        "{kind}: the shadowed bar's popup and its scrim: {:?}",
        mgr.state().surfaces()
    );
    let shade_id = mgr.state().surfaces_of(SHADE)[0];
    assert_eq!(
        mgr.state().surface(shade_id).and_then(|i| i.layer),
        Some(strand_scene::Layer::Overlay),
        "{kind}: a bar shadowing the usable area rises for its popup's scrim"
    );
    // Far from the popup: the bar's box, then its shadow strip.
    let (bx, by, shy) = (ow * 3 / 4, 15, 35);
    let deadline = Instant::now() + PATIENCE;
    loop {
        let _ = mgr.dispatch_until(Duration::from_millis(100), |_| false);
        let img = grab(output.as_deref(), dir.path()).expect("grim");
        let (got, bar, shadow) = (img.px(sx, sy), img.px(bx, by), img.px(bx, shy));
        let blue = [0x20, 0x60, 0xe0];
        if dist(got, want) <= 9 && dist(bar, blue) <= 9 && dist(shadow, blue) <= 9 {
            eprintln!(
                "matrix: {kind}: a shadowed bar's popup scrim dims {base:?} to {got:?}; \
                 the bar is {bar:?}, its shadow {shadow:?}"
            );
            break;
        }
        if Instant::now() >= deadline {
            shoot(&kind, output.as_deref(), "bar-scrim-failed");
            panic!(
                "{kind}: a shadowed bar's popup scrim: the desktop at ({sx}, {sy}) is {got:?} \
                 (want {want:?}); the bar at ({bx}, {by}) is {bar:?}; its shadow at ({bx}, {shy}) \
                 is {shadow:?}"
            );
        }
    }
    for node in [TIP, SHADE] {
        mgr.state_mut()
            .apply_surface_change(node, SurfaceChange::Removed);
    }
    let _ = mgr.dispatch_until(Duration::from_millis(300), |_| false);

    // (M4) Compositor-animated poses: `panel Pose { anchor: bottom_left;
    // 200 × 100 }`, opaque white, held at the pose render reports for
    // half opacity and half size about its centre: the alpha modifier
    // fades it over the wallpaper, and the viewport's destination with
    // the margins puts the half-size box around the full box's centre
    // (the compositor shrinks a layer surface towards its top-left
    // corner; render's offset moves that corner). Hyprland draws a layer
    // surface stretched to its arranged box whatever its viewport, so the
    // host delegates no scale there: it is held at half opacity, moved
    // 50 px right and 25 px up by its margins alone.
    if caps.alpha_modifier {
        const POSE: NodeId = NodeId::new(14, 0);
        let props: std::collections::HashMap<Prop, PropValue> = [
            (Prop::Name, PropValue::Text("Pose".into())),
            (Prop::Anchor, PropValue::Keyword("bottom_left".into())),
            (Prop::Width, PropValue::Number(200.0)),
            (Prop::Height, PropValue::Number(100.0)),
        ]
        .into_iter()
        .collect();
        mgr.state_mut().apply_surface_change(
            POSE,
            SurfaceChange::Created(SurfaceSpec::resolve(NodeKind::Panel, |p| props.get(&p))),
        );
        let id = mgr.state().surfaces_of(POSE)[0];
        let scaled = caps.viewporter && !caps.hyprland;
        let moved = caps.hyprland;
        let pose = if moved {
            strand_scene::SurfacePose {
                opacity: 0.5,
                scale: 1.0,
                offset: strand_scene::LogicalPoint::new(50.0, -25.0),
            }
        } else if scaled {
            strand_scene::SurfacePose {
                opacity: 0.5,
                scale: 0.5,
                offset: strand_scene::LogicalPoint::new(50.0, 25.0),
            }
        } else {
            strand_scene::SurfacePose {
                opacity: 0.5,
                ..strand_scene::SurfacePose::IDENTITY
            }
        };
        let host = mgr.state_mut().host_mut();
        host.fills.insert(id, Fill::White);
        host.poses.insert(id, pose);
        let ok = mgr
            .dispatch_until(PATIENCE, |s| {
                s.surface(id)
                    .is_some_and(|i| i.stats.commits > 0 && i.pose == pose)
            })
            .expect("dispatch");
        assert!(ok, "{kind}: the posed panel: {:?}", mgr.state().surface(id));
        let blue = [0x20, 0x60, 0xe0];
        // White at half over the wallpaper's blue.
        let half = [0x90, 0xb0, 0xf0];
        let inside = if moved {
            // The box at x 50..250, y oh - 125..oh - 25.
            [(100, oh - 75), (240, oh - 115), (60, oh - 35)]
        } else {
            [(100, oh - 50), (60, oh - 70), (140, oh - 30)]
        };
        let outside: &[(usize, usize)] = if moved {
            &[
                (40, oh - 75),
                (260, oh - 75),
                (100, oh - 135),
                (100, oh - 15),
            ]
        } else if scaled {
            &[
                (40, oh - 50),
                (160, oh - 50),
                (100, oh - 85),
                (100, oh - 15),
            ]
        } else {
            &[(210, oh - 50), (100, oh - 110)]
        };
        let deadline = Instant::now() + PATIENCE;
        loop {
            let _ = mgr.dispatch_until(Duration::from_millis(100), |_| false);
            let img = grab(output.as_deref(), dir.path()).expect("grim");
            let ins: Vec<[u8; 3]> = inside.iter().map(|&(x, y)| img.px(x, y)).collect();
            let outs: Vec<[u8; 3]> = outside.iter().map(|&(x, y)| img.px(x, y)).collect();
            if ins.iter().all(|p| dist(*p, half) <= 12) && outs.iter().all(|p| dist(*p, blue) <= 9)
            {
                eprintln!(
                    "matrix: {kind}: the alpha modifier fades the posed panel to {:?}{}",
                    ins[0],
                    if moved {
                        ", and the margins move it (its scale is painted: Hyprland stretches a layer surface to its box)"
                    } else if scaled {
                        ", and the viewport and margins scale it about its centre"
                    } else {
                        " (no viewporter: no scale)"
                    }
                );
                break;
            }
            if Instant::now() >= deadline {
                shoot(&kind, output.as_deref(), "pose-failed");
                panic!(
                    "{kind}: the posed panel: inside {inside:?} is {ins:?} (want {half:?}),                      outside {outside:?} is {outs:?} (want the wallpaper's {blue:?}); {:?}",
                    mgr.state().surface(id)
                );
            }
        }
        mgr.state_mut()
            .apply_surface_change(POSE, SurfaceChange::Removed);
    } else {
        eprintln!("matrix: {kind} has no alpha modifier: poses repaint");
    }
    mgr.state_mut()
        .apply_surface_change(WALL, SurfaceChange::Removed);
    let _ = mgr.dispatch_until(Duration::from_millis(300), |_| false);

    if kind == "hyprland" {
        // `strand compositor-rules` for a config with a blurred panel and
        // a blurred popup, evaluated by Hyprland's Lua config.
        let conf = dir.path().join("conf");
        std::fs::create_dir_all(&conf).expect("a config directory");
        std::fs::write(
            conf.join("shell.strand"),
            "bar Top { edge: top; height: 30; blur: 24\n  \
             popup { open: true; width: 100; height: 50; box { blur: 8 } }\n}\n\
             panel Dash { anchor: top_right; width: 300; height: 200; blur: 24 }\n",
        )
        .expect("the config");
        let out = Command::new(env!("CARGO_BIN_EXE_strand"))
            .arg("compositor-rules")
            .arg(&conf)
            .output()
            .expect("strand compositor-rules");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let lua = String::from_utf8(out.stdout).expect("UTF-8 rules");
        // The rule keeping Hyprland's layer animations off every Strand
        // surface, then the two blur rules: Hyprland takes all three.
        assert_eq!(lua.matches("hl.layer_rule(").count(), 3, "{lua}");
        assert!(
            lua.contains("namespace = \"^strand-.*$\" },\n    no_anim = true,"),
            "{lua}"
        );
        // The printed rules open with Lua `--` comments, which hyprctl
        // would take for an unknown flag (it prints its usage and exits
        // 0): only the code goes to `eval`.
        let code: String = lua
            .lines()
            .filter(|l| !l.trim_start().starts_with("--"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!code.trim_start().starts_with('-'), "{code}");
        let eval = Command::new("hyprctl")
            .arg("eval")
            .arg(&code)
            .output()
            .expect("hyprctl eval");
        let said = String::from_utf8_lossy(&eval.stdout).to_string();
        eprintln!("matrix: hyprctl eval of the rules: {said:?}");
        assert!(eval.status.success(), "hyprctl eval failed: {said}");
        assert!(
            !said.contains("usage: hyprctl"),
            "hyprctl did not take the code as `eval`'s argument: {said}"
        );
        assert!(
            !said.to_lowercase().contains("error"),
            "Hyprland rejected the rules: {said}\n{lua}"
        );
        let errors = run("hyprctl", &["configerrors"]);
        assert!(
            !errors.to_lowercase().contains("layer_rule"),
            "config errors: {errors}"
        );

        // hyprctl answers 0 for a rule it did not take, so the proof is
        // a blurred pixel: `strand-Dash` (the rule's namespace), white
        // at 60 % over sharp stripes and asking for no blur of its own
        // (no ext-background-effect region), shows the stripes blurred
        // only if Hyprland applied the rule; beside it they stay sharp.
        const STRIPES: NodeId = NodeId::new(12, 0);
        const DASH: NodeId = NodeId::new(13, 0);
        let wall: std::collections::HashMap<Prop, PropValue> = [
            (Prop::Name, PropValue::Text("Stripes".into())),
            (Prop::Layer, PropValue::Keyword("background".into())),
            (Prop::Width, PropValue::Number(ow as f32)),
            (Prop::Height, PropValue::Number(oh as f32)),
        ]
        .into_iter()
        .collect();
        let dash: std::collections::HashMap<Prop, PropValue> = [
            (Prop::Name, PropValue::Text("Dash".into())),
            (Prop::Anchor, PropValue::Keyword("top_right".into())),
            (Prop::Width, PropValue::Number(300.0)),
            (Prop::Height, PropValue::Number(200.0)),
        ]
        .into_iter()
        .collect();
        for (node, props, fill) in [(STRIPES, &wall, Fill::Stripes), (DASH, &dash, Fill::Glass)] {
            mgr.state_mut().apply_surface_change(
                node,
                SurfaceChange::Created(SurfaceSpec::resolve(NodeKind::Panel, |p| props.get(&p))),
            );
            let id = mgr.state().surfaces_of(node)[0];
            mgr.state_mut().host_mut().fills.insert(id, fill);
        }
        let ok = mgr
            .dispatch_until(PATIENCE, |s| {
                [STRIPES, DASH].iter().all(|n| {
                    s.surfaces()
                        .iter()
                        .any(|i| i.node == *n && i.stats.commits > 0)
                })
            })
            .expect("dispatch");
        assert!(
            ok,
            "{kind}: the stripes and Dash: {:?}",
            mgr.state().surfaces()
        );
        // The largest step between a pixel and the one two to its right
        // (black against white in sharp stripes), along row `y`.
        let contrast = |img: &Img, x0: usize, y: usize| {
            (x0..x0 + 160)
                .map(|x| dist(img.px(x, y), img.px(x + 2, y)))
                .max()
                .unwrap_or(0)
        };
        let deadline = Instant::now() + PATIENCE;
        loop {
            let _ = mgr.dispatch_until(Duration::from_millis(100), |_| false);
            let img = grab(output.as_deref(), dir.path()).expect("grim");
            let (inside, beside) = (
                contrast(&img, ow - 240, 100),
                contrast(&img, ow / 4, oh / 2),
            );
            // Unblurred, the glass (white at 60 %) leaves 40 % of the
            // stripes' 765: 306. Blurred by Hyprland's default kawase
            // (size 8, one pass), 3 px stripes keep under 4 % of their
            // contrast, about 12 here with its contrast and noise; the
            // 2 px stripes this test used first kept half (178/229
            // against 153/255 unblurred in GitHub run 38000763592), an
            // alias of the kernel's sample spacing, not a partial blur.
            if beside > 600 && inside < 60 {
                eprintln!(
                    "matrix: hyprland blurs strand-Dash by its layer rule: contrast {inside} \
                     under it, {beside} beside it"
                );
                break;
            }
            if Instant::now() >= deadline {
                if let Some(shots) = std::env::var_os("STRAND_SHOTS") {
                    let mut cmd = Command::new("grim");
                    if let Some(o) = &output {
                        cmd.args(["-o", o]);
                    }
                    let _ = cmd
                        .arg(PathBuf::from(shots).join("matrix-hyprland-layer-rule-failed.png"))
                        .status();
                }
                panic!(
                    "hyprland: the layer rule did not blur strand-Dash: contrast {inside} under \
                     it (want < 60; 306 unblurred), {beside} beside it (want > 600)\n{lua}"
                );
            }
        }
        for node in [DASH, STRIPES] {
            mgr.state_mut()
                .apply_surface_change(node, SurfaceChange::Removed);
        }
        let _ = mgr.dispatch_until(Duration::from_millis(300), |_| false);
    }
}

/// (M4) A posed panel looks the same on every compositor, whichever path
/// draws its pose: `panel Pose { anchor: bottom_left; 200 × 100; opacity:
/// 0.5; scale: 0.5 }`, opaque white, run by `strand run`. Where the
/// compositor has the alpha modifier and the viewporter the host hands
/// both to it; on Hyprland (known by its `hyprland_*` globals) the scale
/// is painted; on niri, which has no alpha modifier, both are painted
/// (the repaint path). Each way the desktop under the half-size box about
/// the panel's centre is blended halfway to white, and the rest of the
/// panel's box shows the desktop unchanged.
#[test]
fn a_posed_panel_looks_the_same_on_every_compositor() {
    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        skipped("a_posed_panel_looks_the_same_on_every_compositor");
        return;
    };
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
    let socket = runtime.join(std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY"));
    let offered = registry(&socket);
    let has = |i: &str| offered.iter().any(|o| o == i);
    let path = if !has("wp_alpha_modifier_v1") || !has("wp_viewporter") {
        "painted (no alpha modifier or viewporter)"
    } else if offered.iter().any(|o| o.starts_with("hyprland_")) {
        "opacity delegated, scale painted (Hyprland)"
    } else {
        "delegated to the compositor"
    };
    if kind == "niri" {
        assert!(
            !has("wp_alpha_modifier_v1"),
            "niri offers the alpha modifier now: this test no longer proves the repaint path"
        );
    }
    let live = live();
    let output = live.as_ref().map(|l| l.output.clone());
    let dir = tempfile::tempdir().expect("a temporary directory");
    let desk = grab(output.as_deref(), dir.path()).expect("grim");
    let oh = desk.h;
    let inside = [(100, oh - 50), (60, oh - 70), (140, oh - 30)];
    let outside = [
        (40, oh - 50),
        (160, oh - 50),
        (100, oh - 85),
        (100, oh - 15),
    ];
    let half = |p: [u8; 3]| p.map(|c| ((c as u16 + 255) / 2) as u8);
    let want_in: Vec<[u8; 3]> = inside.iter().map(|&(x, y)| half(desk.px(x, y))).collect();
    let want_out: Vec<[u8; 3]> = outside.iter().map(|&(x, y)| desk.px(x, y)).collect();

    let home = dir.path().join("home");
    let config = home.join(".config/strand");
    std::fs::create_dir_all(&config).expect("the config directory");
    std::fs::write(
        config.join("shell.strand"),
        "panel Pose { anchor: bottom_left; width: 200; height: 100; open: true\n  \
         opacity: 0.5; scale: 0.5; bg: #ffffff\n}\n",
    )
    .expect("the config");
    let log = dir.path().join("strand.log");
    let mut strand = Proc(
        Command::new(env!("CARGO_BIN_EXE_strand"))
            .arg("run")
            .arg(&config)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", dir.path().join("cache"))
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
            .env("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/nonexistent")
            .env("PIPEWIRE_RUNTIME_DIR", dir.path().join("no-pipewire"))
            .env_remove("PIPEWIRE_REMOTE")
            .env_remove("STRAND_MOCK")
            .stdin(Stdio::null())
            .stderr(std::fs::File::create(&log).expect("the log"))
            .spawn()
            .expect("strand run"),
    );
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Ok(Some(status)) = strand.0.try_wait() {
            panic!(
                "strand exited ({status}): {}",
                std::fs::read_to_string(&log).unwrap_or_default()
            );
        }
        let img = grab(output.as_deref(), dir.path()).expect("grim");
        let ins: Vec<[u8; 3]> = inside.iter().map(|&(x, y)| img.px(x, y)).collect();
        let outs: Vec<[u8; 3]> = outside.iter().map(|&(x, y)| img.px(x, y)).collect();
        let ok_in = ins.iter().zip(&want_in).all(|(a, b)| dist(*a, *b) <= 12);
        let ok_out = outs.iter().zip(&want_out).all(|(a, b)| dist(*a, *b) <= 9);
        if ok_in && ok_out {
            eprintln!(
                "matrix: {kind}: the posed panel blends {:?} to {:?}, its pose {path}",
                desk.px(inside[0].0, inside[0].1),
                ins[0]
            );
            break;
        }
        if Instant::now() >= deadline {
            shoot(&kind, output.as_deref(), "run-pose-failed");
            panic!(
                "{kind} ({path}): the posed panel: inside {inside:?} is {ins:?} (want \
                 {want_in:?}), outside {outside:?} is {outs:?} (want {want_out:?})\n{}",
                std::fs::read_to_string(&log).unwrap_or_default()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// (m6-service-gaps, owner-testing gap 30) On all four, the `clipboard`
/// service binds data control (`ext-data-control-v1` where offered, else
/// `wlr-data-control`), and a value it copies comes back as the
/// selection's text and the history's first entry.
#[test]
fn the_clipboard_works_on_every_compositor() {
    use strand_services::Store;
    use strand_services::clipboard::{self, Clipboard, Config};
    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        skipped("the clipboard test");
        return;
    };
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
    let socket = runtime.join(std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY"));
    let globals = {
        use wayland_client::Connection;
        use wayland_client::globals::registry_queue_init;
        let conn =
            Connection::from_socket(std::os::unix::net::UnixStream::connect(&socket).unwrap())
                .unwrap();
        let (globals, _queue) = registry_queue_init::<support::pointer::Client>(&conn).unwrap();
        globals
            .contents()
            .with_list(|l| l.iter().map(|g| g.interface.clone()).collect::<Vec<_>>())
    };
    let protocol = if globals.iter().any(|g| g == "ext_data_control_manager_v1") {
        "ext-data-control-v1"
    } else if globals.iter().any(|g| g == "zwlr_data_control_manager_v1") {
        "wlr-data-control"
    } else {
        panic!("{kind} offers no data control (globals: {globals:?})")
    };
    eprintln!("matrix: {kind}: the clipboard over {protocol}");
    let state = tempfile::tempdir().unwrap();
    clipboard::configure(Some(Config {
        target: strand_services::wm::WaylandTarget::Socket(socket),
        state_dir: state.path().to_path_buf(),
    }));
    let rt = Runtime::new();
    let services = Services::new(&rt, Buses::none(), || {});
    let b = Builtin::register(&services, &rt);
    b.clipboard.acquire(&rt);
    let history = Clipboard::FIELDS
        .iter()
        .position(|f| f.name == "history")
        .unwrap();
    b.clipboard.acquire_field(history);
    assert!(
        services.wait_ready(&rt, PATIENCE),
        "the clipboard's first state"
    );
    rt.flush();
    let snap = || b.clipboard.cells().snapshot(&rt).unwrap_or_default();
    assert!(snap().available, "{kind}: {:?}", snap());
    b.clipboard
        .dynamic()
        .action(
            &rt,
            "copy",
            None,
            &[Data::text("strand-matrix")],
            Default::default(),
        )
        .unwrap();
    rt.flush();
    until("the copy comes back as the selection", || {
        services.pump(&rt);
        rt.flush();
        let s = snap();
        if s.text == "strand-matrix" && s.history.first().is_some_and(|e| e.text == "strand-matrix")
        {
            Ok(())
        } else {
            Err(format!("{s:?}"))
        }
    });
    services.shutdown();
    clipboard::configure(None);
}

// ---- outputs -----------------------------------------------------------------

/// (outputs-matrix) A shell that shows the test what `strand run`'s
/// `outputs` and `screens` say (`strand get --json probe.heads`,
/// `probe.shown`) and applies a place it is given: `target`, `to_x` and
/// `to_y` set, then `asks`, make `outputs.apply`, and `done`, `fails` and
/// `said` count its answers. Its bar puts a `Screen` on every monitor.
const OUTPUTS_SRC: &str = r#"export let heads = outputs.all
export let ready = outputs.ready
export let available = outputs.available
export let shown = screens.all
export state target = ""
export state to_x = 0
export state to_y = 0
export state asks = 0
export state done = 0
export state fails = 0
export state said = ""
on change asks {
  outputs.apply([OutputChange(name: target, x: to_x, y: to_y)])
}
on outputs.succeeded(action) {
  if action == "apply" { done += 1 }
}
on outputs.failed(action, error) {
  fails += 1
  said = action + ": " + error
}
bar Probe { height: 30
  text screen.name
}
"#;

/// (outputs-matrix) An output as `outputs.all` or the compositor has it,
/// as far as the two are compared: its name, whether it is on, its place
/// and its mode's size (hardware pixels). One off has neither place nor
/// mode to compare (0).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Head {
    name: String,
    enabled: bool,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
}

impl Head {
    fn new(name: String, enabled: bool, (x, y): (i64, i64), (w, h): (i64, i64)) -> Head {
        let (x, y, w, h) = if enabled { (x, y, w, h) } else { (0, 0, 0, 0) };
        Head {
            name,
            enabled,
            x,
            y,
            w,
            h,
        }
    }
}

/// A JSON number, rounded (0 when it is none).
fn num(v: &Value) -> i64 {
    v.as_f64().unwrap_or(0.0).round() as i64
}

/// (outputs-matrix) The compositor's own outputs, on or off, by name
/// (`swaymsg -t get_outputs`, `hyprctl -j monitors all`, `niri msg
/// outputs`).
fn compositor_heads(kind: Kind) -> Vec<Head> {
    let mut all: Vec<Head> = match kind {
        Kind::Sway => json("swaymsg", &["-t", "get_outputs", "-r"])
            .as_array()
            .into_iter()
            .flatten()
            .map(|o| {
                let (r, m) = (&o["rect"], &o["current_mode"]);
                Head::new(
                    text(&o["name"]),
                    o["active"] != false,
                    (num(&r["x"]), num(&r["y"])),
                    (num(&m["width"]), num(&m["height"])),
                )
            })
            .collect(),
        // `width`/`height` are the mode's pixels, `x`/`y` logical.
        Kind::Hyprland => json("hyprctl", &["-j", "monitors", "all"])
            .as_array()
            .into_iter()
            .flatten()
            .map(|m| {
                Head::new(
                    text(&m["name"]),
                    m["disabled"] != true,
                    (num(&m["x"]), num(&m["y"])),
                    (num(&m["width"]), num(&m["height"])),
                )
            })
            .collect(),
        // `current_mode` indexes `modes`; one off has no `logical`.
        Kind::Niri => json("niri", &["msg", "--json", "outputs"])
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
            .map(|o| {
                let l = &o["logical"];
                let m = o["current_mode"]
                    .as_u64()
                    .and_then(|i| o["modes"].get(i as usize))
                    .unwrap_or(&Value::Null);
                Head::new(
                    text(&o["name"]),
                    !l.is_null(),
                    (num(&l["x"]), num(&l["y"])),
                    (num(&m["width"]), num(&m["height"])),
                )
            })
            .collect(),
    };
    all.sort();
    all
}

/// (outputs-matrix) Each output as `outputs.all` has it, and its `id`.
type Shown = Vec<(Head, String)>;

/// (outputs-matrix) What the shell's `outputs.all` and `screens.all` say
/// agrees with itself, and with the compositor's own outputs where it has
/// an IPC (`live`; labwc has none): the same outputs, on or off, at the
/// same places with the same modes; every output on has a `Screen` of its
/// name, at its place and of its size over its scale, with its `id`
/// (`Output.id` is `Screen.id`: `strand run` numbers its screens from the
/// running `outputs`' ids, `outputs::ids` through its surface host,
/// decisions.md "output-id"); and `want` holds of it.
/// Each output as `outputs.all` has it.
fn outputs_agree(
    d: &mut Driven,
    live: Option<&Live>,
    what: &str,
    want: impl Fn(&Shown) -> bool,
) -> Shown {
    let mut last = Vec::new();
    until(what, || {
        d.alive();
        let heads = d
            .value("probe.heads")
            .ok_or_else(|| format!("no probe.heads\n{}", d.log_text()))?;
        let shown = d
            .value("probe.shown")
            .ok_or_else(|| format!("no probe.shown\n{}", d.log_text()))?;
        let ours = parse_heads(&heads);
        let empty = Vec::new();
        let heads = heads.as_array().unwrap_or(&empty);
        if ours.is_empty() {
            return Err("outputs.all is empty".into());
        }
        let names: Vec<&str> = ours.iter().map(|(h, _)| h.name.as_str()).collect();
        if names.windows(2).any(|w| w[0] == w[1]) {
            return Err(format!("a name twice in outputs.all: {names:?}"));
        }
        if let Some(l) = live {
            let real = compositor_heads(l.kind);
            let heads = heads_of(&ours);
            if heads != real {
                return Err(format!("{:?}: {real:?}\noutputs.all: {heads:?}", l.kind));
            }
        }
        let mut screens: Vec<String> = Vec::new();
        for s in shown.as_array().unwrap_or(&empty) {
            let name = text(&s["name"]);
            let Some((o, id)) = ours.iter().find(|(o, _)| o.name == name) else {
                return Err(format!("screen {name} is no output: {ours:?}"));
            };
            let scale = heads
                .iter()
                .find(|h| h["name"] == s["name"])
                .and_then(|h| h["scale"].as_f64())
                .unwrap_or(1.0)
                .max(0.1);
            let wide = s["width"].as_f64().unwrap_or(0.0);
            let near = |v: i64| (v as f64 / scale - wide).abs() <= 2.0;
            if *id != text(&s["id"]) || (o.x, o.y) != (num(&s["x"]), num(&s["y"])) {
                return Err(format!("{name}: output {o:?} {id:?}, screen {s}"));
            }
            if !o.enabled || !(near(o.w) || near(o.h)) {
                return Err(format!("{name}: output {o:?} at scale {scale}, screen {s}"));
            }
            if !id.contains(" | ") {
                return Err(format!(
                    "{name}: an id is make | model | description: {id:?}"
                ));
            }
            screens.push(name);
        }
        screens.sort();
        let on: Vec<String> = ours
            .iter()
            .filter(|(o, _)| o.enabled)
            .map(|(o, _)| o.name.clone())
            .collect();
        if screens != on {
            return Err(format!("screens {screens:?}, outputs on {on:?}"));
        }
        if !want(&ours) {
            return Err(format!("not there yet: {ours:?}"));
        }
        last = ours;
        Ok(())
    });
    eprintln!("matrix: outputs: {what}: {last:?}");
    last
}

/// (outputs-matrix) Output `name` in `shown`.
fn head<'a>(shown: &'a Shown, name: &str) -> &'a Head {
    shown
        .iter()
        .map(|(h, _)| h)
        .find(|h| h.name == name)
        .unwrap_or_else(|| panic!("no {name} in {shown:?}"))
}

/// (outputs-matrix) The outputs in `shown`.
fn heads_of(shown: &Shown) -> Vec<Head> {
    shown.iter().map(|(h, _)| h.clone()).collect()
}

/// (outputs-matrix) The outputs of `boot` with `name` alone moved to `at`.
fn alone_at(boot: &Shown, name: &str, (x, y): (i64, i64)) -> Vec<Head> {
    heads_of(boot)
        .into_iter()
        .map(|h| match h.name == name {
            true => Head { x, y, ..h },
            false => h,
        })
        .collect()
}

/// (outputs-matrix) Output `name` is at `at` in `shown`.
fn placed_at(shown: &Shown, name: &str, at: (i64, i64)) -> bool {
    shown
        .iter()
        .any(|(h, _)| h.name == name && (h.x, h.y) == at)
}

/// (outputs-matrix) Each output's name and id.
fn ids_of(shown: &Shown) -> Vec<(String, String)> {
    shown
        .iter()
        .map(|(h, id)| (h.name.clone(), id.clone()))
        .collect()
}

/// (outputs-matrix) Moves output `o` to `at` from outside, with the
/// compositor's own CLI: `swaymsg output … position`, `niri msg output …
/// position set`, Hyprland's monitor rule with its mode and scale kept
/// (`hypr_place_monitor`: `keyword monitor`, else `eval` of `hl.monitor`
/// where `keyword` is refused).
fn place_from_outside(kind: Kind, o: &Head, at: (i64, i64)) {
    let (x, y) = (at.0.to_string(), at.1.to_string());
    match kind {
        Kind::Sway => drop(run("swaymsg", &["output", &o.name, "position", &x, &y])),
        Kind::Niri => drop(run(
            "niri",
            &["msg", "output", &o.name, "position", "set", &x, &y],
        )),
        Kind::Hyprland => {
            // A rule reloads every monitor's: one placed `auto` (the
            // config's) would move. Each is pinned where it is first, then
            // `o` moved.
            let all = json("hyprctl", &["-j", "monitors", "all"]);
            let mut on: Vec<&Value> = all
                .as_array()
                .into_iter()
                .flatten()
                .filter(|m| m["disabled"] != true)
                .collect();
            assert!(
                on.iter().any(|m| m["name"] == o.name.as_str()),
                "hyprctl has no {}: {all}",
                o.name
            );
            on.sort_by_key(|m| m["name"] == o.name.as_str());
            for m in on {
                let name = text(&m["name"]);
                let place = match name == o.name {
                    true => at,
                    false => (num(&m["x"]), num(&m["y"])),
                };
                let rate = (m["refreshRate"].as_f64().unwrap_or(60.0) * 1000.0).round() / 1000.0;
                let mode = format!("{}x{}@{rate}", num(&m["width"]), num(&m["height"]));
                let scale = m["scale"].as_f64().unwrap_or(1.0);
                let mut args = hypr_place_monitor(&name, &mode, place, scale, false);
                let mut said = hyprctl_said(&args);
                if hypr_wants_eval(&said) {
                    args = hypr_place_monitor(&name, &mode, place, scale, true);
                    said = hyprctl_said(&args);
                }
                eprintln!("matrix: hyprctl {args:?}: {said:?}");
            }
        }
    }
}

/// (outputs-matrix) The probe's `outputs.apply` of `name` at `at`, and
/// its answer: it must be `succeeded`, and `outputs.all` must show the
/// place by then (an apply is `succeeded` once the monitors show it, and
/// `outputs.all` with it). Each output as `outputs.all` has it then.
fn apply_place(d: &mut Driven, name: &str, at: (i64, i64)) -> Shown {
    let count = |d: &Driven, cell: &str| d.value(&format!("probe.{cell}")).map(|v| num(&v));
    let (done, fails, asks) = (
        count(d, "done").unwrap_or(0),
        count(d, "fails").unwrap_or(0),
        count(d, "asks").unwrap_or(0),
    );
    for (cell, to) in [
        ("target", name.to_string()),
        ("to_x", at.0.to_string()),
        ("to_y", at.1.to_string()),
    ] {
        assert!(
            d.cli(&["set", &format!("probe.{cell}"), &to]).is_some(),
            "strand set probe.{cell} {to}\n{}",
            d.log_text()
        );
    }
    assert!(
        d.cli(&["set", "probe.asks", &(asks + 1).to_string()])
            .is_some(),
        "strand set probe.asks\n{}",
        d.log_text()
    );
    until(
        &format!("the answer to outputs.apply of {name} at {at:?}"),
        || {
            d.alive();
            match (count(d, "done"), count(d, "fails")) {
                (_, Some(f)) if f > fails => panic!(
                    "outputs.apply of {name} at {at:?} failed: {:?}\n{}",
                    d.value("probe.said"),
                    d.log_text()
                ),
                (Some(n), _) if n > done => Ok(()),
                got => Err(format!("done and fails: {got:?}")),
            }
        },
    );
    // Read after the answer: what `outputs.all` was when it came, or later.
    let shown = parse_heads(&d.value("probe.heads").unwrap_or_default());
    assert!(
        placed_at(&shown, name, at),
        "outputs.apply of {name} at {at:?} was succeeded before outputs.all showed it: {shown:?}"
    );
    shown
}

/// (outputs-matrix) `probe.heads` (`outputs.all`) as the outputs it
/// lists, by name, each with its `id`.
fn parse_heads(heads: &Value) -> Shown {
    let mut ours: Shown = heads
        .as_array()
        .into_iter()
        .flatten()
        .map(|o| {
            let m = &o["mode"];
            let head = Head::new(
                text(&o["name"]),
                o["enabled"] == true,
                (num(&o["x"]), num(&o["y"])),
                (num(&m["width"]), num(&m["height"])),
            );
            (head, text(&o["id"]))
        })
        .collect();
    ours.sort();
    ours
}

/// (output-id-order) Identical monitors are numbered by their
/// connectors' names, whatever order they came in, so a restart gives
/// the same ids (strand-issues 2026-11-08: plugged in while Strand ran
/// they were numbered in plug order, after a restart by name). Where the
/// compositor makes headless outputs alike (Hyprland: `hyprctl output
/// create headless`, no make, model or description): one made while
/// `strand run` runs, on a name before the others', is the plain id and
/// the others follow by name, `Output.id` and `Screen.id` alike; a
/// `strand run` started afresh gives the same ids; removed, the others
/// are as at the start. Elsewhere (sway's headless outputs are
/// told apart by their descriptions) it says so and stops.
#[test]
fn identical_outputs_are_numbered_by_name() {
    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        skipped("the identical outputs test");
        return;
    };
    let Some(l) = live() else {
        return;
    };
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
    let socket = runtime.join(std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY"));
    if l.kind != Kind::Hyprland
        || !registry(&socket)
            .iter()
            .any(|i| i == "zwlr_output_manager_v1")
    {
        eprintln!(
            "matrix: {kind}: no identical outputs to make: the identical outputs test did not run"
        );
        return;
    }
    let launch = |n: u32| {
        let dir = std::env::temp_dir().join(format!(
            "strand-matrix-identical-{}-{n}",
            std::process::id()
        ));
        let sock = dir.join("strand.sock");
        let (strand, log, _bus) = launch_strand(
            &dir,
            &[("probe.strand", OUTPUTS_SRC)],
            &[("STRAND_SOCKET", sock.clone().into_os_string())],
        );
        (Driven { strand, log, sock }, dir)
    };
    let (mut d, dir) = launch(1);
    let boot = outputs_agree(&mut d, Some(&l), "at start", |_| true);
    // A name before every other's.
    let first = "AAA-1";
    assert!(
        boot.iter().all(|(h, _)| h.name.as_str() > first),
        "{boot:?}"
    );
    let said = hyprctl_said(&[
        "output".into(),
        "create".into(),
        "headless".into(),
        first.into(),
    ]);
    eprintln!("matrix: hyprctl output create headless {first}: {said:?}");
    // A failure from here on removes it, for the tests after this one.
    let _remove = OnPanic(|| {
        let said = hyprctl_said(&["output".into(), "remove".into(), first.into()]);
        eprintln!("matrix: put back: hyprctl output remove {first}: {said:?}");
    });
    let made = outputs_agree(&mut d, Some(&l), &format!("{first} made"), |s| {
        s.iter().any(|(h, _)| h.name == first && h.enabled)
    });
    let base = |id: &str| id.split(" #").next().unwrap_or(id).to_string();
    let new_id = made
        .iter()
        .find(|(h, _)| h.name == first)
        .map(|(_, id)| base(id))
        .unwrap_or_default();
    let alike: Vec<(String, String)> = ids_of(&made)
        .into_iter()
        .filter(|(_, id)| base(id) == new_id)
        .collect();
    let cleanup = |d: Driven| {
        drop(d);
        let said = hyprctl_said(&["output".into(), "remove".into(), first.into()]);
        eprintln!("matrix: hyprctl output remove {first}: {said:?}");
    };
    if alike.len() < 2 {
        eprintln!(
            "matrix: {kind}: {first} is like no other output ({made:?}): the identical outputs test did not run"
        );
        cleanup(d);
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    // By name: `made` is sorted by name, so the n-th of them is ` #n`.
    let want: Vec<(String, String)> = alike
        .iter()
        .enumerate()
        .map(|(i, (name, _))| {
            let id = match i {
                0 => new_id.clone(),
                i => format!("{new_id} #{}", i + 1),
            };
            (name.clone(), id)
        })
        .collect();
    assert_eq!(alike, want, "{kind}: plugged in while running");
    assert_eq!(alike[0].0, first);
    // A run started afresh: the same ids.
    let (mut again, again_dir) = launch(2);
    let fresh = outputs_agree(&mut again, Some(&l), "a run started afresh", |s| {
        s.iter().any(|(h, _)| h.name == first)
    });
    assert_eq!(ids_of(&fresh), ids_of(&made), "{kind}: after a restart");
    drop(again);
    let _ = std::fs::remove_dir_all(&again_dir);
    // Removed while it runs: the others as at the start.
    let said = hyprctl_said(&["output".into(), "remove".into(), first.into()]);
    eprintln!("matrix: hyprctl output remove {first}: {said:?}");
    let after = outputs_agree(&mut d, Some(&l), &format!("{first} removed"), |s| {
        s.iter().all(|(h, _)| h.name != first)
    });
    assert_eq!(ids_of(&after), ids_of(&boot), "{kind}: {first} removed");
    drop(d);
    let _ = std::fs::remove_dir_all(&dir);
}

/// (outputs-matrix) On all four, wherever the compositor offers
/// `zwlr_output_manager_v1`, the `outputs` service of `strand run`
/// against the compositor's own report: `outputs.all` lists its outputs,
/// on or off, at their places with their modes (labwc, with no IPC: with
/// the shell's own `screens`, from the `wl_output`s and xdg-outputs), and
/// every output's `id` is the `Screen.id` of its screen; a move made from
/// outside before any apply (`swaymsg output … position`, Hyprland's
/// monitor rule, `niri msg output … position set`) is followed; and with
/// a second output an `outputs.apply` moving it 500 px right is
/// `succeeded` with `outputs.all` showing it, the compositor shows it,
/// the ids stay, and it is put back the same way. Hyprland 0.57 follows,
/// for each monitor, the oldest output manager that configured it, so a
/// rule set from outside no longer moves a monitor an apply placed: the
/// move from outside comes first (decisions.md outputs-apply).
#[test]
fn the_outputs_service_follows_the_live_compositor() {
    let Ok(kind) = std::env::var("STRAND_MATRIX") else {
        skipped("the outputs test");
        return;
    };
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"));
    let socket = runtime.join(std::env::var_os("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY"));
    if !registry(&socket)
        .iter()
        .any(|i| i == "zwlr_output_manager_v1")
    {
        eprintln!("matrix: {kind} offers no zwlr_output_manager_v1: the outputs test did not run");
        return;
    }
    // labwc: no IPC to compare with; its outputs and screens must agree.
    let live = if without_ipc() { None } else { live() };
    let dir = std::env::temp_dir().join(format!("strand-matrix-outputs-{}", std::process::id()));
    let sock = dir.join("strand.sock");
    let (strand, log, _bus) = launch_strand(
        &dir,
        &[("probe.strand", OUTPUTS_SRC)],
        &[("STRAND_SOCKET", sock.clone().into_os_string())],
    );
    let mut d = Driven { strand, log, sock };
    until("outputs ready and available", || {
        d.alive();
        match (d.value("probe.ready"), d.value("probe.available")) {
            (Some(Value::Bool(true)), Some(Value::Bool(true))) => Ok(()),
            got => Err(format!("ready, available: {got:?}\n{}", d.log_text())),
        }
    });
    let boot = outputs_agree(&mut d, live.as_ref(), "at start", |_| true);
    let ids = ids_of(&boot);
    let Some(l) = &live else {
        eprintln!("matrix: {kind} has no IPC: no move from outside or apply is checked against it");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let second = second_output(l);

    // From outside, before any apply: the second output (else the only
    // one) 500 px right, then back; the others stay where they are.
    let moved = second.clone().unwrap_or_else(|| l.output.clone());
    let home = head(&boot, &moved).clone();
    let there = (home.x + 500, home.y);
    let shows = |what: &str, want: &[Head]| {
        until(&format!("{kind} shows {what}"), || {
            let real = compositor_heads(l.kind);
            match real == want {
                true => Ok(()),
                false => Err(format!("{real:?}\nwanted {want:?}")),
            }
        })
    };
    for (what, at) in [
        ("moved from outside", there),
        ("moved back from outside", (home.x, home.y)),
    ] {
        let what = format!("{moved} {what}");
        let want = alone_at(&boot, &moved, at);
        place_from_outside(l.kind, &home, at);
        shows(&what, &want);
        let now = outputs_agree(&mut d, Some(l), &what, |s| heads_of(s) == want);
        assert_eq!(ids_of(&now), ids, "the ids after {what}");
    }

    // `outputs.apply`: the second output 500 px right, then back.
    if let Some(second) = &second {
        for (what, at) in [("applied", there), ("applied back", (home.x, home.y))] {
            let what = format!("{second} {what}");
            let want = alone_at(&boot, second, at);
            let answered = apply_place(&mut d, second, at);
            assert_eq!(ids_of(&answered), ids, "the ids at the answer: {what}");
            shows(&what, &want);
            let now = outputs_agree(&mut d, Some(l), &what, |s| heads_of(s) == want);
            assert_eq!(ids_of(&now), ids, "the ids after {what}");
        }
    }
    drop(d);
    let _ = std::fs::remove_dir_all(&dir);
}
