//! Hyprland's IPC, our own implementation (the `hyprland` crate is
//! GPL-3.0).
//!
//! `.socket.sock` answers one request per connection (`j/workspaces`,
//! `j/monitors`, `j/clients`, `j/activewindow`, `dispatch …`) and closes;
//! `.socket2.sock` streams `EVENT>>DATA` lines. Formats are Hyprland
//! 0.56.2's (`src/debug/HyprCtl.cpp`, the wiki's IPC page) and 0.57.0's
//! (`src/ipc/s1/Commands.cpp`).
//!
//! (hypr-057) 0.57 names a workspace by its `address`: its number for a
//! numbered one (`"3"`), else its name (`web`, `special:magic`; a rename
//! changes the `name`, not the address). A reply writes `id` only for a
//! numbered workspace, and the workspace events carry the address where
//! 0.56 sent the id (`workspacev2>>web,web`, `focusedmonv2>>DP-1,web`).
//! A workspace without an `id` goes by one the adapter keeps for its
//! address while connected (`Numbers`), from -1337 down in the order
//! first seen, as 0.56 numbered named workspaces, so the services' ids
//! stay what they were. Actions name a named workspace by its address
//! (`name:web`, which 0.57 still takes).
//!
//! Events that carry what changed (`workspacev2`, `focusedmonv2`,
//! `activewindowv2`, `windowtitlev2`, `urgent`, `minimized`) patch the state
//! in place; the rest (`openwindow`, `closewindow`, `movewindowv2`,
//! workspace and monitor changes, `fullscreen`, `configreloaded`) re-read
//! it once per burst.
//!
//! The keyboard layout (`keyboard.layout`, gap 31) is read from
//! `j/devices` at connection and after a reload, the main keyboard's
//! `active_keymap`, and follows `activelayout` (the last keyboard
//! switched wins).
//!
//! Hyprland copies window titles as raw bytes (an XWayland `WM_NAME` of
//! type `STRING` is Latin-1), into events and into JSON replies alike, so
//! both are decoded lossily: a title that is not UTF-8 shows U+FFFD where
//! its bad bytes were, instead of costing the connection.
//!
//! Event data never holds a newline: `EventManager::formatEvent` turns
//! each `\n` into a space, while `j/clients` escapes it. Titles from
//! `j/clients` get the same mapping, so a re-read after a
//! `windowtitlev2` does not change a title back (a spurious `Update`).
//!
//! Actions are `dispatch` requests in one of two dialects. Before 0.55,
//! and on 0.55 or 0.56 with a hyprlang config, a dispatcher and its argument
//! (`dispatch workspace 3`); with a Lua config (0.55 on, the only kind
//! from 0.57) the request's argument is evaluated as `return
//! hl.dispatch(<argument>)`, so it must be a dispatcher object (`dispatch
//! hl.dsp.focus({ workspace = "3" })`). Each dialect's Hyprland refuses
//! the other's form in its own words: a Lua Hyprland answers a classic
//! form with the Lua parser's error (`error: [string "return
//! hl.dispatch(workspace 3)"]:1: ')' expected near '3'`), a classic one
//! answers a Lua form `Invalid dispatcher` (the dispatcher name it reads
//! is `hl.dsp.focus({`; `dispatchRequest` in `src/debug/HyprCtl.cpp`,
//! 0.54.3 and 0.56.2 alike). The adapter sends the Lua form first and,
//! when Hyprland refuses it that way, the classic form, keeping whichever
//! was understood for the rest of the connection (decisions.md,
//! wave4-exit-ci and laptop-resilience).
//! `win.maximize()` and `win.fullscreen()` are Hyprland's own fullscreen
//! toggles (modes 1 and 0): `hl.dsp.window.fullscreen({ mode = …, window
//! = … })` in Lua; the classic `fullscreen` dispatcher acts on the focused
//! window only, so its form is a `[[BATCH]]` that focuses the window
//! first (decisions.md, laptop-open).
//!
//! `j/clients` reports each window's `stableId`, the same `{:x}` string
//! Hyprland sends as its `ext-foreign-toplevel-list-v1` identifier
//! (`src/protocols/ForeignToplevel.cpp`), so windows join the protocol.
//!
//! A reply the adapter cannot read (not JSON, or without a field it needs:
//! an address, an id, a name), eight lines in a row that are no event (no
//! `>>`), or an action every Hyprland has (focus, close) refused in both
//! dialects degrade the adapter (`understood`; a later action refused in
//! both is only rejected, `understood::tells_syntax`): the protocols
//! serve until Hyprland is understood again,
//! and the diagnostic names Hyprland's version (`j/version`, read then).
//! An event name it does not know is ignored, as before.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use super::backoff::Backoff;
use super::lines::{MAX_MESSAGE, next_line, too_long};
use super::model::{WinRect, Window, WmState, Workspace, XkbNames};
use super::understood::{self, Degradation, SessionEnd, Strikes};
use super::{AdapterMsg, Cmd, IpcSnapshot, LayoutSwitch, WmAction, WmError};

/// How long one request may take; Hyprland answers synchronously.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Hyprland cuts socket2 event data at 1024 bytes
/// (`src/managers/EventManager.cpp`, `data.substr(0, 1024)`).
const EVENT_DATA_CAP: usize = 1024;

// The fields the adapter needs are required: a reply without one (a
// renamed field in a newer Hyprland) is not understood, instead of read
// as empty (`understood`). The rest default.

/// A reply's `id` for a workspace 0.57 writes none for (a named or
/// special one), until [`State::replace`] gives it one from `Numbers`.
const UNNUMBERED: i64 = i64::MIN;

fn unnumbered() -> i64 {
    UNNUMBERED
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(crate) struct WsRef {
    #[serde(default = "unnumbered")]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    /// (hypr-057) 0.57's name for it; empty before.
    #[serde(default)]
    pub address: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(crate) struct Monitor {
    #[serde(default)]
    pub id: i64,
    pub name: String,
    pub focused: bool,
    #[serde(rename = "activeWorkspace")]
    pub active_workspace: WsRef,
    #[serde(default)]
    pub disabled: bool,
    /// Make, model and serial, as a rule's `desc:` names a monitor.
    #[serde(default)]
    pub description: String,
    /// (services-round) Its place in the layout, logical: a window's
    /// `at` less this is its place on the monitor.
    #[serde(default)]
    pub x: i64,
    #[serde(default)]
    pub y: i64,
}

/// One of `j/workspacerules`' rules (0.56.2's `getWorkspaceRuleData`:
/// each field only when the rule sets it). Only what places a workspace
/// on a monitor is read; a reply that does not parse is no rules (an old
/// Hyprland, or a new shape), never a reason to degrade.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(crate) struct Rule {
    /// The workspace selector: `3`, `name:web`, `r[1-5]`, `special:…`.
    #[serde(rename = "workspaceString")]
    pub workspace: String,
    /// The monitor: a connector name, or `desc:` and its description.
    #[serde(default)]
    pub monitor: String,
    #[serde(default = "enabled")]
    pub enabled: bool,
}

fn enabled() -> bool {
    true
}

/// `j/devices`' reply (0.56.2's `devicesRequest`): only its keyboards'
/// layouts are read.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(crate) struct Devices {
    #[serde(default)]
    pub keyboards: Vec<Keyboard>,
}

/// One of `j/devices`' keyboards.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(crate) struct Keyboard {
    #[serde(default)]
    pub name: String,
    /// (services-round) Its xkb rule names, as Hyprland's `input`
    /// config set them: `layout` is a comma-separated list (`us,de`),
    /// `variant` one per layout (`,nodeadkeys`).
    #[serde(default)]
    pub rules: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub layout: String,
    #[serde(default)]
    pub variant: String,
    #[serde(default)]
    pub options: String,
    /// The active layout's name, as the keymap names it: `English (US)`.
    #[serde(default)]
    pub active_keymap: String,
    /// The keyboard Hyprland's `switchxkblayout current` acts on (the
    /// last one typed on).
    #[serde(default)]
    pub main: bool,
}

impl Devices {
    /// The keyboard `keyboard.layout` follows: the main one, else the
    /// first.
    fn keyboard(&self) -> Option<&Keyboard> {
        self.keyboards
            .iter()
            .find(|k| k.main)
            .or(self.keyboards.first())
    }

    /// The layout `keyboard.layout` starts from: the main keyboard's,
    /// else the first keyboard's (gap 31).
    pub(crate) fn layout(&self) -> Option<String> {
        self.keyboard()
            .map(|k| k.active_keymap.clone())
            .filter(|l| !l.is_empty())
    }

