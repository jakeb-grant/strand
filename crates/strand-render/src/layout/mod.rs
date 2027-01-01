//! Flex layout with taffy, on the render thread (design.md, "Layout,
//! animation and input").
//!
//! Each layout pass builds a taffy tree for one surface's subtree from the
//! resolved props, computes it and reads back one logical box per node, in
//! surface coordinates. Paint-only props (`x`, `y`, `scale`, `rotate`,
//! `opacity`, colours, shadows) are not read here: the flattener applies
//! `x`/`y` as an offset of the subtree, so changing them never relayouts.
//!
//! Containers:
//!
//! - `row`, `start`, `center`, `end`: a flex row; children are centred on
//!   the cross axis unless `align` says otherwise. `start`, `center` and
//!   `end` pack their children to their own side.
//! - `col`, `scroll`: a flex column; children stretch across.
//! - `stack`, `box`, surface roots and any other container: every child in
//!   one cell, stretched where its size is auto.
//! - `grid`: `columns: n` auto-sized columns.
//! - `split`: a grid of `1fr auto 1fr` with `start`, `center` and `end` in
//!   their own column, so the centre is truly centred whatever the sides
//!   hold.
//! - `list`: virtualised. Taffy sees it as one leaf sized from its rows'
//!   heights (measured ones, else an estimate); only the rows inside its
//!   viewport are laid out, each as a taffy root of its own.
//! - `spacer`: grows to take the space left.
//!
//! Text is measured from its delivered layouts (see [`TextSizes`]): never
//! blocking, a text not shaped yet takes no room of its own (nor the gap
//! beside it, where its box is nothing on its row's axis; in a list's
//! rows, which no frame waits for, and when a surface is sized, it is
//! estimated from its length), and the renderer lays out again when the
//! layout arrives.

use std::collections::{HashMap, HashSet};

use strand_scene::{
    Font, Insets, Length, LogicalRect, LogicalSize, NodeId, NodeKind, Prop, PropValue, Shadow,
    TokenScope, TokenTable,
};
use taffy::LayoutInput;
use taffy::prelude::{
    AlignContent, AlignItems, AvailableSpace, Dimension, LengthPercentageAuto, TaffyTree, auto,
    length, percent,
};

use crate::anim::SizeMap;
use crate::tree::{Node, SceneTree};

mod list;
mod style;
mod text;

pub use list::{
    FLING_DECAY, LAYOUT_OVERSCAN, ListBox, ListWindow, ScrollState, WINDOW_NEED, WINDOW_OVERSCAN,
};
use list::{ListSize, rows_height};
pub(crate) use list::{
    keep_in_view, layout_margin, list_columns, list_horizontal, relayout_list, row_span,
    scroll_axes, scrolls_content, translate_under,
};
pub(crate) use text::TextSizes;
use text::measure_leaf;

/// Width of `1ch` as a fraction of the font size (the `0` advance of
/// common UI fonts is 0.55–0.62 em).
pub const CH_EM: f32 = 0.6;

/// Row height a list assumes for rows it has not laid out yet, before any
/// row was measured.
pub const LIST_ROW_ESTIMATE: f32 = 32.0;

/// Largest size, logical pixels, a content-sized surface takes on either
/// axis (decisions.md, wave3-pixels): past it, `scroll` and `list` take
/// the rest, and a list lays out only the rows this much shows.
pub const MAX_CONTENT_SIZE: f32 = 4096.0;

/// Largest length read from props, logical pixels.
const MAX_LEN: f32 = 1e6;

/// One layout pass's result for a surface.
#[derive(Clone, Debug, Default)]
pub struct Boxes {
    /// Every laid-out node's border box in surface logical pixels, before
    /// paint offsets (`x`, `y`). Rows a list did not lay out are absent.
    pub rects: HashMap<NodeId, LogicalRect>,
    /// (seam-snap) How far each edge of a box in `rects` lies from where
    /// layout put it before snapping it to whole pixels: left, top,
    /// right, bottom (exact minus snapped, within half a pixel). Only
    /// boxes with a residue are here. Flattening rounds a box moved by a
    /// paint offset in flight from its exact edges, so two boxes whose
    /// edges meet exactly still meet while they move.
    pub residues: HashMap<NodeId, [f32; 4]>,
    /// The root's size as laid out (its content size for a content-sized
    /// surface).
    pub size: LogicalSize,
    /// How far shadows reach past the root's box.
    pub overhang: Insets,
    /// (shadow-buffer) How far shadows may reach past the root's box: the
    /// overhang, with every shadow a node may take (`Prop::ShadowRoom`:
    /// its `when`s', a hover's) where it is, and the shadows of boxes
    /// whose size or place may spring (a `~` on `width`, `height`,
    /// `size`, `x` or `y`, a size bound or set in a `when`, or an
    /// `enter`/`exit` pose) as they would reach were the box at any edge
    /// of the root: what a panel's or OSD's buffer reserves from its
    /// first frame, so a shadow showing or such a box moving or growing
    /// never resizes the surface.
    pub reach: Insets,
    /// List rows laid out in this pass, over all lists.
    pub rows_laid_out: usize,
    /// Rows that exist in lists, laid out or not.
    pub rows_total: usize,
    /// A list measured rows whose heights differed from its estimate:
    /// one more pass places everything where it belongs.
    pub(crate) unsettled: bool,
    /// (M4) Each `scroll` and `list` laid out: the offset these boxes
    /// show it at and which of its rows they hold.
    pub lists: HashMap<NodeId, ListBox>,
}

