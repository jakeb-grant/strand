//! Glyphs that carry their own colours (emoji): a font's `COLR` layers
//! (versions 0 and 1) and its `CBDT` and `sbix` bitmaps, drawn at the
//! size asked for as premultiplied RGBA.
//!
//! A font is untrusted input, and none of what it declares is allocated
//! or walked before it is held to a bound: the steps of a `COLR` paint
//! graph (skrifa stops a cycle but not a graph that fans out, and it
//! walks what a glyph clips twice), the work of drawing them, a bitmap's
//! sides and the drawn glyph's. A glyph past one, or broken, is not drawn
//! here; the caller falls back to its outline.

use std::collections::HashMap;

use skrifa::bitmap::{BitmapData, BitmapFormat, BitmapGlyph, BitmapStrikes, Origin};
use skrifa::color::{
    Brush, ColorGlyphFormat, ColorPainter, ColorPalette, ColorStop, CompositeMode, Transform,
};
use skrifa::instance::{LocationRef, NormalizedCoord, Size};
use skrifa::outline::{DrawSettings, OutlineGlyphCollection, OutlinePen};
use skrifa::raw::TableProvider;
use skrifa::raw::tables::colr::{Colr, Paint, PaintId};
use skrifa::raw::types::{BoundingBox, Point as FontPoint};
use skrifa::{FontRef, GlyphId, MetadataProvider, Tag};
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::kurbo::{Affine, BezPath, Point, Rect, Shape};
use vello_cpu::peniko::{BlendMode, Compose, Extend, Gradient, Mix};
use vello_cpu::{PaintType, Pixmap, RenderContext, RenderSettings, Resources};

use crate::atlas::{GlyphPixels, MAX_PAGE_SIZE};
use crate::engine::Drawn;

/// Most steps a glyph's paint graph may take to walk, its gradients'
/// stops counted too. The largest of Noto Color Emoji's 4,012 takes
/// about 10,000.
const MAX_STEPS: u32 = 1 << 16;

/// Deepest a paint graph may nest (skrifa's own limit, and HarfBuzz's).
const MAX_DEPTH: usize = 64;

/// Most work one glyph's layers may be, counted in what costs vello about
/// 16 bytes and some nanoseconds ([`Layers::spend`]): near seven times
/// what Noto Color Emoji's dearest glyph takes at 512 px, and at the very
/// most some 0.4 s and 170 MB.
const MAX_WORK: f64 = (1u32 << 23) as f64;

/// A gradient's colour table, at its longest.
const GRADIENT_WORK: f64 = 4096.0;

/// Farthest from the pen a layer may reach, in pixels: past any glyph
/// that can be drawn, and well within what the rasteriser counts in.
const MAX_REACH: f64 = 65_536.0;

/// Longest side of an embedded bitmap (Noto's are 136, Apple's 160).
const MAX_BITMAP: u32 = 1024;

/// Longest side drawn: what fits an atlas page with its padding.
pub(crate) const MAX_SIDE: u16 = MAX_PAGE_SIZE - 1;

/// The palette entry that stands for the text's own colour.
const FOREGROUND: u16 = 0xFFFF;

/// True when the font has a table [`draw`] reads.
pub(crate) fn has_tables(data: &[u8], index: u32) -> bool {
    FontRef::from_index(data, index).is_ok_and(|f| {
        [b"COLR", b"CBDT", b"sbix"]
            .iter()
            .any(|t| f.table_data(Tag::new(t)).is_some())
    })
}

/// Draws `glyph` at `size` pixels an em, `dx` pixels right of the pen,
/// by the font's colour tables; `None` when they have nothing for it, or
/// nothing that can be drawn.
pub(crate) fn draw(
    data: &[u8],
    index: u32,
    glyph: u32,
    size: f32,
    coords: &[i16],
    dx: f32,
) -> Option<Drawn> {
    let glyph = GlyphId::new(glyph);
    // read-fonts 0.41 panics on an outline that has contours and no
    // points. Left to the worker, that loses the whole text and starts the
    // engine again; here it loses the glyph.
    std::panic::catch_unwind(|| {
        let font = FontRef::from_index(data, index).ok()?;
        layers(&font, glyph, size, coords, dx).or_else(|| bitmap(&font, glyph, size, dx))
    })
    .ok()
    .flatten()
}

