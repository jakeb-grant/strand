//! Motion math: analytic damped springs, timed curves and the animated
//! values the render thread samples every frame (design.md, "Layout,
//! animation and input"; "Testing": deterministic springs).
//!
//! Everything here is a pure function of timestamps: a [`Motion`] sampled
//! at the same times always yields the same values, so animation frames
//! are testable as images. Times are [`Duration`]s on the presentation
//! clock ([`crate::PaintTarget::time`]).
//!
//! - [`Spring`] is a unit-mass damped harmonic oscillator, `spring(3000,
//!   0.75)` in the language: stiffness and damping *ratio* (1 is critical,
//!   below 1 overshoots). Its position and velocity at any time are closed
//!   form ([`Spring::step`]); there is no integration and so no drift.
//! - [`Curve`] is how a value moves to a new target: a spring, a timed
//!   cubic bézier (`~ 200ms`, `~ ease(out_back, 300ms)`, `~ bezier(…)`) or
//!   [`Curve::Instant`].
//! - [`Motion<N>`] is an `N`-channel value in flight (one channel for a
//!   length, four for a colour in premultiplied OKLab). [`Motion::retarget`]
//!   starts a new segment from wherever the value is at the next sample,
//!   *keeping its velocity*, so interrupted animations never jolt. A
//!   spring starts with that velocity; a timed curve adds it as a term
//!   that fades out over its duration (`v0·t·(1 − t/d)²`), on top of
//!   the curve's own start velocity (zero for the `~ 200ms` default).
//!
//! The theme's palette springs and the renderer's prop springs share this
//! module; see `docs/architecture.md` ("`strand-scene`", Motion).

use std::time::Duration;

use crate::color::{Color, Oklab};
use crate::protocol::{Easing, Transition};

/// A damped spring: `spring(stiffness, damping)` with unit mass, so the
/// natural frequency is `sqrt(stiffness)` rad/s and `damping` is the
/// damping ratio.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Spring {
    pub stiffness: f32,
    pub damping: f32,
}

/// `$motion.spatial`: movement and size (design.md, theme file).
pub const SPATIAL: Spring = Spring {
    stiffness: 3000.0,
    damping: 0.75,
};

/// `$motion.effects`: colour and opacity.
pub const EFFECTS: Spring = Spring {
    stiffness: 1600.0,
    damping: 1.0,
};

/// `$motion.bouncy`.
pub const BOUNCY: Spring = Spring {
    stiffness: 380.0,
    damping: 0.75,
};

/// The longest a timed curve may run, and the time after which any
/// spring counts as settled whatever its residue: a malformed transition
/// (`spring(0.001, 0)`) never keeps frames coming for ever.
pub const MAX_MOTION: Duration = Duration::from_secs(10);

impl Spring {
    /// A spring with usable parameters: stiffness and damping finite,
    /// stiffness positive and damping not negative. Stiffness is capped
    /// at 1e6 (a millisecond-scale spring), damping at 100.
    pub fn new(stiffness: f32, damping: f32) -> Option<Spring> {
        (stiffness.is_finite() && damping.is_finite() && stiffness > 0.0 && damping >= 0.0).then(
            || Spring {
                stiffness: stiffness.min(1e6),
                damping: damping.min(100.0),
            },
        )
    }

    /// Displacement from the target and velocity (units per second) `t`
    /// seconds after release at displacement `x0` with velocity `v0`.
    pub fn step(self, x0: f64, v0: f64, t: f64) -> (f64, f64) {
        if t <= 0.0 {
            return (x0, v0);
        }
        let w0 = (self.stiffness.max(1e-6) as f64).sqrt();
        let z = self.damping.max(0.0) as f64;
        if (z - 1.0).abs() < 1e-6 {
            // Critically damped.
            let c = v0 + w0 * x0;
            let e = (-w0 * t).exp();
            let x = (x0 + c * t) * e;
            let v = (c - w0 * (x0 + c * t)) * e;
            (x, v)
        } else if z < 1.0 {
            // Underdamped: overshoots and rings down.
            let wd = w0 * (1.0 - z * z).sqrt();
            let b = (v0 + z * w0 * x0) / wd;
            let e = (-z * w0 * t).exp();
            let (s, c) = (wd * t).sin_cos();
            let x = e * (x0 * c + b * s);
            let v = e * ((b * wd - z * w0 * x0) * c - (x0 * wd + z * w0 * b) * s);
            (x, v)
        } else {
            // Overdamped: two decaying exponentials.
            let r = (z * z - 1.0).sqrt();
            let r1 = -w0 * (z - r);
            let r2 = -w0 * (z + r);
            let c2 = (v0 - r1 * x0) / (r2 - r1);
            let c1 = x0 - c2;
            let (e1, e2) = ((r1 * t).exp(), (r2 * t).exp());
            (c1 * e1 + c2 * e2, c1 * r1 * e1 + c2 * r2 * e2)
        }
    }
}

/// How a value moves to a new target.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Curve {
    /// Snaps.
    Instant,
    Spring(Spring),
    /// A timed curve: `~ 200ms`, `~ ease(out_back, 300ms)`.
    Timed {
        duration: Duration,
        easing: Easing,
    },
}

impl Curve {
    /// The curve of a resolved transition (see
    /// [`crate::TokenScope::transition`]). `Default` and `Token`, which
    /// only a token scope resolves, and malformed springs snap.
    pub fn of(t: &Transition) -> Curve {
        match t {
            Transition::Spring { stiffness, damping } => {
                Spring::new(*stiffness, *damping).map_or(Curve::Instant, Curve::Spring)
            }
            Transition::Duration { duration, easing } if !duration.is_zero() => Curve::Timed {
                duration: (*duration).min(MAX_MOTION),
                easing: *easing,
            },
            _ => Curve::Instant,
        }
    }
}

impl Transition {
    /// The design's spring for a class's `Default` when no `$motion.*`
    /// token says otherwise (`$motion.spatial` and `$motion.effects`).
    pub fn of_spring(s: Spring) -> Transition {
        Transition::Spring {
            stiffness: s.stiffness,
            damping: s.damping,
        }
    }
}

