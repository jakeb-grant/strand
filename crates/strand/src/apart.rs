//! (review) SVGs drawn in a process of their own (decisions.md,
//! final-review): `/proc/self/exe __svg`, started when there is one to
//! draw, and gone when there are no more.
//!
//! The path of a picture may come from any program on the session bus: a
//! notification's, a tray item's, a player's cover. What usvg and resvg do
//! with a small file is not bounded by anything that can be read off it
//! (the renderer refuses what can be: `svg_guard`), and in the shell's own
//! process neither the memory they take nor the thread they hold can be
//! taken back. Here they have [`LIMIT`] and [`MEMORY`], and a process
//! that passes either is ended; the picture is then missing, as one that
//! cannot be read is.
//!
//! The protocol, over a socket pair that is the process's stdin, one
//! question at a time: the text's length, the box's width and height
//! (little-endian `u32`), the fit's number and the text; answered by 1, the
//! drawing's own width and height (`f64`) and the box's pixels, or by 0,
//! a length and why not. The process ends when its socket does.

use std::io::{Error, ErrorKind, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use strand_render::image::{Apart, Fit, SvgAsk, SvgDrawn, draw_svg};

/// The argument `main` dispatches to [`main`].
pub const ARG: &str = "__svg";

/// How long one drawing may take. The largest icons of the themes take
/// milliseconds.
const LIMIT: Duration = Duration::from_secs(5);

/// How much memory the process may map past what it starts with.
const MEMORY: u64 = 3 << 29;

/// The longest text or message read: an image file's own bound.
const MOST: u32 = 64 << 20;

/// What the renderer is given ([`strand_render::image::draw_svgs_apart`]).
pub const APART: Apart = Apart {
    draw: |ask| draw(&RUNNING, ask, LIMIT),
    rest: || drop(lock(&RUNNING).take()),
};

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

struct Running {
    socket: UnixStream,
    child: Child,
}

impl Drop for Running {
    /// Ended and waited for, whatever it is at.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn lock(m: &Mutex<Option<Running>>) -> std::sync::MutexGuard<'_, Option<Running>> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn draw(
    running: &Mutex<Option<Running>>,
    ask: &SvgAsk<'_>,
    limit: Duration,
) -> Result<SvgDrawn, String> {
    let mut running = lock(running);
    loop {
        let fresh = running.is_none();
        let by = match running.take() {
            Some(r) => r,
            None => start().map_err(|e| format!("no process to draw it in: {e}"))?,
        };
        let by = running.insert(by);
        match question(&by.socket, ask, Instant::now() + limit) {
            Ok(answer) => return answer,
            Err(e) => {
                *running = None;
                // A socket whose time is up says one or the other.
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) {
                    return Err(format!("drawing it takes over {limit:?}"));
                }
                if fresh {
                    return Err("drawing it takes too much memory".into());
                }
                // One that drew before had gone: another, once.
            }
        }
    }
}

/// What makes this program the one that draws.
#[cfg(not(test))]
fn as_the_process(cmd: &mut Command) {
    cmd.arg(ARG);
}

/// In tests this program is the test binary: it runs one test,
/// [`tests::the_process`], which serves.
#[cfg(test)]
fn as_the_process(cmd: &mut Command) {
    cmd.args(["--exact", "apart::tests::the_process", "--nocapture"]);
    cmd.env(tests::SERVES, "1");
}

fn start() -> std::io::Result<Running> {
    let (ours, theirs) = UnixStream::pair()?;
    let mut cmd = Command::new("/proc/self/exe");
    as_the_process(&mut cmd);
    cmd.stdin(Stdio::from(OwnedFd::from(theirs)))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    strand_services::child::child_env(&mut cmd, None);
    // SAFETY: `restore_in_child` makes only async-signal-safe calls, as
    // `pre_exec` requires.
    unsafe {
        cmd.pre_exec(|| {
            strand_services::child::restore_in_child();
            Ok(())
        });
    }
    Ok(Running {
        child: cmd.spawn()?,
        socket: ours,
    })
}

/// A socket read and written until a time.
struct Until<'a> {
    socket: &'a UnixStream,
    end: Instant,
}

impl Until<'_> {
    fn left(&self) -> std::io::Result<Option<Duration>> {
        match self.end.saturating_duration_since(Instant::now()) {
            Duration::ZERO => Err(ErrorKind::TimedOut.into()),
            left => Ok(Some(left)),
        }
    }
}

impl Read for Until<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.socket.set_read_timeout(self.left()?)?;
        self.socket.read(buf)
    }
}

impl Write for Until<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.socket.set_write_timeout(self.left()?)?;
        self.socket.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

const FITS: [Fit; 4] = [Fit::Contain, Fit::Cover, Fit::Fill, Fit::None];

