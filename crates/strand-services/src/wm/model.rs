//! The compositor's state as typed values, and the change stream that
//! publishes it.
//!
//! The records mirror the `Workspace` and `Window` records of the builtin
//! schema (`strand-compiler`'s `builtin.schema`) field for field, plus
//! `Workspace::active` and `Window::urgent`, which [`super::SCHEMA`] (the
//! text that replaces the provisional stubs) declares.

use strand_core::keyed::{VecDiff, keyed_diff};

/// A toplevel window: the schema's `Window`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Window {
    /// Its identity: the compositor's own id (Hyprland's address, a niri
    /// or sway container id) when an IPC adapter runs, else the
    /// `ext-foreign-toplevel-list` identifier.
    pub id: String,
    /// Its title.
    pub title: String,
    /// The app's id, such as `firefox` (Hyprland's `class`).
    pub app_id: String,
    /// An icon name for its app: its desktop entry's icon when the app id
    /// finds one (`apps::AppIndex::find`) and the theme has it, else the
    /// app id (lowercased when only that is in the theme).
    pub icon: String,
    /// The workspace it is on, when known.
    pub workspace: Option<i64>,
    /// It has keyboard focus.
    pub focused: bool,
    /// It is minimised (sway: in the scratchpad; Hyprland: a taskbar asked
    /// for it).
    pub minimized: bool,
    /// It is maximised (Hyprland's maximized fullscreen mode, niri's
    /// maximize-to-edges, wlr's `maximized`; never on sway, which has no
    /// maximize).
    pub maximized: bool,
    /// It is fullscreen.
    pub fullscreen: bool,
    /// It asks for attention.
    pub urgent: bool,
    /// The installed app its app id finds (its desktop entry), if any:
    /// `win.app?.categories`.
    pub app: Option<crate::apps::App>,
    /// (services-round) Where it is on its screen, in logical pixels from
    /// the screen's top-left corner, when the compositor's IPC says
    /// (Hyprland's `at` and `size`, sway's container `rect`, niri's tile
    /// position): `None` on the protocols alone, for a tiled niri window
    /// scrolled out of view, and for every tiled one before niri 26.12.
    pub rect: Option<WinRect>,
    /// Its column and its tile in it, on niri's scrolling strip. Not a
    /// schema field: it orders [`Workspace::windows`].
    pub strip: Option<(u32, u32)>,
    /// Its `ext-foreign-toplevel-list-v1` identifier, when known: the one
    /// the adapter reports (sway 1.10+, Hyprland's `stableId`, niri's
    /// window id), or `id` itself with the protocols alone. Not a schema
    /// field: it is how M4's thumbnails (`ext-image-copy-capture-v1`) find
    /// the window's handle on the protocol thread.
    pub toplevel: Option<String>,
}

/// (services-round) A window's place on its screen: the schema's `Rect`,
/// in whole logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WinRect {
    /// Its left edge, from the screen's.
    pub x: i64,
    /// Its top edge, from the screen's.
    pub y: i64,
    /// Its width.
    pub width: i64,
    /// Its height.
    pub height: i64,
}

/// A workspace: the schema's `Workspace`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Workspace {
    /// Its identity.
    pub id: i64,
    /// Its name.
    pub name: String,
    /// It is the focused workspace (at most one is).
    pub focused: bool,
    /// It is shown on its screen (one per screen).
    pub active: bool,
    /// It holds windows.
    pub occupied: bool,
    /// A window on it asks for attention.
    pub urgent: bool,
    /// The name of the screen (connector) it is on; empty when unknown.
    pub screen: String,
    /// Its windows, in the order of [`WmState::windows`], on niri in the
    /// strip's ([`Window::strip`]). Copies: a
    /// window's change (a title) is also an `Update` of its workspace in
    /// the stream. Accepted for now (a handful of windows per workspace);
    /// a store may instead derive this list from `windows.all` by
    /// `workspace` (docs/internal/decisions.md, wave4-wm).
    pub windows: Vec<Window>,
}

/// (services-round) A keyboard's xkb rule names (RMLVO).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XkbNames {
    pub rules: String,
    pub model: String,
    pub layout: String,
    pub variant: String,
    pub options: String,
}

