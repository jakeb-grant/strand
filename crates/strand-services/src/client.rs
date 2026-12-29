//! The logic thread's side: [`Services`] (the registry and its threads)
//! and one [`Client`] per service.
//!
//! **Lifecycle** (design.md, "System services"): a service starts on its
//! first reader ([`Client::acquire`]), is reference-counted, and stops
//! [`STOP_GRACE`] (5 s) after its last reader leaves or goes invisible
//! ([`Client::release`]; a core timer on the logic clock). Acquiring it
//! again inside the grace cancels the stop: the running service carries
//! on, nothing restarts. The service sees [`Cx::visible`] turn false at
//! once on the last release (streams stop then, not 5 s later) and true
//! again on the next acquire. Readers of a `#[store(stream)]` field are
//! counted per field too ([`Client::acquire_field`]): the service sees
//! [`Cx::watched`] for that field, so a Wi-Fi scan runs only while a
//! visible reader reads the access points, not while a bar shows the
//! SSID.
//!
//! A body that ends with an error while readers still hold it is started
//! again on a core timer, backing off from 1 s to [`RETRY_MAX`] (reset
//! only after a run stayed up [`RETRY_MAX`]: a body that fails right
//! after saying it is ready still backs off); [`Client::running`] is
//! false meanwhile. A write, action or async call reaching a stopped
//! service starts it for that one operation (a reader for a moment: it
//! stops 5 s later).
//!
//! **Echoes**: a write the service has not answered when its run ends
//! (the body failed on it, or the 5 s stop came first) never will be: the
//! cells forget their pending writes then ([`Cells::forget_echoes`]), so
//! a later report equal to a lost write is an outside change, not its
//! echo.
//!
//! **Threads**: services marked shared run on one tokio current-thread
//! runtime thread (`strand-services`), started lazily with the first of
//! them; a service that needs a thread of its own gets one per run.
//!
//! **Patches** arrive on a channel per run; [`Services::pump`] applies
//! every waiting envelope (one envelope per update, so one update is one
//! tick) and is called by the host loop before each step. The host's
//! waker (given to [`Services::new`]) is called after every envelope, so
//! an idle shell sleeps until a service has something.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use strand_core::{ActionCtx, Error, NodeId, Runtime, Scope, Signal, Timer, VecDiff};
use tokio::sync::{mpsc, oneshot};

use crate::bus::Buses;
use crate::cx::{Cx, Envelope, Msg, Notify, Out, Reply, Wake, Write};
use crate::data::{Data, Step, record_field};
use crate::service::{CallSig, FromCall, Service, Start};
use crate::store::{Applied, Cells, EventInfo, FieldInfo, How, Patch, Target};

/// How long a service keeps running after its last reader left.
pub const STOP_GRACE: Duration = Duration::from_secs(5);

/// The longest wait before a failed body is started again.
pub const RETRY_MAX: Duration = Duration::from_secs(30);

/// How long [`Services::shutdown`] waits for services on threads of
/// their own to return.
pub const JOIN_LIMIT: Duration = Duration::from_secs(2);

/// How long the shared runtime thread, ending, waits for what dropped
/// bodies left to finish ([`finalize`]: a notification server's closing
/// signals).
pub const FINALIZE_LIMIT: Duration = Duration::from_millis(500);

thread_local! {
    /// The refusals [`catch_refusals`] is collecting on this thread
    /// (`None`: outside it).
    static CAUGHT: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// Run `f` on the logic thread and return, with its result, every action
/// [`DynService::action`] could not hand to a run inside it (its body
/// failed and backs off, its bus is missing), each as `` `name`: why ``.
/// A handler hears such an action as the service's failure event and
/// never as an error (spec.md 12); a caller outside the program (`strand
/// call`, its D-Bus front end) is answered with the refusal instead of
/// "ok" (m6-owner-fixes, review of the integration). Nested calls each
/// see only their own refusals.
pub fn catch_refusals<R>(f: impl FnOnce() -> R) -> (R, Vec<String>) {
    let outer = CAUGHT.with(|c| c.replace(Some(Vec::new())));
    let r = f();
    let caught = CAUGHT.with(|c| c.replace(outer)).unwrap_or_default();
    (r, caught)
}

thread_local! {
    /// What dropped bodies left to finish on this thread's runtime
    /// ([`finalize`]).
    static FINALIZERS: std::cell::RefCell<Vec<tokio::task::JoinHandle<()>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Finish `f` after its body is gone (a drop guard's last words: the
/// notification server's `NotificationClosed` signals). It runs on the
/// current runtime; when that is the shared thread's and the thread ends
/// ([`crate::Services::shutdown`], the registry dropped), it is given up
/// to [`FINALIZE_LIMIT`] before the runtime goes. Without a runtime it is
/// dropped.
pub(crate) fn finalize(f: impl Future<Output = ()> + Send + 'static) {
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let handle = rt.spawn(f);
    let _ = FINALIZERS.try_with(|v| {
        let mut v = v.borrow_mut();
        v.retain(|h| !h.is_finished());
        v.push(handle);
    });
}

/// Wait (at most [`FINALIZE_LIMIT`]) for this thread's finalizers.
fn run_finalizers(rt: &tokio::runtime::Runtime) {
    let pending = FINALIZERS
        .try_with(|v| std::mem::take(&mut *v.borrow_mut()))
        .unwrap_or_default();
    if pending.iter().all(|h| h.is_finished()) {
        return;
    }
    rt.block_on(async {
        let all = async {
            for h in pending {
                let _ = h.await;
            }
        };
        let _ = tokio::time::timeout(FINALIZE_LIMIT, all).await;
    });
}

thread_local! {
    /// Bodies running on this shared runtime thread: when the last ends,
    /// the bus connections they shared are dropped.
    static SHARED_BODIES: Cell<usize> = const { Cell::new(0) };
}

/// One body counted in [`SHARED_BODIES`] while it lives: dropped when the
/// body returns, is stopped, or panics (its task is dropped then too).
struct SharedBody;

impl SharedBody {
    fn enter() -> SharedBody {
        let _ = SHARED_BODIES.try_with(|n| n.set(n.get() + 1));
        SharedBody
    }
}

impl Drop for SharedBody {
    fn drop(&mut self) {
        // The last body gone: its connections go too (a dead bus is
        // connected afresh next time).
        let last = SHARED_BODIES
            .try_with(|n| {
                n.set(n.get().saturating_sub(1));
                n.get() == 0
            })
            .unwrap_or(false);
        if last {
            crate::bus::forget();
        }
    }
}

/// A job for the shared runtime thread: builds a future there.
type Job = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()>>> + Send>;

/// How long a thread of the runtime's blocking pool (`spawn_blocking`:
/// desktop entries, tray icons, notification images, file reads) waits
/// for more work before it ends. Tokio's default (10 s) ended a boot's
/// blocking threads 10 s into an idle shell, each a wakeup with nothing
/// changing; this ends them inside the burst's own settling (as the
/// allocator's trim, `strand run`'s `TRIM_AFTER`).
pub const BLOCKING_KEEP_ALIVE: Duration = Duration::from_millis(500);

/// The services' thread ended by a panic of its own.
static LOST: AtomicBool = AtomicBool::new(false);

/// The services' thread could not be started, at the last try.
static UNSTARTED: AtomicBool = AtomicBool::new(false);

/// (final-review) Whether the thread the services share is gone though the
/// shell did not end it, or never started. A service's own panic ends that service alone; with
/// the thread, nothing answers any more, the password check included (the
/// lock's guard asks, and shows its fallback).
pub fn services_lost() -> bool {
    LOST.load(Ordering::Acquire) || UNSTARTED.load(Ordering::Acquire)
}

/// The shared tokio current-thread runtime and its thread.
struct Shared {
    jobs: Option<mpsc::UnboundedSender<Job>>,
    thread: Option<JoinHandle<()>>,
}

impl Shared {
    fn start() -> std::io::Result<Shared> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .thread_keep_alive(BLOCKING_KEEP_ALIVE)
            .build()?;
        let (tx, mut rx) = mpsc::unbounded_channel::<Job>();
        let thread = std::thread::Builder::new()
            .name("strand-services".into())
            .spawn(move || {
                // Set unless this ends as it should.
                struct Lost;
                impl Drop for Lost {
                    fn drop(&mut self) {
                        LOST.store(true, Ordering::Release);
                    }
                }
                let lost = Lost;
                // Inside the runtime to the end, and declared before the
                // set: the services' futures and the connections they
                // shared spawn their cleanup as they are dropped, also
                // when a panic drops them. Outside, that is a second
                // panic, which ends the shell.
                let handle = rt.handle().clone();
                let _inside = handle.enter();
                let local = tokio::task::LocalSet::new();
                local.block_on(&rt, async move {
                    while let Some(job) = rx.recv().await {
                        tokio::task::spawn_local(job());
                    }
                });
                // The services' futures go with the set, then the
                // connections they shared.
                drop(local);
                // What the dropped bodies left to say (a notification
                // server's closing signals) goes out first, bounded.
                run_finalizers(&rt);
                crate::bus::forget();
                // Blocking work still running (an art fetch, a `statvfs`
                // on a hung disk) is waited for, bounded, then left: a
                // plain drop would wait for it however long it takes.
                rt.shutdown_timeout(JOIN_LIMIT);
                std::mem::forget(lost);
            })?;
        Ok(Shared {
            jobs: Some(tx),
            thread: Some(thread),
        })
    }

    fn spawn(&self, job: Job) -> bool {
        self.jobs.as_ref().is_some_and(|j| j.send(job).is_ok())
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(t) = self.thread.take() {
            // Its finalizers, then its blocking work, each bounded; one
            // that overruns anyway (a future's drop that hangs) is left.
            let deadline =
                Instant::now() + FINALIZE_LIMIT + JOIN_LIMIT + Duration::from_millis(500);
            while !t.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
            if t.is_finished() {
                let _ = t.join();
            } else {
                log::warn!("the services' runtime did not end in time; left running");
            }
        }
    }
}

/// (report) One patch [`Services::pump`] applied, as the tap
/// ([`Services::tap`]) hears it (docs/architecture.md, "Glitch
/// reports").
#[derive(Debug)]
pub struct TapEvent<'a> {
    /// The service's instance name (`audio`, a no-code service's `ppd`).
    pub service: &'a str,
    pub change: Change<'a>,
}

/// (report) What a tapped patch changed.
#[derive(Debug)]
pub enum Change<'a> {
    /// A plain field took `new` (it held `old`). `initial`: a boot value.
    /// (services) `local`: the config's own write made it, applied at
    /// once before the service answers (its echo is never told).
    Field {
        field: &'static str,
        old: &'a Data,
        new: &'a Data,
        initial: bool,
        local: bool,
    },
    /// A keyed field changed by `diffs`; `removed` holds the items those
    /// diffs removed or replaced, in the order they went. (services)
    /// `local`: the config's write of one item (`s.volume = 0.5` for `s`
    /// in the list), applied at once.
    Keyed {
        field: &'static str,
        diffs: &'a [VecDiff<Data, Data>],
        removed: &'a [Data],
        initial: bool,
        local: bool,
    },
    /// An event fired.
    Event {
        event: &'static str,
        args: &'a [Data],
    },
}