// ---------------------------------------------------------------------------
// COLR

fn layers(font: &FontRef, id: GlyphId, size: f32, coords: &[i16], dx: f32) -> Option<Drawn> {
    let colr = font.colr().ok()?;
    let upem = font.head().ok()?.units_per_em();
    let k = f64::from(size) / f64::from(upem);
    if !(k.is_finite() && k > 0.0) {
        return None;
    }
    let coords: Vec<NormalizedCoord> = coords
        .iter()
        .map(|c| NormalizedCoord::from_bits(*c))
        .collect();
    let location = LocationRef::new(&coords);
    let glyphs = font.color_glyphs();
    let palettes = font.color_palettes();
    [ColorGlyphFormat::ColrV1, ColorGlyphFormat::ColrV0]
        .into_iter()
        .filter(|format| bounded(&colr, id, *format))
        .find_map(|format| {
            let mut layers = Layers {
                outlines: font.outline_glyphs(),
                location,
                palette: palettes.get(0),
                transforms: vec![Affine::new([k, 0.0, 0.0, -k, f64::from(dx), 0.0])],
                clips: Vec::new(),
                draws: Vec::new(),
                bounds: None,
                work: 0.0,
                layers: 0,
                open: 0,
                colored: false,
                refused: false,
            };
            glyphs
                .get_with_format(id, format)?
                .paint(location, &mut layers)
                .ok()?;
            layers.finish()
        })
}

/// Whether the glyph has layers in `format` and walking them ends within
/// [`MAX_STEPS`].
fn bounded(colr: &Colr, id: GlyphId, format: ColorGlyphFormat) -> bool {
    match format {
        ColorGlyphFormat::ColrV0 => {
            matches!(colr.v0_base_glyph(id), Ok(Some(l)) if l.len() <= MAX_STEPS as usize)
        }
        ColorGlyphFormat::ColrV1 => match colr.v1_base_glyph(id) {
            Ok(Some((paint, at))) => steps(colr, &paint, at, 0, &mut HashMap::new()).is_some(),
            _ => false,
        },
    }
}

