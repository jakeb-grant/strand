//! Emoji on the CPU raster: a glyph with colours of its own is painted in
//! them, faded with its text but not coloured by it. The fonts are
//! strand-text's, drawn by its `tests/fixtures/emoji.py` in flat colours;
//! what each glyph's pixels are is tested there (`tests/color.rs`).

mod common;

use std::sync::Arc;

use common::*;
use strand_render::{Renderer, TextBackend};
use strand_scene::*;
use strand_text::{FontConfig, TextEngine, test_font_path};

const S: SurfaceId = SurfaceId(1);

/// The families of emoji-cbdt.ttf, emoji-colrv0.ttf and emoji-colrv1.ttf.
const FAMILIES: [&str; 3] = ["Strand CBDT", "Strand COLRv0", "Strand COLRv1"];

const ROCKET: &str = "\u{1F680}";

// (BGRA.)
const RED: [u8; 4] = [0x30, 0x30, 0xE0, 0xFF];
const BLUE: [u8; 4] = [0xE0, 0x50, 0x30, 0xFF];

fn emoji_renderer() -> Renderer {
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../strand-text/tests/fixtures");
    let fonts = ["emoji-cbdt.ttf", "emoji-colrv0.ttf", "emoji-colrv1.ttf"]
        .map(|name| fixtures.join(name))
        .into_iter()
        .chain([test_font_path()])
        .map(|p| Arc::new(std::fs::read(p).unwrap()))
        .collect();
    let engine = TextEngine::new(FontConfig::isolated(fonts));
    Renderer::new(TextBackend::Inline(Box::new(engine)))
}

/// A text at (`x`, 8) in `family` at 32 px (the bitmaps' own size).
fn words(b: &mut Builder, root: NodeId, x: f32, family: &str, s: &str, more: Props) -> NodeId {
    let mut props = vec![
        (Prop::X, num(x)),
        (Prop::Y, num(8.0)),
        (Prop::Place, PropValue::Keyword("absolute".into())),
        (Prop::Text, text(s)),
        (
            Prop::Font,
            PropValue::Font(Font {
                family: family.into(),
                size: 32.0,
                weight: 400,
            }),
        ),
    ];
    props.extend(more);
    b.node(NodeKind::Text, Some(root), props)
}

type Props = Vec<(Prop, PropValue)>;

/// What `build` puts on a black 240×60 bar, painted.
fn painted(build: impl Fn(&mut Builder, NodeId)) -> Buffer {
    let mut b = Builder::default();
    let root = b.node(NodeKind::Bar, None, vec![(Prop::Bg, color("#000000"))]);
    build(&mut b, root);
    let mut r = emoji_renderer();
    assert!(r.apply(b.diff).is_empty());
    r.attach_surface(S, root);
    let mut buf = Buffer::new(240, 60, Scale::ONE);
    buf.paint_at(&mut r, S, 0, std::time::Duration::from_secs(1));
    buf
}

/// How many pixels are `c`, to within `by` a channel.
fn count(buf: &Buffer, c: [u8; 4], by: u8) -> usize {
    buf.pixels
        .chunks_exact(4)
        .filter(|p| p.iter().zip(c).all(|(a, b)| a.abs_diff(b) <= by))
        .count()
}

/// Every way a font keeps its colours, beside letters in the text's
/// colour (ref `emoji.png`): half the em red and half blue, and the same
/// pixels whatever `color:` says.
#[test]
fn emoji_are_painted_in_their_own_colours() {
    let line = |c: &str| {
        painted(|b, root| {
            for (i, family) in FAMILIES.iter().enumerate() {
                let x = 4.0 + 80.0 * i as f32;
                let s = format!("{ROCKET}\u{1F525}");
                words(b, root, x, family, &s, vec![(Prop::Color, color(c))]);
            }
        })
    };
    let white = line("#ffffff");
    assert_matches_ref("emoji", &white, 2);
    assert!(line("#00ff00").pixels == white.pixels, "color: tinted one");
    for family in FAMILIES {
        let buf = painted(|b, root| {
            words(b, root, 4.0, family, ROCKET, vec![]);
        });
        // 32 px an em: 16 by 32 of each, less a row the layers cover in
        // part at the top and the bottom.
        let n = [count(&buf, RED, 0), count(&buf, BLUE, 0)];
        assert!(n.iter().all(|n| (480..=512).contains(n)), "{family}: {n:?}");
    }
}

