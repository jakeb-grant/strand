//! Surfaces attached to the renderer: attach, configure, detach, and
//! hit testing their last frame.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::time::Duration;
use strand_scene::time::Instant;

use strand_scene::{Damage, LogicalPoint, LogicalRect, NodeId, Scale, Size, SurfaceId};

use super::{Renderer, SurfaceState};

impl Renderer {
    /// `node`'s laid-out box on `surface`, in surface logical pixels
    /// (before paint offsets).
    pub fn node_rect(&self, surface: SurfaceId, node: NodeId) -> Option<LogicalRect> {
        self.surfaces
            .get(&surface)?
            .boxes
            .as_ref()?
            .rects
            .get(&node)
            .copied()
    }

    /// (m6-owner-fixes) `at`, a point on `surface`, moved into `node`'s
    /// laid-out box ([`Renderer::node_rect`]): the paint offsets (`x`,
    /// `y`, a glide) and transforms (`scale`, `rotate`) the node was last
    /// drawn with, its own and its ancestors', are undone, so a slider or
    /// a `segmented` reads the pointer where it is drawn (spec.md 6.7:
    /// input follows the drawn shape). `at` unchanged when the node was
    /// not drawn there.
    pub fn to_laid(&self, surface: SurfaceId, node: NodeId, at: LogicalPoint) -> LogicalPoint {
        let Some(s) = self.surfaces.get(&surface) else {
            return at;
        };
        let (Some(laid), Some(h)) = (
            self.node_rect(surface, node),
            s.hits.iter().rev().find(|h| h.node == node),
        ) else {
            return at;
        };
        let k = s.scale.as_f64();
        let mut p = vello_cpu::kurbo::Point::new(at.x as f64 * k, at.y as f64 * k);
        if let Some(inv) = h.inverse {
            p = inv * p;
        }
        let x = laid.x as f64 + (p.x - (h.rect.x0 + h.grow)) / k;
        let y = laid.y as f64 + (p.y - (h.rect.y0 + h.grow)) / k;
        if !(x.is_finite() && y.is_finite()) {
            return at;
        }
        LogicalPoint::new(x as f32, y as f32)
    }

    /// (M4) `node` on `surface` drawn alone, at rest (not lifted, no
    /// glide), at the surface's scale and with what it inherits there:
    /// the icon that follows the pointer while the compositor carries a
    /// drag out of the surface. `None` when it is not laid out there or
    /// has no area on it.
    pub fn drag_image(
        &mut self,
        surface: SurfaceId,
        node: NodeId,
    ) -> Option<strand_scene::DragImage> {
        let rect = self.node_rect(surface, node)?;
        let s = self.surfaces.get(&surface)?;
        let (size, scale) = (s.size, s.scale);
        let time = s.painted_time.unwrap_or_default();
        let x0 = scale.round(rect.x).clamp(0, size.w as i64);
        let y0 = scale.round(rect.y).clamp(0, size.h as i64);
        let x1 = scale.round(rect.x + rect.w).clamp(0, size.w as i64);
        let y1 = scale.round(rect.y + rect.h).clamp(0, size.h as i64);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let box_ = strand_scene::Rect::from_edges(x0, y0, x1, y1);
        let layouts = self.shaped();
        let still = self.anim.hold_still(node);
        // A frame that commits nothing: no clock, play or glide moves.
        self.anim.begin(time, None, false);
        let f = match self.surfaces.get(&surface).and_then(|s| s.boxes.as_ref()) {
            Some(boxes) => crate::flatten::flatten(
                &self.tree,
                node,
                size,
                scale,
                &layouts,
                boxes,
                &mut self.anim,
                &self.extras,
            ),
            None => crate::flatten::Flattened::default(),
        };
        self.anim.release(node, still);
        // Drawn into a buffer of the box's size, the surface's pixels
        // from its corner on.
        let (w, h) = (box_.w as usize, box_.h as usize);
        let mut pixels = vec![0u8; w * h * 4];
        let target = strand_scene::PaintTarget::new(
            &mut pixels,
            Size::new(box_.w, box_.h),
            box_.w * 4,
            scale,
            0,
        )
        .ok()?;
        let mut target = target.at(time);
        self.raster.paint_window(
            &f.items,
            &Damage::from_rect(box_),
            &self.atlas,
            scale,
            &mut target,
            strand_scene::Rect::from_size(size),
            (x0, y0),
        );
        Some(strand_scene::DragImage {
            size: Size::new(box_.w, box_.h),
            scale,
            origin: LogicalPoint::new(scale.to_logical(x0 as f64), scale.to_logical(y0 as f64)),
            pixels,
        })
    }