/// `easing` at progress `p` (`0..=1`); curves like `out_back` overshoot
/// past 1.
pub fn ease(easing: Easing, p: f32) -> f32 {
    let p = if p.is_nan() { 1.0 } else { p.clamp(0.0, 1.0) };
    match easing {
        Easing::Linear => p,
        Easing::OutElastic => {
            if p <= 0.0 || p >= 1.0 {
                return p;
            }
            let c4 = std::f32::consts::TAU / 3.0;
            2f32.powf(-10.0 * p) * ((p * 10.0 - 0.75) * c4).sin() + 1.0
        }
        Easing::OutBounce => {
            const N1: f32 = 7.5625;
            const D1: f32 = 2.75;
            if p < 1.0 / D1 {
                N1 * p * p
            } else if p < 2.0 / D1 {
                let q = p - 1.5 / D1;
                N1 * q * q + 0.75
            } else if p < 2.5 / D1 {
                let q = p - 2.25 / D1;
                N1 * q * q + 0.9375
            } else {
                let q = p - 2.625 / D1;
                N1 * q * q + 0.984375
            }
        }
        Easing::Bezier { x1, y1, x2, y2 } => {
            if p <= 0.0 || p >= 1.0 {
                return p;
            }
            let fin = |v: f32| if v.is_finite() { v as f64 } else { 0.0 };
            // CSS clamps the x control points to 0..=1 so x(s) is monotonic.
            let (x1, x2) = (fin(x1).clamp(0.0, 1.0), fin(x2).clamp(0.0, 1.0));
            let (y1, y2) = (fin(y1), fin(y2));
            let bez = |a: f64, b: f64, s: f64| {
                let u = 1.0 - s;
                3.0 * u * u * s * a + 3.0 * u * s * s * b + s * s * s
            };
            let dbez = |a: f64, b: f64, s: f64| {
                let u = 1.0 - s;
                3.0 * u * u * a + 6.0 * u * s * (b - a) + 3.0 * s * s * (1.0 - b)
            };
            let x = p as f64;
            // Newton from s = x, then bisection if it wanders.
            let mut s = x;
            let mut ok = false;
            for _ in 0..8 {
                let err = bez(x1, x2, s) - x;
                if err.abs() < 1e-7 {
                    ok = true;
                    break;
                }
                let d = dbez(x1, x2, s);
                if d.abs() < 1e-9 {
                    break;
                }
                s -= err / d;
                if !(0.0..=1.0).contains(&s) {
                    break;
                }
            }
            if !ok {
                let (mut lo, mut hi) = (0.0, 1.0);
                s = x;
                for _ in 0..40 {
                    s = (lo + hi) / 2.0;
                    if bez(x1, x2, s) < x {
                        lo = s;
                    } else {
                        hi = s;
                    }
                }
            }
            bez(y1, y2, s) as f32
        }
    }
}

/// One segment of a [`Motion`]: from where it started towards its
/// target.
#[derive(Copy, Clone, Debug, PartialEq)]
struct Segment<const N: usize> {
    start: Duration,
    from: [f32; N],
    vel: [f32; N],
    target: [f32; N],
    curve: Curve,
    /// (theme-colours) How far a timed curve's place was from where its
    /// new target would have put it when that target last moved under it
    /// ([`Motion::steer`]), and the share of its time gone by then. It
    /// fades out over the time left, as `lag·((1 − u)/(1 − u₀))²`.
    lag: [f32; N],
    lag_from: f64,
}

impl<const N: usize> Segment<N> {
    /// Position and velocity at `at`.
    fn at(&self, at: Duration) -> ([f32; N], [f32; N]) {
        let t = at.saturating_sub(self.start).as_secs_f64();
        let mut pos = self.target;
        let mut vel = [0.0; N];
        match self.curve {
            Curve::Instant => {}
            Curve::Spring(s) => {
                for i in 0..N {
                    let x0 = (self.from[i] - self.target[i]) as f64;
                    let (x, v) = s.step(x0, self.vel[i] as f64, t);
                    pos[i] = self.target[i] + x as f32;
                    vel[i] = v as f32;
                }
            }
            Curve::Timed { duration, easing } => {
                let d = duration.as_secs_f64().max(1e-6);
                let p = (t / d).min(1.0) as f32;
                let e = ease(easing, p);
                // Velocity by a small finite difference of the curve.
                let h = 1e-3f32;
                let e2 = ease(easing, (p + h).min(1.0));
                let de = if p < 1.0 {
                    (e2 - e) / h / d as f32
                } else {
                    0.0
                };
                // The velocity it was moving with when retargeted fades
                // out over the duration: `v0·t·(1 − t/d)²` starts at v0
                // and ends at rest exactly on the target, so a timed curve
                // interrupting a moving value never jolts.
                let u = (t / d).min(1.0);
                let carry = (t.min(d) * (1.0 - u) * (1.0 - u)) as f32;
                let dcarry = ((1.0 - u) * (1.0 - 3.0 * u)) as f32;
                // `lag_from` is below 1: a curve that has ended is not
                // steered.
                // steered. A time before that (another surface of the
                // node, its clock behind) has all of the lag, no more.
                let left = ((1.0 - u) / (1.0 - self.lag_from)).min(1.0);
                let lag = (left * left) as f32;
                let dlag = (-2.0 * left / ((1.0 - self.lag_from) * d)) as f32;
                for i in 0..N {
                    let span = self.target[i] - self.from[i];
                    pos[i] = self.from[i] + span * e + self.vel[i] * carry + self.lag[i] * lag;
                    vel[i] = span * de
                        + if p < 1.0 {
                            self.vel[i] * dcarry + self.lag[i] * dlag
                        } else {
                            0.0
                        };
                }
            }
        }
        (pos, vel)
    }

    /// Position and velocity at `at`, or `None` once settled there (as
    /// [`Segment::settled`]), the curve evaluated at most once.
    fn moving(&self, at: Duration, eps: &[f32; N]) -> Option<([f32; N], [f32; N])> {
        let t = at.saturating_sub(self.start);
        match self.curve {
            Curve::Instant => None,
            Curve::Timed { duration, .. } if t >= duration => None,
            Curve::Spring(_) if t >= MAX_MOTION => None,
            Curve::Timed { .. } => Some(self.at(at)),
            Curve::Spring(s) => {
                let (p, v) = self.at(at);
                (!self.rest(s, p, v, eps)).then_some((p, v))
            }
        }
    }

    /// At rest at its target by `at`: within `eps` of it from then on
    /// (see [`Segment::rest`]).
    fn settled(&self, at: Duration, eps: &[f32; N]) -> bool {
        let t = at.saturating_sub(self.start);
        match self.curve {
            Curve::Instant => true,
            Curve::Timed { duration, .. } => t >= duration,
            Curve::Spring(_) if t >= MAX_MOTION => true,
            Curve::Spring(s) => {
                let (p, v) = self.at(at);
                self.rest(s, p, v, eps)
            }
        }
    }

    /// Whether a spring at position `p` with velocity `v` is at rest:
    /// each channel's amplitude, `√(x² + (v/ω₀)²)` (`x` its distance
    /// from the target, `ω₀` the spring's natural frequency), within
    /// that channel's `eps`, so it never strays further than that from
    /// its target again and snapping it there moves it by that at most
    /// (a border's width and its colour each by their own, decisions.md
    /// border-eps). That is its
    /// energy, `v² + ω₀²·x²`, over `ω₀²`, and a damped spring's energy
    /// never grows: once at rest it stays at rest, and the moment it
    /// comes to rest is a time of the curve alone, so every frame rate
    /// settles it at the first frame from that moment on. Read off the
    /// position and velocity of the frame, an underdamped spring counted
    /// as at rest only near a turning point, a short window that 144 Hz
    /// frames landed in more often than 60 Hz ones: the default spring
    /// ended a roll 60 ms sooner at 144 Hz (decisions.md, roll-rate).
    fn rest(&self, s: Spring, p: [f32; N], v: [f32; N], eps: &[f32; N]) -> bool {
        let w0 = (s.stiffness.max(1e-6) as f64).sqrt();
        (0..N).all(|i| {
            let x = (p[i] - self.target[i]) as f64;
            let v = v[i] as f64 / w0;
            (x * x + v * v).sqrt() <= eps[i] as f64
        })
    }
}

/// A retarget waiting for its first sample, which fixes its start time.
#[derive(Copy, Clone, Debug, PartialEq)]
struct Pending<const N: usize> {
    target: [f32; N],
    curve: Curve,
    /// Added to the position at the start (a FLIP: the value jumps by
    /// this, then springs back).
    shift: [f32; N],
}

