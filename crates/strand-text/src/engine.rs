//! The synchronous text engine: parley shaping plus swash rasterisation
//! into the per-scale atlases. [`crate::TextWorker`] runs one on its own
//! thread; tests and benchmarks can drive one directly.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use parley::fontique::{Blob, Collection, CollectionOptions, GenericFamily, SourceCache};
use parley::{
    Alignment, AlignmentOptions, FontContext, FontFamily, FontStyle, FontWeight, LayoutContext,
    LineHeight, PositionedLayoutItem, StyleProperty,
};
use strand_scene::{LogicalSize, Rect, Scale};
use swash::scale::{Render, ScaleContext, Source, StrikeWith, image::Content, image::Image};
use swash::zeno::{Angle, Format, Transform, Vector};
use swash::{CacheKey, FontRef};

use crate::atlas::{
    AtlasConfig, AtlasUpload, CachedGlyph, GlyphAtlas, GlyphKey, GlyphPixels, PageId,
};
use crate::color;
use crate::{
    CaretStop, Ellipsis, GlyphRun, PlacedGlyph, TextAlign, TextLayout, TextRequest, TextSpan,
};

/// Largest font size shaped, in physical pixels; larger requests are
/// shaped at this size so one value from a bad expression cannot stall the
/// worker or exhaust memory.
pub const MAX_FONT_PX: f32 = 512.0;

/// Longest text shaped, in bytes; longer text is cut at a character
/// boundary. Keeps one request from occupying the worker for long.
pub const MAX_TEXT_BYTES: usize = 64 * 1024;

/// Horizontal subpixel positions per pixel. Glyph origins are snapped to a
/// quarter pixel horizontally and a whole pixel vertically.
pub const SUBPIXEL_STEPS: u8 = 4;

/// Where fonts come from.
#[derive(Clone, Debug)]
pub struct FontConfig {
    /// Load system fonts through fontique (fontconfig directories on Linux).
    pub system_fonts: bool,
    /// Extra font files (TTF/OTF/TTC bytes) registered before any lookup.
    /// With `system_fonts` off, the generic families (`sans-serif`, …)
    /// resolve to these.
    pub fonts: Vec<Arc<Vec<u8>>>,
    pub atlas: AtlasConfig,
}

impl Default for FontConfig {
    fn default() -> Self {
        Self {
            system_fonts: true,
            fonts: Vec::new(),
            atlas: AtlasConfig::default(),
        }
    }
}

impl FontConfig {
    /// Only the given fonts, no system lookup: deterministic across
    /// machines.
    pub fn isolated(fonts: Vec<Arc<Vec<u8>>>) -> Self {
        Self {
            system_fonts: false,
            fonts,
            atlas: AtlasConfig::default(),
        }
    }
}

/// Shapes text and rasterises glyphs.
pub struct TextEngine {
    /// What it was made from: [`TextEngine::reload_fonts`] makes it again.
    config: FontConfig,
    font_cx: FontContext,
    /// Brushes are span indices plus one (0: no span).
    layout_cx: LayoutContext<u32>,
    scale_cx: ScaleContext,
    atlas_config: AtlasConfig,
    atlases: HashMap<Scale, GlyphAtlas>,
    /// swash's key for each font used, and whether it has glyphs with
    /// their own colours ([`color::has_tables`]).
    fonts: HashMap<(u64, u32), (CacheKey, bool)>,
    image: Image,
    clock: u64,
}

impl std::fmt::Debug for TextEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextEngine")
            .field("atlases", &self.atlases)
            .field("clock", &self.clock)
            .finish_non_exhaustive()
    }
}