/// How many steps skrifa takes to walk `paint` (at `at`), worked out once
/// for each paint of the graph, however many reach it; `None` past the
/// bounds, in a cycle or where the table is broken. `seen` holds `None`
/// for a paint being worked out.
fn steps(
    colr: &Colr,
    paint: &Paint,
    at: PaintId,
    depth: usize,
    seen: &mut HashMap<PaintId, Option<u32>>,
) -> Option<u32> {
    if let Some(known) = seen.get(&at) {
        return *known;
    }
    if depth >= MAX_DEPTH || seen.len() >= MAX_STEPS as usize {
        return None;
    }
    seen.insert(at, None);
    let mut below = |p: Paint| {
        let at = p.offset_data().as_bytes().as_ptr() as usize;
        steps(colr, &p, at, depth + 1, seen)
    };
    let under = match paint {
        Paint::ColrLayers(p) => {
            let first = p.first_layer_index() as usize;
            let mut n = 0u32;
            for i in first..first.checked_add(p.num_layers() as usize)? {
                let (layer, at) = colr.v1_layer(i).ok()?;
                n = n.saturating_add(steps(colr, &layer, at, depth + 1, seen)?);
            }
            n
        }
        Paint::ColrGlyph(p) => {
            let (base, at) = colr.v1_base_glyph(p.glyph_id().into()).ok()??;
            steps(colr, &base, at, depth + 1, seen)?
        }
        // Walked once to see whether it is a plain fill, again if not.
        Paint::Glyph(p) => below(p.paint().ok()?)?.saturating_mul(2),
        Paint::Composite(p) => {
            below(p.source_paint().ok()?)?.saturating_add(below(p.backdrop_paint().ok()?)?)
        }
        Paint::Solid(_) | Paint::VarSolid(_) => 0,
        Paint::LinearGradient(p) => p.color_line().ok()?.num_stops().into(),
        Paint::VarLinearGradient(p) => p.color_line().ok()?.num_stops().into(),
        Paint::RadialGradient(p) => p.color_line().ok()?.num_stops().into(),
        Paint::VarRadialGradient(p) => p.color_line().ok()?.num_stops().into(),
        Paint::SweepGradient(p) => p.color_line().ok()?.num_stops().into(),
        Paint::VarSweepGradient(p) => p.color_line().ok()?.num_stops().into(),
        Paint::Transform(p) => below(p.paint().ok()?)?,
        Paint::VarTransform(p) => below(p.paint().ok()?)?,
        Paint::Translate(p) => below(p.paint().ok()?)?,
        Paint::VarTranslate(p) => below(p.paint().ok()?)?,
        Paint::Scale(p) => below(p.paint().ok()?)?,
        Paint::VarScale(p) => below(p.paint().ok()?)?,
        Paint::ScaleAroundCenter(p) => below(p.paint().ok()?)?,
        Paint::VarScaleAroundCenter(p) => below(p.paint().ok()?)?,
        Paint::ScaleUniform(p) => below(p.paint().ok()?)?,
        Paint::VarScaleUniform(p) => below(p.paint().ok()?)?,
        Paint::ScaleUniformAroundCenter(p) => below(p.paint().ok()?)?,
        Paint::VarScaleUniformAroundCenter(p) => below(p.paint().ok()?)?,
        Paint::Rotate(p) => below(p.paint().ok()?)?,
        Paint::VarRotate(p) => below(p.paint().ok()?)?,
        Paint::RotateAroundCenter(p) => below(p.paint().ok()?)?,
        Paint::VarRotateAroundCenter(p) => below(p.paint().ok()?)?,
        Paint::Skew(p) => below(p.paint().ok()?)?,
        Paint::VarSkew(p) => below(p.paint().ok()?)?,
        Paint::SkewAroundCenter(p) => below(p.paint().ok()?)?,
        Paint::VarSkewAroundCenter(p) => below(p.paint().ok()?)?,
    };
    let n = under.saturating_add(1);
    if n > MAX_STEPS {
        return None;
    }
    seen.insert(at, Some(n));
    Some(n)
}

/// One step of drawing a glyph, in pixels from the pen.
enum Draw {
    Clip(BezPath),
    PopClip,
    Layer(BlendMode),
    PopLayer,
    /// The path, or everything the clips leave, in a paint placed by the
    /// transform.
    Fill(Option<BezPath>, Box<PaintType>, Affine),
}

/// Takes a glyph's layers down as skrifa walks them, with the box they
/// cover, which most fonts do not say; [`Layers::finish`] draws them.
struct Layers<'a> {
    outlines: OutlineGlyphCollection<'a>,
    location: LocationRef<'a>,
    palette: Option<ColorPalette<'a>>,
    transforms: Vec<Affine>,
    /// What each open clip leaves of the ones before it.
    clips: Vec<Rect>,
    draws: Vec<Draw>,
    /// What the fills cover together.
    bounds: Option<Rect>,
    /// Counted against [`MAX_WORK`].
    work: f64,
    layers: u32,
    /// Clips and layers not closed yet.
    open: usize,
    /// Some fill has a colour of the font's.
    colored: bool,
    /// Past a bound: nothing more is taken down, and nothing is drawn.
    refused: bool,
}

