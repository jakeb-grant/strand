//! (theme-colours) What a colour shows while the theme changes under it.
//!
//! Rail's switch from dark to light found three faults: a button's fill
//! with a timed curve shot past its orange to a bright yellow, the corners
//! its canvases draw went light ahead of the bar beside them, and a save
//! that changed the theme and a fill showed the new colour for a frame.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use strand_scene::canvas::DrawOp;
use strand_scene::*;
use strand_theme::{Options, Variant, from_seed};

const S: SurfaceId = SurfaceId(1);

/// Frame `k` of a 60 Hz surface.
fn at(k: u32) -> Duration {
    Duration::from_secs(1) + Duration::from_nanos(1_000_000_000 * u64::from(k) / 60)
}

fn timed(ms: u64) -> Transition {
    Transition::Duration {
        duration: Duration::from_millis(ms),
        easing: Easing::STANDARD,
    }
}

/// Rail's palette: greys of its metal, and one bright orange.
fn rail(dark: bool) -> TokenTable {
    let palette = from_seed(
        hex("#5f6b73"),
        Options {
            dark,
            variant: Variant::Neutral,
            ..Options::default()
        },
    );
    let mut t = strand_theme::defaults::base_tokens();
    palette.insert_into(&mut t);
    let orange = hex("#f5a524");
    let accent = if dark {
        orange
    } else {
        orange.lerp_oklab(hex("#000000"), 0.05)
    };
    t.insert("accent", PropValue::Color(accent));
    t
}

fn token(path: &str) -> PropValue {
    PropValue::Token(TokenExpr::path(path))
}

fn method(path: &str, method: TokenMethod, args: Vec<PropValue>) -> PropValue {
    PropValue::Token(TokenExpr::Method {
        receiver: Box::new(TokenExpr::path(path)),
        method,
        args: args
            .into_iter()
            .map(|a| TokenExpr::Value(Box::new(a)))
            .collect(),
    })
}

/// Rail's `theme.ground`: `is_dark ? $surface_low :
/// $surface_high.mix(metal, 0.09)`.
fn ground(dark: bool) -> PropValue {
    if dark {
        token("surface_low")
    } else {
        method(
            "surface_high",
            TokenMethod::Mix,
            vec![color("#5f6b73"), num(0.09)],
        )
    }
}

/// `$fg.alpha(0)`: what Rail's buttons are filled with at rest.
fn clear() -> PropValue {
    method("fg", TokenMethod::Alpha, vec![num(0.0)])
}

fn drawing(ops: Vec<DrawOp>) -> PropValue {
    PropValue::DrawList(Arc::from(ops))
}

fn corner(paint: PropValue) -> PropValue {
    drawing(vec![
        DrawOp::Rect {
            x: 0.0,
            y: 0.0,
            w: 40.0,
            h: 40.0,
        },
        DrawOp::FillThemed(paint),
    ])
}

fn set(id: NodeId, prop: Prop, value: PropValue, transition: Transition) -> SceneOp {
    SceneOp::SetProp {
        id,
        prop,
        value,
        transition,
    }
}

/// 40 px squares in a row on `#808080`, painted a frame at a time.
struct Row {
    r: strand_render::Renderer,
    buf: Buffer,
    nodes: Vec<NodeId>,
    k: u32,
}

impl Row {
    fn new(tokens: TokenTable, squares: &[(NodeKind, Prop, PropValue)]) -> Row {
        let mut b = Builder::default();
        b.diff.set_tokens(tokens, Transition::Instant);
        let root = b.node(NodeKind::Panel, None, vec![(Prop::Bg, color("#808080"))]);
        let nodes = squares
            .iter()
            .enumerate()
            .map(|(i, (kind, prop, value))| {
                b.node(
                    *kind,
                    Some(root),
                    vec![
                        (Prop::X, num(40.0 * i as f32)),
                        (Prop::Y, num(0.0)),
                        (Prop::Width, num(40.0)),
                        (Prop::Height, num(40.0)),
                        (*prop, value.clone()),
                    ],
                )
            })
            .collect();
        let mut r = renderer();
        assert!(r.apply(b.diff).is_empty());
        r.attach_surface(S, root);
        let mut row = Row {
            buf: Buffer::new(40 * squares.len() as u32, 40, Scale::ONE),
            r,
            nodes,
            k: 0,
        };
        row.buf.paint_at(&mut row.r, S, 0, at(0));
        row
    }