/// How the root is sized.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum RootSize {
    /// The surface's box: `frame`.
    Fixed(LogicalRect),
    /// Sized by its content, with an optional definite width (a bar's
    /// output width) and height (a bar's thickness).
    Content {
        width: Option<f32>,
        height: Option<f32>,
    },
    /// (popup-shrink) Sized by its content as [`RootSize::Content`] is,
    /// and placed inside `frame`, the surface's box: on each axis at
    /// `at` (0 the start, 1 the end) of the room its content leaves
    /// there, in whole logical pixels. An axis whose content is larger
    /// than the frame is laid out at the frame's size, as
    /// [`RootSize::Fixed`] does. `width` and `height` are the root's
    /// definite sizes (a surface's own `width`/`height`). `exact`
    /// (growth): a box springing over a step, placed at its exact share of
    /// the room, so its anchored edge stays the frame's at any size.
    Placed {
        frame: LogicalRect,
        width: Option<f32>,
        height: Option<f32>,
        at: (f32, f32),
        exact: bool,
        /// (centred-surface) Centred at its exact middle on the axes that
        /// `at` centres, at any size: both its edges move alike as its size
        /// changes, where a whole-pixel origin would step one edge and not
        /// the other.
        middle: bool,
    },
}

/// (popup-shrink) How far the surface manager moves a box's near edge
/// (left or top) on an axis when its size there goes from `from` to `to`
/// logical px, the box keeping `share` of it in place (0 its near edge,
/// 1 its far edge, 0.5 its centre: `renderer::specs::resize_share`). In
/// whole pixels, as the box is placed: sizes are whole, and a centred
/// box is placed at half its size taken down, as `xdg_positioner`'s
/// anchor point and gravity and a centred layer surface are
/// (`placement::popup_request`; wlroots' `bounds / 2 - size / 2`). So a
/// centred box going from 221 to 150 moves 35 (110 - 75), not 35.5.
pub fn edge_shift(from: f32, to: f32, share: f32) -> f32 {
    let (a, b) = (from.round(), to.round());
    if (share - 0.5).abs() < 1e-3 {
        (a / 2.0).floor() - (b / 2.0).floor()
    } else {
        ((a - b) * share).round()
    }
}

enum Ctx {
    Text {
        node: NodeId,
        font: f32,
        /// (late-text-dip) Not shaped yet, it is measured by an estimate
        /// of its length (a list row's text, which no frame waits for;
        /// a surface's size) rather than as nothing.
        estimated: bool,
        chars: usize,
        /// Characters in its longest word: its min-content width, as a
        /// share of its natural width.
        word: usize,
        /// `ellipsis` or `max_lines`: it may be narrower than its text.
        shrinks: bool,
        wraps: bool,
        max_lines: Option<u32>,
        /// A `text` showing nothing (`h.app.comment ?? ""`): no line, as
        /// an empty block in CSS.
        empty: bool,
        /// (bar-blank-on-exit) The content width its lines are laid out
        /// for while a pose squeezes its box ([`crate::anim::Forced`]'s
        /// `hold`): its height is theirs, not a column of letters'.
        hold: Option<f32>,
    },
    /// A leaf with a size of its own when its props give none.
    Fixed(f32, f32),
    /// Square, `side` across when its props give no size, else as tall as
    /// it is wide (or as wide as tall): an `image` before its source is
    /// decoded has no size of its own.
    Square(f32),
    /// A `segmented` of `n` options: as wide as its widest label (plus
    /// padding) times `n`.
    Segmented {
        node: NodeId,
        n: usize,
        font: f32,
    },
    List(NodeId),
}

/// The grid row and column a container puts a child of a kind in.
type CellOf = Box<dyn Fn(NodeKind) -> (i16, i16)>;