/// (report) The callback [`Services::tap`] installs.
pub type Tap = Box<dyn FnMut(&TapEvent<'_>)>;

/// (report) A service's state as a glitch report keeps it
/// ([`Services::snapshot`]).
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceSnapshot {
    /// Its instance name.
    pub name: String,
    /// A run is up (started, its body not ended).
    pub running: bool,
    /// Every field by its schema name, a keyed list as a [`Data::List`]
    /// of its items.
    pub fields: Vec<(&'static str, Data)>,
}

/// What the registry asks of every client.
trait Member {
    fn name(&self) -> &str;
    /// (report) Its state now, untracked ([`Services::snapshot`]).
    fn snapshot(&self, rt: &Runtime) -> ServiceSnapshot;
    fn pump(&self, rt: &Runtime) -> bool;
    /// Running and not ready yet.
    fn waiting(&self) -> bool;
    fn stop_now(&self);
    /// The thread of its last run on a thread of its own, if any.
    fn take_thread(&self) -> Option<JoinHandle<()>>;
    /// (M5) Its key in [`Registry::bounced`].
    fn id(&self) -> u64;
    /// (M5) A run up to take a handed-back action ([`ClientInner::with_run`]:
    /// started for it if need be).
    fn ready_run(&self, rt: &Runtime) -> Result<(), Error>;
    /// (M5) Sends a handed-back message to the run in place; gives it
    /// back when that run cannot take it (stopped, or its body ended and
    /// its `Ended` is not in yet).
    fn send_back(&self, msg: BouncedMsg) -> Result<(), BouncedMsg>;
    /// Wakes its run (a service on a thread of its own) for messages sent.
    fn poke_run(&self);
}

/// A handed-back message: a service's `(Msg<S>, token)`, type-erased so
/// one queue holds every service's.
type BouncedMsg = Box<dyn std::any::Any + Send>;

/// (M5) An action held for its xdg-activation token that was handed back
/// to the logic thread, for the member keyed `member`.
struct Bounce {
    member: u64,
    msg: BouncedMsg,
}

/// [`Registry::bounced`]: one queue for every service, in the order the
/// actions were handed back.
type Bounced = Arc<Mutex<std::collections::VecDeque<Bounce>>>;

struct Registry {
    buses: Buses,
    wake: Arc<Wake>,
    shared: RefCell<Option<Shared>>,
    members: RefCell<Vec<Rc<dyn Member>>>,
    anchor: Scope,
    /// Why services failed, not yet taken by the host.
    diagnostics: RefCell<Vec<ServiceDiagnostic>>,
    /// (M5) Actions held behind an xdg-activation token wait.
    order: crate::activation::Order,
    /// (M5) Actions that waited behind a token and found the run they
    /// were meant for gone (it ended or was stopped meanwhile), every
    /// service's in one queue in the order they were handed back:
    /// [`Services::pump`] sends them on ([`Registry::redeliver`]). While
    /// it holds anything, every action (any service's, held or sent now)
    /// joins it at the back, so none overtakes one handed back.
    bounced: Bounced,
    /// The next member's key ([`Member::id`]).
    next_id: Cell<u64>,
    /// (report) Told of every patch applied ([`Services::tap`]).
    tap: RefCell<Option<Tap>>,
    /// (report) Reads made for the tap: the values a patch replaced
    /// (none while no tap is installed).
    tap_reads: Cell<u64>,
}

impl Registry {
    /// (report) Whether a tap is installed: only then are old values
    /// read before a patch.
    fn tapped(&self) -> bool {
        self.tap.borrow().is_some()
    }

    /// (report) Tells the tap of `change`, if one is installed and not
    /// already running (a tap never reenters itself).
    fn tell(&self, service: &str, change: Change<'_>) {
        if let Ok(mut tap) = self.tap.try_borrow_mut()
            && let Some(tap) = tap.as_mut()
        {
            tap(&TapEvent { service, change });
        }
    }
}

/// A service's run failed (its body returned an error, or panicked), or
/// its body raised something the user must act on ([`Cx::notice`]:
/// another notification server owns the name). One per distinct message:
/// a body failing the same way on every retry is reported once, until a
/// run stays up [`RETRY_MAX`] or ends cleanly. `strand run` logs each,
/// sends each to `strand watch`, and shows notices on the overlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceDiagnostic {
    /// The service: a builtin's name (`notifications`), a no-code
    /// service's declared name (`ppd`).
    pub service: String,
    /// Why (`another notification server, `mako` (pid 4242), owns …`).
    pub message: String,
    /// The user must act on it ([`Cx::notice`]); else a failure the
    /// service retries (a daemon or bus that cannot be reached).
    pub notice: bool,
    /// The notice `message` no longer holds: a later run became ready
    /// without raising it (the other notification server stopped and the
    /// name was taken over), or the service stopped cleanly. The host
    /// takes the notice's rows away.
    pub resolved: bool,
    /// (build-ready review) It holds until a resolved diagnostic for it
    /// says otherwise (a failed run, a failing poll, a notice, a field
    /// that does not convert), so a host keeps it for whoever asks later
    /// (`strand watch`); false for a one-off event's warning
    /// ([`Cx::warn`]: a copied image not kept), which is told once.
    pub standing: bool,
}

impl fmt::Display for ServiceDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.resolved {
            write!(f, "service `{}`: resolved: {}", self.service, self.message)
        } else {
            write!(f, "service `{}`: {}", self.service, self.message)
        }
    }
}

impl Registry {
    fn shared_spawn(&self, job: Job) -> bool {
        let mut shared = self.shared.borrow_mut();
        if shared.is_none() {
            let started = Shared::start();
            UNSTARTED.store(started.is_err(), Ordering::Release);
            match started {
                Ok(s) => *shared = Some(s),
                Err(e) => {
                    log::error!("no services runtime: {e}");
                    return false;
                }
            }
        }
        shared.as_ref().is_some_and(|s| s.spawn(job))
    }
}

/// The services of one logic thread; see the module docs.
#[derive(Clone)]
pub struct Services(Rc<Registry>);

impl fmt::Debug for Services {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Services")
            .field("buses", &self.0.buses)
            .field("members", &self.0.members.borrow().len())
            .field("runtime", &self.0.shared.borrow().is_some())
            .finish()
    }
}

impl Services {
    /// A registry on `rt`'s logic thread. `wake` is called (from any
    /// thread) after each envelope a service sends: the host's loop wakes
    /// and calls [`Services::pump`]. Call it where no owner is current
    /// (before mounting): the services' cells and timers are owned by a
    /// scope of their own.
    pub fn new(rt: &Runtime, buses: Buses, wake: impl Fn() + Send + Sync + 'static) -> Services {
        let (anchor, ()) = rt.scope(|_| ());
        rt.set_name(anchor.id(), "services");
        Services(Rc::new(Registry {
            buses,
            wake: Arc::new(Wake::new(wake)),
            shared: RefCell::new(None),
            members: RefCell::new(Vec::new()),
            anchor,
            diagnostics: RefCell::new(Vec::new()),
            order: crate::activation::Order::default(),
            bounced: Arc::default(),
            next_id: Cell::new(0),
            tap: RefCell::new(None),
            tap_reads: Cell::new(0),
        }))
    }

    /// (M5) Where actions that raise an app ([`crate::Service::ACTIVATION`])
    /// get their xdg-activation token: the binary's channel to the main
    /// thread (`None`: no tokens; such actions go at once without one).
    /// See the `activation` module.
    pub fn set_token_source(&self, source: Option<crate::activation::TokenSource>) {
        self.0.order.set_source(source);
    }

    /// The buses services use.
    pub fn buses(&self) -> &Buses {
        &self.0.buses
    }

    /// Register service `S`: its cells are created now (holding the
    /// store's defaults); it starts on its first [`Client::acquire`].
    pub fn register<S: Service>(&self, rt: &Runtime) -> Client<S> {
        self.register_as::<S>(rt, S::NAME)
    }

    /// [`Services::register`] for one instance of `S` named `name`: a
    /// no-code service (`ppd`), one [`crate::custom::Custom`] per
    /// declaration. Its log lines and [`ServiceDiagnostic`]s say `name`,
    /// [`Services::wait_ready_of`] finds it by it, and
    /// [`Client::unregister`] takes it away again.
    pub fn register_as<S: Service>(&self, rt: &Runtime, name: &str) -> Client<S> {
        let made = self.0.anchor.run(rt, |rt| {
            rt.untrack(|rt| {
                rt.scope(|rt| (S::Cells::new(rt, S::NAME, &S::default()), rt.signal(false)))
            })
        });
        let (scope, (cells, live)) = match made {
            Ok((scope, made)) => (Some(scope), made),
            Err(_) => (
                None,
                (S::Cells::new(rt, S::NAME, &S::default()), rt.signal(false)),
            ),
        };
        let id = self.0.next_id.get();
        self.0.next_id.set(id + 1);
        let inner = Rc::new_cyclic(|me| ClientInner::<S> {
            me: me.clone(),
            id,
            name: Rc::from(name),
            scope: Cell::new(scope),
            reg: Rc::downgrade(&self.0),
            cells,
            refs: Cell::new(0),
            kept: Cell::new(None),
            polls: Cell::new(None),
            clocked: Arc::new(AtomicU64::new(0)),
            field_refs: S::FIELDS.iter().map(|_| Cell::new(0)).collect(),
            run: RefCell::new(None),
            timer: Cell::new(None),
            retry: Cell::new(None),
            failures: Cell::new(0),
            last_thread: RefCell::new(None),
            observers: RefCell::new(Vec::new()),
            starts: Cell::new(0),
            stops: Cell::new(0),
            reports: Cell::new(0),
            last_error: RefCell::new(None),
            last_warning: RefCell::new(None),
            open_failure: RefCell::new(None),
            settle: Cell::new(None),
            last_notice: RefCell::new(None),
            live,
            ready_at: Cell::new(None),
        });
        self.0
            .members
            .borrow_mut()
            .push(inner.clone() as Rc<dyn Member>);
        Client(inner)
    }

    /// (report) Install `tap` (`None` removes it): from now on it is
    /// called on the logic thread for every patch [`Services::pump`]
    /// applies that changed something ([`TapEvent`]): a plain field's
    /// old and new value (the old one read from its cell before the
    /// patch, only while a tap is installed), a keyed field's diffs with
    /// the items they removed, an event's arguments. The echo of a local
    /// write changes nothing, so it is never told; nor is a report equal
    /// to what the field holds. (services) The local write itself is
    /// told, as it lands, as the change it made (`local`): a field's old
    /// and new value, or the item of a keyed list it replaced.
    pub fn tap(&self, tap: Option<Tap>) {
        *self.0.tap.borrow_mut() = tap;
    }

    /// (report) How many reads the tap cost so far: values read from a
    /// cell before a patch replaced them. None while no tap is
    /// installed.
    pub fn tap_reads(&self) -> u64 {
        self.0.tap_reads.get()
    }

    /// (report) Every registered service's state now, untracked, in
    /// registration order: what a glitch report's `services.json` holds
    /// (the binary applies the redaction rules).
    pub fn snapshot(&self, rt: &Runtime) -> Vec<ServiceSnapshot> {
        let members: Vec<Rc<dyn Member>> = self.0.members.borrow().clone();
        members.iter().map(|m| m.snapshot(rt)).collect()
    }

    /// How many services are registered (tests: a removed no-code
    /// service leaves none behind).
    pub fn registered(&self) -> usize {
        self.0.members.borrow().len()
    }

    /// Apply every envelope waiting from every service. Returns whether
    /// anything arrived. Call it outside handlers, before a step: service
    /// reports are not handler writes.
    pub fn pump(&self, rt: &Runtime) -> bool {
        let members: Vec<Rc<dyn Member>> = self.0.members.borrow().clone();
        let mut any = false;
        for m in members {
            any |= m.pump(rt);
        }
        // Envelopes first: a run whose `Ended` just came in is replaced.
        any | self.0.redeliver(rt)
    }

    /// Pump until every running service said it is ready (its first read
    /// is in), at most `limit`: the first frame waits this long so a
    /// shell does not boot showing defaults. Returns whether all were.
    pub fn wait_ready(&self, rt: &Runtime, limit: Duration) -> bool {
        self.wait_ready_of(rt, None, limit)
    }

    /// [`Services::wait_ready`] for the service named `name` only (every
    /// service when `None`).
    pub fn wait_ready_of(&self, rt: &Runtime, name: Option<&str>, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            let seen = self.0.wake.count();
            self.pump(rt);
            let waiting = self
                .0
                .members
                .borrow()
                .iter()
                .any(|m| name.is_none_or(|n| m.name() == n) && m.waiting());
            if !waiting {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            self.0.wake.wait_past(seen, left);
        }
    }

