//! Glyphs with their own colours, whichever way a font keeps them: the
//! fonts are drawn by `fixtures/emoji.py`, in flat colours, so a pixel's
//! colour is known. How they are painted is strand-render's
//! (`tests/emoji.rs` there).

use std::sync::Arc;
use std::time::{Duration, Instant};

use strand_scene::{Font, Scale};
use strand_text::*;

const CBDT: &str = "emoji-cbdt.ttf";
const SBIX: &str = "emoji-sbix.ttf";
const COLRV0: &str = "emoji-colrv0.ttf";
const COLRV1: &str = "emoji-colrv1.ttf";

const RED: [u8; 4] = [0xE0, 0x30, 0x30, 0xFF];
const GREEN: [u8; 4] = [0x30, 0xB0, 0x40, 0xFF];
const BLUE: [u8; 4] = [0x30, 0x50, 0xE0, 0xFF];
const YELLOW: [u8; 4] = [0xF0, 0xC0, 0x20, 0xFF];

const ROCKET: &str = "\u{1F680}";
const FIRE: &str = "\u{1F525}";
const PARTY: &str = "\u{1F389}";
const LAUGH: &str = "\u{1F923}";
const PRAY: &str = "\u{1F64F}";
const TUBE: &str = "\u{1F9EA}";
const BOMB: &str = "\u{1F4A3}";

fn fixture(name: &str) -> Vec<u8> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    std::fs::read(dir.join(name)).unwrap()
}

/// The vendored text font, and `emoji` behind it.
fn engine(emoji: Vec<u8>) -> TextEngine {
    let plain = std::fs::read(test_font_path()).unwrap();
    TextEngine::new(FontConfig::isolated(vec![Arc::new(plain), Arc::new(emoji)]))
}

fn layout(e: &mut TextEngine, text: &str, size: f32) -> TextLayout {
    e.layout(&TextRequest {
        key: TextKey(1),
        text: text.into(),
        style: TextStyle {
            font: Font {
                family: TEST_FONT_FAMILY.into(),
                size,
                weight: 400,
            },
            ..TextStyle::default()
        },
        max_width: None,
        scale: Scale::ONE,
    })
}

/// The one glyph `text` draws in the font `name`: the layout and its
/// upload.
fn one(name: &str, text: &str, size: f32) -> (TextLayout, AtlasUpload) {
    let l = layout(&mut engine(fixture(name)), text, size);
    assert_eq!(l.glyphs().count(), 1, "{name} {text}");
    assert_eq!(l.uploads.len(), 1, "{name} {text}");
    let up = l.uploads[0].clone();
    (l, up)
}

/// The pixel of a coloured upload at (x, y) from its corner.
fn pixel(up: &AtlasUpload, x: u16, y: u16) -> [u8; 4] {
    let GlyphPixels::Color(px) = &up.pixels else {
        panic!("a mask");
    };
    assert_eq!(px.len(), usize::from(up.w) * usize::from(up.h) * 4);
    let at = (usize::from(y) * usize::from(up.w) + usize::from(x)) * 4;
    px[at..at + 4].try_into().unwrap()
}

fn close(a: [u8; 4], b: [u8; 4], by: u8) -> bool {
    a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= by)
}

/// Bitmaps, flat layers and a paint graph each give the font's own
/// colours, where an outline would be, premultiplied.
#[test]
fn every_kind_of_colour_font_gives_its_own_colours() {
    // At the bitmaps' own size, and where the shapes' edges are whole
    // pixels: 30 px puts 24 above the baseline and 6 under it.
    for (name, size, top) in [
        (CBDT, 32.0, 26),
        (SBIX, 32.0, 26),
        (COLRV0, 30.0, 24),
        (COLRV1, 30.0, 24),
    ] {
        let (l, up) = one(name, ROCKET, size);
        let g = l.glyphs().next().unwrap();
        let n = size as u16;
        assert_eq!((g.slot.w, g.slot.h), (n, n), "{name}");
        assert_eq!((g.x, g.y), (0, l.baseline.round() as i32 - top), "{name}");
        assert!(l.runs[0].colored, "{name}");
        for y in [0, n / 2, n - 1] {
            assert_eq!(pixel(&up, 0, y), RED, "{name}");
            assert_eq!(pixel(&up, n / 2 - 1, y), RED, "{name}");
            assert_eq!(pixel(&up, n / 2, y), BLUE, "{name}");
            assert_eq!(pixel(&up, n - 1, y), BLUE, "{name}");
        }
        let (_, up) = one(name, FIRE, size);
        assert_eq!(pixel(&up, n / 2, n / 2), YELLOW, "{name}: on top");
        assert_eq!(pixel(&up, 2, 2), GREEN, "{name}");
        assert_eq!(pixel(&up, n - 3, n - 3), GREEN, "{name}");
        let (_, up) = one(name, LAUGH, size);
        let half = [0x70, 0x18, 0x18, 0x80];
        let p = pixel(&up, n / 2, n / 2);
        assert!(close(p, half, 1), "{name}: half see-through: {p:?}");
    }
}

