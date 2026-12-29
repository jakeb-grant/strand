//! The `strand-pipewire` thread: one PipeWire main loop, iterated by hand.
//!
//! Every PipeWire callback only queues a [`Work`] item (owned data), and
//! the [`Driver`] handles the queue after each loop iteration with plain
//! `&mut self`: no shared mutable state between callbacks, no re-entrancy
//! (a stream's `connect` may call its listener at once; that only queues),
//! and one published batch per burst of events.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::{CString, OsString};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pipewire::context::ContextRc;
use pipewire::core::{CoreRc, PW_ID_CORE};
use pipewire::device::{Device, DeviceListener};
use pipewire::loop_::{IoSource, Loop, Timeout, TimerSource};
use pipewire::main_loop::MainLoopRc;
use pipewire::metadata::{Metadata, MetadataListener};
use pipewire::node::{Node, NodeChangeMask, NodeListener};
use pipewire::properties::PropertiesBox;
use pipewire::registry::{GlobalObject, RegistryRc};
use pipewire::spa::param::ParamType;
use pipewire::spa::pod::Pod;
use pipewire::spa::support::system::IoFlags;
use pipewire::types::ObjectType;
use rustix::fs::inotify;

use super::errors::Errors;
use super::meter::{Meter, MeterEvent, MeterTarget, retry_delay};
use super::model::{
    AudioChange, AudioDevice, AudioProfile, AudioState, AudioStream, Direction, LevelTarget,
    Publisher, StreamDirection, VideoSource, VideoStream, icon, linear, perceptual,
};
use super::pod::{
    self, Availability, Props, Route, default_name, default_value, select_profile_pod,
};
use super::{AudioAction, AudioConfig, AudioError, Cmd, DeviceRef, Follow, Host};

/// The first wait after a lost or refused connection.
const FIRST: Duration = Duration::from_millis(100);
/// The longest wait between attempts. Once the doubling passes it and the
/// socket's directory is watched, attempts wait for the socket to appear.
const MAX: Duration = Duration::from_secs(10);

/// The shortest time between two readings of one meter (60 per second):
/// readings in between are held, the loudest peak per channel kept.
pub const FRAME: Duration = Duration::from_micros(16_667);

/// How many of its last volume writes a device remembers, so the echo of
/// any of them reads back as written: as many as the store keeps pending
/// (`strand_core::echo::MAX_PENDING_ECHOES`). A volume on the 1/10 000
/// grid reads back as written also once forgotten ([`perceptual`]).
pub const ECHOES: usize = 64;

/// How long a new connection's first state waits for the session
/// manager (its `default` metadata, and the defaults shown before the
/// loss), and how long the last defaults stay shown after the metadata
/// leaves.
pub const SETTLE: Duration = Duration::from_secs(3);

/// How long after a sign that a `default` metadata update may have been
/// lost the thread reads the metadata again (binds it afresh: the session
/// manager replays every key to a new binding).
///
/// PipeWire (`module-metadata`, 1.0.5 and still upstream) forwards no
/// property event to a binding that is already set up while another
/// client's bind of the same metadata waits for the session manager's
/// pong (`impl->pending`): a default changed in that window never reaches
/// this thread, while the new client (`wpctl`, `pw-metadata`) reads it.
/// The signs: a client comes or goes (a client binds the metadata soon
/// after it connects, and command-line tools bind it and leave at once),
/// or an effective default is cleared (WirePlumber clears both keys and
/// sets them again within milliseconds when it rescans; the set is the
/// event a window drops). One read per burst, this long after its first
/// sign. Nearly every connection reads again once: the service's own
/// client is a client that comes, seen after the metadata is bound when
/// its id is above the metadata's (registry globals come in id order). A
/// read again waits until the first read (the sync after the first bind)
/// is back, pushed back this long each time, so the first state never
/// goes out between a replaced binding's sync and the replay;
/// decisions.md, laptop-flakes.
pub const REREAD: Duration = Duration::from_millis(250);

/// How long a connection's first sync may take: a daemon that accepted
/// the connection but has not answered by then (a socket-activated
/// `pipewire.service` that is slow to start or keeps failing) counts as
/// lost, and the thread reconnects. Until its first sync is back a
/// connection publishes nothing, so the devices shown before stay.
pub const UNANSWERED: Duration = Duration::from_secs(6);

/// How long an action waits for a connection when there is none (the
/// thread just started, or the daemon went away): it runs once the next
/// connection's first state is out, or answers `NotConnected`.
pub const GRACE: Duration = Duration::from_secs(2);

/// The most actions that wait for a connection; more are refused.
const QUEUED: usize = 64;

/// How close (on the perceptual scale) a reported volume may be to a
/// written one and still read as it: a card's route quantizes to its
/// mixer's steps.
const ECHO_TOLERANCE: f64 = 0.005;

/// The callbacks' queue.
pub(crate) type Queue = Rc<RefCell<VecDeque<Work>>>;

/// What a callback hands the driver. `session` is the connection's number:
/// work queued by a connection that has since been dropped is ignored.
pub(crate) enum Work {
    Cmd(Cmd),
    Global {
        session: u64,
        global: GlobalObject<PropertiesBox>,
    },
    GlobalRemove {
        session: u64,
        id: u32,
    },
    NodeInfo {
        session: u64,
        id: u32,
        name: Option<String>,
        description: Option<String>,
        /// Its place on a card: the route link and (audio-routing) the
        /// card it belongs to (its `device.id`), when its properties
        /// changed ([`node_place`]).
        place: Option<(Option<RouteLink>, Option<u32>)>,
        /// (services-round) What a stream's or a video node's info says,
        /// when its properties changed (a later info event without
        /// `PROPS` in its mask carries none of them).
        props: Option<NodeProps>,
    },
    /// A device's `Route` param info flags (they change, the serial bit
    /// toggling, whenever its routes change), and (audio-routing) its
    /// `EnumProfile` and `Profile` ones.
    DeviceInfo {
        session: u64,
        id: u32,
        route_flags: Option<u32>,
        enum_flags: Option<u32>,
        active_flags: Option<u32>,
    },
    /// (audio-routing) One of a device's profiles, or its active one.
    DeviceProfile {
        session: u64,
        id: u32,
        param: ProfileParam,
    },
    DeviceRoute {
        session: u64,
        id: u32,
        route: Route,
    },
    NodeProps {
        session: u64,
        id: u32,
        props: Props,
    },
    Meta {
        session: u64,
        /// The binding it came from ([`MetaEntry::binding`]): one replaced
        /// by a read again is not heard any more.
        binding: u64,
        subject: u32,
        key: Option<String>,
        value: Option<String>,
    },
    Done {
        session: u64,
        seq: i32,
    },
    CoreError {
        session: u64,
        id: u32,
        res: i32,
        message: String,
    },
    Retry,
    SocketAppeared,
    /// The socket directory's watch ended (the directory went away).
    WatchGone(i32),
    /// The meters' frame timer.
    Flush,
    /// A meter's data thread heard sound.
    MetersWake,
    /// The deadline timer (settling, kept defaults, waiting actions,
    /// meter retries).
    Deadline,
    Meter {
        meter: u64,
        event: MeterEvent,
    },
}

/// The thread's body: the PipeWire loop on the calling thread until a
/// [`Cmd::Stop`] (from the channel, or from the host's
/// [`Host::poll`]). No loop or context (PipeWire's library failed): the
/// host is given the defaults and the error is returned.
pub(crate) fn run(
    config: AudioConfig,
    follow: Follow,
    host: Box<dyn Host>,
    rx: pipewire::channel::Receiver<Cmd>,
) -> Result<(), String> {
    pipewire::init();
    let mut host = host;
    let mainloop = match MainLoopRc::new(None) {
        Ok(m) => m,
        Err(e) => {
            host.changes(Publisher::new().publish(AudioState::default()));
            return Err(format!("cannot create a PipeWire loop: {e}"));
        }
    };
    let context = match ContextRc::new(&mainloop, None) {
        Ok(c) => c,
        Err(e) => {
            host.changes(Publisher::new().publish(AudioState::default()));
            return Err(format!("cannot create a PipeWire context: {e}"));
        }
    };
    let q: Queue = Rc::default();
    let lp = mainloop.loop_();
    let _cmds = rx.attach(lp, {
        let q = q.clone();
        move |cmd| q.borrow_mut().push_back(Work::Cmd(cmd))
    });
    let timer = lp.add_timer({
        let q = q.clone();
        move |_| q.borrow_mut().push_back(Work::Retry)
    });
    let flush = lp.add_timer({
        let q = q.clone();
        move |_| q.borrow_mut().push_back(Work::Flush)
    });
    let deadline = lp.add_timer({
        let q = q.clone();
        move |_| q.borrow_mut().push_back(Work::Deadline)
    });
    // The meters' data threads write it on the first sound after a read.
    let wake = rustix::event::eventfd(
        0,
        rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
    )
    .map_err(|e| log::warn!("audio: no eventfd, so no peak meters: {e}"))
    .ok()
    .map(Arc::new);
    let _wake_source = wake.as_ref().map(|fd| {
        let q = q.clone();
        lp.add_io(WakeFd(fd.clone()), IoFlags::IN, move |fd| {
            let mut buf = [0u8; 8];
            let _ = rustix::io::read(&*fd.0, &mut buf);
            q.borrow_mut().push_back(Work::MetersWake);
        })
    });

    let mut driver = Driver {
        config,
        follow,
        streams: false,
        q,
        lp,
        context,
        timer: &timer,
        flush: &flush,
        flush_at: None,
        deadline: &deadline,
        deadline_at: None,
        wake,
        watch: None,
        watch_source: None,
        watch_failed: false,
        host,
        session: None,
        sessions: 0,
        publisher: Publisher::new(),
        dirty: false,
        meters_dirty: false,
        out: Vec::new(),
        backoff: FIRST,
        wanted: BTreeSet::new(),
        meters: 0,
        queued: VecDeque::new(),
        grace_until: Instant::now() + GRACE,
        quit: false,
    };
    driver.ensure_watch();
    driver.connect();
    driver.drain();
    while !driver.quit {
        lp.iterate(Timeout::Infinite);
        driver.drain();
    }
    for (_, reply) in driver.queued.drain(..) {
        let _ = reply.send(Err(AudioError::NotConnected));
    }
    // The session (its streams, proxies and core) goes before the loop's
    // sources, the context and the loop.
    drop(driver);
    Ok(())
}

/// The inotify fd, shared by the loop's io source and the driver.
struct WatchFd(Rc<OwnedFd>);

impl AsRawFd for WatchFd {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

/// The meters' eventfd, shared with their data threads.
struct WakeFd(Arc<OwnedFd>);

impl AsRawFd for WakeFd {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

/// Watches the socket's directory while disconnected, so a restarted
/// daemon is reached at once without polling.
struct SocketWatch {
    fd: Rc<OwnedFd>,
    dir: PathBuf,
    name: OsString,
    wd: Option<i32>,
}

/// Sockets whose watch gets no inotify instance, as with the per-user
/// instance limit reached ([`deny_inotify`]).
static NO_INOTIFY: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Tests of the fallback without inotify: while denied, a thread
/// connecting to `remote` (its [`AudioConfig::remote`]) cannot create
/// the socket watch's inotify instance (`EMFILE`, as with the per-user
/// instance limit reached). Other threads are not affected.
#[doc(hidden)]
pub fn deny_inotify(remote: &str, deny: bool) {
    let mut denied = NO_INOTIFY.lock().unwrap_or_else(|e| e.into_inner());
    denied.retain(|r| r != remote);
    if deny {
        denied.push(remote.to_owned());
    }
}

fn inotify_init(remote: Option<&str>) -> rustix::io::Result<OwnedFd> {
    let denied = NO_INOTIFY.lock().unwrap_or_else(|e| e.into_inner());
    if remote.is_some_and(|r| denied.iter().any(|d| d == r)) {
        return Err(rustix::io::Errno::MFILE);
    }
    drop(denied);
    inotify::init(inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK)
}

impl SocketWatch {
    /// The watch of the socket's directory (not yet watching): `None`
    /// when the socket has no path to watch (no runtime directory), an
    /// error when inotify gives no instance.
    fn new(remote: Option<&str>) -> Option<rustix::io::Result<SocketWatch>> {
        let (dir, name) = socket_path(remote)?;
        Some(inotify_init(remote).map(|fd| SocketWatch {
            fd: Rc::new(fd),
            dir,
            name,
            wd: None,
        }))
    }

    fn watch(&mut self) -> bool {
        if self.wd.is_none() {
            match inotify::add_watch(
                &*self.fd,
                &self.dir,
                inotify::WatchFlags::CREATE | inotify::WatchFlags::MOVED_TO,
            ) {
                Ok(wd) => self.wd = Some(wd),
                Err(e) => log::debug!("audio: cannot watch {}: {e}", self.dir.display()),
            }
        }
        self.wd.is_some()
    }

    /// The socket is not there (so only its creation can bring the daemon
    /// back). Any other answer (it exists, or cannot be checked) is not.
    fn socket_missing(&self) -> bool {
        std::fs::symlink_metadata(self.dir.join(&self.name))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    }

    /// Watch `wd` ended; true if it was ours.
    fn gone(&mut self, wd: i32) -> bool {
        if self.wd == Some(wd) {
            self.wd = None;
            return true;
        }
        false
    }

