//! (review) What a command may take that only reads a config: `strand
//! check`, `strand fmt`, `strand compositor-rules` and the language server.
//!
//! A config somebody was sent is opened before it is trusted. The checks on
//! what is in it each keep their own work bounded; this is for what they
//! miss: past [`MEMORY`] or [`CPU`] the command ends, in place of filling
//! the machine's memory or running for good.

use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

/// The most memory it may hold.
pub const MEMORY: u64 = 4 << 30;

/// The most processor time one piece of work may take ([`working`]).
pub const CPU: Duration = Duration::from_secs(60);

static WATCH: OnceLock<Watch> = OnceLock::new();

struct Watch {
    /// The processor time this process had taken when the work in progress
    /// started; `None` between two.
    since: Mutex<Option<Duration>>,
    changed: Condvar,
}

/// Holds this process to [`MEMORY`], and each [`working`] to [`CPU`]; `what`
/// names the command in what it says when it ends. For a process that does
/// nothing else, once.
pub fn hold(what: &'static str) {
    hold_to(what, MEMORY, CPU);
}

/// [`hold`], to other limits.
pub fn hold_to(what: &'static str, memory: u64, cpu: Duration) {
    use rustix::process::{Resource, getrlimit, setrlimit};
    let mut limit = getrlimit(Resource::Data);
    limit.current = Some(limit.current.map_or(memory, |now| now.min(memory)));
    // Refused only where the limit is lower already.
    let _ = setrlimit(Resource::Data, limit);
    if WATCH
        .set(Watch {
            since: Mutex::new(None),
            changed: Condvar::new(),
        })
        .is_err()
    {
        return;
    }
    // Without the thread the memory's limit still holds.
    let _ = std::thread::Builder::new()
        .name("strand-limits".into())
        .spawn(move || watch(what, cpu));
}

fn watch(what: &str, cpu: Duration) {
    let Some(w) = WATCH.get() else { return };
    let mut since = w.since.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        since = match *since {
            None => w
                .changed
                .wait(since)
                .unwrap_or_else(PoisonError::into_inner),
            Some(at) if spent().saturating_sub(at) > cpu => {
                eprintln!(
                    "{what}: stopped after {} s of work: this config asks for more than reading \
                     one may take",
                    cpu.as_secs()
                );
                std::process::exit(1);
            }
            Some(_) => {
                w.changed
                    .wait_timeout(since, Duration::from_millis(500))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
        };
    }
}

/// The processor time this process has taken.
fn spent() -> Duration {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
    Duration::new(
        u64::try_from(t.tv_sec).unwrap_or(0),
        u32::try_from(t.tv_nsec).unwrap_or(0),
    )
}

/// A piece of work in progress, until dropped. Nothing without [`hold`].
#[derive(Debug)]
#[must_use = "the work is over when this is dropped"]
pub struct Working(());

/// Starts a piece of work: a check, or one message of the language server.
pub fn working() -> Working {
    set(Some(spent()));
    Working(())
}

impl Drop for Working {
    fn drop(&mut self) {
        set(None);
    }
}

fn set(since: Option<Duration>) {
    if let Some(w) = WATCH.get() {
        *w.since.lock().unwrap_or_else(PoisonError::into_inner) = since;
        w.changed.notify_one();
    }
}
