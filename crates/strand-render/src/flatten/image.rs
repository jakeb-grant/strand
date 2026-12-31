//! `icon` and `image` nodes in the display list.

use std::collections::hash_map::DefaultHasher;

use strand_scene::{Color, NodeKind, Prop, PropValue, Rect};
use vello_cpu::kurbo::{self, BezPath, RoundedRectRadii};

use super::paint::radii_zero;
use super::{Flattener, Item, TokenScope};
use crate::tree::Node;

/// The decode an `image` or `icon` of `kind` in the pixel box `phys`
/// draws: `None` with no `source`.
pub(super) fn image_key(
    kind: NodeKind,
    source: Option<&PropValue>,
    fit: Option<&PropValue>,
    phys: Rect,
    scale: strand_scene::Scale,
) -> Option<crate::image::ImageKey> {
    let source = match source {
        Some(PropValue::Text(t)) if !t.trim().is_empty() => t.clone(),
        Some(PropValue::Keyword(k)) => k.clone(),
        _ => return None,
    };
    let fit = match fit {
        Some(PropValue::Keyword(k)) => crate::image::Fit::from_name(k).unwrap_or_default(),
        _ => crate::image::Fit::default(),
    };
    let (w, h) = crate::image::decode_size(phys.w, phys.h, fit);
    Some(crate::image::ImageKey {
        source,
        icon: kind == NodeKind::Icon,
        w,
        h,
        fit,
        scale: scale.as_f32().ceil().clamp(1.0, 8.0) as u16,
        frame: 0,
    })
}

/// (picture-swap) Which side of a swap waits ([`Flattener::swap_waits`]).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Waits {
    /// The image coming in: not drawn.
    In,
    /// The one leaving: it stands.
    Out,
}

