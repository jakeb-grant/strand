//! The session lock in the binary (design.md, "Lock screen": "The lock
//! is exempt from reload and fails closed: if anything faults, a built-in
//! password field appears"; docs/architecture.md, "The lock";
//! decisions.md, m4-lock-w1 and m4-lock-w2).
//!
//! - **Wiring** ([`Guard::wire`]): `auth`'s accepted passwords reach
//!   `State::unlock` over a channel into the main loop, and only then is
//!   `State::enable_session_lock` called, in the same function: the
//!   binary never takes a lock nothing releases. What the compositor
//!   reports (`SurfaceHost::lock_changed`) goes to logic as
//!   [`ToLogic::LockState`], which `Instance::set_session_lock` takes.
//!   Whether a lock is asked for or held reaches `auth` too
//!   (`AuthConfig::lock`), which keeps PAM's conversation open meanwhile,
//!   so a fingerprint module runs before any password (m6-lock).
//! - **The fallback** ([`LockScreen`], held by the surface host): while a
//!   lock is asked for or held, the main thread paints render's built-in
//!   password field (`strand_render::lock_fallback`) on every content
//!   surface of the lock, one field whatever surface the keys come from,
//!   once anything faults: logic
//!   ended or panicked; logic stopped answering the watchdog; SIGINT or
//!   SIGTERM (logic is told to stop, the run ends after the unlock); the
//!   lock drew no first frame within 1 s of its first content surface
//!   (none while no output exists); no lock is mounted (the lock
//!   was asked for with no `lock` compiled, or its node went); a runtime
//!   fault inside the lock froze its component; the text worker died;
//!   `auth` could not check a password; or the compositor ended a lock it
//!   held. The fallback checks passwords with a `strand_auth::Client` of
//!   its own on a thread of its own, and its token unlocks like `auth`'s.
//!   Once shown it stays until the unlock.
//! - **One monitor's instance** (lockmon): the lock shows an instance on
//!   each monitor. A fault that touches one instance only (a runtime
//!   fault inside it, its node gone, no first frame on its surface while
//!   another drew) fails that instance while another still works:
//!   strand-surface shows the solid on its output (`State::
//!   lock_instance_failed`), never the desktop. The last working
//!   instance failing shows the fallback instead.
//! - **Restart**: while a lock is asked for or the compositor says the
//!   session is locked, a marker
//!   (`$XDG_RUNTIME_DIR/strand-<display>.locked`) says so; a
//!   strand started while it is there locks at once with the fallback,
//!   so a strand killed while locked (`kill -9`, an allocation failure)
//!   and started again puts a password field back on the session the
//!   compositor kept locked. It goes once no lock is asked for or held
//!   (an unlock, or a lock the compositor refused).
//! - **Reloads**: a load deferred while the lock is shown is committed
//!   after the unlock ([`Shell::unlocked`]).
//! - **The exit** (lock-polish): `auth`'s token goes to
//!   `State::unlock_after_exit`, so the config's lock plays its way out
//!   before the session unlocks (within `strand_surface::LOCK_EXIT_CAP`);
//!   the fallback's token unlocks at once. While it plays, input on the
//!   lock goes nowhere (strand-surface drops it), `auth` is told no lock
//!   is shown, and no fault, heartbeat or first-frame deadline counts.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use strand_auth::{AuthError, Client, Password, UnlockToken, Verdict};
use strand_compiler::instantiate::SessionLock;
use strand_render::TextBackend;
use strand_render::lock_fallback::{Action, FieldState, LockFallback};
use strand_scene::{
    Color, Damage, InputEvent, NodeKind, Paint, PaintTarget, Prop, PropValue, SurfaceId, TokenScope,
};
use strand_surface::{LOCK_FALLBACK_NODE, LockState, State};

use super::shell::Shell;
use super::*;

/// How long a lock may go without a committed first frame of its
/// content before the fallback shows (architecture.md: "a lock with no
/// first frame within 1 s"), from the first content surface the lock
/// has, not from the ask: a lock asked for while no output exists waits
/// for one (decisions.md audit-lock-no-output).
pub(crate) const FIRST_FRAME: Duration = Duration::from_secs(1);

/// (lockmon review) How long one monitor's instance has to draw its first
/// frame, from its surface's first configure, while another monitor's
/// lock works: longer than [`FIRST_FRAME`], since a password field is
/// up elsewhere, so a slow build or a busy GPU is not failed for the
/// whole lock session (failing shows the solid until the unlock).
pub(crate) const INSTANCE_FIRST_FRAME: Duration = Duration::from_secs(3);

/// While a lock is shown, a heartbeat goes to logic this long after the
/// last one was answered.
pub(crate) const BEAT_EVERY: Duration = Duration::from_secs(1);

/// A heartbeat unanswered this long means logic stopped (the watchdog).
pub(crate) const WATCHDOG: Duration = Duration::from_secs(3);

/// The colour of the solid lock surfaces while the fallback shows (its
/// own background).
const FALLBACK_SOLID: Color = Color::new(
    0x11 as f32 / 255.0,
    0x11 as f32 / 255.0,
    0x1b as f32 / 255.0,
    1.0,
);

/// The last heartbeat logic took ([`ToLogic::Beat`]).
static BEAT: AtomicU64 = AtomicU64::new(0);

/// Nodes of the runtime faults logic met while a lock was shown, for the
/// main thread to match against the lock's subtree.
static FAULTS: Mutex<Vec<NodeId>> = Mutex::new(Vec::new());

/// (lockmon review) At most this many fault nodes wait for their lock
/// instance's content (cleared when the lock ends).
const MAX_FAULTS: usize = 4096;

/// strand-surface's report as the compiler's (the compiler does not
/// depend on strand-surface).
pub(crate) fn session_lock(state: LockState) -> SessionLock {
    match state {
        LockState::Locked => SessionLock::Locked,
        LockState::Unlocking => SessionLock::Unlocking,
        LockState::Finished => SessionLock::Finished,
        LockState::Unlocked => SessionLock::Unlocked,
    }
}

// ---- the logic thread ------------------------------------------------------

/// Logic took heartbeat `seq`.
pub(super) fn beat(seq: u64) {
    BEAT.store(seq, Ordering::Release);
}

impl Shell {
    /// The compositor's report on the session lock.
    pub(super) fn lock_state(&mut self, state: SessionLock) {
        match state {
            SessionLock::Locked => {
                // (public-release review) A password is typed from here
                // on, into the config's field or the built-in one: no
                // core dump holds it.
                strand_services::child::core_off();
                faults::logic_locked()
            }
            SessionLock::Unlocking => faults::logic_unlocking(),
            _ => {}
        }
        self.inst.set_session_lock(state);
    }

    /// A step's runtime faults, while a lock is shown: the nodes each
    /// takes out go to the main thread, which shows the solid or the
    /// fallback for one inside the lock (its scope is frozen, so its
    /// password field may be dead). (lockmon review) By the scope a fault
    /// freezes, not only its node: a fault with no node (an `if`'s, a
    /// `for`'s, the lock's `screens:` pick or its own timers) freezes its
    /// instance, or the whole lock, all the same.
    pub(super) fn lock_faults(&self, errors: &[strand_compiler::instantiate::RuntimeError]) {
        if errors.is_empty() || !self.inst.lock_shown() {
            return;
        }
        if let Ok(mut f) = FAULTS.lock() {
            for e in errors {
                for n in self.inst.fault_nodes(e) {
                    if f.len() < MAX_FAULTS && !f.contains(&n) {
                        f.push(n);
                    }
                }
            }
        }
    }

    /// After the unlock: the deferred load (or a hard reload still
    /// owed), committed now.
    pub(super) fn unlocked(&mut self) {
        if self.inst.lock_shown() {
            return;
        }
        if let Some(mut l) = self.deferred.take() {
            l.hard |= std::mem::take(&mut self.deferred_hard);
            // Saves after it may have broken the config again (held back,
            // the overlay up): the replay shows the newest attempt's
            // problems, not the ones it had when it was deferred.
            self.latest.onto(&mut l.outcome);
            self.apply(l, true);
        } else if std::mem::take(&mut self.deferred_hard) {
            let now = Instant::now();
            let mut l = Loaded {
                outcome: Outcome::default(),
                requested: true,
                clients: Vec::new(),
                hard: true,
                files: Vec::new(),
                saved: None,
                started: now,
                notices: Vec::new(),
            };
            // Its event reports the newest attempt's problems (the
            // overlay already lists them).
            self.latest.onto(&mut l.outcome);
            self.apply(Box::new(l), false);
        }
    }
}

// ---- the logic thread: password values kept out of logs and `strand watch` ---

/// What a redacted password value reads as.
pub(super) const REDACTED: &str = "<redacted>";

/// The values of the config's `type: password` inputs, as logic sees
/// them (its diffs, and the `Router`'s edits written back), so the
/// binary can redact them from the runtime fault messages it logs and
/// streams to `strand watch` (architecture.md, "The lock": "its value
/// is redacted by the binary in `strand watch`, logs"). An expression
/// that fails on a value read from the password's `state`
/// (`clock.format(secret)`) would otherwise print the password. Each
/// value is a [`Password`], zeroized when replaced or dropped.
///
/// (M4) A value of at least [`FRAGMENT`] bytes replaced by one it is not
/// the start of (submitted and emptied, edited, its input removed) is
/// remembered, the newest [`REMEMBERED`] of them, so a state that copied
/// it still has it redacted after the field emptied or the lock went
/// away; and a message holding any [`FRAGMENT`]-byte run of a known
/// value is redacted whole, compared with both lower-cased and with the
/// message's `\"`, `\\`, `\n`, `\u{..}`/`\uXXXX` escapes undone, so a
/// slice, a case-changed copy or a Debug- or JSON-escaped copy does not
/// print. Shorter values are never matched (any message would match
/// them): such a password is covered only while its input is mounted
/// ([`Secrets::redact_error`]). Case is folded by Unicode lowercasing,
/// which misses the few letters whose upper case is longer (`ß`, `SS`).
#[derive(Default)]
pub(super) struct Secrets {
    inputs: std::collections::HashMap<NodeId, Option<Password>>,
    remembered: std::collections::VecDeque<Password>,
}

/// How many replaced password values [`Secrets`] keeps.
const REMEMBERED: usize = 4;

/// The shortest run of a password's bytes that redacts a message (a
/// shorter password: the whole of it).
const FRAGMENT: usize = 4;

/// True when one of `forms` (a message's [`forms`]) holds a run of
/// [`FRAGMENT`] bytes of `value` lower-cased.
fn holds_fragment(forms: &[String], value: &[u8]) -> bool {
    if value.len() < FRAGMENT {
        return false;
    }
    let lower = std::str::from_utf8(value).map(str::to_lowercase);
    let v = lower.as_ref().map_or(value, |l| l.as_bytes());
    v.windows(FRAGMENT).any(|w| {
        forms
            .iter()
            .any(|f| f.as_bytes().windows(FRAGMENT).any(|t| t == w))
    })
}

/// `text` lower-cased, as written and with its escapes undone (Rust's
/// Debug and JSON: `\\ \" \' \n \r \t \0 \u{..} \uXXXX`).
fn forms(text: &str) -> [String; 2] {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            plain.push(c);
            continue;
        }
        let un = match chars.peek() {
            Some(&e @ ('\\' | '"' | '\'')) => Some(e),
            Some('n') => Some('\n'),
            Some('r') => Some('\r'),
            Some('t') => Some('\t'),
            Some('0') => Some('\0'),
            _ => None,
        };
        if let Some(u) = un {
            chars.next();
            plain.push(u);
            continue;
        }
        if chars.peek() == Some(&'u') {
            let rest = chars.clone().skip(1);
            let braced = chars.clone().nth(1) == Some('{');
            let hex: String = if braced {
                rest.skip(1).take_while(|&h| h != '}').take(7).collect()
            } else {
                rest.take(4).collect()
            };
            let code = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32);
            if let Some(u) = code.filter(|_| braced || hex.len() == 4) {
                let used = 1 + hex.len() + if braced { 2 } else { 0 };
                for _ in 0..used {
                    chars.next();
                }
                plain.push(u);
                continue;
            }
        }
        plain.push(c);
    }
    [text.to_lowercase(), plain.to_lowercase()]
}

impl Secrets {
    /// A diff logic sends: inputs that became `type: password`, removed
    /// nodes, and the password inputs' text. (public-release) One shown in
    /// clear by a "show password" switch (`type: text`) is a password
    /// input still, what is typed into it from then on included, until it
    /// unmounts ([`Secrets::prune`]).
    pub(super) fn see_diff(&mut self, diff: &SceneDiff) {
        for op in &diff.ops {
            match op {
                SceneOp::SetProp {
                    id,
                    prop: Prop::InputType,
                    value,
                    ..
                } => {
                    if matches!(value, PropValue::Keyword(k) if k == "password") {
                        // (public-release review) What is typed into it is
                        // in this process's memory from here on: no core
                        // dump from now.
                        strand_services::child::core_off();
                        self.inputs.entry(*id).or_default();
                    }
                }
                SceneOp::Remove { id, .. } => {
                    if let Some(Some(old)) = self.inputs.remove(id) {
                        self.remember(old);
                    }
                }
                _ => {}
            }
        }
        for op in &diff.ops {
            if let SceneOp::SetProp {
                id, prop, value, ..
            } = op
            {
                self.see_write(*id, *prop, value);
            }
        }
    }

    /// Forgets the inputs `mounted` no longer says are mounted password
    /// inputs, remembering their values as a `Remove` does: the emitter
    /// sends `Remove` for a subtree's top only, so an input nested in a
    /// removed container gets none (audit-nested-password).
    pub(super) fn prune(&mut self, mounted: impl Fn(NodeId) -> bool) {
        let gone: Vec<NodeId> = self
            .inputs
            .keys()
            .copied()
            .filter(|id| !mounted(*id))
            .collect();
        for id in gone {
            if let Some(Some(old)) = self.inputs.remove(&id) {
                self.remember(old);
            }
        }
    }

    /// A write to `node`'s `prop` (the `Router` editing an input).
    pub(super) fn see_write(&mut self, node: NodeId, prop: Prop, value: &PropValue) {
        if prop != Prop::Text {
            return;
        }
        let Some(PropValue::Text(t)) = Some(value) else {
            return;
        };
        let Some(slot) = self.inputs.get_mut(&node) else {
            return;
        };
        let new = (!t.is_empty()).then(|| Password::from(t.clone()));
        let old = std::mem::replace(slot, new);
        // Typed on (the old value starts the new one): nothing to keep.
        if let Some(old) = old
            && !t.as_bytes().starts_with(old.as_bytes())
        {
            self.remember(old);
        }
    }