    /// (services-round) The xkb rule names of that keyboard: what its
    /// layouts are named from ([`XkbNames::layout_names`]).
    pub(crate) fn names(&self) -> Option<XkbNames> {
        self.keyboard().map(|k| XkbNames {
            rules: k.rules.clone(),
            model: k.model.clone(),
            layout: k.layout.clone(),
            variant: k.variant.clone(),
            options: k.options.clone(),
        })
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(crate) struct HWorkspace {
    #[serde(default = "unnumbered")]
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub monitor: String,
    /// (hypr-057) 0.57's name for it; empty before.
    #[serde(default)]
    pub address: String,
}

impl HWorkspace {
    /// What actions name it by: 0.57's address, else (0.56) its name.
    fn address(&self) -> &str {
        if self.address.is_empty() {
            &self.name
        } else {
            &self.address
        }
    }
}

/// (hypr-057) The ids the adapter gives the workspaces 0.57 writes no
/// `id` for, by address (else name), for as long as it is connected:
/// from -1337 down in the order first seen, never reused.
#[derive(Clone, Debug, Default)]
pub(crate) struct Numbers {
    given: HashMap<String, i64>,
}

impl Numbers {
    /// The id of a workspace a reply wrote `id`, `address` and `name`
    /// for: its own, else the one kept for its address; -1 (no
    /// workspace, as 0.56 wrote it) when it names none.
    fn of(&mut self, id: i64, address: &str, name: &str) -> i64 {
        if id != UNNUMBERED {
            return id;
        }
        let key = if address.is_empty() { name } else { address };
        if key.is_empty() {
            return -1;
        }
        let next = -1337 - self.given.len() as i64;
        *self.given.entry(key.to_string()).or_insert(next)
    }

    /// The id an event's workspace field names: a number (0.56's id, or
    /// 0.57's address of a numbered workspace), else the id kept for that
    /// address.
    fn named(&self, field: &str) -> Option<i64> {
        field
            .parse::<i64>()
            .ok()
            .or_else(|| self.given.get(field).copied())
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(crate) struct Client {
    pub address: String,
    pub mapped: bool,
    pub workspace: WsRef,
    #[serde(default)]
    pub class: String,
    #[serde(default)]
    pub title: String,
    /// A bool before Hyprland 0.42, a mode number (0 = none) since.
    #[serde(default)]
    pub fullscreen: serde_json::Value,
    /// The `ext-foreign-toplevel-list-v1` identifier (`{:x}` of the
    /// window's stable id); empty before Hyprland reported it.
    #[serde(rename = "stableId", default)]
    pub stable_id: String,
    /// (services-round) Its place and size in the layout, logical.
    #[serde(default)]
    pub at: Option<[i64; 2]>,
    #[serde(default)]
    pub size: Option<[i64; 2]>,
    /// The monitor it is on, by id.
    #[serde(default)]
    pub monitor: Option<i64>,
}

impl Client {
    /// The internal fullscreen mode: 0 none, 1 maximized, 2 fullscreen
    /// (0.56.2's `eFullscreenMode`; 0.42 to 0.5x had the same values as
    /// bits, 3 for both). A bool before 0.42: `true` is fullscreen.
    fn fullscreen_mode(&self) -> i64 {
        match &self.fullscreen {
            serde_json::Value::Bool(b) => i64::from(*b) * 2,
            serde_json::Value::Number(n) => n.as_i64().unwrap_or(0),
            _ => 0,
        }
    }

    fn is_fullscreen(&self) -> bool {
        self.fullscreen_mode() & 2 != 0
    }

    fn is_maximized(&self) -> bool {
        self.fullscreen_mode() == 1
    }
}

/// What one event did to the state.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Nothing the services show.
    None,
    /// The state was patched.
    Changed,
    /// The state must be read again.
    Requery,
    /// `configreloaded`: re-read too (rules may move workspaces).
    Reloaded,
}

/// Hyprland's state as its requests report it, plus what only events
/// tell (urgency, minimised).
#[derive(Clone, Debug, Default)]
pub(crate) struct State {
    pub monitors: Vec<Monitor>,
    pub workspaces: Vec<HWorkspace>,
    pub clients: Vec<Client>,
    /// The focused window's address (`0x…`).
    pub active: Option<String>,
    pub urgent: HashSet<String>,
    pub minimized: HashSet<String>,
    /// `j/workspacerules`: where workspaces go before they exist.
    pub rules: Vec<Rule>,
    /// The active keyboard layout: `j/devices`' main keyboard's, then
    /// the last `activelayout` (gap 31).
    pub keyboard_layout: Option<String>,
    /// (services-round) The main keyboard's rule names, which the
    /// `keyboard` service names the layouts from while they are read.
    pub keyboard_rules: Option<XkbNames>,
    /// (services-round) The submap from the last `submap` event; `None`
    /// in the default one (and at connection, which Hyprland does not
    /// tell).
    pub submap: Option<String>,
    /// (hypr-057) The ids of workspaces without one.
    pub numbers: Numbers,
}

/// Addresses come as `0x55d…` from requests and as `55d…` in events.
fn address(raw: &str) -> String {
    let raw = raw.trim();
    if raw.starts_with("0x") {
        raw.to_string()
    } else {
        format!("0x{raw}")
    }
}

fn is_special(name: &str) -> bool {
    name.starts_with("special:") || name == "special"
}

impl State {
    /// Replaces what requests report, keeping event-only facts for the
    /// windows that still exist.
    pub(crate) fn replace(
        &mut self,
        monitors: Vec<Monitor>,
        workspaces: Vec<HWorkspace>,
        clients: Vec<Client>,
        active: Option<Client>,
    ) {
        self.monitors = monitors;
        self.workspaces = workspaces;
        self.clients = clients;
        let n = &mut self.numbers;
        for w in &mut self.workspaces {
            w.id = n.of(w.id, &w.address, &w.name);
        }
        let refs = self.monitors.iter_mut().map(|m| &mut m.active_workspace);
        for r in refs.chain(self.clients.iter_mut().map(|c| &mut c.workspace)) {
            r.id = n.of(r.id, &r.address, &r.name);
        }
        for c in &mut self.clients {
            // As `windowtitlev2` sends it (see the module docs).
            if c.title.contains('\n') {
                c.title = c.title.replace('\n', " ");
            }
        }
        self.active = active
            .filter(|c| !c.address.is_empty())
            .map(|c| address(&c.address));
        let live: HashSet<&str> = self.clients.iter().map(|c| c.address.as_str()).collect();
        self.urgent.retain(|a| live.contains(a.as_str()));
        self.minimized.retain(|a| live.contains(a.as_str()));
    }

    /// Applies one raw socket2 line (`EVENT>>DATA`), decoding its data
    /// lossily. A `windowtitlev2` whose data reached Hyprland's cap may be
    /// cut short (even inside a UTF-8 sequence): the title is re-read from
    /// `j/clients`, which is not cut.
    pub(crate) fn apply_line(&mut self, line: &[u8]) -> Effect {
        let (event, data) = match line.windows(2).position(|w| w == b">>") {
            Some(i) => (&line[..i], &line[i + 2..]),
            None => (line, &[][..]),
        };
        let event = String::from_utf8_lossy(event);
        if event == "windowtitlev2" && data.len() >= EVENT_DATA_CAP {
            return Effect::Requery;
        }
        self.apply(&event, &String::from_utf8_lossy(data))
    }

    /// Applies one socket2 event.
    pub(crate) fn apply(&mut self, event: &str, data: &str) -> Effect {
        match event {
            // `ID,NAME` (0.56) or `ADDRESS,NAME` (0.57).
            "workspacev2" => {
                let Some((id, _name)) = data.split_once(',') else {
                    return Effect::Requery;
                };
                let Some(id) = self.numbers.named(id) else {
                    return Effect::Requery;
                };
                let Some(ws) = self.workspaces.iter().find(|w| w.id == id) else {
                    return Effect::Requery;
                };
                let monitor = ws.monitor.clone();
                let mut changed = false;
                for m in &mut self.monitors {
                    let focused = m.name == monitor;
                    if focused && m.active_workspace.id != id {
                        m.active_workspace = WsRef {
                            id,
                            name: ws.name.clone(),
                            address: ws.address.clone(),
                        };
                        changed = true;
                    }
                    changed |= m.focused != focused;
                    m.focused = focused;
                }
                if changed {
                    Effect::Changed
                } else {
                    Effect::None
                }
            }
            // `MONITOR,ID` (0.56) or `MONITOR,ADDRESS` (0.57).
            "focusedmonv2" => {
                let Some((mon, id)) = data.split_once(',') else {
                    return Effect::Requery;
                };
                let Some(id) = self.numbers.named(id) else {
                    return Effect::Requery;
                };
                if !self.monitors.iter().any(|m| m.name == mon)
                    || !self.workspaces.iter().any(|w| w.id == id)
                {
                    return Effect::Requery;
                }
                let (name, address) = self
                    .workspaces
                    .iter()
                    .find(|w| w.id == id)
                    .map(|w| (w.name.clone(), w.address.clone()))
                    .unwrap_or_default();
                for m in &mut self.monitors {
                    m.focused = m.name == mon;
                    if m.focused {
                        m.active_workspace = WsRef {
                            id,
                            name: name.clone(),
                            address: address.clone(),
                        };
                    }
                }
                Effect::Changed
            }
            "activewindowv2" => {
                let addr = data.trim();
                let active = (!addr.is_empty() && addr != ",").then(|| address(addr));
                if let Some(a) = &active {
                    self.urgent.remove(a);
                }
                if self.active == active {
                    return Effect::None;
                }
                self.active = active;
                Effect::Changed
            }
            "windowtitlev2" => {
                // The title may hold commas: split at the first only.
                let Some((addr, title)) = data.split_once(',') else {
                    return Effect::None;
                };
                let addr = address(addr);
                match self.clients.iter_mut().find(|c| c.address == addr) {
                    Some(c) if c.title != title => {
                        c.title = title.to_string();
                        Effect::Changed
                    }
                    Some(_) => Effect::None,
                    None => Effect::Requery,
                }
            }
            "urgent" => {
                let addr = address(data);
                if self.active.as_deref() == Some(addr.as_str()) {
                    return Effect::None;
                }
                if self.urgent.insert(addr) {
                    Effect::Changed
                } else {
                    Effect::None
                }
            }
            "minimized" => {
                let Some((addr, state)) = data.split_once(',') else {
                    return Effect::None;
                };
                let addr = address(addr);
                let changed = if state.trim() == "1" {
                    self.minimized.insert(addr)
                } else {
                    self.minimized.remove(&addr)
                };
                if changed {
                    Effect::Changed
                } else {
                    Effect::None
                }
            }
            "configreloaded" => Effect::Reloaded,
            // (services-round) `NAME`: the submap entered; empty data is
            // the default one.
            "submap" => {
                let name = data.trim();
                let submap = (!name.is_empty() && name != "default").then(|| name.to_string());
                if self.submap == submap {
                    return Effect::None;
                }
                self.submap = submap;
                Effect::Changed
            }
            // `KEYBOARD,LAYOUT`: a keyboard's layout switched. A layout's
            // name may hold commas (`English (US, intl., with dead
            // keys)`), a device's does not: split at the first. The last
            // keyboard switched wins.
            "activelayout" => {
                let Some((_keyboard, layout)) = data.split_once(',') else {
                    return Effect::None;
                };
                let layout = (!layout.is_empty()).then(|| layout.to_string());
                if layout.is_none() || self.keyboard_layout == layout {
                    return Effect::None;
                }
                self.keyboard_layout = layout;
                Effect::Changed
            }
            // Structure changed: read it again (once per burst).
            "openwindow" | "closewindow" | "kill" | "movewindow" | "movewindowv2"
            | "createworkspace" | "createworkspacev2" | "destroyworkspace"
            | "destroyworkspacev2" | "moveworkspace" | "moveworkspacev2" | "renameworkspace"
            | "monitoradded" | "monitoraddedv2" | "monitorremoved" | "monitorremovedv2"
            | "fullscreen" | "changefloatingmode" => Effect::Requery,
            // `workspace`, `focusedmon`, `activewindow`, `windowtitle` come
            // with their v2 twins; layers, window layouts, submaps and the
            // rest show nothing.
            _ => Effect::None,
        }
    }

    /// The typed state. Special workspaces (Hyprland's scratchpads) are
    /// left out; their windows count as minimised.
    pub(crate) fn snapshot(&self) -> IpcSnapshot {
        let focused_mon = self.monitors.iter().find(|m| m.focused);
        let mut workspaces: Vec<Workspace> = self
            .workspaces
            .iter()
            .filter(|w| !is_special(&w.name))
            .map(|w| Workspace {
                id: w.id,
                name: w.name.clone(),
                focused: focused_mon.is_some_and(|m| m.active_workspace.id == w.id),
                active: self
                    .monitors
                    .iter()
                    .any(|m| !m.disabled && m.active_workspace.id == w.id),
                screen: w.monitor.clone(),
                ..Default::default()
            })
            .collect();
        // Numbered workspaces by number, then named ones (negative ids
        // from -1337 down) in creation order.
        workspaces.sort_by_key(|w| (w.id < 0, w.id.unsigned_abs()));
        let configured = self.configured();
        let mut toplevel_ids = Vec::new();
        let windows = self
            .clients
            .iter()
            .filter(|c| c.mapped)
            .map(|c| {
                if !c.stable_id.is_empty() {
                    toplevel_ids.push((c.address.clone(), c.stable_id.clone()));
                }
                let special = is_special(&c.workspace.name);
                // Its place on its monitor: the layout's less the
                // monitor's.
                let rect = match (c.at, c.size) {
                    (Some([x, y]), Some([w, h])) => {
                        let m = self.monitors.iter().find(|m| Some(m.id) == c.monitor);
                        let (mx, my) = m.map_or((0, 0), |m| (m.x, m.y));
                        Some(WinRect {
                            x: x - mx,
                            y: y - my,
                            width: w,
                            height: h,
                        })
                    }
                    _ => None,
                };
                Window {
                    id: c.address.clone(),
                    title: c.title.clone(),
                    app_id: c.class.clone(),
                    icon: String::new(),
                    workspace: (!special && c.workspace.id != -1).then_some(c.workspace.id),
                    focused: self.active.as_deref() == Some(c.address.as_str()),
                    minimized: special || self.minimized.contains(&c.address),
                    maximized: c.is_maximized(),
                    fullscreen: c.is_fullscreen(),
                    urgent: self.urgent.contains(&c.address),
                    // Set by the service from the desktop entries.
                    app: None,
                    // Set by `merge` from `toplevel_ids`.
                    toplevel: None,
                    rect,
                    strip: None,
                }
            })
            .collect();
        IpcSnapshot {
            state: WmState {
                name: "Hyprland".into(),
                workspaces,
                windows,
                focused_screen: focused_mon.map(|m| m.name.clone()),
                configured,
                keyboard_layout: self.keyboard_layout.clone(),
                // Named by the `keyboard` service, only while read.
                keyboard_layouts: Vec::new(),
                keyboard_rules: self.keyboard_rules.clone(),
                mode: self.submap.clone(),
            },
            toplevel_ids,
            window_states: true,
        }
    }

    /// The workspaces the rules place on a monitor that is on, and that
    /// do not exist yet, by number (Gaps 3, decisions.md m6-w2-services).
    /// Only a numbered rule (`workspace = 4, monitor:DP-1`) makes one: a
    /// numbered workspace's id is its number, so the slot keeps its id
    /// when Hyprland makes it, and `dispatch workspace 4` makes it on the
    /// rule's monitor. A named rule's workspace gets an id only when made,
    /// and a selector (`r[1-5]`, `m[…]`) names no one workspace. The
    /// first rule naming a monitor for a number places it.
    pub(crate) fn configured(&self) -> Vec<Workspace> {
        let mut out: Vec<Workspace> = Vec::new();
        for rule in self.rules.iter().filter(|r| r.enabled) {
            let Ok(id) = rule.workspace.trim().parse::<i64>() else {
                continue;
            };
            if id <= 0
                || out.iter().any(|w| w.id == id)
                || self.workspaces.iter().any(|w| w.id == id)
            {
                continue;
            }
            let monitor = rule.monitor.trim();
            let on = self.monitors.iter().filter(|m| !m.disabled).find(|m| {
                match monitor.strip_prefix("desc:") {
                    Some(desc) => {
                        let desc = desc.trim();
                        !desc.is_empty() && m.description.starts_with(desc)
                    }
                    None => !monitor.is_empty() && m.name == monitor,
                }
            });
            let Some(m) = on else {
                continue;
            };
            out.push(Workspace {
                id,
                name: id.to_string(),
                screen: m.name.clone(),
                ..Default::default()
            });
        }
        out.sort_by_key(|w| w.id);
        out
    }

    /// The `workspace` dispatcher's argument for workspace `id`: an
    /// existing one by number (a named one by `name:` and its address),
    /// else a number not made yet (Hyprland makes it, on its rule's
    /// monitor if any).
    fn workspace_target(&self, id: i64) -> Result<String, WmError> {
        match self.workspaces.iter().find(|w| w.id == id) {
            Some(_) if id > 0 => Ok(id.to_string()),
            Some(ws) => Ok(format!("name:{}", ws.address())),
            None if id > 0 => Ok(id.to_string()),
            None => Err(WmError::UnknownWorkspace(id)),
        }
    }

    /// The `workspace` dispatcher's argument for the workspace named
    /// `name`: an existing one by its id, else a number by number, else a
    /// new named workspace (`name:`).
    fn named_target(&self, name: &str) -> Result<String, WmError> {
        if let Some(ws) = self
            .workspaces
            .iter()
            .find(|w| w.name == name && !is_special(&w.name))
        {
            return self.workspace_target(ws.id);
        }
        let name = name.trim();
        if let Ok(n) = name.parse::<i64>()
            && n > 0
        {
            return Ok(n.to_string());
        }
        if name.is_empty() || is_special(name) {
            return Err(WmError::UnknownWorkspaceName(name.to_string()));
        }
        Ok(format!("name:{name}"))
    }

    /// The `dispatch` request for an action in `dialect` (see the module
    /// docs).
    pub(crate) fn dispatch_for(
        &self,
        action: &WmAction,
        dialect: Dialect,
    ) -> Result<String, WmError> {
        let lua = dialect == Dialect::Lua;
        let workspace = |target: String| {
            if lua {
                format!(
                    "dispatch hl.dsp.focus({{ workspace = {} }})",
                    lua_string(&target)
                )
            } else {
                format!("dispatch workspace {target}")
            }
        };
        match action {
            WmAction::FocusWorkspace(id) => self.workspace_target(*id).map(workspace),
            // A numbered workspace's id is its number.
            WmAction::FocusWorkspaceNumber(n) if *n > 0 => Ok(workspace(n.to_string())),
            WmAction::FocusWorkspaceNumber(n) => Err(WmError::UnknownWorkspace(*n)),
            WmAction::FocusWorkspaceNamed(name) => self.named_target(name).map(workspace),
            WmAction::FocusWindow(a) => {
                self.client(a)?;
                Ok(if lua {
                    format!(
                        "dispatch hl.dsp.focus({{ window = {} }})",
                        lua_string(&format!("address:{a}"))
                    )
                } else {
                    format!("dispatch focuswindow address:{a}")
                })
            }
            WmAction::CloseWindow(a) => {
                self.client(a)?;
                Ok(if lua {
                    format!(
                        "dispatch hl.dsp.window.close({{ window = {} }})",
                        lua_string(&format!("address:{a}"))
                    )
                } else {
                    format!("dispatch closewindow address:{a}")
                })
            }
            WmAction::MinimizeWindow(_) => Err(WmError::Unsupported(
                "Hyprland has no minimise; move the window to a special workspace",
            )),
            // (services-round) Moved without following it: the classic
            // `movetoworkspacesilent`; the Lua dispatcher takes the
            // window, as `close` and `fullscreen` do, and follows unless
            // told `follow = false` (its silent move; the compositor
            // matrix caught focus following on Hyprland 0.56).
            WmAction::MoveWindow { window, workspace } => {
                self.client(window)?;
                let target = self.workspace_target(*workspace)?;
                Ok(if lua {
                    format!(
                        "dispatch hl.dsp.window.move({{ workspace = {}, follow = false, window = {} }})",
                        lua_string(&target),
                        lua_string(&format!("address:{window}"))
                    )
                } else {
                    format!("dispatch movetoworkspacesilent {target},address:{window}")
                })
            }
            // (ws-move) A workspace that exists, to a monitor that is on:
            // the classic `moveworkspacetomonitor`, the Lua dispatcher's
            // `hl.dsp.workspace.move`. One already there is not sent
            // ([`State::in_place`]).
            WmAction::MoveWorkspace { workspace, screen } => {
                self.move_target(*workspace, screen)?;
                let target = self.workspace_target(*workspace)?;
                // The classic dispatcher splits its argument at the first
                // space: a name with one would name another workspace
                // (review round 1).
                if !lua && target.contains(char::is_whitespace) {
                    return Err(WmError::Unsupported(
                        "the classic `moveworkspacetomonitor` cannot name a workspace whose name has a space",
                    ));
                }
                Ok(if lua {
                    format!(
                        "dispatch hl.dsp.workspace.move({{ workspace = {}, monitor = {} }})",
                        lua_string(&target),
                        lua_string(screen)
                    )
                } else {
                    format!("dispatch moveworkspacetomonitor {target} {screen}")
                })
            }
            // (services-round) Not a dispatcher: Hyprland's own request,
            // the same in both dialects, on every keyboard.
            WmAction::SwitchLayout(to) => Ok(match to {
                LayoutSwitch::Next => "switchxkblayout all next".to_string(),
                LayoutSwitch::Index(i) => format!("switchxkblayout all {i}"),
            }),
            // Hyprland's own toggles: maximized is its fullscreen mode 1,
            // fullscreen mode 0 (the dispatcher's argument; the mode
            // `j/clients` then reports is 1 or 2). The Lua dispatcher takes
            // the window; the classic `fullscreen` acts on the focused
            // window only, so the classic form focuses it first, in one
            // batch.
            WmAction::MaximizeWindow(a) | WmAction::FullscreenWindow(a) => {
                self.client(a)?;
                let maximize = matches!(action, WmAction::MaximizeWindow(_));
                Ok(if lua {
                    format!(
                        "dispatch hl.dsp.window.fullscreen({{ mode = \"{}\", window = {} }})",
                        if maximize { "maximized" } else { "fullscreen" },
                        lua_string(&format!("address:{a}"))
                    )
                } else {
                    format!(
                        "[[BATCH]]dispatch focuswindow address:{a};dispatch fullscreen {}",
                        if maximize { 1 } else { 0 }
                    )
                })
            }
        }
    }

    /// (ws-move) The workspace `id` (made, not special) and whether it is
    /// on monitor `screen` (on) already.
    fn move_target(&self, id: i64, screen: &str) -> Result<bool, WmError> {
        let ws = self
            .workspaces
            .iter()
            .find(|w| w.id == id && !is_special(&w.name))
            .ok_or(WmError::UnknownWorkspace(id))?;
        if !self
            .monitors
            .iter()
            .any(|m| m.name == screen && !m.disabled)
        {
            return Err(WmError::UnknownScreen(screen.to_string()));
        }
        Ok(ws.monitor == screen)
    }

    /// (ws-move) An action already done: a workspace moved to the
    /// monitor it is on, answered `Ok` without a request.
    pub(crate) fn in_place(&self, action: &WmAction) -> bool {
        match action {
            WmAction::MoveWorkspace { workspace, screen } => {
                self.move_target(*workspace, screen) == Ok(true)
            }
            _ => false,
        }
    }

    fn client(&self, address: &str) -> Result<&Client, WmError> {
        self.clients
            .iter()
            .find(|c| c.address == address)
            .ok_or_else(|| WmError::UnknownWindow(address.to_string()))
    }
}

/// One request on `.socket.sock`: Hyprland answers and closes.
pub(crate) async fn request(path: &Path, command: &str) -> io::Result<String> {
    let run = async {
        let mut s = UnixStream::connect(path).await?;
        s.write_all(command.as_bytes()).await?;
        let mut out = Vec::new();
        (&mut s)
            .take(MAX_MESSAGE as u64 + 1)
            .read_to_end(&mut out)
            .await?;
        if out.len() > MAX_MESSAGE {
            return Err(too_long());
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    };
    tokio::time::timeout(REQUEST_TIMEOUT, run)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Hyprland did not answer"))?
}

/// A state request's reply. No answer at all (Hyprland closed the
/// connection, as it does when it goes away) is a lost socket.
async fn request_text(path: &Path, command: &str) -> Result<String, SessionEnd> {
    let text = request(path, command).await?;
    if text.is_empty() {
        return Err(SessionEnd::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("Hyprland closed {command} without an answer"),
        )));
    }
    Ok(text)
}

/// The JSON reply `text` to `command`, or what was not understood.
fn parse_reply<T: for<'de> Deserialize<'de>>(command: &str, text: &str) -> Result<T, String> {
    serde_json::from_str(text).map_err(|e| {
        format!(
            "the reply to {command} ({e}: `{}`)",
            understood::excerpt(text)
        )
    })
}

/// `j/activewindow`'s reply: `{}` when no window has focus.
fn parse_active(text: &str) -> Result<Option<Client>, String> {
    let value: serde_json::Value = parse_reply("j/activewindow", text)?;
    if value.as_object().is_some_and(|o| o.is_empty()) {
        return Ok(None);
    }
    parse_reply("j/activewindow", text).map(Some)
}

/// Reads the whole state. A reply that is not the JSON expected (or
/// lacks a field the adapter needs) is not understood.
async fn query(requests: &Path, state: &mut State) -> Result<(), SessionEnd> {
    let read = |command: &'static str| request_text(requests, command);
    let monitors = parse_reply("j/monitors", &read("j/monitors").await?);
    let monitors = monitors.map_err(SessionEnd::reply)?;
    let workspaces = parse_reply("j/workspaces", &read("j/workspaces").await?);
    let workspaces = workspaces.map_err(SessionEnd::reply)?;
    let clients = parse_reply("j/clients", &read("j/clients").await?);
    let clients = clients.map_err(SessionEnd::reply)?;
    let active = parse_active(&read("j/activewindow").await?).map_err(SessionEnd::reply)?;
    state.replace(monitors, workspaces, clients, active);
    Ok(())
}

/// Reads the workspace rules (`j/workspacerules`), at connection and
/// after a config reload (only a reload or a `keyword` changes them).
/// They are extra: a Hyprland that does not answer them, or answers in
/// another shape, has none and is understood all the same.
async fn read_rules(requests: &Path, state: &mut State) -> Result<(), SessionEnd> {
    let text = request_text(requests, "j/workspacerules").await?;
    state.rules = match parse_reply::<Vec<Rule>>("j/workspacerules", &text) {
        Ok(rules) => rules,
        Err(e) => {
            log::debug!("Hyprland IPC: no workspace rules: {e}");
            Vec::new()
        }
    };
    Ok(())
}

/// Reads the keyboards' layouts (`j/devices`), at connection and after a
/// config reload (which may set new layouts); `activelayout` events
/// follow each switch. Extra, as the rules are: a reply it cannot read
/// leaves the layout unknown (gap 31).
async fn read_devices(requests: &Path, state: &mut State) -> Result<(), SessionEnd> {
    let text = request_text(requests, "j/devices").await?;
    let devices = match parse_reply::<Devices>("j/devices", &text) {
        Ok(devices) => devices,
        Err(e) => {
            log::debug!("Hyprland IPC: no keyboard layout: {e}");
            Devices::default()
        }
    };
    state.keyboard_layout = devices.layout();
    // (services-round) The layouts are named from these by the
    // `keyboard` service, only while it shows them.
    state.keyboard_rules = devices.names();
    Ok(())
}

/// The version Hyprland reports (`j/version`'s `version`, else its
/// `tag` without the `v`), for a diagnostic; `None` when it does not say.
async fn version(requests: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct Version {
        #[serde(default)]
        version: String,
        #[serde(default)]
        tag: String,
    }
    let text = request(requests, "j/version").await.ok()?;
    let v: Version = serde_json::from_str(&text).ok()?;
    let v = if v.version.is_empty() {
        v.tag.trim_start_matches('v').to_string()
    } else {
        v.version
    };
    (!v.is_empty()).then_some(v)
}

/// The adapter: connects, reads, follows events; reconnects with backoff,
/// and degrades (`understood`) while Hyprland is not understood.
pub(crate) async fn run(
    requests: PathBuf,
    events: PathBuf,
    tx: UnboundedSender<AdapterMsg>,
    mut cmds: UnboundedReceiver<Cmd>,
) {
    let mut backoff = Backoff::new();
    let mut state = State::default();
    let mut degradation = Degradation::default();
    loop {
        let end = session(
            &requests,
            &events,
            &tx,
            &mut cmds,
            &mut state,
            &mut backoff,
            &mut degradation,
        )
        .await;
        let msg = match end {
            Ok(()) => return,
            Err(SessionEnd::Io(e)) => {
                log::warn!("Hyprland IPC: {e}; reconnecting");
                Some(AdapterMsg::Connected(false))
            }
            Err(SessionEnd::NotUnderstood(n)) => {
                let v = version(&requests).await;
                degradation.ended("Hyprland", n, v)
            }
        };
        if msg.is_some_and(|m| tx.send(m).is_err()) {
            return;
        }
        backoff.wait(&mut cmds).await;
    }
}

/// One connection's life. `Ok` only when logic is gone.
async fn session(
    requests: &Path,
    events: &Path,
    tx: &UnboundedSender<AdapterMsg>,
    cmds: &mut UnboundedReceiver<Cmd>,
    state: &mut State,
    backoff: &mut Backoff,
    degradation: &mut Degradation,
) -> Result<(), SessionEnd> {
    // Subscribe first, so nothing between the read and the stream is lost.
    let stream = UnixStream::connect(events).await?;
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::new();
    query(requests, state).await?;
    read_rules(requests, state).await?;
    read_devices(requests, state).await?;
    // Actions this Hyprland refused in both dialects stay refused until
    // it reports another version.
    degradation.check_refusal(version(requests)).await?;
    // After a stream that was not understood, up only once this one
    // carried an event (`understood::Degradation`).
    let mut up = !degradation.on_probation();
    if up && !degradation.come_up(tx, backoff, state.snapshot()) {
        return Ok(());
    }
    let mut cmds_open = true;
    // The dispatch dialect: Lua until Hyprland refuses it.
    let mut dialect = Dialect::Lua;
    let mut strikes = Strikes::default();
    loop {
        tokio::select! {
            line = next_line(&mut reader, &mut buf) => {
                let Some(line) = line? else {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "event socket closed").into());
                };
                let mut requery = false;
                let mut changed = false;
                let mut reloads = 0;
                let mut handle = |line: &[u8]| -> Result<(), SessionEnd> {
                    // Every event is `EVENT>>DATA`; a line without `>>`
                    // is none (`understood`): re-read, and count it.
                    if !line.windows(2).any(|w| w == b">>") {
                        strikes.garbage("Hyprland", line)?;
                        requery = true;
                        return Ok(());
                    }
                    strikes.event();
                    match state.apply_line(line) {
                        Effect::None => {}
                        Effect::Changed => changed = true,
                        Effect::Requery => requery = true,
                        Effect::Reloaded => {
                            requery = true;
                            reloads += 1;
                        }
                    }
                    Ok(())
                };
                handle(&line)?;
                // The rest of a burst that is already here.
                while let Some(next) =
                    futures_lite::future::poll_once(next_line(&mut reader, &mut buf)).await
                {
                    match next? {
                        Some(l) => handle(&l)?,
                        None => break,
                    }
                }
                if requery {
                    query(requests, state).await?;
                }
                if reloads > 0 {
                    read_rules(requests, state).await?;
                    read_devices(requests, state).await?;
                }
                if !up {
                    if !strikes.seen_event() {
                        continue;
                    }
                    up = true;
                    if !degradation.come_up(tx, backoff, state.snapshot()) {
                        return Ok(());
                    }
                } else if (changed || requery) && tx.send(AdapterMsg::State(Box::new(state.snapshot()))).is_err() {
                    return Ok(());
                }
                for _ in 0..reloads {
                    if tx.send(AdapterMsg::Reloaded { failed: None }).is_err() {
                        return Ok(());
                    }
                }
            }
            cmd = cmds.recv(), if cmds_open => match cmd {
                // Not up: the services act through the protocols.
                Some((_, reply)) if !up => {
                    if let Some(r) = reply {
                        let _ = r.send(Err(WmError::NotConnected));
                    }
                }
                Some((action, reply)) if state.in_place(&action) => {
                    if let Some(r) = reply {
                        let _ = r.send(Ok(()));
                    }
                }
                Some((action, reply)) => {
                    let (result, refused_both) =
                        dispatch_either(requests, state, &action, &mut dialect).await;
                    if let Some(r) = reply {
                        let _ = r.send(result);
                    }
                    if let Some(what) = refused_both {
                        return Err(SessionEnd::actions(what));
                    }
                }
                None => cmds_open = false,
            },
        }
    }
}

