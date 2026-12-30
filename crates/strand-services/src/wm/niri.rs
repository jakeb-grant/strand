//! niri's IPC, our own implementation (the `niri-ipc` crate is GPL-3.0,
//! and niri adds fields and events in patch versions, so this one parses
//! leniently and sits behind the `niri` feature).
//!
//! JSON lines over `$NIRI_SOCKET`: a request (`"Workspaces"`, `"Windows"`,
//! `"FocusedOutput"`, `{"Action":{…}}`) gets one reply (`{"Ok":…}` or
//! `{"Err":"…"}`); after `"EventStream"` the socket only carries events
//! (`{"WorkspacesChanged":{…}}`, …). Formats are niri 26.04's
//! (`niri-ipc/src/lib.rs`). Unknown events and fields are ignored.
//! A known event whose data has another shape is followed by a re-read;
//! a reply the adapter cannot read (or an `Err` to a query), eight lines
//! in a row that are no JSON, or an action every niri has that it cannot
//! parse (`error parsing request`) degrade the adapter (`understood`),
//! naming niri's version (`"Version"`). niri gives the same answer to an
//! action it does not have (25.08 and `MaximizeWindowToEdges`): such a
//! later action is only rejected (`understood::tells_syntax`).
//!
//! Every request gets a connection of its own: niri before 25.05 reads
//! one request per connection and closes it (`src/ipc/server.rs`,
//! `handle_client`); later versions take more, but requests are rare
//! (boot, reconnects, actions), so one per connection works everywhere.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::OwnedReadHalf;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use super::backoff::Backoff;
use super::lines::next_line;
use super::model::{WinRect, Window, WmState, Workspace};
use super::understood::{self, Degradation, SessionEnd, Strikes};
use super::{AdapterMsg, Cmd, IpcSnapshot, LayoutSwitch, WmAction, WmError};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

// The fields the adapter needs are required (ids, a workspace's index):
// a reply or event without one is not understood, instead of read as
// zero (`understood`). The rest default, and unknown fields are ignored.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(crate) struct NWorkspace {
    pub id: u64,
    pub idx: u64,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub output: Option<String>,
    #[serde(default)]
    pub is_urgent: bool,
    #[serde(default)]
    pub is_active: bool,
    #[serde(default)]
    pub is_focused: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(crate) struct NWindow {
    pub id: u64,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub workspace_id: Option<u64>,
    #[serde(default)]
    pub is_focused: bool,
    #[serde(default)]
    pub is_urgent: bool,
    /// (services-round) Its `layout` (niri 25.05 on), read leniently
    /// ([`rect`]): a shape this adapter does not know is no place.
    #[serde(default)]
    pub layout: Option<Value>,
}

/// (services-round) A window's place from its niri `layout`: the tile's
/// position in its workspace's view plus the window's offset in the
/// tile, and the window's size. niri gives a tile's position for a
/// floating window, and since 26.12 for a tiled one while its workspace's
/// view shows it: one scrolled out of the view has none, nor has any
/// tiled window of an older niri.
pub(crate) fn rect(layout: &Value) -> Option<WinRect> {
    let pair = |key: &str| -> Option<(f64, f64)> {
        let v = layout.get(key)?.as_array()?;
        Some((v.first()?.as_f64()?, v.get(1)?.as_f64()?))
    };
    let (tx, ty) = pair("tile_pos_in_workspace_view")?;
    let (ox, oy) = pair("window_offset_in_tile").unwrap_or((0.0, 0.0));
    let (w, h) = pair("window_size")?;
    Some(WinRect {
        x: (tx + ox).round() as i64,
        y: (ty + oy).round() as i64,
        width: w.round() as i64,
        height: h.round() as i64,
    })
}

/// A tiled window's place in its workspace's scrolling strip: the column,
/// then the tile in it. A floating window has none, nor has one of a niri
/// that does not say.
pub(crate) fn strip(layout: &Value) -> Option<(u32, u32)> {
    let v = layout.get("pos_in_scrolling_layout")?.as_array()?;
    let at = |i: usize| v.get(i)?.as_u64().and_then(|n| u32::try_from(n).ok());
    Some((at(0)?, at(1)?))
}

#[derive(Clone, Debug, Default, Deserialize)]
struct NOutput {
    name: String,
}

/// What one event did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    None,
    Changed,
    /// An event the adapter knows whose data it cannot read (niri changed
    /// its shape): the state must be read again.
    Requery,
    /// `ConfigLoaded { failed }` (not the one every new stream starts with).
    Reloaded(bool),
}

#[derive(Clone, Debug, Default)]
pub(crate) struct State {
    pub workspaces: Vec<NWorkspace>,
    pub windows: Vec<NWindow>,
    pub focused_output: Option<String>,
    /// The stream's first `ConfigLoaded` reports the last load, not a
    /// reload.
    pub seen_config: bool,
    /// The keyboard layouts' names and the active one's index
    /// (`KeyboardLayoutsChanged`, which every stream starts with, then
    /// `KeyboardLayoutSwitched`; gap 31). Only the stream tells them.
    pub layouts: Vec<String>,
    pub layout_idx: usize,
}

fn parse<T: for<'de> Deserialize<'de>>(v: &Value) -> Option<T> {
    T::deserialize(v).ok()
}

/// The value under `name` in a reply's `Ok`, as `T`, or what was not
/// understood.
fn parse_reply<T: for<'de> Deserialize<'de>>(name: &str, v: &Value) -> Result<T, String> {
    T::deserialize(v).map_err(|e| {
        format!(
            "the reply to {name} ({e}: `{}`)",
            understood::excerpt(&v.to_string())
        )
    })
}

impl State {
    /// The state the replies to `"Workspaces"`, `"Windows"` and
    /// `"FocusedOutput"` report (each the value under its name in the
    /// reply's `Ok`; `null` when niri has no focused output), or what in
    /// them was not understood.
    pub(crate) fn from_replies(
        workspaces: &Value,
        windows: &Value,
        focused_output: &Value,
    ) -> Result<Self, String> {
        Ok(Self {
            workspaces: parse_reply("Workspaces", workspaces)?,
            windows: parse_reply("Windows", windows)?,
            focused_output: parse_reply::<Option<NOutput>>("FocusedOutput", focused_output)?
                .map(|o| o.name),
            ..Self::default()
        })
    }

    /// The state read again (`from_replies`), keeping what only the
    /// stream tells.
    fn reread(&mut self, fresh: Self) {
        let seen_config = self.seen_config;
        let layouts = std::mem::take(&mut self.layouts);
        let layout_idx = self.layout_idx;
        *self = fresh;
        self.seen_config = seen_config;
        self.layouts = layouts;
        self.layout_idx = layout_idx;
    }