    /// Keeps a replaced value: one inside a kept value is dropped, and
    /// kept ones inside it go.
    fn remember(&mut self, value: Password) {
        let inside = |big: &[u8], small: &[u8]| big.windows(small.len()).any(|w| w == small);
        // Too short to match without matching everything.
        if value.len() < FRAGMENT
            || self
                .remembered
                .iter()
                .any(|r| inside(r.as_bytes(), value.as_bytes()))
        {
            return;
        }
        self.remembered
            .retain(|r| !inside(value.as_bytes(), r.as_bytes()));
        if self.remembered.len() == REMEMBERED {
            self.remembered.pop_front();
        }
        self.remembered.push_back(value);
    }

    /// A runtime fault's message as it may be logged and streamed:
    /// `what` (a prop, handler or state name, never a value), then the
    /// error through [`Secrets::redact_error`].
    pub(super) fn redact_fault(&self, e: &strand_compiler::instantiate::RuntimeError) -> String {
        format!("{}: {}", e.what, self.redact_error(&e.error))
    }

    /// An error's message as it may be logged and streamed. While any
    /// `type: password` input is mounted, an error that can carry values
    /// (a handler's or builtin's own message, a keyed collection's key)
    /// is replaced whole by [`REDACTED`]: the value may be in it
    /// transformed (`secret.upper()`, a slice, an escaped quote) or
    /// copied to another state before the field was emptied, where no
    /// search for the current value finds it. The errors that carry only
    /// node ids and names, and every error while no password input is
    /// mounted, keep their text with current values replaced
    /// ([`Secrets::redact`]).
    pub(super) fn redact_error(&self, e: &strand_core::Error) -> std::borrow::Cow<'static, str> {
        use strand_core::Error as E;
        let names_only = matches!(
            e,
            E::Disposed(_)
                | E::TypeMismatch(_)
                | E::Cycle(_)
                | E::WriteInDerived { .. }
                | E::Reentrant
                | E::Cancelled
        );
        if !names_only && !self.inputs.is_empty() {
            return std::borrow::Cow::Borrowed(REDACTED);
        }
        std::borrow::Cow::Owned(self.redact(&e.to_string()).into_owned())
    }

    /// Kept-over-a-new-default cells as they may be logged, streamed and
    /// shown: a kept value is a state's, and a password input's state
    /// holds the password (still, after an unlock, when the config does
    /// not clear it), so each `shown` goes through [`Secrets::redact`].
    pub(super) fn redact_kept(
        &self,
        kept: &[strand_compiler::reconcile::KeptCell],
    ) -> Vec<strand_compiler::reconcile::KeptCell> {
        kept.iter()
            .map(|k| strand_compiler::reconcile::KeptCell {
                path: k.path.clone(),
                shown: self.redact(&k.shown).into_owned(),
            })
            .collect()
    }

    /// Notice lines (a kept cell's `KeptCell::notice` among them) through
    /// [`Secrets::redact`].
    pub(super) fn redact_lines(&self, lines: &[String]) -> Vec<String> {
        lines.iter().map(|l| self.redact(l).into_owned()).collect()
    }

    /// `text` with every known password value of at least [`FRAGMENT`]
    /// bytes (the inputs' current ones and the remembered) replaced by
    /// [`REDACTED`]; [`REDACTED`] whole when a fragment of one is still
    /// in it (see [`Secrets`]).
    pub(super) fn redact<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        let known = || {
            self.inputs
                .values()
                .flatten()
                .chain(&self.remembered)
                .filter(|p| p.len() >= FRAGMENT)
        };
        if known().next().is_none() {
            return std::borrow::Cow::Borrowed(text);
        }
        let mut out = std::borrow::Cow::Borrowed(text);
        for p in known() {
            if let Ok(v) = std::str::from_utf8(p.as_bytes())
                && out.contains(v)
            {
                out = std::borrow::Cow::Owned(out.replace(v, REDACTED));
            }
        }
        let forms = forms(&out);
        if known().any(|p| holds_fragment(&forms, p.as_bytes())) {
            return std::borrow::Cow::Borrowed(REDACTED);
        }
        out
    }
}

// ---- the main thread: the surface host's part --------------------------------

/// What reaches the main loop about the lock from other threads. Each
/// carries the lock session (`LockScreen::session`) its check began in: a
/// verdict for a session that has ended is dropped, so a check still in
/// flight when one lock ended never unlocks, or marks failed, the next
/// (m4-audit).
pub(crate) enum LockMsg {
    /// `auth` accepted a password.
    Token(UnlockToken, u64),
    /// `auth` could not check a password (never a refusal).
    AuthFailed(String, u64),
    /// The fallback's own check answered.
    Checked(u64, Verdict),
    /// (M6) PAM said a text during the fallback's own check ("Place your
    /// finger on the fingerprint reader"): the field shows it.
    Said(u64, String),
}

/// The fallback while it is shown.
struct Shown {
    field: LockFallback,
    /// (lockmon) The content surfaces painted since the field last
    /// changed: the others repaint.
    clean: std::collections::HashSet<SurfaceId>,
}

impl Shown {
    /// The field changed: every content surface repaints.
    fn dirty(&mut self) {
        self.clean.clear();
    }
}

/// The fallback's password checks: a thread holding its own
/// `strand_auth::Client` (one helper for the lock session), answering
/// on the main loop's channel. The helper is looked for at each check
/// until one is found: one deleted (a package upgrade mid-session) is
/// refused, never unlocked, and checks work again once it is back.
struct Checker {
    tx: std::sync::mpsc::Sender<Password>,
}

impl Checker {
    /// A checker for lock session `session`, whose verdicts say so.
    fn spawn(reply: Sender<LockMsg>, session: u64) -> io::Result<Checker> {
        let (tx, rx) = std::sync::mpsc::channel::<Password>();
        std::thread::Builder::new()
            .name("strand-lock-auth".into())
            .spawn(move || {
                let mut client: Option<Client> = None;
                for password in rx {
                    if client.is_none() {
                        client = strand_auth::default_helper()
                            .map(|h| Client::new(h, strand_services::child::restore_in_child));
                    }
                    let told = reply.clone();
                    let mut said = |s: strand_auth::Said<'_>| {
                        if let strand_auth::Said::Message(m) = s {
                            let _ = told.send(LockMsg::Said(session, m.to_string()));
                        }
                    };
                    let (verdict, panicked) = guarded(|| match client.as_mut() {
                        Some(c) => c.submit_saying(password, &mut said),
                        None => Verdict::Failed(AuthError::Spawn(io::Error::new(
                            io::ErrorKind::NotFound,
                            "no `strand-auth` helper is installed",
                        ))),
                    });
                    // A client a panic left half-way is not asked again.
                    if panicked {
                        client = None;
                    }
                    if reply.send(LockMsg::Checked(session, verdict)).is_err() {
                        return;
                    }
                }
            })?;
        Ok(Checker { tx })
    }
}

/// (public-release review) A check's verdict, a failure if the check
/// panicked, and whether it did: the fallback field waits for a verdict
/// in "Checking…" and takes no key until one comes, so a check that died
/// without one would leave a locked session with a field nobody can
/// type into. Failing keeps it locked and gives the field back.
fn guarded(check: impl FnOnce() -> Verdict) -> (Verdict, bool) {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(check)) {
        Ok(v) => (v, false),
        Err(_) => {
            log::error!("lock: the password check panicked; the password is refused");
            let why = io::Error::other("the password check failed inside strand");
            (Verdict::Failed(AuthError::Spawn(why)), true)
        }
    }
}

/// The lock as the surface host sees it: the content surfaces, whether
/// they drew, and the fallback when it shows (see the module docs).
#[derive(Default)]
pub(crate) struct LockScreen {
    /// (lockmon) The lock's content surfaces, one per monitor showing
    /// one, and the node each shows (an instance of a `lock`, or
    /// [`LOCK_FALLBACK_NODE`]). strand-surface's `State::lock_contents`
    /// decides which surfaces they are ([`LockScreen::sync_contents`],
    /// each main-loop turn); `attached` only takes one early when
    /// render's tree already says so.
    contents: Vec<(SurfaceId, NodeId)>,
    /// The node each attached surface shows, so a content named by
    /// `State::lock_contents` can be paired with its node even after
    /// that node left render's tree (the spec gone while locked: a
    /// reload or SIGTERM unmounting the `lock`).
    nodes: std::collections::HashMap<SurfaceId, NodeId>,
    /// A content committed a frame with damage in this lock session
    /// (a content surface moved to another output does not start the
    /// first-frame deadline again).
    drew: bool,
    /// (lockmon) The content surfaces that committed a frame with
    /// damage, and (lockmon review) when each surface was first
    /// configured: a content that has not drawn [`INSTANCE_FIRST_FRAME`]
    /// after while another did fails its instance.
    drew_on: std::collections::HashSet<SurfaceId>,
    configured_at: std::collections::HashMap<SurfaceId, Instant>,
    /// When the main loop first saw this lock asked for or held (the
    /// first-frame deadline's start): the first frame's time is logged.
    asked: Option<Instant>,
    /// When the main loop first saw this lock with a content surface (the
    /// first-frame deadline's start): a lock asked for while no output
    /// exists has nothing it could draw on, so its second starts when a
    /// content is attached, not when it was asked for.
    content_from: Option<Instant>,
    fallback: Option<Shown>,
    /// Why the fallback must show, from an event: `auth` failing, the
    /// compositor ending a held lock.
    pending: Option<String>,
    /// The compositor's last report.
    last: Option<LockState>,
    reply: Option<Sender<LockMsg>>,
    checker: Option<Checker>,
    /// The lock session's generation, bumped when a lock is first seen
    /// asked for and when one ends: the tag
    /// of every check begun in it (shared with `auth`'s
    /// `AuthConfig::session`, read on the services thread).
    session: Arc<std::sync::atomic::AtomicU64>,
    /// This lock session has begun ([`LockScreen::see`]): the generation
    /// was bumped when a lock was first seen asked for.
    begun: bool,
    /// Tells `auth` whether a lock is shown (`AuthConfig::lock`), so that
    /// it keeps PAM's conversation open while one is (m6-lock): set in
    /// [`LockScreen::see`], after the generation a conversation reads.
    signal: strand_services::auth::LockSignal,
    /// (lock-polish) Lock sessions ended ([`LockScreen::reset`]): a lock
    /// asked for again in the dispatch that unlocked is a new one to
    /// [`Guard::check`], which never saw the session unlocked between.
    ended: u64,
}

impl std::fmt::Debug for LockScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LockScreen")
            .field("contents", &self.contents)
            .field("drew", &self.drew)
            .field("fallback", &self.fallback.is_some())
            .field("last", &self.last)
            .finish_non_exhaustive()
    }
}

impl LockScreen {
    /// The fallback shows.
    pub(crate) fn fallback_shown(&self) -> bool {
        self.fallback.is_some()
    }

    fn on_content(&self, surface: SurfaceId) -> bool {
        self.contents.iter().any(|(s, _)| *s == surface)
    }

    /// (report) `surface` shows the lock's content (the config's `lock`,
    /// on any monitor, or the fallback): the glitch report never records
    /// it.
    pub(crate) fn is_lock_surface(&self, surface: SurfaceId) -> bool {
        self.on_content(surface)
    }

    /// The fallback is painted on `surface`.
    pub(crate) fn shown_on(&self, surface: SurfaceId) -> bool {
        self.fallback.is_some() && self.on_content(surface)
    }

    /// A surface was attached. It is taken as a lock content at once when
    /// it shows the fallback node or a node render's tree calls a `lock`
    /// (`kind`); otherwise [`LockScreen::sync_contents`] decides on the
    /// main loop's next turn, from strand-surface's own answer.
    pub(crate) fn attached(&mut self, surface: SurfaceId, node: NodeId, kind: Option<NodeKind>) {
        self.nodes.insert(surface, node);
        if (node == LOCK_FALLBACK_NODE || kind == Some(NodeKind::Lock)) && !self.on_content(surface)
        {
            // (review) Off before a key can reach it. Logic turns them off
            // too when it hears of the lock, which after a restart in a
            // locked session is once the config has loaded, and the
            // built-in field takes a password from the first frame.
            strand_services::child::core_off();
            self.contents.push((surface, node));
            if let Some(f) = &mut self.fallback {
                f.dirty();
            }
        }
    }

    pub(crate) fn detached(&mut self, surface: SurfaceId) {
        self.nodes.remove(&surface);
        self.contents.retain(|(s, _)| *s != surface);
        self.drew_on.remove(&surface);
        self.configured_at.remove(&surface);
    }

    /// The lock's contents as strand-surface made them
    /// (`State::lock_contents`): the only answer that holds when render's
    /// tree no longer knows the node a content was made with (the `lock`
    /// unmounted while no output existed, then an output came back).
    pub(crate) fn sync_contents(&mut self, surfaces: &[SurfaceId]) {
        let contents: Vec<(SurfaceId, NodeId)> = surfaces
            .iter()
            .map(|s| (*s, self.nodes.get(s).copied().unwrap_or(LOCK_FALLBACK_NODE)))
            .collect();
        if contents == self.contents {
            return;
        }
        if !contents.is_empty() {
            strand_services::child::core_off();
        }
        self.contents = contents;
        if let Some(f) = &mut self.fallback {
            f.dirty();
        }
    }

    /// The main loop's turn at `now` with this lock asked for or held: the
    /// first content it has starts the first-frame deadline.
    /// The last content going before a frame ends it: an output that came
    /// and went gets a whole second when one returns.
    fn content_seen(&mut self, now: Instant) {
        if self.contents.is_empty() {
            self.content_from = None;
        } else {
            self.content_from.get_or_insert(now);
        }
    }

    /// When the lock must have drawn its first frame: [`FIRST_FRAME`]
    /// after a content was first seen, none before one was or once one
    /// drew.
    fn first_frame_due(&self) -> Option<Instant> {
        if self.drew {
            return None;
        }
        self.content_from.map(|t| t + FIRST_FRAME)
    }

    /// The first content and its node.
    #[cfg(any(test, feature = "faults"))]
    fn first(&self) -> Option<(SurfaceId, NodeId)> {
        self.contents.first().copied()
    }

    /// A content was configured (a new size): the fallback repaints it.
    pub(crate) fn configured(&mut self, surface: SurfaceId) {
        self.configured_at
            .entry(surface)
            .or_insert_with(Instant::now);
        if let Some(f) = &mut self.fallback {
            f.clean.remove(&surface);
        }
    }

    /// The fallback's frame of `surface`, or `None` for the renderer to
    /// paint it.
    pub(crate) fn paint(
        &mut self,
        surface: SurfaceId,
        target: &mut PaintTarget<'_>,
    ) -> Option<Damage> {
        if !self.on_content(surface) {
            return None;
        }
        let Some(f) = &mut self.fallback else {
            if faults::no_first_frame() {
                // The lock's own frame never comes.
                return Some(Damage::new());
            }
            return None;
        };
        if !f.clean.insert(surface) {
            return Some(Damage::new());
        }
        Some(f.field.paint(target))
    }

    /// The renderer painted `surface` with `damage`.
    pub(crate) fn painted(&mut self, surface: SurfaceId, damage: &Damage) {
        if self.on_content(surface) && !damage.is_empty() {
            if !self.drew
                && let Some(at) = self.asked
            {
                // The VM's first-frame gate reads this.
                log::info!("lock: first frame after {} ms", at.elapsed().as_millis());
            }
            self.drew = true;
            self.drew_on.insert(surface);
        }
    }

