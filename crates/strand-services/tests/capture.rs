//! (M4) Window thumbnails' capture state machine
//! (`strand_services::wm::capture`) against the fake compositor's
//! `ext-image-copy-capture-v1` (sway 1.9 in CI offers none; the live
//! proof is the compositor matrix): a tap captures its window through
//! the protocol thread, frames come only when the window changes and at
//! most `MAX_FPS` a second, new buffer constraints are followed (in any
//! order before their `done`), and the
//! session ends with the last tap or the window (one the compositor
//! stops while its window stays is replaced, as is one a later tap
//! joins); a tap whose window closed is told so (`None`) once.

mod common;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use common::Collector;
use strand_fake_wayland::{CAPTURE_SIZE, Cmd, Fake};
use strand_services::wm::capture::{CaptureFrame, MAX_FPS, capture_window};
use strand_services::wm::{self, WaylandTarget, WmConfig};
use tokio::sync::mpsc::unbounded_channel;

fn log(fake: &Fake) -> Vec<String> {
    fake.captures.lock().unwrap().clone()
}

fn count(fake: &Fake, line: &str) -> usize {
    log(fake).iter().filter(|l| *l == line).count()
}

/// Waits (5 s at most) for `f` to hold.
fn wait(what: &str, f: impl Fn() -> bool) {
    assert!(
        strand_test_support::wait::within(Duration::from_secs(5), Duration::from_millis(10), f),
        "{what}: timed out"
    );
}

fn next(rx: &mpsc::Receiver<CaptureFrame>, what: &str) -> CaptureFrame {
    rx.recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|_| panic!("{what}: no frame"))
}

