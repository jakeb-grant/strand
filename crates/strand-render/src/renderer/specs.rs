//! Surface specs: resolving every surface node's parameters, content
//! sizing, overhang, and holding frames for the configure at a new size.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use strand_scene::time::Instant;

use strand_scene::{
    Anchor, Curve, Edge, Insets, LogicalRect, LogicalSize, NodeId, NodeKind, Prop, PropValue,
    Scale, Size, SurfaceChange, SurfaceId, SurfaceSpec, TokenScope,
};

use super::layout_pass::TextInfo;
use super::text::TextSlot;
use super::{Renderer, SurfaceState};
use crate::anim::{ExitKind, exit_pose, is_pose};
use crate::flatten::{natural_texts, pick_part, scope_tables};
use crate::layout::{MAX_CONTENT_SIZE, RootSize, layout};

/// The overhang a surface asks for: on an axis its anchor leaves centred
/// (both axes for `center`, the cross axis for an edge, none for a bar
/// or a corner), the larger side on both sides, since the compositor
/// centres the whole buffer and an uneven overhang would move the box off
/// centre.
pub(super) fn centred_overhang(spec: &SurfaceSpec, o: Insets) -> Insets {
    // A popup's box is its window geometry, which the compositor places:
    // its overhang may be uneven; (window) so is a window's.
    if matches!(
        spec.kind,
        NodeKind::Bar | NodeKind::Popup | NodeKind::Window
    ) {
        return o;
    }
    let (h, v) = match spec.anchor {
        Anchor::Center => (true, true),
        Anchor::Top | Anchor::Bottom => (true, false),
        Anchor::Left | Anchor::Right => (false, true),
        _ => (false, false),
    };
    let mut o = o;
    if h {
        let m = o.left.max(o.right);
        (o.left, o.right) = (m, m);
    }
    if v {
        let m = o.top.max(o.bottom);
        (o.top, o.bottom) = (m, m);
    }
    o
}

/// The overhang a layer surface asks for, kept inside the edges it is
/// anchored to: on each anchored side no more than its margin there, so
/// the buffer never reaches past the output's edge (a shadow there would
/// be off screen anyway). The buffer's origin then lies on the surface's
/// own output. Hyprland constrains a popup to the monitor at its layer
/// surface's origin, or to the nearest monitor when none holds it
/// (`CPopup::reposition`, `CMonitorQueryCore::closestTo`): a floating,
/// shadowed bar's origin lay above and left of its output, nearer the
/// neighbour on its left, so its hover islands slid onto that monitor
/// (decisions.md m6-w2-surface). A popup's box is placed by the compositor,
/// so its overhang is left alone.
pub(super) fn within_edges(spec: &SurfaceSpec, o: Insets) -> Insets {
    let (top, right, bottom, left) = match spec.kind {
        NodeKind::Bar => match spec.edge.unwrap_or(Edge::Top) {
            Edge::Top => (true, true, false, true),
            Edge::Bottom => (false, true, true, true),
            Edge::Left => (true, false, true, true),
            Edge::Right => (true, true, true, false),
        },
        NodeKind::Panel | NodeKind::Osd => {
            let (mut t, mut r, mut b, mut l) = match spec.anchor {
                Anchor::Center => (false, false, false, false),
                Anchor::Top => (true, false, false, false),
                Anchor::Bottom => (false, false, true, false),
                Anchor::Left => (false, false, false, true),
                Anchor::Right => (false, true, false, false),
                Anchor::TopLeft => (true, false, false, true),
                Anchor::TopRight => (true, true, false, false),
                Anchor::BottomLeft => (false, false, true, true),
                Anchor::BottomRight => (false, true, true, false),
            };
            // `attach:` anchors that edge (its overhang is none already,
            // `fillet::flush`).
            match spec.attach.filter(|_| spec.kind == NodeKind::Panel) {
                Some(Edge::Top) => (t, b) = (true, false),
                Some(Edge::Bottom) => (t, b) = (false, true),
                Some(Edge::Left) => (l, r) = (true, false),
                Some(Edge::Right) => (l, r) = (false, true),
                None => {}
            }
            (t, r, b, l)
        }
        _ => return o,
    };
    let m = spec.margin;
    let cap = |v: f32, anchored: bool, margin: f32| {
        if anchored { v.min(margin.max(0.0)) } else { v }
    };
    // (centred-surface) Stretched by the compositor on an axis: anchored
    // at both ends there, so its buffer reaches no further than its
    // margins (none with no margin: a shadow past the output is off
    // screen).
    // Its margins there are both their mean (`placement`'s).
    let (sx, sy) = spec.stretch;
    let (mx, my) = (
        ((m.left + m.right) / 2.0).floor(),
        ((m.top + m.bottom) / 2.0).floor(),
    );
    let pick = |stretched: bool, mean: f32, own: f32| if stretched { mean } else { own };
    Insets {
        top: cap(o.top, top || sy, pick(sy, my, m.top)),
        right: cap(o.right, right || sx, pick(sx, mx, m.right)),
        bottom: cap(o.bottom, bottom || sy, pick(sy, my, m.bottom)),
        left: cap(o.left, left || sx, pick(sx, mx, m.left)),
    }
}

/// (popup-shrink) Where the compositor keeps the box of the surface
/// `spec` describes as its size changes, as a share of the change on
/// each axis: 0 keeps its start edge (left or top), 1 its end edge, 0.5
/// its centre. `parent` is a popup's parent surface spec. A layer
/// surface keeps the edges it is anchored to (`anchor:`, and a panel's
/// `attach:`), as strand-surface's `placement::layer_config` anchors it.
/// A popup keeps its side that faces its anchor and stays centred on
/// the anchor across, or level with its row's top as a submenu beside
/// it, as `placement::popup_config` and `popup_request` place it. The
/// compositor's slide or flip of a popup that does not fit is not
/// followed.
pub fn resize_share(spec: &SurfaceSpec, parent: Option<&SurfaceSpec>) -> (f32, f32) {
    // (window) A floating window keeps its top-left corner as it
    // resizes, as compositors keep any window's.
    if spec.kind == NodeKind::Window {
        return (0.0, 0.0);
    }
    if spec.kind == NodeKind::Popup {
        let bar_edge = parent
            .filter(|p| p.kind == NodeKind::Bar)
            .map(|p| p.edge.unwrap_or(Edge::Top));
        let parent_popup = parent.is_some_and(|p| p.kind == NodeKind::Popup);
        // The popup's edge that faces its anchor: it stays.
        let facing = match spec.attach.or(bar_edge) {
            _ if spec.tooltip => Edge::Top,
            Some(e) => e,
            None if parent_popup => match spec.anchor {
                Anchor::Left | Anchor::TopLeft | Anchor::BottomLeft => Edge::Right,
                Anchor::Top => Edge::Bottom,
                Anchor::Bottom => Edge::Top,
                _ => Edge::Left,
            },
            None => Edge::Top,
        };
        // A submenu beside its row starts level with it.
        let aligned = parent_popup && spec.attach.is_none() && !spec.tooltip;
        let across = if aligned { 0.0 } else { 0.5 };
        return match facing {
            Edge::Top => (0.5, 0.0),
            Edge::Bottom => (0.5, 1.0),
            Edge::Left => (0.0, across),
            Edge::Right => (1.0, across),
        };
    }
    let (mut fx, mut fy) = match spec.anchor {
        Anchor::Center => (0.5, 0.5),
        Anchor::Top => (0.5, 0.0),
        Anchor::Bottom => (0.5, 1.0),
        Anchor::Left => (0.0, 0.5),
        Anchor::Right => (1.0, 0.5),
        Anchor::TopLeft => (0.0, 0.0),
        Anchor::TopRight => (1.0, 0.0),
        Anchor::BottomLeft => (0.0, 1.0),
        Anchor::BottomRight => (1.0, 1.0),
    };
    // `attach:` anchors a panel to that edge; the other axis stays.
    match spec.attach.filter(|_| spec.kind == NodeKind::Panel) {
        Some(Edge::Top) => fy = 0.0,
        Some(Edge::Bottom) => fy = 1.0,
        Some(Edge::Left) => fx = 0.0,
        Some(Edge::Right) => fx = 1.0,
        None => {}
    }
    (fx, fy)
}