    fn apply(&mut self, ops: Vec<SceneOp>) {
        let mut d = SceneDiff::default();
        for op in ops {
            d.push(op);
        }
        assert!(self.r.apply(d).is_empty());
    }

    /// The red, green and blue in the middle of each square.
    fn px(&self) -> Vec<[u8; 3]> {
        (0..self.nodes.len() as u32)
            .map(|i| {
                let [b, g, r, _] = self.buf.px(40 * i + 20, 20);
                [r, g, b]
            })
            .collect()
    }

    /// The next frame's squares.
    fn frame(&mut self) -> Vec<[u8; 3]> {
        self.k += 1;
        self.buf.paint_at(&mut self.r, S, 0, at(self.k));
        self.px()
    }

    fn frames(&mut self, n: u32) -> Vec<Vec<[u8; 3]>> {
        (0..n).map(|_| self.frame()).collect()
    }
}

fn set_theme(dark: bool) -> SceneOp {
    SceneOp::SetTokens {
        table: rail(dark),
        transition: Transition::Default,
    }
}

/// `v` is between `a` and `b` on every channel, give or take a rounding.
fn between(v: [u8; 3], a: [u8; 3], b: [u8; 3]) -> bool {
    (0..3).all(|i| {
        let (lo, hi) = (a[i].min(b[i]), a[i].max(b[i]));
        v[i] >= lo.saturating_sub(2) && v[i] <= hi.saturating_add(2)
    })
}

/// A fill with a timed curve, lit in the theme's accent by the change that
/// swaps the theme: the accent moves while the fill does. It goes from
/// what was there to the accent, and is on it when its time is up.
#[test]
fn a_timed_fill_reaches_a_colour_the_theme_is_moving() {
    for (ms, by) in [(90, 6), (120, 8), (200, 12)] {
        let mut row = Row::new(rail(true), &[(NodeKind::Box, Prop::Bg, clear())]);
        let start = row.px()[0];
        let lit = set(row.nodes[0], Prop::Bg, token("accent"), timed(ms));
        row.apply(vec![lit, set_theme(false)]);
        let frames = row.frames(60);
        let end = frames[59][0];
        // The accent goes from the dark theme's to the light one's.
        let dark = [0xf5u8, 0xa5, 0x24];
        assert!((0..3).all(|i| dark[i].abs_diff(end[i]) <= 16));
        for (i, f) in frames.iter().enumerate() {
            assert!(
                between(f[0], start, end) || between(f[0], start, dark),
                "{ms} ms, frame {}: {:?} is not between {start:?} and {end:?}",
                i + 1,
                f[0]
            );
        }
        let landed = frames[by][0];
        assert!(
            (0..3).all(|i| landed[i].abs_diff(end[i]) <= 3),
            "{ms} ms: {landed:?} at frame {}, not {end:?}",
            by + 1
        );
        assert!(!row.r.wants_frame(S), "at rest");
    }
}