    /// (report) `surface`'s scene drawn whole by the CPU into a fresh
    /// buffer at its size and scale, at the time of its last painted
    /// frame, as a frame that commits nothing (no clock, play or glide
    /// moves): a glitch report's frame of a surface the GPU presents,
    /// whose pixels are the swapchain's (docs/architecture.md, "Glitch
    /// reports"). The same full repaint eval's `redraw` compares against.
    /// `None` before its first layout.
    pub fn repaint_offscreen(&mut self, surface: SurfaceId) -> Option<strand_scene::FramePixels> {
        let s = self.surfaces.get(&surface)?;
        let (root, size, scale) = (s.root, s.size, s.scale);
        if size.is_empty() {
            return None;
        }
        let time = s.painted_time.unwrap_or_default();
        let layouts = self.shaped();
        self.anim.begin(time, None, false);
        let boxes = self.surfaces.get(&surface).and_then(|s| s.boxes.as_ref())?;
        let f = crate::flatten::flatten(
            &self.tree,
            root,
            size,
            scale,
            &layouts,
            boxes,
            &mut self.anim,
            &self.extras,
        );
        let stride = size.w * strand_scene::BYTES_PER_PIXEL;
        let mut pixels = vec![0u8; stride as usize * size.h as usize];
        let target = strand_scene::PaintTarget::new(&mut pixels, size, stride, scale, 0).ok()?;
        let mut target = target.at(time);
        self.raster.paint_window(
            &f.items,
            &Damage::full(size),
            &self.atlas,
            scale,
            &mut target,
            strand_scene::Rect::from_size(size),
            (0, 0),
        );
        strand_scene::FramePixels::from_argb(&pixels, size, stride, scale)
    }

    /// (replay-owner) Every node `surface`'s last painted frame drew, in
    /// paint order, or hid (at opacity or scale 0, inside a subtree
    /// playing its exit, cut out by a clip): its box and opacity, and how
    /// far each moves over the next frame period, with when that frame
    /// was drawn, for a glitch report (docs/architecture.md, "Glitch
    /// reports"). Computed on demand by flattening the surface again at
    /// that frame's time, and once more a period later, as frames that
    /// commit nothing, as [`Renderer::repaint_offscreen`] does: what is
    /// in flight is peeked, nothing starts or settles, and no frame pays
    /// for it. `None` before its first layout.
    pub fn drawn_nodes(&mut self, surface: SurfaceId) -> Option<crate::DrawnFrame> {
        let s = self.surfaces.get(&surface)?;
        let (root, size, scale) = (s.root, s.size, s.scale);
        if size.is_empty() {
            return None;
        }
        let time = s.painted_time.unwrap_or_default();
        let period = self.clocks.period(surface);
        let drawn_at = s
            .painted_time
            .filter(|t| !t.is_zero())
            .and_then(|t| self.clocks.instant_of(surface, t));
        let layouts = self.shaped();
        self.anim.set_period(period);
        let at = |r: &mut Renderer, t: Duration| -> Option<Vec<crate::DrawnNode>> {
            r.anim.begin(t, None, false);
            let boxes = r.surfaces.get(&surface).and_then(|s| s.boxes.as_ref())?;
            crate::flatten::flatten_drawn(
                &r.tree,
                root,
                size,
                scale,
                &layouts,
                boxes,
                &mut r.anim,
                &r.extras,
            )
            .drawn
        };
        let mut nodes = at(self, time)?;
        // A frame at time zero snaps everything: nothing is in flight.
        if !time.is_zero()
            && let Some(next) = at(self, time + period)
        {
            for n in &mut nodes {
                let Some(m) = next.iter().find(|m| m.node == n.node) else {
                    continue;
                };
                let (a, b) = (n.rect, m.rect);
                n.travel = [
                    (a.x - b.x).abs(),
                    (a.y - b.y).abs(),
                    (a.x + a.w - b.x - b.w).abs(),
                    (a.y + a.h - b.y - b.h).abs(),
                ]
                .into_iter()
                .fold(0.0, f32::max);
                n.fade = (n.opacity - m.opacity).abs();
            }
        }
        // Left as the frame drawn: a preview after this one reads it.
        self.anim.begin(time, None, false);
        Some(crate::DrawnFrame {
            drawn_at,
            period,
            nodes,
        })
    }