impl XkbNames {
    /// (services-round) The names of the layouts these make, by index, as
    /// the keymap names them (`English (US)`, `German`: the names
    /// Hyprland's `active_keymap` and `activelayout` use), compiled with
    /// libxkbcommon from the system's xkb data. A keymap that does not
    /// compile names none.
    pub fn layout_names(&self) -> Vec<String> {
        use xkbcommon::xkb;
        let parts = [
            &self.rules,
            &self.model,
            &self.layout,
            &self.variant,
            &self.options,
        ];
        // libxkbcommon's names are C strings (the binding would panic on
        // a NUL); no layout, nothing to name.
        if self.layout.trim().is_empty() || parts.iter().any(|p| p.contains('\0')) {
            return Vec::new();
        }
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let options = (!self.options.is_empty()).then(|| self.options.clone());
        let Some(keymap) = xkb::Keymap::new_from_names(
            &ctx,
            &self.rules,
            &self.model,
            &self.layout,
            &self.variant,
            options,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        ) else {
            return Vec::new();
        };
        (0..keymap.num_layouts())
            .map(|i| keymap.layout_get_name(i).to_string())
            .collect()
    }
}

/// Everything the `workspaces`, `windows` and `wm` services show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WmState {
    /// The compositor's name (`Hyprland`, `niri`, `sway`); empty when no
    /// adapter knows it.
    pub name: String,
    /// Every workspace, in the compositor's order.
    pub workspaces: Vec<Workspace>,
    /// Every window.
    pub windows: Vec<Window>,
    /// The name of the screen with keyboard focus.
    pub focused_screen: Option<String>,
    /// The workspaces the compositor's config places on a screen that do
    /// not exist yet (Hyprland's numbered workspace rules with a monitor,
    /// sway's `workspace … output …`), in number order: unoccupied and
    /// inactive, each with the id its `ws.focus()` makes it by (Hyprland:
    /// its number; sway: a negative id of the adapter's own). A bar's
    /// persistent slots (`workspaces.slots(screen)`).
    pub configured: Vec<Workspace>,
    /// The active keyboard layout's name as the compositor reports it
    /// (`English (US)`): the last keyboard switched, from Hyprland's main
    /// keyboard and sway's first at connection, niri's own. `None` when
    /// the compositor does not say (`keyboard.layout`, gap 31).
    pub keyboard_layout: Option<String>,
    /// (services-round) Every layout of the keymap, by index, as the
    /// compositor names them (`keyboard.layouts`): sway's first
    /// keyboard's, niri's. Empty when the compositor does not say, and on
    /// Hyprland, which names only the active one: see `keyboard_rules`.
    pub keyboard_layouts: Vec<String>,
    /// (services-round) Hyprland's main keyboard's xkb rule names, which
    /// name its layouts ([`XkbNames::layout_names`]): compiling a keymap
    /// costs, so the `keyboard` service names them only while
    /// `keyboard.layouts` is read. `None` elsewhere.
    pub keyboard_rules: Option<XkbNames>,
    /// (services-round) The keybind mode the compositor is in
    /// (`wm.mode`): Hyprland's submap, sway's binding mode; `None` in the
    /// default one, on niri and on the protocols alone.
    pub mode: Option<String>,
}

impl WmState {
    /// The focused workspace.
    pub fn focused_workspace(&self) -> Option<&Workspace> {
        self.workspaces.iter().find(|w| w.focused)
    }

    /// The focused window.
    pub fn focused_window(&self) -> Option<&Window> {
        self.windows.iter().find(|w| w.focused)
    }