/// Sends `action` in `dialect`; when Hyprland refuses that dialect's form
/// ([`refuses_dialect`]), in the other one, which becomes the
/// connection's when it is understood. The second value says what was
/// refused when both were (`understood`).
async fn dispatch_either(
    requests: &Path,
    state: &State,
    action: &WmAction,
    dialect: &mut Dialect,
) -> (Result<(), WmError>, Option<String>) {
    let first = dispatch(requests, state, action, *dialect).await;
    let Err(WmError::Rejected(first_reply)) = &first else {
        return (first, None);
    };
    if !refuses_dialect(first_reply) {
        return (first, None);
    }
    let other = dialect.other();
    let second = dispatch(requests, state, action, other).await;
    match &second {
        // A later action (a fullscreen form) this Hyprland may not have:
        // that action's failure, in the connection's dialect
        // (`understood::tells_syntax`).
        Err(WmError::Rejected(second_reply))
            if refuses_dialect(second_reply) && !understood::tells_syntax(action) =>
        {
            (first, None)
        }
        Err(WmError::Rejected(second_reply)) if refuses_dialect(second_reply) => {
            let form = |d: Dialect| state.dispatch_for(action, d).unwrap_or_default();
            let what = format!(
                "the dispatch syntax of both dialects (`{}` answered `{}`; `{}` answered `{}`)",
                understood::excerpt(&form(*dialect)),
                understood::excerpt(first_reply),
                understood::excerpt(&form(other)),
                understood::excerpt(second_reply),
            );
            (second, Some(what))
        }
        _ => {
            *dialect = other;
            (second, None)
        }
    }
}