/// An `N`-channel animated value.
///
/// [`Motion::retarget`] and [`Motion::shift`] do not take a time: the
/// render thread learns the time of the frame that will show a change
/// only when it paints. The change starts at the first
/// [`Motion::sample`] after it, at that frame's time less one frame lead
/// (one refresh of the surface drawing it, given to
/// [`Motion::sample_frame`]; at most [`START_LEAD`], and never before the
/// previous sample), so the first frame after a change already shows it
/// moving, as far as each frame after it does.
#[derive(Clone, Debug, PartialEq)]
pub struct Motion<const N: usize> {
    seg: Segment<N>,
    pending: Option<Pending<N>>,
    /// Settling tolerance per channel, in its own units.
    eps: [f32; N],
    last: Option<Duration>,
    /// (launcher-flip-pass) The sample before `last`'s time: a frame
    /// sampled again at the same time (a flatten after a text arrived)
    /// starts what it resolves where that frame's first sample would
    /// have, so one frame's changes start together.
    before: Option<Duration>,
    /// (theme-colours) The last sample's time when its target last moved
    /// by itself: not before [`Motion::before`] if it did so in the last
    /// frame too, on whichever surface.
    moved: Option<Duration>,
}

/// What a [`Motion`] holds, read without changing it ([`Motion::view`]):
/// the segment it moves along and the change waiting for its next
/// sample. Nothing drives a motion through it; the evaluation sandbox's
/// trace reads it (docs/eval.md, "Trace": a spring's way).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct MotionView<const N: usize> {
    /// When its segment started (zero for one made at rest).
    pub start: Duration,
    /// Where and how fast it was moving then.
    pub from: [f32; N],
    pub vel: [f32; N],
    pub target: [f32; N],
    /// How it moves there; [`Curve::Instant`] at rest.
    pub curve: Curve,
    /// A change waiting for its first sample: its target, its curve and
    /// the jump it adds where it starts (a FLIP's).
    pub pending: Option<([f32; N], Curve, [f32; N])>,
    /// Its last sample's time (or the frame it was made after).
    pub last: Option<Duration>,
    /// Its settling tolerance, per channel.
    pub eps: [f32; N],
}

/// The most a change starts before the first frame that samples it (one
/// refresh at 60 Hz), so that frame already shows progress. A surface
/// refreshing faster leads by its own refresh
/// ([`Motion::sample_frame`]): one frame of progress, never more.
pub const START_LEAD: Duration = Duration::from_micros(16_667);

impl<const N: usize> Motion<N> {
    /// A value at rest; `eps` is how close to its target (in its own
    /// units) every channel must come to count as settled.
    pub fn rest(value: [f32; N], eps: f32) -> Self {
        Self::rest_each(value, [eps; N])
    }

    /// [`Motion::rest`] with a tolerance per channel: channels of
    /// different units (a border's width in pixels and its colour)
    /// each settle by their own (decisions.md border-eps).
    pub fn rest_each(value: [f32; N], eps: [f32; N]) -> Self {
        Motion {
            seg: Segment {
                start: Duration::ZERO,
                from: value,
                vel: [0.0; N],
                target: value,
                curve: Curve::Instant,
                lag: [0.0; N],
                lag_from: 0.0,
            },
            pending: None,
            eps: eps.map(|e| if e.is_finite() && e > 0.0 { e } else { 1e-3 }),
            last: None,
            before: None,
            moved: None,
        }
    }

    /// As if last sampled at `at` (a frame that showed it at rest): a
    /// retarget starts at most one frame before the next sample, as it
    /// would after a sample (see [`START_LEAD`]).
    pub fn sampled_at(mut self, at: Option<Duration>) -> Self {
        self.last = at.or(self.last);
        self
    }

    /// Where it is heading (a pending retarget's target included).
    pub fn target(&self) -> [f32; N] {
        self.pending.map_or(self.seg.target, |p| p.target)
    }

    /// Moves towards `target` along `curve` from wherever it is at the
    /// next sample, keeping its velocity there.
    pub fn retarget(&mut self, target: [f32; N], curve: Curve) {
        let target = target.map(|v| if v.is_finite() { v } else { 0.0 });
        let shift = self.pending.map_or([0.0; N], |p| p.shift);
        self.pending = Some(Pending {
            target,
            curve,
            shift,
        });
    }

    /// (theme-colours) Its target moved by itself: nothing set the value,
    /// but what it is worked out from is in motion (a theme's colours, a
    /// box a percentage is of, a time signal), so this comes every frame.
    /// A timed curve keeps its clock: it goes on from where it is, closes
    /// on the target wherever that has got to, and ends on it on time.
    /// Sent off again each frame, it would never end, and the speed it
    /// carries over ([`Motion::retarget`]) would add up until it shot past.
    /// What it draws is an average of where it started and where its target
    /// has been, for an easing that stays between 0 and 1. A spring chases
    /// a moving target as it is, and is retargeted along `curve`.
    ///
    /// In the second half of its time, a target that stood still in the
    /// frame before and is now further off by more than a quarter of the
    /// way this curve goes is taken to have jumped (its box was laid out
    /// anew, its table swapped at once): that is a new place to go, and a
    /// retarget. Kept to its clock, a curve about to end would make up the
    /// jump in a frame or two. Before that there is time to make it up,
    /// and a spring's first step may be as long: sent off again in its
    /// fastest part, the curve would run past where that spring ends.
    pub fn steer(&mut self, target: [f32; N], curve: Curve) {
        let at = self.last.unwrap_or(self.seg.start).max(self.seg.start);
        let target = target.map(|v| if v.is_finite() { v } else { 0.0 });
        let moving = self.moved.is_some() && self.moved >= self.before;
        self.moved = self.last;
        let Curve::Timed { duration, .. } = self.seg.curve else {
            return self.retarget(target, curve);
        };
        let far = |a: &[f32; N], b: &[f32; N]| {
            let d = a.iter().zip(b).map(|(a, b)| (a - b) * (a - b));
            d.sum::<f32>().sqrt()
        };
        let jumped = !moving
            && at - self.seg.start >= duration / 2
            && far(&target, &self.seg.target) > far(&self.seg.target, &self.seg.from) / 4.0;
        if jumped || self.pending.is_some() || self.seg.settled(at, &self.eps) {
            return self.retarget(target, curve);
        }
        let here = self.seg.at(at).0;
        self.seg.target = target;
        self.seg.lag = [0.0; N];
        let there = self.seg.at(at).0;
        self.seg.lag = std::array::from_fn(|i| here[i] - there[i]);
        self.seg.lag_from = (at - self.seg.start).as_secs_f64() / duration.as_secs_f64().max(1e-6);
    }

    /// Like [`Motion::retarget`], starting at `at` rather than at the next
    /// sample.
    pub fn retarget_at(&mut self, target: [f32; N], curve: Curve, at: Duration) {
        self.retarget(target, curve);
        self.resolve(at, Some(at), Duration::ZERO);
    }

    /// Jumps by `delta` at the next sample (velocity kept), then moves
    /// back to its target along `curve`: what a FLIP glide does.
    pub fn shift(&mut self, delta: [f32; N], curve: Curve) {
        let p = self.pending.get_or_insert(Pending {
            target: self.seg.target,
            curve,
            shift: [0.0; N],
        });
        p.curve = curve;
        for (s, d) in p.shift.iter_mut().zip(delta) {
            if d.is_finite() {
                *s += d;
            }
        }
    }