    fn unwatch(&mut self) {
        if let Some(wd) = self.wd.take() {
            let _ = inotify::remove_watch(&*self.fd, wd);
        }
        // Events already queued are dropped with the watch's removal; any
        // left are read and ignored by the next callback.
    }
}

/// The directory and file name of the PipeWire socket, as PipeWire
/// resolves them: an absolute remote as is, else the remote (or
/// `$PIPEWIRE_REMOTE`, or `pipewire-0`) in `$PIPEWIRE_RUNTIME_DIR`, else
/// `$XDG_RUNTIME_DIR`.
fn socket_path(remote: Option<&str>) -> Option<(PathBuf, OsString)> {
    let name: OsString = match remote {
        Some(r) => r.into(),
        None => std::env::var_os("PIPEWIRE_REMOTE").unwrap_or_else(|| "pipewire-0".into()),
    };
    let path = PathBuf::from(&name);
    if path.is_absolute() {
        return Some((path.parent()?.to_path_buf(), path.file_name()?.to_owned()));
    }
    let dir = std::env::var_os("PIPEWIRE_RUNTIME_DIR")
        .filter(|d| !d.is_empty())
        .or_else(|| std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()))?;
    let full = PathBuf::from(dir).join(path);
    Some((full.parent()?.to_path_buf(), full.file_name()?.to_owned()))
}

/// What the queued inotify events said.
#[derive(Debug, Default, PartialEq)]
struct Seen {
    /// One named the socket, or the queue overflowed (events were lost:
    /// one may have been the socket's).
    hit: bool,
    /// Watches that ended (`IN_IGNORED`: the directory went away, or we
    /// removed it).
    gone: Vec<i32>,
}

/// Reads every queued inotify event.
fn drain_inotify(fd: &OwnedFd, name: &OsString) -> Seen {
    let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
    let mut reader = inotify::Reader::new(fd.as_fd(), &mut buf);
    let mut seen = Seen::default();
    // Bounded: a reader that keeps failing never spins.
    for _ in 0..4096 {
        match reader.next() {
            Ok(ev) => seen.add(ev.wd(), ev.events(), ev.file_name(), name),
            Err(_) => break,
        }
    }
    seen
}

impl Seen {
    fn add(
        &mut self,
        wd: i32,
        events: inotify::ReadFlags,
        file: Option<&std::ffi::CStr>,
        name: &OsString,
    ) {
        use std::os::unix::ffi::OsStrExt;
        if events.contains(inotify::ReadFlags::QUEUE_OVERFLOW)
            || file.map(|n| n.to_bytes()) == Some(name.as_bytes())
        {
            self.hit = true;
        }
        if events.contains(inotify::ReadFlags::IGNORED) {
            self.gone.push(wd);
        }
    }
}

/// One connection to the daemon and what it follows.
struct Session {
    number: u64,
    // Drop order: meters (streams) and their connection, proxies and
    // listeners, then the registry and the core.
    meters: Vec<Meter>,
    /// The meters' own connection, made with the first meter: a stream
    /// never rides `core`, the connection that binds the `default`
    /// metadata.
    ///
    /// PipeWire (1.0.5) stops reading a client while that client waits
    /// for another's pong. A bind of the session manager's metadata
    /// waits for the session manager's (`module-metadata`), and the
    /// session manager setting a stream's format waits for the stream's
    /// client (`node_set_param`). One client doing both, each waits for
    /// the other for good: WirePlumber links nothing more, every program
    /// that binds the metadata hangs (`wpctl`, `pw-cli`, a mixer), and
    /// the session is deaf until this client leaves. It took a meter
    /// starting within the milliseconds of a metadata read ([`REREAD`]):
    /// three runs in a hundred of the audio tests on a loaded machine
    /// (decisions.md nightly-green).
    meter_core: Option<CoreRc>,
    nodes: BTreeMap<u32, NodeEntry>,
    /// (services-round) Every program's audio stream node the registry
    /// announced, bound (into `nodes`) only while streams are followed.
    stream_globals: BTreeMap<u32, GlobalObject<PropertiesBox>>,
    /// (services-round) The video sources and the streams that take
    /// video ([`Follow::Video`]).
    video: BTreeMap<u32, VideoNode>,
    /// (services-round) Every link's output and input node: the video
    /// streams' sources, and (audio-routing) the device a program's audio
    /// stream plays to or records from.
    links: BTreeMap<u32, (u32, u32)>,
    devices: BTreeMap<u32, DeviceEntry>,
    metadata: Option<MetaEntry>,
    _registry_listener: pipewire::registry::Listener,
    registry: RegistryRc,
    _core_listener: pipewire::core::Listener,
    _core_errors: Errors,
    core: CoreRc,
    defaults: Defaults,
    /// The defaults shown before (the last connection's, or this one's
    /// before its metadata left), used while the current ones name no
    /// device, until the deadline.
    held: Option<Held>,
    /// The connection's first sync has come back.
    initial_done: bool,
    /// The sync after the latest bind, until it comes back.
    awaiting: Option<i32>,
    /// The sync after binding the `default` metadata, until it comes back
    /// (its properties are read then).
    meta_sync: Option<i32>,
    meta_ready: bool,
    /// When to read the `default` metadata again ([`REREAD`]).
    reread_at: Option<Instant>,
    /// A read again in flight: the sync after its bind, and the keys
    /// replayed so far. They replace `defaults` whole when the sync comes
    /// back, so a key cleared in a lost update is cleared too.
    replay: Option<(i32, Defaults)>,
    /// The bindings of the `default` metadata made so far.
    meta_bindings: u64,
    /// The clients connected (ids), whose coming and going may hide a
    /// metadata update ([`REREAD`]).
    clients: BTreeSet<u32>,
    /// The first state of this connection has gone out.
    published: bool,
    /// The first state goes out once the session manager is back (the
    /// metadata read, and a default sink and source again if one was
    /// shown before), or at this deadline.
    settle_by: Instant,
    expect_sink: bool,
    expect_source: bool,
    /// The settling deadline passed.
    settled: bool,
    /// When it connected: only a connection that lasted [`MAX`] resets
    /// the backoff when lost (a daemon that dies at once keeps backing
    /// off).
    since: Instant,
}

struct NodeEntry {
    _listener: NodeListener,
    proxy: Node,
    device: AudioDevice,
    direction: Direction,
    /// How many channels its volume has (0 while unknown).
    channels: u32,
    serial: Option<String>,
    /// The card profile device it belongs to, if it is a card's node.
    link: Option<RouteLink>,
    /// (audio-routing) The card it belongs to (`device.id`), whose
    /// profiles it lists.
    card: Option<u32>,
    /// The sync issued after binding it; it is shown once that returns
    /// (with its properties and volume read).
    sync: i32,
    ready: bool,
    /// Its volume writes and their echoes ([`Echoes`]).
    echoes: Echoes,
    /// It has reported `channelVolumes` (the `volume` prop is then
    /// ignored).
    has_channel_volumes: bool,
    /// (services-round) A program's stream, not a device: its direction
    /// and what its info says.
    stream: Option<(StreamDirection, NodeProps)>,
}

/// (services-round) What a node's properties say beyond its name and
/// card: who made it (for a program's stream) and whether it is a
/// camera (for a video source).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct NodeProps {
    /// The program's name.
    app: String,
    /// The program's icon name.
    icon: String,
    /// A peak meter's stream (`stream.monitor`, as pavucontrol's and
    /// Strand's own are): it neither plays nor records for anyone, so it
    /// is not listed.
    monitor: bool,
    /// (services-round) A recording of what a sink plays
    /// (`stream.capture.sink`): [`StreamDirection::Monitor`].
    capture_sink: bool,
    /// A camera: `media.role` `Camera`, a node of a device, or a V4L2 or
    /// libcamera node.
    camera: bool,
}

impl NodeProps {
    /// From a node's properties (`get` reads one).
    fn read<'a>(get: impl Fn(&str) -> Option<&'a str>) -> NodeProps {
        let binary = get("application.process.binary").filter(|b| !b.is_empty());
        let app = get("application.name")
            .filter(|a| !a.is_empty())
            .or(binary)
            .or_else(|| get("node.name"))
            .unwrap_or_default()
            .to_owned();
        let icon = get("application.icon-name")
            .filter(|i| !i.is_empty())
            .or(binary)
            .unwrap_or("applications-multimedia")
            .to_owned();
        NodeProps {
            app,
            icon,
            monitor: get("stream.monitor") == Some("true"),
            capture_sink: get("stream.capture.sink") == Some("true"),
            camera: get("media.role") == Some("Camera")
                || get("device.id").is_some()
                || matches!(get("device.api"), Some("v4l2" | "libcamera")),
        }
    }
}

/// (services-round) Which side of a video link a node is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VideoRole {
    /// A source of video: a camera, a screen cast.
    Source,
    /// A program's stream taking video (`Stream/Input/Video`).
    Stream,
}

impl VideoRole {
    fn of_media_class(class: &str) -> Option<VideoRole> {
        match class {
            "Video/Source" | "Video/Source/Virtual" | "Stream/Output/Video" => {
                Some(VideoRole::Source)
            }
            "Stream/Input/Video" => Some(VideoRole::Stream),
            _ => None,
        }
    }
}

/// (services-round) A video node followed for `video.streams`: bound for
/// its info (the program's name and the camera properties are not all
/// on the registry's global).
struct VideoNode {
    _listener: NodeListener,
    _proxy: Node,
    role: VideoRole,
    props: NodeProps,
    /// The sync after its bind; it counts once that is back.
    sync: i32,
    ready: bool,
}

/// The last [`ECHOES`] volumes written to a device, with the linear
/// channel volumes each became: PipeWire echoes those, and any of them
/// reads back as the value written (not its cube root's float noise),
/// also when a slider sent many writes before the first echo. On a
/// node's `Props` the echo is exact; through a card's route it may come
/// back quantized to the mixer's steps, and still reads as the closest
/// write through a route within [`ECHO_TOLERANCE`]. An echo of a write already forgotten
/// reads as [`perceptual`] reads it: exactly as written for a volume on
/// its grid.
#[derive(Debug, Default)]
struct Echoes {
    /// Each write: the volume, its linear channel volumes, and whether it
    /// went through a card's route (its echo may be quantized).
    written: VecDeque<(f64, Vec<f32>, bool)>,
}

impl Echoes {
    fn wrote(&mut self, volume: f64, linear: Vec<f32>, quantized: bool) {
        if self.written.len() == ECHOES {
            self.written.pop_front();
        }
        self.written.push_back((volume, linear, quantized));
    }

    /// The volume to show for reported linear channel volumes.
    fn read(&self, reported: &[f32]) -> Option<f64> {
        let shown = perceptual(reported);
        let hit = self
            .written
            .iter()
            .rposition(|(_, lin, _)| lin == reported)
            .or_else(|| {
                // The closest write through a route (the latest of equally
                // close ones). A write to a node's `Props` echoes exactly:
                // a near miss there is another volume (or the echo of a
                // write already forgotten, which `perceptual` reads).
                let shown = shown?;
                self.written
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, _, quantized))| *quantized)
                    .map(|(i, (v, _, _))| (i, (v - shown).abs()))
                    .filter(|(_, d)| *d < ECHO_TOLERANCE)
                    .min_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)))
                    .map(|(i, _)| i)
            });
        hit.map(|i| self.written[i].0).or(shown)
    }
}

/// A node's place on a card: the device (`device.id`) and the device's
/// profile device (`card.profile.device`) it plays or records through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RouteLink {
    pub device: u32,
    pub profile_device: i32,
}

impl RouteLink {
    fn of(device: Option<&str>, profile_device: Option<&str>) -> Option<RouteLink> {
        Some(RouteLink {
            device: device?.parse().ok()?,
            profile_device: profile_device?.parse().ok()?,
        })
    }
}

/// A bound audio device (a card): its active routes, by profile device,
/// and (audio-routing) its profiles.
struct DeviceEntry {
    _listener: DeviceListener,
    proxy: Device,
    routes: Routes,
    /// (audio-routing) Its `object.serial`: [`AudioProfile::card`].
    serial: Option<String>,
    profiles: Profiles,
}

/// (audio-routing) What a device's profile params say.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ProfileParam {
    /// One of its profiles (`EnumProfile`).
    Listed(pod::Profile),
    /// The index of the profile it uses now (`Profile`).
    Active(i32),
}

/// (audio-routing) A device's profiles: the set shown, and the set that
/// comes after a change of its params' flags, shown only once whole.
///
/// A change of the `EnumProfile` flags starts collecting the list anew, a
/// change of the `Profile` flags the active profile; the driver asks the
/// device for that param again ([`ask_again`]), then issues a core sync
/// ([`Profiles::syncing`]), and once it is back ([`Profiles::done`]) the
/// collected parts replace the shown ones. The daemon sends the items
/// asked for before it answers the sync, so a half-sent set is never
/// shown. It sends a subscriber the items only once, when it subscribes:
/// a later change (a headset switched to its headset profile) comes as
/// the info alone, so without asking again the new set would be empty.
#[derive(Debug, Default)]
struct Profiles {
    enum_flags: Option<u32>,
    active_flags: Option<u32>,
    /// The profiles shown, in the card's order.
    listed: Vec<pod::Profile>,
    /// The index of the profile in use, as shown.
    active: Option<i32>,
    /// A new list being collected.
    incoming_list: Option<Vec<pod::Profile>>,
    /// A new active profile being collected.
    incoming_active: Option<Option<i32>>,
    /// The sync after which what is collected is whole.
    sync: Option<i32>,
}

impl Profiles {
    /// The flags of its `EnumProfile` and `Profile` param infos. The parts
    /// whose flags changed: a new set of each is collected, the caller asks
    /// for those it can read ([`ask_again`]) and then issues a sync
    /// ([`Profiles::syncing`]). Empty when neither changed.
    fn info(&mut self, enum_flags: Option<u32>, active_flags: Option<u32>) -> Vec<ParamType> {
        let mut changed = Vec::new();
        if enum_flags != self.enum_flags {
            self.enum_flags = enum_flags;
            self.incoming_list = Some(Vec::new());
            changed.push(ParamType::EnumProfile);
        }
        if active_flags != self.active_flags {
            self.active_flags = active_flags;
            self.incoming_active = Some(None);
            changed.push(ParamType::Profile);
        }
        changed
    }

    /// The sync issued after a change: what comes before it is back is
    /// the whole new set.
    fn syncing(&mut self, seq: i32) {
        self.sync = Some(seq);
    }

    /// A param of the set being collected; one that comes while nothing
    /// is collected is not part of a set announced, and is dropped.
    fn param(&mut self, param: ProfileParam) {
        match param {
            ProfileParam::Listed(p) => {
                if let Some(list) = &mut self.incoming_list {
                    list.retain(|q| q.index != p.index);
                    list.push(p);
                }
            }
            ProfileParam::Active(index) => {
                if let Some(active) = &mut self.incoming_active {
                    *active = Some(index);
                }
            }
        }
    }

    /// A sync came back: once it is the one after the last change, the
    /// collected parts are shown. True when what is shown changed.
    fn done(&mut self, seq: i32) -> bool {
        if !self.sync.is_some_and(|s| seq >= s) {
            return false;
        }
        self.sync = None;
        let mut changed = false;
        if let Some(list) = self.incoming_list.take() {
            changed |= list != self.listed;
            self.listed = list;
        }
        if let Some(active) = self.incoming_active.take() {
            changed |= active != self.active;
            self.active = active;
        }
        changed
    }
}