/// A corner a canvas fills in the bar's own colour is the bar's colour in
/// every frame of a theme change, whichever way it goes, for a tick's diff
/// (the table last) and a save's (the table first).
#[test]
fn a_drawing_keeps_the_colour_of_the_box_beside_it() {
    for dark in [true, false] {
        for table_first in [false, true] {
            let mut row = Row::new(
                rail(dark),
                &[
                    (NodeKind::Box, Prop::Bg, ground(dark)),
                    (NodeKind::Canvas, Prop::Draw, corner(ground(dark))),
                ],
            );
            let (bar, nook) = (row.nodes[0], row.nodes[1]);
            let mut ops = vec![
                set(bar, Prop::Bg, ground(!dark), Transition::Default),
                set(nook, Prop::Draw, corner(ground(!dark)), Transition::Default),
            ];
            ops.insert(if table_first { 0 } else { 2 }, set_theme(!dark));
            let was = row.px();
            row.apply(ops);
            let frames = row.frames(90);
            for (i, f) in frames.iter().enumerate() {
                assert_eq!(
                    f[0],
                    f[1],
                    "from dark {dark}, table first {table_first}, frame {}",
                    i + 1
                );
            }
            assert_ne!(frames[0], was, "it moves from the first frame");
            assert_ne!(frames[2], frames[89], "it does not jump");
            assert!(!row.r.wants_frame(S), "at rest");
        }
    }
}

/// Every solid paint of a drawing moves (a fill, an even-odd fill, a
/// stroke; themed or not); a gradient snaps, as a box's does.
#[test]
fn every_solid_paint_of_a_drawing_moves() {
    let rect = |x: f32| DrawOp::Rect {
        x,
        y: 0.0,
        w: 10.0,
        h: 40.0,
    };
    let list = |c: &str, themed: PropValue| {
        let hue = Paint::Solid(hex(c));
        drawing(vec![
            rect(0.0),
            DrawOp::Fill(hue.clone()),
            rect(10.0),
            DrawOp::FillEvenOdd(hue.clone()),
            DrawOp::MoveTo { x: 25.0, y: 0.0 },
            DrawOp::LineTo { x: 25.0, y: 40.0 },
            DrawOp::Stroke {
                paint: hue,
                width: 10.0,
            },
            rect(30.0),
            DrawOp::FillThemedEvenOdd(themed),
        ])
    };
    let mut row = Row::new(
        rail(true),
        &[(
            NodeKind::Canvas,
            Prop::Draw,
            list("#200000", token("surface_low")),
        )],
    );
    let next = list("#e00000", token("surface_high"));
    row.apply(vec![
        set(row.nodes[0], Prop::Draw, next, Transition::Default),
        set_theme(false),
    ]);
    let strips = |row: &Row| [5, 15, 25, 35].map(|x| row.buf.px(x, 20)[2]);
    row.frame();
    let first = strips(&row);
    row.frames(4);
    let mid = strips(&row);
    row.frames(85);
    let end = strips(&row);
    assert_eq!(end[..3], [0xe0; 3]);
    for i in 0..4 {
        assert!(
            first[i] < mid[i] && mid[i] < end[i],
            "strip {i}: {} {} {}",
            first[i],
            mid[i],
            end[i]
        );
    }
}

