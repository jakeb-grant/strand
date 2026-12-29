//! Drawing a display list into one render context, and splitting the
//! damage into disjoint rectangles.

use std::collections::HashMap;
use std::sync::Arc;

use strand_scene::{Damage, Paint, Rect, Scale};
use vello_cpu::kurbo::{self, Affine};
use vello_cpu::peniko::{Extend, Fill, ImageQuality, ImageSampler};
use vello_cpu::{Image, ImageSource, PaintType, RenderContext, Tint, TintMode};

use super::atlas::AtlasMirror;
use super::paint::{bgra, paint_type};
use crate::cache::{
    PaintCache, ShadowShape, crop_part, draw_shadow, draw_slices, gradient_key, image_paint,
    render_gradient_part, shadow_key,
};
use crate::flatten::{DisplayItem, FillShape, Item, glyphs_of, slot_color};
use crate::offscreen::{Drawn, layer_key};

/// A gradient frame's size in whole pixels.
pub(super) fn frame_px(f: kurbo::Rect) -> Option<(u32, u32)> {
    let (w, h) = (f.width().round(), f.height().round());
    (w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0 && w <= 65535.0 && h <= 65535.0)
        .then_some((w as u32, h as u32))
}

/// The paint of `p` over `frame`: a dithered pixmap for a gradient
/// (cached, or for one too large to cache the part of it in `region`,
/// the cell being drawn in item coordinates), else vello's own paint.
/// `smooth` samples the pixmap smoothly (under a scale or rotation).
///
/// (integration-r8) Sampled smoothly, a gradient is always drawn from
/// the part its cell shows, never from the whole cached pixmap: a
/// bilinear sample of the same pixels placed from another origin lands
/// a hair apart in vello's f32 arithmetic, and at a near tie a channel
/// rounds the other way, so a frame drawn from the cache (a partial
/// repaint, whose earlier frames cached it) differed by a level here
/// and there from the same frame drawn fresh (held-out set I's album
/// art, morphing at a scale of 1.02: 2 pixels). The cell's part is the
/// same in every frame that draws the cell, cached or not. Drawn pixel
/// for pixel (nearest), the cached pixmap's pixels are the part's.
pub(super) fn paint_for(
    p: &Paint,
    frame: kurbo::Rect,
    cache: &PaintCache,
    region: kurbo::Rect,
    smooth: bool,
) -> (PaintType, Affine) {
    if matches!(p, Paint::Solid(_)) {
        return paint_type(p, frame);
    }
    let Some((w, h)) = frame_px(frame) else {
        return paint_type(p, frame);
    };
    let (fx, fy) = (frame.x0.round(), frame.y0.round());
    let cached = cache.peek(gradient_key(p, w, h));
    if !smooth && let Some(pm) = cached {
        return image_paint(pm, fx, fy, smooth);
    }
    // Too large to cache, animated (see `PaintCache::gradient`) or drawn
    // smoothly: the part this cell shows, dithered the same.
    {
        // One pixel of margin for smooth sampling at the part's edge.
        let x0 = ((region.x0 - fx).floor() - 1.0).clamp(0.0, w as f64) as u32;
        let y0 = ((region.y0 - fy).floor() - 1.0).clamp(0.0, h as f64) as u32;
        let x1 = ((region.x1 - fx).ceil() + 1.0).clamp(0.0, w as f64) as u32;
        let y1 = ((region.y1 - fy).ceil() + 1.0).clamp(0.0, h as f64) as u32;
        let part = (x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0));
        // (perf-cpu-raster) Copied from the whole pixmap when the cache
        // holds it (a tile scaling in, a card morphing by its
        // transform: its size holds), else dithered: the same pixels.
        let pm = match cached {
            Some(whole) => crop_part(whole, part),
            None => render_gradient_part(p, w, h, part),
        };
        if x1 > x0
            && y1 > y0
            && let Some(pm) = pm
        {
            return image_paint(&Arc::new(pm), fx + x0 as f64, fy + y0 as f64, smooth);
        }
    }
    paint_type(p, frame)
}

