//! JPEGs written by hand.

/// A grey progressive JPEG `side` pixels a side, of `scans` that each go
/// over every block and change none, in a few bytes each.
pub fn many_scans(side: u16, scans: usize) -> Vec<u8> {
    let [hi, lo] = side.to_be_bytes();
    let mut b = vec![0xFF, 0xD8, 0xFF, 0xDB, 0, 67, 0];
    b.extend([1; 64]);
    b.extend([0xFF, 0xC2, 0, 11, 8, hi, lo, hi, lo, 1, 1, 0x11, 0]);
    // One code, a single 0: the next 16,384 blocks have nothing.
    b.extend([0xFF, 0xC4, 0, 20, 0x10, 1]);
    b.extend([0; 15]);
    b.push(0xE0);
    let blocks = usize::from(side).div_ceil(8).pow(2);
    let runs = blocks.div_ceil(1 << 14) * 15;
    for _ in 0..scans {
        b.extend([0xFF, 0xDA, 0, 8, 1, 1, 0, 1, 63, 0x10]);
        b.extend(std::iter::repeat_n(0, runs.div_ceil(8)));
    }
    b.extend([0xFF, 0xD9]);
    b
}
