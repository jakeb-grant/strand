//! (review) What draws SVGs apart (`image::draw_svgs_apart`) is
//! process-wide, so it is tested in a binary of its own.

use strand_render::image::{Apart, Fit, IconTheme, ImageKey, SvgDrawn, draw_svgs_apart, load};

/// No SVG is drawn in the shell's own process, the plainest neither: which
/// ones could be was told from the file's text twice, and each time a file
/// was found that said one thing there and another to the parser.
#[test]
fn every_svg_is_drawn_apart() {
    draw_svgs_apart(Apart {
        draw: |ask| {
            Ok(SvgDrawn {
                rgba: [1, 2, 3, 255].repeat((ask.w * ask.h) as usize),
                size: (9.0, 9.0),
            })
        },
        rest: || {},
    });
    let at = std::env::temp_dir().join(format!("strand-apart-{}.svg", std::process::id()));
    let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"9\" height=\"9\"><rect width=\"9\" height=\"9\"/></svg>";
    std::fs::write(&at, svg).unwrap();
    let key = ImageKey {
        source: at.display().to_string(),
        icon: false,
        w: 4,
        h: 4,
        fit: Fit::Contain,
        scale: 1,
        frame: 0,
    };
    let drawn = load(&key, &IconTheme::named("StrandTest")).unwrap();
    let px = drawn.pixmap.data_as_u8_slice().to_vec();
    assert!(px.chunks(4).all(|p| p == [3, 2, 1, 255]), "{px:?}");
    let _ = std::fs::remove_file(&at);
}