/// The first pixel as straight RGBA.
fn rgba(f: &CaptureFrame) -> [u8; 4] {
    let p = &f.pixels[..4];
    [p[2], p[1], p[0], p[3]]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tap_captures_its_window_as_it_changes() {
    let fake = Fake::builder().capture(true).start();
    fake.cmd(Cmd::AddToplevel("cap-1", "a window", "foot"));
    fake.cmd(Cmd::AddToplevel("cap-2", "another", "foot"));
    let (sink, mut c) = Collector::new();
    let (_req_tx, req_rx) = unbounded_channel();
    let config = WmConfig {
        backend: None,
        wayland: Some(WaylandTarget::Socket(fake.socket.clone())),
        ..Default::default()
    };
    let service = tokio::spawn(wm::run(config, sink, req_rx));
    c.until("the windows", |m| m.windows.len() == 2).await;
    assert_eq!(count(&fake, "session cap-1"), 0, "no tap, no session");

    // A tap: one session, and its first frame at once, scaled down to
    // cover 32 × 24 (the window is 64 × 48).
    let (tx, rx) = mpsc::channel();
    let tap = capture_window("cap-1", (32, 24), move |f| {
        if let Some(f) = f {
            let _ = tx.send(f.clone());
        }
    });
    let first = next(&rx, "the first frame");
    assert_eq!((first.width, first.height), (32, 24));
    assert_eq!(first.pixels.len(), 32 * 24 * 4);
    assert_eq!(rgba(&first), [128, 128, 128, 255]);
    assert_eq!(count(&fake, "session cap-1"), 1);
    assert_eq!(count(&fake, "session cap-2"), 0, "only the tapped window");

    // Still: no frames.
    std::thread::sleep(Duration::from_millis(300));
    assert!(rx.try_recv().is_err(), "a still window sends no frames");
    assert_eq!(count(&fake, "frame cap-1"), 1);

    // A change: a frame in its colour (premultiplied in the buffer).
    fake.cmd(Cmd::Paint("cap-1", [255, 0, 0, 255]));
    let red = next(&rx, "the painted frame");
    assert_eq!(rgba(&red), [255, 0, 0, 255]);

    // Changes faster than MAX_FPS: frames at most that often.
    let start = Instant::now();
    let mut k = 0u8;
    while start.elapsed() < Duration::from_secs(1) {
        k = k.wrapping_add(1);
        fake.cmd(Cmd::Paint("cap-1", [k, 0, 0, 255]));
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(100));
    // The cap is strict (a loaded machine sends fewer frames, never
    // more); how close to it a loaded machine gets is not asserted, only
    // that frames kept coming while the window kept changing.
    let n = rx.try_iter().count() as u32;
    assert!((1..=MAX_FPS + 2).contains(&n), "{n} frames in 1 s");
    if n < MAX_FPS / 2 {
        eprintln!("WARN: {n} frames in 1 s, under half of MAX_FPS ({MAX_FPS})");
    }

    // New constraints: the next frame at the new size.
    fake.cmd(Cmd::ResizeToplevel("cap-1", 128, 32));
    fake.cmd(Cmd::Paint("cap-1", [0, 0, 255, 255]));
    wait("a frame at the new size", || {
        rx.try_iter()
            .last()
            .is_some_and(|f| (f.width, f.height) == (96, 24) && rgba(&f) == [0, 0, 255, 255])
    });

    // The compositor stops the session while the window stays listed:
    // after RETRY a new session replaces it, its first frame at once.
    let _ = rx.try_iter().count();
    fake.cmd(Cmd::StopCapture("cap-1"));
    wait("stopped", || count(&fake, "stopped cap-1") == 1);
    wait("the stopped session ended", || {
        count(&fake, "end cap-1") == 1
    });
    let again = next(&rx, "the new session's first frame");
    assert_eq!(count(&fake, "session cap-1"), 2, "replaced");
    assert_eq!((again.width, again.height), (96, 24));

    // The last tap goes: the session ends.
    drop(tap);
    wait("the session ended", || count(&fake, "end cap-1") == 2);

    // A window that closes stops its session; its tap is told the window
    // is gone, once, and gets nothing more.
    let (tx2, rx2) = mpsc::channel::<Option<CaptureFrame>>();
    let _tap2 = capture_window("cap-2", (0, 0), move |f| {
        let _ = tx2.send(f.cloned());
    });
    let full = rx2
        .recv_timeout(Duration::from_secs(5))
        .expect("cap-2's first frame")
        .expect("a frame, not gone");
    assert_eq!(
        (full.width, full.height),
        CAPTURE_SIZE,
        "no limit: full size"
    );
    fake.cmd(Cmd::CloseToplevel("cap-2"));
    wait("stopped", || count(&fake, "stopped cap-2") == 1);
    let gone = rx2
        .recv_timeout(Duration::from_secs(5))
        .expect("told the window is gone");
    assert_eq!(gone, None);
    std::thread::sleep(Duration::from_millis(200));
    assert!(rx2.try_recv().is_err(), "told once, then nothing");
    service.abort();
}

/// A still window whose thumbnail is asked for anew gets its picture: the
/// compositor may keep a session's later frames until the window changes,
/// and guarantees only its first. A thumbnail in a panel that opens is
/// asked for again as it grows (its tap replaced), and one window can be
/// shown twice (a second tap beside the first).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_tap_of_a_still_window_gets_its_picture() {
    let fake = Fake::builder().capture(true).start();
    fake.cmd(Cmd::AddToplevel("still-1", "a window", "foot"));
    let (sink, mut c) = Collector::new();
    let (_req_tx, req_rx) = unbounded_channel();
    let config = WmConfig {
        backend: None,
        wayland: Some(WaylandTarget::Socket(fake.socket.clone())),
        ..Default::default()
    };
    let service = tokio::spawn(wm::run(config, sink, req_rx));
    c.until("the window", |m| m.windows.len() == 1).await;
    let tapped = |max| {
        let (tx, rx) = mpsc::channel();
        let tap = capture_window("still-1", max, move |f| {
            if let Some(f) = f {
                let _ = tx.send(f.clone());
            }
        });
        (tap, rx)
    };

    let (tap, rx) = tapped((16, 12));
    assert_eq!(next(&rx, "the first tap").width, 16);
    // The session's next frame is asked for, and waits for a change.
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(count(&fake, "frame still-1"), 1, "the window is still");

    // Replaced by one at another size, as a growing thumbnail's is.
    drop(tap);
    let (tap, rx) = tapped((32, 24));
    assert_eq!(next(&rx, "the tap that replaced it").width, 32);

    // A second one beside it.
    let (_beside, rx2) = tapped((64, 48));
    assert_eq!(next(&rx2, "the tap beside it").width, 64);

    // Both served: the session is kept, and nothing more is captured.
    let _ = rx.try_iter().count();
    std::thread::sleep(Duration::from_millis(300));
    let sessions = count(&fake, "session still-1");
    assert!(sessions <= 3, "one more session a tap: {sessions}");
    assert_eq!(count(&fake, "end still-1"), sessions - 1, "one is left");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(count(&fake, "session still-1"), sessions);
    assert!(rx.try_recv().is_err() && rx2.try_recv().is_err());
    fake.cmd(Cmd::Paint("still-1", [255, 0, 0, 255]));
    assert_eq!(rgba(&next(&rx, "a change")), [255, 0, 0, 255]);
    assert_eq!(rgba(&next(&rx2, "the change beside")), [255, 0, 0, 255]);
    drop(tap);
    service.abort();
}

