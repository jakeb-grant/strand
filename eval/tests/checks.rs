//! Every check against a synthetic trace it passes and one it fails
//! (docs/eval.md, "Checks"), the shapes of owner-testing.md bugs 24 and
//! 25 among them, and the motion a correct shell has that no check may
//! flag: an authored enter pose, a glide's overshoot, reduced motion's
//! snaps.

use std::collections::BTreeMap;

use strand_eval::checks::{self, CheckId, Finding, Report, Sev, Status};
use strand_eval::scenario::{Scenario, eval_root};
use strand_eval::trace::{
    Cost, EventRec, ExpectRec, Frame, IntendRec, NodeMeta, Pose, PoseRec, RestRec, Row, RunTrace,
    ScenarioInfo, Segment, SurfaceInfo,
};
use strand_render::probe::{Axes, Motions};

const BAR: [f32; 2] = [300.0, 30.0];

fn scenario(header: &str) -> Scenario {
    let text = format!(
        "id = \"synth\"\n{header}\n=== shell.strand\nbar Top {{ height: 30 }}\n=== steps\nrest\n"
    );
    let file = eval_root().join("scenarios/regressions/synth.scn");
    Scenario::parse(&text, &file).unwrap_or_else(|e| panic!("{e}"))
}

fn row(key: &str, rect: [f32; 4]) -> Row {
    Row {
        key: key.into(),
        surface: 1,
        drawn: rect,
        visual: rect,
        laid: rect,
        op: 1.0,
        own_op: 1.0,
        scale: [1.0, 1.0],
        ..Row::default()
    }
}

trait Shape {
    /// Drawn at `x, y` (laid where it was).
    fn at(self, x: f32, y: f32) -> Row;
    fn laid_at(self, x: f32, y: f32) -> Row;
    fn mot(self, m: Motions) -> Row;
    fn auth(self, a: Axes) -> Row;
    fn op(self, op: f32) -> Row;
    fn spring(self, x: f32, y: f32) -> Row;
    /// (eval-rules-3) It draws something of its own: a fill.
    fn draws(self) -> Row;
}

impl Shape for Row {
    fn at(mut self, x: f32, y: f32) -> Row {
        self.visual[0] = x;
        self.visual[1] = y;
        self.drawn[0] = x;
        self.drawn[1] = y;
        self
    }
    fn laid_at(mut self, x: f32, y: f32) -> Row {
        self.laid[0] = x;
        self.laid[1] = y;
        self
    }
    fn mot(mut self, m: Motions) -> Row {
        self.mot = m.0;
        self.emot = m.0;
        self
    }
    fn auth(mut self, a: Axes) -> Row {
        self.auth = a.0;
        self
    }
    fn op(mut self, op: f32) -> Row {
        self.op = op;
        self.own_op = op;
        self
    }
    fn spring(mut self, x: f32, y: f32) -> Row {
        self.spring = [x, y];
        self
    }
    fn draws(mut self) -> Row {
        self.paint = Some(strand_eval::paint::PaintRec {
            bg: vec!["404040ff".into()],
            ..Default::default()
        });
        self
    }
}

fn meta(key: &str, parent: Option<&str>) -> NodeMeta {
    NodeMeta {
        label: format!("box#{key}"),
        kind: "box".into(),
        origin: Some("shell.strand:1:1".into()),
        parent: parent.map(String::from),
        id: Some(key.into()),
        ..NodeMeta::default()
    }
}

/// A trace of ticks `0..=end`: boot at rest by tick 0, then one segment
/// from tick 0 (the frame before its change) to its rest at `end`; tick
/// `k` draws `rows(k)`.
fn shape(end: u32, rows: impl Fn(u32) -> Vec<Row>) -> RunTrace {
    let mut t = RunTrace::new(
        ScenarioInfo {
            id: "synth".into(),
            hz: 60,
            scale: 1.0,
            ..ScenarioInfo::default()
        },
        Default::default(),
    );
    t.segments = vec![
        Segment {
            name: "boot".into(),
            s: None,
            e: 0,
            settled: true,
            hz: 60,
            ..Segment::default()
        },
        Segment {
            name: "change".into(),
            line: 2,
            s: Some(0),
            e: end,
            settled: true,
            hz: 60,
            ..Segment::default()
        },
    ];
    t.rests = vec![
        RestRec {
            line: 1,
            k: 0,
            ticks: 1,
            max: 600,
            settled: true,
        },
        RestRec {
            line: 3,
            k: 1,
            ticks: end,
            max: 600,
            settled: true,
        },
    ];
    for k in 0..=end {
        let n = rows(k);
        for r in &n {
            t.nodes
                .entry(r.key.clone())
                .or_insert_with(|| meta(&r.key, None));
        }
        let damage = if k == 0 { 9000 } else { 100 };
        t.frames.push(Frame {
            k,
            t_ns: 1_000_000_000 + u64::from(k) * 16_666_667,
            painted: vec![1],
            sizes: BTreeMap::from([(1, BAR)]),
            cost: BTreeMap::from([(
                1,
                Cost {
                    paints: 1,
                    damage_px: damage,
                    items: n.len() as u32 + 1,
                    records: 1,
                    ..Cost::default()
                },
            )]),
            n,
            ..Frame::default()
        });
    }
    t.seal();
    t
}

fn check(sc: &Scenario, t: &RunTrace) -> Report {
    checks::evaluate(sc, t, None, None, None)
}

fn status(r: &Report, c: CheckId) -> Status {
    r.status(c)
        .cloned()
        .unwrap_or(Status::Skip("absent".into()))
}

fn fails_on(r: &Report, c: CheckId, key: &str, axis: &str) -> bool {
    r.failures(c)
        .iter()
        .any(|f| f.key.as_deref() == Some(key) && f.axis.as_deref() == Some(axis))
}

fn show(r: &Report, t: &RunTrace) -> String {
    r.lines(t).join("\n")
}

/// A smooth step from `a` to `b` over ticks `1..=n`.
fn ease(a: f32, b: f32, k: u32, n: u32) -> f32 {
    let p = (k.min(n) as f32 / n as f32).clamp(0.0, 1.0);
    a + (b - a) * (1.0 - (1.0 - p).powi(3))
}

// --- settle

#[test]
fn settle_passes_a_rest_reached_and_fails_one_that_is_not() {
    let sc = scenario("");
    let t = shape(4, |_| vec![row("a", [10.0, 10.0, 10.0, 10.0])]);
    assert_eq!(status(&check(&sc, &t), CheckId::Settle), Status::Pass);
    let mut t = t;
    t.rests[1].settled = false;
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Settle),
        Status::Fail,
        "{}",
        show(&r, &t)
    );
    assert!(r.failures(CheckId::Settle)[0].msg.contains("line 3"));
    assert!(!r.ok());
}

// --- bug 24

/// (owner-testing.md bug 24) Text mounted beside the bars moves them
/// left; the glide carried the estimate's offset, so they dropped out of
/// the island (y 9 → 21 → 9, laid y unchanged) and went past their way
/// left (x to 190 on the way from 225 to 211).
fn bug_24(fixed: bool) -> RunTrace {
    shape(12, |k| {
        let bars = row("bars", [225.0, 9.0, 15.0, 12.0]);
        if k == 0 {
            return vec![bars];
        }
        let (x, y) = if fixed {
            (ease(225.0, 211.0, k, 10), 9.0)
        } else {
            let y = match k {
                1..=3 => 21.0,
                4 => 15.0,
                _ => 9.0,
            };
            (ease(190.0, 211.0, k - 1, 9), y)
        };
        let glide = if k < 11 { Motions::GLIDE } else { Motions(0) };
        vec![bars.laid_at(211.0, 9.0).at(x, y).mot(glide)]
    })
}

#[test]
fn the_bug_24_shape_fails_bystander_and_envelope() {
    let sc = scenario("");
    let t = bug_24(false);
    let r = check(&sc, &t);
    let lines = show(&r, &t);
    assert_eq!(status(&r, CheckId::Bystander), Status::Fail, "{lines}");
    assert!(fails_on(&r, CheckId::Bystander, "bars", "y"), "{lines}");
    assert_eq!(status(&r, CheckId::Envelope), Status::Fail, "{lines}");
    assert!(fails_on(&r, CheckId::Envelope, "bars", "x"), "{lines}");
    // One finding per node and axis, the rest counted.
    let y = r
        .failures(CheckId::Bystander)
        .into_iter()
        .find(|f| f.axis.as_deref() == Some("y"))
        .unwrap();
    assert_eq!((y.k, y.more), (Some(1), 3), "{y:?}");
    assert!(
        lines.contains(
            "bystander [change] box#bars (shell.strand:1:1) k1 y 21.00 not in [7.98, 10.02]"
        ),
        "{lines}"
    );
}

#[test]
fn the_bug_24_fix_passes_every_check() {
    let sc = scenario("");
    let t = bug_24(true);
    let r = check(&sc, &t);
    assert!(r.ok(), "{}", show(&r, &t));
    for c in [
        CheckId::Bystander,
        CheckId::Envelope,
        CheckId::Teleport,
        CheckId::Vanish,
    ] {
        assert_eq!(status(&r, c), Status::Pass, "{c:?}: {}", show(&r, &t));
    }
}

// --- bug 25

/// (owner-testing.md bug 25) Focus turns off: its glyph goes and the
/// count enters faded out (`enter { opacity: 0; x: -6 }`) with a text
/// laid by its estimate, so the bars and the last box, neither moving in
/// layout, fell (y 9 → 14 and 10 → 15) and came back.
fn bug_25(fixed: bool) -> RunTrace {
    let mut t = shape(14, |k| {
        let bars = row("bars", [225.0, 9.0, 15.0, 12.0]);
        let last = row("last", [266.0, 10.0, 20.0, 10.0]);
        if k == 0 {
            return vec![bars, row("focus", [246.0, 8.0, 14.0, 14.0]), last];
        }
        let fall = if fixed || k > 6 {
            0.0
        } else {
            5.0 * (7 - k) as f32 / 6.0
        };
        let p = ease(0.0, 1.0, k, 10);
        let entering = k < 14;
        let m = if entering {
            Motions::ENTER | Motions::PROP_SPRING | Motions::OPACITY_SPRING
        } else {
            Motions(0)
        };
        let a = if entering {
            Axes::X | Axes::OPACITY
        } else {
            Axes(0)
        };
        let mut text = row("text", [246.0, 8.0, 14.0, 15.0])
            .at(240.0 + 6.0 * p, 8.0)
            .op(p);
        text.text = Some(if !fixed && k < 3 { "E" } else { "S" }.into());
        text.auth = a.0;
        text.emot = m.0;
        vec![
            bars.at(225.0, 9.0 + fall),
            row("count", [246.0, 8.0, 14.0, 15.0])
                .at(240.0 + 6.0 * p, 8.0)
                .op(p)
                .spring(-6.0 * (1.0 - p), 0.0)
                .mot(m)
                .auth(a),
            text,
            last.at(266.0, 10.0 + fall),
        ]
    });
    let count = t.nodes.get_mut("count").unwrap();
    count.enter = Some(Pose {
        opacity: Some(0.0),
        x: Some(-6.0),
        ..Pose::default()
    });
    t.nodes.get_mut("text").unwrap().parent = Some("count".into());
    t.seal();
    t
}

#[test]
fn the_bug_25_shape_fails_bystander_on_the_bars_and_the_last_box() {
    let sc = scenario("");
    let t = bug_25(false);
    let r = check(&sc, &t);
    let lines = show(&r, &t);
    assert_eq!(status(&r, CheckId::Bystander), Status::Fail, "{lines}");
    assert!(fails_on(&r, CheckId::Bystander, "bars", "y"), "{lines}");
    assert!(fails_on(&r, CheckId::Bystander, "last", "y"), "{lines}");
    // The count's authored entrance is no finding.
    assert!(
        r.results
            .iter()
            .flat_map(|c| &c.findings)
            .all(|f| f.key.as_deref() != Some("count")),
        "{lines}"
    );
}

#[test]
fn the_bug_25_fix_with_its_authored_enter_passes() {
    let sc = scenario("");
    let t = bug_25(true);
    let r = check(&sc, &t);
    assert!(r.ok(), "{}", show(&r, &t));
    assert_eq!(status(&r, CheckId::Vanish), Status::Pass);
}

// --- an authored enter

/// `enter { opacity: 0; x: -6 }` mounted after boot: its first frame
/// already one frame into its springs (as the driver draws it: opacity
/// 0.14, x −4.44 on focus-off), sliding 6 px right while it fades in.
fn entering(pose_played: bool) -> RunTrace {
    let mut t = shape(12, |k| {
        let mut v = vec![row("a", [10.0, 10.0, 10.0, 10.0])];
        if k >= 1 {
            let p = if pose_played {
                ease(0.14, 1.0, k - 1, 9)
            } else {
                1.0
            };
            let (m, a) = if pose_played && k < 12 {
                (
                    Motions::ENTER | Motions::PROP_SPRING,
                    Axes::X | Axes::OPACITY,
                )
            } else {
                (Motions(0), Axes(0))
            };
            v.push(
                row("pill", [40.0, 10.0, 30.0, 10.0])
                    .at(40.0 - 6.0 * (1.0 - p), 10.0)
                    .spring(-6.0 * (1.0 - p), 0.0)
                    .op(p)
                    .mot(m)
                    .auth(a),
            );
        }
        v
    });
    t.nodes.get_mut("pill").unwrap().enter = Some(Pose {
        opacity: Some(0.0),
        x: Some(-6.0),
        ..Pose::default()
    });
    t.seal();
    t
}

#[test]
fn an_authored_enter_x_passes() {
    let sc = scenario("");
    let t = entering(true);
    let r = check(&sc, &t);
    assert!(r.ok(), "{}", show(&r, &t));
    for c in [
        CheckId::Bystander,
        CheckId::Envelope,
        CheckId::Teleport,
        CheckId::Vanish,
    ] {
        assert_eq!(status(&r, c), Status::Pass, "{c:?}");
    }
}

#[test]
fn an_enter_pose_skipped_is_a_pop_in() {
    let sc = scenario("");
    let t = entering(false);
    let r = check(&sc, &t);
    let lines = show(&r, &t);
    assert_eq!(status(&r, CheckId::Vanish), Status::Fail, "{lines}");
    let f = &r.failures(CheckId::Vanish)[0];
    assert!(f.msg.starts_with("pop-in"), "{f:?}");
    assert!(f.msg.contains("without playing its pose"), "{f:?}");
    assert_eq!(f.key.as_deref(), Some("pill"));
}

/// (stagger review) A `mark` that cuts an enter: the segment ends on the
/// pill's first frame, mid-enter, and the next runs to its rest. Its
/// first frame is not a pop-in measured against that frame (it is 100%
/// of the way to itself): the segment's end is its rest only when it is
/// at rest there. The pose skipped is still a pop-in with the cut.
#[test]
fn an_enter_a_mark_cuts_is_no_pop_in() {
    let sc = scenario("");
    let cut = |pose_played: bool| {
        let mut t = entering(pose_played);
        t.segments[1].e = 1;
        t.segments.push(Segment {
            name: "late".into(),
            line: 4,
            s: Some(1),
            e: 12,
            settled: true,
            hz: 60,
            ..Segment::default()
        });
        t.seal();
        t
    };
    let t = cut(true);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Vanish),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = cut(false);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.key.as_deref() == Some("pill") && f.msg.contains("without playing")),
        "{}",
        show(&r, &t)
    );
}

/// (evalfix) How the card over [`revealed`]'s row lets it show.
#[derive(Clone, Copy, PartialEq)]
enum Reveal {
    /// Its height springs from 40 to 260 (`SIZE_SPRING`).
    Grows,
    /// 260 tall throughout: the row shows at once.
    Tall,
    /// (evalfix review) 40 tall, with nothing moving it, until it snaps
    /// to 260 at tick 6.
    Snaps,
    /// (evalfix review) 260 tall, but the row's clip has no area at
    /// ticks 1 to 5 with nothing moving it (a clip fault), and is right
    /// from tick 6.
    Shut,
}

/// (evalfix) A row with `enter { opacity: 0; y: -8 }` mounts at tick 1
/// at y 180 in a card that clips it, its enter starting at `start`
/// opacity and easing to 1 over nine ticks. With `Grows`, the card's
/// height springs from 40 to 260, so the row is cut out by the clip
/// until the card is 197 tall at tick 6, when its enter is 92% done;
/// with `Tall`, the card is 260 tall throughout and the row shows at
/// once; with `Snaps` and `Shut` it first shows at tick 6, 91% in, as
/// a clip with no declared motion lets it.
fn revealed(how: Reveal, start: f32) -> RunTrace {
    let tall = [
        40.0, 51.0, 78.0, 110.0, 142.0, 172.0, 197.0, 217.0, 233.0, 245.0, 252.0, 258.0,
    ];
    let grows = how == Reveal::Grows;
    let mut t = shape(14, |k| {
        let h = match how {
            Reveal::Grows => tall.get(k as usize).copied().unwrap_or(260.0),
            Reveal::Snaps if k < 6 => 40.0,
            _ => 260.0,
        };
        let card = row("card", [0.0, 0.0, 300.0, h]).draws();
        let card = if grows && (1..12).contains(&k) {
            card.mot(Motions::SIZE_SPRING).auth(Axes::H)
        } else {
            card
        };
        let mut v = vec![card];
        if k >= 1 {
            let p = ease(0.0, 1.0, k - 1, 9);
            let op = start + (1.0 - start) * p;
            let dy = -8.0 * (1.0 - p);
            let m = if k < 11 {
                Motions::ENTER | Motions::PROP_SPRING | Motions::OPACITY_SPRING
            } else {
                Motions(0)
            };
            let mut late = row("late", [10.0, 180.0, 260.0, 30.0])
                .laid_at(10.0, 180.0)
                .at(10.0, 180.0 + dy)
                .spring(0.0, dy)
                .op(op)
                .mot(m)
                .auth(Axes::Y | Axes::OPACITY)
                .draws();
            late.clip = Some(if how == Reveal::Shut && k < 6 {
                [0.0, 0.0, 300.0, 0.0]
            } else {
                [0.0, 0.0, 300.0, h]
            });
            if 180.0 + dy >= h || (how == Reveal::Shut && k < 6) {
                late.hidden = Some("clipped".into());
            }
            v.push(late);
        }
        v
    });
    for f in &mut t.frames {
        f.sizes.insert(1, [300.0, 300.0]);
    }
    t.nodes.get_mut("card").unwrap().clips = true;
    let late = t.nodes.get_mut("late").unwrap();
    late.parent = Some("card".into());
    late.enter = Some(Pose {
        opacity: Some(0.0),
        y: Some(-8.0),
        ..Pose::default()
    });
    t.seal();
    t
}

/// The pop-in finding on `late`, which must be there.
fn late_pop_in(t: &RunTrace) -> Finding {
    let r = check(&scenario(""), t);
    r.failures(CheckId::Vanish)
        .into_iter()
        .find(|f| f.key.as_deref() == Some("late"))
        .cloned()
        .unwrap_or_else(|| panic!("{}", show(&r, t)))
}

#[test]
fn an_enter_a_moving_clip_uncovers_is_judged_where_it_starts() {
    let sc = scenario("");
    // Played from its pose while cut out, uncovered at 92%: no pop-in.
    let t = revealed(Reveal::Grows, 0.0);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Vanish),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    // Shown at once, already 90% of the way in: a pop-in where it shows.
    let f = late_pop_in(&revealed(Reveal::Tall, 0.9));
    assert!(f.msg.starts_with("pop-in: its first frame shown"), "{f:?}");
    assert_eq!(f.k, Some(1));
    // Cut out, but its enter started 90% of the way in: still a pop-in,
    // on the frame it mounted.
    let f = late_pop_in(&revealed(Reveal::Grows, 0.9));
    assert!(f.msg.contains("cut out by its clip"), "{f:?}");
    assert_eq!(f.k, Some(1));
}

/// (evalfix review) A clip that no declared motion moves does not choose
/// where an enter is judged: a card that snaps open, and a clip with no
/// area and nothing moving it, each show the row first at tick 6, 91% of
/// the way in, and that is a pop-in where it shows.
#[test]
fn an_enter_a_still_clip_lets_show_is_judged_where_it_shows() {
    for how in [Reveal::Snaps, Reveal::Shut] {
        let f = late_pop_in(&revealed(how, 0.0));
        assert!(
            f.msg
                .starts_with("pop-in: its first frame shown is at opacity 0.91"),
            "{f:?}"
        );
        assert_eq!(f.k, Some(6), "{f:?}");
    }
}

// --- envelope: a glide's overshoot

fn overshoot(share: f32) -> RunTrace {
    // 0 → 100 on x, past it by `share` of the way at tick 4, then back.
    shape(12, move |k| {
        let a = row("a", [0.0, 0.0, 20.0, 20.0]);
        if k == 0 {
            return vec![a];
        }
        let x = match k {
            1 => 30.0,
            2 => 70.0,
            3 => 100.0 + 80.0 * share,
            4 => 100.0 + 100.0 * share,
            5 => 100.0 + 60.0 * share,
            6 => 100.0 + 20.0 * share,
            _ => 100.0,
        };
        let m = if k < 10 { Motions::GLIDE } else { Motions(0) };
        vec![a.laid_at(100.0, 0.0).at(x, 0.0).mot(m)]
    })
}

#[test]
fn a_30_percent_spring_overshoot_passes() {
    let sc = scenario("");
    let t = overshoot(0.3);
    let r = check(&sc, &t);
    assert!(r.ok(), "{}", show(&r, &t));
    assert_eq!(status(&r, CheckId::Envelope), Status::Pass);
    assert_eq!(status(&r, CheckId::Teleport), Status::Pass);
}

#[test]
fn an_overshoot_past_the_tolerance_fails_envelope() {
    let sc = scenario("");
    let t = overshoot(0.4);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Envelope, "a", "x"),
        "{}",
        show(&r, &t)
    );
    // The scenario may give more.
    let sc = scenario("[tolerance]\novershoot = 0.45");
    assert_eq!(status(&check(&sc, &t), CheckId::Envelope), Status::Pass);
}

#[test]
fn authored_motion_is_out_of_the_envelope() {
    let sc = scenario("");
    let mut t = overshoot(0.8);
    for f in &mut t.frames {
        for r in &mut f.n {
            r.mot = Motions::PROP_SPRING.0;
            r.emot = r.mot;
            r.auth = Axes::X.0;
        }
    }
    t.seal();
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Envelope),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    // Keyframes are, whatever they author.
    for f in &mut t.frames {
        for r in &mut f.n {
            r.emot = Motions::KEYFRAMES.0;
            r.auth = 0;
        }
    }
    t.seal();
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Envelope),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

// --- reduced motion

/// Motion reduced: the mover snaps 0 → 100 in one frame, and a
/// bystander is drawn off its level for a frame.
fn reduced(bystander_moves: bool) -> RunTrace {
    let mut t = shape(3, move |k| {
        let a = row("a", [0.0, 0.0, 20.0, 20.0]);
        let b = row("b", [200.0, 5.0, 20.0, 20.0]);
        if k == 0 {
            return vec![a, b];
        }
        let by = if bystander_moves && k == 1 { 9.0 } else { 5.0 };
        vec![a.laid_at(100.0, 0.0).at(100.0, 0.0), b.at(200.0, by)]
    });
    t.segments[1].reduced_motion = true;
    t.seal();
    t
}

#[test]
fn a_reduced_motion_snap_passes_teleport() {
    let sc = scenario("");
    let t = reduced(false);
    let r = check(&sc, &t);
    assert!(r.ok(), "{}", show(&r, &t));
    assert_eq!(status(&r, CheckId::Teleport), Status::Pass);
    assert!(
        r.results.iter().all(|c| c.findings.is_empty()),
        "{}",
        show(&r, &t)
    );
}

#[test]
fn a_bystander_moved_under_reduced_motion_still_fails() {
    let sc = scenario("");
    let t = reduced(true);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    assert!(
        fails_on(&r, CheckId::Bystander, "b", "y"),
        "{}",
        show(&r, &t)
    );
    // A run reduced from the start skips twin outright; teleport holds
    // no jump there (eval-rules-5: it runs only to hold a scroll to its
    // input, `reduced_motion_scrolls_only_with_the_fingers`).
    let mut t = t;
    t.scenario.reduced_motion = true;
    for s in &mut t.segments {
        s.reduced_motion = true;
    }
    let r = check(&sc, &t);
    assert_eq!(status(&r, CheckId::Teleport), Status::Pass);
    assert!(matches!(status(&r, CheckId::Twin), Status::Skip(_)));
    assert_eq!(status(&r, CheckId::Bystander), Status::Fail);
}

/// (integration-r7) At scale 1.25 a button whose laid width never
/// changes is drawn 32 or 33 physical pixels wide as its laid `x` moves
/// (each edge snapped on its own, decisions.md wave3-pixels), recorded
/// to 1/64 as 25.594 and 26.406: 0.8125 apart, one pixel (0.8) and the
/// quantum. Not off its level; 34 pixels (27.2) is.
#[test]
fn a_length_one_physical_pixel_off_at_a_fractional_scale_is_no_bystander() {
    let sc = scenario("screen = { width = 480, height = 30, scale = 1.25 }");
    let run = |wide: f32| {
        let mut t = shape(4, move |k| {
            let w = if k == 2 { wide } else { 25.59375 };
            let mut b = row("button", [100.0, 4.0, w, 22.0]).draws();
            b.laid = [100.0, 4.0, 26.0, 22.0];
            vec![b]
        });
        t.scenario.scale = 1.25;
        for f in &mut t.frames {
            f.scale = 1.25;
        }
        t.seal();
        t
    };
    let t = run(26.40625);
    let r = check(&sc, &t);
    assert!(
        !fails_on(&r, CheckId::Bystander, "button", "w"),
        "{}",
        show(&r, &t)
    );
    let t = run(27.1875);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Bystander, "button", "w"),
        "{}",
        show(&r, &t)
    );
}

// --- teleport

#[test]
fn a_glide_that_jumps_fails_teleport() {
    let sc = scenario("");
    let t = shape(6, |k| {
        let a = row("a", [0.0, 0.0, 20.0, 20.0]);
        match k {
            0 => vec![a],
            1 => vec![a.laid_at(100.0, 0.0).at(5.0, 0.0).mot(Motions::GLIDE)],
            2 => vec![a.laid_at(100.0, 0.0).at(95.0, 0.0).mot(Motions::GLIDE)],
            _ => vec![a.laid_at(100.0, 0.0).at(100.0, 0.0)],
        }
    });
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "a", "x"),
        "{}",
        show(&r, &t)
    );
    let f = &r.failures(CheckId::Teleport)[0];
    assert_eq!(f.k, Some(2));
    assert!(f.msg.contains("jumped 90.0 px"), "{f:?}");
}

/// (evalfix) How [`offset_out_and_back`] goes wrong, or not.
#[derive(Clone, Copy, PartialEq)]
enum OutAndBack {
    /// Sprung out and back, as the probe reports it.
    Sprung,
    /// The way out cut short by a snap.
    Snap,
    /// (evalfix review) Drawn 300 px off its parts for one frame while
    /// its spring is in flight.
    Stray,
}

/// (evalfix) A card's `x:` springs out to 240 and logic's own timer
/// sends it back to 0 within one segment, its child carried along. It
/// starts and rests at 0 and `x:` lays nothing out, so its way is the
/// places its written offset put it while the spring was in flight:
/// steps of up to 48 px are a spring's, not jumps. Its parts are the
/// probe's: written 240 then 0, the spring's part from it, the dot
/// inheriting the card's offset with its spring in flight. `Snap` cuts
/// the way out short: from 42 px it lands on 240 in one frame, no spring
/// left, which is still a jump of 198 px, over 0.75 of the 240 it
/// travels. `Stray` draws both 300 px further at tick 5 than their parts
/// put them, a jump no spring of theirs makes. The bar is 2000 px wide.
fn offset_out_and_back(how: OutAndBack) -> RunTrace {
    let out = [
        0.0, 42.0, 90.0, 134.0, 171.0, 200.0, 220.0, 232.0, 238.0, 240.0,
    ];
    let back = [198.0, 150.0, 106.0, 68.0, 38.0, 16.0, 4.0, 0.0];
    let snap = how == OutAndBack::Snap;
    let mut t = shape(22, |k| {
        let card = row("card", [0.0, 0.0, 80.0, 40.0]).laid_at(0.0, 0.0);
        let dot = row("dot", [6.0, 6.0, 12.0, 12.0]).laid_at(6.0, 6.0);
        let (x, written) = match k as usize {
            k @ 1..=9 => (if snap && k >= 2 { 240.0 } else { out[k] }, 240.0),
            10 => (240.0, 240.0),
            k @ 11..=17 => (back[k - 11], 0.0),
            _ => (0.0, 0.0),
        };
        let spring = x - written;
        let moving = spring != 0.0 || (snap && k == 2);
        let (m, a) = if moving {
            (Motions::PROP_SPRING, Axes::X)
        } else {
            (Motions(0), Axes(0))
        };
        let off = if how == OutAndBack::Stray && k == 5 {
            300.0
        } else {
            0.0
        };
        // Carried: its motion and authored axes are its card's, and so
        // is its offset, the spring's part of it in flight.
        let mut d = dot.at(6.0 + x + off, 6.0);
        d.emot = m.0;
        d.auth = a.0;
        d.inherited = [x, 0.0];
        d.flight = [spring, 0.0];
        let mut c = card.at(x + off, 0.0).spring(spring, 0.0).mot(m).auth(a);
        c.written = [written, 0.0];
        vec![c, d]
    });
    // Wide enough to show it wherever it is drawn.
    for f in &mut t.frames {
        f.sizes.insert(1, [2000.0, 60.0]);
    }
    t.nodes.get_mut("dot").unwrap().parent = Some("card".into());
    t.seal();
    t
}

#[test]
fn an_offset_sprung_out_and_back_by_logic_travels_its_excursion() {
    let sc = scenario("");
    let t = offset_out_and_back(OutAndBack::Sprung);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = offset_out_and_back(OutAndBack::Snap);
    let r = check(&sc, &t);
    for key in ["card", "dot"] {
        assert!(
            fails_on(&r, CheckId::Teleport, key, "x"),
            "{key}: {}",
            show(&r, &t)
        );
    }
    let f = &r.failures(CheckId::Teleport)[0];
    assert_eq!(f.k, Some(2), "{f:?}");
    assert!(f.msg.contains("jumped 198.0 px"), "{f:?}");
}

/// (evalfix review) A frame drawn off its parts while its spring is in
/// flight does not pay for its own jump: the places its written offsets
/// put it are read from the probe's parts, not the drawn box, so a stray
/// 300 px paint jump (329 px in one tick, against 0.75 of the 240 px
/// excursion) still fails, on the card and on the dot it carries.
#[test]
fn a_stray_jump_under_an_offset_spring_is_still_a_jump() {
    let sc = scenario("");
    let t = offset_out_and_back(OutAndBack::Stray);
    let r = check(&sc, &t);
    for key in ["card", "dot"] {
        let f = r
            .failures(CheckId::Teleport)
            .into_iter()
            .find(|f| f.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("{key}: {}", show(&r, &t)));
        assert_eq!(f.k, Some(5), "{f:?}");
        assert!(f.msg.contains("jumped 329.0 px"), "{f:?}");
    }
}

/// (evalfix review) An offset that snaps out to 240 (no transition) and
/// is then sprung back home by logic's own timer: the spring starts where
/// the snap left it (its parts' place on the frame before it is in
/// flight), so its 42 to 48 px steps home are on its way. The snap out,
/// with no motion, is noted, not failed; the same snap made under motion
/// still jumps its whole 240 px.
fn snapped_out_sprung_back(snap_moves: bool) -> RunTrace {
    let back = [198.0, 150.0, 106.0, 68.0, 38.0, 16.0, 4.0, 0.0];
    shape(12, |k| {
        let card = row("card", [0.0, 0.0, 80.0, 40.0]).laid_at(0.0, 0.0);
        let (x, written) = match k as usize {
            1 => (240.0, 240.0),
            k @ 2..=9 => (back[k - 2], 0.0),
            _ => (0.0, 0.0),
        };
        let spring = x - written;
        let (m, a) = if spring != 0.0 || (snap_moves && k == 1) {
            (Motions::PROP_SPRING, Axes::X)
        } else {
            (Motions(0), Axes(0))
        };
        let mut c = card.at(x, 0.0).spring(spring, 0.0).mot(m).auth(a);
        c.written = [written, 0.0];
        vec![c]
    })
}

#[test]
fn an_offset_snapped_out_springs_back_from_where_it_was() {
    let sc = scenario("");
    let t = snapped_out_sprung_back(false);
    let r = check(&sc, &t);
    assert!(r.failures(CheckId::Teleport).is_empty(), "{}", show(&r, &t));
    let t = snapped_out_sprung_back(true);
    let r = check(&sc, &t);
    let f = r
        .failures(CheckId::Teleport)
        .into_iter()
        .find(|f| f.key.as_deref() == Some("card"))
        .unwrap_or_else(|| panic!("{}", show(&r, &t)));
    assert_eq!(f.k, Some(1), "{f:?}");
    assert!(f.msg.contains("jumped 240.0 px"), "{f:?}");
}

#[test]
fn a_drag_released_far_from_home_glides_back_without_teleport() {
    // Dragged 90 px away and released: no net travel over the segment,
    // the glide closes its 90 px offset in a few fast ticks. A tick that
    // closes all of what was left in one go still fails.
    let sc = scenario("");
    let glide = |x: f32, left: f32| {
        let mut r = row("a", [0.0, 0.0, 20.0, 20.0])
            .laid_at(0.0, 0.0)
            .at(x, 0.0)
            .mot(Motions::GLIDE);
        r.glide = [left, 0.0];
        r
    };
    let path = [0.0, 30.0, 60.0, 90.0, 72.0, 35.0, 11.0, 0.0];
    let t = shape(9, |k| match path.get(k as usize) {
        Some(x) if k > 0 && k < 8 => vec![glide(*x, *x)],
        _ => vec![row("a", [0.0, 0.0, 20.0, 20.0])],
    });
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let path = [0.0, 30.0, 60.0, 90.0, 0.5, 0.2, 0.1, 0.0];
    let t = shape(9, |k| match path.get(k as usize) {
        Some(x) if k > 0 && k < 8 => vec![glide(*x, *x)],
        _ => vec![row("a", [0.0, 0.0, 20.0, 20.0])],
    });
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "a", "x"),
        "{}",
        show(&r, &t)
    );
}

/// A node carried by a gliding ancestor that also sits at a written
/// `x: 100`: what it has left to go is the glide in flight, not the
/// ancestor's resting offset, and a jump of 70 px in one tick fails
/// (0.75 of the 104 px inherited would have let it through).
#[test]
fn a_static_ancestor_offset_is_not_glide_left_to_go() {
    let sc = scenario("");
    let carried = |x: f32, flight: f32| {
        let mut r = row("a", [0.0, 0.0, 20.0, 20.0])
            .laid_at(100.0, 0.0)
            .at(x, 0.0);
        r.emot = Motions::GLIDE.0;
        r.inherited = [100.0 + flight, 0.0];
        r.flight = [flight, 0.0];
        r
    };
    let t = shape(6, |k| match k {
        0 => vec![
            row("a", [0.0, 0.0, 20.0, 20.0])
                .laid_at(100.0, 0.0)
                .at(100.0, 0.0),
        ],
        1 => vec![carried(104.0, 4.0)],
        2 => vec![carried(34.0, 2.0)],
        3 => vec![carried(66.0, 1.0)],
        4 => vec![carried(98.0, 0.5)],
        _ => vec![
            row("a", [0.0, 0.0, 20.0, 20.0])
                .laid_at(100.0, 0.0)
                .at(100.0, 0.0),
        ],
    });
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "a", "x"),
        "{}",
        show(&r, &t)
    );
    assert_eq!(r.failures(CheckId::Teleport)[0].k, Some(2));
}

#[test]
fn a_layout_jump_with_no_motion_is_noted_not_failed() {
    let sc = scenario("");
    let t = shape(2, |k| {
        let a = row("a", [0.0, 0.0, 20.0, 20.0]);
        if k == 0 {
            vec![a]
        } else {
            vec![a.laid_at(100.0, 0.0).at(100.0, 0.0)]
        }
    });
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let tp = r.results.iter().find(|c| c.check == "teleport").unwrap();
    assert_eq!(tp.findings.len(), 1);
    assert_eq!(tp.findings[0].sev, Sev::Info);
    assert!(tp.findings[0].msg.starts_with("jump"));
}

#[test]
fn a_size_layout_snaps_under_a_glide_is_noted_not_failed() {
    // A late text's estimate corrected: its box widens 41 px with its
    // layout while it glides a pixel on y. The glide moves it, the width
    // is layout's: noted. A size spring on it would make it a failure.
    let sc = scenario("");
    let make = |m: Motions| {
        shape(4, move |k| {
            let a = row("a", [0.0, 10.0, 58.0, 16.0]);
            match k {
                0 | 1 => vec![a],
                2 => vec![a.laid_at(0.0, 9.0).at(0.0, 9.7).mot(m)],
                _ => vec![a.laid_at(0.0, 9.0).at(0.0, 9.0)],
            }
            .into_iter()
            .map(|mut r| {
                if k >= 2 {
                    r.visual[2] = 99.0;
                    r.drawn[2] = 99.0;
                    r.laid[2] = 99.0;
                }
                r
            })
            .collect()
        })
    };
    let t = make(Motions::GLIDE);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let tp = r.results.iter().find(|c| c.check == "teleport").unwrap();
    assert!(
        tp.findings
            .iter()
            .any(|f| f.sev == Sev::Info && f.msg.starts_with("jump")),
        "{}",
        show(&r, &t)
    );
    let t = make(Motions::GLIDE | Motions::SIZE_SPRING);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "a", "w"),
        "{}",
        show(&r, &t)
    );
}

#[test]
fn keyframes_on_x_alone_do_not_make_a_width_snap_a_jump() {
    // A `play` shaking it on x while its late text's width lands: the
    // width is layout's (noted). Keyframes on w size it: a failure.
    let sc = scenario("");
    let make = |a: Axes| {
        shape(4, move |k| {
            let r = row("a", [0.0, 10.0, 58.0, 16.0]);
            let mut r = match k {
                0 | 1 => r,
                2 => r.at(3.0, 10.0).mot(Motions::KEYFRAMES).auth(a),
                _ => r,
            };
            if k >= 2 {
                r.visual[2] = 99.0;
                r.drawn[2] = 99.0;
                r.laid[2] = 99.0;
            }
            vec![r]
        })
    };
    let t = make(Axes::X);
    let r = check(&sc, &t);
    assert!(
        !fails_on(&r, CheckId::Teleport, "a", "w"),
        "{}",
        show(&r, &t)
    );
    let t = make(Axes::X | Axes::W);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "a", "w"),
        "{}",
        show(&r, &t)
    );
}

#[test]
fn a_drag_released_glides_back_from_where_the_drag_left_it() {
    // Lifted 90 px by a drag (LIFT), released: the first glide frame
    // closes 35 of the 90 px it was left, within 0.75 of it.
    let sc = scenario("");
    // The drag's offset is reported as its glide part (as the probe
    // does: m.jelly.144 k52, LIFT with glide 94.5).
    let lifted = |x: f32| {
        let mut r = row("a", [0.0, 0.0, 20.0, 20.0])
            .laid_at(0.0, 0.0)
            .at(x, 0.0)
            .mot(Motions::LIFT);
        r.glide = [x, 0.0];
        r
    };
    let glide = |x: f32| {
        let mut r = row("a", [0.0, 0.0, 20.0, 20.0])
            .laid_at(0.0, 0.0)
            .at(x, 0.0)
            .mot(Motions::GLIDE);
        r.glide = [x, 0.0];
        r
    };
    let t = shape(9, |k| match k {
        1..=3 => vec![lifted(30.0 * k as f32)],
        4 => vec![glide(55.0)],
        5 => vec![glide(25.0)],
        6 => vec![glide(8.0)],
        _ => vec![row("a", [0.0, 0.0, 20.0, 20.0])],
    });
    let r = check(&sc, &t);
    assert!(
        !fails_on(&r, CheckId::Teleport, "a", "x"),
        "{}",
        show(&r, &t)
    );
}

#[test]
fn a_glide_retargeted_from_its_layout_not_where_it_was_drawn_fails() {
    // Gliding 0 → 40; at tick 3 its layout moves to 30 and the drawn box
    // jumps with it instead of starting where it was.
    let sc = scenario("");
    let t = shape(10, |k| {
        let a = row("a", [0.0, 0.0, 20.0, 20.0]);
        let g = Motions::GLIDE;
        match k {
            0 => vec![a],
            1 => vec![a.laid_at(40.0, 0.0).at(10.0, 0.0).mot(g)],
            2 => vec![a.laid_at(40.0, 0.0).at(18.0, 0.0).mot(g)],
            3 => vec![a.laid_at(30.0, 0.0).at(8.0, 0.0).mot(g)],
            4 => vec![a.laid_at(30.0, 0.0).at(16.0, 0.0).mot(g)],
            5 => vec![a.laid_at(30.0, 0.0).at(24.0, 0.0).mot(g)],
            _ => vec![a.laid_at(30.0, 0.0).at(30.0, 0.0)],
        }
    });
    let r = check(&sc, &t);
    let lines = show(&r, &t);
    let f = r.failures(CheckId::Teleport);
    assert_eq!(f.len(), 1, "{lines}");
    assert!(f[0].msg.starts_with("retarget"), "{lines}");
    assert_eq!(f[0].k, Some(3));
    // Started where it was drawn, it passes.
    let t = shape(10, |k| {
        let a = row("a", [0.0, 0.0, 20.0, 20.0]);
        let g = Motions::GLIDE;
        match k {
            0 => vec![a],
            1 => vec![a.laid_at(40.0, 0.0).at(10.0, 0.0).mot(g)],
            2 => vec![a.laid_at(40.0, 0.0).at(18.0, 0.0).mot(g)],
            3 => vec![a.laid_at(30.0, 0.0).at(22.0, 0.0).mot(g)],
            4 => vec![a.laid_at(30.0, 0.0).at(26.0, 0.0).mot(g)],
            5 => vec![a.laid_at(30.0, 0.0).at(29.0, 0.0).mot(g)],
            _ => vec![a.laid_at(30.0, 0.0).at(30.0, 0.0)],
        }
    });
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

/// (eval-coverage) A node that enters in the segment travels from where it
/// first shows: an enter pose sliding 89 px in on a spring, 46 px in its
/// largest step, passes as the same slide of a node already there does;
/// one that shows at its pose and jumps the whole way home in one tick
/// still fails.
#[test]
fn an_enter_pose_slide_is_held_as_a_slide_of_a_node_already_there() {
    let sc = scenario("");
    let slide = |xs: [f32; 4]| {
        shape(8, move |k| {
            let anchor = row("anchor", [0.0, 0.0, 10.0, 10.0]);
            let a = row("a", [8.0, 4.0, 220.0, 20.0]);
            let m = Motions(Motions::PROP_SPRING.0 | Motions::ENTER.0);
            match k {
                0 => vec![anchor],
                1..=4 => vec![anchor, a.at(xs[k as usize - 1], 4.0).mot(m).auth(Axes::X)],
                _ => vec![anchor, a],
            }
        })
    };
    let t = slide([97.0, 51.0, 21.0, 8.0]);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = slide([97.0, 97.0, 8.0, 8.0]);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "a", "x"),
        "{}",
        show(&r, &t)
    );
}

/// (eval-coverage) A node gliding across while a sibling's size spring
/// lays it out anew down each frame follows its layout down, as the
/// spring's other neighbours do: no glide of its own was retargeted on y.
/// The same follow with a glide in flight on y is a retarget.
#[test]
fn a_glide_across_under_a_size_spring_follows_its_layout_down() {
    let sc = scenario("");
    let go = |gy: f32| {
        shape(8, move |k| {
            let banner = row("banner", [0.0, 0.0, 120.0, 2.0]);
            let a = row("a", [133.0, 4.0, 50.0, 10.0]);
            let ys = [4.0f32, 7.0, 12.0, 15.0, 16.0];
            let xs = [133.0f32, 130.0, 127.0, 124.0, 123.0];
            let i = (k as usize).min(4);
            let mut b = banner;
            b.drawn[3] = 2.0 + (ys[i] - 4.0);
            b.visual[3] = b.drawn[3];
            b.laid[3] = b.drawn[3];
            if k == 0 {
                return vec![b, a];
            }
            let b = b.mot(Motions::SIZE_SPRING).auth(Axes::H);
            let mut a = a.laid_at(123.0, ys[i]).at(xs[i], ys[i]);
            if k < 4 {
                a = a.mot(Motions::GLIDE);
                a.glide = [xs[i] - 123.0, if k < 3 { gy } else { 0.0 }];
            }
            vec![b, a]
        })
    };
    let t = go(0.0);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = go(4.0);
    let r = check(&sc, &t);
    let f = r.failures(CheckId::Teleport);
    assert!(
        f.iter()
            .any(|f| f.msg.starts_with("retarget") && f.axis.as_deref() == Some("y")),
        "{}",
        show(&r, &t)
    );
}

/// (eval-coverage-4) A box gliding the last of its glide on x while the
/// exit before it in its row folds its slot (an exit's width spring)
/// follows the folding sibling's far edge left, as the size spring's
/// other neighbours do: its glide was not retargeted. The same box
/// jumping 16 px of its own within its gap, the sibling's edge still, is
/// a retarget.
#[test]
fn a_glide_ending_while_the_slot_before_it_folds_is_no_retarget() {
    let sc = scenario("");
    let build = |folds: bool| {
        let mut t = shape(8, move |k| {
            let strip = row("strip", [0.0, 0.0, 300.0, 30.0]);
            let ws = [40.0f32, 32.0, 24.0, 16.0, 8.0, 0.0];
            let i = (k as usize).min(5);
            let w = if folds { ws[i] } else { 40.0 };
            let mut a = row("a", [10.0, 5.0, w, 20.0]);
            if k > 0 {
                a = a.mot(Motions::SIZE_SPRING | Motions::EXIT).auth(Axes::W);
            }
            let lx = if folds {
                10.0 + w + 2.0
            } else if k >= 3 {
                36.0
            } else {
                52.0
            };
            let gs = [0.0f32, -2.0, -1.5, -1.0, -0.5, 0.0];
            let g = gs[i];
            let mut b = row("b", [lx, 5.0, 60.0, 20.0]).at(lx + g, 5.0);
            if (1..5).contains(&k) {
                b = b.mot(Motions::GLIDE);
                b.glide = [g, 0.0];
            }
            vec![strip, a, b]
        });
        for key in ["a", "b"] {
            t.nodes.get_mut(key).unwrap().parent = Some("strip".into());
        }
        t.seal();
        t
    };
    let t = build(true);
    let r = check(&sc, &t);
    assert!(
        !r.failures(CheckId::Teleport)
            .iter()
            .any(|f| f.msg.starts_with("retarget")),
        "{}",
        show(&r, &t)
    );
    let t = build(false);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Teleport)
            .iter()
            .any(|f| f.key.as_deref() == Some("b") && f.msg.starts_with("retarget")),
        "{}",
        show(&r, &t)
    );
}

/// (integration-r7) Only a slot that sizes before a node carries it: the
/// same box gliding the last of its glide behind a sibling that slides
/// left with it at its own width (the whole row carried by a size spring
/// in another part of the surface, a sidebar's) moved with its layout,
/// its glide in flight on that axis: a retarget, as eval-coverage held.
#[test]
fn a_glide_behind_a_sibling_that_does_not_size_is_held() {
    let sc = scenario("");
    let mut t = shape(8, move |k| {
        let strip = row("strip", [0.0, 0.0, 300.0, 30.0]);
        let i = (k as usize).min(5);
        let ax = [10.0f32, 2.0, -6.0, -14.0, -22.0, -30.0][i];
        let a = row("a", [ax, 5.0, 40.0, 20.0]).laid_at(ax, 5.0);
        let lx = ax + 42.0;
        let gs = [0.0f32, -2.0, -1.5, -1.0, -0.5, 0.0];
        let g = gs[i];
        let mut b = row("b", [lx, 5.0, 60.0, 20.0]).at(lx + g, 5.0);
        if (1..5).contains(&k) {
            b = b.mot(Motions::GLIDE);
            b.glide = [g, 0.0];
        }
        let hs = [40.0f32, 48.0, 56.0, 64.0, 72.0, 80.0];
        let mut side = row("side", [0.0, 40.0, 100.0, hs[i]]);
        if k > 0 {
            side = side.mot(Motions::SIZE_SPRING).auth(Axes::H);
        }
        vec![strip, a, b, side]
    });
    for key in ["a", "b"] {
        t.nodes.get_mut(key).unwrap().parent = Some("strip".into());
    }
    t.seal();
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Teleport)
            .iter()
            .any(|f| f.key.as_deref() == Some("b") && f.msg.starts_with("retarget")),
        "{}",
        show(&r, &t)
    );
}

// --- vanish

fn blink(gone: impl Fn(u32) -> bool, m: Motions) -> RunTrace {
    shape(6, move |k| {
        let a = row("a", [10.0, 10.0, 10.0, 10.0]);
        if gone(k) {
            vec![a.op(0.0).mot(m)]
        } else {
            vec![a.mot(if k == 0 { Motions(0) } else { m })]
        }
    })
}

#[test]
fn a_node_gone_for_a_frame_and_back_vanishes() {
    let sc = scenario("");
    let t = blink(|k| k == 2, Motions(0));
    let r = check(&sc, &t);
    let f = r.failures(CheckId::Vanish);
    assert_eq!(f.len(), 1, "{}", show(&r, &t));
    assert!(f[0].msg.starts_with("vanish"));
    assert_eq!(f[0].k, Some(2));
    // Taken out by its exit and put back by its enter, it does not.
    let t = blink(|k| k == 2, Motions::EXIT);
    assert_eq!(status(&check(&sc, &t), CheckId::Vanish), Status::Pass);
    // (eval-rules-3) Away for longer than three ticks and back before
    // its segment's rest, with no step bringing it back, it vanishes as
    // surely (set E's module swap: seven frames).
    let t = blink(|k| (2..=5).contains(&k), Motions(0));
    let r = check(&sc, &t);
    let f = r.failures(CheckId::Vanish);
    assert!(
        f.iter()
            .any(|f| f.msg.starts_with("vanish: gone for 4") && f.k == Some(2)),
        "{}",
        show(&r, &t)
    );
    // Taken out by an exit and brought back by an enter over that time,
    // it does not.
    let t = blink(|k| (2..=5).contains(&k), Motions::EXIT);
    assert_eq!(status(&check(&sc, &t), CheckId::Vanish), Status::Pass);
}

/// (eval-rules-3) Gone for longer than three ticks and back only after
/// its segment's rest, or brought back by a step, a node did not blink:
/// a later change put it back.
#[test]
fn a_node_back_after_its_segments_rest_or_by_a_step_does_not_vanish() {
    let sc = scenario("");
    let mut t = blink(|k| (2..=5).contains(&k), Motions(0));
    // The segment rests at tick 4; tick 6 is the next one's.
    t.segments[1].e = 4;
    t.segments.push(Segment {
        name: "next".into(),
        line: 4,
        s: Some(5),
        e: 6,
        settled: true,
        hz: 60,
        ..Segment::default()
    });
    t.seal();
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Vanish),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

#[test]
fn a_node_shown_for_one_frame_flashes() {
    let sc = scenario("");
    let t = blink(|k| k != 3, Motions(0));
    let r = check(&sc, &t);
    let f = r.failures(CheckId::Vanish);
    assert!(
        f.iter()
            .any(|f| f.msg.starts_with("flash") && f.k == Some(3)),
        "{}",
        show(&r, &t)
    );
    let t = blink(|k| k != 3, Motions::KEYFRAMES);
    assert_eq!(status(&check(&sc, &t), CheckId::Vanish), Status::Pass);
}

#[test]
fn a_damaged_frame_that_drew_nothing_is_blank() {
    let sc = scenario("");
    let mut t = shape(3, |_| vec![row("a", [10.0, 10.0, 10.0, 10.0]).draws()]);
    t.frames[2].cost.get_mut(&1).unwrap().items = 0;
    let r = check(&sc, &t);
    let f = r.failures(CheckId::Vanish);
    assert!(
        f.iter()
            .any(|f| f.msg.starts_with("blank") && f.k == Some(2)),
        "{}",
        show(&r, &t)
    );
}

/// (eval-rules-3) Set E's toast stack: a panel's first frame holds a
/// bare `col` (it paints nothing) and in it a toast at its pose's
/// `opacity: 0`. The frame draws no item, and nothing in it that draws
/// shows: not a blank frame. A container that draws a fill there is.
#[test]
fn a_frame_showing_only_what_draws_nothing_is_not_blank() {
    let sc = scenario("");
    let build = |col_draws: bool| {
        let mut t = shape(3, |k| {
            let root = row("root", [0.0, 0.0, 300.0, 30.0]);
            let col = row("col", [0.0, 0.0, 200.0, 30.0]);
            let col = if col_draws { col.draws() } else { col };
            let toast = row("toast", [0.0, 0.0, 200.0, 30.0]).draws();
            if k == 1 {
                let mut t = toast.op(0.0).mot(Motions::ENTER);
                t.hidden = Some("opacity0".into());
                vec![root, col, t]
            } else {
                vec![root, col, toast]
            }
        });
        t.surfaces = vec![SurfaceInfo {
            id: 1,
            root: "root".into(),
            ..Default::default()
        }];
        t.nodes.get_mut("col").unwrap().parent = Some("root".into());
        t.nodes.get_mut("toast").unwrap().parent = Some("col".into());
        t.frames[1].cost.get_mut(&1).unwrap().items = 0;
        t.seal();
        t
    };
    let t = build(false);
    let r = check(&sc, &t);
    assert!(
        !r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("blank")),
        "{}",
        show(&r, &t)
    );
    let t = build(true);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("blank on surface 1") && f.k == Some(1)),
        "{}",
        show(&r, &t)
    );
}

// --- twin

#[test]
fn twin_compares_each_rest_with_the_reduced_run() {
    let sc = scenario("");
    let t = bug_24(true);
    let mut twin = shape(1, |k| {
        let b = row("bars", [225.0, 9.0, 15.0, 12.0]);
        if k == 0 {
            vec![b]
        } else {
            vec![b.laid_at(211.0, 9.0).at(211.0, 9.0)]
        }
    });
    twin.segments[1].e = 1;
    twin.scenario.reduced_motion = true;
    let r = checks::evaluate(&sc, &t, Some(&twin), None, None);
    assert_eq!(status(&r, CheckId::Twin), Status::Pass, "{}", show(&r, &t));
    // A run that rests with an offset stuck on it does not match.
    let mut stuck = t.clone();
    stuck.frames.last_mut().unwrap().n[0].visual[0] = 214.0;
    stuck.seal();
    let r = checks::evaluate(&sc, &stuck, Some(&twin), None, None);
    assert!(
        fails_on(&r, CheckId::Twin, "bars", "x"),
        "{}",
        show(&r, &stuck)
    );
    // Nor one that rests with a node the reduced run does not show.
    let mut extra = t.clone();
    extra
        .frames
        .last_mut()
        .unwrap()
        .n
        .push(row("ghost", [0.0, 0.0, 5.0, 5.0]));
    extra.seal();
    let r = checks::evaluate(&sc, &extra, Some(&twin), None, None);
    let f = r.failures(CheckId::Twin);
    assert!(
        f.iter().any(|f| f.key.as_deref() == Some("ghost")),
        "{}",
        show(&r, &extra)
    );
    // A tilt held toward the pointer at rest is the run's alone: reduced
    // motion turns lean off by design (effects/lean.rs), so a leaning
    // node is left out; the same box without LEAN is a difference.
    let mut lean = t.clone();
    if let Some(last) = lean.frames.last_mut() {
        last.n[0].visual[2] = 18.0;
        last.n[0].mot = Motions::LEAN.0;
        last.n[0].emot = Motions::LEAN.0;
    }
    lean.seal();
    let r = checks::evaluate(&sc, &lean, Some(&twin), None, None);
    assert_eq!(
        status(&r, CheckId::Twin),
        Status::Pass,
        "{}",
        show(&r, &lean)
    );
    let mut wide = lean.clone();
    if let Some(last) = wide.frames.last_mut() {
        last.n[0].mot = 0;
        last.n[0].emot = 0;
    }
    wide.seal();
    let r = checks::evaluate(&sc, &wide, Some(&twin), None, None);
    assert!(
        fails_on(&r, CheckId::Twin, "bars", "w"),
        "{}",
        show(&r, &wide)
    );
}

// --- determinism

#[test]
fn determinism_compares_digests_and_names_the_first_tick_apart() {
    let sc = scenario("");
    let a = bug_24(true);
    let r = checks::evaluate(&sc, &a, None, Some(&a.clone()), None);
    assert_eq!(status(&r, CheckId::Determinism), Status::Pass);
    let mut b = a.clone();
    b.frames[5].n[0].visual[0] += 0.25;
    b.seal();
    assert_ne!(a.digest, b.digest);
    let r = checks::evaluate(&sc, &a, None, Some(&b), None);
    assert_eq!(status(&r, CheckId::Determinism), Status::Fail);
    assert_eq!(r.failures(CheckId::Determinism)[0].k, Some(5));
    // One run: said, not passed.
    assert!(matches!(
        status(&check(&sc, &a), CheckId::Determinism),
        Status::Skip(_)
    ));
}

// --- budget

#[test]
fn budget_holds_each_frame_to_its_limits() {
    let t = bug_24(true);
    let sc = scenario("[budget]\nitems = 4\ndamage_px = 10000");
    assert_eq!(status(&check(&sc, &t), CheckId::Budget), Status::Pass);
    let sc = scenario("[budget]\ndamage_px = 1000");
    let r = check(&sc, &t);
    let f = r.failures(CheckId::Budget);
    assert_eq!(f.len(), 1, "{}", show(&r, &t));
    assert_eq!((f[0].k, f[0].axis.as_deref()), (Some(0), Some("damage_px")));
    assert!(matches!(
        status(&check(&scenario(""), &t), CheckId::Budget),
        Status::Skip(_)
    ));
}

// --- reference

#[test]
fn a_run_matching_a_bad_reference_fails_and_one_leaving_a_good_one_is_changed() {
    use strand_eval::recording::{Recording, encode};
    use strand_eval::refs::{Block, Meta, Refs, Verdict};
    let sc = scenario("");
    let bad = bug_24(false);
    let good = bug_24(true);
    let block = |t: &RunTrace, verdict: Verdict| {
        let meta = Meta {
            verdict,
            note: "the bars drop",
            date: "2026-10-17",
            rev: "abc123",
            approver: "test",
            scenario: "",
        };
        Block::new(&sc.id, &meta, encode(&Recording::from_trace(t)))
    };
    let refs = |good: Option<Block>, bad: Vec<Block>| Refs {
        good,
        bad,
        ..Refs::default()
    };
    // Bad: the run that reproduces it fails; another does not.
    let rf = refs(None, vec![block(&bad, Verdict::Bad)]);
    let r = checks::evaluate(&sc, &bad, None, None, Some(&rf));
    assert_eq!(status(&r, CheckId::Reference), Status::Fail);
    let r = checks::evaluate(&sc, &good, None, None, Some(&rf));
    assert!(
        matches!(status(&r, CheckId::Reference), Status::Skip(_)),
        "no approved reference, none required"
    );
    // Good: matching passes; differing is CHANGED, which gates.
    let rf = refs(Some(block(&good, Verdict::Good)), Vec::new());
    assert_eq!(
        status(
            &checks::evaluate(&sc, &good, None, None, Some(&rf)),
            CheckId::Reference
        ),
        Status::Pass
    );
    let mut moved = good.clone();
    moved.frames[3].n[0].visual[0] += 4.0;
    moved.seal();
    let r = checks::evaluate(&sc, &moved, None, None, Some(&rf));
    assert_eq!(status(&r, CheckId::Reference), Status::Changed);
    assert!(!r.ok(), "CHANGED gates");
    assert!(r.only_changed());
    let line = r.changed_line().unwrap();
    assert!(
        line.starts_with(&format!("CHANGED: {}: k{} ", sc.id, moved.frames[3].k)),
        "{line}"
    );
    assert!(line.contains("visual.x"), "{line}");
}

// --- expect

fn with_expect(mut t: RunTrace, what: &str, key: &str, axis: Option<&str>, k: u32) -> RunTrace {
    t.expects.push(ExpectRec {
        k,
        line: 9,
        text: format!("expect {what} #{key}"),
        what: what.into(),
        keys: vec![key.into()],
        axis: axis.map(String::from),
        from: 0,
        segment: Some(1),
    });
    t
}

#[test]
fn expect_steps_hold_over_their_segment() {
    let sc = scenario("");
    let t = bug_24(false);
    // The bars' y: still on the fix, not on the bug.
    let r = check(
        &sc,
        &with_expect(bug_24(true), "still", "bars", Some("y"), 12),
    );
    assert_eq!(
        status(&r, CheckId::Expect),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let bad = with_expect(t.clone(), "still", "bars", Some("y"), 12);
    let r = check(&sc, &bad);
    let f = r.failures(CheckId::Expect);
    assert_eq!(f.len(), 1, "{}", show(&r, &bad));
    assert!(
        f[0].msg
            .contains("line 9 `expect still #bars`: it moved on y"),
        "{:?}",
        f[0]
    );
    assert_eq!(f[0].k, Some(1));
    // They move on x; they do not on h.
    let r = check(&sc, &with_expect(t.clone(), "moves", "bars", Some("x"), 12));
    assert_eq!(status(&r, CheckId::Expect), Status::Pass);
    let r = check(&sc, &with_expect(t.clone(), "moves", "bars", Some("h"), 12));
    assert_eq!(status(&r, CheckId::Expect), Status::Fail);
    // Shown at the step, or not.
    let r = check(&sc, &with_expect(t.clone(), "visible", "bars", None, 12));
    assert_eq!(status(&r, CheckId::Expect), Status::Pass);
    let r = check(&sc, &with_expect(t.clone(), "hidden", "bars", None, 12));
    assert_eq!(status(&r, CheckId::Expect), Status::Fail);
    // None written: skipped, said.
    assert!(matches!(
        status(&check(&sc, &t), CheckId::Expect),
        Status::Skip(_)
    ));
}

// --- expect_fail, [allow] and intend

#[test]
fn expect_fail_turns_a_failure_into_xfail_and_a_pass_into_xpass() {
    let sc = scenario("expect_fail = { bystander = \"bug 24 until the fix, issue 24\" }");
    let r = check(&sc, &bug_24(false));
    assert!(matches!(status(&r, CheckId::Bystander), Status::Xfail(_)));
    assert_eq!(status(&r, CheckId::Envelope), Status::Fail);
    let r = check(&sc, &bug_24(true));
    assert!(matches!(status(&r, CheckId::Bystander), Status::Xpass(_)));
    assert!(!r.ok(), "an XPASS fails the gate");
    assert!(show(&r, &bug_24(true)).contains("XPASS: now passes, remove expect_fail"));
}

#[test]
fn an_allow_entry_exempts_its_node_and_subtree_and_must_name_one() {
    let t = bug_25(false);
    let sc = scenario(
        "[allow]\nbystander = [{ node = \"#bars\", why = \"synthetic\" }, { node = \"#last\", why = \"synthetic\" }]",
    );
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Bystander),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let sc = scenario("[allow]\nbystander = [{ node = \"#nothing\", why = \"stale\" }]");
    let r = check(&sc, &bug_25(true));
    let f = r.failures(CheckId::Bystander);
    assert_eq!(f.len(), 1);
    assert!(f[0].msg.contains("#nothing names no node"), "{:?}", f[0]);
}

#[test]
fn an_intend_exempts_its_axes_in_its_segment() {
    let sc = scenario("");
    let mut t = bug_24(false);
    t.segments[1].intends.push(IntendRec {
        line: 4,
        what: "moves".into(),
        keys: vec!["bars".into()],
        axes: Axes::Y.0,
    });
    t.seal();
    let r = check(&sc, &t);
    assert!(
        !fails_on(&r, CheckId::Bystander, "bars", "y"),
        "{}",
        show(&r, &t)
    );
    // x is not intended: the envelope still fails.
    assert!(
        fails_on(&r, CheckId::Envelope, "bars", "x"),
        "{}",
        show(&r, &t)
    );
}

#[test]
fn a_report_round_trips_through_json() {
    let sc = scenario("");
    let r = check(&sc, &bug_24(false));
    let back: Report = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
    assert_eq!(back, r);
}

// --- what scenarios on the product showed (docs/internal/decisions.md eval-sandbox)

/// The box after an exiting one (`exit` mirroring its `enter`): the
/// ghost holds its slot while it leaves and two boxes mount before it,
/// so its layout goes 58 → 102 for a few frames, then to 80 once the
/// ghost has left. It glides after its layout, past where it rests, but
/// never past where a frame laid it out.
fn ghost_slot(peak: f32) -> RunTrace {
    shape(14, |k| {
        let right = row("right", [58.0, 9.0, 20.0, 12.0]);
        // The ghost holding its slot while it exits.
        let mut ghost = row("ghost", [80.0, 9.0, 20.0, 12.0]).mot(Motions::EXIT);
        ghost.hidden = Some("inert".into());
        match k {
            0 => vec![right],
            1..=5 => vec![
                right
                    .laid_at(102.0, 9.0)
                    .at(ease(58.0, peak, k, 5), 9.0)
                    .mot(Motions::GLIDE),
                ghost,
            ],
            6..=12 => vec![
                right
                    .laid_at(80.0, 9.0)
                    .at(ease(peak, 80.0, k - 5, 7), 9.0)
                    .mot(Motions::GLIDE),
            ],
            _ => vec![right.laid_at(80.0, 9.0).at(80.0, 9.0)],
        }
    })
}

#[test]
fn layout_that_moves_and_comes_back_holds_a_node_to_the_layouts_drawn() {
    let sc = scenario("");
    let t = ghost_slot(97.0);
    let r = check(&sc, &t);
    for c in [CheckId::Bystander, CheckId::Envelope] {
        assert_eq!(status(&r, c), Status::Pass, "{c:?}: {}", show(&r, &t));
    }
    // Past the furthest layout drawn (102, give 15.4) it is not.
    let t = ghost_slot(125.0);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Envelope, "right", "x"),
        "{}",
        show(&r, &t)
    );
}

/// The same excursion with no ghost on the surface, and no change from
/// logic or input when it comes back: a layout drawn wrong. It does not
/// widen the way, and the glide toward it is outside it.
#[test]
fn an_excursion_with_no_reason_does_not_widen_the_way() {
    let sc = scenario("");
    let mut t = ghost_slot(97.0);
    for f in &mut t.frames {
        f.n.retain(|r| r.key != "ghost");
    }
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Envelope, "right", "x"),
        "{}",
        show(&r, &t)
    );
    // Logic's diff (or input) at the frame it came back on is a reason
    // (a second step of the segment took it back).
    let back = t.frames.iter().position(|f| f.k == 6).unwrap();
    t.frames[back].driven = true;
    t.digest = t.compute_digest();
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Envelope),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

/// A node laid out one frame 9 px up and back, its drawn box with it,
/// nothing on its surface to lay it out anew: a bystander drawn off its
/// level (a wrong layout does not make it a mover). A sibling text drawn
/// by its estimate on that frame is a reason: then it is a mover held to
/// the layouts drawn.
#[test]
fn a_wrong_layout_drawn_does_not_exempt_a_bystander() {
    let sc = scenario("");
    let bars = |text: Option<&str>| {
        shape(6, move |k| {
            let b = row("bars", [225.0, 9.0, 15.0, 12.0]);
            let mut label = row("label", [100.0, 8.0, 40.0, 14.0]);
            label.text = Some(if k == 1 { text.unwrap_or("S") } else { "S" }.into());
            match k {
                1 => vec![b.laid_at(225.0, 0.0).at(225.0, 0.0), label],
                _ => vec![b, label],
            }
        })
    };
    let t = bars(None);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Bystander, "bars", "y"),
        "{}",
        show(&r, &t)
    );
    let f = &r.failures(CheckId::Bystander)[0];
    assert!(f.msg.contains("laid out elsewhere and back"), "{f:?}");
    let t = bars(Some("E"));
    let r = check(&sc, &t);
    assert!(
        !fails_on(&r, CheckId::Bystander, "bars", "y"),
        "{}",
        show(&r, &t)
    );
    assert_eq!(
        status(&r, CheckId::Envelope),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

/// A layout a frame laid out and threw away (the estimate's pass before
/// the shaped text's) is not one drawn: the bars' laid `y` is 9 on every
/// frame, so a drop is still a bystander's (bug 24 in one frame).
#[test]
fn a_layout_no_frame_drew_does_not_widen_the_way() {
    let sc = scenario("");
    let t = shape(6, |k| {
        let bars = row("bars", [225.0, 9.0, 15.0, 12.0]);
        match k {
            0 => vec![bars],
            1 => vec![bars.at(225.0, 2.0).mot(Motions::GLIDE)],
            _ => vec![bars],
        }
    });
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Bystander, "bars", "y"),
        "{}",
        show(&r, &t)
    );
}

/// A card whose written `x:` offset springs from 280 to 50 (owner-testing
/// bug 17's swell): laid at the same place throughout, drawn elsewhere at
/// rest. Authored while it springs, at rest after: a mover, not a
/// bystander drawn off its level.
#[test]
fn a_node_whose_written_offset_changed_is_a_mover() {
    let sc = scenario("");
    let t = shape(12, |k| {
        let card = row("card", [280.0, 0.0, 420.0, 32.0]);
        match k {
            0 => vec![card],
            1..=8 => vec![
                card.at(ease(280.0, 50.0, k, 8), 0.0)
                    .mot(Motions::PROP_SPRING)
                    .auth(Axes::X),
            ],
            _ => vec![card.at(50.0, 0.0)],
        }
    });
    let r = check(&sc, &t);
    for c in [CheckId::Bystander, CheckId::Envelope] {
        assert_eq!(status(&r, c), Status::Pass, "{c:?}: {}", show(&r, &t));
    }
}

/// Three segments of one tick each (motion reduced: each change snaps):
/// a node unmounted by one step and mounted again by the next is not a
/// blink, and the one shown between them is not a flash.
#[test]
fn gone_and_back_across_steps_is_not_a_blink() {
    let sc = scenario("");
    let mut t = shape(2, |k| match k {
        1 => vec![row("focus", [246.0, 8.0, 14.0, 14.0])],
        _ => vec![row("count", [246.0, 8.0, 14.0, 15.0])],
    });
    t.segments[1].e = 1;
    t.segments.push(Segment {
        name: "back".into(),
        line: 4,
        s: Some(1),
        e: 2,
        settled: true,
        hz: 60,
        ..Segment::default()
    });
    t.seal();
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Vanish),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    // In one segment the same frames blink.
    let mut one = t.clone();
    one.segments.truncate(2);
    one.segments[1].e = 2;
    one.seal();
    let r = check(&sc, &one);
    let f = r.failures(CheckId::Vanish);
    assert!(
        f.iter().any(|f| f.msg.starts_with("vanish"))
            && f.iter().any(|f| f.msg.starts_with("flash")),
        "{}",
        show(&r, &one)
    );
}

/// A popup's first frame shows its content at its `enter` pose's
/// `opacity: 0`, and its last, as its content's exit ends, at the exit's:
/// it shows nothing and draws nothing, which is not a blank frame. The
/// same frame drawing nothing while what it holds shows is, and the
/// surface's root showing counts for nothing (the trace cannot tell
/// whether the surface itself paints).
#[test]
fn a_frame_drawing_nothing_is_blank_only_where_something_inside_shows() {
    let sc = scenario("");
    let posed = |m: Motions, card_shows: bool| {
        let mut t = shape(3, |k| {
            let root = row("root", [0.0, 0.0, 300.0, 30.0]);
            let card = row("card", [0.0, 0.0, 120.0, 30.0]).draws();
            if k == 1 && !card_shows {
                let mut c = card.op(0.0).mot(m);
                c.hidden = Some("opacity0".into());
                vec![root, c]
            } else {
                vec![root, card]
            }
        });
        t.surfaces = vec![SurfaceInfo {
            id: 1,
            root: "root".into(),
            ..Default::default()
        }];
        t.nodes.get_mut("card").unwrap().parent = Some("root".into());
        t.frames[1].cost.get_mut(&1).unwrap().items = 0;
        t.seal();
        t
    };
    for m in [Motions::ENTER, Motions::EXIT, Motions(0)] {
        let t = posed(m, false);
        let r = check(&sc, &t);
        assert!(
            !r.failures(CheckId::Vanish)
                .iter()
                .any(|f| f.msg.starts_with("blank")),
            "{}",
            show(&r, &t)
        );
    }
    let t = posed(Motions(0), true);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("blank on surface 1") && f.k == Some(1)),
        "{}",
        show(&r, &t)
    );
}

/// A surface detached with no frame after it (a popup closed by its
/// grace once its content had left) shows nothing from the tick it went.
#[test]
fn a_detached_surface_shows_nothing_after_it_goes() {
    let mut t = shape(2, |_| vec![row("bar", [0.0, 0.0, 300.0, 30.0])]);
    let mut card = row("card", [0.0, 0.0, 120.0, 40.0]);
    card.surface = 2;
    t.frames[2].n.push(card);
    t.frames[2].painted.push(2);
    t.frames[2].sizes.insert(2, [120.0, 40.0]);
    t.surfaces = vec![
        SurfaceInfo {
            id: 1,
            ..Default::default()
        },
        SurfaceInfo {
            id: 2,
            attached: 2,
            detached: Some(5),
            ..Default::default()
        },
    ];
    let tl = checks::Timeline::new(&t);
    let at = |k: u32| tl.at(k).unwrap();
    assert!(tl.row(at(4), "card").is_some());
    assert!(tl.row(at(5), "card").is_none());
    assert!(tl.row(at(9), "card").is_none());
    assert!(tl.row(at(9), "bar").is_some());
}

// --- cpu-gpu

/// A one-surface image of `w` × `h` filled with `px` (straight RGBA),
/// with `dot` at `(x, y)`.
fn image(
    w: u32,
    h: u32,
    px: [u8; 4],
    dot: Option<(u32, u32, [u8; 4])>,
) -> strand_eval::harness::Image {
    let mut rgba: Vec<u8> = (0..w * h).flat_map(|_| px).collect();
    if let Some((x, y, c)) = dot {
        let i = ((y * w + x) * 4) as usize;
        rgba[i..i + 4].copy_from_slice(&c);
    }
    strand_eval::harness::Image {
        width: w,
        height: h,
        png: strand_eval::report::png::encode(w, h, &rgba).unwrap(),
    }
}

/// Both legs' traces of a node gliding, every frame showing `frame.png`
/// (the CPU's image, or the GPU's).
fn legs() -> (RunTrace, RunTrace) {
    let t = shape(6, |k| {
        vec![row("a", [10.0 + k as f32, 10.0, 10.0, 10.0]).mot(Motions::GLIDE)]
    });
    let mut t = t;
    for f in &mut t.frames {
        f.png.insert(1, "frame.png".into());
    }
    (t.clone(), t)
}

fn images(img: strand_eval::harness::Image) -> BTreeMap<String, strand_eval::harness::Image> {
    BTreeMap::from([("frame.png".to_string(), img)])
}

#[test]
fn cpu_gpu_passes_legs_that_agree_within_the_gpu_tolerance() {
    let sc = scenario("backend = \"both\"");
    let (cpu, gpu) = legs();
    let cx = checks::Cx::new(&sc, &cpu);
    let a = images(image(20, 10, [200, 40, 40, 255], None));
    // Every channel 5 off (within GPU_TOLERANCE 6), one pixel far off
    // (an edge: within EDGE_SHARE).
    let b = images(image(
        20,
        10,
        [205, 45, 35, 255],
        Some((3, 3, [0, 0, 0, 255])),
    ));
    let f = checks::cpu_gpu::run(&cx, &gpu, &a, &b);
    assert!(f.is_empty(), "{f:?}");
}

#[test]
fn cpu_gpu_fails_a_node_the_gpu_draws_elsewhere_and_pixels_past_the_tolerance() {
    let sc = scenario("backend = \"both\"");
    let (cpu, mut gpu) = legs();
    gpu.frames[3].n[0].visual[1] += 2.0;
    let cx = checks::Cx::new(&sc, &cpu);
    let a = images(image(20, 10, [200, 40, 40, 255], None));
    let f = checks::cpu_gpu::run(&cx, &gpu, &a, &a);
    assert!(
        f.iter().any(|f| f.key.as_deref() == Some("a")
            && f.axis.as_deref() == Some("y")
            && f.k == Some(3)),
        "{f:?}"
    );
    // Pixels: every channel 7 off fails.
    let (cpu, gpu) = legs();
    let cx = checks::Cx::new(&sc, &cpu);
    let b = images(image(20, 10, [207, 47, 33, 255], None));
    let f = checks::cpu_gpu::run(&cx, &gpu, &a, &b);
    assert!(
        f.iter().any(|f| f.axis.as_deref() == Some("pixels")),
        "{f:?}"
    );
    // A frame painted on one leg only.
    let (cpu, mut gpu) = legs();
    gpu.frames.remove(2);
    let cx = checks::Cx::new(&sc, &cpu);
    let f = checks::cpu_gpu::run(&cx, &gpu, &a, &a);
    assert!(
        f.iter()
            .any(|f| f.msg.contains("not on the GPU") && f.k == Some(2)),
        "{f:?}"
    );
}

#[test]
fn cpu_gpu_masks_an_allowed_node_out_of_both_comparisons() {
    let sc = scenario(
        "backend = \"both\"\n[allow]\ncpu-gpu = [{ node = \"#a\", why = \"a dithered gradient\" }]",
    );
    let (cpu, mut gpu) = legs();
    gpu.frames[3].n[0].visual[1] += 2.0;
    let cx = checks::Cx::new(&sc, &cpu);
    // Far off only inside #a's box (x from 10 + k, 10 wide; y 10 to
    // 20) on every frame: (19, 15). Unmasked, one pixel of 40 × 30 is
    // within EDGE_SHARE, so the box is made of them.
    let a = images(image(40, 30, [200, 40, 40, 255], None));
    let mut rgba: Vec<u8> = (0..40 * 30).flat_map(|_| [200u8, 40, 40, 255]).collect();
    for y in 10..20 {
        for x in 16..20 {
            let i = (y * 40 + x) * 4;
            rgba[i..i + 4].copy_from_slice(&[0, 0, 0, 255]);
        }
    }
    let b = images(strand_eval::harness::Image {
        width: 40,
        height: 30,
        png: strand_eval::report::png::encode(40, 30, &rgba).unwrap(),
    });
    let unmasked = checks::cpu_gpu::run(
        &checks::Cx::new(&scenario("backend = \"both\""), &cpu),
        &cpu,
        &a,
        &b,
    );
    assert!(
        unmasked.iter().any(|f| f.axis.as_deref() == Some("pixels")),
        "{unmasked:?}"
    );
    let f = checks::cpu_gpu::run(&cx, &gpu, &a, &b);
    assert!(f.is_empty(), "{f:?}");
}

#[test]
fn cpu_gpu_compares_the_regions_each_leg_reports() {
    let sc = scenario("backend = \"both\"");
    let (cpu, mut gpu) = legs();
    gpu.frames[4].regions.insert(
        1,
        strand_eval::trace::Regions {
            opaque: vec![[0, 0, 300, 30]],
            ..Default::default()
        },
    );
    let cx = checks::Cx::new(&sc, &cpu);
    let a = images(image(20, 10, [200, 40, 40, 255], None));
    let f = checks::cpu_gpu::run(&cx, &gpu, &a, &a);
    assert!(
        f.iter()
            .any(|f| f.msg.contains("regions") && f.k == Some(4)),
        "{f:?}"
    );
}

// --- regions

/// A hover popup (surface 1, root `pop`) holding a card `card` with a
/// label `label`, drawn at `card_x`; the surface reports `input` as its
/// region.
fn island(card_x: impl Fn(u32) -> f32, input: impl Fn(u32) -> Option<Vec<[f32; 4]>>) -> RunTrace {
    let mut t = shape(5, |k| {
        let x = card_x(k);
        vec![
            row("pop", [0.0, 0.0, 300.0, 30.0]),
            row("card", [x, 5.0, 60.0, 20.0]).mot(Motions::GLIDE),
            row("label", [x + 5.0, 8.0, 40.0, 14.0]),
        ]
    });
    t.surfaces.push(SurfaceInfo {
        id: 1,
        label: "popup #pop".into(),
        kind: "popup".into(),
        root: "pop".into(),
        attached: 0,
        detached: None,
        ..SurfaceInfo::default()
    });
    t.nodes.insert("card".into(), meta("card", Some("pop")));
    let mut label = meta("label", Some("card"));
    label.kind = "text".into();
    t.nodes.insert("label".into(), label);
    for f in &mut t.frames {
        f.regions.insert(
            1,
            strand_eval::trace::Regions {
                input: input(f.k),
                ..Default::default()
            },
        );
    }
    t
}

#[test]
fn regions_pass_an_input_region_that_follows_the_drawn_card() {
    let sc = scenario("checks = [\"regions\"]");
    let x = |k: u32| 20.0 + 10.0 * k as f32;
    let t = island(x, |k| Some(vec![[x(k), 5.0, 60.0, 20.0]]));
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Regions),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    // A surface keeping the manager's region is not held to it.
    let t = island(x, |_| None);
    assert_eq!(status(&check(&sc, &t), CheckId::Regions), Status::Pass);
    // Opt-in: not run unless asked for.
    let t = island(x, |_| Some(vec![]));
    assert!(matches!(
        status(&check(&scenario(""), &t), CheckId::Regions),
        Status::Skip(_)
    ));
}

#[test]
fn regions_fail_a_region_left_where_the_card_was() {
    let sc = scenario("checks = [\"regions\"]");
    let x = |k: u32| 20.0 + 10.0 * k as f32;
    // The region lags two frames (20 px) behind the card: neither the
    // card nor its label is inside it.
    let t = island(x, |k| Some(vec![[x(k.saturating_sub(2)), 5.0, 60.0, 20.0]]));
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Regions),
        Status::Fail,
        "{}",
        show(&r, &t)
    );
    let f = r.failures(CheckId::Regions);
    assert!(
        f.iter()
            .any(|f| f.msg.starts_with("covered") && f.key.as_deref() == Some("card")),
        "{f:?}"
    );
    assert!(f.iter().any(|f| f.msg.starts_with("follows")), "{f:?}");
}

// --- coherence

/// `t` with each `(child, parent)` pair's parent set.
fn with_parents(mut t: RunTrace, pairs: &[(&str, &str)]) -> RunTrace {
    for (c, p) in pairs {
        t.nodes.get_mut(*c).unwrap().parent = Some((*p).into());
    }
    t.seal();
    t
}

fn coherence_fails(r: &Report, key: &str, rule: &str) -> bool {
    r.failures(CheckId::Coherence)
        .iter()
        .any(|f| f.key.as_deref() == Some(key) && f.msg.starts_with(rule))
}

/// A parent gliding 12 px back home; its child carried with it, or left
/// at its laid place (the glide drawn on the parent alone).
fn gliding_parent(carried: bool) -> RunTrace {
    let t = shape(4, move |k| {
        let g = if k == 0 { 0.0 } else { 12.0 - 3.0 * k as f32 };
        let mut p = row("p", [20.0, 0.0, 60.0, 30.0])
            .at(20.0 + g, 0.0)
            .mot(Motions::GLIDE);
        p.glide = [g, 0.0];
        let c = row("c", [24.0, 4.0, 10.0, 10.0]);
        let c = if carried { c.at(24.0 + g, 4.0) } else { c };
        vec![p, c]
    });
    with_parents(t, &[("c", "p")])
}

#[test]
fn inherit_holds_a_child_to_its_parents_paint_offset() {
    let sc = scenario("");
    let t = gliding_parent(true);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Coherence),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = gliding_parent(false);
    let r = check(&sc, &t);
    assert!(coherence_fails(&r, "c", "inherit"), "{}", show(&r, &t));
    assert!(!coherence_fails(&r, "p", "inherit"), "{}", show(&r, &t));
    // Its own offsets are its own: a child springing 5 px on top of what
    // it is carried by is coherent.
    let t = with_parents(
        shape(4, |k| {
            let g = if k == 0 { 0.0 } else { 12.0 - 3.0 * k as f32 };
            let mut p = row("p", [20.0, 0.0, 60.0, 30.0])
                .at(20.0 + g, 0.0)
                .mot(Motions::GLIDE);
            p.glide = [g, 0.0];
            let c = row("c", [24.0, 4.0, 10.0, 10.0])
                .at(24.0 + g + 5.0, 4.0)
                .spring(5.0, 0.0)
                .mot(Motions::PROP_SPRING);
            vec![p, c]
        }),
        &[("c", "p")],
    );
    let r = check(&sc, &t);
    assert!(!coherence_fails(&r, "c", "inherit"), "{}", show(&r, &t));
}

/// A parent at half scale with a child; each turned about its box's
/// centre, or about the parent's top-left.
fn scaled(about_centre: bool) -> RunTrace {
    let t = shape(2, move |_| {
        let mut p = row("p", [0.0, 0.0, 100.0, 40.0]);
        p.scale = [0.5, 0.5];
        p.visual = if about_centre {
            [25.0, 10.0, 50.0, 20.0]
        } else {
            [0.0, 0.0, 50.0, 20.0]
        };
        let mut c = row("c", [10.0, 10.0, 20.0, 20.0]);
        c.visual = if about_centre {
            [30.0, 15.0, 10.0, 10.0]
        } else {
            [5.0, 5.0, 10.0, 10.0]
        };
        vec![p, c]
    });
    with_parents(t, &[("c", "p")])
}

#[test]
fn pivot_turns_a_node_and_its_subtree_about_the_box_centre() {
    let sc = scenario("");
    let t = scaled(true);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Coherence),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = scaled(false);
    let r = check(&sc, &t);
    assert!(coherence_fails(&r, "p", "pivot"), "{}", show(&r, &t));
    assert!(coherence_fails(&r, "c", "pivot"), "{}", show(&r, &t));
}

/// (integration-r7) A pill (24 tall, centre y 16) drawn 7 times its
/// height (a morph back from a tall card), with art laid at its centre
/// but drawn as if `off` px from it before the scale. Snapped 0.3 px
/// apart before the scale (under half a physical pixel at 1.5, where a
/// pixel is 0.67 px), the art is drawn 2.1 px off the pill's centre: one
/// pixel magnified, no pivot fault. Two pixels apart (1.33 px, 9.3
/// drawn) is.
fn magnified(off: f32) -> RunTrace {
    let mut t = shape(2, move |_| {
        let mut p = row("p", [0.0, 4.0, 100.0, 24.0]);
        p.scale = [1.0, 7.0];
        p.visual = [0.0, 16.0 - 84.0, 100.0, 168.0];
        let mut c = row("c", [4.0, 7.0, 18.0, 18.0]);
        c.visual = [4.0, 16.0 + 7.0 * off - 63.0, 18.0, 126.0];
        vec![p, c]
    });
    t.scenario.scale = 1.5;
    for f in &mut t.frames {
        f.scale = 1.5;
    }
    t.seal();
    with_parents(t, &[("c", "p")])
}

#[test]
fn pivot_gives_a_snapped_pixel_as_its_ancestors_magnify_it() {
    let sc = scenario("screen = { width = 400, height = 300, scale = 1.5 }");
    let t = magnified(0.3);
    let r = check(&sc, &t);
    assert!(!coherence_fails(&r, "c", "pivot"), "{}", show(&r, &t));
    let t = magnified(1.33);
    let r = check(&sc, &t);
    assert!(coherence_fails(&r, "c", "pivot"), "{}", show(&r, &t));
}

/// `old` named `m` drawn at a 20 px square; `new` of the same name
/// mounted at a 40 px square 100 px right, its first frame drawn with
/// the morph's translate and scale taken from the old box's centre (as
/// anim/morph.rs does), or from its top-left.
fn morphing(from_centre: bool) -> RunTrace {
    let mut t = shape(4, move |k| {
        if k == 0 {
            return vec![row("old", [0.0, 0.0, 20.0, 20.0])];
        }
        let own = row("new", [100.0, 0.0, 40.0, 40.0]);
        if k > 1 {
            return vec![own];
        }
        let d = if from_centre {
            [-110.0, -10.0]
        } else {
            [-100.0, 0.0]
        };
        let mut r = own.at(100.0 + d[0], d[1]).mot(Motions::SHARED_MORPH);
        r.morph = d;
        r.scale = [0.5, 0.5];
        let c = [r.drawn[0] + 20.0, r.drawn[1] + 20.0];
        r.visual = [c[0] - 10.0, c[1] - 10.0, 20.0, 20.0];
        vec![r]
    });
    for k in ["old", "new"] {
        t.nodes.get_mut(k).unwrap().morph = Some("m".into());
    }
    t.seal();
    t
}

#[test]
fn a_shared_morph_starts_from_the_box_its_name_was_drawn_at() {
    let sc = scenario("");
    let t = morphing(true);
    let r = check(&sc, &t);
    assert!(
        !coherence_fails(&r, "new", "morph start"),
        "{}",
        show(&r, &t)
    );
    let t = morphing(false);
    let r = check(&sc, &t);
    assert!(
        coherence_fails(&r, "new", "morph start"),
        "{}",
        show(&r, &t)
    );
}

/// (shared-morph-on) A node with an `enter` pose that mounts morphing
/// plays the morph in place of its pose (anim/morph.rs): no pop-in. The
/// same first frame at rest without the morph skipped its pose.
#[test]
fn a_morph_in_place_of_an_enter_pose_is_no_pop_in() {
    let sc = scenario("");
    let posed = |t: &mut RunTrace| {
        t.nodes.get_mut("new").unwrap().enter = Some(Pose {
            opacity: Some(0.0),
            ..Pose::default()
        });
        t.seal();
    };
    let mut t = morphing(true);
    posed(&mut t);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Vanish),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let mut t = shape(4, |k| {
        let mut v = Vec::new();
        if k == 0 {
            v.push(row("old", [0.0, 0.0, 20.0, 20.0]));
        } else {
            v.push(row("new", [100.0, 0.0, 40.0, 40.0]));
        }
        v
    });
    posed(&mut t);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Vanish),
        Status::Fail,
        "{}",
        show(&r, &t)
    );
    assert!(
        r.failures(CheckId::Vanish)[0].msg.starts_with("pop-in"),
        "{}",
        show(&r, &t)
    );
}

/// Siblings `a` and `b` under `p`, overlapping; `a` springing 5 px over
/// `b` and drawn after it, until tick 2 draws it first: below `b`.
/// `swap` also swaps their laid places then (a reorder, FLIP).
fn stacked(pops: bool, swap: bool) -> RunTrace {
    let t = shape(4, move |k| {
        let p = row("p", [0.0, 0.0, 100.0, 30.0]);
        let (ax, bx) = if swap && k >= 2 {
            (20.0, 10.0)
        } else {
            (10.0, 20.0)
        };
        let s = if k == 0 { 0.0 } else { 5.0 };
        let a = row("a", [ax, 0.0, 20.0, 20.0])
            .at(ax + s, 0.0)
            .spring(s, 0.0)
            .mot(Motions::PROP_SPRING);
        let b = row("b", [bx, 0.0, 20.0, 20.0]);
        if pops && k >= 2 {
            vec![p, a, b]
        } else {
            vec![p, b, a]
        }
    });
    with_parents(t, &[("a", "p"), ("b", "p")])
}

#[test]
fn a_node_in_flight_keeps_its_stacking_until_it_lands() {
    let sc = scenario("");
    let t = stacked(false, false);
    let r = check(&sc, &t);
    assert!(!coherence_fails(&r, "a", "stacking"), "{}", show(&r, &t));
    let t = stacked(true, false);
    let r = check(&sc, &t);
    assert!(coherence_fails(&r, "a", "stacking"), "{}", show(&r, &t));
    assert!(!coherence_fails(&r, "b", "stacking"), "{}", show(&r, &t));
    // A reorder that swaps their places swaps their stacking too.
    let t = stacked(true, true);
    let r = check(&sc, &t);
    assert!(!coherence_fails(&r, "a", "stacking"), "{}", show(&r, &t));
}

// --- ink

fn text_row(key: &str, w: f32, ink_w: f32) -> Row {
    let mut r = row(key, [0.0, 0.0, w, 15.0]);
    r.ink = Some([1.0, 2.0, ink_w, 11.0]);
    r.text = Some("I".into());
    r
}

#[test]
fn ink_spilling_past_its_box_fails() {
    let sc = scenario("");
    let t = shape(2, |_| vec![text_row("t", 50.0, 48.0)]);
    let r = check(&sc, &t);
    assert_eq!(status(&r, CheckId::Ink), Status::Pass, "{}", show(&r, &t));
    // A stand-in wider than its box drawn unclipped.
    let t = shape(2, |k| {
        vec![text_row("t", 50.0, if k == 2 { 70.0 } else { 48.0 })]
    });
    let r = check(&sc, &t);
    assert!(fails_on(&r, CheckId::Ink, "t", "w"), "{}", show(&r, &t));
    assert!(r.failures(CheckId::Ink)[0].msg.starts_with("spill"));
}

/// (eval-r3) A text drawn by the layout shaped for its own box may reach
/// past it by its font's own overhang (an icon glyph wider than its
/// advance: the layout's ink past the layout's box, `ov`), and no more:
/// the same layout drawn 6 px off where its box puts it spills.
#[test]
fn ink_gives_a_shaped_text_its_fonts_overhang_and_no_more() {
    let sc = scenario("");
    let shaped = |dx: f32| {
        let mut r = row("icon", [10.0, 0.0, 14.0, 15.0]);
        r.text = Some("S".into());
        // The glyph overhangs its 14 px advance by 4 px on the right.
        r.ink = Some([10.0 + dx, 2.0, 18.0, 11.0]);
        r.ov = Some([0.0, 4.0]);
        r
    };
    let t = shape(2, |_| vec![shaped(0.0)]);
    let r = check(&sc, &t);
    assert_eq!(status(&r, CheckId::Ink), Status::Pass, "{}", show(&r, &t));
    let t = shape(2, |k| vec![shaped(if k == 2 { 6.0 } else { 0.0 })]);
    let r = check(&sc, &t);
    assert!(fails_on(&r, CheckId::Ink, "icon", "w"), "{}", show(&r, &t));
    // Without the layout's own overhang known, the 4 px is a spill.
    let t = shape(2, |_| {
        let mut r = shaped(0.0);
        r.ov = None;
        vec![r]
    });
    let r = check(&sc, &t);
    assert!(fails_on(&r, CheckId::Ink, "icon", "w"), "{}", show(&r, &t));
}

/// An ellipsised text whose box widens 100 → 120 px: its ink `before`
/// px wide, then `after`.
fn widening(before: f32, after: f32) -> RunTrace {
    let mut t = shape(2, move |k| {
        let (w, ink) = if k < 2 {
            (100.0, before)
        } else {
            (120.0, after)
        };
        let mut r = text_row("t", w, ink);
        r.fit = Some(w);
        vec![r]
    });
    t.nodes.get_mut("t").unwrap().ellipsis = true;
    t.seal();
    t
}

#[test]
fn an_ellipsised_text_never_draws_less_of_itself_as_its_box_widens() {
    let sc = scenario("");
    // A word more fits: it draws more.
    let t = widening(80.0, 110.0);
    let r = check(&sc, &t);
    assert_eq!(status(&r, CheckId::Ink), Status::Pass, "{}", show(&r, &t));
    // The narrowest stand-in drawn in a wider box: less of it.
    let t = widening(80.0, 60.0);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Ink)
            .iter()
            .any(|f| f.msg.starts_with("over-cut") && f.k == Some(2)),
        "{}",
        show(&r, &t)
    );
    // Ink reaching its box's edge before may have been a wider layout
    // clipped there: a wider box need not draw it again.
    let t = widening(98.0, 90.0);
    let r = check(&sc, &t);
    assert_eq!(status(&r, CheckId::Ink), Status::Pass, "{}", show(&r, &t));
}

// --- teleport: an out-and-back way, a glide over a size snap

/// A width springing out toward 300 then, sent back at tick 4 (a second
/// step), to its start of 100, `jump` px at most a tick on its way out.
fn out_and_back(jump: f32) -> RunTrace {
    let ws = [
        100.0, 145.0, 190.0, 220.0, 235.0, 200.0, 160.0, 125.0, 105.0, 100.0,
    ];
    let mut t = shape(9, move |k| {
        let mut w = ws[k as usize];
        if k == 1 {
            w = 100.0 + jump;
        }
        let laid = if (1..4).contains(&k) { 300.0 } else { 100.0 };
        let mut r = row("pill", [0.0, 0.0, laid, 20.0]).mot(if k == 0 || k == 9 {
            Motions(0)
        } else {
            Motions::SIZE_SPRING
        });
        r.visual[2] = w;
        r.drawn[2] = w;
        vec![r]
    });
    t.frames[1].driven = true;
    t.frames[4].driven = true;
    t.seal();
    t
}

#[test]
fn an_out_and_back_way_travels_its_excursion() {
    let sc = scenario("");
    let t = out_and_back(45.0);
    let r = check(&sc, &t);
    assert!(
        !fails_on(&r, CheckId::Teleport, "pill", "w"),
        "{}",
        show(&r, &t)
    );
    // More than 0.75 of the whole excursion in one tick still jumps.
    let t = out_and_back(170.0);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "pill", "w"),
        "{}",
        show(&r, &t)
    );
}

/// A glide moves a box and never sizes it: a width layout snaps while
/// the box glides is not a glide retargeted from its layout.
#[test]
fn a_size_snap_under_a_glide_is_no_retarget() {
    let sc = scenario("");
    let t = shape(4, |k| {
        let g = if k == 0 { 0.0 } else { 8.0 - 2.0 * k as f32 };
        let w = if k >= 2 { 120.0 } else { 100.0 };
        let mut r = row("card", [10.0, 0.0, w, 20.0])
            .at(10.0 + g, 0.0)
            .mot(Motions::GLIDE);
        r.glide = [g, 0.0];
        vec![r]
    });
    let r = check(&sc, &t);
    assert!(
        !fails_on(&r, CheckId::Teleport, "card", "w"),
        "{}",
        show(&r, &t)
    );
}

// --- vanish: each surface a popup comes onto, the pose a closing one commits

/// `pill` with `enter { opacity: 0 }` in a popup opened at tick 1
/// (surface 2) and, after it closed, again at tick 7 (surface 3),
/// playing its pose the second time or not.
fn reopened(plays_again: bool) -> RunTrace {
    let mut t = shape(12, move |k| {
        let mut v = vec![row("bar", [0.0, 0.0, 300.0, 30.0])];
        let (s, from) = match k {
            1..=5 => (2, 1),
            7..=12 => (3, 7),
            _ => return v,
        };
        let i = k - from;
        let played = s == 2 || plays_again;
        let op = if played { ease(0.1, 1.0, i, 4) } else { 1.0 };
        let mut p = row("pill", [10.0, 0.0, 80.0, 20.0])
            .op(op)
            .mot(if played && i < 4 {
                Motions::ENTER | Motions::OPACITY_SPRING
            } else {
                Motions(0)
            })
            .auth(Axes::OPACITY);
        p.surface = s;
        v.push(p);
        v
    });
    for f in &mut t.frames {
        let s = match f.k {
            1..=5 => 2,
            7..=12 => 3,
            _ => continue,
        };
        f.painted.push(s);
        f.sizes.insert(s, [100.0, 20.0]);
    }
    t.surfaces = vec![
        SurfaceInfo {
            id: 1,
            ..Default::default()
        },
        SurfaceInfo {
            id: 2,
            attached: 1,
            detached: Some(6),
            ..Default::default()
        },
        SurfaceInfo {
            id: 3,
            attached: 7,
            ..Default::default()
        },
    ];
    t.nodes.get_mut("pill").unwrap().enter = Some(Pose {
        opacity: Some(0.0),
        ..Pose::default()
    });
    t.seal();
    t
}

#[test]
fn a_popup_opened_again_plays_its_enter_pose_again() {
    let sc = scenario("");
    let t = reopened(true);
    let r = check(&sc, &t);
    assert!(
        !r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("pop-in")),
        "{}",
        show(&r, &t)
    );
    let t = reopened(false);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("pop-in") && f.k == Some(7)),
        "{}",
        show(&r, &t)
    );
}

/// A popup (surface 2, root `pop`) closing by its exit with the
/// compositor applying its pose: opacity 0.8 down to 0 over ticks 1-4,
/// and at tick 5, its last frame, `last` (none: rest).
fn closing_posed(last: Option<f32>) -> RunTrace {
    let mut t = shape(5, |k| {
        let mut p = row("pop", [0.0, 0.0, 100.0, 40.0]).mot(if k == 0 {
            Motions(0)
        } else {
            Motions::EXIT
        });
        p.surface = 2;
        vec![p]
    });
    let ops = [0.8, 0.5, 0.2, 0.0];
    for f in &mut t.frames {
        f.painted = vec![2];
        f.sizes.insert(2, [100.0, 40.0]);
        f.cost = BTreeMap::from([(
            2,
            Cost {
                paints: 1,
                items: 1,
                ..Cost::default()
            },
        )]);
        let op = match f.k {
            1..=4 => Some(ops[f.k as usize - 1]),
            5 => last,
            _ => None,
        };
        if let Some(op) = op {
            f.poses.insert(
                2,
                PoseRec {
                    opacity: op,
                    scale: 1.0,
                    x: 0.0,
                    y: 0.0,
                },
            );
        }
    }
    t.surfaces = vec![SurfaceInfo {
        id: 2,
        root: "pop".into(),
        detached: Some(6),
        ..Default::default()
    }];
    // (integration-r7 part 2) Logic closed it at tick 1.
    t.closed.insert("pop".into(), vec![1]);
    t.seal();
    t
}

#[test]
fn a_closing_surface_never_commits_a_pose_back_toward_rest() {
    let sc = scenario("");
    let t = closing_posed(Some(0.0));
    let r = check(&sc, &t);
    assert!(
        !r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("pose back")),
        "{}",
        show(&r, &t)
    );
    // Its last frame commits rest's pose: the compositor shows it whole.
    let t = closing_posed(None);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("pose back") && f.k == Some(5)),
        "{}",
        show(&r, &t)
    );
}

// --- on screen: surfaces the compositor moves or poses

#[test]
fn rows_move_with_their_surface_and_take_its_pose() {
    // A popup re-centred 30 px left at tick 2 as it grows, its content
    // drawn 30 px right on it then: still on screen.
    let mut t = shape(3, |k| {
        let mut r = row("card", [0.0, 0.0, 100.0, 40.0]);
        if k >= 2 {
            r = r.at(30.0, 0.0);
        }
        r.surface = 2;
        vec![r]
    });
    for f in &mut t.frames {
        let x = if f.k >= 2 { 70.0 } else { 100.0 };
        f.origins.insert(2, [x, 36.0]);
    }
    t.seal();
    assert!(t.clone().on_screen().is_some());
    let s = t.on_screen().unwrap();
    assert!(s.on_screen);
    for f in &s.frames {
        assert_eq!(f.n[0].drawn[0], 0.0, "k{}", f.k);
        assert_eq!(f.n[0].visual[0], 0.0, "k{}", f.k);
    }
    // Nothing moved, nothing posed: the trace as it is.
    let still = shape(2, |_| vec![row("a", [0.0, 0.0, 10.0, 10.0])]);
    assert!(still.on_screen().is_none());
    // A pose's opacity multiplies in; its scale and offset map every
    // visual box (about the surface's top-left) and the root's scale.
    let mut t = shape(1, |_| {
        let mut root = row("root", [0.0, 0.0, 100.0, 40.0]);
        root.surface = 2;
        let mut c = row("c", [10.0, 10.0, 20.0, 20.0]);
        c.surface = 2;
        vec![root, c]
    });
    t.surfaces = vec![SurfaceInfo {
        id: 2,
        root: "root".into(),
        ..Default::default()
    }];
    t.nodes.get_mut("c").unwrap().parent = Some("root".into());
    for f in &mut t.frames {
        f.poses.insert(
            2,
            PoseRec {
                opacity: 0.5,
                scale: 0.9,
                x: 0.0,
                y: 3.0,
            },
        );
        // (eval-rules-6) The margins sent for its offset put it there.
        f.shifts.insert(2, [0.0, 3.0]);
    }
    t.seal();
    let s = t.on_screen().unwrap();
    let f = &s.frames[1];
    assert_eq!(f.n[0].op, 0.5);
    assert_eq!(f.n[0].scale, [0.9, 0.9]);
    assert_eq!(f.n[1].visual, [9.0, 12.0, 18.0, 18.0]);
    assert!(Axes(f.n[1].auth).contains(Axes::OPACITY | Axes::SCALE));
    // The pose turns the subtree about the surface's top-left: coherent.
    let r = check(&scenario(""), &t);
    assert!(
        !r.failures(CheckId::Coherence)
            .iter()
            .any(|f| f.msg.starts_with("pivot")),
        "{}",
        show(&r, &t)
    );
}

// --- twin: time-driven nodes at rest

#[test]
fn twin_compares_a_time_driven_node_at_rest() {
    let sc = scenario("");
    let run = |x: f32| {
        shape(2, move |k| {
            vec![
                row("dot", [10.0, 0.0, 10.0, 10.0])
                    .at(if k == 0 { 10.0 } else { x }, 0.0)
                    .mot(Motions::TIME)
                    .auth(Axes::X),
            ]
        })
    };
    let mut twin = run(10.0);
    twin.scenario.reduced_motion = true;
    let t = run(10.0);
    let r = checks::evaluate(&sc, &t, Some(&twin), None, None);
    assert_eq!(status(&r, CheckId::Twin), Status::Pass, "{}", show(&r, &t));
    // Its clock stopped elsewhere than t = 0.
    let t = run(13.0);
    let r = checks::evaluate(&sc, &t, Some(&twin), None, None);
    assert!(fails_on(&r, CheckId::Twin, "dot", "x"), "{}", show(&r, &t));
}

/// Blank frames on two surfaces are two findings, each in its segment.
#[test]
fn blank_frames_are_told_apart_by_surface() {
    let sc = scenario("");
    let mut t = shape(3, |_| {
        let a = row("a", [10.0, 10.0, 10.0, 10.0]).draws();
        let mut b = row("b", [0.0, 0.0, 10.0, 10.0]).draws();
        b.surface = 2;
        vec![a, b]
    });
    for f in &mut t.frames {
        f.painted.push(2);
        f.sizes.insert(2, [50.0, 20.0]);
        let mut c = f.cost[&1];
        if f.k == 2 {
            c.items = 0;
            f.cost.get_mut(&1).unwrap().items = 0;
        }
        f.cost.insert(2, c);
    }
    t.seal();
    let r = check(&sc, &t);
    let blanks: Vec<_> = r
        .failures(CheckId::Vanish)
        .into_iter()
        .filter(|f| f.msg.starts_with("blank"))
        .collect();
    assert_eq!(blanks.len(), 2, "{}", show(&r, &t));
    assert!(
        blanks
            .iter()
            .all(|f| f.segment.as_deref() == Some("change"))
    );
}

// --- (eval-rules) colour, contain, tiling, stagger, pop-out

/// `c` (straight-alpha channels in 0..=1) as the recording writes it.
fn hex(c: [f64; 4]) -> String {
    c.iter()
        .map(|v| format!("{:02x}", (v.clamp(0.0, 1.0) * 255.0).round() as u8))
        .collect()
}

/// The colour `s` of the way from `a` to `b` in premultiplied OKLab, as
/// a spring draws it.
fn on_way(a: [f64; 4], b: [f64; 4], s: f64) -> [f64; 4] {
    use strand_eval::checks::colour::{premultiplied, srgb};
    let (p, q) = (premultiplied(a), premultiplied(b));
    let m: [f64; 4] = std::array::from_fn(|i| p[i] + s * (q[i] - p[i]));
    if m[3] <= 0.0 {
        return [0.0; 4];
    }
    let [r, g, bl] = srgb([m[0] / m[3], m[1] / m[3], m[2] / m[3]]);
    [r, g, bl, m[3]]
}

/// A box whose `bg` springs over ticks 1..=10 through `way(s)`, its own
/// fill spring's bit set when `own`.
fn fill(way: impl Fn(f64) -> [f64; 4], own: bool) -> RunTrace {
    let mot = if own {
        Motions::PROP_SPRING | Motions::FILL_SPRING
    } else {
        Motions::PROP_SPRING
    };
    shape(12, |k| {
        let s = 1.0 - (1.0 - f64::from(k.min(10)) / 10.0).powi(3);
        let mut b = row("chip", [10.0, 6.0, 40.0, 18.0]);
        b.paint = Some(strand_eval::paint::PaintRec {
            bg: vec![hex(way(s))],
            ..Default::default()
        });
        vec![if (1..10).contains(&k) { b.mot(mot) } else { b }]
    })
}

const CLEAR: [f64; 4] = [0.0, 0.0, 0.0, 0.0];
const GOLD: [f64; 4] = [
    0xe5 as f64 / 255.0,
    0xc0 as f64 / 255.0,
    0x7b as f64 / 255.0,
    1.0,
];
const BLUE: [f64; 4] = [0x33 as f64 / 255.0, 0x66 as f64 / 255.0, 1.0, 1.0];
const YELLOW: [f64; 4] = [1.0, 0xcc as f64 / 255.0, 0.0, 1.0];

/// A fill springing from transparent black to gold keeps gold's hue (its
/// alpha alone rises), and blue to yellow passes OKLab's light middle.
#[test]
fn colour_passes_a_spring_on_its_way_in_premultiplied_oklab() {
    let sc = scenario("");
    for (a, b) in [(CLEAR, GOLD), (GOLD, CLEAR), (BLUE, YELLOW)] {
        let t = fill(|s| on_way(a, b, s), true);
        let r = check(&sc, &t);
        assert_eq!(
            status(&r, CheckId::Colour),
            Status::Pass,
            "{}",
            show(&r, &t)
        );
    }
}

/// Straight alpha: a fade from transparent black passes through a dark
/// olive gold never has (strand-scene's premultiplication dropped).
#[test]
fn colour_fails_a_fade_through_a_darker_colour() {
    use strand_eval::checks::colour::{oklab, srgb};
    let sc = scenario("");
    let lab = oklab([GOLD[0], GOLD[1], GOLD[2]]);
    let t = fill(
        |s| {
            let [r, g, b] = srgb(lab.map(|v| v * s));
            [r, g, b, s]
        },
        true,
    );
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Colour, "chip", "bg"),
        "{}",
        show(&r, &t)
    );
}

/// sRGB interpolation: blue to yellow through a dull grey.
#[test]
fn colour_fails_a_change_through_srgb_grey() {
    let sc = scenario("");
    let t = fill(
        |s| std::array::from_fn(|i| BLUE[i] + s * (YELLOW[i] - BLUE[i])),
        true,
    );
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Colour, "chip", "bg"),
        "{}",
        show(&r, &t)
    );
}

/// A colour with no spring of its own (the token graph deriving it each
/// frame, as a theme swap does) and one retargeted in flight are not
/// held to a straight way.
#[test]
fn colour_holds_only_its_own_spring_unretargeted() {
    let sc = scenario("");
    let srgb_way =
        |s: f64| -> [f64; 4] { std::array::from_fn(|i| BLUE[i] + s * (YELLOW[i] - BLUE[i])) };
    let t = fill(srgb_way, false);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Colour),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let mut t = fill(srgb_way, true);
    t.frames[4].driven = true;
    t.seal();
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Colour),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

/// (eval-r3) A colour still springing when its segment starts (an
/// earlier segment set it moving, and this one's first change sends it
/// to a third colour) keeps its velocity, so its way bends off the line
/// from where it was drawn: not held. The same way from rest fails.
#[test]
fn colour_does_not_hold_a_colour_already_springing_when_its_segment_starts() {
    let sc = scenario("");
    let bent =
        |s: f64| -> [f64; 4] { std::array::from_fn(|i| BLUE[i] + s * (YELLOW[i] - BLUE[i])) };
    let mut t = fill(bent, true);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Colour, "chip", "bg"),
        "from rest it is held: {}",
        show(&r, &t)
    );
    for r in &mut t.frames[0].n {
        if r.key == "chip" {
            r.mot = (Motions::PROP_SPRING | Motions::FILL_SPRING).0;
            r.emot = r.mot;
        }
    }
    t.seal();
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Colour),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

/// A node exiting over ticks 1..=`last`, drawn by `at(k)` and gone
/// after; its exit pose is `pose`.
fn exiting(pose: Pose, last: u32, at: impl Fn(u32) -> Row) -> RunTrace {
    let mut t = shape(last + 4, |k| {
        let mut v = vec![row("lead", [8.0, 6.0, 16.0, 12.0])];
        if k == 0 {
            v.push(row("leave", [30.0, 6.0, 16.0, 12.0]));
        } else if k <= last {
            v.push(at(k).mot(Motions::OPACITY_SPRING | Motions::PROP_SPRING | Motions::EXIT));
        }
        v
    });
    t.nodes.get_mut("leave").unwrap().exit = Some(pose);
    t.seal();
    t
}

/// An exit that ends at its pose, faded out or (unfaded) dropped 24 px,
/// unmounts without a pop.
#[test]
fn pop_out_passes_an_exit_that_reaches_its_pose() {
    let sc = scenario("");
    let fade = Pose {
        opacity: Some(0.0),
        y: Some(6.0),
        ..Pose::default()
    };
    let t = exiting(fade, 10, |k| {
        let p = 1.0 - (1.0 - k as f32 / 10.0).powi(3);
        row("leave", [30.0, 6.0, 16.0, 12.0])
            .at(30.0, 6.0 + 6.0 * p)
            .spring(0.0, 6.0 * p)
            .op(1.0 - p)
    });
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Vanish),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let drop = Pose {
        y: Some(24.0),
        ..Pose::default()
    };
    let t = exiting(drop, 10, |k| {
        let p = 1.0 - (1.0 - k as f32 / 10.0).powi(3);
        row("leave", [30.0, 6.0, 16.0, 12.0])
            .at(30.0, 6.0 + 24.0 * p)
            .spring(0.0, 24.0 * p)
    });
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Vanish),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

/// An exit cut short: unmounted at a fifth of its opacity (its motion
/// declared settled early), or at a quarter of its drop.
#[test]
fn pop_out_fails_an_exit_unmounted_short_of_its_pose() {
    let sc = scenario("");
    let fade = Pose {
        opacity: Some(0.0),
        ..Pose::default()
    };
    let t = exiting(fade, 8, |k| {
        row("leave", [30.0, 6.0, 16.0, 12.0]).op(1.0 - k as f32 / 10.0)
    });
    let r = check(&sc, &t);
    let pops: Vec<_> = r
        .failures(CheckId::Vanish)
        .into_iter()
        .filter(|f| f.msg.starts_with("pop-out") && f.k == Some(8))
        .collect();
    assert_eq!(pops.len(), 1, "{}", show(&r, &t));
    let drop = Pose {
        y: Some(24.0),
        ..Pose::default()
    };
    let t = exiting(drop, 1, |_| {
        row("leave", [30.0, 6.0, 16.0, 12.0])
            .at(30.0, 12.0)
            .spring(0.0, 6.0)
    });
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("pop-out") && f.msg.contains("offset 6.00 on y")),
        "{}",
        show(&r, &t)
    );
}

/// Not held where nothing exits (a node taken away at once has no pose
/// to reach) or motion is reduced (a pose snaps).
#[test]
fn pop_out_holds_only_an_exit_played() {
    let fade = Pose {
        opacity: Some(0.0),
        ..Pose::default()
    };
    let sc = scenario("");
    let mut t = exiting(fade, 4, |k| {
        row("leave", [30.0, 6.0, 16.0, 12.0]).op(1.0 - k as f32 / 10.0)
    });
    for f in &mut t.frames {
        for r in &mut f.n {
            r.mot = 0;
            r.emot = 0;
        }
    }
    t.seal();
    let r = check(&sc, &t);
    assert!(
        !r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("pop-out")),
        "{}",
        show(&r, &t)
    );
    let mut t = exiting(fade, 4, |k| {
        row("leave", [30.0, 6.0, 16.0, 12.0]).op(1.0 - k as f32 / 10.0)
    });
    t.segments[1].reduced_motion = true;
    t.seal();
    let r = check(&sc, &t);
    assert!(
        !r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("pop-out")),
        "{}",
        show(&r, &t)
    );
}

/// Three children mounting at tick 1 under a 30 ms stagger, child `n`
/// leaving its enter pose (opacity 0) at the tick `start(n)`.
fn staggered(start: impl Fn(usize) -> u32) -> RunTrace {
    staggered_slow(start, |_| 0)
}

/// As [`staggered`], each child let go of its turn at `start(n)` but
/// drawn within a quantum of its pose for `slow(n)` frames after it (an
/// enter on a curve that starts slowly), before it shows moving.
fn staggered_slow(start: impl Fn(usize) -> u32, slow: impl Fn(usize) -> u32) -> RunTrace {
    let keys = ["c0", "c1", "c2"];
    let mut t = shape(14, |k| {
        let mut v = vec![row("list", [0.0, 0.0, 300.0, 30.0])];
        if k >= 1 {
            for (n, key) in keys.iter().enumerate() {
                let s = start(n);
                let x = 10.0 + 40.0 * n as f32;
                let r = row(key, [x, 6.0, 30.0, 18.0]);
                let lag = slow(n);
                v.push(if k < s {
                    r.op(0.0).mot(Motions::ENTER | Motions::STAGGER)
                } else if k < s + lag {
                    // Begun, but less than a quantum off its pose.
                    r.op(0.5 / 255.0)
                        .mot(Motions::OPACITY_SPRING | Motions::ENTER)
                } else {
                    let p = (((k - s - lag + 1) as f32) / 6.0).min(1.0);
                    r.op(p).mot(Motions::OPACITY_SPRING | Motions::ENTER)
                });
            }
        }
        v
    });
    t.nodes.get_mut("list").unwrap().stagger = Some(30.0);
    for key in keys {
        let m = t.nodes.get_mut(key).unwrap();
        m.parent = Some("list".into());
        m.enter = Some(Pose {
            opacity: Some(0.0),
            ..Pose::default()
        });
        m.enters = true;
    }
    t.seal();
    t
}

/// Children 30 ms apart at 60 Hz start on the first frame at or after
/// their turn: ticks 1, 2 and 4.
#[test]
fn stagger_passes_children_starting_a_step_apart() {
    let sc = scenario("");
    let t = staggered(|n| [1, 2, 4][n]);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Stagger),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

/// Numbered by their place among all the container's children (one
/// already there before them), every child starts a step late; numbered
/// backwards, the first starts last.
#[test]
fn stagger_fails_children_numbered_wrong() {
    let sc = scenario("");
    let t = staggered(|n| [2, 4, 6][n]);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Stagger)
            .iter()
            .any(|f| f.key.as_deref() == Some("c0") && f.msg.starts_with("start")),
        "{}",
        show(&r, &t)
    );
    let t = staggered(|n| [4, 2, 1][n]);
    let r = check(&sc, &t);
    let late: Vec<_> = r
        .failures(CheckId::Stagger)
        .into_iter()
        .filter_map(|f| f.key.clone())
        .collect();
    assert_eq!(late, ["c0", "c2"], "{}", show(&r, &t));
}

/// (eval-r3) An enter whose curve starts slowly (`ease(in, …)`,
/// `in_back`, `emphasized_accelerate`) stays within a quantum of its pose
/// for frames after its turn: its start is the frame it is let go of its
/// turn, so it is on time. Drawn moving while it still waits for its
/// turn, it starts early.
#[test]
fn stagger_takes_a_slow_start_from_its_turn_not_its_first_visible_frame() {
    let sc = scenario("");
    let t = staggered_slow(|n| [1, 2, 4][n], |_| 3);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Stagger),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    // The rule before (the first frame off its pose) failed it: the
    // children leave their pose three frames after their turn.
    let mut t = staggered(|n| [1, 2, 4][n]);
    for f in &mut t.frames {
        for r in &mut f.n {
            if r.key == "c2" && f.k < 4 {
                // Waiting for its turn, yet drawn half in.
                r.op = 0.5;
                r.own_op = 0.5;
            }
        }
    }
    t.seal();
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Stagger)
            .iter()
            .any(|f| f.key.as_deref() == Some("c2") && f.msg.starts_with("start")),
        "{}",
        show(&r, &t)
    );
}

/// (eval-finish, blind set L's l-app-grid-stagger) Children entering
/// with a surface that first paints at tick 1 (a panel opening): with no
/// paint of it before, their change starts at that frame, which shows
/// every pose exactly, so their turns count from it (children 30 ms apart
/// let go at ticks 1, 3 and 5). Counted from the tick before, as on a
/// surface that painted before, they start a frame early.
#[test]
fn stagger_counts_from_a_surfaces_first_frame() {
    let sc = scenario("");
    let on_new_surface = |starts: [u32; 3]| {
        let mut t = staggered(|n| starts[n]);
        for f in &mut t.frames {
            for r in &mut f.n {
                if r.key.starts_with('c') {
                    r.surface = 2;
                }
            }
            if f.k >= 1 {
                f.painted.push(2);
                f.sizes.insert(2, BAR);
                let c = f.cost[&1];
                f.cost.insert(2, c);
            }
        }
        t.seal();
        t
    };
    let t = on_new_surface([1, 3, 5]);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Stagger),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = on_new_surface([1, 2, 4]);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Stagger)
            .iter()
            .any(|f| f.key.as_deref() == Some("c1") && f.msg.starts_with("start")),
        "{}",
        show(&r, &t)
    );
    // On a surface that painted before, the same starts are late.
    let t = staggered(|n| [1, 3, 5][n]);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Stagger)
            .iter()
            .any(|f| f.key.as_deref() == Some("c1") && f.msg.starts_with("start")),
        "{}",
        show(&r, &t)
    );
}

/// (stagger) A stagger numbers only the children with an `enter`, on a
/// surface's first frame (set L's grid reopened with a plain box first)
/// and mounting into a surface shown before alike: a child without one,
/// drawn at rest at once, takes no turn, so the first child with an
/// `enter` takes the first. One leaving its pose a turn late, or before
/// its turn, still fails.
#[test]
fn stagger_numbers_only_entering_children() {
    let sc = scenario("");
    let build = |starts: [u32; 3], new_surface: bool| {
        let mut t = staggered(|n| starts[n]);
        for f in &mut t.frames {
            for r in &mut f.n {
                if r.key == "c0" {
                    *r = r.clone().op(1.0).mot(Motions::NONE);
                }
                if new_surface && r.key.starts_with('c') {
                    r.surface = 2;
                }
            }
            if new_surface && f.k >= 1 {
                f.painted.push(2);
                f.sizes.insert(2, BAR);
                let c = f.cost[&1];
                f.cost.insert(2, c);
            }
        }
        let m = t.nodes.get_mut("c0").unwrap();
        m.enter = None;
        m.enters = false;
        t.seal();
        t
    };
    let fails = |starts: [u32; 3], new_surface: bool, key: &str| {
        let t = build(starts, new_surface);
        let r = check(&sc, &t);
        assert!(
            r.failures(CheckId::Stagger)
                .iter()
                .any(|f| f.key.as_deref() == Some(key) && f.msg.starts_with("start")),
            "{starts:?} new surface {new_surface}: {}",
            show(&r, &t)
        );
    };
    // c1 and c2 take the first two turns: on a new surface counted from
    // its first frame (ticks 1 and 3), on a shown one from the tick
    // before the batch (ticks 1 and 2).
    for (starts, new_surface) in [([1, 1, 3], true), ([1, 1, 2], false)] {
        let t = build(starts, new_surface);
        let r = check(&sc, &t);
        assert_eq!(
            status(&r, CheckId::Stagger),
            Status::Pass,
            "{starts:?} new surface {new_surface}: {}",
            show(&r, &t)
        );
    }
    // Counted after the plain box, c1 starts a turn late.
    fails([1, 3, 5], true, "c1");
    fails([1, 2, 4], false, "c1");
    // c2 leaving with c1, before its turn, is early.
    fails([1, 1, 1], true, "c2");
    fails([1, 1, 1], false, "c2");
}

/// (stagger review) A child whose `enter` is a preset takes its turn and
/// is held to it: c1's `fade` by its pose (opacity 0, as a pose block's),
/// c2's `slide(top)`, whose distance is its box's and unknown to the
/// sandbox, by its release alone. On time they pass; a turn early or a
/// turn late each fails.
#[test]
fn stagger_holds_preset_children_to_their_turns() {
    let sc = scenario("");
    let build = |starts: [u32; 3]| {
        let mut t = staggered(|n| starts[n]);
        let m = t.nodes.get_mut("c1").unwrap();
        m.enter_preset = m.enter.take();
        t.nodes.get_mut("c2").unwrap().enter = None;
        t.seal();
        t
    };
    let t = build([1, 2, 4]);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Stagger),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    for (starts, key) in [
        ([1, 1, 4], "c1"),
        ([1, 4, 4], "c1"),
        ([1, 2, 2], "c2"),
        ([1, 2, 6], "c2"),
    ] {
        let t = build(starts);
        let r = check(&sc, &t);
        assert!(
            r.failures(CheckId::Stagger)
                .iter()
                .any(|f| f.key.as_deref() == Some(key) && f.msg.starts_with("start")),
            "{starts:?}: {}",
            show(&r, &t)
        );
    }
}

/// (eval-finish, blind set L's l-app-grid-stagger) Children waiting for
/// their turn under `enter { opacity: 0; scale: 0.85 }` are hidden at
/// opacity 0 and held at the pose's scale, as the trace now reports a
/// hidden row's own scale: on time. One whose scale leaves its pose
/// before its turn, still hidden, starts early.
#[test]
fn stagger_holds_a_hidden_child_to_its_poses_scale() {
    let sc = scenario("");
    let build = |early: bool| {
        let mut t = staggered(|n| [1, 2, 4][n]);
        for f in &mut t.frames {
            for r in &mut f.n {
                let Some(n) = ["c0", "c1", "c2"].iter().position(|k| *k == r.key) else {
                    continue;
                };
                let s = [1, 2, 4][n];
                if f.k >= 1 && f.k < s {
                    r.hidden = Some("opacity0".into());
                    let at = if early && r.key == "c2" && f.k >= 2 {
                        0.9
                    } else {
                        0.85
                    };
                    r.scale = [at, at];
                } else if f.k >= s {
                    let p = (((f.k - s + 1) as f32) / 6.0).min(1.0);
                    let at = 0.85 + 0.15 * p;
                    r.scale = [at, at];
                }
            }
        }
        for key in ["c0", "c1", "c2"] {
            t.nodes.get_mut(key).unwrap().enter = Some(Pose {
                opacity: Some(0.0),
                scale: Some(0.85),
                ..Pose::default()
            });
        }
        t.seal();
        t
    };
    let t = build(false);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Stagger),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = build(true);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Stagger)
            .iter()
            .any(|f| f.key.as_deref() == Some("c2") && f.msg.starts_with("start")),
        "{}",
        show(&r, &t)
    );
}

/// (eval-coverage-4) The three children of [`staggered`] leave at tick
/// 8 and mount again at tick 10 (a result filtered out and typed back),
/// child `n` let go of its turn at `back(n)`, or drawn back at rest with
/// no enter when `back(n)` is `None` (a list's window bringing it back).
fn staggered_back(back: impl Fn(usize) -> Option<u32>) -> RunTrace {
    let keys = ["c0", "c1", "c2"];
    let mut t = shape(24, |k| {
        let mut v = vec![row("list", [0.0, 0.0, 300.0, 30.0])];
        let first = [1u32, 2, 4];
        for (n, key) in keys.iter().enumerate() {
            let x = 10.0 + 40.0 * n as f32;
            let r = row(key, [x, 6.0, 30.0, 18.0]);
            let s = match k {
                1..=7 => Some(first[n]),
                10.. => back(n),
                _ => continue,
            };
            let Some(s) = s else {
                v.push(r);
                continue;
            };
            v.push(if k < s {
                r.op(0.0).mot(Motions::ENTER | Motions::STAGGER)
            } else {
                let p = (((k - s + 1) as f32) / 6.0).min(1.0);
                r.op(p).mot(Motions::OPACITY_SPRING | Motions::ENTER)
            });
        }
        v
    });
    t.nodes.get_mut("list").unwrap().stagger = Some(30.0);
    for key in keys {
        let m = t.nodes.get_mut(key).unwrap();
        m.parent = Some("list".into());
        m.enter = Some(Pose {
            opacity: Some(0.0),
            ..Pose::default()
        });
        m.enters = true;
    }
    t.seal();
    t
}

/// (eval-coverage-4) Children that leave and mount again together play
/// their enter one step apart again, numbered among the children
/// mounting beside them: on time they pass, all at once they fail.
/// (integration-r7) Drawn back at rest by a `list`'s window (logic's
/// `Create { window: true }`), they are no batch; drawn back at rest
/// with no window, they mounted anew and skipped their enter (read from
/// what logic declared, not from the renderer's bits): child 1 shows
/// off its pose before its turn.
#[test]
fn stagger_holds_children_mounting_again() {
    let sc = scenario("");
    let t = staggered_back(|n| Some([10, 11, 13][n]));
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Stagger),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = staggered_back(|_| Some(10));
    let r = check(&sc, &t);
    let early: Vec<_> = r
        .failures(CheckId::Stagger)
        .into_iter()
        .filter_map(|f| f.key.clone())
        .collect();
    assert_eq!(early, ["c1", "c2"], "{}", show(&r, &t));
    let mut t = staggered_back(|_| None);
    for key in ["c0", "c1", "c2"] {
        t.windowed.insert(key.into(), vec![10]);
    }
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Stagger),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = staggered_back(|_| None);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Stagger)
            .iter()
            .any(|f| f.key.as_deref() == Some("c1")),
        "{}",
        show(&r, &t)
    );
}

/// Under reduced motion every child shows at once: not held.
#[test]
fn stagger_is_not_held_under_reduced_motion() {
    let sc = scenario("");
    let mut t = staggered(|n| [4, 2, 1][n]);
    t.scenario.reduced_motion = true;
    for s in &mut t.segments {
        s.reduced_motion = true;
    }
    t.seal();
    let r = check(&sc, &t);
    assert!(
        matches!(status(&r, CheckId::Stagger), Status::Skip(_)),
        "{}",
        show(&r, &t)
    );
}

/// Two boxes laid flush at x 43 drawn at `a_right` and `b_left`.
fn flush(a_right: f32, b_left: f32) -> RunTrace {
    shape(2, |_| {
        let mut a = row("a", [10.0, 6.0, 33.0, 18.0]);
        a.visual[2] = a_right - 10.0;
        let mut b = row("b", [43.0, 6.0, 34.0, 18.0]);
        b.visual[0] = b_left;
        b.visual[2] = 77.0 - b_left;
        vec![a, b]
    })
}

/// Edges snapped from where they fall share a pixel (at 1.25x, 43 px is
/// drawn at 43.2 on both sides).
#[test]
fn tiling_passes_flush_boxes_sharing_their_edge() {
    let sc = scenario("");
    let t = flush(43.2, 43.2);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Tiling),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

/// A size rounded apart from its origin leaves a pixel's seam; a box
/// covering every pixel it touches draws one pixel twice.
#[test]
fn tiling_fails_a_seam_or_an_overlap() {
    let sc = scenario("");
    for (a, b) in [(42.4, 43.2), (43.2, 42.4)] {
        let t = flush(a, b);
        let r = check(&sc, &t);
        assert!(
            fails_on(&r, CheckId::Tiling, "a", "x") || fails_on(&r, CheckId::Tiling, "b", "x"),
            "{}",
            show(&r, &t)
        );
    }
}

/// A box in motion (its layer placed by its spring's whole pixels) is
/// not held to its neighbour's edge.
#[test]
fn tiling_skips_a_box_in_motion() {
    let sc = scenario("");
    let mut t = flush(42.4, 43.2);
    for f in &mut t.frames {
        f.n[0].mot = Motions::PROP_SPRING.0;
    }
    t.seal();
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Tiling),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

/// A content-sized popup (surface 2, sized by its content's height)
/// whose card springs from 80 px to 40 px tall over ticks 1..=6 while
/// the surface is `size(k)` tall.
fn shrinking(size: impl Fn(u32) -> f32, h: impl Fn(u32) -> f32) -> RunTrace {
    let mut t = shape(8, |k| {
        let mut pop = row("pop", [0.0, 0.0, 120.0, size(k)]);
        pop.surface = 2;
        let mut card = row("card", [0.0, 0.0, 120.0, 40.0]);
        card.surface = 2;
        card.visual[3] = h(k);
        card.drawn[3] = h(k);
        if k == 0 {
            card.laid[3] = 80.0;
        }
        vec![row("bar", [0.0, 0.0, 300.0, 30.0]), pop, card]
    });
    for f in &mut t.frames {
        f.painted.push(2);
        f.sizes.insert(2, [120.0, size(f.k)]);
        let c = f.cost[&1];
        f.cost.insert(2, c);
    }
    t.surfaces = vec![
        SurfaceInfo {
            id: 1,
            root: "bar".into(),
            ..Default::default()
        },
        SurfaceInfo {
            id: 2,
            root: "pop".into(),
            kind: "popup".into(),
            content: [false, true],
            ..Default::default()
        },
    ];
    t.nodes.get_mut("card").unwrap().parent = Some("pop".into());
    t.seal();
    t
}

fn card_h(k: u32) -> f32 {
    if k == 0 {
        80.0
    } else {
        40.0 + 40.0 * (1.0 - k.min(6) as f32 / 6.0).powi(2)
    }
}

/// Held at its larger size while its content springs smaller, the
/// surface cuts nothing; a spring's overshoot past where it started and
/// rests is not the surface's.
#[test]
fn contain_passes_a_surface_held_while_its_content_shrinks() {
    let sc = scenario("");
    let t = shrinking(|k| if k < 7 { 80.0 } else { 40.0 }, card_h);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Contain),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = shrinking(
        |k| if k < 7 { 80.0 } else { 40.0 },
        |k| if k == 2 { 36.0 } else { card_h(k) },
    );
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Contain),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

/// The surface taking its content's laid size at once, mid-shrink: the
/// card is drawn past its bottom edge.
#[test]
fn contain_fails_a_surface_that_cuts_its_shrinking_content() {
    let sc = scenario("");
    let t = shrinking(|k| if k == 0 { 80.0 } else { 40.0 }, card_h);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Contain, "card", "y"),
        "{}",
        show(&r, &t)
    );
    // The same cut on a surface sized by its own `height` is the author's.
    let mut t = shrinking(|k| if k == 0 { 80.0 } else { 40.0 }, card_h);
    t.surfaces[1].content = [false, false];
    t.seal();
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Contain),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

/// (growth) A root springing its size (from `left`, `width` wide) on a
/// surface 300 px wide, holding a card whose enter spring overshoots
/// 6 px past the root's left edge at tick 3.
fn overshooting(left: f32, width: f32) -> RunTrace {
    let mut t = shape(6, |k| {
        let root = row("panel", [left, 0.0, width, 30.0]);
        let root = if (1..6).contains(&k) {
            root.mot(Motions::SIZE_SPRING).auth(Axes::H)
        } else {
            root
        };
        let dx = [0.0, 40.0, 10.0, -6.0, -2.0, -1.0, 0.0][k as usize];
        let card = row("card", [left, 5.0, 200.0, 20.0])
            .laid_at(left, 5.0)
            .at(left + dx, 5.0)
            .spring(dx, 0.0)
            .mot(Motions::ENTER | Motions::PROP_SPRING)
            .auth(Axes::X)
            .draws();
        vec![root, card]
    });
    t.nodes.get_mut("card").unwrap().parent = Some("panel".into());
    t.seal();
    t
}

/// What its buffer cuts does not show: a card carried past the left edge
/// of a springing root that is its surface's left edge too is held. Past
/// a root narrower than its surface it shows, and fails.
#[test]
fn held_cuts_what_shows_by_its_surface() {
    let sc = scenario("");
    let t = overshooting(0.0, 300.0);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Contain),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = overshooting(20.0, 260.0);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Contain, "card", "x"),
        "{}",
        show(&r, &t)
    );
}

/// A bar row holding a pill (`pill`, its ellipsised title `title` laid
/// from 40 to `right`) and a status text (`status`, rigid: plain text
/// keeps its width).
fn titled(right: f32) -> RunTrace {
    let mut t = shape(2, |_| {
        let mut title = row("title", [40.0, 5.0, right - 40.0, 15.0]);
        title.text = Some("S".into());
        vec![
            row("strip", [0.0, 0.0, 300.0, 24.0]),
            row("pill", [24.0, 5.0, right - 20.0, 15.0]),
            title,
            row("status", [right + 10.0, 5.0, 33.0, 15.0]),
        ]
    });
    let parents = [("pill", "strip"), ("title", "pill"), ("status", "strip")];
    for (k, p) in parents {
        t.nodes.get_mut(k).unwrap().parent = Some(p.into());
    }
    t.nodes.get_mut("title").unwrap().ellipsis = true;
    t.nodes.get_mut("status").unwrap().rigid = true;
    t.seal();
    t
}

/// An ellipsised title that gives way inside the bar passes; one laid
/// past the bar's edge, with nothing rigid putting it there, fails.
#[test]
fn contain_holds_an_ellipsised_text_to_give_way() {
    let sc = scenario("");
    let t = titled(249.0);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Contain),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = titled(340.0);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Contain, "title", "w"),
        "{}",
        show(&r, &t)
    );
}

/// Past the edge because something cannot give way (the pill has a
/// width of its own) or inside a clipping ancestor: not the text's.
#[test]
fn contain_excuses_a_text_put_past_the_edge_by_what_cannot_give_way() {
    let sc = scenario("");
    let mut t = titled(340.0);
    t.nodes.get_mut("pill").unwrap().rigid = true;
    t.seal();
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Contain),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let mut t = titled(340.0);
    t.nodes.get_mut("pill").unwrap().clips = true;
    t.seal();
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Contain),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

// (eval-surface-leg) The surface leg's checks over synthetic logs.

use strand_eval::checks::wire::{late_present, regions_on_wire};
use strand_eval::wire::{Path, WireCommit, WireFrame, WireLog, normal};

/// A trace whose surface leg sent `frames` in `commits`.
fn wired(frames: Vec<WireFrame>, commits: Vec<WireCommit>) -> RunTrace {
    RunTrace {
        wire: Some(WireLog {
            frames,
            commits,
            ..WireLog::default()
        }),
        ..RunTrace::default()
    }
}

/// Popup frame `k` taking input in a card `w` wide, carried by commit `c`.
fn card_frame(k: u32, w: i32, c: usize) -> WireFrame {
    WireFrame {
        k,
        surface: 2,
        path: Some(Path::Gpu),
        size: [240, 40],
        due: true,
        input: Some(vec![[0, 0, w, 32]]),
        opaque: vec![],
        blur: vec![[0, 0, w, 32]],
        posed: false,
        margin: None,
        edges: None,
        commit: Some(c),
    }
}

/// A commit at `k` of a 240x40 buffer, holding input and blur `w` wide.
fn card_commit(k: u32, w: i32) -> WireCommit {
    WireCommit {
        k,
        surface: Some(2),
        by: Some(Path::Gpu),
        frame: Some(k),
        buffer: Some([240, 40]),
        scale: 1,
        damage: vec![[0, 0, 240, 40]],
        input: Some(vec![[0, 0, w, 32]]),
        blur: vec![[0, 0, w, 32]],
        callbacks: 1,
        shown: Some(k),
        ..WireCommit::default()
    }
}

/// (eval-rules-6) A layer surface's margins on the wire are its rest
/// ones moved by its pose's offset, within half a pixel: a bottom margin
/// of 40 posed 23.6 px down is 16 (held-out set H's pose-sign mutant
/// sent 64; a manager that never sends the posed ones leaves 40).
#[test]
fn regions_on_wire_holds_a_posed_surfaces_margins() {
    let frame = |k: u32, c: usize| WireFrame {
        margin: Some([0.0, 0.0, 16.4, 0.0]),
        ..card_frame(k, 90, c)
    };
    let commit = |k: u32, m: [i32; 4]| WireCommit {
        margin: Some(m),
        ..card_commit(k, 90)
    };
    let t = wired(vec![frame(1, 0)], vec![commit(1, [0, 0, 16, 0])]);
    assert_eq!(regions_on_wire(&t), []);
    for bad in [[0, 0, 64, 0], [0, 0, 40, 0]] {
        let t = wired(vec![frame(1, 0)], vec![commit(1, bad)]);
        let found = regions_on_wire(&t);
        assert!(
            found.iter().any(|f| f.msg.contains("margins")),
            "{bad:?}: {found:?}"
        );
    }
}

/// (integration-r7) A bare commit after a frame a buffer carried is held
/// to the margins its state asks for at its moment (`WireLog::held`):
/// the tick's paint gave the surface a shadow's overhang, so its rest
/// bottom margin went from 40 to 36, posed 23.6 px down to 12. Sending
/// that passes; sending the rest margins (36, the pose's offset dropped
/// while it exits) or the stale posed ones of a tick long gone fails.
/// Only the last commit of a tick is composited.
#[test]
fn regions_on_wire_holds_a_bare_commits_margins_to_its_moment() {
    use strand_eval::wire::HeldMargins;
    let frame = WireFrame {
        margin: Some([0.0, 0.0, 16.4, 0.0]),
        ..card_frame(1, 90, 0)
    };
    let commit = |k: u32, m: [i32; 4], bare: bool| WireCommit {
        margin: Some(m),
        buffer: if bare { None } else { Some([240, 40]) },
        by: if bare { None } else { Some(Path::Gpu) },
        frame: if bare { None } else { Some(1) },
        damage: if bare { vec![] } else { vec![[0, 0, 240, 40]] },
        ..card_commit(k, 90)
    };
    let log = |bare: [i32; 4], k: u32| {
        let mut t = wired(
            vec![frame.clone()],
            vec![commit(1, [0, 0, 16, 0], false), commit(k, bare, true)],
        );
        if let Some(w) = t.wire.as_mut() {
            w.held = (1..=k)
                .map(|k| HeldMargins {
                    k,
                    surface: 2,
                    margin: [0.0, 0.0, 12.4, 0.0],
                    edges: None,
                })
                .collect();
        }
        t
    };
    assert_eq!(regions_on_wire(&log([0, 0, 12, 0], 1)), []);
    // In the frame's own tick the frame's state is its moment too.
    assert_eq!(regions_on_wire(&log([0, 0, 16, 0], 1)), []);
    for (bad, k) in [([0, 0, 36, 0], 1), ([0, 0, 16, 0], 3)] {
        let found = regions_on_wire(&log(bad, k));
        assert!(
            found.iter().any(|f| f.msg.contains("margins")),
            "{bad:?} at k{k}: {found:?}"
        );
    }
    // (integration-r7 part 2) A bare commit a later one of its tick
    // replaces is judged too: the compositor applies a layer surface's
    // margins at each commit (and re-arranges the windows its exclusive
    // zone leaves room for), not once a refresh.
    let twice = |first: [i32; 4], last: [i32; 4]| {
        let mut t = log(first, 2);
        if let Some(w) = t.wire.as_mut() {
            let again = WireCommit {
                margin: Some(last),
                ..w.commits[1].clone()
            };
            w.commits.push(again);
        }
        t
    };
    assert_eq!(regions_on_wire(&twice([0, 0, 12, 0], [0, 0, 12, 0])), []);
    for (first, last) in [
        ([0, 0, 36, 0], [0, 0, 12, 0]),
        ([0, 0, 12, 0], [0, 0, 36, 0]),
    ] {
        let found = regions_on_wire(&twice(first, last));
        assert!(
            found.iter().any(|f| f.msg.contains("margins")),
            "{first:?} then {last:?}: {found:?}"
        );
    }
    // Only the edges layer shell reads a margin on are compared: a bar
    // anchored top, left and right (heldd-morph-pill's) whose manager
    // sends its bottom margin moving with a new shadow's overhang, in
    // several bare commits of one tick, sends nothing the compositor
    // reads; the same bottom margin on a bottom-anchored card fails.
    let unanchored = |edges: Option<[bool; 4]>| {
        let mut t = twice([0, 0, -27, 0], [0, 0, -9, 0]);
        if let Some(w) = t.wire.as_mut() {
            for f in &mut w.frames {
                f.edges = edges;
            }
            for h in &mut w.held {
                h.edges = edges;
            }
        }
        t
    };
    assert_eq!(
        regions_on_wire(&unanchored(Some([true, true, false, true]))),
        []
    );
    let found = regions_on_wire(&unanchored(Some([false, true, true, true])));
    assert!(found.iter().any(|f| f.msg.contains("margins")), "{found:?}");
}

#[test]
fn regions_on_wire_passes_regions_that_follow_their_frames() {
    let t = wired(
        vec![card_frame(1, 90, 0), card_frame(2, 120, 1)],
        vec![card_commit(1, 90), card_commit(2, 120)],
    );
    assert_eq!(regions_on_wire(&t), []);
    // The same pixels sent as other rectangles are the same region: the
    // leg records each region in its normal form.
    let mut split = card_commit(2, 120);
    split.input = Some(normal([(true, [0, 0, 60, 32]), (true, [60, 0, 60, 32])]));
    let t = wired(
        vec![card_frame(1, 90, 0), card_frame(2, 120, 1)],
        vec![card_commit(1, 90), split],
    );
    assert_eq!(regions_on_wire(&t), []);
}

/// Bug 23's shape: the GPU frame grew, the compositor kept the last shm
/// frame's regions.
#[test]
fn regions_on_wire_fails_a_present_that_keeps_the_last_regions() {
    let t = wired(
        vec![
            card_frame(1, 90, 0),
            card_frame(2, 120, 1),
            card_frame(3, 150, 2),
        ],
        vec![card_commit(1, 90), card_commit(2, 90), card_commit(3, 90)],
    );
    let found = regions_on_wire(&t);
    let input: Vec<_> = found
        .iter()
        .filter(|f| f.msg.contains("input region"))
        .collect();
    assert_eq!(input.len(), 1, "{found:#?}");
    assert_eq!(input[0].k, Some(2));
    assert_eq!(input[0].more, 1, "k3 is counted in");
    assert_eq!(input[0].sev, Sev::Fail);
    assert!(
        found.iter().any(|f| f.msg.contains("blurs behind")),
        "{found:#?}"
    );
    // A bare commit after a frame that puts the old region back fails too.
    let mut bare = card_commit(2, 90);
    bare.buffer = None;
    bare.by = None;
    bare.frame = None;
    let t = wired(
        vec![card_frame(1, 90, 0), card_frame(2, 120, 1)],
        vec![card_commit(1, 90), card_commit(2, 120), bare],
    );
    let found = regions_on_wire(&t);
    assert!(
        found.iter().any(|f| f.msg.contains("(bare, k2)")),
        "{found:#?}"
    );
    // A buffer of the wrong size.
    let mut wrong = card_commit(2, 120);
    wrong.buffer = Some([200, 40]);
    let t = wired(
        vec![card_frame(1, 90, 0), card_frame(2, 120, 1)],
        vec![card_commit(1, 90), wrong],
    );
    assert!(
        regions_on_wire(&t)
            .iter()
            .any(|f| f.msg.contains("200x40 buffer"))
    );
}

/// A frame the compositor poses at a scale sends its regions in the
/// pose's coordinates: not compared.
#[test]
fn regions_on_wire_leaves_a_posed_frame_alone() {
    let mut posed = card_frame(2, 120, 1);
    posed.posed = true;
    let t = wired(
        vec![card_frame(1, 90, 0), posed],
        vec![card_commit(1, 90), card_commit(2, 60)],
    );
    assert_eq!(regions_on_wire(&t), []);
}

#[test]
fn late_present_passes_frames_shown_at_their_refresh() {
    let mut idle = card_frame(3, 120, 2);
    idle.due = false;
    idle.commit = None;
    let t = wired(
        vec![card_frame(1, 90, 0), card_frame(2, 120, 1), idle],
        vec![card_commit(1, 90), card_commit(2, 120)],
    );
    assert_eq!(late_present(&t), []);
}

#[test]
fn late_present_fails_a_frame_late_replaced_or_never_shown() {
    let mut late = card_commit(2, 120);
    late.k = 3;
    late.shown = Some(3);
    let mut replaced = card_commit(3, 150);
    replaced.superseded = true;
    let t = wired(
        vec![
            card_frame(1, 90, 0),
            card_frame(2, 120, 1),
            card_frame(3, 150, 2),
            WireFrame {
                commit: None,
                ..card_frame(4, 160, 0)
            },
        ],
        vec![card_commit(1, 90), late, replaced],
    );
    let found = late_present(&t);
    let at = |k: u32| {
        found
            .iter()
            .find(|f| f.k == Some(k))
            .map(|f| f.msg.as_str())
    };
    assert_eq!(at(1), None);
    assert!(
        at(2).is_some_and(|m| m.contains("1 refresh late")),
        "{found:#?}"
    );
    assert!(at(3).is_some_and(|m| m.contains("replaced")), "{found:#?}");
    assert!(
        at(4).is_some_and(|m| m.contains("never shown")),
        "{found:#?}"
    );
}

#[test]
fn the_surface_checks_skip_without_the_leg() {
    let sc = scenario("surface = true\nscreen = { width = 300, scale = 1.0 }");
    let r = check(&sc, &RunTrace::default());
    for c in [CheckId::RegionsOnWire, CheckId::LatePresent] {
        assert!(matches!(status(&r, c), Status::Skip(_)), "{c:?}");
    }
}

/// (eval-r3) The manager's throttle gives up on real time, not the
/// leg's clock: a frame replaced by the repaint of a tick it gave up in
/// (a run slow enough to wait a second) is not judged, nor the next
/// tick's, while one replaced elsewhere still fails.
#[test]
fn late_present_leaves_the_ticks_the_manager_gave_up_in_to_the_machine() {
    let mut late = card_commit(2, 90);
    late.superseded = true;
    let frames = vec![card_frame(1, 90, 0), card_frame(2, 90, 1)];
    let t = wired(frames.clone(), vec![card_commit(1, 90), late.clone()]);
    assert_eq!(late_present(&t).len(), 1, "replaced: late");
    let mut t = wired(frames, vec![card_commit(1, 90), late]);
    if let Some(w) = t.wire.as_mut() {
        w.gave_up = vec![1];
    }
    assert_eq!(late_present(&t), [], "the tick after a give-up");
    if let Some(w) = t.wire.as_mut() {
        w.gave_up = vec![5];
    }
    assert_eq!(late_present(&t).len(), 1, "a give-up elsewhere");
}

// --- eval-local: what a real shell showed the checks misreading

/// A card mounting in the segment (a popup's content) at 40 × 20 and
/// springing its size to 400 × 200 over ticks 2..=10; `jump` lands it
/// there from its first frame in one tick instead.
fn mounting_card(jump: bool) -> RunTrace {
    shape(14, move |k| {
        let mut v = vec![row("a", [0.0, 0.0, 10.0, 10.0])];
        if k >= 2 {
            let p = if jump {
                if k == 2 { 0.0 } else { 1.0 }
            } else {
                ease(0.0, 1.0, k - 2, 8)
            };
            let (w, h) = (40.0 + 360.0 * p, 20.0 + 180.0 * p);
            let mut c = row("card", [200.0 - w / 2.0, 0.0, w, h]);
            if k < 12 {
                c = c.mot(Motions::SIZE_SPRING).auth(Axes::W | Axes::H);
            }
            v.push(c);
        }
        v
    })
}

#[test]
fn a_node_mounted_in_the_segment_travels_from_its_first_frame() {
    let sc = scenario("");
    let t = mounting_card(false);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    // Its whole way in one tick is still a jump.
    let t = mounting_card(true);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "card", "w"),
        "{}",
        show(&r, &t)
    );
}

/// `child` (`enter { opacity: 0; x: -6 }`) first drawn at tick 4, at rest
/// and without `ENTER`, inside `veil`; `veil_hidden` draws the veil
/// transparent on ticks 1..=3 (its subtree not drawn), else the veil
/// shows from tick 1 and the child appears under it.
fn under_veil(veil_hidden: bool) -> RunTrace {
    let mut t = shape(10, move |k| {
        let mut v = vec![row("a", [0.0, 0.0, 10.0, 10.0])];
        if k >= 1 {
            let op = if veil_hidden && k < 4 { 0.0 } else { 1.0 };
            let mut veil = row("veil", [20.0, 0.0, 100.0, 30.0]).op(op);
            if op == 0.0 {
                veil.hidden = Some("opacity0".into());
            }
            v.push(veil);
        }
        if k >= 4 {
            v.push(row("child", [20.0, 0.0, 50.0, 20.0]));
        }
        v
    });
    t.nodes.get_mut("child").unwrap().enter = Some(Pose {
        opacity: Some(0.0),
        x: Some(-6.0),
        ..Pose::default()
    });
    with_parents(t, &[("child", "veil")])
}

#[test]
fn an_enter_dropped_under_a_transparent_parent_is_no_pop_in() {
    let sc = scenario("");
    let t = under_veil(true);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Vanish),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    // Under a parent that shows, the same first frame is a pop-in.
    let t = under_veil(false);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.key.as_deref() == Some("child") && f.msg.starts_with("pop-in")),
        "{}",
        show(&r, &t)
    );
}

/// `card` mounted at tick 2 at rest with no `ENTER`, its pose `pose`;
/// `sized` gives its first frames a size spring.
fn posed(pose: Pose, sized: bool) -> RunTrace {
    let mut t = shape(8, move |k| {
        let mut v = vec![row("a", [0.0, 0.0, 10.0, 10.0])];
        if k >= 2 {
            let mut c = row("card", [20.0, 0.0, 100.0, 30.0]);
            if sized && k < 6 {
                c = c.mot(Motions::SIZE_SPRING).auth(Axes::W | Axes::H);
            }
            v.push(c);
        }
        v
    });
    t.nodes.get_mut("card").unwrap().enter = Some(pose);
    t.seal();
    t
}

#[test]
fn a_pose_with_nothing_to_play_and_a_size_pose_are_no_pop_in() {
    let sc = scenario("");
    let pop = |t: &RunTrace| {
        check(&sc, t)
            .failures(CheckId::Vanish)
            .iter()
            .any(|f| f.key.as_deref() == Some("card") && f.msg.starts_with("pop-in"))
    };
    // `enter { opacity: 1 }`: where it rests.
    let still = Pose {
        opacity: Some(1.0),
        ..Pose::default()
    };
    assert!(!pop(&posed(still, false)));
    // `enter { width: 56; height: 6 }`: the trace reads no axis of it,
    // and its size springs from its first frame.
    assert!(!pop(&posed(Pose::default(), true)));
    // The same size pose not playing, and a pose of opacity 0.5 skipped.
    assert!(pop(&posed(Pose::default(), false)));
    let half = Pose {
        opacity: Some(0.5),
        ..Pose::default()
    };
    assert!(pop(&posed(half, false)));
}

#[test]
fn a_shaped_text_overhanging_its_box_is_the_fonts_not_a_spill() {
    let sc = scenario("");
    // An icon glyph 4 px wider than its advance, drawn by its own layout,
    // whose ink reaches that far past the layout's box (eval-r3: the
    // overhang the probe records, `ov`).
    let t = shape(2, |_| {
        let mut r = text_row("t", 20.0, 24.0);
        r.text = Some("S".into());
        r.ov = Some([0.0, 5.0]);
        vec![r]
    });
    let r = check(&sc, &t);
    assert_eq!(status(&r, CheckId::Ink), Status::Pass, "{}", show(&r, &t));
    // The same ink from a layout standing in spills.
    let t = shape(2, |_| vec![text_row("t", 20.0, 24.0)]);
    let r = check(&sc, &t);
    assert!(fails_on(&r, CheckId::Ink, "t", "w"), "{}", show(&r, &t));
}

/// A ghost springing 120 px left over ticks 1..=8 as it exits, gone
/// from tick 9; `jump` sends it there in one tick.
fn leaving(jump: bool) -> RunTrace {
    shape(12, move |k| {
        let mut v = vec![row("a", [0.0, 0.0, 10.0, 10.0])];
        if k <= 8 {
            let p = if jump {
                if k == 0 { 0.0 } else { 1.0 }
            } else {
                ease(0.0, 1.0, k, 8)
            };
            let mut g = row("ghost", [100.0, 0.0, 50.0, 20.0])
                .at(100.0 - 120.0 * p, 0.0)
                .spring(-120.0 * p, 0.0);
            if k >= 1 {
                g = g.mot(Motions::EXIT | Motions::PROP_SPRING).auth(Axes::X);
                g.hidden = Some("inert".into());
            }
            v.push(g);
        }
        v
    })
}

#[test]
fn a_node_leaving_in_the_segment_travels_to_its_last_frame() {
    let sc = scenario("");
    let t = leaving(false);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = leaving(true);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "ghost", "x"),
        "{}",
        show(&r, &t)
    );
}

/// `child` (`enter { opacity: 0 }`) first drawn at tick 4 inside `card`;
/// `clipped`: the card is too short to reach it until then (its height
/// springing open, the child clipped out of it), else the card already
/// covers it. Drawn at rest, without `ENTER`. `clips`: the card clips
/// what it holds (eval-r3: a card that does not draws the child past its
/// box, so a frame does not drop its pose for being outside it).
fn under_clip(clipped: bool) -> RunTrace {
    under_card(clipped, true)
}

fn under_card(clipped: bool, clips: bool) -> RunTrace {
    let mut t = shape(10, move |k| {
        // The bar's root, which holds the card (and is its surface's
        // root: the surface ends at its box).
        let mut v = vec![
            row("a", [0.0, 0.0, 10.0, 10.0]),
            row("root", [0.0, 0.0, 300.0, 30.0]),
        ];
        if k >= 1 {
            let h = if clipped {
                (5.0 * k as f32).min(30.0)
            } else {
                30.0
            };
            v.push(row("card", [20.0, 0.0, 200.0, h]).mot(Motions::SIZE_SPRING));
        }
        if k >= 4 {
            // Within the bar (30 px tall), below the card's 15 px at k3.
            v.push(row("child", [20.0, 18.0, 100.0, 8.0]));
        }
        v
    });
    t.nodes.get_mut("child").unwrap().enter = Some(Pose {
        opacity: Some(0.0),
        ..Pose::default()
    });
    t.nodes.get_mut("card").unwrap().clips = clips;
    with_parents(t, &[("child", "card"), ("card", "root")])
}

#[test]
fn an_enter_dropped_out_of_view_is_no_pop_in() {
    let sc = scenario("");
    let pop = |t: &RunTrace| {
        check(&sc, t)
            .failures(CheckId::Vanish)
            .iter()
            .any(|f| f.key.as_deref() == Some("child") && f.msg.starts_with("pop-in"))
    };
    assert!(!pop(&under_clip(true)));
    let t = under_clip(false);
    assert!(pop(&t), "{}", show(&check(&sc, &t), &t));
    // (eval-r3) Outside a card that does not clip it is drawn all the
    // same: its first frame at rest skipped its pose.
    let t = under_card(true, false);
    assert!(pop(&t), "{}", show(&check(&sc, &t), &t));
}

/// `enter { opacity: 0 }` played (its first frame at 0.14, rising), the
/// node gone (hidden by its parent) before the segment's rest.
#[test]
fn an_enter_played_by_a_node_gone_before_the_rest_is_no_pop_in() {
    let sc = scenario("");
    let mut t = shape(10, |k| {
        let mut v = vec![row("a", [0.0, 0.0, 10.0, 10.0])];
        if (2..6).contains(&k) {
            v.push(
                row("n", [20.0, 0.0, 40.0, 20.0])
                    .op(ease(0.14, 1.0, k - 2, 8))
                    .mot(Motions::ENTER | Motions::OPACITY_SPRING)
                    .auth(Axes::OPACITY),
            );
        }
        v
    });
    t.nodes.get_mut("n").unwrap().enter = Some(Pose {
        opacity: Some(0.0),
        ..Pose::default()
    });
    t.seal();
    let r = check(&sc, &t);
    assert!(
        !r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("pop-in")),
        "{}",
        show(&r, &t)
    );
}

/// (eval-r3) A frame that drew nothing has no buffer commit, but its
/// regions go out with the bare commit after it: that commit is held to
/// it (a ghost's last frame asking for no input), not to the last frame
/// a buffer carried, and one that keeps the old regions still fails.
#[test]
fn regions_on_wire_holds_a_bare_commit_to_the_frame_that_drew_nothing() {
    let mut quiet = card_frame(2, 120, 0);
    quiet.commit = None;
    quiet.due = false;
    let bare = |w: i32| WireCommit {
        k: 2,
        surface: Some(2),
        input: Some(vec![[0, 0, w, 32]]),
        blur: vec![[0, 0, w, 32]],
        shown: Some(2),
        ..WireCommit::default()
    };
    let t = wired(
        vec![card_frame(1, 90, 0), quiet.clone()],
        vec![card_commit(1, 90), bare(120)],
    );
    assert_eq!(regions_on_wire(&t), []);
    let t = wired(
        vec![card_frame(1, 90, 0), quiet],
        vec![card_commit(1, 90), bare(90)],
    );
    let found = regions_on_wire(&t);
    assert!(
        found.iter().any(|f| f.msg.contains("input region")),
        "{found:?}"
    );
}

// --- eval-coverage-2

/// (eval-coverage-2) A node that leaves its surface and comes back in one
/// segment (a branch shown again, morphing from where another was drawn)
/// travels from where it came back: back at 0 and morphing to 100, where
/// it started the segment, its 45 px steps pass; back at 0 and home in
/// one tick still fails.
#[test]
fn a_node_that_leaves_and_comes_back_travels_from_where_it_came_back() {
    let sc = scenario("");
    let back = |xs: [f32; 3]| {
        shape(10, move |k| {
            let a = row("a", [100.0, 0.0, 20.0, 20.0]).laid_at(100.0, 0.0);
            let m = Motions::SHARED_MORPH;
            match k {
                0 => vec![a],
                1 => vec![a.mot(m)],
                2 => vec![],
                3 => vec![a.at(0.0, 0.0).mot(m)],
                4..=6 => vec![a.at(xs[k as usize - 4], 0.0).mot(m)],
                _ => vec![a],
            }
        })
    };
    let t = back([45.0, 80.0, 100.0]);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = back([100.0, 100.0, 100.0]);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "a", "x"),
        "{}",
        show(&r, &t)
    );
}

/// (integration-r4) A row a scroll moves by itself (`SCROLL`, a wheel
/// step's spring, or `FLING`, a lift's fling) moves: its jumps are held to
/// the per-tick bound, not noted as layout's. A wheel spring that snaps
/// its 150 px of travel in one tick fails; the same travel sprung over
/// several ticks passes.
#[test]
fn a_scroll_that_snaps_its_rows_fails_teleport() {
    for fling in [false, true] {
        rows_under_a_scroll(fling);
    }
}

fn rows_under_a_scroll(fling: bool) {
    let sc = scenario("");
    let build = |xs: [f32; 5]| {
        let mut t = shape(4, move |k| {
            let l = row("list", [0.0, 0.0, 300.0, 30.0]);
            let x = xs[k as usize];
            let m = match (k, fling) {
                (1, true) => Motions(Motions::SCROLL.0 | Motions::FLING.0),
                (1..=3, _) => Motions::SCROLL,
                _ => Motions::NONE,
            };
            let a = row("a", [0.0, 0.0, 20.0, 20.0]).at(x, 0.0).laid_at(x, 0.0);
            let mut a = a;
            a.emot = m.0;
            vec![l.mot(m), a]
        });
        t.nodes.get_mut("a").unwrap().parent = Some("list".into());
        t.seal();
        t
    };
    let t = build([0.0, 0.0, 150.0, 150.0, 150.0]);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "a", "x"),
        "fling {fling}: {}",
        show(&r, &t)
    );
    let t = build([0.0, 60.0, 110.0, 140.0, 150.0]);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "fling {fling}: {}",
        show(&r, &t)
    );
}

/// (integration-r4) A row of a windowed list shows only while it is in
/// the viewport, but travels with the content: its per-tick bound is the
/// span of the scroll's offset (`Frame::offsets`). Here the offset springs
/// 400 px while the row is seen for two frames 130 px apart, which a
/// travel of its own two frames would fail.
#[test]
fn a_row_seen_briefly_under_a_scroll_travels_with_its_content() {
    let sc = scenario("");
    let offsets = [0.0, 60.0, 200.0, 330.0, 390.0, 400.0];
    let mut t = shape(5, move |k| {
        let m = if (1..=4).contains(&k) {
            Motions::SCROLL
        } else {
            Motions::NONE
        };
        let l = row("list", [0.0, 0.0, 200.0, 200.0]).mot(m);
        let mut out = vec![l];
        if k == 2 || k == 3 {
            let y = 360.0 - offsets[k as usize];
            let mut a = row("a", [0.0, 0.0, 200.0, 30.0]).at(0.0, y).laid_at(0.0, y);
            a.emot = m.0;
            out.push(a);
        }
        out
    });
    t.nodes.get_mut("a").unwrap().parent = Some("list".into());
    for f in &mut t.frames {
        f.sizes.insert(1, [300.0, 400.0]);
        f.offsets.insert("list".into(), offsets[f.k as usize]);
    }
    t.seal();
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    for f in &mut t.frames {
        f.offsets.clear();
    }
    t.seal();
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "a", "y"),
        "{}",
        show(&r, &t)
    );
}

/// The reduced-motion twin of `shape`: its rest at `end`.
fn twin_of(end: u32, rows: impl Fn(u32) -> Vec<Row>) -> RunTrace {
    let mut t = shape(end, rows);
    t.scenario.reduced_motion = true;
    t
}

/// (eval-coverage-2) A node made again while the one it replaces still
/// exits takes the key with `~2`; with motion reduced the exit is over at
/// once and it takes the plain key. Shown alone under that base in both
/// runs, the two are compared as one node; shown beside a node of the
/// plain key, the `~2` one is its own.
#[test]
fn twin_compares_a_key_made_again_by_its_base() {
    let sc = scenario("");
    let at_rest = [10.0, 5.0, 20.0, 10.0];
    let t = shape(2, |k| match k {
        0 => vec![],
        _ => vec![row("|a.strand:3:5|0#0~2", at_rest)],
    });
    let twin = twin_of(2, |k| match k {
        0 => vec![],
        _ => vec![row("|a.strand:3:5|0#0", at_rest)],
    });
    let r = checks::evaluate(&sc, &t, Some(&twin), None, None);
    assert_eq!(status(&r, CheckId::Twin), Status::Pass, "{}", show(&r, &t));
    let both = shape(2, |k| match k {
        0 => vec![],
        _ => vec![
            row("|a.strand:3:5|0#0", at_rest),
            row("|a.strand:3:5|0#0~2", [40.0, 5.0, 20.0, 10.0]),
        ],
    });
    let r = checks::evaluate(&sc, &both, Some(&twin), None, None);
    assert!(
        r.failures(CheckId::Twin)
            .iter()
            .any(|f| f.key.as_deref() == Some("|a.strand:3:5|0#0~2")),
        "{}",
        show(&r, &both)
    );
}

/// (eval-coverage-2, integration-r4) `reduced_motion` flings nothing, so
/// what lies under a scroll that flung rests elsewhere by design and is
/// left out from the fling on; the same rest with no fling is a
/// difference, and so is a stuck node beside the scroll on its surface.
#[test]
fn twin_leaves_out_what_a_flung_scroll_holds() {
    let sc = scenario("");
    let build = |fling: bool, pill_x: f32| {
        let mut t = shape(3, move |k| {
            let l = row("list", [0.0, 0.0, 200.0, 30.0]);
            let m = match (k, fling) {
                (1 | 2, true) => Motions(Motions::SCROLL.0 | Motions::FLING.0),
                _ => Motions::NONE,
            };
            let x = [0.0, 40.0, 70.0, 80.0][k as usize];
            let mut a = row("row", [0.0, 0.0, 20.0, 20.0])
                .at(x, 0.0)
                .laid_at(x, 0.0);
            a.emot = m.0;
            let pill = row("pill", [250.0, 0.0, 20.0, 20.0]).at(pill_x, 0.0);
            vec![l.mot(m), a, pill]
        });
        t.nodes.get_mut("row").unwrap().parent = Some("list".into());
        t.seal();
        t
    };
    let twin = twin_of(3, |_| {
        vec![
            row("list", [0.0, 0.0, 200.0, 30.0]),
            row("row", [0.0, 0.0, 20.0, 20.0]),
            row("pill", [250.0, 0.0, 20.0, 20.0]),
        ]
    });
    let t = build(true, 250.0);
    let r = checks::evaluate(&sc, &t, Some(&twin), None, None);
    assert_eq!(status(&r, CheckId::Twin), Status::Pass, "{}", show(&r, &t));
    let t = build(false, 250.0);
    let r = checks::evaluate(&sc, &t, Some(&twin), None, None);
    assert!(fails_on(&r, CheckId::Twin, "row", "x"), "{}", show(&r, &t));
    let t = build(true, 262.0);
    let r = checks::evaluate(&sc, &t, Some(&twin), None, None);
    assert!(fails_on(&r, CheckId::Twin, "pill", "x"), "{}", show(&r, &t));
}

/// (eval-coverage-2) A node clipped out by an ancestor (`hidden:
/// clipped`) does not show: clipped for one frame and back, it vanished.
#[test]
fn a_node_clipped_for_a_frame_and_back_vanishes() {
    let sc = scenario("");
    let t = shape(6, |k| {
        let mut a = row("a", [10.0, 10.0, 10.0, 10.0]);
        if k == 2 {
            a.hidden = Some("clipped".into());
        }
        vec![a]
    });
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("vanish") && f.k == Some(2)),
        "{}",
        show(&r, &t)
    );
}

/// (integration-r4) A gliding row an ancestor's clip cuts out for a
/// frame (`hidden: clipped`, drawn whole but outside the card's clip, as
/// c-launcher-filter's row was) blinked: being carried does not excuse a
/// clip, only being carried off the surface does. The same glide off the
/// surface's edge and back left view by moving.
#[test]
fn a_gliding_row_clipped_for_a_frame_still_vanishes() {
    let sc = scenario("");
    let build = |clipped: bool| {
        shape(6, move |k| {
            let mut a = row("a", [10.0, 10.0, 10.0, 10.0]).mot(Motions::GLIDE);
            a.emot = Motions::GLIDE.0;
            if k == 2 {
                if clipped {
                    a.hidden = Some("clipped".into());
                } else {
                    a = a.at(-40.0, 10.0);
                }
            }
            vec![a]
        })
    };
    let t = build(true);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("vanish") && f.k == Some(2)),
        "{}",
        show(&r, &t)
    );
    let t = build(false);
    let r = check(&sc, &t);
    assert!(
        !r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("vanish")),
        "{}",
        show(&r, &t)
    );
}

/// (eval-coverage-2) A row a scroll carries past its viewport by itself
/// (`SCROLL`) may show for one frame; and a step that acts inside a
/// segment, not only its first, takes a node out (a second `scroll`).
#[test]
fn a_flash_under_a_scroll_or_a_later_step_passes() {
    let t = blink(|k| k != 3, Motions::SCROLL);
    assert_eq!(
        status(&check(&scenario(""), &t), CheckId::Vanish),
        Status::Pass
    );
    let text = "id = \"synth\"\n=== shell.strand\nbar Top { height: 30 }\n=== steps\nrest\npointer 5,5\nscroll 1\nscroll -1\nrest\n";
    let file = eval_root().join("scenarios/regressions/synth.scn");
    let sc = Scenario::parse(text, &file).unwrap_or_else(|e| panic!("{e}"));
    let line = |s: &str| sc.steps.iter().find(|st| st.text == s).unwrap().line;
    let mut t = blink(|k| k != 3, Motions(0));
    assert!(
        check(&sc, &t)
            .failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("flash")),
        "a flash with no step"
    );
    for (k, s) in [(3, "scroll 1"), (4, "scroll -1")] {
        t.events.push(EventRec {
            k,
            line: line(s),
            text: s.into(),
            segment: Some(1),
            ..Default::default()
        });
    }
    t.seal();
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Vanish),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

/// (eval-coverage-2) A list's rows scrolling (`SCROLL`, inherited) are
/// laid out at the offset each frame, laid where drawn: still held to
/// each other's edges.
#[test]
fn tiling_holds_rows_under_a_scroll() {
    let sc = scenario("");
    let mut t = flush(42.4, 43.2);
    for f in &mut t.frames {
        for r in &mut f.n {
            r.emot = Motions::SCROLL.0;
        }
    }
    t.seal();
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Tiling, "a", "x") || fails_on(&r, CheckId::Tiling, "b", "x"),
        "{}",
        show(&r, &t)
    );
}

/// (eval-coverage-2, integration-r4) A `swipe` acts on every tick of its
/// span on what lies under the scroll under the pointer: a row gone at
/// the swipe's second tick and back at its third (a 50 ms swipe is three
/// input ticks at 60 Hz, after the tick it starts at) was moved by the
/// fingers, not lost. The same blink once the swipe has ended still
/// vanishes, and so does one of a node beside the scroll during it, or
/// of the row during a `drag` (which moves a pointer, not rows).
#[test]
fn a_swipe_acts_over_its_span_on_the_scroll_it_moves() {
    let text = "id = \"synth\"\n=== shell.strand\nbar Top { height: 30 }\n=== steps\nrest\npointer 5,5\nswipe 60 over 50ms\ndrag 5,5 -> 40,5 over 50ms\nrest\n";
    let file = eval_root().join("scenarios/regressions/synth.scn");
    let sc = Scenario::parse(text, &file).unwrap_or_else(|e| panic!("{e}"));
    let line = |w: &str| {
        sc.steps
            .iter()
            .find(|st| st.text.starts_with(w))
            .unwrap()
            .line
    };
    let build = |step: &str, who: &'static str, gone: u32| {
        let mut t = shape(6, move |k| {
            let l = row("list", [0.0, 0.0, 200.0, 30.0]);
            let a = row("a", [10.0, 10.0, 10.0, 10.0]);
            let p = row("pill", [250.0, 10.0, 10.0, 10.0]);
            let hide = |r: Row, me: &str| if k == gone && who == me { r.op(0.0) } else { r };
            vec![l, hide(a, "a"), hide(p, "pill")]
        });
        t.nodes.get_mut("a").unwrap().parent = Some("list".into());
        t.nodes.get_mut("list").unwrap().kind = "list".into();
        for f in &mut t.frames {
            f.ptr = Some(strand_eval::trace::PtrRec {
                s: 1,
                at: [5.0, 5.0],
            });
        }
        t.events.push(EventRec {
            k: 1,
            line: line(step),
            text: step.into(),
            segment: None,
            ..Default::default()
        });
        t.seal();
        t
    };
    let vanished = |t: &RunTrace| {
        check(&sc, t)
            .failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("vanish"))
    };
    let t = build("swipe", "a", 3);
    assert!(!vanished(&t), "{}", show(&check(&sc, &t), &t));
    for (step, who, gone) in [("swipe", "a", 5), ("swipe", "pill", 3), ("drag", "a", 3)] {
        let t = build(step, who, gone);
        assert!(
            vanished(&t),
            "{step} {who} k{gone}: {}",
            show(&check(&sc, &t), &t)
        );
    }
}

// --- (eval-rules-2) continuity, contain's held and shadow, coherence's drag

use std::time::Duration;

use strand_eval::paint::PaintRec;
use strand_eval::trace::{CurveRec, PtrRec, RollRec, SpringRec, StartRec};
use strand_scene::motion::{Curve, Motion, MotionView, Spring};

/// A frame's time in [`shape`]'s traces.
fn tick(k: u32) -> Duration {
    Duration::from_nanos(1_000_000_000 + u64::from(k) * 16_666_667)
}

/// What the probe records of a sample: the motion before it (`pre`) and
/// the value drawn.
fn sample_rec(key: &str, of: &str, pre: &MotionView<1>, v: [f32; 1]) -> SpringRec {
    let (to, c) = match pre.pending {
        Some((t, c, _)) => (t, c),
        None => (pre.target, pre.curve),
    };
    SpringRec {
        key: key.into(),
        s: 1,
        of: of.into(),
        v: v.to_vec(),
        to: to.to_vec(),
        c: CurveRec::of(&c),
        eps: pre.eps.to_vec(),
        rest: (pre.curve == Curve::Instant).then(|| pre.target.to_vec()),
        start: pre.pending.map(|(_, _, shift)| StartRec {
            last: pre.last.map(|l| l.as_nanos() as u64),
            shift: if shift == [0.0] {
                Vec::new()
            } else {
                shift.to_vec()
            },
        }),
        ..SpringRec::default()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Fault {
    None,
    /// A retarget that starts again from rest where it was.
    FromRest,
    /// A change started `START_LEAD` before its first frame on a 144 Hz
    /// surface (as at 60 Hz).
    LeadMax,
    /// The way in flight dropped for a fresh one at rest at zero.
    Dropped,
    /// The last frame drawn one frame short of settling.
    Short,
}

/// A pill's `x` springing to 180 from tick 1, sent back to 0 at tick 4,
/// sampled as the renderer samples it (`Motion::sample_frame`, each
/// tick's surface period `period`), drawn wrong as `fault` says.
fn pill_springs(fault: Fault, period: Duration) -> RunTrace {
    let curve = Curve::Spring(Spring::new(170.0, 0.8).unwrap());
    let mut m = Motion::rest([0.0], 0.05).sampled_at(Some(tick(0)));
    let end = 240;
    let mut recs: Vec<(SpringRec, bool)> = Vec::new();
    for k in 0..=end {
        match k {
            1 => m.retarget([180.0], curve),
            4 => m.retarget([0.0], curve),
            _ => {}
        }
        let pre = m.view();
        let lead = if fault == Fault::LeadMax && k == 1 {
            Duration::from_micros(16_667)
        } else {
            period
        };
        if k == 4 && fault == Fault::FromRest {
            // The velocity thrown away: a fresh way from where it is.
            let here = m.peek(tick(3));
            m = Motion::rest(here, 0.05).sampled_at(Some(tick(3)));
            m.retarget([0.0], curve);
        }
        if k == 4 && fault == Fault::Dropped {
            m = Motion::rest([0.0], 0.05).sampled_at(Some(tick(3)));
        }
        let pre = if k == 4 && fault == Fault::Dropped {
            m.view()
        } else {
            pre
        };
        let mut v = m.sample_frame(tick(k), lead);
        let moving = !m.is_settled(tick(k));
        let mut rec = sample_rec("pill", "x", &pre, v);
        if fault == Fault::Short && !moving && pre.curve != Curve::Instant {
            v = [v[0] + 0.3];
            rec.v = v.to_vec();
        }
        recs.push((rec, moving));
        if !moving && k > 4 {
            break;
        }
    }
    assert!(!recs.last().unwrap().1, "settles within the trace");
    let n = recs.len() as u32 - 1;
    let mut t = shape(n, |_| vec![row("pill", [10.0, 8.0, 40.0, 12.0])]);
    for (f, (rec, moving)) in t.frames.iter_mut().zip(recs) {
        f.period.insert(1, period.as_nanos() as u64);
        if moving {
            f.wants = vec![1];
        }
        if f.k > 0 {
            f.sp.push(rec);
        }
    }
    t.frames[0].sp.clear();
    t.seal();
    t
}

fn continuity_fails_with(t: &RunTrace, word: &str) -> bool {
    let sc = scenario("");
    check(&sc, t)
        .failures(CheckId::Continuity)
        .iter()
        .any(|f| f.key.as_deref() == Some("pill") && f.msg.starts_with(word))
}

/// (launcher-flip-pass) A FLIP glide shifted 31 px before a frame's
/// first sample, then -31 px by a pass laid out after it (a text that
/// arrived) and sampled again at the same time: the frame's changes
/// start together, one refresh before it, so the glide rests at 0.
/// `lead_again` is how far before the frame the second sample starts
/// what it resolves (none: the change started at the frame itself).
fn glide_sampled_twice(lead_again: Duration) -> RunTrace {
    let period = Duration::from_nanos(16_666_667);
    let curve = Curve::Spring(Spring::new(3000.0, 0.75).unwrap());
    let mut m = Motion::rest([0.0, 0.0], 0.05).sampled_at(Some(tick(0)));
    let rec = |pre: &MotionView<2>, v: [f32; 2]| {
        let (to, c) = match pre.pending {
            Some((t, c, _)) => (t, c),
            None => (pre.target, pre.curve),
        };
        SpringRec {
            key: "pill".into(),
            s: 1,
            of: "glide".into(),
            v: v.to_vec(),
            to: to.to_vec(),
            c: CurveRec::of(&c),
            eps: pre.eps.to_vec(),
            rest: (pre.curve == Curve::Instant).then(|| pre.target.to_vec()),
            start: pre.pending.map(|(_, _, shift)| StartRec {
                last: pre.last.map(|l| l.as_nanos() as u64),
                shift: shift.to_vec(),
            }),
            ..SpringRec::default()
        }
    };
    let mut frames: Vec<Vec<SpringRec>> = vec![Vec::new()];
    m.shift([0.0, 31.0], curve);
    let pre = m.view();
    let first = rec(&pre, m.sample_frame(tick(1), period));
    m.shift([0.0, -31.0], curve);
    let pre = m.view();
    let second = rec(&pre, m.sample_frame(tick(1), lead_again));
    frames.push(vec![first, second]);
    for k in 2..40 {
        let pre = m.view();
        frames.push(vec![rec(&pre, m.sample_frame(tick(k), period))]);
    }
    let mut t = shape(39, |_| vec![row("pill", [10.0, 8.0, 40.0, 12.0])]);
    for (f, recs) in t.frames.iter_mut().zip(frames) {
        f.period.insert(1, period.as_nanos() as u64);
        f.sp = recs;
    }
    t.seal();
    t
}

#[test]
fn continuity_starts_a_frames_second_sample_with_its_first() {
    let sc = scenario("");
    // As the renderer samples it: the two shifts start together.
    let t = glide_sampled_twice(Duration::from_nanos(16_666_667));
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Continuity),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    // The second started at the frame: the glide springs past where it
    // rested and back, which the way of a change started one refresh
    // before does not draw.
    let t = glide_sampled_twice(Duration::ZERO);
    assert!(continuity_fails_with(&t, ""), "{}", {
        show(&check(&sc, &t), &t)
    });
}

/// The way a renderer samples, retargeted mid-flight and settled, is
/// the way the check works out, at 60 and 144 Hz.
#[test]
fn continuity_passes_a_spring_retargeted_mid_flight() {
    let sc = scenario("");
    for period in [
        Duration::from_nanos(16_666_667),
        Duration::from_nanos(6_944_444),
    ] {
        let t = pill_springs(Fault::None, period);
        assert!(t.frames.iter().filter(|f| !f.sp.is_empty()).count() > 10);
        let r = check(&sc, &t);
        assert_eq!(
            status(&r, CheckId::Continuity),
            Status::Pass,
            "{}",
            show(&r, &t)
        );
    }
}

/// (theme-colours) A timed way whose target moves every frame with no
/// change started, as the renderer steers it (`steers`), or drawn where
/// the curve to the new target alone would put it: ahead of a value that
/// goes on from where it was. The check follows the first and fails the
/// second, so it holds such a way and does not just let it go. The target
/// still moves in the frame its time is up in, so it comes to rest a little
/// past where the last frame had it going, and so does one whose target
/// stood still (`by`) and sets off in that frame (`last`), a theme changed
/// as a fill lands. Put to rest earlier (`stops`), or in that frame but
/// half its way off, the way was dropped.
#[test]
fn continuity_follows_a_timed_way_to_a_moving_target() {
    let sc = scenario("");
    let curve = Curve::Timed {
        duration: Duration::from_millis(200),
        easing: strand_scene::Easing::STANDARD,
    };
    let period = Duration::from_nanos(16_666_667);
    for (steers, stops, by, last, good) in [
        (true, 99, 10.0, 10.0, true),
        (false, 99, 10.0, 10.0, false),
        (true, 6, 10.0, 10.0, false),
        (true, 99, 0.0, 0.0, true),
        (true, 99, 0.0, 10.0, true),
        (true, 99, 0.0, 50.0, false),
    ] {
        let mut m = Motion::rest([0.0], 0.002).sampled_at(Some(tick(0)));
        let mut t = shape(20, |_| vec![row("pill", [10.0, 8.0, 40.0, 12.0])]);
        for (k, f) in t.frames.iter_mut().enumerate().skip(1) {
            let to = [100.0 + by * k as f32];
            if k == 1 {
                m.retarget(to, curve);
            } else if m.is_settled(tick(k as u32 - 1)) {
                break;
            } else if k == stops || m.is_settled(tick(k as u32)) {
                m.snap([to[0] - by + last]);
            } else {
                m.steer(to, curve);
            }
            let pre = m.view();
            let mut v = m.sample_frame(tick(k as u32), period);
            if !steers {
                let p = (k as f32 * 16.666_667 / 200.0).min(1.0);
                v = [to[0] * strand_scene::motion::ease(strand_scene::Easing::STANDARD, p)];
            }
            f.period.insert(1, period.as_nanos() as u64);
            f.sp = vec![sample_rec("pill", "x", &pre, v)];
            if !m.is_settled(tick(k as u32)) {
                f.wants = vec![1];
            }
        }
        let seen = t.frames.iter().filter(|f| !f.sp.is_empty()).count();
        assert!(seen >= stops.min(11));
        t.seal();
        let r = check(&sc, &t);
        let want = if good { Status::Pass } else { Status::Fail };
        assert_eq!(
            status(&r, CheckId::Continuity),
            want,
            "steers {steers}, stops {stops}, by {by}, last {last}: {}",
            show(&r, &t)
        );
    }
}

/// design.md: "Retargeting mid-flight keeps velocity, so interrupted
/// animations never jolt".
#[test]
fn continuity_fails_a_retarget_that_starts_again_from_rest() {
    let t = pill_springs(Fault::FromRest, Duration::from_nanos(16_666_667));
    assert!(continuity_fails_with(&t, "velocity"), "{}", {
        let sc = scenario("");
        show(&check(&sc, &t), &t)
    });
}

/// A way in flight replaced by one at rest is a jump, not a retarget.
#[test]
fn continuity_fails_a_way_dropped_in_flight() {
    let t = pill_springs(Fault::Dropped, Duration::from_nanos(16_666_667));
    assert!(continuity_fails_with(&t, "velocity"), "{}", {
        let sc = scenario("");
        show(&check(&sc, &t), &t)
    });
}

/// decisions.md first-frame-lead: a change starts one refresh of its
/// surface before its first frame, at 144 Hz 6.9 ms, not 16.7.
#[test]
fn continuity_fails_a_change_started_a_60_hz_frame_early_at_144_hz() {
    let t = pill_springs(Fault::LeadMax, Duration::from_nanos(6_944_444));
    assert!(continuity_fails_with(&t, "start"), "{}", {
        let sc = scenario("");
        show(&check(&sc, &t), &t)
    });
}

/// A surface that stops wanting frames shows its last frame: a motion
/// drawn short of its target there stays short.
#[test]
fn continuity_fails_a_motion_left_short_of_its_target() {
    let t = pill_springs(Fault::Short, Duration::from_nanos(16_666_667));
    let sc = scenario("");
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Continuity)
            .iter()
            .any(|f| f.msg.contains("short of its target")),
        "{}",
        show(&r, &t)
    );
}

/// A node drawn for the first time springs only what its enter pose sets
/// (decisions.md m4-effects-finish).
#[test]
fn continuity_fails_a_new_node_springing_a_prop_its_pose_does_not_set() {
    let sc = scenario("");
    let curve = Curve::Spring(Spring::new(170.0, 0.8).unwrap());
    for (pose_sets_it, fails) in [(true, false), (false, true)] {
        let mut m = Motion::rest([0.0], 0.002).sampled_at(Some(tick(0)));
        m.retarget([1.0], curve);
        let pre = m.view();
        let v = m.sample_frame(tick(1), Duration::from_nanos(16_666_667));
        let mut rec = sample_rec("pill", "opacity", &pre, v);
        rec.enter = Some(pose_sets_it);
        let mut t = shape(1, |_| vec![row("pill", [10.0, 8.0, 40.0, 12.0])]);
        t.frames[1].sp.push(rec);
        t.frames[1].wants = vec![1];
        t.seal();
        let r = check(&sc, &t);
        assert_eq!(
            r.failures(CheckId::Continuity)
                .iter()
                .any(|f| f.msg.starts_with("first frame")),
            fails,
            "{}",
            show(&r, &t)
        );
    }
}

/// An interrupted roll rolls on from the nearer of its two texts
/// (design.md "Rolling numbers", effects/roll.rs).
#[test]
fn continuity_holds_an_interrupted_roll_to_the_text_on_screen() {
    let sc = scenario("");
    let roll = |p_before: f32, was: f32, from: &str| {
        let mut t = shape(2, |_| vec![row("num", [10.0, 8.0, 20.0, 14.0])]);
        t.frames[1].rolls.push(RollRec {
            key: "num".into(),
            from: Some("41".into()),
            to: Some("42".into()),
            p: p_before,
            was: None,
        });
        t.frames[2].rolls.push(RollRec {
            key: "num".into(),
            from: Some(from.into()),
            to: Some("43".into()),
            p: 0.1,
            was: Some((Some("41".into()), Some("42".into()), was)),
        });
        t.seal();
        check(&sc, &t)
    };
    // A fifth of the way: "41" is on screen.
    assert_eq!(
        status(&roll(0.2, 0.2, "41"), CheckId::Continuity),
        Status::Pass
    );
    let r = roll(0.2, 0.2, "42");
    assert!(
        r.failures(CheckId::Continuity)
            .iter()
            .any(|f| f.msg.starts_with("roll")),
        "{:?}",
        r.failures(CheckId::Continuity)
    );
    // Nine tenths: "42".
    assert_eq!(
        status(&roll(0.85, 0.9, "42"), CheckId::Continuity),
        Status::Pass
    );
    assert!(
        !roll(0.85, 0.9, "41")
            .failures(CheckId::Continuity)
            .is_empty()
    );
    // The frame before showed the other side of half way: either text.
    assert_eq!(
        status(&roll(0.45, 0.55, "41"), CheckId::Continuity),
        Status::Pass
    );
}

/// A row collapsing (its height springing 30 to 6) over a 20 px text:
/// clipped, or not.
fn collapsing(clipped: bool, exit_pose: bool, rotate: f32) -> RunTrace {
    let mut t = shape(6, |k| {
        let h = 30.0 - 4.0 * k as f32;
        let mut toast = row("toast", [10.0, 0.0, 200.0, h]);
        toast.rotate = rotate;
        let m = if exit_pose {
            Motions::EXIT
        } else {
            Motions::SIZE_SPRING
        };
        toast = toast.mot(m);
        let mut text = row("text", [20.0, 5.0, 80.0, 20.0]);
        if clipped {
            text.clip = Some([10.0, 0.0, 200.0, h]);
        }
        text.mot = if exit_pose { Motions::EXIT.0 } else { 0 };
        vec![toast, text]
    });
    t.nodes.get_mut("text").unwrap().parent = Some("toast".into());
    if exit_pose {
        t.nodes.get_mut("toast").unwrap().exit = Some(Pose {
            h: Some(0.0),
            ..Pose::default()
        });
    }
    t.seal();
    t
}

/// decisions.md wave3-pixels p2: "a node whose size springs clips its
/// content while it does (a collapsing toast hides what no longer
/// fits)", and exit-height0: one exiting to a size clips until it goes.
#[test]
fn contain_holds_what_a_collapsing_box_lays_out_inside_it() {
    let sc = scenario("");
    for exit_pose in [false, true] {
        let t = collapsing(true, exit_pose, 0.0);
        let r = check(&sc, &t);
        assert_eq!(
            status(&r, CheckId::Contain),
            Status::Pass,
            "{}",
            show(&r, &t)
        );
        let t = collapsing(false, exit_pose, 0.0);
        let r = check(&sc, &t);
        assert!(
            r.failures(CheckId::Contain)
                .iter()
                .any(|f| f.key.as_deref() == Some("text") && f.msg.starts_with("held")),
            "{}",
            show(&r, &t)
        );
    }
    // Turned, its clip reaches the trace as a bounding box: not held.
    let t = collapsing(false, false, 8.0);
    let r = check(&sc, &t);
    assert!(
        !r.failures(CheckId::Contain)
            .iter()
            .any(|f| f.msg.starts_with("held")),
        "{}",
        show(&r, &t)
    );
}

/// A card at rest with a shadow reaching `reach` px past its left edge
/// on a bar whose buffer starts at the card's left edge.
fn shadowed(reach: f32, cuts: u8, m: Motions) -> RunTrace {
    let mut t = shape(2, |_| {
        let mut card = row("card", [0.0, 4.0, 100.0, 20.0]).mot(m);
        card.paint = Some(PaintRec {
            sh: vec![format!("00000080@{},0,{},28", -reach, 100.0 + 2.0 * reach)],
            ..PaintRec::default()
        });
        vec![card]
    });
    for f in &mut t.frames {
        if cuts != 0 {
            f.cuts.insert(1, cuts);
        }
    }
    t.seal();
    t
}

/// design.md: "Shadows enlarge the buffer but not the input region": a
/// shadow at rest is drawn inside its buffer, but on a side the
/// author's geometry lays at the output's edge.
#[test]
fn contain_holds_a_shadow_at_rest_inside_its_buffer() {
    let sc = scenario("");
    let r = check(&sc, &shadowed(0.0, 0, Motions(0)));
    assert_eq!(status(&r, CheckId::Contain), Status::Pass);
    let t = shadowed(6.0, 0, Motions(0));
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Contain, "card", "left"),
        "{}",
        show(&r, &t)
    );
    // Its left side anchored where the margin caps the overhang.
    let r = check(&sc, &shadowed(6.0, 8, Motions(0)));
    assert_eq!(status(&r, CheckId::Contain), Status::Pass);
    // Gliding: the overhang is the one at rest (m6-owner-fixes bug 9).
    let r = check(&sc, &shadowed(6.0, 0, Motions::GLIDE));
    assert_eq!(status(&r, CheckId::Contain), Status::Pass);
}

/// decisions.md wave3-pixels p3: a dragged slider draws the drag, its
/// knob under the pointer.
#[test]
fn coherence_holds_a_dragged_knob_under_the_pointer() {
    let sc = scenario("");
    let slider = |knob_x: f32, pointer: f32| {
        let mut t = shape(2, |_| {
            let mut s = row("knob", [10.0, 7.0, 120.0, 16.0]);
            s.paint = Some(PaintRec {
                pt: vec![
                    "0,6,120,4".into(),
                    "0,6,40,4".into(),
                    format!("{knob_x},0,16,16"),
                ],
                ..PaintRec::default()
            });
            vec![s]
        });
        for f in &mut t.frames {
            f.ptr = Some(PtrRec {
                s: 1,
                at: [pointer, 15.0],
            });
            f.drags.insert("knob".into(), 0.3);
        }
        t.seal();
        check(&sc, &t)
    };
    // Knob centre 10 + 32 + 8 = 50 under a pointer at 50.
    assert_eq!(
        status(&slider(32.0, 50.0), CheckId::Coherence),
        Status::Pass
    );
    let r = slider(26.0, 50.0);
    assert!(
        r.failures(CheckId::Coherence)
            .iter()
            .any(|f| f.msg.starts_with("drag")),
        "{:?}",
        r.failures(CheckId::Coherence)
    );
    // Past the end, the knob stops a radius in.
    assert_eq!(
        status(&slider(104.0, 200.0), CheckId::Coherence),
        Status::Pass
    );
}

/// (slider-shape) A slider with no knob (`knob: 0`) is not held: its
/// last part is its filled part, whose middle is nowhere near the
/// pointer at its end.
#[test]
fn coherence_does_not_hold_a_slider_with_no_knob() {
    let sc = scenario("");
    let slider = |knob: Option<f64>| {
        let mut t = shape(2, |_| {
            let mut s = row("bar", [10.0, 7.0, 120.0, 8.0]);
            s.paint = Some(PaintRec {
                pt: vec!["0,0,36,8".into()],
                ..PaintRec::default()
            });
            vec![s]
        });
        for f in &mut t.frames {
            f.ptr = Some(PtrRec {
                s: 1,
                at: [46.0, 11.0],
            });
            f.drags.insert("bar".into(), 0.3);
            f.ui.insert(
                "bar".into(),
                strand_eval::trace::UiRec {
                    s: 1,
                    knob: knob.map(serde_json::Value::from),
                    ..Default::default()
                },
            );
        }
        t.seal();
        check(&sc, &t)
    };
    assert_eq!(status(&slider(Some(0.0)), CheckId::Coherence), Status::Pass);
    // Read as a knob, the same part is one centred 18 px from the pointer.
    let r = slider(None);
    assert!(
        r.failures(CheckId::Coherence)
            .iter()
            .any(|f| f.msg.starts_with("drag")),
        "{:?}",
        r.failures(CheckId::Coherence)
    );
}

// --- (eval-false-alarms) travel, a node's own move, identity, scrolls

/// A scenario whose steps are `steps`, and the line of its `n`th step.
fn scenario_steps(steps: &str) -> Scenario {
    let text =
        format!("id = \"synth\"\n=== shell.strand\nbar Top {{ height: 30 }}\n=== steps\n{steps}");
    let file = eval_root().join("scenarios/regressions/synth.scn");
    Scenario::parse(&text, &file).unwrap_or_else(|e| panic!("{e}"))
}

/// An offset spring sent out to 120 px and turned back home by a second
/// change at tick 5 of the same segment: no net travel, but its way
/// starts again where the second change found it, so its 45 px steps
/// are within 0.75 of its 120 px excursion. Without that second change
/// recorded (the same drawn path with nothing turning it back) the
/// steps are a jump.
#[test]
fn a_spring_turned_back_by_a_later_change_travels_its_excursion() {
    let sc = scenario_steps("rest\nscroll 1\nframes 4\nscroll -1\nrest\n");
    let line = sc.steps[3].line;
    let path = [0.0, 45.0, 90.0, 115.0, 120.0, 75.0, 30.0, 5.0];
    let build = |turned: bool| {
        let mut t = shape(10, |k| {
            let a = row("a", [0.0, 0.0, 20.0, 20.0]);
            match path.get(k as usize) {
                Some(x) if k > 0 => vec![
                    a.at(*x, 0.0)
                        .spring(*x, 0.0)
                        .mot(Motions::PROP_SPRING)
                        .auth(Axes::X),
                ],
                _ => vec![a],
            }
        });
        if turned {
            t.events.push(strand_eval::trace::EventRec {
                k: 5,
                line,
                text: "scroll -1".into(),
                segment: Some(1),
                ..Default::default()
            });
        }
        t.seal();
        t
    };
    let t = build(true);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = build(false);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "a", "x"),
        "{}",
        show(&r, &t)
    );
}

/// A node that leaves its surface and comes back in the segment (a
/// morph reversed home, a branch shown again) travels from where it
/// shows again: back at 200 and springing home in 45 px steps passes.
/// Never gone, the same 200 is a jump from where it was drawn.
#[test]
fn a_node_back_on_its_surface_travels_from_where_it_shows_again() {
    let sc = scenario("");
    let build = |gone: bool| {
        shape(9, move |k| {
            let a = row("a", [0.0, 0.0, 20.0, 20.0]);
            let m = |x: f32| {
                a.clone()
                    .at(x, 0.0)
                    .spring(x, 0.0)
                    .mot(Motions::PROP_SPRING)
                    .auth(Axes::X)
            };
            match k {
                2 | 3 if gone => vec![],
                2 | 3 => vec![m(0.0)],
                4 => vec![m(200.0)],
                5 => vec![m(155.0)],
                6 => vec![m(110.0)],
                7 => vec![m(65.0)],
                8 => vec![m(20.0)],
                _ => vec![a],
            }
        })
    };
    let t = build(true);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = build(false);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "a", "x"),
        "{}",
        show(&r, &t)
    );
}

/// A glide ending while its parent's layout snaps 15 px (a held
/// surface's root placed where its smaller box will be): the child is
/// carried by its parent's move, which is the parent's to answer for,
/// so its glide was not retargeted. The same 15 px laid move of its own,
/// with its parent still, is a retarget.
#[test]
fn a_glide_carried_by_its_parents_layout_is_not_retargeted() {
    let sc = scenario("");
    let build = |parent_moves: bool| {
        let mut t = shape(8, move |k| {
            let px = if parent_moves && k >= 3 { 15.0 } else { 0.0 };
            let p = row("p", [0.0, 0.0, 200.0, 30.0])
                .laid_at(px, 0.0)
                .at(px, 0.0);
            let c = row("c", [0.0, 0.0, 20.0, 20.0]);
            let g = Motions::GLIDE;
            let c = match k {
                0 => c,
                1 => c.laid_at(40.0, 0.0).at(10.0, 0.0).mot(g),
                2 => c.laid_at(40.0, 0.0).at(25.0, 0.0).mot(g),
                3 => c.laid_at(55.0, 0.0).at(40.0, 0.0).mot(g),
                4 => c.laid_at(55.0, 0.0).at(50.0, 0.0).mot(g),
                5 => c.laid_at(55.0, 0.0).at(54.0, 0.0).mot(g),
                _ => c.laid_at(55.0, 0.0).at(55.0, 0.0),
            };
            vec![p, c]
        });
        t.nodes.get_mut("c").unwrap().parent = Some("p".into());
        t.seal();
        t
    };
    let t = build(true);
    let r = check(&sc, &t);
    assert!(
        !r.failures(CheckId::Teleport)
            .iter()
            .any(|f| f.key.as_deref() == Some("c")),
        "{}",
        show(&r, &t)
    );
    let t = build(false);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Teleport)
            .iter()
            .any(|f| f.key.as_deref() == Some("c") && f.msg.starts_with("retarget")),
        "{}",
        show(&r, &t)
    );
}

/// On x and y a fade or a colour spring paints inside a box and never
/// moves it: a layout snap under a meter's level spring is noted, not
/// failed; under an offset spring on x it is a jump.
#[test]
fn a_layout_snap_under_a_colour_spring_is_noted_not_failed() {
    let sc = scenario("");
    let build = |m: Motions, a: Axes| {
        shape(4, move |k| {
            let r = row("meter", [11.0, 0.0, 120.0, 6.0]);
            match k {
                0 => vec![r],
                _ => vec![r.laid_at(60.0, 0.0).at(60.0, 0.0).mot(m).auth(a)],
            }
        })
    };
    let paint = Motions(Motions::PROP_SPRING.0 | Motions::FILL_SPRING.0);
    let t = build(paint, Axes::NONE);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let tp = r.results.iter().find(|c| c.check == "teleport").unwrap();
    assert!(
        tp.findings
            .iter()
            .any(|f| f.sev == Sev::Info && f.msg.starts_with("jump")),
        "{}",
        show(&r, &t)
    );
    let t = build(Motions::PROP_SPRING, Axes::X);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "meter", "x"),
        "{}",
        show(&r, &t)
    );
}

/// Rows a scroll's spring lays out anew each frame, past where they rest
/// and back (a wheel reversed mid-spring, here across), travel their way:
/// every frame the scroll moves lays them out for a reason. The same
/// excursion with no scroll moving is out of its way.
#[test]
fn rows_under_a_moving_scroll_travel_where_it_lays_them() {
    let sc = scenario("");
    let xs = [0.0, 30.0, 60.0, 80.0, 70.0, 55.0, 47.0];
    let build = |scrolling: bool| {
        let mut t = shape(9, |k| {
            let l = row("list", [0.0, 0.0, 300.0, 30.0]);
            let x = xs.get(k as usize).copied().unwrap_or(45.0);
            let c = row("c", [0.0, 2.0, 60.0, 26.0]).laid_at(x, 2.0).at(x, 2.0);
            vec![l, c]
        });
        t.nodes.get_mut("c").unwrap().parent = Some("list".into());
        if scrolling {
            // The list's own SCROLL, and with its ancestors' on the row
            // under it, as the probe reports a scroll moving by itself.
            for f in &mut t.frames {
                if (1..=6).contains(&f.k) {
                    for r in &mut f.n {
                        if r.key == "list" {
                            r.mot |= Motions::SCROLL.0;
                        }
                        r.emot |= Motions::SCROLL.0;
                    }
                }
            }
        }
        t.seal();
        t
    };
    let t = build(true);
    let r = check(&sc, &t);
    for c in [CheckId::Envelope, CheckId::Bystander, CheckId::Teleport] {
        assert_eq!(status(&r, c), Status::Pass, "{c:?}: {}", show(&r, &t));
    }
    let t = build(false);
    let r = check(&sc, &t);
    assert!(
        [CheckId::Envelope, CheckId::Bystander]
            .iter()
            .any(|c| fails_on(&r, *c, "c", "x")),
        "{}",
        show(&r, &t)
    );
}

/// A row a scroll's spring carries past its surface's top edge for a
/// tick and back left view by moving: no blink. Out of view with
/// nothing moving it, it vanished.
#[test]
fn a_row_scrolled_past_the_edge_and_back_does_not_vanish() {
    let sc = scenario("");
    let build = |scrolling: bool| {
        let mut t = shape(6, |k| {
            let l = row("list", [0.0, 0.0, 200.0, 30.0]);
            let y = match k {
                2 => -20.0,
                _ => 5.0,
            };
            vec![l, row("c", [0.0, y, 60.0, 15.0])]
        });
        t.nodes.get_mut("c").unwrap().parent = Some("list".into());
        if scrolling {
            // The list's own SCROLL, and with its ancestors' on the row
            // under it, as the probe reports a scroll moving by itself.
            for f in &mut t.frames {
                if (1..=3).contains(&f.k) {
                    for r in &mut f.n {
                        if r.key == "list" {
                            r.mot |= Motions::SCROLL.0;
                        }
                        r.emot |= Motions::SCROLL.0;
                    }
                }
            }
        }
        t.seal();
        t
    };
    let t = build(true);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Vanish),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = build(false);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.key.as_deref() == Some("c") && f.msg.starts_with("vanish")),
        "{}",
        show(&r, &t)
    );
}

/// Twin matches a node by its identity: the `~n` render counts a
/// re-created branch by (`#0~2` in the run, `#0~3` in the reduced twin)
/// names one node, while `#0` and `#1` (two children) are two.
#[test]
fn twin_matches_a_recreated_branch_by_its_identity() {
    assert_eq!(checks::twin::identity("|a:1:1|#0~2"), "|a:1:1|#0");
    assert_eq!(
        checks::twin::identity("|a:1:1|#0~2>|b:2:2|#1~12"),
        "|a:1:1|#0>|b:2:2|#1"
    );
    assert_eq!(checks::twin::identity("x~y|#3"), "x~y|#3");
    let sc = scenario("");
    let one = |key: &'static str| {
        let mut t = shape(1, move |_| vec![row(key, [10.0, 5.0, 20.0, 20.0])]);
        t.segments[1].e = 1;
        t.seal();
        t
    };
    let t = one("n|#0~2");
    let mut twin = one("n|#0~3");
    twin.scenario.reduced_motion = true;
    let r = checks::evaluate(&sc, &t, Some(&twin), None, None);
    assert_eq!(status(&r, CheckId::Twin), Status::Pass, "{}", show(&r, &t));
    let mut other = one("n|#1");
    other.scenario.reduced_motion = true;
    let r = checks::evaluate(&sc, &t, Some(&other), None, None);
    assert_eq!(status(&r, CheckId::Twin), Status::Fail, "{}", show(&r, &t));
}

/// Twin compares where each run's nodes are on the output: a surface
/// first placed elsewhere in the run (held at a larger size while its
/// enter plays) that rests where the twin placed it at once matches;
/// the same node 5 px off on the output does not.
#[test]
fn twin_compares_places_on_the_output() {
    let sc = scenario("");
    let build = |first: f32, rest: f32, x: f32| {
        // Attached after boot: first placed at tick 1, resting at 2.
        let mut t = shape(2, |k| match k {
            0 => vec![],
            _ => vec![row("n", [x, 5.0, 20.0, 20.0])],
        });
        for f in &mut t.frames {
            match f.k {
                0 => {}
                1 => f.origins = BTreeMap::from([(1, [first, 0.0])]),
                _ => f.origins = BTreeMap::from([(1, [rest, 0.0])]),
            }
        }
        t.segments[1].e = 2;
        t.seal();
        t
    };
    let t = build(133.0, 144.0, 0.0);
    let mut twin = build(144.0, 144.0, 0.0);
    twin.scenario.reduced_motion = true;
    let r = checks::evaluate(&sc, &t, Some(&twin), None, None);
    assert_eq!(status(&r, CheckId::Twin), Status::Pass, "{}", show(&r, &t));
    let mut off = build(144.0, 144.0, 5.0);
    off.scenario.reduced_motion = true;
    let r = checks::evaluate(&sc, &t, Some(&off), None, None);
    assert!(fails_on(&r, CheckId::Twin, "n", "x"), "{}", show(&r, &t));
}

/// Children whose parent was drawn transparent the frame before they
/// were first drawn show at rest by design (their poses dropped unseen):
/// they play no enter and have no turn to wait for. Mounting at rest
/// under a parent in view, they skipped their turns.
#[test]
fn stagger_leaves_out_children_whose_pose_was_dropped_unseen() {
    let sc = scenario("");
    let build = |parent_hidden: bool| {
        let keys = ["c0", "c1", "c2"];
        let mut t = shape(10, |k| {
            let op = if parent_hidden && k == 1 { 0.0 } else { 1.0 };
            let mut v = vec![row("list", [0.0, 0.0, 300.0, 30.0]).op(op)];
            if k >= 2 {
                for (n, key) in keys.iter().enumerate() {
                    v.push(row(key, [10.0 + 40.0 * n as f32, 6.0, 30.0, 18.0]));
                }
            }
            v
        });
        t.nodes.get_mut("list").unwrap().stagger = Some(30.0);
        for key in keys {
            let m = t.nodes.get_mut(key).unwrap();
            m.parent = Some("list".into());
            m.enter = Some(Pose {
                opacity: Some(0.0),
                ..Pose::default()
            });
            m.enters = true;
        }
        t.seal();
        t
    };
    let t = build(true);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Stagger),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = build(false);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Stagger),
        Status::Fail,
        "{}",
        show(&r, &t)
    );
}

/// (integration-r4) `continuity`'s ways rest by the product's rule
/// (roll-rate): a spring crossing its target with `|v| <= 10·eps` but an
/// amplitude `√(x² + (v/ω₀)²)` past `eps` still moves, so its way goes
/// on, as strand-scene's spring does (motion.rs `Segment::rest`); within
/// the amplitude it is at rest.
#[test]
fn a_way_rests_when_the_products_spring_does() {
    use strand_eval::checks::continuity::Way;
    use strand_eval::trace::CurveRec;
    let way = |v: f64| Way {
        start: 0,
        from: vec![0.0],
        vel: vec![v],
        target: vec![0.0],
        curve: CurveRec::Spring { k: 25.0, z: 0.3 },
        eps: vec![0.05],
        lag: None,
    };
    // ω₀ = 5: 0.4 px/s is 0.08 of amplitude, past eps (the old rule's
    // |v| <= 0.5 called it at rest); 0.2 px/s is 0.04, within it.
    assert!(!way(0.4).settled(0));
    assert!(way(0.2).settled(0));
    // strand-scene's own rule is held by motion.rs
    // `a_spring_settles_at_the_same_moment_at_every_frame_rate`.
}

// --- (eval-rules-3) vanish's segment-long blink, contain's `pushed` and
// bounded overshoot, continuity's `fold`

/// A bar (30 px tall) whose label rests at y 10 before and after a
/// change, laid at `y(k)` between them; `m` its motions there.
fn pushed_label(y: impl Fn(u32) -> f32, m: Motions) -> RunTrace {
    let mut t = shape(6, |k| {
        let bar = row("bar", [0.0, 0.0, 300.0, 30.0]);
        let mut label = row("label", [10.0, y(k), 40.0, 10.0]).draws();
        if (1..6).contains(&k) {
            label = label.mot(m);
        }
        vec![bar, label]
    });
    t.surfaces = vec![SurfaceInfo {
        id: 1,
        root: "bar".into(),
        ..Default::default()
    }];
    t.nodes.get_mut("label").unwrap().parent = Some("bar".into());
    t.seal();
    t
}

/// Set E's module swap in small: a label laid at the same place before
/// and after a change is laid past its bar's bottom between them, by
/// layout alone. Wholly past it, it is gone (`vanish`, for longer than
/// three ticks); partly past it, it is cut (`contain`'s `pushed`). A
/// glide carrying it there is motion, which `teleport` and `envelope`
/// judge.
#[test]
fn a_label_pushed_off_its_bar_and_back_vanishes_or_is_cut() {
    let sc = scenario("");
    let gone = |k: u32| if (1..6).contains(&k) { 40.0 } else { 10.0 };
    let t = pushed_label(gone, Motions(0));
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.key.as_deref() == Some("label") && f.msg.starts_with("vanish: gone for 5")),
        "{}",
        show(&r, &t)
    );
    let cut = |k: u32| if (1..6).contains(&k) { 25.0 } else { 10.0 };
    let t = pushed_label(cut, Motions(0));
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Contain)
            .iter()
            .any(|f| f.key.as_deref() == Some("label") && f.msg.starts_with("pushed")),
        "{}",
        show(&r, &t)
    );
    let t = pushed_label(cut, Motions::GLIDE);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Contain),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    // Inside the bar throughout, it is held to nothing here.
    let t = pushed_label(|k| if k == 3 { 15.0 } else { 10.0 }, Motions(0));
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Contain),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

/// `pushed` holds a node to the clip its ancestors set too, except a
/// clip a box whose size springs sets: that box cuts what no longer fits
/// on purpose (`held`).
#[test]
fn pushed_holds_the_clip_but_not_a_size_springs() {
    let sc = scenario("");
    let build = |m: Motions| {
        let mut t = pushed_label(|k| if k == 3 { 16.0 } else { 10.0 }, m);
        for f in &mut t.frames {
            for r in &mut f.n {
                if r.key == "label" {
                    r.clip = Some([0.0, 0.0, 300.0, 22.0]);
                }
            }
        }
        t.seal();
        t
    };
    let t = build(Motions(0));
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Contain)
            .iter()
            .any(|f| f.msg.contains("the clip its ancestors set")),
        "{}",
        show(&r, &t)
    );
    let t = build(Motions::SIZE_SPRING);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Contain),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

/// (eval-rules-3) A card that rests where it started in a content-sized
/// popup, carried 20 px down and back by a glide, is cut at the popup's
/// bottom: an overshoot is bounded by how far the node travels, and
/// this one travels nowhere (set D's launcher-filter's 33 px cut).
#[test]
fn contain_cuts_a_glide_past_both_ends_of_a_node_that_does_not_travel() {
    let sc = scenario("");
    let mut t = shrinking(|_| 40.0, |_| 40.0);
    for f in &mut t.frames {
        for r in &mut f.n {
            if r.key == "card" {
                r.laid[3] = 40.0;
                let dy = if (1..6).contains(&f.k) {
                    20.0 * (1.0 - f.k as f32 / 6.0)
                } else {
                    0.0
                };
                r.visual[1] = dy;
                r.drawn[1] = dy;
                if dy > 0.0 {
                    r.mot = Motions::GLIDE.0;
                    r.emot = Motions::GLIDE.0;
                }
            }
        }
    }
    t.seal();
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Contain)
            .iter()
            .any(|f| f.key.as_deref() == Some("card") && f.msg.starts_with("cut")),
        "{}",
        show(&r, &t)
    );
}

/// (integration-r5) The same glide, hidden past the popup's edge by a
/// clip its ancestors set (a chip squeezed on its width clips the label
/// it keeps at rest, shrink-keeps-edge's tray), cuts nothing: what is
/// not drawn is not cut by the surface.
#[test]
fn contain_does_not_cut_what_a_clip_hides_past_the_edge() {
    let sc = scenario("");
    let mut t = shrinking(|_| 40.0, |_| 40.0);
    for f in &mut t.frames {
        for r in &mut f.n {
            if r.key == "card" {
                r.laid[3] = 40.0;
                let dy = if (1..6).contains(&f.k) {
                    20.0 * (1.0 - f.k as f32 / 6.0)
                } else {
                    0.0
                };
                r.visual[1] = dy;
                r.drawn[1] = dy;
                if dy > 0.0 {
                    r.mot = Motions::GLIDE.0;
                    r.emot = Motions::GLIDE.0;
                    r.clip = Some([0.0, 0.0, 120.0, 40.0]);
                }
            }
        }
    }
    t.seal();
    let r = check(&sc, &t);
    assert!(
        !r.failures(CheckId::Contain)
            .iter()
            .any(|f| f.key.as_deref() == Some("card") && f.msg.starts_with("cut")),
        "{}",
        show(&r, &t)
    );
}

/// A col (`col`) holding `a` (at 0, 10 tall), then `n`, entering at
/// tick 1 from height 0 (a size spring to 10, `first` px at its first
/// frame), then `b`; the col's gap is 8. `b` is laid `step` px further
/// on tick 1, and `glide` is the FLIP jump a glide on it starts there
/// with.
fn folding(step: f32, glide: f32) -> RunTrace {
    use strand_eval::checks::continuity::spring;
    let dt = 16_666_667.0 / 1e9;
    let first = (10.0 + spring(3000.0, 0.75, -10.0, 0.0, dt).0) as f32;
    let mut t = shape(4, |k| {
        let col = row("col", [0.0, 0.0, 100.0, 60.0]);
        let a = row("a", [0.0, 0.0, 100.0, 10.0]).draws();
        let b_y = if k == 0 { 18.0 } else { 18.0 + step };
        let mut b = row("b", [0.0, b_y, 100.0, 10.0]).draws();
        if k == 1 && glide != 0.0 {
            b = b.mot(Motions::GLIDE);
        }
        let mut v = vec![col, a, b];
        if k >= 1 {
            v.push(row("n", [0.0, 18.0, 100.0, first]).draws());
        }
        v
    });
    for (k, p) in [("a", "col"), ("b", "col"), ("n", "col")] {
        t.nodes.get_mut(k).unwrap().parent = Some(p.into());
    }
    for f in &mut t.frames {
        f.wants = vec![1];
    }
    let rec = |key: &str, of: &str, v: Vec<f32>, to: Vec<f32>, rest, shift: Vec<f32>| SpringRec {
        key: key.into(),
        s: 1,
        of: of.into(),
        at: None,
        v,
        to,
        c: CurveRec::Spring { k: 3000.0, z: 0.75 },
        eps: vec![0.01],
        rest,
        start: Some(StartRec {
            last: Some(1_000_000_000),
            shift,
        }),
        enter: None,
        ask: None,
    };
    t.frames[1].sp.push(rec(
        "n",
        "h",
        vec![first],
        vec![10.0],
        Some(vec![0.0]),
        Vec::new(),
    ));
    if glide != 0.0 {
        let v = spring(3000.0, 0.75, f64::from(glide), 0.0, dt).0 as f32;
        t.frames[1].sp.push(rec(
            "b",
            "glide",
            vec![0.0, v],
            vec![0.0, 0.0],
            Some(vec![0.0, 0.0]),
            vec![0.0, glide],
        ));
    }
    t.seal();
    t
}

/// A slot sized from zero folds its gap: on its first frame its sibling
/// moves by its size and a gap folded to at most that. The gap opening
/// at once (its size and the whole 8 px gap) is a step, and so is a
/// glide started over one (set E's enter-from-zero mutant).
#[test]
fn a_slot_from_zero_folds_its_gap() {
    let sc = scenario("");
    let t = folding(5.0, 0.0);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Continuity),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = folding(10.6, 0.0);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Continuity)
            .iter()
            .any(|f| f.key.as_deref() == Some("b") && f.msg.starts_with("fold")),
        "{}",
        show(&r, &t)
    );
    let t = folding(5.0, -8.0);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Continuity)
            .iter()
            .any(|f| f.key.as_deref() == Some("b") && f.msg.contains("started a glide")),
        "{}",
        show(&r, &t)
    );
}

/// (integration-r5) The same step on a sibling that shows nothing at
/// either frame (itself folded to nothing as it leaves, or faded out)
/// opens no gap one sees: `fold` does not judge it (unhold-flip's rows
/// leaving one after another).
#[test]
fn fold_leaves_a_sibling_that_shows_nothing() {
    let sc = scenario("");
    for blank in [|r: &mut Row| r.visual[3] = 0.0, |r: &mut Row| r.op = 0.0] {
        let mut t = folding(10.6, 0.0);
        for f in &mut t.frames {
            for r in &mut f.n {
                if r.key == "b" {
                    blank(r);
                }
            }
        }
        t.seal();
        let r = check(&sc, &t);
        assert!(
            !r.failures(CheckId::Continuity)
                .iter()
                .any(|f| f.key.as_deref() == Some("b") && f.msg.starts_with("fold")),
            "{}",
            show(&r, &t)
        );
    }
}

/// (integration-r5) A col whose change inserts `n` from height 0 under
/// `a` and moves `c` above `b` (a sorted list): `b` and `c` swap places
/// in its order, and the moved rows are laid a slot and more from where
/// they were.
fn reordering() -> RunTrace {
    use strand_eval::checks::continuity::spring;
    let dt = 16_666_667.0 / 1e9;
    let first = (10.0 + spring(3000.0, 0.75, -10.0, 0.0, dt).0) as f32;
    let mut t = shape(4, |k| {
        let col = row("col", [0.0, 0.0, 100.0, 80.0]);
        let a = row("a", [0.0, 0.0, 100.0, 10.0]).draws();
        let (b_y, c_y) = if k == 0 { (18.0, 36.0) } else { (41.0, 23.0) };
        let mut v = vec![
            col,
            a,
            row("b", [0.0, b_y, 100.0, 10.0]).draws(),
            row("c", [0.0, c_y, 100.0, 10.0]).draws(),
        ];
        if k >= 1 {
            v.push(row("n", [0.0, 18.0, 100.0, first]).draws());
        }
        v
    });
    for k in ["a", "b", "c", "n"] {
        t.nodes.get_mut(k).unwrap().parent = Some("col".into());
    }
    for f in &mut t.frames {
        f.wants = vec![1];
    }
    t.frames[1].sp.push(SpringRec {
        key: "n".into(),
        s: 1,
        of: "h".into(),
        v: vec![first],
        to: vec![10.0],
        c: CurveRec::Spring { k: 3000.0, z: 0.75 },
        eps: vec![0.01],
        rest: Some(vec![0.0]),
        start: Some(StartRec {
            last: Some(1_000_000_000),
            shift: Vec::new(),
        }),
        ..SpringRec::default()
    });
    t.seal();
    t
}

/// (integration-r5) A row entering from zero beside a reorder: the rows
/// the reorder moved changed places in their col, and their moves are
/// the reorder's (FLIP's), not a gap opening at once (`fold`).
#[test]
fn fold_leaves_siblings_a_reorder_moved() {
    let sc = scenario("");
    let t = reordering();
    let r = check(&sc, &t);
    assert!(
        !r.failures(CheckId::Continuity)
            .iter()
            .any(|f| f.msg.starts_with("fold")),
        "{}",
        show(&r, &t)
    );
}

/// (eval-rules-3) [`fill`] with its own spring's samples naming `curve`
/// on each frame it moves.
fn fill_on(way: impl Fn(f64) -> [f64; 4], curve: CurveRec) -> RunTrace {
    let mut t = fill(way, true);
    for f in &mut t.frames {
        if (1..10).contains(&f.k) {
            f.sp.push(SpringRec {
                key: "chip".into(),
                s: 1,
                of: "bg".into(),
                v: vec![0.0; 4],
                to: vec![0.0; 4],
                c: curve,
                ..SpringRec::default()
            });
        }
    }
    t.seal();
    t
}

/// A colour's way along its line goes no further past its end than its
/// spring overshoots: a critically damped spring not at all, an
/// underdamped one to its first peak (ζ 0.5: 16%).
#[test]
fn colour_bounds_a_spring_past_its_end_by_its_overshoot() {
    let sc = scenario("");
    // 10% past yellow, then back.
    let past = |s: f64| on_way(BLUE, YELLOW, if s > 0.6 && s < 0.99 { 1.1 } else { s });
    let effects = CurveRec::Spring { k: 1600.0, z: 1.0 };
    let loose = CurveRec::Spring { k: 500.0, z: 0.5 };
    let t = fill_on(past, effects);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Colour)
            .iter()
            .any(|f| f.msg.starts_with("past its end")),
        "{}",
        show(&r, &t)
    );
    let t = fill_on(past, loose);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Colour),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    // Back past where it started: no spring from rest does that.
    let back = |s: f64| on_way(BLUE, YELLOW, if s > 0.0 && s < 0.3 { -0.2 } else { s });
    let t = fill_on(back, loose);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Colour)
            .iter()
            .any(|f| f.msg.starts_with("past its end")),
        "{}",
        show(&r, &t)
    );
    // With no sample naming its curve, half the way is as far as it goes.
    let t = fill(past, true);
    assert_eq!(status(&check(&sc, &t), CheckId::Colour), Status::Pass);
}

#[test]
fn curve_overshoot_is_a_springs_first_peak() {
    let z = |z: f32| CurveRec::Spring { k: 3000.0, z }.overshoot().unwrap();
    assert_eq!(z(1.0), 0.0);
    assert!((z(0.75) - 0.0284).abs() < 1e-3);
    assert!((z(0.5) - 0.163).abs() < 1e-3);
    let bez = |y1: f32, y2: f32| {
        CurveRec::Timed {
            d: 1,
            ease: strand_eval::trace::EaseRec::Bezier([0.3, y1, 0.6, y2]),
        }
        .overshoot()
    };
    assert_eq!(bez(0.0, 1.0), Some(0.0));
    assert!((bez(1.56, 1.0).unwrap() - 0.56).abs() < 1e-6);
    assert_eq!(
        CurveRec::Timed {
            d: 1,
            ease: strand_eval::trace::EaseRec::Elastic
        }
        .overshoot(),
        None
    );
}

/// A palette root's samples each name the curve their swap's table asks
/// a colour to take: one sprung along another curve fails, once per swap.
#[test]
fn a_palette_root_springs_along_the_curve_its_table_asks() {
    let sc = scenario("");
    let effects = CurveRec::Spring { k: 1600.0, z: 1.0 };
    let spatial = CurveRec::Spring { k: 3000.0, z: 0.75 };
    let build = |c: CurveRec| {
        let mut t = shape(3, |_| vec![row("bar", [0.0, 0.0, 300.0, 30.0])]);
        for f in &mut t.frames {
            for key in ["$accent", "$surface"] {
                f.sp.push(SpringRec {
                    key: key.into(),
                    s: 1,
                    of: "palette".into(),
                    v: vec![0.5, 0.0, 0.0, 1.0],
                    to: vec![0.5, 0.0, 0.0, 1.0],
                    c,
                    start: (f.k == 1).then(StartRec::default),
                    ask: Some(effects),
                    ..SpringRec::default()
                });
            }
        }
        t.seal();
        t
    };
    let t = build(effects);
    assert_eq!(status(&check(&sc, &t), CheckId::Colour), Status::Pass);
    let t = build(spatial);
    let r = check(&sc, &t);
    let f = r.failures(CheckId::Colour);
    assert!(
        f.len() == 1
            && f[0]
                .msg
                .starts_with("palette: the theme swap springs $accent (and 1 more"),
        "{}",
        show(&r, &t)
    );
}

/// (eval-finish) A box whose `bg` springs from `from` toward a target
/// that itself springs from `t0` to `t1` (a palette root a theme swap
/// moves: both critically damped, ω 40/s), over ticks `1..` until it
/// rests at `t1`. `drawn(k, chase, target)` gives the colour drawn at
/// tick `k` from the chase's own and the target's (straight-alpha); each
/// moving frame's spring sample records where the target is then as
/// `sent(k, target)` (premultiplied OKLab).
fn chasing(
    from: [f64; 4],
    (t0, t1): ([f64; 4], [f64; 4]),
    drawn: impl Fn(u32, [f64; 4], [f64; 4]) -> [f64; 4],
    sent: impl Fn(u32, [f64; 4]) -> [f64; 4],
) -> RunTrace {
    use strand_eval::checks::colour::premultiplied;
    let (q0, q1) = (premultiplied(t0), premultiplied(t1));
    let target = move |t: f64| -> [f64; 4] {
        let g = 1.0 - (1.0 + 40.0 * t) * (-40.0 * t).exp();
        std::array::from_fn(|i| q0[i] + g * (q1[i] - q0[i]))
    };
    chasing_along(from, t1, target, drawn, sent)
}

/// [`chasing`] with the target's way given: `target(t)` in premultiplied
/// OKLab, `t` s after the change, resting at `rest`.
fn chasing_along(
    from: [f64; 4],
    rest: [f64; 4],
    target: impl Fn(f64) -> [f64; 4],
    drawn: impl Fn(u32, [f64; 4], [f64; 4]) -> [f64; 4],
    sent: impl Fn(u32, [f64; 4]) -> [f64; 4],
) -> RunTrace {
    use strand_eval::checks::colour::{premultiplied, srgb};
    use strand_eval::trace::{CurveRec, SpringRec};
    const W: f64 = 40.0;
    const END: u32 = 70;
    let p = premultiplied(from);
    let straight = |m: [f64; 4]| -> [f64; 4] {
        if m[3] <= 0.0 {
            return [0.0; 4];
        }
        let [r, g, b] = srgb([m[0] / m[3], m[1] / m[3], m[2] / m[3]]);
        [r, g, b, m[3]]
    };
    // The chase, integrated finely: x'' = ω²(T(t) − x) − 2ω x', from rest.
    let mut at_tick: Vec<([f64; 4], [f64; 4])> = vec![(from, target(0.0))];
    let (mut x, mut v) = (p, [0.0; 4]);
    let dt = 1.0 / 60.0 / 256.0;
    for k in 1..=END {
        for n in 0..256 {
            let t = (f64::from(k - 1) + f64::from(n) / 256.0) / 60.0;
            let tt = target(t);
            for i in 0..4 {
                v[i] += (W * W * (tt[i] - x[i]) - 2.0 * W * v[i]) * dt;
                x[i] += v[i] * dt;
            }
        }
        at_tick.push((straight(x), target(f64::from(k) / 60.0)));
    }
    let rest = hex(rest);
    let mut t = shape(END + 2, |k| {
        let mut b = row("chip", [10.0, 6.0, 40.0, 18.0]);
        let c = match at_tick.get(k as usize) {
            Some((c, tt)) if k > 0 => hex(drawn(k, *c, straight(*tt))),
            Some(_) => hex(from),
            None => rest.clone(),
        };
        let moving = k > 0 && c != rest;
        b.paint = Some(strand_eval::paint::PaintRec {
            bg: vec![c],
            ..Default::default()
        });
        vec![if moving {
            b.mot(Motions::PROP_SPRING | Motions::FILL_SPRING)
        } else {
            b
        }]
    });
    for f in &mut t.frames {
        let Some((_, tt)) = at_tick.get(f.k as usize).filter(|_| f.k > 0) else {
            continue;
        };
        let s = sent(f.k, *tt);
        f.sp.push(SpringRec {
            key: "chip".into(),
            s: 1,
            of: "bg".into(),
            v: vec![0.0; 4],
            to: s.iter().map(|c| *c as f32).collect(),
            c: CurveRec::Spring { k: 1600.0, z: 1.0 },
            ..SpringRec::default()
        });
    }
    t.seal();
    t
}

/// (eval-finish, blind set K's k-qs-toggles) A colour sent to a token
/// the same click's theme swap re-resolves chases a moving target, so
/// its way bends toward where the target has been: held to the fan from
/// its start to the target's way, it passes. Its twins fail: the same
/// frames with a target that stays put (the straight way still holds
/// them), a way through sRGB grey toward the moving target, and a
/// target whose way does not end where the colour rests.
#[test]
fn colour_follows_a_target_a_theme_swap_moves() {
    use strand_eval::checks::colour::premultiplied;
    let sc = scenario("");
    let ends = (GOLD, YELLOW);
    let chase = |_: u32, c: [f64; 4], _: [f64; 4]| c;
    let moving = |_: u32, t: [f64; 4]| t;
    let t = chasing(BLUE, ends, chase, moving);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Colour),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    // The latte-to-mocha swap's own: a light tile lit with an accent
    // that springs from latte's mauve to mocha's.
    let latte = (
        [
            0x88 as f64 / 255.0,
            0x39 as f64 / 255.0,
            0xef as f64 / 255.0,
            1.0,
        ],
        [
            0xcb as f64 / 255.0,
            0xa6 as f64 / 255.0,
            0xf7 as f64 / 255.0,
            1.0,
        ],
    );
    let tile = [
        0xe1 as f64 / 255.0,
        0xe3 as f64 / 255.0,
        0xe9 as f64 / 255.0,
        1.0,
    ];
    let t = chasing(tile, latte, chase, moving);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Colour),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    // Twin: the target recorded still, at where it rests.
    let still = |_: u32, _: [f64; 4]| premultiplied(YELLOW);
    let t = chasing(BLUE, ends, chase, still);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Colour).iter().any(|f| f
            .msg
            .starts_with("off its way: its bg springing from 3366ffff to")),
        "{}",
        show(&r, &t)
    );
    // Twin: sRGB's way toward the moving target, through grey, resting
    // when the target does.
    let srgb_way = |k: u32, _: [f64; 4], _: [f64; 4]| {
        let s = 1.0 - (1.0 - f64::from(k.min(30)) / 30.0).powi(3);
        std::array::from_fn(|i| BLUE[i] + s * (YELLOW[i] - BLUE[i]))
    };
    let t = chasing(BLUE, ends, srgb_way, moving);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Colour)
            .iter()
            .any(|f| f.msg.contains("toward a moving target")),
        "{}",
        show(&r, &t)
    );
    // Twin: a target that moves but ends elsewhere than the colour
    // rests is not one it chased: the straight way holds it.
    let elsewhere = |_: u32, t: [f64; 4]| {
        let (g, y) = (premultiplied(GOLD), premultiplied(YELLOW));
        std::array::from_fn(|i| t[i] + (g[i] - y[i]))
    };
    let t = chasing(BLUE, ends, chase, elsewhere);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Colour, "chip", "bg"),
        "{}",
        show(&r, &t)
    );
    // (eval-finish review) Twin: the accent recorded swinging from
    // latte's mauve through green to mocha's, and the fill chasing it
    // faithfully: a token leaves no straight way of its own, so the fan
    // does not follow it and the straight way holds the fill (52 steps
    // off at ω 40). The same targets on their straight way pass.
    let c = |r: u8, g: u8, b: u8| {
        [
            f64::from(r) / 255.0,
            f64::from(g) / 255.0,
            f64::from(b) / 255.0,
            1.0,
        ]
    };
    let (lm, mm, gr) = (
        premultiplied(c(0x88, 0x39, 0xef)),
        premultiplied(c(0xcb, 0xa6, 0xf7)),
        premultiplied(c(0x40, 0xa0, 0x2b)),
    );
    for w in [40.0, 12.0] {
        let g = move |t: f64| 1.0 - (1.0 + w * t) * (-w * t).exp();
        let wander = move |t: f64| -> [f64; 4] {
            let g = g(t);
            std::array::from_fn(|i| {
                (1.0 - g) * (1.0 - g) * lm[i] + 2.0 * g * (1.0 - g) * gr[i] + g * g * mm[i]
            })
        };
        let line = move |t: f64| -> [f64; 4] {
            let g = g(t);
            std::array::from_fn(|i| lm[i] + g * (mm[i] - lm[i]))
        };
        let t = chasing_along(tile, latte.1, line, chase, moving);
        let r = check(&sc, &t);
        assert_eq!(
            status(&r, CheckId::Colour),
            Status::Pass,
            "ω {w}: {}",
            show(&r, &t)
        );
        let t = chasing_along(tile, latte.1, wander, chase, moving);
        let r = check(&sc, &t);
        assert!(
            r.failures(CheckId::Colour)
                .iter()
                .any(|f| f.msg.contains("left its own straight way")
                    && f.msg
                        .starts_with("off its way: its bg springing from e1e3e9ff to")),
            "ω {w}: {}",
            show(&r, &t)
        );
    }
    // (eval-finish review) Twin: the fill skips its spring and is drawn
    // at its target from the first frame on: on the fan's ray to the
    // target, but further along it than its spring reaches by then.
    let snap = |_: u32, _: [f64; 4], target: [f64; 4]| target;
    for (a, b) in [(GOLD, YELLOW), ([1.0, 0.0, 0.0, 1.0], YELLOW)] {
        let t = chasing(BLUE, (a, b), snap, moving);
        let r = check(&sc, &t);
        assert!(
            r.failures(CheckId::Colour).iter().any(|f| f
                .msg
                .starts_with("ahead of its spring: its bg springing from 3366ffff")),
            "{}",
            show(&r, &t)
        );
    }
}

/// (theme-colours) A colour sprung from half clear to opaque and past it
/// is drawn opaque in its own colour ([`strand_scene::motion`]): on its
/// way, however far past it goes.
#[test]
fn a_colour_past_opaque_is_on_its_way() {
    use strand_eval::checks::colour::off_way;
    use strand_scene::motion::{channels_color, color_channels};
    let (from, to) = ([0.9, 0.2, 0.1, 0.4], [0.96, 0.65, 0.14, 1.0]);
    let [a, b] = [from, to].map(|c: [f64; 4]| {
        let [r, g, b, a] = c.map(|v| v as f32);
        color_channels(strand_scene::Color { r, g, b, a })
    });
    for s in [0.5, 0.9, 1.0, 1.1, 1.25, 1.4] {
        let c = channels_color(std::array::from_fn(|i| a[i] + s * (b[i] - a[i])));
        let off = off_way([c.r, c.g, c.b, c.a].map(f64::from), from, to);
        assert!(off < 1.0, "{off} steps off at {s} of the way");
    }
}

/// (eval-rules-3) A colour a hair short of its end is on its way: the
/// matrix's colour-shift at 144 Hz draws `fecc0b` on its way from
/// `3366ff` to `ffcc00`, where the line's blue falls 11 steps in the
/// last 0.3% of the way.
#[test]
fn a_colour_a_hair_short_of_its_end_is_on_its_way() {
    use strand_eval::checks::colour::{off_way, off_way_in, rgba};
    let c = rgba("fecc0bff").unwrap();
    let (a, b) = (rgba("3366ffff").unwrap(), rgba("ffcc00ff").unwrap());
    assert!(off_way(c, a, b) <= 3.0);
    assert!(off_way_in(c, a, b, (0.0, 1.0)) <= 3.0);
}

/// (eval-rules-3) A glide that carries a sibling with its whole parent
/// (a centred panel shrinking as a fold ends moves the list in it) hides
/// no step within the parent (set D's launcher-open-narrow).
#[test]
fn a_glide_carrying_the_whole_parent_is_no_fold_step() {
    let sc = scenario("");
    let mut t = folding(5.0, -8.0);
    for f in &mut t.frames {
        if f.k >= 1 {
            for r in &mut f.n {
                r.laid[1] += 8.0;
                r.visual[1] += 8.0;
                r.drawn[1] += 8.0;
            }
        }
    }
    t.seal();
    let r = check(&sc, &t);
    assert!(
        !r.failures(CheckId::Continuity)
            .iter()
            .any(|f| f.msg.starts_with("fold")),
        "{}",
        show(&r, &t)
    );
}

/// (integration-r5) A col (`col`) stretching its toasts: `a` leaves on
/// `exit { height: 0 }` over ticks 1..=5 while `b` arrives `b_w` wide,
/// so the col, and `a` stretched across it, widen to `b_w`; `a_w` is
/// the width `a` is laid out at while it leaves.
fn stretched_exit(b_w: f32, a_w: f32) -> RunTrace {
    let mut t = shape(6, |k| {
        let w = if k == 0 { 120.0 } else { b_w };
        let mut n = vec![row("col", [0.0, 0.0, w, 80.0])];
        if k < 6 {
            let h = 30.0 * (1.0 - k as f32 / 5.0);
            let mut a = row("a", [0.0, 0.0, if k == 0 { 120.0 } else { a_w }, h]).draws();
            if k > 0 {
                a = a.mot(Motions::EXIT | Motions::SIZE_SPRING);
            }
            n.push(a);
        }
        if k > 0 {
            n.push(row("b", [0.0, 30.0, b_w, 30.0]).draws());
        }
        n
    });
    for k in ["a", "b"] {
        t.nodes.get_mut(k).unwrap().parent = Some("col".into());
    }
    t.nodes.get_mut("a").unwrap().exit = Some(strand_eval::trace::Pose {
        opacity: None,
        x: None,
        y: None,
        scale: None,
        w: None,
        h: Some(0.0),
    });
    t.seal();
    t
}

/// (integration-r5) A toast leaving on its height, stretched wider by a
/// wider toast arriving beside it, keeps its width "at rest": the
/// stretch is its parent's (`other axis`); widened past every sibling,
/// it is the pose's.
#[test]
fn contain_other_axis_follows_a_stretch_its_siblings_make() {
    let sc = scenario("");
    let other = |r: &Report| {
        r.failures(CheckId::Contain)
            .iter()
            .any(|f| f.key.as_deref() == Some("a") && f.msg.starts_with("other axis"))
    };
    let t = stretched_exit(200.0, 200.0);
    let r = check(&sc, &t);
    assert!(!other(&r), "{}", show(&r, &t));
    let t = stretched_exit(200.0, 320.0);
    let r = check(&sc, &t);
    assert!(other(&r), "{}", show(&r, &t));
}

// (eval-rules-4) Placement, fills, a parent's fold, a crossfade's blend,
// glyphs a sizing box holds, and a box turned by its own transform.

use strand_eval::trace::{ImageRec, LinesRec, PlaceRec};

fn place(anchor: &str) -> PlaceRec {
    PlaceRec {
        anchor: anchor.into(),
        layer: Some("top".into()),
        ..PlaceRec::default()
    }
}

fn surface(id: u32, kind: &str, root: &str, p: PlaceRec) -> SurfaceInfo {
    SurfaceInfo {
        id,
        label: format!("{kind} {root}"),
        kind: kind.into(),
        root: root.into(),
        places: vec![p],
        ..SurfaceInfo::default()
    }
}

/// A top bar (surface 1) with a button `btn` at x 100..140, and a popup
/// `pop` (surface 2, 80 × 50) opened from it at `at` on the output.
fn bar_popup(at: [f32; 2]) -> RunTrace {
    let mut t = shape(4, |_| {
        let bar = row("bar", [0.0, 0.0, 400.0, 30.0]).draws();
        let btn = row("btn", [100.0, 5.0, 40.0, 20.0]).draws();
        let mut pop = row("pop", [0.0, 0.0, 80.0, 50.0]).draws();
        pop.surface = 2;
        vec![bar, btn, pop]
    });
    t.nodes.get_mut("btn").unwrap().parent = Some("bar".into());
    for f in &mut t.frames {
        f.sizes.insert(1, [400.0, 30.0]);
        f.sizes.insert(2, [80.0, 50.0]);
        f.origins.insert(1, [0.0, 0.0]);
        f.origins.insert(2, at);
        f.painted = vec![1, 2];
    }
    let mut bar = place("center");
    bar.edge = Some("top".into());
    let mut pop = place("center");
    pop.layer = None;
    pop.parent = Some(1);
    pop.from = Some("btn".into());
    t.surfaces = vec![
        surface(1, "bar", "bar", bar),
        surface(2, "popup", "pop", pop),
    ];
    t.seal();
    t
}

/// A bar's popup opens below the whole bar, 6 px from it while `margin`
/// is unset, centred on its anchor (spec.md 5.1); the submenu-geometry
/// mutant's shape is a popup placed elsewhere.
#[test]
fn placement_holds_a_popup_to_its_anchor() {
    let sc = scenario("screen = { width = 400, height = 300, scale = 1.0 }");
    let t = bar_popup([80.0, 36.0]);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Placement),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    for (at, axis) in [([80.0, 33.0], "y"), ([60.0, 36.0], "x")] {
        let t = bar_popup(at);
        let r = check(&sc, &t);
        assert!(
            fails_on(&r, CheckId::Placement, "pop", axis),
            "{at:?}: {}",
            show(&r, &t)
        );
    }
    // Where the place does not fit on the output, the compositor slides
    // it: not judged.
    let sc = scenario("screen = { width = 400, height = 60, scale = 1.0 }");
    let t = bar_popup([80.0, 10.0]);
    let r = check(&sc, &t);
    assert!(
        !fails_on(&r, CheckId::Placement, "pop", "y"),
        "{}",
        show(&r, &t)
    );
}

/// A top bar 30 px thick (surface 1) and a panel `card` (surface 2,
/// 100 × 60, `anchor: top_right; margin: 8`) at `at` on a 400 px output.
fn margined(at: [f32; 2], attach: Option<&str>) -> RunTrace {
    let mut t = shape(4, |_| {
        let bar = row("bar", [0.0, 0.0, 400.0, 30.0]).draws();
        let mut card = row("card", [0.0, 0.0, 100.0, 60.0]).draws();
        card.surface = 2;
        vec![bar, card]
    });
    for f in &mut t.frames {
        f.sizes.insert(1, [400.0, 30.0]);
        f.sizes.insert(2, [100.0, 60.0]);
        f.origins.insert(1, [0.0, 0.0]);
        f.origins.insert(2, at);
        f.painted = vec![1, 2];
    }
    let mut bar = place("center");
    bar.edge = Some("top".into());
    let mut card = place(if attach.is_some() {
        "bottom_right"
    } else {
        "top_right"
    });
    card.margin = [8.0; 4];
    card.margin_set = true;
    card.attach = attach.map(String::from);
    t.surfaces = vec![
        surface(1, "bar", "bar", bar),
        surface(2, "panel", "card", card),
    ];
    t.seal();
    t
}

/// A layer surface lies its margin inside what the bars' exclusive zones
/// leave of the output (layer-shell); `attach:` anchors a panel to its
/// edge and not the opposite one. The layer-margin-overhang mutant's
/// shape is a card off its margin.
#[test]
fn placement_holds_a_layer_surface_to_its_margin() {
    let sc = scenario("screen = { width = 400, height = 300, scale = 1.0 }");
    let t = margined([292.0, 38.0], None);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Placement),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    for (at, axis) in [([292.0, 33.0], "y"), ([297.0, 38.0], "x")] {
        let t = margined(at, None);
        let r = check(&sc, &t);
        assert!(
            fails_on(&r, CheckId::Placement, "card", axis),
            "{at:?}: {}",
            show(&r, &t)
        );
    }
    // `anchor: bottom_right; attach: top`: anchored to the top, not the
    // bottom.
    let t = margined([292.0, 38.0], Some("top"));
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Placement),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = margined([292.0, 232.0], Some("top"));
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Placement, "card", "y"),
        "{}",
        show(&r, &t)
    );
}

/// A split (`pad: 0, 8`) 300 px wide on the bar, its `center` at `x`.
fn split_at(x: f32) -> RunTrace {
    let mut t = shape(3, |_| {
        vec![
            row("sp", [0.0, 0.0, 300.0, 30.0]),
            row("lead", [8.0, 5.0, 140.0, 20.0]).draws(),
            row("mid", [x, 5.0, 40.0, 20.0]).draws(),
        ]
    });
    let sp = t.nodes.get_mut("sp").unwrap();
    sp.kind = "split".into();
    sp.inset = Some([0.0, 8.0, 0.0, 8.0]);
    let mid = t.nodes.get_mut("mid").unwrap();
    mid.kind = "center".into();
    mid.parent = Some("sp".into());
    mid.inset = Some([0.0; 4]);
    t.nodes.get_mut("lead").unwrap().parent = Some("sp".into());
    t.seal();
    t
}

/// A split's `center` is centred on the split "whatever the other two
/// hold" (spec.md 6): the split-sides mutant's shape is one pushed off.
#[test]
fn placement_centres_a_splits_center() {
    let sc = scenario("");
    let t = split_at(130.0);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Placement),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = split_at(134.0);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Placement, "mid", "x"),
        "{}",
        show(&r, &t)
    );
}

/// A 200 × 200 source in a 100 × 50 box with `fit: contain`, drawn from
/// a pixmap of `px` decoded by contain, at `dest`.
fn image_at(px: [u32; 2], dest: [f32; 4]) -> RunTrace {
    let mut t = shape(2, |_| vec![row("art", [0.0, 0.0, 100.0, 50.0]).draws()]);
    for f in &mut t.frames {
        f.imgs.push(ImageRec {
            key: "art".into(),
            s: 1,
            rect: [0.0, 0.0, 100.0, 50.0],
            dest,
            px,
            src: [200.0, 200.0],
            fit: "contain".into(),
            pfit: "contain".into(),
            stand_in: px != [100, 50],
            file: None,
        });
    }
    t.seal();
    t
}

/// An image's source shows where its `fit:` puts it, a decode for
/// another size standing in included (image-standin-offset's shape: the
/// stand-in stretched to the box).
#[test]
fn placement_fits_an_image_and_its_stand_in() {
    let sc = scenario("");
    for (px, dest) in [
        ([100, 50], [0.0, 0.0, 100.0, 50.0]),
        ([80, 80], [25.0, 0.0, 50.0, 50.0]),
    ] {
        let t = image_at(px, dest);
        let r = check(&sc, &t);
        assert_eq!(
            status(&r, CheckId::Placement),
            Status::Pass,
            "{px:?}: {}",
            show(&r, &t)
        );
    }
    let t = image_at([80, 80], [0.0, 0.0, 100.0, 50.0]);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Placement)
            .iter()
            .any(|f| f.key.as_deref() == Some("art") && f.msg.starts_with("fit")),
        "{}",
        show(&r, &t)
    );
}

/// (png-aspect) `fit` places the file's own pixels, by the size its
/// header gives, not the size the decode reports: a 60 × 40 file whose
/// decode reports 20 × 14 (a reduced side rounded up), drawn from a
/// 16 × 12 decode standing in over a 64 × 48 box with `fit: cover`, is
/// 3.4 px narrower than 3:2 puts it; reported as 20 × 13⅓ it is where it
/// belongs, and with no file size the report is trusted, as before.
#[test]
fn placement_fits_an_image_by_its_files_own_size() {
    let sc = scenario("");
    let at = |src: [f64; 2], file: Option<[u32; 2]>| {
        let mut t = shape(2, |_| vec![row("art", [0.0, 0.0, 64.0, 48.0]).draws()]);
        // The 16 × 12 decode holds the source covered at its size; drawn
        // over the box as the renderer places a stand-in (`placed_in`).
        let (sw, sh) = (src[0], src[1]);
        let k0 = (16.0 / sw).max(12.0 / sh);
        let k1 = (64.0 / sw).max(48.0 / sh);
        let k = k1 / k0;
        let (ox0, oy0) = ((16.0 - sw * k0) / 2.0, (12.0 - sh * k0) / 2.0);
        let (ox1, oy1) = ((64.0 - sw * k1) / 2.0, (48.0 - sh * k1) / 2.0);
        let dest = [
            (ox1 - ox0 * k) as f32,
            (oy1 - oy0 * k) as f32,
            (16.0 * k) as f32,
            (12.0 * k) as f32,
        ];
        for f in &mut t.frames {
            f.imgs.push(ImageRec {
                key: "art".into(),
                s: 1,
                rect: [0.0, 0.0, 64.0, 48.0],
                dest,
                px: [16, 12],
                src,
                fit: "cover".into(),
                pfit: "cover".into(),
                stand_in: true,
                file,
            });
        }
        t.seal();
        t
    };
    for (src, file, pass) in [
        ([20.0, 14.0], Some([60, 40]), false),
        ([20.0, 40.0 / 3.0], Some([60, 40]), true),
        ([20.0, 14.0], None, true),
    ] {
        let t = at(src, file);
        let r = check(&sc, &t);
        let failed = r
            .failures(CheckId::Placement)
            .iter()
            .any(|f| f.key.as_deref() == Some("art") && f.msg.starts_with("fit"));
        assert_eq!(failed, !pass, "{src:?} {file:?}: {}", show(&r, &t));
    }
}

/// "aaa bbb ccc", 10 px a character, in a line box `fit` wide, drawn on
/// `lines` (each line's first byte), or cut to "aaa …" when `cut`.
fn cut_text(fit: f32, lines: &[u32], cut: bool) -> RunTrace {
    let text = "aaa bbb ccc";
    let mut t = shape(2, |_| {
        let mut r = row("t", [0.0, 0.0, fit, 20.0]);
        r.fit = Some(fit);
        vec![r]
    });
    let stops: Vec<(u32, f32, u32)> = if cut {
        (0..=4)
            .map(|b| (b, 10.0 * b as f32, 0))
            .chain([(7, 50.0, 0)])
            .collect()
    } else {
        let mut v = Vec::new();
        for (n, s) in lines.iter().enumerate() {
            let e = lines.get(n + 1).copied().unwrap_or(text.len() as u32);
            for b in *s..=e {
                if b < e || n + 1 == lines.len() {
                    v.push((b, 10.0 * (b - s) as f32, n as u32));
                }
            }
        }
        v
    };
    for f in &mut t.frames {
        f.lines.push(LinesRec {
            key: "t".into(),
            s: 1,
            text: text.into(),
            ellipsis: cut.then(|| "end".into()),
            max_lines: cut.then_some(1),
            stops: stops.clone(),
            natural: (0..=text.len() as u32)
                .map(|b| (b, 10.0 * b as f32))
                .collect(),
        });
    }
    t.seal();
    t
}

/// A cut text keeps on each line what fits (text-width-scale's shape: a
/// line box shaped narrower than it is drawn, so lines break early and
/// an ellipsis cuts words that fit).
#[test]
fn ink_fills_each_line_of_a_cut_text() {
    let sc = scenario("");
    let fills = |r: &Report| {
        r.failures(CheckId::Ink)
            .iter()
            .any(|f| f.key.as_deref() == Some("t") && f.msg.starts_with("fills"))
    };
    for t in [cut_text(60.0, &[0, 4, 8], false), cut_text(80.0, &[], true)] {
        let r = check(&sc, &t);
        assert!(!fills(&r), "{}", show(&r, &t));
    }
    for t in [cut_text(100.0, &[0, 4], false), cut_text(100.0, &[], true)] {
        let r = check(&sc, &t);
        assert!(fills(&r), "{}", show(&r, &t));
    }
}

/// (launcher-rules) A text drawn by the layout shaped for its 24 px box,
/// whose unbounded layout is 10 px a character: its ink from `x` to
/// `x + w`, and its cut lines' record with `ellipsis`.
fn narrow_word(text: &str, x: f32, w: f32, ellipsis: bool, own: bool) -> RunTrace {
    let mut t = shape(2, |_| {
        let mut r = row("t", [0.0, 0.0, 24.0, 15.0]);
        r.ink = Some([x, 2.0, w, 11.0]);
        r.text = Some(if own { "S" } else { "I" }.into());
        r.fit = Some(24.0);
        vec![r]
    });
    let text = text.to_string();
    for f in &mut t.frames {
        f.lines.push(LinesRec {
            key: "t".into(),
            s: 1,
            text: text.clone(),
            ellipsis: ellipsis.then(|| "end".into()),
            max_lines: None,
            stops: Vec::new(),
            natural: (0..=text.len() as u32)
                .map(|b| (b, 10.0 * b as f32))
                .collect(),
        });
    }
    t.seal();
    t
}

/// (launcher-rules) A line box narrower than a word draws the word
/// whole, overflowing its box's end (CSS starts an overlong line at its
/// start edge): a 50 px word in a 24 px box reaches 26 px past its end
/// and no spill is found. Its start side, a reach past the word, words
/// that each fit, an ellipsised text and a text another layout drew are
/// held as before.
#[test]
fn ink_lets_a_word_wider_than_its_line_box_overflow_its_end() {
    let sc = scenario("");
    let spills = |t: &RunTrace| {
        let r = check(&sc, t);
        r.failures(CheckId::Ink)
            .iter()
            .any(|f| f.key.as_deref() == Some("t") && f.msg.starts_with("spill"))
    };
    assert!(!spills(&narrow_word("09:41", 0.5, 49.0, false, true)));
    for t in [
        // Drawn from 8 px before its box's start.
        narrow_word("09:41", -8.0, 49.0, false, true),
        // 12 px further than its word reaches.
        narrow_word("09:41", 0.5, 62.0, false, true),
        // Two words of 20 px each: the line breaks between them.
        narrow_word("ab cd", 0.5, 49.0, false, true),
        narrow_word("09:41", 0.5, 49.0, true, true),
        narrow_word("09:41", 0.5, 49.0, false, false),
    ] {
        assert!(spills(&t), "{}", show(&check(&sc, &t), &t));
    }
}

/// A col holding `a` (exiting to `height: 0`, gone at tick 5) over `b`;
/// the col's laid height keeps `extra` px more than its rows hold until
/// `a` unmounts.
fn unmounting(extra: f32) -> RunTrace {
    let mut t = shape(6, |k| {
        let h = (30.0 - 7.5 * k as f32).max(0.0);
        let mut v = Vec::new();
        let ah = if k < 5 { h } else { 0.0 };
        let col_h = ah + 30.0 + if k < 5 { extra } else { 0.0 };
        v.push(row("col", [0.0, 0.0, 100.0, col_h]));
        if k < 5 {
            let mut a = row("a", [0.0, 0.0, 100.0, h]).draws();
            if k > 0 {
                a = a.mot(Motions::EXIT);
            }
            v.push(a);
        }
        v.push(row("b", [0.0, ah, 100.0, 30.0]).draws());
        v
    });
    for k in ["a", "b"] {
        t.nodes.get_mut(k).unwrap().parent = Some("col".into());
    }
    t.nodes.get_mut("a").unwrap().exit = Some(Pose {
        h: Some(0.0),
        ..Pose::default()
    });
    t.seal();
    t
}

/// Unmounting moves nothing, what holds the slot included (fold-last-gap
/// and toast-stack's shape: a gap kept until the row goes).
#[test]
fn fold_holds_the_parent_of_a_row_that_unmounts() {
    let sc = scenario("");
    let parent_steps = |r: &Report| {
        r.failures(CheckId::Continuity)
            .iter()
            .any(|f| f.key.as_deref() == Some("col") && f.msg.starts_with("fold"))
    };
    let t = unmounting(0.0);
    let r = check(&sc, &t);
    assert!(!parent_steps(&r), "{}", show(&r, &t));
    let t = unmounting(12.0);
    let r = check(&sc, &t);
    assert!(parent_steps(&r), "{}", show(&r, &t));
    // Its own size springing: the step is its spring's to judge.
    let mut t = unmounting(12.0);
    for f in &mut t.frames {
        f.n[0].mot = Motions::SIZE_SPRING.0;
    }
    t.seal();
    let r = check(&sc, &t);
    assert!(!parent_steps(&r), "{}", show(&r, &t));
}

/// A crossfade's blend is the new frame weighted over the snapshot
/// (crossfade-weights' shape: the weight eased or turned round).
#[test]
fn redraw_reblend_weighs_the_new_frame_over_the_old() {
    use strand_eval::checks::redraw::{BLEND_STEPS, reblend};
    let (new, old) = ([200u8; 4], [100u8; 4]);
    let ok = reblend(&new, &old, &[125, 126, 124, 127], 0.25);
    assert_eq!((ok.off, ok.worst), (0, 2));
    let turned = reblend(&new, &old, &[175; 4], 0.25);
    assert_eq!(turned.off, 4);
    assert!(turned.worst > BLEND_STEPS);
    let short = reblend(&new, &old[..2], &[125; 4], 0.25);
    assert_eq!(short.worst, u8::MAX);
    // A frame's failing blend is a redraw finding on its surface.
    let mut t = shape(2, |_| vec![row("bar", [0.0, 0.0, 300.0, 30.0]).draws()]);
    t.frames[1].blend.insert(1, turned);
    t.frames[2].blend.insert(1, ok);
    t.seal();
    let found = strand_eval::checks::redraw::findings(&t);
    assert_eq!(
        found
            .iter()
            .filter(|f| f.axis.as_deref() == Some("blend"))
            .count(),
        1,
        "{found:?}"
    );
}

/// A label wider than the chip whose width springs from 40: its glyphs
/// past the chip's edge are clipped, or not (clip-sizing's shape on
/// set F's muted badge).
fn growing_chip(clipped: bool) -> RunTrace {
    let mut t = shape(6, |k| {
        let w = 40.0 + 20.0 * k as f32;
        let chip = row("chip", [10.0, 0.0, w, 30.0])
            .draws()
            .mot(Motions::SIZE_SPRING);
        let mut text = row("label", [20.0, 5.0, w - 20.0, 20.0]);
        text.text = Some("S".into());
        text.ink = Some([20.0, 6.0, 150.0, 16.0]);
        if clipped {
            text.clip = Some([10.0, 0.0, w, 30.0]);
            let c = [20.0, 6.0, (w - 10.0).min(150.0), 16.0];
            text.ink = Some(c);
        }
        vec![chip, text]
    });
    t.nodes.get_mut("label").unwrap().parent = Some("chip".into());
    t.seal();
    t
}

/// A box whose size springs clips its text's glyphs too, not only its
/// boxes.
#[test]
fn contain_holds_the_glyphs_a_sizing_box_lays_out() {
    let sc = scenario("");
    let held = |r: &Report| {
        r.failures(CheckId::Contain)
            .iter()
            .any(|f| f.key.as_deref() == Some("label") && f.msg.starts_with("held"))
    };
    let t = growing_chip(true);
    let r = check(&sc, &t);
    assert!(!held(&r), "{}", show(&r, &t));
    let t = growing_chip(false);
    let r = check(&sc, &t);
    assert!(held(&r), "{}", show(&r, &t));
}

/// A card turned by its own `rotate` and back: its visual (bounding)
/// box grows as it turns, its box before transforms stays.
fn turning(auth: Axes, slide: f32) -> RunTrace {
    let mut t = shape(6, |k| {
        let a = if k == 0 || k == 6 { 0.0 } else { 10.0 };
        let mut r = row("card", [50.0, 0.0, 100.0, 30.0]).draws().auth(auth);
        r.rotate = a;
        if a != 0.0 {
            r.visual = [45.0, -8.0, 110.0, 46.0];
            r.drawn[0] += slide;
        }
        vec![r]
    });
    t.seal();
    t
}

/// card-expand-interrupt's false alarm: an authored turn grows the
/// visual box though nothing moved the card. Unauthored, or with the box
/// itself moved, it strays.
#[test]
fn bystander_judges_an_authored_turn_by_its_box_before_transforms() {
    let sc = scenario("");
    let t = turning(Axes::ROTATE, 0.0);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Bystander).is_empty(),
        "{}",
        show(&r, &t)
    );
    for (auth, slide) in [(Axes::NONE, 0.0), (Axes::ROTATE, 6.0)] {
        let t = turning(auth, slide);
        let r = check(&sc, &t);
        assert!(
            fails_on(&r, CheckId::Bystander, "card", "x"),
            "{slide}: {}",
            show(&r, &t)
        );
    }
}

/// (eval-coverage-3) A content-sized col (`col`) holding `a` (10 tall)
/// and, last, `n`, leaving on `exit { height: 0 }`: laid at height 0 on
/// ticks 1 and 2 and unmounted on tick 3. The col is `before` tall on
/// ticks 1 and 2 and 10 once `n` is gone.
fn last_slot_leaving(before: f32) -> RunTrace {
    let mut t = shape(4, |k| {
        let h = if k == 0 {
            28.0
        } else if k <= 2 {
            before
        } else {
            10.0
        };
        let mut v = vec![
            row("col", [0.0, 0.0, 100.0, h]),
            row("a", [0.0, 0.0, 100.0, 10.0]).draws(),
        ];
        if k == 0 {
            v.push(row("n", [0.0, 18.0, 100.0, 10.0]).draws());
        } else if k <= 2 {
            v.push(row("n", [0.0, 10.0, 100.0, 0.0]).draws().mot(Motions::EXIT));
        }
        v
    });
    for k in ["a", "n"] {
        t.nodes.get_mut(k).unwrap().parent = Some("col".into());
    }
    t.nodes.get_mut("n").unwrap().exit = Some(strand_eval::trace::Pose {
        opacity: None,
        x: None,
        y: None,
        scale: None,
        w: None,
        h: Some(0.0),
    });
    t.seal();
    t
}

/// (eval-coverage-3) `continuity`'s `fold` on the parent: a last slot
/// at height 0 takes the gap before it (its neighbour gives it up), so
/// unmounting it leaves its content-sized parent as it was; a parent
/// that kept the gap and drops it at the unmount is a finding.
#[test]
fn fold_holds_the_parent_of_a_slot_unmounting_at_zero() {
    let sc = scenario("");
    let parent = |r: &Report| {
        r.failures(CheckId::Continuity)
            .iter()
            .any(|f| f.key.as_deref() == Some("col") && f.msg.starts_with("fold"))
    };
    let t = last_slot_leaving(10.0);
    let r = check(&sc, &t);
    assert!(!parent(&r), "{}", show(&r, &t));
    let t = last_slot_leaving(18.0);
    let r = check(&sc, &t);
    assert!(parent(&r), "{}", show(&r, &t));
}

/// (integration-r6) A 160 × 120 source in a 30 × 12 box written
/// `fit: <fit>`, drawn on tick 1 from a 16 × 12 decode made for the box
/// it had before (standing in while its box springs) at `dest`, and from
/// its own decode at rest on the ticks around it.
fn image_fit(fit: &str, dest: [f32; 4]) -> RunTrace {
    let mut t = shape(3, |_| vec![row("im", [0.0, 0.0, 30.0, 12.0]).draws()]);
    // Its own decode is made at its box's size, the source placed in it
    // by the fit, and drawn over the box.
    let own = [0.0, 0.0, 30.0, 12.0];
    for (k, f) in t.frames.iter_mut().enumerate() {
        let stand_in = k == 1;
        f.imgs.push(ImageRec {
            key: "im".into(),
            s: 1,
            rect: [0.0, 0.0, 30.0, 12.0],
            dest: if stand_in { dest } else { own },
            px: if stand_in { [16, 12] } else { [30, 12] },
            src: [160.0, 120.0],
            fit: fit.into(),
            pfit: fit.into(),
            stand_in,
            file: None,
        });
    }
    t.seal();
    t
}

/// (integration-r6, eval-coverage-3's cases for the one image rule) A
/// stand-in decode is placed again by its fit: centred and keeping its
/// aspect under `cover` and `contain`, stretched to its box under
/// `fill`; one left at its old place and size, stretched under another
/// fit, or kept at its aspect under `fill` is a finding.
#[test]
fn placement_fits_a_stand_in_by_cover_contain_and_fill() {
    let sc = scenario("");
    let fit = |r: &Report| {
        r.failures(CheckId::Placement)
            .iter()
            .any(|f| f.key.as_deref() == Some("im") && f.msg.starts_with("fit"))
    };
    for (fit_kw, dest, fails) in [
        ("cover", [0.0, -5.25, 30.0, 22.5], false),
        ("contain", [7.0, 0.0, 16.0, 12.0], false),
        ("fill", [0.0, 0.0, 30.0, 12.0], false),
        ("contain", [0.0, 0.0, 16.0, 12.0], true),
        ("cover", [0.0, 0.0, 30.0, 12.0], true),
        ("fill", [7.0, 0.0, 16.0, 12.0], true),
    ] {
        let t = image_fit(fit_kw, dest);
        let r = check(&sc, &t);
        assert_eq!(fit(&r), fails, "{fit_kw} {dest:?}: {}", show(&r, &t));
    }
}

/// (stand-in-fit) What `fit: cover` shows of the source in its box is
/// the pixmap's own pixels: a stand-in decoded by `contain` for a box of
/// another shape holds all of the source and covers the 30 x 12 box; a
/// thumbnail's crop (`cover` into 16 x 2, a strip of the middle rows),
/// placed by the box's fit as it should be, holds only the box's middle
/// 3.75 rows, and the raster pads its edge rows out over the rest.
#[test]
fn placement_finds_a_stand_in_that_does_not_cover_its_box() {
    let sc = scenario("");
    let cover = |r: &Report| {
        r.failures(CheckId::Placement)
            .iter()
            .filter(|f| f.key.as_deref() == Some("im") && f.msg.starts_with("fit"))
            .map(|f| f.axis.clone())
            .collect::<Vec<_>>()
    };
    let with = |pfit: &str, px: [u32; 2], dest: [f32; 4]| {
        let mut t = image_fit("cover", dest);
        let im = &mut t.frames[1].imgs[0];
        im.pfit = pfit.into();
        im.px = px;
        t.seal();
        t
    };
    let t = with("contain", [16, 12], [0.0, -5.25, 30.0, 22.5]);
    let r = check(&sc, &t);
    assert!(cover(&r).is_empty(), "{}", show(&r, &t));
    let t = with("cover", [16, 2], [0.0, 4.125, 30.0, 3.75]);
    let r = check(&sc, &t);
    assert_eq!(cover(&r), [Some("cover".to_string())], "{}", show(&r, &t));
}

/// (integration-r6) A badge `bd` entering on `enter { width: 0 }` over
/// ticks 1..=3, at rest 19 tall on tick 4, laid only 4 tall on tick 1
/// while the text "Muted" is held; the node whose text that is, `lb`,
/// draws no row until it lands and hangs under `bd` when `own`, else
/// under another box.
fn badge_with_held_text(own: bool) -> RunTrace {
    let mut t = shape(4, |k| {
        let mut n = vec![row("other", [0.0, 0.0, 40.0, 20.0]).draws()];
        if k >= 1 {
            let h = if k == 1 { 4.0 } else { 19.0 };
            let w = [0.0, 10.0, 30.0, 45.0, 50.0][k as usize];
            let mut b = row("bd", [100.0, 0.0, w, h]).draws();
            if k < 4 {
                b = b.mot(Motions::ENTER | Motions::SIZE_SPRING);
            }
            n.push(b);
        }
        if k >= 2 {
            n.push(row("lb", [106.0, 2.0, 37.0, 15.0]).draws());
        }
        n
    });
    for f in &mut t.frames {
        if f.k == 1 {
            f.held_text.push(strand_eval::trace::HeldRec {
                key: 5,
                text: "Muted".into(),
                paints: 1,
            });
        }
    }
    let lb = t.nodes.get_mut("lb").unwrap();
    lb.parent = Some(if own { "bd" } else { "other" }.into());
    lb.text = Some("Muted".into());
    t.nodes.get_mut("bd").unwrap().enter = Some(Pose {
        opacity: None,
        x: None,
        y: None,
        scale: None,
        w: Some(0.0),
        h: None,
    });
    t.seal();
    t
}

/// (integration-r6) `other axis` leaves out a frame where a text under
/// the node is held (it takes no room until it lands), and judges one
/// where only a text elsewhere is: a held text leaves other layouts
/// alone.
#[test]
fn other_axis_waits_only_for_the_nodes_own_held_text() {
    let sc = scenario("");
    let other = |r: &Report| {
        r.failures(CheckId::Contain)
            .iter()
            .any(|f| f.key.as_deref() == Some("bd") && f.msg.starts_with("other axis"))
    };
    let t = badge_with_held_text(true);
    let r = check(&sc, &t);
    assert!(!other(&r), "{}", show(&r, &t));
    let t = badge_with_held_text(false);
    let r = check(&sc, &t);
    assert!(other(&r), "{}", show(&r, &t));
}

// --- eval-rules-6: rings, folded gaps, wrapping rows, posed margins

mod eval_rules_6 {
    use super::*;
    use strand_eval::ring::{RingRec, crossings, rays};
    use strand_eval::trace::{CurveRec, Flow, PlaceRec, SpringRec, StartRec};

    /// A 100 × 60 card with `radius: 14` and a 1 px border at scale 1,
    /// its ring drawn as kurbo draws two rounded boxes, the inner one's
    /// radius `inner_r`.
    fn ringed(inner_r: f64) -> RunTrace {
        use kurbo::{RoundedRect, Shape as _};
        let frame = [10.0, 10.0, 110.0, 70.0];
        let mut path = RoundedRect::new(frame[0], frame[1], frame[2], frame[3], 14.0).to_path(0.1);
        path.extend(RoundedRect::new(11.0, 11.0, 109.0, 69.0, inner_r).to_path(0.1));
        let drawn = rays(frame)
            .into_iter()
            .map(|ray| {
                crossings(&path, ray)
                    .into_iter()
                    .map(|v| v as f32)
                    .collect()
            })
            .collect();
        let mut t = shape(2, |_| vec![row("card", [10.0, 10.0, 100.0, 60.0]).draws()]);
        for f in &mut t.frames {
            f.rings.push(RingRec {
                key: "card".into(),
                s: 1,
                frame,
                scale: 1.0,
                width: 1.0,
                radius: [14.0; 4],
                drawn: Vec::clone(&drawn),
            });
        }
        t.seal();
        t
    }

    /// A border's inner edge is its box inset by its width, each radius
    /// less the width (CSS): drawn so, `coherence` passes; drawn with the
    /// outer radius kept inside (held-out sets G and H's inner-radius
    /// mutants), the ring is thicker on each corner's bisector and fails.
    #[test]
    fn coherence_holds_a_border_to_its_css_ring() {
        let sc = scenario("");
        let t = ringed(13.0);
        let r = check(&sc, &t);
        assert_eq!(
            status(&r, CheckId::Coherence),
            Status::Pass,
            "{}",
            show(&r, &t)
        );
        let t = ringed(14.0);
        let r = check(&sc, &t);
        assert!(
            r.failures(CheckId::Coherence)
                .iter()
                .any(|f| f.key.as_deref() == Some("card") && f.msg.starts_with("ring:")),
            "{}",
            show(&r, &t)
        );
    }

    /// A col (`gap: 6`) of `a`, `n` (its height springing from 10 to 0)
    /// and `b`, `b` laid `gap(h)` past `n` at each frame.
    fn collapsing(gap: impl Fn(f32) -> f32) -> RunTrace {
        let hs = [10.0, 10.0, 7.0, 4.0, 2.0, 0.0];
        let mut t = shape(5, |k| {
            let h = hs[k as usize];
            vec![
                row("col", [0.0, 0.0, 100.0, 60.0]),
                row("a", [0.0, 0.0, 100.0, 10.0]).draws(),
                row("n", [0.0, 16.0, 100.0, h]).draws(),
                row("b", [0.0, 16.0 + h + gap(h), 100.0, 10.0]).draws(),
            ]
        });
        t.nodes.get_mut("col").unwrap().kind = "col".into();
        for k in ["a", "n", "b"] {
            t.nodes.get_mut(k).unwrap().parent = Some("col".into());
        }
        for f in &mut t.frames {
            f.wants = vec![1];
            f.gaps.insert("col".into(), 6.0);
            if f.k >= 1 {
                f.sp.push(SpringRec {
                    key: "n".into(),
                    s: 1,
                    of: "h".into(),
                    at: None,
                    v: vec![hs[f.k as usize]],
                    to: vec![0.0],
                    c: CurveRec::Spring { k: 300.0, z: 1.0 },
                    eps: vec![0.01],
                    rest: (f.k == 1).then(|| vec![10.0]),
                    start: (f.k == 1).then(|| StartRec {
                        last: Some(1_000_000_000),
                        shift: Vec::new(),
                    }),
                    enter: None,
                    ask: None,
                });
            }
        }
        t.seal();
        t
    }

    fn folded_gap_findings(r: &Report) -> usize {
        r.failures(CheckId::Continuity)
            .iter()
            .filter(|f| f.msg.contains("min(gap, size)"))
            .count()
    }

    /// The gap beside a collapsing slot folds with it, `min(gap, size)`
    /// at every frame (decisions.md wave3-pixels p2): kept whole while
    /// the slot is smaller than the gap (held-out sets G and H's
    /// gap-jump mutants: the gap gone at once, or kept until the end) is
    /// a finding on the sibling across it.
    #[test]
    fn continuity_folds_a_collapsing_slots_gap() {
        let sc = scenario("");
        let t = collapsing(|h| h.min(6.0));
        let r = check(&sc, &t);
        assert_eq!(folded_gap_findings(&r), 0, "{}", show(&r, &t));
        for bad in [|_: f32| 6.0f32, |h: f32| if h < 6.0 { 0.0 } else { 6.0 }] {
            let t = collapsing(bad);
            let r = check(&sc, &t);
            assert!(
                r.failures(CheckId::Continuity)
                    .iter()
                    .any(|f| f.key.as_deref() == Some("b") && f.msg.contains("min(gap, size)")),
                "{}",
                show(&r, &t)
            );
        }
        // A sibling with a margin of its own is not judged.
        let mut t = collapsing(|_| 6.0);
        t.nodes.get_mut("b").unwrap().flow = Flow::MARGIN;
        t.seal();
        let r = check(&sc, &t);
        assert_eq!(folded_gap_findings(&r), 0, "{}", show(&r, &t));
    }

    /// A 100 px row holding a text 80 px wide and a 40 px box of its own
    /// width, 20 px past the row, at rest.
    fn full_row(loose: bool) -> RunTrace {
        let mut t = shape(2, |_| {
            vec![
                row("r", [0.0, 0.0, 100.0, 20.0]),
                row("t", [0.0, 0.0, 80.0, 20.0]).draws(),
                row("i", [80.0, 0.0, 40.0, 20.0]).draws(),
            ]
        });
        t.nodes.get_mut("r").unwrap().kind = "row".into();
        t.nodes.get_mut("t").unwrap().kind = "text".into();
        t.nodes.get_mut("i").unwrap().flow = Flow::SIZED;
        for k in ["t", "i"] {
            t.nodes.get_mut(k).unwrap().parent = Some("r".into());
        }
        for f in &mut t.frames {
            if loose {
                f.loose = vec!["t".into()];
            }
        }
        t.seal();
        t
    }

    /// A full row's children give way down to their least width, a plain
    /// text's its longest word (design.md "Layout"; decisions.md
    /// wave3-pixels): a row laid past its box beside a text of several
    /// words drawn on one line (held-out set G's wrap mutant) fails
    /// `contain`; one whose text is a single word (it cannot break) does
    /// not.
    #[test]
    fn contain_holds_a_full_row_to_its_wrapping_text() {
        let sc = scenario("");
        let t = full_row(false);
        let r = check(&sc, &t);
        assert!(
            !r.failures(CheckId::Contain)
                .iter()
                .any(|f| f.msg.starts_with("wrap:")),
            "{}",
            show(&r, &t)
        );
        let t = full_row(true);
        let r = check(&sc, &t);
        assert!(fails_on(&r, CheckId::Contain, "t", "w"), "{}", show(&r, &t));
        // `shrink: 0` on the text: it does not give way.
        let mut t = full_row(true);
        t.nodes.get_mut("t").unwrap().flow = Flow::NO_SHRINK;
        t.seal();
        let r = check(&sc, &t);
        assert!(
            !r.failures(CheckId::Contain)
                .iter()
                .any(|f| f.msg.starts_with("wrap:")),
            "{}",
            show(&r, &t)
        );
    }

    /// A bar and an OSD anchored to the bottom (surface 2) whose
    /// delegated pose moves it 24 px down, put `shift` from its rest
    /// place by the margins sent.
    fn posed(shift: [f32; 2]) -> RunTrace {
        let mut t = shape(3, |_| {
            let bar = row("bar", [0.0, 0.0, 400.0, 30.0]).draws();
            let mut osd = row("osd", [0.0, 0.0, 100.0, 24.0]).draws();
            osd.surface = 2;
            vec![bar, osd]
        });
        for f in &mut t.frames {
            f.sizes.insert(2, [100.0, 24.0]);
            f.origins.insert(1, [0.0, 0.0]);
            f.origins.insert(2, [150.0, 236.0]);
            f.painted = vec![1, 2];
            f.poses.insert(
                2,
                PoseRec {
                    opacity: 1.0,
                    scale: 1.0,
                    x: 0.0,
                    y: 23.6,
                },
            );
            f.shifts.insert(2, shift);
        }
        let mut bar = PlaceRec {
            anchor: "center".into(),
            layer: Some("top".into()),
            ..PlaceRec::default()
        };
        bar.edge = Some("top".into());
        let mut osd = PlaceRec {
            anchor: "bottom".into(),
            layer: Some("overlay".into()),
            ..PlaceRec::default()
        };
        osd.margin = [0.0, 0.0, 40.0, 0.0];
        osd.margin_set = true;
        t.surfaces = vec![
            SurfaceInfo {
                id: 1,
                label: "bar bar".into(),
                kind: "bar".into(),
                root: "bar".into(),
                places: vec![bar],
                ..SurfaceInfo::default()
            },
            SurfaceInfo {
                id: 2,
                label: "osd osd".into(),
                kind: "osd".into(),
                root: "osd".into(),
                places: vec![osd],
                ..SurfaceInfo::default()
            },
        ];
        t.seal();
        t
    }

    /// A delegated pose's offset is in output coordinates, and layer
    /// shell's margins count from the anchored edge: the margins sent
    /// for it put the surface where the offset says, to the whole pixel
    /// (`placement`'s `pose`); a bottom margin grown instead of shrunk
    /// (held-out set H's pose-sign mutant) moves it up and fails. What
    /// the eye sees moves by the margins sent, not by the offset asked.
    #[test]
    fn placement_holds_a_posed_surface_where_its_offset_puts_it() {
        let sc = scenario("screen = { width = 400, height = 300, scale = 1.0 }");
        let t = posed([0.0, 24.0]);
        let r = check(&sc, &t);
        assert!(
            !r.failures(CheckId::Placement)
                .iter()
                .any(|f| f.msg.starts_with("pose:")),
            "{}",
            show(&r, &t)
        );
        let on = t.on_screen().expect("posed");
        let osd = on.frames[1].n.iter().find(|r| r.key == "osd").unwrap();
        assert_eq!(osd.visual[1], 24.0, "moved by the margins sent");
        let t = posed([0.0, -24.0]);
        let r = check(&sc, &t);
        assert!(
            fails_on(&r, CheckId::Placement, "osd", "y"),
            "{}",
            show(&r, &t)
        );
        let t = posed([0.0, 0.0]);
        let r = check(&sc, &t);
        assert!(
            fails_on(&r, CheckId::Placement, "osd", "y"),
            "{}",
            show(&r, &t)
        );
    }
}

// --- eval-rules-5: false alarms and timing rules

/// A node of a panel the compositor slides in from 300 px off its edge
/// (`compositor_poses`), shown only once the pose has brought it onto
/// its surface: its pose `x` at each tick, its box at `x0` on the
/// surface.
fn slid_in(poses: &[f32], x0: f32) -> RunTrace {
    let end = poses.len() as u32 - 1;
    // The panel opens at tick 1: nothing of it before.
    let mut t = shape(end, |k| {
        if k == 0 {
            return Vec::new();
        }
        let r = row("knob", [x0, 5.0, 20.0, 10.0]).mot(Motions::ENTER);
        vec![r]
    });
    for f in &mut t.frames {
        if f.k == 0 {
            continue;
        }
        f.poses.insert(
            1,
            PoseRec {
                opacity: 1.0,
                scale: 1.0,
                x: poses[f.k as usize],
                y: 0.0,
            },
        );
        // (integration-r7) The compositor moves it by the margins sent,
        // whole px (`Frame::shifts`).
        f.shifts.insert(1, [poses[f.k as usize].round(), 0.0]);
        if f.k == end {
            for r in &mut f.n {
                r.mot = 0;
                r.emot = 0;
            }
        }
    }
    t.seal();
    t
}

/// (eval-rules-5) A node that comes onto the screen under a pose the
/// compositor applies travels the pose's way, not the part of it that
/// shows: shown first 40 px from rest, its next step of 35 px is the
/// slide's (held-out set G's control centre, its switch's knob). A pose
/// that snaps the rest of its way in one tick still jumps.
#[test]
fn a_node_carried_onto_the_screen_by_a_pose_travels_the_poses_way() {
    let sc = scenario("");
    let eased = [300.0, 300.0, 220.0, 120.0, 40.0, 5.0, 0.0, 0.0, 0.0];
    let t = slid_in(&eased, 250.0);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let snapped = [300.0, 300.0, 300.0, 260.0, 0.0, 0.0, 0.0];
    let t = slid_in(&snapped, 20.0);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "knob", "x"),
        "{}",
        show(&r, &t)
    );
}

/// A page sliding out of its clip carries its rows (their inherited
/// offset in flight), its ghost gone at tick 6; a row shown only on the
/// slide's first frame travels the page's way, not its one step (held-out
/// set G's control centre, a Wi-Fi row's icon). One that jumps further
/// than its carrier's slide allows (`jump` px right at tick 1) does not.
fn slid_out(jump: f32) -> RunTrace {
    let mut t = shape(8, move |k| {
        if k >= 6 {
            return Vec::new();
        }
        let off = [0.0, -67.0, -164.0, -228.0, -256.0, -263.0][k as usize];
        let mut page = row("page", [49.0 + off, 0.0, 256.0, 30.0])
            .laid_at(49.0, 0.0)
            .spring(off, 0.0);
        page.clip = Some([49.0, 0.0, 256.0, 30.0]);
        let x = if k == 1 {
            57.0 + off + jump
        } else {
            57.0 + off
        };
        let mut icon = row("icon", [x, 8.0, 14.0, 14.0]).laid_at(57.0, 8.0);
        icon.flight = [off, 0.0];
        icon.inherited = [off, 0.0];
        if k > 0 {
            page = page.mot(Motions::EXIT);
            page.hidden = Some("inert".into());
            icon = icon.mot(Motions(0));
            icon.emot = Motions::EXIT.0;
            icon.hidden = Some("inert".into());
        }
        vec![page, icon]
    });
    t.nodes.get_mut("icon").unwrap().parent = Some("page".into());
    t.seal();
    t
}

#[test]
fn a_node_leaving_through_a_clip_travels_its_carriers_way() {
    let sc = scenario("");
    let t = slid_out(0.0);
    let r = check(&sc, &t);
    assert!(
        !fails_on(&r, CheckId::Teleport, "icon", "x"),
        "{}",
        show(&r, &t)
    );
    let t = slid_out(300.0);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "icon", "x"),
        "{}",
        show(&r, &t)
    );
}

/// A text in a pill whose width springs from 90 to 150 changes its
/// content as the spring starts: it steps from its old width to the new
/// content laid in the room the frame gives it (held-out set G's
/// fractional pills). `same_width` keeps the new content's width the old
/// one's: then nothing the content did explains the jump.
fn content_change(same_width: bool) -> RunTrace {
    let mut t = shape(6, move |k| {
        let pill_w = [90.0, 106.0, 128.0, 143.0, 150.0, 150.0, 150.0][k as usize];
        let spring = if (1..=4).contains(&k) {
            Motions::SIZE_SPRING
        } else {
            Motions(0)
        };
        let pill = row("pill", [96.0, 4.0, pill_w, 22.0])
            .mot(spring)
            .auth(Axes::W);
        let (text, ink) = match (k, same_width) {
            (0, _) => ("CPU 12%", 48.0),
            (_, false) => ("CPU 12% · RAM 3.1 GB", 120.0f32.min(pill_w)),
            (_, true) => ("RAM 3.1%", 48.0),
        };
        let w = if k == 0 {
            49.6
        } else if same_width {
            pill_w.min(120.0)
        } else {
            ink
        };
        let mut txt = row("text", [96.0, 10.0, w, 9.0]);
        txt.emot = spring.0;
        txt.ink = Some([96.0, 10.0, ink, 9.0]);
        txt.paint = Some(strand_eval::paint::PaintRec {
            fg: vec!["1a1b20ff".into()],
            gl: vec![text.into()],
            ..Default::default()
        });
        vec![pill, txt]
    });
    t.nodes.get_mut("text").unwrap().parent = Some("pill".into());
    t.seal();
    t
}

/// (eval-rules-5) A content change is a step, not a jump of the motion
/// it happens under; a width the new content does not explain is.
#[test]
fn a_text_content_change_under_a_size_spring_is_a_step() {
    let sc = scenario("");
    let t = content_change(false);
    let r = check(&sc, &t);
    assert!(
        !fails_on(&r, CheckId::Teleport, "text", "w"),
        "{}",
        show(&r, &t)
    );
    let t = content_change(true);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "text", "w"),
        "{}",
        show(&r, &t)
    );
}

/// (eval-rules-5) A box held at `scale: 0.88` (pressed, at rest) draws
/// what it holds scaled about its centre, off the places layout gave
/// them: not a seam against a neighbour outside it. The same edges drawn
/// apart with nothing scaling them are.
#[test]
fn tiling_compares_no_edge_across_an_ancestors_scale() {
    let sc = scenario("");
    let shape_of = |scaled: bool| {
        let mut t = shape(1, move |_| {
            let mut button = row("button", [230.0, 3.0, 26.0, 26.0]);
            if scaled {
                button.scale = [0.88, 0.88];
                button.visual = [231.5625, 4.5625, 22.875, 22.875];
            }
            let mut icon = row("icon", [235.0, 8.0, 16.0, 16.0]).draws();
            icon.visual = [235.953, 8.953, 14.078, 14.078];
            let mail = row("mail", [271.0, 8.0, 16.0, 16.0]).draws();
            vec![button, icon, mail]
        });
        t.nodes.get_mut("icon").unwrap().parent = Some("button".into());
        t.seal();
        t
    };
    let t = shape_of(true);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Tiling),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = shape_of(false);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Tiling),
        Status::Fail,
        "{}",
        show(&r, &t)
    );
}

/// (integration-r7) Inside a box held at `scale: 0.88` (centre 243, 16),
/// an icon (235..251) and a badge laid flush after it (251..255) go
/// through one map, so they still meet on screen at 243 + 0.88 x 8 =
/// 250.04: a pressed or hovered box keeps its tiling checked. A badge
/// whose left edge is drawn where layout put it, unscaled (a seam inside
/// the box), fails.
#[test]
fn tiling_judges_edges_inside_a_scaled_ancestor_in_its_space() {
    let sc = scenario("");
    let shape_of = |seam: bool| {
        let mut t = shape(1, move |_| {
            let mut button = row("button", [230.0, 3.0, 26.0, 26.0]);
            button.scale = [0.88, 0.88];
            button.visual = [231.5625, 4.5625, 22.875, 22.875];
            let mut icon = row("icon", [235.0, 8.0, 16.0, 16.0]).draws();
            icon.visual = [235.953, 8.953, 14.078, 14.078];
            let mut badge = row("badge", [251.0, 8.0, 4.0, 16.0]).draws();
            let x = if seam { 251.0 } else { 250.031 };
            badge.visual = [x, 8.953, 253.5 - x, 14.078];
            vec![button, icon, badge]
        });
        for k in ["icon", "badge"] {
            t.nodes.get_mut(k).unwrap().parent = Some("button".into());
        }
        t.seal();
        t
    };
    let t = shape_of(false);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Tiling),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = shape_of(true);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Tiling, "icon", "x") || fails_on(&r, CheckId::Tiling, "badge", "x"),
        "{}",
        show(&r, &t)
    );
}

/// A posed surface closing (opacity 0.8 to 0.4 over ticks 1-2), then
/// opened again at tick 3 (`reopened`: its root plays its enter and no
/// longer its exit) or still closing, its pose coming back to 1.
fn closing_reopened(reopened: bool) -> RunTrace {
    let mut t = shape(5, move |k| {
        let m = match k {
            0 => Motions(0),
            1 | 2 => Motions::EXIT | Motions::ENTER,
            _ if reopened => Motions::ENTER,
            _ => Motions::EXIT,
        };
        let mut p = row("pop", [0.0, 0.0, 100.0, 40.0]).mot(m);
        p.surface = 2;
        vec![p]
    });
    for f in &mut t.frames {
        f.painted = vec![2];
        f.sizes.insert(2, [100.0, 40.0]);
        let op = [1.0, 0.8, 0.4, 0.6, 0.9, 1.0][f.k as usize];
        f.poses.insert(
            2,
            PoseRec {
                opacity: op,
                scale: 1.0,
                x: 0.0,
                y: 0.0,
            },
        );
    }
    t.surfaces = vec![SurfaceInfo {
        id: 2,
        root: "pop".into(),
        ..Default::default()
    }];
    // (integration-r7) Logic opened it, closed it at tick 1, and opened
    // it again at tick 3.
    t.opened
        .insert("pop".into(), if reopened { vec![0, 3] } else { vec![0] });
    t.closed.insert("pop".into(), vec![1]);
    t.seal();
    t
}

/// (eval-rules-5) A surface opened again while it closed is not closing:
/// its pose coming back toward rest is its enter's (held-out set G's
/// control centre, closed and reopened mid-slide). (integration-r7) Read
/// from logic's diff, which created its root again: a renderer that
/// plays its root's enter without logic reopening it is not excused.
#[test]
fn a_surface_opened_again_while_closing_may_pose_back() {
    let sc = scenario("");
    let pose_back = |r: &Report| {
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("pose back"))
    };
    let t = closing_reopened(true);
    let r = check(&sc, &t);
    assert!(!pose_back(&r), "{}", show(&r, &t));
    let t = closing_reopened(false);
    let r = check(&sc, &t);
    assert!(pose_back(&r), "{}", show(&r, &t));
    let mut t = closing_reopened(true);
    t.opened.insert("pop".into(), vec![0]);
    let r = check(&sc, &t);
    assert!(pose_back(&r), "{}", show(&r, &t));
}

/// A posed surface (surface 2, root `pop`, `exit { scale: 0.9 }`) that
/// logic closes at tick 1, its pose's scale at each tick from `scale`,
/// as the trace records it (to 1/64), and the root's motion bits `bits`.
fn closing_scaled(scale: [f32; 7], bits: Motions) -> RunTrace {
    let mut t = shape(6, move |k| {
        let mut p = row("pop", [0.0, 0.0, 100.0, 40.0]).mot(if k == 0 { Motions(0) } else { bits });
        p.surface = 2;
        vec![p]
    });
    for f in &mut t.frames {
        f.painted = vec![2];
        f.sizes.insert(2, [100.0, 40.0]);
        f.poses.insert(
            2,
            PoseRec {
                opacity: 1.0,
                scale: strand_eval::trace::q(scale[f.k as usize]),
                x: 0.0,
                y: 0.0,
            },
        );
    }
    t.surfaces = vec![SurfaceInfo {
        id: 2,
        root: "pop".into(),
        detached: Some(7),
        ..Default::default()
    }];
    t.nodes.get_mut("pop").unwrap().exit = Some(Pose {
        scale: Some(0.9),
        ..Pose::default()
    });
    t.opened.insert("pop".into(), vec![0]);
    t.closed.insert("pop".into(), vec![1]);
    t.seal();
    t
}

/// (integration-r7 part 2, decisions.md exit-overshoot) An exit's
/// spatial spring springs past its pose by `$motion.spatial`'s 2.8%
/// (design.md) and settles back onto it: a 0.9 scale's 0.8972 is
/// recorded 57/64 and settles to 58/64, which is no pose back. Coming
/// back past the exit pose toward rest still is, and so is a renderer
/// that drops the exit logic asked for (its root shows no exit bit) and
/// commits rest.
#[test]
fn an_exit_that_overshoots_its_pose_and_settles_onto_it_is_no_pose_back() {
    let sc = scenario("");
    let pose_back = |r: &Report| {
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("pose back"))
    };
    let settles = [1.0, 0.96, 0.92, 0.8972, 0.899, 0.9, 0.9];
    let t = closing_scaled(settles, Motions::EXIT);
    let r = check(&sc, &t);
    assert!(!pose_back(&r), "{}", show(&r, &t));
    let back = [1.0, 0.96, 0.92, 0.8972, 0.94, 0.97, 0.97];
    let t = closing_scaled(back, Motions::EXIT);
    let r = check(&sc, &t);
    assert!(pose_back(&r), "{}", show(&r, &t));
    // Logic closed it; the renderer played no exit and went back to rest.
    let dropped = [1.0, 0.96, 0.92, 1.0, 1.0, 1.0, 1.0];
    let t = closing_scaled(dropped, Motions(0));
    let r = check(&sc, &t);
    assert!(pose_back(&r), "{}", show(&r, &t));
}

/// A list swiped 60 px over 80 ms (five ticks of 12 px from tick 1) with
/// motion reduced, its offset at each tick from `offset`.
fn reduced_swipe(offset: impl Fn(u32) -> f32) -> (Scenario, RunTrace) {
    let text = "id = \"synth\"\n\n=== shell.strand\nbar Top { height: 30 }\n=== steps\nrest\n\
                mark fling\nswipe 60 over 80ms\nrest\n";
    let file = eval_root().join("scenarios/regressions/synth.scn");
    let sc = Scenario::parse(text, &file).unwrap_or_else(|e| panic!("{e}"));
    let line = sc
        .steps
        .iter()
        .find(|s| s.text.starts_with("swipe"))
        .map(|s| s.line)
        .unwrap();
    let mut t = shape(10, |_| vec![row("list", [0.0, 0.0, 200.0, 100.0])]);
    t.segments[1].reduced_motion = true;
    t.events.push(EventRec {
        k: 1,
        line,
        text: "swipe 60 over 80ms".into(),
        segment: Some(1),
        ..Default::default()
    });
    for f in &mut t.frames {
        f.offsets.insert("list".into(), offset(f.k));
    }
    t.seal();
    (sc, t)
}

/// (eval-rules-5) With motion reduced a scroll moves with the fingers
/// and a lift flings nothing (decisions.md m4-lists-w1: "`reduced_motion`
/// lands a step at once and does not fling"): held by `teleport` in the
/// run's own reduced segments and by `twin` in its reduced re-run. A
/// fling that lands at once (held-out set H's m-h18) is past the
/// fingers.
#[test]
fn reduced_motion_scrolls_only_with_the_fingers() {
    let follows = |k: u32| 12.0 * k.min(5) as f32;
    let (sc, t) = reduced_swipe(follows);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Teleport),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let flings = |k: u32| if k >= 5 { 310.0 } else { 12.0 * k as f32 };
    let (sc, t) = reduced_swipe(flings);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Teleport)
            .iter()
            .any(|f| f.msg.starts_with("reduced fling") && f.k == Some(5)),
        "{}",
        show(&r, &t)
    );
    // The twin: a run with full motion flings; its reduced re-run must
    // not.
    let (_, mut full) = reduced_swipe(|k| {
        if k >= 5 {
            75.0 + 10.0 * (k - 5) as f32
        } else {
            12.0 * k as f32
        }
    });
    full.segments[1].reduced_motion = false;
    full.seal();
    let (_, twin_ok) = reduced_swipe(follows);
    let r = checks::evaluate(&sc, &full, Some(&twin_ok), None, None);
    assert!(
        !r.failures(CheckId::Twin)
            .iter()
            .any(|f| f.msg.starts_with("reduced fling"))
    );
    let (_, twin_bad) = reduced_swipe(flings);
    let r = checks::evaluate(&sc, &full, Some(&twin_bad), None, None);
    assert!(
        r.failures(CheckId::Twin)
            .iter()
            .any(|f| f.msg.starts_with("reduced fling")),
        "{}",
        show(&r, &full)
    );
}

/// (integration-r7 part 2) With motion reduced, a list scrolled to 300
/// takes a wheel notch at tick 1, a `set` at tick 3 that filters it
/// shorter (its offset clamps to 0 at once, as a reveal or a filter
/// moves it by design), and a notch at tick 5; its offset at each tick
/// from `offset`. The bound starts again where the `set` left it.
fn reduced_filtered(offset: impl Fn(u32) -> f32) -> (Scenario, RunTrace) {
    let text = "id = \"synth\"\n\n=== shell.strand\nbar Top { height: 30 }\n=== steps\nrest\n\
                mark find\nscroll 1\nset q x\nscroll 1\nrest\n";
    let file = eval_root().join("scenarios/regressions/synth.scn");
    let sc = Scenario::parse(text, &file).unwrap_or_else(|e| panic!("{e}"));
    let lines: Vec<(u32, String)> = sc
        .steps
        .iter()
        .filter(|s| s.text.starts_with("scroll") || s.text.starts_with("set"))
        .map(|s| (s.line, s.text.clone()))
        .collect();
    let mut t = shape(10, |_| vec![row("list", [0.0, 0.0, 200.0, 100.0])]);
    t.segments[1].reduced_motion = true;
    for ((line, text), k) in lines.into_iter().zip([1, 3, 5]) {
        t.events.push(EventRec {
            k,
            line,
            text,
            segment: Some(1),
            ..Default::default()
        });
    }
    for f in &mut t.frames {
        f.offsets.insert("list".into(), offset(f.k));
    }
    t.seal();
    (sc, t)
}

#[test]
fn a_reduced_scroll_is_bounded_again_after_another_step() {
    let fling = |r: &Report| {
        r.failures(CheckId::Teleport)
            .iter()
            .any(|f| f.msg.starts_with("reduced fling"))
    };
    let follows = |k: u32| match k {
        0 => 300.0,
        1 | 2 => 315.0,
        3 | 4 => 0.0,
        _ => 15.0,
    };
    let (sc, t) = reduced_filtered(follows);
    let r = check(&sc, &t);
    assert!(!fling(&r), "{}", show(&r, &t));
    // A fling after the filter is still past the fingers.
    let flings = |k: u32| if k >= 6 { 200.0 } else { follows(k) };
    let (sc, t) = reduced_filtered(flings);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Teleport)
            .iter()
            .any(|f| f.msg.starts_with("reduced fling") && f.k == Some(6)),
        "{}",
        show(&r, &t)
    );
}

/// A bar's pill (surface 1, at 0,0) and a panel's card (surface 2, at
/// 110,40) share a `morph` name. The panel opens at tick 1: the card's
/// box at each tick on its surface from `card`; the pill shows
/// throughout unless `alone`.
fn panel_morph(card: impl Fn(u32) -> [f32; 4] + 'static, alone: bool) -> RunTrace {
    let mut t = shape(8, move |k| {
        let mut rows = Vec::new();
        if k == 0 && !alone {
            rows.push(row("pill", [189.0, 7.0, 103.0, 19.0]).draws());
        }
        if k >= 1 {
            let b = card(k);
            let mut c = row("card", [0.0, 0.0, 260.0, 90.0]).draws();
            c.surface = 2;
            c.visual = b;
            if b != [0.0, 0.0, 260.0, 90.0] {
                c = c.mot(Motions::SHARED_MORPH);
            }
            rows.push(c);
        }
        rows
    });
    for f in &mut t.frames {
        f.sizes.insert(1, [480.0, 32.0]);
        f.origins.insert(1, [0.0, 0.0]);
        if f.k >= 1 {
            f.painted = vec![2];
            f.sizes.insert(2, [260.0, 90.0]);
            f.origins.insert(2, [110.0, 40.0]);
        }
    }
    for k in ["pill", "card"] {
        if let Some(m) = t.nodes.get_mut(k) {
            m.morph = Some("media".into());
        }
    }
    t.seal();
    t
}

/// The card's way from the pill (on the output 189,7 103×19; on its
/// surface 79,-33) to its own box over six ticks.
fn from_pill(k: u32) -> [f32; 4] {
    let p = ((k - 1) as f32 / 5.0).min(1.0);
    let e = 1.0 - (1.0 - p).powi(3);
    let a = [79.0, -33.0, 103.0, 19.0];
    let b = [0.0, 0.0, 260.0, 90.0];
    [0, 1, 2, 3].map(|i| a[i] + (b[i] - a[i]) * e)
}

/// (eval-rules-5, cross-surface-morph) A node with a `morph` name that
/// comes on screen while another of its name shows starts from that
/// box, on the output (each surface's origin plus its box), and grows to
/// its own; one that pops in at its own box fails, as one that starts
/// elsewhere. With no partner it shows at its own box.
#[test]
fn a_named_node_coming_on_screen_starts_from_its_partners_box() {
    let sc = scenario("");
    let arrival = |r: &Report| {
        r.failures(CheckId::Coherence)
            .iter()
            .any(|f| f.msg.starts_with("morph arrival"))
    };
    let t = panel_morph(from_pill, false);
    let r = check(&sc, &t);
    assert!(!arrival(&r), "{}", show(&r, &t));
    // Popped in at its box (the morph never played).
    let t = panel_morph(|_| [0.0, 0.0, 260.0, 90.0], false);
    let r = check(&sc, &t);
    assert!(arrival(&r), "{}", show(&r, &t));
    // From the pill's corner, scaled about its centre: off the way.
    let t = panel_morph(
        |k| {
            if k == 1 {
                [79.0 - 78.0, -33.0 - 35.0, 103.0, 19.0]
            } else {
                from_pill(k)
            }
        },
        false,
    );
    let r = check(&sc, &t);
    assert!(arrival(&r), "{}", show(&r, &t));
    // Half way in one tick after it started.
    let t = panel_morph(|k| if k == 2 { from_pill(5) } else { from_pill(k) }, false);
    let r = check(&sc, &t);
    assert!(arrival(&r), "{}", show(&r, &t));
    // Alone: at its box; flying from nowhere fails.
    let t = panel_morph(|_| [0.0, 0.0, 260.0, 90.0], true);
    let r = check(&sc, &t);
    assert!(!arrival(&r), "{}", show(&r, &t));
    let t = panel_morph(from_pill, true);
    let r = check(&sc, &t);
    assert!(arrival(&r), "{}", show(&r, &t));
}

/// (integration-r8) A box is snapped to physical pixels where it is
/// drawn, before its ancestors' transforms, so a named node arriving
/// inside a sheet its morph draws eight times its height is on its way
/// within eight pixels on y: 3 px off it passes there, and fails with
/// nothing magnifying it; 20 px off fails under the sheet too.
#[test]
fn a_named_nodes_way_gives_what_its_ancestors_magnify() {
    let sc = scenario("");
    let arrival = |r: &Report| {
        r.failures(CheckId::Coherence)
            .iter()
            .any(|f| f.msg.starts_with("morph arrival"))
    };
    let nested = |off: f32, mag: f32| {
        let mut t = panel_morph(
            move |k| {
                let mut b = from_pill(k);
                if k == 1 {
                    b[1] += off;
                }
                b
            },
            false,
        );
        for f in &mut t.frames {
            if f.k >= 1 {
                let mut s = row("sheet", [0.0, 0.0, 260.0, 90.0]);
                s.surface = 2;
                s.scale = if f.k == 1 { [1.0, mag] } else { [1.0, 1.0] };
                f.n.push(s);
            }
        }
        t.nodes.insert("sheet".into(), meta("sheet", None));
        t.nodes.get_mut("card").unwrap().parent = Some("sheet".into());
        t.seal();
        t
    };
    let t = nested(3.0, 8.0);
    let r = check(&sc, &t);
    assert!(!arrival(&r), "{}", show(&r, &t));
    let t = nested(3.0, 1.0);
    let r = check(&sc, &t);
    assert!(arrival(&r), "{}", show(&r, &t));
    let t = nested(20.0, 8.0);
    let r = check(&sc, &t);
    assert!(arrival(&r), "{}", show(&r, &t));
}

/// (integration-r7 part 2) A named node that comes on screen with no
/// partner shows at its own box unless something declared moves it: the
/// renderer's own motion bits (a glide it gave the card) excuse nothing,
/// so a card flown in from nowhere with a glide fails; an `enter` pose
/// declared on it, or on an ancestor, excuses its way in.
#[test]
fn a_named_node_alone_is_excused_only_by_a_declared_motion() {
    let sc = scenario("");
    let arrival = |r: &Report| {
        r.failures(CheckId::Coherence)
            .iter()
            .any(|f| f.msg.starts_with("morph arrival"))
    };
    let glides = |enter: Option<&str>| {
        let mut t = panel_morph(from_pill, true);
        for f in &mut t.frames {
            for r in &mut f.n {
                if r.key == "card" && f.k <= 6 {
                    r.mot = Motions::GLIDE.0;
                    r.emot = Motions::GLIDE.0;
                }
            }
        }
        if let Some(k) = enter {
            if !t.nodes.contains_key(k) {
                t.nodes.insert(k.into(), meta(k, None));
            }
            if k != "card" {
                t.nodes.get_mut("card").unwrap().parent = Some(k.into());
            }
            t.nodes.get_mut(k).unwrap().enter = Some(Pose {
                y: Some(-40.0),
                ..Pose::default()
            });
        }
        t.seal();
        t
    };
    let t = glides(None);
    let r = check(&sc, &t);
    assert!(arrival(&r), "{}", show(&r, &t));
    let t = glides(Some("card"));
    let r = check(&sc, &t);
    assert!(!arrival(&r), "{}", show(&r, &t));
    let t = glides(Some("sheet"));
    let r = check(&sc, &t);
    assert!(!arrival(&r), "{}", show(&r, &t));
}

/// (integration-r7) A named node's own box is where it is laid out at
/// its first frame, the box a morph springs toward: a card shown alone
/// at its box, whose layout a later change of the segment moves 20 px
/// down (a row above it grew), passes; read against its last frame, it
/// was "20 px off its own box". One shown off its laid box still fails.
#[test]
fn a_named_nodes_own_box_is_its_layout_where_it_arrives() {
    let sc = scenario("");
    let arrival = |r: &Report| {
        r.failures(CheckId::Coherence)
            .iter()
            .any(|f| f.msg.starts_with("morph arrival"))
    };
    let moved_later = |off: f32| {
        let mut t = panel_morph(|_| [0.0, 0.0, 260.0, 90.0], true);
        for f in &mut t.frames {
            for r in &mut f.n {
                if r.key == "card" && f.k == 1 {
                    r.visual[1] += off;
                }
                if r.key == "card" && f.k >= 4 {
                    r.laid[1] += 20.0;
                    r.visual[1] += 20.0;
                    r.drawn[1] += 20.0;
                }
            }
        }
        t.seal();
        t
    };
    let t = moved_later(0.0);
    let r = check(&sc, &t);
    assert!(!arrival(&r), "{}", show(&r, &t));
    let t = moved_later(12.0);
    let r = check(&sc, &t);
    assert!(arrival(&r), "{}", show(&r, &t));
}

/// A panel (surface 1, 220×76 at 188,12 on a 420×300 output) closing
/// under a pose the compositor applies, sliding right toward 200 px as
/// it fades, a dot 18 px into it drawn at each tick in `drawn`.
fn posed_close(drawn: &'static [bool]) -> RunTrace {
    const POSE: [(f32, f32); 8] = [
        (0.0, 1.0),
        (199.9, 0.25),
        (205.6, 0.16),
        (204.6, 0.09),
        (202.4, 0.05),
        (200.8, 0.03),
        (200.1, 0.015),
        (199.9, 0.0),
    ];
    let mut t = shape(7, move |k| {
        let mut rows = vec![row("panel", [0.0, 0.0, 220.0, 76.0]).mot(if k > 0 {
            Motions::EXIT
        } else {
            Motions(0)
        })];
        if drawn[k as usize] {
            rows.push(row("dot", [18.0, 40.0, 12.0, 12.0]).draws());
        }
        rows
    });
    for f in &mut t.frames {
        let (x, opacity) = POSE[f.k as usize];
        f.sizes.insert(1, [220.0, 76.0]);
        f.origins.insert(1, [188.0, 12.0]);
        f.poses.insert(
            1,
            PoseRec {
                opacity,
                scale: 1.0,
                x,
                y: 0.0,
            },
        );
        // (integration-r7) Moved by the margins sent, whole px.
        f.shifts.insert(1, [x.round(), 0.0]);
    }
    t.nodes.get_mut("dot").unwrap().parent = Some("panel".into());
    t.seal();
    t
}

/// (eval-rules-5) A pose the compositor applies moves the surface, not
/// what is drawn in it: a row is cut by its buffer unposed, and by the
/// output posed. A dot near the edge of a panel sliding out past its own
/// width stays on the output throughout, and fades: no flash. One drawn
/// on one frame alone still flashes.
#[test]
fn a_posed_surface_cuts_its_rows_by_its_buffer_and_the_output() {
    let sc = scenario("screen = { width = 420, height = 300, scale = 1.0 }");
    let flash = |r: &Report| {
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("flash") && f.key.as_deref() == Some("dot"))
    };
    let t = posed_close(&[true; 8]);
    let r = check(&sc, &t);
    assert!(!flash(&r), "{}", show(&r, &t));
    let t = posed_close(&[true, false, false, false, true, false, false, false]);
    let r = check(&sc, &t);
    assert!(flash(&r), "{}", show(&r, &t));
    // Off the output: a 300 px wide output ends where the posed dot
    // starts (188 + 200 + 18 > 300); drawn on one frame there, it shows
    // on none.
    let sc = scenario("screen = { width = 300, height = 300, scale = 1.0 }");
    let t = posed_close(&[true, false, false, false, true, false, false, false]);
    let r = check(&sc, &t);
    assert!(!flash(&r), "{}", show(&r, &t));
}

/// A text centred in its slot whose content narrows at tick 1: its
/// start edge moves right by half the step (`by`), its width by the step.
fn centred_change(by: f32) -> RunTrace {
    placed_change(by, Some(0.5))
}

/// [`centred_change`] with the text placed in its pill by `share` of its
/// width step (`NodeMeta::x_share`).
fn placed_change(by: f32, share: Option<f32>) -> RunTrace {
    let mut t = shape(3, move |k| {
        // The pill springs narrower from tick 1, its text with it.
        let spring = if k == 1 || k == 2 {
            Motions::SIZE_SPRING
        } else {
            Motions(0)
        };
        let pill_w = [150.0, 148.0, 146.0, 146.0][k as usize];
        let pill = row("pill", [96.0, 4.0, pill_w, 22.0])
            .mot(spring)
            .auth(Axes::W);
        let (text, w) = if k == 0 {
            ("CPU 12% · RAM 3.1 GB", 134.0)
        } else {
            ("CPU 12%", 50.0)
        };
        let x = if k == 0 { 104.0 } else { 104.0 + by };
        // Laid where it was: what moved it is the content alone.
        let mut txt = row("text", [x, 10.0, w, 9.0]).laid_at(104.0, 10.0);
        txt.emot = spring.0;
        txt.ink = Some([x, 10.0, w, 9.0]);
        txt.paint = Some(strand_eval::paint::PaintRec {
            fg: vec!["1a1b20ff".into()],
            gl: vec![text.into()],
            ..Default::default()
        });
        vec![pill, txt]
    });
    let m = t.nodes.get_mut("text").unwrap();
    m.parent = Some("pill".into());
    m.x_share = share;
    t.seal();
    t
}

/// (integration-r7 part 2) A text at the start of a content-sized row
/// (`line`, no width of its own) that its pill centres: the text's
/// content narrows by 84 px at tick 1 while the pill's width springs 2 px
/// narrower, so the row re-centres and the text's left edge moves right
/// by half the row's change (and half the pill's), not by its own slot's
/// share (none). `dx` is how far its left edge moves at tick 1.
fn nested_change(dx: f32) -> RunTrace {
    use strand_eval::trace::Flow;
    let mut t = shape(3, move |k| {
        let spring = if k == 1 || k == 2 {
            Motions::SIZE_SPRING
        } else {
            Motions(0)
        };
        let pill_w = [150.0, 148.0, 146.0, 146.0][k as usize];
        let pill = row("pill", [96.0, 4.0, pill_w, 22.0])
            .mot(spring)
            .auth(Axes::W);
        let (text, w) = if k == 0 {
            ("CPU 12% · RAM 3.1 GB", 134.0)
        } else {
            ("CPU 12%", 50.0)
        };
        let x = if k == 0 {
            104.0
        } else {
            104.0 + dx - (k as f32 - 1.0)
        };
        let mut line = row("line", [x, 4.0, w, 22.0]).laid_at(x, 4.0);
        line.emot = spring.0;
        let mut txt = row("text", [x, 10.0, w, 9.0]).laid_at(x, 10.0);
        txt.emot = spring.0;
        txt.ink = Some([x, 10.0, w, 9.0]);
        txt.paint = Some(strand_eval::paint::PaintRec {
            fg: vec!["1a1b20ff".into()],
            gl: vec![text.into()],
            ..Default::default()
        });
        vec![pill, line, txt]
    });
    let m = t.nodes.get_mut("line").unwrap();
    m.parent = Some("pill".into());
    m.x_share = Some(0.5);
    m.flow &= !Flow::SIZED;
    let m = t.nodes.get_mut("text").unwrap();
    m.parent = Some("line".into());
    m.x_share = Some(0.0);
    t.nodes.get_mut("pill").unwrap().flow |= Flow::SIZED;
    t.seal();
    t
}

/// (integration-r7 part 2) The share by which a text follows its own
/// content step combines up its content-sized ancestors, each by its
/// declared place in its parent and its own change of width: a text at
/// the start of a row its pill centres moves half the row's change.
/// Not moving with it, or moving the wrong way, still jumps.
#[test]
fn a_text_in_a_centred_content_sized_row_moves_with_half_its_step() {
    let sc = scenario("");
    let t = nested_change(41.0);
    let r = check(&sc, &t);
    assert!(
        !fails_on(&r, CheckId::Teleport, "text", "x"),
        "{}",
        show(&r, &t)
    );
    for dx in [0.0, -41.0] {
        let t = nested_change(dx);
        let r = check(&sc, &t);
        assert!(
            fails_on(&r, CheckId::Teleport, "text", "x"),
            "{dx}: {}",
            show(&r, &t)
        );
    }
}

/// (eval-rules-5) A content step moves a text's left edge in its slot
/// the other way: a centred text that narrows by 84 px moves 42 px
/// right. Moving left, against its step, it jumps. (integration-r7) By
/// exactly the share its parent's declared alignment gives: at the start
/// it does not move, at the end it moves all 84 px; a text at the start
/// that moves 42 px, or one whose parent fixes no share, jumps.
#[test]
fn a_centred_text_moves_with_its_content_step() {
    let sc = scenario("");
    let t = centred_change(42.0);
    let r = check(&sc, &t);
    assert!(
        !fails_on(&r, CheckId::Teleport, "text", "x"),
        "{}",
        show(&r, &t)
    );
    let t = centred_change(-42.0);
    let r = check(&sc, &t);
    assert!(
        fails_on(&r, CheckId::Teleport, "text", "x"),
        "{}",
        show(&r, &t)
    );
    for (by, share) in [(0.0, Some(0.0)), (84.0, Some(1.0)), (0.0, None)] {
        let t = placed_change(by, share);
        let r = check(&sc, &t);
        assert!(
            !fails_on(&r, CheckId::Teleport, "text", "x"),
            "{by} {share:?}: {}",
            show(&r, &t)
        );
    }
    for (by, share) in [(42.0, Some(0.0)), (42.0, Some(1.0)), (42.0, None)] {
        let t = placed_change(by, share);
        let r = check(&sc, &t);
        assert!(
            fails_on(&r, CheckId::Teleport, "text", "x"),
            "{by} {share:?}: {}",
            show(&r, &t)
        );
    }
}

// --- (eval-rules-7) false alarms fixed at their cause

/// A text label under a list's clip (`[0, 10, 300, 20]`) whose line box
/// pokes a pixel into the clip on every frame but tick 2, where it ends
/// on the clip's edge (`hidden: clipped`); its glyphs are drawn at `ink`
/// within the line box, and `bg` gives it a fill of its own.
fn label_at_clip(ink_y: f32, bg: bool) -> RunTrace {
    shape(6, |k| {
        let y = if k == 2 { -3.0 } else { -2.0 };
        let mut r = row("now", [100.0, y, 20.0, 13.0]);
        r.clip = Some([0.0, 10.0, 300.0, 20.0]);
        r.ink = Some([100.0, y + 2.0 + ink_y, 20.0, 5.0]);
        r.text = Some("S".into());
        r.paint = Some(strand_eval::paint::PaintRec {
            bg: if bg {
                vec!["404040ff".into()]
            } else {
                Vec::new()
            },
            fg: vec!["1a1b20a6".into()],
            gl: vec!["now".into()],
            ..Default::default()
        });
        if k == 2 {
            r.hidden = Some("clipped".into());
        }
        vec![r]
    })
}

/// (eval-rules-7) Set J's clipboard list: a text that paints only its
/// glyphs shows where its ink is, not its line box. Its line box ending
/// on the clip for a tick, while its glyphs lie above the clip on every
/// frame, is no blink; glyphs that reach into the clip around that tick,
/// or a fill of its own that does, still blink.
#[test]
fn a_text_shows_where_its_glyphs_are_not_its_line_box() {
    let sc = scenario("");
    // Glyphs 0..5 (the line box from -2): above the clip at 10.
    let t = label_at_clip(0.0, false);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Vanish),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    // Glyphs reaching the clip (8..13 against a clip from 10): shown at
    // ticks 1 and 3, gone at 2.
    let t = label_at_clip(8.0, false);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("vanish: gone for 1") && f.k == Some(2)),
        "{}",
        show(&r, &t)
    );
    // A fill of its own is drawn over the whole box.
    let t = label_at_clip(0.0, true);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("vanish: gone for 1") && f.k == Some(2)),
        "{}",
        show(&r, &t)
    );
}

/// (eval-rules-7) Set J's network pages: a row carried out with its page
/// unmounts at its full pose, but wholly past the clip its ancestors set
/// (`[20, 0, 280, 30]`): nothing of it shows, so nothing pops. The same
/// row unmounting inside the clip pops.
#[test]
fn pop_out_passes_a_node_that_leaves_cut_out_by_its_clip() {
    let sc = scenario("");
    let fade = Pose {
        opacity: Some(0.0),
        ..Pose::default()
    };
    let leaving = |clip_x: f32| {
        exiting(fade, 4, move |k| {
            let x = 30.0 - 7.0 * k as f32;
            let mut r = row("leave", [30.0, 6.0, 16.0, 12.0]).at(x, 6.0);
            r.clip = Some([clip_x, 0.0, 300.0 - clip_x, 30.0]);
            r.hidden = Some("inert".into());
            r
        })
    };
    let t = leaving(20.0);
    let r = check(&sc, &t);
    assert!(
        !r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("pop-out")),
        "{}",
        show(&r, &t)
    );
    let t = leaving(0.0);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("pop-out") && f.k == Some(4)),
        "{}",
        show(&r, &t)
    );
}

/// A button (`btn`) on a strip filled `faf9ff` whose default fill
/// `e6e5eb` gives way at tick 1 to `$accent.container` (`455e91`)
/// springing in from clear to alpha `2f` over ticks 1..=10, under a state
/// layer of the label colour at alpha `state`.
fn fill_handover(state: u8) -> RunTrace {
    let mut t = shape(12, |k| {
        let s = 1.0 - (1.0 - f64::from(k.min(10)) / 10.0).powi(3);
        let mut strip = row("strip", [0.0, 0.0, 300.0, 30.0]);
        strip.paint = Some(strand_eval::paint::PaintRec {
            bg: vec!["faf9ffff".into()],
            ..Default::default()
        });
        let mut b = row("btn", [8.0, 3.0, 60.0, 24.0]);
        b.paint = Some(strand_eval::paint::PaintRec {
            bg: if k == 0 {
                vec!["e6e5ebff".into()]
            } else {
                vec![
                    format!("455e91{:02x}", (47.0 * s).round() as u8),
                    format!("1a1b20{state:02x}"),
                ]
            },
            ..Default::default()
        });
        let b = if (1..10).contains(&k) {
            b.mot(Motions::FILL_SPRING)
        } else {
            b
        };
        vec![strip, b]
    });
    t.nodes.get_mut("btn").unwrap().parent = Some("strip".into());
    t.seal();
    t
}

/// (eval-rules-7) Set J's drawer button: where a node's fills come and
/// go, what the eye sees is their composite over what lies under it. A
/// default fill handed over to an accent container springing in under a
/// hover's state layer darkens steadily from `e6e5eb`: it passes, where
/// reading the default fill and the accent as one fill's way failed. The
/// same handover under no state layer flashes lighter first (the default
/// fill gone at once, the accent still clear): it turns back from its
/// end, and fails.
#[test]
fn colour_holds_the_composite_of_fills_that_come_and_go() {
    let sc = scenario("");
    let t = fill_handover(0x14);
    let r = check(&sc, &t);
    assert_eq!(
        status(&r, CheckId::Colour),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = fill_handover(0x00);
    let r = check(&sc, &t);
    assert!(
        r.failures(CheckId::Colour)
            .iter()
            .any(|f| f.msg.starts_with("composite") && f.key.as_deref() == Some("btn")),
        "{}",
        show(&r, &t)
    );
}

/// (eval-rules-7) Practice set 8's launcher: rows exit to `opacity: 0;
/// height: 0` inside a list sized by them, and the frame they reach their
/// pose the list is 0 tall: drawn nothing there, they unmount after a
/// last frame 5 px tall and 40 % opaque. Nothing of them could show the
/// frame after, so that is no pop-out; the same exit ended while the list
/// still has room (5 px tall the frame after) pops. (integration-r8) So
/// does an exit cut short half way, its rows unmounted 20 px tall after a
/// 10 px step: the list sized by them shuts the frame after because they
/// were taken out, not because their exit arrived; and so does one whose
/// list shuts on the last frame it is drawn in (still 20 px tall, cut out
/// by the list's empty clip), judged where it last showed.
#[test]
fn pop_out_passes_a_node_whose_clipping_parent_shuts_the_frame_after() {
    let sc = scenario("");
    let shut_at = |hs: [f32; 4], from: u32, after: f32| {
        let mut t = shape(10, |k| {
            let h = hs[k.min(3) as usize];
            let list_h = if k < from { h } else { after };
            let mut v = vec![row("list", [0.0, 0.0, 200.0, list_h])];
            if k <= 3 {
                let mut r = row("leave", [0.0, 0.0, 200.0, h]).draws();
                r.clip = Some([0.0, 0.0, 200.0, list_h]);
                let r = if k == 0 {
                    r
                } else {
                    r.op(1.0 - 0.2 * k as f32)
                        .mot(Motions::OPACITY_SPRING | Motions::EXIT)
                };
                v.push(r);
            }
            v
        });
        t.nodes.get_mut("list").unwrap().clips = true;
        let leave = t.nodes.get_mut("leave").unwrap();
        leave.parent = Some("list".into());
        leave.exit = Some(Pose {
            opacity: Some(0.0),
            h: Some(0.0),
            ..Pose::default()
        });
        t.seal();
        t
    };
    let pops = |t: &RunTrace, k: u32| {
        let r = check(&sc, t);
        r.failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("pop-out") && f.k == Some(k))
    };
    let shut = |after: f32| shut_at([40.0, 30.0, 15.0, 5.0], 4, after);
    let t = shut(0.0);
    assert!(!pops(&t, 3), "{}", show(&check(&sc, &t), &t));
    let t = shut(5.0);
    assert!(pops(&t, 3), "{}", show(&check(&sc, &t), &t));
    // Cut short: 40, 30, 25 then 20 px, gone with 20 px of its exit left.
    let t = shut_at([40.0, 30.0, 25.0, 20.0], 4, 0.0);
    assert!(pops(&t, 3), "{}", show(&check(&sc, &t), &t));
    // The list shut on its last frame: it last showed at k2, 25 px tall.
    let t = shut_at([40.0, 30.0, 25.0, 20.0], 3, 0.0);
    assert!(pops(&t, 2), "{}", show(&check(&sc, &t), &t));
}

/// (evalfix) A removed card (`exit { opacity: 0 }`) fades out over ticks
/// 1 to 6, drawn until tick `gone` (inclusive), its chip riding in it
/// with an `exit { opacity: 0; y: -12 }` of its own that the subtree
/// does not play: the chip keeps its own opacity and offset and fades
/// with the card. The chip is drawn until tick `chip` (inclusive).
fn ghost(chip: u32, gone: u32) -> RunTrace {
    let fade = [1.0, 0.86, 0.62, 0.41, 0.26, 0.08, 0.0, 0.0];
    let mut t = shape(10, |k| {
        let mut v = vec![row("bar", [0.0, 0.0, 300.0, 30.0])];
        if k > gone {
            return v;
        }
        let op = fade[(k as usize).min(7)];
        let exiting = k >= 1;
        let mut card = row("card", [10.0, 4.0, 200.0, 22.0]).draws().op(op);
        let mut c = row("chip", [20.0, 8.0, 40.0, 14.0]).draws();
        c.op = op;
        if exiting {
            card = card
                .mot(Motions::OPACITY_SPRING | Motions::EXIT)
                .auth(Axes::OPACITY);
            card.hidden = Some(if op <= 0.0 { "opacity0" } else { "inert" }.into());
            c = c.mot(Motions::EXIT);
            c.emot = (Motions::EXIT | Motions::OPACITY_SPRING).0;
            c.hidden = Some("inert".into());
        }
        v.push(card);
        // The renderer draws no child of a node at opacity 0.
        if k <= chip && op > 0.0 {
            v.push(c);
        }
        v
    });
    t.nodes.get_mut("card").unwrap().parent = Some("bar".into());
    t.nodes.get_mut("card").unwrap().exit = Some(Pose {
        opacity: Some(0.0),
        ..Pose::default()
    });
    let c = t.nodes.get_mut("chip").unwrap();
    c.parent = Some("card".into());
    c.exit = Some(Pose {
        opacity: Some(0.0),
        y: Some(-12.0),
        ..Pose::default()
    });
    t.seal();
    t
}

#[test]
fn pop_out_judges_a_removed_subtree_at_its_root() {
    let sc = scenario("");
    let pops = |t: &RunTrace| -> Vec<(String, Option<u32>, String)> {
        check(&sc, t)
            .failures(CheckId::Vanish)
            .iter()
            .filter(|f| f.msg.starts_with("pop-out"))
            .map(|f| (f.key.clone().unwrap_or_default(), f.k, f.msg.clone()))
            .collect()
    };
    // The card fades to nothing and unmounts; its chip, not drawn once
    // the card is at opacity 0, rode along at its own full opacity.
    let t = ghost(10, 8);
    assert!(pops(&t).is_empty(), "{}", show(&check(&sc, &t), &t));
    // The chip gone at tick 2 while the card still shows at 0.41.
    let t = ghost(2, 8);
    let p = pops(&t);
    assert!(
        p.iter()
            .any(|(k, at, m)| k == "chip" && *at == Some(2) && m.contains("removed subtree")),
        "{p:?}"
    );
    // Not drawn at all once the card exits: gone at tick 0, its last
    // frame before the subtree was removed.
    let t = ghost(0, 8);
    let p = pops(&t);
    assert!(
        p.iter()
            .any(|(k, at, m)| k == "chip" && *at == Some(0) && m.contains("removed subtree")),
        "{p:?}"
    );
    // The card itself unmounted at tick 3, at 0.41: its root pops out.
    let t = ghost(10, 3);
    let p = pops(&t);
    assert!(
        p.iter().any(|(k, at, _)| k == "card" && *at == Some(3)),
        "{p:?}"
    );
    assert!(!p.iter().any(|(k, _, _)| k == "chip"), "{p:?}");
}

/// (evalfix review) A card with `exit { opacity: 0 }`, its chip inside
/// it, that logic removes at tick 1 (`RunTrace::removed`) and the
/// renderer drops whole: no ghost and no `EXIT` bits, both drawn at full
/// opacity at tick 0 and gone from tick 1. With `removed` false nothing
/// records the removal (a card unmounted with its parent, whose exit is
/// not the subtree's).
fn dropped_exit(removed: bool) -> RunTrace {
    let mut t = shape(6, |k| {
        let mut v = vec![row("bar", [0.0, 0.0, 300.0, 30.0])];
        if k == 0 {
            v.push(row("card", [10.0, 4.0, 200.0, 22.0]).draws());
            v.push(row("chip", [20.0, 8.0, 40.0, 14.0]).draws());
        }
        v
    });
    let card = t.nodes.get_mut("card").unwrap();
    card.parent = Some("bar".into());
    card.exit = Some(Pose {
        opacity: Some(0.0),
        ..Pose::default()
    });
    let chip = t.nodes.get_mut("chip").unwrap();
    chip.parent = Some("card".into());
    chip.exit = Some(Pose {
        opacity: Some(0.0),
        y: Some(-12.0),
        ..Pose::default()
    });
    if removed {
        t.removed.insert("card".into(), vec![1]);
    }
    t.seal();
    t
}

/// (evalfix review) Pop-out reads a removal from what logic did, not
/// from the renderer's motion bits: a removed root whose exit was
/// dropped unmounts at opacity 1 and fails on its last frame; the chip
/// gone with it is not judged. An exit played after the same removal
/// passes, nothing is held where nothing records a removal, and under
/// reduced motion a pose snaps.
#[test]
fn pop_out_holds_a_removed_root_whose_exit_was_dropped() {
    let sc = scenario("");
    let pops = |t: &RunTrace| -> Vec<(String, Option<u32>, String)> {
        check(&sc, t)
            .failures(CheckId::Vanish)
            .iter()
            .filter(|f| f.msg.starts_with("pop-out"))
            .map(|f| (f.key.clone().unwrap_or_default(), f.k, f.msg.clone()))
            .collect()
    };
    let t = dropped_exit(true);
    let p = pops(&t);
    assert!(
        p.iter().any(|(k, at, m)| k == "card"
            && *at == Some(0)
            && m.contains("its exit not played")
            && m.contains("opacity 1.000 (its pose's 0)")),
        "{p:?}"
    );
    assert!(!p.iter().any(|(k, _, _)| k == "chip"), "{p:?}");
    let t = dropped_exit(false);
    assert!(pops(&t).is_empty(), "{}", show(&check(&sc, &t), &t));
    let mut t = ghost(10, 8);
    t.removed.insert("card".into(), vec![1]);
    t.seal();
    assert!(pops(&t).is_empty(), "{}", show(&check(&sc, &t), &t));
    let mut t = dropped_exit(true);
    t.segments[1].reduced_motion = true;
    t.seal();
    assert!(pops(&t).is_empty(), "{}", show(&check(&sc, &t), &t));
}

/// (eval-rules-7) Practice set 8's OSD opened under reduced motion: drawn
/// once, then left on screen unchanged for a second until its surface
/// goes. The timeline's next frame comes 60 ticks later, and a node shown
/// for that long did not flash; shown at one tick of three in a row, it
/// does.
#[test]
fn a_frame_left_on_screen_for_long_is_no_flash() {
    let sc = scenario("");
    let shown = |idle: bool| {
        let mut t = shape(70, |k| {
            let mut v = vec![row("lead", [8.0, 6.0, 16.0, 12.0]).draws()];
            if k == 5 {
                v.push(row("osd", [30.0, 6.0, 16.0, 12.0]).draws());
            }
            v
        });
        if idle {
            t.frames.retain(|f| !(6..65).contains(&f.k));
        }
        t.seal();
        t
    };
    let flashes = |t: &RunTrace| {
        check(&sc, t)
            .failures(CheckId::Vanish)
            .iter()
            .any(|f| f.msg.starts_with("flash"))
    };
    let t = shown(true);
    assert!(!flashes(&t), "{}", show(&check(&sc, &t), &t));
    let t = shown(false);
    assert!(flashes(&t), "{}", show(&check(&sc, &t), &t));
}

// --- eval-rules-8: keyframe tracks, time held still, shadow reach

/// `keyframes shake { 0%, 100% { x: 0 }; 25% { x: -4 }; 75% { x: 4 };
/// duration: 300ms }`, the matrix's.
fn shake() -> strand_eval::trace::KeyframesRec {
    let x = |v: f32| BTreeMap::from([("x".to_string(), v)]);
    strand_eval::trace::KeyframesRec {
        stops: vec![
            (0.0, x(0.0)),
            (0.25, x(-4.0)),
            (0.75, x(4.0)),
            (1.0, x(0.0)),
        ],
        d: 300_000_000,
        repeat: Some(1),
        ..Default::default()
    }
}

/// The shake's x at progress `p`, piecewise linear between its stops;
/// with `span_bug`, each segment's way taken over the stop's whole
/// fraction (held-out set I's keyframe mutant), which snaps at the stop.
fn shake_x(p: f64, span_bug: bool) -> f64 {
    let stops = [(0.0, 0.0), (0.25, -4.0), (0.75, 4.0), (1.0, 0.0)];
    let i = stops.iter().rposition(|s| s.0 <= p).unwrap_or(0).min(2);
    let (a, b) = (stops[i], stops[i + 1]);
    let u = if span_bug {
        ((p - a.0) / b.0).clamp(0.0, 1.0)
    } else {
        (p - a.0) / (b.0 - a.0)
    };
    a.1 + (b.1 - a.1) * u
}

/// Ticks `0..=end` of node `s` laid at x 36, the shake started at tick
/// 1, `x(p)` drawn at progress `p` (`None`: the play is over).
fn played(end: u32, x: impl Fn(Option<f64>) -> f64) -> RunTrace {
    let t0 = 1_000_000_000 + 16_666_667u64;
    let mut t = shape(end, |k| {
        let t_ns = 1_000_000_000 + u64::from(k) * 16_666_667;
        let p = (k >= 1)
            .then(|| (t_ns - t0) as f64 / 300_000_000.0)
            .filter(|p| *p < 1.0);
        let dx = if k >= 1 { x(p) as f32 } else { 0.0 };
        vec![
            row("s", [36.0 + dx, 10.0, 20.0, 10.0])
                .laid_at(36.0, 10.0)
                .mot(Motions::KEYFRAMES | Motions::TIME),
        ]
    });
    t.keyframes.insert("shake".into(), shake());
    for f in t.frames.iter_mut().filter(|f| f.k >= 1) {
        f.timed.insert(
            "s".into(),
            strand_eval::trace::TimedRec {
                play: Some(("shake".into(), 1)),
                t: false,
            },
        );
    }
    t.seal();
    t
}

#[test]
fn a_keyframes_track_through_its_stops_passes_continuity() {
    let t = played(25, |p| p.map_or(0.0, |p| shake_x(p, false)));
    let r = check(&scenario(""), &t);
    assert_eq!(
        status(&r, CheckId::Continuity),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

#[test]
fn a_keyframes_track_that_snaps_at_a_stop_fails_continuity() {
    // Held-out set I's mutant: the segment from 25% to 75% runs over
    // 0.75 of the run and so arrives short, then snaps 3 px at the stop.
    let t = played(25, |p| p.map_or(0.0, |p| shake_x(p, true)));
    let r = check(&scenario(""), &t);
    assert!(
        fails_on(&r, CheckId::Continuity, "s", "x"),
        "{}",
        show(&r, &t)
    );
    assert!(
        show(&r, &t).contains("track: playing `shake`"),
        "{}",
        show(&r, &t)
    );
}

#[test]
fn a_keyframes_track_that_ignores_its_easing_fails_continuity() {
    // A pulse on `ease_in_out` (a bézier) multiplying the node's own
    // 0.8: drawn eased, it passes; drawn linearly, it fails.
    let pulse = strand_eval::trace::KeyframesRec {
        stops: vec![
            (0.0, BTreeMap::from([("opacity".to_string(), 1.0)])),
            (0.5, BTreeMap::from([("opacity".to_string(), 0.45)])),
            (1.0, BTreeMap::from([("opacity".to_string(), 1.0)])),
        ],
        d: 600_000_000,
        repeat: None,
        ease: strand_eval::trace::EaseRec::Bezier([0.42, 0.0, 0.58, 1.0]),
        ..Default::default()
    };
    let run = |eased: bool| {
        let t0 = 1_000_000_000 + 16_666_667u64;
        let block = pulse.clone();
        let mut t = shape(40, |k| {
            let t_ns = 1_000_000_000 + u64::from(k) * 16_666_667;
            let op = if k >= 1 {
                let p = ((t_ns - t0) as f64 / 600_000_000.0).fract();
                let (a, b, u) = if p < 0.5 {
                    (1.0, 0.45, p / 0.5)
                } else {
                    (0.45, 1.0, (p - 0.5) / 0.5)
                };
                let u = if eased {
                    strand_eval::checks::track::bezier([0.42, 0.0, 0.58, 1.0], u)
                } else {
                    u
                };
                0.8 * (a + (b - a) * u)
            } else {
                0.8
            };
            vec![
                row("s", [36.0, 10.0, 20.0, 10.0])
                    .op(op as f32)
                    .mot(Motions::KEYFRAMES | Motions::TIME),
            ]
        });
        t.keyframes.insert("pulse".into(), block);
        for f in t.frames.iter_mut().filter(|f| f.k >= 1) {
            f.timed.insert(
                "s".into(),
                strand_eval::trace::TimedRec {
                    play: Some(("pulse".into(), 1)),
                    t: false,
                },
            );
        }
        t.seal();
        t
    };
    let t = run(true);
    let r = check(&scenario(""), &t);
    assert_eq!(
        status(&r, CheckId::Continuity),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
    let t = run(false);
    let r = check(&scenario(""), &t);
    assert!(
        fails_on(&r, CheckId::Continuity, "s", "opacity"),
        "{}",
        show(&r, &t)
    );
}

#[test]
fn the_checks_bezier_is_css_cubic_bezier() {
    use strand_eval::checks::track::bezier;
    // `ease_in_out`'s middle is its middle; `linear`'s control points
    // give the identity; the ends are fixed.
    assert!((bezier([0.42, 0.0, 0.58, 1.0], 0.5) - 0.5).abs() < 1e-6);
    assert!((bezier([0.25, 0.25, 0.75, 0.75], 0.3) - 0.3).abs() < 1e-6);
    assert!(bezier([0.42, 0.0, 0.58, 1.0], 0.0).abs() < 1e-6);
    assert!((bezier([0.42, 0.0, 0.58, 1.0], 1.0) - 1.0).abs() < 1e-6);
    // CSS `ease-in` (0.42, 0, 1, 1) at a quarter: about 0.0935.
    assert!((bezier([0.42, 0.0, 1.0, 1.0], 0.25) - 0.0935).abs() < 1e-3);
}

/// Ticks `0..=end` of a node a time signal drives, its opacity `op(k)`,
/// motion reduced from tick 5; `driven` ticks carry logic's changes.
fn reduced_pulse(end: u32, op: impl Fn(u32) -> f32, driven: &[u32]) -> RunTrace {
    let mut t = shape(end, |k| {
        vec![row("s", [36.0, 10.0, 20.0, 10.0]).op(op(k)).draws()]
    });
    for f in t.frames.iter_mut() {
        f.reduced = f.k >= 5;
        f.driven = driven.contains(&f.k) || f.k == 5;
        f.timed.insert(
            "s".into(),
            strand_eval::trace::TimedRec {
                play: None,
                t: true,
            },
        );
    }
    t.seal();
    t
}

#[test]
fn a_time_signal_held_still_under_reduced_motion_passes() {
    // It breathes until motion is reduced at tick 5, then stands still;
    // a change logic drives at tick 12 moves it once.
    let t = reduced_pulse(
        20,
        |k| match k {
            0..5 => 0.6 + 0.04 * k as f32,
            5..12 => 0.6,
            _ => 0.9,
        },
        &[12],
    );
    let r = check(&scenario(""), &t);
    assert_eq!(
        status(&r, CheckId::Continuity),
        Status::Pass,
        "{}",
        show(&r, &t)
    );
}

#[test]
fn a_time_signal_that_runs_on_under_reduced_motion_fails() {
    // Held-out set J's loop mutant: the pulse goes on through a `wait`
    // with motion reduced.
    let t = reduced_pulse(20, |k| 0.6 + 0.02 * k as f32, &[]);
    let r = check(&scenario(""), &t);
    assert!(
        fails_on(&r, CheckId::Continuity, "s", "opacity"),
        "{}",
        show(&r, &t)
    );
    assert!(
        show(&r, &t).contains("still: with motion reduced"),
        "{}",
        show(&r, &t)
    );
}

/// One frame's shadow at scale 1.5: its box `[10, 5, 40, 20]` logical,
/// `0 4px 12px` at alpha 0.4, its extent grown by `reach` device px past
/// its box moved by `dy` device px.
fn cast_at_1_5(reach: f64, dy: f64) -> RunTrace {
    let s = 1.5;
    let mut t = shape(3, |_| vec![row("s", [10.0, 5.0, 40.0, 20.0]).draws()]);
    for f in t.frames.iter_mut() {
        f.scale = s;
        let (x, y, w, h) = (10.0 * s, 5.0 * s + dy, 40.0 * s, 20.0 * s);
        let e = [x - reach, y - reach, w + 2.0 * reach, h + 2.0 * reach];
        f.shadows.push(strand_eval::trace::ShadowRec {
            key: "s".into(),
            s: 1,
            frame: [10.0, 5.0, 40.0, 20.0],
            extent: e.map(|v| (v / s) as f32),
            asked: [0.0, 4.0, 12.0, 0.0],
            a: 0.4,
        });
    }
    t.seal();
    t
}

#[test]
fn a_shadow_scaled_whole_passes_reach() {
    // σ = 12 × 1.5 / 2 = 9 device px; the renderer reaches 3σ and a
    // pixel; anything from where alpha 0.4 still shows (about 2.58σ) to
    // 4σ and two pixels passes.
    for reach in [28.0, 24.0, 37.0] {
        let t = cast_at_1_5(reach, 6.0);
        let r = check(&scenario(""), &t);
        assert_eq!(
            status(&r, CheckId::Coherence),
            Status::Pass,
            "{}",
            show(&r, &t)
        );
    }
}

#[test]
fn a_shadow_whose_blur_ignores_the_scale_fails_reach() {
    // Held-out set I's mutant: σ taken at scale 1 (6 device px), so it
    // reaches 19 px where the blur still shows to 23 px.
    let t = cast_at_1_5(19.0, 6.0);
    let r = check(&scenario(""), &t);
    assert!(
        fails_on(&r, CheckId::Coherence, "s", "shadow"),
        "{}",
        show(&r, &t)
    );
    assert!(
        show(&r, &t).contains("the shadow is cut"),
        "{}",
        show(&r, &t)
    );
    // And a blur scaled twice reaches past what any blur of 12 can.
    let t = cast_at_1_5(55.0, 6.0);
    let r = check(&scenario(""), &t);
    assert!(
        fails_on(&r, CheckId::Coherence, "s", "shadow"),
        "{}",
        show(&r, &t)
    );
}

#[test]
fn a_shadow_whose_offset_ignores_the_scale_fails_reach() {
    // `0 4px` at scale 1.5 moves it 6 device px, not 4.
    let t = cast_at_1_5(28.0, 4.0);
    let r = check(&scenario(""), &t);
    assert!(
        fails_on(&r, CheckId::Coherence, "s", "shadow"),
        "{}",
        show(&r, &t)
    );
    assert!(show(&r, &t).contains("centred"), "{}", show(&r, &t));
}