/// A node's shadows for the overhang: its node, its offset when placed
/// by coordinates, whether `x` or `y` moves it, whether its size or
/// place springs (shadow-buffer), the list, and (shadow-buffer) every
/// shadow it may take (`Prop::ShadowRoom`), counted only in the reach.
type ShadowAt = (NodeId, (f32, f32), bool, bool, Vec<Shadow>, Vec<Shadow>);

/// Per-pass state while building the taffy tree.
struct Build<'a> {
    tree: &'a SceneTree,
    taffy: TaffyTree<Ctx>,
    /// taffy node → scene node.
    map: Vec<(taffy::NodeId, NodeId)>,
    lists: Vec<(NodeId, taffy::NodeId, Inh<'a>)>,
    scrolls: Vec<NodeId>,
    /// Shadow lists by node, with the node's offset when it is placed by
    /// coordinates (`place: absolute`: its `x`/`y` are where it is). A
    /// flow node's `x`/`y` are paint offsets (the channels enter and exit
    /// animations spring) and count as zero: the overhang is the
    /// shadows' at rest, so sliding a shadowed toast never resizes the
    /// buffer, and content moved past it is clipped to the surface.
    /// (M6) The flag: an absolute node that `x` or `y` moves; on a
    /// `trigger: hover` popup (an island travelling across it) its
    /// overhang does not follow it.
    shadows: Vec<ShadowAt>,
    vertical_split: bool,
    /// Sizes springs (and exit poses) force on nodes this pass.
    sizes: &'a SizeMap,
    /// Delivered text layouts: a text with none takes no room (and,
    /// nothing on its row's axis, folds the gap beside it).
    texts: &'a dyn TextSizes,
    /// Its texts are measured by an estimate until shaped
    /// (`Ctx::Text::estimated`), not as nothing: a list's row, which no
    /// frame waits for, and a pass that sizes a surface
    /// (`TextSizes::estimates`).
    estimate: bool,
    /// For the child [`Build::node`] is about to build: its parent's
    /// main axis (0 width, 1 height) and the margins added before and
    /// after it there, folding the gap next to a collapsing sibling.
    fold: Option<(usize, [f32; 2])>,
}

/// What a node inherits for layout: token tables and font size.
#[derive(Clone)]
struct Inh<'a> {
    tokens: Vec<&'a TokenTable>,
    font: Font,
}

fn finite(v: f32) -> Option<f32> {
    v.is_finite().then(|| v.clamp(-MAX_LEN, MAX_LEN))
}

fn num(v: Option<&PropValue>) -> Option<f32> {
    match v? {
        PropValue::Number(n) | PropValue::Length(Length::Px(n)) => finite(*n),
        _ => None,
    }
}

/// A length prop: logical pixels, a percentage of the parent, or auto.
#[derive(Copy, Clone, Debug, PartialEq)]
enum Len {
    Px(f32),
    Pct(f32),
    Auto,
}

impl Len {
    fn dim(self) -> Dimension {
        match self {
            Len::Px(v) => length(v),
            Len::Pct(p) => percent(p),
            Len::Auto => auto(),
        }
    }

    fn lpa(self) -> LengthPercentageAuto {
        match self {
            Len::Px(v) => LengthPercentageAuto::length(v),
            Len::Pct(p) => LengthPercentageAuto::percent(p),
            Len::Auto => LengthPercentageAuto::auto(),
        }
    }
}

/// A length prop; `ch` against the font size.
fn dim(v: Option<&PropValue>, font: f32) -> Option<Len> {
    Some(match v? {
        PropValue::Number(n) | PropValue::Length(Length::Px(n)) => Len::Px(finite(*n)?.max(0.0)),
        PropValue::Length(Length::Percent(p)) => Len::Pct(finite(*p)? / 100.0),
        PropValue::Length(Length::Ch(c)) => Len::Px((finite(*c)? * CH_EM * font).max(0.0)),
        PropValue::Length(Length::Auto) => Len::Auto,
        PropValue::Keyword(k) if k == "auto" => Len::Auto,
        _ => return None,
    })
}

fn insets(v: Option<&PropValue>) -> Option<Insets> {
    let i = v?.insets()?;
    [i.top, i.right, i.bottom, i.left]
        .iter()
        .all(|v| v.is_finite())
        .then_some(i)
}

fn keyword(v: Option<&PropValue>) -> Option<&str> {
    match v? {
        PropValue::Keyword(k) => Some(k),
        _ => None,
    }
}