impl TextEngine {
    pub fn new(config: FontConfig) -> Self {
        let mut collection = Collection::new(CollectionOptions {
            shared: false,
            system_fonts: config.system_fonts,
        });
        let mut families = Vec::new();
        for data in &config.fonts {
            let blob: Blob<u8> = Blob::new(data.clone());
            for (family, _) in collection.register_fonts(blob, None) {
                if !families.contains(&family) {
                    families.push(family);
                }
            }
        }
        if !config.system_fonts && !families.is_empty() {
            for generic in [
                GenericFamily::SansSerif,
                GenericFamily::Serif,
                GenericFamily::Monospace,
                GenericFamily::SystemUi,
                GenericFamily::UiSansSerif,
            ] {
                collection.set_generic_families(generic, families.iter().copied());
            }
        }
        Self {
            config: config.clone(),
            font_cx: FontContext {
                collection,
                source_cache: SourceCache::default(),
            },
            layout_cx: LayoutContext::new(),
            scale_cx: ScaleContext::new(),
            atlas_config: config.atlas,
            atlases: HashMap::new(),
            fonts: HashMap::new(),
            image: Image::new(),
            clock: 0,
        }
    }

    /// The installed fonts changed (a fontconfig directory: the watcher's
    /// `CacheKind::Fonts`): look them up afresh. Every shaped layout and
    /// rasterised glyph is stale (the atlases start empty), so a holder of
    /// layouts shapes them again.
    /// A panic while reading the fonts (fontique panics when fontconfig
    /// knows no font at all) keeps the engine as it was.
    pub fn reload_fonts(&mut self) {
        let config = self.config.clone();
        if let Ok(fresh) = std::panic::catch_unwind(move || TextEngine::new(config)) {
            *self = fresh;
        }
    }

    /// Family names the engine can resolve.
    pub fn family_names(&mut self) -> Vec<String> {
        self.font_cx
            .collection
            .family_names()
            .map(str::to_owned)
            .collect()
    }

    /// Pages currently allocated in the atlas for `scale`.
    pub fn atlas_pages(&self, scale: Scale) -> usize {
        self.atlases.get(&scale).map_or(0, GlyphAtlas::page_count)
    }

    /// Alpha bytes of the atlas pages for `scale`.
    pub fn atlas_bytes(&self, scale: Scale) -> usize {
        self.atlases.get(&scale).map_or(0, GlyphAtlas::bytes)
    }

    /// Glyphs cached in the atlas for `scale`.
    pub fn atlas_glyphs(&self, scale: Scale) -> usize {
        self.atlases.get(&scale).map_or(0, GlyphAtlas::glyph_count)
    }

    /// Drops the atlas for `scale` (no output uses it any more). Glyphs at
    /// that scale are rasterised and uploaded again if it comes back.
    pub fn drop_scale(&mut self, scale: Scale) {
        self.atlases.remove(&scale);
    }