    /// Whether `surface` wants a frame, when the fallback decides.
    pub(crate) fn wants_frame(&self, surface: SurfaceId) -> Option<bool> {
        if !self.on_content(surface) {
            return None;
        }
        match &self.fallback {
            Some(f) => Some(!f.clean.contains(&surface)),
            None => faults::no_first_frame().then_some(false),
        }
    }

    /// Input while the fallback shows: keys on the lock's content go to
    /// the fallback, and nothing on it reaches the `Router`. True when it
    /// took the event (the caller wakes the main loop to repaint).
    pub(crate) fn input(&mut self, event: &InputEvent) -> bool {
        // (lock-r2-1) The user is at the lock: `auth` begins PAM again if
        // its reader gave up.
        if self.begun
            && matches!(
                event,
                InputEvent::Key { .. }
                    | InputEvent::PointerMotion { .. }
                    | InputEvent::PointerButton { .. }
                    | InputEvent::PointerAxis { .. }
            )
        {
            self.signal.wake();
        }
        if !self.shown_on(event.surface()) {
            return false;
        }
        let InputEvent::Key { key, .. } = event else {
            return true;
        };
        let Some(f) = &mut self.fallback else {
            return true;
        };
        match f.field.key(key) {
            Action::None => {}
            Action::Changed => f.dirty(),
            Action::Submit(bytes) => {
                f.dirty();
                let password = Password::from_bytes(bytes);
                if self.checker.is_none()
                    && let Some(reply) = self.reply.clone()
                {
                    let session = self.session.load(std::sync::atomic::Ordering::SeqCst);
                    match Checker::spawn(reply, session) {
                        Ok(c) => self.checker = Some(c),
                        Err(e) => log::error!("lock: the password check could not start: {e}"),
                    }
                }
                let sent = self
                    .checker
                    .as_ref()
                    .is_some_and(|c| c.tx.send(password).is_ok());
                if !sent {
                    self.checker = None;
                    f.field.set_state(FieldState::Failed);
                }
            }
        }
        true
    }

    /// The current lock session's generation.
    fn generation(&self) -> u64 {
        self.session.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A check begun in lock session `tag` still belongs to this one.
    fn current(&self, tag: u64, what: &str) -> bool {
        let current = tag == self.generation();
        if !current {
            log::info!("lock: {what} from a lock that has ended is dropped");
        }
        current
    }

    /// A message from `auth` or the fallback's checker, `active` being
    /// whether a lock is asked for or held now. The lock session begins
    /// here first if it has not yet ([`LockScreen::see`]): the lock can be
    /// asked for in the same dispatch as this message, before the main
    /// loop's next turn, and a check begun before it must not carry its
    /// tag (m4-audit).
    pub(crate) fn answer(&mut self, msg: LockMsg, active: bool) -> Option<UnlockToken> {
        self.see(active);
        match msg {
            LockMsg::Token(t, tag) => self.token(t, tag),
            LockMsg::AuthFailed(why, tag) => {
                self.auth_failed(why, tag);
                None
            }
            LockMsg::Checked(tag, v) => self.checked(tag, v),
            LockMsg::Said(tag, text) => {
                self.said(tag, &text);
                None
            }
        }
    }

    /// (M6) PAM said `text` during the fallback's check begun in lock
    /// session `tag`: the field shows it below itself.
    pub(crate) fn said(&mut self, tag: u64, text: &str) {
        if !self.current(tag, "PAM's text") {
            return;
        }
        if let Some(f) = self.fallback.as_mut()
            && f.field.set_message(text)
        {
            f.dirty();
        }
    }

    /// `auth` accepted a password in lock session `tag`: the token, if
    /// that session is still this one.
    pub(crate) fn token(&mut self, token: UnlockToken, tag: u64) -> Option<UnlockToken> {
        self.current(tag, "a password accepted").then_some(token)
    }

    /// The fallback's check, begun in lock session `tag`, answered: a
    /// token to unlock with, or the field shows the refusal. A verdict
    /// for an earlier session is dropped.
    pub(crate) fn checked(&mut self, tag: u64, verdict: Verdict) -> Option<UnlockToken> {
        if !self.current(tag, "a verdict") {
            return None;
        }
        let f = self.fallback.as_mut()?;
        f.dirty();
        match verdict {
            Verdict::Unlocked(token) => {
                f.field.set_state(FieldState::Idle);
                Some(token)
            }
            Verdict::Denied { message } => {
                if let Some(m) = &message {
                    log::info!("lock: refused: {m}");
                }
                // What PAM said last (the denial's own text, after what
                // it said on the way), or nothing.
                let last = message
                    .as_deref()
                    .and_then(|m| m.lines().rev().find(|l| !l.trim().is_empty()))
                    .unwrap_or("");
                f.field.set_message(last);
                f.field.set_state(FieldState::Failed);
                None
            }
            Verdict::Failed(e) => {
                log::warn!("lock: the password could not be checked: {e}");
                f.field.set_state(FieldState::Failed);
                None
            }
        }
    }

    /// `auth` could not check a password. Kept only while a lock is
    /// asked for or held: [`Guard::check`] drops it otherwise
    /// ([`LockScreen::idle`]), so a check that failed while unlocked
    /// never shows the fallback on the next, healthy lock.
    pub(crate) fn auth_failed(&mut self, why: String, tag: u64) {
        if !self.current(tag, "a failure to check") {
            return;
        }
        if self.fallback.is_none() && self.pending.is_none() {
            self.pending = Some(format!("`auth` failed ({why})"));
        }
    }

    /// The compositor's report.
    pub(crate) fn changed(&mut self, state: LockState) {
        faults::set_locked(state == LockState::Locked);
        if state == LockState::Finished
            && matches!(self.last, Some(LockState::Locked | LockState::Unlocking))
        {
            // It ended a lock it held (lock-int review: one playing its
            // way out too), and the session may still be locked: the
            // manager asks for a new one, which shows the field that
            // depends on least.
            self.pending = Some("the compositor ended the lock".into());
        }
        if state == LockState::Unlocked {
            self.reset();
        }
        self.last = Some(state);
    }

    fn show(&mut self, reason: &str) {
        log::warn!("lock: showing the built-in password field: {reason}");
        self.pending = None;
        self.fallback = Some(Shown {
            field: LockFallback::new(),
            clean: std::collections::HashSet::new(),
        });
    }

    /// No lock is asked for or held: a reason to show the fallback has
    /// nothing to show it on, and must not wait for the next lock.
    fn idle(&mut self) {
        self.pending = None;
    }

    /// (m4-audit) A lock is first seen asked for: a new lock session. A
    /// check begun before it (an `auth.submit` outside the `lock`, PAM
    /// still answering when an idle lock starts) carries the old tag, so
    /// its token cannot release a lock no password was typed into.
    fn begin(&mut self) {
        self.session
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether a lock is asked for or held (`State::lock_active`), seen by
    /// [`Guard::check`] each turn and by [`LockScreen::answer`] before any
    /// verdict: the first sight of a lock begins its session, once; no
    /// lock lets the next one begin its own.
    fn see(&mut self, active: bool) {
        if active && !self.begun {
            self.begin();
        }
        self.begun = active;
        self.signal.set(active);
    }

    /// No lock any more: the fallback and its reasons go.
    fn reset(&mut self) {
        self.ended += 1;
        self.fallback = None;
        self.pending = None;
        self.drew = false;
        self.drew_on.clear();
        self.configured_at.clear();
        self.asked = None;
        self.content_from = None;
        // The helper goes with the lock session, and its checks still in
        // flight answer for a session that has ended.
        self.checker = None;
        self.begun = false;
        self.session
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // `auth`'s conversation goes with the lock session.
        self.signal.set(false);
    }
}

// ---- the main thread: the main loop's part -----------------------------------

/// The main loop's side of the lock: the wiring, the fault checks and the
/// watchdog.
pub(super) struct Guard {
    /// When the current lock was first seen asked for or held.
    since: Option<Instant>,
    /// (lock-polish) The lock sessions ended (`LockScreen::ended`) when
    /// `since` was taken.
    ended: u64,
    /// Heartbeats sent.
    seq: u64,
    /// The heartbeat waiting for its answer, and when it went.
    waiting: Option<(u64, Instant)>,
    /// When the next heartbeat goes.
    next_beat: Option<Instant>,
    /// A signal came while locked: logic was told to stop.
    stopping: bool,
    /// The restart marker, and whether it is written.
    marker: Option<PathBuf>,
    marked: bool,
}

/// What `strand run` says at start (a WARN and a `strand watch` notice)
/// when a `lock` could not work, so the user hears it before the first
/// lock rather than at it (decisions.md, m4-audit); a mocked run never
/// locks. No `ext-session-lock`: a lock never locks. A missing helper is
/// [`helper_notice`]'s, said only for a config that has a `lock`.
pub(super) fn start_notices(supported: bool, mocked: bool) -> Vec<&'static str> {
    if mocked || supported {
        return Vec::new();
    }
    vec![
        "lock: the compositor does not offer ext-session-lock: a `lock` cannot lock \
         the session here",
    ]
}

/// The WARN and `strand watch` notice for a config whose build has a
/// `lock` (`lock_now`) when the one before had none (`lock_before`: the
/// boot's is "none") and no `strand-auth` helper is installed (`helper`:
/// `cargo install --path crates/strand` alone): the session lock still
/// takes when asked, since a lock that does not lock fails open, but no
/// password can end it, the fallback's included. A config without a
/// `lock` hears nothing (strand-fixes); one that a reload gives a lock
/// hears it then. `exe`: the running strand, beside which the hint puts
/// the helper.
pub(super) fn helper_notice(
    lock_now: bool,
    lock_before: bool,
    helper: bool,
    mocked: bool,
    exe: Option<&Path>,
) -> Option<String> {
    if mocked || helper || !lock_now || lock_before {
        return None;
    }
    Some(format!(
        "lock: no `strand-auth` helper is installed: this config's `lock` would lock the \
         session with no way to unlock it but a TTY; install it: {}",
        crate::check::helper_install_hint(exe)
    ))
}

#[cfg(test)]
thread_local! {
    /// (robustness) Whether a logic thread under test sees the helper as
    /// installed. The real lookup finds a file beside the test binary, there
    /// only if something else built `strand-auth` into this target, so a
    /// live-pipeline test's watch events would rest on what else was built.
    pub static HELPER_ON_THIS_THREAD: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Whether the `strand-auth` helper is installed
/// ([`strand_auth::default_helper`]; a test's thread may say otherwise).
pub(super) fn helper_installed() -> bool {
    #[cfg(test)]
    if let Some(h) = HELPER_ON_THIS_THREAD.with(std::cell::Cell::get) {
        return h;
    }
    strand_auth::default_helper().is_some()
}

/// Whether `program` has a `lock` (one is declared at the top of a file).
pub(super) fn has_lock(program: &strand_compiler::lower::Program) -> bool {
    program.files.iter().any(|f| {
        f.items.iter().any(
            |n| matches!(n, strand_compiler::lower::Node::Surface(s) if s.kind == NodeKind::Lock),
        )
    })
}

/// (review) An empty config directory, made for a strand that stopped with
/// the session locked and has none to come back to; `None` when the
/// session was not left locked.
pub(super) fn left_locked() -> Option<std::io::Result<PathBuf>> {
    let marker = marker_path().filter(|m| m.exists() && !anothers(m))?;
    let dir = marker.with_file_name("strand-no-config");
    Some(std::fs::create_dir_all(&dir).map(|()| dir))
}

/// `$XDG_RUNTIME_DIR/strand-<WAYLAND_DISPLAY>.locked`.
fn marker_path() -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
    if !dir.is_absolute() {
        return None;
    }
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".into());
    let name = display
        .rsplit('/')
        .next()
        .unwrap_or("wayland-0")
        .to_string();
    Some(dir.join(format!("strand-{name}.locked")))
}

/// What this strand's marker says: which process holds the lock.
fn own_marker() -> String {
    format!("locked {}\n", std::process::id())
}

/// (review) `marker` is of another strand on this display, which is running
/// and holds the lock itself (site/start/running.md, two shells at once):
/// this one neither takes that lock back nor removes what its restart
/// needs. One that has ended is no other, also before its parent has waited
/// for it: its command line is empty then.
fn anothers(marker: &Path) -> bool {
    let of = |pid: u32, what: &str| std::fs::read(format!("/proc/{pid}/{what}")).ok();
    let own = std::process::id();
    std::fs::read_to_string(marker)
        .ok()
        .and_then(|t| t.trim().strip_prefix("locked ")?.parse().ok())
        .is_some_and(|pid: u32| {
            let runs = || of(pid, "cmdline").is_some_and(|c| !c.is_empty());
            pid != own && of(pid, "comm").is_some_and(|n| Some(n) == of(own, "comm")) && runs()
        })
}

impl Guard {
    /// Wires the lock: `auth`'s tokens and failures to this loop, then
    /// `enable_session_lock` (never one without the other), then a lock
    /// with the fallback at once if a strand before this one was killed
    /// while the session was locked.
    ///
    /// Under `STRAND_MOCK` (`mocked`) the session lock stays off: the
    /// mock host has no `auth` store, so `auth.submit` would never answer
    /// and a lock it took could not be released or fall back (m4-audit).
    pub(super) fn wire(
        handle: &calloop::LoopHandle<'static, State<Host>>,
        state: &mut State<Host>,
        mocked: bool,
    ) -> Result<Guard, DemoError> {
        let (tx, rx) = calloop::channel::channel::<LockMsg>();
        handle
            .insert_source(rx, |event, _, state| {
                let Event::Msg(msg) = event else {
                    return;
                };
                let active = state.lock_active() && !state.lock_leaving();
                let token = state.host_mut().lock.answer(msg, active);
                // (lock-polish) The config's lock plays its way out first;
                // the built-in field has no exit, and once it shows the
                // config's lock may not work.
                let unlocked = match (token, state.host().lock.fallback_shown()) {
                    (None, _) => true,
                    (Some(t), true) => state.unlock(t),
                    (Some(t), false) => state.unlock_after_exit(t),
                };
                if !unlocked {
                    log::warn!("lock: a password was accepted with no lock to release");
                }
                state.poll();
            })
            .map_err(|e| DemoError::Io(io::Error::other(e.error)))?;
        state.host_mut().lock.reply = Some(tx.clone());
        let tokens = Mutex::new(tx.clone());
        let failures = Mutex::new(tx);
        let session = state.host_mut().lock.session.clone();
        let mut config = strand_services::auth::AuthConfig {
            sink: Some(Arc::new(move |token, tag| {
                if let Ok(t) = tokens.lock() {
                    let _ = t.send(LockMsg::Token(token, tag));
                }
            })),
            failed: Some(Arc::new(move |why: &str, tag| {
                if let Ok(t) = failures.lock() {
                    let _ = t.send(LockMsg::AuthFailed(why.to_string(), tag));
                }
            })),
            session: Some(Arc::new(move || {
                session.load(std::sync::atomic::Ordering::SeqCst)
            })),
            lock: Some(state.host_mut().lock.signal.clone()),
            ..Default::default()
        };
        faults::auth_config(&mut config);
        strand_services::auth::configure(Some(config));
        let mut guard = Guard {
            since: None,
            ended: 0,
            seq: 0,
            waiting: None,
            next_beat: None,
            stopping: false,
            marker: if mocked { None } else { marker_path() },
            marked: false,
        };
        if mocked {
            // Info, not a warning: every mocked run says it, and the
            // design shells' tests fail on any WARN line.
            log::info!(
                "lock: STRAND_MOCK has no `auth` service, so this run never locks the session"
            );
            return Ok(guard);
        }
        // Only now: a token reaches `unlock`.
        state.enable_session_lock();
        if let Some(m) = &guard.marker
            && m.exists()
            && !anothers(m)
        {
            log::warn!(
                "lock: strand stopped while the session was locked ({}): locking again",
                m.display()
            );
            guard.marked = true;
            match state.lock() {
                Ok(()) => {}
                Err(e @ strand_surface::LockError::Unsupported) => {
                    log::warn!("{e}");
                    let _ = std::fs::remove_file(m);
                    guard.marked = false;
                }
                Err(e) => log::warn!("{e}"),
            }
        }
        Ok(guard)
    }

