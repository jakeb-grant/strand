//! The surface side of the fake: `wl_compositor`, `wl_region`, `wl_shm`,
//! `wl_subcompositor`, `zwlr_layer_shell_v1`, `wp_viewporter`, `wp_single_pixel_buffer_v1`,
//! `wp_alpha_modifier_v1`, `ext_background_effect_v1` and, when asked
//! for, `zxdg_output_manager_v1` and `wp_presentation` (and, in
//! `xdg.rs`, `xdg_wm_base` for popups and windows), enough for the
//! surface manager (`strand-surface`) to map layer surfaces, popups and
//! (oi-window) windows, and recording
//! what each surface committed so tests can check the protocol state the
//! compositor saw (sway 1.9 in CI offers neither the alpha modifier nor
//! the background effect).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use wayland_protocols::ext::background_effect::v1::server::{
    ext_background_effect_manager_v1::{self, ExtBackgroundEffectManagerV1},
    ext_background_effect_surface_v1::{self, ExtBackgroundEffectSurfaceV1},
};
use wayland_protocols::wp::alpha_modifier::v1::server::{
    wp_alpha_modifier_surface_v1::{self, WpAlphaModifierSurfaceV1},
    wp_alpha_modifier_v1::{self, WpAlphaModifierV1},
};
use wayland_protocols::wp::presentation_time::server::{
    wp_presentation::{self, WpPresentation},
    wp_presentation_feedback::{self, WpPresentationFeedback},
};
use wayland_protocols::wp::single_pixel_buffer::v1::server::wp_single_pixel_buffer_manager_v1::{
    self, WpSinglePixelBufferManagerV1,
};
use wayland_protocols::wp::viewporter::server::{
    wp_viewport::{self, WpViewport},
    wp_viewporter::{self, WpViewporter},
};
use wayland_protocols::xdg::shell::server::{
    xdg_popup::{self, XdgPopup},
    xdg_surface,
    xdg_wm_base::{self, XdgWmBase},
};
use wayland_protocols::xdg::xdg_output::zv1::server::{
    zxdg_output_manager_v1::{self, ZxdgOutputManagerV1},
    zxdg_output_v1::{self, ZxdgOutputV1},
};
use wayland_protocols_wlr::layer_shell::v1::server::{
    zwlr_layer_shell_v1::{self, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
};
use wayland_server::backend::ObjectId;
use wayland_server::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_region, wl_shm, wl_shm_pool, wl_subcompositor,
    wl_subsurface, wl_surface,
};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use crate::Server;

/// Which surface globals the fake offers (all but the core ones are
/// optional, as on real compositors).
#[derive(Clone, Debug)]
pub struct SurfaceGlobals {
    /// `wp_viewporter`.
    pub viewporter: bool,
    /// `wp_single_pixel_buffer_manager_v1`.
    pub single_pixel_buffer: bool,
    /// `wp_alpha_modifier_v1`.
    pub alpha_modifier: bool,
    /// `ext_background_effect_manager_v1`, with the capability flags it
    /// sends on bind (1: blur); `None` does not offer it.
    pub background_effect: Option<u32>,
    /// Each output's size in pixels (scale 1), by the order of `outputs`.
    pub output_size: (u32, u32),
    /// (M4) `zxdg_output_manager_v1` (v3), giving each output its logical
    /// size (`output_size`) at (0, 0), so the manager can place layer
    /// surfaces (`origin.rs`). Off by default: a fake without it keeps
    /// the outputs' logical size unknown, as the other tests expect.
    pub xdg_output: bool,
    /// (m4-audit) `wp_presentation` (v1, `CLOCK_MONOTONIC`), each
    /// commit's feedback `presented` at the commit. Off by default: with
    /// it the manager asks for no frame callback while nothing animates
    /// and waits on the feedback instead, which the other tests do not
    /// expect.
    pub presentation: bool,
    /// (M5) `xdg_activation_v1`: tokens asked for are recorded
    /// ([`crate::Fake::activation_requests`]) and answered.
    pub activation: bool,
    /// (M5) The seats offer a pointer too ([`crate::Cmd::Click`]). Off by
    /// default: the manager then sets a cursor on every enter, which the
    /// other tests do not expect.
    pub pointer: bool,
    /// (eval-surface-leg) Refreshes come only with [`crate::Cmd::Vblank`]:
    /// every frame callback and presentation feedback committed waits for
    /// the next one, as a compositor's wait for its next refresh, and each
    /// commit is logged with the refresh that showed it
    /// ([`crate::Fake::commits`]). Off by default: callbacks are done and
    /// feedback presented at each commit.
    pub vblank: bool,
    /// (oi-window) A window's first configure waits for a
    /// [`crate::Cmd::ConfigureWindow`] naming its app id (sent before or
    /// after its first commit), as the eval surface leg's stand-in
    /// compositor decides it. Off by default: a window with none is
    /// configured on its first commit as a floating compositor does
    /// ([`crate::WindowConfigure::default`]).
    pub window_configure_on_cmd: bool,
}

impl Default for SurfaceGlobals {
    /// Every protocol, with blur.
    fn default() -> Self {
        SurfaceGlobals {
            viewporter: true,
            single_pixel_buffer: true,
            alpha_modifier: true,
            background_effect: Some(1),
            output_size: (1920, 1080),
            xdg_output: false,
            presentation: false,
            activation: true,
            pointer: false,
            vblank: false,
            window_configure_on_cmd: false,
        }
    }
}

/// One step of a `wl_region`: `add` (true) or `subtract` a rectangle.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct RegionOp {
    pub add: bool,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// A region as the client built it (`add`/`subtract` in order).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Region(pub Vec<RegionOp>);

impl Region {
    /// True if the pixel at `(x, y)` (its top-left corner) is inside.
    pub fn contains(&self, x: i32, y: i32) -> bool {
        let mut inside = false;
        for op in &self.0 {
            if x >= op.x && y >= op.y && x < op.x + op.w && y < op.y + op.h {
                inside = op.add;
            }
        }
        inside
    }

    /// Pixels inside, counted over the bounds of its `add`s.
    pub fn area(&self) -> u64 {
        let adds = self.0.iter().filter(|o| o.add);
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for o in adds {
            x0 = x0.min(o.x);
            y0 = y0.min(o.y);
            x1 = x1.max(o.x + o.w);
            y1 = y1.max(o.y + o.h);
        }
        let mut n = 0;
        for y in y0..y1.max(y0) {
            for x in x0..x1.max(x0) {
                n += u64::from(self.contains(x, y));
            }
        }
        n
    }
}

/// What a committed buffer was.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BufferKind {
    /// A `wl_shm` buffer of this size.
    Shm { width: i32, height: i32 },
    /// A `wp_single_pixel_buffer_v1` buffer: red, green, blue and alpha,
    /// premultiplied, each of `u32::MAX`.
    SinglePixel([u32; 4]),
}