    /// Shapes `req.text` and rasterises any glyphs the atlas lacks.
    /// Non-finite or out-of-range sizes, widths and weights are replaced by
    /// safe values first (they can come from user expressions).
    pub fn layout(&mut self, req: &TextRequest) -> TextLayout {
        self.clock += 1;
        let now = self.clock;
        let scale = req.scale;
        let s = scale.as_f32();
        let default = strand_scene::Font::default();
        let size = req.style.font.size;
        let size = if size.is_finite() && size > 0.0 {
            size.min(MAX_FONT_PX / s)
        } else {
            default.size
        };
        let weight = req.style.font.weight.clamp(1, 1000) as f32;
        let line_height = req
            .style
            .line_height
            .filter(|l| l.is_finite() && *l > 0.0)
            .map(|l| l.min(100.0));
        let max_width = req
            .max_width
            .filter(|w| w.is_finite() && *w >= 0.0)
            .map(|w| (w * s).min(1e7));

        let mut end = req.text.len().min(MAX_TEXT_BYTES);
        while !req.text.is_char_boundary(end) {
            end -= 1;
        }
        let full = &req.text[..end];
        let base = Shape {
            family: req.style.font.family.as_str(),
            size,
            weight,
            line_height,
            scale: s,
            max_width,
            align: req.style.align,
        };
        let (text, spans) = cut(full, &req.style.spans, &[Piece::Text(0..full.len())]);
        let mut layout = base.layout(&mut self.layout_cx, &mut self.font_cx, &text, &spans);
        let mut spans = spans;
        // Truncation: `max_lines`, and `ellipsis` (one line unless
        // `max_lines` says otherwise).
        let limit = req
            .style
            .max_lines
            .map(|n| n.max(1) as usize)
            .or(req.style.ellipsis.map(|_| 1));
        if let Some(limit) = limit {
            let ellipsis = req.style.ellipsis;
            let fits = |l: &parley::Layout<u32>| {
                l.len() <= limit
                    && (ellipsis.is_none() || max_width.is_none_or(|w| l.width() <= w + 0.5))
            };
            if !fits(&layout) {
                // Text past the last allowed line can never be kept.
                let keep_end = layout
                    .lines()
                    .nth(limit - 1)
                    .map_or(text.len(), |l| l.text_range().end);
                let pieces = match ellipsis {
                    None => vec![Piece::Text(0..trim_end(&text, keep_end))],
                    Some(e) => {
                        let bounds: Vec<usize> = text
                            .char_indices()
                            .map(|(i, _)| i)
                            .chain([text.len()])
                            .collect();
                        let n = bounds.len() - 1;
                        let pieces_for = |k: usize| -> Vec<Piece> {
                            match e {
                                Ellipsis::End => vec![
                                    Piece::Text(0..trim_end(&text, bounds[k])),
                                    Piece::Ellipsis,
                                ],
                                Ellipsis::Start => vec![
                                    Piece::Ellipsis,
                                    Piece::Text(trim_start(&text, bounds[n - k])..text.len()),
                                ],
                                Ellipsis::Middle => vec![
                                    Piece::Text(0..trim_end(&text, bounds[k.div_ceil(2)])),
                                    Piece::Ellipsis,
                                    Piece::Text(trim_start(&text, bounds[n - k / 2])..text.len()),
                                ],
                            }
                        };
                        // Largest kept character count that fits.
                        let mut lo = 0;
                        let mut hi = match e {
                            Ellipsis::End => bounds.partition_point(|b| *b < keep_end),
                            _ => n,
                        }
                        .min(n.saturating_sub(1));
                        while lo < hi {
                            let mid = (lo + hi).div_ceil(2);
                            let (t, sp) = cut(&text, &spans, &pieces_for(mid));
                            let l = base.layout(&mut self.layout_cx, &mut self.font_cx, &t, &sp);
                            if fits(&l) {
                                lo = mid;
                            } else {
                                hi = mid - 1;
                            }
                        }
                        pieces_for(lo)
                    }
                };
                let (t, sp) = cut(&text, &spans, &pieces);
                layout = base.layout(&mut self.layout_cx, &mut self.font_cx, &t, &sp);
                spans = sp;
            }
        }

        let atlas = self
            .atlases
            .entry(scale)
            .or_insert_with(|| GlyphAtlas::new(scale, self.atlas_config));
        atlas.trim(now);
        let mut runs = Vec::new();
        let mut uploads = Vec::new();
        let mut leases = Vec::new();
        let mut leased: HashSet<PageId> = HashSet::new();
        let mut incomplete = false;
        let mut ink = Rect::default();
        let mut baseline = None;
        let mut carets = Vec::new();

        for (n, line) in layout.lines().enumerate() {
            baseline.get_or_insert(line.metrics().baseline / s);
            // Caret stops: each cluster's start, then the line's end.
            let mut end: Option<(u32, f32)> = None;
            // (review) A span cuts a run into glyph runs, each of which
            // names the whole run: read once, at the first.
            let mut read = None;
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(glyph_run) = item else {
                    continue;
                };
                if read.replace(glyph_run.run().index()) == Some(glyph_run.run().index()) {
                    continue;
                }
                let mut x = glyph_run.offset();
                for c in glyph_run.run().visual_clusters() {
                    let r = c.text_range();
                    let (at, after) = if c.is_rtl() {
                        (r.end, r.start)
                    } else {
                        (r.start, r.end)
                    };
                    carets.push(CaretStop {
                        byte: at as u32,
                        x: x / s,
                        line: n as u32,
                    });
                    x += c.advance();
                    end = Some((after as u32, x / s));
                }
            }
            if let Some((byte, x)) = end {
                carets.push(CaretStop {
                    byte,
                    x,
                    line: n as u32,
                });
            }
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(glyph_run) = item else {
                    continue;
                };
                let run = glyph_run.run();
                let font = run.font();
                let font_size = run.font_size();
                let synthesis = run.synthesis();
                let coords = run.normalized_coords();
                let coords_hash = {
                    let mut h = DefaultHasher::new();
                    coords.hash(&mut h);
                    h.finish()
                };
                let skew = synthesis.skew().unwrap_or(0.0);
                let brush = glyph_run.style().brush as usize;
                let span = brush.checked_sub(1).and_then(|i| spans.get(i));
                let color = span.and_then(|sp| sp.color);
                // A decoration line across the run, `offset` above the
                // baseline (negative below it), `size` thick.
                let line = |offset: f32, size: f32| {
                    let top = (glyph_run.baseline() - offset).round();
                    let x0 = glyph_run.offset().floor();
                    let x1 = (glyph_run.offset() + glyph_run.advance()).ceil();
                    Rect::new(
                        x0 as i32,
                        top as i32,
                        (x1 - x0).max(0.0) as u32,
                        size.round().max(1.0) as u32,
                    )
                };
                let m = run.metrics();
                let underline = span
                    .is_some_and(|sp| sp.underline)
                    .then(|| line(m.underline_offset, m.underline_size));
                let strike = span
                    .is_some_and(|sp| sp.strikethrough)
                    .then(|| line(m.strikethrough_offset, m.strikethrough_size));
                let font_id = font.data.id();
                let data = font.data.data();
                let (cache_key, colors) = *self
                    .fonts
                    .entry((font_id, font.index))
                    .or_insert_with(|| (CacheKey::new(), color::has_tables(data, font.index)));
                let Some(mut font_ref) = FontRef::from_index(data, font.index as usize) else {
                    continue;
                };
                font_ref.key = cache_key;
                // CSS `font-synthesis-weight`: a face is emboldened only
                // for a bold request (600 and up) it is not bold enough
                // for. fontique asks for it whenever the request is
                // heavier than the face, so a theme's 500 on a machine
                // with only a 400 and a 700 face (DejaVu Sans) would
                // draw faux bold where medium is meant.
                let requested = brush
                    .checked_sub(1)
                    .and_then(|i| spans.get(i))
                    .and_then(|sp| sp.weight)
                    .map_or(weight, |w| w.clamp(1, 1000) as f32);
                let embolden = synthesis.embolden()
                    && requested >= 600.0
                    && font_ref.attributes().weight().0 < 600;
                let mut scaler = self
                    .scale_cx
                    .builder(font_ref)
                    .size(font_size)
                    .hint(false)
                    .normalized_coords(coords.iter())
                    .build();

                let mut glyphs = Vec::new();
                // Whether those have their own colours: a run is one or
                // the other.
                let mut colored = false;
                for g in glyph_run.positioned_glyphs() {
                    let mut px = g.x.floor();
                    let mut bucket = ((g.x - px) * SUBPIXEL_STEPS as f32).round() as u8;
                    if bucket >= SUBPIXEL_STEPS {
                        px += 1.0;
                        bucket = 0;
                    }
                    let py = g.y.round();
                    let key = GlyphKey {
                        font_id,
                        font_index: font.index,
                        glyph: g.id,
                        size_bits: font_size.to_bits(),
                        subpixel: bucket,
                        embolden,
                        skew: skew as i8,
                        coords: coords_hash,
                    };
                    let cached = match atlas.get(&key) {
                        Some(c) => c,
                        None => {
                            let dx = bucket as f32 / SUBPIXEL_STEPS as f32;
                            // One with its own colours keeps its shape:
                            // it is neither emboldened nor slanted.
                            let drawn = colors
                                .then(|| color::draw(data, font.index, g.id, font_size, coords, dx))
                                .flatten()
                                .or_else(|| {
                                    let bitmap = || {
                                        color::plain_bitmap_fits(data, font.index, g.id, font_size)
                                    };
                                    rasterise(
                                        &mut scaler,
                                        bitmap,
                                        &mut self.image,
                                        g.id,
                                        dx,
                                        embolden,
                                        skew,
                                    )
                                });
                            let c = store(drawn, atlas, &mut uploads, now);
                            // An atlas allocation failure is not cached:
                            // a later request retries once pages free up.
                            let Some(c) = c else {
                                incomplete = true;
                                continue;
                            };
                            atlas.insert(key, c);
                            c
                        }
                    };
                    let Some(slot) = cached.slot else { continue };
                    if cached.colored != colored {
                        if !glyphs.is_empty() {
                            runs.push(GlyphRun {
                                font_size,
                                color,
                                colored,
                                glyphs: std::mem::take(&mut glyphs),
                                underline: None,
                                strike: None,
                            });
                        }
                        colored = cached.colored;
                    }
                    let lease = atlas.touch(slot.page, now);
                    if leased.insert(slot.page) {
                        leases.push(lease);
                    }
                    let placed = PlacedGlyph {
                        x: px as i32 + cached.left,
                        y: py as i32 - cached.top,
                        slot,
                    };
                    ink = ink.union(Rect::new(placed.x, placed.y, slot.w as u32, slot.h as u32));
                    glyphs.push(placed);
                }
                for l in underline.iter().chain(&strike) {
                    ink = ink.union(*l);
                }
                if !glyphs.is_empty() || underline.is_some() || strike.is_some() {
                    runs.push(GlyphRun {
                        font_size,
                        color,
                        colored,
                        glyphs,
                        underline,
                        strike,
                    });
                }
            }
        }

        TextLayout {
            key: req.key,
            scale,
            size: LogicalSize::new(layout.width() / s, layout.height() / s),
            baseline: baseline.unwrap_or(0.0),
            ink,
            runs,
            carets,
            uploads,
            leases,
            reset: false,
            incomplete,
            atlas_pages: Some(atlas.page_ids()),
        }
    }
}

