//! One prop's motion: its value encoded as channels a spring moves, and
//! the spring itself.

use std::cmp::Ordering;
use std::sync::Arc;
use std::time::Duration;

use strand_scene::canvas::DrawOp;
use strand_scene::motion::{channels_color, color_channels};
use strand_scene::{Border, Color, Corners, Curve, Length, Motion, Paint, Prop, PropValue, Shadow};

use super::{COLOUR_EPS, eps};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Enc {
    One([f32; 1]),
    Four([f32; 4]),
    Five([f32; 5]),
    Shadows(Vec<[f32; 8]>),
    /// (M4) A `shader` node's `uniforms:`.
    Uniforms(Uniforms),
    /// (theme-colours) A `canvas`'s drawing.
    Paints(Paints),
}

/// (theme-colours) A `canvas`'s draw list as logic recorded it, the same
/// with its paints resolved, and the colour of each solid one of those;
/// `None` for one that is what `ops` has and nothing else.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Paints {
    drawn: Arc<[DrawOp]>,
    ops: Arc<[DrawOp]>,
    colors: Vec<Option<[f32; 4]>>,
}

impl Enc {
    /// (theme-colours) The draw list `ops`, its paints resolved by
    /// `themed`. `left`: it is the list a change left behind, in which a
    /// paint still naming tokens is one the new list names alike
    /// (`Renderer::shown_value`): it has no colour to leave, and is the
    /// token's in every frame, as a box's of an unchanged `bg` is.
    pub(super) fn paints(
        drawn: &Arc<[DrawOp]>,
        themed: impl Fn(&PropValue) -> Option<Paint>,
        left: bool,
    ) -> Enc {
        let mut colors = Vec::new();
        let ops = drawn.iter().map(|op| {
            let plain = crate::canvas::resolved(op, &themed);
            if let Some(c) = solid_of(&plain) {
                let follows = left && crate::canvas::named(op).is_some();
                colors.push((!follows).then(|| color_channels(c)));
            }
            plain
        });
        let ops = ops.collect();
        Enc::Paints(Paints {
            drawn: drawn.clone(),
            ops,
            colors,
        })
    }
}

/// (theme-colours) The solid paint an op of a resolved draw list paints
/// with. A gradient has none: it snaps.
fn solid_of(op: &DrawOp) -> Option<Color> {
    match op {
        DrawOp::Fill(Paint::Solid(c))
        | DrawOp::FillEvenOdd(Paint::Solid(c))
        | DrawOp::Stroke {
            paint: Paint::Solid(c),
            ..
        } => Some(*c),
        _ => None,
    }
}

/// (theme-colours) Whether two resolved draw lists are the same drawing in
/// other colours, sizes or places: the same calls in the same order, solid
/// paints where the other has them.
fn same_drawing(a: &[DrawOp], b: &[DrawOp]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            std::mem::discriminant(a) == std::mem::discriminant(b)
                && solid_of(a).is_some() == solid_of(b).is_some()
        })
}

/// (theme-colours) Whether logic paints two ops of a drawing, as it
/// recorded them, alike: by the same tokens, or in the same colour.
fn same_paint(a: &DrawOp, b: &DrawOp) -> bool {
    match (crate::canvas::named(a), crate::canvas::named(b)) {
        (None, None) => solid_of(a) == solid_of(b),
        (a, b) => a == b,
    }
}

/// (M4) A `shader` node's `uniforms:` as channels: each entry's numbers
/// in order (a colour's four channels, a list's items), with the
/// entries' names and kinds as its shape, sorted by name.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Uniforms {
    shape: Vec<(String, Kind)>,
    values: Vec<f32>,
}

/// Each uniform of `shape` with the channels it has in `all`.
fn each<'a, T>(
    shape: &'a [(String, Kind)],
    mut all: &'a [T],
) -> impl Iterator<Item = (&'a str, &'a Kind, &'a [T])> {
    shape.iter().map(move |(name, kind)| {
        let (own, rest) = all.split_at(kind.channels().min(all.len()));
        all = rest;
        (name.as_str(), kind, own)
    })
}