    /// Report `d` as a host found it (a no-code service's value that does
    /// not convert to its field's type): logged, and taken with the
    /// services' own by [`Services::take_diagnostics`].
    pub fn report(&self, d: ServiceDiagnostic) {
        if d.resolved {
            log::info!("{d}");
        } else {
            log::warn!("{d}");
        }
        self.0.diagnostics.borrow_mut().push(d);
    }

    /// The services' failures since the last call, oldest first
    /// ([`ServiceDiagnostic`]); call it after [`Services::pump`].
    pub fn take_diagnostics(&self) -> Vec<ServiceDiagnostic> {
        std::mem::take(&mut *self.0.diagnostics.borrow_mut())
    }

    /// Run the future `make` builds on the shared runtime (starting it if
    /// need be), as one more user of its shared connections, until the
    /// returned sender is dropped or the future ends; `None` when the
    /// runtime cannot start. For work every run needs that is no
    /// service of the schema's ([`crate::icon_theme`]).
    pub(crate) fn spawn_task<F, Fut>(&self, make: F) -> Option<oneshot::Sender<()>>
    where
        F: FnOnce(Buses) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + 'static,
    {
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let buses = self.0.buses.clone();
        let spawned = self.0.shared_spawn(Box::new(move || {
            Box::pin(async move {
                let _counted = SharedBody::enter();
                crate::bus::with_user(async move {
                    tokio::select! {
                        _ = stop_rx => {}
                        () = make(buses) => {}
                    }
                })
                .await
            })
        }));
        spawned.then_some(stop_tx)
    }

    /// Whether the shared runtime thread was started.
    pub fn runtime_started(&self) -> bool {
        self.0.shared.borrow().is_some()
    }

    /// Stop every service now and end the shared runtime (joining its
    /// thread, which waits [`FINALIZE_LIMIT`] at most for finalizers and
    /// [`JOIN_LIMIT`] at most for blocking work still running). Services
    /// on threads of their own are told to stop and joined, [`JOIN_LIMIT`]
    /// at most in all (one that overruns is logged and left). A stopped
    /// command that ignores `SIGTERM` is sent its `SIGKILL` before this
    /// returns, [`crate::custom::KILL_GRACE`] at most later.
    pub fn shutdown(&self) {
        let members: Vec<Rc<dyn Member>> = self.0.members.borrow().clone();
        for m in &members {
            m.stop_now();
        }
        self.0.shared.borrow_mut().take();
        join_all(members.iter().filter_map(|m| m.take_thread()).collect());
        // (audit-kill-exit) Before strand can exit: a stopped command
        // that ignored `SIGTERM` gets its `SIGKILL` here.
        crate::custom::end_stopped_groups();
    }
}

impl Drop for Registry {
    fn drop(&mut self) {
        let members: Vec<Rc<dyn Member>> = self.members.get_mut().drain(..).collect();
        for m in &members {
            m.stop_now();
        }
        self.shared.get_mut().take();
        join_all(members.iter().filter_map(|m| m.take_thread()).collect());
        crate::custom::end_stopped_groups();
    }
}

/// Join service threads, [`JOIN_LIMIT`] at most in all.
fn join_all(threads: Vec<JoinHandle<()>>) {
    let deadline = Instant::now() + JOIN_LIMIT;
    for t in threads {
        while !t.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        if t.is_finished() {
            let _ = t.join();
        } else {
            let name = t.thread().name().unwrap_or("a service").to_string();
            log::warn!("{name} did not stop within {JOIN_LIMIT:?}; left running");
        }
    }
}

/// One run of a service: its channels.
struct Run<S: Service> {
    rx: std::sync::mpsc::Receiver<Envelope<S::Patch>>,
    /// Messages, each with the xdg-activation token it carries.
    tx: mpsc::UnboundedSender<(Msg<S>, Option<String>)>,
    /// Ends the body on the shared runtime.
    stop: Option<oneshot::Sender<()>>,
    notify: Notify,
    /// A body on a thread of its own: its thread.
    thread: Option<JoinHandle<()>>,
    ready: bool,
    ended: bool,
    /// It raised a notice ([`Cx::notice`]).
    noticed: bool,
    /// When it started (the logic clock).
    started: Duration,
    /// (M5) Set, under its lock, when the run is stopped: an action
    /// held for its token that goes after it is handed back
    /// ([`Registry::bounced`]) instead of sent to a body that is
    /// going away.
    stopped: Arc<Mutex<bool>>,
    /// The actions its body never read, left as its context went
    /// ([`Cx`]'s `Drop`): refused as the run ends.
    unread: crate::cx::Unread<S>,
    /// How many of its updates have been applied ([`Cx::applied`]).
    applied: tokio::sync::watch::Sender<u64>,
}

impl<S: Service> Run<S> {
    fn send(&self, m: Msg<S>) -> bool {
        let ok = self.tx.send((m, None)).is_ok();
        self.poke();
        ok
    }

    fn poke(&self) {
        poke(&self.notify);
    }
}

/// Wakes a service on a thread of its own for a message just sent.
fn poke(notify: &Notify) {
    if let Ok(n) = notify.lock()
        && let Some(f) = n.as_ref()
    {
        f();
    }
}

/// (review) How long one service's reports are taken before the shell goes on
/// with its input, its frames and the other services. A program that sends
/// faster than they are taken (a flood of notifications, a player that never
/// stops telling its title) held the shell until it ended.
const PUMP: Duration = Duration::from_millis(25);

/// Told of every keyed change and event applied.
pub type Observer = Box<dyn Fn(&Runtime, &Applied)>;

struct ClientInner<S: Service> {
    me: Weak<ClientInner<S>>,
    /// Its key in [`Registry::bounced`].
    id: u64,
    /// The instance's name: `S::NAME`, or a no-code service's declared
    /// name (its log lines and [`ServiceDiagnostic`]s say it).
    name: Rc<str>,
    /// Owns its cells (disposed by [`Client::unregister`]).
    scope: Cell<Option<Scope>>,
    reg: Weak<Registry>,
    cells: S::Cells,
    refs: Cell<u32>,
    /// (history) How often to sample while no reader is visible, for a
    /// `graph`'s kept history ([`Client::keep`]); while set the service
    /// runs without readers.
    kept: Cell<Option<Duration>>,
    /// (history) How often it polls while a reader is visible, for a
    /// service sampled on a clock ([`Client::polls`]).
    polls: Cell<Option<Duration>>,
    /// (history) The visible period its body last asked [`Cx::period`]
    /// for, in nanoseconds (0: never): a body ticking on a clock
    /// ([`crate::Ticker`]) says it polls without being told.
    clocked: Arc<AtomicU64>,
    /// Readers per field (stream fields are told of theirs).
    field_refs: Vec<Cell<u32>>,
    run: RefCell<Option<Run<S>>>,
    timer: Cell<Option<Timer>>,
    retry: Cell<Option<Timer>>,
    /// Failed runs in a row (the retry backoff).
    failures: Cell<u32>,
    /// The last run's thread (a service on a thread of its own).
    last_thread: RefCell<Option<JoinHandle<()>>>,
    observers: RefCell<Vec<Observer>>,
    starts: Cell<u64>,
    stops: Cell<u64>,
    reports: Cell<u64>,
    /// The failure last logged.
    last_error: RefCell<Option<String>>,
    /// (build-ready review) The one-off warning last logged
    /// ([`Cx::warn`]), its repeats dropped apart from the failures'.
    last_warning: RefCell<Option<String>>,
    /// (build-ready) The failure reported and not resolved yet, and the
    /// run that raised it with [`Cx::failing`] (its number, as
    /// [`ClientInner::starts`] counts them), `None` for a run's end: a
    /// later run that stays up resolves it, the run that raised it does
    /// not by staying up.
    open_failure: RefCell<Option<(String, Option<u64>)>>,
    /// (build-ready review) Fires once the run up now has stayed up
    /// [`RETRY_MAX`], to resolve an earlier run's open failure
    /// ([`ClientInner::arm_settle`]).
    settle: Cell<Option<Timer>>,
    /// The notice last reported ([`ServiceDiagnostic`]).
    last_notice: RefCell<Option<String>>,
    /// (service-ready) The language's `svc.ready`: a run is up and has
    /// said it is ready. Turns true one flush after the run's
    /// [`Envelope::Ready`] ([`ClientInner::settle_ready`]), false at once
    /// on [`Envelope::Unready`], when the run ends and when it is stopped.
    live: Signal<bool>,
    /// The tick a run's [`Envelope::Ready`] arrived in, until `live` is
    /// set for it: set only once a flush has passed since, so the boot
    /// values' rebaseline is spent before `ready` changes.
    ready_at: Cell<Option<u64>>,
}

impl Registry {
    /// Sends the actions [`Registry::bounced`] holds on, in order: each to
    /// its service's run up now ([`Member::ready_run`], started for it if
    /// need be), under the queue's lock so a held action that goes
    /// meanwhile on the shared runtime waits for them and goes after
    /// them. One the run in place cannot take (its body ended and its
    /// `Ended` is not in yet) stays, with everything after it, for the
    /// next pump; one that cannot be sent at all (a body waiting out its
    /// retry backoff, as [`Client::act`] refuses, or a service taken
    /// away) is dropped with a warning.
    fn redeliver(&self, rt: &Runtime) -> bool {
        let mut any = false;
        loop {
            let Some(id) = lock(&self.bounced).front().map(|b| b.member) else {
                return any;
            };
            any = true;
            let member = self.members.borrow().iter().find(|m| m.id() == id).cloned();
            let ready = match &member {
                Some(m) => m.ready_run(rt),
                None => Err(Error::failed("its service was removed".to_string())),
            };
            let Some(m) = member.filter(|_| ready.is_ok()) else {
                lock(&self.bounced).pop_front();
                if let Err(e) = ready {
                    log::warn!("an action held for its activation token was lost: {e}");
                }
                continue;
            };
            // Lock order: the queue, then a run's `stopped` (as the held
            // actions' `deliver` takes them). Only this thread pops, so
            // the front is still `id`'s.
            let mut q = lock(&self.bounced);
            let mut blocked = false;
            while q.front().is_some_and(|b| b.member == id) {
                let Some(b) = q.pop_front() else { break };
                if let Err(msg) = m.send_back(b.msg) {
                    q.push_front(Bounce { member: id, msg });
                    blocked = true;
                    break;
                }
            }
            drop(q);
            m.poke_run();
            if blocked {
                return any;
            }
        }
    }
}

/// (report) The items `diffs` remove or replace from `old` (the list
/// before them), in the order they go: each diff is played on a mirror
/// of `old`, so an index is the one it names.
fn removed_by(mut items: Vec<Data>, diffs: &[VecDiff<Data, Data>]) -> Vec<Data> {
    let mut out = Vec::new();
    for d in diffs {
        match d {
            VecDiff::Reset { items: new } => {
                out.append(&mut items);
                items = new.iter().map(|(_, v)| v.clone()).collect();
            }
            VecDiff::Insert { index, value, .. } => {
                let i = (*index).min(items.len());
                items.insert(i, value.clone());
            }
            VecDiff::Update { index, value, .. } => {
                if let Some(slot) = items.get_mut(*index) {
                    out.push(std::mem::replace(slot, value.clone()));
                }
            }
            VecDiff::Remove { index, .. } => {
                if *index < items.len() {
                    out.push(items.remove(*index));
                }
            }
            VecDiff::Move { from, to, .. } => {
                if *from < items.len() {
                    let v = items.remove(*from);
                    let to = (*to).min(items.len());
                    items.insert(to, v);
                }
            }
        }
    }
    out
}

/// (build-ready review) Who raised a failure ([`ClientInner::diagnose_as`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Raised {
    /// A run's end (an error, a panic).
    End,
    /// The live run, as a failure that holds while it goes on
    /// ([`Cx::failing`]).
    Failing,
    /// The live run, as a one-off event ([`Cx::warn`]).
    Once,
}