fn align_items(k: &str) -> Option<AlignItems> {
    Some(match k {
        "start" => AlignItems::FLEX_START,
        "center" => AlignItems::CENTER,
        "end" => AlignItems::FLEX_END,
        "stretch" => AlignItems::STRETCH,
        "baseline" => AlignItems::BASELINE,
        _ => return None,
    })
}

fn justify(k: &str) -> Option<AlignContent> {
    Some(match k {
        "start" => AlignContent::FLEX_START,
        "center" => AlignContent::CENTER,
        "end" => AlignContent::FLEX_END,
        "space_between" => AlignContent::SPACE_BETWEEN,
        "space_around" => AlignContent::SPACE_AROUND,
        "space_evenly" => AlignContent::SPACE_EVENLY,
        _ => return None,
    })
}

/// True for nodes their parent neither lays out nor paints: a nested
/// surface (a popup paints on its own surface) and a `tooltip { … }`
/// element, whose rich content is not drawn yet (the checker says so with
/// `check::not_drawn_yet`; logic mounts it only while its element is
/// hovered).
pub fn out_of_flow(kind: NodeKind) -> bool {
    kind.is_surface() || kind == NodeKind::Tooltip
}

/// True for kinds whose children are not laid out in flow (they draw
/// their own content).
///
/// (shader-children) A `shader` holding children lays them out as a stack.
pub fn is_leaf(node: &Node) -> bool {
    use NodeKind::*;
    if node.kind == Shader {
        return node.children.is_empty();
    }
    matches!(
        node.kind,
        Text | Icon
            | Image
            | Button
            | Slider
            | Input
            | Meter
            | Segmented
            | Spacer
            | Canvas
            | Arc
            | Graph
            | Spectrum
            | Svg
            | Lottie
            | Thumbnail
            | Particles
            | Effect
    )
}

/// True if `id` has a fixed width and height in logical pixels (`width`
/// and `height`, or `size`): its children can be laid out again without
/// it or anything around it moving (a size spring's relayout stops
/// there).
pub(crate) fn size_stable(tree: &SceneTree, id: NodeId) -> bool {
    let Some(node) = tree.get(id) else {
        return false;
    };
    let inh = inherited_at(tree, id);
    let mut tokens = inh.tokens.clone();
    if let Some(PropValue::Tokens(t)) = node.get(Prop::Tokens) {
        tokens.push(t);
    }
    let scope = TokenScope::new(&tokens);
    let get = |p: Prop| node.get(p).and_then(|v| scope.resolve(v));
    let font = inh.font.size;
    let size = dim(get(Prop::Size).as_deref(), font);
    let px = |p: Prop| matches!(dim(get(p).as_deref(), font).or(size), Some(Len::Px(_)));
    px(Prop::Width) && px(Prop::Height)
}

/// (wave-cost) True if a change of a size on `axis` under `id` stays
/// inside `id`: it has a fixed length in logical pixels there, and nothing
/// it holds turns a length on one axis into a length on the other (text
/// that wraps, an image's aspect, a wrapping row, a grid's tracks), so its
/// box on both axes, and everything around it, stays where it is however
/// the sizes in it move. A surface under it is anchored to what moves, so
/// it does not count. The width of a row of bars of fixed widths is the
/// same whatever their heights.
pub(crate) fn axis_stable(tree: &SceneTree, id: NodeId, axis: usize) -> bool {
    use strand_scene::NodeKind as K;
    let Some(node) = tree.get(id) else {
        return false;
    };
    let inh = inherited_at(tree, id);
    let mut tokens = inh.tokens.clone();
    if let Some(PropValue::Tokens(t)) = node.get(Prop::Tokens) {
        tokens.push(t);
    }
    let scope = TokenScope::new(&tokens);
    let get = |p: Prop| node.get(p).and_then(|v| scope.resolve(v));
    let font = inh.font.size;
    let prop = if axis == 0 { Prop::Width } else { Prop::Height };
    let fixed = dim(get(prop).as_deref(), font).or(dim(get(Prop::Size).as_deref(), font));
    if !matches!(fixed, Some(Len::Px(_))) {
        return false;
    }
    let mut stack = vec![id];
    while let Some(n) = stack.pop() {
        let Some(node) = tree.get(n) else {
            return false;
        };
        let plain = matches!(
            node.kind,
            K::Row
                | K::Col
                | K::Stack
                | K::Start
                | K::Center
                | K::End
                | K::Spacer
                | K::Box
                | K::Icon
                | K::Meter
                | K::Slider
                | K::Arc
                | K::Graph
                | K::Spectrum
        );
        if !plain || node.get(Prop::Wrap).is_some() {
            return false;
        }
        stack.extend(node.children.iter().copied());
    }
    true
}