    /// The workspaces on screen `name`: `workspaces.on(screen)`.
    pub fn on_screen<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Workspace> + 'a {
        self.workspaces.iter().filter(move |w| w.screen == name)
    }

    /// Sets each window's `icon` and `app` from `find` (by its app id), in
    /// `windows` and in the workspaces' copies alike; a window `find` knows
    /// nothing of yet keeps its icon (its app id) and no app.
    pub(crate) fn link_apps(
        &mut self,
        mut find: impl FnMut(&str) -> Option<(String, Option<crate::apps::App>)>,
    ) {
        let copies = self
            .workspaces
            .iter_mut()
            .flat_map(|ws| ws.windows.iter_mut());
        for w in self.windows.iter_mut().chain(copies) {
            if let Some(found) = find(&w.app_id) {
                (w.icon, w.app) = found;
            }
        }
    }

    /// The workspace with `id`.
    pub fn workspace(&self, id: i64) -> Option<&Workspace> {
        self.workspaces.iter().find(|w| w.id == id)
    }

    /// The window with `id`.
    pub fn window(&self, id: &str) -> Option<&Window> {
        self.windows.iter().find(|w| w.id == id)
    }

    /// Fills the derived fields from the window list: each workspace's
    /// `windows`, `occupied` and (or-ed in) `urgent`, the window's icon
    /// when empty, and the focused screen from the focused workspace when
    /// the source did not say.
    pub(crate) fn derive(&mut self) {
        for w in &mut self.windows {
            if w.icon.is_empty() {
                w.icon = w.app_id.clone();
            }
        }
        for ws in &mut self.workspaces {
            ws.windows = self
                .windows
                .iter()
                .filter(|w| w.workspace == Some(ws.id))
                .cloned()
                .collect();
            // Stable: without a strip (every compositor but niri, and a
            // floating window) the order is the list's.
            ws.windows.sort_by_key(|w| (w.strip.is_none(), w.strip));
            ws.occupied = !ws.windows.is_empty();
            ws.urgent |= ws.windows.iter().any(|w| w.urgent);
        }
        if self.focused_screen.is_none() {
            self.focused_screen = self
                .workspaces
                .iter()
                .find(|w| w.focused && !w.screen.is_empty())
                .map(|w| w.screen.clone());
        }
    }
}

/// Which compositor IPC adapter runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompositorKind {
    /// Hyprland's two sockets.
    Hyprland,
    /// niri's JSON socket.
    Niri,
    /// sway's i3-compatible IPC.
    Sway,
}

impl CompositorKind {
    /// The name `wm.name` shows.
    pub fn name(self) -> &'static str {
        match self {
            Self::Hyprland => "Hyprland",
            Self::Niri => "niri",
            Self::Sway => "sway",
        }
    }
}

/// Where the state comes from, for `strand report` and tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sources {
    /// The IPC adapter, if one was detected.
    pub ipc: Option<CompositorKind>,
    /// The adapter is connected (false while it reconnects).
    pub connected: bool,
    /// The published windows' and workspaces' ids are the adapter's (its
    /// state is merged in), not the protocols' keys: false before the
    /// adapter's first state, when it cannot connect and while it is
    /// degraded.
    pub adapter_ids: bool,
    /// The compositor advertises `ext_foreign_toplevel_list_v1`.
    pub toplevel_list: bool,
    /// The compositor advertises `zwlr_foreign_toplevel_manager_v1`: with
    /// no adapter, windows, their focus and state and the window actions
    /// come from it.
    pub toplevel_management: bool,
    /// The compositor advertises `ext_workspace_manager_v1`.
    pub workspace_protocol: bool,
    /// The adapter is connected but does not understand the compositor
    /// (a reply it cannot read, an event stream that is not one, actions
    /// refused in every dialect): why, naming the compositor and its
    /// version. Meanwhile the state comes from the protocols, as when the
    /// adapter cannot connect (`connected` is false), and the stores
    /// raise it as a `ServiceDiagnostic`.
    pub degraded: Option<String>,
}