/// Sends `action` as a `dispatch` request in `dialect`.
async fn dispatch(
    requests: &Path,
    state: &State,
    action: &WmAction,
    dialect: Dialect,
) -> Result<(), WmError> {
    let req = state.dispatch_for(action, dialect)?;
    match request(requests, &req).await {
        Ok(r) => dispatch_reply(&r),
        Err(e) => Err(WmError::Io(e.to_string())),
    }
}

/// Whether Hyprland's `reply` to a dispatch says it worked: `ok`, in
/// either dialect (a Lua dispatch, `return hl.dispatch(…)`, answers `ok`
/// too: Hyprland 0.56.2 in the CI job `compositors`, run 37653086662).
/// Anything else is the failure and kept: a Lua error (`error: …`), the
/// dispatcher's message, or a value of the chunk (`false`, `nil`, `true`,
/// nothing) no live Hyprland has been seen to answer for a success, so a
/// dispatch that did nothing is not taken for one (decisions.md,
/// wave4-exit-ci). scripts/compositor-matrix.sh prints a live reply.
///
/// A `[[BATCH]]` request is answered with each command's reply, joined by
/// a blank line and a newline (`"\n\n\n"`, `dispatchBatch` in
/// `src/debug/HyprCtl.cpp`): it worked when every one is `ok`.
fn dispatch_reply(reply: &str) -> Result<(), WmError> {
    if reply.split("\n\n\n").all(|r| r.trim() == "ok") {
        Ok(())
    } else {
        Err(WmError::Rejected(reply.trim().to_string()))
    }
}

/// Whether a dispatch was refused because Hyprland evaluates dispatches
/// as Lua (a Lua config): `error: [string "return hl.dispatch(…)"]:1: …`,
/// Lua's own error for the chunk Hyprland made of the request (it could
/// not parse or run it).
fn wants_lua(reply: &str) -> bool {
    reply.starts_with("error") && reply.contains("hl.dispatch(")
}

/// Whether a dispatch was refused because Hyprland reads it as a classic
/// dispatcher and its argument (before 0.55, or a hyprlang config): a Lua
/// form's first word (`hl.dsp.focus({`) names no dispatcher, which
/// `dispatchRequest` (`src/debug/HyprCtl.cpp`, 0.54.3 to 0.56.2) answers
/// `Invalid dispatcher`.
fn wants_classic(reply: &str) -> bool {
    reply.trim() == "Invalid dispatcher"
}

/// Whether `reply` refuses the dialect a dispatch was sent in rather than
/// the action: one of its commands' replies (a batch has one per command)
/// says Hyprland reads requests in the other dialect.
fn refuses_dialect(reply: &str) -> bool {
    reply
        .split("\n\n\n")
        .any(|r| wants_lua(r.trim()) || wants_classic(r))
}

/// The two `dispatch` dialects (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dialect {
    /// A dispatcher object, `hl.dsp.focus({ workspace = "3" })`: a Lua
    /// config (0.55 on; the only kind from 0.57).
    Lua,
    /// A dispatcher and its argument, `workspace 3`: a hyprlang config.
    Classic,
}

impl Dialect {
    fn other(self) -> Self {
        match self {
            Self::Lua => Self::Classic,
            Self::Classic => Self::Lua,
        }
    }
}