/// A drawing recorded again by the change that swaps the theme (its shape
/// reads something the change sets) whose paint names the token it named
/// before: that colour is the token's in every frame, as a box's of the
/// same token beside it is, and does not chase it. One that another change
/// then sends to another token goes there from where it is.
#[test]
fn a_paint_that_names_the_same_token_follows_it_exactly() {
    let shape = |w: f32, paint: PropValue| {
        drawing(vec![
            DrawOp::Rect {
                x: 0.0,
                y: 0.0,
                w: 40.0,
                h: 40.0,
            },
            DrawOp::FillThemed(token("surface")),
            DrawOp::Rect {
                x: 0.0,
                y: 0.0,
                w,
                h: 10.0,
            },
            DrawOp::FillThemed(paint),
        ])
    };
    let mut row = Row::new(
        rail(true),
        &[
            (NodeKind::Box, Prop::Bg, token("surface")),
            (NodeKind::Canvas, Prop::Draw, shape(20.0, ground(true))),
            (NodeKind::Box, Prop::Bg, ground(true)),
        ],
    );
    let (nook, bar) = (row.nodes[1], row.nodes[2]);
    row.apply(vec![
        set(
            nook,
            Prop::Draw,
            shape(30.0, ground(false)),
            Transition::Default,
        ),
        set(bar, Prop::Bg, ground(false), Transition::Default),
        set_theme(false),
    ]);
    let strip = |row: &Row| {
        let [b, g, r, _] = row.buf.px(50, 5);
        [r, g, b]
    };
    let mut last = [0; 3];
    for k in 0..6 {
        let f = row.frame();
        assert_eq!(f[0], f[1], "frame {}: the token's own colour", k + 1);
        assert_eq!(strip(&row), f[2], "frame {}: the one that changed", k + 1);
        last = f[1];
    }
    // Back again on the way, the first paint to another token.
    let mut ops = vec![SceneOp::SetTokens {
        table: rail(true),
        transition: Transition::Default,
    }];
    let next = drawing(vec![
        DrawOp::Rect {
            x: 0.0,
            y: 0.0,
            w: 40.0,
            h: 40.0,
        },
        DrawOp::FillThemed(token("accent")),
        DrawOp::Rect {
            x: 0.0,
            y: 0.0,
            w: 20.0,
            h: 10.0,
        },
        DrawOp::FillThemed(ground(true)),
    ]);
    ops.insert(0, set(nook, Prop::Draw, next, Transition::Default));
    ops.insert(1, set(bar, Prop::Bg, ground(true), Transition::Default));
    row.apply(ops);
    let f = row.frame();
    assert!(
        (0..3).all(|i| f[1][i].abs_diff(last[i]) <= 70),
        "goes on from {last:?}: {f:?}"
    );
    assert_eq!(strip(&row), f[2]);
    let f = row.frames(90).pop().unwrap();
    assert_eq!(f[1], [0xf5, 0xa5, 0x24]);
    assert_eq!(strip(&row), f[2]);
    assert!(!row.r.wants_frame(S), "at rest");
}

/// Only the theme moves a drawing's colours: one recorded again (a gauge
/// a service drives, a visualiser) shows what it was recorded with at
/// once and asks for no frame, and so with a table that changes a font.
#[test]
fn a_drawing_logic_changes_shows_it_at_once() {
    let mut other_font = rail(true);
    other_font.insert("font.probe", PropValue::Number(3.0));
    for table in [None, Some(other_font)] {
        let mut row = Row::new(
            rail(true),
            &[(NodeKind::Canvas, Prop::Draw, corner(token("surface_low")))],
        );
        let next = corner(token("accent"));
        let mut ops = vec![set(row.nodes[0], Prop::Draw, next, Transition::Default)];
        if let Some(table) = table {
            ops.push(SceneOp::SetTokens {
                table,
                transition: Transition::Default,
            });
        }
        row.apply(ops);
        assert_eq!(row.frame()[0], [0xf5, 0xa5, 0x24]);
        assert!(!row.r.wants_frame(S), "nothing moves");
    }
}

/// A drawing that becomes another one in a theme change snaps: its calls
/// have nothing to spring from.
#[test]
fn another_drawing_in_a_theme_change_snaps() {
    let mut row = Row::new(
        rail(true),
        &[(NodeKind::Canvas, Prop::Draw, corner(color("#000000")))],
    );
    let next = drawing(vec![
        DrawOp::Circle {
            x: 20.0,
            y: 20.0,
            r: 20.0,
        },
        DrawOp::Fill(Paint::Solid(hex("#ffffff"))),
    ]);
    row.apply(vec![
        set(row.nodes[0], Prop::Draw, next, Transition::Default),
        set_theme(false),
    ]);
    assert_eq!(row.frame()[0], [0xff; 3]);
}