/// (opaque-fast-path) Sets `paint` (under `t`) and fills with `fill`. A
/// pixmap claimed opaque sampled smoothly (`smooth`: resized, scaled or
/// turned) is drawn into a layer of its own: its bilinear samples are a
/// hair short of opaque, and vello writes a paint claimed opaque over
/// what is under it in a tile wholly inside the clip but blends it in a
/// tile the clip's edge cuts, so a partial repaint would differ from a
/// full one (image-redraw). Into an empty layer both give the sample
/// itself, and the layer is blended over what is under it the same way
/// in every tile. Drawn pixel for pixel, nearest sampling gives the
/// pixels themselves, and the claim is exact.
fn fill_with(
    ctx: &mut RenderContext,
    (paint, t): (PaintType, Affine),
    smooth: bool,
    fill: impl FnOnce(&mut RenderContext),
) {
    let isolate = smooth
        && matches!(&paint, PaintType::Image(Image { image: ImageSource::Pixmap(pm), .. })
            if !pm.may_have_transparency());
    if isolate {
        ctx.push_layer(None, None, None, None, None);
    }
    ctx.set_paint(paint);
    ctx.set_paint_transform(t);
    fill(ctx);
    ctx.reset_paint_transform();
    if isolate {
        ctx.pop_layer();
    }
}

/// Index just past the pop matching the push at `i`.
pub(crate) fn skip_group(items: &[DisplayItem], i: usize) -> usize {
    let mut depth = 0usize;
    for (j, d) in items.iter().enumerate().skip(i) {
        match d.item {
            Item::PushClip(_)
            | Item::PushOpacity(..)
            | Item::PushTransform(_)
            | Item::PushLayer(_) => depth += 1,
            Item::PopClip | Item::PopOpacity | Item::PopTransform | Item::PopLayer => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return j + 1;
                }
            }
            _ => {}
        }
    }
    items.len()
}