/// (audio-routing) The profiles a device of card `card` lists: the
/// card's, best first (its priority, then its index), without `off`
/// (choosing it would remove the device it was chosen from), the one in
/// use `active`, each `available` unless the card says it is not.
fn profiles_of(listed: &[pod::Profile], active: Option<i32>, card: u32) -> Vec<AudioProfile> {
    let mut shown: Vec<&pod::Profile> = listed.iter().filter(|p| p.name != "off").collect();
    shown.sort_by(|a, b| b.priority.cmp(&a.priority).then(a.index.cmp(&b.index)));
    shown
        .into_iter()
        .map(|p| AudioProfile {
            name: p.name.clone(),
            description: p.description.clone(),
            available: p.available != Availability::No,
            active: Some(p.index) == active,
            card,
        })
        .collect()
}

/// (audio-routing) A card's key ([`AudioProfile::card`]): its
/// `object.serial`, else its global id.
fn card_key(id: u32, serial: Option<&str>) -> u32 {
    serial.and_then(|v| v.parse::<u32>().ok()).unwrap_or(id)
}

/// (audio-routing) The profiles a device node lists: those of the card
/// its `device.id` names (`card`), found by that global id through
/// `card_of` (the card's profiles and its own `object.serial`), each
/// keyed by the card's [`card_key`]. None for a node of no card, or of a
/// card not bound.
fn device_profiles<'a>(
    card: Option<u32>,
    card_of: impl Fn(u32) -> Option<(&'a Profiles, Option<&'a str>)>,
) -> Vec<AudioProfile> {
    let Some((card, (profiles, serial))) = card.and_then(|c| Some((c, card_of(c)?))) else {
        return Vec::new();
    };
    profiles_of(&profiles.listed, profiles.active, card_key(card, serial))
}

/// (audio-routing) The card and profile index `p.select()` writes: the
/// card (by global id) among `cards` (global id, `object.serial`,
/// profiles) whose [`card_key`] is `card`, and the index of its listed
/// profile named `profile`.
fn profile_target<'a>(
    cards: impl IntoIterator<Item = (u32, Option<&'a str>, &'a Profiles)>,
    card: u32,
    profile: &str,
) -> Result<(u32, i32), AudioError> {
    let (id, profiles) = cards
        .into_iter()
        .find(|(id, serial, _)| card_key(*id, *serial) == card)
        .map(|(id, _, profiles)| (id, profiles))
        .ok_or(AudioError::UnknownCard(card))?;
    let index = profiles
        .listed
        .iter()
        .find(|p| p.name == profile)
        .map(|p| p.index)
        .ok_or_else(|| AudioError::UnknownProfile {
            card,
            profile: profile.to_owned(),
        })?;
    Ok((id, index))
}

/// (audio-routing) What a card's profile param says: an `EnumProfile`
/// item is one of its profiles, a `Profile` one the profile it uses now.
/// `None` for another param or a pod that is no profile.
fn profile_param(ty: ParamType, bytes: &[u8]) -> Option<ProfileParam> {
    match ty {
        ParamType::EnumProfile => pod::Profile::parse(bytes).map(ProfileParam::Listed),
        ParamType::Profile => pod::Profile::parse(bytes).map(|p| ProfileParam::Active(p.index)),
        _ => None,
    }
}

/// (audio-routing) The device a program's stream (node `stream`, listed
/// as `direction`) plays to or records from: the device its links reach
/// (the input side of a player's links; the output side of a recorder's,
/// a sink's monitor ports being the sink's own), counting only nodes
/// `is_device` lists; the one with the most links (one per channel), the
/// lowest id on a tie. `None` when no link reaches a listed device.
fn linked_device(
    stream: u32,
    direction: StreamDirection,
    links: &BTreeMap<u32, (u32, u32)>,
    is_device: impl Fn(u32) -> bool,
) -> Option<u32> {
    let mut count: BTreeMap<u32, usize> = BTreeMap::new();
    for &(output, input) in links.values() {
        let peer = match direction {
            StreamDirection::Output => (output == stream).then_some(input),
            StreamDirection::Input | StreamDirection::Monitor => {
                (input == stream).then_some(output)
            }
        };
        if let Some(peer) = peer.filter(|p| *p != stream && is_device(*p)) {
            *count.entry(peer).or_default() += 1;
        }
    }
    count
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
        .map(|(id, _)| id)
}

/// (audio-routing) One `default` metadata write: a key, and its type and
/// value (`None` clears it).
type MetaWrite = (&'static str, Option<(&'static str, String)>);

/// (audio-routing) What moving a stream listed as `stream` to a device of
/// `target` direction whose `object.serial` is `serial` writes on the
/// `default` metadata (subject: the stream's node), as pipewire-pulse's
/// `do_move_stream` does for `pactl move-sink-input` and pavucontrol:
/// the legacy `target.node` cleared, and `target.object` the target's
/// serial (`Spa:Id`), or cleared too when the target is the default of
/// its direction now (PulseAudio's rule: a move to the default forgets
/// the preferred device, so the stream follows the default again).
/// `None` when the stream cannot go there: a player moves to a sink, a
/// recorder of a source to a source, a recorder of a sink's sound to a
/// sink.
fn move_keys(
    stream: StreamDirection,
    target: Direction,
    target_is_default: bool,
    serial: u64,
) -> Option<[MetaWrite; 2]> {
    let fits = matches!(
        (stream, target),
        (StreamDirection::Output, Direction::Sink)
            | (StreamDirection::Input, Direction::Source)
            | (StreamDirection::Monitor, Direction::Sink)
    );
    if !fits {
        return None;
    }
    let object = (!target_is_default).then(|| ("Spa:Id", serial.to_string()));
    Some([("target.node", None), ("target.object", object)])
}

/// (audio-routing) Writes one key of `meta` for `subject`. A key, type or
/// value holding a NUL is refused, not a panic (`Metadata::set_property`
/// `expect`s).
fn set_meta(
    meta: &Metadata,
    subject: u32,
    key: &str,
    value: Option<(&str, &str)>,
) -> Result<(), AudioError> {
    let c = |v: &str| {
        CString::new(v).map_err(|_| AudioError::Failed(format!("a NUL in metadata `{v}`")))
    };
    let key = c(key)?;
    let (ty, value) = match value {
        Some((ty, value)) => (Some(c(ty)?), Some(c(value)?)),
        None => (None, None),
    };
    meta.set_property_cstr(subject, &key, ty.as_deref(), value.as_deref());
    Ok(())
}

/// (audio-routing) The direction a program's stream is listed with: an
/// input that records a sink's sound is a `monitor`.
fn listed_direction(direction: StreamDirection, props: &NodeProps) -> StreamDirection {
    match direction {
        StreamDirection::Input if props.capture_sink => StreamDirection::Monitor,
        d => d,
    }
}

/// A device's active routes.
#[derive(Debug, Default)]
struct Routes {
    /// The flags of its last `Route` param info.
    flags: Option<u32>,
    /// The routes changed and the new set has not come yet: until it
    /// does, none is used (a device without routes stays so, and its
    /// nodes are written directly).
    stale: bool,
    by_profile_device: BTreeMap<i32, Route>,
}

impl Routes {
    /// Its `Route` info flags: a change means a new set of routes, which
    /// the caller asks for ([`ask_again`]). True when they changed.
    fn info(&mut self, flags: Option<u32>) -> bool {
        if flags == self.flags {
            return false;
        }
        self.flags = flags;
        self.stale = true;
        true
    }

    /// One route of the set that follows the info.
    fn route(&mut self, route: Route) {
        if self.stale {
            self.stale = false;
            self.by_profile_device.clear();
        }
        self.by_profile_device.insert(route.device, route);
    }

    fn active(&self, profile_device: i32) -> Option<Route> {
        if self.stale {
            return None;
        }
        self.by_profile_device.get(&profile_device).copied()
    }
}

/// (card-params) A node's place on a card (its route link and its card)
/// from an info event, or `None` when the event's properties did not
/// change (`props_changed`): such an event carries none of them, and
/// reading its `device.id` as absent would take the node off its card,
/// its profiles gone and its volume written past the card's route, at
/// every change of its state.
fn node_place(
    props_changed: bool,
    device_id: Option<&str>,
    profile_device: Option<&str>,
) -> Option<(Option<RouteLink>, Option<u32>)> {
    props_changed.then(|| {
        (
            RouteLink::of(device_id, profile_device),
            device_id.and_then(|v| v.parse().ok()),
        )
    })
}

/// (card-params) Whether a device param whose info flags changed to
/// `flags` is asked for: when it is still there and readable
/// (`SPA_PARAM_INFO_READ`). Asking for one that went away would only earn
/// an error.
fn ask_again(flags: Option<u32>) -> bool {
    flags.is_some_and(|f| f & pipewire::spa::sys::SPA_PARAM_INFO_READ != 0)
}

/// Where a volume or mute write goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteVia {
    /// The node's own `Props`.
    Node,
    /// The card's active route for the node (`save: true`): what moves a
    /// hardware mixer and what the session manager saves and restores.
    Route { device: u32, route: Route },
}

/// The write path for a node `link`ed to a card: its active route when
/// the device has one for the node's profile device, else the node.
fn write_via(link: Option<RouteLink>, routes: impl Fn(u32) -> Option<Route>) -> WriteVia {
    let Some(link) = link else {
        return WriteVia::Node;
    };
    match routes(link.device) {
        Some(route) if route.device == link.profile_device => WriteVia::Route {
            device: link.device,
            route,
        },
        _ => WriteVia::Node,
    }
}

struct MetaEntry {
    global: u32,
    /// This binding's number in its session (`Session::meta_bindings`).
    binding: u64,
    /// The registry's global, to bind it again ([`REREAD`]).
    source: GlobalObject<PropertiesBox>,
    _listener: MetadataListener,
    proxy: Metadata,
}

impl Defaults {
    /// The effective and the configured default of `direction`.
    fn names(&self, direction: Direction) -> [&Option<String>; 2] {
        match direction {
            Direction::Sink => [&self.sink, &self.configured_sink],
            Direction::Source => [&self.source, &self.configured_source],
        }
    }
}

/// Defaults kept from before, until `until`.
struct Held {
    defaults: Defaults,
    until: Instant,
}

/// The `default` metadata's audio keys.
#[derive(Default)]
struct Defaults {
    sink: Option<String>,
    source: Option<String>,
    configured_sink: Option<String>,
    configured_source: Option<String>,
}

struct Driver<'l> {
    config: AudioConfig,
    /// What the loop follows: the audio devices (and streams), or video.
    follow: Follow,
    /// (services-round) The programs' audio streams are followed
    /// ([`Cmd::Streams`]).
    streams: bool,
    q: Queue,
    /// The loop, for the socket watch's io source.
    lp: &'l Loop,
    context: ContextRc,
    timer: &'l TimerSource<'l>,
    /// The meters' frame timer, and when it fires (armed only while a
    /// meter holds a reading).
    flush: &'l TimerSource<'l>,
    flush_at: Option<Instant>,
    /// The deadline timer, and when it fires ([`Driver::next_deadline`]).
    deadline: &'l TimerSource<'l>,
    deadline_at: Option<Instant>,
    /// The meters' eventfd (`None`: no meters).
    wake: Option<Arc<OwnedFd>>,
    /// The socket's watch while disconnected ([`Driver::ensure_watch`]),
    /// and its source on the loop.
    watch: Option<SocketWatch>,
    watch_source: Option<IoSource<'l, WatchFd>>,
    /// The last attempt to create the watch failed (said once).
    watch_failed: bool,
    /// Who gets the changes, and gives commands of its own.
    host: Box<dyn Host>,
    session: Option<Session>,
    sessions: u64,
    publisher: Publisher,
    /// The state may have changed since the last publish.
    dirty: bool,
    /// The meters may need starting, stopping or retargeting.
    meters_dirty: bool,
    out: Vec<AudioChange>,
    backoff: Duration,
    wanted: BTreeSet<LevelTarget>,
    meters: u64,
    /// Actions that came while no connection had published its first
    /// state, in order; they run right after it.
    queued: VecDeque<(AudioAction, Reply)>,
    /// Until when actions wait while there is no connection at all.
    grace_until: Instant,
    quit: bool,
}

type Reply = tokio::sync::oneshot::Sender<Result<(), AudioError>>;