/// A frame's `transform` turns it upright: a window whose buffer is
/// turned a quarter (48 × 64 in the buffer) or flipped comes as it looks,
/// 64 × 48 with its colour on the left and white on the right.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transformed_frames_come_upright() {
    for red_first in [false, true] {
        come_upright(red_first).await;
    }
}

/// As above, from a compositor that offers blue first, or (capture-rgb)
/// red first alone.
async fn come_upright(red_first: bool) {
    let fake = Fake::builder()
        .capture(true)
        .capture_red_first(red_first)
        .start();
    fake.cmd(Cmd::AddToplevel("cap-t", "turned", "foot"));
    fake.cmd(Cmd::AddToplevel("cap-f", "flipped", "foot"));
    fake.cmd(Cmd::ResizeToplevel("cap-t", 48, 64));
    fake.cmd(Cmd::TransformToplevel("cap-t", 1)); // 90
    fake.cmd(Cmd::TransformToplevel("cap-f", 6)); // flipped_180
    fake.cmd(Cmd::Paint("cap-t", [255, 0, 0, 255]));
    fake.cmd(Cmd::Paint("cap-f", [0, 0, 255, 255]));
    let (sink, mut c) = Collector::new();
    let (_req_tx, req_rx) = unbounded_channel();
    let config = WmConfig {
        backend: None,
        wayland: Some(WaylandTarget::Socket(fake.socket.clone())),
        ..Default::default()
    };
    let service = tokio::spawn(wm::run(config, sink, req_rx));
    c.until("the windows", |m| m.windows.len() == 2).await;
    for (ident, colour) in [("cap-t", [255, 0, 0, 255]), ("cap-f", [0, 0, 255, 255])] {
        let (tx, rx) = mpsc::channel();
        let _tap = capture_window(ident, (0, 0), move |f| {
            if let Some(f) = f {
                let _ = tx.send(f.clone());
            }
        });
        let f = next(&rx, ident);
        assert_eq!((f.width, f.height), (64, 48), "{ident} upright");
        let at = |x: u32, y: u32| {
            let i = ((y * f.width + x) * 4) as usize;
            let p = &f.pixels[i..i + 4];
            [p[2], p[1], p[0], p[3]]
        };
        for y in [0, 24, 47] {
            assert_eq!(at(0, y), colour, "{ident} left at {y}");
            assert_eq!(at(31, y), colour, "{ident}");
            assert_eq!(at(32, y), [255; 4], "{ident} right at {y}");
            assert_eq!(at(63, y), [255; 4], "{ident}");
        }
    }
    service.abort();
}