impl Layers<'_> {
    fn transform(&self) -> Affine {
        self.transforms.last().copied().unwrap_or_default()
    }

    fn spend(&mut self, work: f64) {
        self.work += work;
        self.refused |= self.work.is_nan() || self.work > MAX_WORK;
    }

    /// Glyph `id`'s outline under the current transform.
    fn outline(&mut self, id: GlyphId) -> BezPath {
        let mut pen = Pen {
            path: BezPath::new(),
            to: self.transform(),
            last: Point::ORIGIN,
            work: self.work,
        };
        if !self.refused
            && let Some(outline) = self.outlines.get(id)
        {
            let settings = DrawSettings::unhinted(Size::unscaled(), self.location);
            // A broken outline draws what it has, as a plain glyph's does.
            let _ = outline.draw(settings, &mut pen);
        }
        self.spend(pen.work - self.work);
        pen.path
    }

    fn clip(&mut self, path: BezPath) {
        let mut b = path.bounding_box();
        self.refused |= !reachable(b);
        if let Some(outer) = self.clips.last() {
            b = b.intersect(*outer);
        }
        self.clips.push(b);
        self.open += 1;
        self.take(Draw::Clip(path));
    }

    fn take(&mut self, d: Draw) {
        if !self.refused {
            self.draws.push(d);
        }
    }

    fn paint(&mut self, path: Option<BezPath>, brush: &Brush, placed: Affine) {
        let clip = self.clips.last().copied();
        let own = path.as_ref().map(Shape::bounding_box);
        self.refused |= own.is_some_and(|b| !reachable(b));
        let covers = match (own, clip) {
            (Some(a), Some(b)) => a.intersect(b),
            (Some(a), None) | (None, Some(a)) => a,
            // Everything, with nothing to say how far that is.
            (None, None) => return,
        };
        if self.refused || covers.area() <= 0.0 {
            return;
        }
        let Some(paint) = self.brush(brush) else {
            return;
        };
        self.spend(covers.area() / 16.0);
        if let PaintType::Gradient(_) = paint {
            self.spend(GRADIENT_WORK);
        }
        self.bounds = Some(self.bounds.map_or(covers, |b| b.union(covers)));
        self.take(Draw::Fill(path, Box::new(paint), placed));
    }

    fn color(&mut self, index: u16, alpha: f32) -> Option<AlphaColor<Srgb>> {
        let c = if index == FOREGROUND {
            // The text's colour is not known here, where a glyph is drawn
            // once for every colour. A glyph with none but it becomes a
            // mask, tinted as text is; beside the font's own colours it
            // is a grey that shows on light and dark.
            AlphaColor::from_rgb8(0x80, 0x80, 0x80)
        } else {
            self.colored = true;
            let c = self.palette.as_ref()?.colors().get(usize::from(index))?;
            AlphaColor::from_rgba8(c.red, c.green, c.blue, c.alpha)
        };
        Some(c.multiply_alpha(if alpha.is_finite() {
            alpha.clamp(0.0, 1.0)
        } else {
            1.0
        }))
    }

    /// `brush` as vello's paint, which checks a gradient's geometry
    /// itself and paints a degenerate one in its first colour.
    fn brush(&mut self, brush: &Brush) -> Option<PaintType> {
        let at = |p: &FontPoint<f32>| Point::new(p.x.into(), p.y.into());
        let (gradient, stops, extend) = match brush {
            Brush::Solid {
                palette_index,
                alpha,
            } => return Some(self.color(*palette_index, *alpha)?.into()),
            Brush::LinearGradient {
                p0,
                p1,
                color_stops,
                extend,
            } => (Gradient::new_linear(at(p0), at(p1)), *color_stops, extend),
            Brush::RadialGradient {
                c0,
                r0,
                c1,
                r1,
                color_stops,
                extend,
            } => (
                Gradient::new_two_point_radial(at(c0), *r0, at(c1), *r1),
                *color_stops,
                extend,
            ),
            Brush::SweepGradient {
                c0,
                start_angle,
                end_angle,
                color_stops,
                extend,
            } => (
                // skrifa's angles are clockwise as seen, vello's are where
                // y grows down: `placed` turns y over for these.
                Gradient::new_sweep(
                    Point::new(c0.x.into(), -f64::from(c0.y)),
                    start_angle.to_radians(),
                    // One that starts where it ends is a hard edge.
                    end_angle.max(start_angle + 0.01).to_radians(),
                ),
                *color_stops,
                extend,
            ),
        };
        let stops: Vec<(f32, AlphaColor<Srgb>)> = stops
            .iter()
            .map(|s: &ColorStop| {
                let c = self.color(s.palette_index, s.alpha);
                (s.offset, c.unwrap_or(AlphaColor::TRANSPARENT))
            })
            .collect();
        use skrifa::color::Extend as Font;
        let extend = match extend {
            Font::Repeat => Extend::Repeat,
            Font::Reflect => Extend::Reflect,
            _ => Extend::Pad,
        };
        Some(PaintType::Gradient(
            gradient.with_extend(extend).with_stops(stops.as_slice()),
        ))
    }

    /// The glyph drawn: its colours, or its coverage when all of them are
    /// the text's own.
    fn finish(mut self) -> Option<Drawn> {
        let b = self.bounds?;
        let b = Rect::new(b.x0.floor(), b.y0.floor(), b.x1.ceil(), b.y1.ceil());
        // Blended back whole, whatever is in it.
        self.spend(f64::from(self.layers) * b.area() / 4.0);
        if self.refused || self.open > 0 {
            return None;
        }
        let side = |v: f64| (v >= 1.0 && v <= f64::from(MAX_SIDE)).then_some(v as u16);
        let (w, h) = (side(b.width())?, side(b.height())?);
        let mut ctx = RenderContext::new_with(
            w,
            h,
            RenderSettings {
                num_threads: 0,
                ..RenderSettings::default()
            },
        );
        ctx.set_transform(Affine::translate((-b.x0, -b.y0)));
        for d in self.draws {
            match d {
                Draw::Clip(p) => ctx.push_clip_path(&p),
                Draw::PopClip => ctx.pop_clip(),
                Draw::Layer(mode) => ctx.push_blend_layer(mode),
                Draw::PopLayer => ctx.pop_layer(),
                Draw::Fill(path, paint, placed) => {
                    ctx.set_paint(*paint);
                    ctx.set_paint_transform(placed);
                    match path {
                        Some(p) => ctx.fill_path(&p),
                        None => ctx.fill_rect(&b),
                    }
                }
            }
        }
        ctx.flush();
        let mut pm = Pixmap::new(w, h);
        ctx.render(&mut pm, &mut Resources::new());
        Some(Drawn {
            left: b.x0 as i32,
            top: -b.y0 as i32,
            w,
            h,
            pixels: if self.colored {
                GlyphPixels::Color(pm.data_as_u8_slice().to_vec())
            } else {
                GlyphPixels::Mask(pm.data().iter().map(|p| p.a).collect())
            },
        })
    }
}