impl Driver<'_> {
    /// Handles every queued item (and what the host asks for), then
    /// publishes once.
    fn drain(&mut self) {
        loop {
            loop {
                let w = self.q.borrow_mut().pop_front();
                let Some(w) = w else { break };
                self.handle(w);
            }
            if !self.quit {
                let cmds = self.host.poll();
                if !cmds.is_empty() {
                    self.q.borrow_mut().extend(cmds.into_iter().map(Work::Cmd));
                    continue;
                }
            }
            if self.dirty {
                self.publish();
            }
            if self.session.as_ref().is_some_and(|s| s.published) && !self.queued.is_empty() {
                self.run_queued();
                // The host reads their replies (a write's answer clock
                // starts once PipeWire was asked).
                self.q.borrow_mut().push_back(Work::Cmd(Cmd::Poke));
            }
            if self.meters_dirty {
                self.meters_dirty = false;
                self.sync_meters();
            }
            // Starting a meter may queue its first events at once.
            if self.q.borrow().is_empty() {
                break;
            }
        }
        if !self.out.is_empty() {
            self.host.changes(std::mem::take(&mut self.out));
            // The host may answer what the batch settled.
            if !self.quit {
                let cmds = self.host.poll();
                if !cmds.is_empty() {
                    self.q.borrow_mut().extend(cmds.into_iter().map(Work::Cmd));
                    return self.drain();
                }
            }
        }
        self.arm_deadline();
    }

    fn live(&self, session: u64) -> bool {
        self.session.as_ref().is_some_and(|s| s.number == session)
    }

    fn handle(&mut self, w: Work) {
        match w {
            Work::Cmd(Cmd::Stop) => self.quit = true,
            // The host's own inbox: read by `Host::poll` after the queue.
            Work::Cmd(Cmd::Poke) => {}
            // After a stop, nothing more is done.
            Work::Cmd(Cmd::Levels(_)) if self.quit => {}
            Work::Cmd(Cmd::Levels(set)) => {
                self.wanted = set;
                self.meters_dirty = true;
            }
            Work::Cmd(Cmd::Streams(_)) if self.quit => {}
            Work::Cmd(Cmd::Streams(on)) => self.follow_streams(on),
            Work::Cmd(Cmd::Action(_, reply)) if self.quit => {
                let _ = reply.send(Err(AudioError::NotConnected));
            }
            Work::Cmd(Cmd::Action(action, reply)) => self.request(action, reply),
            Work::Global { session, global } if self.live(session) => self.global(global),
            Work::GlobalRemove { session, id } if self.live(session) => self.global_remove(id),
            Work::NodeInfo {
                session,
                id,
                name,
                description,
                place,
                props,
            } if self.live(session) => {
                let Some(s) = self.session.as_mut() else {
                    return;
                };
                if let Some(n) = s.nodes.get_mut(&id) {
                    if let Some(name) = name {
                        n.device.name = name;
                    }
                    if let Some(d) = description {
                        n.device.description = d;
                    }
                    if let Some((link, card)) = place {
                        n.link = link;
                        n.card = card;
                    }
                    if let (Some((_, p)), Some(props)) = (&mut n.stream, props) {
                        *p = props;
                    }
                    self.dirty = true;
                } else if let Some(v) = s.video.get_mut(&id)
                    && let Some(props) = props
                {
                    v.props = props;
                    self.dirty = true;
                }
            }
            Work::DeviceInfo {
                session,
                id,
                route_flags,
                enum_flags,
                active_flags,
            } if self.live(session) => {
                let Some(s) = self.session.as_mut() else {
                    return;
                };
                let Some(d) = s.devices.get_mut(&id) else {
                    return;
                };
                // A changed param is asked for again: the daemon sends a
                // subscriber its items only when it subscribes, and a later
                // change as the info alone.
                let routes = d.routes.info(route_flags).then_some(ParamType::Route);
                let profiles = d.profiles.info(enum_flags, active_flags);
                let flags = |ty| match ty {
                    ParamType::Route => route_flags,
                    ParamType::EnumProfile => enum_flags,
                    _ => active_flags,
                };
                for ty in routes.into_iter().chain(profiles.iter().copied()) {
                    if ask_again(flags(ty)) {
                        d.proxy.enum_params(0, Some(ty), 0, u32::MAX);
                    }
                }
                // A new set of profiles comes: shown once the sync after
                // it is back.
                if !profiles.is_empty()
                    && let Some(seq) = sync(s)
                    && let Some(d) = s.devices.get_mut(&id)
                {
                    d.profiles.syncing(seq);
                }
            }
            Work::DeviceProfile { session, id, param } if self.live(session) => {
                if let Some(d) = self.session.as_mut().and_then(|s| s.devices.get_mut(&id)) {
                    d.profiles.param(param);
                }
            }
            Work::DeviceRoute { session, id, route } if self.live(session) => {
                if let Some(d) = self.session.as_mut().and_then(|s| s.devices.get_mut(&id)) {
                    d.routes.route(route);
                }
            }
            Work::NodeProps { session, id, props } if self.live(session) => {
                if let Some(n) = self.session.as_mut().and_then(|s| s.nodes.get_mut(&id)) {
                    apply_props(n, &props);
                    self.dirty = true;
                }
            }
            Work::Meta {
                session,
                binding,
                subject,
                key,
                value,
            } if self.live(session) => {
                if subject == 0
                    && let Some(s) = &mut self.session
                    && s.metadata.as_ref().is_some_and(|m| m.binding == binding)
                {
                    // A read again collects the replayed keys apart, and
                    // they replace the defaults when its sync is back.
                    let into = match &mut s.replay {
                        Some((_, replayed)) => replayed,
                        None => &mut s.defaults,
                    };
                    apply_meta(into, key.as_deref(), value.as_deref());
                    let effective = matches!(
                        key.as_deref(),
                        Some("default.audio.sink" | "default.audio.source")
                    );
                    if effective && value.is_none() {
                        reread_soon(s);
                    }
                    self.dirty = true;
                    self.meters_dirty = true;
                }
            }
            Work::Done { session, seq } if self.live(session) => {
                if let Some(s) = &mut self.session {
                    s.initial_done = true;
                    if s.awaiting.is_some_and(|a| seq >= a) {
                        s.awaiting = None;
                    }
                    if s.meta_sync.is_some_and(|m| seq >= m) {
                        s.meta_sync = None;
                        s.meta_ready = true;
                    }
                    if s.replay.as_ref().is_some_and(|(r, _)| seq >= *r)
                        && let Some((_, replayed)) = s.replay.take()
                    {
                        // What the new binding holds is the whole truth:
                        // a key it did not replay is gone.
                        s.defaults = replayed;
                    }
                    for n in s.nodes.values_mut() {
                        if !n.ready && seq >= n.sync {
                            n.ready = true;
                        }
                    }
                    for d in s.devices.values_mut() {
                        d.profiles.done(seq);
                    }
                    for v in s.video.values_mut() {
                        if !v.ready && seq >= v.sync {
                            v.ready = true;
                        }
                    }
                    self.dirty = true;
                    self.meters_dirty = true;
                }
            }
            Work::CoreError {
                session,
                id,
                res,
                message,
            } if self.live(session) => {
                if id == PW_ID_CORE && disconnected(res) {
                    log::info!("audio: lost PipeWire ({res}: {message}); reconnecting");
                    self.lost();
                } else {
                    log::warn!("audio: PipeWire error on object {id} ({res}): {message}");
                }
            }
            Work::Retry => self.connect(),
            Work::SocketAppeared => {
                if self.session.is_none() {
                    self.backoff = FIRST;
                    self.connect();
                }
            }
            Work::WatchGone(wd) => {
                let ours = self.watch.as_mut().is_some_and(|w| w.gone(wd));
                if ours && self.session.is_none() {
                    // Watch again (the directory may be back), or fall
                    // back to the timer.
                    self.watching();
                    self.schedule_retry();
                }
            }
            Work::Flush => {
                self.flush_at = None;
                self.tick_meters(false);
            }
            Work::MetersWake => self.tick_meters(true),
            Work::Deadline => {
                self.deadline_at = None;
                self.deadline();
            }
            Work::Meter { meter, event } => self.meter_event(meter, event),
            // Work of a dropped connection.
            Work::Global { .. }
            | Work::GlobalRemove { .. }
            | Work::NodeInfo { .. }
            | Work::DeviceInfo { .. }
            | Work::DeviceProfile { .. }
            | Work::DeviceRoute { .. }
            | Work::NodeProps { .. }
            | Work::Meta { .. }
            | Work::Done { .. }
            | Work::CoreError { .. } => {}
        }
    }

    // --- Connection --------------------------------------------------------

    fn connect(&mut self) {
        if self.session.is_some() {
            return;
        }
        let props = self.config.remote.as_ref().map(|r| {
            let mut p = PropertiesBox::new();
            p.insert("remote.name", r.as_str());
            p
        });
        let result = self
            .context
            .connect_rc(props)
            .map_err(|e| e.to_string())
            .and_then(|core| self.start(core));
        match result {
            Ok(mut session) => {
                // Until the session manager is back, what was shown before
                // stays: the first state waits for it (or `SETTLE`), and
                // the defaults shown resolve meanwhile.
                if let Some(shown) = self.publisher.state() {
                    session.expect_sink = shown.sink().is_some();
                    session.expect_source = shown.source().is_some();
                    session.held = held(shown, session.settle_by);
                }
                self.session = Some(session);
                let _ = self.timer.update_timer(None, None);
                if let Some(w) = &mut self.watch {
                    w.unwatch();
                }
            }
            Err(e) => {
                log::debug!("audio: cannot connect to PipeWire: {e}");
                if self.publisher.state().is_none() {
                    // The first batch: nothing to show, and not connected.
                    self.dirty = true;
                }
                self.watching();
                self.schedule_retry();
            }
        }
    }

    fn start(&mut self, core: CoreRc) -> Result<Session, String> {
        self.sessions += 1;
        let number = self.sessions;
        let (q1, q2) = (self.q.clone(), self.q.clone());
        let core_listener = core
            .add_listener_local()
            .done(move |id, seq| {
                if id == PW_ID_CORE {
                    q1.borrow_mut().push_back(Work::Done {
                        session: number,
                        seq: seq.seq(),
                    });
                }
            })
            .register();
        let core_errors = Errors::listen(&core, move |id, res, message| {
            q2.borrow_mut().push_back(Work::CoreError {
                session: number,
                id,
                res,
                message,
            });
        });
        let registry = core
            .get_registry_rc()
            .map_err(|e| format!("no registry: {e}"))?;
        let (q1, q2) = (self.q.clone(), self.q.clone());
        let registry_listener = registry
            .add_listener_local()
            .global(move |g| {
                // Only what the thread binds is copied.
                if matches!(
                    g.type_,
                    ObjectType::Node
                        | ObjectType::Device
                        | ObjectType::Metadata
                        | ObjectType::Client
                        | ObjectType::Link
                ) {
                    q1.borrow_mut().push_back(Work::Global {
                        session: number,
                        global: g.to_owned(),
                    });
                }
            })
            .global_remove(move |id| {
                q2.borrow_mut().push_back(Work::GlobalRemove {
                    session: number,
                    id,
                });
            })
            .register();
        let seq = core.sync(0).map_err(|e| format!("cannot sync: {e}"))?.seq();
        Ok(Session {
            number,
            meters: Vec::new(),
            meter_core: None,
            nodes: BTreeMap::new(),
            stream_globals: BTreeMap::new(),
            video: BTreeMap::new(),
            links: BTreeMap::new(),
            devices: BTreeMap::new(),
            metadata: None,
            _registry_listener: registry_listener,
            registry,
            _core_listener: core_listener,
            _core_errors: core_errors,
            core,
            defaults: Defaults::default(),
            held: None,
            initial_done: false,
            awaiting: Some(seq),
            meta_sync: None,
            meta_ready: false,
            reread_at: None,
            replay: None,
            meta_bindings: 0,
            clients: BTreeSet::new(),
            published: false,
            settle_by: Instant::now() + SETTLE,
            expect_sink: false,
            expect_source: false,
            settled: false,
            since: Instant::now(),
        })
    }

    /// The daemon went away: keep the devices, say so, and reconnect.
    fn lost(&mut self) {
        if let Some(mut s) = self.session.take() {
            if s.since.elapsed() >= MAX {
                self.backoff = FIRST;
            }
            for mut m in s.meters.drain(..) {
                self.out.extend(m.pause().map(AudioChange::Levels));
            }
        }
        // Actions wait a little for the next connection.
        self.grace_until = Instant::now() + GRACE;
        self.dirty = true;
        self.watching();
        self.schedule_retry();
    }

    fn watching(&mut self) {
        self.ensure_watch();
        if let Some(w) = &mut self.watch {
            w.watch();
        }
    }

    /// Creates the socket's watch if there is none: at start, and again
    /// each time the thread waits for the socket, so a watch that could
    /// not get an inotify instance (the per-user limit, 128 by default,
    /// reached by other programs) comes back once one is free. Until then
    /// attempts go on on the timer, at most [`MAX`] apart. The only other
    /// kernel notice of a created name is fanotify, unprivileged only
    /// since Linux 5.13 and under a per-user limit of its own, so a
    /// bounded wait is the fallback.
    fn ensure_watch(&mut self) {
        if self.watch.is_some() {
            return;
        }
        let w = match SocketWatch::new(self.config.remote.as_deref()) {
            None => return,
            Some(Ok(w)) => w,
            Some(Err(e)) => {
                if !std::mem::replace(&mut self.watch_failed, true) {
                    log::warn!(
                        "audio: no inotify for the PipeWire socket ({e}): retrying every {} s while disconnected",
                        MAX.as_secs()
                    );
                }
                return;
            }
        };
        if std::mem::replace(&mut self.watch_failed, false) {
            log::info!("audio: watching the PipeWire socket again");
        }
        let q = self.q.clone();
        let name = w.name.clone();
        self.watch_source = Some(
            self.lp
                .add_io(WatchFd(w.fd.clone()), IoFlags::IN, move |fd| {
                    let seen = drain_inotify(&fd.0, &name);
                    let mut q = q.borrow_mut();
                    q.extend(seen.gone.into_iter().map(Work::WatchGone));
                    if seen.hit {
                        q.push_back(Work::SocketAppeared);
                    }
                }),
        );
        self.watch = Some(w);
    }

    fn schedule_retry(&mut self) {
        // Only a missing socket is waited for; one that is there but
        // refuses (a stale socket, a permission change) is retried.
        let waiting = self
            .watch
            .as_ref()
            .is_some_and(|w| w.wd.is_some() && w.socket_missing());
        if self.backoff > MAX && waiting {
            // The socket's creation will wake us.
            let _ = self.timer.update_timer(None, None);
            return;
        }
        let delay = self.backoff.min(MAX);
        let _ = self.timer.update_timer(Some(delay), None);
        self.backoff = delay * 2;
    }

    // --- Registry ----------------------------------------------------------

    fn global(&mut self, global: GlobalObject<PropertiesBox>) {
        let q = self.q.clone();
        let Some(s) = &mut self.session else { return };
        let props = global.props.as_ref();
        let get = |k: &str| props.and_then(|p| p.get(k)).map(str::to_owned);
        match global.type_ {
            ObjectType::Node => {
                let class = get("media.class").unwrap_or_default();
                match self.follow {
                    Follow::Audio => {
                        if let Some(direction) = Direction::of_media_class(&class) {
                            bind_node(s, q, &global, direction, None);
                        } else if let Some(d) = StreamDirection::of_media_class(&class) {
                            if self.streams {
                                bind_stream(s, q, &global, d);
                            }
                            s.stream_globals.insert(global.id, global);
                        }
                    }
                    Follow::Video => {
                        if let Some(role) = VideoRole::of_media_class(&class) {
                            bind_video(s, q, &global, role);
                        }
                    }
                }
            }
            // The video streams' sources, and (audio-routing) where a
            // program's audio stream plays: kept always, shown only while
            // streams are followed.
            ObjectType::Link => {
                let node = |k: &str| get(k).and_then(|v| v.parse::<u32>().ok());
                if let (Some(out), Some(input)) =
                    (node("link.output.node"), node("link.input.node"))
                {
                    s.links.insert(global.id, (out, input));
                    if self.follow == Follow::Video || self.streams {
                        self.dirty = true;
                    }
                }
            }
            // The rest serves only the audio devices.
            _ if self.follow == Follow::Video => {}
            ObjectType::Device => {
                // Cards (ALSA, Bluetooth): only their routes are read, for
                // writes; they show nothing themselves.
                if get("media.class").as_deref() != Some("Audio/Device") {
                    return;
                }
                let device: Device = match s.registry.bind(&global) {
                    Ok(d) => d,
                    Err(e) => {
                        log::warn!("audio: cannot bind device {}: {e}", global.id);
                        return;
                    }
                };
                let (number, id) = (s.number, global.id);
                let (q1, q2) = (q.clone(), q);
                let serial = get("object.serial");
                let listener = device
                    .add_listener_local()
                    .info(move |info| {
                        let flags = |ty: ParamType| {
                            info.params()
                                .iter()
                                .find(|p| p.id() == ty)
                                .map(|p| p.flags().bits())
                        };
                        q1.borrow_mut().push_back(Work::DeviceInfo {
                            session: number,
                            id,
                            route_flags: flags(ParamType::Route),
                            enum_flags: flags(ParamType::EnumProfile),
                            active_flags: flags(ParamType::Profile),
                        });
                    })
                    .param(move |_, ty, _, _, pod| {
                        let Some(bytes) = pod.map(Pod::as_bytes) else {
                            return;
                        };
                        let work = match ty {
                            ParamType::Route => {
                                Route::parse(bytes).map(|route| Work::DeviceRoute {
                                    session: number,
                                    id,
                                    route,
                                })
                            }
                            _ => profile_param(ty, bytes).map(|param| Work::DeviceProfile {
                                session: number,
                                id,
                                param,
                            }),
                        };
                        if let Some(work) = work {
                            q2.borrow_mut().push_back(work);
                        }
                    })
                    .register();
                device.subscribe_params(&[
                    ParamType::Route,
                    ParamType::EnumProfile,
                    ParamType::Profile,
                ]);
                // The first state (and the actions waiting for it) waits
                // for its routes, so no early write goes to a card node's
                // `Props`.
                if sync(s).is_none() {
                    return;
                }
                s.devices.insert(
                    id,
                    DeviceEntry {
                        _listener: listener,
                        proxy: device,
                        routes: Routes::default(),
                        serial,
                        profiles: Profiles::default(),
                    },
                );
            }
            ObjectType::Client => {
                s.clients.insert(global.id);
                reread_soon(s);
            }
            ObjectType::Metadata => {
                if s.metadata.is_some() || get("metadata.name").as_deref() != Some("default") {
                    return;
                }
                let Some((binding, proxy, listener)) = bind_metadata(s, q, &global) else {
                    return;
                };
                let Some(seq) = sync(s) else { return };
                s.meta_sync = Some(seq);
                s.meta_ready = false;
                s.replay = None;
                s.metadata = Some(MetaEntry {
                    global: global.id,
                    binding,
                    source: global,
                    _listener: listener,
                    proxy,
                });
            }
            _ => {}
        }
    }

    fn global_remove(&mut self, id: u32) {
        let Some(s) = &mut self.session else { return };
        s.devices.remove(&id);
        s.stream_globals.remove(&id);
        let link_shown = self.follow == Follow::Video || self.streams;
        if s.video.remove(&id).is_some() | (s.links.remove(&id).is_some() && link_shown) {
            self.dirty = true;
        }
        if s.clients.remove(&id) {
            reread_soon(s);
        }
        if s.nodes.remove(&id).is_some() {
            self.dirty = true;
            self.meters_dirty = true;
        } else if s.metadata.as_ref().is_some_and(|m| m.global == id) {
            // The session manager restarted: its new metadata will come.
            // The defaults shown stay meanwhile (until `SETTLE`), so a
            // restart does not flash an empty `audio.sink`.
            let shown = state_of(s);
            s.held = held(&shown, Instant::now() + SETTLE);
            s.metadata = None;
            s.meta_sync = None;
            s.meta_ready = false;
            s.reread_at = None;
            s.replay = None;
            s.defaults = Defaults::default();
            self.dirty = true;
            self.meters_dirty = true;
        }
    }

    /// (services-round) Follows the programs' audio streams (binds every
    /// stream node announced), or stops (lets them go).
    fn follow_streams(&mut self, on: bool) {
        if on == self.streams {
            return;
        }
        self.streams = on;
        self.dirty = true;
        let q = self.q.clone();
        let Some(s) = &mut self.session else { return };
        if on {
            let ids: Vec<u32> = s
                .stream_globals
                .keys()
                .copied()
                .filter(|id| !s.nodes.contains_key(id))
                .collect();
            for id in ids {
                // Taken out while bound (a global is not `Clone`), then
                // kept again for the next time streams are followed.
                let Some(g) = s.stream_globals.remove(&id) else {
                    continue;
                };
                let class = g.props.as_ref().and_then(|p| p.get("media.class"));
                if let Some(d) = class.and_then(StreamDirection::of_media_class) {
                    bind_stream(s, q.clone(), &g, d);
                }
                s.stream_globals.insert(id, g);
            }
        } else {
            s.nodes.retain(|_, n| n.stream.is_none());
        }
    }

    // --- State -------------------------------------------------------------

    fn publish(&mut self) {
        self.dirty = false;
        let state = match &mut self.session {
            Some(s) => {
                if !s.published
                    && !(ready_to_publish(s, self.follow) || s.settled && s.initial_done)
                {
                    // The first state of a connection waits for its sync
                    // (always: a daemon that never answers is not a
                    // connection, [`UNANSWERED`]) and for the session
                    // manager ([`SETTLE`]); until then the last state
                    // stays, not connected.
                    return;
                }
                s.published = true;
                state_of(s)
            }
            None => AudioState {
                connected: false,
                ..self.publisher.state().cloned().unwrap_or_default()
            },
        };
        let changes = self.publisher.publish(state);
        self.out.extend(changes);
    }

    // --- Actions -----------------------------------------------------------

    /// An action from the handle: run now when a connection has published
    /// its first state, else held (in order) until one has, or until the
    /// grace without a connection ends.
    fn request(&mut self, action: AudioAction, reply: Reply) {
        let published = self.session.as_ref().is_some_and(|s| s.published);
        if published && self.queued.is_empty() {
            self.answer(action, reply);
        } else if self.session.is_some() || Instant::now() < self.grace_until {
            if self.queued.len() >= QUEUED {
                log::warn!("audio: too many actions wait for PipeWire; refusing one");
                let _ = reply.send(Err(AudioError::NotConnected));
            } else {
                self.queued.push_back((action, reply));
            }
        } else {
            let _ = reply.send(Err(AudioError::NotConnected));
        }
    }

    fn answer(&mut self, action: AudioAction, reply: Reply) {
        let r = self.action(action);
        if let Err(e) = &r {
            log::debug!("audio: {e}");
        }
        // Nobody waits for this answer (the store's `make_default()`, a
        // dropped handle reply): a refusal is logged here, or nowhere.
        if let Err(Err(e)) = reply.send(r) {
            log::warn!("audio: {e}");
        }
    }

    /// Runs the actions that waited for this connection's first state.
    fn run_queued(&mut self) {
        while let Some((action, reply)) = self.queued.pop_front() {
            self.answer(action, reply);
        }
    }

    fn action(&mut self, action: AudioAction) -> Result<(), AudioError> {
        let s = self.session.as_mut().ok_or(AudioError::NotConnected)?;
        match action {
            AudioAction::SetVolume(d, v) => {
                if !v.is_finite() {
                    return Err(AudioError::InvalidVolume(v));
                }
                let n = node_mut(s, d)?;
                let current = n.device.volume;
                // Never raised past 1 by us, nor past a volume another
                // program amplified it to.
                let v = v.clamp(0.0, current.max(1.0));
                let (props, lin) = if n.has_channel_volumes && n.channels > 0 {
                    let lin = vec![linear(v); n.channels as usize];
                    let props = Props {
                        channel_volumes: Some(lin.clone()),
                        ..Props::default()
                    };
                    (props, lin)
                } else {
                    let props = Props {
                        volume: Some(linear(v)),
                        ..Props::default()
                    };
                    (props, vec![linear(v)])
                };
                let id = n.device.id;
                let via = write(s, id, &props)?;
                if let Some(n) = s.nodes.get_mut(&id) {
                    n.echoes.wrote(v, lin, via == Written::Route);
                }
                Ok(())
            }
            AudioAction::SetMuted(d, m) => {
                let id = node_mut(s, d)?.device.id;
                write(
                    s,
                    id,
                    &Props {
                        mute: Some(m),
                        ..Props::default()
                    },
                )
                .map(|_| ())
            }
            AudioAction::MakeDefault(d) => {
                let (name, direction) = {
                    let n = node_mut(s, d)?;
                    // A program's stream is no device to default to.
                    if n.stream.is_some() {
                        return Err(AudioError::UnknownDevice(d));
                    }
                    (n.device.name.clone(), n.direction)
                };
                let meta = s.metadata.as_ref().ok_or(AudioError::NoDefaultMetadata)?;
                let kind = match direction {
                    Direction::Sink => "sink",
                    Direction::Source => "source",
                };
                let value = default_value(&name);
                for key in [
                    format!("default.configured.audio.{kind}"),
                    format!("default.audio.{kind}"),
                ] {
                    meta.proxy
                        .set_property(0, &key, Some("Spa:String:JSON"), Some(&value));
                }
                Ok(())
            }
            AudioAction::MoveStream { stream, to } => {
                let (subject, from) = {
                    let n = node_mut(s, stream)?;
                    let Some((direction, props)) = &n.stream else {
                        return Err(AudioError::UnknownDevice(stream));
                    };
                    (n.device.id, listed_direction(*direction, props))
                };
                let (target, direction, serial) = {
                    let n = node_mut(s, to)?;
                    // A program's stream is no device to move to.
                    if n.stream.is_some() {
                        return Err(AudioError::UnknownDevice(to));
                    }
                    (n.device.id, n.direction, n.serial.clone())
                };
                let is_default = default_id(s, direction) == Some(target);
                let serial = serial.as_deref().and_then(|v| v.parse::<u64>().ok());
                let keys = move_keys(from, direction, is_default, serial.unwrap_or_default())
                    .ok_or(AudioError::WrongDirection { stream, to })?;
                if serial.is_none() && !is_default {
                    return Err(AudioError::Failed(format!(
                        "device {target} has no object.serial to move a stream to"
                    )));
                }
                let meta = s.metadata.as_ref().ok_or(AudioError::NoDefaultMetadata)?;
                for (key, value) in &keys {
                    let value = value.as_ref().map(|(ty, v)| (*ty, v.as_str()));
                    set_meta(&meta.proxy, subject, key, value)?;
                }
                Ok(())
            }
            AudioAction::SetProfile { card, profile } => {
                let cards = s
                    .devices
                    .iter()
                    .map(|(id, d)| (*id, d.serial.as_deref(), &d.profiles));
                let (id, index) = profile_target(cards, card, &profile)?;
                let d = s.devices.get(&id).ok_or(AudioError::UnknownCard(card))?;
                let bytes = select_profile_pod(index).map_err(AudioError::Failed)?;
                let pod = Pod::from_bytes(&bytes)
                    .ok_or_else(|| AudioError::Failed("bad Profile pod".into()))?;
                d.proxy.set_param(ParamType::Profile, 0, pod);
                Ok(())
            }
        }
    }

    // --- Meters ------------------------------------------------------------

    fn sync_meters(&mut self) {
        let Some(s) = &mut self.session else { return };
        let now = Instant::now();
        let state = state_of(s);
        let mut keep = Vec::new();
        let mut old = std::mem::take(&mut s.meters);
        for &target in &self.wanted {
            let device = match target {
                LevelTarget::DefaultSink => state.sink(),
                LevelTarget::DefaultSource => state.source(),
                LevelTarget::Device(id) => state.device(id),
            };
            let Some(device) = device else { continue };
            let mut failures = 0;
            if let Some(i) = old
                .iter()
                .position(|m| m.target == target && m.device == device.id)
            {
                let m = &old[i];
                // A meter whose stream failed is started anew once its
                // retry is due (later after each failure in a row).
                if !m.failed || m.retry_at.is_some_and(|t| t > now) {
                    keep.push(old.swap_remove(i));
                    continue;
                }
                failures = m.failures;
            }
            let Some(node) = s.nodes.get(&device.id) else {
                continue;
            };
            let Some(wake) = &self.wake else { continue };
            let core = match &s.meter_core {
                Some(core) => core.clone(),
                None => {
                    let props = self.config.remote.as_ref().map(|r| {
                        let mut p = PropertiesBox::new();
                        p.insert("remote.name", r.as_str());
                        p
                    });
                    match self.context.connect_rc(props) {
                        Ok(core) => s.meter_core.insert(core).clone(),
                        Err(e) => {
                            log::warn!("audio: no connection for a meter: {e}");
                            continue;
                        }
                    }
                }
            };
            self.meters += 1;
            let t = MeterTarget {
                id: device.id,
                name: &device.name,
                serial: node.serial.as_deref(),
                direction: node.direction,
            };
            match Meter::start(&core, self.meters, target, &t, &self.q, wake, failures) {
                Ok(m) => {
                    // Info: a spectrum that never lifts says whether its
                    // meter started, and on what (m4-audit).
                    log::info!(
                        "audio: a meter reads device {} ({})",
                        device.id,
                        device.name
                    );
                    keep.push(m);
                }
                Err(e) => log::warn!("audio: {e}"),
            }
        }
        // Meters no longer wanted, or retargeted, stop here; each that
        // last showed sound says it is quiet, so a reader never keeps a
        // stale level (hidden while the sound stopped, or a default that
        // moved to a silent device).
        for mut m in old {
            self.out.extend(m.pause().map(AudioChange::Levels));
        }
        s.meters = keep;
        // No meter, no second client in the session.
        if s.meters.is_empty() {
            s.meter_core = None;
        }
    }

    /// Reads the meters: those whose data thread heard sound (`wake`), or
    /// those due on the frame timer. Each sends at most one reading per
    /// [`FRAME`], the loudest peak per channel since its last; only the
    /// first silent reading after sound is sent.
    fn tick_meters(&mut self, wake: bool) {
        let now = Instant::now();
        let Some(s) = &mut self.session else { return };
        let mut next: Option<Instant> = None;
        for m in &mut s.meters {
            let due = match m.next_tick {
                Some(t) => !wake && t <= now,
                None => wake && m.woken(),
            };
            if due {
                self.out.extend(m.collect(now).map(AudioChange::Levels));
            }
            if let Some(t) = m.next_tick {
                next = Some(next.map_or(t, |n| n.min(t)));
            }
        }
        if let Some(at) = next {
            self.arm_flush(at, now);
        }
    }

    fn arm_flush(&mut self, at: Instant, now: Instant) {
        if self.flush_at.is_some_and(|t| t <= at) {
            return;
        }
        self.flush_at = Some(at);
        // Never zero: a zero timeout disarms the timer.
        let delay = at
            .saturating_duration_since(now)
            .max(Duration::from_micros(100));
        let _ = self.flush.update_timer(Some(delay), None);
    }

    fn meter_event(&mut self, meter: u64, event: MeterEvent) {
        let Some(m) = self
            .session
            .as_mut()
            .and_then(|s| s.meters.iter_mut().find(|m| m.id == meter))
        else {
            return;
        };
        match event {
            MeterEvent::Running => m.failures = 0,
            MeterEvent::Idle | MeterEvent::Failed => {
                if event == MeterEvent::Failed && !m.failed {
                    m.failed = true;
                    m.failures = m.failures.saturating_add(1);
                    let wait = retry_delay(m.failures);
                    m.retry_at = Some(Instant::now() + wait);
                    log::info!(
                        "audio: the meter on device {} stopped; again in {wait:?}",
                        m.device
                    );
                }
                // The device stopped: what it held is dropped, and a meter
                // that showed sound says it is quiet.
                self.out.extend(m.pause().map(AudioChange::Levels));
            }
        }
    }

    // --- Deadlines ---------------------------------------------------------

    /// The next deadline: a connection's settling, defaults kept from
    /// before, actions waiting without a connection, a failed meter's
    /// retry. `None` (the timer off) when nothing waits.
    fn next_deadline(&self) -> Option<Instant> {
        let mut next: Option<Instant> = None;
        let mut at = |t: Instant| next = Some(next.map_or(t, |n| n.min(t)));
        match &self.session {
            Some(s) => {
                if !s.published && !s.settled {
                    at(s.settle_by);
                }
                if !s.initial_done {
                    at(s.since + UNANSWERED);
                }
                if let Some(h) = &s.held {
                    at(h.until);
                }
                if let Some(t) = s.reread_at {
                    at(t);
                }
                for m in s.meters.iter().filter(|m| m.failed) {
                    if let Some(t) = m.retry_at {
                        at(t);
                    }
                }
            }
            None if !self.queued.is_empty() => at(self.grace_until),
            None => {}
        }
        if let Some(t) = self.host.deadline() {
            at(t);
        }
        next
    }

    fn arm_deadline(&mut self) {
        let next = self.next_deadline();
        if next == self.deadline_at {
            return;
        }
        self.deadline_at = next;
        let delay = next.map(|t| {
            t.saturating_duration_since(Instant::now())
                .max(Duration::from_micros(100))
        });
        let _ = self.deadline.update_timer(delay, None);
    }

    fn deadline(&mut self) {
        // A timer never fires early; the margin covers clock rounding.
        let now = Instant::now() + Duration::from_millis(1);
        if self
            .session
            .as_ref()
            .is_some_and(|s| !s.initial_done && s.since + UNANSWERED <= now)
        {
            log::info!("audio: PipeWire accepted the connection but never answered; reconnecting");
            // What waited for this connection does not wait for the next.
            for (_, reply) in self.queued.drain(..) {
                let _ = reply.send(Err(AudioError::NotConnected));
            }
            self.lost();
            return;
        }
        match &mut self.session {
            Some(s) => {
                if !s.published && !s.settled && s.settle_by <= now {
                    log::info!("audio: no session manager yet; showing what PipeWire has");
                    s.settled = true;
                    self.dirty = true;
                }
                if s.held.as_ref().is_some_and(|h| h.until <= now) {
                    s.held = None;
                    self.dirty = true;
                    self.meters_dirty = true;
                }
                if s.reread_at.is_some_and(|t| t <= now) {
                    if s.meta_sync.is_some() {
                        // The first read is not back: a read again now
                        // would replace its binding, and its sync would
                        // mark the metadata read with no keys yet. It
                        // replays every key anyway; read again after it.
                        s.reread_at = Some(now + REREAD);
                    } else {
                        s.reread_at = None;
                        reread_metadata(s, self.q.clone());
                    }
                }
                if s.meters
                    .iter()
                    .any(|m| m.failed && m.retry_at.is_some_and(|t| t <= now))
                {
                    self.meters_dirty = true;
                }
            }
            None => {
                if self.grace_until <= now {
                    for (_, reply) in self.queued.drain(..) {
                        let _ = reply.send(Err(AudioError::NotConnected));
                    }
                }
            }
        }
    }
}