    /// Applies one event line's JSON (`{"Name": {fields}}`).
    pub(crate) fn apply(&mut self, event: &Value) -> Effect {
        let Some((name, body)) = event.as_object().and_then(|o| o.iter().next()) else {
            return Effect::None;
        };
        match name.as_str() {
            "WorkspacesChanged" => {
                let Some(ws) = body.get("workspaces").and_then(parse::<Vec<NWorkspace>>) else {
                    return Effect::Requery;
                };
                self.workspaces = ws;
                if let Some(f) = self.workspaces.iter().find(|w| w.is_focused) {
                    self.focused_output = f.output.clone();
                }
                Effect::Changed
            }
            "WorkspaceActivated" => {
                let id = body.get("id").and_then(Value::as_u64);
                let focused = body
                    .get("focused")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let Some(id) = id else {
                    return Effect::Requery;
                };
                let Some(output) = self
                    .workspaces
                    .iter()
                    .find(|w| w.id == id)
                    .map(|w| w.output.clone())
                else {
                    return Effect::None;
                };
                for w in &mut self.workspaces {
                    if w.output == output {
                        w.is_active = w.id == id;
                    }
                    if focused {
                        w.is_focused = w.id == id;
                    }
                }
                if focused {
                    self.focused_output = output;
                }
                Effect::Changed
            }
            "WorkspaceUrgencyChanged" => {
                let (Some(id), Some(urgent)) = (
                    body.get("id").and_then(Value::as_u64),
                    body.get("urgent").and_then(Value::as_bool),
                ) else {
                    return Effect::Requery;
                };
                match self.workspaces.iter_mut().find(|w| w.id == id) {
                    Some(w) if w.is_urgent != urgent => {
                        w.is_urgent = urgent;
                        Effect::Changed
                    }
                    _ => Effect::None,
                }
            }
            "WindowsChanged" => {
                let Some(w) = body.get("windows").and_then(parse::<Vec<NWindow>>) else {
                    return Effect::Requery;
                };
                self.windows = w;
                Effect::Changed
            }
            "WindowOpenedOrChanged" => {
                let Some(win) = body.get("window").and_then(parse::<NWindow>) else {
                    return Effect::Requery;
                };
                if win.is_focused {
                    for w in &mut self.windows {
                        w.is_focused = false;
                    }
                }
                match self.windows.iter_mut().find(|w| w.id == win.id) {
                    Some(w) => *w = win,
                    None => self.windows.push(win),
                }
                Effect::Changed
            }
            "WindowClosed" => {
                let Some(id) = body.get("id").and_then(Value::as_u64) else {
                    return Effect::Requery;
                };
                let before = self.windows.len();
                self.windows.retain(|w| w.id != id);
                if self.windows.len() == before {
                    Effect::None
                } else {
                    Effect::Changed
                }
            }
            "WindowFocusChanged" => {
                // `null`: no window has the focus.
                let id = match body.get("id") {
                    Some(Value::Null) => None,
                    Some(v) => match v.as_u64() {
                        Some(n) => Some(n),
                        None => return Effect::Requery,
                    },
                    None => return Effect::Requery,
                };
                for w in &mut self.windows {
                    w.is_focused = Some(w.id) == id;
                }
                Effect::Changed
            }
            "WindowUrgencyChanged" => {
                let (Some(id), Some(urgent)) = (
                    body.get("id").and_then(Value::as_u64),
                    body.get("urgent").and_then(Value::as_bool),
                ) else {
                    return Effect::Requery;
                };
                match self.windows.iter_mut().find(|w| w.id == id) {
                    Some(w) if w.is_urgent != urgent => {
                        w.is_urgent = urgent;
                        Effect::Changed
                    }
                    _ => Effect::None,
                }
            }
            "ConfigLoaded" => {
                let failed = body.get("failed").and_then(Value::as_bool).unwrap_or(false);
                if std::mem::replace(&mut self.seen_config, true) {
                    Effect::Reloaded(failed)
                } else {
                    Effect::None
                }
            }
            "KeyboardLayoutsChanged" => {
                #[derive(Deserialize)]
                struct Layouts {
                    names: Vec<String>,
                    current_idx: usize,
                }
                let Some(l) = body.get("keyboard_layouts").and_then(parse::<Layouts>) else {
                    return Effect::Requery;
                };
                let before = self.keyboard_layout();
                let names_changed = self.layouts != l.names;
                self.layouts = l.names;
                self.layout_idx = l.current_idx;
                if self.keyboard_layout() == before && !names_changed {
                    Effect::None
                } else {
                    Effect::Changed
                }
            }
            // (services-round) `{ changes: [[id, layout], …] }`: a
            // floating window moved, a window resized or a column moved
            // along the strip. Only a change of place counts.
            "WindowLayoutsChanged" => {
                let Some(changes) = body.get("changes").and_then(Value::as_array) else {
                    return Effect::Requery;
                };
                let mut effect = Effect::None;
                for change in changes {
                    let (Some(id), Some(layout)) =
                        (change.get(0).and_then(Value::as_u64), change.get(1))
                    else {
                        return Effect::Requery;
                    };
                    if let Some(w) = self.windows.iter_mut().find(|w| w.id == id) {
                        let place = |l: &Value| (rect(l), strip(l));
                        let before = w.layout.as_ref().map(place).unwrap_or_default();
                        w.layout = Some(layout.clone());
                        if place(layout) != before {
                            effect = Effect::Changed;
                        }
                    }
                }
                effect
            }
            "KeyboardLayoutSwitched" => {
                let Some(idx) = body.get("idx").and_then(Value::as_u64) else {
                    return Effect::Requery;
                };
                let before = self.keyboard_layout();
                self.layout_idx = usize::try_from(idx).unwrap_or(usize::MAX);
                if self.keyboard_layout() == before {
                    Effect::None
                } else {
                    Effect::Changed
                }
            }
            // Window layouts, overview, casts, screenshots and whatever
            // later versions add.
            _ => Effect::None,
        }
    }

    /// The active keyboard layout's name, when niri said.
    pub(crate) fn keyboard_layout(&self) -> Option<String> {
        self.layouts.get(self.layout_idx).cloned()
    }

