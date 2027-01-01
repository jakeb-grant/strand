//! A fake Wayland compositor (wayland-server) for tests, shared by the
//! crates that talk Wayland.
//!
//! - `strand-services`' protocol client: `ext-foreign-toplevel-list-v1`
//!   and `ext-workspace-v1`, and optionally
//!   `zwlr_foreign_toplevel_management_v1` with seats: the shape of labwc,
//!   a compositor with no IPC adapter (`Fake::start*`).
//! - `strand-surface`'s manager: `wl_compositor`, `wl_shm`, layer shell,
//!   viewporter, single-pixel buffers, the alpha modifier,
//!   `ext-background-effect-v1`, optionally `wp_presentation`,
//!   `xdg_wm_base` for popups and a seat's
//!   keyboard whose focus tests move ([`SurfaceGlobals`], through
//!   [`Fake::builder`]), recording what every surface committed
//!   ([`Fake::surfaces`]); from M5 `xdg_activation_v1`, recording the
//!   tokens asked for ([`Fake::activation_requests`]), and a pointer that
//!   clicks ([`Cmd::Click`]). Sway 1.9, the compositor CI tests on, lacks
//!   the alpha modifier and the background effect.
//!
//! - `strand-services`' thumbnails: the image capture source and copy
//!   capture managers ([`FakeBuilder::capture`]; `capture.rs`), for a
//!   toplevel and (services-round) for a monitor.
//! - `strand-services`' clipboard: `ext-data-control-v1` and
//!   `wlr-data-control` ([`FakeBuilder::data_control`]; `data_control.rs`),
//!   with a selection the fake can set itself ([`Cmd::SetSelection`],
//!   [`Fake::selection`]).

//! - eval's surface leg (docs/eval.md, "Surface leg"): every surface
//!   commit logged with the state it leaves ([`Fake::commits`],
//!   [`CommitRecord`]), and with [`SurfaceGlobals::vblank`] commits shown
//!   only at refreshes the caller sends ([`Cmd::Vblank`]), on the
//!   caller's clock.
//! - (oi-window) the surface manager's `window`: an `xdg_toplevel`
//!   configured as [`Cmd::ConfigureWindow`] says ([`WindowConfigure`]),
//!   closed by [`Cmd::CloseWindow`], what it asks recorded
//!   ([`SurfaceRecord::toplevel`], [`Fake::windows`]).
//! - (outputs-resync) `strand-services`' outputs:
//!   `zwlr_output_manager_v1` in wlroots' shape or Hyprland 0.57's
//!   ([`FakeBuilder::output_management`]; `output_management.rs`), its
//!   outputs moved by [`Cmd::MoveOutput`] and plugged in by
//!   [`Cmd::AddOutput`]; (outputs-apply) configurations placing them as
//!   each compositor does, another client's earlier configuration
//!   ([`Cmd::ShadowOutput`]), and the managers counted
//!   ([`Fake::output_managers`]).
//!
//! It runs on its own thread and is driven by [`Cmd`]s.

mod activation;
mod capture;
mod data_control;
mod output_management;
mod surfaces;
mod xdg;

pub use activation::ActivationRequest;

pub use capture::DEFAULT_SIZE as CAPTURE_SIZE;

pub use data_control::{DataControl, Selection};

pub use output_management::{ManagerCount, OutputManagement};

pub use surfaces::{BufferKind, CommitRecord, Region, RegionOp, SurfaceGlobals, SurfaceRecord};

pub use xdg::{ToplevelRecord, WindowConfigure};

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use rustix::event::{PollFd, PollFlags};
use wayland_protocols::ext::foreign_toplevel_list::v1::server::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use wayland_protocols::ext::workspace::v1::server::{
    ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1},
    ext_workspace_handle_v1::{self, ExtWorkspaceHandleV1},
    ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
};
use wayland_protocols_wlr::foreign_toplevel::v1::server::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};
use wayland_server::backend::{ClientData, ClientId, DisconnectReason, GlobalId};
use wayland_server::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface};
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, ListeningSocket, New,
    Resource,
};