/// A drawing recorded again while its colours move (a gauge's needle)
/// shows its new shape at once, and its colours go on.
#[test]
fn a_drawing_goes_on_moving_when_it_is_recorded_again() {
    let bar = |w: f32, paint: PropValue| {
        drawing(vec![
            DrawOp::Rect {
                x: 0.0,
                y: 0.0,
                w,
                h: 40.0,
            },
            DrawOp::FillThemed(paint),
        ])
    };
    let square = |w: f32| (NodeKind::Canvas, Prop::Draw, bar(w, ground(true)));
    let mut row = Row::new(rail(true), &[square(40.0), square(40.0)]);
    let (still, needle) = (row.nodes[0], row.nodes[1]);
    let mut ops: Vec<_> = [still, needle]
        .map(|n| set(n, Prop::Draw, bar(40.0, ground(false)), Transition::Default))
        .into();
    ops.push(set_theme(false));
    row.apply(ops);
    let dark = row.px()[0];
    let mut shown = Vec::new();
    for k in 0..40 {
        if k == 3 {
            let shorter = bar(30.0, ground(false));
            row.apply(vec![set(needle, Prop::Draw, shorter, Transition::Default)]);
        }
        let f = row.frame();
        assert_eq!(f[0], f[1], "frame {}", k + 1);
        shown.push(f[1]);
        let past = row.buf.px(75, 20)[..3] == [0x80; 3];
        assert_eq!(past, k >= 3, "frame {}: the shape", k + 1);
    }
    let light = shown[39];
    assert!(
        shown[3..7].iter().all(|c| *c != dark && *c != light),
        "on its way once recorded again: {shown:?}"
    );
}

/// A gauge that logic redraws in every frame shows its value in every one,
/// after a theme change as before it, while the ground it is drawn on goes
/// on moving with the theme. (Its colours went on springing to every new
/// value: it never settled between two of them, so it never stopped.)
#[test]
fn a_drawing_logic_keeps_changing_shows_its_value_after_a_theme_change() {
    let half = |x: f32| DrawOp::Rect {
        x,
        y: 0.0,
        w: 20.0,
        h: 40.0,
    };
    let gauge = |dark: bool, lit: bool| {
        let c = hex(if lit { "#ffffff" } else { "#000000" });
        drawing(vec![
            half(0.0),
            DrawOp::FillThemed(ground(dark)),
            half(20.0),
            DrawOp::Fill(Paint::Solid(c)),
        ])
    };
    let mut row = Row::new(
        rail(true),
        &[
            (NodeKind::Canvas, Prop::Draw, gauge(true, false)),
            (NodeKind::Box, Prop::Bg, ground(true)),
        ],
    );
    let (canvas, bar) = (row.nodes[0], row.nodes[1]);
    row.apply(vec![
        set(canvas, Prop::Draw, gauge(false, true), Transition::Default),
        set(bar, Prop::Bg, ground(false), Transition::Default),
        set_theme(false),
    ]);
    row.frame();
    for k in 2..240 {
        let lit = k / 6 % 2 == 0;
        let next = gauge(false, lit);
        row.apply(vec![set(canvas, Prop::Draw, next, Transition::Default)]);
        let bar = row.frame()[1];
        let left = row.buf.px(10, 20);
        assert_eq!([left[2], left[1], left[0]], bar, "frame {k}: the ground");
        // The level the theme's own change set springs with it; every one
        // after that is shown as it comes.
        if k >= 6 {
            let level = if lit { 0xff } else { 0 };
            assert_eq!(row.buf.px(30, 20)[..3], [level; 3], "frame {k}: the level");
        }
    }
}

/// The theme changes twice in a row, and between the two only a drawing's
/// shape does: it keeps the colour of the box beside it throughout.
#[test]
fn a_drawing_keeps_its_boxs_colour_through_a_second_theme_change() {
    let bar = |w: f32| {
        let shape = DrawOp::Rect {
            x: 0.0,
            y: 0.0,
            w,
            h: 40.0,
        };
        drawing(vec![shape, DrawOp::FillThemed(ground(false))])
    };
    for (name, curve) in [("spring", Transition::Default), ("timed", timed(300))] {
        let mut row = Row::new(
            rail(true),
            &[
                (NodeKind::Box, Prop::Bg, ground(true)),
                (NodeKind::Canvas, Prop::Draw, corner(ground(true))),
            ],
        );
        let (box_, canvas) = (row.nodes[0], row.nodes[1]);
        row.apply(vec![
            set(box_, Prop::Bg, ground(false), curve.clone()),
            set(canvas, Prop::Draw, bar(40.0), curve.clone()),
            set_theme(false),
        ]);
        for k in 1..60 {
            // Its shape alone, then its shape with the theme.
            if k == 4 || k == 7 {
                let next = bar(40.0 - k as f32);
                let mut ops = vec![set(canvas, Prop::Draw, next, curve.clone())];
                if k == 7 {
                    ops.push(set_theme(true));
                }
                row.apply(ops);
            }
            let f = row.frame();
            assert_eq!(f[0], f[1], "{name}, frame {k}");
        }
    }
}