/// One surface as the fake last saw it committed.
#[derive(Clone, Debug, Default)]
pub struct SurfaceRecord {
    /// The layer surface's namespace (`None`: not a layer surface).
    pub namespace: Option<String>,
    /// Its layer (`zwlr_layer_shell_v1.layer`).
    pub layer: Option<u32>,
    /// The size it was last configured at.
    pub configured: Option<(u32, u32)>,
    /// The buffer of its last commit that attached one (`None`: none
    /// yet, or detached).
    pub buffer: Option<BufferKind>,
    /// The viewport's destination, as of the last commit.
    pub viewport: Option<(i32, i32)>,
    /// The input region as of the last commit (`None`: the whole
    /// surface).
    pub input: Option<Region>,
    /// (eval-surface-leg) The opaque region as of the last commit
    /// (`None`: none).
    pub opaque: Option<Region>,
    /// (eval-surface-leg) The buffer scale as of the last commit (1
    /// until one is set).
    pub buffer_scale: i32,
    /// Each `set_input_region` request as it came, before the commit
    /// that applies it (`None`: the whole surface).
    pub input_requests: Vec<Option<Region>>,
    /// The blur region as of the last commit (`None`: no blur).
    pub blur: Option<Region>,
    /// Each commit that carried a `set_blur_region`, with what it set
    /// (`None`: the effect removed).
    pub blur_sets: Vec<Option<Region>>,
    /// The alpha multiplier as of the last commit.
    pub alpha: Option<u32>,
    /// Each commit that carried a `set_multiplier`, with its value.
    pub alpha_sets: Vec<u32>,
    /// A layer surface's margins (top, right, bottom, left) as of the
    /// last commit.
    pub margin: Option<[i32; 4]>,
    /// (centred-surface) A layer surface's layer-shell requests and
    /// configures in order: `size W H`, `anchor BITS`, `margin T R B L`,
    /// `zone Z` as each request came, `configure WxH` as each was sent.
    pub layer_log: Vec<String>,
    /// (final-review) Each `set_keyboard_interactivity` as it came.
    pub keyboard_asks: Vec<u32>,
    /// Each commit that changed the viewport's destination, with what
    /// it set (`None`: unset).
    pub viewport_sets: Vec<Option<(i32, i32)>>,
    /// Commits so far, with and without a buffer.
    pub commits: usize,
    /// Commits that attached a buffer.
    pub buffer_commits: usize,
    /// The client destroyed it.
    pub destroyed: bool,
    /// A subsurface: its parent's index in [`crate::Fake::surfaces`].
    pub subsurface_of: Option<usize>,
    /// A subsurface's position in its parent, as of the parent's last
    /// commit.
    pub position: (i32, i32),
    /// A subsurface placed directly below its parent (`place_below`
    /// with the parent).
    pub below_parent: bool,
    /// (oi-window) Its `xdg_toplevel` role: what it asked and was told.
    pub toplevel: Option<crate::xdg::ToplevelRecord>,
}

/// (eval-surface-leg) One `wl_surface.commit`, as the compositor took
/// it ([`crate::Fake::commits`]): what it attached and damaged, the
/// state the surface holds after it, and, with [`SurfaceGlobals::vblank`],
/// the refresh that showed it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommitRecord {
    /// The surface, by its index in [`crate::Fake::surfaces`].
    pub surface: usize,
    /// The buffer this commit attached (`Some(None)`: it detached the
    /// buffer; `None`: it attached nothing, a bare commit).
    pub buffer: Option<Option<BufferKind>>,
    /// The buffer scale after it.
    pub buffer_scale: i32,
    /// The viewport destination after it.
    pub viewport: Option<(i32, i32)>,
    /// `damage_buffer` rectangles (buffer pixels), this commit's.
    pub damage: Vec<(i32, i32, i32, i32)>,
    /// `wl_surface.damage` rectangles (surface coordinates), this
    /// commit's.
    pub surface_damage: Vec<(i32, i32, i32, i32)>,
    /// The opaque region after it (`None`: none).
    pub opaque: Option<Region>,
    /// The input region after it (`None`: the whole surface).
    pub input: Option<Region>,
    /// The blur region after it (`None`: no blur).
    pub blur: Option<Region>,
    /// The alpha multiplier after it.
    pub alpha: Option<u32>,
    /// (eval-rules-6) A layer surface's margins (top, right, bottom,
    /// left) after it.
    pub margin: Option<[i32; 4]>,
    /// Frame callbacks it asked for.
    pub frames: usize,
    /// It asked for presentation feedback.
    pub feedback: bool,
    /// The [`crate::Cmd::Vblank`] (its `seq`) that showed it; `None`
    /// until one came (or without [`SurfaceGlobals::vblank`]).
    pub vblank: Option<u64>,
    /// Another commit of the same surface attached a buffer before that
    /// refresh: this commit's buffer was never shown (its feedback is
    /// `discarded`).
    pub superseded: bool,
}

/// What a surface has pending until its next commit.
#[derive(Default)]
struct Pending {
    buffer: Option<Option<wl_buffer::WlBuffer>>,
    viewport: Option<Option<(i32, i32)>>,
    input: Option<Option<Region>>,
    opaque: Option<Option<Region>>,
    buffer_scale: Option<i32>,
    damage: Vec<(i32, i32, i32, i32)>,
    surface_damage: Vec<(i32, i32, i32, i32)>,
    blur: Option<Option<Region>>,
    alpha: Option<u32>,
    frames: Vec<wl_callback::WlCallback>,
    feedbacks: Vec<WpPresentationFeedback>,
    /// (oi-window) `xdg_surface.set_window_geometry`.
    geometry: Option<(i32, i32, i32, i32)>,
}

/// A layer surface's requested state.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct LayerRequest {
    size: (u32, u32),
    anchor: u32,
    margin: [i32; 4],
}

struct Live {
    /// Index into the records (creation order).
    index: usize,
    /// The surface itself (keyboard focus names it).
    wl: wl_surface::WlSurface,
    /// Its `xdg_popup` role, if it has one.
    popup: Option<crate::xdg::PopupState>,
    /// (oi-window) Its `xdg_toplevel` role, if it has one.
    toplevel: Option<crate::xdg::ToplevelLive>,
    pending: Pending,
    /// The buffer on screen, released when another replaces it.
    current: Option<wl_buffer::WlBuffer>,
    layer: Option<ZwlrLayerSurfaceV1>,
    layer_request: LayerRequest,
    /// The request last configured (`None`: not configured yet).
    layer_configured: Option<LayerRequest>,
    serial: u32,
    /// A subsurface's parent, and the position it set for the parent's
    /// next commit.
    sub_parent: Option<ObjectId>,
    pending_position: Option<(i32, i32)>,
    /// (audit-fake-strict) The `xdg_wm_base` its `xdg_surface` came
    /// from, which xdg-shell's popup errors are posted on.
    wm_base: Option<XdgWmBase>,
    /// (audit-fake-strict) Its `xdg_surface` acked a configure.
    xdg_acked: bool,
    /// (audit-fake-strict) Its layer surface acked a configure.
    layer_acked: bool,
}