    pub(crate) fn snapshot(&self) -> IpcSnapshot {
        let mut workspaces: Vec<&NWorkspace> = self.workspaces.iter().collect();
        // Per output, top to bottom, as niri's own bar order.
        workspaces.sort_by(|a, b| (&a.output, a.idx).cmp(&(&b.output, b.idx)));
        let workspaces = workspaces
            .into_iter()
            .map(|w| Workspace {
                id: w.id as i64,
                name: w.name.clone().unwrap_or_else(|| w.idx.to_string()),
                focused: w.is_focused,
                active: w.is_active,
                urgent: w.is_urgent,
                screen: w.output.clone().unwrap_or_default(),
                ..Default::default()
            })
            .collect();
        // By id, which niri hands out in increasing order: the order the
        // windows opened. The "Windows" reply lists them in niri's own
        // map order (captured: 4, 2, 3), the events in arrival order, so
        // without this a fresh read (boot, reconnect) and a running stream
        // disagree, and a reconnect reorders `windows.all`.
        let mut windows: Vec<&NWindow> = self.windows.iter().collect();
        windows.sort_by_key(|w| w.id);
        let windows: Vec<Window> = windows
            .into_iter()
            .map(|w| Window {
                id: w.id.to_string(),
                title: w.title.clone().unwrap_or_default(),
                app_id: w.app_id.clone().unwrap_or_default(),
                workspace: w.workspace_id.map(|i| i as i64),
                focused: w.is_focused,
                urgent: w.is_urgent,
                rect: w.layout.as_ref().and_then(rect),
                strip: w.layout.as_ref().and_then(strip),
                ..Default::default()
            })
            .collect();
        let named = |w: &Window| (w.id.clone(), w.id.clone());
        let toplevel_ids = windows.iter().map(named).collect();
        IpcSnapshot {
            state: WmState {
                name: "niri".into(),
                workspaces,
                windows,
                focused_screen: self.focused_output.clone(),
                // niri's named workspaces (`workspace "web" {
                // open-on-output … }`) always exist: they are in `all`.
                configured: Vec::new(),
                keyboard_layout: self.keyboard_layout(),
                keyboard_layouts: self.layouts.clone(),
                keyboard_rules: None,
                // niri has no binding modes.
                mode: None,
            },
            // (niri-26.12) niri names a window in `ext-foreign-toplevel-list`
            // by its IPC id (`MappedId::to_protocol_identifier`), which is
            // what a capture asks for; niri captures windows since 26.12.
            toplevel_ids,
            // niri's `Window` says neither maximized nor fullscreen: they
            // come from the wlr protocol (`wm::wlr_window_states`).
            window_states: false,
        }
    }

    /// (ws-move) Whether workspace `id` is on output `screen` already;
    /// an output is on while niri puts workspaces on it.
    fn move_target(&self, id: i64, screen: &str) -> Result<bool, WmError> {
        let ws = self
            .workspaces
            .iter()
            .find(|w| w.id as i64 == id)
            .ok_or(WmError::UnknownWorkspace(id))?;
        if !self
            .workspaces
            .iter()
            .any(|w| w.output.as_deref() == Some(screen))
        {
            return Err(WmError::UnknownScreen(screen.to_string()));
        }
        Ok(ws.output.as_deref() == Some(screen))
    }

    /// (ws-move) An action already done: a workspace moved to the output
    /// it is on, answered `Ok` without a request.
    pub(crate) fn in_place(&self, action: &WmAction) -> bool {
        match action {
            WmAction::MoveWorkspace { workspace, screen } => {
                self.move_target(*workspace, screen) == Ok(true)
            }
            _ => false,
        }
    }

    /// The `Action` request for an action.
    pub(crate) fn action_for(&self, action: &WmAction) -> Result<Value, WmError> {
        let window = |id: &str| -> Result<u64, WmError> {
            id.parse::<u64>()
                .ok()
                .filter(|n| self.windows.iter().any(|w| w.id == *n))
                .ok_or_else(|| WmError::UnknownWindow(id.to_string()))
        };
        Ok(match action {
            WmAction::FocusWorkspace(id) => {
                if !self.workspaces.iter().any(|w| w.id as i64 == *id) {
                    return Err(WmError::UnknownWorkspace(*id));
                }
                json!({"Action": {"FocusWorkspace": {"reference": {"Id": id}}}})
            }
            // The n-th workspace of the focused output, as `niri msg
            // action focus-workspace 3` (past the last, niri's empty one).
            WmAction::FocusWorkspaceNumber(n) => match u8::try_from(*n) {
                Ok(n) if n > 0 => {
                    json!({"Action": {"FocusWorkspace": {"reference": {"Index": n}}}})
                }
                _ => return Err(WmError::UnknownWorkspace(*n)),
            },
            // A named workspace (niri's always exist), else a number: the
            // n-th workspace of the focused output, as `niri msg action
            // focus-workspace 3` (past the last, niri's empty one).
            WmAction::FocusWorkspaceNamed(name) => {
                if self
                    .workspaces
                    .iter()
                    .any(|w| w.name.as_deref() == Some(name.as_str()))
                {
                    json!({"Action": {"FocusWorkspace": {"reference": {"Name": name}}}})
                } else if let Ok(n) = name.trim().parse::<u8>()
                    && n > 0
                {
                    json!({"Action": {"FocusWorkspace": {"reference": {"Index": n}}}})
                } else {
                    return Err(WmError::UnknownWorkspaceName(name.clone()));
                }
            }
            WmAction::FocusWindow(id) => {
                json!({"Action": {"FocusWindow": {"id": window(id)?}}})
            }
            WmAction::CloseWindow(id) => {
                json!({"Action": {"CloseWindow": {"id": window(id)?}}})
            }
            WmAction::MinimizeWindow(_) => {
                return Err(WmError::Unsupported("niri has no minimise"));
            }
            // niri's own toggles, by window id. `MaximizeWindowToEdges` is
            // the window's true maximize (the xdg `maximized` state);
            // `MaximizeColumn` acts on the focused column, not a window.
            WmAction::MaximizeWindow(id) => {
                json!({"Action": {"MaximizeWindowToEdges": {"id": window(id)?}}})
            }
            WmAction::FullscreenWindow(id) => {
                json!({"Action": {"FullscreenWindow": {"id": window(id)?}}})
            }
            // (services-round) Moved, the focus staying where it is.
            WmAction::MoveWindow {
                window: id,
                workspace,
            } => {
                if !self.workspaces.iter().any(|w| w.id as i64 == *workspace) {
                    return Err(WmError::UnknownWorkspace(*workspace));
                }
                json!({"Action": {"MoveWindowToWorkspace": {
                    "window_id": window(id)?,
                    "reference": {"Id": workspace},
                    "focus": false,
                }}})
            }
            // (ws-move) By id, to an output that has workspaces (every
            // output niri uses keeps one, an empty one at least).
            WmAction::MoveWorkspace { workspace, screen } => {
                self.move_target(*workspace, screen)?;
                json!({"Action": {"MoveWorkspaceToMonitor": {
                    "output": screen,
                    "reference": {"Id": workspace},
                }}})
            }
            WmAction::SwitchLayout(LayoutSwitch::Next) => {
                json!({"Action": {"SwitchLayout": {"layout": "Next"}}})
            }
            WmAction::SwitchLayout(LayoutSwitch::Index(i)) => match u8::try_from(*i) {
                Ok(i) => json!({"Action": {"SwitchLayout": {"layout": {"Index": i}}}}),
                Err(_) => return Err(WmError::Rejected(format!("no layout {i}"))),
            },
        })
    }
}

/// A connection: one request, then its reply (or, after `EventStream`,
/// the events).
struct Conn {
    reader: BufReader<OwnedReadHalf>,
    buf: Vec<u8>,
    write: tokio::net::unix::OwnedWriteHalf,
}