    /// A lock is asked for or held: the run outlives logic and signals.
    pub(super) fn holds(&self, state: &State<Host>) -> bool {
        state.lock_active()
    }

    /// Checks the lock's health once per main-loop turn (see the module
    /// docs) and shows the fallback on the first fault.
    pub(super) fn check(
        &mut self,
        state: &mut State<Host>,
        now: Instant,
        logic_gone: bool,
        signalled: bool,
        to_logic: &Sender<ToLogic>,
    ) {
        self.keep_marker(state);
        faults::unmount_lock(state);
        let contents = state.lock_contents();
        state.host_mut().lock.sync_contents(&contents);
        if !state.lock_active() {
            if self.since.take().is_some() {
                state.host_mut().lock.reset();
                // (lockmon) The screens' stills from before the lock go
                // with it.
                let host = state.host_mut();
                if let Some(feeds) = &mut host.feeds {
                    feeds.lock_ended(&mut host.renderer);
                }
            }
            state.host_mut().lock.idle();
            state.host_mut().lock.see(false);
            self.waiting = None;
            self.next_beat = None;
            if let Ok(mut f) = FAULTS.lock() {
                f.clear();
            }
            return;
        }
        self.follow_ended(state.host().lock.ended);
        let since = *self.since.get_or_insert(now);
        if state.lock_leaving() {
            // (lock-polish) A password was accepted and the lock plays its
            // way out: strand-surface unlocks when it has, within its cap,
            // so nothing about the lock's health counts now, and `auth`
            // lets PAM's conversation go (nothing more is checked).
            state.host_mut().lock.see(false);
            self.waiting = None;
            self.next_beat = None;
            follow_color(state);
            return;
        }
        state.host_mut().lock.see(true);
        state.host_mut().lock.asked.get_or_insert(since);
        state.host_mut().lock.content_seen(now);
        if signalled && !self.stopping {
            self.stopping = true;
            log::info!("asked to stop while locked: the run ends after the unlock");
            let _ = to_logic.send(ToLogic::Shutdown);
        }
        if state.host().lock.fallback_shown() {
            return;
        }
        // (lock-4k) The heartbeat's answer is read before the watchdog
        // judges it: a main thread held past the watchdog (a 3840 × 2160
        // first GPU frame took 3.2 s in GitHub's debug lock VM) finds
        // logic's answer waiting, not a silence.
        if let Some((seq, _)) = self.waiting
            && BEAT.load(Ordering::Acquire) >= seq
        {
            self.waiting = None;
            self.next_beat = Some(now + BEAT_EVERY);
        }
        let reason = self
            .reason(state, now, logic_gone)
            .or_else(|| state.host_mut().lock.pending.take());
        if let Some(why) = reason {
            state.host_mut().lock.show(&why);
            state.set_lock_color(FALLBACK_SOLID);
            state.poll();
            return;
        }
        // (lockmon) Instances that failed while another still works: the
        // solid on their outputs.
        let failed = self.failed_instances(state, now);
        if !failed.is_empty() {
            for (node, why) in failed {
                log::warn!("lock: one monitor's lock shows the solid: {why}");
                state.lock_instance_failed(node);
            }
            state.poll();
        }
        follow_color(state);
        // The heartbeat (its answer was read above).
        if self.waiting.is_none() && self.next_beat.is_none_or(|t| now >= t) {
            self.seq += 1;
            if to_logic.send(ToLogic::Beat(self.seq)).is_ok() {
                self.waiting = Some((self.seq, now));
                faults::beat_sent(self.seq);
            }
        }
    }

    /// (lock-polish) Unlocked and locked again within one dispatch (a lock
    /// asked for as the last ended, so `check` never saw none): the new
    /// lock gets its own first-frame deadline and heartbeat, not the old
    /// one's, which would show the fallback before it could draw.
    fn follow_ended(&mut self, ended: u64) {
        if self.ended == ended {
            return;
        }
        self.ended = ended;
        if self.since.take().is_some() {
            log::info!("lock: a new lock began as the last ended");
        }
        self.waiting = None;
        self.next_beat = None;
    }

    fn reason(&mut self, state: &State<Host>, now: Instant, logic_gone: bool) -> Option<String> {
        if logic_gone {
            return Some("the shell's logic ended".into());
        }
        if self.stopping {
            return Some("strand was asked to stop".into());
        }
        // (final-review) The config's lock asks `auth`, a service.
        if strand_services::services_lost() || faults::services_lost() {
            return Some("the services' thread ended: no password is checked".into());
        }
        if let Some((_, at)) = self.waiting
            && now.saturating_duration_since(at) > WATCHDOG
        {
            return Some(format!(
                "the shell's logic did not answer for {} s",
                WATCHDOG.as_secs()
            ));
        }
        let host = state.host();
        let screen = &host.lock;
        if screen
            .contents
            .iter()
            .any(|(_, n)| *n == LOCK_FALLBACK_NODE)
        {
            return Some("the session was locked with no `lock` open".into());
        }
        // (lockmon) Every content faulting at once (the one there is, or
        // all of them): what [`Guard::failed_instances`] fails one by one
        // otherwise.
        let faults: Vec<NodeId> = FAULTS.lock().map(|f| f.clone()).unwrap_or_default();
        let bad: Vec<String> = screen
            .contents
            .iter()
            .filter_map(|(_, n)| instance_fault(host.renderer.tree(), *n, &faults))
            .collect();
        if !screen.contents.is_empty() && bad.len() == screen.contents.len() {
            return bad.into_iter().next();
        }
        if let TextBackend::Worker(w) = host.renderer.text()
            && !w.is_running()
        {
            return Some("the text worker stopped".into());
        }
        // From the first content, not the ask: with no output there is
        // nothing to draw on, and the lock waits for one (audit-lock-no-output).
        if screen.first_frame_due().is_some_and(|due| now >= due) {
            return Some(format!(
                "the lock drew no first frame within {} ms",
                FIRST_FRAME.as_millis()
            ));
        }
        None
    }

    /// (lockmon) The lock's instances that failed while another still
    /// works, and why: a runtime fault inside one, its node gone from
    /// render's tree, or (lockmon review) no first frame on its surface
    /// [`INSTANCE_FIRST_FRAME`] after its first configure while another
    /// content drew. The faults inside a
    /// content go; (lockmon review) one inside no content yet (an
    /// instance whose surface is still to come, a monitor plugged in
    /// while locked) waits for it, so its frozen scene never counts as
    /// healthy.
    fn failed_instances(&self, state: &State<Host>, now: Instant) -> Vec<(NodeId, String)> {
        let host = state.host();
        let faults = FAULTS.lock().map(|mut f| std::mem::take(&mut *f));
        let faults = faults.unwrap_or_default();
        let (bad, waiting) = failing(&host.lock, host.renderer.tree(), &faults, now);
        if !waiting.is_empty()
            && let Ok(mut f) = FAULTS.lock()
        {
            for n in waiting {
                if f.len() < MAX_FAULTS && !f.contains(&n) {
                    f.push(n);
                }
            }
        }
        bad
    }

    /// The marker follows the compositor ([`marker_step`]).
    fn keep_marker(&mut self, state: &State<Host>) {
        let Some(m) = &self.marker else {
            return;
        };
        let active = state.lock_active();
        if !active && !self.marked {
            return;
        }
        let whose = if std::fs::read_to_string(m).is_ok_and(|t| t == own_marker()) {
            Whose::Own
        } else if anothers(m) {
            Whose::Anothers
        } else {
            Whose::Nobodys
        };
        let first = active && !self.marked;
        self.marked = active;
        match marker_step(active, whose) {
            Some(Marker::Write) => {
                // Tried again at the next turn, said once.
                if let Err(e) = std::fs::write(m, own_marker())
                    && first
                {
                    log::warn!("lock: {}: {e}", m.display());
                }
                if first {
                    faults::marked(state.is_locked());
                }
            }
            Some(Marker::Remove) => {
                let _ = std::fs::remove_file(m);
            }
            None => {}
        }
    }

    /// When the main loop must look again: the first-frame deadline, the
    /// next heartbeat or the watchdog.
    pub(super) fn wait(&self, now: Instant, state: &State<Host>) -> Option<Duration> {
        self.since?;
        if state.host().lock.fallback_shown() {
            return None;
        }
        let mut at: Vec<Instant> = Vec::new();
        at.extend(state.host().lock.first_frame_due());
        match self.waiting {
            // Its answer is looked for a beat after it went; past that,
            // the watchdog fires just after its limit.
            Some((_, sent)) => {
                let look = sent + BEAT_EVERY;
                at.push(if look > now {
                    look
                } else {
                    sent + WATCHDOG + Duration::from_millis(10)
                });
            }
            None => at.extend(self.next_beat),
        }
        at.into_iter()
            .min()
            .map(|t| t.saturating_duration_since(now))
    }
}

/// The other outputs show the lock's colour (the fallback's own, set by
/// [`Guard::check`], only while it shows).
fn follow_color(state: &mut State<Host>) {
    let tree = state.host().renderer.tree();
    let color = state
        .host()
        .lock
        .contents
        .iter()
        .find(|(_, n)| tree.get(*n).is_some())
        .map_or(Color::BLACK, |(_, node)| lock_color(tree, *node));
    state.set_lock_color(color);
}

/// The colour of the lock's other outputs while the config's lock shows
/// (architecture.md: "a single-pixel background in the lock's colour"):
/// the `lock` node's `bg`, its tokens resolved; a gradient's first stop;
/// black when it has none.
fn lock_color(tree: &strand_render::SceneTree, node: NodeId) -> Color {
    let Some(n) = tree.get(node) else {
        return Color::BLACK;
    };
    let mut levels = vec![&tree.tokens];
    if let Some(PropValue::Tokens(t)) = n.get(Prop::Tokens) {
        levels.push(t);
    }
    let scope = TokenScope::new(&levels);
    let bg = n.get(Prop::Bg).and_then(|v| scope.resolve(v));
    match bg.as_deref() {
        Some(PropValue::Color(c) | PropValue::Paint(Paint::Solid(c))) => *c,
        Some(PropValue::Paint(
            Paint::Linear { stops, .. } | Paint::Radial { stops } | Paint::Conic { stops, .. },
        )) => stops.first().map_or(Color::BLACK, |s| s.color),
        _ => Color::BLACK,
    }
}

/// What the restart marker needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Marker {
    Write,
    Remove,
}

/// Which strand the restart marker names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Whose {
    Own,
    /// One that is running ([`anothers`]).
    Anothers,
    /// There is none, or its writer is gone.
    Nobodys,
}

/// The restart marker is written as soon as a lock is asked for, before
/// the compositor says `locked` (m4-audit): a compositor may lock the
/// session at the request and keep it locked when the client dies, and
/// a strand that dies before `locked` (on its first frame, say) must
/// come back to that lock with a password field. It is removed once no
/// lock is asked for or held: after an unlock, and also after a lock the
/// compositor refused (a restart's lock again, or the one asked for after
/// `finished`), since a strand killed with no lock leaves nothing locked
/// to come back to. A marker kept then would lock the session on every
/// later start.
///
/// (review) While locked it is looked at again each turn: one left by the
/// strand before this one, or taken away by a second that asked for the
/// lock at the same moment and was refused, is written anew.
fn marker_step(active: bool, whose: Whose) -> Option<Marker> {
    match (active, whose) {
        (_, Whose::Anothers) | (true, Whose::Own) => None,
        (true, Whose::Nobodys) => Some(Marker::Write),
        (false, _) => Some(Marker::Remove),
    }
}

/// (lockmon) [`Guard::failed_instances`] on `screen`, `tree` and the
/// fault nodes `faults` at `now`: the instances that failed while another
/// works, and the faults inside no content yet (kept for when it comes).
fn failing(
    screen: &LockScreen,
    tree: &strand_render::SceneTree,
    faults: &[NodeId],
    now: Instant,
) -> (Vec<(NodeId, String)>, Vec<NodeId>) {
    let mut bad: Vec<(NodeId, String)> = screen
        .contents
        .iter()
        .filter_map(|(_, n)| Some((*n, instance_fault(tree, *n, faults)?)))
        .collect();
    let waiting: Vec<NodeId> = faults
        .iter()
        .copied()
        .filter(|f| !screen.contents.iter().any(|(_, n)| inside(tree, *f, *n)))
        .collect();
    let healthy =
        |s: &SurfaceId, n: &NodeId| screen.drew_on.contains(s) && !bad.iter().any(|(b, _)| b == n);
    if screen.contents.iter().any(|(s, n)| healthy(s, n)) {
        for (s, n) in &screen.contents {
            let late = screen
                .configured_at
                .get(s)
                .is_some_and(|t| now.saturating_duration_since(*t) >= INSTANCE_FIRST_FRAME);
            if late && !screen.drew_on.contains(s) && !bad.iter().any(|(b, _)| b == n) {
                bad.push((
                    *n,
                    format!(
                        "it drew no first frame within {} ms of its configure",
                        INSTANCE_FIRST_FRAME.as_millis()
                    ),
                ));
            }
        }
    }
    // Never the last one: that is the fallback's ([`Guard::reason`]).
    if bad.len() >= screen.contents.len() {
        bad.clear();
    }
    (bad, waiting)
}

/// (lockmon) What failed the lock's instance `node`: its node gone from
/// render's tree, or a runtime fault inside it.
fn instance_fault(
    tree: &strand_render::SceneTree,
    node: NodeId,
    faults: &[NodeId],
) -> Option<String> {
    if tree.get(node).is_none() {
        return Some("the lock is no longer mounted".into());
    }
    faults
        .iter()
        .any(|n| inside(tree, *n, node))
        .then(|| "a runtime fault froze the lock".into())
}