/// What a uniform's channels decode to.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Kind {
    Number,
    Px,
    Percent,
    Angle,
    Seconds,
    Color,
    List(Vec<Kind>),
}

impl Kind {
    fn channels(&self) -> usize {
        match self {
            Kind::Number | Kind::Px | Kind::Percent | Kind::Angle | Kind::Seconds => 1,
            Kind::Color => 4,
            Kind::List(items) => items.iter().map(Kind::channels).sum(),
        }
    }
}

/// `v`'s kind, its channels added to `out`; `None` for a value that
/// cannot spring (a bool: it snaps).
fn kind_of(v: &PropValue, out: &mut Vec<f32>) -> Option<Kind> {
    let finite = |n: f32| n.is_finite().then_some(n);
    Some(match v {
        PropValue::Number(n) => {
            out.push(finite(*n)?);
            Kind::Number
        }
        PropValue::Length(Length::Px(n)) => {
            out.push(finite(*n)?);
            Kind::Px
        }
        PropValue::Length(Length::Percent(n)) => {
            out.push(finite(*n)?);
            Kind::Percent
        }
        PropValue::Angle(n) => {
            out.push(finite(*n)?);
            Kind::Angle
        }
        PropValue::Duration(d) => {
            out.push(d.as_secs_f32());
            Kind::Seconds
        }
        PropValue::Color(c) | PropValue::Paint(Paint::Solid(c)) => {
            out.extend(color_channels(*c));
            Kind::Color
        }
        PropValue::List(items) => Kind::List(
            items
                .iter()
                .map(|i| kind_of(i, out))
                .collect::<Option<_>>()?,
        ),
        _ => return None,
    })
}

/// The value of kind `k` from the channels `it` gives next.
fn of_kind(k: &Kind, it: &mut impl Iterator<Item = f32>) -> PropValue {
    let mut next = || it.next().unwrap_or(0.0);
    match k {
        Kind::Number => PropValue::Number(next()),
        Kind::Px => PropValue::Length(Length::Px(next())),
        Kind::Percent => PropValue::Length(Length::Percent(next())),
        Kind::Angle => PropValue::Angle(next()),
        Kind::Seconds => {
            PropValue::Duration(Duration::try_from_secs_f32(next()).unwrap_or_default())
        }
        Kind::Color => {
            let c = [next(), next(), next(), next()];
            PropValue::Color(channels_color(c))
        }
        Kind::List(items) => PropValue::List(items.iter().map(|k| of_kind(k, it)).collect()),
    }
}

impl Uniforms {
    fn of(entries: &[(String, PropValue)]) -> Option<Uniforms> {
        let mut values = Vec::new();
        let shape = entries
            .iter()
            .map(|(n, v)| Some((n.clone(), kind_of(v, &mut values)?)))
            .collect::<Option<_>>()?;
        Some(Uniforms { shape, values })
    }

    /// The channels of uniform `name`, if it is set.
    pub(super) fn of_name(&self, name: &str) -> Option<&[f32]> {
        each(&self.shape, &self.values).find_map(|(n, _, v)| (n == name).then_some(v))
    }

    /// `self` moved `u` of the way to `to`, if they are of one shape.
    pub(super) fn mix(&self, to: &Uniforms, u: f32) -> Option<Uniforms> {
        (self.shape == to.shape && self.values.len() == to.values.len()).then(|| Uniforms {
            shape: self.shape.clone(),
            values: self
                .values
                .iter()
                .zip(&to.values)
                .map(|(a, b)| a + (b - a) * u)
                .collect(),
        })
    }

    fn value(&self) -> PropValue {
        let mut it = self.values.iter().copied();
        PropValue::Uniforms(
            self.shape
                .iter()
                .map(|(n, k)| (n.clone(), of_kind(k, &mut it)))
                .collect(),
        )
    }
}