/// Whether what sizes `id` along `axes` (across, down; both, for a surface)
/// springs: its own size has a `~`, or that of a box in it with no box of
/// a fixed size between them, which would hold whatever moves inside.
fn size_springs(tree: &crate::SceneTree, id: NodeId, axes: (bool, bool)) -> bool {
    use strand_scene::{Length, Transition};
    let Some(n) = tree.get(id) else {
        return false;
    };
    let (mut across, mut down) = axes;
    for e in &n.props {
        let (w, h) = match e.prop {
            Prop::Size => axes,
            Prop::Width => (axes.0, false),
            Prop::Height => (false, axes.1),
            _ => continue,
        };
        if (w || h) && !matches!(e.transition, Transition::Default | Transition::Instant) {
            return true;
        }
        // `auto`, and a share of a parent sized by its content, are
        // sized by what is inside.
        if !matches!(
            e.value,
            PropValue::Keyword(_) | PropValue::Length(Length::Percent(_))
        ) {
            across &= !w;
            down &= !h;
        }
    }
    (across || down)
        && n.children.iter().any(|c| {
            tree.get(*c).is_some_and(|c| {
                let absolute = matches!(c.get(Prop::Place),
                    Some(PropValue::Keyword(k)) if k == "absolute");
                !crate::layout::out_of_flow(c.kind) && !absolute
            }) && size_springs(tree, *c, (across, down))
        })
}

impl Renderer {
    /// (growth) Whether the box of `root`, a shown content-sized panel,
    /// OSD or popup described by `spec` and laid out last at `drawn`,
    /// springs down over a step of its content's size to `size`: on an
    /// axis it sizes by its content where `drawn` is larger, and whose
    /// curve is not `instant` (`width: auto ~ instant`); never under
    /// reduced motion.
    fn steps_down(
        &self,
        root: NodeId,
        spec: &SurfaceSpec,
        drawn: LogicalRect,
        size: LogicalSize,
    ) -> bool {
        if self.anim.reduced() || !self.grows(root, spec) {
            return false;
        }
        let Some(&(cw, ch)) = self.content_sized.get(&root) else {
            return false;
        };
        let springs = |sized: bool, axis: usize, was: f32, now: f32| {
            sized
                && was - now > super::layout_pass::STEP_MIN
                && self.step_curve(root, axis) != Curve::Instant
        };
        springs(cw, 0, drawn.w, size.w) || springs(ch, 1, drawn.h, size.h)
    }

    /// (growth) Whether the surface node `root`, described by `spec`,
    /// asks for its content's size and springs over a step of it: a
    /// panel, OSD or popup, and (window) a window the compositor has not
    /// given a size on either axis (a floating one at its own size).
    pub(super) fn grows(&self, root: NodeId, spec: &SurfaceSpec) -> bool {
        match spec.kind {
            NodeKind::Panel | NodeKind::Osd | NodeKind::Popup => true,
            NodeKind::Window => self.window_sized.get(&root).is_none_or(|&(w, h)| !w && !h),
            _ => false,
        }
    }

    /// (window) The compositor's configure of the window on `surface`
    /// gave it a size on these axes (`(false, false)`: it left the size
    /// to the window). On such an axis the window fills what it was
    /// given: it asks for no other size, holds no frame for one and
    /// springs nothing, so it never fights a tiling layout, a maximize
    /// or a drag of its edge. Ignored for any other surface.
    pub fn set_window_sized(&mut self, surface: SurfaceId, sized: (bool, bool)) {
        let Some(root) = self.surfaces.get(&surface).map(|s| s.root) else {
            return;
        };
        if self
            .tree
            .get(root)
            .is_none_or(|n| n.kind != NodeKind::Window)
        {
            return;
        }
        let was = self.window_sized.get(&root).copied().unwrap_or_default();
        if was == sized {
            return;
        }
        // An axis let go: the window was configured at its own size, so
        // it takes it at once rather than springing from the size the
        // compositor gave (its content would be laid out past its
        // buffer).
        if (was.0 && !sized.0) || (was.1 && !sized.1) {
            self.window_let_go.insert(root);
        }
        if sized == (false, false) {
            self.window_sized.remove(&root);
        } else {
            self.window_sized.insert(root, sized);
        }
        self.held.remove(&root);
        self.spanned.remove(&root);
        self.spec_dirty.insert(root);
        self.refresh_specs();
    }

    /// (window-edge) Whether the compositor frames the window on
    /// `surface` (its last configure tiled, maximized or made it
    /// fullscreen; `strand_surface::ToplevelState::framed`). A framed
    /// window's buffer is its box: its shadows are cut at its edge, as a
    /// lock's are at its output's, and it asks for no overhang. The
    /// compositor's borders, gaps and rounding sit at that edge, and
    /// Hyprland draws a toplevel's buffer from its top-left corner,
    /// ignoring the window geometry's offset, so an overhang showed there
    /// as a transparent strip with the box cut on the far side. Ignored
    /// for any other surface.
    pub fn set_window_framed(&mut self, surface: SurfaceId, framed: bool) {
        let Some(root) = self.surfaces.get(&surface).map(|s| s.root) else {
            return;
        };
        if self
            .tree
            .get(root)
            .is_none_or(|n| n.kind != NodeKind::Window)
        {
            return;
        }
        let changed = if framed {
            self.window_framed.insert(root)
        } else {
            self.window_framed.remove(&root)
        };
        if !changed {
            return;
        }
        if framed {
            // At once, before the configure's size: the surface manager
            // sizes the buffer as the box from the same state.
            self.shadow_held.remove(&root);
            self.held_reach.remove(&root);
            if let Some(mut spec) = self.specs.get(&root).cloned()
                && spec.overhang != Insets::default()
            {
                spec.overhang = Insets::default();
                self.record_spec(root, spec);
            }
        }
        // Let go, its shadows' reach is taken again at its next layout.
        for s in self.surfaces.values_mut() {
            if s.root == root {
                s.mark_layout();
            }
        }
        self.spec_dirty.insert(root);
        self.refresh_specs();
    }

    /// (popup-shrink) [`resize_share`] of the surface node `root`.
    pub(super) fn resize_share_of(&self, root: NodeId) -> Option<(f32, f32)> {
        let spec = self.specs.get(&root)?;
        let parent = spec.parent.and_then(|p| self.specs.get(&p));
        Some(resize_share(spec, parent))
    }