impl ColorPainter for Layers<'_> {
    fn push_transform(&mut self, t: Transform) {
        self.transforms.push(self.transform() * affine(t));
    }

    fn pop_transform(&mut self) {
        self.transforms.pop();
    }

    fn push_clip_glyph(&mut self, id: GlyphId) {
        let path = self.outline(id);
        self.clip(path);
    }

    fn push_clip_box(&mut self, b: BoundingBox<f32>) {
        let b = Rect::new(
            b.x_min.into(),
            b.y_min.into(),
            b.x_max.into(),
            b.y_max.into(),
        );
        self.clip(self.transform() * b.to_path(0.1));
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
        self.open = self.open.saturating_sub(1);
        self.take(Draw::PopClip);
    }

    fn fill(&mut self, brush: Brush<'_>) {
        let placed = self.transform() * turned(&brush);
        self.paint(None, &brush, placed);
    }

    fn fill_glyph(&mut self, id: GlyphId, t: Option<Transform>, brush: Brush<'_>) {
        let path = self.outline(id);
        let t = t.map(affine).unwrap_or_default();
        let placed = self.transform() * t * turned(&brush);
        self.paint(Some(path), &brush, placed);
    }

    fn push_layer(&mut self, mode: CompositeMode) {
        self.open += 1;
        self.layers += 1;
        self.take(Draw::Layer(blend(mode)));
    }

    fn pop_layer(&mut self) {
        self.open = self.open.saturating_sub(1);
        self.take(Draw::PopLayer);
    }
}

/// Collects an outline under a transform, as long as the glyph's work
/// stays within its bound: each element, and each 4 px tile its edges
/// cross.
struct Pen {
    path: BezPath,
    to: Affine,
    last: Point,
    work: f64,
}

impl Pen {
    /// The point in pixels; `None` past the bound.
    fn at(&mut self, x: f32, y: f32) -> Option<Point> {
        let p = self.to * Point::new(x.into(), y.into());
        self.work += 1.0 + self.last.distance(p) / 4.0;
        self.last = p;
        (self.work <= MAX_WORK).then_some(p)
    }
}