/// A lock that a panic elsewhere does not poison for us.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl<S: Service> ClientInner<S> {
    /// A run failed with `message`, or its body raised a notice for the
    /// user ([`Cx::notice`]): a [`ServiceDiagnostic`], dropped when it
    /// repeats the last one of its kind (a retry failing the same way),
    /// until a run stays up [`RETRY_MAX`] or ends cleanly.
    /// (M6, owner-testing gap 20) Action `name` could not reach a run
    /// (`error`): logged, and reported as the service reports the
    /// action failing ([`Service::refused`]), applied here as the run's
    /// own event would be.
    fn refuse(&self, rt: &Runtime, name: &str, action: Option<&S::Action>, error: &Error) {
        log::warn!("service `{}`: `{name}` was not taken: {error}", self.name);
        let Some(event) = action.and_then(|a| S::refused(a, &error.to_string())) else {
            return;
        };
        self.apply_tapped(rt, &event.into(), How::Report(None));
    }

    /// (M6, owner-testing gap 20) A write to field `field` could not
    /// reach a run (`error`): dropped and logged, the field left as the
    /// service last reported it.
    fn dropped_write(&self, field: &str, error: &Error) {
        log::warn!(
            "service `{}`: a write to `{field}` was dropped: {error}",
            self.name
        );
    }

    fn diagnose(&self, rt: &Runtime, message: &str, notice: bool) {
        self.diagnose_as(rt, message, notice, Raised::End);
    }

    /// [`ClientInner::diagnose`] of a failure `how` says who raised.
    fn diagnose_as(&self, rt: &Runtime, message: &str, notice: bool, how: Raised) {
        let stable = self
            .run
            .borrow()
            .as_ref()
            .is_some_and(|r| rt.now().saturating_sub(r.started) >= RETRY_MAX);
        // A failure the body already raised as a notice is that notice.
        if !notice && self.last_notice.borrow().as_deref() == Some(message) {
            return;
        }
        let slot = if notice {
            &self.last_notice
        } else if how == Raised::Once {
            &self.last_warning
        } else {
            &self.last_error
        };
        let mut last = slot.borrow_mut();
        if stable {
            *last = None;
        }
        // The run up now, as `open_failure` names a live run's failure.
        let raiser = match how {
            Raised::Failing => Some(self.starts.get()),
            Raised::End | Raised::Once => None,
        };
        if last.as_deref() == Some(message) {
            drop(last);
            // (build-ready review) The same failure from the run up now
            // is that run's: its staying up does not resolve it.
            if let Some((m, r)) = self.open_failure.borrow_mut().as_mut()
                && m == message
                && how == Raised::Failing
            {
                *r = raiser;
            }
            return;
        }
        *last = Some(message.to_string());
        drop(last);
        let standing = how != Raised::Once;
        if notice {
            log::error!("service `{}`: {message}", self.name);
        } else {
            if standing {
                // (build-ready) Another failure replaces the open one: it
                // no longer holds as said.
                if self
                    .open_failure
                    .borrow()
                    .as_ref()
                    .is_some_and(|(m, _)| m != message)
                {
                    self.resolve_failure(None);
                }
                *self.open_failure.borrow_mut() = Some((message.to_string(), raiser));
            }
            log::warn!("service `{}` failed: {message}", self.name);
        }
        if let Some(reg) = self.reg.upgrade() {
            reg.diagnostics.borrow_mut().push(ServiceDiagnostic {
                service: self.name.to_string(),
                message: message.to_string(),
                notice,
                resolved: false,
                standing,
            });
        }
    }

    /// (build-ready) The open failure no longer holds (a later run stayed
    /// up, the live run said so with [`Cx::resolve`], a run ended
    /// cleanly, or the service was restarted or stopped): a resolved
    /// [`ServiceDiagnostic`] for it, and the same failure later is news
    /// again. `unless`: not one run `unless` raised itself (a run's
    /// staying up says nothing of its own failure).
    fn resolve_failure(&self, unless: Option<u64>) {
        let open = self.open_failure.borrow().clone();
        let Some((message, raiser)) = open else {
            return;
        };
        if unless.is_some() && raiser == unless {
            return;
        }
        *self.open_failure.borrow_mut() = None;
        if self.last_error.borrow().as_deref() == Some(message.as_str()) {
            *self.last_error.borrow_mut() = None;
        }
        log::info!("service `{}`: resolved: {message}", self.name);
        if let Some(reg) = self.reg.upgrade() {
            reg.diagnostics.borrow_mut().push(ServiceDiagnostic {
                service: self.name.to_string(),
                message,
                notice: false,
                resolved: true,
                standing: true,
            });
        }
    }

    /// (build-ready review) Every diagnostic the service has open no
    /// longer holds: it was restarted afresh (a reload changed its
    /// declaration), stopped for good (a reload removed it) or stopped
    /// for lack of readers. Each is resolved, and the same failure from a
    /// later run is news again.
    fn resolve_all(&self, rt: &Runtime) {
        self.disarm_settle(rt);
        self.resolve();
        self.resolve_failure(None);
        *self.last_error.borrow_mut() = None;
        *self.last_warning.borrow_mut() = None;
    }

    /// (build-ready review) A run said it is ready: an earlier run's open
    /// failure (its end, or a failure it raised) is resolved once this run
    /// has stayed up [`RETRY_MAX`] since it started, as the backoff and
    /// the dedupe count a run that stayed up; a run that fails right
    /// after saying it is ready (a daemon that crashes after its first
    /// read) leaves it open, reported once.
    fn arm_settle(self: &Rc<Self>, rt: &Runtime) {
        let run = self.starts.get();
        let earlier = self
            .open_failure
            .borrow()
            .as_ref()
            .is_some_and(|(_, r)| *r != Some(run));
        let Some(started) = self.run.borrow().as_ref().map(|r| r.started) else {
            return;
        };
        if !earlier {
            return;
        }
        let up = rt.now().saturating_sub(started);
        if up >= RETRY_MAX {
            self.resolve_failure(Some(run));
            return;
        }
        let Some(reg) = self.reg.upgrade() else {
            return;
        };
        self.disarm_settle(rt);
        let weak = Rc::downgrade(self);
        let timer = reg.anchor.run(rt, |rt| {
            rt.after(
                RETRY_MAX - up,
                |_| Ok(true),
                move |_| {
                    if let Some(c) = weak.upgrade() {
                        c.settle.set(None);
                        let up = c.run.borrow().as_ref().is_some_and(|r| !r.ended);
                        if up && c.starts.get() == run {
                            c.resolve_failure(Some(run));
                        }
                    }
                    Ok(())
                },
            )
        });
        match timer {
            Ok(t) => {
                rt.set_name(t.id(), format!("{} settle", self.name));
                self.settle.set(Some(t));
            }
            Err(e) => log::warn!("{}: no settle timer: {e}", self.name),
        }
    }

    fn disarm_settle(&self, rt: &Runtime) {
        if let Some(t) = self.settle.take() {
            t.dispose(rt);
        }
    }

    /// The notice last reported no longer holds: a resolved
    /// [`ServiceDiagnostic`] for it.
    fn resolve(&self) {
        let Some(message) = self.last_notice.borrow_mut().take() else {
            return;
        };
        log::info!("service `{}`: resolved: {message}", self.name);
        if let Some(reg) = self.reg.upgrade() {
            reg.diagnostics.borrow_mut().push(ServiceDiagnostic {
                service: self.name.to_string(),
                message,
                notice: true,
                resolved: true,
                standing: true,
            });
        }
    }

    fn start(self: &Rc<Self>, rt: &Runtime) {
        let Some(reg) = self.reg.upgrade() else {
            return;
        };
        let state = match self.cells.snapshot(rt) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("{}: {e}", self.name);
                S::default()
            }
        };
        let (out_tx, rx) = std::sync::mpsc::channel();
        let (tx, msgs) = mpsc::unbounded_channel();
        let notify: Notify = Arc::new(Mutex::new(None));
        let (applied, applied_rx) = tokio::sync::watch::channel(0);
        let out = Out {
            tx: out_tx.clone(),
            wake: reg.wake.clone(),
            applied: applied_rx.clone(),
        };
        let ended = Out {
            tx: out_tx,
            wake: reg.wake.clone(),
            applied: applied_rx,
        };
        let watched = S::FIELDS
            .iter()
            .zip(&self.field_refs)
            .map(|(f, n)| f.stream && n.get() > 0)
            .collect();
        let unread: crate::cx::Unread<S> = Arc::default();
        let mut cx = Cx::new(
            state,
            out,
            msgs,
            reg.buses.clone(),
            notify.clone(),
            watched,
            unread.clone(),
        );
        cx.start_kept(self.refs.get() > 0, self.kept.get(), self.clocked.clone());
        let mut stop = None;
        let mut thread = None;
        let started = match S::start(cx) {
            Start::Shared(body) => {
                let (stop_tx, stop_rx) = oneshot::channel::<()>();
                stop = Some(stop_tx);
                reg.shared_spawn(Box::new(move || {
                    Box::pin(async move {
                        let _counted = SharedBody::enter();
                        // The shared connections it uses are let go
                        // with it.
                        crate::bus::with_user(async move {
                            tokio::select! {
                                _ = stop_rx => {}
                                r = body() => {
                                    if let Err(e) = &r {
                                        log::debug!("service {} ended: {e}", S::NAME);
                                    }
                                    ended.send(Envelope::Ended(r.map_err(|e| e.0)));
                                }
                            }
                        })
                        .await
                    })
                }))
            }
            Start::Thread(body) => {
                // The previous run's thread (told to stop) is joined by
                // this one before its body starts: two PipeWire or
                // Wayland connections of one service never overlap.
                let prev = self.last_thread.borrow_mut().take();
                let spawned = std::thread::Builder::new()
                    .name(format!("strand-{}", S::NAME))
                    .spawn(move || {
                        if let Some(p) = prev {
                            let _ = p.join();
                        }
                        let r = body();
                        if let Err(e) = &r {
                            log::debug!("service {} ended: {e}", S::NAME);
                        }
                        ended.send(Envelope::Ended(r.map_err(|e| e.0)));
                    });
                match spawned {
                    Ok(h) => {
                        thread = Some(h);
                        true
                    }
                    Err(e) => {
                        log::error!("service {}: no thread: {e}", self.name);
                        false
                    }
                }
            }
        };
        if !started {
            return;
        }
        self.starts.set(self.starts.get() + 1);
        // One line per run, as `STRAND_LOG=info` shows it: what a test
        // (and a user) counts to see that nothing restarted.
        log::info!(
            "service `{}` started (run {})",
            self.name,
            self.starts.get()
        );
        *self.run.borrow_mut() = Some(Run {
            rx,
            tx,
            stop,
            notify,
            thread,
            ready: false,
            noticed: false,
            ended: false,
            started: rt.now(),
            stopped: Arc::default(),
            unread,
            applied,
        });
    }

    /// Stop the run ([`ClientInner::stop_run`]); `ready` turns false.
    fn stop(&self, rt: &Runtime) {
        self.disarm_settle(rt);
        self.unready(rt);
        self.stop_run();
    }

    /// `ready` is false from now on, and a pending true is dropped.
    fn unready(&self, rt: &Runtime) {
        self.ready_at.set(None);
        // A disposed cell (the client unregistered) has no readers.
        let _ = self.live.set(rt, false);
    }

    /// (service-ready) A run said it is ready, and a flush has passed
    /// since (its boot values' rebaseline is spent): `ready` turns true,
    /// as an ordinary change. Whether it did.
    fn settle_ready(&self, rt: &Runtime) -> bool {
        let Some(at) = self.ready_at.get() else {
            return false;
        };
        if rt.tick_seq() <= at {
            return false;
        }
        self.ready_at.set(None);
        let live = self.run.borrow().as_ref().is_some_and(|r| !r.ended);
        live && self.live.set(rt, true).is_ok()
    }

    /// Stop the run, without the runtime (shutdown): its channels go.
    fn stop_run(&self) {
        let run = self.run.borrow_mut().take();
        if let Some(mut run) = run {
            *run.stopped.lock().unwrap_or_else(|e| e.into_inner()) = true;
            if let Some(s) = run.stop.take() {
                let _ = s.send(());
            }
            if let Some(t) = run.thread.take() {
                *self.last_thread.borrow_mut() = Some(t);
            }
            let notify = run.notify.clone();
            drop(run);
            // A service on its own thread: its messages have ended.
            if let Ok(n) = notify.lock()
                && let Some(f) = n.as_ref()
            {
                f();
            }
            self.stops.set(self.stops.get() + 1);
            log::info!("service `{}` stopped", self.name);
        }
    }

    fn arm_stop(self: &Rc<Self>, rt: &Runtime) {
        if let Some(t) = self.timer.get()
            && t.restart(rt).is_ok()
        {
            return;
        }
        let Some(reg) = self.reg.upgrade() else {
            return;
        };
        let weak = Rc::downgrade(self);
        let timer = reg.anchor.run(rt, |rt| {
            rt.after(
                STOP_GRACE,
                |_| Ok(true),
                move |rt| {
                    if let Some(c) = weak.upgrade()
                        && c.refs.get() == 0
                        && c.kept.get().is_none()
                    {
                        // A retry pending from a failed run goes with it
                        // (no wakeup later for a service nobody reads).
                        c.disarm_retry(rt);
                        c.failures.set(0);
                        c.stop(rt);
                        // A notice or failure no longer holds for a
                        // service nobody uses (its rows leave the overlay,
                        // a later watcher is not told it).
                        c.resolve_all(rt);
                        // Writes it never answered never will be.
                        c.cells.forget_echoes(rt);
                    }
                    Ok(())
                },
            )
        });
        match timer {
            Ok(t) => {
                rt.set_name(t.id(), format!("{} stop", self.name));
                self.timer.set(Some(t));
            }
            Err(e) => log::warn!("{}: no stop timer: {e}", self.name),
        }
    }

    /// A reader came back inside the grace: the pending stop goes (no
    /// wakeup 5 s later for nothing).
    fn disarm_stop(&self, rt: &Runtime) {
        if let Some(t) = self.timer.take() {
            t.dispose(rt);
        }
    }

    fn disarm_retry(&self, rt: &Runtime) {
        if let Some(t) = self.retry.take() {
            t.dispose(rt);
        }
    }

    /// The body ended with an error while read: start it again after a
    /// backoff (1 s, doubling to [`RETRY_MAX`]).
    fn arm_retry(&self, rt: &Runtime) {
        self.disarm_retry(rt);
        let (Some(me), Some(reg)) = (self.me.upgrade(), self.reg.upgrade()) else {
            return;
        };
        let n = self.failures.get();
        self.failures.set(n.saturating_add(1));
        let wait = Duration::from_secs(1u64 << n.min(5)).min(RETRY_MAX);
        let weak = Rc::downgrade(&me);
        let timer = reg.anchor.run(rt, |rt| {
            rt.after(
                wait,
                |_| Ok(true),
                move |rt| {
                    if let Some(c) = weak.upgrade() {
                        c.retry.set(None);
                        let ended = c.run.borrow().as_ref().is_some_and(|r| r.ended);
                        if (c.refs.get() > 0 || c.kept.get().is_some()) && ended {
                            c.stop(rt);
                            c.start(rt);
                        }
                    }
                    Ok(())
                },
            )
        });
        match timer {
            Ok(t) => {
                rt.set_name(t.id(), format!("{} retry", self.name));
                self.retry.set(Some(t));
            }
            Err(e) => log::warn!("{}: no retry timer: {e}", self.name),
        }
    }

    /// The run ended (an `Ended` envelope, or its channel closed).
    fn ended(&self, rt: &Runtime, failed: bool) {
        let (was, started, unread) = match self.run.borrow_mut().as_mut() {
            Some(run) => {
                let was = run.ended;
                run.ended = true;
                run.ready = true;
                (was, run.started, run.unread.clone())
            }
            None => return,
        };
        if was {
            return;
        }
        self.disarm_settle(rt);
        // No run is up: the service is not ready.
        self.unready(rt);
        // Writes it never answered never will be.
        self.cells.forget_echoes(rt);
        // (m6-owner-fixes, review of the integration) Nor will the
        // actions it never read (a body failing to connect before its
        // first `recv`): refused, as an action reaching no run is.
        let unread = std::mem::take(&mut *lock(&unread));
        if !unread.is_empty() {
            let why = match self.last_error.borrow().as_deref() {
                Some(e) if failed => format!("`{}` ended before taking it: {e}", self.name),
                _ => format!("`{}` ended before taking it", self.name),
            };
            let error = Error::failed(why);
            for a in &unread {
                self.refuse(rt, "a queued action", Some(a), &error);
            }
        }
        if failed {
            self.unavailable(rt);
        }
        if failed && (self.refs.get() > 0 || self.kept.get().is_some()) {
            // Only a run that stayed up resets the backoff: one that fails
            // right after saying it is ready (a daemon missing or
            // flapping) keeps backing off.
            if rt.now().saturating_sub(started) >= RETRY_MAX {
                self.failures.set(0);
            }
            self.arm_retry(rt);
        }
    }

    /// (M6, owner-testing gap 20) The run failed: a service with an
    /// `available: bool` field (`network`, `bluetooth`, `session`,
    /// `brightness`) does not answer until a run says it does again, so
    /// the field takes its default, false, as before any run (spec.md
    /// 12: `available` says whether it answers). Every other field keeps
    /// the service's last value.
    fn unavailable(&self, rt: &Runtime) {
        let Some(i) = S::FIELDS
            .iter()
            .position(|f| f.name == "available" && (f.ty)() == "bool")
        else {
            return;
        };
        let Some(patch) = S::default().field_patch(i) else {
            return;
        };
        self.apply_tapped(rt, &patch, How::Report(None));
    }

    /// Send a committed write to the run current now (a write the rate
    /// guard held may commit after a restart, or after the 5 s stop: a
    /// run is then started for it, as for a write to a stopped service).
    /// When none can start (a failed body backing off), the write is
    /// dropped and the cells forget it: the next run's boot read wins.
    fn deliver(self: &Rc<Self>, rt: &Runtime, write: Write) {
        let live = self.run.borrow().as_ref().is_some_and(|r| !r.ended);
        let sent = if live {
            self.run
                .borrow()
                .as_ref()
                .is_some_and(|run| run.send(Msg::Write(write)))
        } else {
            self.with_run(rt, |run| run.send(Msg::Write(write)))
                .unwrap_or_else(|e| {
                    log::warn!("{}: a write was not sent: {e}", self.name);
                    false
                })
        };
        if !sent {
            self.cells.forget_echoes(rt);
        }
    }

    /// Run `f` on the running service; a stopped one, or one whose body
    /// ended, is started for it (acquired and released at once when
    /// nobody reads it: it stops [`STOP_GRACE`] later). A failed body
    /// waiting out its retry backoff is not restarted early.
    fn with_run<R>(
        self: &Rc<Self>,
        rt: &Runtime,
        f: impl FnOnce(&Run<S>) -> R,
    ) -> Result<R, Error> {
        let ended = self.run.borrow().as_ref().is_some_and(|r| r.ended);
        if ended {
            if self.retry.get().is_some() {
                return Err(Error::failed(format!(
                    "`{}` is not running: it failed and restarts after a backoff",
                    self.name
                )));
            }
            self.stop(rt);
        }
        let idle = self.run.borrow().is_none();
        let held = idle && self.refs.get() == 0;
        if held {
            Client(self.clone()).acquire(rt);
        } else if idle {
            self.start(rt);
        }
        let r = match self.run.borrow().as_ref() {
            Some(run) if !run.ended => Ok(f(run)),
            Some(_) => Err(Error::failed(format!("`{}` ended", self.name))),
            None => Err(Error::failed(format!(
                "`{}` is not running (it failed to start)",
                self.name
            ))),
        };
        if held {
            Client(self.clone()).release(rt);
        }
        r
    }
}