fn u32_of(s: &mut impl Read) -> std::io::Result<u32> {
    let mut b = [0; 4];
    s.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn f64_of(s: &mut impl Read) -> std::io::Result<f64> {
    let mut b = [0; 8];
    s.read_exact(&mut b)?;
    Ok(f64::from_le_bytes(b))
}

fn byte_of(s: &mut impl Read) -> std::io::Result<u8> {
    let mut b = [0];
    s.read_exact(&mut b)?;
    Ok(b[0])
}

/// `len` bytes, at most [`MOST`] or `most`.
fn bytes_of(s: &mut impl Read, len: u64, most: u64) -> std::io::Result<Vec<u8>> {
    if len > most {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut b = vec![0; len as usize];
    s.read_exact(&mut b)?;
    Ok(b)
}

/// Asks for `ask`; `Err` when the process or the time is gone.
fn question(
    socket: &UnixStream,
    ask: &SvgAsk<'_>,
    end: Instant,
) -> std::io::Result<Result<SvgDrawn, String>> {
    let s = &mut Until { socket, end };
    let len = u32::try_from(ask.text.len()).map_err(|_| Error::from(ErrorKind::InvalidInput))?;
    let fit = FITS.iter().position(|f| *f == ask.fit).unwrap_or(0) as u8;
    let mut head = Vec::with_capacity(13);
    for n in [len, ask.w, ask.h] {
        head.extend(n.to_le_bytes());
    }
    head.push(fit);
    s.write_all(&head)?;
    s.write_all(ask.text.as_bytes())?;
    if byte_of(s)? == 0 {
        let len = u32_of(s)?;
        let why = bytes_of(s, len.into(), MOST.into())?;
        return Ok(Err(String::from_utf8_lossy(&why).into_owned()));
    }
    let size = (f64_of(s)?, f64_of(s)?);
    let len = u64::from(ask.w) * u64::from(ask.h) * 4;
    let rgba = bytes_of(s, len, len)?;
    Ok(Ok(SvgDrawn { rgba, size }))
}

/// `strand __svg`: draws what it is asked on its stdin until that ends.
pub fn main() -> ExitCode {
    hold_to_limits();
    let Ok(socket) = std::io::stdin().as_fd().try_clone_to_owned() else {
        return ExitCode::FAILURE;
    };
    while answer(&mut UnixStream::from(match socket.try_clone() {
        Ok(s) => s,
        Err(_) => return ExitCode::FAILURE,
    }))
    .is_ok()
    {}
    ExitCode::SUCCESS
}

/// One question answered; `Err` once strand has gone.
fn answer(s: &mut UnixStream) -> std::io::Result<()> {
    let (len, w, h) = (u32_of(s)?, u32_of(s)?, u32_of(s)?);
    let fit = FITS
        .get(usize::from(byte_of(s)?))
        .copied()
        .unwrap_or_default();
    let text = bytes_of(s, len.into(), MOST.into())?;
    let drawn = std::panic::catch_unwind(|| {
        let text = std::str::from_utf8(&text).map_err(|e| e.to_string())?;
        draw_svg(&SvgAsk { text, w, h, fit })
    })
    .unwrap_or_else(|_| Err("the SVG renderer panicked".into()));
    match drawn {
        Ok(d) => {
            s.write_all(&[1])?;
            s.write_all(&d.size.0.to_le_bytes())?;
            s.write_all(&d.size.1.to_le_bytes())?;
            s.write_all(&d.rgba)
        }
        Err(why) => {
            s.write_all(&[0])?;
            s.write_all(&(why.len() as u32).to_le_bytes())?;
            s.write_all(why.as_bytes())
        }
    }
}

/// This process: at most [`MEMORY`] more, no core dump, the first the
/// kernel ends when memory is short, and gone with strand, also while it
/// draws. What the system refuses is left.
fn hold_to_limits() {
    let _ = std::fs::write("/proc/self/oom_score_adj", "1000");
    let _ = rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL));
    let limit = |of, most: u64| {
        // The hard limit too: nothing here raises it again.
        let limit = rustix::process::Rlimit {
            current: Some(most),
            maximum: Some(most),
        };
        let _ = rustix::process::setrlimit(of, limit);
    };
    limit(rustix::process::Resource::Core, 0);
    let mapped = std::fs::read_to_string("/proc/self/statm").ok();
    let pages = mapped.and_then(|s| s.split_whitespace().next()?.parse::<u64>().ok());
    if let Some(pages) = pages {
        let now = pages * rustix::param::page_size() as u64;
        limit(rustix::process::Resource::As, now + MEMORY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const SERVES: &str = "STRAND_TEST_SVG_PROCESS";

    /// The test binary as the process ([`as_the_process`]).
    #[test]
    fn the_process() {
        if std::env::var_os(SERVES).is_some() {
            main();
        }
    }

    fn svg(body: &str) -> String {
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"40\" height=\"20\">{body}</svg>"
        )
    }

    fn ask(text: &str) -> SvgAsk<'_> {
        SvgAsk {
            text,
            w: 64,
            h: 48,
            fit: Fit::Contain,
        }
    }

    /// Drawn apart is drawn the same, by one process for as many as there
    /// are, and a reason comes back as one.
    #[test]
    fn an_svg_drawn_apart_is_the_same() {
        let running = Mutex::new(None);
        let good = svg(
            "<style>rect{fill:#c40}</style><rect id=\"r\" width=\"9\" height=\"9\"/><use xlink:href=\"#r\" x=\"20\"/>",
        );
        let here = draw_svg(&ask(&good)).unwrap();
        assert!(here.rgba.iter().any(|b| *b > 0));
        assert_eq!(here.size, (40.0, 20.0));
        let mut pids = Vec::new();
        for _ in 0..3 {
            let apart = draw(&running, &ask(&good), LIMIT);
            assert_eq!(apart.as_ref(), Ok(&here));
            pids.push(lock(&running).as_ref().unwrap().child.id());
        }
        assert!(pids.iter().all(|p| *p == pids[0]), "{pids:?}");
        let bad = draw(&running, &ask("<svg"), LIMIT);
        assert_eq!(bad, draw_svg(&ask("<svg")));
        assert!(bad.is_err());
        // Ended behind its back: another is started.
        let pid = rustix::process::Pid::from_raw(pids[0] as i32).unwrap();
        rustix::process::kill_process(pid, rustix::process::Signal::KILL).unwrap();
        assert_eq!(draw(&running, &ask(&good), LIMIT), Ok(here));
        assert_ne!(lock(&running).as_ref().unwrap().child.id(), pids[0]);
    }

    /// What nothing read off the file bounds is ended in its time, and the
    /// next picture is drawn: selectors tried every way up a deep tree,
    /// dashes far below a pixel, a path that crosses itself at each edge,
    /// a stroke of nothing but a path with coordinates no `f32` can halve.
    #[test]
    fn an_endless_svg_is_ended_and_the_next_one_drawn() {
        let running = Mutex::new(None);
        let good = svg("<style>rect{fill:#c40}</style><rect width=\"9\" height=\"9\"/>");
        let deep = format!(
            "<style>.a {}.b{{fill:red}}</style>{}<rect class=\"b\"/>{}",
            "g ".repeat(12),
            "<g>".repeat(120),
            "</g>".repeat(120)
        );
        let crossing: String = (0..200_000)
            .map(|i| format!("M{} 0L{} 20", i % 40, (i * 7) % 40))
            .collect();
        let dashed = format!(
            "<g stroke=\"#000\" stroke-dasharray=\".0015\">{}</g>",
            "<path d=\"M0 0H40V20H0z\"/>".repeat(2000)
        );
        let far = "M0 0C0 1e8 1e8 1e8 1e8 0".repeat(1300);
        let stroke = format!("<path stroke=\"#000\" stroke-width=\"2e8\" d=\"{far}\"/>");
        for (what, body) in [
            ("selectors", deep),
            ("a far stroke", stroke),
            ("dashes", dashed),
            ("crossings", format!("<path d=\"{crossing}\"/>")),
        ] {
            let from = Instant::now();
            let r = draw(&running, &ask(&svg(&body)), Duration::from_secs(1));
            assert!(r.is_err(), "{what} was drawn in {:?}", from.elapsed());
            assert!(from.elapsed() < Duration::from_secs(3), "{what}");
            assert!(lock(&running).is_none(), "{what}: it still runs");
            let next = draw(&running, &ask(&good), LIMIT);
            assert!(next.is_ok(), "after {what}: {next:?}");
        }
    }

    /// The process may not take the machine's memory, leaves no core dump
    /// and is the first to go; put to rest, it is gone.
    #[test]
    fn the_process_is_held_to_its_memory() {
        let running = Mutex::new(None);
        let good = svg("<rect width=\"9\" height=\"9\"/>");
        let large = SvgAsk {
            w: 30_000,
            h: 30_000,
            ..ask(&good)
        };
        let r = draw(&running, &large, LIMIT);
        assert_eq!(r, Err("drawing it takes too much memory".into()));
        assert!(draw(&running, &ask(&good), LIMIT).is_ok());
        let pid = lock(&running).as_ref().unwrap().child.id();
        let read = |what: &str| std::fs::read_to_string(format!("/proc/{pid}/{what}"));
        let limits = read("limits").unwrap();
        let of = |name: &str| -> Option<u64> {
            let l = limits.lines().find(|l| l.starts_with(name))?;
            l[name.len()..].split_whitespace().next()?.parse().ok()
        };
        assert!(
            of("Max address space").is_some_and(|b| b >= MEMORY),
            "{limits}"
        );
        assert_eq!(of("Max core file size"), Some(0), "{limits}");
        assert_eq!(read("oom_score_adj").unwrap().trim(), "1000");
        drop(lock(&running).take());
        assert!(read("limits").is_err(), "it still runs");
    }
}