/// COLRv1's gradients and blends: across, around and out from a point,
/// each the way up the font has it.
#[test]
fn a_paint_graph_draws_its_gradients_and_blends() {
    let (_, up) = one(COLRV1, PARTY, 30.0);
    let across = |x: u16| {
        let t = (f32::from(x) + 0.5) / 30.0;
        [0, 1, 2, 3].map(|c| {
            let (a, b) = (f32::from(RED[c]), f32::from(BLUE[c]));
            (a + (b - a) * t).round() as u8
        })
    };
    for x in [0, 7, 15, 22, 29] {
        let p = pixel(&up, x, 10);
        assert!(close(p, across(x), 3), "{x}: {p:?} for {:?}", across(x));
    }

    let (_, up) = one(COLRV1, TUBE, 40.0);
    assert_eq!((up.w, up.h), (40, 40), "its clip box");
    assert_eq!(pixel(&up, 5, 5), RED, "the sweep's first quarter");
    assert_eq!(pixel(&up, 5, 35), BLUE, "its second");
    assert_eq!(pixel(&up, 35, 5), RED, "before it");
    assert_eq!(pixel(&up, 35, 35), BLUE, "past it");
    assert_eq!(pixel(&up, 20, 20), YELLOW, "the dot");
    assert_eq!(pixel(&up, 28, 12), GREEN, "where the blend keeps it");
    assert_eq!(pixel(&up, 12, 12), RED, "and where it does not");
}

/// A bitmap is scaled to the size asked for, keeping its flat colours
/// inside and its place on the baseline.
#[test]
fn bitmaps_scale_to_the_size_asked_for() {
    for name in [CBDT, SBIX] {
        for (size, side, top) in [(16.0, 16, 13), (64.0, 64, 52), (20.0, 20, 16)] {
            let (l, up) = one(name, FIRE, size);
            let g = l.glyphs().next().unwrap();
            assert_eq!((up.w, up.h), (side, side), "{name} {size}");
            assert_eq!(g.y, l.baseline.round() as i32 - top, "{name} {size}");
            assert_eq!(pixel(&up, side / 2, side / 2), YELLOW, "{name} {size}");
            assert_eq!(pixel(&up, 2, side / 2), GREEN, "{name} {size}");
            assert_eq!(pixel(&up, side - 3, side - 3), GREEN, "{name} {size}");
        }
    }
}

/// One in the text's own colour alone is a mask, to be painted as text is.
#[test]
fn a_glyph_in_the_texts_colour_is_a_mask() {
    for name in [COLRV0, COLRV1] {
        let (l, up) = one(name, PRAY, 30.0);
        assert!(!l.runs[0].colored);
        assert_eq!((up.w, up.h), (15, 30), "{name}");
        let GlyphPixels::Mask(px) = &up.pixels else {
            panic!("{name}: coloured");
        };
        assert!(px.len() == 450 && px.iter().all(|a| *a == 255), "{name}");
    }
}

/// Letters and emoji in one text: a run is one or the other, in order, and
/// the letters are what they are beside no emoji.
#[test]
fn letters_beside_an_emoji_stay_masks() {
    let mut e = engine(fixture(COLRV0));
    let plain = layout(&mut engine(fixture(COLRV0)), "ab", 30.0);
    let mixed = layout(&mut e, &format!("ab{ROCKET}{FIRE}ab"), 30.0);
    let kinds: Vec<_> = mixed
        .runs
        .iter()
        .map(|r| (r.colored, r.glyphs.len()))
        .collect();
    assert_eq!(kinds, [(false, 2), (true, 2), (false, 2)]);
    let masks = |l: &TextLayout| -> Vec<_> {
        l.uploads
            .iter()
            .filter(|u| matches!(u.pixels, GlyphPixels::Mask(_)))
            .map(|u| (u.w, u.h, u.pixels.clone()))
            .collect()
    };
    assert_eq!(plain.uploads.len(), 2);
    assert!(masks(&mixed).starts_with(&masks(&plain)));
    assert_eq!(e.atlas_pages(Scale::ONE), 1, "both on one page");
}

/// What a font claims is held to a bound before it is allocated or
/// walked; the glyph past it is left out, and the rest draw.
#[test]
fn a_glyph_past_a_bound_is_left_out_quickly() {
    // Beside the letters, which still draw: a picture that says it is
    // 60,000 pixels a side, and clips that nest 40 deep, each walking
    // what it holds twice.
    for name in [CBDT, SBIX, COLRV1] {
        let mut e = engine(fixture(name));
        let from = Instant::now();
        let l = layout(&mut e, &format!("a{BOMB}b"), 30.0);
        assert!(from.elapsed() < Duration::from_secs(5), "{name}");
        assert_eq!(l.glyphs().count(), 2, "{name}: the letters");
        assert!(!l.is_incomplete(), "{name}");
    }
}

/// (review) A glyph far larger than its letter is left out before it is
/// drawn, and its neighbour stays: a line 57,000 px long never ended, a
/// square that large took 3 GB, and so did a bitmap that says it is.
#[test]
fn a_glyph_far_larger_than_its_letter_is_left_out() {
    for (name, text) in [
        ("wide.ttf", "AC"),
        ("wide.ttf", "BC"),
        ("wide-ebdt.ttf", "AC"),
    ] {
        let mut e = TextEngine::new(FontConfig::isolated(vec![Arc::new(fixture(name))]));
        let from = Instant::now();
        let l = layout(&mut e, text, 14.0);
        assert!(from.elapsed() < Duration::from_secs(5), "{name}");
        assert_eq!(l.uploads.len(), 1, "{name} {text}: the letter");
        assert!(!l.is_incomplete(), "{name} {text}");
    }
}