/// `node` is `root` or one of its descendants in `tree`.
fn inside(tree: &strand_render::SceneTree, node: NodeId, root: NodeId) -> bool {
    let mut at = Some(node);
    for _ in 0..4096 {
        match at {
            Some(n) if n == root => return true,
            Some(n) => at = tree.get(n).and_then(|x| x.parent),
            None => return false,
        }
    }
    false
}

// ---- fault injection (the `faults` feature) ----------------------------------

/// `STRAND_FAULT` points for the lock VM's fault matrix (tests/lock.rs).
/// Compiled only with the `faults` feature; without it every function
/// is an empty inline no-op and the strings are not in the binary.
#[cfg(feature = "faults")]
pub(crate) mod faults {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    /// The session is locked (the text worker's fault fires only then).
    static LOCKED: AtomicBool = AtomicBool::new(false);

    fn value() -> String {
        std::env::var("STRAND_FAULT").unwrap_or_default()
    }

    /// `STRAND_FAULT` (comma-separated) names `fault`.
    pub(crate) fn on(fault: &str) -> bool {
        value().split(',').any(|f| f.trim() == fault)
    }

    pub(crate) fn set_locked(locked: bool) {
        LOCKED.store(locked, Ordering::Release);
    }

    /// Logic heard `Locked`: `logic_panic` panics the logic thread,
    /// `logic_hang` stops it for good.
    pub(crate) fn logic_locked() {
        if on("logic_panic") {
            panic!("STRAND_FAULT logic_panic");
        }
        if on("logic_hang") {
            log::warn!("STRAND_FAULT logic_hang");
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
    }

    /// (lock-polish) Logic heard `Unlocking`: `logic_slow_unlocking` holds
    /// it 1.5 s, past `LOCK_EXIT_CAP` (and inside the watchdog), before it
    /// closes the lock, as a busy logic would.
    pub(crate) fn logic_unlocking() {
        if on("logic_slow_unlocking") {
            log::warn!("STRAND_FAULT logic_slow_unlocking");
            std::thread::sleep(Duration::from_millis(1500));
        }
    }

    /// The text worker's waker (on its thread): `text_panic` kills the
    /// worker once the session is locked.
    pub(crate) fn text_waker() {
        if LOCKED.load(Ordering::Acquire) && on("text_panic") {
            panic!("STRAND_FAULT text_panic");
        }
        // (lock-4k) `text_slow`: once the session is locked, the first
        // wake through this waker (the text worker's next reply, as a
        // rule) is held 2 s, once (a cold worker's first shaping of the
        // lock's font at a new scale, made long enough that no first
        // frame waits it out). It holds the waker's shared lock
        // meanwhile, so the text worker's later replies, the image
        // worker's wakes and the renderer's timer's wait too; the first
        // frames' holds are the surface manager's calloop timers, which
        // do not.
        static SLOW: AtomicBool = AtomicBool::new(false);
        if LOCKED.load(Ordering::Acquire) && on("text_slow") && !SLOW.swap(true, Ordering::AcqRel) {
            log::warn!("STRAND_FAULT text_slow");
            std::thread::sleep(Duration::from_secs(2));
        }
    }

    /// The services' thread is gone once the session is locked
    /// (`services_lost`).
    pub(crate) fn services_lost() -> bool {
        LOCKED.load(Ordering::Acquire) && on("services_lost")
    }

    /// The lock's own frame never comes (`lock_no_frame`).
    pub(crate) fn no_first_frame() -> bool {
        on("lock_no_frame")
    }

    /// (lock-gpu) The GPU thread stops at its next reply, for good.
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    static GPU_STALL: AtomicBool = AtomicBool::new(false);

    /// (lock-gpu) A lock surface's frame was presented by the GPU
    /// thread: `gpu_stall` stops that thread for good at its next reply
    /// ([`gpu_waker`]), a GPU that hangs under a presented lock;
    /// `gpu_stall_exit` does so only once the lock plays its way out
    /// (`leaving`), so its renewal lands inside the exit.
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    pub(crate) fn lock_presented(leaving: bool) {
        if on("main_busy") {
            MAIN_BUSY.store(true, Ordering::Release);
        }
        let fault = if on("gpu_stall") {
            "gpu_stall"
        } else if leaving && on("gpu_stall_exit") {
            "gpu_stall_exit"
        } else {
            return;
        };
        if !GPU_STALL.swap(true, Ordering::AcqRel) {
            log::warn!("STRAND_FAULT {fault}");
        }
    }

    /// (lock-4k) A heartbeat went to logic: `beat_busy` holds the main
    /// thread a second past the watchdog on the third, once, as a 3840 ×
    /// 2160 first GPU frame held it 3.2 s in GitHub's debug lock VM, while
    /// logic answers at once.
    pub(crate) fn beat_sent(seq: u64) {
        static DONE: AtomicBool = AtomicBool::new(false);
        if seq >= 3 && on("beat_busy") && !DONE.swap(true, Ordering::AcqRel) {
            log::warn!("STRAND_FAULT beat_busy");
            std::thread::sleep(super::WATCHDOG + Duration::from_secs(1));
        }
    }

    /// (lock-4k) `main_busy` is armed: the GPU thread has presented a
    /// lock surface's frame.
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    static MAIN_BUSY: AtomicBool = AtomicBool::new(false);

    /// (lock-4k) The GPU host has sent this pump's frames: once
    /// `main_busy` is armed and a lock surface's frame is among them
    /// (`lock_in_flight`), the main thread is held there for twice the GPU
    /// bound, once, as painting two 3840 × 2160 stills held it, while the
    /// GPU thread answers at once.
    #[cfg(feature = "gpu")]
    pub(crate) fn main_busy(lock_in_flight: impl FnOnce() -> bool) {
        static DONE: AtomicBool = AtomicBool::new(false);
        if MAIN_BUSY.load(Ordering::Acquire)
            && !DONE.load(Ordering::Acquire)
            && lock_in_flight()
            && !DONE.swap(true, Ordering::AcqRel)
        {
            log::warn!("STRAND_FAULT main_busy");
            std::thread::sleep(crate::run::gpu::LOCK_GPU_BOUND * 2);
        }
    }

    /// (lock-4k) `gpu_slow` is armed: a lock surface was lent to the GPU
    /// thread.
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    static GPU_SLOW: AtomicBool = AtomicBool::new(false);

    /// (lock-4k) A lock surface was lent to the GPU thread, its `Attach`
    /// about to be sent: `gpu_slow` arms the thread's next wake.
    #[cfg(feature = "gpu")]
    pub(crate) fn lock_lent() {
        if on("gpu_slow") {
            GPU_SLOW.store(true, Ordering::Release);
        }
    }

    /// (lock-gpu) On the GPU thread, after each reply: once `gpu_stall`
    /// is armed it never returns. (lock-4k) Once `gpu_slow` is armed it
    /// stops 1.2 s, once, after the reply it just sent and before the
    /// next request (the other outputs' attaches, or the lock's first
    /// frame), as a slow GPU would: a silence under the bound.
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    pub(crate) fn gpu_waker() {
        static SLOWED: AtomicBool = AtomicBool::new(false);
        if GPU_SLOW.load(Ordering::Acquire) && !SLOWED.swap(true, Ordering::AcqRel) {
            log::warn!("STRAND_FAULT gpu_slow");
            std::thread::sleep(Duration::from_millis(1200));
        }
        if GPU_STALL.load(Ordering::Acquire) {
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
    }

    /// The restart marker was just written: `abort_before_locked` aborts
    /// the process there if the compositor has not said `locked` yet (a
    /// strand dying while its lock is pending, as on its first frame).
    pub(crate) fn marked(locked: bool) {
        if on("abort_before_locked") {
            if locked {
                log::warn!("STRAND_FAULT abort_before_locked missed: already locked");
            } else {
                log::warn!("STRAND_FAULT abort_before_locked: the lock is pending");
                std::process::abort();
            }
        }
    }

    /// The lock leaves render's tree once it drew while locked
    /// (`lock_unmount`), as logic removing it would: strand-surface keeps
    /// the lock and its content's node, which render no longer knows.
    ///
    /// `lock_unmount_unseen` removes it instead while a lock is asked for
    /// or held with no content surface yet (no output: a reload while
    /// pending), so the content strand-surface makes once an output comes
    /// is on a node this lock session never attached and render does
    /// not know.
    pub(crate) fn unmount_lock(state: &mut super::State<super::Host>) {
        static DONE: AtomicBool = AtomicBool::new(false);
        if state.lock_active()
            && state.lock_contents().is_empty()
            && !DONE.load(Ordering::Acquire)
            && on("lock_unmount_unseen")
        {
            // (lockmon) Every monitor's instance.
            let tree = state.host().renderer.tree();
            let locks: Vec<super::NodeId> = tree
                .roots()
                .iter()
                .copied()
                .filter(|n| {
                    tree.get(*n)
                        .is_some_and(|n| n.kind == super::NodeKind::Lock)
                })
                .collect();
            if !locks.is_empty() {
                DONE.store(true, Ordering::Release);
                log::warn!("STRAND_FAULT lock_unmount_unseen");
                let mut diff = super::SceneDiff::new();
                for id in locks {
                    diff.push(super::SceneOp::Remove { id, window: false });
                }
                super::apply(state, diff);
            }
            return;
        }
        if !state.is_locked() || DONE.load(Ordering::Acquire) || !on("lock_unmount") {
            return;
        }
        let screen = &state.host().lock;
        let Some((_, first)) = screen.first() else {
            return;
        };
        if first == super::LOCK_FALLBACK_NODE || !screen.drew {
            return;
        }
        // (lockmon) Every monitor's instance: the whole `lock` gone.
        let nodes: Vec<super::NodeId> = screen.contents.iter().map(|(_, n)| *n).collect();
        DONE.store(true, Ordering::Release);
        log::warn!("STRAND_FAULT lock_unmount");
        let mut diff = super::SceneDiff::new();
        for id in nodes {
            diff.push(super::SceneOp::Remove { id, window: false });
        }
        super::apply(state, diff);
    }

    /// (lock-int) `lock_slow_close`: render's report that a lock closed
    /// once its exit played out reaches strand-surface 300 ms late (and
    /// whatever else render says of that node meanwhile, after it), as a
    /// busy main loop might hand it over, so what the lock's surfaces show
    /// between the exit's end and the unlock stays on screen long enough
    /// for grim to see it. A thread wakes the loop when the hold is up.
    pub(crate) fn hold_lock_close(
        state: &mut super::State<super::Host>,
        changes: &mut Vec<(super::NodeId, strand_scene::SurfaceChange)>,
    ) {
        use std::cell::RefCell;
        use std::time::Instant;
        use strand_scene::SurfaceChange;
        type Held = Option<(Instant, Vec<(super::NodeId, SurfaceChange)>)>;
        thread_local! {
            static HELD: RefCell<Held> = const { RefCell::new(None) };
        }
        const HOLD: Duration = Duration::from_millis(300);
        if !on("lock_slow_close") {
            return;
        }
        HELD.with(|h| {
            let mut h = h.borrow_mut();
            if let Some((at, held)) = h.as_mut() {
                if Instant::now() >= *at {
                    log::warn!("STRAND_FAULT lock_slow_close: handed over");
                    let mut all = std::mem::take(held);
                    all.append(changes);
                    *changes = all;
                    *h = None;
                } else {
                    let nodes: Vec<super::NodeId> = held.iter().map(|(n, _)| *n).collect();
                    let (later, rest): (Vec<_>, Vec<_>) =
                        changes.drain(..).partition(|(n, _)| nodes.contains(n));
                    held.extend(later);
                    *changes = rest;
                }
                return;
            }
            if !state.lock_leaving() {
                return;
            }
            let (closed, rest): (Vec<_>, Vec<_>) = changes.drain(..).partition(|(_, c)| {
                matches!(c, SurfaceChange::Updated { spec, .. }
                    if spec.kind == super::NodeKind::Lock && !spec.open && !spec.closing)
            });
            *changes = rest;
            if closed.is_empty() {
                return;
            }
            log::warn!("STRAND_FAULT lock_slow_close");
            *h = Some((Instant::now() + HOLD, closed));
            if let Some(ping) = state.host().waker() {
                std::thread::spawn(move || {
                    std::thread::sleep(HOLD + Duration::from_millis(10));
                    ping.ping();
                });
            }
        });
    }

    /// `auth`'s helper gets `STRAND_FAULT` (`auth_crash`, `auth_hang`,
    /// `auth_garbage`: strand-auth's own points), a 3 s timeout under
    /// `auth_hang` (unless `auth_hold`: the default timeout, for a test
    /// that kills the hung helper itself), and `auth_missing` points it
    /// at no helper at all. The fallback's own client gets none of it.
    pub(crate) fn auth_config(config: &mut strand_services::auth::AuthConfig) {
        let env = value();
        if env.is_empty() {
            return;
        }
        if on("auth_missing") {
            config.helper = Some("/nonexistent/strand-auth".into());
        }
        if on("auth_hang") && !on("auth_hold") {
            config.timeout = Duration::from_secs(3);
        }
        config.client_hook = Some(Arc::new(move |c: strand_auth::Client| {
            c.with_test_env(&[("STRAND_FAULT", env.as_str())])
        }));
    }
}

#[cfg(not(feature = "faults"))]
pub(crate) mod faults {
    #[inline(always)]
    pub(crate) fn set_locked(_: bool) {}
    #[inline(always)]
    pub(crate) fn logic_locked() {}
    #[inline(always)]
    pub(crate) fn logic_unlocking() {}
    #[inline(always)]
    pub(crate) fn text_waker() {}
    #[inline(always)]
    pub(crate) fn services_lost() -> bool {
        false
    }
    #[inline(always)]
    pub(crate) fn no_first_frame() -> bool {
        false
    }
    #[inline(always)]
    pub(crate) fn marked(_: bool) {}
    #[inline(always)]
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    pub(crate) fn lock_presented(_: bool) {}
    #[inline(always)]
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    pub(crate) fn gpu_waker() {}
    #[inline(always)]
    #[cfg(feature = "gpu")]
    pub(crate) fn lock_lent() {}
    #[inline(always)]
    #[cfg(feature = "gpu")]
    pub(crate) fn main_busy(_: impl FnOnce() -> bool) {}
    #[inline(always)]
    pub(crate) fn beat_sent(_: u64) {}
    #[inline(always)]
    pub(crate) fn unmount_lock(_: &mut super::State<super::Host>) {}
    #[inline(always)]
    pub(crate) fn hold_lock_close(
        _: &mut super::State<super::Host>,
        _: &mut Vec<(super::NodeId, strand_scene::SurfaceChange)>,
    ) {
    }
    #[inline(always)]
    pub(crate) fn auth_config(_: &mut strand_services::auth::AuthConfig) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use strand_scene::{ButtonState, KeyInput, Modifiers, Scale, Size};
    use strand_surface::SurfaceHost as _;

    /// (m4-audit) On a compositor without ext-session-lock, `strand run`
    /// warns at start (a log line and a `strand watch` notice) instead of
    /// at the first lock; with it, or under the mock, it says nothing.
    #[test]
    fn what_cannot_lock_is_said_at_start() {
        let said = start_notices(false, false);
        assert_eq!(said.len(), 1);
        assert!(said[0].contains("ext-session-lock"));
        assert!(start_notices(true, false).is_empty());
        assert!(start_notices(false, true).is_empty());
    }

    /// (strand-fixes) No helper is said only for a config with a `lock`:
    /// at boot, or when a reload gives it one, once per lock gained; never
    /// with the helper or under the mock. The hint names the directory
    /// beside the running strand.
    #[test]
    fn no_helper_is_said_only_for_a_config_with_a_lock() {
        let exe = Path::new("/opt/shell/bin/strand");
        let said = helper_notice(true, false, false, false, Some(exe)).unwrap();
        assert!(
            said.contains("strand-auth") && said.contains("TTY"),
            "{said}"
        );
        assert!(said.contains("--root /opt/shell"), "{said}");
        // No lock: nothing, at boot or after a reload.
        assert_eq!(helper_notice(false, false, false, false, Some(exe)), None);
        // A reload that keeps the lock says nothing again.
        assert_eq!(helper_notice(true, true, false, false, Some(exe)), None);
        assert_eq!(helper_notice(true, false, true, false, Some(exe)), None);
        assert_eq!(helper_notice(true, false, false, true, Some(exe)), None);
        // Which configs have one.
        let compile = |src: &str| {
            let mut map = strand_compiler::SourceMap::new();
            map.add("t.strand", src.to_string());
            strand_compiler::reconcile::Build::compile(None, map).unwrap()
        };
        assert!(!has_lock(&compile("bar B { text \"hi\" }\n").program));
        assert!(has_lock(
            &compile("lock L {\n  on key(k) { auth.submit(k.name) }\n  text \"l\"\n}\n").program
        ));
    }

    fn key(name: &str, text: &str) -> InputEvent {
        InputEvent::Key {
            surface: SurfaceId(3),
            key: KeyInput {
                name: name.into(),
                text: text.into(),
                state: ButtonState::Pressed,
                repeat: false,
                modifiers: Modifiers::default(),
                time: 0,
                latin: None,
            },
        }
    }

    fn paint(screen: &mut LockScreen, surface: SurfaceId) -> Option<Damage> {
        let size = Size::new(40, 20);
        let mut px = vec![0u8; 40 * 20 * 4];
        let mut t = PaintTarget::new(&mut px, size, 160, Scale::ONE, 0).unwrap();
        screen.paint(surface, &mut t)
    }

    /// (review) A lock surface turns core dumps off as it is attached, on
    /// the main thread, whether or not logic runs yet. (Each test is a
    /// process of its own under nextest, as CI runs it.)
    #[test]
    fn a_lock_surface_turns_core_dumps_off() {
        let soft = || {
            let mut lim = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: `getrlimit` writes one `rlimit`.
            assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut lim) }, 0);
            lim.rlim_cur
        };
        let mut s = LockScreen::default();
        // SAFETY: both calls take one `rlimit`.
        unsafe {
            let mut lim = std::mem::zeroed();
            assert_eq!(libc::getrlimit(libc::RLIMIT_CORE, &mut lim), 0);
            assert!(lim.rlim_max >= 8192, "a dump is allowed here");
            lim.rlim_cur = 8192;
            assert_eq!(libc::setrlimit(libc::RLIMIT_CORE, &lim), 0);
        }
        s.attached(SurfaceId(1), NodeId::new(9, 0), Some(NodeKind::Bar));
        assert_eq!(soft(), 8192, "a bar takes no password");
        s.attached(SurfaceId(2), LOCK_FALLBACK_NODE, None);
        assert_eq!(soft(), 0);
    }

    /// (lock-r2-1) While a lock is shown, a key or a pointer event on it
    /// wakes `auth` (which begins PAM again if its reader gave up); focus
    /// changes do not, and nothing does while no lock is.
    #[test]
    fn input_on_a_shown_lock_wakes_auth() {
        let mut s = LockScreen::default();
        let pointer = InputEvent::PointerMotion {
            surface: SurfaceId(3),
            position: strand_scene::LogicalPoint::new(1.0, 1.0),
            time: 0,
        };
        s.input(&key("a", "a"));
        s.input(&pointer);
        assert_eq!(s.signal.wakes(), 0, "no lock");
        s.see(true);
        s.input(&key("a", "a"));
        assert_eq!(s.signal.wakes(), 1);
        s.input(&pointer);
        assert_eq!(s.signal.wakes(), 2);
        s.input(&InputEvent::KeyboardEnter {
            surface: SurfaceId(3),
        });
        assert_eq!(s.signal.wakes(), 2, "focus is not the user");
        s.changed(LockState::Unlocked);
        s.input(&key("a", "a"));
        assert_eq!(s.signal.wakes(), 2, "unlocked");
    }

    /// Before a fault the renderer paints the lock; once the fallback
    /// shows it paints the content surface (only when it changed) and
    /// takes its keys, and nothing else.
    #[test]
    fn the_fallback_takes_the_content_surface_once_shown() {
        let mut s = LockScreen::default();
        let (content, other) = (SurfaceId(3), SurfaceId(4));
        s.attached(other, NodeId::new(1, 0), Some(NodeKind::Bar));
        s.attached(content, NodeId::new(2, 0), Some(NodeKind::Lock));
        assert_eq!(paint(&mut s, content), None, "the renderer paints the lock");
        assert!(!s.input(&key("a", "a")), "keys go to the Router");
        s.painted(content, &Damage::full(Size::new(40, 20)));
        assert!(s.drew);
        s.show("test");
        assert_eq!(s.wants_frame(content), Some(true));
        assert_eq!(s.wants_frame(other), None);
        assert_eq!(paint(&mut s, other), None);
        assert_eq!(
            paint(&mut s, content),
            Some(Damage::full(Size::new(40, 20)))
        );
        assert_eq!(paint(&mut s, content), Some(Damage::new()), "unchanged");
        assert!(s.input(&key("a", "a")));
        assert_eq!(s.wants_frame(content), Some(true), "a dot to draw");
        // Return with no channel to a checker: refused, never unlocked.
        assert!(s.input(&key("Return", "\r")));
        assert_eq!(
            s.fallback.as_ref().map(|f| f.field.state()),
            Some(FieldState::Failed)
        );
        // An unlock takes it away.
        s.changed(LockState::Unlocked);
        assert!(!s.fallback_shown());
        assert_eq!(paint(&mut s, content), None);
    }

    /// (lockmon) The fallback is one field painted on every content
    /// surface (each monitor's): a key from any of them types into it,
    /// and every one repaints; a content made later paints it too.
    #[test]
    fn the_fallback_is_one_field_on_every_content() {
        let mut s = LockScreen::default();
        let (a, b, c) = (SurfaceId(3), SurfaceId(4), SurfaceId(5));
        s.attached(a, NodeId::new(2, 0), Some(NodeKind::Lock));
        s.attached(b, NodeId::new(3, 0), Some(NodeKind::Lock));
        assert!(s.is_lock_surface(a) && s.is_lock_surface(b));
        s.show("test");
        for x in [a, b] {
            assert!(s.shown_on(x));
            assert!(paint(&mut s, x).is_some_and(|d| !d.is_empty()));
            assert_eq!(s.wants_frame(x), Some(false));
        }
        // A key on `b` (the event's surface is `a`'s in `key`).
        let on_b = match key("a", "a") {
            InputEvent::Key { key, .. } => InputEvent::Key { surface: b, key },
            e => e,
        };
        assert!(s.input(&on_b));
        assert!(s.input(&key("b", "b")));
        for x in [a, b] {
            assert_eq!(s.wants_frame(x), Some(true), "the dots on {x:?} too");
        }
        s.sync_contents(&[a, b, c]);
        assert!(s.shown_on(c));
        assert_eq!(s.wants_frame(c), Some(true));
        assert_eq!(s.first(), Some((a, NodeId::new(2, 0))));
        // Only `auth`'s field types: the fallback has one password.
        assert_eq!(
            s.fallback.as_ref().map(|f| f.field.chars()),
            Some(2),
            "one password from both monitors"
        );
    }

    /// (lockmon review) One monitor's instance fails when a fault is
    /// inside it (one inside no content yet waits for its content) or
    /// when it has not drawn `INSTANCE_FIRST_FRAME` after its first
    /// configure while another drew; the deadline starts at the
    /// configure, not at the attach, and never the last instance.
    #[test]
    fn one_monitors_instance_fails_by_its_faults_and_its_first_frame() {
        use strand_scene::{PropValue, SceneDiff};
        let font = std::fs::read(strand_text::test_font_path()).unwrap();
        let fonts = strand_text::FontConfig::isolated(vec![std::sync::Arc::new(font)]);
        let engine = strand_text::TextEngine::new(fonts);
        let mut r =
            strand_render::Renderer::new(strand_render::TextBackend::Inline(Box::new(engine)));
        let (la, lb, la_text, later) = (
            NodeId::new(1, 0),
            NodeId::new(2, 0),
            NodeId::new(3, 0),
            NodeId::new(9, 0),
        );
        let mut d = SceneDiff::default();
        d.create(la, NodeKind::Lock, None, u32::MAX);
        d.create(lb, NodeKind::Lock, None, u32::MAX);
        d.create(la_text, NodeKind::Text, Some(la), u32::MAX);
        d.set(la_text, Prop::Text, PropValue::Text("x".into()));
        assert!(r.apply(d).is_empty());
        let tree = r.tree();
        let mut s = LockScreen::default();
        let (a, b) = (SurfaceId(3), SurfaceId(4));
        s.attached(a, la, Some(NodeKind::Lock));
        s.attached(b, lb, Some(NodeKind::Lock));
        let now = Instant::now();
        // A fault inside `a`'s text: `a` fails; one in no content waits.
        let (bad, waiting) = failing(&s, tree, &[la_text, later], now);
        assert_eq!(bad.iter().map(|(n, _)| *n).collect::<Vec<_>>(), [la]);
        assert_eq!(waiting, [later]);
        // Both faulted: none here (the fallback's).
        let (bad, _) = failing(&s, tree, &[la, lb], now);
        assert!(bad.is_empty());
        // `a` drew, `b` not: not failed before its configure, nor before
        // the deadline after it.
        s.painted(a, &Damage::full(Size::new(4, 4)));
        let late = now + INSTANCE_FIRST_FRAME * 2;
        assert!(
            failing(&s, tree, &[], late).0.is_empty(),
            "never configured"
        );
        s.configured(b);
        let configured = s.configured_at[&b];
        assert!(
            failing(&s, tree, &[], configured + FIRST_FRAME)
                .0
                .is_empty()
        );
        let (bad, _) = failing(&s, tree, &[], configured + INSTANCE_FIRST_FRAME);
        assert_eq!(bad.iter().map(|(n, _)| *n).collect::<Vec<_>>(), [lb]);
    }

    /// The content made again on another output after its node left
    /// render's tree (the spec gone while locked: SIGTERM unmounting)
    /// is still the lock's content, because strand-surface says so: the
    /// fallback paints it and takes its keys.
    #[test]
    fn the_content_made_again_with_its_node_gone_keeps_the_fallback() {
        let mut s = LockScreen::default();
        let node = NodeId::new(2, 0);
        s.attached(SurfaceId(5), node, Some(NodeKind::Lock));
        s.sync_contents(&[SurfaceId(5)]);
        s.show("test");
        // Its output goes, then the spec: the node leaves the tree.
        s.detached(SurfaceId(5));
        s.sync_contents(&[]);
        assert!(!s.shown_on(SurfaceId(5)));
        s.attached(SurfaceId(3), node, None);
        // Another surface on a node the tree does not know is not it.
        s.attached(SurfaceId(4), NodeId::new(7, 0), None);
        s.sync_contents(&[SurfaceId(3)]);
        assert!(
            s.shown_on(SurfaceId(3)),
            "the new content shows the fallback"
        );
        assert!(!s.shown_on(SurfaceId(4)));
        assert_eq!(s.wants_frame(SurfaceId(3)), Some(true));
        assert!(paint(&mut s, SurfaceId(3)).is_some_and(|d| !d.is_empty()));
        assert!(s.input(&key("a", "a")), "its keys never reach the Router");
        assert_eq!(s.first(), Some((SurfaceId(3), node)));
        // strand-surface's answer wins over a guess made at attach time.
        s.sync_contents(&[]);
        assert_eq!(s.first(), None);
    }

    /// The lock asked for with no output, its `lock` unmounted before an
    /// output came (a reload while pending): strand-surface makes the
    /// content with the old node, which render's tree no longer knows and
    /// this lock session never attached. The content is still the
    /// surface strand-surface names, so the main loop shows the fallback
    /// ("no longer mounted") on it and its keys reach the fallback.
    #[test]
    fn the_first_content_on_a_node_already_gone_is_the_content() {
        let mut s = LockScreen::default();
        let node = NodeId::new(2, 0);
        s.attached(SurfaceId(3), node, None);
        assert_eq!(s.first(), None, "render's tree cannot tell");
        s.sync_contents(&[SurfaceId(3)]);
        assert_eq!(s.first(), Some((SurfaceId(3), node)));
        s.show("the lock is no longer mounted");
        assert!(s.shown_on(SurfaceId(3)));
        assert_eq!(s.wants_frame(SurfaceId(3)), Some(true));
        assert!(paint(&mut s, SurfaceId(3)).is_some_and(|d| !d.is_empty()));
        assert!(s.input(&key("a", "a")), "its keys never reach the Router");
        // A content surface with no attach seen falls back to the
        // fallback node: "locked with no `lock` open", never nothing.
        s.sync_contents(&[SurfaceId(9)]);
        assert_eq!(s.first(), Some((SurfaceId(9), LOCK_FALLBACK_NODE)));
    }

    /// The compositor ending a lock it held is a reason to show the
    /// fallback on the lock asked for next; a refusal is not, nor is
    /// `auth` failing while no lock is asked for or held.
    #[test]
    fn finished_after_locked_is_a_fault_and_a_refusal_is_not() {
        let mut s = LockScreen::default();
        s.changed(LockState::Finished);
        assert_eq!(s.pending, None, "refused: nothing to show it on");
        s.changed(LockState::Locked);
        s.changed(LockState::Finished);
        assert_eq!(s.pending.as_deref(), Some("the compositor ended the lock"));
        s.auth_failed("x".into(), 0);
        assert_eq!(
            s.pending.as_deref(),
            Some("the compositor ended the lock"),
            "the first reason stays"
        );
        s.changed(LockState::Unlocked);
        assert_eq!(s.pending, None);
        // `auth` failing with no lock: the main loop's next turn with no
        // lock drops it, so the next lock shows the config's content.
        s.auth_failed("the helper stopped".into(), 1);
        s.idle();
        assert_eq!(s.pending, None, "no fallback on the next, healthy lock");
        // (lock-int review) Ended as it played its way out: the session
        // may still be locked, so the lock asked for next shows it too.
        s.changed(LockState::Locked);
        s.changed(LockState::Unlocking);
        s.changed(LockState::Finished);
        assert_eq!(s.pending.as_deref(), Some("the compositor ended the lock"));
    }

    /// (lock-polish) A lock asked for again in the dispatch that unlocked
    /// the last one (`Guard::check` never saw none) starts its own
    /// first-frame deadline and heartbeat: the unlock's `reset` counts in
    /// `LockScreen::ended`, and the guard drops the old lock's `since`. A
    /// lock that goes on keeps its own.
    #[test]
    fn a_lock_asked_for_as_the_last_ended_is_a_new_lock_to_the_guard() {
        let start = Instant::now();
        let mut g = Guard {
            since: Some(start),
            ended: 0,
            seq: 1,
            waiting: Some((1, start)),
            next_beat: Some(start),
            stopping: false,
            marker: None,
            marked: false,
        };
        let mut s = LockScreen::default();
        g.follow_ended(s.ended);
        assert_eq!(g.since, Some(start), "the same lock keeps its start");
        assert!(g.waiting.is_some());
        s.changed(LockState::Locked);
        s.changed(LockState::Unlocked);
        g.follow_ended(s.ended);
        assert_eq!(g.since, None, "a new lock's deadline starts anew");
        assert_eq!((g.waiting, g.next_beat), (None, None));
        g.since = Some(start + FIRST_FRAME);
        g.follow_ended(s.ended);
        assert_eq!(g.since, Some(start + FIRST_FRAME));
    }

    /// A lock asked for while no output exists has no first-frame deadline
    /// until a content surface comes: its second runs from that content,
    /// however long the lock waited for an output, and a lock that drew has
    /// none (decisions.md audit-lock-no-output).
    #[test]
    fn the_first_frame_deadline_runs_from_the_first_content() {
        let asked = Instant::now();
        let mut s = LockScreen::default();
        s.content_seen(asked);
        s.content_seen(asked + FIRST_FRAME * 2);
        assert_eq!(s.first_frame_due(), None, "no output: nothing to draw on");
        let output = asked + FIRST_FRAME * 5;
        s.sync_contents(&[SurfaceId(3)]);
        s.content_seen(output);
        s.content_seen(output + FIRST_FRAME / 2);
        assert_eq!(s.first_frame_due(), Some(output + FIRST_FRAME));
        // The output goes before a frame and another comes much later:
        // its second is its own.
        s.sync_contents(&[]);
        s.content_seen(output + FIRST_FRAME / 2);
        assert_eq!(s.first_frame_due(), None, "no output again");
        let back = output + FIRST_FRAME * 9;
        s.sync_contents(&[SurfaceId(4)]);
        s.content_seen(back);
        assert_eq!(s.first_frame_due(), Some(back + FIRST_FRAME));
        s.drew = true;
        assert_eq!(s.first_frame_due(), None, "it drew");
        s.reset();
        assert_eq!(s.first_frame_due(), None, "a new lock starts anew");
    }

    /// The fallback's verdicts: only a success yields a token.
    #[test]
    fn only_a_success_yields_a_token() {
        let mut s = LockScreen::default();
        assert!(s.checked(0, Verdict::Denied { message: None }).is_none());
        s.show("test");
        assert!(s.checked(0, Verdict::Denied { message: None }).is_none());
        assert_eq!(
            s.fallback.as_ref().map(|f| f.field.state()),
            Some(FieldState::Failed)
        );
        assert!(s.checked(0, Verdict::Failed(AuthError::Timeout)).is_none());
    }

    /// (m4-audit) A verdict is tied to the lock session its check began
    /// in. A check still in flight when a lock ended (the fallback's or
    /// `auth`'s) answers into the next lock: its token unlocks nothing
    /// (`token` and `checked` take a token only from a current session),
    /// and its refusal or failure neither marks the new field failed
    /// (which would let a second password in while the new check runs)
    /// nor shows the fallback. The new session's own verdicts count.
    /// (A token cannot be made outside strand-auth's client, so the
    /// unlock path is checked through `current`, which both gate on.)
    #[test]
    fn a_verdict_from_an_ended_lock_is_dropped() {
        let mut s = LockScreen::default();
        s.changed(LockState::Locked);
        s.show("test");
        let first = s.generation();
        assert!(s.current(first, "test"));
        // The lock ends with that check in flight; a new one shows the
        // fallback at once, its own check running.
        s.changed(LockState::Unlocked);
        s.changed(LockState::Locked);
        s.show("test again");
        let field = |s: &LockScreen| s.fallback.as_ref().map(|f| f.field.state());
        let before = field(&s);
        assert!(!s.current(first, "test"), "the ended session's tag");
        assert!(
            s.checked(first, Verdict::Denied { message: None })
                .is_none()
        );
        assert!(
            s.checked(first, Verdict::Failed(AuthError::Timeout))
                .is_none()
        );
        assert_eq!(field(&s), before, "the new field is untouched");
        s.fallback = None;
        s.auth_failed("stale".into(), first);
        assert_eq!(s.pending, None, "auth's stale failure");
        // This session's own verdicts.
        let now = s.generation();
        assert!(s.current(now, "test"));
        s.auth_failed("now".into(), now);
        assert!(s.pending.is_some(), "auth's failure in this session");
        s.show("test again");
        assert!(s.checked(now, Verdict::Denied { message: None }).is_none());
        assert_eq!(field(&s), Some(FieldState::Failed));
    }

    /// (M6, m6-integration-w1) What PAM says during the fallback's own
    /// check shows below its field ("Place your finger on the fingerprint
    /// reader" while the reader waits), repainting it; a text from an
    /// ended lock session is dropped; a refusal shows PAM's last line of
    /// it, and none when it gave none.
    #[test]
    fn the_fallback_shows_what_pam_says() {
        let mut s = LockScreen::default();
        s.changed(LockState::Locked);
        s.show("test");
        // The session begins on the first sight of the lock.
        s.see(true);
        let now = s.generation();
        let shown = |s: &LockScreen| {
            s.fallback
                .as_ref()
                .map(|f| (f.field.message().to_string(), f.clean.is_empty()))
        };
        if let Some(f) = s.fallback.as_mut() {
            f.clean.insert(SurfaceId(3));
        }
        let finger = "Place your finger on the fingerprint reader";
        assert!(
            s.answer(LockMsg::Said(now, finger.to_string()), true)
                .is_none()
        );
        assert_eq!(shown(&s), Some((finger.to_string(), true)));
        assert!(
            s.answer(
                LockMsg::Checked(
                    now,
                    Verdict::Denied {
                        message: Some(format!("{finger}\nAuthentication failure\n")),
                    },
                ),
                true,
            )
            .is_none()
        );
        assert_eq!(
            shown(&s).map(|m| m.0),
            Some("Authentication failure".to_string())
        );
        s.checked(now, Verdict::Denied { message: None });
        assert_eq!(shown(&s).map(|m| m.0), Some(String::new()));
        // A text from a lock that has ended.
        s.changed(LockState::Unlocked);
        s.changed(LockState::Locked);
        s.show("again");
        s.said(now, finger);
        assert_eq!(shown(&s).map(|m| m.0), Some(String::new()));
    }

    /// (m4-audit) A check begun while no lock was active (an
    /// `auth.submit` from a popup) answers after a lock was asked for: its
    /// tag is not the new lock's, so its token releases nothing. The
    /// session begins on the first sight of the lock, whichever comes
    /// first: [`Guard::check`]'s turn (`see`), or the verdict itself
    /// arriving in the same dispatch that asked for the lock, before that
    /// turn ([`LockScreen::answer`] is the `LockMsg` handler's only path,
    /// and `Token` goes through the same `current` gate as `Checked`).
    #[test]
    fn a_verdict_from_before_a_lock_began_is_dropped() {
        // The verdict lands in the dispatch that asked for the lock: no
        // main-loop turn has seen the lock yet.
        let mut s = LockScreen::default();
        s.see(false);
        let unlocked = s.generation();
        s.changed(LockState::Locked);
        s.show("test");
        assert!(
            s.answer(
                LockMsg::Checked(unlocked, Verdict::Denied { message: None }),
                true
            )
            .is_none()
        );
        assert_ne!(
            s.fallback.as_ref().map(|f| f.field.state()),
            Some(FieldState::Failed),
            "the stale refusal leaves the field alone"
        );
        assert!(!s.current(unlocked, "test"), "a check from before the lock");
        let locked = s.generation();
        // The main loop's turn after it sees the lock: no second begin,
        // so the lock's own checks still count.
        s.see(true);
        assert_eq!(s.generation(), locked, "one session per lock");
        assert!(
            s.answer(
                LockMsg::Checked(locked, Verdict::Denied { message: None }),
                true
            )
            .is_none()
        );
        assert_eq!(
            s.fallback.as_ref().map(|f| f.field.state()),
            Some(FieldState::Failed),
            "the lock's own refusal counts"
        );
        // The turn sees the lock first: the same.
        let mut s = LockScreen::default();
        let unlocked = s.generation();
        s.see(true);
        assert!(!s.current(unlocked, "test"));
        let locked = s.generation();
        s.auth_failed("x".into(), locked);
        assert!(s.pending.is_some(), "the lock's own failure counts");
        // A lock refused (never `locked`, so no `reset`): the next lock
        // still begins its own session.
        s.see(false);
        let between = s.generation();
        assert_eq!(between, locked);
        s.see(true);
        assert!(!s.current(between, "test"), "the next lock is a new one");
    }

    /// The other outputs take the `lock`'s `bg`: a colour, a token, a
    /// gradient's first stop; black without one.
    #[test]
    fn the_lock_colour_is_the_lock_nodes_bg() {
        use strand_scene::{GradientStop, SceneDiff, TokenExpr, TokenTable};
        let blue = Color::new(0.125, 0.3125, 0.8125, 1.0);
        let red = Color::new(1.0, 0.0, 0.0, 1.0);
        let mut tree = strand_render::SceneTree::new();
        let ids: Vec<NodeId> = (1..=5).map(|i| NodeId::new(i, 0)).collect();
        let mut d = SceneDiff::new();
        for (i, id) in ids.iter().enumerate() {
            d.create(*id, NodeKind::Lock, None, i as u32);
        }
        let mut tokens = TokenTable::default();
        tokens.insert("lockbg", PropValue::Color(red));
        d.set_tokens(tokens, strand_scene::Transition::Instant);
        d.set(ids[0], Prop::Bg, PropValue::Color(blue))
            .set(
                ids[1],
                Prop::Bg,
                PropValue::Token(TokenExpr::path("lockbg")),
            )
            .set(
                ids[2],
                Prop::Bg,
                PropValue::Paint(Paint::Linear {
                    angle: 0.0,
                    stops: vec![
                        GradientStop {
                            offset: 0.0,
                            color: blue,
                        },
                        GradientStop {
                            offset: 1.0,
                            color: red,
                        },
                    ],
                }),
            );
        assert!(tree.apply(d).is_empty());
        assert_eq!(lock_color(&tree, ids[0]), blue);
        assert_eq!(lock_color(&tree, ids[1]), red, "a token");
        assert_eq!(lock_color(&tree, ids[2]), blue, "a gradient's first stop");
        assert_eq!(lock_color(&tree, ids[3]), Color::BLACK, "no bg");
        assert_eq!(lock_color(&tree, NodeId::new(9, 0)), Color::BLACK);
    }

    /// (review) A second strand on the display leaves the marker of the one
    /// that holds the lock.
    #[test]
    fn a_marker_is_anothers_while_the_strand_that_wrote_it_runs() {
        let at = std::env::temp_dir().join(format!("strand-marker-{}", std::process::id()));
        let says = |text: String| {
            std::fs::write(&at, text).unwrap();
            anothers(&at)
        };
        let own = std::process::id();
        assert!(!says(format!("locked {own}\n")), "its own");
        assert!(!says("locked\n".into()), "0.1.0's, with no pid");
        assert!(!says("locked 1\n".into()), "a pid another program has now");
        // The same program again, waiting on its input.
        let mut other = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "run::lock::tests::waits_on_its_input",
                "--ignored",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // A program just started is not yet to be read as itself.
        let until = Instant::now() + Duration::from_secs(10);
        let mut another = says(format!("locked {}\n", other.id()));
        while !another && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
            another = anothers(&at);
        }
        other.kill().unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while anothers(&at) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let waited_for = anothers(&at);
        other.wait().unwrap();
        assert!(another, "it runs");
        assert!(!waited_for, "it has ended, and nobody has waited for it");
        assert!(!anothers(&at), "it has ended");
        let _ = std::fs::remove_file(at);
    }

    /// The other strand of the test above.
    #[test]
    #[ignore = "run by a_marker_is_anothers_while_the_strand_that_wrote_it_runs"]
    fn waits_on_its_input() {
        let _ = std::io::stdin().read_line(&mut String::new());
    }

    /// The marker follows the lock: written once a lock is asked for
    /// (before `locked`: a strand dying then comes back to the lock;
    /// m4-audit), kept while a lock is asked for or held (a restart's
    /// lock not granted yet, the lock asked for again after `finished`),
    /// removed once there is none, whether the last one was unlocked or
    /// refused.
    #[test]
    fn the_restart_marker_goes_once_no_lock_is_asked_for_or_held() {
        use Whose::{Anothers, Nobodys, Own};
        assert_eq!(marker_step(true, Nobodys), Some(Marker::Write), "asked for");
        assert_eq!(marker_step(true, Own), None, "pending or locked");
        // Unlocked, or that lock refused: gone.
        assert_eq!(marker_step(false, Own), Some(Marker::Remove));
        assert_eq!(marker_step(false, Nobodys), Some(Marker::Remove));
        // Never a running strand's.
        assert_eq!(marker_step(true, Anothers), None);
        assert_eq!(marker_step(false, Anothers), None);
    }

    #[test]
    fn a_fault_is_inside_the_lock_only_under_its_node() {
        use strand_scene::{NodeKind, SceneDiff};
        let mut tree = strand_render::SceneTree::new();
        let (lock, text, bar) = (NodeId::new(1, 0), NodeId::new(2, 0), NodeId::new(3, 0));
        let mut d = SceneDiff::new();
        d.create(lock, NodeKind::Lock, None, 0)
            .create(text, NodeKind::Text, Some(lock), 0)
            .create(bar, NodeKind::Bar, None, 1);
        assert!(tree.apply(d).is_empty());
        assert!(inside(&tree, text, lock));
        assert!(inside(&tree, lock, lock));
        assert!(!inside(&tree, bar, lock));
        assert!(!inside(&tree, NodeId::new(9, 0), lock));
        // (lockmon) What fails one monitor's instance: a fault under its
        // node, or its node gone; a fault elsewhere does not.
        assert_eq!(instance_fault(&tree, lock, &[bar]), None);
        assert_eq!(
            instance_fault(&tree, lock, &[bar, text]).as_deref(),
            Some("a runtime fault froze the lock")
        );
        assert_eq!(
            instance_fault(&tree, NodeId::new(9, 0), &[]).as_deref(),
            Some("the lock is no longer mounted")
        );
    }

    /// (public-release review) A check that panics is a refusal, never
    /// silence: the fallback field gets a verdict and takes keys again.
    #[test]
    fn a_check_that_panics_is_a_refusal() {
        let (v, panicked) = guarded(|| panic!("a fault in the check"));
        assert!(panicked && matches!(v, Verdict::Failed(AuthError::Spawn(_))));
        let (v, panicked) = guarded(|| Verdict::Denied { message: None });
        assert!(!panicked && matches!(v, Verdict::Denied { .. }));
    }

    /// A password input's value, from logic's diff or the `Router`'s
    /// write, is redacted; another input's is not; a removed input's
    /// value is forgotten.
    #[test]
    fn password_values_are_redacted() {
        let (pw, plain) = (NodeId::new(1, 0), NodeId::new(2, 0));
        let mut secrets = Secrets::default();
        let mut d = SceneDiff::new();
        d.create(pw, NodeKind::Input, None, 0)
            .create(plain, NodeKind::Input, None, 1)
            .set(pw, Prop::Text, PropValue::Text("hunter-two".into()))
            .set(pw, Prop::InputType, PropValue::Keyword("password".into()))
            .set(plain, Prop::Text, PropValue::Text("visible".into()));
        secrets.see_diff(&d);
        assert_eq!(
            secrets.redact("`hunter-two` is not a valid time pattern; visible"),
            "`<redacted>` is not a valid time pattern; visible"
        );
        // Replaced by a value it does not start: the old one is kept.
        secrets.see_write(pw, Prop::Text, &PropValue::Text("s3cret".into()));
        assert_eq!(
            secrets.redact("a s3cret, hunter-two"),
            "a <redacted>, <redacted>"
        );
        // Emptied (submitted): still redacted, in a copy elsewhere.
        secrets.see_write(pw, Prop::Text, &PropValue::Text(String::new()));
        assert_eq!(secrets.redact("s3cret"), "<redacted>");
        secrets.see_write(pw, Prop::Text, &PropValue::Text("again".into()));
        let mut d = SceneDiff::new();
        d.push(SceneOp::Remove {
            id: pw,
            window: false,
        });
        secrets.see_diff(&d);
        assert_eq!(secrets.redact("again"), "<redacted>", "removed, kept");
        assert!(matches!(secrets.redact("x"), std::borrow::Cow::Borrowed(_)));
        assert_eq!(secrets.redact("visible"), "visible");
    }

    /// (public-release review) A password input switched to plain text
    /// (a "show password" switch) is a password still: a fault that
    /// carries its value stays redacted, typed before the switch or after
    /// it, and after the field is hidden again.
    #[test]
    fn a_password_shown_in_clear_is_still_redacted() {
        let pw = NodeId::new(1, 0);
        let mut secrets = Secrets::default();
        let mut d = SceneDiff::new();
        d.create(pw, NodeKind::Input, None, 0).set(
            pw,
            Prop::InputType,
            PropValue::Keyword("password".into()),
        );
        secrets.see_diff(&d);
        secrets.see_write(pw, Prop::Text, &PropValue::Text("hunter-two".into()));
        let mut d = SceneDiff::new();
        d.set(pw, Prop::InputType, PropValue::Keyword("text".into()));
        secrets.see_diff(&d);
        assert_eq!(
            secrets.redact("no `hunter-two` here"),
            "no `<redacted>` here"
        );
        secrets.see_write(pw, Prop::Text, &PropValue::Text("typed-in-clear".into()));
        assert_eq!(secrets.redact("typed-in-clear"), REDACTED);
        assert_eq!(
            secrets.redact_error(&strand_core::Error::failed("x")),
            REDACTED,
            "still mounted, so what a fault carries may be the password"
        );
        let mut d = SceneDiff::new();
        d.set(pw, Prop::InputType, PropValue::Keyword("password".into()));
        secrets.see_diff(&d);
        assert_eq!(secrets.redact("typed-in-clear"), REDACTED);
    }

    /// A password input nested in a container gets no `Remove` of its own
    /// when the container goes: pruned by what the instance still mounts,
    /// it is forgotten, a fault is no longer redacted whole, and its value
    /// is kept as a removed input's is (decisions.md audit-nested-password).
    #[test]
    fn a_nested_password_input_is_forgotten_with_its_container() {
        let (col, pw) = (NodeId::new(1, 0), NodeId::new(2, 0));
        let mut secrets = Secrets::default();
        let mut d = SceneDiff::new();
        d.create(col, NodeKind::Col, None, 0)
            .create(pw, NodeKind::Input, Some(col), 0)
            .set(pw, Prop::InputType, PropValue::Keyword("password".into()));
        secrets.see_diff(&d);
        secrets.prune(|id| id == col || id == pw);
        secrets.see_write(pw, Prop::Text, &PropValue::Text("hunter-two".into()));
        assert_eq!(
            secrets.redact_error(&strand_core::Error::failed("x")),
            REDACTED
        );
        let mut d = SceneDiff::new();
        d.push(SceneOp::Remove {
            id: col,
            window: false,
        });
        secrets.see_diff(&d);
        secrets.prune(|_| false);
        assert_eq!(secrets.redact_error(&strand_core::Error::failed("x")), "x");
        assert_eq!(secrets.redact("hunter-two"), REDACTED, "removed, kept");
    }

    /// A kept cell's value and its notice line never show a password: a
    /// reload after the unlock that changes the default of a state still
    /// holding the accepted password would print it in the `reload`
    /// event, the `notices` event, the log and the overlay.
    #[test]
    fn a_kept_password_is_redacted_in_kept_cells_and_notices() {
        use strand_compiler::reconcile::KeptCell;
        let pw = NodeId::new(1, 0);
        let mut secrets = Secrets::default();
        let mut d = SceneDiff::new();
        d.create(pw, NodeKind::Input, None, 0)
            .set(pw, Prop::Text, PropValue::Text("hunter-two".into()))
            .set(pw, Prop::InputType, PropValue::Keyword("password".into()));
        secrets.see_diff(&d);
        // Unlocked: the lock and its input unmount, the state keeps it.
        let mut d = SceneDiff::new();
        d.push(SceneOp::Remove {
            id: pw,
            window: false,
        });
        secrets.see_diff(&d);
        let kept = [
            KeptCell {
                path: "lock.secret".into(),
                shown: "\"hunter-two\"".into(),
            },
            KeptCell {
                path: "bar.n".into(),
                shown: "3".into(),
            },
        ];
        let out = secrets.redact_kept(&kept);
        assert_eq!(out[0].path, "lock.secret");
        assert_eq!(out[0].shown, "\"<redacted>\"");
        assert_eq!(out[1].shown, "3");
        let notices = secrets.redact_lines(&[kept[0].notice(), kept[1].notice()]);
        assert!(!notices[0].contains("hunter"), "{notices:?}");
        assert_eq!(notices[1], kept[1].notice());
        let json = super::super::shell::kept_json(&out).to_string();
        assert!(!json.contains("hunter"), "{json}");
    }

    /// While a password input is mounted, an error that can carry values
    /// is redacted whole, so a transformed or copied password (upper
    /// case, a slice, an escaped quote, another state's copy after the
    /// field emptied) never prints; errors made of ids and names keep
    /// their text, and with no password input mounted only current
    /// values are replaced.
    #[test]
    fn a_fault_that_can_carry_values_is_redacted_whole_while_a_password_is_mounted() {
        use strand_core::Error;
        let pw = NodeId::new(1, 0);
        let fault = |msg: &str| strand_compiler::instantiate::RuntimeError {
            what: "text.text".into(),
            error: Error::failed(msg),
            file: None,
            span: None,
            node: None,
            component: None,
            scope: None,
            handler: false,
            source: None,
        };
        let mut secrets = Secrets::default();
        // No password input: the message stays.
        assert_eq!(
            secrets.redact_fault(&fault("`HUNTER` is not a valid time pattern")),
            "text.text: `HUNTER` is not a valid time pattern"
        );
        let mut d = SceneDiff::new();
        d.create(pw, NodeKind::Input, None, 0)
            .set(pw, Prop::InputType, PropValue::Keyword("password".into()))
            .set(pw, Prop::Text, PropValue::Text("hunter\"q".into()));
        secrets.see_diff(&d);
        for leaked in [
            "`HUNTER\"Q` is not a valid time pattern",
            "`hunt` is not a valid time pattern",
            "\"hunter\\\"q\" is not a number",
        ] {
            assert_eq!(
                secrets.redact_fault(&fault(leaked)),
                "text.text: <redacted>",
                "{leaked}"
            );
        }
        // Emptied on submit, a copy elsewhere faults: still redacted.
        secrets.see_write(pw, Prop::Text, &PropValue::Text(String::new()));
        assert_eq!(
            secrets.redact_fault(&fault("`hunter\"q` is not a valid time pattern")),
            "text.text: <redacted>"
        );
        // Ids and names only: kept.
        assert_eq!(
            secrets.redact_error(&Error::Cancelled),
            Error::Cancelled.to_string()
        );
        // The input gone: messages print again.
        let mut d = SceneDiff::new();
        d.push(SceneOp::Remove {
            id: pw,
            window: false,
        });
        secrets.see_diff(&d);
        assert_eq!(secrets.redact_error(&Error::failed("x")), "x");
        // ... except a fragment of the password, its case changed.
        assert_eq!(
            secrets.redact_error(&Error::failed("`HUNT` is not a valid time pattern")),
            "<redacted>"
        );
    }

    /// (M4) A fault message holding a fragment of a password, any time
    /// after it was typed, is never logged: four bytes of it in any case,
    /// a short password whole; typing on does not fill the memory with
    /// prefixes, and only the newest values are kept.
    #[test]
    fn a_password_fragment_is_never_logged() {
        let pw = NodeId::new(1, 0);
        let mut secrets = Secrets::default();
        let mut d = SceneDiff::new();
        d.create(pw, NodeKind::Input, None, 0).set(
            pw,
            Prop::InputType,
            PropValue::Keyword("password".into()),
        );
        secrets.see_diff(&d);
        for typed in ["c", "co", "cor", "corr", "correct-horse"] {
            secrets.see_write(pw, Prop::Text, &PropValue::Text(typed.into()));
        }
        assert!(secrets.remembered.is_empty(), "typing on keeps nothing");
        // Submitted: the field empties, the lock goes away.
        secrets.see_write(pw, Prop::Text, &PropValue::Text(String::new()));
        let mut d = SceneDiff::new();
        d.push(SceneOp::Remove {
            id: pw,
            window: false,
        });
        secrets.see_diff(&d);
        assert_eq!(secrets.remembered.len(), 1);
        for leaked in [
            "`HORSE` is not a valid time pattern",
            "index 3 out of range for \"t-ho\"",
            "no key `rect` in the map",
            "correct-horse",
        ] {
            assert_eq!(secrets.redact(leaked), REDACTED, "{leaked}");
        }
        for fine in [
            "`HH:mm` is not a valid time pattern",
            "cor is fine",
            "hosting",
        ] {
            assert_eq!(secrets.redact(fine), fine);
        }
        // A value under four bytes (a typo, a short password) is
        // neither matched nor remembered: one letter typed and cleared
        // does not blank every message holding it.
        let mut d = SceneDiff::new();
        d.create(pw, NodeKind::Input, None, 0)
            .set(pw, Prop::InputType, PropValue::Keyword("password".into()))
            .set(pw, Prop::Text, PropValue::Text("q1z".into()));
        secrets.see_diff(&d);
        assert_eq!(secrets.redact("got q1z"), "got q1z");
        for v in ["x", "", "a", "", "q1z", ""] {
            secrets.see_write(pw, Prop::Text, &PropValue::Text(v.into()));
        }
        assert_eq!(secrets.remembered.len(), 1, "only correct-horse");
        for fine in ["a fault about x and a", "got Q1Z"] {
            assert_eq!(secrets.redact(fine), fine);
        }
        // Escaped quotes and backslashes (Debug, JSON) and a non-ASCII
        // password's case-changed copy are still found.
        for (v, leaked) in [
            (
                "a\"b\"c\"d",
                "index 9 out of range for \"a\\\"b\\\"c\\\"d\"",
            ),
            ("x\\y\\z\\w", "{\"t\":\"x\\\\y\\\\z\\\\w\"}"),
            ("ébène-été", "`ÉBÈNE-ÉTÉ` is not a valid time pattern"),
            ("tab\tbed", "no key \"tab\\tbed\""),
            (
                "é\u{1}é\u{1}é",
                "\"é\\u{1}é\\u{1}é\" / \"\\u00e9\\u0001\\u00e9\\u0001\"",
            ),
        ] {
            secrets.see_write(pw, Prop::Text, &PropValue::Text(v.into()));
            secrets.see_write(pw, Prop::Text, &PropValue::Text(String::new()));
            assert_eq!(secrets.redact(leaked), REDACTED, "{v}: {leaked}");
        }
        // A backspace keeps the longer value until a value holding it
        // replaces it; only the newest four values are kept.
        for v in [
            "abcd", "abc", "", "w0rd-one", "", "w0rd-two", "", "w0rd-3", "", "w0rd-4", "",
        ] {
            secrets.see_write(pw, Prop::Text, &PropValue::Text(v.into()));
        }
        assert_eq!(secrets.remembered.len(), REMEMBERED);
        assert_eq!(
            secrets.redact("correct-horse"),
            "correct-horse",
            "forgotten"
        );
        assert_eq!(secrets.redact("W0RD-4"), REDACTED);
    }

    /// The host passes the compositor's reports to logic as the
    /// compiler's `SessionLock`.
    #[test]
    fn the_host_forwards_lock_reports_to_logic() {
        let font = std::fs::read(strand_text::test_font_path()).unwrap();
        let engine = strand_text::TextEngine::new(strand_text::FontConfig::isolated(vec![
            std::sync::Arc::new(font),
        ]));
        let renderer = Renderer::new(TextBackend::Inline(Box::new(engine)));
        let (tx, rx) = calloop::channel::channel();
        let mut el = calloop::EventLoop::<Vec<ToLogic>>::try_new().unwrap();
        el.handle()
            .insert_source(rx, |e, _, out: &mut Vec<ToLogic>| {
                if let Event::Msg(m) = e {
                    out.push(m);
                }
            })
            .unwrap();
        let mut host = Host::new(renderer, false).forwarding(tx);
        for s in [LockState::Locked, LockState::Finished, LockState::Unlocked] {
            host.lock_changed(s);
        }
        let mut out = Vec::new();
        el.dispatch(Some(Duration::ZERO), &mut out).unwrap();
        assert_eq!(
            out,
            [
                ToLogic::LockState(SessionLock::Locked),
                ToLogic::LockState(SessionLock::Finished),
                ToLogic::LockState(SessionLock::Unlocked),
            ]
        );
    }
}