impl Conn {
    async fn connect(path: &Path) -> io::Result<Self> {
        let (r, w) = UnixStream::connect(path).await?.into_split();
        Ok(Self {
            reader: BufReader::new(r),
            buf: Vec::new(),
            write: w,
        })
    }

    /// The next line (bounded, decoded lossily); cancel safe.
    async fn next_line(&mut self) -> io::Result<Option<String>> {
        Ok(next_line(&mut self.reader, &mut self.buf)
            .await?
            .map(|l| String::from_utf8_lossy(&l).into_owned()))
    }

    /// Sends one request; the reply's `Ok` value, or its `Err` text. A
    /// reply that is neither is not understood.
    async fn send(&mut self, request: &Value) -> Result<Result<Value, String>, SessionEnd> {
        let run = async {
            let mut line = request.to_string();
            line.push('\n');
            self.write.write_all(line.as_bytes()).await?;
            let reply = self
                .next_line()
                .await?
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "niri closed"))?;
            decode_reply(&reply)
                .map_err(|e| SessionEnd::reply(format!("the reply to {} ({e})", short(request))))
        };
        tokio::time::timeout(REQUEST_TIMEOUT, run)
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "niri did not answer"))?
    }
}

/// A request's name for a diagnostic: `"Windows"` is `Windows`, an action
/// `{"Action":{"FocusWindow":…}}` is `Action FocusWindow`.
fn short(request: &Value) -> String {
    match request {
        Value::String(s) => s.clone(),
        Value::Object(o) => o
            .iter()
            .next()
            .map(|(k, v)| match v.as_object().and_then(|i| i.keys().next()) {
                Some(inner) => format!("{k} {inner}"),
                None => k.clone(),
            })
            .unwrap_or_default(),
        other => other.to_string(),
    }
}

/// One reply line: its `Ok` value, or its `Err` text (niri 26.04 answers
/// a request it cannot parse `{"Err":"error parsing request"}`); `Err`
/// says why a line is neither.
fn decode_reply(line: &str) -> Result<Result<Value, String>, String> {
    let reply: Value =
        serde_json::from_str(line).map_err(|e| format!("{e}: `{}`", understood::excerpt(line)))?;
    if let Some(ok) = reply.get("Ok") {
        Ok(Ok(ok.clone()))
    } else if let Some(err) = reply.get("Err") {
        Ok(Err(err.as_str().unwrap_or("error").to_string()))
    } else {
        Err(format!(
            "neither Ok nor Err: `{}`",
            understood::excerpt(line)
        ))
    }
}

/// Whether niri's `Err` says it could not parse the request: the syntax
/// the adapter writes is not niri's (any more).
fn refuses_syntax(err: &str) -> bool {
    err.starts_with("error parsing request")
}

/// One request on a connection of its own; the reply's `Ok` value or its
/// `Err` text.
async fn request(socket: &Path, request: &Value) -> Result<Result<Value, String>, SessionEnd> {
    let connect = tokio::time::timeout(REQUEST_TIMEOUT, Conn::connect(socket));
    let mut conn = connect
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "niri did not accept"))??;
    conn.send(request).await
}

/// A query (`"Workspaces"`, …): the value under its name in the reply. An
/// `Err` is not understood: niri cannot parse a request it has always
/// answered.
async fn get(socket: &Path, name: &str) -> Result<Value, SessionEnd> {
    match request(socket, &json!(name)).await? {
        Ok(v) => Ok(v.get(name).cloned().unwrap_or(Value::Null)),
        Err(e) => Err(SessionEnd::reply(format!(
            "the request {name} (niri answered `{}`)",
            understood::excerpt(&e)
        ))),
    }
}

/// Reads the whole state.
async fn query(socket: &Path) -> Result<State, SessionEnd> {
    let workspaces = get(socket, "Workspaces").await?;
    let windows = get(socket, "Windows").await?;
    let focused_output = get(socket, "FocusedOutput").await?;
    State::from_replies(&workspaces, &windows, &focused_output).map_err(SessionEnd::reply)
}

/// The version niri reports (`"Version"`), for a diagnostic.
async fn version(socket: &Path) -> Option<String> {
    match request(socket, &json!("Version")).await {
        Ok(Ok(v)) => v.get("Version")?.as_str().map(str::to_string),
        _ => None,
    }
}

/// The adapter: connects, reads, follows events; reconnects with backoff,
/// and degrades (`understood`) while niri is not understood.
pub(crate) async fn run(
    socket: PathBuf,
    tx: UnboundedSender<AdapterMsg>,
    mut cmds: UnboundedReceiver<Cmd>,
) {
    let mut backoff = Backoff::new();
    let mut degradation = Degradation::default();
    loop {
        let msg = match session(&socket, &tx, &mut cmds, &mut backoff, &mut degradation).await {
            Ok(()) => return,
            Err(SessionEnd::Io(e)) => {
                log::warn!("niri IPC: {e}; reconnecting");
                Some(AdapterMsg::Connected(false))
            }
            Err(SessionEnd::NotUnderstood(n)) => {
                let v = version(&socket).await;
                degradation.ended("niri", n, v)
            }
        };
        if msg.is_some_and(|m| tx.send(m).is_err()) {
            return;
        }
        backoff.wait(&mut cmds).await;
    }
}