/// A fill and the theme changed in one diff look the same whichever of
/// the two comes first, and neither shows the new colour for a frame.
#[test]
fn a_change_springs_from_what_was_on_screen_whatever_came_first() {
    // The bar and Rail's button, by a save's order and a tick's.
    let run = |table_first: bool| {
        let mut row = Row::new(
            rail(true),
            &[
                (NodeKind::Box, Prop::Bg, ground(true)),
                (NodeKind::Box, Prop::Bg, token("accent")),
            ],
        );
        let mut ops = vec![
            set(row.nodes[0], Prop::Bg, ground(false), Transition::Default),
            set(row.nodes[1], Prop::Bg, clear(), timed(120)),
        ];
        ops.insert(if table_first { 0 } else { 2 }, set_theme(false));
        row.apply(ops);
        row.frames(40)
    };
    let (tick, save) = (run(false), run(true));
    assert_eq!(tick, save);
    let bar: Vec<u8> = save.iter().map(|f| f[0][0]).collect();
    assert!(bar.is_sorted(), "dark to light, never back: {bar:?}");
    assert!(bar[0] < 60, "still dark in the first frame: {bar:?}");

    // The same under a `set { }` scope: its table is a prop of its own.
    let scope = |c: &str| {
        let mut t = TokenTable::default();
        t.insert("tint", color(c));
        PropValue::Tokens(Box::new(t))
    };
    let run = |scope_first: bool| {
        let mut row = Row::new(
            rail(true),
            &[(NodeKind::Stack, Prop::Tokens, scope("#ff0000"))],
        );
        let stack = row.nodes[0];
        let id = NodeId {
            index: 90,
            generation: 0,
        };
        let mut d = SceneDiff::default();
        d.push(SceneOp::Create {
            id,
            kind: NodeKind::Box,
            parent: Some(stack),
            index: 0,
            window: false,
        });
        for (p, v) in [
            (Prop::Width, num(40.0)),
            (Prop::Height, num(40.0)),
            (Prop::Bg, token("tint")),
        ] {
            d.push(set(id, p, v, Transition::Instant));
        }
        assert!(row.r.apply(d).is_empty());
        assert_eq!(row.frames(2)[1][0], [0xff, 0, 0]);
        let mut ops = vec![set(id, Prop::Bg, color("#202020"), Transition::Default)];
        ops.insert(
            usize::from(!scope_first),
            set(stack, Prop::Tokens, scope("#0000ff"), Transition::Default),
        );
        row.apply(ops);
        row.frames(40)
    };
    let (last, first) = (run(false), run(true));
    assert_eq!(last, first);
    assert!(first[0][0][0] > 0xa0, "still red: {:?}", first[0]);
}

/// A colour changed while the theme is still moving goes on from what is
/// on screen, not from where the theme will end.
#[test]
fn a_change_in_a_moving_theme_starts_from_the_screen() {
    let squares = [
        (NodeKind::Box, Prop::Bg, token("surface_low")),
        (NodeKind::Canvas, Prop::Draw, corner(token("surface_low"))),
    ];
    let mut row = Row::new(rail(true), &squares);
    row.apply(vec![set_theme(false)]);
    let before = row.frames(2)[1].clone();
    assert_eq!(before[0], before[1]);
    let next = set(row.nodes[0], Prop::Bg, token("surface_high"), timed(200));
    row.apply(vec![next]);
    let after = row.frame();
    assert!(
        (0..3).all(|i| after[0][i].abs_diff(before[0][i]) <= 40),
        "{before:?} then {after:?}"
    );
    let end = row.frames(60)[59][0];
    assert!(
        end[0].abs_diff(before[0][0]) > 60,
        "the theme had far to go: {before:?} to {end:?}"
    );
}