/// Encodes the display items that touch `clip`. `base` maps surface
/// coordinates to the cell being rasterised, and `start` is the
/// transform in force before the first item (an offscreen group's).
/// `groups` holds this frame's offscreen groups, and `fades` its fade
/// layers ([`crate::offscreen::Offscreen::fades`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw(
    ctx: &mut RenderContext,
    items: &[DisplayItem],
    clip: Rect,
    atlas: &AtlasMirror,
    cache: &PaintCache,
    scale: Scale,
    base: Affine,
    start: Affine,
    groups: &HashMap<usize, Drawn>,
    fades: &HashMap<usize, Drawn>,
) {
    let touches = |b: &Rect| clip.intersects(*b);
    // The cell in item coordinates under transform `cur`: the whole of
    // what the context draws, not the damage clipped in it, so a part of
    // a gradient drawn smoothly is the same part, at the same place, in
    // a partial repaint and a full one (integration-r8, `paint_for`).
    let area = kurbo::Rect::new(0.0, 0.0, f64::from(ctx.width()), f64::from(ctx.height()));
    let region = |cur: Affine| cur.inverse().transform_rect_bbox(area);
    // The transform in force (`scale`, `rotate` groups), and the ones
    // their pops return to.
    let mut cur = base * start;
    let mut saved: Vec<Affine> = Vec::new();
    // What is pushed on the context: true for a layer, false for a clip.
    // A pop that does not match the top is skipped, and what is still
    // pushed at the end is popped, so an unbalanced list cannot reach
    // vello's empty stacks (audit-mask-order; as `strand_gpu`'s build).
    let mut stack: Vec<bool> = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let d = &items[i];
        i += 1;
        match &d.item {
            Item::PushClip(_)
            | Item::PushOpacity(..)
            | Item::PushTransform(_)
            | Item::PushLayer(_)
                if !touches(&d.bounds) =>
            {
                i = skip_group(items, i - 1);
            }
            Item::PushTransform(a) => {
                saved.push(cur);
                cur = base * *a;
                ctx.set_transform(cur);
            }
            Item::PopTransform => {
                cur = saved.pop().unwrap_or(base * start);
                ctx.set_transform(cur);
            }
            Item::PushClip(p) => {
                ctx.push_clip_path(p);
                stack.push(false);
            }
            Item::PopClip => {
                if pop(&mut stack, false) {
                    ctx.pop_clip();
                }
            }
            Item::PushOpacity(o, _) => {
                // (m6-owner-fixes, bug 17) A fade layer: its content's
                // pixels, drawn once, as an image in surface pixels in
                // place of its items, at the group's opacity (the image's
                // alpha: no group to composite).
                if let Some(g) = fades.get(&crate::offscreen::fade_key(d)) {
                    ctx.set_transform(base);
                    let (mut p, t) = image_paint(&g.pixmap, g.x as f64, g.y as f64, false);
                    if let PaintType::Image(img) = &mut p {
                        img.sampler.alpha = *o;
                    }
                    ctx.set_paint(p);
                    ctx.set_paint_transform(t);
                    ctx.fill_rect(&g.rect());
                    ctx.reset_paint_transform();
                    ctx.set_transform(cur);
                    i = skip_group(items, i - 1);
                } else {
                    ctx.push_opacity_layer(*o);
                    stack.push(true);
                }
            }
            Item::PushLayer(l) => {
                crate::layers::push(ctx, l, cur);
                // An offscreen group: its filtered pixels, as an image in
                // surface pixels, in place of its items.
                // (lock-int) One kept at its reduction is scaled up here,
                // bilinearly, its edge pixels repeated.
                if let Some(g) = groups.get(&layer_key(l)) {
                    ctx.set_transform(base);
                    let (p, _) = image_paint(&g.pixmap, 0.0, 0.0, g.scaled());
                    ctx.set_paint(p);
                    ctx.set_paint_transform(g.transform());
                    ctx.fill_rect(&g.rect());
                    ctx.reset_paint_transform();
                    ctx.set_transform(cur);
                    ctx.pop_layer();
                    i = skip_group(items, i - 1);
                } else {
                    stack.push(true);
                }
            }
            Item::PopOpacity | Item::PopLayer => {
                if pop(&mut stack, true) {
                    ctx.pop_layer();
                }
            }
            _ if !touches(&d.bounds) => {}
            Item::Shadow {
                rect,
                radii,
                std_dev,
                color,
                clip: cut,
                extent,
            } => {
                ctx.set_fill_rule(Fill::EvenOdd);
                ctx.push_clip_path(cut);
                ctx.set_fill_rule(Fill::NonZero);
                let shape = ShadowShape {
                    rect: *rect,
                    radii: *radii,
                    std_dev: *std_dev,
                    color: *color,
                    extent: *extent,
                };
                // Sliced (whole pixels, so only untransformed), else the
                // whole pixmap, else drawn directly.
                let sliced = (cur == base).then(|| cache.peek_slices(&shape)).flatten();
                // (redraw) Not cached: this frame's part of its pixmap,
                // when it holds what `clip` shows (`Raster::prepare` made
                // it for the frame's damage), else drawn directly.
                let (ox, oy) = (extent.x0.floor(), extent.y0.floor());
                let part = cache
                    .peek_part(d as *const DisplayItem as usize)
                    .filter(|p| {
                        let back = (base.inverse() * cur).inverse();
                        let area =
                            back.transform_rect_bbox(to_kurbo(clip)) + kurbo::Vec2::new(-ox, -oy);
                        p.covers(area)
                    })
                    .map(|p| p.pixmap());
                let pixmap = match cache.peek(shadow_key(&shape)) {
                    Some(pm) => Some((pm, (0.0, 0.0))),
                    None => part.flatten(),
                };
                match (sliced, pixmap) {
                    (Some(sl), _) => draw_slices(ctx, &sl, region(cur)),
                    // Every pixel the clip shows lies inside the box.
                    (None, None) if part.is_some() => {}
                    (None, Some((pm, (px, py)))) => {
                        let (ox, oy) = (ox + px, oy + py);
                        let (p, t) = image_paint(pm, ox, oy, cur != base);
                        ctx.set_paint(p);
                        ctx.set_paint_transform(t);
                        ctx.fill_rect(&kurbo::Rect::new(
                            ox,
                            oy,
                            ox + pm.width() as f64,
                            oy + pm.height() as f64,
                        ));
                        ctx.reset_paint_transform();
                    }
                    (None, None) => draw_shadow(ctx, &shape),
                }
                ctx.pop_clip();
            }
            Item::Fill {
                shape,
                paint,
                frame,
            } => {
                let smooth = cur != base;
                let p = paint_for(paint, *frame, cache, region(cur), smooth);
                fill_with(ctx, p, smooth, |ctx| match shape {
                    FillShape::Rect(r) => ctx.fill_rect(r),
                    FillShape::Path(p) => ctx.fill_path(p),
                    FillShape::EvenOdd(p) => {
                        ctx.set_fill_rule(Fill::EvenOdd);
                        ctx.fill_path(p);
                        ctx.set_fill_rule(Fill::NonZero);
                    }
                });
            }
            Item::Border { path, paint, frame } => {
                let smooth = cur != base;
                let p = paint_for(paint, *frame, cache, region(cur), smooth);
                fill_with(ctx, p, smooth, |ctx| {
                    ctx.set_fill_rule(Fill::EvenOdd);
                    ctx.fill_path(path);
                    ctx.set_fill_rule(Fill::NonZero);
                });
            }
            Item::Raster { pixmap, rect, .. } => {
                let (p, t) = image_paint(pixmap, rect.x0, rect.y0, cur != base);
                ctx.set_paint(p);
                ctx.set_paint_transform(t);
                ctx.fill_rect(rect);
                ctx.reset_paint_transform();
            }
            Item::Image {
                pixmap,
                rect,
                dest,
                tint,
            } => {
                // Decoded at this size: drawn pixel for pixel unless a
                // transform scales or turns it. A decode at another size
                // standing in (a size spring) is scaled onto where the
                // fit places it, clipped to the box.
                let (kx, ky) = (
                    dest.width() / pixmap.width().max(1) as f64,
                    dest.height() / pixmap.height().max(1) as f64,
                );
                let resized = (kx - 1.0).abs() > 1e-9 || (ky - 1.0).abs() > 1e-9;
                let smooth = cur != base || resized;
                let (p, t) = image_paint(pixmap, dest.x0, dest.y0, smooth);
                let t = if resized {
                    t * kurbo::Affine::scale_non_uniform(kx, ky)
                } else {
                    t
                };
                if let Some(c) = tint {
                    ctx.set_tint(Some(Tint {
                        color: bgra(*c),
                        mode: TintMode::AlphaMask,
                    }));
                }
                fill_with(ctx, (p, t), smooth, |ctx| ctx.fill_rect(rect));
                ctx.reset_tint();
            }
            Item::Glyphs {
                x,
                y,
                layout,
                color,
                spans,
                fill,
            } => {
                // (M4) `fill:`: the glyphs drawn in an isolated layer, then
                // the paint composited onto their coverage (source-in).
                if fill.is_some() {
                    ctx.push_layer(None, None, None, None, None);
                }
                // A layout shaped for another scale (the surface moved
                // to a different output) is drawn resampled until the
                // re-shaped one arrives.
                let k = scale.as_f64() / layout.scale.as_f64();
                let transformed = cur != base;
                let quality = if k == 1.0 && !transformed {
                    ImageQuality::Low
                } else {
                    ImageQuality::Medium
                };
                let draw = |ctx: &mut RenderContext, colored: bool| {
                    ctx.set_transform(
                        cur * Affine::translate((*x as f64, *y as f64)) * Affine::scale(k),
                    );
                    for (g, run_color) in glyphs_of(layout, colored) {
                        let Some(page) = atlas.page(g.slot.page) else {
                            continue;
                        };
                        let gb = Rect::new(
                            *x + (g.x as f64 * k).floor() as i32,
                            *y + (g.y as f64 * k).floor() as i32,
                            (g.slot.w as f64 * k).ceil() as u32 + 1,
                            (g.slot.h as f64 * k).ceil() as u32 + 1,
                        );
                        // Under a transform glyph boxes are not in surface
                        // pixels: the group's bounds already matched.
                        if !transformed && !touches(&gb) {
                            continue;
                        }
                        // Marks and markup spans paint in their own colour.
                        let c = slot_color(run_color, spans, *color);
                        ctx.set_tint((!colored).then(|| Tint {
                            color: bgra(c),
                            mode: TintMode::AlphaMask,
                        }));
                        ctx.set_paint(PaintType::Image(Image {
                            image: ImageSource::Pixmap(page.clone()),
                            sampler: ImageSampler {
                                x_extend: Extend::Pad,
                                y_extend: Extend::Pad,
                                quality,
                                alpha: if colored { c.a.clamp(0.0, 1.0) } else { 1.0 },
                            },
                        }));
                        ctx.set_paint_transform(Affine::translate((
                            (g.x - g.slot.x as i32) as f64,
                            (g.y - g.slot.y as i32) as f64,
                        )));
                        ctx.fill_rect(&kurbo::Rect::new(
                            g.x as f64,
                            g.y as f64,
                            (g.x + g.slot.w as i32) as f64,
                            (g.y + g.slot.h as i32) as f64,
                        ));
                    }
                    ctx.reset_tint();
                    ctx.reset_paint_transform();
                    ctx.set_transform(cur);
                };
                draw(ctx, false);
                if let Some(f) = fill {
                    ctx.push_layer(
                        None,
                        Some(vello_cpu::peniko::BlendMode::new(
                            vello_cpu::peniko::Mix::Normal,
                            vello_cpu::peniko::Compose::SrcIn,
                        )),
                        None,
                        None,
                        None,
                    );
                    let smooth = cur != base;
                    let p = paint_for(&f.paint, f.frame, cache, region(cur), smooth);
                    fill_with(ctx, p, smooth, |ctx| ctx.fill_rect(&f.area));
                    ctx.pop_layer();
                    ctx.pop_layer();
                }
                // An emoji's colours are not the paint's to cover.
                draw(ctx, true);
            }
        }
    }
    if !stack.is_empty() {
        unbalanced();
    }
    while let Some(layer) = stack.pop() {
        if layer {
            ctx.pop_layer();
        } else {
            ctx.pop_clip();
        }
    }
}