/// The surface state of the fake.
#[derive(Default)]
pub(crate) struct Surfaces {
    pub(crate) globals: Option<SurfaceGlobals>,
    live: HashMap<ObjectId, Live>,
    /// Shared with [`crate::Fake`]: every surface ever created.
    pub(crate) records: Arc<Mutex<Vec<SurfaceRecord>>>,
    effect_managers: Vec<ExtBackgroundEffectManagerV1>,
    /// The blur capability flags sent now.
    pub(crate) effect_caps: u32,
    /// (m4-audit) Frame callbacks are held, not done: a compositor that
    /// loses them (an output being re-enabled, an occluded surface).
    hold_frames: bool,
    held_frames: Vec<wl_callback::WlCallback>,
    /// (m4-audit) The same for presentation feedback.
    hold_feedback: bool,
    held_feedback: Vec<WpPresentationFeedback>,
    /// (eval-surface-leg) Every commit, in order ([`CommitRecord`]).
    pub(crate) log: Arc<Mutex<Vec<CommitRecord>>>,
    /// (audit-popup-roles) Every popup role request, in order
    /// ([`crate::Fake::popup_log`]).
    pub(crate) popup_log: Arc<Mutex<Vec<String>>>,
    /// With [`SurfaceGlobals::vblank`]: the frame callbacks and the
    /// feedback (with the index of its commit in `log`) waiting for the
    /// next refresh, and the commits since the last one.
    vblank_frames: Vec<wl_callback::WlCallback>,
    vblank_feedback: Vec<(usize, WpPresentationFeedback)>,
    unshown: Vec<usize>,
    /// (oi-window) The last [`crate::Cmd::ConfigureWindow`] for each app
    /// id: what a window of it is told (its first configure too).
    window_configures: HashMap<String, crate::xdg::WindowConfigure>,
    /// (audit-fake-strict) Each seat's grabbing popups, bottom first:
    /// their surfaces and roles.
    grabs: HashMap<ObjectId, Vec<(ObjectId, XdgPopup)>>,
}

impl Surfaces {
    /// Holds frame callbacks from now on, or does the held ones (late)
    /// and stops holding.
    pub(crate) fn hold_frames(&mut self, on: bool) {
        self.hold_frames = on;
        if !on {
            for cb in std::mem::take(&mut self.held_frames) {
                if cb.is_alive() {
                    cb.done(0);
                }
            }
        }
    }

    /// Holds presentation feedback from now on, or presents the held
    /// feedback (late) and stops holding.
    pub(crate) fn hold_feedback(&mut self, on: bool) {
        self.hold_feedback = on;
        if !on {
            for f in std::mem::take(&mut self.held_feedback) {
                present(&f);
            }
        }
    }

    pub(crate) fn record(&self, surface: &ObjectId, f: impl FnOnce(&mut SurfaceRecord)) {
        let Some(live) = self.live.get(surface) else {
            return;
        };
        if let Ok(mut r) = self.records.lock()
            && let Some(rec) = r.get_mut(live.index)
        {
            f(rec);
        }
    }

    /// (audit-popup-roles) Logs `what` about the popup on `surface`
    /// (its index given) and, for `get_popup`, its parent's.
    pub(crate) fn log_popup(
        &self,
        surface: &ObjectId,
        parent: Option<&ObjectId>,
        what: impl FnOnce(usize, Option<usize>) -> String,
    ) {
        let Some(index) = self.live.get(surface).map(|l| l.index) else {
            return;
        };
        let parent = parent.and_then(|p| self.live.get(p)).map(|l| l.index);
        if let Ok(mut log) = self.popup_log.lock() {
            log.push(what(index, parent));
        }
    }

    /// (audit-fake-strict) `surface` got its `xdg_surface` from `base`.
    pub(crate) fn set_wm_base(&mut self, surface: &ObjectId, base: XdgWmBase) {
        if let Some(l) = self.live.get_mut(surface) {
            l.wm_base = Some(base);
        }
    }

    /// (audit-fake-strict) `surface`'s `xdg_surface` acked a configure.
    pub(crate) fn xdg_acked(&mut self, surface: &ObjectId) {
        if let Some(l) = self.live.get_mut(surface) {
            l.xdg_acked = true;
        }
    }

    /// (audit-fake-strict) Posts xdg_wm_base's `not_the_topmost_popup`
    /// for `surface`'s client.
    fn not_topmost(&self, surface: &ObjectId, what: String) {
        if let Some(base) = self.live.get(surface).and_then(|l| l.wm_base.as_ref()) {
            base.post_error(xdg_wm_base::Error::NotTheTopmostPopup, what);
        }
    }

    /// (audit-fake-strict) The popup on `surface` is destroyed: an error
    /// if a popup on it is still there (xdg-shell destroys popups
    /// topmost first).
    pub(crate) fn popup_destroyed(&self, surface: &ObjectId) {
        let child = self.live.values().find(|l| {
            l.popup
                .as_ref()
                .is_some_and(|p| p.popup.is_alive() && p.parent.as_ref() == Some(surface))
        });
        if let Some(child) = child {
            let index = self.live.get(surface).map_or(0, |l| l.index);
            let what = format!("popup {index} destroyed before its child {}", child.index);
            self.not_topmost(surface, what);
        }
    }

    /// (audit-fake-strict) The popup on `surface` grabs `seat`: an error
    /// once it is mapped (`invalid_grab`), or unless its parent is the
    /// seat's topmost grabbing popup while there is one.
    pub(crate) fn popup_grab(&mut self, surface: &ObjectId, seat: ObjectId) {
        let Some(live) = self.live.get(surface) else {
            return;
        };
        let Some(p) = live.popup.as_ref() else {
            return;
        };
        if live.current.is_some() {
            p.popup.post_error(
                xdg_popup::Error::InvalidGrab,
                "a grab after the popup mapped",
            );
            return;
        }
        let (parent, popup, index) = (p.parent.clone(), p.popup.clone(), live.index);
        let stack = self.grabs.entry(seat.clone()).or_default();
        stack.retain(|(_, p)| p.is_alive());
        let top = stack.last().map(|(s, _)| s.clone());
        if let Some(top) = top
            && Some(&top) != parent.as_ref()
        {
            let top = self.live.get(&top).map_or(0, |l| l.index);
            self.not_topmost(
                surface,
                format!("popup {index} grabs over {top}, not on it"),
            );
            return;
        }
        if let Some(stack) = self.grabs.get_mut(&seat) {
            stack.push((surface.clone(), popup));
        }
    }

    /// The surface of the topmost popup with a grab.
    pub(crate) fn topmost_grab(&self) -> Option<wl_surface::WlSurface> {
        let (surface, _) = self
            .grabs
            .values()
            .flat_map(|stack| stack.iter().rev())
            .find(|(_, p)| p.is_alive())?;
        self.live.get(surface).map(|l| l.wl.clone())
    }