/// Applies `node`'s inherited props for its children.
fn inherit<'a>(node: &'a Node, inh: &mut Inh<'a>) {
    if let Some(PropValue::Tokens(t)) = node.get(Prop::Tokens) {
        inh.tokens.push(t);
    }
    let scope = TokenScope::new(&inh.tokens);
    if let Some(v) = node.get(Prop::Font).and_then(|v| scope.resolve(v))
        && let PropValue::Font(f) = v.as_ref()
        && f.size.is_finite()
        && f.size > 0.0
    {
        inh.font = f.clone();
    }
}

/// The inherited state at `id`: its ancestors' tokens and font.
fn inherited_at<'a>(tree: &'a SceneTree, id: NodeId) -> Inh<'a> {
    let mut chain = Vec::new();
    let mut up = tree.get(id).and_then(|n| n.parent);
    while let Some(a) = up.and_then(|p| tree.get(p)) {
        chain.push(a);
        up = a.parent;
    }
    let mut inh = Inh {
        tokens: vec![&tree.tokens],
        font: Font::default(),
    };
    for a in chain.into_iter().rev() {
        inherit(a, &mut inh);
    }
    inh
}

/// Lays out the subtree under the surface node `root`.
pub(crate) fn layout(
    tree: &SceneTree,
    root: NodeId,
    size: RootSize,
    texts: &dyn TextSizes,
    scrolls: &mut HashMap<NodeId, ScrollState>,
    sizes: &SizeMap,
) -> Boxes {
    let mut out = Boxes::default();
    let Some(node) = tree.get(root) else {
        return out;
    };
    let inh = inherited_at(tree, root);
    // A side bar's `split` runs down; `root` may be a subtree of it.
    let surface = tree.root_of(root).and_then(|r| tree.get(r)).unwrap_or(node);
    let vertical_split = matches!(
        surface.get(Prop::Edge),
        Some(PropValue::Keyword(k)) if k == "left" || k == "right"
    );
    let mut b = Build::new(tree, vertical_split, sizes, texts);
    let Some(t) = b.node(node, &inh, true) else {
        return out;
    };
    let (origin, avail) = match size {
        RootSize::Fixed(frame) => {
            if let Ok(mut s) = b.taffy.style(t).cloned() {
                s.size = taffy::Size {
                    width: length(frame.w.max(0.0)),
                    height: length(frame.h.max(0.0)),
                };
                s.margin = taffy::Rect::zero();
                s.min_size = taffy::Size::auto();
                s.max_size = taffy::Size::auto();
                let _ = b.taffy.set_style(t, s);
            }
            (
                (frame.x, frame.y),
                taffy::Size {
                    width: AvailableSpace::Definite(frame.w),
                    height: AvailableSpace::Definite(frame.h),
                },
            )
        }
        RootSize::Content { width, height } => {
            if let Ok(mut s) = b.taffy.style(t).cloned() {
                if let Some(w) = width {
                    s.size.width = length(w);
                }
                if let Some(h) = height {
                    s.size.height = length(h);
                }
                s.margin = taffy::Rect::zero();
                let _ = b.taffy.set_style(t, s);
            }
            (
                (0.0, 0.0),
                taffy::Size {
                    width: width.map_or(AvailableSpace::MaxContent, AvailableSpace::Definite),
                    height: height.map_or(AvailableSpace::MaxContent, AvailableSpace::Definite),
                },
            )
        }
        RootSize::Placed {
            frame,
            width,
            height,
            ..
        } => {
            if let Ok(mut s) = b.taffy.style(t).cloned() {
                if let Some(w) = width {
                    s.size.width = length(w);
                }
                if let Some(h) = height {
                    s.size.height = length(h);
                }
                s.margin = taffy::Rect::zero();
                let _ = b.taffy.set_style(t, s);
            }
            (
                (frame.x, frame.y),
                taffy::Size {
                    width: width.map_or(AvailableSpace::MaxContent, AvailableSpace::Definite),
                    height: height.map_or(AvailableSpace::MaxContent, AvailableSpace::Definite),
                },
            )
        }
    };
    b.compute(t, avail, texts, scrolls);
    let mut origin = origin;
    if let RootSize::Placed {
        frame,
        at,
        exact,
        middle,
        ..
    } = size
        && let Ok(l) = b.taffy.layout(t).map(|l| l.size)
    {
        // Larger than the surface's box on an axis (it grows, and the
        // configure at its new size is still to come): laid out at the
        // box's size there, as a fixed root is.
        // (growth) Not a box springing over a step: its overshoot past
        // the buffer is cut by the buffer, its anchored edge kept.
        let (wide, tall) = (l.width > frame.w + 0.5, l.height > frame.h + 0.5);
        let (wide, tall) = (wide && !exact, tall && !exact);
        if (wide || tall)
            && let Ok(mut s) = b.taffy.style(t).cloned()
        {
            let mut avail = avail;
            if wide {
                s.size.width = length(frame.w.max(0.0));
                s.min_size.width = auto();
                s.max_size.width = auto();
                avail.width = AvailableSpace::Definite(frame.w);
            }
            if tall {
                s.size.height = length(frame.h.max(0.0));
                s.min_size.height = auto();
                s.max_size.height = auto();
                avail.height = AvailableSpace::Definite(frame.h);
            }
            let _ = b.taffy.set_style(t, s);
            b.compute(t, avail, texts, scrolls);
        }
        if let Ok(l) = b.taffy.layout(t).map(|l| l.size) {
            // Where the smaller box's edge will be: the size it asks for
            // is its content's, up to a whole pixel (`refresh_specs`).
            let room = |have: f32, used: f32, f: f32| {
                if middle && f == 0.5 {
                    (have - used) / 2.0
                } else if exact && f >= 1.0 {
                    // Anchored by its far edge: that edge is where the
                    // frame's is snapped at rest, at any scale. The box
                    // spans `used` rounded (boxes snap from the origin,
                    // which stays whole), so the origin is the room
                    // between the two rounded: at 1.25 a 68 px buffer is
                    // 54.4 px, and a whole share of the unrounded room
                    // left the edge a pixel past it, or short.
                    have.round() - used.round()
                } else if exact {
                    // Whole pixels, as every box is snapped: an edge
                    // anchored near is the frame's.
                    ((have - used) * f).round()
                } else {
                    edge_shift(have, used.ceil(), f).max(0.0)
                }
            };
            origin.0 += room(frame.w, l.width, at.0);
            origin.1 += room(frame.h, l.height, at.1);
        }
    }
    if matches!(size, RootSize::Content { .. })
        && let Ok(l) = b.taffy.layout(t).map(|l| l.size)
        && (l.width > MAX_CONTENT_SIZE || l.height > MAX_CONTENT_SIZE)
        && let Ok(mut s) = b.taffy.style(t).cloned()
    {
        // Taller (or wider) than any output: laid out again at the cap,
        // so what overflows scrolls and a list lays out only what the
        // capped box shows.
        if l.width > MAX_CONTENT_SIZE {
            s.size.width = length(MAX_CONTENT_SIZE);
        }
        if l.height > MAX_CONTENT_SIZE {
            s.size.height = length(MAX_CONTENT_SIZE);
        }
        let _ = b.taffy.set_style(t, s);
        b.compute(t, avail, texts, scrolls);
    }
    b.read_back(t, origin, scrolls, &mut out);
    if let Some(r) = out.rects.get(&root) {
        out.size = LogicalSize::new(r.w, r.h);
    }
    b.place_lists(texts, scrolls, &mut out);
    // Shadow reach past the root's box.
    if let Some(rb) = out.rects.get(&root).copied() {
        let mut o = Insets::default();
        // (M6) On a `trigger: hover` popup, an island travels across it.
        // Only there: an `open:` popup's buffer stays as on `main`
        // (spec.md 14).
        let island = tree.get(root).is_some_and(|n| {
            n.kind == NodeKind::Popup
                && matches!(n.get(Prop::Trigger), Some(PropValue::Keyword(k)) if k == "hover")
        });
        let mut any = Insets::default();
        for (id, (ox, oy), moves, springs, list, room) in &b.shadows {
            let Some(r) = out.rects.get(id) else { continue };
            let mut r = LogicalRect::new(r.x + ox, r.y + oy, r.w, r.h);
            if *moves && island {
                // (M6, owner-testing.md bug 6) Taken where it would be
                // inside the popup's box: an island a spring carries past
                // the edge (an underdamped one overshoots there) does not
                // grow the overhang, which would resize and reposition
                // the popup mid-travel; what passes the reach is clipped.
                let inside = |v: f32, w: f32, lo: f32, room: f32| {
                    if w >= room {
                        lo
                    } else {
                        v.clamp(lo, lo + room - w)
                    }
                };
                r.x = inside(r.x, r.w, rb.x, rb.w);
                r.y = inside(r.y, r.h, rb.y, rb.h);
            }
            // (shadow-buffer) The shadows it may take but does not cast
            // now count in the reach alone: a panel or OSD reserves them,
            // anything else asks for what it draws.
            let all = list.iter().map(|s| (s, true));
            for (sh, now) in all.chain(room.iter().map(|s| (s, false))) {
                if sh.color.a.is_nan() || sh.color.a <= 0.0 {
                    continue;
                }
                let spread = finite(sh.spread).unwrap_or(0.0);
                let blur = finite(sh.blur).unwrap_or(0.0).clamp(0.0, 1000.0);
                let reach = (1.5 * blur).ceil() + 1.0 + spread;
                let (dx, dy) = (finite(sh.x).unwrap_or(0.0), finite(sh.y).unwrap_or(0.0));
                let at = if now { &mut o } else { &mut any };
                at.left = at.left.max(rb.x - (r.x + dx - reach));
                at.top = at.top.max(rb.y - (r.y + dy - reach));
                at.right = at.right.max(r.x + r.w + dx + reach - (rb.x + rb.w));
                at.bottom = at.bottom.max(r.y + r.h + dy + reach - (rb.y + rb.h));
                if *moves && island && now {
                    // (M6) It may touch any edge of the popup as it moves
                    // inside it: the reach is the one there, so the
                    // overhang (the buffer's size and the popup's place)
                    // stays put however far it travels.
                    o.left = o.left.max(reach - dx);
                    o.top = o.top.max(reach - dy);
                    o.right = o.right.max(reach + dx);
                    o.bottom = o.bottom.max(reach + dy);
                }
                if *springs {
                    // (shadow-buffer) The same rule for a box whose size
                    // or place springs, kept apart: render reserves it for
                    // a panel or OSD.
                    any.left = any.left.max(reach - dx);
                    any.top = any.top.max(reach - dy);
                    any.right = any.right.max(reach + dx);
                    any.bottom = any.bottom.max(reach + dy);
                }
            }
        }
        let c = |v: f32| v.max(0.0).ceil();
        out.overhang = Insets {
            top: c(o.top),
            right: c(o.right),
            bottom: c(o.bottom),
            left: c(o.left),
        };
        out.reach = Insets {
            top: c(o.top.max(any.top)),
            right: c(o.right.max(any.right)),
            bottom: c(o.bottom.max(any.bottom)),
            left: c(o.left.max(any.left)),
        };
    }
    out
}