/// Binds an audio node (a device, or with `stream` a program's stream)
/// and follows its info and `Props`; it is shown once the sync after the
/// bind is back.
fn bind_node(
    s: &mut Session,
    q: Queue,
    global: &GlobalObject<PropertiesBox>,
    direction: Direction,
    stream: Option<StreamDirection>,
) {
    let props = global.props.as_ref();
    let get = |k: &str| props.and_then(|p| p.get(k)).map(str::to_owned);
    let node: Node = match s.registry.bind(global) {
        Ok(n) => n,
        Err(e) => {
            log::warn!("audio: cannot bind node {}: {e}", global.id);
            return;
        }
    };
    let (number, id) = (s.number, global.id);
    let (q1, q2) = (q.clone(), q);
    let listener = node
        .add_listener_local()
        .info(move |info| {
            let Some(p) = info.props() else { return };
            let description = p
                .get("node.description")
                .or_else(|| p.get("node.nick"))
                .map(str::to_owned);
            q1.borrow_mut().push_back(Work::NodeInfo {
                session: number,
                id,
                name: p.get("node.name").map(str::to_owned),
                description,
                place: node_place(
                    info.change_mask().contains(NodeChangeMask::PROPS),
                    p.get("device.id"),
                    p.get("card.profile.device"),
                ),
                props: info
                    .change_mask()
                    .contains(NodeChangeMask::PROPS)
                    .then(|| NodeProps::read(|k| p.get(k))),
            });
        })
        .param(move |_, ty, _, _, pod| {
            if ty != ParamType::Props {
                return;
            }
            if let Some(props) = pod.and_then(|p| Props::parse(p.as_bytes())) {
                q2.borrow_mut().push_back(Work::NodeProps {
                    session: number,
                    id,
                    props,
                });
            }
        })
        .register();
    node.subscribe_params(&[ParamType::Props]);
    let name = get("node.name").unwrap_or_else(|| format!("node-{id}"));
    let mut device = AudioDevice::new(id, name, direction);
    if let Some(d) = get("node.description").or_else(|| get("node.nick")) {
        device.description = d;
    }
    let read = NodeProps::read(|k| props.and_then(|p| p.get(k)));
    let Some(sync) = sync(s) else { return };
    s.nodes.insert(
        id,
        NodeEntry {
            _listener: listener,
            proxy: node,
            device,
            direction,
            channels: 0,
            serial: get("object.serial"),
            link: None,
            card: None,
            sync,
            ready: false,
            echoes: Echoes::default(),
            has_channel_volumes: false,
            stream: stream.map(|d| (d, read)),
        },
    );
}