    /// Whether `surface` has an `xdg_popup` role.
    pub(crate) fn is_popup(&self, surface: &ObjectId) -> bool {
        self.live.get(surface).is_some_and(|l| l.popup.is_some())
    }

    /// Gives `surface` its `xdg_popup` role.
    pub(crate) fn set_popup(&mut self, surface: &ObjectId, popup: crate::xdg::PopupState) {
        if let Some(l) = self.live.get_mut(surface) {
            l.popup = Some(popup);
        }
    }

    /// (oi-window) Gives `surface` its `xdg_toplevel` role.
    pub(crate) fn set_toplevel(&mut self, surface: &ObjectId, toplevel: crate::xdg::ToplevelLive) {
        if let Some(l) = self.live.get_mut(surface) {
            l.toplevel = Some(toplevel);
        }
        self.record(surface, |r| r.toplevel = Some(Default::default()));
    }

    /// (oi-window) `surface`'s toplevel role destroyed (the surface
    /// stays, its record kept). The last window of its app id gone, the
    /// configure kept for it is forgotten: one of that app id made again
    /// starts afresh.
    pub(crate) fn drop_toplevel(&mut self, surface: &ObjectId) {
        if self.live.get(surface).is_none_or(|l| l.toplevel.is_none()) {
            return;
        }
        let app_id = self.app_id_of(surface);
        if let Some(l) = self.live.get_mut(surface) {
            l.toplevel = None;
        }
        if let Some(a) = app_id
            && self.windows_of(&a, false).is_empty()
        {
            self.window_configures.remove(&a);
        }
    }

    /// (oi-window) Records something of `surface`'s toplevel.
    pub(crate) fn toplevel_record(
        &self,
        surface: &ObjectId,
        f: impl FnOnce(&mut crate::xdg::ToplevelRecord),
    ) {
        self.record(surface, |r| {
            if let Some(t) = r.toplevel.as_mut() {
                f(t);
            }
        });
    }

    /// (oi-window) `surface`'s window geometry, for its next commit.
    pub(crate) fn set_geometry(&mut self, surface: &ObjectId, g: (i32, i32, i32, i32)) {
        if let Some(l) = self.live.get_mut(surface) {
            l.pending.geometry = Some(g);
        }
    }

    /// (oi-window) The app id window `surface` last set.
    fn app_id_of(&self, surface: &ObjectId) -> Option<String> {
        let live = self.live.get(surface)?;
        let records = self.records.lock().ok()?;
        records.get(live.index)?.toplevel.as_ref()?.app_id.clone()
    }

    /// (oi-window) The live windows of app id `app_id` (`committed`:
    /// only those whose first commit came).
    fn windows_of(&self, app_id: &str, committed: bool) -> Vec<ObjectId> {
        self.live
            .iter()
            .filter(|(_, l)| {
                l.toplevel
                    .as_ref()
                    .is_some_and(|t| t.committed || !committed)
            })
            .map(|(id, _)| id.clone())
            .filter(|id| self.app_id_of(id).as_deref() == Some(app_id))
            .collect()
    }

    /// (oi-window) Configures every live window of app id `app_id` as `c`
    /// says, now if its first commit came (else at it), and keeps `c` for
    /// the windows of that app id to come.
    pub(crate) fn configure_window(&mut self, app_id: &str, c: crate::xdg::WindowConfigure) {
        self.window_configures.insert(app_id.to_string(), c);
        for id in self.windows_of(app_id, true) {
            self.send_window_configure(&id, c);
        }
    }

    /// (oi-window) The compositor's close of every live window of app id
    /// `app_id`.
    pub(crate) fn close_window(&mut self, app_id: &str) {
        for id in self.windows_of(app_id, false) {
            let closed = self
                .live
                .get(&id)
                .and_then(|l| l.toplevel.as_ref())
                .filter(|t| t.toplevel.is_alive())
                .map(|t| t.toplevel.close())
                .is_some();
            if closed {
                self.toplevel_record(&id, |r| r.closed += 1);
            }
        }
    }

    /// (oi-window) Sends `c` to window `surface` as a new configure, and
    /// records it.
    fn send_window_configure(&mut self, surface: &ObjectId, c: crate::xdg::WindowConfigure) {
        let Some(l) = self.live.get_mut(surface) else {
            return;
        };
        let Some(t) = l.toplevel.as_mut() else {
            return;
        };
        l.serial += 1;
        let serial = l.serial;
        t.configure(&c, serial);
        self.record(surface, |r| {
            r.configured = Some((c.size.0, c.size.1));
            if let Some(t) = r.toplevel.as_mut() {
                t.configures.push((serial, c));
            }
        });
    }

    /// `surface`'s popup repositioned at `size` (`xdg_popup.reposition`
    /// with `token`), configured again at it if it was configured.
    pub(crate) fn reposition_popup(&mut self, surface: &ObjectId, token: u32, size: (i32, i32)) {
        let Some(l) = self.live.get_mut(surface) else {
            return;
        };
        let Some(p) = l.popup.as_mut() else {
            return;
        };
        if p.reposition(token, size, l.serial + 1) {
            l.serial += 1;
        }
    }

    /// Configures every layer surface again, at the size it has.
    pub(crate) fn configure_layers(&mut self) {
        let Ok(records) = self.records.lock() else {
            return;
        };
        for live in self.live.values_mut() {
            let size = records.get(live.index).and_then(|r| r.configured);
            if let (Some(layer), Some((w, h))) = (&live.layer, size) {
                live.serial += 1;
                layer.configure(live.serial, w, h);
            }
        }
    }

    /// The live layer surface with `namespace`, if any.
    pub(crate) fn layer_surface(&self, namespace: &str) -> Option<wl_surface::WlSurface> {
        let records = self.records.lock().ok()?;
        self.live
            .values()
            .filter(|l| l.layer.is_some())
            .find(|l| {
                records
                    .get(l.index)
                    .is_some_and(|r| r.namespace.as_deref() == Some(namespace))
            })
            .map(|l| l.wl.clone())
    }

    /// (M5) The layer namespace of the live surface `wl` (`""`: not a
    /// layer surface).
    pub(crate) fn namespace_of(&self, wl: &wl_surface::WlSurface) -> Option<String> {
        let live = self.live.get(&wl.id())?;
        let records = self.records.lock().ok()?;
        Some(
            records
                .get(live.index)
                .and_then(|r| r.namespace.clone())
                .unwrap_or_default(),
        )
    }

    /// Sends new capability flags to every bound effect manager.
    pub(crate) fn set_effect_caps(&mut self, flags: u32) {
        self.effect_caps = flags;
        for m in &self.effect_managers {
            m.capabilities(ext_background_effect_manager_v1::Capability::from_bits_truncate(flags));
        }
    }

    fn output_size(&self) -> (u32, u32) {
        self.globals
            .as_ref()
            .map_or((1920, 1080), |g| g.output_size)
    }