impl OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        if let Some(p) = self.at(x, y) {
            self.path.move_to(p);
        }
    }

    fn line_to(&mut self, x: f32, y: f32) {
        if let Some(p) = self.at(x, y) {
            self.path.line_to(p);
        }
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        if let (Some(c), Some(p)) = (self.at(cx, cy), self.at(x, y)) {
            self.path.quad_to(c, p);
        }
    }

    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        if let (Some(a), Some(b), Some(p)) = (self.at(ax, ay), self.at(bx, by), self.at(x, y)) {
            self.path.curve_to(a, b, p);
        }
    }

    fn close(&mut self) {
        if self.work <= MAX_WORK {
            self.path.close_path();
        }
    }
}

/// Finite, and no farther from the pen than [`MAX_REACH`].
fn reachable(b: Rect) -> bool {
    [b.x0, b.y0, b.x1, b.y1]
        .iter()
        .all(|v| v.abs() <= MAX_REACH)
}

fn affine(t: Transform) -> Affine {
    Affine::new([t.xx, t.yx, t.xy, t.yy, t.dx, t.dy].map(f64::from))
}

/// See the sweep in [`Layers::brush`].
fn turned(brush: &Brush) -> Affine {
    match brush {
        Brush::SweepGradient { .. } => Affine::scale_non_uniform(1.0, -1.0),
        _ => Affine::IDENTITY,
    }
}

fn blend(mode: CompositeMode) -> BlendMode {
    use CompositeMode as M;
    let compose = |c| BlendMode::new(Mix::Normal, c);
    let mix = |m| BlendMode::new(m, Compose::SrcOver);
    match mode {
        M::Clear => compose(Compose::Clear),
        M::Src => compose(Compose::Copy),
        M::Dest => compose(Compose::Dest),
        M::DestOver => compose(Compose::DestOver),
        M::SrcIn => compose(Compose::SrcIn),
        M::DestIn => compose(Compose::DestIn),
        M::SrcOut => compose(Compose::SrcOut),
        M::DestOut => compose(Compose::DestOut),
        M::SrcAtop => compose(Compose::SrcAtop),
        M::DestAtop => compose(Compose::DestAtop),
        M::Xor => compose(Compose::Xor),
        M::Plus => compose(Compose::Plus),
        M::Screen => mix(Mix::Screen),
        M::Overlay => mix(Mix::Overlay),
        M::Darken => mix(Mix::Darken),
        M::Lighten => mix(Mix::Lighten),
        M::ColorDodge => mix(Mix::ColorDodge),
        M::ColorBurn => mix(Mix::ColorBurn),
        M::HardLight => mix(Mix::HardLight),
        M::SoftLight => mix(Mix::SoftLight),
        M::Difference => mix(Mix::Difference),
        M::Exclusion => mix(Mix::Exclusion),
        M::Multiply => mix(Mix::Multiply),
        M::HslHue => mix(Mix::Hue),
        M::HslSaturation => mix(Mix::Saturation),
        M::HslColor => mix(Mix::Color),
        M::HslLuminosity => mix(Mix::Luminosity),
        M::SrcOver | M::Unknown => BlendMode::default(),
    }
}

// ---------------------------------------------------------------------------
// Bitmaps

/// (review) Whether the font's plain bitmaps of `glyph` are ones, and at
/// `size` no larger than is drawn: swash allocates what a picture in one
/// says it is, and what a tiny strike scales to.
pub(crate) fn plain_bitmap_fits(data: &[u8], index: u32, glyph: u32, size: f32) -> bool {
    let fits = || {
        let font = FontRef::from_index(data, index).ok()?;
        let read = BitmapStrikes::with_format(&font, BitmapFormat::Ebdt)?;
        let id = u16::try_from(glyph).ok()?;
        let mut drawn = swash::FontRef::from_index(data, index as usize)?
            .alpha_strikes()
            .enumerate();
        // Each that swash may take the glyph from has one read here.
        Some(drawn.all(|(i, s)| {
            !s.contains(id)
                || read
                    .get(i)
                    .and_then(|r| r.get(GlyphId::new(glyph)))
                    .is_some_and(|g| {
                        let side = g.width.max(g.height) as f32 * size / f32::from(s.ppem());
                        matches!(g.data, BitmapData::Mask(_)) && side <= f32::from(MAX_SIDE)
                    })
        }))
    };
    std::panic::catch_unwind(fits).ok().flatten() == Some(true)
}

