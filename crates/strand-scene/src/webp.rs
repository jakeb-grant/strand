//! What strand-render and strand-theme both check of a WebP file before it
//! is decoded.

use std::io::{self, Read, Seek, SeekFrom};

/// Whether each lossy frame of a WebP is the size its file
/// says it is. The decoder decodes a frame at the size in the frame's own
/// header (up to 16383 a side) and compares after, so a small file with a
/// small canvas would cost hundreds of megabytes before it is refused. A
/// lossless frame's size is compared first.
pub fn frames_fit(r: &mut (impl Read + Seek)) -> io::Result<bool> {
    let u24 = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], 0]);
    // Reads what fits of `N` bytes at `at`; `None` past the file's end.
    fn bytes<const N: usize>(r: &mut (impl Read + Seek), at: u64) -> io::Result<Option<[u8; N]>> {
        let mut b = [0; N];
        r.seek(SeekFrom::Start(at))?;
        match r.read_exact(&mut b) {
            Ok(()) => Ok(Some(b)),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
            Err(e) => Err(e),
        }
    }
    let mut canvas = None;
    // The `ANMF` being walked: its size, and where it ends.
    let mut frame: Option<((u32, u32), u64)> = None;
    let mut at = 12u64;
    while let Some(h) = bytes::<8>(r, at)? {
        let body = at + 8;
        let len = u64::from(u32::from_le_bytes([h[4], h[5], h[6], h[7]]));
        let next = body + len + (len & 1);
        match &h[..4] {
            b"VP8X" => {
                if let Some(b) = bytes::<10>(r, body)? {
                    canvas = Some((u24(&b[4..]) + 1, u24(&b[7..]) + 1));
                }
            }
            b"ANMF" => {
                if let Some(b) = bytes::<16>(r, body)? {
                    frame = Some(((u24(&b[6..]) + 1, u24(&b[9..]) + 1), next));
                    // The chunks in it come next.
                    at = body + 16;
                    continue;
                }
            }
            b"VP8 " => {
                if let (Some(b), Some(of)) = (bytes::<10>(r, body)?, frame.map(|f| f.0).or(canvas))
                {
                    let side = |lo, hi| u32::from(u16::from_le_bytes([lo, hi]) & 0x3fff);
                    if (side(b[6], b[7]), side(b[8], b[9])) != of {
                        return Ok(false);
                    }
                }
            }
            _ => {}
        }
        at = next;
        if let Some((_, end)) = frame
            && at >= end
        {
            at = end;
            frame = None;
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = kind.to_vec();
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        out.resize(out.len() + body.len() % 2, 0);
        out
    }

    fn file(chunks: &[Vec<u8>]) -> io::Cursor<Vec<u8>> {
        let body = chunks.concat();
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&(body.len() as u32 + 4).to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(&body);
        io::Cursor::new(out)
    }

    fn u24(v: u16) -> [u8; 3] {
        let b = u32::from(v).to_le_bytes();
        [b[0], b[1], b[2]]
    }

    /// A canvas of 16 x 8.
    fn canvas() -> Vec<u8> {
        chunk(b"VP8X", &[&[2, 0, 0, 0][..], &u24(15), &u24(7)].concat())
    }

    /// A lossy frame's header that says `w` x `h` (its scale bits set).
    fn lossy(w: u16, h: u16) -> Vec<u8> {
        let side = |v: u16| (v | 0x4000).to_le_bytes();
        let head = [&[0x10, 2, 0, 0x9d, 1, 0x2a][..], &side(w), &side(h), &[7]];
        chunk(b"VP8 ", &head.concat())
    }

    /// An animation's frame of `w` x `h`, its picture's chunk in it.
    fn frame(w: u16, h: u16, picture: &[u8]) -> Vec<u8> {
        let head = [&[0; 6][..], &u24(w - 1), &u24(h - 1), &[0; 4]].concat();
        chunk(b"ANMF", &[&head[..], picture].concat())
    }

    #[test]
    fn a_lossy_frame_of_another_size_is_seen() {
        let fits = |chunks: &[Vec<u8>]| frames_fit(&mut file(chunks)).unwrap();
        // A still file, with and without the extended header.
        assert!(fits(&[lossy(640, 480)]));
        assert!(fits(&[canvas(), lossy(16, 8)]));
        assert!(!fits(&[canvas(), lossy(16383, 16383)]));
        // An animation: each frame against its own size, chunks before the
        // picture passed over.
        let alpha = [chunk(b"ALPH", &[0; 3]), lossy(4, 8)].concat();
        let ok = [canvas(), frame(16, 8, &lossy(16, 8)), frame(4, 8, &alpha)];
        assert!(fits(&ok));
        let late = [&ok[..], &[frame(16, 8, &lossy(16383, 8))]].concat();
        assert!(!fits(&late));
    }

    #[test]
    fn a_file_cut_short_is_the_decoders_to_refuse() {
        let whole = file(&[canvas(), frame(16, 8, &lossy(16, 8))]).into_inner();
        for n in 0..whole.len() {
            assert!(
                frames_fit(&mut io::Cursor::new(&whole[..n])).unwrap(),
                "{n}"
            );
        }
    }
}