    fn commit(&mut self, surface: &ObjectId) {
        // Its subsurfaces' positions take effect with it.
        let moved: Vec<(usize, (i32, i32))> = self
            .live
            .values_mut()
            .filter(|l| l.sub_parent.as_ref() == Some(surface))
            .filter_map(|l| l.pending_position.take().map(|p| (l.index, p)))
            .collect();
        if let Ok(mut r) = self.records.lock() {
            for (i, p) in moved {
                if let Some(rec) = r.get_mut(i) {
                    rec.position = p;
                }
            }
        }
        let (w, h) = self.output_size();
        // (oi-window) A window's first commit is answered with its first
        // configure: the one kept for its app id, else (unless that must
        // wait for one) a floating compositor's.
        let first = match self.live.get_mut(surface).and_then(|l| l.toplevel.as_mut()) {
            Some(t) if !t.committed => {
                t.committed = true;
                true
            }
            _ => false,
        };
        if first {
            let wait = self
                .globals
                .as_ref()
                .is_some_and(|g| g.window_configure_on_cmd);
            let kept = self
                .app_id_of(surface)
                .and_then(|a| self.window_configures.get(&a).copied());
            match kept {
                Some(c) => self.send_window_configure(surface, c),
                None if !wait => {
                    self.send_window_configure(surface, crate::xdg::WindowConfigure::default())
                }
                None => {}
            }
        }
        let Some(live) = self.live.get_mut(surface) else {
            return;
        };
        let pending = std::mem::take(&mut live.pending);
        if let Some(Some(buffer)) = &pending.buffer {
            let scale = pending.buffer_scale.unwrap_or_else(|| {
                self.records
                    .lock()
                    .ok()
                    .and_then(|r| r.get(live.index).map(|r| r.buffer_scale))
                    .unwrap_or(1)
            });
            if !may_attach(live, buffer, scale) {
                return;
            }
        }
        let mut attached = None;
        if let Some(buffer) = pending.buffer {
            if let Some(old) = live.current.take()
                && Some(&old) != buffer.as_ref()
                && old.is_alive()
            {
                old.release();
            }
            attached = Some(
                buffer
                    .as_ref()
                    .and_then(|b| b.data::<BufferKind>().copied()),
            );
            live.current = buffer;
        }
        // A layer surface is configured on its first commit and whenever
        // what it asks for changed.
        let mut configure = None;
        if let Some(layer) = &live.layer
            && live.layer_configured != Some(live.layer_request)
        {
            let r = live.layer_request;
            let stretch = |size: u32, lo: bool, hi: bool, out: u32, m: i32, n: i32| {
                if size == 0 && lo && hi {
                    (out as i32 - m - n).max(1) as u32
                } else {
                    size
                }
            };
            let a = r.anchor;
            let (top, bottom, left, right) = (a & 1 != 0, a & 2 != 0, a & 4 != 0, a & 8 != 0);
            let cw = stretch(r.size.0, left, right, w, r.margin[3], r.margin[1]);
            let ch = stretch(r.size.1, top, bottom, h, r.margin[0], r.margin[2]);
            live.serial += 1;
            layer.configure(live.serial, cw, ch);
            live.layer_configured = Some(r);
            configure = Some((cw, ch));
            let index = live.index;
            if let Ok(mut recs) = self.records.lock()
                && let Some(rec) = recs.get_mut(index)
            {
                rec.layer_log.push(format!("configure {cw}x{ch}"));
            }
        }
        if let Some(p) = live.popup.as_mut()
            && !p.configured
        {
            live.serial += 1;
            p.configure(live.serial);
        }
        let index = live.index;
        let margin = live.layer.as_ref().map(|_| live.layer_request.margin);
        let vblank = self.globals.as_ref().is_some_and(|g| g.vblank);
        let log_index = self.log.lock().map_or(0, |l| l.len());
        let (frames, feedback) = (pending.frames.len(), !pending.feedbacks.is_empty());
        if vblank {
            // Shown at the next refresh: its callbacks and feedback wait.
            self.vblank_frames.extend(pending.frames);
            self.vblank_feedback
                .extend(pending.feedbacks.into_iter().map(|f| (log_index, f)));
            self.unshown.push(log_index);
        } else {
            if self.hold_frames {
                self.held_frames.extend(pending.frames);
            } else {
                for cb in pending.frames {
                    cb.done(0);
                }
            }
            if self.hold_feedback {
                self.held_feedback.extend(pending.feedbacks);
            } else {
                for f in &pending.feedbacks {
                    present(f);
                }
            }
        }
        let mut logged = None;
        if let Ok(mut r) = self.records.lock()
            && let Some(rec) = r.get_mut(index)
        {
            rec.commits += 1;
            if let Some(b) = attached {
                rec.buffer = b;
                if b.is_some() {
                    rec.buffer_commits += 1;
                }
            }
            if let Some(v) = pending.viewport {
                if rec.viewport != v {
                    rec.viewport_sets.push(v);
                }
                rec.viewport = v;
            }
            if margin.is_some() {
                rec.margin = margin;
            }
            if let Some(i) = pending.input {
                rec.input = i;
            }
            if let Some(b) = pending.blur {
                rec.blur = b.clone();
                rec.blur_sets.push(b);
            }
            if let Some(a) = pending.alpha {
                rec.alpha = Some(a);
                rec.alpha_sets.push(a);
            }
            if let Some(c) = configure {
                rec.configured = Some(c);
            }
            if let Some(o) = pending.opaque {
                rec.opaque = o;
            }
            if let Some(b) = pending.buffer_scale {
                rec.buffer_scale = b;
            }
            if let (Some(g), Some(t)) = (pending.geometry, rec.toplevel.as_mut()) {
                t.geometry = Some(g);
            }
            logged = Some(CommitRecord {
                surface: index,
                buffer: attached,
                buffer_scale: rec.buffer_scale,
                viewport: rec.viewport,
                damage: pending.damage,
                surface_damage: pending.surface_damage,
                opaque: rec.opaque.clone(),
                input: rec.input.clone(),
                blur: rec.blur.clone(),
                alpha: rec.alpha,
                margin: rec.margin,
                frames,
                feedback,
                vblank: None,
                superseded: false,
            });
        }
        if let (Some(c), Ok(mut log)) = (logged, self.log.lock()) {
            log.push(c);
        }
    }

