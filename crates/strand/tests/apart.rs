//! (review) `strand __svg`, the process that draws SVGs (`src/apart.rs`),
//! asked as strand asks it.

use std::io::{Read as _, Write as _};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};

/// The binary's hidden argument is the process, it draws, and it ends with
/// the socket.
#[test]
fn the_binary_draws_an_svg_and_ends_with_its_socket() {
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_strand"))
        .arg("__svg")
        .stdin(Stdio::from(OwnedFd::from(theirs)))
        .spawn()
        .unwrap();
    let text = "<svg xmlns='http://www.w3.org/2000/svg' width='4' height='2'><style>rect{fill:#f00}</style><rect width='4' height='2'/></svg>";
    for _ in 0..2 {
        for n in [text.len() as u32, 4, 2] {
            ours.write_all(&n.to_le_bytes()).unwrap();
        }
        ours.write_all(&[0]).unwrap();
        ours.write_all(text.as_bytes()).unwrap();
        // Drawn, its own size, and the box's pixels.
        let mut answer = vec![0; 1 + 16 + 4 * 2 * 4];
        ours.read_exact(&mut answer).unwrap();
        assert_eq!(answer[0], 1);
        assert_eq!(answer[1..9], 4f64.to_le_bytes());
        assert_eq!(answer[9..17], 2f64.to_le_bytes());
        assert_eq!(answer[17..], [255, 0, 0, 255].repeat(8));
    }
    drop(ours);
    assert!(child.wait().unwrap().success());
}
