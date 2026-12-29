//! (review) How far the main thread is behind the logic thread's diffs.
//!
//! A program that reports faster than its changes are drawn (a player that
//! never stops telling its title, shown on a panel) made a diff for each
//! report, and the main thread's queue of them grew without limit: hundreds
//! of megabytes, and seconds of old pictures after the program had stopped.
//! While [`LIMIT`] diffs wait, the logic thread leaves the services' reports
//! where they are ([`Drawn::behind`]) and goes on with input and requests;
//! it is woken once main has taken them all.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

/// How many diffs may wait for the main thread before the services wait too.
const LIMIT: usize = 32;

#[derive(Clone, Debug, Default)]
pub struct Drawn(Arc<Inner>);

#[derive(Debug, Default)]
struct Inner {
    waiting: AtomicUsize,
    /// Logic left reports untaken, and is to be woken.
    held: AtomicBool,
    wake: OnceLock<calloop::ping::Ping>,
}

impl Drawn {
    /// Logic: what wakes its loop.
    pub(super) fn wakes(&self, ping: calloop::ping::Ping) {
        let _ = self.0.wake.set(ping);
    }

    /// Logic: a diff is about to be sent.
    pub(super) fn sent(&self) {
        self.0.waiting.fetch_add(1, Ordering::SeqCst);
    }

    /// Logic: whether more than [`LIMIT`] diffs wait; if so its loop is
    /// woken when none does.
    pub(super) fn behind(&self) -> bool {
        if self.0.waiting.load(Ordering::SeqCst) <= LIMIT {
            return false;
        }
        self.0.held.store(true, Ordering::SeqCst);
        // Read again: main may have taken them all in between, and then it
        // wakes nobody.
        self.0.waiting.load(Ordering::SeqCst) > LIMIT
    }

    /// Main: a diff was applied.
    pub(super) fn took(&self) {
        if self.0.waiting.fetch_sub(1, Ordering::SeqCst) == 1
            && self.0.held.swap(false, Ordering::SeqCst)
            && let Some(ping) = self.0.wake.get()
        {
            ping.ping();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The logic thread is held past the limit, until main has taken every
    /// diff, and is woken then, once.
    #[test]
    fn logic_waits_past_the_limit_and_is_woken_when_all_are_taken() {
        let mut l = calloop::EventLoop::<usize>::try_new().unwrap();
        let (ping, source) = calloop::ping::make_ping().unwrap();
        l.handle()
            .insert_source(source, |_, _, woken| *woken += 1)
            .unwrap();
        let mut woken = 0;
        let mut turn = |woken: &mut usize| {
            l.dispatch(Some(std::time::Duration::ZERO), woken).unwrap();
        };
        let d = Drawn::default();
        d.wakes(ping);
        for _ in 0..32 {
            d.sent();
        }
        assert!(!d.behind());
        d.sent();
        assert!(d.behind());
        for _ in 0..32 {
            d.took();
        }
        turn(&mut woken);
        assert_eq!(woken, 0, "one still waits");
        assert!(!d.behind());
        d.took();
        turn(&mut woken);
        assert_eq!(woken, 1);
        // Never held, never woken.
        d.sent();
        d.took();
        turn(&mut woken);
        assert_eq!(woken, 1);
    }
}