/// The strike nearest above `size` (else the largest), scaled to it.
fn bitmap(font: &FontRef, id: GlyphId, size: f32, dx: f32) -> Option<Drawn> {
    let g = [BitmapFormat::Sbix, BitmapFormat::Cbdt]
        .into_iter()
        .filter_map(|format| BitmapStrikes::with_format(font, format))
        .find_map(|strikes| strikes.glyph_for_size(Size::new(size), id))?;
    let em = size / f32::from(font.head().ok()?.units_per_em());
    let (kx, ky) = (size / g.ppem_x, size / g.ppem_y);
    if ![em, kx, ky].iter().all(|k| k.is_finite() && *k > 0.0) {
        return None;
    }
    let (sw, sh, source) = decode(&g)?;
    // Rounded so that the scale 1 a strike is made for stays exact.
    let side = |n: usize, k: f32| {
        let v = (n as f32 * k - 0.01).ceil().max(1.0);
        (v <= f32::from(MAX_SIDE)).then_some(v as u16)
    };
    let (w, h) = (side(sw, kx)?, side(sh, ky)?);
    let left = g.bearing_x * em + g.inner_bearing_x * kx + dx;
    let mut top = g.bearing_y * em + g.inner_bearing_y * ky;
    if let Origin::BottomLeft = g.placement_origin {
        top += sh as f32 * ky;
    }
    let pixels = resize(&source, (sw, sh), (w.into(), h.into()), (kx, ky));
    Some(Drawn {
        left: left.round() as i32,
        top: top.round() as i32,
        w,
        h,
        pixels: GlyphPixels::Color(pixels),
    })
}

/// A strike's bitmap: its sides and its premultiplied RGBA.
fn decode(g: &BitmapGlyph) -> Option<(usize, usize, Vec<u8>)> {
    let sides = |w: u32, h: u32| {
        let ok = |v: u32| (1..=MAX_BITMAP).contains(&v);
        (ok(w) && ok(h)).then_some((w as usize, h as usize))
    };
    match &g.data {
        BitmapData::Bgra(data) => {
            let (w, h) = sides(g.width, g.height)?;
            let mut px = data.get(..w * h * 4)?.to_vec();
            px.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
            Some((w, h, px))
        }
        BitmapData::Png(data) => {
            let mut png = png::Decoder::new(std::io::Cursor::new(*data));
            png.set_transformations(png::Transformations::normalize_to_color8());
            // Compressed, and of no use here.
            png.set_ignore_text_chunk(true);
            png.set_ignore_iccp_chunk(true);
            let mut png = png.read_info().ok()?;
            let (w, h) = sides(png.info().width, png.info().height)?;
            let mut buf = vec![0; png.output_buffer_size()?];
            let frame = png.next_frame(&mut buf).ok()?;
            let mut px = Vec::with_capacity(w * h * 4);
            for p in buf.chunks_exact(frame.color_type.samples()).take(w * h) {
                let (rgb, a) = match *p {
                    [l] => ([l; 3], 255),
                    [l, a] => ([l; 3], a),
                    [r, g, b] => ([r, g, b], 255),
                    [r, g, b, a] => ([r, g, b], a),
                    _ => return None,
                };
                let of = |c: u8| ((u32::from(c) * u32::from(a) + 127) / 255) as u8;
                px.extend_from_slice(&[of(rgb[0]), of(rgb[1]), of(rgb[2]), a]);
            }
            (px.len() == w * h * 4).then_some((w, h, px))
        }
        BitmapData::Mask(_) => None,
    }
}