#[derive(Debug)]
pub enum Cmd {
    AddToplevel(&'static str, &'static str, &'static str),
    /// A toplevel on output `n` (by the order of `outputs`).
    AddToplevelOn(&'static str, &'static str, &'static str, usize),
    /// Activates a toplevel (and deactivates the others), as a click would.
    Activate(&'static str),
    SetTitle(&'static str, &'static str),
    CloseToplevel(&'static str),
    AddWorkspace(&'static str, bool),
    /// A workspace in the group of output `n` (by the order of `outputs`).
    AddWorkspaceOn(&'static str, bool, usize),
    SetUrgent(&'static str, bool),
    RemoveWorkspace(&'static str),
    /// A workspace's `active` state, without the manager's `done`.
    SetActive(&'static str, bool),
    /// The manager's `done`.
    Done,
    /// (outputs-resync) Output `n` (by the order of `outputs`) moves to
    /// `x, y`, as output management says it
    /// ([`FakeBuilder::output_management`]).
    MoveOutput(usize, i32, i32),
    /// (outputs-mode) Output `n` shows a mode not in its list, of this
    /// width and height: its head names no current mode, its `wl_output`
    /// sends it (before a client binds).
    CustomMode(usize, i32, i32),
    /// (outputs-mode, review round 4) An output of this name is plugged
    /// in (a `wl_output` global, and one head to every output manager
    /// with a `done`, before a client can bind the `wl_output`), showing
    /// a mode not in its list of this width and height.
    AddOutput(&'static str, i32, i32),
    /// (outputs-apply) Another client's output manager, bound before any
    /// test client's, applies output `n` at `x, y`: the output moves
    /// there, and in Hyprland's shapes a later configuration placing it
    /// is answered `succeeded` and not followed.
    ShadowOutput(usize, i32, i32),
    /// (outputs-apply) Answered with the output managers bound and still
    /// connected, and the stopped ones among them
    /// ([`Fake::output_managers`]).
    OutputManagers(mpsc::Sender<ManagerCount>),
    /// (outputs-frame) Answered with the configurations waiting for a
    /// frame ([`Fake::held_configurations`]).
    HeldConfigurations(mpsc::Sender<usize>),
    /// Removes seat `n`'s global (by the order they were offered), as a
    /// seat going away would.
    RemoveSeat(usize),
    /// (review) Every seat's pointer is unplugged: its capability goes, and
    /// no leave is sent.
    UnplugPointer,
    /// (final-review) Every seat's keyboard is unplugged, likewise.
    UnplugKeyboard,
    /// Sends `ext_background_effect_manager_v1.capabilities` with these
    /// flags (1: blur) to every bound manager.
    SetEffectCapabilities(u32),
    /// A toplevel draws in this RGBA colour: its capture sessions have a
    /// new frame.
    Paint(&'static str, [u8; 4]),
    /// A toplevel's size changes: its capture sessions get new buffer
    /// constraints.
    ResizeToplevel(&'static str, u32, u32),
    /// A toplevel's capture sessions stop while it stays listed, as a
    /// compositor-side reset would.
    StopCapture(&'static str),
    /// A toplevel's buffer is transformed (a `wl_output.transform`
    /// value): its frames say so, and their upright image is its colour
    /// on the left half and white on the right.
    TransformToplevel(&'static str, u32),
    /// Gives keyboard focus to the layer surface with this namespace:
    /// `wl_keyboard.enter` on every bound keyboard, after a leave for the
    /// surface that had it, then `wl_keyboard.modifiers` with the locked
    /// mask ([`Cmd::LockedModifiers`]), as the protocol requires.
    KeyboardEnter(&'static str),
    /// The same for the topmost popup with a grab, as Hyprland and labwc
    /// move the keyboard there from the surface below it (sway leaves it
    /// on the layer surface).
    KeyboardToPopup,
    /// (gap 31) The locked modifiers mask becomes this (`Lock` is 1 << 1
    /// for Caps Lock, `Mod2` 1 << 4 for Num Lock): `wl_keyboard.modifiers`
    /// on the keyboards of the client with keyboard focus only, as a
    /// compositor tells only the focused client; with no focus, none
    /// hears it until the next enter.
    LockedModifiers(u32),
    /// Takes keyboard focus away (`wl_keyboard.leave` for the surface
    /// that had it), as a lock or another exclusive surface would.
    KeyboardLeave,
    /// A key (evdev code; 1 is Escape, the keymap's one key) pressed
    /// (true) or released on every bound keyboard.
    Key(u32, bool),
    /// (m4-audit) Frame callbacks committed from now on are held, not
    /// done (true): a compositor that lost them. False does the held ones
    /// (late) and does each callback at its commit again.
    HoldFrames(bool),
    /// (m4-audit) The same for `wp_presentation` feedback (with
    /// [`SurfaceGlobals::presentation`]): held, not sent (true); false
    /// sends the held ones `presented` (late) and presents each commit's
    /// feedback at its commit again.
    HoldFeedback(bool),
    /// (M5) A left click at (10, 10) on the layer surface with this
    /// namespace, on every bound pointer of its client
    /// ([`SurfaceGlobals::pointer`]): enter, press, release, each with
    /// a serial of its own.
    Click(&'static str),
    /// The press of such a click alone: held until [`Cmd::Release`].
    Press(&'static str),
    /// The release of the last press, where the pointer is.
    Release,
    /// (M5) Activation tokens asked for from now on are recorded but
    /// never answered (true), as a compositor that ignores the request;
    /// false answers them again (the held ones stay unanswered).
    HoldTokens(bool),
    /// (eval-surface-leg) With [`SurfaceGlobals::vblank`], a refresh at
    /// `time` on the presentation clock (`CLOCK_MONOTONIC`'s epoch), the
    /// `seq`th, of an output refreshing every `refresh`: what was
    /// committed since the last one is shown ([`Fake::commits`]), its
    /// frame callbacks done and its feedback presented (a buffer
    /// replaced before it, discarded).
    Vblank {
        time: std::time::Duration,
        refresh: std::time::Duration,
        seq: u64,
    },
    /// Answered once every command sent before it is applied and what
    /// it sent is flushed to the clients ([`Fake::sync`]).
    Sync(mpsc::Sender<()>),
    /// (m6-service-gaps) The fake sets the selection, as another program
    /// copying: each type with its bytes, which it writes to readers
    /// itself ([`FakeBuilder::data_control`]).
    SetSelection(Vec<(String, Vec<u8>)>),
    /// (oi-window) The compositor configures the windows (`xdg_toplevel`)
    /// of this app id as said: at once once their first commit came, else
    /// at it; kept for the windows of that app id to come, until the last
    /// of them goes.
    ConfigureWindow {
        app_id: String,
        configure: WindowConfigure,
    },
    /// (oi-window) The compositor's close (`xdg_toplevel.close`) of the
    /// windows of this app id.
    CloseWindow(String),
}

struct Toplevel {
    ident: String,
    title: String,
    app_id: String,
    /// The output it is on (by the order of `outputs`).
    output: usize,
    activated: bool,
    minimized: bool,
    maximized: bool,
    fullscreen: bool,
    handles: Vec<ExtForeignToplevelHandleV1>,
    wlr: Vec<ZwlrForeignToplevelHandleV1>,
}

impl Toplevel {
    fn new(ident: &str, title: &str, app_id: &str, output: usize) -> Self {
        Toplevel {
            ident: ident.into(),
            title: title.into(),
            app_id: app_id.into(),
            output,
            activated: false,
            minimized: false,
            maximized: false,
            fullscreen: false,
            handles: Vec::new(),
            wlr: Vec::new(),
        }
    }

    /// Its wlr state array.
    fn wlr_state(&self) -> Vec<u8> {
        use zwlr_foreign_toplevel_handle_v1::State;
        let mut values = Vec::new();
        for (on, state) in [
            (self.activated, State::Activated),
            (self.minimized, State::Minimized),
            (self.maximized, State::Maximized),
            (self.fullscreen, State::Fullscreen),
        ] {
            if on {
                values.push(u32::from(state));
            }
        }
        values.iter().flat_map(|v| v.to_ne_bytes()).collect()
    }

    fn send_wlr_state(&self) {
        for h in &self.wlr {
            h.state(self.wlr_state());
            h.done();
        }
    }
}

struct Ws {
    name: String,
    group: usize,
    active: bool,
    urgent: bool,
    handles: Vec<ExtWorkspaceHandleV1>,
}

#[derive(Default)]
struct Server {
    lists: Vec<ExtForeignToplevelListV1>,
    wlr_managers: Vec<ZwlrForeignToplevelManagerV1>,
    toplevels: Vec<Toplevel>,
    managers: Vec<ExtWorkspaceManagerV1>,
    /// Per manager, one group per output name.
    groups: Vec<Vec<ExtWorkspaceGroupHandleV1>>,
    output_names: Vec<String>,
    /// Bound outputs with the index of their name.
    outputs: Vec<(usize, wl_output::WlOutput)>,
    /// (review round 5) [`Cmd::Sync`]s to answer once the clients are
    /// flushed.
    syncs: Vec<mpsc::Sender<()>>,
    workspaces: Vec<Ws>,
    pending: Vec<String>,
    activated: Arc<Mutex<Vec<String>>>,
    /// The wlr requests received: `activate <ident>`, `close <ident>`,
    /// `minimize <ident>`; an `activate` naming a seat other than the
    /// first offered is logged `activate <ident> on seat <n>`.
    wlr_requests: Arc<Mutex<Vec<String>>>,
    /// The seat globals, by index; `None` once removed.
    seat_globals: Vec<Option<GlobalId>>,
    /// The `wl_seat`s bound ([`Cmd::UnplugPointer`]).
    seats: Vec<wl_seat::WlSeat>,
    /// The surface side ([`SurfaceGlobals`]).
    surf: surfaces::Surfaces,
    /// Every client's shm buffer, by object (capture frames write them).
    shm_buffers: std::collections::HashMap<wayland_server::backend::ObjectId, capture::ShmBuf>,
    /// The capture side.
    capture: capture::Capture,
    /// Bound keyboards (`wl_seat.get_keyboard`), each sent a keymap.
    keyboards: Vec<wl_keyboard::WlKeyboard>,
    /// The surface with keyboard focus.
    keyboard_focus: Option<wl_surface::WlSurface>,
    /// (gap 31) The locked modifiers mask ([`Cmd::LockedModifiers`]).
    locked: u32,
    serial: u32,
    /// (M5) Bound pointers (`wl_seat.get_pointer`).
    pointers: Vec<wl_pointer::WlPointer>,
    /// (M5) Tokens given so far, and what each was asked with.
    tokens: u32,
    activation_log: Arc<Mutex<Vec<ActivationRequest>>>,
    /// (M5) Tokens are not answered ([`Cmd::HoldTokens`]).
    hold_tokens: bool,
    /// (m6-service-gaps) The data-control side.
    dc: data_control::State,
    /// (outputs-resync) The output-management side.
    om: output_management::State,
}

impl Server {
    /// Sends a leave for the surface with keyboard focus, if any.
    /// Keyboard focus moves to `to`: a leave for the surface that had
    /// it, an enter and the modifiers.
    fn keyboard_enter(&mut self, to: wl_surface::WlSurface) {
        self.keyboard_leave();
        self.serial += 1;
        for k in &self.keyboards {
            k.enter(self.serial, &to, Vec::new());
            k.modifiers(self.serial, 0, 0, self.locked, 0);
        }
        self.keyboard_focus = Some(to);
    }

    fn keyboard_leave(&mut self) {
        if let Some(from) = self.keyboard_focus.take()
            && from.is_alive()
        {
            self.serial += 1;
            for k in &self.keyboards {
                k.leave(self.serial, &from);
            }
        }
    }

    fn send_wlr_toplevel(
        dh: &DisplayHandle,
        manager: &ZwlrForeignToplevelManagerV1,
        outputs: &[(usize, wl_output::WlOutput)],
        t: &mut Toplevel,
    ) -> Option<()> {
        let client = manager.client()?;
        let h = client
            .create_resource::<ZwlrForeignToplevelHandleV1, String, Server>(
                dh,
                manager.version(),
                t.ident.clone(),
            )
            .ok()?;
        manager.toplevel(&h);
        h.title(t.title.clone());
        h.app_id(t.app_id.clone());
        for (i, o) in outputs {
            if *i == t.output && o.client().as_ref() == Some(&client) {
                h.output_enter(o);
            }
        }
        h.state(t.wlr_state());
        h.done();
        t.wlr.push(h);
        Some(())
    }

    fn close(&mut self, ident: &str) {
        if let Some(i) = self.toplevels.iter().position(|t| t.ident == ident) {
            for h in &self.toplevels[i].handles {
                h.closed();
            }
            for h in &self.toplevels[i].wlr {
                h.closed();
            }
            self.toplevels.remove(i);
            self.capture_closed(ident);
        }
    }

    fn activate(&mut self, ident: &str) {
        for t in &mut self.toplevels {
            let on = t.ident == ident;
            if t.activated != on || (on && t.minimized) {
                t.activated = on;
                t.minimized &= !on;
                t.send_wlr_state();
            }
        }
    }

    fn send_toplevel(
        dh: &DisplayHandle,
        list: &ExtForeignToplevelListV1,
        t: &mut Toplevel,
    ) -> Option<()> {
        let client = list.client()?;
        let h = client
            .create_resource::<ExtForeignToplevelHandleV1, (), Server>(dh, list.version(), ())
            .ok()?;
        list.toplevel(&h);
        h.identifier(t.ident.clone());
        h.title(t.title.clone());
        h.app_id(t.app_id.clone());
        h.done();
        t.handles.push(h);
        Some(())
    }

    fn ws_state(ws: &Ws) -> ext_workspace_handle_v1::State {
        let mut s = ext_workspace_handle_v1::State::empty();
        if ws.active {
            s |= ext_workspace_handle_v1::State::Active;
        }
        if ws.urgent {
            s |= ext_workspace_handle_v1::State::Urgent;
        }
        s
    }

    fn send_workspace(
        dh: &DisplayHandle,
        manager: &ExtWorkspaceManagerV1,
        group: &ExtWorkspaceGroupHandleV1,
        ws: &mut Ws,
        index: usize,
    ) -> Option<()> {
        let client = manager.client()?;
        let h = client
            .create_resource::<ExtWorkspaceHandleV1, String, Server>(
                dh,
                manager.version(),
                ws.name.clone(),
            )
            .ok()?;
        manager.workspace(&h);
        h.id(format!("fake-{}", ws.name));
        h.name(ws.name.clone());
        h.coordinates((index as u32).to_ne_bytes().to_vec());
        h.state(Self::ws_state(ws));
        h.capabilities(ext_workspace_handle_v1::WorkspaceCapabilities::Activate);
        group.workspace_enter(&h);
        ws.handles.push(h);
        Some(())
    }

    fn done(&self) {
        for m in &self.managers {
            m.done();
        }
    }

    fn apply(&mut self, dh: &DisplayHandle, cmd: Cmd) {
        match cmd {
            Cmd::AddToplevel(ident, title, app) => {
                self.apply(dh, Cmd::AddToplevelOn(ident, title, app, 0));
            }
            Cmd::AddToplevelOn(ident, title, app, output) => {
                let mut t = Toplevel::new(ident, title, app, output);
                for l in &self.lists {
                    Self::send_toplevel(dh, l, &mut t);
                }
                for m in &self.wlr_managers {
                    Self::send_wlr_toplevel(dh, m, &self.outputs, &mut t);
                }
                self.toplevels.push(t);
            }
            Cmd::Activate(ident) => self.activate(ident),
            Cmd::SetTitle(ident, title) => {
                if let Some(t) = self.toplevels.iter_mut().find(|t| t.ident == ident) {
                    t.title = title.into();
                    for h in &t.handles {
                        h.title(title.into());
                        h.done();
                    }
                    for h in &t.wlr {
                        h.title(title.into());
                        h.done();
                    }
                }
            }
            Cmd::CloseToplevel(ident) => self.close(ident),
            Cmd::AddWorkspace(name, active) => self.apply(dh, Cmd::AddWorkspaceOn(name, active, 0)),
            Cmd::AddWorkspaceOn(name, active, group) => {
                let mut ws = Ws {
                    name: name.into(),
                    group,
                    active,
                    urgent: false,
                    handles: Vec::new(),
                };
                let index = self.workspaces.len();
                for (m, gs) in self.managers.iter().zip(&self.groups) {
                    Self::send_workspace(dh, m, &gs[group], &mut ws, index);
                }
                self.workspaces.push(ws);
                self.done();
            }
            Cmd::SetUrgent(name, urgent) => {
                if let Some(ws) = self.workspaces.iter_mut().find(|w| w.name == name) {
                    ws.urgent = urgent;
                    for h in &ws.handles {
                        h.state(Self::ws_state(ws));
                    }
                }
                self.done();
            }
            Cmd::SetActive(name, active) => {
                if let Some(ws) = self.workspaces.iter_mut().find(|w| w.name == name) {
                    ws.active = active;
                    for h in &ws.handles {
                        h.state(Self::ws_state(ws));
                    }
                }
            }
            Cmd::Done => self.done(),
            Cmd::MoveOutput(n, x, y) => self.om.move_output(n, x, y, &self.outputs),
            Cmd::AddOutput(name, w, h) => {
                let index = self.output_names.len();
                self.output_names.push(name.to_string());
                dh.create_global::<Server, wl_output::WlOutput, usize>(4, index);
                self.om.add_output(dh, name, w, h);
            }
            Cmd::CustomMode(n, w, h) => self.om.custom_mode(n, w, h),
            Cmd::ShadowOutput(n, x, y) => self.om.shadow_output(n, x, y, &self.outputs),
            Cmd::OutputManagers(answer) => {
                let _ = answer.send(self.om.managers());
            }
            Cmd::HeldConfigurations(answer) => {
                let _ = answer.send(self.om.held());
            }
            Cmd::SetEffectCapabilities(flags) => self.surf.set_effect_caps(flags),
            Cmd::Paint(ident, colour) => self.capture_paint(ident, colour),
            Cmd::ResizeToplevel(ident, w, h) => self.capture_resize(ident, w, h),
            Cmd::StopCapture(ident) => self.capture_closed(ident),
            Cmd::TransformToplevel(ident, t) => self.capture_transform(ident, t),
            Cmd::KeyboardEnter(namespace) => {
                if let Some(to) = self.surf.layer_surface(namespace) {
                    self.keyboard_enter(to);
                }
            }
            Cmd::KeyboardToPopup => {
                if let Some(to) = self.surf.topmost_grab() {
                    self.keyboard_enter(to);
                }
            }
            Cmd::LockedModifiers(locked) => {
                self.locked = locked;
                if let Some(focus) = self.keyboard_focus.as_ref().filter(|f| f.is_alive()) {
                    self.serial += 1;
                    for k in self
                        .keyboards
                        .iter()
                        .filter(|k| k.client() == focus.client())
                    {
                        k.modifiers(self.serial, 0, 0, locked, 0);
                    }
                }
            }
            Cmd::KeyboardLeave => self.keyboard_leave(),
            Cmd::HoldTokens(hold) => self.hold_tokens = hold,
            Cmd::Click(namespace) => {
                let Some(to) = self.surf.layer_surface(namespace) else {
                    return;
                };
                for p in self.pointers.iter().filter(|p| p.client() == to.client()) {
                    self.serial += 1;
                    p.enter(self.serial, &to, 10.0, 10.0);
                    for state in [
                        wl_pointer::ButtonState::Pressed,
                        wl_pointer::ButtonState::Released,
                    ] {
                        self.serial += 1;
                        p.button(self.serial, self.serial, 0x110, state);
                    }
                }
            }
            Cmd::Press(namespace) => {
                let Some(to) = self.surf.layer_surface(namespace) else {
                    return;
                };
                for p in self.pointers.iter().filter(|p| p.client() == to.client()) {
                    self.serial += 1;
                    p.enter(self.serial, &to, 10.0, 10.0);
                    self.serial += 1;
                    let down = wl_pointer::ButtonState::Pressed;
                    p.button(self.serial, self.serial, 0x110, down);
                }
            }
            Cmd::Release => {
                for p in &self.pointers {
                    self.serial += 1;
                    let up = wl_pointer::ButtonState::Released;
                    p.button(self.serial, self.serial, 0x110, up);
                }
            }
            Cmd::HoldFrames(on) => self.surf.hold_frames(on),
            Cmd::HoldFeedback(on) => self.surf.hold_feedback(on),
            Cmd::Vblank { time, refresh, seq } => self.surf.vblank(time, refresh, seq),
            Cmd::Sync(done) => self.syncs.push(done),
            Cmd::SetSelection(offers) => self.dc.set_own(dh, offers),
            Cmd::ConfigureWindow { app_id, configure } => {
                self.surf.configure_window(&app_id, configure);
            }
            Cmd::CloseWindow(app_id) => self.surf.close_window(&app_id),
            Cmd::Key(key, pressed) => {
                self.serial += 1;
                let state = if pressed {
                    wl_keyboard::KeyState::Pressed
                } else {
                    wl_keyboard::KeyState::Released
                };
                for k in &self.keyboards {
                    k.key(self.serial, self.serial, key, state);
                }
            }
            Cmd::RemoveSeat(n) => {
                if let Some(id) = self.seat_globals.get_mut(n).and_then(Option::take) {
                    dh.remove_global::<Server>(id);
                }
            }
            Cmd::UnplugPointer => {
                for s in &self.seats {
                    s.capabilities(wl_seat::Capability::Keyboard);
                }
            }
            Cmd::UnplugKeyboard => {
                for s in &self.seats {
                    s.capabilities(wl_seat::Capability::Pointer);
                }
            }
            Cmd::RemoveWorkspace(name) => {
                if let Some(i) = self.workspaces.iter().position(|w| w.name == name) {
                    for h in &self.workspaces[i].handles {
                        for g in self.groups.iter().flatten() {
                            g.workspace_leave(h);
                        }
                        h.removed();
                    }
                    self.workspaces.remove(i);
                }
                self.done();
            }
        }
    }
}

/// Counts the connected clients.
struct ClientState(Arc<AtomicUsize>);
impl ClientData for ClientState {
    fn initialized(&self, _: ClientId) {}
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl GlobalDispatch<ExtForeignToplevelListV1, ()> for Server {
    fn bind(
        state: &mut Self,
        dh: &DisplayHandle,
        _: &Client,
        resource: New<ExtForeignToplevelListV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let list = init.init(resource, ());
        for t in &mut state.toplevels {
            Self::send_toplevel(dh, &list, t);
        }
        state.lists.push(list);
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        list: &ExtForeignToplevelListV1,
        request: ext_foreign_toplevel_list_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Request::Stop = request {
            list.finished();
            state.lists.retain(|l| l != list);
        }
    }
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ExtForeignToplevelHandleV1,
        _: ext_foreign_toplevel_handle_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<ExtWorkspaceManagerV1, ()> for Server {
    fn bind(
        state: &mut Self,
        dh: &DisplayHandle,
        client: &Client,
        resource: New<ExtWorkspaceManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let manager = init.init(resource, ());
        let mut groups = Vec::new();
        for n in 0..state.output_names.len() {
            let Ok(group) = client.create_resource::<ExtWorkspaceGroupHandleV1, (), Server>(
                dh,
                manager.version(),
                (),
            ) else {
                return;
            };
            manager.workspace_group(&group);
            group.capabilities(ext_workspace_group_handle_v1::GroupCapabilities::empty());
            for (i, o) in &state.outputs {
                if *i == n && o.client().as_ref() == Some(client) {
                    group.output_enter(o);
                }
            }
            groups.push(group);
        }
        for (i, ws) in state.workspaces.iter_mut().enumerate() {
            Self::send_workspace(dh, &manager, &groups[ws.group], ws, i);
        }
        manager.done();
        state.managers.push(manager);
        state.groups.push(groups);
    }
}

impl Dispatch<ExtWorkspaceManagerV1, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &ExtWorkspaceManagerV1,
        request: ext_workspace_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_workspace_manager_v1::Request::Commit => {
                for name in std::mem::take(&mut state.pending) {
                    state.activated.lock().unwrap().push(name.clone());
                    let Some(group) = state
                        .workspaces
                        .iter()
                        .find(|w| w.name == name)
                        .map(|w| w.group)
                    else {
                        continue;
                    };
                    // Activation is per group (output).
                    for ws in state.workspaces.iter_mut().filter(|w| w.group == group) {
                        ws.active = ws.name == name;
                        for h in &ws.handles {
                            h.state(Server::ws_state(ws));
                        }
                    }
                }
                state.done();
            }
            ext_workspace_manager_v1::Request::Stop => manager.finished(),
            _ => {}
        }
    }
}

impl Dispatch<ExtWorkspaceGroupHandleV1, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ExtWorkspaceGroupHandleV1,
        _: ext_workspace_group_handle_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<ExtWorkspaceHandleV1, String> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &ExtWorkspaceHandleV1,
        request: ext_workspace_handle_v1::Request,
        name: &String,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let ext_workspace_handle_v1::Request::Activate = request {
            state.pending.push(name.clone());
        }
    }
}

impl GlobalDispatch<wl_output::WlOutput, usize> for Server {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        client: &Client,
        resource: New<wl_output::WlOutput>,
        index: &usize,
        init: &mut DataInit<'_, Self>,
    ) {
        let o = init.init(resource, *index);
        if let Some(g) = &state.surf.globals {
            let (w, h) = g.output_size;
            o.geometry(
                0,
                0,
                600,
                340,
                wl_output::Subpixel::Unknown,
                "Fake".into(),
                state.output_names[*index].clone(),
                wl_output::Transform::Normal,
            );
            o.mode(wl_output::Mode::Current, w as i32, h as i32, 60_000);
            if o.version() >= 2 {
                o.scale(1);
            }
        } else if let Some((w, h, r)) = state.om.current(*index)
            && state.om.kind != OutputManagement::None
        {
            o.mode(wl_output::Mode::Current, w, h, r);
        }
        if o.version() >= 4 {
            o.name(state.output_names[*index].clone());
            if state.surf.globals.is_some() {
                o.description(format!("Fake {}", state.output_names[*index]));
            }
        }
        if o.version() >= 2 {
            o.done();
        }
        for (m, gs) in state.managers.iter().zip(&state.groups) {
            if m.client().as_ref() == Some(client)
                && let Some(g) = gs.get(*index)
            {
                g.output_enter(&o);
                m.done();
            }
        }
        for t in state.toplevels.iter().filter(|t| t.output == *index) {
            for h in &t.wlr {
                if h.client().as_ref() == Some(client) {
                    h.output_enter(&o);
                    h.done();
                }
            }
        }
        state.outputs.push((*index, o));
    }
}

impl Dispatch<wl_output::WlOutput, usize> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_output::WlOutput,
        _: wl_output::Request,
        _: &usize,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<ZwlrForeignToplevelManagerV1, ()> for Server {
    fn bind(
        state: &mut Self,
        dh: &DisplayHandle,
        _: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let manager = init.init(resource, ());
        for t in &mut state.toplevels {
            Self::send_wlr_toplevel(dh, &manager, &state.outputs, t);
        }
        state.wlr_managers.push(manager);
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Request::Stop = request {
            manager.finished();
            state.wlr_managers.retain(|m| m != manager);
        }
    }
}

impl Dispatch<ZwlrForeignToplevelHandleV1, String> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        handle: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        ident: &String,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use zwlr_foreign_toplevel_handle_v1::Request;
        let log = |what: &str| {
            state
                .wlr_requests
                .lock()
                .unwrap()
                .push(format!("{what} {ident}"));
        };
        match request {
            Request::Activate { seat } => {
                match seat.data::<usize>() {
                    Some(n) if *n > 0 => state
                        .wlr_requests
                        .lock()
                        .unwrap()
                        .push(format!("activate {ident} on seat {n}")),
                    _ => log("activate"),
                }
                state.activate(ident);
            }
            Request::Close => {
                log("close");
                state.close(ident);
            }
            Request::SetMinimized => {
                log("minimize");
                if let Some(t) = state.toplevels.iter_mut().find(|t| t.ident == *ident) {
                    t.minimized = true;
                    t.activated = false;
                    t.send_wlr_state();
                }
            }
            Request::SetMaximized
            | Request::UnsetMaximized
            | Request::SetFullscreen { .. }
            | Request::UnsetFullscreen => {
                let (what, max, on) = match request {
                    Request::SetMaximized => ("maximize", true, true),
                    Request::UnsetMaximized => ("unmaximize", true, false),
                    Request::SetFullscreen { .. } => ("fullscreen", false, true),
                    _ => ("unfullscreen", false, false),
                };
                log(what);
                if let Some(t) = state.toplevels.iter_mut().find(|t| t.ident == *ident) {
                    if max {
                        t.maximized = on;
                    } else {
                        t.fullscreen = on;
                    }
                    t.send_wlr_state();
                }
            }
            Request::Destroy => {
                for t in &mut state.toplevels {
                    t.wlr.retain(|h| h != handle);
                }
            }
            _ => {}
        }
    }
}

impl GlobalDispatch<wl_seat::WlSeat, usize> for Server {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_seat::WlSeat>,
        n: &usize,
        init: &mut DataInit<'_, Self>,
    ) {
        let seat = init.init(resource, *n);
        state.seats.push(seat.clone());
        let pointer = state.surf.globals.as_ref().is_some_and(|g| g.pointer);
        seat.capabilities(if pointer {
            wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer
        } else {
            wl_seat::Capability::Keyboard
        });
    }
}

impl Dispatch<wl_seat::WlSeat, usize> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &wl_seat::WlSeat,
        request: wl_seat::Request,
        _: &usize,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        // The keyboard, and the pointer when offered (`capabilities`).
        if let wl_seat::Request::GetPointer { id } = request {
            state.pointers.push(init.init(id, ()));
            return;
        }
        if let wl_seat::Request::GetKeyboard { id } = request {
            let k = init.init(id, ());
            if let Some(file) = keymap_file() {
                use std::os::fd::AsFd;
                k.keymap(
                    wl_keyboard::KeymapFormat::XkbV1,
                    file.as_fd(),
                    KEYMAP.len() as u32 + 1,
                );
            }
            state.keyboards.push(k);
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        k: &wl_keyboard::WlKeyboard,
        _: wl_keyboard::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // `release` is the only request.
        state.keyboards.retain(|o| o != k);
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        p: &wl_pointer::WlPointer,
        request: wl_pointer::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // A cursor is taken and shown nowhere.
        if let wl_pointer::Request::Release = request {
            state.pointers.retain(|o| o != p);
        }
    }
}

/// A self-contained keymap with one key, Escape (no xkeyboard-config
/// includes).
const KEYMAP: &str = "xkb_keymap {\n\
    xkb_keycodes \"strand\" { minimum = 8; maximum = 255; <ESC> = 9; };\n\
    xkb_types \"strand\" { type \"ONE_LEVEL\" { modifiers = none; level_name[Level1] = \"Any\"; }; };\n\
    xkb_compatibility \"strand\" { };\n\
    xkb_symbols \"strand\" { key <ESC> { [ Escape ] }; };\n\
    };\n";

/// [`KEYMAP`], NUL-terminated, in an unlinked file to send.
fn keymap_file() -> Option<std::fs::File> {
    use std::io::{Seek, Write};
    let mut f = tempfile::tempfile().ok()?;
    f.write_all(KEYMAP.as_bytes()).ok()?;
    f.write_all(&[0]).ok()?;
    f.rewind().ok()?;
    Some(f)
}

/// The fake compositor on its own thread.
pub struct Fake {
    _dir: tempfile::TempDir,
    pub socket: std::path::PathBuf,
    tx: mpsc::Sender<Cmd>,
    stop: Arc<AtomicBool>,
    /// While set, the fake reads nothing from its clients (a compositor
    /// busy elsewhere); the events it queues still go out.
    pub paused: Arc<AtomicBool>,
    pub activated: Arc<Mutex<Vec<String>>>,
    pub wlr_requests: Arc<Mutex<Vec<String>>>,
    clients: Arc<AtomicUsize>,
    surfaces: Arc<Mutex<Vec<SurfaceRecord>>>,
    /// What the capture side did (`capture.rs`): `session <ident>`,
    /// `frame <ident>`, `failed <ident>`, `stopped <ident>`, `end <ident>`,
    /// and with [`FakeBuilder::capture_constraints_first`] also
    /// `waiting <ident>` (a frame waits for a change) and
    /// `constraints <ident>` (a resize's were sent).
    pub captures: Arc<Mutex<Vec<String>>>,
    /// (M5) Every xdg-activation token asked for, in order.
    activation_log: Arc<Mutex<Vec<ActivationRequest>>>,
    /// (m6-service-gaps) The selection now.
    selection: Arc<Mutex<Option<Selection>>>,
    /// (eval-surface-leg) Every surface commit, in order.
    commits: Arc<Mutex<Vec<CommitRecord>>>,
    /// (audit-popup-roles) Every popup role request, in order.
    popup_log: Arc<Mutex<Vec<String>>>,
    /// Wakes the fake's thread for a [`Cmd`] (a byte written), so a
    /// command is applied at once rather than at its next poll timeout.
    wake: std::os::unix::net::UnixStream,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Fake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fake")
            .field("socket", &self.socket)
            .finish_non_exhaustive()
    }
}

/// What a [`Fake`] offers; [`Fake::builder`].
#[derive(Clone, Debug)]
pub struct FakeBuilder {
    workspaces: bool,
    wlr: bool,
    seats: usize,
    outputs: &'static [&'static str],
    surfaces: Option<SurfaceGlobals>,
    toplevel_list: bool,
    capture: bool,
    capture_constraints_first: bool,
    capture_red_first: bool,
    data_control: DataControl,
    output_management: OutputManagement,
    mirrors: &'static [&'static str],
    applies_at_frame: bool,
}

impl FakeBuilder {
    /// `ext-workspace-v1`.
    pub fn workspaces(mut self, on: bool) -> Self {
        self.workspaces = on;
        self
    }

    /// `zwlr_foreign_toplevel_management_v1` (v3).
    pub fn wlr(mut self, on: bool) -> Self {
        self.wlr = on;
        self
    }

    /// Seat globals (a keyboard, and a pointer with
    /// [`SurfaceGlobals::pointer`]).
    pub fn seats(mut self, n: usize) -> Self {
        self.seats = n;
        self
    }

    /// One `wl_output` (and one workspace group) per name.
    pub fn outputs(mut self, outputs: &'static [&'static str]) -> Self {
        self.outputs = outputs;
        self
    }

    /// The surface globals ([`SurfaceGlobals`]).
    pub fn surfaces(mut self, globals: SurfaceGlobals) -> Self {
        self.surfaces = Some(globals);
        self
    }

    /// `ext-foreign-toplevel-list-v1` (on by default).
    pub fn toplevel_list(mut self, on: bool) -> Self {
        self.toplevel_list = on;
        self
    }

    /// The image capture source and copy capture managers (and `wl_shm`).
    pub fn capture(mut self, on: bool) -> Self {
        self.capture = on;
        self
    }

    /// Captures a resized toplevel as wlroots 0.20 does (sway 1.12,
    /// labwc 0.20; its `ext_image_capture_source_v1/scene.c`): it is
    /// drawn only for a frame, so its new constraints and their `done`
    /// come when a frame asks for it, and then that frame fails. Off by
    /// default: the frame in flight fails first, then the constraints.
    pub fn capture_constraints_first(mut self, on: bool) -> Self {
        self.capture_constraints_first = on;
        self
    }

    /// Offers a capture in XBGR8888 alone, its alpha byte 0, as sway 1.12
    /// does when a GPU draws it. Off by default: ARGB8888 and XRGB8888.
    pub fn capture_red_first(mut self, on: bool) -> Self {
        self.capture_red_first = on;
        self
    }

    /// (m6-service-gaps) The data-control managers (with
    /// [`FakeBuilder::seats`] for their devices).
    pub fn data_control(mut self, which: DataControl) -> Self {
        self.data_control = which;
        self
    }

    /// (outputs-resync) `zwlr_output_manager_v1`, one head per output.
    pub fn output_management(mut self, which: OutputManagement) -> Self {
        self.output_management = which;
        self
    }

    /// (outputs-apply) Outputs of these names (among
    /// [`FakeBuilder::outputs`]) mirror another: their head is on, and
    /// they have no `wl_output` global (Hyprland 0.57 removes a mirrored
    /// monitor's, `CProtocolManager::onMonitorModeChange`), and their head
    /// names no current mode. (review round 6) Hyprland's shapes leave a
    /// mirror where it is when a configuration places it.
    pub fn mirrors(mut self, names: &'static [&'static str]) -> Self {
        self.mirrors = names;
        self
    }

    /// (outputs-frame) Hyprland's shapes apply a configuration, and answer
    /// it, only at the next frame: a commit by any client of a surface
    /// with a buffer or damage ([`FakeBuilder::surfaces`] offers them).
    /// [`Fake::held_configurations`] counts those waiting.
    pub fn applies_at_frame(mut self, on: bool) -> Self {
        self.applies_at_frame = on;
        self
    }

    pub fn start(self) -> Fake {
        Fake::start_built(self).expect("the fake compositor starts")
    }

    /// (eval-surface-leg) [`FakeBuilder::start`], with an error instead of
    /// a panic when its socket or directory cannot be made (the
    /// evaluation sandbox runs it outside a test).
    pub fn try_start(self) -> std::io::Result<Fake> {
        Fake::start_built(self)
    }
}

impl Fake {
    /// A fake with nothing but `ext-foreign-toplevel-list-v1` and one
    /// output, `FAKE-1`, to add to.
    pub fn builder() -> FakeBuilder {
        FakeBuilder {
            workspaces: false,
            wlr: false,
            seats: 0,
            outputs: &["FAKE-1"],
            surfaces: None,
            toplevel_list: true,
            capture: false,
            capture_constraints_first: false,
            capture_red_first: false,
            data_control: DataControl::None,
            output_management: OutputManagement::None,
            mirrors: &[],
            applies_at_frame: false,
        }
    }

    /// A compositor for `strand-surface`: every surface global in `g` and
    /// one output, no toplevel or workspace protocols.
    pub fn compositor(g: SurfaceGlobals) -> Fake {
        Self::builder().toplevel_list(false).surfaces(g).start()
    }

    pub fn start(with_workspaces: bool) -> Fake {
        Self::start_with(with_workspaces, &["FAKE-1"])
    }

    /// A fake with one `wl_output` (and one workspace group) per name.
    pub fn start_with(with_workspaces: bool, outputs: &'static [&'static str]) -> Fake {
        Self::start_opts(with_workspaces, false, outputs)
    }

    /// A fake that also offers `zwlr_foreign_toplevel_management_v1` (v3)
    /// and a seat.
    pub fn start_opts(with_workspaces: bool, wlr: bool, outputs: &'static [&'static str]) -> Fake {
        Self::start_seats(with_workspaces, wlr, usize::from(wlr), outputs)
    }

    /// [`Fake::start_opts`] with `seats` seat globals.
    pub fn start_seats(
        with_workspaces: bool,
        wlr: bool,
        seats: usize,
        outputs: &'static [&'static str],
    ) -> Fake {
        Self::builder()
            .workspaces(with_workspaces)
            .wlr(wlr)
            .seats(seats)
            .outputs(outputs)
            .start()
    }

    fn start_built(b: FakeBuilder) -> std::io::Result<Fake> {
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("wayland-fake");
        let listener = ListeningSocket::bind_absolute(socket.clone())
            .map_err(|e| std::io::Error::other(format!("the fake's socket: {e}")))?;
        let (wake, woken) = std::os::unix::net::UnixStream::pair()?;
        woken.set_nonblocking(true)?;
        wake.set_nonblocking(true)?;
        let commits = Arc::new(Mutex::new(Vec::new()));
        let thread_commits = commits.clone();
        let popup_log = Arc::new(Mutex::new(Vec::new()));
        let thread_popup_log = popup_log.clone();
        let (tx, rx) = mpsc::channel::<Cmd>();
        let stop = Arc::new(AtomicBool::new(false));
        let activated = Arc::new(Mutex::new(Vec::new()));
        let thread_stop = stop.clone();
        let paused = Arc::new(AtomicBool::new(false));
        let thread_paused = paused.clone();
        let thread_activated = activated.clone();
        let wlr_requests = Arc::new(Mutex::new(Vec::new()));
        let thread_wlr_requests = wlr_requests.clone();
        let clients = Arc::new(AtomicUsize::new(0));
        let thread_clients = clients.clone();
        let surfaces = Arc::new(Mutex::new(Vec::new()));
        let thread_surfaces = surfaces.clone();
        let captures = Arc::new(Mutex::new(Vec::new()));
        let thread_captures = captures.clone();
        let activation_log = Arc::new(Mutex::new(Vec::new()));
        let thread_activation_log = activation_log.clone();
        let selection = Arc::new(Mutex::new(None));
        let thread_selection = selection.clone();
        let FakeBuilder {
            workspaces: with_workspaces,
            wlr,
            seats,
            outputs,
            surfaces: surface_globals,
            toplevel_list,
            capture,
            capture_constraints_first,
            capture_red_first,
            data_control,
            output_management,
            mirrors,
            applies_at_frame,
        } = b;
        let thread = std::thread::spawn(move || {
            let mut display = Display::<Server>::new().expect("a wayland-server display");
            let dh = display.handle();
            if toplevel_list {
                dh.create_global::<Server, ExtForeignToplevelListV1, ()>(1, ());
            }
            if with_workspaces {
                dh.create_global::<Server, ExtWorkspaceManagerV1, ()>(1, ());
            }
            if wlr {
                dh.create_global::<Server, ZwlrForeignToplevelManagerV1, ()>(3, ());
            }
            if let Some(g) = &surface_globals {
                surfaces::create_globals(&dh, g);
            }
            if capture {
                capture::create_globals(&dh, surface_globals.is_none());
            }
            data_control::create_globals(&dh, data_control);
            output_management::create_globals(
                &dh,
                output_management,
                surface_globals.as_ref().is_some_and(|g| g.xdg_output),
            );
            let seat_globals = (0..seats)
                .map(|n| Some(dh.create_global::<Server, wl_seat::WlSeat, usize>(1, n)))
                .collect();
            for (i, name) in outputs.iter().enumerate() {
                if !mirrors.contains(name) {
                    dh.create_global::<Server, wl_output::WlOutput, usize>(4, i);
                }
            }
            let mut state = Server {
                activated: thread_activated,
                wlr_requests: thread_wlr_requests,
                output_names: outputs.iter().map(|o| o.to_string()).collect(),
                om: output_management::State::new(
                    output_management,
                    &outputs.iter().map(|o| o.to_string()).collect::<Vec<_>>(),
                    mirrors,
                ),
                seat_globals,
                activation_log: thread_activation_log,
                ..Default::default()
            };
            state.om.at_frame = applies_at_frame;
            state.surf.effect_caps = surface_globals
                .as_ref()
                .and_then(|g| g.background_effect)
                .unwrap_or(0);
            state.surf.globals = surface_globals;
            state.surf.records = thread_surfaces;
            state.surf.log = thread_commits;
            state.surf.popup_log = thread_popup_log;
            state.capture.log = thread_captures;
            state.capture.constraints_first = capture_constraints_first;
            state.capture.red_first = capture_red_first;
            state.dc.log = thread_selection;
            while !thread_stop.load(Ordering::SeqCst) {
                {
                    use std::io::Read;
                    let mut sink = [0u8; 64];
                    while matches!((&woken).read(&mut sink), Ok(n) if n > 0) {}
                }
                while let Ok(cmd) = rx.try_recv() {
                    state.apply(&dh, cmd);
                }
                if let Ok(Some(stream)) = listener.accept() {
                    thread_clients.fetch_add(1, Ordering::SeqCst);
                    if let Err(e) = display
                        .handle()
                        .insert_client(stream, Arc::new(ClientState(thread_clients.clone())))
                    {
                        eprintln!("fake compositor: a client could not connect: {e}");
                    }
                }
                if thread_paused.load(Ordering::SeqCst) {
                    let _ = display.flush_clients();
                    for done in state.syncs.drain(..) {
                        let _ = done.send(());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                if let Err(e) = display.dispatch_clients(&mut state) {
                    eprintln!("fake compositor: dispatch failed: {e}");
                }
                let _ = display.flush_clients();
                // (review round 5) What the commands sent is in the
                // clients' sockets before a sync is answered.
                for done in state.syncs.drain(..) {
                    let _ = done.send(());
                }
                let Ok(poll_fd) = display.backend().poll_fd().try_clone_to_owned() else {
                    continue;
                };
                let mut fds = [
                    PollFd::new(&listener, PollFlags::IN),
                    PollFd::new(&poll_fd, PollFlags::IN),
                    PollFd::new(&woken, PollFlags::IN),
                ];
                let timeout = rustix::event::Timespec {
                    tv_sec: 0,
                    tv_nsec: 10_000_000,
                };
                let _ = rustix::event::poll(&mut fds, Some(&timeout));
            }
        });
        Ok(Fake {
            _dir: dir,
            socket,
            tx,
            stop,
            paused,
            activated,
            wlr_requests,
            clients,
            surfaces,
            captures,
            activation_log,
            selection,
            commits,
            popup_log,
            wake,
            thread: Some(thread),
        })
    }

    /// (m6-service-gaps) What the selection offers and which protocol set
    /// it (`ext`, `wlr`, or `fake` for [`Cmd::SetSelection`]); `None`
    /// when empty.
    pub fn selection(&self) -> Option<Selection> {
        self.selection.lock().ok().and_then(|s| s.clone())
    }

    /// (M5) Every xdg-activation token asked for so far, in order.
    pub fn activation_requests(&self) -> Vec<ActivationRequest> {
        self.activation_log
            .lock()
            .map(|l| l.clone())
            .unwrap_or_default()
    }

    /// Clients connected now.
    pub fn clients(&self) -> usize {
        self.clients.load(Ordering::SeqCst)
    }

    pub fn cmd(&self, c: Cmd) {
        // The fake's thread outlives every `Fake` handle.
        let _ = self.tx.send(c);
        let _ = std::io::Write::write(&mut &self.wake, &[1]);
    }

    /// Returns once the fake has applied every command sent before and
    /// flushed what they sent to the clients (10 s at most): what a
    /// client sends after it is handled after them, and a client woken
    /// after it finds their events in its socket.
    pub fn sync(&self) {
        let (tx, rx) = mpsc::channel();
        self.cmd(Cmd::Sync(tx));
        let _ = rx.recv_timeout(std::time::Duration::from_secs(10));
    }

    /// (outputs-apply) The output managers bound so far, still connected
    /// and stopped ([`ManagerCount`]); all 0 if the fake does not answer
    /// in 10 s.
    pub fn output_managers(&self) -> ManagerCount {
        let (tx, rx) = mpsc::channel();
        self.cmd(Cmd::OutputManagers(tx));
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .unwrap_or_default()
    }

    /// (outputs-frame) The configurations waiting for a frame
    /// ([`FakeBuilder::applies_at_frame`]).
    pub fn held_configurations(&self) -> usize {
        let (tx, rx) = mpsc::channel();
        self.cmd(Cmd::HeldConfigurations(tx));
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .unwrap_or_default()
    }

    /// (eval-surface-leg) Every surface commit so far, in order
    /// ([`CommitRecord`]).
    pub fn commits(&self) -> Vec<CommitRecord> {
        self.commits.lock().map(|c| c.clone()).unwrap_or_default()
    }

    /// (eval-surface-leg) How many surface commits there were so far.
    pub fn commit_count(&self) -> usize {
        self.commits.lock().map_or(0, |c| c.len())
    }

    /// (audit-popup-roles) Every `xdg_popup` role request so far, in
    /// order, surfaces named by their index in [`Fake::surfaces`]:
    /// `popup N on P` (`xdg_surface.get_popup`, `P` its parent's index or
    /// `-` for none), `grab N`, `popup_destroy N` and
    /// `xdg_surface_destroy N` (a popup's `xdg_surface`).
    pub fn popup_log(&self) -> Vec<String> {
        self.popup_log.lock().map(|l| l.clone()).unwrap_or_default()
    }

    /// Every surface created so far, in creation order, as last committed.
    pub fn surfaces(&self) -> Vec<SurfaceRecord> {
        self.surfaces.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// The live layer surfaces with namespace `ns`.
    pub fn layer(&self, ns: &str) -> Vec<SurfaceRecord> {
        self.surfaces()
            .into_iter()
            .filter(|s| !s.destroyed && s.namespace.as_deref() == Some(ns))
            .collect()
    }

    /// (oi-window) The live windows (`xdg_toplevel`s) of app id `app_id`.
    pub fn windows(&self, app_id: &str) -> Vec<SurfaceRecord> {
        self.surfaces()
            .into_iter()
            .filter(|s| {
                !s.destroyed
                    && s.toplevel
                        .as_ref()
                        .is_some_and(|t| t.app_id.as_deref() == Some(app_id))
            })
            .collect()
    }

    /// The live subsurfaces of the live layer surface `ns`.
    pub fn subsurfaces_of(&self, ns: &str) -> Vec<SurfaceRecord> {
        let all = self.surfaces();
        all.iter()
            .filter(|s| {
                !s.destroyed
                    && s.subsurface_of
                        .and_then(|p| all.get(p))
                        .is_some_and(|p| !p.destroyed && p.namespace.as_deref() == Some(ns))
            })
            .cloned()
            .collect()
    }

    /// A connection to it.
    pub fn connect(&self) -> std::os::unix::net::UnixStream {
        std::os::unix::net::UnixStream::connect(&self.socket).expect("the fake's socket")
    }

    /// (eval-surface-leg) [`Fake::connect`], with an error instead of a
    /// panic.
    pub fn try_connect(&self) -> std::io::Result<std::os::unix::net::UnixStream> {
        std::os::unix::net::UnixStream::connect(&self.socket)
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