    /// (report) The local files the renderer draws for mounted nodes:
    /// images and icons its surfaces' last frames drew (an icon as the
    /// theme's file a lookup finds now), and each `svg` and `lottie`
    /// node's file. A glitch report copies them
    /// (docs/architecture.md, "Glitch reports"). (report review) Taken
    /// cheaply here; [`crate::image::DrawnSources::files`] resolves them,
    /// sorted and each once, on the thread that writes the report.
    pub fn image_sources(&self) -> crate::image::DrawnSources {
        use crate::media::Source;
        let mut out = self.extras.images.drawn();
        for src in self.extras.media.sources.values() {
            let file = match src {
                Source::Svg(s) => s.local_file(),
                Source::Lottie(l) => l.local_file(),
                _ => None,
            };
            out.files.extend(file);
        }
        out
    }

    /// (M5, the inspector) The surfaces that show `node`: those attached at the nearest
    /// surface root at or above it (one per output for a bar on several;
    /// a popup's own surface, not its anchor's, for a node inside a
    /// popup). Empty when no attached surface shows it. Logic names
    /// nodes, never surfaces, so main resolves the inspector's highlight
    /// and layout requests through this (decisions.md m5-w0-harden).
    pub fn surfaces_of(&self, node: NodeId) -> Vec<SurfaceId> {
        let mut at = Some(node);
        while let Some(id) = at {
            let shown: Vec<SurfaceId> = self
                .surfaces
                .iter()
                .filter(|(_, s)| s.root == id)
                .map(|(sid, _)| *sid)
                .collect();
            if !shown.is_empty() {
                return shown;
            }
            at = self.tree.get(id).and_then(|n| n.parent);
        }
        Vec::new()
    }