/// (services-round) Binds a program's audio stream node: a node like a
/// device's (its volume and mute written the same way, on its own
/// `Props`), listed in `audio.streams`.
fn bind_stream(
    s: &mut Session,
    q: Queue,
    global: &GlobalObject<PropertiesBox>,
    direction: StreamDirection,
) {
    let as_device = match direction {
        StreamDirection::Output => Direction::Sink,
        // A monitor recording is told apart when listed (state_of).
        StreamDirection::Input | StreamDirection::Monitor => Direction::Source,
    };
    bind_node(s, q, global, as_device, Some(direction));
}

/// (services-round) Binds a video node for its info.
fn bind_video(s: &mut Session, q: Queue, global: &GlobalObject<PropertiesBox>, role: VideoRole) {
    let node: Node = match s.registry.bind(global) {
        Ok(n) => n,
        Err(e) => {
            log::warn!("video: cannot bind node {}: {e}", global.id);
            return;
        }
    };
    let (number, id) = (s.number, global.id);
    let listener = node
        .add_listener_local()
        .info(move |info| {
            let Some(p) = info.props() else { return };
            q.borrow_mut().push_back(Work::NodeInfo {
                session: number,
                id,
                name: None,
                description: None,
                place: None,
                props: info
                    .change_mask()
                    .contains(NodeChangeMask::PROPS)
                    .then(|| NodeProps::read(|k| p.get(k))),
            });
        })
        .register();
    let props = global.props.as_ref();
    let read = NodeProps::read(|k| props.and_then(|p| p.get(k)));
    let Some(sync) = sync(s) else { return };
    s.video.insert(
        id,
        VideoNode {
            _listener: listener,
            _proxy: node,
            role,
            props: read,
            sync,
            ready: false,
        },
    );
}

/// The defaults `shown`, kept until `until`.
fn held(shown: &AudioState, until: Instant) -> Option<Held> {
    let defaults = Defaults {
        sink: shown.sink().map(|d| d.name.clone()),
        source: shown.source().map(|d| d.name.clone()),
        ..Defaults::default()
    };
    (defaults.sink.is_some() || defaults.source.is_some()).then_some(Held { defaults, until })
}

/// Whether a connection's first state may go out before [`SETTLE`]: its
/// syncs are back, the session manager's `default` metadata is read, and
/// each default shown before the loss names a device again.
fn ready_to_publish(s: &Session, follow: Follow) -> bool {
    if follow == Follow::Video {
        // No session manager to wait for: the registry's objects are all
        // there once the first syncs are back.
        return s.initial_done && s.awaiting.is_none();
    }
    s.initial_done
        && s.awaiting.is_none()
        && s.meta_ready
        && (!s.expect_sink || default_id(s, Direction::Sink).is_some())
        && (!s.expect_source || default_id(s, Direction::Source).is_some())
}

/// Whether a core error means the connection is gone (what pw-cli and
/// pw-mon treat so); any other error on the core is logged and kept.
fn disconnected(res: i32) -> bool {
    use rustix::io::Errno;
    [Errno::PIPE, Errno::CONNRESET, Errno::NOTCONN]
        .iter()
        .any(|e| res == -e.raw_os_error())
}

/// Issues a sync after a bind; the bound object is shown once it returns.
fn sync(s: &mut Session) -> Option<i32> {
    match s.core.sync(0) {
        Ok(seq) => {
            s.awaiting = Some(seq.seq());
            Some(seq.seq())
        }
        Err(e) => {
            log::warn!("audio: cannot sync: {e}");
            None
        }
    }
}

/// Binds the `default` metadata `global` and follows its keys (they come
/// as [`Work::Meta`]; a new binding gets every key the daemon holds).
fn bind_metadata(
    s: &mut Session,
    q: Queue,
    global: &GlobalObject<PropertiesBox>,
) -> Option<(u64, Metadata, MetadataListener)> {
    let meta: Metadata = match s.registry.bind(global) {
        Ok(m) => m,
        Err(e) => {
            log::warn!("audio: cannot bind the default metadata: {e}");
            return None;
        }
    };
    s.meta_bindings += 1;
    let (number, binding) = (s.number, s.meta_bindings);
    let listener = meta
        .add_listener_local()
        .property(move |subject, key, _ty, value| {
            q.borrow_mut().push_back(Work::Meta {
                session: number,
                binding,
                subject,
                key: key.map(str::to_owned),
                value: value.map(str::to_owned),
            });
            0
        })
        .register();
    Some((binding, meta, listener))
}

/// A metadata update may have been lost ([`REREAD`]): reads the
/// `default` metadata again, at most [`REREAD`] from now.
fn reread_soon(s: &mut Session) {
    if s.metadata.is_some() {
        s.reread_at.get_or_insert(Instant::now() + REREAD);
    }
}

/// Binds the `default` metadata again, so the session manager replays
/// the keys it holds ([`REREAD`]). The replayed keys replace the defaults
/// whole once the sync after the bind is back (a key a lost update
/// cleared is not replayed, so it is cleared too). The old binding is
/// dropped only once the new one and its sync are made: if either fails,
/// it stays and keeps following the keys.
fn reread_metadata(s: &mut Session, q: Queue) {
    let Some(old) = s.metadata.take() else { return };
    let Some((binding, proxy, listener)) = bind_metadata(s, q, &old.source) else {
        s.metadata = Some(old);
        return;
    };
    let seq = match s.core.sync(0) {
        Ok(seq) => seq.seq(),
        Err(e) => {
            log::warn!("audio: cannot sync after reading the default metadata again: {e}");
            s.metadata = Some(old);
            return;
        }
    };
    log::info!("audio: reading the default metadata again");
    s.replay = Some((seq, Defaults::default()));
    s.metadata = Some(MetaEntry {
        global: old.global,
        binding,
        source: old.source,
        _listener: listener,
        proxy,
    });
}

fn apply_props(n: &mut NodeEntry, props: &Props) {
    if let Some(cv) = &props.channel_volumes {
        n.has_channel_volumes = true;
        n.channels = cv.len() as u32;
        n.device.volume = n.echoes.read(cv).unwrap_or(1.0);
    } else if let Some(v) = props.volume
        && !n.has_channel_volumes
    {
        n.device.volume = n.echoes.read(&[v]).unwrap_or(1.0);
    }
    if let Some(m) = props.mute {
        n.device.muted = m;
    }
}

fn apply_meta(d: &mut Defaults, key: Option<&str>, value: Option<&str>) {
    let Some(key) = key else {
        *d = Defaults::default();
        return;
    };
    let slot = match key {
        "default.audio.sink" => &mut d.sink,
        "default.audio.source" => &mut d.source,
        "default.configured.audio.sink" => &mut d.configured_sink,
        "default.configured.audio.source" => &mut d.configured_source,
        _ => return,
    };
    *slot = value.and_then(default_name);
}