/// A place given as a share of its parent, timed, in a parent whose size
/// is springing: it closes on that place as the place moves, and never
/// passes it or turns back.
#[test]
fn a_timed_move_to_a_moving_place_does_not_pass_it() {
    let mut b = Builder::default();
    // At the left: a centred one grows from the middle of this buffer.
    let left = PropValue::Keyword("top_left".into());
    let root = b.node(
        NodeKind::Panel,
        None,
        vec![(Prop::Bg, color("#000000")), (Prop::Anchor, left)],
    );
    let outer = b.node(
        NodeKind::Stack,
        Some(root),
        vec![(Prop::Width, num(100.0)), (Prop::Height, num(40.0))],
    );
    let knob = b.node(
        NodeKind::Box,
        Some(outer),
        vec![
            (Prop::X, num(0.0)),
            (Prop::Width, num(10.0)),
            (Prop::Height, num(40.0)),
            (Prop::Bg, color("#00ff00")),
        ],
    );
    let mut r = renderer();
    assert!(r.apply(b.diff).is_empty());
    r.attach_surface(S, root);
    let mut buf = Buffer::new(400, 40, Scale::ONE);
    buf.paint_at(&mut r, S, 0, at(0));
    let mut d = SceneDiff::default();
    // Critically damped: the place itself never passes 240.
    let calm = Transition::of_spring(Spring::new(400.0, 1.0).unwrap());
    d.push(set(outer, Prop::Width, num(300.0), calm));
    let place = PropValue::Length(Length::Percent(80.0));
    d.push(set(knob, Prop::X, place, timed(200)));
    assert!(r.apply(d).is_empty());
    let mut was = 0;
    for k in 1..=60 {
        buf.paint_at(&mut r, S, 0, at(k));
        let x = (0..400).find(|x| buf.px(*x, 20)[1] > 0x80);
        let x = x.unwrap_or_else(|| panic!("frame {k}: not drawn"));
        assert!(x <= 240, "frame {k}: at {x}, past its place at rest, 240");
        assert!(x >= was, "frame {k}: {was} then back to {x}");
        was = x;
    }
    assert_eq!(was, 240);
}

/// A fade from clear sent on to a colour close by, once, on its way: its
/// opacity may pass 1 on the speed it keeps, but the colour never gets
/// brighter than both of the colours it is sent to.
#[test]
fn an_interrupted_fade_gets_no_brighter_than_its_colours() {
    let mut row = Row::new(rail(true), &[(NodeKind::Box, Prop::Bg, color("#f5a52400"))]);
    let node = row.nodes[0];
    row.apply(vec![set(node, Prop::Bg, color("#c08040"), timed(90))]);
    row.frames(2);
    row.apply(vec![set(node, Prop::Bg, color("#c08a44"), timed(90))]);
    for (i, f) in row.frames(30).iter().enumerate() {
        assert!(
            f[0][0] <= 0xc3 && f[0][1] <= 0x8d,
            "frame {}: {:x?}",
            i + 3,
            f[0]
        );
    }
}