/// CSS generic family names.
const GENERICS: [&str; 9] = [
    "serif",
    "sans-serif",
    "monospace",
    "cursive",
    "fantasy",
    "system-ui",
    "emoji",
    "math",
    "fangsong",
];

/// Words in a family name that mark a monospace face.
const MONO_WORDS: [&str; 5] = ["mono", "code", "courier", "consol", "terminal"];

/// `family` with a generic family appended when it names none, so a
/// theme's `"Inter"` on a machine without Inter falls back to the system
/// sans (whole words, not a per-glyph mix of fallback fonts): `monospace`
/// for a family whose name says it is one (`"JetBrains Mono"`, `"Fira
/// Code"`), so columns stay aligned, else `sans-serif` (decisions.md,
/// wave3-theme).
fn with_generic(family: &str) -> std::borrow::Cow<'_, str> {
    let has_generic = family.split(',').any(|f| {
        let f = f.trim().trim_matches(|c| c == '"' || c == '\'');
        GENERICS.iter().any(|g| g.eq_ignore_ascii_case(f))
    });
    if has_generic {
        return family.into();
    }
    let lower = family.to_ascii_lowercase();
    let generic = if MONO_WORDS.iter().any(|w| lower.contains(w)) {
        "monospace"
    } else {
        "sans-serif"
    };
    format!("{family}, {generic}").into()
}