/// The default device of `direction`: the effective default when it names
/// a device, else the configured one, else (for a while after a restart)
/// the one shown before.
fn default_id(s: &Session, direction: Direction) -> Option<u32> {
    let find = |name: &Option<String>| {
        let name = name.as_deref()?;
        s.nodes
            .values()
            .find(|n| {
                n.ready && n.stream.is_none() && n.direction == direction && n.device.name == name
            })
            .map(|n| n.device.id)
    };
    let held = s.held.as_ref().map(|h| h.defaults.names(direction));
    s.defaults
        .names(direction)
        .into_iter()
        .chain(held.into_iter().flatten())
        .find_map(find)
}

fn state_of(s: &Session) -> AudioState {
    let sink = default_id(s, Direction::Sink);
    let source = default_id(s, Direction::Source);
    let mut state = AudioState {
        connected: true,
        ..AudioState::default()
    };
    let ours: Vec<u32> = s.meters.iter().map(Meter::node).collect();
    for n in s.nodes.values().filter(|n| n.ready) {
        if let Some((direction, props)) = &n.stream {
            let serial = n.serial.as_deref().and_then(|v| v.parse::<u64>().ok());
            if let Some(serial) = serial {
                state.serials.insert(n.device.id, serial);
            }
            if !props.monitor && !ours.contains(&n.device.id) {
                state.streams.push(AudioStream {
                    // (services-round) Its serial, which no later stream
                    // takes (PipeWire reuses global ids at once: a tab
                    // closed, another opened): a write from an item kept
                    // past its stream reaches no other.
                    id: serial
                        .and_then(|s| u32::try_from(s).ok())
                        .unwrap_or(n.device.id),
                    app: props.app.clone(),
                    icon: props.icon.clone(),
                    direction: listed_direction(*direction, props),
                    volume: n.device.volume,
                    muted: n.device.muted,
                    device: linked_device(
                        n.device.id,
                        listed_direction(*direction, props),
                        &s.links,
                        |id| {
                            s.nodes
                                .get(&id)
                                .is_some_and(|m| m.ready && m.stream.is_none())
                        },
                    ),
                });
            }
            continue;
        }
        let mut d = n.device.clone();
        d.default = Some(d.id) == sink || Some(d.id) == source;
        d.icon = icon(n.direction, d.volume, d.muted).to_owned();
        d.profiles = device_profiles(n.card, |c| {
            s.devices
                .get(&c)
                .map(|e| (&e.profiles, e.serial.as_deref()))
        });
        if let Some(serial) = n.serial.as_deref().and_then(|v| v.parse().ok()) {
            state.serials.insert(d.id, serial);
        }
        match n.direction {
            Direction::Sink => state.sinks.push(d),
            Direction::Source => state.sources.push(d),
        }
    }
    state.video = video_streams(&s.video, &s.links);
    state
}

/// (services-round) The programs taking video: each stream node with a
/// link from a source, `camera` when any of its sources is one.
fn video_streams(
    nodes: &BTreeMap<u32, VideoNode>,
    links: &BTreeMap<u32, (u32, u32)>,
) -> Vec<VideoStream> {
    let mut out = Vec::new();
    for (&id, n) in nodes {
        if !n.ready || n.role != VideoRole::Stream {
            continue;
        }
        let mut source = None;
        for (from, _) in links.values().filter(|(_, to)| *to == id) {
            let Some(src) = nodes
                .get(from)
                .filter(|s| s.ready && s.role == VideoRole::Source)
            else {
                continue;
            };
            if src.props.camera {
                source = Some(VideoSource::Camera);
            } else {
                source.get_or_insert(VideoSource::Screencast);
            }
        }
        if let Some(source) = source {
            out.push(VideoStream {
                id,
                app: n.props.app.clone(),
                source,
            });
        }
    }
    out
}

fn node_mut(s: &mut Session, d: DeviceRef) -> Result<&mut NodeEntry, AudioError> {
    let (id, serial) = match d {
        DeviceRef::DefaultSink => (default_id(s, Direction::Sink), None),
        DeviceRef::DefaultSource => (default_id(s, Direction::Source), None),
        DeviceRef::Id { id, serial } => (Some(id), serial),
    };
    id.and_then(|id| s.nodes.get_mut(&id))
        .filter(|n| n.ready && serial_matches(n.serial.as_deref(), serial))
        .ok_or(AudioError::UnknownDevice(d))
}

/// A node whose `object.serial` reads `node` is the device a reference
/// with `wanted` names: any node when the reference has no serial, and
/// (as [`AudioState::serials`] compares them) a node without a readable
/// serial too.
fn serial_matches(node: Option<&str>, wanted: Option<u64>) -> bool {
    match (node.and_then(|v| v.parse::<u64>().ok()), wanted) {
        (Some(have), Some(want)) => have == want,
        _ => true,
    }
}

/// Writes volume or mute to node `id`: through its card's active route
/// when it has one (as `wpctl` and pipewire-pulse do, so the hardware
/// mixer moves and the session manager saves it), else to its `Props`.
/// Where a write went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Written {
    /// The node's `Props`: its echo is exact.
    Node,
    /// A card's `Route`: its echo is quantized to the mixer's steps.
    Route,
}