/// (uniform-moves) The uniforms of `shape` (moving as `m`) and of `to`,
/// by name: their motions, kinds and where each goes. One that one side
/// lacks is zero there, a plain `0` is one of the other side's kind, and
/// one whose kind is another altogether is at its new value at once.
fn join(
    shape: &[(String, Kind)],
    m: &[Motion<1>],
    to: &Uniforms,
    rest: impl Fn(f32) -> Motion<1>,
) -> (Vec<Motion<1>>, Vec<(String, Kind)>, Vec<f32>) {
    // Both are sorted by name.
    let mut was = each(shape, m).peekable();
    let mut next = each(&to.shape, &to.values).peekable();
    let (mut motions, mut kinds, mut values) = (Vec::new(), Vec::new(), Vec::new());
    loop {
        let first = match (was.peek(), next.peek()) {
            (Some((a, ..)), Some((b, ..))) => a.cmp(b),
            (Some(_), None) => Ordering::Less,
            (None, _) => Ordering::Greater,
        };
        let old = was.next_if(|_| first.is_le());
        let (name, kind, from, to) = match (old, next.next_if(|_| first.is_ge())) {
            (Some((n, k, m)), None) => (n, k, m.to_vec(), vec![0.0; m.len()]),
            (None, Some((n, k, v))) => (n, k, vec![rest(0.0); v.len()], v.to_vec()),
            (Some((n, a, m)), Some((_, b, v))) => {
                let same = m.len() == v.len();
                if same && a != b && v.iter().all(|v| *v == 0.0) {
                    (n, a, m.to_vec(), v.to_vec())
                } else if same && (a == b || m.iter().all(|m| m.target() == [0.0])) {
                    (n, b, m.to_vec(), v.to_vec())
                } else {
                    (n, b, v.iter().map(|v| rest(*v)).collect(), v.to_vec())
                }
            }
            (None, None) => break,
        };
        kinds.push((name.to_string(), kind.clone()));
        motions.extend(from);
        values.extend(to);
    }
    (motions, kinds, values)
}

#[derive(Clone, Debug)]
pub(super) enum PropMotion {
    One(Motion<1>),
    Four(Motion<4>),
    Five(Motion<5>),
    /// Padded to the longer of the lists it moves between; `len` is the
    /// target's own length.
    Shadows {
        m: Vec<Motion<8>>,
        len: usize,
    },
    /// One spring per channel, all of one shape.
    Uniforms {
        shape: Vec<(String, Kind)>,
        m: Vec<Motion<1>>,
    },
    /// (theme-colours) The drawing as its target has it ([`Paints`]), and
    /// one motion per solid paint, in order; none for one that is what
    /// `ops` has.
    Paints {
        drawn: Arc<[DrawOp]>,
        ops: Arc<[DrawOp]>,
        m: Vec<Option<Motion<4>>>,
    },
}

pub(super) fn number(v: &PropValue) -> Option<f32> {
    match v {
        PropValue::Number(n) | PropValue::Length(Length::Px(n)) | PropValue::Angle(n) => {
            n.is_finite().then_some(*n)
        }
        _ => None,
    }
}

pub(super) fn shadow_channels(s: &Shadow) -> [f32; 8] {
    let c = color_channels(s.color);
    let f = |v: f32| if v.is_finite() { v } else { 0.0 };
    [
        f(s.x),
        f(s.y),
        f(s.blur),
        f(s.spread),
        c[0],
        c[1],
        c[2],
        c[3],
    ]
}

/// The boxes a value is resolved against: the node's own laid-out box
/// (`radius: full`, a percentage radius) and its parent's (a percentage
/// `x`/`y`, as flatten resolves them).
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Extents {
    pub own: (f32, f32),
    pub parent: (f32, f32),
}