/// `src` scaled by `k` from its top left corner onto `to` pixels:
/// each the mean of what it covers when smaller, blended between the
/// nearest two each way when larger, and nothing past the edges.
fn resize(src: &[u8], from: (usize, usize), to: (usize, usize), k: (f32, f32)) -> Vec<u8> {
    if k == (1.0, 1.0) && from == to {
        return src.to_vec();
    }
    let (columns, rows) = (weights(from.0, to.0, k.0), weights(from.1, to.1, k.1));
    let mut across = vec![[0f32; 4]; to.0 * from.1];
    for (line, out) in src
        .chunks_exact(from.0 * 4)
        .zip(across.chunks_exact_mut(to.0))
    {
        for ((first, ws), out) in columns.iter().zip(out) {
            for (p, w) in line.chunks_exact(4).skip(*first).zip(ws) {
                (0..4).for_each(|c| out[c] += f32::from(p[c]) * w);
            }
        }
    }
    let mut px = Vec::with_capacity(to.0 * to.1 * 4);
    for (first, ws) in &rows {
        for x in 0..to.0 {
            let mut sum = [0f32; 4];
            for (line, w) in across.chunks_exact(to.0).skip(*first).zip(ws) {
                (0..4).for_each(|c| sum[c] += line[x][c] * w);
            }
            px.extend(sum.map(|v| (v + 0.5) as u8));
        }
    }
    px
}

/// For each of `to` pixels along a side of `from` scaled by `k`: the
/// first source pixel it takes from, and how much of each from there on.
fn weights(from: usize, to: usize, k: f32) -> Vec<(usize, Vec<f32>)> {
    let half = (0.5 / k).max(0.5);
    (0..to)
        .map(|i| {
            let center = (i as f32 + 0.5) / k;
            let reach = if k < 1.0 { half } else { 1.0 };
            let first = (center - reach).floor().max(0.0) as usize;
            let last = ((center + reach).ceil().max(0.0) as usize).min(from);
            let ws = (first..last)
                .map(|s| {
                    let s = s as f32;
                    if k < 1.0 {
                        let covered = (s + 1.0).min(center + half) - s.max(center - half);
                        covered.max(0.0) / (2.0 * half)
                    } else {
                        (1.0 - (s + 0.5 - center).abs()).max(0.0)
                    }
                })
                .collect();
            (first, ws)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// A font damaged anywhere draws something or nothing: no panic gets
    /// out and none takes long. 1,500 copies of each kind, up to eight
    /// bytes changed in each, every glyph drawn.
    #[test]
    fn damaged_fonts_draw_without_harm() {
        // xorshift64: the same copies every run.
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        for name in [
            "emoji-cbdt.ttf",
            "emoji-sbix.ttf",
            "emoji-colrv0.ttf",
            "emoji-colrv1.ttf",
        ] {
            let whole = std::fs::read(dir.join(name)).unwrap();
            let sound = (0..12).filter_map(|g| draw(&whole, 0, g, 30.0, &[], 0.0));
            assert!(sound.count() >= 4, "{name}");
            let (mut drawn, mut slowest) = (0, Duration::ZERO);
            for _ in 0..1500 {
                let mut font = whole.clone();
                for _ in 0..=next(8) {
                    let at = next(font.len());
                    font[at] = [next(256) as u8, 0, 0xFF, 0x7F, 0x80][next(5)];
                }
                let from = Instant::now();
                has_tables(&font, 0);
                for g in 0..12 {
                    let Some(d) = draw(&font, 0, g, 30.0, &[], 0.25) else {
                        continue;
                    };
                    drawn += 1;
                    let n = usize::from(d.w) * usize::from(d.h);
                    assert!(n > 0);
                    match d.pixels {
                        GlyphPixels::Mask(m) => assert_eq!(m.len(), n),
                        GlyphPixels::Color(c) => assert_eq!(c.len(), n * 4),
                    }
                }
                slowest = slowest.max(from.elapsed());
            }
            eprintln!("{name}: 1500 damaged drew {drawn} glyphs, the slowest in {slowest:?}");
            assert!(drawn > 1500, "{name}: {drawn} drew, so little was tried");
            assert!(slowest < Duration::from_secs(5), "{name}: {slowest:?}");
        }
    }
}