fn write(s: &Session, id: u32, props: &Props) -> Result<Written, AudioError> {
    let n = s
        .nodes
        .get(&id)
        .ok_or(AudioError::UnknownDevice(DeviceRef::id(id)))?;
    let via = write_via(n.link, |device| {
        let profile_device = n.link?.profile_device;
        s.devices.get(&device)?.routes.active(profile_device)
    });
    match via {
        WriteVia::Route { device, route } => {
            let d = s.devices.get(&device).ok_or_else(|| {
                AudioError::Failed(format!("device {device} of node {id} is gone"))
            })?;
            let bytes = route.write_pod(props).map_err(AudioError::Failed)?;
            let pod = Pod::from_bytes(&bytes)
                .ok_or_else(|| AudioError::Failed("bad Route pod".into()))?;
            d.proxy.set_param(ParamType::Route, 0, pod);
            Ok(Written::Route)
        }
        WriteVia::Node => {
            let bytes = props.to_pod().map_err(AudioError::Failed)?;
            let pod = Pod::from_bytes(&bytes)
                .ok_or_else(|| AudioError::Failed("bad Props pod".into()))?;
            n.proxy.set_param(ParamType::Props, 0, pod);
            Ok(Written::Node)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_with_a_serial_names_only_that_device() {
        assert!(serial_matches(Some("100"), Some(100)));
        // The id now holds another device.
        assert!(!serial_matches(Some("205"), Some(100)));
        // No serial in the reference: whatever holds the id.
        assert!(serial_matches(Some("205"), None));
        // A node without a readable serial compares as unchanged.
        assert!(serial_matches(None, Some(100)));
        assert!(serial_matches(Some("x"), Some(100)));
    }

    #[test]
    fn writes_go_through_the_active_route_of_a_card_node() {
        let route = Route {
            index: 4,
            device: 1,
        };
        let routes = |device: u32| (device == 50).then_some(route);
        // A null sink, or any node of no card: its Props.
        assert_eq!(write_via(None, routes), WriteVia::Node);
        // A card's node whose profile device has an active route.
        let link = RouteLink {
            device: 50,
            profile_device: 1,
        };
        assert_eq!(
            write_via(Some(link), routes),
            WriteVia::Route { device: 50, route }
        );
        // A card without that route (another profile device, or no
        // routes at all, e.g. a pro-audio profile): its Props.
        let other = RouteLink {
            profile_device: 0,
            ..link
        };
        assert_eq!(write_via(Some(other), routes), WriteVia::Node);
        let elsewhere = RouteLink { device: 51, ..link };
        assert_eq!(write_via(Some(elsewhere), routes), WriteVia::Node);
    }

    #[test]
    fn node_links_come_from_its_properties() {
        assert_eq!(
            RouteLink::of(Some("48"), Some("1")),
            Some(RouteLink {
                device: 48,
                profile_device: 1
            })
        );
        assert_eq!(RouteLink::of(Some("48"), None), None);
        assert_eq!(RouteLink::of(None, Some("1")), None);
        assert_eq!(RouteLink::of(Some("x"), Some("1")), None);
    }

    #[test]
    fn a_device_uses_only_its_current_set_of_routes() {
        let r = |index, device| Route { index, device };
        let mut routes = Routes::default();
        // Before any info and set: nothing.
        assert_eq!(routes.active(0), None);
        assert!(routes.info(Some(0b111)));
        assert_eq!(routes.active(0), None);
        routes.route(r(2, 0));
        routes.route(r(5, 1));
        assert_eq!(routes.active(0), Some(r(2, 0)));
        assert_eq!(routes.active(1), Some(r(5, 1)));
        // The same flags again (another param changed): kept.
        assert!(!routes.info(Some(0b111)));
        assert_eq!(routes.active(1), Some(r(5, 1)));
        // The routes changed (the serial bit toggled): none is used
        // until the new set comes, which replaces the old one.
        assert!(routes.info(Some(0b110)));
        assert_eq!(routes.active(0), None);
        routes.route(r(3, 1));
        assert_eq!(routes.active(1), Some(r(3, 1)));
        assert_eq!(routes.active(0), None);
        // A set with no routes never comes: none is used.
        routes.info(Some(0b111));
        assert_eq!(routes.active(1), None);
    }

    /// (card-params) An info event whose properties did not change leaves
    /// a node on its card: only one that carries them says where it is.
    #[test]
    fn a_node_stays_on_its_card_through_an_info_without_properties() {
        let on_card = Some((
            Some(RouteLink {
                device: 59,
                profile_device: 1,
            }),
            Some(59),
        ));
        assert_eq!(node_place(true, Some("59"), Some("1")), on_card);
        assert_eq!(node_place(false, None, None), None);
        assert_eq!(node_place(false, Some("59"), Some("1")), None);
        // Properties that changed and name no card: off any card.
        assert_eq!(node_place(true, None, None), Some((None, None)));
    }

    /// (card-params) A changed param is asked for again only while it is
    /// there and readable: the serial bit alone, or a param gone, is not.
    #[test]
    fn a_changed_param_is_asked_for_while_readable() {
        use pipewire::spa::sys::{
            SPA_PARAM_INFO_READ, SPA_PARAM_INFO_SERIAL, SPA_PARAM_INFO_WRITE,
        };
        assert!(ask_again(Some(SPA_PARAM_INFO_READ)));
        assert!(ask_again(Some(
            SPA_PARAM_INFO_SERIAL | SPA_PARAM_INFO_READ | SPA_PARAM_INFO_WRITE
        )));
        assert!(!ask_again(Some(SPA_PARAM_INFO_SERIAL)));
        assert!(!ask_again(Some(0)));
        assert!(!ask_again(None));
    }

    fn profile(index: i32, name: &str, priority: i32, available: Availability) -> pod::Profile {
        pod::Profile {
            index,
            name: name.into(),
            description: format!("{name}!"),
            priority,
            available,
        }
    }

    /// (audio-routing) A card's profiles are shown a whole set at a time:
    /// nothing before the first set's sync is back, a new list only at
    /// the sync after its flags changed, the active profile alone when
    /// only it changed.
    #[test]
    fn a_card_shows_a_whole_set_of_profiles() {
        let a2dp = profile(1, "a2dp-sink", 20, Availability::Yes);
        let hsp = profile(2, "headset-head-unit", 10, Availability::Yes);
        let mut p = Profiles::default();
        // Bound: the first info announces both params.
        assert_eq!(
            p.info(Some(0b011), Some(0b011)),
            [ParamType::EnumProfile, ParamType::Profile]
        );
        p.syncing(7);
        p.param(ProfileParam::Listed(a2dp.clone()));
        assert!(!p.done(6), "an earlier sync");
        assert!(p.listed.is_empty(), "half a set shown");
        p.param(ProfileParam::Listed(hsp.clone()));
        p.param(ProfileParam::Active(1));
        assert!(p.done(7));
        assert_eq!(p.listed, [a2dp.clone(), hsp.clone()]);
        assert_eq!(p.active, Some(1));
        // Another sync comes back: nothing changes.
        assert!(!p.done(8));
        // A param that no info announced is no set's.
        p.param(ProfileParam::Listed(profile(
            9,
            "stray",
            0,
            Availability::Yes,
        )));
        p.param(ProfileParam::Active(9));
        assert!(!p.done(9));
        assert_eq!((p.listed.len(), p.active), (2, Some(1)));
        // The same flags again (another param changed): nothing collected.
        assert!(p.info(Some(0b011), Some(0b011)).is_empty());

        // The profile switched: only the active flags changed, so the
        // list stays as shown and the new active one shows at the sync.
        assert_eq!(p.info(Some(0b011), Some(0b111)), [ParamType::Profile]);
        p.syncing(12);
        p.param(ProfileParam::Active(2));
        assert_eq!(p.active, Some(1), "shown before its sync");
        assert!(p.done(12));
        assert_eq!(p.active, Some(2));
        assert_eq!(p.listed, [a2dp.clone(), hsp.clone()]);

        // The list changed (a profile became unavailable): the new set
        // replaces the old one whole, at its sync and not before.
        let hsp_gone = profile(2, "headset-head-unit", 10, Availability::No);
        assert_eq!(p.info(Some(0b111), Some(0b111)), [ParamType::EnumProfile]);
        p.syncing(15);
        p.param(ProfileParam::Listed(hsp_gone.clone()));
        assert!(!p.done(14));
        assert_eq!(p.listed, [a2dp.clone(), hsp.clone()]);
        p.param(ProfileParam::Listed(a2dp.clone()));
        assert!(p.done(15));
        assert_eq!(p.listed, [hsp_gone, a2dp]);
        assert_eq!(p.active, Some(2), "a list-only change keeps the active one");
        // The params went away: an empty set, at its sync.
        assert_eq!(
            p.info(None, None),
            [ParamType::EnumProfile, ParamType::Profile]
        );
        p.syncing(20);
        assert!(p.done(21));
        assert!(p.listed.is_empty());
        assert_eq!(p.active, None);
    }

    /// (audio-routing) What a device lists: best first, `off` left out,
    /// the active one marked, unavailable only when the card says so.
    #[test]
    fn profiles_are_listed_best_first_without_off() {
        let listed = [
            profile(0, "off", 0, Availability::Yes),
            profile(1, "output:analog-stereo", 6500, Availability::Unknown),
            profile(2, "output:hdmi-stereo", 5900, Availability::No),
            profile(3, "pro-audio", 1, Availability::Yes),
            profile(
                4,
                "output:analog-stereo+input:analog-stereo",
                6500,
                Availability::Yes,
            ),
        ];
        let shown = profiles_of(&listed, Some(4), 77);
        let names: Vec<&str> = shown.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "output:analog-stereo",
                "output:analog-stereo+input:analog-stereo",
                "output:hdmi-stereo",
                "pro-audio"
            ]
        );
        let active: Vec<bool> = shown.iter().map(|p| p.active).collect();
        assert_eq!(active, [false, true, false, false]);
        let available: Vec<bool> = shown.iter().map(|p| p.available).collect();
        assert_eq!(available, [true, true, false, true]);
        assert!(shown.iter().all(|p| p.card == 77));
        assert_eq!(shown[0].description, "output:analog-stereo!");
        // The card's `off` in use: none is active.
        assert!(profiles_of(&listed, Some(0), 77).iter().all(|p| !p.active));
        assert!(profiles_of(&[], Some(1), 77).is_empty());
        // A card's key is its serial, else its id.
        assert_eq!(card_key(48, Some("1203")), 1203);
        assert_eq!(card_key(48, None), 48);
        assert_eq!(card_key(48, Some("x")), 48);
    }

    /// (audio-routing) A card's profiles reach its device and come back
    /// to the card: a node whose `device.id` is 48 lists the profiles of
    /// card 48 (found by that global id, not the node's own id), keyed by
    /// the card's own serial 1203 (not the node's), and `p.select()` on
    /// one of them finds card 48 again by that key and its profile's
    /// index.
    #[test]
    fn a_device_lists_its_cards_profiles_and_select_finds_the_card() {
        let mut headset = Profiles::default();
        headset.info(Some(1), Some(1));
        headset.syncing(1);
        headset.param(ProfileParam::Listed(profile(
            1,
            "a2dp-sink",
            20,
            Availability::Yes,
        )));
        headset.param(ProfileParam::Listed(profile(
            2,
            "headset-head-unit",
            10,
            Availability::Yes,
        )));
        headset.param(ProfileParam::Active(1));
        assert!(headset.done(1));
        let mut speakers = Profiles::default();
        speakers.info(Some(1), Some(1));
        speakers.syncing(1);
        speakers.param(ProfileParam::Listed(profile(
            4,
            "output:analog-stereo",
            6500,
            Availability::Yes,
        )));
        assert!(speakers.done(1));
        // Cards by global id: the headset 48 (serial 1203), the speakers
        // 49 (serial 1300). Nodes have other ids and serials: a node's
        // own id 1203 or 61 is no card.
        let cards: BTreeMap<u32, (Option<&str>, &Profiles)> = [
            (48, (Some("1203"), &headset)),
            (49, (Some("1300"), &speakers)),
        ]
        .into();
        let card_of = |c: u32| cards.get(&c).map(|(serial, p)| (*p, *serial));

        let listed = device_profiles(Some(48), card_of);
        let names: Vec<&str> = listed.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["a2dp-sink", "headset-head-unit"]);
        assert!(listed.iter().all(|p| p.card == 1203), "{listed:?}");
        assert_eq!(
            listed.iter().map(|p| p.active).collect::<Vec<_>>(),
            [true, false]
        );
        assert_eq!(device_profiles(Some(49), card_of)[0].card, 1300);
        // A node of no card (a null sink), or of a card not bound.
        assert!(device_profiles(None, card_of).is_empty());
        assert!(device_profiles(Some(61), card_of).is_empty());

        let all = || cards.iter().map(|(id, (serial, p))| (*id, *serial, *p));
        // `p.select()` on the headset's second profile: card 48, index 2.
        let hsp = &listed[1];
        assert_eq!(profile_target(all(), hsp.card, &hsp.name), Ok((48, 2)));
        assert_eq!(
            profile_target(all(), 1300, "output:analog-stereo"),
            Ok((49, 4))
        );
        // The card's global id is not its key once it has a serial.
        assert_eq!(
            profile_target(all(), 48, "a2dp-sink"),
            Err(AudioError::UnknownCard(48))
        );
        // A profile of another card.
        assert_eq!(
            profile_target(all(), 1203, "output:analog-stereo"),
            Err(AudioError::UnknownProfile {
                card: 1203,
                profile: "output:analog-stereo".into()
            })
        );
        // A card with no serial is keyed, and found, by its id.
        let bare = [(50, None, &speakers)];
        assert_eq!(
            device_profiles(Some(50), |_| Some((&speakers, None)))[0].card,
            50
        );
        assert_eq!(
            profile_target(bare, 50, "output:analog-stereo"),
            Ok((50, 4))
        );
    }

    /// (audio-routing) A card's `EnumProfile` items are its profiles, its
    /// `Profile` param the one in use; other params are none of these.
    #[test]
    fn profile_params_are_told_apart() {
        use pipewire::spa::sys;
        let item = pod::tests::profile_bytes(2, "a2dp-sink", sys::SPA_PARAM_EnumProfile);
        let Some(ProfileParam::Listed(p)) = profile_param(ParamType::EnumProfile, &item) else {
            panic!("an EnumProfile item is a listed profile");
        };
        assert_eq!((p.index, p.name.as_str()), (2, "a2dp-sink"));
        let active = pod::tests::profile_bytes(3, "headset-head-unit", sys::SPA_PARAM_Profile);
        assert_eq!(
            profile_param(ParamType::Profile, &active),
            Some(ProfileParam::Active(3))
        );
        assert_eq!(profile_param(ParamType::Route, &item), None);
        assert_eq!(profile_param(ParamType::Props, &item), None);
        assert_eq!(profile_param(ParamType::EnumProfile, b"not a pod"), None);
    }

    /// (audio-routing) A stream plays to the device its links reach.
    #[test]
    fn a_stream_plays_to_the_device_it_is_linked_to() {
        // Devices: sinks 30, 31; source 40. 50 is another program's
        // stream, 60 Strand's own meter.
        let devices = [30, 31, 40];
        let is_device = |id: u32| devices.contains(&id);
        let links = |l: &[(u32, u32)]| -> BTreeMap<u32, (u32, u32)> {
            l.iter()
                .enumerate()
                .map(|(i, &l)| (100 + i as u32, l))
                .collect()
        };
        // A player (70): its two channels go into sink 31.
        let l = links(&[(70, 31), (70, 31), (31, 60)]);
        assert_eq!(
            linked_device(70, StreamDirection::Output, &l, is_device),
            Some(31)
        );
        // A recorder (71) of source 40, and a visualiser (72) of sink 30's
        // monitor (its ports are the sink node's own).
        let l = links(&[(40, 71), (30, 72), (30, 72)]);
        assert_eq!(
            linked_device(71, StreamDirection::Input, &l, is_device),
            Some(40)
        );
        assert_eq!(
            linked_device(72, StreamDirection::Monitor, &l, is_device),
            Some(30)
        );
        // Direction matters: a player's incoming links are not where it
        // plays.
        assert_eq!(
            linked_device(71, StreamDirection::Output, &l, is_device),
            None
        );
        // No links, or links only to what is not a listed device.
        assert_eq!(
            linked_device(70, StreamDirection::Output, &BTreeMap::new(), is_device),
            None
        );
        let l = links(&[(70, 50), (70, 60)]);
        assert_eq!(
            linked_device(70, StreamDirection::Output, &l, is_device),
            None
        );
        // Mid-move, linked to two devices: the most links win, the lowest
        // id on a tie.
        let l = links(&[(70, 30), (70, 31), (70, 31)]);
        assert_eq!(
            linked_device(70, StreamDirection::Output, &l, is_device),
            Some(31)
        );
        let l = links(&[(70, 31), (70, 30)]);
        assert_eq!(
            linked_device(70, StreamDirection::Output, &l, is_device),
            Some(30)
        );
    }

    /// (audio-routing) A move writes what pipewire-pulse writes for
    /// `pactl move-sink-input`: `target.node` cleared and `target.object`
    /// the device's serial, or both cleared for a move to the default.
    #[test]
    fn a_move_writes_what_pactl_move_sink_input_writes() {
        assert_eq!(
            move_keys(StreamDirection::Output, Direction::Sink, false, 1234),
            Some([
                ("target.node", None),
                ("target.object", Some(("Spa:Id", "1234".to_owned())))
            ])
        );
        assert_eq!(
            move_keys(StreamDirection::Output, Direction::Sink, true, 1234),
            Some([("target.node", None), ("target.object", None)])
        );
        assert!(move_keys(StreamDirection::Input, Direction::Source, false, 9).is_some());
        assert!(move_keys(StreamDirection::Monitor, Direction::Sink, false, 9).is_some());
        for (stream, target) in [
            (StreamDirection::Output, Direction::Source),
            (StreamDirection::Input, Direction::Sink),
            (StreamDirection::Monitor, Direction::Source),
        ] {
            for default in [false, true] {
                assert_eq!(
                    move_keys(stream, target, default, 9),
                    None,
                    "{stream:?} to a {target:?}"
                );
            }
        }
        // A recorder of a sink's sound is listed as `monitor`.
        let props = NodeProps {
            capture_sink: true,
            ..NodeProps::default()
        };
        assert_eq!(
            listed_direction(StreamDirection::Input, &props),
            StreamDirection::Monitor
        );
        assert_eq!(
            listed_direction(StreamDirection::Input, &NodeProps::default()),
            StreamDirection::Input
        );
        assert_eq!(
            listed_direction(StreamDirection::Output, &props),
            StreamDirection::Output
        );
    }

    #[test]
    fn echoes_of_recent_writes_read_back_as_written() {
        let mut e = Echoes::default();
        // Not ours: the cube root.
        assert_eq!(e.read(&[0.125, 0.125]), Some(0.5));
        // A slider sends three writes before the first echo.
        for v in [0.3, 0.31, 0.32] {
            e.wrote(v, vec![linear(v); 2], false);
        }
        // The echoes come back one by one, each as written.
        assert_eq!(e.read(&[linear(0.3); 2]), Some(0.3));
        assert_eq!(e.read(&[linear(0.31); 2]), Some(0.31));
        assert_eq!(e.read(&[linear(0.32); 2]), Some(0.32));
        // Another program's volume reads as it is.
        e.wrote(0.9, vec![linear(0.9)], false);
        assert_eq!(e.read(&[0.008]), perceptual(&[0.008]));
    }

    #[test]
    fn an_echo_of_a_forgotten_write_still_reads_as_written() {
        let mut e = Echoes::default();
        // A slider drag: more writes than the ring holds before the first
        // echo, on the grid (as `strand set` and a slider's steps are).
        let grid: Vec<f64> = (0..ECHOES as u32 + 10)
            .map(|i| f64::from(300 + i) / 1000.0)
            .collect();
        for v in &grid {
            e.wrote(*v, vec![linear(*v); 2], false);
        }
        assert_eq!(e.written.len(), ECHOES);
        // The oldest writes are forgotten, and their echoes still read as
        // written (not 0.3000000025939058).
        for v in &grid {
            assert_eq!(e.read(&[linear(*v); 2]), Some(*v));
        }
        // Off the grid: any of the last ECHOES reads as written.
        let off: Vec<f64> = (0..ECHOES as u32)
            .map(|i| 0.2 + f64::from(i) * 0.001_234_567)
            .collect();
        for v in &off {
            e.wrote(*v, vec![linear(*v); 2], false);
        }
        for v in &off {
            assert_eq!(e.read(&[linear(*v); 2]), Some(*v));
        }
    }

    #[test]
    fn a_quantized_echo_reads_as_written() {
        // A card's route moves the mixer in steps: its echo is close to,
        // not exactly, the volume written.
        let mut e = Echoes::default();
        e.wrote(0.37, vec![linear(0.37); 2], true);
        assert_eq!(e.read(&[linear(0.3681); 2]), Some(0.37));
        // Farther than that is another volume.
        let other = e.read(&[linear(0.38); 2]).unwrap();
        assert!((other - 0.38).abs() < 1e-6, "{other}");
        // A write to a node's `Props` echoes exactly: a near miss is
        // another volume, read as it is.
        let mut e = Echoes::default();
        e.wrote(0.37, vec![linear(0.37); 2], false);
        assert_eq!(e.read(&[linear(0.368); 2]), Some(0.368));
    }

    #[test]
    fn inotify_events_that_end_or_overflow_the_watch() {
        let name = OsString::from("pipewire-0");
        let mut seen = Seen::default();
        let other = std::ffi::CString::new("other").unwrap();
        seen.add(3, inotify::ReadFlags::CREATE, Some(&other), &name);
        assert_eq!(seen, Seen::default());
        let ours = std::ffi::CString::new("pipewire-0").unwrap();
        seen.add(3, inotify::ReadFlags::CREATE, Some(&ours), &name);
        assert!(seen.hit);
        let mut seen = Seen::default();
        seen.add(-1, inotify::ReadFlags::QUEUE_OVERFLOW, None, &name);
        assert!(seen.hit, "an overflow may have lost the socket's event");
        let mut seen = Seen::default();
        seen.add(3, inotify::ReadFlags::IGNORED, None, &name);
        assert_eq!(seen.gone, [3]);
        assert!(!seen.hit);
    }

    #[test]
    fn only_a_missing_socket_is_waited_for() {
        let dir = std::env::temp_dir().join(format!("strand-pw-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("pipewire-0");
        let _ = std::fs::remove_file(&socket);
        let remote = socket.display().to_string();
        let watch = SocketWatch::new(Some(&remote)).unwrap().unwrap();
        assert!(watch.socket_missing());
        // A stale socket (a crashed daemon's), or one that refuses: the
        // timer keeps trying.
        std::fs::write(&socket, b"").unwrap();
        assert!(!watch.socket_missing());
        // No inotify instance for this socket: an error, not a watch; the
        // denial ends and the watch can be made again.
        deny_inotify(&remote, true);
        assert!(matches!(
            SocketWatch::new(Some(&remote)),
            Some(Err(rustix::io::Errno::MFILE))
        ));
        deny_inotify(&remote, false);
        assert!(matches!(SocketWatch::new(Some(&remote)), Some(Ok(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_a_broken_connection_counts_as_lost() {
        assert!(disconnected(-32)); // EPIPE
        assert!(disconnected(-104)); // ECONNRESET
        assert!(!disconnected(-22)); // EINVAL: a bad request
        assert!(!disconnected(-2)); // ENOENT
        assert!(!disconnected(0));
    }
}