    /// Content-sized surfaces held at a larger size while things moved
    /// ask for their own size once nothing does, and any spec left dirty
    /// (an exit finished, a surface closed) is refreshed, so the host
    /// sees the change ([`Renderer::has_surface_changes`]) without
    /// waiting for an unrelated event.
    pub(super) fn release_holds(&mut self) {
        let ready: Vec<NodeId> = self
            .held
            .iter()
            .copied()
            .filter(|id| !self.moving(*id))
            .collect();
        for id in ready {
            self.held.remove(&id);
            self.spanned.remove(&id);
            self.spec_dirty.insert(id);
        }
        // (shadow-buffer) Shadows that settled: the overhang of a bar, popup
        // or window (a panel's or OSD's is reserved, `reserve_reach`)
        // shrinks to their reach at rest, asked for now (a content-sized surface's by
        // its spec, any other's by its layout pass), so the host has the
        // new size before the next frame is drawn at it.
        let settled: Vec<NodeId> = self
            .shadow_held
            .iter()
            .copied()
            .filter(|id| !self.anim.shadows_moving(&self.tree, *id))
            .collect();
        for id in settled {
            self.shadow_held.remove(&id);
            if self.content_sized.contains_key(&id) {
                self.spec_dirty.insert(id);
                continue;
            }
            let shown: Vec<SurfaceId> = self
                .surfaces
                .iter()
                .filter(|(_, s)| s.root == id && s.boxes.is_some())
                .map(|(sid, _)| *sid)
                .collect();
            for sid in shown {
                if let Some(s) = self.surfaces.get_mut(&sid) {
                    s.mark_layout();
                }
                let layouts = self.shaped();
                self.lay_out(sid, &layouts);
            }
        }
        if !self.spec_dirty.is_empty() {
            self.refresh_specs();
        }
    }

    /// (shadow-buffer) The overhang surface node `root` asks for, given
    /// `grown`, the reach of its shadows at rest (design.md: "Shadows
    /// enlarge the buffer"). A shadow in flight draws between where it
    /// was and where it rests, so while one springs the overhang is
    /// never less than the one asked for now: a shadow springing back
    /// (a hover's lift ending) keeps the room it is drawn in, and the
    /// surface shrinks once its shadows settle ([`Renderer::release_holds`]).
    /// Growing, it takes its new reach at once. What an overshoot carries
    /// past both is clipped, as with a size spring's (owner-testing.md
    /// bug 9).
    pub(super) fn hold_shadow_reach(&mut self, root: NodeId, grown: Insets) -> Insets {
        if !self.anim.shadows_moving(&self.tree, root) {
            return grown;
        }
        let Some(old) = self.specs.get(&root).map(|s| s.overhang) else {
            return grown;
        };
        let held = Insets {
            top: old.top.max(grown.top),
            right: old.right.max(grown.right),
            bottom: old.bottom.max(grown.bottom),
            left: old.left.max(grown.left),
        };
        if held != grown {
            self.shadow_held.insert(root);
        }
        held
    }

    /// (shadow-buffer) The overhang surface node `root`, a `kind`, asks
    /// for: `positional`, its shadows' (and fillets') reach where they
    /// rest, and `any_edge`, that reach with every box whose size or place
    /// springs taken at any edge of the root ([`crate::layout::Boxes::reach`]).
    /// A panel or OSD reserves, per side, the most either has ever been
    /// since the config was loaded: a compositor may animate every
    /// resize of a layer surface (Hyprland), so a card springing past
    /// its row, or a shadow that lifts, never resizes it; the room is
    /// never released at rest and is forgotten on a reload
    /// ([`Renderer::forget_kept_sizes`]). Anything else (a bar, whose
    /// zone and layer follow its overhang; a popup or window, placed by
    /// the compositor) holds and releases ([`Renderer::hold_shadow_reach`]);
    /// a lock asks for none.
    pub(super) fn reserve_reach(
        &mut self,
        root: NodeId,
        (kind, covers): (NodeKind, bool),
        positional: Insets,
        any_edge: Insets,
        size: LogicalSize,
    ) -> Insets {
        // (lock-polish) A lock covers its output, which sizes it: its
        // shadows are paint cut at its edge, as past any output's edge.
        // (gallery) So does a panel that covers its monitor.
        if kind == NodeKind::Lock || covers {
            return Insets::default();
        }
        // (window-edge) Nor does a window the compositor frames.
        if kind == NodeKind::Window && self.window_framed.contains(&root) {
            return Insets::default();
        }
        if !matches!(kind, NodeKind::Panel | NodeKind::Osd) {
            return self.hold_shadow_reach(root, positional);
        }
        use super::layout_pass::max_insets;
        let (had, moves_had) = self.reserved.get(&root).copied().unwrap_or_default();
        let shadows = max_insets(had, max_insets(positional, any_edge));
        // (m4-surface-w2) Its own moves, painted where the compositor
        // would animate a margin (Hyprland), take its box and shadows that
        // far towards the side they move to. Kept apart from the shadows'
        // room, so it is never added to itself, and grown only as theirs
        // is: a slide's room follows the box's size, which a growth spring
        // moves every frame.
        let moves = if self.extras.compositor_pose_offset_off {
            max_insets(moves_had, self.pose_room(root, size))
        } else {
            Insets::default()
        };
        self.reserved.insert(root, (shadows, moves));
        Insets {
            top: shadows.top + moves.top,
            right: shadows.right + moves.right,
            bottom: shadows.bottom + moves.bottom,
            left: shadows.left + moves.left,
        }
    }

    /// (m4-surface-w2) How far the surface node `root`, its box `size`
    /// at rest, moves itself towards each side, logical pixels: its
    /// `enter` and `exit` poses (a `slide` by its own size, a percentage
    /// of it), its `x` and `y` now, and every `x` and `y` it may take
    /// (`Prop::ShadowRoom`'s, the compiler's list of its `when`s').
    fn pose_room(&self, root: NodeId, size: LogicalSize) -> Insets {
        let mut room = Insets::default();
        let Some(node) = self.tree.get(root) else {
            return room;
        };
        let tables = scope_tables(&self.tree, root);
        let scope = TokenScope::new(&tables);
        let rect = LogicalRect::new(0.0, 0.0, size.w, size.h);
        let mut take = |q: Prop, v: &PropValue| {
            let v = scope.resolve(v);
            let reference = if q == Prop::X { size.w } else { size.h };
            let d = match v.as_deref() {
                Some(PropValue::Length(strand_scene::Length::Percent(p))) => reference * p / 100.0,
                Some(v) => match v.as_number() {
                    Some(d) => d,
                    None => return,
                },
                None => return,
            };
            if !d.is_finite() {
                return;
            }
            let d = d.clamp(-10_000.0, 10_000.0);
            match q {
                Prop::X if d < 0.0 => room.left = room.left.max(-d),
                Prop::X => room.right = room.right.max(d),
                Prop::Y if d < 0.0 => room.top = room.top.max(-d),
                Prop::Y => room.bottom = room.bottom.max(d),
                _ => {}
            }
        };
        for p in [Prop::Enter, Prop::Exit] {
            let Some(v) = node.get(p).and_then(|v| scope.resolve(v)) else {
                continue;
            };
            for (q, v) in crate::anim::pose_props(&v, Some(rect)) {
                take(q, &v);
            }
        }
        for q in [Prop::X, Prop::Y] {
            if let Some(v) = node.get(q) {
                take(q, v);
            }
        }
        // Items 3 and 4 of `shadow_room`: its `x` and `y` values.
        if let Some(PropValue::List(items)) = node.get(Prop::ShadowRoom) {
            for (q, i) in [(Prop::X, 3), (Prop::Y, 4)] {
                if let Some(PropValue::List(values)) = items.get(i) {
                    for v in values {
                        take(q, v);
                    }
                }
            }
        }
        room
    }