/// Pops the top of `stack` when it is a `layer` (else a clip), and says
/// whether it did; an unmatched pop is reported ([`unbalanced`]).
fn pop(stack: &mut Vec<bool>, layer: bool) -> bool {
    if stack.last() == Some(&layer) {
        stack.pop();
        true
    } else {
        unbalanced();
        false
    }
}

/// Reports a display list whose groups do not nest, once per process:
/// a flatten bug, drawn as well as it can be rather than panicking the
/// render thread in vello (audit-mask-order).
#[cold]
fn unbalanced() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        #[cfg(feature = "gpu")]
        log::warn!("render: a display list's groups do not nest; unmatched pops skipped");
    });
}

pub(super) fn to_kurbo(r: Rect) -> kurbo::Rect {
    kurbo::Rect::new(
        r.left() as f64,
        r.top() as f64,
        r.right() as f64,
        r.bottom() as f64,
    )
}

/// Splits damage into disjoint rectangles covering exactly the same
/// pixels: horizontal bands between rectangle edges, each band's covered
/// x-intervals merged, and vertically adjacent identical spans joined.
pub(crate) fn disjoint(damage: &Damage) -> Vec<Rect> {
    let rects = damage.rects();
    if rects.len() <= 1 {
        return rects.to_vec();
    }
    let mut ys: Vec<i64> = rects.iter().flat_map(|r| [r.top(), r.bottom()]).collect();
    ys.sort_unstable();
    ys.dedup();
    let mut out: Vec<Rect> = Vec::new();
    // Spans of the previous band, as indices into `out`, for joining.
    let mut open: Vec<usize> = Vec::new();
    for band in ys.windows(2) {
        let (y0, y1) = (band[0], band[1]);
        let mut spans: Vec<(i64, i64)> = rects
            .iter()
            .filter(|r| r.top() <= y0 && r.bottom() >= y1)
            .map(|r| (r.left(), r.right()))
            .collect();
        spans.sort_unstable();
        let mut merged: Vec<(i64, i64)> = Vec::new();
        for (a, b) in spans {
            match merged.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        let mut next_open = Vec::new();
        for (a, b) in merged {
            let joined = open.iter().copied().find(|&i| {
                let r = out[i];
                r.left() == a && r.right() == b && r.bottom() == y0
            });
            match joined {
                Some(i) => {
                    out[i] = Rect::from_edges(a, out[i].top(), b, y1);
                    next_open.push(i);
                }
                None => {
                    out.push(Rect::from_edges(a, y0, b, y1));
                    next_open.push(out.len() - 1);
                }
            }
        }
        open = next_open;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use kurbo::Shape;

    /// (audit-mask-order) A list whose groups cross, or that pops what it
    /// never pushed, draws without reaching vello's empty layer stack.
    #[test]
    fn unbalanced_groups_draw_without_panicking() {
        let at = |item| DisplayItem {
            item,
            bounds: Rect::new(0, 0, 16, 16),
        };
        let clip = || Item::PushClip(kurbo::Rect::new(0.0, 0.0, 8.0, 8.0).to_path(0.1));
        let lists = [
            vec![at(Item::PopLayer), at(Item::PopClip), at(Item::PopOpacity)],
            vec![
                at(clip()),
                at(Item::PushOpacity(0.5, None)),
                at(Item::PopClip),
                at(Item::PopLayer),
            ],
            vec![at(Item::PushOpacity(0.5, None)), at(clip())],
        ];
        for items in lists {
            let mut ctx = RenderContext::new(16, 16);
            draw(
                &mut ctx,
                &items,
                Rect::new(0, 0, 16, 16),
                &AtlasMirror::default(),
                &PaintCache::default(),
                Scale::ONE,
                Affine::IDENTITY,
                Affine::IDENTITY,
                &HashMap::new(),
                &HashMap::new(),
            );
            ctx.flush();
        }
    }
}