/// The colour a lone-radius `glow: r` glows in, as flatten draws it at
/// rest: the node's own solid `color` in `props`, else `inh` (what it
/// inherits).
pub(super) fn glow_color(props: &[(Prop, std::borrow::Cow<'_, PropValue>)], inh: Color) -> Color {
    match props
        .iter()
        .find(|(q, _)| *q == Prop::Color)
        .map(|(_, v)| v.as_ref())
    {
        Some(PropValue::Color(c) | PropValue::Paint(Paint::Solid(c))) => *c,
        _ => inh,
    }
}

/// A prop value as channels (`None` value: the prop's default, `inh` for
/// `color`), lengths resolved against `b`, so `radius: full` and
/// percentage offsets spring in pixels. `None` when it cannot
/// interpolate (a gradient): it snaps.
pub(super) fn encode(p: Prop, v: Option<&PropValue>, inh: Color, b: Extents) -> Option<Enc> {
    let solid = |v: &PropValue| match v {
        PropValue::Color(c) | PropValue::Paint(Paint::Solid(c)) => Some(*c),
        _ => None,
    };
    let half = (b.own.0.min(b.own.1) / 2.0).max(0.0);
    // A radius in pixels: `full` (a pill) is half the shorter side, as
    // the CSS shrink of an infinite radius draws it.
    let radius = |v: &PropValue| match v {
        PropValue::Length(Length::Percent(q)) => Some(b.own.0.min(b.own.1) * q / 100.0),
        PropValue::Keyword(k) if k == "full" => Some(half),
        v => number(v),
    };
    Some(match (p, v) {
        (Prop::X | Prop::Y | Prop::Rotate | Prop::Value, None) => Enc::One([0.0]),
        (Prop::Value, Some(v)) => Enc::One([number(v)?]),
        (Prop::Track, None) => Enc::Four(color_channels(Color::TRANSPARENT)),
        (Prop::Track, Some(v)) => Enc::Four(color_channels(solid(v)?)),
        (Prop::Opacity | Prop::Scale, None) => Enc::One([1.0]),
        (Prop::X, Some(PropValue::Length(Length::Percent(q)))) => {
            Enc::One([b.parent.0 * q / 100.0]).finite()?
        }
        (Prop::Y, Some(PropValue::Length(Length::Percent(q)))) => {
            Enc::One([b.parent.1 * q / 100.0]).finite()?
        }
        (Prop::X | Prop::Y | Prop::Opacity | Prop::Scale | Prop::Rotate, Some(v)) => {
            Enc::One([number(v)?])
        }
        (Prop::Bg, None) => Enc::Four(color_channels(Color::TRANSPARENT)),
        (Prop::Color, None) => Enc::Four(color_channels(inh)),
        (Prop::Bg | Prop::Color, Some(v)) => Enc::Four(color_channels(solid(v)?)),
        // (M4) A text's solid `fill:` (no fill draws in `color`, which is
        // no colour to spring from: it snaps).
        (Prop::Fill, Some(v)) => Enc::Four(color_channels(solid(v)?)),
        // (M4) `trim: from, to`; `wave: amplitude[, wavelength]`; `glow:
        // radius, colour` (a lone radius glows in `inh`, which callers set
        // to the node's colour, [`glow_color`]).
        (Prop::Trim, None) => Enc::Four([0.0, 1.0, 0.0, 0.0]),
        (Prop::Trim, Some(PropValue::List(items))) => {
            let a = number(items.first()?)?;
            let b = number(items.get(1)?)?;
            Enc::Four([a, b, 0.0, 0.0])
        }
        (Prop::Wave, None) => Enc::One([0.0]),
        (Prop::Wave, Some(PropValue::List(items))) => {
            let a = number(items.first()?)?;
            let l = number(items.get(1)?)?;
            Enc::Four([a, l, 0.0, 0.0])
        }
        (Prop::Wave, Some(v)) => Enc::One([number(v)?]),
        (Prop::Glow, None) => {
            let c = color_channels(Color::TRANSPARENT);
            Enc::Five([0.0, c[0], c[1], c[2], c[3]])
        }
        (Prop::Glow, Some(v)) => {
            let (r, c) = match v {
                PropValue::List(items) => (
                    number(items.first()?)?,
                    items.get(1).map_or(Some(inh), solid)?,
                ),
                v => (number(v)?, inh),
            };
            let c = color_channels(c);
            Enc::Five([r, c[0], c[1], c[2], c[3]])
        }
        (Prop::Border | Prop::Stroke, None) => {
            let c = color_channels(Color::TRANSPARENT);
            Enc::Five([0.0, c[0], c[1], c[2], c[3]])
        }
        (Prop::Border | Prop::Stroke, Some(PropValue::Border(Border { width, paint }))) => {
            let c = color_channels(solid(&PropValue::Paint(paint.clone()))?);
            Enc::Five([width.is_finite().then_some(*width)?, c[0], c[1], c[2], c[3]])
        }
        // None set: each reads zero.
        (Prop::Uniforms, None) => Enc::Uniforms(Uniforms::of(&[])?),
        (Prop::Uniforms, Some(PropValue::Uniforms(entries))) => {
            Enc::Uniforms(Uniforms::of(entries)?)
        }
        (Prop::Shadow, None) => Enc::Shadows(Vec::new()),
        (Prop::Shadow, Some(PropValue::Shadow(list))) => {
            Enc::Shadows(list.iter().map(shadow_channels).collect())
        }
        (Prop::Radius, None) => Enc::Four([0.0; 4]),
        (Prop::Radius, Some(v)) => {
            let c = match v {
                PropValue::Corners(c) => *c,
                PropValue::List(items) => {
                    let n: Option<Vec<f32>> = items.iter().map(radius).collect();
                    Corners::from_values(&n?)?
                }
                v => Corners::all(radius(v)?),
            };
            let all = [c.top_left, c.top_right, c.bottom_right, c.bottom_left]
                .map(|r| if r == f32::INFINITY { half } else { r });
            if all.iter().any(|v| !v.is_finite() || *v > 1e5) {
                return None;
            }
            Enc::Four(all)
        }
        _ => return None,
    })
}

impl Enc {
    pub(super) fn finite(self) -> Option<Enc> {
        match &self {
            Enc::One([v]) if !v.is_finite() => None,
            _ => Some(self),
        }
    }
}

/// (eval-rules-2) A prop's motion before a sample ([`PropMotion::view`]).
#[cfg(feature = "eval-hooks")]
pub(super) enum View {
    One(strand_scene::MotionView<1>),
    Four(strand_scene::MotionView<4>),
    Five(strand_scene::MotionView<5>),
}

#[cfg(feature = "eval-hooks")]
impl View {
    /// The trace of the sample of `node`'s `what` at `at` that gave `e`.
    pub(super) fn trace(
        &self,
        node: strand_scene::NodeId,
        what: crate::probe::SpringOf,
        at: Duration,
        e: &Enc,
    ) -> Option<crate::probe::SpringTrace> {
        use crate::probe::SpringTrace;
        Some(match (self, e) {
            (View::One(v), Enc::One(c)) => SpringTrace::of(node, what, at, v, c),
            (View::Four(v), Enc::Four(c)) => SpringTrace::of(node, what, at, v, c),
            (View::Five(v), Enc::Five(c)) => SpringTrace::of(node, what, at, v, c),
            _ => return None,
        })
    }
}

pub(super) fn decode(p: Prop, e: &Enc) -> PropValue {
    match (p, e) {
        (Prop::Rotate, Enc::One([v])) => PropValue::Angle(*v),
        (_, Enc::One([v])) => PropValue::Number(*v),
        (Prop::Trim | Prop::Wave, Enc::Four(c)) => {
            PropValue::List(vec![PropValue::Number(c[0]), PropValue::Number(c[1])])
        }
        (Prop::Glow, Enc::Five(b)) => PropValue::List(vec![
            PropValue::Number(b[0].max(0.0)),
            PropValue::Color(channels_color([b[1], b[2], b[3], b[4]])),
        ]),
        (Prop::Radius, Enc::Four(c)) => PropValue::Corners(Corners {
            top_left: c[0].max(0.0),
            top_right: c[1].max(0.0),
            bottom_right: c[2].max(0.0),
            bottom_left: c[3].max(0.0),
        }),
        (_, Enc::Four(c)) => PropValue::Color(channels_color(*c)),
        (_, Enc::Five(b)) => PropValue::Border(Border {
            width: b[0].max(0.0),
            paint: Paint::Solid(channels_color([b[1], b[2], b[3], b[4]])),
        }),
        (_, Enc::Uniforms(u)) => u.value(),
        (_, Enc::Paints(p)) => {
            let mut colors = p.colors.iter();
            let ops = p.ops.iter().map(|op| {
                let mut op = op.clone();
                if solid_of(&op).is_some()
                    && let Some(Some(c)) = colors.next()
                    && let DrawOp::Fill(p)
                    | DrawOp::FillEvenOdd(p)
                    | DrawOp::Stroke { paint: p, .. } = &mut op
                {
                    *p = Paint::Solid(channels_color(*c));
                }
                op
            });
            PropValue::DrawList(ops.collect())
        }
        (_, Enc::Shadows(list)) => PropValue::Shadow(
            list.iter()
                .map(|s| Shadow {
                    x: s[0],
                    y: s[1],
                    blur: s[2].max(0.0),
                    spread: s[3],
                    color: channels_color([s[4], s[5], s[6], s[7]]),
                })
                .collect(),
        ),
    }
}

/// Settling tolerance of a shadow's channels: its geometry (offsets,
/// blur, spread) in pixels, its colour as every colour's.
const SHADOW_EPS: [f32; 8] = [
    0.01, 0.01, 0.01, 0.01, COLOUR_EPS, COLOUR_EPS, COLOUR_EPS, COLOUR_EPS,
];

/// A shadow's geometry with no colour: what a shorter list is padded with.
pub(super) fn clear(s: [f32; 8]) -> [f32; 8] {
    [s[0], s[1], s[2], s[3], 0.0, 0.0, 0.0, 0.0]
}

impl PropMotion {
    /// At rest at `e`, settling within `p`'s tolerance times `scale`
    /// (review: a ranged widget's `value` scales it by its range's span;
    /// 1 for every other prop).
    pub(super) fn rest(p: Prop, e: &Enc, last: Option<Duration>, scale: f32) -> PropMotion {
        let k = eps(p) * scale;
        match e {
            Enc::One(v) => PropMotion::One(Motion::rest(*v, k).sampled_at(last)),
            Enc::Four(v) => PropMotion::Four(Motion::rest(*v, k).sampled_at(last)),
            // A width (border, stroke) or radius (glow) and a colour:
            // each settles by its own tolerance (decisions.md border-eps).
            Enc::Five(v) => PropMotion::Five(
                Motion::rest_each(*v, [k, COLOUR_EPS, COLOUR_EPS, COLOUR_EPS, COLOUR_EPS])
                    .sampled_at(last),
            ),
            Enc::Shadows(list) => PropMotion::Shadows {
                m: list
                    .iter()
                    .map(|s| Motion::rest_each(*s, SHADOW_EPS).sampled_at(last))
                    .collect(),
                len: list.len(),
            },
            Enc::Uniforms(u) => PropMotion::Uniforms {
                shape: u.shape.clone(),
                m: u.values
                    .iter()
                    .map(|v| Motion::rest([*v], k).sampled_at(last))
                    .collect(),
            },
            Enc::Paints(p) => PropMotion::Paints {
                drawn: p.drawn.clone(),
                ops: p.ops.clone(),
                m: p.colors
                    .iter()
                    .map(|c| c.map(|c| Motion::rest(c, k).sampled_at(last)))
                    .collect(),
            },
        }
    }

    pub(super) fn target(&self) -> Enc {
        match self {
            PropMotion::One(m) => Enc::One(m.target()),
            PropMotion::Four(m) => Enc::Four(m.target()),
            PropMotion::Five(m) => Enc::Five(m.target()),
            PropMotion::Shadows { m, len } => {
                Enc::Shadows(m.iter().take(*len).map(Motion::target).collect())
            }
            PropMotion::Uniforms { shape, m } => Enc::Uniforms(Uniforms {
                shape: shape.clone(),
                values: m.iter().map(|m| m.target()[0]).collect(),
            }),
            PropMotion::Paints { drawn, ops, m } => Enc::Paints(Paints {
                drawn: drawn.clone(),
                ops: ops.clone(),
                colors: ops
                    .iter()
                    .filter_map(solid_of)
                    .zip(m)
                    .map(|(c, m)| Some(m.as_ref().map_or(color_channels(c), Motion::target)))
                    .collect(),
            }),
        }
    }

    /// (theme-colours) A drawing's [`PropMotion::retarget`], one paint at
    /// a time; false if `e` is another drawing. `left`: what the change
    /// that brought it left, if it moves the theme's colours too.
    ///
    /// - A paint logic gives alike goes on as it was: at rest it is what
    ///   its token is, on its way it is steered to where that has got to.
    ///   So does a box whose `bg` no change sets.
    /// - One it gives another colour, in a change that moves the theme's,
    ///   springs there from the colour it had.
    /// - In any other change that one shows its new colour now: a gauge
    ///   says what it measures, whatever the theme is doing.
    pub(super) fn redraw(
        &mut self,
        e: &Enc,
        curve: Curve,
        (last, at): (Option<Duration>, Duration),
        left: Option<&Enc>,
    ) -> bool {
        let (PropMotion::Paints { drawn, ops, m }, Enc::Paints(to)) = (self, e) else {
            return false;
        };
        if !same_drawing(ops, &to.ops) {
            return false;
        }
        let left = match left {
            Some(Enc::Paints(p)) if same_drawing(&p.ops, &to.ops) => Some(p),
            _ => None,
        };
        let solid = (0..to.ops.len()).filter(|i| solid_of(&to.ops[*i]).is_some());
        for (n, (i, m)) in solid.zip(m).enumerate() {
            let Some(Some(c)) = to.colors.get(n) else {
                continue;
            };
            if same_paint(&drawn[i], &to.drawn[i]) {
                m.take_if(|m| m.is_settled(at));
                if let Some(m) = m
                    && m.target() != *c
                {
                    m.steer(*c, curve);
                }
            } else if let Some(left) = left {
                let start = left.colors.get(n).copied().flatten();
                if m.is_none() {
                    *m = start.map(|c| Motion::rest(c, COLOUR_EPS).sampled_at(last));
                }
                if let Some(m) = m {
                    m.retarget(*c, curve);
                }
            } else {
                *m = None;
            }
        }
        *drawn = to.drawn.clone();
        *ops = to.ops.clone();
        true
    }

    /// Sends it to `e` along `curve`; false if `e` is of another shape
    /// (the caller snaps). `set`: the value was set, or a pose started or
    /// was called off. Otherwise its target moved by itself, and it is
    /// steered there ([`Motion::steer`]).
    pub(super) fn retarget(
        &mut self,
        e: &Enc,
        curve: Curve,
        last: Option<Duration>,
        set: bool,
    ) -> bool {
        fn go<const N: usize>(m: &mut Motion<N>, to: [f32; N], curve: Curve, set: bool) {
            if set {
                m.retarget(to, curve);
            } else {
                m.steer(to, curve);
            }
        }
        match (self, e) {
            (PropMotion::One(m), Enc::One(v)) => go(m, *v, curve, set),
            (PropMotion::Four(m), Enc::Four(v)) => go(m, *v, curve, set),
            (PropMotion::Five(m), Enc::Five(v)) => go(m, *v, curve, set),
            (PropMotion::Shadows { m, len }, Enc::Shadows(list)) => {
                // Padded to equal length: a missing shadow is the other's
                // geometry, fully transparent (design.md, snap rules).
                for (i, motion) in m.iter_mut().enumerate() {
                    let t = list
                        .get(i)
                        .copied()
                        .unwrap_or_else(|| clear(motion.target()));
                    go(motion, t, curve, set);
                }
                for s in list.iter().skip(m.len()) {
                    let mut motion = Motion::rest_each(clear(*s), SHADOW_EPS).sampled_at(last);
                    motion.retarget(*s, curve);
                    m.push(motion);
                }
                *len = list.len();
            }
            _ => return false,
        }
        true
    }

    /// (uniform-moves) Sends each uniform to what `e` gives it, along its
    /// own curve; one going there already keeps on its way. One `e` or
    /// this does not set is zero there, as the file reads it. `set`:
    /// whether logic, or a pose, sent the named one to these channels;
    /// else its target moved by itself (it reads `t`, or a theme colour),
    /// and one at rest is there with it, as any prop at rest is.
    pub(super) fn send_uniforms(
        &mut self,
        e: &Enc,
        curve: &dyn Fn(&str) -> Curve,
        set: &dyn Fn(&str, &[f32]) -> bool,
        (last, at): (Option<Duration>, Duration),
    ) -> bool {
        let (PropMotion::Uniforms { shape, m }, Enc::Uniforms(to)) = (self, e) else {
            return false;
        };
        let rest = |v: f32| Motion::rest([v], eps(Prop::Uniforms)).sampled_at(last);
        let joined;
        let to = if *shape == to.shape {
            to
        } else {
            let (from, kinds, next) = join(shape, m, to, rest);
            (*shape, *m) = (kinds.clone(), from);
            joined = Uniforms {
                shape: kinds,
                values: next,
            };
            &joined
        };
        let mut motions = m.as_mut_slice();
        for (name, _, to) in each(&to.shape, &to.values) {
            let (m, others) = motions.split_at_mut(to.len().min(motions.len()));
            motions = others;
            if m.iter().zip(to).all(|(m, v)| m.target() == [*v]) {
                continue;
            }
            let (set, still) = (set(name, to), m.iter().all(|m| m.is_settled(at)));
            for (m, v) in m.iter_mut().zip(to) {
                if set {
                    m.retarget([*v], curve(name));
                } else if still {
                    *m = rest(*v);
                } else {
                    m.steer([*v], curve(name));
                }
            }
        }
        true
    }

    /// (uniform-moves) Whether the uniforms `names` are at rest.
    pub(super) fn uniforms_settled(&self, at: Duration, names: &[String]) -> bool {
        let PropMotion::Uniforms { shape, m } = self else {
            return true;
        };
        each(shape, m)
            .filter(|(n, ..)| names.iter().any(|name| name == n))
            .all(|(.., m)| m.iter().all(|m| m.is_settled(at)))
    }

    /// The value at `at`: sampled in a painted frame (`commit`, a change
    /// starting `lead` before it), else peeked.
    pub(super) fn value(&mut self, at: Duration, commit: bool, lead: Duration) -> Enc {
        fn one<const N: usize>(
            m: &mut Motion<N>,
            at: Duration,
            commit: bool,
            lead: Duration,
        ) -> [f32; N] {
            if commit {
                m.sample_frame(at, lead)
            } else {
                m.peek(at)
            }
        }
        match self {
            PropMotion::One(m) => Enc::One(one(m, at, commit, lead)),
            PropMotion::Four(m) => Enc::Four(one(m, at, commit, lead)),
            PropMotion::Five(m) => Enc::Five(one(m, at, commit, lead)),
            PropMotion::Shadows { m, .. } => {
                Enc::Shadows(m.iter_mut().map(|m| one(m, at, commit, lead)).collect())
            }
            PropMotion::Uniforms { shape, m } => Enc::Uniforms(Uniforms {
                shape: shape.clone(),
                values: m.iter_mut().map(|m| one(m, at, commit, lead)[0]).collect(),
            }),
            PropMotion::Paints { drawn, ops, m } => Enc::Paints(Paints {
                drawn: drawn.clone(),
                ops: ops.clone(),
                colors: m
                    .iter_mut()
                    .map(|m| m.as_mut().map(|m| one(m, at, commit, lead)))
                    .collect(),
            }),
        }
    }

    /// (eval-rules-2) The motion as it stands before a sample, for the
    /// trace (`crate::probe::SpringTrace`): `None` for a shadow list,
    /// uniforms or a drawing's paints, which the trace leaves out.
    #[cfg(feature = "eval-hooks")]
    pub(super) fn view(&self) -> Option<View> {
        match self {
            PropMotion::One(m) => Some(View::One(m.view())),
            PropMotion::Four(m) => Some(View::Four(m.view())),
            PropMotion::Five(m) => Some(View::Five(m.view())),
            PropMotion::Shadows { .. }
            | PropMotion::Uniforms { .. }
            | PropMotion::Paints { .. } => None,
        }
    }

    pub(super) fn settled(&self, at: Duration) -> bool {
        match self {
            PropMotion::One(m) => m.is_settled(at),
            PropMotion::Four(m) => m.is_settled(at),
            PropMotion::Five(m) => m.is_settled(at),
            PropMotion::Shadows { m, .. } => m.iter().all(|m| m.is_settled(at)),
            PropMotion::Uniforms { m, .. } => m.iter().all(|m| m.is_settled(at)),
            PropMotion::Paints { m, .. } => m.iter().flatten().all(|m| m.is_settled(at)),
        }
    }
}