    /// How long a content-sized surface whose size changed holds its
    /// frame for the compositor's configure at the new size (see
    /// [`RESIZE_WAIT`]); zero, the default, never holds (offline
    /// rendering has no compositor to wait for).
    pub fn set_resize_wait(&mut self, wait: Duration) {
        self.resize_wait = wait;
        self.refresh_size_holds();
    }

    /// The logical size of the output `surface` is on: a content-sized
    /// surface is laid out no larger than it, less its margins (the
    /// surface manager clamps the layer size the same way), so it waits
    /// for no configure the compositor would never send.
    pub fn set_surface_bounds(&mut self, surface: SurfaceId, size: Option<LogicalSize>) {
        let changed = self.bounds.get(&surface).copied() != size;
        match size {
            Some(b) => self.bounds.insert(surface, b),
            None => self.bounds.remove(&surface),
        };
        // The height (width) cap of a content-sized surface follows its
        // output (a stretched axis is the compositor's to size).
        if changed && let Some(root) = self.surfaces.get(&surface).map(|s| s.root) {
            self.spec_dirty.insert(root);
            self.refresh_specs();
        }
        self.refresh_size_holds();
    }

    /// (kept-size) The sizes panels keep, by namespace, from an earlier
    /// session: a panel maps at the size it will need, so it never resizes.
    pub fn set_kept_sizes(&mut self, kept: BTreeMap<String, (f32, f32)>) {
        self.kept = kept;
    }

    /// (kept-size) The config changed: the sizes kept no longer count, and
    /// every panel asks again for what it holds at its next layout. Called
    /// before the diff that brings the new config, so nothing measures the
    /// old content in between.
    pub fn forget_kept_sizes(&mut self) {
        self.kept.clear();
        // (shadow-buffer) And the shadows' room: the new config's are
        // reserved from its first layout.
        self.reserved.clear();
        self.kept_changed = false;
        self.spec_dirty.extend(self.specs.keys().copied());
    }

    /// (kept-size) The sizes panels keep, when one grew since the last ask.
    pub fn take_kept_sizes(&mut self) -> Option<&BTreeMap<String, (f32, f32)>> {
        std::mem::take(&mut self.kept_changed).then_some(&self.kept)
    }

    /// The bounds `surface`'s content-sized axes are laid out within, as
    /// last set ([`Renderer::set_surface_bounds`]).
    pub fn surface_bounds(&self, surface: SurfaceId) -> Option<LogicalSize> {
        self.bounds.get(&surface).copied()
    }

    /// The buffer size, logical pixels, the spec of `root` asks a
    /// surface of it for, on the content-sized axes (`None`: not sized by
    /// its content on that axis).
    pub(super) fn wanted_size(
        &self,
        surface: SurfaceId,
        root: NodeId,
    ) -> Option<(Option<f32>, Option<f32>)> {
        if !self.content_sized.contains_key(&root) {
            return None;
        }
        let spec = self.specs.get(&root)?;
        let (o, m) = (spec.overhang, spec.margin);
        let b = self.bounds.get(&surface);
        let fit = |v: Option<f32>, bound: Option<f32>, margins: f32| {
            v.map(|v| match bound {
                Some(b) => v.min((b - margins).max(1.0)),
                None => v,
            })
        };
        let w = fit(spec.width, b.map(|b| b.w), m.left + m.right).map(|w| w + o.left + o.right);
        let h = fit(spec.height, b.map(|b| b.h), m.top + m.bottom).map(|h| h + o.top + o.bottom);
        // (window) An axis the compositor sized asks for nothing, nor
        // (centred-surface) one it stretches.
        let (cw, ch) = self.window_sized.get(&root).copied().unwrap_or_default();
        let (sx, sy) = spec.stretch;
        let (w, h) = (w.filter(|_| !cw && !sx), h.filter(|_| !ch && !sy));
        Some(match (spec.kind, spec.edge) {
            (NodeKind::Bar, Some(Edge::Left | Edge::Right)) => (w, None),
            (NodeKind::Bar, _) => (None, h),
            _ => (w, h),
        })
    }

    /// Holds the frames of content-sized surfaces configured at another
    /// size than their spec asks for, until the configure (or
    /// [`RESIZE_WAIT`]): whatever the order of the spec change and the
    /// configure (a spec that changed before the surface's first
    /// configure arrived holds its first frame too). Each size asked for
    /// holds at most once, so a compositor that configures another size
    /// costs one wait, not a stall.
    pub(super) fn refresh_size_holds(&mut self) {
        let ids: Vec<(SurfaceId, NodeId)> =
            self.surfaces.iter().map(|(i, s)| (*i, s.root)).collect();
        let now = Instant::now();
        for (id, root) in ids {
            let wanted = self.wanted_size(id, root);
            // (lock-4k) A lock's first frame waits for nothing longer
            // than its short text wait.
            let first = self.first_wait(id);
            let lock = self.lock_rooted(id);
            // (gpu-first review 2) A surface the GPU thread presents is
            // held too: its new size is pending surface state that only a
            // present commits, so the thread presents its last frame
            // again for it (`gpu_commit_holds`, at the hand-over of the
            // surface changes) and the configure comes as a CPU
            // surface's. A hold that runs out wakes the loop
            // (`GpuHost::wait` in the binary) and the frame is drawn at
            // the size the surface has.
            let Some(s) = self.surfaces.get_mut(&id) else {
                continue;
            };
            // (growth) A larger buffer asked for, its configure to come.
            let have = s.scale.logical_size(s.size);
            let up = |want: Option<f32>, have: f32| want.is_some_and(|v| v.round() - have > 0.5);
            let larger = wanted
                .filter(|(w, h)| s.size != Size::default() && (up(*w, have.w) || up(*h, have.h)))
                .map(|(w, h)| LogicalSize::new(w.unwrap_or(have.w), h.unwrap_or(have.h)));
            match larger {
                Some(t) if s.awaited != Some(t) => {
                    s.awaits = true;
                    s.awaited = Some(t);
                }
                Some(_) => {}
                None => {
                    s.awaits = false;
                    s.awaited = None;
                }
            }
            let holds = !self.resize_wait.is_zero() && s.size != Size::default();
            let Some((w, h)) = wanted.filter(|_| holds) else {
                s.size_hold = None;
                continue;
            };
            let have = s.scale.logical_size(s.size);
            let off =
                |want: Option<f32>, have: f32| want.is_some_and(|v| (v.round() - have).abs() > 1.0);
            if !(off(w, have.w) || off(h, have.h)) {
                // Configured at what it asked for.
                s.size_hold = None;
                continue;
            }
            let target = LogicalSize::new(w.unwrap_or(have.w), h.unwrap_or(have.h));
            if s.size_hold.is_none_or(|(t, _)| t != target) {
                // A first frame waits as long as it would for its text:
                // nothing shows meanwhile, and a busy main thread (other
                // surfaces painting at boot) can delay the configure
                // past one round trip.
                let wait = match (s.painted, lock) {
                    (true, _) => self.resize_wait,
                    (false, false) => self.resize_wait.max(first),
                    (false, true) => first,
                };
                s.size_hold = Some((target, now + wait));
                s.size_paused = Duration::ZERO;
            }
        }
    }