    /// (eval-surface-leg) A refresh at `time` (on the presentation
    /// clock), the `seq`th: every commit since the last one is shown by
    /// it, but a buffer another commit of its surface replaced before it
    /// (superseded, its feedback `discarded`); the frame callbacks are
    /// done and the rest of the feedback is `presented` at `time`, with
    /// `refresh` as the output's period.
    pub(crate) fn vblank(
        &mut self,
        time: std::time::Duration,
        refresh: std::time::Duration,
        seq: u64,
    ) {
        let unshown = std::mem::take(&mut self.unshown);
        let mut superseded = std::collections::HashSet::new();
        if let Ok(mut log) = self.log.lock() {
            // The last buffer each surface attached before this refresh
            // is the one shown.
            let mut last: HashMap<usize, usize> = HashMap::new();
            for &i in &unshown {
                if let Some(c) = log.get(i)
                    && c.buffer.is_some()
                    && let Some(old) = last.insert(c.surface, i)
                {
                    superseded.insert(old);
                }
            }
            for &i in &unshown {
                if let Some(c) = log.get_mut(i) {
                    c.vblank = Some(seq);
                    c.superseded = superseded.contains(&i);
                }
            }
        }
        let ms = u32::try_from(time.as_millis() % (1 << 32)).unwrap_or(0);
        for cb in std::mem::take(&mut self.vblank_frames) {
            if cb.is_alive() {
                cb.done(ms);
            }
        }
        for (i, f) in std::mem::take(&mut self.vblank_feedback) {
            if !f.is_alive() {
                continue;
            }
            if superseded.contains(&i) {
                f.discarded();
            } else {
                present_at(&f, time, refresh, seq);
            }
        }
    }
}

/// (audit-fake-strict) Whether `live` may commit `buffer` at buffer
/// scale `scale`. If not, the error a compositor answers with is posted
/// (the client is disconnected): an xdg surface's or a layer surface's
/// buffer before its first `ack_configure` (xdg-shell's
/// `unconfigured_buffer`; layer-shell names no code, and
/// `invalid_surface_state` is the nearest), or a buffer whose size is
/// not a multiple of its scale (`wl_surface.invalid_size`).
fn may_attach(live: &Live, buffer: &wl_buffer::WlBuffer, scale: i32) -> bool {
    let xdg = (live.popup.as_ref().map(|p| &p.xdg_surface))
        .or(live.toplevel.as_ref().map(|t| &t.xdg_surface));
    if let Some(x) = xdg
        && !live.xdg_acked
    {
        x.post_error(
            xdg_surface::Error::UnconfiguredBuffer,
            "a buffer attached before the first ack_configure",
        );
        return false;
    }
    if let Some(l) = &live.layer
        && !live.layer_acked
    {
        l.post_error(
            zwlr_layer_surface_v1::Error::InvalidSurfaceState,
            "a buffer attached before the first ack_configure",
        );
        return false;
    }
    let size = match buffer.data::<BufferKind>() {
        Some(BufferKind::Shm { width, height }) => (*width, *height),
        Some(BufferKind::SinglePixel(_)) => (1, 1),
        None => return true,
    };
    if scale > 0 && (size.0 % scale != 0 || size.1 % scale != 0) {
        live.wl.post_error(
            wl_surface::Error::InvalidSize,
            format!("a {}x{} buffer at scale {scale}", size.0, size.1),
        );
        return false;
    }
    true
}

fn region_of(r: Option<&wl_region::WlRegion>) -> Option<Region> {
    r.and_then(|r| r.data::<Mutex<Region>>())
        .and_then(|m| m.lock().ok().map(|g| g.clone()))
}

// ---- wl_compositor, wl_surface, wl_region, wl_callback ----------------------

impl GlobalDispatch<wl_compositor::WlCompositor, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_compositor::WlCompositor>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &wl_compositor::WlCompositor,
        request: wl_compositor::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_compositor::Request::CreateSurface { id } => {
                let s = init.init(id, ());
                let index = match state.surf.records.lock() {
                    Ok(mut r) => {
                        r.push(SurfaceRecord {
                            buffer_scale: 1,
                            ..SurfaceRecord::default()
                        });
                        r.len() - 1
                    }
                    Err(_) => return,
                };
                state.surf.live.insert(
                    s.id(),
                    Live {
                        index,
                        wl: s.clone(),
                        popup: None,
                        toplevel: None,
                        pending: Pending::default(),
                        current: None,
                        layer: None,
                        layer_request: LayerRequest::default(),
                        layer_configured: None,
                        serial: 0,
                        sub_parent: None,
                        pending_position: None,
                        wm_base: None,
                        xdg_acked: false,
                        layer_acked: false,
                    },
                );
            }
            wl_compositor::Request::CreateRegion { id } => {
                init.init(id, Mutex::new(Region::default()));
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        surface: &wl_surface::WlSurface,
        request: wl_surface::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let id = surface.id();
        match request {
            wl_surface::Request::Attach { buffer, .. } => {
                if let Some(l) = state.surf.live.get_mut(&id) {
                    l.pending.buffer = Some(buffer);
                }
            }
            wl_surface::Request::Frame { callback } => {
                let cb = init.init(callback, ());
                if let Some(l) = state.surf.live.get_mut(&id) {
                    l.pending.frames.push(cb);
                }
            }
            wl_surface::Request::SetInputRegion { region } => {
                let input = region_of(region.as_ref());
                state
                    .surf
                    .record(&id, |r| r.input_requests.push(input.clone()));
                if let Some(l) = state.surf.live.get_mut(&id) {
                    l.pending.input = Some(input);
                }
            }
            wl_surface::Request::SetOpaqueRegion { region } => {
                if let Some(l) = state.surf.live.get_mut(&id) {
                    l.pending.opaque = Some(region_of(region.as_ref()));
                }
            }
            wl_surface::Request::SetBufferScale { scale } => {
                if let Some(l) = state.surf.live.get_mut(&id) {
                    l.pending.buffer_scale = Some(scale);
                }
            }
            wl_surface::Request::Damage {
                x,
                y,
                width,
                height,
            } => {
                if let Some(l) = state.surf.live.get_mut(&id) {
                    l.pending.surface_damage.push((x, y, width, height));
                }
            }
            wl_surface::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                if let Some(l) = state.surf.live.get_mut(&id) {
                    l.pending.damage.push((x, y, width, height));
                }
            }
            wl_surface::Request::Commit => {
                // (outputs-frame) A commit that draws is a frame.
                let draws = state.surf.live.get(&id).is_some_and(|l| {
                    matches!(l.pending.buffer, Some(Some(_)))
                        || !l.pending.damage.is_empty()
                        || !l.pending.surface_damage.is_empty()
                });
                state.surf.commit(&id);
                if draws {
                    let outputs = state.outputs.clone();
                    state.om.frame(&outputs);
                }
            }
            wl_surface::Request::Destroy => {
                state.surf.drop_toplevel(&id);
                state.surf.record(&id, |r| r.destroyed = true);
                state.surf.live.remove(&id);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _: wayland_server::backend::ClientId,
        s: &wl_surface::WlSurface,
        _: &(),
    ) {
        let id = s.id();
        state.surf.drop_toplevel(&id);
        state.surf.record(&id, |r| r.destroyed = true);
        state.surf.live.remove(&id);
    }
}