/// Shaping parameters shared by every attempt at one request.
#[derive(Copy, Clone)]
struct Shape<'a> {
    family: &'a str,
    size: f32,
    weight: f32,
    line_height: Option<f32>,
    scale: f32,
    /// Physical pixels.
    max_width: Option<f32>,
    align: TextAlign,
}

impl Shape<'_> {
    fn layout(
        &self,
        layout_cx: &mut LayoutContext<u32>,
        font_cx: &mut FontContext,
        text: &str,
        spans: &[TextSpan],
    ) -> parley::Layout<u32> {
        let mut builder = layout_cx.ranged_builder(font_cx, text, self.scale, true);
        builder.push_default(StyleProperty::FontFamily(FontFamily::Source(with_generic(
            self.family,
        ))));
        builder.push_default(StyleProperty::FontSize(self.size));
        builder.push_default(StyleProperty::FontWeight(FontWeight::new(self.weight)));
        if let Some(lh) = self.line_height {
            builder.push_default(StyleProperty::LineHeight(LineHeight::FontSizeRelative(lh)));
        }
        for (i, sp) in spans.iter().enumerate() {
            let r = sp.range.clone();
            builder.push(StyleProperty::Brush(i as u32 + 1), r.clone());
            if let Some(w) = sp.weight {
                builder.push(
                    StyleProperty::FontWeight(FontWeight::new(w.clamp(1, 1000) as f32)),
                    r.clone(),
                );
            }
            if sp.italic {
                builder.push(StyleProperty::FontStyle(FontStyle::Italic), r.clone());
            }
            if sp.underline {
                builder.push(StyleProperty::Underline(true), r.clone());
            }
            if sp.strikethrough {
                builder.push(StyleProperty::Strikethrough(true), r.clone());
            }
            if let Some(family) = &sp.family {
                builder.push(
                    StyleProperty::FontFamily(FontFamily::Source(with_generic(family))),
                    r,
                );
            }
        }
        let mut layout: parley::Layout<u32> = builder.build(text);
        layout.break_all_lines(self.max_width);
        let alignment = match self.align {
            TextAlign::Start => Alignment::Start,
            TextAlign::Center => Alignment::Center,
            TextAlign::End => Alignment::End,
        };
        layout.align(alignment, AlignmentOptions::default());
        layout
    }
}