impl<S: Service> Member for ClientInner<S> {
    fn name(&self) -> &str {
        &self.name
    }

    fn snapshot(&self, rt: &Runtime) -> ServiceSnapshot {
        let fields = S::FIELDS
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let value = if f.keyed {
                    self.cells.keyed_items(rt, i).map(Data::List)
                } else {
                    rt.untrack(|rt| self.cells.read(rt, i))
                };
                (f.name, value.unwrap_or(Data::Null))
            })
            .collect();
        ServiceSnapshot {
            name: self.name.to_string(),
            running: self.run.borrow().as_ref().is_some_and(|r| !r.ended),
            fields,
        }
    }

    fn pump(&self, rt: &Runtime) -> bool {
        self.pump_envelopes(rt)
    }

    fn waiting(&self) -> bool {
        self.run.borrow().as_ref().is_some_and(|r| !r.ready)
    }

    fn stop_now(&self) {
        self.stop_run();
        self.resolve();
    }

    fn take_thread(&self) -> Option<JoinHandle<()>> {
        self.last_thread.borrow_mut().take()
    }

    fn id(&self) -> u64 {
        self.id
    }

    fn ready_run(&self, rt: &Runtime) -> Result<(), Error> {
        match self.me.upgrade() {
            Some(me) => me.with_run(rt, |_| ()),
            None => Err(not_running(&self.name)),
        }
    }

    fn send_back(&self, msg: BouncedMsg) -> Result<(), BouncedMsg> {
        let msg = match msg.downcast::<(Msg<S>, Option<String>)>() {
            Ok(m) => *m,
            Err(_) => {
                log::warn!(
                    "service `{}`: a handed-back action of another type",
                    self.name
                );
                return Ok(());
            }
        };
        match self.run.borrow().as_ref() {
            Some(run) if !*lock(&run.stopped) => {
                run.tx.send(msg).map_err(|e| Box::new(e.0) as BouncedMsg)
            }
            _ => Err(Box::new(msg)),
        }
    }

    fn poke_run(&self) {
        if let Some(run) = self.run.borrow().as_ref() {
            run.poke();
        }
    }
}

impl<S: Service> ClientInner<S> {
    /// Applies one patch a run sent, telling the observers and, when a
    /// tap is installed, the tap ([`Services::tap`]): the value it
    /// replaced is read first, only then.
    fn apply_tapped(&self, rt: &Runtime, p: &S::Patch, how: How) {
        let reg = self.reg.upgrade().filter(|r| r.tapped());
        let target = p.target();
        // What the patch replaces, read before it lands.
        let before = match (&reg, target) {
            (Some(reg), Target::Field(i)) => {
                reg.tap_reads.set(reg.tap_reads.get() + 1);
                let keyed = S::FIELDS.get(i).is_some_and(|f| f.keyed);
                Some(if keyed {
                    self.cells.keyed_items(rt, i).map(Data::List)
                } else {
                    rt.untrack(|rt| self.cells.read(rt, i))
                })
            }
            _ => None,
        };
        let applied = match self.cells.apply(rt, p, how) {
            Ok(applied) => applied,
            Err(e) => {
                log::warn!("{}: {e}", self.name);
                return;
            }
        };
        if let Some(applied) = &applied {
            for o in self.observers.borrow().iter() {
                o(rt, applied);
            }
        }
        let Some(reg) = reg else {
            return;
        };
        let initial = how == How::Initial;
        match (applied, target, before) {
            (Some(Applied::Keyed { field, diffs, .. }), _, Some(Ok(Data::List(old))))
                if !diffs.is_empty() =>
            {
                let name = S::FIELDS.get(field).map_or("", |f| f.name);
                let removed = removed_by(old, &diffs);
                reg.tell(
                    &self.name,
                    Change::Keyed {
                        field: name,
                        diffs: &diffs,
                        removed: &removed,
                        initial,
                        local: false,
                    },
                );
            }
            (Some(Applied::Event { event, args }), _, _) => {
                let name = S::EVENTS.get(event).map_or("", |e| e.name);
                reg.tell(
                    &self.name,
                    Change::Event {
                        event: name,
                        args: &args,
                    },
                );
            }
            (None, Target::Field(i), Some(Ok(old))) => {
                let Some(f) = S::FIELDS.get(i).filter(|f| !f.keyed) else {
                    return;
                };
                let Ok(new) = rt.untrack(|rt| self.cells.read(rt, i)) else {
                    return;
                };
                if new != old {
                    reg.tell(
                        &self.name,
                        Change::Field {
                            field: f.name,
                            old: &old,
                            new: &new,
                            initial,
                            local: false,
                        },
                    );
                }
            }
            _ => {}
        }
    }