/// A window resizes while its thumbnail is on: the thumbnail shows it at
/// its new size, and goes on following it. Twice, once with a frame in
/// flight and once with none, each new size a new colour. `waits` says
/// when a frame is in flight, by the fake's log.
async fn follows_resizes(fake: Fake, ident: &'static str, waits: impl Fn(&Fake) -> bool) {
    fake.cmd(Cmd::AddToplevel(ident, "a window", "foot"));
    let (sink, mut c) = Collector::new();
    let (_req_tx, req_rx) = unbounded_channel();
    let config = WmConfig {
        backend: None,
        wayland: Some(WaylandTarget::Socket(fake.socket.clone())),
        ..Default::default()
    };
    let service = tokio::spawn(wm::run(config, sink, req_rx));
    c.until("the window", |m| m.windows.len() == 1).await;
    let (tx, rx) = mpsc::channel();
    let _tap = capture_window(ident, (0, 0), move |f| {
        if let Some(f) = f {
            let _ = tx.send(f.clone());
        }
    });
    let first = next(&rx, "the first frame");
    assert_eq!((first.width, first.height), CAPTURE_SIZE);
    // The last frame within 5 s that is `size` in `colour`, else what the
    // thumbnail is left showing.
    let shows = |size: (u32, u32), colour: [u8; 4], showing: &mut CaptureFrame| {
        strand_test_support::wait::within(Duration::from_secs(5), Duration::from_millis(10), || {
            if let Some(f) = rx.try_iter().last() {
                *showing = f;
            }
            (showing.width, showing.height) == size && rgba(showing) == colour
        })
    };
    let mut showing = first;

    // With a frame in flight: the window has been still.
    wait("a frame in flight", || waits(&fake));
    fake.cmd(Cmd::ResizeToplevel(ident, 128, 32));
    fake.cmd(Cmd::Paint(ident, [0, 0, 255, 255]));
    assert!(
        shows((128, 32), [0, 0, 255, 255], &mut showing),
        "resized to 128 x 32 with a frame in flight, the thumbnail still shows {} x {} in {:?}: {:?}",
        showing.width,
        showing.height,
        rgba(&showing),
        log(&fake)
    );
    // With none: right after a frame, before the next is asked for.
    fake.cmd(Cmd::Paint(ident, [0, 255, 0, 255]));
    assert!(shows((128, 32), [0, 255, 0, 255], &mut showing));
    fake.cmd(Cmd::ResizeToplevel(ident, 32, 80));
    fake.cmd(Cmd::Paint(ident, [255, 0, 0, 255]));
    assert!(
        shows((32, 80), [255, 0, 0, 255], &mut showing),
        "resized to 32 x 80 between frames, the thumbnail still shows {} x {} in {:?}: {:?}",
        showing.width,
        showing.height,
        rgba(&showing),
        log(&fake)
    );
    service.abort();
}

/// Hyprland's and niri's order: the frame in flight fails, then the new
/// constraints come.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thumbnail_follows_a_resize_that_fails_its_frame_first() {
    let fake = Fake::builder().capture(true).start();
    // The fake does not log a frame that waits here: long past the next
    // one's time (`MAX_FPS`) after the first came, one does.
    let first = std::cell::OnceCell::new();
    follows_resizes(fake, "cap-fail-first", move |_| {
        first.get_or_init(Instant::now).elapsed() > Duration::from_millis(500)
    })
    .await;
}

/// wlroots 0.20's order (sway 1.12, labwc 0.20): the new constraints and
/// their `done` come before the frame in flight fails for them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thumbnail_follows_a_resize_whose_constraints_come_first() {
    let fake = Fake::builder()
        .capture(true)
        .capture_constraints_first(true)
        .start();
    follows_resizes(fake, "cap-done-first", |fake| {
        count(fake, "waiting cap-done-first") > 0
    })
    .await;
}