impl Dispatch<wl_region::WlRegion, Mutex<Region>> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_region::WlRegion,
        request: wl_region::Request,
        data: &Mutex<Region>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let op = match request {
            wl_region::Request::Add {
                x,
                y,
                width,
                height,
            } => RegionOp {
                add: true,
                x,
                y,
                w: width,
                h: height,
            },
            wl_region::Request::Subtract {
                x,
                y,
                width,
                height,
            } => RegionOp {
                add: false,
                x,
                y,
                w: width,
                h: height,
            },
            _ => return,
        };
        if let Ok(mut r) = data.lock() {
            r.0.push(op);
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_callback::WlCallback,
        _: wl_callback::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

// ---- wl_shm -------------------------------------------------------------------

impl GlobalDispatch<wl_shm::WlShm, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_shm::WlShm>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let shm = init.init(resource, ());
        shm.format(wl_shm::Format::Argb8888);
        shm.format(wl_shm::Format::Xrgb8888);
    }
}

impl Dispatch<wl_shm::WlShm, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_shm::WlShm,
        request: wl_shm::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wl_shm::Request::CreatePool { id, fd, .. } = request {
            // Surfaces' memory is never read (the fake records sizes);
            // capture frames write into theirs (`crate::capture`).
            init.init(id, Arc::new(fd));
        }
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, Arc<std::os::fd::OwnedFd>> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &wl_shm_pool::WlShmPool,
        request: wl_shm_pool::Request,
        fd: &Arc<std::os::fd::OwnedFd>,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wl_shm_pool::Request::CreateBuffer {
            id,
            offset,
            width,
            height,
            stride,
            ..
        } = request
        {
            let b = init.init(id, BufferKind::Shm { width, height });
            state.shm_buffers.insert(
                b.id(),
                crate::capture::ShmBuf {
                    fd: fd.clone(),
                    offset,
                    stride,
                    width,
                    height,
                },
            );
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, BufferKind> for Server {
    fn destroyed(
        state: &mut Self,
        _: wayland_server::backend::ClientId,
        buffer: &wl_buffer::WlBuffer,
        _: &BufferKind,
    ) {
        state.shm_buffers.remove(&buffer.id());
    }

    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Request,
        _: &BufferKind,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

// ---- zwlr_layer_shell_v1 --------------------------------------------------------

impl GlobalDispatch<ZwlrLayerShellV1, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZwlrLayerShellV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<ZwlrLayerShellV1, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &ZwlrLayerShellV1,
        request: zwlr_layer_shell_v1::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_layer_shell_v1::Request::GetLayerSurface {
            id,
            surface,
            layer,
            namespace,
            ..
        } = request
        {
            let sid = surface.id();
            let l = init.init(id, sid.clone());
            let layer = layer.into_result().map(u32::from).ok();
            state.surf.record(&sid, |r| {
                r.namespace = Some(namespace);
                r.layer = layer;
            });
            if let Some(live) = state.surf.live.get_mut(&sid) {
                live.layer = Some(l);
            }
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ObjectId> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &ZwlrLayerSurfaceV1,
        request: zwlr_layer_surface_v1::Request,
        surface: &ObjectId,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(live) = state.surf.live.get_mut(surface) else {
            return;
        };
        let logged = match request {
            zwlr_layer_surface_v1::Request::SetSize { width, height } => {
                live.layer_request.size = (width, height);
                Some(format!("size {width} {height}"))
            }
            zwlr_layer_surface_v1::Request::SetAnchor { anchor } => {
                let bits = anchor.into_result().map_or(0, |a| a.bits());
                live.layer_request.anchor = bits;
                Some(format!("anchor {bits}"))
            }
            zwlr_layer_surface_v1::Request::SetMargin {
                top,
                right,
                bottom,
                left,
            } => {
                live.layer_request.margin = [top, right, bottom, left];
                Some(format!("margin {top} {right} {bottom} {left}"))
            }
            zwlr_layer_surface_v1::Request::SetExclusiveZone { zone } => {
                Some(format!("zone {zone}"))
            }
            zwlr_layer_surface_v1::Request::SetKeyboardInteractivity {
                keyboard_interactivity: ask,
            } => {
                let ask = u32::from(ask);
                state.surf.record(surface, |r| r.keyboard_asks.push(ask));
                None
            }
            zwlr_layer_surface_v1::Request::AckConfigure { .. } => {
                live.layer_acked = true;
                None
            }
            zwlr_layer_surface_v1::Request::Destroy => {
                live.layer = None;
                None
            }
            _ => None,
        };
        if let Some(entry) = logged {
            state.surf.record(surface, |r| r.layer_log.push(entry));
        }
    }
}

// ---- wp_presentation --------------------------------------------------------------

/// (eval-surface-leg) Sends `presented` at `time`, the `seq`th refresh
/// of an output refreshing every `refresh`.
fn present_at(
    f: &WpPresentationFeedback,
    time: std::time::Duration,
    refresh: std::time::Duration,
    seq: u64,
) {
    let secs = time.as_secs();
    f.presented(
        (secs >> 32) as u32,
        secs as u32,
        time.subsec_nanos(),
        u32::try_from(refresh.as_nanos()).unwrap_or(u32::MAX),
        (seq >> 32) as u32,
        seq as u32,
        wp_presentation_feedback::Kind::Vsync,
    );
}

/// Sends `presented` now, on `CLOCK_MONOTONIC` (60 Hz, sequence 0).
fn present(f: &WpPresentationFeedback) {
    if !f.is_alive() {
        return;
    }
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    let secs = now.tv_sec as u64;
    f.presented(
        (secs >> 32) as u32,
        secs as u32,
        now.tv_nsec as u32,
        16_666_666,
        0,
        0,
        wp_presentation_feedback::Kind::empty(),
    );
}

impl GlobalDispatch<WpPresentation, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<WpPresentation>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let p = init.init(resource, ());
        // CLOCK_MONOTONIC.
        p.clock_id(1);
    }
}

impl Dispatch<WpPresentation, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &WpPresentation,
        request: wp_presentation::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wp_presentation::Request::Feedback { surface, callback } = request {
            let f = init.init(callback, ());
            if let Some(l) = state.surf.live.get_mut(&surface.id()) {
                l.pending.feedbacks.push(f);
            }
        }
    }
}

impl Dispatch<WpPresentationFeedback, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WpPresentationFeedback,
        _: wp_presentation_feedback::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

// ---- wp_viewporter ------------------------------------------------------------------

impl GlobalDispatch<WpViewporter, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<WpViewporter>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<WpViewporter, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WpViewporter,
        request: wp_viewporter::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wp_viewporter::Request::GetViewport { id, surface } = request {
            init.init(id, surface.id());
        }
    }
}

impl Dispatch<WpViewport, ObjectId> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &WpViewport,
        request: wp_viewport::Request,
        surface: &ObjectId,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(live) = state.surf.live.get_mut(surface) else {
            return;
        };
        match request {
            wp_viewport::Request::SetDestination { width, height } => {
                live.pending.viewport = Some((width > 0).then_some((width, height)));
            }
            wp_viewport::Request::Destroy => live.pending.viewport = Some(None),
            _ => {}
        }
    }
}