/// One change to what the services show. A batch is what one compositor
/// event (or one burst of them) changed.
#[derive(Clone, Debug, PartialEq)]
pub enum WmChange {
    /// `wm.name`.
    Name(String),
    /// `workspaces.all`, keyed by id.
    Workspaces(Vec<VecDiff<i64, Workspace>>),
    /// `windows.all`, keyed by id.
    Windows(Vec<VecDiff<String, Window>>),
    /// `workspaces.focused`.
    FocusedWorkspace(Option<Workspace>),
    /// `windows.focused` (boxed: a window is far larger than the other
    /// changes).
    FocusedWindow(Option<Box<Window>>),
    /// `workspaces.configured`, keyed by id.
    Configured(Vec<VecDiff<i64, Workspace>>),
    /// The screen with keyboard focus (for `screens.focused`).
    FocusedScreen(Option<String>),
    /// `wm.config_reloaded`: `Some(failed)` from niri, `None` from
    /// Hyprland and sway, which do not say.
    ConfigReloaded {
        /// The new config failed to load, when the compositor says.
        failed: Option<bool>,
    },
    /// The sources changed (an adapter connected or lost its socket).
    Sources(Sources),
    /// The active keyboard layout's name (`keyboard.layout`).
    KeyboardLayout(Option<String>),
    /// (services-round) The keymap's layouts (`keyboard.layouts`).
    KeyboardLayouts(Vec<String>),
    /// (services-round) The xkb rule names the layouts are named from
    /// (Hyprland's).
    KeyboardRules(Option<XkbNames>),
    /// (services-round) The keybind mode (`wm.mode`).
    Mode(Option<String>),
}

/// Turns successive [`WmState`]s into the smallest [`WmChange`]s.
#[derive(Debug, Default)]
pub struct Publisher {
    last: Option<WmState>,
    sources: Option<Sources>,
}

impl Publisher {
    /// A publisher that has sent nothing yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The last state published.
    pub fn state(&self) -> Option<&WmState> {
        self.last.as_ref()
    }

    /// The changes from the last published state to `next` (the first
    /// call sends whole lists as `Reset`s and every field). Empty when
    /// nothing changed.
    pub fn publish(&mut self, next: WmState) -> Vec<WmChange> {
        let mut out = Vec::new();
        let ws_items = |s: &WmState| -> Vec<(i64, Workspace)> {
            s.workspaces.iter().map(|w| (w.id, w.clone())).collect()
        };
        let configured_items = |s: &WmState| -> Vec<(i64, Workspace)> {
            s.configured.iter().map(|w| (w.id, w.clone())).collect()
        };
        let win_items = |s: &WmState| -> Vec<(String, Window)> {
            s.windows
                .iter()
                .map(|w| (w.id.clone(), w.clone()))
                .collect()
        };
        match &self.last {
            None => {
                out.push(WmChange::Name(next.name.clone()));
                out.push(WmChange::Workspaces(vec![VecDiff::Reset {
                    items: ws_items(&next),
                }]));
                out.push(WmChange::Windows(vec![VecDiff::Reset {
                    items: win_items(&next),
                }]));
                out.push(WmChange::FocusedWorkspace(
                    next.focused_workspace().cloned(),
                ));
                out.push(WmChange::FocusedWindow(
                    next.focused_window().cloned().map(Box::new),
                ));
                out.push(WmChange::FocusedScreen(next.focused_screen.clone()));
                out.push(WmChange::Configured(vec![VecDiff::Reset {
                    items: configured_items(&next),
                }]));
                out.push(WmChange::KeyboardLayout(next.keyboard_layout.clone()));
                out.push(WmChange::KeyboardLayouts(next.keyboard_layouts.clone()));
                out.push(WmChange::KeyboardRules(next.keyboard_rules.clone()));
                out.push(WmChange::Mode(next.mode.clone()));
            }
            Some(last) => {
                if last.name != next.name {
                    out.push(WmChange::Name(next.name.clone()));
                }
                if last.workspaces != next.workspaces {
                    let d = keyed_diff(&ws_items(last), &ws_items(&next));
                    if !d.is_empty() {
                        out.push(WmChange::Workspaces(d));
                    }
                }
                if last.windows != next.windows {
                    let d = keyed_diff(&win_items(last), &win_items(&next));
                    if !d.is_empty() {
                        out.push(WmChange::Windows(d));
                    }
                }
                if last.focused_workspace() != next.focused_workspace() {
                    out.push(WmChange::FocusedWorkspace(
                        next.focused_workspace().cloned(),
                    ));
                }
                if last.focused_window() != next.focused_window() {
                    out.push(WmChange::FocusedWindow(
                        next.focused_window().cloned().map(Box::new),
                    ));
                }
                if last.focused_screen != next.focused_screen {
                    out.push(WmChange::FocusedScreen(next.focused_screen.clone()));
                }
                if last.configured != next.configured {
                    let d = keyed_diff(&configured_items(last), &configured_items(&next));
                    if !d.is_empty() {
                        out.push(WmChange::Configured(d));
                    }
                }
                if last.keyboard_layout != next.keyboard_layout {
                    out.push(WmChange::KeyboardLayout(next.keyboard_layout.clone()));
                }
                if last.keyboard_layouts != next.keyboard_layouts {
                    out.push(WmChange::KeyboardLayouts(next.keyboard_layouts.clone()));
                }
                if last.keyboard_rules != next.keyboard_rules {
                    out.push(WmChange::KeyboardRules(next.keyboard_rules.clone()));
                }
                if last.mode != next.mode {
                    out.push(WmChange::Mode(next.mode.clone()));
                }
            }
        }
        self.last = Some(next);
        out
    }