    /// Paints the subtree under `root` (a surface node) into `surface`.
    pub fn attach_surface(&mut self, surface: SurfaceId, root: NodeId) {
        self.surfaces.insert(
            surface,
            SurfaceState {
                root,
                size: Size::default(),
                scale: Scale::ONE,
                prev_scale: None,
                records: BTreeMap::new(),
                order: Vec::new(),
                history: VecDeque::new(),
                valid: false,
                painted: false,
                wait_until: None,
                wait_paused: Duration::ZERO,
                text_deadline: None,
                awaiting_text: false,
                text_held_since: None,
                text_came: None,
                new_text_until: None,
                painted_at: None,
                sampled_at: None,
                dirty: true,
                opaque: Damage::new(),
                time: Duration::ZERO,
                drawn: HashSet::new(),
                cache: None,
                posed: None,
                painted_regions: None,
                wanted: Vec::new(),
                boxes: None,
                layout_dirty: true,
                hits: Vec::new(),
                hits_moved: false,
                query_hold: None,
                query_held: false,
                size_hold: None,
                awaits: false,
                awaited: None,
                size_paused: Duration::ZERO,
                animating: false,
                anim_layout: false,
                boxes_moved: true,
                laid_now: false,
                quiet_until: None,
                quiet_gap: false,
                flip: HashSet::new(),
                flip_all: false,
                flip_open: None,
                flip_drawn: true,
                flip_settled: true,
                laid_frame: None,
                laid_size: None,
                drawn_boxes: None,
                flip_shifts: None,
                text_arrived: false,
                unpainted: HashSet::new(),
                step_due: false,
                step_started: false,
                step_flip: None,
                painted_time: None,
                overhang: self
                    .specs
                    .get(&root)
                    .map(|s| s.overhang)
                    .unwrap_or_default(),
            },
        );
        self.raster.set_surfaces(self.surfaces.len());
        self.refresh_size_holds();
        // A surface attached while a swap springs: its `set { }` scopes
        // were not played through.
        self.check_new_scopes(&[root], Some(surface));
    }

    /// Forces a full repaint of `surface` on its next paint (for example
    /// after a painted buffer could not be committed).
    pub fn invalidate(&mut self, surface: SurfaceId) {
        if let Some(s) = self.surfaces.get_mut(&surface) {
            s.valid = false;
            s.dirty = true;
        }
    }

    /// (lock-4k) How long `surface`'s first frame waits for its text: the
    /// first-frame wait, at most [`LOCK_FIRST_FRAME_TEXT_WAIT`] for a
    /// lock's.
    ///
    /// [`LOCK_FIRST_FRAME_TEXT_WAIT`]: super::LOCK_FIRST_FRAME_TEXT_WAIT
    pub(super) fn first_wait(&self, surface: SurfaceId) -> Duration {
        if self.lock_rooted(surface) {
            self.first_frame_wait.min(super::LOCK_FIRST_FRAME_TEXT_WAIT)
        } else {
            self.first_frame_wait
        }
    }

    /// (lock-4k) `surface` shows a lock (its root is a `lock`).
    pub(super) fn lock_rooted(&self, surface: SurfaceId) -> bool {
        self.surfaces
            .get(&surface)
            .and_then(|s| self.tree.get(s.root))
            .is_some_and(|n| n.kind == strand_scene::NodeKind::Lock)
    }

    /// Tells the renderer a surface's buffer size and scale before its first
    /// paint, so text can be shaped ahead of the first frame.
    ///
    /// Until its first paint, a surface whose text is still being shaped
    /// does not ask for a frame (no frame without its text at boot or on
    /// hotplug) for up to the first-frame wait; see
    /// [`Renderer::frame_deadline`].
    pub fn configure_surface(&mut self, surface: SurfaceId, size: Size, scale: Scale) {
        let wait = self.first_wait(surface);
        if let Some(s) = self.surfaces.get_mut(&surface) {
            let had = s.given_width();
            s.resize(size, scale);
            // (overlay-narrow) Stretched to a width its content does not
            // fit, now or before: its height is asked for as laid out at
            // the new one.
            if let Some(spec) = self.specs.get(&s.root)
                && spec.stretch.0
                && let Some(content) = spec.width
            {
                let fits = |given: Option<f32>| given.map_or(content, |g| g.min(content));
                if (fits(had) - fits(s.given_width())).abs() > 0.5 {
                    self.spec_dirty.insert(s.root);
                }
            }
            // (growth) The configure it awaited came (at that size or
            // another).
            s.awaits = false;
            if !s.painted && s.wait_until.is_none() && size != Size::default() {
                s.wait_until = Some(Instant::now() + wait);
                s.wait_paused = Duration::ZERO;
            }
        }
        self.prune_scales();
        self.update();
    }