impl<'a> Build<'a> {
    fn new(
        tree: &'a SceneTree,
        vertical_split: bool,
        sizes: &'a SizeMap,
        texts: &'a dyn TextSizes,
    ) -> Self {
        // Rounded in `read_back`, from absolute positions: taffy rounds
        // each location relative to its parent, so a box under two
        // half-pixel offsets (the `end` of a `split` whose centre is an odd
        // number of pixels narrower than the bar) lands a pixel off, and
        // moves whenever the centre's width changes parity.
        let mut taffy = TaffyTree::new();
        taffy.disable_rounding();
        Build {
            sizes,
            texts,
            estimate: texts.estimates(),
            fold: None,
            tree,
            taffy,
            map: Vec::new(),
            lists: Vec::new(),
            scrolls: Vec::new(),
            shadows: Vec::new(),
            vertical_split,
        }
    }

    /// Computes the tree under `t`, with its lists measured from their
    /// rows.
    fn compute(
        &mut self,
        t: taffy::NodeId,
        avail: taffy::Size<AvailableSpace>,
        texts: &dyn TextSizes,
        scrolls: &mut HashMap<NodeId, ScrollState>,
    ) {
        let mut lists: HashMap<NodeId, ListSize> = HashMap::new();
        for (id, _, _) in &self.lists {
            let st = scrolls.entry(*id).or_default();
            let gap = self
                .tree
                .get(*id)
                .and_then(|n| num(n.get(Prop::Gap)))
                .unwrap_or(0.0)
                .max(0.0);
            let main = rows_height(self.tree, *id, st, gap);
            let horizontal = self.tree.get(*id).is_some_and(list::list_horizontal);
            // Its first pass: a row's worth, until it has laid one out.
            let cross = horizontal.then_some(if st.cross > 0.0 {
                st.cross
            } else {
                LIST_ROW_ESTIMATE
            });
            lists.insert(*id, ListSize { main, cross });
        }
        let _ = self.taffy.compute_layout_with_measure(
            t,
            avail,
            |inputs: LayoutInput, _, ctx, style| measure_leaf(texts, &lists, inputs, ctx, style),
        );
    }

