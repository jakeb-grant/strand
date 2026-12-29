//! What strand-render and strand-theme both check of a WebP file before it
//! is decoded.

use std::io::{self, Read, Seek, SeekFrom};

/// Whether each lossy frame of a WebP is the size its file
/// says it is. The decoder decodes a frame at the size in the frame's own
/// header (up to 16383 a side) and compares after, so a small file with a
/// small canvas would cost hundreds of megabytes before it is refused. A
/// lossless frame's size is compared first.
///
/// The file is walked as image-webp 0.2 walks it, for a frame it finds
/// where this does not look is not measured: the canvas is the first
/// chunk's, a frame's picture is its first chunk or, after an `ALPH`, its
/// second whatever that one's name, and the next frame starts where the
/// last one's size ends, with no pad byte.
pub fn frames_fit(r: &mut (impl Read + Seek)) -> io::Result<bool> {
    let u24 = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], 0]);
    let mut file = Walk { r, at: None };
    // A file without the extended header is one picture, of its own size.
    let Some((kind, len)) = file.chunk(12)? else {
        return Ok(true);
    };
    if kind != *b"VP8X" {
        return Ok(true);
    }
    let Some(b) = file.bytes::<10>(20)? else {
        return Ok(true);
    };
    let canvas = (u24(&b[4..]) + 1, u24(&b[7..]) + 1);
    let (mut first, mut frames) = (None, 0u64);
    let mut at = 20 + padded(len);
    while let Some((kind, len)) = file.chunk(at)? {
        match &kind {
            b"VP8 " if !file.lossy_fits(at + 8, canvas)? => return Ok(false),
            b"ANMF" => {
                first.get_or_insert(at);
                frames += 1;
            }
            _ => {}
        }
        at += 8 + padded(len);
    }
    let Some(mut at) = first else {
        return Ok(true);
    };
    for _ in 0..frames {
        let Some((kind, len)) = file.chunk(at)? else {
            break;
        };
        if kind != *b"ANMF" {
            break;
        }
        let Some(b) = file.bytes::<16>(at + 8)? else {
            break;
        };
        let size = (u24(&b[6..]) + 1, u24(&b[9..]) + 1);
        let Some((kind, inner)) = file.chunk(at + 24)? else {
            break;
        };
        let picture = match &kind {
            b"VP8 " => Some(at + 32),
            b"ALPH" => Some(at + 32 + padded(inner) + 8),
            _ => None,
        };
        if let Some(p) = picture
            && !file.lossy_fits(p, size)?
        {
            return Ok(false);
        }
        at += 8 + len;
    }
    Ok(true)
}

/// A chunk's length with its pad byte.
fn padded(len: u64) -> u64 {
    len + (len & 1)
}

/// Reads at places in a file, going on from the last one where it can: a
/// buffered reader keeps its buffer then, and a file may be all headers.
struct Walk<'a, R> {
    r: &'a mut R,
    /// Where the reader is, when that is known.
    at: Option<u64>,
}

impl<R: Read + Seek> Walk<'_, R> {
    /// The `N` bytes at `at`; `None` past the file's end.
    fn bytes<const N: usize>(&mut self, at: u64) -> io::Result<Option<[u8; N]>> {
        match self.at.take() {
            Some(from) => self.r.seek_relative(at as i64 - from as i64)?,
            None => {
                self.r.seek(SeekFrom::Start(at))?;
            }
        }
        let mut b = [0; N];
        match self.r.read_exact(&mut b) {
            Ok(()) => {
                self.at = Some(at + N as u64);
                Ok(Some(b))
            }
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The name and length of the chunk at `at`.
    fn chunk(&mut self, at: u64) -> io::Result<Option<([u8; 4], u64)>> {
        Ok(self.bytes::<8>(at)?.map(|h| {
            let len = u32::from_le_bytes([h[4], h[5], h[6], h[7]]);
            ([h[0], h[1], h[2], h[3]], u64::from(len))
        }))
    }

    /// Whether the lossy picture whose data is at `at` says it is `size`; a
    /// file that ends before it says so is the decoder's to refuse.
    fn lossy_fits(&mut self, at: u64, size: (u32, u32)) -> io::Result<bool> {
        let side = |lo, hi| u32::from(u16::from_le_bytes([lo, hi]) & 0x3fff);
        Ok(self
            .bytes::<10>(at)?
            .is_none_or(|b| (side(b[6], b[7]), side(b[8], b[9])) == size))
    }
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

    /// What the decoder reads otherwise than a walk of the chunks does.
    #[test]
    fn a_frame_only_the_decoder_finds_is_seen() {
        let fits = |chunks: &[Vec<u8>]| frames_fit(&mut file(chunks)).unwrap();
        let big = || lossy(16383, 16383);
        // A second canvas is not the canvas.
        let second = chunk(b"VP8X", &[&[0; 4][..], &u24(16382), &u24(16382)].concat());
        assert!(!fits(&[canvas(), second, big()]));
        // The chunk after an `ALPH` is the picture, whatever its name.
        let named = |name: &[u8; 4], picture: Vec<u8>| {
            let mut picture = picture;
            picture[..4].copy_from_slice(name);
            [chunk(b"ALPH", &[0; 3]), picture].concat()
        };
        assert!(!fits(&[canvas(), frame(16, 8, &named(b"JUNK", big()))]));
        assert!(fits(&[
            canvas(),
            frame(16, 8, &named(b"JUNK", lossy(16, 8)))
        ]));
        // The frame after one of an odd length starts at its pad byte.
        let mut odd = frame(16, 8, &[lossy(16, 8), vec![0]].concat());
        odd.pop();
        // With the pad byte passed over, the frame that follows reads as
        // other chunks: one of no length, then one whose length is its last
        // byte for `y`, which ends at a frame that only counts.
        let mut hidden = frame(1, 8, &big());
        hidden[13] = 28;
        let counted = frame(16, 8, &[]);
        assert!(!fits(&[canvas(), odd, hidden, vec![0], counted]));
    }

    /// (final-review) A file of nothing but headers is read once through.
    #[test]
    fn a_buffered_file_of_headers_keeps_its_buffer() {
        struct Counted(io::Cursor<Vec<u8>>, usize);
        impl Read for Counted {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.1 += 1;
                self.0.read(buf)
            }
        }
        impl Seek for Counted {
            fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
                self.0.seek(to)
            }
        }
        let mut chunks = vec![canvas()];
        chunks.extend((0..100_000).map(|_| chunk(b"JUNK", &[])));
        let inner = Counted(file(&chunks), 0);
        let len = inner.0.get_ref().len();
        let mut r = io::BufReader::with_capacity(8192, inner);
        assert!(frames_fit(&mut r).unwrap());
        assert!(r.get_ref().1 <= len / 8192 + 4, "{} reads", r.get_ref().1);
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