    pub fn detach_surface(&mut self, surface: SurfaceId) {
        let root = self.surfaces.get(&surface).map(|s| s.root);
        self.pointer_detached(surface, root);
        if let Some(root) = self.surfaces.remove(&surface).map(|s| s.root)
            && !self.surfaces.values().any(|s| s.root == root)
        {
            // (integration-r7) Where it lay, for the boxes it leaves.
            let place = self.extras.origins.get(&root).cloned();
            self.extras.placed.remove(&root);
            self.resolve_origins();
            // Its morph boxes left the screen with its last frame, where
            // it lay then.
            let now = self.now();
            self.anim.shared_hidden(root, place, now);
        }
        self.forget_fade(surface);
        #[cfg(feature = "gpu")]
        self.gpu_detached(surface);
        self.extras.images.forget(surface);
        self.lock_settle.remove(&surface);
        self.reap_exits();
        self.bounds.remove(&surface);
        self.facts_sent.retain(|(s, _), _| *s != surface);
        self.last_damage.remove(&surface);
        #[cfg(feature = "eval-hooks")]
        self.probe.last.remove(&surface);
        self.frame_stats.forget(surface);
        self.inspect.forget(surface);
        self.raster.set_surfaces(self.surfaces.len());
        self.prune_scales();
        self.prune_texts();
    }

    /// The nodes under the logical `point` of `surface` in its last
    /// painted frame, innermost first, ending at the surface's root (just
    /// the root when nothing is there). A node is hit inside its laid-out
    /// rounded box, grown by `hit: grow(n)` and cut by the clip of a
    /// `scroll`, `list` or `clip: true` ancestor; the topmost in paint
    /// order wins (children over their parent, later siblings over
    /// earlier ones), among the nodes still in the tree. Shadows are not
    /// part of a node's shape. Empty for an unknown surface.
    pub fn hit(&self, surface: SurfaceId, point: LogicalPoint) -> Vec<NodeId> {
        let Some(s) = self.surfaces.get(&surface) else {
            return Vec::new();
        };
        let k = s.scale.as_f64();
        let (x, y) = (point.x as f64 * k, point.y as f64 * k);
        // A shape of the last frame whose node has gone since (rows
        // logic unmounted, the next frame not painted yet) is not there
        // to hit: what lay under it is, so a wheel over a list whose
        // window just moved still finds the list.
        let best = s
            .hits
            .iter()
            .rev()
            .find(|h| h.contains(x, y) && self.tree.get(h.node).is_some())
            .map(|h| h.node);
        let mut chain = Vec::new();
        let mut cur = best.unwrap_or(s.root);
        loop {
            chain.push(cur);
            if cur == s.root {
                break;
            }
            match self.tree.get(cur).and_then(|n| n.parent) {
                Some(p) => cur = p,
                None => break,
            }
        }
        chain
    }

    /// (still-pointer) Whether a frame painted since the last call moved
    /// `surface`'s hit boxes with the pointer on it: what is under the
    /// pointer may have changed though it has not moved. A surface with no
    /// pointer on it never asks.
    pub fn take_hits_moved(&mut self, surface: SurfaceId) -> bool {
        self.surfaces
            .get_mut(&surface)
            .is_some_and(|s| std::mem::take(&mut s.hits_moved))
    }

    /// (M5, the inspector) `surface`'s root node, scale and the hit
    /// shapes of its last painted frame, in paint order (`crate::inspect`).
    pub(crate) fn painted_hits(
        &self,
        surface: SurfaceId,
    ) -> Option<(NodeId, strand_scene::Scale, &[crate::flatten::HitBox])> {
        let s = self.surfaces.get(&surface)?;
        Some((s.root, s.scale, &s.hits))
    }

    /// (M5, the inspector) Every surface paints again (the outline or
    /// the flash changed); what each frame flattened stays good.
    pub(crate) fn repaint_all(&mut self) {
        for s in self.surfaces.values_mut() {
            s.dirty = true;
        }
    }
}