/// A piece of truncated text: a byte range of the source, or the "…".
#[derive(Clone, Debug)]
enum Piece {
    Text(std::ops::Range<usize>),
    Ellipsis,
}

const ELLIPSIS: &str = "\u{2026}";

/// Builds the text made of `pieces` and moves `spans` (byte ranges of
/// `text`) onto it. Span ranges are clipped and snapped to character
/// boundaries; empty ones are dropped.
fn cut(text: &str, spans: &[TextSpan], pieces: &[Piece]) -> (String, Vec<TextSpan>) {
    let mut out = String::new();
    // (source start, source end, output start) of each text piece.
    let mut map = Vec::new();
    for p in pieces {
        match p {
            Piece::Text(r) => {
                map.push((r.start, r.end, out.len()));
                out.push_str(&text[r.clone()]);
            }
            Piece::Ellipsis => out.push_str(ELLIPSIS),
        }
    }
    let snap = |mut i: usize| {
        i = i.min(text.len());
        while !text.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    let mut moved = Vec::new();
    for sp in spans {
        let (a, b) = (snap(sp.range.start), snap(sp.range.end));
        for &(s0, s1, o) in &map {
            let (x, y) = (a.max(s0), b.min(s1));
            if x < y {
                moved.push(TextSpan {
                    range: o + x - s0..o + y - s0,
                    ..sp.clone()
                });
            }
        }
    }
    (out, moved)
}

/// `end` moved back over trailing whitespace.
fn trim_end(text: &str, end: usize) -> usize {
    text[..end].trim_end().len()
}

/// `start` moved forward over leading whitespace.
fn trim_start(text: &str, start: usize) -> usize {
    text.len() - text[start..].trim_start().len()
}

/// A glyph's pixels and where they sit: `left` of the pen and `top` above
/// the baseline to the corner of `w` by `h` pixels.
#[derive(Debug)]
pub(crate) struct Drawn {
    pub left: i32,
    pub top: i32,
    pub w: u16,
    pub h: u16,
    pub pixels: GlyphPixels,
}

/// (review) How far from the pen an outline may reach, in pixels: zeno
/// counts in 1/65536ths in 32 bits, and a line of 32,768 px never ended.
const MAX_REACH: f32 = 8192.0;

/// Whether an outline is one that may be drawn: no larger than what fits a
/// page of the atlas, and near the pen.
fn drawable(outline: &swash::scale::outline::Outline) -> bool {
    let b = outline.bounds();
    let side = f32::from(color::MAX_SIDE);
    // Said so that a bound that is no number is refused.
    outline.points().is_empty()
        || b.width() <= side
            && b.height() <= side
            && [b.min.x, b.min.y, b.max.x, b.max.y]
                .iter()
                .all(|v| v.abs() <= MAX_REACH)
}

/// The glyph's mask, `dx` pixels right of the pen; `None` when it has no
/// ink, or is far larger than a letter. `bitmap`: its bitmap may be drawn.
fn rasterise(
    scaler: &mut swash::scale::Scaler<'_>,
    bitmap: impl FnOnce() -> bool,
    image: &mut Image,
    glyph: u32,
    dx: f32,
    embolden: bool,
    skew: f32,
) -> Option<Drawn> {
    let glyph = u16::try_from(glyph).ok()?;
    let source = match scaler.scale_outline(glyph) {
        Some(outline) => drawable(&outline).then_some(Source::Outline)?,
        None => bitmap().then_some(Source::Bitmap(StrikeWith::BestFit))?,
    };
    let sources = [source];
    let mut render = Render::new(&sources);
    render.format(Format::Alpha).offset(Vector::new(dx, 0.0));
    if embolden {
        render.embolden(0.5);
    }
    if skew != 0.0 {
        render.transform(Some(Transform::skew(
            Angle::from_degrees(skew),
            Angle::from_degrees(0.0),
        )));
    }
    image.clear();
    if !render.render_into(scaler, glyph, image) || image.content != Content::Mask {
        return None;
    }
    let p = image.placement;
    Some(Drawn {
        left: p.left,
        top: p.top,
        w: u16::try_from(p.width).ok().filter(|w| *w > 0)?,
        h: u16::try_from(p.height).ok().filter(|h| *h > 0)?,
        pixels: GlyphPixels::Mask(image.data.clone()),
    })
}

/// Puts a drawn glyph in the atlas, to be uploaded; one with no pixels has
/// no slot. `None` when the atlas has no room for it.
fn store(
    drawn: Option<Drawn>,
    atlas: &mut GlyphAtlas,
    uploads: &mut Vec<AtlasUpload>,
    now: u64,
) -> Option<CachedGlyph> {
    let Some(d) = drawn else {
        return Some(CachedGlyph {
            slot: None,
            left: 0,
            top: 0,
            colored: false,
        });
    };
    let slot = atlas.allocate(d.w, d.h, now)?;
    let colored = matches!(d.pixels, GlyphPixels::Color(_));
    uploads.push(AtlasUpload {
        page: slot.page,
        page_size: atlas.page_size_of(slot.page),
        x: slot.x,
        y: slot.y,
        w: d.w,
        h: d.h,
        pixels: d.pixels,
    });
    Some(CachedGlyph {
        slot: Some(slot),
        left: d.left,
        top: d.top,
        colored,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_families_fall_back_to_their_generic() {
        assert_eq!(with_generic("Inter"), "Inter, sans-serif");
        assert_eq!(
            with_generic("\"JetBrains Mono\""),
            "\"JetBrains Mono\", monospace"
        );
        assert_eq!(with_generic("Fira Code"), "Fira Code, monospace");
        assert_eq!(with_generic("Inter, serif"), "Inter, serif");
        assert_eq!(with_generic("monospace"), "monospace");
    }
}