    /// (services) Tells the tap of a local write to the item keyed `key`
    /// of keyed field `field`, which held `old` before it: the item it
    /// replaced, as an update at its index.
    fn tell_item_write(
        &self,
        rt: &Runtime,
        reg: &Registry,
        field: usize,
        key: &Data,
        old: Vec<Data>,
    ) {
        let Ok(new) = self.cells.keyed_items(rt, field) else {
            return;
        };
        let Some(index) = (0..new.len().min(old.len())).find(|&i| new[i] != old[i]) else {
            return;
        };
        let name = S::FIELDS.get(field).map_or("", |f| f.name);
        let diffs = [VecDiff::Update {
            index,
            key: key.clone(),
            value: new[index].clone(),
        }];
        let removed = [old[index].clone()];
        reg.tell(
            &self.name,
            Change::Keyed {
                field: name,
                diffs: &diffs,
                removed: &removed,
                initial: false,
                local: true,
            },
        );
    }

    /// Applies the envelopes the run has sent: all, or as many as
    /// [`PUMP`] takes, and the loop is woken for the rest.
    fn pump_envelopes(&self, rt: &Runtime) -> bool {
        let mut any = self.settle_ready(rt);
        let from = Instant::now();
        // The updates applied in this pump, told to the run only as the
        // pump ends ([`Cx::applied`]): what the run sends on hearing of
        // them is then applied in a later pump, never in this one.
        let mut applied = 0u64;
        let told = |applied: u64| {
            if applied > 0
                && let Some(run) = self.run.borrow().as_ref()
            {
                run.applied.send_modify(|n| *n += applied);
            }
        };
        loop {
            if applied > 0 && from.elapsed() > PUMP {
                told(applied);
                if let Some(reg) = self.reg.upgrade() {
                    reg.wake.wake();
                }
                return any;
            }
            let next = match self.run.borrow().as_ref() {
                Some(run) => run.rx.try_recv(),
                None => return any,
            };
            let env = match next {
                Ok(env) => env,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    told(applied);
                    return any;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    told(applied);
                    // No `Ended` came first: the body panicked.
                    let live = self.run.borrow().as_ref().is_some_and(|r| !r.ended);
                    if live {
                        self.diagnose(rt, "it stopped unexpectedly (a panic; see the log)", false);
                    }
                    self.ended(rt, true);
                    return any;
                }
            };
            any = true;
            match env {
                Envelope::Patches {
                    patches,
                    echo_of,
                    initial,
                } => {
                    self.reports.set(self.reports.get() + 1);
                    for p in &patches {
                        // Only the written field's patch answers the
                        // write (even before the service is ready: the
                        // answer is newer than its boot read); the rest
                        // are outside changes, or boot values.
                        let how = match echo_of {
                            Some((i, g)) if p.target() == Target::Field(i) => How::Report(Some(g)),
                            _ if initial => How::Initial,
                            _ => How::Report(None),
                        };
                        self.apply_tapped(rt, p, how);
                    }
                    applied += 1;
                }
                Envelope::Notice(m) => {
                    if let Some(run) = self.run.borrow_mut().as_mut() {
                        run.noticed = true;
                    }
                    self.diagnose(rt, &m, true)
                }
                Envelope::Resolved => {
                    if let Some(run) = self.run.borrow_mut().as_mut() {
                        run.noticed = false;
                    }
                    self.resolve();
                    self.resolve_failure(None);
                }
                Envelope::Warning(m) => self.diagnose_as(rt, &m, false, Raised::Once),
                Envelope::Failing(m) => self.diagnose_as(rt, &m, false, Raised::Failing),
                Envelope::Ready => {
                    // Ready without a notice (raised before readiness):
                    // the last notice no longer holds.
                    let resolves = match self.run.borrow_mut().as_mut() {
                        Some(run) => {
                            run.ready = true;
                            !run.noticed
                        }
                        None => false,
                    };
                    if resolves {
                        self.resolve();
                    }
                    // (build-ready) A run that is up and ready: an earlier
                    // run's failure no longer holds once it stays up.
                    if let Some(me) = self.me.upgrade() {
                        me.arm_settle(rt);
                    }
                    // `ready` turns true after the next flush, which
                    // takes the boot values as baselines; the loop is
                    // woken for the pump that sets it (once, not polled).
                    if self.run.borrow().is_some() {
                        self.ready_at.set(Some(rt.tick_seq()));
                        if let Some(reg) = self.reg.upgrade() {
                            reg.wake.wake();
                        }
                    }
                }
                Envelope::Unready => self.unready(rt),
                Envelope::Ended(r) => {
                    match &r {
                        Err(e) => self.diagnose(rt, e, false),
                        Ok(()) => {
                            self.resolve_failure(None);
                            *self.last_error.borrow_mut() = None;
                            self.resolve();
                        }
                    }
                    self.ended(rt, r.is_err())
                }
            }
        }
    }
}

/// The logic thread's handle on one service.
pub struct Client<S: Service>(Rc<ClientInner<S>>);

impl<S: Service> Clone for Client<S> {
    fn clone(&self) -> Self {
        Client(self.0.clone())
    }
}

impl<S: Service> fmt::Debug for Client<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("service", &self.0.name)
            .field("readers", &self.0.refs.get())
            .field("running", &self.running())
            .finish()
    }
}

impl<S: Service> Client<S> {
    /// The service's cells.
    pub fn cells(&self) -> &S::Cells {
        &self.0.cells
    }

    /// A reader came: the service starts on its first (or carries on if
    /// its stop was pending), and is visible.
    pub fn acquire(&self, rt: &Runtime) {
        let n = self.0.refs.get() + 1;
        self.0.refs.set(n);
        if n > 1 {
            return;
        }
        self.0.disarm_stop(rt);
        let running = self.0.run.borrow().as_ref().map(|r| r.ended);
        match running {
            Some(false) => {
                if let Some(run) = self.0.run.borrow().as_ref() {
                    run.send(Msg::Visible(true));
                }
            }
            // Ended by itself: a new reader starts it again.
            Some(true) => {
                self.0.disarm_retry(rt);
                self.0.stop(rt);
                self.0.start(rt);
            }
            None => {
                self.0.disarm_retry(rt);
                self.0.start(rt);
            }
        }
    }

    /// A visible reader of field `field` came (on top of
    /// [`Client::acquire`] of the service): a `#[store(stream)]` field's
    /// stream starts with its first ([`Cx::watched`]).
    pub fn acquire_field(&self, field: usize) {
        let Some(n) = self.0.field_refs.get(field) else {
            return;
        };
        n.set(n.get() + 1);
        if n.get() == 1 {
            self.watch(field, true);
        }
    }

    /// The matching release: the stream stops with the field's last
    /// visible reader (at once, not after the grace).
    pub fn release_field(&self, field: usize) {
        let Some(n) = self.0.field_refs.get(field) else {
            return;
        };
        if n.get() == 0 {
            return;
        }
        n.set(n.get() - 1);
        if n.get() == 0 {
            self.watch(field, false);
        }
    }

    /// Visible readers of field `field` now.
    pub fn field_readers(&self, field: usize) -> u32 {
        self.0.field_refs.get(field).map_or(0, Cell::get)
    }

    fn watch(&self, field: usize, on: bool) {
        let Some(info) = S::FIELDS.get(field) else {
            return;
        };
        if !info.stream {
            return;
        }
        if let Some(run) = self.0.run.borrow().as_ref()
            && !run.ended
        {
            run.send(Msg::Watch {
                field: info.name,
                on,
            });
        }
    }

    /// A reader left or was hidden: on the last, the service is not
    /// visible any more and stops [`STOP_GRACE`] later (unless acquired
    /// again first). Safe in scope cleanup (it disposes nothing).
    pub fn release(&self, rt: &Runtime) {
        let n = self.0.refs.get();
        if n == 0 {
            return;
        }
        self.0.refs.set(n - 1);
        if n > 1 {
            return;
        }
        if let Some(run) = self.0.run.borrow().as_ref() {
            run.send(Msg::Visible(false));
        }
        // Kept for a graph's history, it runs on, sampling at its hidden
        // period.
        if self.0.kept.get().is_none() {
            self.0.arm_stop(rt);
        }
    }

    /// (history) Keep the service running while no reader is visible,
    /// sampling every `every` (never faster than it does while visible):
    /// a `graph` in the loaded config keeps history of its values. It
    /// starts now if it is not running. `None` lets go: a service nobody
    /// reads then stops [`STOP_GRACE`] later, as after its last reader.
    /// The service is told with [`Msg::Keep`] ([`Cx::kept`]).
    pub fn keep(&self, rt: &Runtime, every: Option<Duration>) {
        if self.0.kept.replace(every) == every {
            return;
        }
        let state = self.0.run.borrow().as_ref().map(|r| r.ended);
        match (every, state) {
            (Some(_), Some(false)) => {
                self.0.disarm_stop(rt);
                if let Some(run) = self.0.run.borrow().as_ref() {
                    run.send(Msg::Keep(every));
                }
            }
            // Not running (or its body ended): it starts, hidden unless
            // read; a failed body backing off starts at its retry.
            (Some(_), _) => {
                self.0.disarm_stop(rt);
                if state == Some(true) && self.0.retry.get().is_some() {
                    return;
                }
                self.0.disarm_retry(rt);
                self.0.stop(rt);
                self.0.start(rt);
            }
            (None, _) => {
                if let Some(run) = self.0.run.borrow().as_ref()
                    && !run.ended
                {
                    run.send(Msg::Keep(None));
                }
                if self.0.refs.get() == 0 && self.0.run.borrow().is_some() {
                    self.0.arm_stop(rt);
                }
            }
        }
    }

    /// (history) How often it samples while hidden ([`Client::keep`]).
    pub fn kept(&self) -> Option<Duration> {
        self.0.kept.get()
    }

    /// (history) Say the service samples on a clock, every `every` while
    /// a reader is visible and at the larger of that and its kept period
    /// while kept with none: the builtins register cpu, memory and disk,
    /// a host its `from poll` services. A body that asks [`Cx::period`]
    /// (a [`crate::Ticker`] does) says so itself, before its first run's
    /// first tick; this says it from the start. `None`: unless its body
    /// asks, it reports its changes as they happen.
    pub fn polls(&self, every: Option<Duration>) {
        self.0.polls.set(every);
    }

    /// (history) How its values arrive now: `None` when each is taken as
    /// it changes (a visible reader holds it, or it reports changes as
    /// they happen), `Some(p)` when it polls every `p` with no visible
    /// reader, kept (`ServiceHost::sampled` on the language side).
    pub fn sampled(&self) -> Option<Duration> {
        if self.0.refs.get() > 0 {
            return None;
        }
        let clocked = match self.0.clocked.load(Ordering::Relaxed) {
            0 => None,
            n => Some(Duration::from_nanos(n)),
        };
        let polls = self.0.polls.get().or(clocked)?;
        Some(self.0.kept.get()?.max(polls))
    }

    /// Readers holding it now.
    pub fn readers(&self) -> u32 {
        self.0.refs.get()
    }

    /// Run it afresh: the current run (if any) stops now, and a new one
    /// starts at once when something reads it (a no-code service whose
    /// declaration a reload changed). Its cells keep their values until
    /// the new run reports.
    pub fn restart(&self, rt: &Runtime) {
        self.0.disarm_retry(rt);
        self.0.failures.set(0);
        self.0.stop(rt);
        // (build-ready review) What the old declaration's runs reported
        // does not hold for the new one.
        self.0.resolve_all(rt);
        self.0.cells.forget_echoes(rt);
        if self.0.refs.get() > 0 || self.0.kept.get().is_some() {
            self.0.disarm_stop(rt);
            self.0.start(rt);
        } else {
            self.0.disarm_stop(rt);
        }
    }