    /// Forgets the last published state: the next [`Publisher::publish`]
    /// sends whole lists as `Reset`s and every field again.
    pub fn forget(&mut self) {
        self.last = None;
    }

    /// A [`WmChange::Sources`] when `sources` differ from the last sent.
    pub fn sources(&mut self, sources: Sources) -> Option<WmChange> {
        if self.sources.as_ref() == Some(&sources) {
            return None;
        }
        self.sources = Some(sources.clone());
        Some(WmChange::Sources(sources))
    }
}

/// Applies changes to a mirror: what a consumer of the stream holds. Tests
/// use it to check that the stream reproduces the state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mirror {
    /// `wm.name`.
    pub name: String,
    /// `workspaces.all`.
    pub workspaces: Vec<(i64, Workspace)>,
    /// `windows.all`.
    pub windows: Vec<(String, Window)>,
    /// `workspaces.focused`.
    pub focused_workspace: Option<Workspace>,
    /// `windows.focused`.
    pub focused_window: Option<Window>,
    /// The focused screen.
    pub focused_screen: Option<String>,
    /// `workspaces.configured`.
    pub configured: Vec<(i64, Workspace)>,
    /// The `wm.config_reloaded` events seen, in order.
    pub reloads: Vec<Option<bool>>,
    /// The last sources seen.
    pub sources: Sources,
    /// The active keyboard layout.
    pub keyboard_layout: Option<String>,
    /// The keymap's layouts.
    pub keyboard_layouts: Vec<String>,
    /// The rule names that name them (Hyprland's).
    pub keyboard_rules: Option<XkbNames>,
    /// The keybind mode.
    pub mode: Option<String>,
}

impl Mirror {
    /// Applies one change. A diff that does not fit the mirror is an error
    /// (the stream is inconsistent).
    pub fn apply(&mut self, change: &WmChange) -> Result<(), strand_core::keyed::KeyedError> {
        match change {
            WmChange::Name(n) => self.name = n.clone(),
            WmChange::Workspaces(d) => {
                for diff in d {
                    diff.apply(&mut self.workspaces)?;
                }
            }
            WmChange::Windows(d) => {
                for diff in d {
                    diff.apply(&mut self.windows)?;
                }
            }
            WmChange::FocusedWorkspace(w) => self.focused_workspace = w.clone(),
            WmChange::FocusedWindow(w) => self.focused_window = w.as_deref().cloned(),
            WmChange::FocusedScreen(s) => self.focused_screen = s.clone(),
            WmChange::Configured(d) => {
                for diff in d {
                    diff.apply(&mut self.configured)?;
                }
            }
            WmChange::ConfigReloaded { failed } => self.reloads.push(*failed),
            WmChange::Sources(s) => self.sources = s.clone(),
            WmChange::KeyboardLayout(l) => self.keyboard_layout = l.clone(),
            WmChange::KeyboardLayouts(l) => self.keyboard_layouts = l.clone(),
            WmChange::KeyboardRules(r) => self.keyboard_rules = r.clone(),
            WmChange::Mode(m) => self.mode = m.clone(),
        }
        Ok(())
    }