    /// The resolved surface parameters of a surface-kind node (as of the
    /// last [`Renderer::apply`]): what `strand-surface` creates its layer
    /// surface from.
    pub fn surface_spec(&self, node: NodeId) -> Option<&SurfaceSpec> {
        self.specs.get(&node)
    }

    /// Surface-kind nodes created, changed or removed since the last call,
    /// in order. Token changes that move a resolved value (`margin:
    /// $space.2`) are reported as updates.
    pub fn take_surface_changes(&mut self) -> Vec<(NodeId, SurfaceChange)> {
        // (gpu-first review 2) The manager sets what these change on the
        // surfaces the GPU thread presents without a commit: the thread
        // is asked for one (sent after them, at the host's next pump).
        #[cfg(feature = "gpu")]
        self.gpu_commit_holds();
        std::mem::take(&mut self.surface_changes)
    }

    /// True if surface changes are waiting for
    /// [`Renderer::take_surface_changes`]: a host that called in from the
    /// surface manager (a configure, a paint) wakes its loop to hand
    /// them over at once, as a resized surface's frame is held for them.
    pub fn has_surface_changes(&self) -> bool {
        !self.surface_changes.is_empty()
    }

    /// Re-resolves every surface spec and records what changed. A
    /// surface with no size of its own (a panel, OSD or popup without
    /// `width`/`height`, a bar without a thickness) is sized by its
    /// content, laid out on its own; every surface reports how far its
    /// shadows reach past its box (`SurfaceSpec::overhang`).
    ///
    /// The content pass runs only where it decides something: never for
    /// a closed surface (it is sized when it opens), and for a surface of
    /// a fixed size only until it is shown (then the overhang comes from
    /// the pass that lays it out for painting, see `flatten_now`).
    pub(super) fn refresh_specs(&mut self) {
        let dirty = std::mem::take(&mut self.spec_dirty);
        let layouts = (!dirty.is_empty()).then(|| self.shaped());
        let ids: Vec<NodeId> = self.tree.surface_nodes().collect();
        let mut live = BTreeSet::new();
        let mut requests = Vec::new();
        for id in ids {
            let Some(node) = self.tree.get(id) else {
                continue;
            };
            let tables = scope_tables(&self.tree, id);
            let scope = TokenScope::new(&tables);
            let mut spec =
                SurfaceSpec::resolve(node.kind, |p| node.get(p).and_then(|v| scope.resolve(v)));
            live.insert(id);
            if node.kind == NodeKind::Popup {
                // Nested in the surface of the element it is declared in,
                // anchored to that element's laid-out box there; shown only
                // while that surface is.
                let anchor = node.parent;
                let parent = anchor.and_then(|a| self.tree.root_of(a));
                spec.parent = parent;
                spec.tooltip = self.tree.is_overlay(id);
                // (flex) `anchor: pointer`: where the press that opened
                // it went down (at its element when no press did).
                let at_pointer = spec
                    .at_pointer
                    .then(|| self.pointing.anchor(id, anchor, parent, spec.open))
                    .flatten();
                let at_box = anchor.zip(parent).and_then(|(a, p)| self.anchor_box(a, p));
                let at_box = at_box.map(|now| self.steady_anchor(id, now));
                spec.anchor_rect = at_pointer.or(at_box);
                if parent.is_some_and(|p| self.specs.get(&p).is_some_and(|ps| !ps.open)) {
                    spec.open = false;
                }
            }
            // Surface poses: `enter` plays when it opens, `exit` before it
            // closes (it stays open until the pose settles).
            let reported = self.specs.get(&id).map(|s| s.open);
            let was_closing = self.specs.get(&id).is_some_and(|s| s.closing);
            let reduced = self.anim.reduced();
            if spec.open {
                self.closed.remove(&id);
                // (lock-int) Opened again: a lock that settled draws anew.
                self.lock_settled.remove(&id);
                let enters = is_pose(node.get(Prop::Enter));
                self.stay(id);
                if self.anim.exiting(id) == Some(ExitKind::Close) {
                    self.anim.cancel_exit(id);
                    // Its pose may have sized it: the next layout lets go.
                    self.mark_layout_of(id);
                } else if reported != Some(true) && !reduced && enters {
                    self.anim.enter(id);
                }
                // Opened by the diff that created these nodes: they
                // enter with it (a surface that was never reported, at
                // boot, shows at rest).
                if reported == Some(false) && !reduced {
                    if !self.shown(Some(id)) {
                        self.opening.insert(id);
                        // (cross-surface-morph) What it holds comes on
                        // screen with its first frame: a `morph` name
                        // there starts from its partner's box.
                        self.anim.surface_opened(id);
                        // (launcher-reopen) Opened again, what it kept
                        // while closed (a surface's body is mounted when
                        // it is first shown and frozen while hidden, not
                        // unmounted) comes on screen as it first came,
                        // mounted by the opening diff: each node there
                        // with an enter pose plays it. Its first opening
                        // plays only those born with it (below).
                        let mut walk: Vec<NodeId> = if self.was_shown.contains(&id) {
                            self.tree
                                .get(id)
                                .map(|n| n.children.clone())
                                .unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                        while let Some(n) = walk.pop() {
                            let Some(c) = self.tree.get(n) else { continue };
                            if c.kind.is_surface() || !self.tree.contains_live(n) {
                                continue;
                            }
                            if is_pose(c.get(Prop::Enter)) {
                                self.anim.enter(n);
                            }
                            walk.extend(c.children.iter().copied());
                        }
                    }
                    for n in &self.born {
                        if self.tree.root_of(*n) == Some(id)
                            && self.tree.contains_live(*n)
                            && self
                                .tree
                                .get(*n)
                                .is_some_and(|c| is_pose(c.get(Prop::Enter)))
                        {
                            self.anim.enter(*n);
                        }
                    }
                }
            } else if reported == Some(true) && !self.closed.contains(&id) {
                if self.anim.exiting(id) == Some(ExitKind::Close) {
                    spec.open = true;
                } else if !reduced && is_pose(exit_pose(node)) && self.shown(Some(id)) {
                    self.anim.exit(id, ExitKind::Close);
                    self.mark_layout_of(id);
                    spec.open = true;
                } else if !reduced && self.shown(Some(id)) {
                    // (panel-exit) What it holds leaves, and rows still
                    // leaving keep it open: it closes when the last has
                    // gone (which refreshes the specs).
                    let kept = !matches!(spec.kind, NodeKind::Popup | NodeKind::Lock);
                    let leaves = kept && self.leave_by_content(id);
                    spec.open = leaves || self.ghosts_under(id);
                    // It has closed for whoever types: the keyboard goes
                    // back at once, not once it is out of sight.
                    if kept && spec.open {
                        spec.keyboard = strand_scene::Keyboard::None;
                    }
                }
                // (lock-polish) A lock held open for its exit says so:
                // strand-surface unlocks when it closes, and tells a lock
                // asked for again from one still leaving.
                spec.closing = spec.open && spec.kind == NodeKind::Lock;
            }
            // (lock-int) A lock that closes now its exit has played out
            // settles on that exit's last frame until its surface goes.
            if spec.kind == NodeKind::Lock && was_closing && !spec.open {
                self.lock_settled.entry(id).or_default();
                // Each of its surfaces owes that frame: a paint draws it,
                // or a preview finding the scene as last painted says the
                // last frame drew it (`wake.rs`).
                for s in self.surfaces.values_mut() {
                    if s.root == id {
                        s.mark_dirty();
                    }
                }
            }
            if !spec.open && reported == Some(true) {
                // (popup-reopen) It closes now (its closing pose, if it
                // had one, has ended): opened again, it enters from its
                // pose, not from what its exit held. A preview flattened
                // before the surface goes would otherwise snap that to
                // rest (the exit no longer holds it), and the next
                // opening would show at rest at once.
                let tree = &self.tree;
                self.anim.surface_closed(|n| tree.root_of(n) == Some(id));
                self.leaving.remove(&id);
            }
            if !spec.open || self.shown(Some(id)) {
                self.opening.remove(&id);
            }
            // Content kept for a closing pose that is not playing (it
            // opened again, or closes at once after all) goes now; a
            // lock's stays while its content's exits play.
            // (lock-int) A settled lock keeps it until the lock session
            // ends (`Renderer::lock_session_ended`) or it opens again.
            if self.closing_content.contains_key(&id)
                && self.anim.exiting(id) != Some(ExitKind::Close)
                && !spec.closing
                && !self.lock_settled.contains_key(&id)
            {
                self.drop_closing_content(id);
            }
            let bar = spec.kind == NodeKind::Bar;
            let vertical = matches!(spec.edge, Some(Edge::Left | Edge::Right));
            let axes = match (bar, vertical) {
                // (lock-polish) The compositor sizes a lock surface to its
                // output: its content sizes nothing, and no frame waits
                // for a configure at its content's size, which never comes.
                // (gallery) Nor does what a panel over its whole monitor
                // holds.
                _ if spec.kind == NodeKind::Lock || spec.covers => (false, false),
                (true, true) => (spec.width.is_none(), false),
                (true, false) => (false, spec.height.is_none()),
                _ => (spec.width.is_none(), spec.height.is_none()),
            };
            let content_sized = axes.0 || axes.1;
            // (centred-surface) The axis a panel or OSD anchored to one
            // edge is sized by its content along: the compositor stretches
            // it there, so no change of its content ever resizes it on that
            // axis, and what it holds is laid out and springs inside it as
            // in any larger buffer.
            spec.stretch = {
                let (sx, sy) = strand_scene::placement::stretch_axes(&spec);
                (sx && axes.0, sy && axes.1)
            };
            let stretch = spec.stretch;
            if content_sized {
                self.content_sized.insert(id, axes);
            } else {
                self.content_sized.remove(&id);
            }
            // A surface already showing this node: its scale, and for a bar
            // the length the compositor gave it.
            let shown = self.surfaces.values().find(|s| s.root == id);
            let scale = shown.map_or(Scale::ONE, |s| s.scale);
            let old = self.specs.get(&id);
            let laid_out = shown.is_some_and(|s| s.boxes.is_some());
            let pass = spec.open && (content_sized || !laid_out);
            if !spec.open {
                // Nothing to shape for a surface nobody sees.
                self.spec_wanted.remove(&id);
            }
            // (kept-size) What the content asks for, before a hold, and
            // whether some of its texts are not shaped yet as it lays them
            // out, so that it is a guess.
            let mut asked = None;
            let mut guessed = false;
            let (mut size, overhang, any) = match (&layouts, old) {
                (Some(layouts), _) if dirty.contains(&id) && pass => {
                    let along = shown.map(|s| {
                        let l = s.scale.logical_size(s.size);
                        let o = s.overhang;
                        if vertical {
                            l.h - o.top - o.bottom
                        } else {
                            l.w - o.left - o.right
                        }
                    });
                    let (w, h) = match (bar, vertical) {
                        (true, false) => (along, spec.height),
                        (true, true) => (spec.width, along),
                        _ => (spec.width, spec.height),
                    };
                    // Sized by its texts' estimates until they are
                    // shaped (`TextSizes::estimates`, late-text-dip).
                    let info = TextInfo {
                        shaped: layouts,
                        scale,
                        estimate: true,
                    };
                    // At rest: exiting nodes take their exit pose's size,
                    // and one an exit squeezes keeps its layout at rest,
                    // where it was last laid out (bar-blank-on-exit: as
                    // the painted pass does, or its text would wrap into
                    // a column and the surface ask for its height).
                    if let Some(b) = shown.and_then(|s| s.boxes.as_ref()) {
                        self.anim.hold_exits(&self.tree, id, &b.rects);
                    }
                    let rest = self.anim.rest_sizes(&self.tree, id);
                    let mut pass = |size: RootSize| {
                        let mut b = layout(&self.tree, id, size, &info, &mut self.scrolls, &rest);
                        self.layout_passes += 1;
                        if b.unsettled {
                            // A list measured rows it had only estimated:
                            // its size (and so the surface's) comes from
                            // the second pass, as the painted one does.
                            b = layout(&self.tree, id, size, &info, &mut self.scrolls, &rest);
                            self.layout_passes += 1;
                        }
                        b
                    };
                    let mut b = pass(RootSize::Content {
                        width: w,
                        height: h,
                    });
                    // (overlay-narrow) Wider than the length the
                    // compositor stretches it to, it is drawn at that
                    // length, its texts wrapped there: laid out so, or the
                    // height asked for would be short of what is drawn.
                    // The width it reports stays its content's.
                    if let Some(given) = shown.and_then(SurfaceState::given_width)
                        && stretch.0
                        && b.size.w > given + 0.5
                    {
                        let natural = b.size.w;
                        b = pass(RootSize::Placed {
                            frame: LogicalRect::new(0.0, 0.0, given, MAX_CONTENT_SIZE),
                            width: None,
                            height: h,
                            at: (0.0, 0.0),
                            exact: false,
                            middle: false,
                        });
                        b.size.w = natural;
                    }
                    // Never smaller while something on it moves (a toast
                    // collapsing, its siblings sliding up), or while its
                    // box springs down over a step of its content (growth:
                    // a row gone with no pose, a text shorter): it shrinks
                    // once everything settles.
                    let mut held = false;
                    // Drawn at the size it asked for: one the compositor
                    // gave another size fills it, and never springs.
                    let near = |a: Option<f32>, b: f32| a.is_none_or(|a| (a - b).abs() < 1.0);
                    let drawn = shown
                        .filter(|s| s.painted)
                        .and_then(|s| s.boxes.as_ref()?.rects.get(&id).copied())
                        .filter(|r| {
                            old.is_some_and(|o| {
                                (stretch.0 || near(o.width, r.w))
                                    && (stretch.1 || near(o.height, r.h))
                            })
                        });
                    let steps = drawn.is_some_and(|r| self.steps_down(id, &spec, r, b.size));
                    asked = Some(b.size);
                    // (example-shells) Only a size it was drawn at is held.
                    // The one asked for before its first frame may be an
                    // estimate of texts not shaped yet, and its `enter`
                    // already plays: held, that guess would stay until the
                    // panel settled and resize it in view.
                    let painted = self.surfaces.values().any(|s| s.root == id && s.painted);
                    let texts = if content_sized {
                        natural_texts(&self.tree, id, scale, &b.rects, layouts)
                    } else {
                        Vec::new()
                    };
                    let late = |n: &NodeId, t: &crate::flatten::TextSpec| {
                        !t.text.is_empty()
                            && layouts
                                .get(n)
                                .and_then(|s| pick_part(s, t.part, scale, t.max_width))
                                .is_none()
                    };
                    // A text's lines at the width it wraps to count too.
                    guessed = texts.iter().any(|(n, t)| late(n, t));
                    let unmeasured = texts
                        .iter()
                        .any(|(n, t)| t.max_width.is_none() && late(n, t));
                    // Nor is one in view resized to a guess (a page shown
                    // again): it keeps its size for the moment its texts
                    // take, and their arrival measures it again.
                    if unmeasured
                        && painted
                        && let Some(old) = old
                    {
                        b.size.w = old
                            .width
                            .filter(|_| axes.0 && !stretch.0)
                            .unwrap_or(b.size.w);
                        b.size.h = old
                            .height
                            .filter(|_| axes.1 && !stretch.1)
                            .unwrap_or(b.size.h);
                    }
                    if let Some(old) = old.filter(|_| steps || (painted && self.moving(id))) {
                        // A stretched axis has the compositor's length:
                        // nothing to hold there.
                        let hold = |v: Option<f32>, stretched: bool| {
                            v.filter(|_| !stretched).unwrap_or(0.0)
                        };
                        let (w, h) = (hold(old.width, stretch.0), hold(old.height, stretch.1));
                        held = b.size.w.ceil() < w || b.size.h.ceil() < h;
                        b.size.w = b.size.w.max(w);
                        b.size.h = b.size.h.max(h);
                    }
                    if held {
                        self.held.insert(id);
                    } else {
                        self.held.remove(&id);
                    }
                    if content_sized {
                        let slots = texts.iter().map(|(n, t)| TextSlot::of(*n, t));
                        self.spec_wanted.insert(id, slots.collect());
                        requests.extend(texts);
                    } else {
                        self.spec_wanted.remove(&id);
                    }
                    // `attach:` fillets reach past the box too.
                    let grown = crate::fillet::grow(&self.tree, &b, id, b.overhang);
                    let any = crate::fillet::grow(&self.tree, &b, id, b.reach);
                    (b.size, grown, any)
                }
                (_, Some(old)) => (
                    LogicalSize::new(old.width.unwrap_or(0.0), old.height.unwrap_or(0.0)),
                    old.overhang,
                    old.overhang,
                ),
                _ => (LogicalSize::default(), Insets::default(), Insets::default()),
            };
            // (shadow-buffer) Only a fresh measure is reserved: the last
            // spec's overhang already holds the reserve and the poses'
            // room, and taking it again would add that room once more at
            // every refresh (a fixed-size or closed panel, laid out by
            // its layout pass or not at all).
            let measured = asked.is_some();
            let overhang = if measured {
                self.reserve_reach(id, (spec.kind, spec.covers), overhang, any, size)
            } else {
                overhang
            };
            spec.overhang = crate::fillet::flush(
                &self.tree,
                id,
                within_edges(&spec, centred_overhang(&spec, overhang)),
            );
            // (kept-size) And one whose size springs keeps, on any axis its
            // content sizes, the largest size its name has had, on every
            // output: a compositor may animate a layer surface's every
            // resize, drawing the new buffer stretched from the old box for
            // a moment (Hyprland), so a panel that springs open and closed
            // must not resize to do it. Its box moves inside the buffer, and
            // input follows the box. (example-shells) So does one that a box
            // inside it springs, however deep: it resizes all the same.
            let keeps = spec.open
                && matches!(spec.kind, NodeKind::Panel | NodeKind::Osd)
                && content_sized
                && size_springs(&self.tree, id, (true, true))
                && !matches!(spec.exclusive, strand_scene::Exclusive::Auto);
            if keeps {
                // Only what the content asked for is kept. A hold, a guess
                // or a pass that reuses the last size is no need of its own:
                // the size a surface holds while its box springs down from
                // a config's old size is not kept under the new one.
                let (kw, kh) = self.kept.entry(spec.namespace()).or_default();
                let (w, h) = (*kw, *kh);
                let asked = asked.filter(|_| !guessed);
                if axes.0 && !stretch.0 {
                    *kw = asked.map_or(*kw, |a| kw.max(a.w.ceil()));
                    size.w = size.w.max(*kw);
                }
                if axes.1 && !stretch.1 {
                    *kh = asked.map_or(*kh, |a| kh.max(a.h.ceil()));
                    size.h = size.h.max(*kh);
                }
                self.kept_changed |= (w, h) != (*kw, *kh);
            }
            if stretch != (false, false) || keeps {
                self.spanned.insert(id);
            } else {
                self.spanned.remove(&id);
            }
            if content_sized {
                // Capped: content taller than any output (a list with no
                // `max_height`, a long body) never asks for a buffer of
                // its full size; the output's own size caps it further
                // where the surface is placed.
                let cap = |v: f32| v.ceil().clamp(1.0, MAX_CONTENT_SIZE);
                let (w, h) = (cap(size.w), cap(size.h));
                match (bar, vertical) {
                    (true, false) => spec.height = Some(h),
                    (true, true) => spec.width = Some(w),
                    _ => {
                        spec.width.get_or_insert(w);
                        spec.height.get_or_insert(h);
                    }
                }
            }
            self.record_spec(id, spec);
        }
        let gone: Vec<NodeId> = self
            .specs
            .keys()
            .filter(|id| !live.contains(id))
            .copied()
            .collect();
        for id in gone {
            self.specs.remove(&id);
            self.surface_changes.push((id, SurfaceChange::Removed));
        }
        self.content_sized.retain(|id, _| live.contains(id));
        self.window_sized.retain(|id, _| live.contains(id));
        self.window_framed.retain(|id| live.contains(id));
        self.window_let_go.retain(|id| live.contains(id));
        self.held.retain(|id| live.contains(id));
        self.shadow_held.retain(|id| live.contains(id));
        self.reserved.retain(|id, _| live.contains(id));
        self.held_reach.retain(|id, _| live.contains(id));
        self.opening.retain(|id| live.contains(id));
        self.closing_content.retain(|id, _| live.contains(id));
        self.leaving.retain(|id| live.contains(id));
        self.lock_settled.retain(|id, _| live.contains(id));
        self.spec_wanted.retain(|id, _| live.contains(id));
        if !requests.is_empty() && self.request_text(&requests) {
            // Shaped inline: size the surfaces with it at once.
            self.spec_dirty
                .extend(requests.iter().filter_map(|(n, _)| self.tree.root_of(*n)));
            self.refresh_specs();
        }
        self.refresh_size_holds();
    }

    /// The laid-out box of `anchor`, a popup's anchor element, on a
    /// surface showing `root`, the surface node it is in: the popup's
    /// `anchor_rect`.
    fn anchor_box(&self, anchor: NodeId, root: NodeId) -> Option<LogicalRect> {
        self.surfaces
            .values()
            .filter(|s| s.root == root)
            .find_map(|s| s.boxes.as_ref()?.rects.get(&anchor).copied())
    }

    /// (centred-surface) Where the open popup `popup` keeps its anchor when
    /// its element's box becomes `now`: the box it was placed at while
    /// the middle of the box has moved under a pixel on the axis it is
    /// centred across. A pill's width changing moves its middle by at most
    /// half a pixel of rounding, which is no reason to move what hangs
    /// from it.
    fn steady_anchor(&self, popup: NodeId, now: LogicalRect) -> LogicalRect {
        let Some(old) = self.specs.get(&popup).filter(|s| s.open) else {
            return now;
        };
        let Some(was) = old.anchor_rect else {
            return now;
        };
        let parent = old.parent.and_then(|p| self.specs.get(&p));
        let (fx, fy) = resize_share(old, parent);
        let near = |a: f32, al: f32, b: f32, bl: f32| ((a + al / 2.0) - (b + bl / 2.0)).abs() < 1.0;
        let same = |a: f32, b: f32| (a - b).abs() < 0.5;
        let across = if fx == 0.5 {
            same(was.y, now.y) && same(was.h, now.h) && near(was.x, was.w, now.x, now.w)
        } else if fy == 0.5 {
            same(was.x, now.x) && same(was.w, now.w) && near(was.y, was.h, now.y, now.h)
        } else {
            false
        };
        if across { was } else { now }
    }

    /// (popup-boot-wake) `root` was laid out: a popup anchored in it
    /// that waits for its anchor's box (`anchor_rect` none, so the
    /// surface manager has not made it) and now has one is re-resolved
    /// by the next spec refresh, which the frame or wake that laid it
    /// out runs (`release_holds`), so the host makes the popup at once
    /// rather than at an unrelated wake (a bar with no text has none
    /// at boot). An anchor that moves keeps its popup where it was until
    /// the next refresh, as before: following it here would reposition
    /// (or, below `xdg_wm_base` 3, make again) the popup every frame
    /// it springs.
    ///
    /// (growth) Once `root` rests (nothing on it springs, nor its box over
    /// a step, and it is laid out in the buffer it asked for), a popup
    /// whose anchor's box is not the one it was placed at is re-resolved
    /// too: its anchor was last read from a pass laid out in a buffer the
    /// surface was leaving (a preview pass before its configure squeezes
    /// or moves what the old buffer holds), or while it moved.
    pub(super) fn place_waiting_popups(&mut self, root: NodeId) {
        let rest = !self.anim.sizes_moving(&self.tree, root)
            && !self.anim.size_pending(&self.tree, root)
            && !self.held.contains(&root)
            && self
                .surfaces
                .values()
                .filter(|s| s.root == root)
                .all(|s| !s.awaits && s.boxes.is_some());
        let moved = |a: LogicalRect, b: LogicalRect| {
            [(a.x, b.x), (a.y, b.y), (a.w, b.w), (a.h, b.h)]
                .iter()
                .any(|(p, q)| (p - q).abs() > 0.5)
        };
        let waiting: Vec<(NodeId, Option<LogicalRect>)> = self
            .specs
            .iter()
            .filter(|(_, s)| {
                s.kind == NodeKind::Popup
                    && s.parent == Some(root)
                    && (s.anchor_rect.is_none() || rest)
            })
            .map(|(id, s)| (*id, s.anchor_rect))
            .collect();
        for (id, placed) in waiting {
            let anchor = self.tree.get(id).and_then(|n| n.parent);
            let Some(now) = self
                .pointing
                .held_anchor(id)
                .or_else(|| anchor.and_then(|a| self.anchor_box(a, root)))
            else {
                continue;
            };
            if placed.is_none_or(|p| moved(p, now)) {
                self.spec_dirty.insert(id);
            }
        }
    }

    /// Records `spec` as the spec of surface node `id`, reporting a
    /// change; shown surfaces lay out again inside a new overhang.
    pub(super) fn record_spec(&mut self, id: NodeId, spec: SurfaceSpec) {
        let change = match self.specs.get(&id) {
            None => SurfaceChange::Created(spec.clone()),
            Some(old) if *old != spec => SurfaceChange::Updated {
                recreate: old.needs_recreate(&spec),
                spec: spec.clone(),
            },
            Some(_) => return,
        };
        for s in self.surfaces.values_mut() {
            if s.root == id && s.overhang != spec.overhang {
                s.overhang = spec.overhang;
                s.mark_layout();
            }
        }
        self.surface_changes.push((id, change));
        self.specs.insert(id, spec);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(kind: NodeKind, props: &[(Prop, &str)]) -> SurfaceSpec {
        SurfaceSpec::resolve(kind, |p| {
            props
                .iter()
                .find(|(q, _)| *q == p)
                .map(|(_, v)| strand_scene::PropValue::Keyword((*v).into()))
        })
    }

    /// (popup-shrink) Where a resized surface's box stays, as the surface
    /// manager places it (strand-surface placement.rs `layer_config`,
    /// `popup_config`, `popup_request`): a layer surface by its anchor
    /// and a panel's `attach:`; a popup by the side facing its anchor,
    /// centred across it unless it is a submenu beside its row.
    #[test]
    fn a_resized_box_stays_where_the_surface_manager_keeps_it() {
        let bar = spec(NodeKind::Bar, &[]);
        let bottom_bar = spec(NodeKind::Bar, &[(Prop::Edge, "bottom")]);
        let panel = spec(NodeKind::Panel, &[]);
        let popup = spec(NodeKind::Popup, &[]);
        let cases: [(SurfaceSpec, Option<&SurfaceSpec>, (f32, f32)); 9] = [
            (panel.clone(), None, (0.5, 0.5)),
            (
                spec(NodeKind::Osd, &[(Prop::Anchor, "bottom_right")]),
                None,
                (1.0, 1.0),
            ),
            (
                spec(NodeKind::Panel, &[(Prop::Attach, "top")]),
                None,
                (0.5, 0.0),
            ),
            // Below a top bar: its top stays, centred across.
            (popup.clone(), Some(&bar), (0.5, 0.0)),
            (popup.clone(), Some(&bottom_bar), (0.5, 1.0)),
            (popup.clone(), Some(&panel), (0.5, 0.0)),
            // A submenu: beside its row, level with its top.
            (popup.clone(), Some(&popup), (0.0, 0.0)),
            (
                spec(NodeKind::Popup, &[(Prop::Anchor, "left")]),
                Some(&popup),
                (1.0, 0.0),
            ),
            (
                spec(NodeKind::Popup, &[(Prop::Attach, "left")]),
                Some(&panel),
                (0.0, 0.5),
            ),
        ];
        for (s, parent, want) in cases {
            assert_eq!(resize_share(&s, parent), want, "{s:?} in {parent:?}");
        }
    }

    /// A box keeps its share of a resize in whole pixels, a centred one
    /// at half its size taken down as the compositor places it.
    #[test]
    fn a_resized_box_moves_by_whole_pixels() {
        use crate::layout::edge_shift;
        for (from, to, share, want) in [
            (221.0, 150.0, 0.5, 35.0),
            (150.0, 221.0, 0.5, -35.0),
            (220.0, 160.0, 0.5, 30.0),
            (101.0, 40.0, 0.5, 30.0),
            // A buffer's logical size at scale 1.5 (332 px for 221).
            (221.333, 150.0, 0.5, 35.0),
            (221.0, 150.0, 1.0, 71.0),
            (150.0, 221.0, 1.0, -71.0),
            (221.0, 150.0, 0.0, 0.0),
        ] {
            assert_eq!(
                edge_shift(from, to, share),
                want,
                "{from} -> {to} at {share}"
            );
        }
    }
}