    /// Stop it now, whoever reads it (a no-code service whose declaration
    /// a reload removed): no grace, no retry; a notice it raised is
    /// resolved.
    pub fn stop_now(&self, rt: &Runtime) {
        self.0.disarm_retry(rt);
        self.0.disarm_stop(rt);
        self.0.failures.set(0);
        self.0.stop(rt);
        self.0.resolve_all(rt);
        self.0.cells.forget_echoes(rt);
    }

    /// Stop it now ([`Client::stop_now`]) and take it out of its
    /// [`Services`]: it is pumped no more and its cells are disposed (a
    /// no-code service a reload removed). Reading it afterwards fails.
    pub fn unregister(&self, rt: &Runtime) {
        self.stop_now(rt);
        if let Some(reg) = self.0.reg.upgrade() {
            let me: *const ClientInner<S> = Rc::as_ptr(&self.0);
            reg.members
                .borrow_mut()
                .retain(|m| !std::ptr::addr_eq(Rc::as_ptr(m), me));
        }
        if let Some(scope) = self.0.scope.take() {
            scope.dispose(rt);
        }
    }

    /// Its name ([`Services::register_as`]).
    pub fn name(&self) -> &str {
        &self.0.name
    }

    /// (service-ready) The language's `svc.ready`, read tracked: a run
    /// is up and has said it is ready ([`Cx::ready`]), and a flush has
    /// passed since its boot values. False before the first report, after
    /// [`Cx::unready`], and while no run is up.
    pub fn ready(&self, rt: &Runtime) -> bool {
        self.0.live.get(rt).unwrap_or(false)
    }

    /// The cell [`Client::ready`] reads (the edges a reader of `ready`
    /// is ranked by).
    pub fn ready_cell(&self) -> Signal<bool> {
        self.0.live
    }

    /// The service is running: started, not stopped, and its body has
    /// not ended.
    pub fn running(&self) -> bool {
        self.0.run.borrow().as_ref().is_some_and(|r| !r.ended)
    }

    /// How many times it started.
    pub fn starts(&self) -> u64 {
        self.0.starts.get()
    }

    /// How many observers ([`DynService::observe`]) it tells (tests).
    pub fn observers(&self) -> usize {
        self.0.observers.borrow().len()
    }

    /// How many times it stopped.
    pub fn stops(&self) -> u64 {
        self.0.stops.get()
    }

    /// How many updates (envelopes of patches) it has sent that were
    /// applied: a stream that stopped sends none.
    pub fn reports(&self) -> u64 {
        self.0.reports.get()
    }

    /// Set the cells as boot values (`on change` takes them as its
    /// baseline): a host's remembered values before the service first
    /// reports (the portal's last settings). The service starts from
    /// them.
    pub fn seed(&self, rt: &Runtime, f: impl FnOnce(&mut S)) -> Result<(), Error> {
        let old = self.0.cells.snapshot(rt)?;
        let mut new = old.clone();
        f(&mut new);
        let mut patches = Vec::new();
        S::diff(&old, &new, &mut patches);
        for p in &patches {
            if let Some(applied) = self.0.cells.apply(rt, p, How::Initial)? {
                for o in self.0.observers.borrow().iter() {
                    o(rt, &applied);
                }
            }
        }
        Ok(())
    }

    /// Send an action (a stopped service starts for it).
    pub fn act(&self, rt: &Runtime, action: S::Action) -> Result<(), Error> {
        self.act_with(rt, action, ActionCtx::default(), false)
    }

    /// (M5) [`Client::act`] from the handler `ctx` describes: sent now,
    /// or behind its invocation's xdg-activation token wait, with a
    /// token of its own when `token` (one of [`Service::ACTIVATION`])
    /// and the handler has a press (the `activation` module).
    pub fn act_with(
        &self,
        rt: &Runtime,
        action: S::Action,
        ctx: ActionCtx,
        token: bool,
    ) -> Result<(), Error> {
        self.act_inner(rt, action, ctx, token).map_err(|(e, _)| e)
    }

    /// [`Client::act_with`] from a handler: a service that cannot take
    /// it (its body failed and backs off) reports it as the action
    /// failing ([`Service::refused`]), never as the caller's error
    /// (spec.md 12; owner-testing gap 20), and a caller outside the
    /// program hears it through [`catch_refusals`] as `` `name`: why ``.
    /// True when a run took it.
    pub fn act_or_refuse(
        &self,
        rt: &Runtime,
        name: &str,
        action: S::Action,
        ctx: ActionCtx,
        token: bool,
    ) -> bool {
        let Err((e, a)) = self.act_inner(rt, action, ctx, token) else {
            return true;
        };
        self.0.refuse(rt, name, a.as_ref(), &e);
        CAUGHT.with(|c| {
            if let Some(v) = c.borrow_mut().as_mut() {
                v.push(format!("`{name}`: {e}"));
            }
        });
        false
    }

    /// [`Client::act_with`], handing the action back with the error when
    /// no run took it (what [`Service::refused`] reports it by).
    fn act_inner(
        &self,
        rt: &Runtime,
        action: S::Action,
        ctx: ActionCtx,
        token: bool,
    ) -> Result<(), (Error, Option<S::Action>)> {
        let reg = self.0.reg.upgrade();
        // Actions handed back before this one go first.
        if let Some(reg) = &reg {
            reg.redeliver(rt);
        }
        let got = self.0.with_run(rt, |run| {
            (run.tx.clone(), run.notify.clone(), run.stopped.clone())
        });
        let (tx, notify, stopped) = match got {
            Ok(r) => r,
            Err(e) => return Err((e, Some(action))),
        };
        // Where a send to a run that ended under it puts the action back.
        let back: Arc<Mutex<Option<S::Action>>> = Arc::default();
        let put_back = back.clone();
        // While anything is handed back ([`Registry::bounced`], any
        // service's), this action joins it at the back, sent now or later:
        // one held for its token may have been handed back (its run
        // stopped) on the shared runtime since the `redeliver` above, and
        // an action after it, of the same invocation and whichever service,
        // must not overtake it. With nothing handed back: sent now (`later`
        // false, on this thread), a run that cannot take it is the caller's
        // error, as before tokens; queued behind a token wait, the run may
        // end or be stopped before this goes, and the action is handed back
        // for the logic thread to send to the run up then.
        let bounced = reg
            .as_ref()
            .map_or_else(Bounced::default, |r| r.bounced.clone());
        let wake = reg.as_ref().map(|r| r.wake.clone());
        let id = self.0.id;
        let deliver: crate::activation::Deliver = Box::new(move |token, later| {
            let msg = (Msg::Action(action), token);
            let mut b = lock(&bounced);
            let sent = if !b.is_empty() || *lock(&stopped) {
                Err(msg)
            } else {
                tx.send(msg).map_err(|e| e.0)
            };
            let handed_back = match sent {
                Ok(()) => false,
                Err(msg) if !later && b.is_empty() => {
                    drop(b);
                    if let (Msg::Action(a), _) = msg {
                        *lock(&put_back) = Some(a);
                    }
                    poke(&notify);
                    return false;
                }
                Err(msg) => {
                    b.push_back(Bounce {
                        member: id,
                        msg: Box::new(msg),
                    });
                    true
                }
            };
            drop(b);
            if handed_back && let Some(w) = &wake {
                w.wake();
            }
            poke(&notify);
            true
        });
        let sent = match reg {
            Some(reg) => reg
                .order
                .submit(ctx, token, deliver, &|job| reg.shared_spawn(job)),
            None => deliver(None, false),
        };
        if sent {
            Ok(())
        } else {
            let action = lock(&back).take();
            Err((not_running(&self.0.name), action))
        }
    }

    /// Call an async method (a stopped service starts for it); the
    /// future completes with its answer.
    pub fn request(
        &self,
        rt: &Runtime,
        call: S::Call,
    ) -> Pin<Box<dyn Future<Output = Result<Data, String>>>> {
        let (tx, rx) = oneshot::channel();
        let sent = self
            .0
            .with_run(rt, |run| run.send(Msg::Call(call, Reply(tx))));
        let name = self.0.name.clone();
        Box::pin(async move {
            match sent {
                Ok(true) => {}
                Ok(false) => return Err(not_running(&name).to_string()),
                Err(e) => return Err(e.to_string()),
            }
            rx.await
                .unwrap_or_else(|_| Err(format!("`{name}` stopped before answering")))
        })
    }

    /// This client as a [`DynService`].
    pub fn dynamic(&self) -> Rc<dyn DynService> {
        Rc::new(self.clone())
    }
}

/// The keyed fields of `S` and the record each hands out (`[Workspace]`
/// is `Workspace`).
fn keyed_records<S: Service>() -> Vec<(usize, String)> {
    S::FIELDS
        .iter()
        .enumerate()
        .filter(|(_, f)| f.keyed)
        .filter_map(|(i, f)| {
            let ty = (f.ty)();
            let rec = ty.strip_prefix('[')?.strip_suffix(']')?.to_string();
            Some((i, rec))
        })
        .collect()
}

/// The run's channel closed under a message: its body just ended.
fn not_running(name: &str) -> Error {
    Error::failed(format!("`{name}` is not running (it stopped)"))
}

/// A service as the language side drives it, by field index and name
/// with [`Data`] values: what the binary's `ServiceHost` adapter wraps.
/// Every [`Client`] is one.
pub trait DynService {
    fn name(&self) -> &'static str;
    /// Its schema text.
    fn schema(&self) -> &'static str;
    fn fields(&self) -> &'static [FieldInfo];
    fn events(&self) -> &'static [EventInfo];
    /// Its action names.
    fn actions(&self) -> &'static [&'static str];
    /// Its async method names.
    fn methods(&self) -> &'static [&'static str];
    /// Its actions, with their arities and item records.
    fn action_sigs(&self) -> Vec<CallSig>;
    /// Its async methods, with their arities and item records.
    fn method_sigs(&self) -> Vec<CallSig>;
    /// The record types of its items: those its keyed lists hand out
    /// (their `rw` fields are written through [`DynService::write_item`])
    /// and those its actions and async methods are called on. The
    /// language side routes item writes and item calls here by them.
    fn item_records(&self) -> Vec<String>;
    /// Field `field`, tracked.
    fn read(&self, rt: &Runtime, field: usize) -> Result<Data, Error>;
    /// The core nodes behind field `field`.
    fn ids(&self, field: usize) -> Vec<NodeId>;
    /// A keyed field's items, untracked.
    fn keyed_items(&self, rt: &Runtime, field: usize) -> Result<Vec<Data>, Error>;
    /// Write `value` at `path` below field `field` (applied at once, sent
    /// to the service tagged; its echo is ignored).
    fn write(&self, rt: &Runtime, field: usize, path: &[Step], value: Data) -> Result<(), Error>;
    /// Write `value` at `path` below `item`, an item of record `record`
    /// one of its keyed lists holds (`s.volume = 0.5` for `s` in
    /// `audio.sinks`): the list holding the item's key is updated at once
    /// and the write sent to the service with the key
    /// ([`Write::key`](crate::Write::key)); the item's echoes are ignored.
    fn write_item(
        &self,
        rt: &Runtime,
        record: &str,
        item: &Data,
        path: &[Step],
        value: Data,
    ) -> Result<(), Error>;
    /// Run action `name` (on `item` for an item's action), from the
    /// handler `ctx` describes (M5: its order and xdg-activation token,
    /// the `activation` module).
    fn action(
        &self,
        rt: &Runtime,
        name: &str,
        item: Option<&Data>,
        args: &[Data],
        ctx: ActionCtx,
    ) -> Result<(), Error>;
    /// A `fn` method, computed on the logic thread; `None`: none such.
    fn call(&self, rt: &Runtime, method: &str, args: &[Data]) -> Option<Result<Data, Error>>;
    /// An async method: the future completes with the service's answer.
    fn fetch(
        &self,
        rt: &Runtime,
        method: &str,
        args: &[Data],
    ) -> Pin<Box<dyn Future<Output = Result<Data, String>>>>;
    fn acquire(&self, rt: &Runtime);
    fn release(&self, rt: &Runtime);
    /// (history) [`Client::keep`].
    fn keep(&self, rt: &Runtime, every: Option<Duration>);
    /// (history) [`Client::kept`].
    fn kept(&self) -> Option<Duration>;
    /// (history) [`Client::sampled`].
    fn sampled(&self) -> Option<Duration>;
    /// A visible reader of field `field` came ([`Client::acquire_field`]).
    fn acquire_field(&self, field: usize);
    /// It left or was hidden ([`Client::release_field`]).
    fn release_field(&self, field: usize);
    fn readers(&self) -> u32;
    fn running(&self) -> bool;
    /// (service-ready) [`Client::ready`], tracked.
    fn ready(&self, rt: &Runtime) -> bool;
    /// The cell [`DynService::ready`] reads.
    fn ready_id(&self) -> NodeId;
    fn starts(&self) -> u64;
    /// Called with every keyed change and event applied from now on.
    fn observe(&self, f: Observer);
}

