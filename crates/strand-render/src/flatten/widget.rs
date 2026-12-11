//! What widgets draw over their background: buttons, sliders, inputs
//! and their carets, segmented controls, meters (wavy too) and `arc`
//! gauges.

use std::collections::hash_map::DefaultHasher;
use std::sync::Arc;

use strand_scene::{
    Color, Font, NodeId, NodeKind, Paint, Prop, PropValue, Rect, Scale, TokenScope,
};
use strand_text::{TextLayout, TextStyle};
use vello_cpu::kurbo::{self, BezPath, RoundedRectRadii, Shape};

use super::paint::{corners_of, cover, paint_of, radii, shape_path};
use super::text::{Shaped, TextSpec, pick_part};
use super::{FillShape, Flattener, Item, TOLERANCE, number};
use crate::tree::Node;

/// Where an `input`'s caret stops are drawn: its text layout (none while
/// nothing is typed) and the layout's logical offset in the box.
pub(super) type CaretAt = (Option<Arc<TextLayout>>, f32, f32);

/// The x of byte offset `byte` in `l`'s first line, logical pixels (the
/// nearest stop at or before it).
pub(super) fn caret_x(l: &TextLayout, byte: usize) -> f32 {
    let byte = byte as u32;
    let mut best: Option<(u32, f32)> = None;
    for c in l.carets.iter().filter(|c| c.line == 0) {
        if c.byte == byte {
            return c.x;
        }
        if c.byte < byte && best.is_none_or(|(b, _)| c.byte > b) {
            best = Some((c.byte, c.x));
        }
    }
    best.map_or(0.0, |(_, x)| x)
}

/// Where a focused `input`'s caret is drawn, physical px: `CARET_WIDTH`
/// wide, as tall as its line, at byte `byte` of the shown text, kept
/// inside the box `f` (`None`: no height left in it). `s` is the scale.
pub(super) fn caret_rect(
    f: kurbo::Rect,
    at: &CaretAt,
    byte: usize,
    font: &Font,
    s: f64,
) -> Option<kurbo::Rect> {
    let (l, dx, dy) = at;
    let (x, h) = match l {
        Some(l) => (caret_x(l, byte), l.size.h),
        None => (0.0, (font.size * 1.2).ceil()),
    };
    let cw = crate::widgets::CARET_WIDTH as f64 * s;
    let x = (f.x0 + (*dx + x) as f64 * s).clamp(f.x0, (f.x1 - cw).max(f.x0));
    let r = kurbo::Rect::new(
        x,
        f.y0 + *dy as f64 * s,
        x + cw,
        (f.y0 + (*dy + h) as f64 * s).min(f.y1),
    );
    (r.height() > 0.0).then_some(r)
}

/// The byte offset of the caret stop nearest to `x` (logical pixels in
/// `l`'s first line).
pub(crate) fn caret_index(l: &TextLayout, x: f32) -> usize {
    l.carets
        .iter()
        .filter(|c| c.line == 0)
        .min_by(|a, b| (a.x - x).abs().total_cmp(&(b.x - x).abs()))
        .map_or(0, |c| c.byte as usize)
}

/// What a widget draws with.
pub(super) struct WidgetCtx<'n, 's> {
    pub(super) node: &'n Node,
    pub(super) frame: kurbo::Rect,
    pub(super) radii: RoundedRectRadii,
    pub(super) box_path: &'s BezPath,
    /// The colour its labels use (inherited or its own `color`).
    pub(super) color: Color,
    pub(super) scope: &'s TokenScope<'s>,
    pub(super) font: &'s Font,
}

impl WidgetCtx<'_, '_> {
    fn token_color(&self, path: &str) -> Option<Color> {
        match self.scope.lookup(path) {
            Some(PropValue::Color(c)) => Some(c),
            _ => None,
        }
    }

