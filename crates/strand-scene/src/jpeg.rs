//! (review) How much work a JPEG's scans are, told before it is decoded:
//! one rule for the two crates that decode them (strand-render's pictures,
//! strand-theme's wallpaper palette).

use std::io::{BufRead, Read as _, Result};

/// How many 8 px blocks a JPEG's scans may go over in all, or twice its own
/// when that is more. A progressive one of 85 megapixels takes 19 million.
const MAX_BLOCKS: u64 = 32 << 20;

/// Whether the scans of the JPEG `r` go over its picture so often that
/// decoding it has no end to wait for. A scan of a few bytes may go over the
/// whole of it, and the decoder counts none: eight MiB took over an hour. One
/// that cannot be read is the decoder's to refuse.
pub fn endless(r: impl BufRead) -> bool {
    let (all, pass) = blocks(r).unwrap_or_default();
    all > MAX_BLOCKS.max(2 * pass)
}

/// The blocks the scans go over, in all and at most in one pass over each
/// component. The markers are read as the decoder reads them, a component's
/// blocks at the picture's full size.
fn blocks(mut r: impl BufRead) -> Result<(u64, u64)> {
    let byte = |r: &mut dyn BufRead| -> Result<Option<u8>> {
        let mut b = [0];
        Ok((r.read(&mut b)? == 1).then_some(b[0]))
    };
    let (mut all, mut frame, mut pass) = (0u64, 0u64, 0u64);
    'markers: while r.skip_until(0xFF)? > 0 {
        let marker = loop {
            match byte(&mut r)? {
                // A fill byte; a byte of data, a restart, the start; the end.
                Some(0xFF) => {}
                Some(0x00 | 0x01 | 0xD0..=0xD8) => continue 'markers,
                Some(0xD9) | None => break 'markers,
                Some(marker) => break marker,
            }
        };
        let (Some(hi), Some(lo)) = (byte(&mut r)?, byte(&mut r)?) else {
            break;
        };
        let length = u64::from(u16::from_be_bytes([hi, lo])).saturating_sub(2);
        let mut segment = r.by_ref().take(length);
        let mut body = Vec::with_capacity(6);
        segment.by_ref().take(6).read_to_end(&mut body)?;
        std::io::copy(&mut segment, &mut std::io::sink())?;
        match (marker, &body[..]) {
            (0xDA, [components, ..]) => {
                all += (frame * u64::from(*components)).max(64);
            }
            // A frame: its precision, height, width and components.
            (0xC0..=0xCF, [_, h1, h0, w1, w0, components])
                if !matches!(marker, 0xC4 | 0xC8 | 0xCC) =>
            {
                let blocks = |a, b| u64::from(u16::from_be_bytes([a, b])).div_ceil(8);
                frame = blocks(*h1, *h0) * blocks(*w1, *w0);
                pass = frame * u64::from(*components);
            }
            _ => {}
        }
    }
    Ok((all, pass))
}

#[cfg(test)]
mod tests {
    use super::*;
    use strand_test_support::jpeg::many_scans;

    #[test]
    fn a_jpegs_scans_are_counted_from_its_markers() {
        let of = |b: &[u8]| blocks(b).unwrap();
        assert_eq!(of(&many_scans(1024, 14)), (14 << 14, 1 << 14));
        // A photograph's own thumbnail, inside a segment, is not a scan.
        let mut photo = many_scans(1024, 1);
        let thumb = [&[0xFF, 0xE1, 0xEA, 0x62][..], &[0xFF, 0xDA].repeat(30_000)].concat();
        photo.splice(2..2, thumb);
        assert_eq!(of(&photo), (1 << 14, 1 << 14));
        // Fill bytes before a marker, and a file that ends in one.
        let mut filled = many_scans(64, 1);
        filled.splice(2..2, [0xFF; 5]);
        assert_eq!(of(&filled), (64, 64));
        for cut in 0..filled.len() {
            of(&filled[..cut]);
        }
        assert!(!endless(&many_scans(64, 2000)[..]));
        assert!(endless(&many_scans(5760, 200)[..]));
        assert!(endless(&many_scans(8, 1_000_000)[..]));
    }
}