/// A text's opacity and the alpha of its `color:` fade its emoji.
#[test]
fn an_emoji_fades_with_its_text() {
    let half = RED.map(|c| c / 2);
    for family in FAMILIES {
        for (what, prop) in [
            ("opacity:", (Prop::Opacity, num(0.5))),
            ("color:", (Prop::Color, color("#00ff0080"))),
        ] {
            let buf = painted(|b, root| {
                words(b, root, 4.0, family, ROCKET, vec![prop.clone()]);
            });
            let want = [half[0], half[1], half[2], 0xFF];
            let n = count(&buf, want, 1);
            assert!((480..=512).contains(&n), "{family}, {what}: {n}");
        }
    }
}

/// `fill:` paints the letters and leaves the emoji its colours.
#[test]
fn a_text_fill_leaves_an_emoji_its_colours() {
    for family in FAMILIES {
        let buf = painted(|b, root| {
            let green = Paint::Solid(hex("#00ff00"));
            let more = vec![(Prop::Fill, PropValue::Paint(green))];
            words(b, root, 4.0, family, &format!("{ROCKET}\u{1F64F}a"), more);
        });
        assert!((480..=512).contains(&count(&buf, RED, 0)), "{family}");
        assert!((480..=512).contains(&count(&buf, BLUE, 0)), "{family}");
        // The `a`, and (COLR) the glyph in the text's own colour.
        assert!(count(&buf, [0, 0xFF, 0, 0xFF], 0) > 40, "{family}");
    }
}

/// Weight, slant and every effect a text can have draw an emoji: it keeps
/// its shape and its colours where they do not change them.
#[test]
fn text_effects_take_an_emoji() {
    let styled = |weight: u16, more: Props| {
        painted(|b, root| {
            for (i, family) in FAMILIES.iter().enumerate() {
                let mut more = more.clone();
                more.push((
                    Prop::Font,
                    PropValue::Font(Font {
                        family: (*family).into(),
                        size: 32.0,
                        weight,
                    }),
                ));
                words(b, root, 8.0 + 80.0 * i as f32, family, ROCKET, more);
            }
        })
    };
    let plain = styled(400, vec![]);
    assert!(styled(700, vec![]).pixels == plain.pixels, "emboldened");
    let glow = PropValue::List(vec![num(6.0), color("#ffffff")]);
    let shadow = PropValue::Shadow(vec![Shadow {
        x: 0.0,
        y: 2.0,
        blur: 6.0,
        spread: 0.0,
        color: hex("#ffffff80"),
    }]);
    let stroke = PropValue::Border(Border {
        width: 2.0,
        paint: Paint::Solid(hex("#ffffff")),
    });
    for (prop, v) in [
        (Prop::Glow, glow),
        (Prop::Shadow, shadow),
        (Prop::TextStroke, stroke),
    ] {
        let buf = styled(400, vec![(prop, v)]);
        assert!(buf.pixels != plain.pixels, "{prop:?} drew nothing");
        let n = [count(&buf, RED, 2), count(&buf, BLUE, 2)];
        assert!(n.iter().all(|n| *n > 1300), "{prop:?}: {n:?}");
    }

    // Each letter fades and turns by its index: the second at half, on
    // its side, so its red is over its blue.
    let index = |by: f32, plus: f32| {
        let times = |a, b| TokenExpr::Binary {
            op: BinOp::Mul,
            lhs: Box::new(a),
            rhs: Box::new(b),
        };
        PropValue::Token(TokenExpr::Binary {
            op: BinOp::Add,
            lhs: Box::new(times(TokenExpr::Index, TokenExpr::value(num(by)))),
            rhs: Box::new(TokenExpr::value(num(plus))),
        })
    };
    for family in FAMILIES {
        let buf = painted(|b, root| {
            let two = format!("{ROCKET}{ROCKET}");
            let word = words(b, root, 8.0, family, &two, vec![]);
            b.node(
                NodeKind::Letters,
                Some(word),
                vec![
                    (Prop::Opacity, index(-0.5, 1.0)),
                    (Prop::Rotate, index(90.0, 0.0)),
                ],
            );
        });
        assert!((480..=512).contains(&count(&buf, RED, 0)), "{family}");
        let faded = [0x18, 0x18, 0x70, 0xFF];
        let n = count(&buf, faded, 2);
        assert!((420..=520).contains(&n), "{family}: {n} faded");
        let rows = |c: [u8; 4]| {
            let close = |y: &u32| {
                (44..68).any(|x| buf.px(x, *y).iter().zip(c).all(|(a, b)| a.abs_diff(b) <= 2))
            };
            (0..60).filter(close).min().unwrap_or(99)
        };
        assert!(
            rows(faded) + 10 < rows([0x70, 0x28, 0x18, 0xFF]),
            "{family}: turned"
        );
    }
}