    /// Reads back the boxes under `t` in surface coordinates, from
    /// `origin`, with scroll offsets applied to scrolled content.
    fn read_back(
        &self,
        t: taffy::NodeId,
        origin: (f32, f32),
        scrolls: &mut HashMap<NodeId, ScrollState>,
        out: &mut Boxes,
    ) {
        let ids: HashMap<taffy::NodeId, NodeId> = self.map.iter().copied().collect();
        let scroll_ids: HashSet<NodeId> = self.scrolls.iter().copied().collect();
        // Each box is snapped to whole logical pixels from its unrounded
        // position relative to `t` (`cx`, `cy`), so its edges depend only
        // on where they fall, never on its ancestors' rounding. `ox`, `oy`
        // carry the origin and scroll offsets, which stay unrounded.
        let mut stack = vec![(t, 0.0f32, 0.0f32, origin.0, origin.1)];
        while let Some((tn, px, py, ox, oy)) = stack.pop() {
            let Ok(l) = self.taffy.layout(tn) else {
                continue;
            };
            let (cx, cy) = (px + l.location.x, py + l.location.y);
            let (x0, y0) = (cx.round(), cy.round());
            let (x1, y1) = (cx + l.size.width, cy + l.size.height);
            let w = x1.round() - x0;
            let h = y1.round() - y0;
            let Some(&id) = ids.get(&tn) else { continue };
            out.rects
                .insert(id, LogicalRect::new(ox + x0, oy + y0, w, h));
            let residue = [cx - x0, cy - y0, x1 - x1.round(), y1 - y1.round()];
            if residue.iter().all(|r| r.is_finite()) && residue != [0.0; 4] {
                out.residues.insert(id, residue);
            }
            let (mut dx, mut dy) = (0.0, 0.0);
            if scroll_ids.contains(&id) {
                let [along_x, along_y] = self.tree.get(id).map_or([false, true], list::scroll_axes);
                let snap = self.tree.get(id).is_some_and(list::snaps);
                let kids: Vec<taffy::Layout> = self
                    .taffy
                    .children(tn)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|k| self.taffy.layout(*k).ok().copied())
                    .collect();
                let st = scrolls.entry(id).or_default();
                st.viewport = h;
                // The content's extent: its lowest child, plus the bottom
                // pad.
                let bottom = kids
                    .iter()
                    .map(|k| (cy + k.location.y + k.size.height).round() - y0)
                    .fold(0.0f32, f32::max);
                st.content = if along_y {
                    (bottom + l.padding.bottom.round()).max(h)
                } else {
                    // (flex) Not along y: nothing to scroll there.
                    h
                };
                if !st.offset.is_finite() {
                    st.offset = 0.0;
                }
                st.offset = st.offset.clamp(0.0, (st.content - st.viewport).max(0.0));
                st.shown = st.offset;
                dy = st.offset;
                // (flex) Where each child starts, from the first one's
                // place: an offset that shows that child where the first
                // shows at rest.
                let starts = |at: &dyn Fn(&taffy::Layout) -> f32| {
                    let first = kids.first().map(at).unwrap_or(0.0);
                    let mut v: Vec<f32> = kids.iter().map(|k| at(k) - first).collect();
                    v.sort_by(f32::total_cmp);
                    v
                };
                st.snaps = (snap && along_y).then(|| list::Snaps {
                    starts: starts(&|k| k.location.y),
                    pitch: 0.0,
                });
                let bounds = (0.0, (st.content - st.viewport).max(0.0));
                // (flex) Along x: its own offset, from its rightmost
                // child, plus the right pad.
                let mut bounds_x = (0.0, 0.0);
                if along_x {
                    let right = kids
                        .iter()
                        .map(|k| (cx + k.location.x + k.size.width).round() - x0)
                        .fold(0.0f32, f32::max);
                    let a = st.across.get_or_insert_with(Default::default);
                    a.viewport = w;
                    a.content = (right + l.padding.right.round()).max(w);
                    if !a.offset.is_finite() {
                        a.offset = 0.0;
                    }
                    a.offset = a.offset.clamp(0.0, (a.content - a.viewport).max(0.0));
                    a.shown = a.offset;
                    a.snaps = snap.then(|| list::Snaps {
                        starts: starts(&|k| k.location.x),
                        pitch: 0.0,
                    });
                    dx = a.offset;
                    bounds_x = (0.0, (a.content - a.viewport).max(0.0));
                } else {
                    st.across = None;
                }
                out.lists.insert(
                    id,
                    ListBox {
                        applied: dy,
                        laid: None,
                        content: LogicalRect::new(ox + x0, oy + y0, w, h),
                        bounds,
                        applied_x: dx,
                        bounds_x,
                        horizontal: false,
                    },
                );
            }
            if let Ok(kids) = self.taffy.children(tn) {
                for k in kids {
                    stack.push((k, cx, cy, ox - dx, oy - dy));
                }
            }
        }
    }
}