    /// Snaps to `value`, at rest.
    pub fn snap(&mut self, value: [f32; N]) {
        *self = Motion {
            last: self.last,
            before: self.before,
            moved: self.moved,
            ..Motion::rest_each(value, self.eps)
        };
    }

    /// True while a retarget waits for its first sample.
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Starts a pending retarget at `start`, or `lead` (at most
    /// [`START_LEAD`], never before the previous sample) before `at`.
    fn resolve(&mut self, at: Duration, start: Option<Duration>, lead: Duration) {
        let Some(p) = self.pending.take() else {
            return;
        };
        // (launcher-flip-pass) Sampled at `at` already, it measures the
        // lead from the sample before, as that first sample did.
        let prior = if self.last == Some(at) {
            self.before
        } else {
            self.last
        };
        let start = start.unwrap_or_else(|| {
            let lead = match prior {
                Some(last) => at.saturating_sub(last).min(lead.min(START_LEAD)),
                None => Duration::ZERO,
            };
            at.saturating_sub(lead)
        });
        let (mut pos, vel) = self.seg.at(start.max(self.seg.start));
        for (x, s) in pos.iter_mut().zip(p.shift) {
            *x += s;
        }
        self.seg = Segment {
            start,
            from: pos,
            vel,
            target: p.target,
            curve: p.curve,
            lag: [0.0; N],
            lag_from: 0.0,
        };
        if p.curve == Curve::Instant {
            self.seg.from = p.target;
            self.seg.vel = [0.0; N];
        }
    }

    /// The value at `at`, starting a pending retarget there (a frame of
    /// at most [`START_LEAD`] earlier). Once settled it is exactly its
    /// target.
    pub fn sample(&mut self, at: Duration) -> [f32; N] {
        self.sample_frame(at, START_LEAD)
    }

    /// [`Motion::sample`] in a frame at `at` of a surface refreshing
    /// every `period`: a pending retarget starts one `period` before
    /// `at` (at most [`START_LEAD`], never before the previous sample),
    /// so the first frame that shows it has moved it by one frame's
    /// progress, however long the surface sat idle before.
    pub fn sample_frame(&mut self, at: Duration, period: Duration) -> [f32; N] {
        self.resolve(at, None, period);
        if self.last.is_none_or(|l| l < at) {
            self.before = self.last;
            self.last = Some(at);
        }
        if self.seg.settled(at, &self.eps) {
            self.seg.from = self.seg.target;
            self.seg.vel = [0.0; N];
            self.seg.curve = Curve::Instant;
            return self.seg.target;
        }
        self.seg.at(at).0
    }

    /// The value at `at` without starting anything: a pending retarget
    /// shows where the value would start (its current one, shifted).
    pub fn peek(&self, at: Duration) -> [f32; N] {
        let at = at.max(self.seg.start);
        let mut pos = if self.seg.settled(at, &self.eps) {
            self.seg.target
        } else {
            self.seg.at(at).0
        };
        if let Some(p) = &self.pending {
            for (x, s) in pos.iter_mut().zip(p.shift) {
                *x += s;
            }
        }
        pos
    }

    /// Velocity at `at` (zero once settled), in units per second.
    pub fn velocity(&self, at: Duration) -> [f32; N] {
        if self.seg.settled(at, &self.eps) {
            return [0.0; N];
        }
        self.seg.at(at).1
    }

    /// [`Motion::peek`], [`Motion::velocity`] and [`Motion::is_settled`]
    /// at `at` in one go, the curve evaluated once (twice only for a
    /// time before the segment starts): (position, velocity, settled).
    pub fn probe(&self, at: Duration) -> ([f32; N], [f32; N], bool) {
        let state = self.seg.moving(at, &self.eps);
        let vel = state.map_or([0.0; N], |(_, v)| v);
        let settled = self.pending.is_none() && state.is_none();
        let pos = if at >= self.seg.start {
            let mut pos = state.map_or(self.seg.target, |(p, _)| p);
            if let Some(p) = &self.pending {
                for (x, s) in pos.iter_mut().zip(p.shift) {
                    *x += s;
                }
            }
            pos
        } else {
            self.peek(at)
        };
        (pos, vel, settled)
    }

    /// Its state as it stands, nothing sampled ([`MotionView`]).
    pub fn view(&self) -> MotionView<N> {
        MotionView {
            start: self.seg.start,
            from: self.seg.from,
            vel: self.seg.vel,
            target: self.seg.target,
            curve: self.seg.curve,
            pending: self.pending.map(|p| (p.target, p.curve, p.shift)),
            last: self.last,
            eps: self.eps,
        }
    }

    /// At rest at its target, with nothing pending, at `at`.
    pub fn is_settled(&self, at: Duration) -> bool {
        self.pending.is_none() && self.seg.settled(at, &self.eps)
    }
}

/// A colour as springs move it: premultiplied OKLab plus alpha, so a fade
/// to transparent keeps its hue (as [`Color::lerp_oklab`]).
pub fn color_channels(c: Color) -> [f32; 4] {
    let o = c.to_oklab();
    let a = o.alpha.clamp(0.0, 1.0);
    [
        (o.l * a) as f32,
        (o.a * a) as f32,
        (o.b * a) as f32,
        a as f32,
    ]
}

/// The colour of [`color_channels`]; alpha is clamped to `0..=1`
/// (a spring overshooting transparent stays transparent). One
/// overshooting opaque keeps its colour: the other channels hold the
/// colour times the alpha it has reached, so they are divided by that,
/// not by the clamped one, which drew it too bright (theme-colours).
pub fn channels_color(ch: [f32; 4]) -> Color {
    let alpha = ch[3] as f64;
    if alpha <= 1e-6 {
        return Color::TRANSPARENT;
    }
    Color::from_oklab(Oklab {
        l: ch[0] as f64 / alpha,
        a: ch[1] as f64 / alpha,
        b: ch[2] as f64 / alpha,
        alpha: alpha.min(1.0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_probe_is_peek_velocity_and_settled_at_once() {
        // Springs (bouncy and critical), a timed curve, a pending
        // retarget with a shift, times before the segment starts and
        // long after it settles: `probe` answers what the three calls do,
        // bit for bit.
        let curves = [
            Curve::Spring(Spring::new(1600.0, 1.0).unwrap()),
            Curve::Spring(Spring::new(380.0, 0.75).unwrap()),
            Curve::Timed {
                duration: ms(200),
                easing: Easing::STANDARD,
            },
            Curve::Instant,
        ];
        for curve in curves {
            let mut m = Motion::rest([0.0, 1.0, -2.0, 0.5], 0.0005).sampled_at(Some(ms(1000)));
            m.retarget([1.0, -1.0, 2.0, 0.5], curve);
            let mut shifted = m.clone();
            shifted.shift([0.25, 0.0, 0.0, 0.0], curve);
            let probes = |m: &Motion<4>| {
                for t in (0..3000).step_by(7) {
                    let at = ms(t);
                    assert_eq!(
                        m.probe(at),
                        (m.peek(at), m.velocity(at), m.is_settled(at)),
                        "{curve:?} at {t} ms"
                    );
                }
            };
            probes(&m);
            probes(&shifted);
            m.sample(ms(1010));
            probes(&m);
            m.retarget([0.0; 4], curve);
            probes(&m);
            m.sample(ms(1100));
            probes(&m);
        }
    }

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn a_view_shows_the_segment_and_the_change_waiting() {
        // At rest: an instant segment from zero. A retarget with a FLIP
        // shift waits as `pending`; its first sample starts it a frame
        // before, from where the value was, keeping no velocity from
        // rest, and the view then shows the segment it moves along.
        let spring = Curve::Spring(SPATIAL);
        let mut m = Motion::rest([4.0], 0.05).sampled_at(Some(ms(1000)));
        let v = m.view();
        assert_eq!(
            (v.start, v.from, v.target, v.curve),
            (Duration::ZERO, [4.0], [4.0], Curve::Instant)
        );
        assert_eq!((v.pending, v.last, v.eps), (None, Some(ms(1000)), [0.05]));
        m.retarget([10.0], spring);
        m.shift([2.0], spring);
        assert_eq!(m.view().pending, Some(([10.0], spring, [2.0])));
        m.sample_frame(ms(1020), ms(10));
        let v = m.view();
        assert_eq!(
            (v.start, v.from, v.vel, v.target),
            (ms(1010), [6.0], [0.0], [10.0])
        );
        assert_eq!((v.curve, v.pending, v.last), (spring, None, Some(ms(1020))));
        // Retargeted in flight, it keeps the velocity it had.
        let v0 = m.velocity(ms(1020))[0];
        assert!(v0 > 10.0, "{v0}");
        m.retarget([0.0], spring);
        m.sample_frame(ms(1030), ms(10));
        let v = m.view();
        assert_eq!(v.start, ms(1020));
        assert!((v.vel[0] - v0).abs() < 1e-3, "{v:?} vs {v0}");
    }

    #[test]
    fn springs_match_numeric_integration() {
        for s in [SPATIAL, EFFECTS, BOUNCY, Spring::new(300.0, 2.5).unwrap()] {
            // Semi-implicit Euler at 10 µs against the closed form.
            let (mut x, mut v) = (1.0f64, -3.0f64);
            let dt = 1e-5;
            let k = s.stiffness as f64;
            let c = 2.0 * s.damping as f64 * k.sqrt();
            for step in 1..=30_000 {
                v += (-k * x - c * v) * dt;
                x += v * dt;
                if step % 5000 == 0 {
                    let (ex, ev) = s.step(1.0, -3.0, step as f64 * dt);
                    assert!((ex - x).abs() < 2e-3, "{s:?} x {ex} vs {x}");
                    assert!((ev - v).abs() < 5e-2, "{s:?} v {ev} vs {v}");
                }
            }
        }
    }

    /// (border-eps) Each channel settles by its own tolerance: a coarse
    /// one (a width in pixels) does not end a fine one (its colour) early,
    /// and the motion rests only once every channel is within its own.
    #[test]
    fn each_channel_settles_by_its_own_tolerance() {
        let spring = Curve::Spring(SPATIAL);
        let mut fine = Motion::rest_each([0.0, 0.0], [0.05, 0.002]).sampled_at(Some(ms(1000)));
        let mut coarse = Motion::rest([0.0, 0.0], 0.05).sampled_at(Some(ms(1000)));
        assert_eq!(fine.view().eps, [0.05, 0.002]);
        assert_eq!(coarse.view().eps, [0.05, 0.05]);
        fine.retarget([1.0, 1.0], spring);
        coarse.retarget([1.0, 1.0], spring);
        let rest = |m: &mut Motion<2>| {
            (1..200)
                .map(|k| ms(1000 + 16 * k))
                .find(|t| {
                    m.sample_frame(*t, ms(16));
                    m.is_settled(*t)
                })
                .unwrap()
        };
        let (tf, tc) = (rest(&mut fine), rest(&mut coarse));
        assert!(tf > tc, "the fine channel rests later: {tf:?} vs {tc:?}");
        // Snapping it to its target moved it by its own tolerance at most.
        let mut probe = Motion::rest_each([0.0, 0.0], [0.05, 0.002]).sampled_at(Some(ms(1000)));
        probe.retarget([1.0, 1.0], spring);
        let before = (1..200)
            .map(|k| ms(1000 + 16 * k))
            .take_while(|t| *t < tf)
            .map(|t| probe.sample_frame(t, ms(16)))
            .last()
            .unwrap();
        assert!((1.0 - before[1]).abs() <= 0.002 * 4.0, "{before:?}");
        // A tolerance that is not a positive number falls back.
        let m = Motion::rest_each([0.0, 0.0], [f32::NAN, -1.0]);
        assert_eq!(m.view().eps, [1e-3, 1e-3]);
    }

    /// (roll-rate) A spring comes to rest at one moment of its curve:
    /// once at rest it stays at rest, so 60 and 144 Hz frames settle it
    /// at the first frame from that moment on, within a frame of each
    /// other. Before, an underdamped spring counted as at rest at a
    /// turning point near its target, and the default spring's 0 to 1
    /// settled at 233 ms at 60 Hz and 173 ms at 144 Hz.
    #[test]
    fn a_spring_settles_at_the_same_moment_at_every_frame_rate() {
        for (curve, eps, x0, v0) in [
            (SPATIAL, 1e-3, 0.0, 0.0),
            (SPATIAL, 0.01, -40.0, 0.0),
            (BOUNCY, 1e-3, 0.0, 0.0),
            (EFFECTS, 1e-3, 0.0, 3.0),
            (Spring::new(200.0, 0.3).unwrap(), 0.01, 10.0, -50.0),
            (Spring::new(5000.0, 1.6).unwrap(), 1e-3, 0.0, 0.0),
        ] {
            let start = Duration::from_secs(1);
            let motion = || {
                let mut m = Motion::rest([x0], eps).sampled_at(Some(start));
                m.retarget_at([1.0], Curve::Spring(curve), start);
                m.seg.vel = [v0];
                m
            };
            // Monotone on a 0.1 ms grid: never at rest and then not.
            let m = motion();
            let mut rested = None;
            for i in 0..30_000u64 {
                let at = start + Duration::from_micros(100 * i);
                match (m.is_settled(at), rested) {
                    (true, None) => rested = Some(at),
                    (false, Some(r)) => panic!("{curve:?}: at rest at {r:?}, moving at {at:?}"),
                    _ => {}
                }
            }
            let rested = rested.expect("it settles");
            // Sampled frame by frame, as a surface does.
            let settle = |hz: u64| {
                let mut m = motion();
                (1..)
                    .map(|k| start + Duration::from_nanos(1_000_000_000 * k / hz))
                    .find(|&at| {
                        m.sample(at);
                        m.is_settled(at)
                    })
                    .unwrap()
            };
            for hz in [60, 144, 240] {
                let at = settle(hz);
                let frame = Duration::from_nanos(1_000_000_000 / hz);
                assert!(
                    at >= rested && at < rested + frame,
                    "{curve:?} at {hz} Hz: settled at {at:?}, at rest from {rested:?}"
                );
            }
        }
    }

    #[test]
    fn critically_damped_never_overshoots_and_bouncy_does() {
        let mut min = f64::MAX;
        for i in 0..200 {
            min = min.min(EFFECTS.step(1.0, 0.0, i as f64 * 0.005).0);
        }
        assert!(min >= -1e-9);
        let mut min = f64::MAX;
        for i in 0..200 {
            min = min.min(BOUNCY.step(1.0, 0.0, i as f64 * 0.005).0);
        }
        assert!(min < -0.01, "bouncy overshoots: {min}");
    }

    /// The default `$motion.spatial` keeps pace with a 200 ms OutBack
    /// curve (the owner's ruling of 2026-10-14, decisions.md m6-owner):
    /// half way by 27 ms, 90% by 52 ms, a small overshoot, settled within
    /// 0.2% by 142 ms. spring(700, 0.9) reached 90% at 129 ms.
    #[test]
    fn the_default_spatial_spring_is_snappy() {
        assert_eq!((SPATIAL.stiffness, SPATIAL.damping), (3000.0, 0.75));
        // Progress from rest at 0 towards 1, sampled every 0.1 ms.
        let at = |t_ms: f64| 1.0 - SPATIAL.step(1.0, 0.0, t_ms / 1000.0).0;
        let first = |p: f64| (0..2000).map(|i| i as f64 / 10.0).find(|&t| at(t) >= p);
        assert!(first(0.5).is_some_and(|t| t <= 27.0), "{:?}", first(0.5));
        assert!(first(0.9).is_some_and(|t| t <= 52.0), "{:?}", first(0.9));
        let peak = (0..2000).map(|i| at(i as f64 / 10.0)).fold(0.0, f64::max);
        assert!(peak > 1.02 && peak < 1.03, "overshoot {peak}");
        let last_off = (0..5000)
            .map(|i| i as f64 / 10.0)
            .filter(|&t| (at(t) - 1.0).abs() > 0.002)
            .fold(0.0, f64::max);
        assert!(
            last_off < 142.0,
            "settled within 0.2% only at {last_off} ms"
        );
    }

    #[test]
    fn motion_is_deterministic_and_settles_exactly() {
        let mut a = Motion::<1>::rest([0.0], 0.01);
        a.retarget([100.0], Curve::Spring(SPATIAL));
        let mut b = a.clone();
        let t0 = Duration::from_secs(5);
        let mut c = a.clone();
        c.sample(t0);
        assert!(!c.is_settled(t0 + ms(100)));
        let xs: Vec<f32> = (0..60).map(|i| a.sample(t0 + ms(16 * i))[0]).collect();
        let ys: Vec<f32> = (0..60).map(|i| b.sample(t0 + ms(16 * i))[0]).collect();
        assert_eq!(xs, ys);
        // No previous sample: the first frame shows the start.
        assert_eq!(xs[0], 0.0);
        assert!(xs[1] > 0.0 && xs[10] > 50.0);
        assert!(a.is_settled(t0 + ms(2000)));
        assert_eq!(a.sample(t0 + ms(2000)), [100.0]);
    }

    #[test]
    fn a_change_after_a_frame_starts_one_frame_early() {
        let mut m = Motion::<1>::rest([0.0], 0.01);
        let t0 = Duration::from_secs(1);
        m.sample(t0);
        m.retarget([10.0], Curve::Spring(EFFECTS));
        // A long idle gap: the lead is one refresh, not the gap.
        let t1 = t0 + Duration::from_secs(3);
        let first = m.sample(t1)[0];
        let mut fresh = Motion::<1>::rest([0.0], 0.01);
        fresh.retarget_at([10.0], Curve::Spring(EFFECTS), t1 - START_LEAD);
        assert_eq!(first, fresh.sample(t1)[0]);
        assert!(first > 0.0);
    }

    #[test]
    fn a_frame_sampled_twice_starts_its_changes_together() {
        // (launcher-flip-pass) A FLIP shift, the frame's first sample,
        // then a second shift that undoes it and the same frame sampled
        // again: the two start as one, at the frame's lead, so the value
        // stays put rather than springing past where it was.
        let t0 = Duration::from_secs(1);
        let t1 = t0 + START_LEAD;
        let mut m = Motion::<1>::rest([0.0], 0.01).sampled_at(Some(t0));
        m.shift([31.0], Curve::Spring(EFFECTS));
        assert!(m.sample(t1)[0] > 0.0);
        m.shift([-31.0], Curve::Spring(EFFECTS));
        assert_eq!(m.sample(t1)[0], 0.0);
        assert_eq!(m.sample(t1 + START_LEAD)[0], 0.0);
        // A second shift taken after the frame's first sample moves it
        // as if both had come before that sample.
        let mut both = Motion::<1>::rest([0.0], 0.01).sampled_at(Some(t0));
        both.shift([40.0], Curve::Spring(EFFECTS));
        both.shift([-10.0], Curve::Spring(EFFECTS));
        let mut late = Motion::<1>::rest([0.0], 0.01).sampled_at(Some(t0));
        late.shift([40.0], Curve::Spring(EFFECTS));
        late.sample(t1);
        late.shift([-10.0], Curve::Spring(EFFECTS));
        for k in 0..6 {
            let at = t1 + START_LEAD * k;
            assert!((late.sample(at)[0] - both.sample(at)[0]).abs() < 1e-4);
        }
    }

    #[test]
    fn a_change_on_a_faster_surface_leads_by_its_refresh() {
        // 144 Hz, idle for three seconds: the first frame shows one
        // refresh of progress, as each frame after it adds.
        let period = Duration::from_nanos(1_000_000_000 / 144);
        let t0 = Duration::from_secs(1);
        let t1 = t0 + Duration::from_secs(3);
        let started = |at: Duration| {
            let mut m = Motion::<1>::rest([0.0], 0.01);
            m.retarget_at([10.0], Curve::Spring(EFFECTS), at);
            m.sample(t1)
        };
        let waiting = |last: Duration| {
            let mut m = Motion::<1>::rest([0.0], 0.01).sampled_at(Some(last));
            m.retarget([10.0], Curve::Spring(EFFECTS));
            m
        };
        assert_eq!(waiting(t0).sample_frame(t1, period), started(t1 - period));
        // Never more than START_LEAD, never before the previous sample.
        assert_eq!(
            waiting(t0).sample_frame(t1, Duration::from_secs(1)),
            started(t1 - START_LEAD)
        );
        assert_eq!(
            waiting(t1 - ms(2)).sample_frame(t1, period),
            started(t1 - ms(2))
        );
    }

    #[test]
    fn retargeting_keeps_velocity() {
        let t0 = Duration::from_secs(2);
        let mut m = Motion::<1>::rest([0.0], 0.01);
        m.retarget_at([100.0], Curve::Spring(SPATIAL), t0);
        // Mid-flight: `SPATIAL` is half way at 27 ms.
        let mid = t0 + ms(25);
        let v_before = m.velocity(mid)[0];
        let x_before = m.peek(mid)[0];
        assert!(v_before > 100.0);
        // Interrupted mid-flight: same place (to f32 rounding of the new
        // displacement), same velocity, new target.
        m.retarget_at([-50.0], Curve::Spring(SPATIAL), mid);
        assert!((m.peek(mid)[0] - x_before).abs() < 1e-4);
        assert!((m.velocity(mid)[0] - v_before).abs() < 1e-3);
        // It keeps going the old way for a moment before turning.
        assert!(m.peek(mid + ms(5))[0] > x_before);
        assert!(m.peek(mid + ms(1500))[0] < -49.0);
    }

    #[test]
    fn a_timed_retarget_keeps_velocity() {
        let t0 = Duration::from_secs(2);
        let mut m = Motion::<1>::rest([0.0], 0.01);
        m.retarget_at([100.0], Curve::Spring(SPATIAL), t0);
        let mid = t0 + ms(60);
        let (x0, v0) = (m.peek(mid)[0], m.velocity(mid)[0]);
        assert!(v0 > 100.0);
        // `~ 200ms` (the standard curve, which starts at rest) back the
        // other way, mid-flight.
        let timed = Curve::of(&Transition::Duration {
            duration: ms(200),
            easing: Easing::STANDARD,
        });
        m.retarget_at([-50.0], timed, mid);
        assert_eq!(m.peek(mid)[0], x0);
        let v = m.velocity(mid)[0];
        assert!((v - v0).abs() < v0 * 0.02, "{v} vs {v0}");
        // Still moving the old way just after, with no step in position
        // or speed between 1 ms samples.
        let xs: Vec<f32> = (0..=200).map(|i| m.peek(mid + ms(i))[0]).collect();
        assert!(xs[5] > x0);
        for w in xs.windows(3) {
            let (d1, d2) = (w[1] - w[0], w[2] - w[1]);
            assert!((d2 - d1).abs() < 0.6, "{w:?}");
        }
        // Ends exactly on target, at rest.
        assert_eq!(m.sample(mid + ms(200)), [-50.0]);
        assert!(m.is_settled(mid + ms(200)));
        // From rest the curve is unchanged.
        let mut r = Motion::<1>::rest([0.0], 0.01);
        r.retarget_at(
            [10.0],
            Curve::Timed {
                duration: ms(200),
                easing: Easing::Linear,
            },
            t0,
        );
        assert!((r.peek(t0 + ms(100))[0] - 5.0).abs() < 1e-4);
    }

    /// (theme-colours) A target that moves by itself, a little every
    /// frame, under a timed curve: the value stays between where it began
    /// and where the target has been, never turns back, and is on the
    /// target when its time is up, at any frame rate.
    #[test]
    fn a_timed_motion_is_steered_to_a_moving_target() {
        let curve = Curve::of(&Transition::Duration {
            duration: ms(120),
            easing: Easing::STANDARD,
        });
        for hz in [24, 60, 144, 240] {
            let at = |k: u32| ms(1000) + Duration::from_secs(1) * k / hz;
            let target =
                |t: Duration| 100.0 + 50.0 * (1.0 - (-(t - ms(1000)).as_secs_f32() / 0.05).exp());
            let mut m = Motion::<1>::rest([0.0], 0.01);
            m.sample(at(0));
            m.retarget([target(at(0))], curve);
            // It starts one frame before the first that shows it, by at
            // most START_LEAD.
            let end = at(1) - START_LEAD.min(at(1) - at(0)) + ms(120);
            let mut was = 0.0;
            for k in 1..=hz {
                let t = at(k);
                m.steer([target(t)], curve);
                let x = m.sample_frame(t, Duration::from_secs(1) / hz)[0];
                assert!(x >= was - 1e-3 && x <= target(t) + 1e-3, "{hz} Hz: {x}");
                if t >= end {
                    assert_eq!(x, target(t), "{hz} Hz: on it when its time is up");
                    break;
                }
                // Sampled again for the same frame, sent there again.
                m.steer([target(t)], curve);
                assert!((m.peek(t)[0] - x).abs() < 1e-3, "{hz} Hz: the same frame");
                was = x;
            }
        }
    }

    /// (theme-colours) Two surfaces of one node, the one whose clock is
    /// ahead painted first: the other asks for a time before the target
    /// last moved, and is shown a place between where the motion began and
    /// where its target has been. That target goes much further than the
    /// curve set out to, and keeps moving, so it did not jump.
    #[test]
    fn a_steered_motion_sampled_earlier_stays_on_its_way() {
        let t0 = ms(1000);
        for (len, far) in [(90, 5.0), (120, 5.0), (120, 100.0), (200, 400.0)] {
            for off in [1, 7, 12, 15] {
                let curve = Curve::Timed {
                    duration: ms(len),
                    easing: Easing::STANDARD,
                };
                let to = |t: u64| 100.0 + far * (t as f32 / 150.0).min(1.0);
                let mut m = Motion::<1>::rest([80.0], 0.01);
                m.sample(t0);
                m.retarget([100.0], curve);
                m.sample(t0 + ms(off));
                m.sample(t0);
                for i in 1..=20 {
                    for t in [16 * i + off, 16 * i] {
                        if m.target() != [to(t)] {
                            m.steer([to(t)], curve);
                        }
                        let x = m.sample(t0 + ms(t))[0];
                        let ok = (80.0..=to(16 * i + off) + 1e-3).contains(&x);
                        assert!(ok, "{len} ms, {far} on, {off} apart: {x} at {t} ms");
                    }
                }
                assert_eq!(m.target(), [100.0 + far]);
            }
        }
    }

    /// (theme-colours) A target that moves a little under a timed curve
    /// bends its way: no step in the value, and the end at the same moment.
    /// One that stood still and jumps is a new place to go once half of
    /// the time has gone: it is sent there as [`Motion::retarget`] does,
    /// and not rushed. Before that it is on its new target on time.
    #[test]
    fn a_timed_motion_steered_once_does_not_step() {
        let curve = Curve::Timed {
            duration: ms(200),
            easing: Easing::STANDARD,
        };
        let t0 = ms(1000);
        let mut m = Motion::<1>::rest([0.0], 0.01);
        m.retarget_at([100.0], curve, t0);
        let x = m.sample(t0 + ms(80))[0];
        m.steer([80.0], curve);
        assert!((m.peek(t0 + ms(80))[0] - x).abs() < 1e-3);
        let xs: Vec<f32> = (80..=200).map(|i| m.peek(t0 + ms(i))[0]).collect();
        for w in xs.windows(2) {
            assert!((w[1] - w[0]).abs() < 2.0, "{w:?}");
        }
        assert_eq!(m.sample(t0 + ms(200)), [80.0]);
        assert!(m.is_settled(t0 + ms(200)));
        for early in [16, 48, 96] {
            let mut m = Motion::<1>::rest([0.0], 0.01);
            m.retarget_at([100.0], curve, t0);
            for i in (0..=early).step_by(8) {
                m.sample(t0 + ms(i));
            }
            m.steer([260.0], curve);
            let mut was = m.peek(t0 + ms(early))[0];
            for i in early + 1..200 {
                let x = m.sample(t0 + ms(i))[0];
                assert!((0.0..6.0).contains(&(x - was)), "{was} to {x} at {i} ms");
                was = x;
            }
            assert_eq!(m.sample(t0 + ms(200)), [260.0]);
        }
        for late in [104, 120, 192] {
            let mut a = Motion::<1>::rest([0.0], 0.01);
            a.retarget_at([100.0], curve, t0);
            for i in (0..=late).step_by(8) {
                a.sample(t0 + ms(i));
            }
            let mut b = a.clone();
            a.steer([260.0], curve);
            b.retarget([260.0], curve);
            for i in 1..40 {
                let t = t0 + ms(late + 8 * i);
                assert_eq!(a.sample(t), b.sample(t), "jumped at {late} ms");
            }
        }
        // At rest, or on a spring, it is a retarget.
        for curve in [Curve::Spring(SPATIAL), curve] {
            let mut a = Motion::<1>::rest([0.0], 0.01);
            a.sample(t0);
            let mut b = a.clone();
            if let Curve::Spring(_) = curve {
                for m in [&mut a, &mut b] {
                    m.retarget([10.0], curve);
                    m.sample(t0 + ms(20));
                }
            }
            a.steer([40.0], curve);
            b.retarget([40.0], curve);
            for i in 1..30 {
                let t = t0 + ms(20 + 8 * i);
                assert_eq!(a.sample(t), b.sample(t));
            }
        }
    }

    /// (theme-colours) A colour whose spring passes opaque keeps its
    /// colour: at 1.2 times over it is itself, not brighter.
    #[test]
    fn a_colour_past_opaque_keeps_its_colour() {
        let orange = Color::from_hex("#e69924").unwrap();
        let ch = color_channels(orange);
        for over in [1.0, 1.05, 1.2, 1.5] {
            let c = channels_color(ch.map(|v| v * over));
            assert_eq!(c.a, 1.0);
            let (got, want) = (color_channels(c), ch);
            for i in 0..4 {
                assert!((got[i] - want[i]).abs() < 1e-4, "{over}: {got:?} {want:?}");
            }
        }
        assert_eq!(channels_color(ch.map(|v| v * -0.1)), Color::TRANSPARENT);
    }

    #[test]
    fn shift_jumps_then_returns() {
        let t0 = Duration::from_secs(1);
        let mut m = Motion::<2>::rest([0.0, 0.0], 0.01);
        m.shift([0.0, 40.0], Curve::Spring(SPATIAL));
        m.shift([0.0, 4.0], Curve::Spring(SPATIAL));
        assert_eq!(m.peek(t0), [0.0, 44.0]);
        assert_eq!(m.sample(t0), [0.0, 44.0]);
        assert!(m.sample(t0 + ms(50))[1] < 44.0);
        assert_eq!(m.sample(t0 + ms(3000)), [0.0, 0.0]);
    }

    #[test]
    fn timed_curves_and_instant() {
        let t0 = Duration::from_secs(1);
        let mut m = Motion::<1>::rest([0.0], 0.01);
        let curve = Curve::of(&Transition::Duration {
            duration: ms(200),
            easing: Easing::Linear,
        });
        m.retarget_at([10.0], curve, t0);
        assert!((m.sample(t0 + ms(100))[0] - 5.0).abs() < 1e-4);
        assert_eq!(m.sample(t0 + ms(200)), [10.0]);
        let back = Curve::of(&Transition::Duration {
            duration: ms(300),
            easing: Easing::named("out_back").unwrap(),
        });
        m.retarget_at([20.0], back, t0 + ms(200));
        let peak = (0..30)
            .map(|i| m.peek(t0 + ms(200 + 10 * i))[0])
            .fold(f32::MIN, f32::max);
        assert!(peak > 20.0, "out_back overshoots: {peak}");
        m.retarget([3.0], Curve::Instant);
        assert_eq!(m.sample(t0 + ms(250)), [3.0]);
        assert!(m.is_settled(t0 + ms(250)));
    }

    #[test]
    fn bezier_easing_matches_css_reference_points() {
        // cubic-bezier(0.25, 0.1, 0.25, 1) ("ease") at x = 0.5 is ~0.8024.
        let e = ease(Easing::named("ease").unwrap(), 0.5);
        assert!((e - 0.8024).abs() < 2e-3, "{e}");
        assert_eq!(ease(Easing::Linear, 0.3), 0.3);
        assert_eq!(ease(Easing::STANDARD, 0.0), 0.0);
        assert_eq!(ease(Easing::STANDARD, 1.0), 1.0);
        let mut last = 0.0;
        for i in 0..=100 {
            let v = ease(Easing::STANDARD, i as f32 / 100.0);
            assert!(v >= last - 1e-6);
            last = v;
        }
    }

    #[test]
    fn elastic_and_bounce_are_not_beziers() {
        let bounce = Easing::named("out_bounce").unwrap();
        let elastic = Easing::named("out_elastic").unwrap();
        let samples = |e: Easing| {
            (0..=1000)
                .map(|i| ease(e, i as f32 / 1000.0))
                .collect::<Vec<_>>()
        };
        // Bounce: never past 1, touches it at each of three bounces and
        // falls back in between.
        let b = samples(bounce);
        assert!(b.iter().all(|v| *v <= 1.0 + 1e-6 && *v >= 0.0));
        let touches = b
            .windows(3)
            .filter(|w| w[1] > 0.97 && w[1] >= w[0] && w[1] >= w[2] && (w[0] < w[1] || w[2] < w[1]))
            .count();
        assert!(touches >= 3, "{touches} touches");
        assert!(b[500] < 0.8 && b[364] > 0.99, "{} {}", b[500], b[364]);
        // Elastic: overshoots 1, then undershoots, then settles there.
        let e = samples(elastic);
        let peak = e.iter().copied().fold(f32::MIN, f32::max);
        assert!(peak > 1.3, "{peak}");
        let crossings = (1..e.len())
            .filter(|&i| (e[i - 1] < 1.0) != (e[i] < 1.0))
            .count();
        assert!(crossings >= 4, "{crossings} crossings");
        assert_eq!((e[0], e[1000]), (0.0, 1.0));
        assert_eq!((b[0], b[1000]), (0.0, 1.0));
        // A timed motion along them ends exactly on its target.
        let t0 = Duration::from_secs(1);
        let mut m = Motion::<1>::rest([0.0], 0.01);
        m.retarget_at(
            [10.0],
            Curve::Timed {
                duration: ms(300),
                easing: bounce,
            },
            t0,
        );
        assert_eq!(m.sample(t0 + ms(300)), [10.0]);
    }

    #[test]
    fn malformed_transitions_snap_or_end() {
        assert_eq!(
            Curve::of(&Transition::Spring {
                stiffness: f32::NAN,
                damping: 1.0
            }),
            Curve::Instant
        );
        assert_eq!(Curve::of(&Transition::Default), Curve::Instant);
        let t0 = Duration::from_secs(1);
        let mut m = Motion::<1>::rest([0.0], 0.01);
        m.retarget_at([1.0], Curve::Spring(Spring::new(1e-3, 0.0).unwrap()), t0);
        assert!(m.is_settled(t0 + MAX_MOTION));
    }

    #[test]
    fn colours_spring_in_premultiplied_oklab() {
        let red = Color::from_hex("#ff0000").unwrap();
        let back = channels_color(color_channels(red));
        assert!((back.r - 1.0).abs() < 1e-4 && back.g.abs() < 1e-4);
        // Fading to transparent keeps the hue.
        let half = color_channels(red)
            .iter()
            .zip(color_channels(Color::TRANSPARENT))
            .map(|(a, b)| (a + b) / 2.0)
            .collect::<Vec<_>>();
        let c = channels_color([half[0], half[1], half[2], half[3]]);
        assert!((c.a - 0.5).abs() < 1e-4);
        assert!((c.r - 1.0).abs() < 1e-3 && c.g.abs() < 1e-3, "{c:?}");
        assert_eq!(channels_color([0.5, 0.0, 0.0, -0.2]), Color::TRANSPARENT);
    }
}