/// The parent of a timed place grows at once, late in the move: the place
/// eases on from there, as if sent off again. (It is steered to a place
/// that keeps moving, and had 40 ms left to make up the whole jump.)
#[test]
fn a_timed_move_to_a_place_that_jumps_eases_there() {
    let mut b = Builder::default();
    let root = b.node(NodeKind::Panel, None, vec![(Prop::Bg, color("#000000"))]);
    let outer = b.node(
        NodeKind::Stack,
        Some(root),
        vec![(Prop::Width, num(100.0)), (Prop::Height, num(40.0))],
    );
    let knob = b.node(
        NodeKind::Box,
        Some(outer),
        vec![
            (Prop::X, num(0.0)),
            (Prop::Width, num(10.0)),
            (Prop::Height, num(40.0)),
            (Prop::Bg, color("#00ff00")),
        ],
    );
    let mut r = renderer();
    assert!(r.apply(b.diff).is_empty());
    r.attach_surface(S, root);
    let mut buf = Buffer::new(400, 40, Scale::ONE);
    buf.paint_at(&mut r, S, 0, at(0));
    let place = PropValue::Length(Length::Percent(80.0));
    let mut d = SceneDiff::default();
    d.push(set(knob, Prop::X, place, timed(400)));
    assert!(r.apply(d).is_empty());
    let (mut was, mut step) = (0, 0);
    for k in 1..=60 {
        if k == 23 {
            let mut d = SceneDiff::default();
            d.push(set(outer, Prop::Width, num(300.0), Transition::Instant));
            assert!(r.apply(d).is_empty());
        }
        buf.paint_at(&mut r, S, 0, at(k));
        let x = (0..400).find(|x| buf.px(*x, 20)[1] > 0x80).unwrap();
        step = step.max(x - was);
        was = x;
    }
    assert_eq!(was, 240);
    assert!(step < 30, "160 px on, {step} of them in one frame");
}

/// The parent of a timed place springs wider a frame or more after the
/// place set off: the spring's first steps are long ones, longer than the
/// place's own way, and are still no jump. The place never runs past where
/// its target has been. (Sent off again in its fastest part, with the
/// speed it had there, it went 38 px past.)
#[test]
fn a_timed_place_in_a_springing_parent_stays_inside_it() {
    for ms in [90, 120, 200, 300] {
        for (narrow, wide) in [(100.0, 180.0), (100.0, 400.0), (200.0, 400.0)] {
            for lead in [0, 1, 2, 4, 8] {
                let mut b = Builder::default();
                let root = b.node(NodeKind::Panel, None, vec![(Prop::Bg, color("#000000"))]);
                let outer = b.node(
                    NodeKind::Stack,
                    Some(root),
                    vec![(Prop::Width, num(narrow)), (Prop::Height, num(40.0))],
                );
                let place = PropValue::Length(Length::Percent(80.0));
                let mut dot = |x: PropValue, y: f32| {
                    let props = vec![
                        (Prop::X, x),
                        (Prop::Y, num(y)),
                        (Prop::Width, num(10.0)),
                        (Prop::Height, num(20.0)),
                        (Prop::Bg, color("#00ff00")),
                    ];
                    b.node(NodeKind::Box, Some(outer), props)
                };
                let knob = dot(num(0.0), 0.0);
                dot(place.clone(), 20.0);
                let mut r = renderer();
                assert!(r.apply(b.diff).is_empty());
                r.attach_surface(S, root);
                let mut buf = Buffer::new(500, 40, Scale::ONE);
                buf.paint_at(&mut r, S, 0, at(0));
                let (mut most, mut last) = (0, 0);
                for k in 0..90 {
                    let mut d = SceneDiff::default();
                    if k == 0 {
                        d.push(set(knob, Prop::X, place.clone(), timed(ms)));
                    }
                    if k == lead {
                        d.push(set(outer, Prop::Width, num(wide), Transition::Default));
                    }
                    assert!(r.apply(d).is_empty());
                    buf.paint_at(&mut r, S, 0, at(k + 1));
                    let x = |y| (0..500).find(|x| buf.px(*x, y)[1] > 0x80).unwrap();
                    let (shown, target) = (x(10), x(30));
                    (most, last) = (most.max(target), shown);
                    assert!(
                        shown <= most + 1,
                        "{ms} ms, {narrow} to {wide} px {lead} frames later: \
                         at {shown} of {most} in frame {k}"
                    );
                }
                assert_eq!(last, (0.8 * wide) as u32, "{ms} ms, {lead} frames later");
            }
        }
    }
}