impl<S: Service> DynService for Client<S> {
    fn name(&self) -> &'static str {
        S::NAME
    }

    fn schema(&self) -> &'static str {
        S::schema()
    }

    fn fields(&self) -> &'static [FieldInfo] {
        S::FIELDS
    }

    fn events(&self) -> &'static [EventInfo] {
        S::EVENTS
    }

    fn actions(&self) -> &'static [&'static str] {
        <S::Action as FromCall>::NAMES
    }

    fn methods(&self) -> &'static [&'static str] {
        <S::Call as FromCall>::NAMES
    }

    fn action_sigs(&self) -> Vec<CallSig> {
        <S::Action as FromCall>::signatures()
    }

    fn method_sigs(&self) -> Vec<CallSig> {
        <S::Call as FromCall>::signatures()
    }

    fn item_records(&self) -> Vec<String> {
        let mut v: Vec<String> = keyed_records::<S>().into_iter().map(|(_, r)| r).collect();
        v.extend(<S::Action as FromCall>::item_records());
        v.extend(<S::Call as FromCall>::item_records());
        v.sort();
        v.dedup();
        v
    }

    fn read(&self, rt: &Runtime, field: usize) -> Result<Data, Error> {
        self.0.cells.read(rt, field)
    }

    fn ids(&self, field: usize) -> Vec<NodeId> {
        self.0.cells.ids(field)
    }

    fn keyed_items(&self, rt: &Runtime, field: usize) -> Result<Vec<Data>, Error> {
        self.0.cells.keyed_items(rt, field)
    }

    fn write(&self, rt: &Runtime, field: usize, path: &[Step], value: Data) -> Result<(), Error> {
        let Some(info) = S::FIELDS.get(field) else {
            return Err(Error::failed(format!(
                "`{}` has no field #{field}",
                S::NAME
            )));
        };
        // A stopped service starts for the write; one that cannot run
        // drops it (spec.md 12: a service failure is no fault).
        if let Err(e) = self.0.with_run(rt, |_| ()) {
            self.0.dropped_write(info.name, &e);
            return Ok(());
        }
        // (services) With a tap installed the field's value before the
        // write is read too: the write is told as the change it makes.
        // A write of the field whole reads it for the tap alone: a read
        // that fails leaves the write as it is untapped, and untold
        // (`write_item` reads so too). A write below it needs the value.
        let reg = self.0.reg.upgrade().filter(|r| r.tapped());
        if let Some(reg) = &reg {
            reg.tap_reads.set(reg.tap_reads.get() + 1);
        }
        let before = if path.is_empty() {
            reg.as_ref()
                .and_then(|_| rt.untrack(|rt| self.0.cells.read(rt, field)).ok())
        } else {
            Some(rt.untrack(|rt| self.0.cells.read(rt, field))?)
        };
        let whole = match (&before, path.is_empty()) {
            (Some(cur), false) => cur
                .with_path(path, value.clone())
                .map_err(|e| Error::failed(format!("{}.{}: {e}", S::NAME, info.name)))?,
            _ => value.clone(),
        };
        let (steps, name, sent_whole) = (path.to_vec(), info.name, whole.clone());
        let me = Rc::downgrade(&self.0);
        self.0.cells.write(
            rt,
            field,
            &whole,
            Box::new(move |rt, generation| {
                if let Some(c) = me.upgrade() {
                    c.deliver(
                        rt,
                        Write {
                            field: name,
                            key: None,
                            path: steps,
                            value,
                            field_value: sent_whole,
                            held: None,
                            generation,
                        },
                    );
                }
            }),
        )?;
        if let (Some(reg), Some(old)) = (reg, before)
            && old != whole
        {
            reg.tell(
                &self.0.name,
                Change::Field {
                    field: info.name,
                    old: &old,
                    new: &whole,
                    initial: false,
                    local: true,
                },
            );
        }
        Ok(())
    }

    fn write_item(
        &self,
        rt: &Runtime,
        record: &str,
        item: &Data,
        path: &[Step],
        value: Data,
    ) -> Result<(), Error> {
        let lists: Vec<usize> = keyed_records::<S>()
            .into_iter()
            .filter(|(_, r)| r == record)
            .map(|(i, _)| i)
            .collect();
        let Some(&first) = lists.first() else {
            return Err(Error::failed(format!(
                "`{}` hands out no `{record}` items",
                S::NAME
            )));
        };
        let key_name = S::FIELDS[first].key.unwrap_or("id");
        let key = record_field(item, record, key_name)
            .map_err(|e| Error::failed(format!("{}: {e}", S::NAME)))?
            .clone();
        // A stopped service starts for the write; one that cannot run
        // drops it, as a plain field's.
        if let Err(e) = self.0.with_run(rt, |_| ()) {
            self.0.dropped_write(S::FIELDS[first].name, &e);
            return Ok(());
        }
        let mut last = None;
        // (services) With a tap installed the write is told as the
        // change it makes to the list that took it.
        let reg = self.0.reg.upgrade().filter(|r| r.tapped());
        for i in lists {
            let before = match &reg {
                Some(reg) => {
                    reg.tap_reads.set(reg.tap_reads.get() + 1);
                    self.0.cells.keyed_items(rt, i).ok()
                }
                None => None,
            };
            let (name, me, key2) = (S::FIELDS[i].name, Rc::downgrade(&self.0), key.clone());
            let (path2, value2, held) = (path.to_vec(), value.clone(), item.clone());
            let send: crate::store::SendItemWrite = Box::new(move |rt, index, item, generation| {
                let Some(c) = me.upgrade() else {
                    return;
                };
                // The language side mirrors the item at once.
                let applied = Applied::Keyed {
                    field: i,
                    diffs: vec![strand_core::VecDiff::Update {
                        index,
                        key: key2.clone(),
                        value: item.clone(),
                    }],
                    initial: false,
                };
                for o in c.observers.borrow().iter() {
                    o(rt, &applied);
                }
                c.deliver(
                    rt,
                    Write {
                        field: name,
                        key: Some(key2),
                        path: path2,
                        value: value2,
                        field_value: item,
                        held: Some(Box::new(held)),
                        generation,
                    },
                );
            });
            // The list holding the key takes it (`sinks` or `sources`).
            match self.0.cells.write_item(rt, i, &key, path, &value, send) {
                Ok(()) => {
                    if let (Some(reg), Some(old)) = (&reg, before) {
                        self.0.tell_item_write(rt, reg, i, &key, old);
                    }
                    return Ok(());
                }
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| Error::failed(format!("no `{record}` to write"))))
    }

    fn action(
        &self,
        rt: &Runtime,
        name: &str,
        item: Option<&Data>,
        args: &[Data],
        ctx: ActionCtx,
    ) -> Result<(), Error> {
        let a = <S::Action as FromCall>::from_call(name, item, args)
            .map_err(|e| Error::failed(format!("{}.{name}: {e}", S::NAME)))?;
        self.act_or_refuse(rt, name, a, ctx, S::ACTIVATION.contains(&name));
        Ok(())
    }

    fn call(&self, rt: &Runtime, method: &str, args: &[Data]) -> Option<Result<Data, Error>> {
        S::call(&self.0.cells, rt, method, args)
    }

    fn fetch(
        &self,
        rt: &Runtime,
        method: &str,
        args: &[Data],
    ) -> Pin<Box<dyn Future<Output = Result<Data, String>>>> {
        match <S::Call as FromCall>::from_call(method, None, args) {
            Ok(c) => self.request(rt, c),
            Err(e) => {
                let msg = format!("{}.{method}: {e}", S::NAME);
                Box::pin(async move { Err(msg) })
            }
        }
    }

    fn acquire(&self, rt: &Runtime) {
        Client::acquire(self, rt);
    }

    fn release(&self, rt: &Runtime) {
        Client::release(self, rt);
    }

    fn keep(&self, rt: &Runtime, every: Option<Duration>) {
        Client::keep(self, rt, every);
    }

    fn kept(&self) -> Option<Duration> {
        Client::kept(self)
    }

    fn sampled(&self) -> Option<Duration> {
        Client::sampled(self)
    }

    fn acquire_field(&self, field: usize) {
        Client::acquire_field(self, field);
    }

    fn release_field(&self, field: usize) {
        Client::release_field(self, field);
    }

    fn readers(&self) -> u32 {
        Client::readers(self)
    }

    fn running(&self) -> bool {
        Client::running(self)
    }

    fn ready(&self, rt: &Runtime) -> bool {
        Client::ready(self, rt)
    }

    fn ready_id(&self) -> NodeId {
        self.0.live.id()
    }

    fn starts(&self) -> u64 {
        Client::starts(self)
    }

    fn observe(&self, f: Observer) {
        self.0.observers.borrow_mut().push(f);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (final-review) A shared thread that ends as it should is not lost; one
    /// a panic ends is.
    #[test]
    fn a_shared_thread_that_panics_is_lost() {
        let end = |job: Option<Job>| {
            let mut shared = Shared::start().unwrap();
            if let Some(job) = job {
                assert!(shared.spawn(job));
            } else {
                shared.jobs.take();
            }
            let _ = shared.thread.take().unwrap().join();
            services_lost()
        };
        assert!(!end(None));
        assert!(end(Some(Box::new(|| panic!("a job's own")))));
    }

    /// (final-review) What the services held is dropped inside the runtime
    /// when a panic ends their thread: a D-Bus connection spawns its cleanup
    /// there, and outside it a second panic ended the whole process.
    #[test]
    fn a_shared_thread_that_panics_ends_alone() {
        struct Connection(std::sync::mpsc::Sender<()>);
        impl Drop for Connection {
            fn drop(&mut self) {
                tokio::spawn(async {});
                let _ = self.0.send(());
            }
        }
        let mut shared = Shared::start().unwrap();
        let (dropped_tx, dropped) = std::sync::mpsc::channel();
        assert!(shared.spawn(Box::new(move || {
            let held = Connection(dropped_tx);
            Box::pin(async move {
                let _held = held;
                std::future::pending::<()>().await
            })
        })));
        assert!(shared.spawn(Box::new(|| panic!("a job's own"))));
        let _ = shared.thread.take().unwrap().join();
        assert!(dropped.try_recv().is_ok());
        assert!(services_lost());
    }

    /// (audit-runtime-bound) Blocking work still running on the shared
    /// runtime does not hold the shutdown longer than its bound.
    #[test]
    fn shutdown_does_not_wait_out_stuck_blocking_work() {
        let rt = Runtime::new();
        let services = Services::new(&rt, Buses::none(), || {});
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let _stop = services
            .spawn_task(move |_| async move {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = started_tx.send(());
                    std::thread::sleep(Duration::from_secs(30));
                })
                .await;
            })
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let t = Instant::now();
        services.shutdown();
        let took = t.elapsed();
        assert!(
            took < FINALIZE_LIMIT + JOIN_LIMIT + Duration::from_secs(1),
            "took {took:?}"
        );
    }
}