async fn session(
    socket: &Path,
    tx: &UnboundedSender<AdapterMsg>,
    cmds: &mut UnboundedReceiver<Cmd>,
    backoff: &mut Backoff,
    degradation: &mut Degradation,
) -> Result<(), SessionEnd> {
    // The event stream first, so nothing between the reads and it is lost;
    // its first events restate everything anyway.
    let mut events = Conn::connect(socket).await?;
    if let Err(e) = events.send(&json!("EventStream")).await? {
        return Err(SessionEnd::reply(format!(
            "the request EventStream (niri answered `{}`)",
            understood::excerpt(&e)
        )));
    }
    let mut state = query(socket).await?;
    // Actions this niri refused stay refused until it reports another
    // version.
    degradation.check_refusal(version(socket)).await?;
    // After a stream that was not understood, up only once this one
    // carried an event (`understood::Degradation`).
    let mut up = !degradation.on_probation();
    if up && !degradation.come_up(tx, backoff, state.snapshot()) {
        return Ok(());
    }
    let mut cmds_open = true;
    let mut strikes = Strikes::default();
    loop {
        tokio::select! {
            line = events.next_line() => {
                let Some(line) = line? else {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "event stream closed").into());
                };
                let mut changed = false;
                let mut requery = false;
                let mut reloads = Vec::new();
                let mut handle = |line: &str| -> Result<(), SessionEnd> {
                    match serde_json::from_str::<Value>(line) {
                        Ok(v) => {
                            strikes.event();
                            match state.apply(&v) {
                                Effect::None => {}
                                Effect::Changed => changed = true,
                                Effect::Requery => requery = true,
                                Effect::Reloaded(f) => reloads.push(f),
                            }
                        }
                        // Not JSON: no event at all (`understood`). Read
                        // again, and count it.
                        Err(e) => {
                            log::warn!("niri IPC: bad event: {e}");
                            strikes.garbage("niri", line.as_bytes())?;
                            requery = true;
                        }
                    }
                    Ok(())
                };
                handle(&line)?;
                while let Some(next) = futures_lite::future::poll_once(events.next_line()).await {
                    match next? {
                        Some(l) => handle(&l)?,
                        None => break,
                    }
                }
                if requery {
                    state.reread(query(socket).await?);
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
                for failed in reloads {
                    if tx.send(AdapterMsg::Reloaded { failed: Some(failed) }).is_err() {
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
                    let mut refused_syntax = None;
                    let result = match state.action_for(&action) {
                        Ok(req) => match request(socket, &req).await {
                            Ok(Ok(_)) => Ok(()),
                            // niri cannot parse the request. For an action
                            // every niri has, its syntax is not niri's (any
                            // more); a later one this niri may not have
                            // (25.08 has no `MaximizeWindowToEdges`) is
                            // only rejected (`understood::tells_syntax`).
                            Ok(Err(e)) if refuses_syntax(&e) && !understood::tells_syntax(&action) => {
                                Err(WmError::Rejected(format!(
                                    "{e} (this niri does not know `{}`)",
                                    short(&req)
                                )))
                            }
                            Ok(Err(e)) => {
                                if refuses_syntax(&e) {
                                    refused_syntax = Some(format!(
                                        "the action syntax (`{}` answered `{}`)",
                                        understood::excerpt(&req.to_string()),
                                        understood::excerpt(&e)
                                    ));
                                }
                                Err(WmError::Rejected(e))
                            }
                            Err(SessionEnd::Io(e)) => Err(WmError::Io(e.to_string())),
                            Err(end @ SessionEnd::NotUnderstood(_)) => {
                                if let Some(r) = reply {
                                    let _ = r.send(Err(WmError::Io(end.to_string())));
                                }
                                return Err(end);
                            }
                        },
                        Err(e) => Err(e),
                    };
                    if let Some(r) = reply {
                        let _ = r.send(result);
                    }
                    if let Some(what) = refused_syntax {
                        return Err(SessionEnd::actions(what));
                    }
                }
                None => cmds_open = false,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_update_the_state() {
        let mut s = State::default();
        let ev = |s: &mut State, j: &str| s.apply(&serde_json::from_str(j).unwrap());
        assert_eq!(
            ev(
                &mut s,
                r#"{"WorkspacesChanged":{"workspaces":[
                {"id":1,"idx":1,"name":null,"output":"DP-1","is_urgent":false,"is_active":true,"is_focused":true,"active_window_id":null},
                {"id":2,"idx":2,"name":"web","output":"DP-1","is_urgent":false,"is_active":false,"is_focused":false,"active_window_id":null}]}}"#
            ),
            Effect::Changed
        );
        assert_eq!(
            ev(&mut s, r#"{"ConfigLoaded":{"failed":false}}"#),
            Effect::None
        );
        assert_eq!(
            ev(&mut s, r#"{"ConfigLoaded":{"failed":true}}"#),
            Effect::Reloaded(true)
        );
        assert_eq!(
            ev(&mut s, r#"{"WorkspaceActivated":{"id":2,"focused":true}}"#),
            Effect::Changed
        );
        let snap = s.snapshot().state;
        assert_eq!(snap.workspaces[0].name, "1");
        assert_eq!(snap.workspaces[1].name, "web");
        assert!(snap.workspaces[1].focused && snap.workspaces[1].active);
        assert!(!snap.workspaces[0].active);
        assert_eq!(ev(&mut s, r#"{"SomethingNew":{"x":1}}"#), Effect::None);
        assert_eq!(
            ev(
                &mut s,
                r#"{"WindowOpenedOrChanged":{"window":{"id":7,"title":"t","app_id":"foot","pid":1,"workspace_id":2,"is_focused":true,"is_floating":false,"is_urgent":false,"layout":{},"brand_new_field":3}}}"#
            ),
            Effect::Changed
        );
        assert!(s.snapshot().state.windows[0].focused);
        assert_eq!(
            ev(&mut s, r#"{"WindowFocusChanged":{"id":null}}"#),
            Effect::Changed
        );
        assert!(!s.snapshot().state.windows[0].focused);
        assert_eq!(ev(&mut s, r#"{"WindowClosed":{"id":7}}"#), Effect::Changed);
        assert!(s.snapshot().state.windows.is_empty());

        // The keyboard layouts (gap 31): the names and the active one,
        // then each switch; a re-read keeps them.
        assert_eq!(s.snapshot().state.keyboard_layout, None);
        assert_eq!(
            ev(
                &mut s,
                r#"{"KeyboardLayoutsChanged":{"keyboard_layouts":{"names":["English (US)","German"],"current_idx":0}}}"#
            ),
            Effect::Changed
        );
        assert_eq!(
            s.snapshot().state.keyboard_layout.as_deref(),
            Some("English (US)")
        );
        assert_eq!(
            ev(&mut s, r#"{"KeyboardLayoutSwitched":{"idx":1}}"#),
            Effect::Changed
        );
        assert_eq!(
            ev(&mut s, r#"{"KeyboardLayoutSwitched":{"idx":1}}"#),
            Effect::None
        );
        assert_eq!(
            ev(&mut s, r#"{"KeyboardLayoutSwitched":{"index":1}}"#),
            Effect::Requery
        );
        s.reread(State::default());
        assert_eq!(
            s.snapshot().state.keyboard_layout.as_deref(),
            Some("German")
        );
        assert_eq!(
            ev(&mut s, r#"{"KeyboardLayoutSwitched":{"idx":7}}"#),
            Effect::Changed
        );
        assert_eq!(s.snapshot().state.keyboard_layout, None);
    }

    /// An event the adapter knows whose data has another shape asks for a
    /// re-read; one it does not know changes nothing; a reply of another
    /// shape is not understood.
    #[test]
    fn shapes_niri_changed_are_reread_or_not_understood() {
        let mut s = State::default();
        let ev = |s: &mut State, j: &str| s.apply(&serde_json::from_str(j).unwrap());
        for changed in [
            r#"{"WorkspacesChanged":{"spaces":[]}}"#,
            r#"{"WorkspacesChanged":{"workspaces":[{"idx":1}]}}"#,
            r#"{"WindowsChanged":{"windows":[{"id":"7"}]}}"#,
            r#"{"WindowOpenedOrChanged":{"win":{}}}"#,
            r#"{"WindowClosed":{"window_id":7}}"#,
            r#"{"WindowFocusChanged":{}}"#,
            r#"{"WindowFocusChanged":{"id":"7"}}"#,
            r#"{"WorkspaceActivated":{"focused":true}}"#,
            r#"{"WindowUrgencyChanged":{"id":7}}"#,
        ] {
            assert_eq!(ev(&mut s, changed), Effect::Requery, "{changed}");
        }
        assert_eq!(
            ev(&mut s, r#"{"WindowFocusChanged":{"id":null}}"#),
            Effect::Changed,
            "null is no focus"
        );
        assert_eq!(ev(&mut s, r#"{"BrandNewEvent":{"id":1}}"#), Effect::None);
        let e = State::from_replies(&json!([{"idx": 1}]), &json!([]), &Value::Null).unwrap_err();
        assert!(
            e.starts_with("the reply to Workspaces (missing field `id`"),
            "{e}"
        );
        assert!(State::from_replies(&json!([]), &json!({"windows": []}), &Value::Null).is_err());
        assert!(State::from_replies(&json!([]), &json!([]), &Value::Null).is_ok());
        assert!(
            decode_reply("not json")
                .unwrap_err()
                .ends_with(": `not json`")
        );
        assert!(decode_reply(r#"{"Okay":1}"#).is_err());
        assert!(refuses_syntax("error parsing request"));
        assert!(!refuses_syntax("no such window"));
        assert_eq!(short(&json!("Windows")), "Windows");
        assert_eq!(
            short(&json!({"Action": {"FocusWindow": {"id": 1}}})),
            "Action FocusWindow"
        );
    }

    #[test]
    fn actions_are_niri_requests() {
        let mut s = State::default();
        s.workspaces.push(NWorkspace {
            id: 4,
            ..Default::default()
        });
        assert_eq!(
            s.action_for(&WmAction::FocusWorkspace(4))
                .unwrap()
                .to_string(),
            r#"{"Action":{"FocusWorkspace":{"reference":{"Id":4}}}}"#
        );
        // Review M1: `workspaces.focus(n)` is the n-th of the focused
        // output, not niri's id n.
        assert_eq!(
            s.action_for(&WmAction::FocusWorkspaceNumber(4))
                .unwrap()
                .to_string(),
            r#"{"Action":{"FocusWorkspace":{"reference":{"Index":4}}}}"#
        );
        for n in [0, -2, 256] {
            assert_eq!(
                s.action_for(&WmAction::FocusWorkspaceNumber(n)),
                Err(WmError::UnknownWorkspace(n))
            );
        }
        // Gaps 2 (m6-w2-services): by name, a named workspace; a number,
        // the n-th of the focused output (niri's own empty one past the
        // last); anything else is no workspace niri can switch to.
        s.workspaces.push(NWorkspace {
            id: 5,
            idx: 2,
            name: Some("web".into()),
            ..Default::default()
        });
        assert_eq!(
            s.action_for(&WmAction::FocusWorkspaceNamed("web".into()))
                .unwrap()
                .to_string(),
            r#"{"Action":{"FocusWorkspace":{"reference":{"Name":"web"}}}}"#
        );
        assert_eq!(
            s.action_for(&WmAction::FocusWorkspaceNamed("3".into()))
                .unwrap()
                .to_string(),
            r#"{"Action":{"FocusWorkspace":{"reference":{"Index":3}}}}"#
        );
        assert_eq!(
            s.action_for(&WmAction::FocusWorkspaceNamed("chat".into())),
            Err(WmError::UnknownWorkspaceName("chat".into()))
        );
        assert_eq!(
            s.action_for(&WmAction::FocusWindow("3".into())),
            Err(WmError::UnknownWindow("3".into()))
        );
        // `win.maximize()` is the window's own maximize (to the edges),
        // not `MaximizeColumn` (the focused column); both are niri's
        // toggles, by window id.
        s.windows.push(NWindow {
            id: 3,
            ..Default::default()
        });
        assert_eq!(
            s.action_for(&WmAction::MaximizeWindow("3".into()))
                .unwrap()
                .to_string(),
            r#"{"Action":{"MaximizeWindowToEdges":{"id":3}}}"#
        );
        assert_eq!(
            s.action_for(&WmAction::FullscreenWindow("3".into()))
                .unwrap()
                .to_string(),
            r#"{"Action":{"FullscreenWindow":{"id":3}}}"#
        );
        assert_eq!(
            s.action_for(&WmAction::FullscreenWindow("4".into())),
            Err(WmError::UnknownWindow("4".into()))
        );
        assert!(!s.snapshot().window_states, "niri's IPC has neither state");
    }

    /// (release-0.2) A workspace's windows are in the order of its strip,
    /// by column and then by tile, a floating one last; `windows.all`
    /// stays in the order they opened. A column moved along the strip is
    /// a change.
    #[test]
    fn a_workspaces_windows_are_in_the_order_of_its_strip() {
        let mut s = State::default();
        let ev = |s: &mut State, j: &str| s.apply(&serde_json::from_str(j).unwrap());
        ev(
            &mut s,
            r#"{"WorkspacesChanged":{"workspaces":[{"id":1,"idx":1,"name":null,"output":"DP-1","is_urgent":false,"is_active":true,"is_focused":true,"active_window_id":5}]}}"#,
        );
        ev(
            &mut s,
            r#"{"WindowsChanged":{"windows":[
            {"id":2,"workspace_id":1,"layout":{"pos_in_scrolling_layout":null}},
            {"id":3,"workspace_id":1,"layout":{"pos_in_scrolling_layout":[1,1]}},
            {"id":4,"workspace_id":1,"layout":{"pos_in_scrolling_layout":[3,1]}},
            {"id":5,"workspace_id":1,"layout":{"pos_in_scrolling_layout":[2,2]}},
            {"id":6,"workspace_id":1,"layout":{"pos_in_scrolling_layout":[2,1]}}]}}"#,
        );
        let ids = |s: &State| {
            let mut state = s.snapshot().state;
            state.derive();
            let ids = |w: &[Window]| w.iter().map(|w| w.id.clone()).collect::<Vec<_>>();
            (ids(&state.workspaces[0].windows), ids(&state.windows))
        };
        let opened = ["2", "3", "4", "5", "6"].map(String::from).to_vec();
        assert_eq!(
            ids(&s),
            (
                ["3", "6", "5", "4", "2"].map(String::from).to_vec(),
                opened.clone()
            )
        );
        // The last column moved to the front.
        assert_eq!(
            ev(
                &mut s,
                r#"{"WindowLayoutsChanged":{"changes":[[4,{"pos_in_scrolling_layout":[1,1]}],[3,{"pos_in_scrolling_layout":[2,1]}],[6,{"pos_in_scrolling_layout":[3,1]}],[5,{"pos_in_scrolling_layout":[3,2]}]]}}"#
            ),
            Effect::Changed
        );
        assert_eq!(
            ids(&s),
            (["4", "3", "6", "5", "2"].map(String::from).to_vec(), opened)
        );
    }

    /// (services-round) A floating window's place from its `layout`
    /// (the tile in the workspace's view plus the window in the tile); a
    /// tiled one has none; `WindowLayoutsChanged` counts only a change of
    /// place. Moves and layout switches are niri actions; the layouts
    /// are the stream's; niri has no modes.
    #[test]
    fn rects_moves_and_layouts() {
        let mut s = State::default();
        let ev = |s: &mut State, j: &str| s.apply(&serde_json::from_str(j).unwrap());
        assert_eq!(
            ev(
                &mut s,
                r#"{"WindowsChanged":{"windows":[
                {"id":3,"workspace_id":1,"layout":{"pos_in_scrolling_layout":[1,1],"tile_size":[628.0,704.0],"window_size":[628,704],"tile_pos_in_workspace_view":null,"window_offset_in_tile":[0.0,0.0]}},
                {"id":4,"workspace_id":1,"layout":{"pos_in_scrolling_layout":null,"tile_size":[404.0,304.0],"window_size":[400,300],"tile_pos_in_workspace_view":[100.4,50.0],"window_offset_in_tile":[2.0,2.0]}}]}}"#
            ),
            Effect::Changed
        );
        let rects = |s: &State| -> Vec<Option<WinRect>> {
            s.snapshot().state.windows.iter().map(|w| w.rect).collect()
        };
        assert_eq!(
            rects(&s),
            [
                None,
                Some(WinRect {
                    x: 102,
                    y: 52,
                    width: 400,
                    height: 300
                })
            ]
        );
        // A tiled window resized: no place, nothing changed.
        assert_eq!(
            ev(
                &mut s,
                r#"{"WindowLayoutsChanged":{"changes":[[3,{"pos_in_scrolling_layout":[1,1],"tile_size":[800.0,704.0],"window_size":[800,704],"tile_pos_in_workspace_view":null,"window_offset_in_tile":[0.0,0.0]}]]}}"#
            ),
            Effect::None
        );
        // The floating one dragged.
        assert_eq!(
            ev(
                &mut s,
                r#"{"WindowLayoutsChanged":{"changes":[[4,{"pos_in_scrolling_layout":null,"tile_size":[404.0,304.0],"window_size":[400,300],"tile_pos_in_workspace_view":[300.0,80.0],"window_offset_in_tile":[2.0,2.0]}],[99,{}]]}}"#
            ),
            Effect::Changed
        );
        assert_eq!(rects(&s)[1].map(|r| (r.x, r.y)), Some((302, 82)));
        assert_eq!(
            ev(&mut s, r#"{"WindowLayoutsChanged":{"changes":[["x"]]}}"#),
            Effect::Requery
        );
        // A layout of a shape this adapter does not know is no place.
        assert_eq!(rect(&json!({"tile_pos_in_workspace_view": "here"})), None);
        for odd in [json!({}), json!([1]), json!([-1, 1]), json!(["a", "b"])] {
            assert_eq!(strip(&json!({"pos_in_scrolling_layout": odd})), None);
        }

        assert_eq!(
            ev(
                &mut s,
                r#"{"KeyboardLayoutsChanged":{"keyboard_layouts":{"names":["English (US)","German"],"current_idx":0}}}"#
            ),
            Effect::Changed
        );
        let snap = s.snapshot().state;
        assert_eq!(snap.keyboard_layouts, ["English (US)", "German"]);
        assert_eq!(snap.mode, None);
        // The same layouts again: nothing.
        assert_eq!(
            ev(
                &mut s,
                r#"{"KeyboardLayoutsChanged":{"keyboard_layouts":{"names":["English (US)","German"],"current_idx":0}}}"#
            ),
            Effect::None
        );

        s.workspaces.push(NWorkspace {
            id: 7,
            ..Default::default()
        });
        assert_eq!(
            s.action_for(&WmAction::MoveWindow {
                window: "4".into(),
                workspace: 7
            })
            .unwrap(),
            json!({"Action": {"MoveWindowToWorkspace": {
                "window_id": 4, "reference": {"Id": 7}, "focus": false
            }}})
        );
        assert_eq!(
            s.action_for(&WmAction::MoveWindow {
                window: "4".into(),
                workspace: 8
            }),
            Err(WmError::UnknownWorkspace(8))
        );
        assert_eq!(
            s.action_for(&WmAction::SwitchLayout(LayoutSwitch::Next))
                .unwrap()
                .to_string(),
            r#"{"Action":{"SwitchLayout":{"layout":"Next"}}}"#
        );
        assert_eq!(
            s.action_for(&WmAction::SwitchLayout(LayoutSwitch::Index(1)))
                .unwrap()
                .to_string(),
            r#"{"Action":{"SwitchLayout":{"layout":{"Index":1}}}}"#
        );
        assert!(
            s.action_for(&WmAction::SwitchLayout(LayoutSwitch::Index(300)))
                .is_err()
        );
    }

    /// (ws-move) `ws.move_to(screen)` by id, to an output niri puts
    /// workspaces on; one there already is done without a request.
    #[test]
    fn a_workspace_is_moved_to_an_output() {
        let mut s = State::default();
        for (id, output) in [(1, "DP-1"), (2, "DP-1"), (3, "HDMI-A-1")] {
            s.workspaces.push(NWorkspace {
                id,
                output: Some(output.into()),
                ..Default::default()
            });
        }
        let mv = |workspace: i64, screen: &str| WmAction::MoveWorkspace {
            workspace,
            screen: screen.into(),
        };
        assert_eq!(
            s.action_for(&mv(2, "HDMI-A-1")).unwrap(),
            json!({"Action": {"MoveWorkspaceToMonitor": {
                "output": "HDMI-A-1", "reference": {"Id": 2}
            }}})
        );
        assert!(!s.in_place(&mv(2, "HDMI-A-1")));
        assert!(s.in_place(&mv(2, "DP-1")));
        assert_eq!(
            s.action_for(&mv(9, "HDMI-A-1")),
            Err(WmError::UnknownWorkspace(9))
        );
        assert_eq!(
            s.action_for(&mv(2, "DP-9")),
            Err(WmError::UnknownScreen("DP-9".into()))
        );
    }

    // ---- traffic captured from real niris --------------------------------

    const CAPTURED: [&str; 2] = ["niri-26.04-captured", "niri-26.12-captured"];

    /// The state a fresh connection reads at checkpoint `dir`, as
    /// `session` builds it from the three replies.
    fn from_captured_replies(captured: &str, dir: &str) -> State {
        let reply = |file: &str, name: &str| -> Value {
            let line = crate::wm::captured::fixture(&format!("{captured}/{dir}/{file}"));
            let ok = decode_reply(line.trim_end()).unwrap().unwrap();
            ok.get(name).cloned().unwrap_or(Value::Null)
        };
        State::from_replies(
            &reply("reply-workspaces.json", "Workspaces"),
            &reply("reply-windows.json", "Windows"),
            &reply("reply-focused-output.json", "FocusedOutput"),
        )
        .unwrap()
    }

    /// The captured event stream, replayed burst by burst, keeps the same
    /// state a fresh read of the replies captured at each checkpoint
    /// gives; and the reloads are what niri said they were.
    #[test]
    fn captured_events_agree_with_captured_replies() {
        CAPTURED.into_iter().for_each(events_agree_with_replies);
    }

    fn events_agree_with_replies(captured: &str) {
        let text = crate::wm::captured::fixture(&format!("{captured}/events.txt"));
        let bursts = crate::wm::captured::bursts(&text);
        let names: Vec<&str> = bursts.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names[0], "stream-start");
        let mut s = State::default();
        let mut checked = Vec::new();
        for (name, lines) in &bursts {
            let mut lines = lines.iter().map(String::as_str);
            if name == "stream-start" {
                // The reply to "EventStream" (read by `Conn::send`), then
                // the replicated state.
                assert_eq!(
                    decode_reply(lines.next().unwrap()).unwrap(),
                    Ok(json!("Handled"))
                );
            }
            let mut effects = Vec::new();
            for line in lines {
                let v: Value = serde_json::from_str(line)
                    .unwrap_or_else(|e| panic!("{name}: not JSON ({e}): {line}"));
                effects.push(s.apply(&v));
            }
            let reloads: Vec<&Effect> = effects
                .iter()
                .filter(|e| matches!(e, Effect::Reloaded(_)))
                .collect();
            match name.as_str() {
                "reload" | "reload-fixed" => assert_eq!(reloads, [&Effect::Reloaded(false)]),
                "reload-failed" => assert_eq!(reloads, [&Effect::Reloaded(true)]),
                _ => assert!(reloads.is_empty(), "{name}: {effects:?}"),
            }
            let checkpoint = match name.as_str() {
                "stream-start" => Some("boot"),
                "open-titled" => Some("opened"),
                "move-term-to-2" => Some("moved"),
                "close-focused" => Some("closed"),
                "close-rest" => Some("end"),
                _ => None,
            };
            if let Some(dir) = checkpoint {
                // The keyboard layouts come from the stream alone: a
                // re-read keeps them (`State::reread`).
                let mut fresh = s.clone();
                fresh.reread(from_captured_replies(captured, dir));
                assert_eq!(s.keyboard_layout().as_deref(), Some("English (US)"));
                assert_eq!(
                    s.snapshot(),
                    fresh.snapshot(),
                    "{captured}, after `{name}`: the events and the replies in {dir}/"
                );
                checked.push(dir);
            }
            // What the bar shows, burst by burst.
            let snap = s.snapshot().state;
            let ws: Vec<&str> = snap.workspaces.iter().map(|w| w.name.as_str()).collect();
            let focused_ws = snap.workspaces.iter().find(|w| w.focused).map(|w| w.id);
            let focused_win = snap
                .windows
                .iter()
                .find(|w| w.focused)
                .map(|w| (w.app_id.as_str(), w.title.as_str()));
            match name.as_str() {
                "stream-start" => {
                    // Unordered in the stream; "chat" is named in the
                    // config, so niri puts it first.
                    assert_eq!(ws, ["chat", "2"]);
                    assert_eq!(focused_ws, Some(1));
                    assert_eq!(snap.focused_screen.as_deref(), Some("winit"));
                }
                "open-titled" => {
                    assert_eq!(focused_win, Some(("titled", "second, with a comma")));
                    assert_eq!(snap.windows.len(), 3);
                }
                "focus-term" => assert_eq!(focused_win, Some(("term", "~"))),
                "move-term-to-2" => {
                    assert_eq!(ws, ["chat", "2", "3"]);
                    assert_eq!(focused_ws, Some(2));
                    assert_eq!(focused_win, Some(("term", "~")));
                    let term = snap.windows.iter().find(|w| w.app_id == "term").unwrap();
                    assert_eq!(term.workspace, Some(2));
                }
                "focus-chat" => {
                    assert_eq!(focused_ws, Some(1));
                    assert_eq!(focused_win, Some(("editor", "notes.txt")));
                }
                "focus-empty" => {
                    assert_eq!(focused_ws, Some(3));
                    assert_eq!(focused_win, None);
                }
                "close-focused" => {
                    assert_eq!(focused_win, Some(("titled", "second, with a comma")));
                    assert!(!snap.windows.iter().any(|w| w.app_id == "editor"));
                }
                "close-rest" => {
                    assert_eq!(ws, ["chat", "2"]);
                    assert!(snap.windows.is_empty());
                }
                _ => {}
            }
        }
        assert_eq!(checked, ["boot", "opened", "moved", "closed", "end"]);
    }

    /// niri's replies to requests that change nothing: an action is
    /// `Handled` even for a workspace that does not exist (which is why
    /// `action_for` checks the id first), and a request niri cannot parse
    /// is an `Err`.
    #[test]
    fn captured_action_replies() {
        CAPTURED.into_iter().for_each(action_replies);
    }

    fn action_replies(captured: &str) {
        let reply = |f: &str| {
            let line = crate::wm::captured::fixture(&format!("{captured}/{f}"));
            decode_reply(line.trim_end()).unwrap()
        };
        assert_eq!(reply("action-ok.json"), Ok(json!("Handled")));
        assert_eq!(reply("action-err.json"), Ok(json!("Handled")));
        assert_eq!(
            reply("request-unknown.json"),
            Err("error parsing request".to_string())
        );
        let s = from_captured_replies(captured, "moved");
        assert_eq!(
            s.action_for(&WmAction::FocusWorkspace(99)),
            Err(WmError::UnknownWorkspace(99))
        );
        assert!(s.action_for(&WmAction::FocusWorkspace(3)).is_ok());
    }

    /// (niri-26.12) A tiled window has a place while its workspace's view
    /// shows it and none once scrolled out of it; before 26.12, never. Each
    /// is named by its IPC id in `ext-foreign-toplevel-list`, which is how a
    /// thumbnail finds it.
    #[test]
    fn captured_places_and_toplevels() {
        let opened = |captured: &str| {
            let snap = from_captured_replies(captured, "opened").snapshot();
            let ids: Vec<_> = snap.state.windows.iter().map(|w| &w.id).collect();
            let named: Vec<_> = snap.toplevel_ids.iter().map(|(id, _)| id).collect();
            assert_eq!(ids, named);
            assert!(snap.toplevel_ids.iter().all(|(id, t)| id == t));
            snap.state
                .windows
                .iter()
                .map(|w| (w.app_id.clone(), w.rect.map(|r| (r.x, r.y))))
                .collect::<Vec<_>>()
        };
        let at = |places: [Option<(i64, i64)>; 3]| {
            ["term", "editor", "titled"]
                .map(String::from)
                .into_iter()
                .zip(places)
                .collect::<Vec<_>>()
        };
        assert_eq!(opened("niri-26.04-captured"), at([None; 3]));
        assert_eq!(
            opened("niri-26.12-captured"),
            at([None, Some((8, 8)), Some((644, 8))])
        );
    }
}