// ---- wp_single_pixel_buffer_v1 ---------------------------------------------------------

impl GlobalDispatch<WpSinglePixelBufferManagerV1, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<WpSinglePixelBufferManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<WpSinglePixelBufferManagerV1, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WpSinglePixelBufferManagerV1,
        request: wp_single_pixel_buffer_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wp_single_pixel_buffer_manager_v1::Request::CreateU32RgbaBuffer { id, r, g, b, a } =
            request
        {
            init.init(id, BufferKind::SinglePixel([r, g, b, a]));
        }
    }
}

// ---- wp_alpha_modifier_v1 ------------------------------------------------------------

impl GlobalDispatch<WpAlphaModifierV1, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<WpAlphaModifierV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<WpAlphaModifierV1, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WpAlphaModifierV1,
        request: wp_alpha_modifier_v1::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wp_alpha_modifier_v1::Request::GetSurface { id, surface } = request {
            init.init(id, surface.id());
        }
    }
}

impl Dispatch<WpAlphaModifierSurfaceV1, ObjectId> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &WpAlphaModifierSurfaceV1,
        request: wp_alpha_modifier_surface_v1::Request,
        surface: &ObjectId,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let wp_alpha_modifier_surface_v1::Request::SetMultiplier { factor } = request
            && let Some(live) = state.surf.live.get_mut(surface)
        {
            live.pending.alpha = Some(factor);
        }
    }
}

// ---- ext_background_effect_v1 ------------------------------------------------------------

impl GlobalDispatch<ExtBackgroundEffectManagerV1, ()> for Server {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ExtBackgroundEffectManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let m = init.init(resource, ());
        m.capabilities(
            ext_background_effect_manager_v1::Capability::from_bits_truncate(
                state.surf.effect_caps,
            ),
        );
        state.surf.effect_managers.push(m);
    }
}

impl Dispatch<ExtBackgroundEffectManagerV1, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &ExtBackgroundEffectManagerV1,
        request: ext_background_effect_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_background_effect_manager_v1::Request::GetBackgroundEffect { id, surface } => {
                init.init(id, surface.id());
            }
            ext_background_effect_manager_v1::Request::Destroy => {
                state.surf.effect_managers.retain(|m| m != manager);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtBackgroundEffectSurfaceV1, ObjectId> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &ExtBackgroundEffectSurfaceV1,
        request: ext_background_effect_surface_v1::Request,
        surface: &ObjectId,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(live) = state.surf.live.get_mut(surface) else {
            return;
        };
        match request {
            ext_background_effect_surface_v1::Request::SetBlurRegion { region } => {
                live.pending.blur = Some(region_of(region.as_ref()));
            }
            // Its regions go with the next commit.
            ext_background_effect_surface_v1::Request::Destroy => live.pending.blur = Some(None),
            _ => {}
        }
    }
}

// ---- wl_subcompositor ------------------------------------------------------------

impl GlobalDispatch<wl_subcompositor::WlSubcompositor, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_subcompositor::WlSubcompositor>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<wl_subcompositor::WlSubcompositor, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &wl_subcompositor::WlSubcompositor,
        request: wl_subcompositor::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wl_subcompositor::Request::GetSubsurface {
            id,
            surface,
            parent,
        } = request
        {
            init.init(id, surface.id());
            let parent_index = state.surf.live.get(&parent.id()).map(|l| l.index);
            if let Some(l) = state.surf.live.get_mut(&surface.id()) {
                l.sub_parent = Some(parent.id());
            }
            state
                .surf
                .record(&surface.id(), |r| r.subsurface_of = parent_index);
        }
    }
}

impl Dispatch<wl_subsurface::WlSubsurface, ObjectId> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &wl_subsurface::WlSubsurface,
        request: wl_subsurface::Request,
        surface: &ObjectId,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_subsurface::Request::SetPosition { x, y } => {
                if let Some(l) = state.surf.live.get_mut(surface) {
                    l.pending_position = Some((x, y));
                }
            }
            wl_subsurface::Request::PlaceBelow { sibling } => {
                let below = state
                    .surf
                    .live
                    .get(surface)
                    .is_some_and(|l| l.sub_parent == Some(sibling.id()));
                state.surf.record(surface, |r| r.below_parent = below);
            }
            wl_subsurface::Request::PlaceAbove { .. } => {
                state.surf.record(surface, |r| r.below_parent = false);
            }
            wl_subsurface::Request::Destroy => {
                if let Some(l) = state.surf.live.get_mut(surface) {
                    l.sub_parent = None;
                }
                state.surf.record(surface, |r| r.subsurface_of = None);
            }
            _ => {}
        }
    }
}

/// Creates the surface globals `g` asks for.
pub(crate) fn create_globals(dh: &DisplayHandle, g: &SurfaceGlobals) {
    dh.create_global::<Server, wl_compositor::WlCompositor, ()>(6, ());
    dh.create_global::<Server, wl_subcompositor::WlSubcompositor, ()>(1, ());
    dh.create_global::<Server, wl_shm::WlShm, ()>(1, ());
    dh.create_global::<Server, ZwlrLayerShellV1, ()>(4, ());
    crate::xdg::create_global(dh);
    if g.viewporter {
        dh.create_global::<Server, WpViewporter, ()>(1, ());
    }
    if g.single_pixel_buffer {
        dh.create_global::<Server, WpSinglePixelBufferManagerV1, ()>(1, ());
    }
    if g.alpha_modifier {
        dh.create_global::<Server, WpAlphaModifierV1, ()>(1, ());
    }
    if g.background_effect.is_some() {
        dh.create_global::<Server, ExtBackgroundEffectManagerV1, ()>(1, ());
    }
    if g.xdg_output {
        dh.create_global::<Server, ZxdgOutputManagerV1, ()>(3, ());
    }
    if g.presentation {
        dh.create_global::<Server, WpPresentation, ()>(1, ());
    }
    if g.activation {
        crate::activation::create_global(dh);
    }
}

impl GlobalDispatch<ZxdgOutputManagerV1, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZxdgOutputManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<ZxdgOutputManagerV1, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &ZxdgOutputManagerV1,
        request: zxdg_output_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let zxdg_output_manager_v1::Request::GetXdgOutput { id, output } = request {
            let x = init.init(id, ());
            // (outputs-resync) With output management: the place it has.
            if state.om.kind != crate::OutputManagement::None
                && let Some(index) = output.data::<usize>()
            {
                state.om.xdg_output(*index, x);
                output.done();
                return;
            }
            let (w, h) = state
                .surf
                .globals
                .as_ref()
                .map_or((1920, 1080), |g| g.output_size);
            // Every output at (0, 0), its logical size its pixel size.
            x.logical_position(0, 0);
            x.logical_size(w as i32, h as i32);
            // v3: the output's `done` ends the batch.
            output.done();
        }
    }
}

impl Dispatch<ZxdgOutputV1, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ZxdgOutputV1,
        _: zxdg_output_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}