    /// The workspace names in order.
    pub fn workspace_names(&self) -> Vec<String> {
        self.workspaces
            .iter()
            .map(|(_, w)| w.name.clone())
            .collect()
    }

    /// The workspace named `name`.
    pub fn workspace(&self, name: &str) -> Option<&Workspace> {
        self.workspaces
            .iter()
            .map(|(_, w)| w)
            .find(|w| w.name == name)
    }

    /// The first window whose app id is `app_id`.
    pub fn window_by_app(&self, app_id: &str) -> Option<&Window> {
        self.windows
            .iter()
            .map(|(_, w)| w)
            .find(|w| w.app_id == app_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws(id: i64, name: &str, focused: bool) -> Workspace {
        Workspace {
            id,
            name: name.into(),
            focused,
            active: focused,
            screen: "DP-1".into(),
            ..Default::default()
        }
    }

    fn win(id: &str, wsid: i64, focused: bool) -> Window {
        Window {
            id: id.into(),
            title: format!("title {id}"),
            app_id: "foot".into(),
            workspace: Some(wsid),
            focused,
            ..Default::default()
        }
    }

    #[test]
    fn derive_nests_windows_and_marks_occupied_and_urgent() {
        let mut s = WmState {
            workspaces: vec![ws(1, "1", true), ws(2, "2", false)],
            windows: vec![win("a", 1, true), {
                let mut w = win("b", 2, false);
                w.urgent = true;
                w
            }],
            ..Default::default()
        };
        s.derive();
        assert_eq!(s.workspaces[0].windows.len(), 1);
        assert!(s.workspaces[0].occupied && !s.workspaces[0].urgent);
        assert!(s.workspaces[1].occupied && s.workspaces[1].urgent);
        assert_eq!(s.windows[0].icon, "foot");
        assert_eq!(s.focused_screen.as_deref(), Some("DP-1"));
    }

    #[test]
    fn publisher_sends_resets_first_then_minimal_diffs() {
        let mut p = Publisher::new();
        let mut m = Mirror::default();
        let mut s = WmState {
            name: "sway".into(),
            workspaces: vec![ws(1, "1", true), ws(2, "2", false)],
            windows: vec![win("a", 1, true)],
            focused_screen: Some("DP-1".into()),
            ..Default::default()
        };
        s.derive();
        let first = p.publish(s.clone());
        assert!(
            matches!(&first[1], WmChange::Workspaces(d) if matches!(d[0], VecDiff::Reset { .. }))
        );
        for c in &first {
            m.apply(c).unwrap();
        }
        // Nothing changed: nothing sent.
        assert!(p.publish(s.clone()).is_empty());
        // Focus moves to workspace 2.
        s.workspaces[0].focused = false;
        s.workspaces[1].focused = true;
        let changes = p.publish(s.clone());
        assert_eq!(changes.len(), 2, "{changes:?}");
        match &changes[0] {
            WmChange::Workspaces(d) => {
                assert_eq!(d.len(), 2);
                assert!(d.iter().all(|d| matches!(d, VecDiff::Update { .. })));
            }
            other => panic!("{other:?}"),
        }
        for c in &changes {
            m.apply(c).unwrap();
        }
        assert_eq!(m.focused_workspace.as_ref().map(|w| w.id), Some(2));
        assert_eq!(m.workspaces.len(), 2);
        // A window closes: one Remove, workspace 1 no longer occupied.
        s.windows.clear();
        s.derive();
        for c in &p.publish(s.clone()) {
            m.apply(c).unwrap();
        }
        assert!(m.windows.is_empty());
        assert!(!m.workspace("1").unwrap().occupied);
        assert!(m.focused_window.is_none());
    }

    #[test]
    fn sources_are_sent_only_when_they_change() {
        let mut p = Publisher::new();
        let s = Sources {
            ipc: Some(CompositorKind::Sway),
            connected: true,
            ..Default::default()
        };
        assert!(p.sources(s.clone()).is_some());
        assert!(p.sources(s).is_none());
    }
}