/// `s` as a Lua string literal.
fn lua_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> State {
        let mut s = State::default();
        s.replace(
            vec![
                Monitor {
                    id: 0,
                    name: "DP-1".into(),
                    focused: true,
                    active_workspace: WsRef {
                        id: 1,
                        name: "1".into(),
                        ..Default::default()
                    },
                    disabled: false,
                    description: String::new(),
                    x: 0,
                    y: 0,
                },
                Monitor {
                    id: 1,
                    name: "HDMI-A-1".into(),
                    focused: false,
                    active_workspace: WsRef {
                        id: 3,
                        name: "3".into(),
                        ..Default::default()
                    },
                    disabled: false,
                    description: String::new(),
                    x: 2560,
                    y: 0,
                },
            ],
            vec![
                HWorkspace {
                    id: 3,
                    name: "3".into(),
                    monitor: "HDMI-A-1".into(),
                    ..Default::default()
                },
                HWorkspace {
                    id: 1,
                    name: "1".into(),
                    monitor: "DP-1".into(),
                    ..Default::default()
                },
                HWorkspace {
                    id: 2,
                    name: "2".into(),
                    monitor: "DP-1".into(),
                    ..Default::default()
                },
                HWorkspace {
                    id: -98,
                    name: "special:magic".into(),
                    monitor: "DP-1".into(),
                    ..Default::default()
                },
            ],
            vec![Client {
                address: "0xa1".into(),
                mapped: true,
                workspace: WsRef {
                    id: 1,
                    name: "1".into(),
                    ..Default::default()
                },
                class: "kitty".into(),
                title: "~".into(),
                fullscreen: serde_json::json!(0),
                stable_id: "1f".into(),
                at: Some([2570, 52]),
                size: Some([800, 600]),
                monitor: Some(1),
            }],
            None,
        );
        s
    }

    /// (services-round) A window's place is on its monitor; a submap
    /// event sets `wm.mode` (`default` and nothing are none); rule names
    /// name the layouts; moves and layout switches go out in each
    /// dialect.
    #[test]
    fn rects_submaps_layouts_and_the_new_actions() {
        let mut s = state();
        let w = &s.snapshot().state.windows[0];
        assert_eq!(
            w.rect,
            Some(WinRect {
                x: 10,
                y: 52,
                width: 800,
                height: 600
            })
        );
        assert_eq!(s.apply("submap", "resize"), Effect::Changed);
        assert_eq!(s.snapshot().state.mode.as_deref(), Some("resize"));
        assert_eq!(s.apply("submap", "resize"), Effect::None);
        assert_eq!(s.apply("submap", "default"), Effect::Changed);
        assert_eq!(s.snapshot().state.mode, None);
        assert_eq!(s.apply("submap", ""), Effect::None);
        assert_eq!(s.apply("changefloatingmode", "a1,1"), Effect::Requery);

        let names = |layout: &str, variant: &str| XkbNames {
            layout: layout.into(),
            variant: variant.into(),
            ..Default::default()
        };
        assert_eq!(
            names("us,de", "").layout_names(),
            ["English (US)", "German"]
        );
        assert_eq!(
            names("de", "nodeadkeys").layout_names(),
            ["German (no dead keys)"]
        );
        assert!(names("", "").layout_names().is_empty());
        assert!(names("us\0", "").layout_names().is_empty());

        let mv = WmAction::MoveWindow {
            window: "0xa1".into(),
            workspace: 2,
        };
        assert_eq!(
            s.dispatch_for(&mv, Dialect::Classic).unwrap(),
            "dispatch movetoworkspacesilent 2,address:0xa1"
        );
        assert_eq!(
            s.dispatch_for(&mv, Dialect::Lua).unwrap(),
            r#"dispatch hl.dsp.window.move({ workspace = "2", follow = false, window = "address:0xa1" })"#
        );
        let gone = WmAction::MoveWindow {
            window: "0xdead".into(),
            workspace: 2,
        };
        assert_eq!(
            s.dispatch_for(&gone, Dialect::Classic),
            Err(WmError::UnknownWindow("0xdead".into()))
        );
        for d in [Dialect::Classic, Dialect::Lua] {
            assert_eq!(
                s.dispatch_for(&WmAction::SwitchLayout(LayoutSwitch::Next), d)
                    .unwrap(),
                "switchxkblayout all next"
            );
            assert_eq!(
                s.dispatch_for(&WmAction::SwitchLayout(LayoutSwitch::Index(2)), d)
                    .unwrap(),
                "switchxkblayout all 2"
            );
        }
    }

    /// (ws-move) `ws.move_to(screen)` in each dialect; a workspace on
    /// that monitor already is done without a request; a workspace not
    /// made, a special one, and a monitor that is not there fail it.
    #[test]
    fn a_workspace_is_moved_to_a_monitor() {
        let s = state();
        let mv = |workspace: i64, screen: &str| WmAction::MoveWorkspace {
            workspace,
            screen: screen.into(),
        };
        assert_eq!(
            s.dispatch_for(&mv(2, "HDMI-A-1"), Dialect::Classic)
                .unwrap(),
            "dispatch moveworkspacetomonitor 2 HDMI-A-1"
        );
        assert_eq!(
            s.dispatch_for(&mv(2, "HDMI-A-1"), Dialect::Lua).unwrap(),
            r#"dispatch hl.dsp.workspace.move({ workspace = "2", monitor = "HDMI-A-1" })"#
        );
        assert!(!s.in_place(&mv(2, "HDMI-A-1")));
        assert!(s.in_place(&mv(2, "DP-1")), "on DP-1 already");
        assert!(!s.in_place(&WmAction::FocusWorkspace(2)));
        for d in [Dialect::Classic, Dialect::Lua] {
            assert_eq!(
                s.dispatch_for(&mv(7, "HDMI-A-1"), d),
                Err(WmError::UnknownWorkspace(7)),
                "not made yet: the compositor's rules place it"
            );
            assert_eq!(
                s.dispatch_for(&mv(-98, "HDMI-A-1"), d),
                Err(WmError::UnknownWorkspace(-98)),
                "a special workspace"
            );
            assert_eq!(
                s.dispatch_for(&mv(2, "DP-9"), d),
                Err(WmError::UnknownScreen("DP-9".into()))
            );
        }
        assert!(!s.in_place(&mv(2, "DP-9")), "a failure is sent to fail");
        // A named workspace with a space: the classic dispatcher would
        // read `name:my` as the workspace, so it is refused there.
        let mut s = s;
        s.workspaces.push(HWorkspace {
            id: -1337,
            name: "my web".into(),
            monitor: "DP-1".into(),
            ..Default::default()
        });
        assert!(matches!(
            s.dispatch_for(&mv(-1337, "HDMI-A-1"), Dialect::Classic),
            Err(WmError::Unsupported(_))
        ));
        assert_eq!(
            s.dispatch_for(&mv(-1337, "HDMI-A-1"), Dialect::Lua)
                .unwrap(),
            r#"dispatch hl.dsp.workspace.move({ workspace = "name:my web", monitor = "HDMI-A-1" })"#
        );
    }

    #[test]
    fn events_patch_in_place_or_ask_for_a_requery() {
        let mut s = state();
        let snap = s.snapshot().state;
        assert_eq!(
            snap.workspaces.iter().map(|w| w.id).collect::<Vec<_>>(),
            [1, 2, 3],
            "sorted, special left out"
        );
        assert!(snap.workspaces[0].focused && snap.workspaces[2].active);
        assert!(!snap.workspaces[2].focused);

        assert_eq!(s.apply("workspacev2", "2,2"), Effect::Changed);
        let snap = s.snapshot().state;
        assert!(snap.workspace(2).unwrap().focused);
        assert!(!snap.workspace(1).unwrap().active);

        assert_eq!(s.apply("focusedmonv2", "HDMI-A-1,3"), Effect::Changed);
        assert_eq!(
            s.snapshot().state.focused_screen.as_deref(),
            Some("HDMI-A-1")
        );
        assert!(s.snapshot().state.workspace(3).unwrap().focused);

        assert_eq!(s.apply("activewindowv2", "a1"), Effect::Changed);
        assert!(s.snapshot().state.windows[0].focused);
        assert_eq!(s.apply("activewindowv2", ""), Effect::Changed);
        assert!(!s.snapshot().state.windows[0].focused);

        assert_eq!(s.apply("windowtitlev2", "a1,vim a, b"), Effect::Changed);
        assert_eq!(s.snapshot().state.windows[0].title, "vim a, b");
        assert_eq!(s.apply("windowtitlev2", "ff,x"), Effect::Requery);

        // A newline in a title: `j/clients` escapes it, the event has a
        // space instead. Both read the same, so the event changes nothing.
        let mut nl = state();
        let mut clients = nl.clients.clone();
        clients[0].title = "a\nb".into();
        nl.replace(nl.monitors.clone(), nl.workspaces.clone(), clients, None);
        assert_eq!(nl.snapshot().state.windows[0].title, "a b");
        assert_eq!(nl.apply("windowtitlev2", "a1,a b"), Effect::None);

        assert_eq!(s.apply("urgent", "a1"), Effect::Changed);
        assert!(s.snapshot().state.windows[0].urgent);
        assert_eq!(s.apply("activewindowv2", "a1"), Effect::Changed);
        assert!(
            !s.snapshot().state.windows[0].urgent,
            "focus clears urgency"
        );

        assert_eq!(s.apply("minimized", "a1,1"), Effect::Changed);
        assert!(s.snapshot().state.windows[0].minimized);

        assert_eq!(s.apply("openwindow", "b2,2,foot,foot"), Effect::Requery);
        assert_eq!(s.apply("configreloaded", ""), Effect::Reloaded);
        // The keyboard layout: split at the first comma, the last
        // keyboard switched winning.
        assert_eq!(
            s.apply("activelayout", "kb,English (US, intl., with dead keys)"),
            Effect::Changed
        );
        assert_eq!(
            s.snapshot().state.keyboard_layout.as_deref(),
            Some("English (US, intl., with dead keys)")
        );
        assert_eq!(s.apply("activelayout", "other-kb,German"), Effect::Changed);
        assert_eq!(s.apply("activelayout", "kb,German"), Effect::None);
        assert_eq!(s.apply("activelayout", "kb"), Effect::None);
        assert_eq!(
            s.snapshot().state.keyboard_layout.as_deref(),
            Some("German")
        );
        assert_eq!(s.apply("workspacev2", "77,77"), Effect::Requery);
    }

    /// `j/devices` (0.56.2's shape, checked against a live 0.56.2): the
    /// main keyboard's layout, else the first keyboard's; none without a
    /// keyboard (gap 31).
    #[test]
    fn the_layout_is_the_main_keyboards() {
        let text = crate::wm::captured::fixture("hyprland-0.56.2/devices.json");
        let devices: Devices = parse_reply("j/devices", &text).unwrap();
        assert_eq!(devices.keyboards.len(), 3);
        assert_eq!(devices.layout().as_deref(), Some("German"));
        let mut no_main = devices.clone();
        for k in &mut no_main.keyboards {
            k.main = false;
        }
        assert_eq!(no_main.layout().as_deref(), Some("English (US)"));
        assert_eq!(Devices::default().layout(), None);
    }

    #[test]
    fn raw_lines_are_decoded_lossily_and_long_titles_reread() {
        let mut s = state();
        assert_eq!(
            s.apply_line(b"windowtitlev2>>a1,caf\xe9, ok"),
            Effect::Changed
        );
        assert_eq!(s.snapshot().state.windows[0].title, "caf\u{fffd}, ok");
        assert_eq!(s.apply_line(b"urgent>>a1"), Effect::Changed);
        assert_eq!(s.apply_line(b"configreloaded>>"), Effect::Reloaded);
        assert_eq!(s.apply_line(b"nonsense"), Effect::None);

        // Data at Hyprland's 1024-byte cap may be cut (here inside `é`):
        // re-read instead of showing the cut title.
        let mut line = b"windowtitlev2>>a1,".to_vec();
        let mut data = b"a1,".to_vec();
        while data.len() < EVENT_DATA_CAP - 1 {
            data.push(b'x');
        }
        data.push(0xc3);
        line.truncate(b"windowtitlev2>>".len());
        line.extend_from_slice(&data);
        assert_eq!(data.len(), EVENT_DATA_CAP);
        assert_eq!(s.apply_line(&line), Effect::Requery);
        assert_eq!(s.snapshot().state.windows[0].title, "caf\u{fffd}, ok");
        // One byte under the cap is whole.
        line.pop();
        assert_eq!(s.apply_line(&line), Effect::Changed);
    }

    #[test]
    fn windows_carry_their_toplevel_identifier() {
        let ids = state().snapshot().toplevel_ids;
        assert_eq!(ids, [("0xa1".to_string(), "1f".to_string())]);
    }

    #[test]
    fn dispatches_name_the_target() {
        let s = state();
        assert_eq!(
            s.dispatch_for(&WmAction::FocusWorkspace(2), Dialect::Classic)
                .unwrap(),
            "dispatch workspace 2"
        );
        assert_eq!(
            s.dispatch_for(&WmAction::FocusWindow("0xa1".into()), Dialect::Classic)
                .unwrap(),
            "dispatch focuswindow address:0xa1"
        );
        // Gaps 2 (m6-w2-services): a number not made yet is made, as
        // Hyprland makes a workspace it is switched to; a named one's id
        // (negative) exists only once made.
        assert_eq!(
            s.dispatch_for(&WmAction::FocusWorkspace(9), Dialect::Classic)
                .unwrap(),
            "dispatch workspace 9"
        );
        assert_eq!(
            s.dispatch_for(&WmAction::FocusWorkspace(-1340), Dialect::Classic),
            Err(WmError::UnknownWorkspace(-1340))
        );
        assert!(matches!(
            s.dispatch_for(&WmAction::MinimizeWindow("0xa1".into()), Dialect::Classic),
            Err(WmError::Unsupported(_))
        ));
    }

    /// Gaps 2 (m6-w2-services): `workspaces.focus(name)`. An existing
    /// workspace by its id, a number by number (made if need be), any
    /// other name as a new named workspace; never a special one.
    #[test]
    fn named_switches_make_what_hyprland_makes() {
        let mut s = state();
        s.workspaces.push(HWorkspace {
            id: -1337,
            name: "web".into(),
            monitor: "DP-1".into(),
            ..Default::default()
        });
        let named = |s: &State, name: &str, d| {
            s.dispatch_for(&WmAction::FocusWorkspaceNamed(name.into()), d)
        };
        assert_eq!(
            named(&s, "2", Dialect::Classic).unwrap(),
            "dispatch workspace 2"
        );
        assert_eq!(
            named(&s, "7", Dialect::Classic).unwrap(),
            "dispatch workspace 7"
        );
        assert_eq!(
            named(&s, "web", Dialect::Classic).unwrap(),
            "dispatch workspace name:web"
        );
        assert_eq!(
            named(&s, "chat", Dialect::Lua).unwrap(),
            r#"dispatch hl.dsp.focus({ workspace = "name:chat" })"#
        );
        assert_eq!(
            named(&s, "special:magic", Dialect::Classic),
            Err(WmError::UnknownWorkspaceName("special:magic".into()))
        );
        assert_eq!(
            named(&s, " ", Dialect::Classic),
            Err(WmError::UnknownWorkspaceName(String::new()))
        );
    }

    /// Gaps 3 (m6-w2-services): the workspaces Hyprland's rules place on
    /// a monitor that is on, by number, while they do not exist; a rule
    /// by `desc:`, a disabled rule, a selector, a named rule, a monitor
    /// that is off or unplugged, and a workspace that exists make none.
    #[test]
    fn numbered_rules_are_configured_workspaces() {
        let mut s = state();
        s.monitors[1].description = "LG Electronics LG HDR 4K 0x00071F43".into();
        // Rules as `j/workspacerules` (0.56.2) writes them.
        s.rules = serde_json::from_str(
            r#"[
                {"workspaceString": "1", "enabled": true, "monitor": "DP-1", "default": true},
                {"workspaceString": "5", "enabled": true, "monitor": "DP-1"},
                {"workspaceString": "4", "enabled": true, "monitor": "DP-1"},
                {"workspaceString": "6", "enabled": true, "monitor": "desc:LG Electronics LG HDR"},
                {"workspaceString": "7", "enabled": false, "monitor": "DP-1"},
                {"workspaceString": "8", "enabled": true, "monitor": "DP-9"},
                {"workspaceString": "9", "enabled": true},
                {"workspaceString": "name:web", "enabled": true, "monitor": "DP-1"},
                {"workspaceString": "r[1-5]", "enabled": true, "monitor": "DP-1"},
                {"workspaceString": "5", "enabled": true, "monitor": "HDMI-A-1"}
            ]"#,
        )
        .unwrap();
        let snap = s.snapshot().state;
        let slots: Vec<(i64, &str, &str)> = snap
            .configured
            .iter()
            .map(|w| (w.id, w.name.as_str(), w.screen.as_str()))
            .collect();
        assert_eq!(
            slots,
            [(4, "4", "DP-1"), (5, "5", "DP-1"), (6, "6", "HDMI-A-1")]
        );
        assert!(
            snap.configured
                .iter()
                .all(|w| !w.active && !w.focused && !w.occupied)
        );
        // Each is switched to (and made) by its number.
        assert_eq!(
            s.dispatch_for(&WmAction::FocusWorkspace(6), Dialect::Classic)
                .unwrap(),
            "dispatch workspace 6"
        );
        // A monitor turned off takes its slots with it; Hyprland making
        // workspace 4 takes it out of the configured ones.
        s.monitors[1].disabled = true;
        s.workspaces.push(HWorkspace {
            id: 4,
            name: "4".into(),
            monitor: "DP-1".into(),
            ..Default::default()
        });
        let ids: Vec<i64> = s.snapshot().state.configured.iter().map(|w| w.id).collect();
        assert_eq!(ids, [5]);
        // The live reply's shape, from a Hyprland 0.56.2 (the owner's).
        let live: Vec<Rule> = serde_json::from_str(
            r#"[{"workspaceString": "1", "enabled": true, "monitor": "eDP-1", "default": true}]"#,
        )
        .unwrap();
        assert_eq!(live[0].monitor, "eDP-1");
        // An answer that is not rules is none.
        assert!(serde_json::from_str::<Vec<Rule>>("unknown request").is_err());
    }

    /// Hyprland with a Lua config (0.55 on) evaluates a dispatch's
    /// argument as `return hl.dispatch(<argument>)`.
    #[test]
    fn lua_dispatches_are_dispatcher_objects() {
        let s = state();
        assert_eq!(
            s.dispatch_for(&WmAction::FocusWorkspace(2), Dialect::Lua)
                .unwrap(),
            r#"dispatch hl.dsp.focus({ workspace = "2" })"#
        );
        assert_eq!(
            s.dispatch_for(&WmAction::FocusWindow("0xa1".into()), Dialect::Lua)
                .unwrap(),
            r#"dispatch hl.dsp.focus({ window = "address:0xa1" })"#
        );
        assert_eq!(
            s.dispatch_for(&WmAction::CloseWindow("0xa1".into()), Dialect::Lua)
                .unwrap(),
            r#"dispatch hl.dsp.window.close({ window = "address:0xa1" })"#
        );
        assert_eq!(lua_string("a\"b\\c\nd"), r#""a\"b\\c\nd""#);
        // Hyprland 0.56.2's reply to a classic dispatch with a Lua config.
        assert!(wants_lua(
            r#"error: [string "return hl.dispatch(workspace 2)"]:1: ')' expected near '2'"#
        ));
        assert!(!wants_lua("No such window found"));
        assert!(!wants_lua("ok"));
    }

    /// Each dialect's Hyprland refuses the other's form in its own words;
    /// those replies, and only those, send the dispatch again in the other
    /// dialect. An action's own failure does not.
    #[test]
    fn dialect_refusals_are_told_from_failed_actions() {
        // Hyprland 0.54.3 (and 0.55/0.56 with a hyprlang config) to a Lua
        // form: `dispatchRequest` finds no dispatcher `hl.dsp.focus({`.
        assert!(refuses_dialect("Invalid dispatcher"));
        assert!(refuses_dialect("Invalid dispatcher\n"));
        // Hyprland 0.56.2 with a Lua config to a classic form, with the
        // note it appends when the argument has no `(`.
        assert!(refuses_dialect(
            "error: [string \"return hl.dispatch(workspace 3)\"]:1: ')' expected near '3'\n\n \
             → Note: dispatch in lua is a shorthand for hl.dispatch(...), your syntax might \
             need to be updated."
        ));
        // A batch refused command by command, or in its second command
        // only (a classic Hyprland without that dispatcher).
        assert!(refuses_dialect("ok\n\n\nInvalid dispatcher"));
        for failed in [
            "No such window found",
            "ok",
            "",
            "error: no window",
            "false",
        ] {
            assert!(!refuses_dialect(failed), "{failed:?}");
        }
        assert_eq!(Dialect::Lua.other(), Dialect::Classic);
        assert_eq!(Dialect::Classic.other(), Dialect::Lua);
    }

    /// A dispatch succeeds only on `ok`, the one success reply seen from
    /// a live Hyprland in either dialect; every other reply is the failure.
    #[test]
    fn dispatch_replies() {
        for ok in ["ok", "ok\n"] {
            assert!(dispatch_reply(ok).is_ok(), "{ok:?}");
        }
        for failed in [
            "",
            "true",
            "nil",
            "false",
            "error: [string \"return hl.dispatch(x)\"]:1: nope",
            "No such window found",
        ] {
            assert!(
                matches!(dispatch_reply(failed), Err(WmError::Rejected(r)) if r == failed),
                "{failed:?}"
            );
        }
        // A batch: every command's reply, joined by "\n\n\n".
        assert!(dispatch_reply("ok\n\n\nok").is_ok());
        assert!(dispatch_reply("ok\n\n\nNo such window found").is_err());
        assert!(dispatch_reply("ok\n\n\n").is_err(), "a reply missing");
    }

    /// `win.maximize()` and `win.fullscreen()` are Hyprland's own
    /// fullscreen toggles for the window: a dispatcher object naming it in
    /// Lua; a batch that focuses it first in the classic dialect (whose
    /// `fullscreen` acts on the focused window).
    #[test]
    fn maximize_and_fullscreen_are_hyprlands_toggles() {
        let s = state();
        let max = WmAction::MaximizeWindow("0xa1".into());
        let full = WmAction::FullscreenWindow("0xa1".into());
        assert_eq!(
            s.dispatch_for(&max, Dialect::Lua).unwrap(),
            r#"dispatch hl.dsp.window.fullscreen({ mode = "maximized", window = "address:0xa1" })"#
        );
        assert_eq!(
            s.dispatch_for(&full, Dialect::Lua).unwrap(),
            r#"dispatch hl.dsp.window.fullscreen({ mode = "fullscreen", window = "address:0xa1" })"#
        );
        assert_eq!(
            s.dispatch_for(&max, Dialect::Classic).unwrap(),
            "[[BATCH]]dispatch focuswindow address:0xa1;dispatch fullscreen 1"
        );
        assert_eq!(
            s.dispatch_for(&full, Dialect::Classic).unwrap(),
            "[[BATCH]]dispatch focuswindow address:0xa1;dispatch fullscreen 0"
        );
        for dialect in [Dialect::Classic, Dialect::Lua] {
            assert_eq!(
                s.dispatch_for(&WmAction::MaximizeWindow("0xb2".into()), dialect),
                Err(WmError::UnknownWindow("0xb2".into()))
            );
        }
        // Hyprland 0.56.2 refuses a classic batch on a Lua config command
        // by command, the first with the Lua parser's error.
        assert!(wants_lua(
            "error: [string \"return hl.dispatch(focuswindow address:0xa1)\"]:1: ')' expected \
             near 'address:0xa1'\n\n\nerror: [string \"return hl.dispatch(fullscreen 1)\"]:1: \
             ')' expected near '1'"
        ));
    }

    /// A reply of another shape is not understood, naming the request and
    /// what is wrong; a missing field the adapter needs counts, one it
    /// does not need stays optional.
    #[test]
    fn replies_of_another_shape_are_not_understood() {
        let e = parse_reply::<Vec<Client>>(
            "j/clients",
            r#"[{"addr": "0x1", "mapped": true, "workspace": {"id": 1}}]"#,
        )
        .unwrap_err();
        assert!(
            e.starts_with("the reply to j/clients (missing field `address`"),
            "{e}"
        );
        let e = parse_reply::<Vec<Monitor>>("j/monitors", "unknown request").unwrap_err();
        assert!(e.contains("`unknown request`"), "{e}");
        let e = parse_reply::<Vec<HWorkspace>>("j/workspaces", r#"{"workspaces": []}"#);
        assert!(e.is_err());
        let e = parse_reply::<Vec<HWorkspace>>("j/workspaces", r#"[{"id": "1", "name": "1"}]"#);
        assert!(e.is_err(), "an id of another type");
        let c: Vec<Client> = parse_reply(
            "j/clients",
            r#"[{"address": "0x1", "mapped": true, "workspace": {"id": 1}}]"#,
        )
        .unwrap();
        assert_eq!(c[0].title, "", "optional fields default");
        assert_eq!(parse_active("{}"), Ok(None));
        assert!(parse_active("[]").is_err());
        assert!(parse_active(r#"{"title": "x"}"#).is_err());
    }

    /// `j/clients`' `fullscreen` is the internal mode: 0 none, 1 maximized,
    /// 2 fullscreen (3, both bits, from 0.42 to 0.5x, is fullscreen); a
    /// bool before 0.42.
    #[test]
    fn the_fullscreen_mode_is_maximized_or_fullscreen() {
        let mut s = state();
        for (mode, maximized, fullscreen) in [
            (serde_json::json!(0), false, false),
            (serde_json::json!(1), true, false),
            (serde_json::json!(2), false, true),
            (serde_json::json!(3), false, true),
            (serde_json::json!(true), false, true),
            (serde_json::json!(false), false, false),
        ] {
            s.clients[0].fullscreen = mode.clone();
            let w = &s.snapshot().state.windows[0];
            assert_eq!(
                (w.maximized, w.fullscreen),
                (maximized, fullscreen),
                "{mode}"
            );
        }
        assert!(s.snapshot().window_states);
    }

    // ---- traffic captured from a live Hyprland 0.56.2 ----------------------

    const CAPTURED: &str = "hyprland-0.56.2-captured";

    /// The state `query` reads from the four replies captured in `dir`.
    fn from_captured(dir: &str) -> State {
        let read =
            |name: &str| crate::wm::captured::fixture(&format!("{CAPTURED}/{dir}/{name}.json"));
        let mut s = State::default();
        s.replace(
            parse_reply("j/monitors", &read("monitors")).unwrap(),
            parse_reply("j/workspaces", &read("workspaces")).unwrap(),
            parse_reply("j/clients", &read("clients")).unwrap(),
            parse_active(&read("activewindow")).unwrap(),
        );
        s
    }

    fn lines(text: &str) -> impl Iterator<Item = &str> {
        text.lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
    }

    /// Bursts from the live session, on the state read before them: what
    /// patches in place does, what needs a re-read asks for one, and a
    /// new window's urgent hint, which Hyprland sends before the window
    /// takes the focus, does not stay.
    #[test]
    fn captured_bursts_patch_or_ask_for_a_read() {
        use Effect::{Changed, None as Nothing, Requery};
        let mut s = from_captured("before");
        let snap = s.snapshot().state;
        assert_eq!(
            snap.workspaces.iter().map(|w| w.id).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert_eq!(snap.windows.len(), 4);
        // Hyprland's stableIds are 8 hex digits; each window keeps its own
        // as the toplevel identifier it is joined by.
        let ids = s.snapshot().toplevel_ids;
        let pairs: Vec<(&str, &str)> = ids.iter().map(|(a, i)| (a.as_str(), i.as_str())).collect();
        assert_eq!(
            pairs,
            [
                ("0x557a6e2e3d90", "18000004"),
                ("0x557a6e37b040", "18000008"),
                ("0x557a6e3f20d0", "1800000a"),
                ("0x557a6df4c490", "18000003"),
            ],
            "every stableId"
        );
        let text = crate::wm::captured::fixture(&format!("{CAPTURED}/bursts.txt"));
        let bursts = crate::wm::captured::bursts(&text);
        let names: Vec<&str> = bursts.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                "title",
                "switch",
                "switch-back",
                "new-workspace",
                "open",
                "retitle"
            ]
        );
        for (name, lines) in &bursts {
            let effects: Vec<Effect> = lines.iter().map(|l| s.apply_line(l.as_bytes())).collect();
            let snap = s.snapshot().state;
            let focused = snap.workspaces.iter().find(|w| w.focused).map(|w| w.id);
            let window = |a: &str| snap.windows.iter().find(|w| w.id == a).cloned();
            match name.as_str() {
                "title" => {
                    // The restated active window changes nothing.
                    assert_eq!(effects, [Nothing, Changed, Nothing, Nothing]);
                    assert_eq!(window("0x557a6df4c490").unwrap().title, "◑ term one");
                }
                "switch" => {
                    assert_eq!(effects, [Nothing, Changed, Nothing, Changed]);
                    assert_eq!(focused, Some(3));
                    assert!(window("0x557a6e37b040").unwrap().focused);
                }
                "switch-back" => {
                    assert_eq!(effects, [Nothing, Changed, Nothing, Changed]);
                    assert_eq!(focused, Some(1));
                    assert!(window("0x557a6df4c490").unwrap().focused);
                }
                "new-workspace" => {
                    // A workspace the state does not hold: read again.
                    assert_eq!(
                        effects,
                        [Requery, Requery, Nothing, Changed, Nothing, Requery]
                    );
                    assert!(snap.windows.iter().all(|w| !w.focused));
                }
                "open" => {
                    assert_eq!(
                        effects,
                        [Nothing, Requery, Changed, Requery, Nothing, Changed]
                    );
                    // Focused in the same burst: not left urgent.
                    assert_eq!(s.active.as_deref(), Some("0x557a6e504f50"));
                    assert!(s.urgent.is_empty(), "{:?}", s.urgent);
                    // The adapter reads again at the end of the burst:
                    // the replies read after the session hold the window.
                    let (urgent, minimized) = (s.urgent.clone(), s.minimized.clone());
                    s = from_captured("after");
                    s.urgent = urgent;
                    s.minimized = minimized;
                    assert!(
                        s.snapshot()
                            .state
                            .windows
                            .iter()
                            .any(|w| w.id == "0x557a6e504f50")
                    );
                }
                "retitle" => {
                    assert_eq!(effects, [Nothing, Changed, Nothing, Nothing]);
                    let w = window("0x557a6e504f50").unwrap();
                    assert_eq!(w.title, "user@host:~");
                    assert!(w.focused && !w.urgent);
                    assert_eq!(w.workspace, Some(5));
                }
                other => panic!("unknown burst {other}"),
            }
        }
    }

    /// The whole live stream from the state read before it: about 37
    /// minutes of titles, focus and switches patch in place without one
    /// read (and leave every window that then stays untouched with the
    /// title the later replies give); the new workspace and window ask for
    /// a read; after it, the rest patches to exactly what the replies read
    /// after the session say. The replies and the stream are separate
    /// captures with unrecorded gaps between them (SOURCE.txt): the replay
    /// treats the gaps as empty, and the title and final-state checks are
    /// what would catch one that was not.
    #[test]
    fn captured_stream_ends_where_hyprland_does() {
        let text = crate::wm::captured::fixture(&format!("{CAPTURED}/stream.txt"));
        let all: Vec<&str> = lines(&text).collect();
        assert!(all.len() > 3000, "{}", all.len());
        let structural = all
            .iter()
            .position(|l| l.starts_with("createworkspace"))
            .expect("the new workspace");
        let mut s = from_captured("before");
        for (i, line) in all[..structural].iter().enumerate() {
            let e = s.apply_line(line.as_bytes());
            assert!(
                matches!(e, Effect::None | Effect::Changed),
                "line {i} asked for a read: {line} ({e:?})"
            );
        }
        let after = from_captured("after");
        let titled = |s: &State, a: &str| {
            s.clients
                .iter()
                .find(|c| c.address == a)
                .map(|c| c.title.clone())
        };
        for c in &from_captured("before").clients {
            assert_eq!(
                titled(&s, &c.address),
                titled(&after, &c.address),
                "{}",
                c.address
            );
        }
        // The burst with the new workspace and window, up to the focus of
        // the window: then the adapter reads again.
        let open = all[structural..]
            .iter()
            .position(|l| l.starts_with("activewindowv2>>") && l.len() > "activewindowv2>>".len())
            .map(|i| structural + i + 1)
            .expect("the new window's focus");
        let effects: Vec<Effect> = all[structural..open]
            .iter()
            .map(|l| s.apply_line(l.as_bytes()))
            .collect();
        assert!(effects.contains(&Effect::Requery), "{effects:?}");
        let (urgent, minimized) = (s.urgent.clone(), s.minimized.clone());
        let mut s2 = from_captured("after");
        s2.urgent = urgent;
        s2.minimized = minimized;
        for (i, line) in all[open..].iter().enumerate() {
            let e = s2.apply_line(line.as_bytes());
            assert!(
                matches!(e, Effect::None | Effect::Changed),
                "line {} asked for a read: {line} ({e:?})",
                open + i
            );
        }
        assert_eq!(s2.snapshot(), after.snapshot());
    }

    // ---- one capture: three monitors, hotplug, the structural events ------

    /// One `scripts/capture-hyprland.sh` run (2026-10-12, SOURCE.txt): the
    /// replies read at its start and end while the stream was quiet, and
    /// every event between them.
    const SESSION: &str = "hyprland-0.56.2-captured-2";

    fn from_session(dir: &str) -> State {
        let read =
            |name: &str| crate::wm::captured::fixture(&format!("{SESSION}/{dir}/{name}.json"));
        let mut s = State::default();
        s.replace(
            parse_reply("j/monitors", &read("monitors")).unwrap(),
            parse_reply("j/workspaces", &read("workspaces")).unwrap(),
            parse_reply("j/clients", &read("clients")).unwrap(),
            parse_active(&read("activewindow")).unwrap(),
        );
        s
    }

    /// What the adapter reads of the structure, without focus or titles:
    /// the monitors, each workspace with its monitor, each window with its
    /// workspace.
    fn structure(s: &State) -> String {
        let monitors: Vec<&str> = s.monitors.iter().map(|m| m.name.as_str()).collect();
        let workspaces: Vec<(i64, &str, &str)> = s
            .workspaces
            .iter()
            .map(|w| (w.id, w.name.as_str(), w.monitor.as_str()))
            .collect();
        let windows: Vec<(&str, i64)> = s
            .clients
            .iter()
            .map(|c| (c.address.as_str(), c.workspace.id))
            .collect();
        format!("{monitors:?} {workspaces:?} {windows:?}")
    }

    /// The events that always ask for a read: structure changed.
    const STRUCTURAL: &[&str] = &[
        "monitorremoved",
        "monitorremovedv2",
        "monitoradded",
        "monitoraddedv2",
        "createworkspace",
        "createworkspacev2",
        "destroyworkspace",
        "destroyworkspacev2",
        "moveworkspace",
        "moveworkspacev2",
        "openwindow",
        "closewindow",
        "movewindow",
        "movewindowv2",
        "fullscreen",
    ];

    /// Every event kind the session sent is one the adapter handles as it
    /// should: structure (a monitor unplugged and plugged back, workspaces
    /// moved, made and destroyed, windows opened, moved and closed,
    /// fullscreen) asks for a read, `configreloaded` for a read after a
    /// reload, and layers and the special workspace's toggle (whose windows
    /// count as minimised whether it is shown or not) for nothing. A kind
    /// not listed here fails, so a new one is decided, not ignored.
    #[test]
    fn captured_session_events_are_each_handled() {
        const NOTHING: &[&str] = &[
            "workspace",
            "focusedmon",
            "activewindow",
            "windowtitle",
            "openlayer",
            "closelayer",
            "activespecial",
            "activespecialv2",
        ];
        // Patched, or read when the state does not hold what they name.
        const PATCHED: &[&str] = &[
            "workspacev2",
            "focusedmonv2",
            "activewindowv2",
            "windowtitlev2",
            "urgent",
        ];
        let text = crate::wm::captured::fixture(&format!("{SESSION}/events.txt"));
        let all: Vec<&str> = lines(&text).collect();
        assert_eq!(all.len(), 287);
        let mut seen = HashSet::new();
        for (i, line) in all.iter().enumerate() {
            let kind = line.split_once(">>").map_or(*line, |(k, _)| k);
            seen.insert(kind);
            let e = from_session("start").apply_line(line.as_bytes());
            if STRUCTURAL.contains(&kind) {
                assert_eq!(e, Effect::Requery, "line {i}: {line}");
            } else if kind == "configreloaded" {
                assert_eq!(e, Effect::Reloaded, "line {i}: {line}");
            } else if NOTHING.contains(&kind) {
                assert_eq!(e, Effect::None, "line {i}: {line}");
            } else {
                assert!(
                    PATCHED.contains(&kind),
                    "line {i}: an unhandled kind: {line}"
                );
            }
        }
        for kind in [
            "monitorremovedv2",
            "monitoraddedv2",
            "closewindow",
            "movewindowv2",
            "fullscreen",
            "configreloaded",
            "activespecialv2",
        ] {
            assert!(seen.contains(kind), "the session sent no {kind}");
        }
    }

    /// The session on its own replies: what comes before the monitor is
    /// unplugged patches in place, and Hyprland moves the monitor's
    /// workspaces away (which asks for a read) before it says the monitor
    /// is gone; after the last structural event (the special workspace
    /// destroyed) the structure is again what the start's replies hold,
    /// focus included, so the adapter's read there gets those replies, and
    /// the focus and title changes left patch to exactly the end's.
    #[test]
    fn captured_session_ends_where_hyprland_does() {
        let text = crate::wm::captured::fixture(&format!("{SESSION}/events.txt"));
        let all: Vec<&str> = lines(&text).collect();
        let start = from_session("start");
        let end = from_session("end");
        let snap = start.snapshot().state;
        assert_eq!(
            start
                .monitors
                .iter()
                .map(|m| m.name.as_str())
                .collect::<Vec<_>>(),
            ["eDP-1", "DP-6", "DP-2"]
        );
        assert_eq!(
            snap.workspaces
                .iter()
                .map(|w| (w.id, w.screen.as_str()))
                .collect::<Vec<_>>(),
            [(1, "DP-2"), (2, "DP-2"), (6, "DP-6"), (12, "eDP-1")]
        );
        assert_eq!(snap.windows.len(), 3);
        assert_eq!(snap.focused_screen.as_deref(), Some("DP-6"));
        assert_eq!(
            structure(&start),
            structure(&end),
            "the start's structure is the end's"
        );

        // A structural event: read again whatever the state holds.
        let asks = |l: &str| {
            let kind = l.split_once(">>").map_or(l, |(k, _)| k);
            STRUCTURAL.contains(&kind) || kind == "configreloaded"
        };
        let first = all
            .iter()
            .position(|l| asks(l))
            .expect("a structural event");
        let unplug = all
            .iter()
            .position(|l| l.starts_with("monitorremovedv2>>"))
            .expect("the unplug");
        assert!(all[first].starts_with("moveworkspace>>"), "{}", all[first]);
        assert!(first < unplug, "workspaces move before the monitor goes");
        let mut s = from_session("start");
        for (i, line) in all[..first].iter().enumerate() {
            let e = s.apply_line(line.as_bytes());
            assert!(
                matches!(e, Effect::None | Effect::Changed),
                "line {i} asked for a read: {line} ({e:?})"
            );
        }
        assert_eq!(s.snapshot().state.focused_screen.as_deref(), Some("eDP-1"));

        let last = all
            .iter()
            .rposition(|l| asks(l))
            .expect("a structural event");
        assert_eq!(all[last], "destroyworkspacev2>>-98,special:magic");
        let mut s = from_session("start");
        for (i, line) in all[last + 1..].iter().enumerate() {
            let e = s.apply_line(line.as_bytes());
            assert!(
                matches!(e, Effect::None | Effect::Changed),
                "line {} asked for a read: {line} ({e:?})",
                last + 1 + i
            );
        }
        assert_eq!(s.snapshot(), end.snapshot());
    }

    // ---- Hyprland 0.57.0, reconstructed from its source ------------------

    const V057: &str = "hyprland-0.57.0";

    /// The state `query` reads from the four 0.57.0 replies in `dir`
    /// (`""` for the scenario's start).
    fn from_057(s: &mut State, dir: &str) {
        let read = |name: &str| crate::wm::captured::fixture(&format!("{V057}/{dir}{name}.json"));
        s.replace(
            parse_reply("j/monitors", &read("monitors")).unwrap(),
            parse_reply("j/workspaces", &read("workspaces")).unwrap(),
            parse_reply("j/clients", &read("clients")).unwrap(),
            parse_active(&read("activewindow")).unwrap(),
        );
    }

    /// (hypr-057) 0.57 writes `id` only for a numbered workspace and
    /// names the others by address: the named one and the scratchpad are
    /// read (not a reply the adapter cannot understand), the named one
    /// gets an id from -1337 down that it keeps through a re-read and a
    /// rename, windows find their workspace by it, the events' addresses
    /// patch the focus in place or, for a workspace not read yet, ask for
    /// a re-read, and an action names the named workspace by its address.
    #[test]
    fn hyprland_057_names_workspaces_by_address() {
        use Effect::{Changed, Requery};
        let mut s = State::default();
        from_057(&mut s, "");
        let snap = s.snapshot().state;
        let ws: Vec<(i64, &str, &str, bool, bool)> = snap
            .workspaces
            .iter()
            .map(|w| {
                (
                    w.id,
                    w.name.as_str(),
                    w.screen.as_str(),
                    w.focused,
                    w.active,
                )
            })
            .collect();
        assert_eq!(
            ws,
            [
                (1, "1", "DP-1", true, true),
                (2, "2", "DP-1", false, false),
                (-1337, "web", "HDMI-A-1", false, true),
            ]
        );
        let windows: Vec<(&str, Option<i64>, bool)> = snap
            .windows
            .iter()
            .map(|w| (w.app_id.as_str(), w.workspace, w.minimized))
            .collect();
        assert_eq!(
            windows,
            [
                ("kitty", Some(1), false),
                ("firefox", Some(-1337), false),
                // On the scratchpad: no workspace, minimised.
                ("foot", None, true),
            ]
        );
        let text = crate::wm::captured::fixture(&format!("{V057}/events.txt"));
        let bursts = crate::wm::captured::bursts(&text);
        let apply = |s: &mut State, burst: &[String]| -> Vec<Effect> {
            burst.iter().map(|l| s.apply_line(l.as_bytes())).collect()
        };
        let focused = |s: &State| {
            let snap = s.snapshot().state;
            snap.workspaces.iter().find(|w| w.focused).map(|w| w.id)
        };
        assert!(apply(&mut s, &bursts[0].1).contains(&Changed));
        assert_eq!(focused(&s), Some(-1337), "{}", bursts[0].0);
        assert!(apply(&mut s, &bursts[1].1).contains(&Changed));
        assert_eq!(focused(&s), Some(1), "{}", bursts[1].0);
        assert!(
            apply(&mut s, &bursts[2].1).contains(&Requery),
            "{}",
            bursts[2].0
        );
        assert_eq!(apply(&mut s, &bursts[3].1), [Requery], "{}", bursts[3].0);
        // The re-read: `web` is `browser` now under the same address and
        // id, and `chat` gets the next id (the scratchpad took -1338).
        from_057(&mut s, "renamed/");
        let snap = s.snapshot().state;
        let ws: Vec<(i64, &str)> = snap
            .workspaces
            .iter()
            .map(|w| (w.id, w.name.as_str()))
            .collect();
        assert_eq!(
            ws,
            [(1, "1"), (2, "2"), (-1337, "browser"), (-1339, "chat")]
        );
        assert_eq!(
            s.dispatch_for(&WmAction::FocusWorkspace(-1337), Dialect::Lua)
                .unwrap(),
            r#"dispatch hl.dsp.focus({ workspace = "name:web" })"#
        );
        assert_eq!(
            s.dispatch_for(
                &WmAction::FocusWorkspaceNamed("browser".into()),
                Dialect::Lua
            )
            .unwrap(),
            r#"dispatch hl.dsp.focus({ workspace = "name:web" })"#
        );
        // A reply with neither an id nor an address names its workspace
        // by name; a window with no workspace (`""`) is on none.
        let mut n = Numbers::default();
        assert_eq!(n.of(UNNUMBERED, "", "old"), -1337);
        assert_eq!(n.of(UNNUMBERED, "", ""), -1);
        assert_eq!(n.of(4, "4", "4"), 4);
        assert_eq!(n.named("4"), Some(4));
        assert_eq!(n.named("old"), Some(-1337));
        assert_eq!(n.named("nope"), None);
    }

    // ---- traffic captured from a live Hyprland 0.57.0 --------------------

    /// One `scripts/capture-hyprland.sh` run on 0.57.0 (2026-10-28,
    /// SOURCE.txt): numbered workspaces switched, the scratchpad and a
    /// named workspace `test` made and destroyed, windows opened and
    /// closed.
    const LIVE_057: &str = "hyprland-0.57.0-captured";

    fn from_live_057(dir: &str) -> State {
        let read =
            |name: &str| crate::wm::captured::fixture(&format!("{LIVE_057}/{dir}/{name}.json"));
        let mut s = State::default();
        s.replace(
            parse_reply("j/monitors", &read("monitors")).unwrap(),
            parse_reply("j/workspaces", &read("workspaces")).unwrap(),
            parse_reply("j/clients", &read("clients")).unwrap(),
            parse_active(&read("activewindow")).unwrap(),
        );
        s
    }

    /// (hypr-057) A live 0.57.0 agrees with the reconstruction: its
    /// replies are read (a monitor with no special workspace shown names
    /// it by an empty address and no id), the scratchpad and the named
    /// workspace come and go by address in the events, each kind is
    /// handled as 0.56's are, and after the last structural event (a
    /// window closed) the stream patches the end's replies to themselves.
    #[test]
    fn captured_057_session_is_read_by_address() {
        use Effect::{Changed, Requery};
        let text = crate::wm::captured::fixture(&format!("{LIVE_057}/events.txt"));
        let all: Vec<&str> = lines(&text).collect();
        assert_eq!(all.len(), 335);
        let start = from_live_057("start");
        let end = from_live_057("end");
        let ws = |s: &State| -> Vec<(i64, String)> {
            let snap = s.snapshot().state;
            snap.workspaces
                .iter()
                .map(|w| (w.id, w.screen.clone()))
                .collect()
        };
        let on = |n: i64| (n, "eDP-1".to_string());
        assert_eq!(ws(&start), [on(1), on(2), on(3)]);
        assert_eq!(ws(&end), [on(1), on(2), on(3), on(4)]);
        assert_eq!(start.snapshot().state.windows.len(), 3);
        assert_eq!(end.snapshot().state.windows.len(), 4);

        const NOTHING: &[&str] = &[
            "workspace",
            "activewindow",
            "windowtitle",
            "activespecial",
            "activespecialv2",
        ];
        const PATCHED: &[&str] = &["workspacev2", "activewindowv2", "windowtitlev2"];
        let mut seen = HashSet::new();
        for (i, line) in all.iter().enumerate() {
            let kind = line.split_once(">>").map_or(*line, |(k, _)| k);
            seen.insert(kind);
            let e = from_live_057("start").apply_line(line.as_bytes());
            if STRUCTURAL.contains(&kind) {
                assert_eq!(e, Requery, "line {i}: {line}");
            } else if NOTHING.contains(&kind) {
                assert_eq!(e, Effect::None, "line {i}: {line}");
            } else {
                assert!(
                    PATCHED.contains(&kind),
                    "line {i}: an unhandled kind: {line}"
                );
            }
        }
        for line in [
            "createworkspacev2>>special:magic,special:magic",
            "activespecialv2>>special:magic,special:magic,eDP-1",
            "createworkspacev2>>test,test",
            "workspacev2>>test,test",
            "destroyworkspacev2>>test,test",
            "closewindow>>557d709c5730",
        ] {
            assert!(all.contains(&line), "the session sent no {line}");
        }
        // A switch to a numbered workspace patches the focus; to one not
        // read yet (the named one, just made), it asks for a read.
        let mut s = from_live_057("start");
        assert_eq!(s.apply_line(b"workspacev2>>1,1"), Changed);
        assert_eq!(
            s.snapshot()
                .state
                .workspaces
                .iter()
                .find(|w| w.focused)
                .map(|w| w.id),
            Some(1)
        );
        assert_eq!(s.apply_line(b"workspacev2>>test,test"), Requery);

        let asks = |l: &str| {
            let kind = l.split_once(">>").map_or(l, |(k, _)| k);
            STRUCTURAL.contains(&kind) || kind == "configreloaded"
        };
        let last = all
            .iter()
            .rposition(|l| asks(l))
            .expect("a structural event");
        assert_eq!(all[last], "closewindow>>557d70e0c3f0");
        let mut s = from_live_057("end");
        for (i, line) in all[last + 1..].iter().enumerate() {
            let e = s.apply_line(line.as_bytes());
            assert!(
                matches!(e, Effect::None | Changed),
                "line {} asked for a read: {line} ({e:?})",
                last + 1 + i
            );
        }
        assert_eq!(s.snapshot(), end.snapshot());
    }
}