impl Flattener<'_> {
    /// (picture-swap) Whether `node` waits in this frame for a picture
    /// that takes another's place: an entering `image` over a sibling
    /// `image` that leaves and has not started to, while the new one
    /// cannot be shown as it will look ([`ImageStore::shows`]); both
    /// start in the first frame it can. Only an `image` itself: a page or
    /// a card with pictures in it would open late. Nor one whose pose
    /// changes a size, which layout plays.
    ///
    /// [`ImageStore::shows`]: crate::image::ImageStore::shows
    pub(super) fn swap_waits(&self, node: &Node) -> Option<Waits> {
        if node.kind != NodeKind::Image {
            return None;
        }
        let entering = self.anim.enter_starts(node.id);
        if !entering && !self.anim.exit_unplayed(node.id) {
            return None;
        }
        let at = |id| self.boxes.rects.get(&id).copied();
        let own = at(node.id)?;
        let paired = |id: strand_scene::NodeId| {
            id != node.id
                && self.tree.get(id).is_some_and(|n| n.kind == NodeKind::Image)
                && at(id).is_some_and(|r| r.intersect(own).is_some())
        };
        let siblings = &self.tree.get(node.parent?)?.children;
        let late = |id| self.anim.may_wait(id) && !self.picture_shows(id);
        if entering {
            let over = |id: &strand_scene::NodeId| {
                self.tree.is_ghost(*id) && self.anim.exit_unplayed(*id) && paired(*id)
            };
            (late(node.id) && siblings.iter().any(over)).then_some(Waits::In)
        } else {
            let under = |id: &strand_scene::NodeId| paired(*id) && late(*id);
            (self.tree.is_ghost(node.id) && siblings.iter().any(under)).then_some(Waits::Out)
        }
    }

    /// (picture-swap) Whether image `id`'s picture can be shown at its
    /// laid-out size as it will look; true for one with no picture.
    fn picture_shows(&self, id: strand_scene::NodeId) -> bool {
        let (Some(node), Some(laid)) = (self.tree.get(id), self.boxes.rects.get(&id)) else {
            return true;
        };
        let tables = super::scope_tables(self.tree, id);
        let scope = TokenScope::new(&tables);
        let get = |p: Prop| node.get(p).and_then(|v| scope.resolve(v));
        let (source, fit) = (get(Prop::Source), get(Prop::Fit));
        let phys = self.scale.snap_rect(*laid);
        image_key(
            node.kind,
            source.as_deref(),
            fit.as_deref(),
            phys,
            self.scale,
        )
        .is_none_or(|k| self.extras.images.shows(&k))
    }

    /// Draws an `icon` or `image` node's source at its box's size, clipped
    /// to its rounded box; asks for it to be decoded when it is not yet.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn image<'v>(
        &mut self,
        node: &Node,
        get: &impl Fn(Prop) -> Option<&'v PropValue>,
        frame: kurbo::Rect,
        phys: Rect,
        box_path: &BezPath,
        r: &RoundedRectRadii,
        color: Color,
        scope: &strand_scene::TokenScope,
        time: Option<strand_scene::TimeContext>,
        sig: &mut DefaultHasher,
        ink: &mut Rect,
    ) {
        let Some(mut key) = image_key(
            node.kind,
            get(Prop::Source),
            get(Prop::Fit),
            phys,
            self.scale,
        ) else {
            return;
        };
        let (source, icon, fit) = (key.source.clone(), key.icon, key.fit);
        let first = key.clone();
        // (M4) An animated image draws the frame its time shows, and asks
        // for the next one ahead of its tick.
        if !icon && let Some(tl) = self.extras.images.timeline(&key.source) {
            // A finite loop count played out leaves no clock: the node's
            // own time still says it is over.
            let t = match time {
                Some(cx) => cx.t,
                None => self.anim.time_of(node.id, crate::clock::Rate::Refresh).0.t,
            };
            key.frame = tl.frame_at(t);
            let n = tl.delays.len() as u32;
            if n > 1 && !tl.done(t) {
                self.out.images.push(crate::image::ImageKey {
                    frame: (key.frame + 1) % n,
                    ..key.clone()
                });
            }
        }
        let failed = matches!(self.extras.images.get(&key), Some(Err(_)));
        #[cfg(feature = "eval-hooks")]
        let stand_in = !matches!(self.extras.images.get(&key), Some(Ok(_)));
        let decoded = match self.extras.images.get(&key) {
            Some(Ok(d)) => Some(d.clone()),
            Some(Err(_)) => None,
            // Not decoded at this size yet (a size springs, or the decode
            // is on its way): the latest decode at another size is drawn
            // scaled into the box meanwhile.
            None => self.extras.images.stand_in(&key).map(|(k, d)| {
                let d = d.clone();
                self.out.images.push(k.clone());
                d
            }),
        };
        // (picture-swap) Not a thumbnail blown up to the box.
        let shows = self.extras.images.shows(&key);
        self.out.images.push(key);
        // (M4) An image swap under `transition:`: the old source under
        // the new one, which comes in through the mask once decoded
        // (`crate::effects::transition`).
        let decode = {
            use crate::effects::transition::Decode;
            match failed {
                true => Decode::Failed,
                false if shows => Decode::Ready,
                false => Decode::Waiting,
            }
        };
        let swap = (node.kind == NodeKind::Image)
            .then(|| self.anim.image_swap(node, &source, decode, scope))
            .flatten();
        let old = swap.as_ref().and_then(|(from, _)| {
            let k = crate::image::ImageKey {
                source: from.clone(),
                ..first.clone()
            };
            let d = match self.extras.images.get(&k) {
                Some(Ok(d)) => Some((d.clone(), from.clone())),
                _ => None,
            };
            self.out.images.push(k);
            d
        });
        if decoded.is_none() && old.is_none() {
            return;
        }
        let clip = (!radii_zero(r)).then(|| self.marker(Item::PushClip(box_path.clone())));
        if let Some(i) = clip {
            self.group_bounds(i, phys);
        }
        let rect = kurbo::Rect::new(
            frame.x0,
            frame.y0,
            frame.x0 + phys.w as f64,
            frame.y0 + phys.h as f64,
        );
        let mut draw = |this: &mut Self,
                        d: crate::image::Decoded,
                        sig: &mut DefaultHasher,
                        _stand_in: bool,
                        _file: &str| {
            // Placed by the node's own fit, a stand-in decoded by another
            // fit included (stand-in-fit).
            let (dx, dy, dw, dh) = d.placed_for(rect.x0, rect.y0, rect.width(), rect.height(), fit);
            #[cfg(feature = "eval-hooks")]
            if this.trace.is_some() {
                let s = this.scale.as_f64();
                let lg = |x: f64, y: f64, w: f64, h: f64| {
                    strand_scene::LogicalRect::new(
                        (x / s) as f32,
                        (y / s) as f32,
                        (w / s) as f32,
                        (h / s) as f32,
                    )
                };
                this.probe_images.push((
                    node.id,
                    crate::probe::ImageDrawn {
                        rect: lg(rect.x0, rect.y0, rect.width(), rect.height()),
                        dest: lg(dx, dy, dw, dh),
                        pixmap: [d.pixmap.width() as u32, d.pixmap.height() as u32],
                        source: [d.source.0, d.source.1],
                        fit: fit.name(),
                        pixmap_fit: d.fit.name(),
                        stand_in: _stand_in,
                        file: _file.to_string(),
                        tint: d.symbolic.then_some(color),
                    },
                ));
            }
            this.push(
                Item::Image {
                    pixmap: d.pixmap,
                    rect,
                    dest: kurbo::Rect::new(dx, dy, dx + dw, dy + dh),
                    tint: d.symbolic.then_some(color),
                },
                phys,
                sig,
                ink,
            );
        };
        if let Some((o, from)) = old {
            draw(self, o, sig, false, &from);
        }
        if let Some(d) = decoded {
            let mask = swap.map(|(_, m)| {
                use std::hash::Hash;
                format!("{m:?}").hash(sig);
                let (push, pop) = m.group(frame, self.scale.as_f32(), self.xform);
                (self.marker(push), pop)
            });
            #[cfg(feature = "eval-hooks")]
            draw(self, d, sig, stand_in, &source);
            #[cfg(not(feature = "eval-hooks"))]
            draw(self, d, sig, false, &source);
            if let Some((i, pop)) = mask {
                self.group_bounds(i, phys);
                self.marker(pop);
            }
        }
        if clip.is_some() {
            self.marker(Item::PopClip);
        }
    }
}