    /// `$accent`, or the label colour without one.
    fn accent(&self) -> Color {
        self.token_color("accent").unwrap_or(self.color)
    }
}

/// The text on `bg`: `$on_accent` when it is the accent, else black or
/// white, whichever contrasts more.
pub(super) fn on(bg: Color) -> Color {
    let l = bg.to_oklab().l;
    if l > 0.62 { Color::BLACK } else { Color::WHITE }
}

impl Flattener<'_> {
    /// (graph-follow) How full a `meter` or `arc` is drawn: its value
    /// as a fraction of its `range`, clamped (0 for none). An auto range
    /// follows the values it drew over the last minute
    /// ([`crate::range::Auto::show`]), moved only by frames that draw it.
    /// (review) It follows `target`, the value logic set, not the value
    /// drawn, which is a spring's place on the way to it: an overshoot
    /// past a step of the ladder grew the range, and the margin kept it
    /// there, so a meter springing to 50 of `range: 0, auto` drew half
    /// full. A range not usable now (an end not a finite number) draws
    /// by the last usable one, and as empty before there was one.
    fn range_frac<'v>(
        &mut self,
        id: NodeId,
        target: Option<f32>,
        get: &impl Fn(Prop) -> Option<&'v PropValue>,
    ) -> f32 {
        let Some(v) = number(get(Prop::Value)) else {
            return 0.0;
        };
        let written = get(Prop::Range);
        let range = if matches!(written, None | Some(PropValue::Unset)) {
            crate::range::Range::UNIT
        } else {
            let now = self.anim.now().as_secs_f64();
            let a = self.anim.ranges.entry(id).or_default();
            let Some(spec) = a.usable(crate::range::Spec::of(written)) else {
                return 0.0;
            };
            if spec.is_auto() {
                a.show(spec, now, target.unwrap_or(v))
            } else {
                spec.fixed()
            }
        };
        range.frac(v).unwrap_or(0.0)
    }

    /// Draws what a widget adds over its background (see
    /// `crate::widgets`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn widget<'v>(
        &mut self,
        w: &WidgetCtx<'_, '_>,
        get: &impl Fn(Prop) -> Option<&'v PropValue>,
        caret: Option<crate::widgets::Caret>,
        caret_at: &Option<CaretAt>,
        mask: &dyn Fn(usize) -> usize,
        sig: &mut DefaultHasher,
        ink: &mut Rect,
    ) {
        let s = self.scale.as_f64();
        let id = w.node.id;
        let widgets = &self.extras.widgets;
        let (hovered, pressed) = (widgets.hovered.contains(&id), widgets.pressed.contains(&id));
        let f = w.frame;
        let phys = cover(f);
        match w.node.kind {
            NodeKind::Button => {
                // A state layer of the label colour: 8 % hovered, 12 %
                // pressed, over whatever background it has.
                let a = if pressed {
                    0.12
                } else if hovered {
                    0.08
                } else {
                    0.0
                };
                if a > 0.0 {
                    self.push(
                        Item::Fill {
                            shape: FillShape::Path(w.box_path.clone()),
                            paint: Paint::Solid(w.color.alpha(a)),
                            frame: f,
                        },
                        phys,
                        sig,
                        ink,
                    );
                }
            }
            NodeKind::Meter => {
                // The fill: `color` (its own, else `$accent`) up to
                // `value`, cut to the track's shape.
                // (graph-follow) Against its `range`.
                let target = number(w.node.get(Prop::Value));
                let v = self.range_frac(id, target, get) as f64;
                if v <= 0.0 {
                    return;
                }
                let fill = match w.node.get(Prop::Color).and(get(Prop::Color)) {
                    Some(PropValue::Color(c)) => *c,
                    _ => w.accent(),
                };
                // (M4) `wave: amplitude`: the fill is a round-capped wavy
                // line along the middle, as thick as the meter (it
                // flattens as `wave` springs to 0).
                let amp = number(get(Prop::Wave)).unwrap_or(0.0);
                // (flex) Laid out taller than wide, it fills upward from
                // the bottom, plainly: `wave` is a media meter's, across.
                let upright = crate::widgets::upright(w.node, f.width(), f.height());
                if amp.is_finite() && amp != 0.0 && !upright {
                    let h = f.height();
                    let (x0, cy) = (f.x0 + h / 2.0, f.center().y);
                    let x1 = x0 + (f.width() - h).max(0.0) * v;
                    let mut line = BezPath::new();
                    line.move_to((x0, cy));
                    line.line_to((x1.max(x0 + 0.01), cy));
                    let style = crate::shapes::stroke::Style {
                        wave: Some((
                            amp.clamp(-1000.0, 1000.0) as f64 * s,
                            crate::widgets::METER_WAVELENGTH as f64 * s,
                        )),
                        ..crate::shapes::stroke::Style::plain(h, crate::shapes::stroke::Cap::Round)
                    };
                    if let Some(path) = crate::shapes::stroke::outline(&line, &style) {
                        let b = path.bounding_box();
                        self.push(
                            Item::Fill {
                                shape: FillShape::Path(path),
                                paint: Paint::Solid(fill),
                                frame: f,
                            },
                            cover(b),
                            sig,
                            ink,
                        );
                    }
                    return;
                }
                let r = if upright {
                    kurbo::Rect::new(f.x0, f.y1 - f.height() * v, f.x1, f.y1)
                } else {
                    kurbo::Rect::new(f.x0, f.y0, f.x0 + f.width() * v, f.y1)
                };
                let clip = self.marker(Item::PushClip(w.box_path.clone()));
                self.group_bounds(clip, phys);
                self.push(
                    Item::Fill {
                        shape: FillShape::Path(shape_path(r, w.radii, false)),
                        paint: Paint::Solid(fill),
                        frame: r,
                    },
                    cover(r),
                    sig,
                    ink,
                );
                self.marker(Item::PopClip);
            }
            NodeKind::Arc => {
                // (M4) A gauge: the track over the whole sweep, the value
                // over its fraction, round-capped unless `cap:` says
                // otherwise. (flex) Its line is its `stroke:`, the width
                // and the value's paint (design.md: `arc { value:
                // cpu.usage; sweep: 270deg; stroke: 4, $accent }`).
                let target = number(w.node.get(Prop::Value));
                let v = self.range_frac(id, target, get) as f64;
                let sweep = get(Prop::Sweep)
                    .and_then(crate::effects::degrees)
                    .unwrap_or(crate::widgets::ARC_SWEEP)
                    .clamp(0.0, 360.0) as f64;
                let (line, line_paint) = match get(Prop::Stroke) {
                    Some(PropValue::Border(strand_scene::Border { width, paint })) => {
                        (Some(*width).filter(|w| w.is_finite()), Some(paint.clone()))
                    }
                    _ => (None, None),
                };
                let width = line.unwrap_or(crate::widgets::ARC_WIDTH).clamp(0.0, 1000.0) as f64 * s;
                let Some((track, value)) = crate::widgets::arc_lines(f, v, sweep, width) else {
                    return;
                };
                let style = crate::shapes::stroke::style_of(
                    get,
                    width,
                    s,
                    crate::shapes::stroke::Cap::Round,
                );
                // The track unset is the line's colour faint, as it was
                // `color`'s when that was the arc's colour.
                let faint = match &line_paint {
                    Some(Paint::Solid(c)) => *c,
                    _ => w.color,
                };
                let rest = paint_of(get(Prop::Track)).unwrap_or(Paint::Solid(faint.alpha(0.15)));
                let fill = match (line_paint, w.node.get(Prop::Color).and(get(Prop::Color))) {
                    (Some(p), _) => p,
                    (None, Some(PropValue::Color(c))) => Paint::Solid(*c),
                    _ => Paint::Solid(w.accent()),
                };
                for (line, paint) in [(Some(track), rest), (value, fill)] {
                    let Some(path) = line.and_then(|l| crate::shapes::stroke::outline(&l, &style))
                    else {
                        continue;
                    };
                    let b = path.bounding_box();
                    self.push(
                        Item::Fill {
                            shape: FillShape::Path(path),
                            paint,
                            frame: f,
                        },
                        cover(b),
                        sig,
                        ink,
                    );
                }
            }
            NodeKind::Slider => {
                // A drag holds where the knob is; a value is read against
                // the slider's `range` (graph-follow), the last usable one
                // while an end is not known (review).
                let written = get(Prop::Range);
                let range = if matches!(written, None | Some(PropValue::Unset)) {
                    Some(crate::range::Range::UNIT)
                } else {
                    self.anim
                        .ranges
                        .entry(id)
                        .or_default()
                        .usable(crate::range::Spec::of(written))
                        .map(|s| s.fixed())
                };
                let v = widgets
                    .drags
                    .get(&id)
                    .copied()
                    .or(number(get(Prop::Value)).and_then(|v| range.and_then(|r| r.frac(v))))
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0) as f64;
                let active = hovered || pressed;
                // (slider-shape) Its track's thickness and its knob's size
                // are its own (`track_width:`, `knob:`).
                let shape = crate::widgets::SliderShape::of(get(Prop::TrackWidth), get(Prop::Knob));
                let knob = shape.knob_radius(active) * s;
                let track = (shape.track as f64 * s).max(1.0);
                // (flex) Laid out taller than wide, it runs upward: the
                // track stands in the middle and the value grows from
                // the bottom.
                let upright = crate::widgets::upright(w.node, f.width(), f.height());
                let c = f.center();
                let (k, rest_bar, fill_bar) = if upright {
                    let (y0, y1) = crate::widgets::slider_span(f.y0, f.y1, shape, active, s);
                    let y = y1 - (y1 - y0) * v;
                    let bar = |a: f64, b: f64| {
                        kurbo::Rect::new(c.x - track / 2.0, a, c.x + track / 2.0, b)
                    };
                    ((c.x, y), bar(f.y0, f.y1), bar(y, f.y1))
                } else {
                    let (x0, x1) = crate::widgets::slider_span(f.x0, f.x1, shape, active, s);
                    let x = x0 + (x1 - x0) * v;
                    let bar = |a: f64, b: f64| {
                        kurbo::Rect::new(a, c.y - track / 2.0, b, c.y + track / 2.0)
                    };
                    ((x, c.y), bar(f.x0, f.x1), bar(f.x0, x))
                };
                // (slider-shape) The track's ends are a pill's unless
                // `radius:` rounds them: its corners are the track's, read
                // against the track's own size (`full` and a percentage
                // too), and the filled part's.
                let written = get(Prop::Radius).filter(|v| !matches!(v, PropValue::Unset));
                let rounded = |r: kurbo::Rect| match written {
                    Some(v) => {
                        let corners =
                            corners_of(Some(v), (r.width() / s) as f32, (r.height() / s) as f32);
                        shape_path(r, radii(corners, r.width(), r.height(), s), false)
                    }
                    None => {
                        let rr = r.width().min(r.height()) / 2.0;
                        shape_path(r, RoundedRectRadii::from_single_radius(rr), false)
                    }
                };
                let accent = match w.node.get(Prop::Color).and(get(Prop::Color)) {
                    Some(PropValue::Color(c)) => *c,
                    _ => w.accent(),
                };
                let rest = paint_of(get(Prop::Track)).unwrap_or(Paint::Solid(w.color.alpha(0.2)));
                let drawn = |r: &kurbo::Rect| r.width() > 0.0 && r.height() > 0.0;
                if drawn(&rest_bar) {
                    self.push(
                        Item::Fill {
                            shape: FillShape::Path(rounded(rest_bar)),
                            paint: rest,
                            frame: rest_bar,
                        },
                        cover(rest_bar),
                        sig,
                        ink,
                    );
                }
                if drawn(&fill_bar) {
                    // A knob too small to hide the filled part's end
                    // (none, too) leaves it to the track's shape, as a
                    // meter's.
                    let cut = shape.clips_fill() && drawn(&rest_bar);
                    if cut {
                        let clip = self.marker(Item::PushClip(rounded(rest_bar)));
                        self.group_bounds(clip, cover(rest_bar));
                    }
                    self.push(
                        Item::Fill {
                            shape: FillShape::Path(rounded(fill_bar)),
                            paint: Paint::Solid(accent),
                            frame: fill_bar,
                        },
                        cover(fill_bar),
                        sig,
                        ink,
                    );
                    if cut {
                        self.marker(Item::PopClip);
                    }
                }
                if knob > 0.0 {
                    let k = kurbo::Rect::new(k.0 - knob, k.1 - knob, k.0 + knob, k.1 + knob);
                    self.push(
                        Item::Fill {
                            shape: FillShape::Path(kurbo::Ellipse::from_rect(k).to_path(TOLERANCE)),
                            paint: Paint::Solid(accent),
                            frame: k,
                        },
                        cover(k),
                        sig,
                        ink,
                    );
                }
            }
            NodeKind::Segmented => self.segmented(w, get, sig, ink),
            NodeKind::Input => {
                // The selection, under the text.
                let (Some(c), Some((Some(l), dx, dy))) = (caret, caret_at) else {
                    return;
                };
                let sel = c.selection();
                if sel.is_empty() {
                    return;
                }
                let (a, b) = (caret_x(l, mask(sel.start)), caret_x(l, mask(sel.end)));
                let color = w
                    .token_color("accent.container")
                    .unwrap_or(w.accent().alpha(0.3));
                let r = kurbo::Rect::new(
                    f.x0 + (*dx + a) as f64 * s,
                    f.y0 + *dy as f64 * s,
                    f.x0 + (*dx + b) as f64 * s,
                    f.y0 + (*dy + l.size.h) as f64 * s,
                )
                .intersect(f);
                if r.width() > 0.0 && r.height() > 0.0 {
                    self.push(
                        Item::Fill {
                            shape: FillShape::Rect(r),
                            paint: Paint::Solid(color),
                            frame: r,
                        },
                        cover(r),
                        sig,
                        ink,
                    );
                }
            }
            _ => {}
        }
    }

    /// A focused `input`'s caret: `$accent` (the text colour without
    /// it), [`caret_rect`]; (caret) transparent while its blink hides it,
    /// so a frame that shows it again changes its paint alone. Hashed
    /// apart from the node's signature, into its record's
    /// [`super::CaretCell`]; its pixels count in `ink` shown or hidden.
    /// Returns its item's index, rect, the pixels it covers and its
    /// colour (`None`: it drew nothing).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn caret(
        &mut self,
        f: kurbo::Rect,
        at: &CaretAt,
        byte: usize,
        scope: &TokenScope<'_>,
        color: Color,
        font: &Font,
        shown: bool,
        ink: &mut Rect,
    ) -> Option<(usize, kurbo::Rect, Rect, Color)> {
        let r = caret_rect(f, at, byte, font, self.scale.as_f64())?;
        let accent = match scope.lookup("accent") {
            Some(PropValue::Color(c)) => c,
            _ => color,
        };
        self.push(
            Item::Fill {
                shape: FillShape::Rect(r),
                paint: Paint::Solid(super::caret_color(accent, shown)),
                frame: r,
            },
            cover(r),
            &mut DefaultHasher::new(),
            ink,
        );
        let i = self.out.items.len() - 1;
        Some((i, r, self.out.items[i].bounds, accent))
    }

    /// A `segmented` control: its options in equal segments, the chosen
    /// one on `$accent` (inset 2 px, its radius less 2) with its label in
    /// `$on_accent`, the others in the label colour.
    pub(super) fn segmented<'v>(
        &mut self,
        w: &WidgetCtx<'_, '_>,
        get: &impl Fn(Prop) -> Option<&'v PropValue>,
        sig: &mut DefaultHasher,
        ink: &mut Rect,
    ) {
        let s = self.scale.as_f64();
        let opts = crate::widgets::options(get(Prop::Options));
        if opts.is_empty() {
            return;
        }
        let value = get(Prop::Value);
        let f = w.frame;
        let n = opts.len() as f64;
        let seg = f.width() / n;
        let accent = w.accent();
        let on_accent = w.token_color("on_accent").unwrap_or(on(accent));
        let shaped: &[Shaped] = self.layouts.get(&w.node.id).map_or(&[], Vec::as_slice);
        for (i, opt) in opts.iter().enumerate() {
            let x0 = f.x0 + seg * i as f64;
            let cell = kurbo::Rect::new(x0, f.y0, x0 + seg, f.y1);
            let chosen = value.is_some_and(|v| crate::widgets::same_option(v, opt));
            if chosen {
                let inset = 2.0 * s;
                let r = cell.inflate(-inset, -inset);
                let rr = (w.radii.top_left - inset).max(0.0);
                self.push(
                    Item::Fill {
                        shape: FillShape::Path(shape_path(
                            r,
                            RoundedRectRadii::from_single_radius(rr),
                            false,
                        )),
                        paint: Paint::Solid(accent),
                        frame: r,
                    },
                    cover(r),
                    sig,
                    ink,
                );
            }
            let part = i as u8 + 1;
            let spec = TextSpec {
                text: crate::widgets::option_label(opt),
                style: TextStyle {
                    font: w.font.clone(),
                    ..TextStyle::default()
                },
                max_width: None,
                scale: self.scale,
                part,
            };
            self.out.text.push((w.node.id, spec));
            let Some(l) = pick_part(shaped, part, self.scale, None).or_else(|| {
                shaped
                    .iter()
                    .find(|c| c.part == part)
                    .map(|c| c.layout.clone())
            }) else {
                continue;
            };
            let k = self.scale.as_f64() / l.scale.as_f64();
            let tw = l.size.w as f64 * s;
            let th = l.size.h as f64 * s;
            let x = (cell.x0 + ((cell.width() - tw) / 2.0).max(0.0)).round() as i32;
            let y = (cell.y0 + ((cell.height() - th) / 2.0).max(0.0)).round() as i32;
            let bounds = if k == 1.0 {
                l.ink.translate(x, y)
            } else {
                cover(kurbo::Rect::new(
                    x as f64 + l.ink.left() as f64 * k,
                    y as f64 + l.ink.top() as f64 * k,
                    x as f64 + l.ink.right() as f64 * k,
                    y as f64 + l.ink.bottom() as f64 * k,
                ))
                .inflate(1)
            };
            self.push(
                Item::Glyphs {
                    x,
                    y,
                    layout: l,
                    color: if chosen { on_accent } else { w.color },
                    spans: Vec::new(),
                    fill: None,
                },
                bounds,
                sig,
                ink,
            );
        }
    }
}

/// The text requests of a `segmented`'s labels (parts 1..), shaped with
/// `font` at `scale`.
pub(super) fn segment_specs(
    options: Option<&PropValue>,
    font: &Font,
    scale: Scale,
) -> Vec<TextSpec> {
    crate::widgets::options(options)
        .iter()
        .enumerate()
        .map(|(i, o)| TextSpec {
            text: crate::widgets::option_label(o),
            style: TextStyle {
                font: font.clone(),
                ..TextStyle::default()
            },
            max_width: None,
            scale,
            part: i as u8 + 1,
        })
        .collect()
}
