//! `notifications`: the shell's own notification server
//! (`org.freedesktop.Notifications`, Desktop Notifications spec 1.2) as
//! a zbus `#[interface]` on a session-bus connection of its own, so the
//! name goes with the connection when the service stops.
//!
//! - `Notify` (`replaces_id`, actions, hints: `urgency`, `image-data`,
//!   `image-path`, `desktop-entry`, `resident`, and (services-round)
//!   `value` as `progress`, `category`; `expire_timeout`),
//!   `CloseNotification`, `GetCapabilities`, `GetServerInformation`; the
//!   `NotificationClosed`, `ActionInvoked`, (services-round)
//!   `NotificationReplied` (KDE's `inline-reply` capability, advertised
//!   only while the loaded program names `can_reply` or `reply`
//!   ([`offer_replies`]): an `inline-reply` action makes `can_reply`, and
//!   `n.reply(text)` answers it) and (M5) `ActivationToken` signals: an
//!   `invoke` or `activate` from a handler a press started sends the
//!   xdg-activation token for that press first, so the app that sent the
//!   notification may raise its window (the `activation` module; the
//!   token waits at most 200 ms, then the action goes without one).
//!   (services-round) Every signal goes to the notification's sender
//!   alone (a unicast signal, as KDE's server sends them), never to the
//!   whole bus: a reply's text and an activation token are the sender's.
//! - The store: `popups` (shown now), `all` (kept, at most [`KEPT`]),
//!   `count`, `dnd`, the `received` event; `n.expire()` ends a popup (the
//!   notification stays open in `all`: the server keeps notifications,
//!   `persistence`), `n.dismiss()` closes it (dismissed), `n.activate()`
//!   invokes its `default` action, `a.invoke()` one of its buttons,
//!   `clear()` closes every one. A notification is closed (one
//!   `NotificationClosed`) exactly when it leaves `all`; beyond [`KEPT`]
//!   the oldest closes as expired. The server sets no timers: the shell
//!   expires popups (`after n.timeout ?? 6s { n.expire() }`), so an idle
//!   server wakes nothing.
//! - `image-data` is checked and written as a PNG off the runtime thread
//!   ([`crate::pixmap`]), kept while its notification is. At most
//!   [`IMAGES_QUEUED`] pictures wait to be written; beyond that a sender's
//!   picture is left out (its notification still arrives), so a flood of
//!   large pictures cannot queue unbounded memory.
//! - Notifications belong to the run that received them: when the server
//!   stops (nobody reads `notifications` for 5 s) each one still open is
//!   closed (`NotificationClosed`, reason 3) before the name goes, so ids
//!   are never reused for a notification still shown.
//! - **History across restarts** (gap 35, decisions.md m6-service-gaps):
//!   while `remember` is on (the default), `all` is kept in the persist
//!   store (`services:notifications.all`, JSON, the newest [`KEPT`], a
//!   sender's `transient` ones left out, and only a sender's own
//!   `image-path`, never our runtime-dir pictures), saved 1 s after the
//!   last change off the runtime (the latest save wins), and once more as
//!   the run ends. A new run restores it before it asks for the name: the
//!   restored notifications are renumbered 1..=n below every new id, come
//!   back without actions (their senders cannot hear an answer) and
//!   without pictures that are gone, never as popups and without
//!   `received`; closing one sends no D-Bus signal, and `n.activate()`
//!   only dismisses it. Writing `remember = false` erases the file at once
//!   and keeps the choice (`services:notifications.remember`). Without a
//!   state directory ([`Config::state`] `None`) nothing is kept and a new
//!   run starts with none.
//! - **Another server owns the name** (dunst, mako, a desktop's): the
//!   name is asked for without queueing, and the run raises a notice
//!   naming the owner's process (`GetConnectionUnixProcessID`,
//!   `/proc/<pid>/comm`, and its systemd user unit when it has one:
//!   `GetUnitByPID`) and how to stop it (`kill <pid>`; `pkill -x` only
//!   for a command that is not an interpreter; a desktop's own shell is
//!   told to turn its notifications off instead). There is never a silent
//!   second server, and no polling: the run follows `NameOwnerChanged`
//!   and asks for the name again the moment it is free, then resolves
//!   the notice.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::{Datelike, Timelike};
use tokio::sync::mpsc;
use zbus::fdo::RequestNameReply;
use zbus::zvariant::OwnedValue;

use crate::dbus::clipped;
use crate::lean::{ImageData, Lean, Typed};
use crate::{Call, Cx, Event, Msg, ServiceError, Store, service};

/// The schema the `notifications` service serves.
pub const SCHEMA: &str = strand_services_schema::NOTIFICATIONS;

/// The bus name the server owns.
pub const NAME: &str = "org.freedesktop.Notifications";
/// Its object path.
pub const PATH: &str = "/org/freedesktop/Notifications";

/// How many notifications `all` keeps: beyond it, the oldest closes as
/// expired. A bound on a client sending notifications in a loop, which
/// would otherwise grow memory without end, not the memory budget
/// (design.md: budgets are test targets, never limits on a shell): far
/// past any history a person reads (mako keeps 5, dunst 20).
pub const KEPT: usize = 1000;

/// (review) How many `popups` are up at once: beyond it the oldest ends as if
/// it had expired, and stays in `all`. More than any screen shows, and few
/// enough that a shell may go through them for each that arrives (the usual
/// `for p in notifications.popups { … }` in `on notifications.received`).
pub const SHOWN: usize = 100;

/// The most bytes of a `body` kept: over a thousand words ((review) it was
/// the 64 KiB the text engine shapes, and a hundred popups of that length
/// took gigabytes to draw). Like the other caps below, a bound on
/// what one bus peer may make the shell hold (design.md: limits against
/// input that would grow memory without end stay), applied as a
/// notification arrives and cut at a char boundary.
pub const MAX_BODY: usize = 8 * 1024;
/// The most bytes of a `summary` and of an app name kept.
pub const MAX_TEXT: usize = 1024;
/// The most bytes of `app_icon` and of a string hint (`category`,
/// `desktop-entry`, `image-path`) kept.
pub const MAX_HINT: usize = 1024;
/// The most bytes of an action's label kept, and of a key: an action
/// whose key is longer is left out (a key is what `ActionInvoked` sends
/// back, so it is never cut).
pub const MAX_ACTION_TEXT: usize = 256;
/// The most buttons (`actions`) a notification keeps; the rest are left
/// out (`default` and `inline-reply` are still seen anywhere in the list).
pub const MAX_ACTIONS: usize = 16;
/// The most text bytes `all` keeps beside [`KEPT`]: beyond it the oldest
/// closes as expired, and the remembered history is cut to it too.
pub const KEPT_BYTES: usize = 16 << 20;
/// A remembered history file larger than this is not read (it was not
/// written by [`history_text`], which keeps it under [`KEPT_BYTES`]).
const HISTORY_FILE_MAX: u64 = (KEPT_BYTES as u64) + (1 << 20);

/// [`clipped`], in place ((review) giving back what it cut: a text of 100
/// MB cut to 64 KB held the 100).
fn clip(mut s: String, max: usize) -> String {
    let cut = clipped(&s, max).len();
    s.truncate(cut);
    s.shrink_to_fit();
    s
}

/// The text bytes a notification holds, as [`KEPT_BYTES`] counts them.
fn text_bytes(n: &Notification) -> usize {
    let opt = |s: &Option<String>| s.as_ref().map_or(0, String::len);
    n.app.name.len()
        + n.app.icon.len()
        + n.summary.len()
        + n.body.len()
        + opt(&n.image)
        + opt(&n.category)
        + opt(&n.desktop_entry)
        + n.actions
            .iter()
            .map(|a| a.id.len() + a.label.len())
            .sum::<usize>()
}

/// How many of `all`'s oldest close so that at most [`KEPT`] stay and
/// their text is at most [`KEPT_BYTES`] (the newest always stays).
fn over_kept(all: &[Notification]) -> usize {
    let mut over = all.len().saturating_sub(KEPT);
    let mut total: usize = all[over..].iter().map(text_bytes).sum();
    while total > KEPT_BYTES && over + 1 < all.len() {
        total -= text_bytes(&all[over]);
        over += 1;
    }
    over
}

/// (review) The bytes of notifications that may wait to be shown: while
/// more do (a program sends faster than the shell draws), `Notify` is
/// answered with an error. The bus hands a program's calls over however
/// far behind the shell is, so what waits here is the shell's memory.
pub const WAITING_BYTES: usize = 16 << 20;

/// How many `image-data` pictures may wait to be written: beyond it a
/// new notification's picture is left out.
pub const IMAGES_QUEUED: usize = 8;

/// The persist store path of the remembered notifications.
pub const HISTORY_PATH: &str = "services:notifications.all";
/// The persist store path of `remember` (`0` or `1`).
pub const REMEMBER_PATH: &str = "services:notifications.remember";
/// How long after the last change to `all` it is saved.
pub const SAVE_AFTER: Duration = Duration::from_millis(1000);
/// The longest a change to `all` waits to be saved: a sender replacing a
/// notification more often than [`SAVE_AFTER`] (a progress bar) does not
/// keep postponing the save, which a crash would then lose.
pub const SAVE_WITHIN: Duration = Duration::from_secs(5);
/// The remembered notifications' format.
const HISTORY_VERSION: u32 = 1;

/// Where a `notifications` service keeps its history.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    /// The persist store's directory (`None`: nothing is remembered).
    pub state: Option<PathBuf>,
}

impl Config {
    /// The persist store's directory from the environment
    /// (`$XDG_STATE_HOME/strand/persist`).
    pub fn from_env() -> Config {
        Config {
            state: strand_core::PersistStore::from_env()
                .ok()
                .map(|s| s.dir().to_path_buf()),
        }
    }
}

static CONFIG: Mutex<Option<Config>> = Mutex::new(None);

/// Use `config` instead of [`Config::from_env`] for services started
/// from now on (`None`: the environment again).
pub fn set_config(config: Option<Config>) {
    *CONFIG.lock().unwrap_or_else(PoisonError::into_inner) = config;
}

fn config() -> Config {
    CONFIG
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .unwrap_or_else(Config::from_env)
}

/// What `GetServerInformation` answers as the spec version: 1.2, with
/// its `ActivationToken` signal (M5; decisions.md m5-platform).
pub const SPEC_VERSION: &str = "1.2";

/// What `GetCapabilities` answers, `inline-reply` aside
/// ([`offer_replies`]).
pub const CAPABILITIES: &[&str] = &[
    "actions",
    "body",
    "body-markup",
    "icon-static",
    "persistence",
];

/// (services-round) KDE's `inline-reply` capability: an `inline-reply`
/// action is answered by `NotificationReplied(id, text)`.
pub const INLINE_REPLY: &str = "inline-reply";

static REPLIES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// (services-round) Whether the server offers inline replies: the binary
/// sets it from each loaded program, true when the program names
/// `Notification.can_reply` or `reply` anywhere. An app told of the
/// capability sends an `inline-reply` action in place of its own "Reply"
/// button, so a shell that shows no reply field must not advertise it;
/// while it is off, an `inline-reply` action an app sends anyway is an
/// ordinary button among `actions`.
pub fn offer_replies(on: bool) {
    REPLIES.store(on, Ordering::Relaxed);
}

fn replies_offered() -> bool {
    REPLIES.load(Ordering::Relaxed)
}

/// What `GetCapabilities` answers now.
pub fn capabilities() -> Vec<String> {
    let mut caps: Vec<String> = CAPABILITIES.iter().map(|c| c.to_string()).collect();
    if replies_offered() {
        caps.push(INLINE_REPLY.to_string());
        caps.sort();
    }
    caps
}

/// A notification's urgency.
#[derive(crate::Data, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[data(name = "Urgency")]
pub enum Urgency {
    Low,
    #[default]
    Normal,
    Critical,
}

/// A `Date` (the clock's record): year, month, day, weekday (Monday 1),
/// and the time of day to the minute (null for a date alone).
#[derive(crate::Data, Clone, Debug, Default, PartialEq)]
#[data(name = "Date")]
pub struct Date {
    pub year: i64,
    pub month: i64,
    pub day: i64,
    pub weekday: i64,
    pub hour: Option<i64>,
    pub minute: Option<i64>,
}

impl Date {
    /// Now, to the minute, in the local zone: a notification's `time`.
    pub fn now() -> Date {
        Date::at(chrono::Local::now().naive_local())
    }

    /// `t` to the minute.
    pub fn at(t: chrono::NaiveDateTime) -> Date {
        let d = t.date();
        Date {
            year: i64::from(d.year()),
            month: i64::from(d.month()),
            day: i64::from(d.day()),
            weekday: i64::from(d.weekday().number_from_monday()),
            hour: Some(i64::from(t.hour())),
            minute: Some(i64::from(t.minute())),
        }
    }
}

/// The app that sent a notification.
#[derive(crate::Data, Clone, Debug, Default, PartialEq)]
#[data(name = "NotificationApp")]
pub struct NotificationApp {
    pub name: String,
    pub icon: String,
}

/// A button a notification offers.
#[derive(crate::Data, Clone, Debug, Default, PartialEq)]
#[data(name = "NotificationAction", key = id)]
pub struct NotificationAction {
    pub id: String,
    pub label: String,
    pub notification: i64,
}

/// A desktop notification.
#[derive(crate::Data, Clone, Debug, Default, PartialEq)]
#[data(name = "Notification", key = id)]
pub struct Notification {
    pub id: i64,
    pub app: NotificationApp,
    pub summary: String,
    /// Shared: the lists are copied at each change, and the longest text
    /// with them otherwise.
    pub body: Arc<str>,
    pub image: Option<String>,
    pub urgency: Urgency,
    pub timeout: Option<Duration>,
    pub persistent: bool,
    pub time: Date,
    pub actions: Vec<NotificationAction>,
    pub progress: Option<f64>,
    pub category: Option<String>,
    pub desktop_entry: Option<String>,
    pub can_reply: bool,
    pub can_activate: bool,
}

/// The notification an action is of. (review) By its id alone: a config
/// that answers each arrival with an action on every popup showing queued
/// a copy of a notification with each.
#[derive(crate::Data, Clone, Copy, Debug, PartialEq)]
#[data(name = "Notification", key = id)]
pub struct NotificationId {
    pub id: i64,
}

/// `notifications`' actions.
#[derive(Call, Debug)]
pub enum NotificationsAction {
    /// `notifications.clear()`.
    Clear,
    /// `n.expire()`.
    Expire { item: NotificationId },
    /// `n.dismiss()`.
    Dismiss { item: NotificationId },
    /// `n.activate()`.
    Activate { item: NotificationId },
    /// `a.invoke()`.
    Invoke { item: NotificationAction },
    /// (services-round) `n.reply(text)`.
    Reply { item: NotificationId, text: String },
}

/// See the module docs.
#[service(
    name = "notifications",
    action = NotificationsAction,
    activation = &["invoke", "activate"]
)]
#[derive(Store, Clone, Debug, Default, PartialEq)]
pub struct Notifications {
    /// The notifications to show now; each leaves when it expires or is
    /// dismissed. At most 100: one more ends the oldest, which stays in
    /// `all`.
    #[store(keyed)]
    pub popups: Vec<Notification>,
    /// Every notification kept, popups included, oldest first
    /// (`notifications.all.reverse()` for newest first): the newest 1,000
    /// (older ones close as expired), remembered across restarts while
    /// `remember` is on.
    #[store(keyed)]
    pub all: Vec<Notification>,
    /// How many notifications are kept.
    pub count: i64,
    /// Do not disturb: new notifications that are not critical skip the
    /// popups (they are kept in `all`, and `received` still fires).
    /// Writable.
    #[store(rw)]
    pub dnd: bool,
    /// Notifications kept in `all` are remembered across restarts (under
    /// `$XDG_STATE_HOME/strand`, readable only by you); on by default.
    /// Those from an earlier run come back in `all` (never as popups, and
    /// without `received`) with no buttons, and `activate()` only dismisses
    /// them, since their senders cannot hear it. A sender's `transient`
    /// notifications are never remembered. Writable: false forgets every
    /// remembered notification at once, and stays false across restarts.
    #[store(rw)]
    pub remember: bool,
    /// A notification arrived: `on notifications.received(n) { … }`. It runs
    /// for every one, in order.
    pub received: Event<Notification>,
}

/// Why a notification closed (the spec's `NotificationClosed` reasons).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Closed {
    Expired = 1,
    Dismissed = 2,
    Closed = 3,
}

/// The picture a `Notify` carried: `image-data` pixels (written as a PNG
/// by the body, off the runtime thread) or a path.
#[derive(Clone, Debug, Default)]
enum Image {
    #[default]
    None,
    Path(String),
    Data(ImageData),
}

/// The hints a `Notify` is read for; the rest are skipped unread.
#[derive(Debug)]
struct HintKeys;

impl crate::lean::Keys for HintKeys {
    const KEYS: &'static [&'static str] = &[
        "urgency",
        "desktop-entry",
        "image-data",
        "image_data",
        "icon_data",
        "image-path",
        "image_path",
        "resident",
        "transient",
        "value",
        "category",
        STACK_TAGS[0],
        STACK_TAGS[1],
    ];
}

/// A `Notify`'s hints, read without a `Value` per pixel ([`Lean`]).
type Hints = Lean<HintKeys>;

/// What a sender's `Notify` asked for, as the store keeps it.
#[derive(Clone, Debug)]
struct Arrival {
    n: Notification,
    image: Image,
    /// It replaces the notification of the same id.
    replaces: bool,
    /// `resident`: kept after an action is invoked.
    resident: bool,
    /// It offers a `default` action (`n.activate()`).
    default: bool,
    /// `transient`: never remembered across restarts.
    transient: bool,
    /// Who sent it (its unique bus name). A replacement's sender is
    /// recorded by the body as it shows the new content, not by the
    /// interface: until then the notification shown, and what is done
    /// with it, are still the earlier sender's.
    sender: Option<String>,
}

/// From the bus to the service body.
#[derive(Debug)]
enum FromBus {
    Notify(Box<Arrival>, Waiting),
    Close(u32),
}

/// (review) A notification's share of [`WAITING_BYTES`], given back when
/// this goes.
#[derive(Debug)]
struct Waiting(Arc<AtomicUsize>, usize);

impl Waiting {
    fn new(all: &Arc<AtomicUsize>, bytes: usize) -> Self {
        all.fetch_add(bytes, Ordering::AcqRel);
        Waiting(all.clone(), bytes)
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::AcqRel);
    }
}

/// The hints a sender names a popup of its own to replace by, without
/// keeping its id: a volume script run once a key press. Ubuntu's, which
/// mako, dunst and others took up, then dunst's.
const STACK_TAGS: [&str; 2] = ["x-canonical-private-synchronous", "x-dunst-stack-tag"];

impl Ids {
    /// The id for a notification of `app`'s asking to replace `asked` (0:
    /// none), and whether that one is open. Its own id is kept though it
    /// is not open (the spec: "If replaces_id is not 0, the returned value
    /// is the same value as replaces_id"), so a script's `notify-send -r
    /// 9999` replaces its last one. With none asked for, `tag` is that of
    /// the app's last open one with the same tag.
    fn give(&mut self, app: &str, asked: u32, tag: Option<String>) -> (u32, bool) {
        let tag = tag.map(|t| (app.to_string(), t));
        let tagged = || self.tags.get(tag.as_ref()?).copied();
        let id = match asked {
            0 => tagged().filter(|id| self.live.contains(id)),
            asked => Some(asked),
        };
        let id = id.unwrap_or_else(|| self.unused());
        let replaces = !self.live.insert(id);
        let live = &self.live;
        self.tags.retain(|_, of| *of != id && live.contains(of));
        if let Some(tag) = tag {
            self.tags.insert(tag, id);
        }
        (id, replaces)
    }

    /// An id no notification has: past those senders chose.
    fn unused(&mut self) -> u32 {
        loop {
            self.next = self.next.checked_add(1).unwrap_or(1);
            if !self.live.contains(&self.next) {
                break self.next;
            }
        }
    }
}

/// The ids alive, shared by the interface (which answers `Notify` with
/// an id at once) and the body.
#[derive(Debug, Default)]
struct Ids {
    next: u32,
    live: HashSet<u32>,
    /// (services-round) Who sent each live one (its unique bus name): the
    /// only peer told of its replies, actions, activation token and
    /// closing. A broadcast would let any peer on the bus (a sandboxed app
    /// among them) read what the user typed in reply to another app.
    senders: HashMap<u32, String>,
    /// Replacements handed to the body whose sender it has not recorded
    /// yet (id, sender): told of the id's closing too if the run ends
    /// with them still queued, since `Notify` gave them the id.
    queued: Vec<(u32, String)>,
    /// The live one an app sent last under each stack tag (its name, the
    /// tag; [`STACK_TAGS`]).
    tags: HashMap<(String, String), u32>,
    /// The run ended: `Notify` and `CloseNotification` are refused (the
    /// name may still be ours while the closing signals go out).
    closed: bool,
}

/// The `org.freedesktop.Notifications` object.
struct Server {
    ids: Arc<Mutex<Ids>>,
    tx: mpsc::UnboundedSender<FromBus>,
    /// Pictures queued for the body, not written yet.
    images: Arc<AtomicUsize>,
    /// The bytes of those queued for the body ([`WAITING_BYTES`]).
    waiting: Arc<AtomicUsize>,
}

/// A hint's text.
fn hint_text(hints: &HashMap<String, OwnedValue>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        hints
            .get(*k)
            .and_then(|v| v.downcast_ref::<&str>().ok())
            .filter(|s| !s.is_empty())
            .map(|s| clipped(s, MAX_HINT).to_string())
    })
}

/// The `image-data` hint (or its older names; one of another shape is
/// left out), else `image-path`. Taken out of `hints`: never copied.
fn image(hints: &mut Hints) -> Image {
    let data = ["image-data", "image_data", "icon_data"]
        .iter()
        .find_map(|k| match hints.typed.remove(*k) {
            Some(Typed::Image(d)) => Some(d),
            _ => None,
        });
    match data {
        Some(d) => Image::Data(d),
        None => hint_text(&hints.values, &["image-path", "image_path"])
            .map(Image::Path)
            .unwrap_or_default(),
    }
}

/// `image-data` as a PNG file, kept while the handle lives (run off the
/// runtime thread: the pixels may be large).
fn write_image(d: ImageData) -> Option<crate::pixmap::Pinned> {
    let (w, h, stride, alpha, bits, ch, data) = d;
    let written = crate::pixmap::from_image_data(w, h, stride, alpha, bits, ch, &data)
        .and_then(|(w, h, rgba)| crate::pixmap::write_rgba(w, h, &rgba));
    match written {
        Ok(p) => Some(p),
        Err(e) => {
            log::debug!("notifications: image-data not shown: {e}");
            None
        }
    }
}

impl Server {
    #[allow(clippy::too_many_arguments)]
    fn arrival(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        mut hints: Hints,
        expire_timeout: i32,
    ) -> Option<Arrival> {
        let (id, replaces) = {
            let mut ids = self.ids.lock().unwrap_or_else(|e| e.into_inner());
            if ids.closed {
                return None;
            }
            let tag = hint_text(&hints.values, &STACK_TAGS);
            ids.give(clipped(&app_name, MAX_TEXT), replaces_id, tag)
        };
        let image = image(&mut hints);
        let hints = hints.values;
        // A byte by the spec; some senders use another integer type.
        let urgency = match crate::dbus::number(&hints, "urgency").map(|n| n as i64) {
            Some(0) => Urgency::Low,
            Some(2) => Urgency::Critical,
            _ => Urgency::Normal,
        };
        let icon = if app_icon.is_empty() {
            hint_text(&hints, &["desktop-entry"]).unwrap_or_default()
        } else {
            clip(app_icon, MAX_HINT)
        };
        let mut image = image;
        if let Image::Data(_) = image {
            // Bounded: a flood of pictures leaves the later ones out.
            if self.images.fetch_add(1, Ordering::AcqRel) >= IMAGES_QUEUED {
                self.images.fetch_sub(1, Ordering::AcqRel);
                log::debug!("notifications: too many pictures queued; one left out");
                image = hint_text(&hints, &["image-path", "image_path"])
                    .map(Image::Path)
                    .unwrap_or_default();
            }
        }
        let mut buttons = Vec::new();
        let mut default = false;
        let mut can_reply = false;
        for pair in actions.chunks(2) {
            let [key, label] = pair else {
                continue;
            };
            if key == "default" {
                default = true;
                continue;
            }
            // (services-round) Answered by `n.reply(text)`, not a button,
            // while the shell offers replies.
            if key == INLINE_REPLY && replies_offered() {
                can_reply = true;
                continue;
            }
            // A key is the sender's identifier: one too long to keep is
            // left out whole, never cut into a key it did not register.
            if buttons.len() < MAX_ACTIONS && key.len() <= MAX_ACTION_TEXT {
                buttons.push(NotificationAction {
                    id: key.clone(),
                    label: clipped(label, MAX_ACTION_TEXT).to_string(),
                    notification: i64::from(id),
                });
            }
        }
        let resident = hints
            .get("resident")
            .and_then(|v| v.downcast_ref::<bool>().ok())
            .unwrap_or(false);
        // A boolean by the spec; some senders send an integer.
        let transient = hints
            .get("transient")
            .and_then(|v| v.downcast_ref::<bool>().ok())
            .or_else(|| crate::dbus::number(&hints, "transient").map(|n| n != 0.0))
            .unwrap_or(false);
        Some(Arrival {
            n: Notification {
                id: i64::from(id),
                app: NotificationApp {
                    name: clip(app_name, MAX_TEXT),
                    icon,
                },
                summary: clip(summary, MAX_TEXT),
                body: clipped(&body, MAX_BODY).into(),
                image: match &image {
                    Image::Path(p) => Some(p.clone()),
                    _ => None,
                },
                urgency,
                // -1: the server's choice (null: the shell's); 0: never,
                // `persistent` (decisions.md, wave4-a2).
                timeout: (expire_timeout > 0).then(|| Duration::from_millis(expire_timeout as u64)),
                persistent: expire_timeout == 0,
                time: Date::now(),
                actions: buttons,
                // (services-round) `value`: a percentage, by the spec.
                progress: crate::dbus::number(&hints, "value")
                    .filter(|v| v.is_finite())
                    .map(|v| (v / 100.0).clamp(0.0, 1.0)),
                category: hint_text(&hints, &["category"]).filter(|c| !c.is_empty()),
                desktop_entry: hint_text(&hints, &["desktop-entry"]).filter(|d| !d.is_empty()),
                can_reply,
                can_activate: default,
            },
            image,
            replaces,
            resident,
            default,
            transient,
            sender: None,
        })
    }
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Server {
    #[allow(clippy::too_many_arguments)]
    async fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: Hints,
        expire_timeout: i32,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<u32> {
        let stopped = || zbus::fdo::Error::Failed("the notification server is stopping".into());
        if self.waiting.load(Ordering::Acquire) >= WAITING_BYTES {
            return Err(zbus::fdo::Error::LimitsExceeded(
                "too many notifications wait to be shown".into(),
            ));
        }
        let a = self
            .arrival(
                app_name,
                replaces_id,
                app_icon,
                summary,
                body,
                actions,
                hints,
                expire_timeout,
            )
            .ok_or_else(stopped)?;
        let mut a = a;
        a.sender = header.sender().map(|s| s.to_string());
        let id = a.n.id as u32;
        let (fresh, data) = (!a.replaces, matches!(a.image, Image::Data(_)));
        // A new id is its sender's at once. A replacement's sender is
        // recorded by the body together with the new content
        // ([`Arrival::sender`]).
        if let Ok(mut ids) = self.ids.lock() {
            match (fresh, &a.sender) {
                (true, Some(s)) => {
                    ids.senders.insert(id, s.clone());
                }
                (true, None) => {
                    ids.senders.remove(&id);
                }
                (false, Some(s)) => ids.queued.push((id, s.clone())),
                (false, None) => {}
            }
        }
        let from = a.sender.clone();
        let waiting = Waiting::new(&self.waiting, text_bytes(&a.n) + size_of::<Arrival>());
        if (self.tx.send(FromBus::Notify(Box::new(a), waiting))).is_err() {
            // The body is gone: no id is handed out for a notification
            // nobody shows.
            if let Ok(mut ids) = self.ids.lock() {
                if fresh {
                    ids.live.remove(&id);
                    ids.senders.remove(&id);
                } else if let Some(from) = from {
                    unqueue(&mut ids, id, &from);
                }
            }
            if data {
                self.images.fetch_sub(1, Ordering::AcqRel);
            }
            return Err(stopped());
        }
        Ok(id)
    }

    /// The spec: an id that does not exist (any more) is an error.
    async fn close_notification(&self, id: u32) -> zbus::fdo::Result<()> {
        let live = self
            .ids
            .lock()
            .map(|ids| !ids.closed && ids.live.contains(&id))
            .unwrap_or(false);
        if !live {
            return Err(zbus::fdo::Error::Failed(format!("no notification {id}")));
        }
        let _ = self.tx.send(FromBus::Close(id));
        Ok(())
    }

    async fn get_capabilities(&self) -> Vec<String> {
        capabilities()
    }

    #[zbus(out_args("name", "vendor", "version", "spec_version"))]
    async fn get_server_information(&self) -> (String, String, String, String) {
        (
            "strand".to_string(),
            "strand".to_string(),
            env!("CARGO_PKG_VERSION").to_string(),
            SPEC_VERSION.to_string(),
        )
    }
}

/// The process owning a name, for the diagnostic.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Owner {
    /// Its pid.
    pub pid: u32,
    /// Its command name (`/proc/<pid>/comm`).
    pub comm: Option<String>,
    /// The systemd user service running it, if one does (`mako.service`):
    /// a scope (a terminal's, the compositor's autostart) is not one.
    pub unit: Option<String>,
}

/// The systemd user service running `pid`, asked of the session bus's
/// systemd (`GetUnitByPID`, then the unit's `Id`), bounded by
/// [`crate::dbus::CALL_TIMEOUT`]. Only a `.service` that is not a D-Bus
/// activation's transient one counts: stopping a scope would stop the
/// terminal or the session it belongs to.
pub async fn systemd_unit(conn: &zbus::Connection, pid: u32) -> Option<String> {
    const SYSTEMD: &str = "org.freedesktop.systemd1";
    let reply = crate::dbus::timed(conn.call_method(
        Some(SYSTEMD),
        "/org/freedesktop/systemd1",
        Some("org.freedesktop.systemd1.Manager"),
        "GetUnitByPID",
        &(pid,),
    ))
    .await
    .ok()?;
    let path: zbus::zvariant::OwnedObjectPath = reply.body().deserialize().ok()?;
    let id = crate::dbus::timed(crate::dbus::get(
        conn,
        SYSTEMD,
        path.as_str(),
        "org.freedesktop.systemd1.Unit",
        "Id",
    ))
    .await
    .ok()?;
    let id = id.downcast_ref::<&str>().ok()?.to_string();
    (id.ends_with(".service") && !id.starts_with("dbus-")).then_some(id)
}

/// A desktop's own shell, whose notification server is part of it:
/// stopping the process ends the session.
fn desktop_shell(comm: &str) -> bool {
    matches!(
        comm,
        "gnome-shell" | "plasmashell" | "cinnamon" | "budgie-daemon" | "budgie-wm" | "gala"
    )
}

/// An interpreter: `pkill -x` would stop every script it runs.
fn interpreter(comm: &str) -> bool {
    let base = comm.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.' || c == '-');
    matches!(
        base,
        "python"
            | "perl"
            | "node"
            | "nodejs"
            | "ruby"
            | "sh"
            | "bash"
            | "dash"
            | "zsh"
            | "fish"
            | "gjs"
            | "lua"
            | "java"
            | "dotnet"
            | "mono"
    )
}

/// The diagnostic for a name another process owns.
pub fn conflict_message(owner: Option<Owner>) -> String {
    let who = match &owner {
        Some(Owner {
            pid,
            comm: Some(comm),
            ..
        }) => format!("`{comm}` (pid {pid})"),
        Some(Owner { pid, .. }) => format!("process {pid}"),
        None => "another process".to_string(),
    };
    let how = match &owner {
        Some(Owner {
            comm: Some(comm), ..
        }) if desktop_shell(comm) => format!(
            "turn its notifications off in its own settings, or run strand in a session \
             without `{comm}`"
        ),
        Some(Owner {
            unit: Some(unit), ..
        }) => format!(
            "stop it and keep it from starting again (`systemctl --user stop {unit}` and \
             `systemctl --user mask {unit}`)"
        ),
        Some(Owner {
            pid,
            comm: Some(comm),
            ..
        }) if !interpreter(comm) => format!(
            "stop it (`kill {pid}`, or `pkill -x {comm}` for every one) and remove it from \
             your compositor's autostart"
        ),
        Some(Owner { pid, .. }) => {
            format!("stop it (`kill {pid}`) and remove it from your compositor's autostart")
        }
        None => "stop the other notification daemon".to_string(),
    };
    format!(
        "another notification server, {who}, owns {NAME}: strand cannot show notifications \
         while it runs; {how}. D-Bus may start one again on the next notification unless \
         its activation is overridden (an empty \
         ~/.local/share/dbus-1/services/{NAME}.service). strand takes the name over once it \
         is free."
    )
}

/// The body's own bookkeeping besides the store.
#[derive(Debug, Default)]
struct Kept {
    resident: HashSet<i64>,
    default: HashSet<i64>,
    /// The `image-data` files of the notifications kept.
    images: HashMap<i64, crate::pixmap::Pinned>,
    /// The `transient` ones: never remembered.
    transient: HashSet<i64>,
    /// Those restored from an earlier run: their senders cannot hear of
    /// them (no D-Bus signal when they close).
    restored: HashSet<i64>,
}

impl Notifications {
    async fn run(mut cx: Cx<Self>) -> Result<(), ServiceError> {
        let conn = match crate::bus::own_session(cx.buses()).await {
            Ok(c) => c,
            Err(e) => return crate::dbus::idle_without_bus(&mut cx, "session", e).await,
        };
        let ids = Arc::new(Mutex::new(Ids::default()));
        let images = Arc::new(AtomicUsize::new(0));
        let (tx, mut rx) = mpsc::unbounded_channel();
        conn.object_server()
            .at(
                PATH,
                Server {
                    ids: ids.clone(),
                    tx,
                    images: images.clone(),
                    waiting: Arc::default(),
                },
            )
            .await?;
        // The notifications of an earlier run were closed with it: this
        // server starts with those it remembers (restored, numbered
        // 1..=n), else none, its new ids above them. Restored before the
        // name is asked for, so no id is handed out before they are
        // numbered.
        let mut history = History::new(config().state);
        let mut kept = Kept::default();
        let (remember, restored) = history.load().await;
        if let Ok(mut i) = ids.lock() {
            i.next = u32::try_from(restored.len()).unwrap_or(u32::MAX);
        }
        kept.restored = restored.iter().map(|n| n.id).collect();
        let started = cx.update(|s| {
            s.count = restored.len() as i64;
            s.all = restored;
            s.popups.clear();
            s.remember = remember;
        });
        if !started {
            return Ok(());
        }
        // What is not saved yet is saved as the run ends, however it ends.
        let _saving = SaveOnStop(history.shared.clone());
        // Whoever owns the name, followed before it is asked for: the
        // other server leaving is heard, not polled for.
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender("org.freedesktop.DBus")?
            .interface("org.freedesktop.DBus")?
            .member("NameOwnerChanged")?
            .arg(0, NAME)?
            .build();
        let mut owners = zbus::MessageStream::for_match_rule(rule, &conn, Some(8)).await?;
        let mut noticed = false;
        let flags = zbus::fdo::RequestNameFlags::DoNotQueue;
        loop {
            match conn.request_name_with_flags(NAME, flags.into()).await {
                Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => break,
                // zbus says `NameTaken` for an `Exists` reply.
                Ok(RequestNameReply::Exists | RequestNameReply::InQueue)
                | Err(zbus::Error::NameTaken) => {
                    let owner = match crate::dbus::owner_process(&conn, NAME).await {
                        Some((pid, comm)) => Some(Owner {
                            pid,
                            comm,
                            unit: systemd_unit(&conn, pid).await,
                        }),
                        None => None,
                    };
                    // The notice before readiness: a ready run without
                    // one resolves the last (as a clean stop does).
                    cx.notice(conflict_message(owner));
                    cx.ready();
                    noticed = true;
                    // No second server, and no polling: the name is
                    // asked for again once its owner lets it go.
                    if !name_freed(&mut cx, &mut owners, &mut history, &kept).await? {
                        return Ok(());
                    }
                }
                Err(e) => {
                    cx.ready();
                    return Err(ServiceError(format!("{NAME} not owned: {e}")));
                }
            }
        }
        drop(owners);
        if noticed && !cx.resolve() {
            return Ok(());
        }
        cx.ready();
        // However the run ends (stopped, which drops this body, or
        // failed), the notifications still open close with it, before
        // the name goes.
        let _closing = CloseOnStop {
            conn: conn.clone(),
            ids: ids.clone(),
        };
        loop {
            // Only what the bus sends waits for the shell: its own actions
            // (a click on `dismiss()`) are taken meanwhile.
            let room = cx.room_for(cx.state().all.iter().map(text_bytes).sum());
            // `all` changed: saved a moment after the last change.
            let mut touched = false;
            tokio::select! {
                () = &mut history.due, if history.armed => {
                    history.armed = false;
                    history.flush();
                }
                // Nothing else says so: the bus is only listened to here.
                // The next run owns the name on the bus that comes back.
                () = conn.closed() => {
                    return Err(ServiceError("the session bus went away".into()));
                }
                m = async { room.await; rx.recv().await } => {
                    touched = true;
                    let Some(m) = m else {
                        return Err(ServiceError("the notification server stopped".into()));
                    };
                    match m {
                        FromBus::Notify(a, _waiting) => {
                            let Arrival { mut n, image, mut replaces, resident, default, transient, sender: from } = *a;
                            // It replaced one the body closed meanwhile: a
                            // new notification under that id, open again
                            // (its sender recorded below, with its content).
                            if replaces && !cx.state().all.iter().any(|m| m.id == n.id) {
                                replaces = false;
                                if let Ok(mut ids) = ids.lock() {
                                    ids.live.insert(n.id as u32);
                                }
                            }
                            // (review) An id its sender chose, or kept from
                            // an earlier run, that a restored one has now
                            // names that sender's own: the restored one
                            // moves to an unused id and stays.
                            if kept.restored.remove(&n.id) {
                                let fresh = ids.lock().map(|mut i| i.unused());
                                let fresh = i64::from(fresh.unwrap_or(u32::MAX));
                                kept.restored.insert(fresh);
                                let old = n.id;
                                let moved = cx.update(|s| {
                                    for m in s.all.iter_mut().filter(|m| m.id == old) {
                                        m.id = fresh;
                                        for a in &mut m.actions {
                                            a.notification = fresh;
                                        }
                                    }
                                });
                                if !moved {
                                    return Ok(());
                                }
                            }
                            if let Image::Data(d) = image {
                                // Off the runtime thread: other services go on.
                                let pinned = tokio::task::spawn_blocking(move || write_image(d))
                                    .await
                                    .ok()
                                    .flatten();
                                images.fetch_sub(1, Ordering::AcqRel);
                                n.image = pinned.as_ref().map(crate::pixmap::Pinned::text);
                                match pinned {
                                    Some(p) => kept.images.insert(n.id, p),
                                    None => kept.images.remove(&n.id),
                                };
                            } else {
                                kept.images.remove(&n.id);
                            }
                            if resident { kept.resident.insert(n.id); } else { kept.resident.remove(&n.id); }
                            if default { kept.default.insert(n.id); } else { kept.default.remove(&n.id); }
                            if transient { kept.transient.insert(n.id); } else { kept.transient.remove(&n.id); }
                            // A replacement updates a popup shown; a new one
                            // shows unless do-not-disturb holds it back.
                            let shown = (replaces && cx.state().popups.iter().any(|m| m.id == n.id))
                                || !cx.state().dnd
                                || n.urgency == Urgency::Critical;
                            // Its sender is the one told from now on, from the
                            // moment its content shows: no await between.
                            let before = record_sender(&ids, n.id, from.clone());
                            let id = n.id;
                            let sent = received(&mut cx, &mut history, &kept, &n, shown);
                            if !sent || !cx.emit(NotificationsEvent::Received(n)) {
                                return Ok(());
                            }
                            // Replaced by another peer (`notify-send -r`
                            // from a new process): the earlier sender's
                            // notification is closed, and it is told so,
                            // rather than its signals going to the other
                            // peer unheard (audit-notify-sender).
                            if replaces
                                && let Some(before) = before
                                && from.as_deref() != Some(before.as_str())
                            {
                                signal_closed(&conn, &before, id, Closed::Closed).await;
                            }
                            // History is bounded (KEPT, KEPT_BYTES): the oldest beyond it close.
                            let over: Vec<i64> = {
                                let all = &cx.state().all;
                                all.iter().take(over_kept(all)).map(|n| n.id).collect()
                            };
                            if !over.is_empty()
                                && !close_all(&mut cx, &conn, &ids, &mut kept, &mut history, &over, Closed::Expired).await
                            {
                                return Ok(());
                            }
                        }
                        FromBus::Close(id) => {
                            if !close(&mut cx, &conn, &ids, &mut kept, &mut history, i64::from(id), Closed::Closed).await {
                                return Ok(());
                            }
                        }
                    }
                }
                m = cx.recv() => match m {
                    // Stopped: `_closing` closes what is still open.
                    None => return Ok(()),
                    Some(Msg::Write(w)) if w.field == "dnd" => {
                        let on: bool = w.value().unwrap_or(cx.state().dnd);
                        if !cx.report(&w, |s| s.dnd = on) {
                            return Ok(());
                        }
                    }
                    Some(Msg::Write(w)) if w.field == "remember" => {
                        if !write_remember(&mut cx, &w, &mut history, &kept) {
                            return Ok(());
                        }
                    }
                    Some(Msg::Action(a)) => {
                        touched = !matches!(a, NotificationsAction::Expire { .. });
                        // (M5) Sent before `ActionInvoked` (spec 1.2).
                        let token = cx.activation_token().map(str::to_owned);
                        let alive = match a {
                            // In one update: one list change, one snapshot.
                            NotificationsAction::Clear => {
                                let all: Vec<i64> = cx.state().all.iter().map(|n| n.id).collect();
                                close_all(&mut cx, &conn, &ids, &mut kept, &mut history, &all, Closed::Dismissed).await
                            }
                            // The popup ends; the notification stays open in
                            // `all` (closed once, when it leaves it).
                            // (review) One that ended already changes nothing:
                            // no copy of the lists is made to find that out.
                            NotificationsAction::Expire { item } => {
                                if cx.state().popups.iter().any(|n| n.id == item.id) {
                                    cx.update(|s| s.popups.retain(|n| n.id != item.id))
                                } else {
                                    !cx.stopped()
                                }
                            }
                            NotificationsAction::Dismiss { item } => {
                                close(&mut cx, &conn, &ids, &mut kept, &mut history, item.id, Closed::Dismissed).await
                            }
                            NotificationsAction::Activate { item } => {
                                if kept.default.contains(&item.id)
                                    && let Some(to) = sender(&ids, item.id)
                                {
                                    invoked(&conn, &to, item.id, "default", token.as_deref()).await;
                                }
                                kept.resident.contains(&item.id)
                                    || close(&mut cx, &conn, &ids, &mut kept, &mut history, item.id, Closed::Dismissed).await
                            }
                            NotificationsAction::Reply { item, text } => {
                                // A restored one, or one with no reply,
                                // has nobody to answer.
                                let to = sender(&ids, item.id).filter(|_| {
                                    !kept.restored.contains(&item.id)
                                        && cx.state().all.iter().any(|n| n.id == item.id && n.can_reply)
                                });
                                if let Some(to) = to {
                                    replied(&conn, &to, item.id, &text).await;
                                    kept.resident.contains(&item.id)
                                        || close(&mut cx, &conn, &ids, &mut kept, &mut history, item.id, Closed::Dismissed).await
                                } else {
                                    log::warn!("notifications: {} takes no reply", item.id);
                                    true
                                }
                            }
                            NotificationsAction::Invoke { item } => {
                                // A restored one's sender cannot hear it.
                                if !kept.restored.contains(&item.notification)
                                    && cx.state().all.iter().any(|n| n.id == item.notification)
                                    && let Some(to) = sender(&ids, item.notification)
                                {
                                    invoked(&conn, &to, item.notification, &item.id, token.as_deref()).await;
                                }
                                kept.resident.contains(&item.notification)
                                    || close(&mut cx, &conn, &ids, &mut kept, &mut history, item.notification, Closed::Dismissed).await
                            }
                        };
                        if !alive {
                            return Ok(());
                        }
                    }
                    Some(_) => {}
                }
            }
            if touched {
                history.changed(cx.state(), &kept);
            }
        }
    }
}

/// Wait for the other server to let [`NAME`] go (`NameOwnerChanged` to
/// no owner), answering `dnd` and `remember` writes meanwhile. `false`
/// once stopped.
async fn name_freed(
    cx: &mut Cx<Notifications>,
    owners: &mut zbus::MessageStream,
    history: &mut History,
    kept: &Kept,
) -> Result<bool, ServiceError> {
    use futures_lite::StreamExt;
    loop {
        tokio::select! {
            m = owners.next() => {
                let Some(m) = m else {
                    return Err(ServiceError("the session bus went away".into()));
                };
                let freed = m
                    .ok()
                    .and_then(|m| m.body().deserialize::<(String, String, String)>().ok())
                    .is_some_and(|(_, _, new)| new.is_empty());
                if freed {
                    return Ok(true);
                }
            }
            m = cx.recv() => match m {
                None => return Ok(false),
                Some(Msg::Write(w)) if w.field == "dnd" => {
                    let on: bool = w.value().unwrap_or(cx.state().dnd);
                    if !cx.report(&w, |s| s.dnd = on) {
                        return Ok(false);
                    }
                }
                Some(Msg::Write(w)) if w.field == "remember" => {
                    if !write_remember(cx, &w, history, kept) {
                        return Ok(false);
                    }
                }
                Some(_) => {}
            }
        }
    }
}

/// Closes every notification still open when the run ends: a stopped
/// body is dropped, not polled to its end, so this is a drop guard. The
/// signals go out in a task holding the connection, so the name is
/// released only after them.
struct CloseOnStop {
    conn: zbus::Connection,
    ids: Arc<Mutex<Ids>>,
}

impl Drop for CloseOnStop {
    fn drop(&mut self) {
        // First no new notification is taken (an id handed out now
        // would name one nobody shows), then those open are closed.
        let mut open: Vec<(u32, String)> = match self.ids.lock() {
            Ok(mut ids) => {
                ids.closed = true;
                let senders = std::mem::take(&mut ids.senders);
                let queued = std::mem::take(&mut ids.queued);
                // A replacement still queued: its sender holds the id
                // too (audit-notify-sender).
                ids.live
                    .drain()
                    .filter_map(|id| Some((id, senders.get(&id)?.clone())))
                    .chain(queued)
                    .collect()
            }
            Err(_) => return,
        };
        if open.is_empty() {
            return;
        }
        open.sort_unstable();
        open.dedup();
        let conn = self.conn.clone();
        // Sent after the body is gone, and waited for (bounded) when the
        // services' thread ends: `Services::shutdown` closes them too.
        crate::client::finalize(async move {
            let _ = conn.object_server().remove::<Server, _>(PATH).await;
            for (id, to) in open {
                signal_closed(&conn, &to, i64::from(id), Closed::Closed).await;
            }
        });
    }
}

/// Writing `remember`: false erases the remembered notifications now
/// and keeps the choice; true keeps the choice and saves `all`. Without
/// a state directory it stays false. `false` once stopped.
fn write_remember(
    cx: &mut Cx<Notifications>,
    w: &crate::Write,
    history: &mut History,
    kept: &Kept,
) -> bool {
    let on: bool = w.value().unwrap_or(cx.state().remember);
    let on = on && history.shared.dir.is_some();
    let alive = cx.report(w, |s| s.remember = on);
    // Whether or not anyone hears the answer: a stop landing on `false` still
    // erases what was asked to be forgotten.
    history.remember(on, cx.state(), kept);
    alive
}

/// One remembered notification, as the history file holds it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Saved {
    app_name: String,
    app_icon: String,
    summary: String,
    body: String,
    #[serde(default)]
    image: Option<String>,
    urgency: String,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    persistent: bool,
    time: SavedTime,
    /// (services-round) Absent from earlier files.
    #[serde(default)]
    progress: Option<f64>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    desktop_entry: Option<String>,
}

/// A notification's `time`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct SavedTime {
    year: i64,
    month: i64,
    day: i64,
    weekday: i64,
    hour: Option<i64>,
    minute: Option<i64>,
}

/// The history file: its version, then the notifications oldest first.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct SavedHistory {
    version: u32,
    notifications: Vec<Saved>,
}

/// What to remember of `all`: the newest [`KEPT`] that are not
/// `transient`, oldest first, as many as fit [`KEPT_BYTES`] of JSON; an
/// image only when it is a sender's own (`ours` names those whose
/// picture we wrote from `image-data`: a file of this run, gone after
/// it).
fn history_text(all: &[Notification], transient: &HashSet<i64>, ours: &HashSet<i64>) -> String {
    let kept: Vec<&Notification> = all.iter().filter(|n| !transient.contains(&n.id)).collect();
    let from = kept.len().saturating_sub(KEPT);
    let mut notifications: Vec<Saved> = kept[from..]
        .iter()
        .map(|n| Saved {
            app_name: n.app.name.clone(),
            app_icon: n.app.icon.clone(),
            summary: n.summary.clone(),
            body: n.body.to_string(),
            image: n.image.clone().filter(|_| !ours.contains(&n.id)),
            urgency: match n.urgency {
                Urgency::Low => "low",
                Urgency::Normal => "normal",
                Urgency::Critical => "critical",
            }
            .to_string(),
            timeout_ms: n
                .timeout
                .map(|t| u64::try_from(t.as_millis()).unwrap_or(u64::MAX)),
            persistent: n.persistent,
            time: SavedTime {
                year: n.time.year,
                month: n.time.month,
                day: n.time.day,
                weekday: n.time.weekday,
                hour: n.time.hour,
                minute: n.time.minute,
            },
            progress: n.progress,
            category: n.category.clone(),
            desktop_entry: n.desktop_entry.clone(),
        })
        .collect();
    // The newest that fit the byte bound (JSON's escapes counted).
    let mut total = 0usize;
    let fit = notifications
        .iter()
        .rev()
        .take_while(|saved| {
            let mut count = Counted(0);
            let bytes = serde_json::to_writer(&mut count, saved).map_or(usize::MAX, |()| count.0);
            total = total.saturating_add(bytes);
            total <= KEPT_BYTES
        })
        .count();
    notifications.drain(..notifications.len() - fit);
    serde_json::to_string(&SavedHistory {
        version: HISTORY_VERSION,
        notifications,
    })
    .unwrap_or_default()
}

/// A writer that only counts the bytes written to it.
struct Counted(usize);

impl std::io::Write for Counted {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The notifications a history file holds, numbered 1..=n oldest first,
/// without actions, and without an image whose file `exists` says is
/// gone (an icon name, not a path, is kept). An error for a file that is
/// not this version's JSON.
fn restore(text: &str, exists: impl Fn(&Path) -> bool) -> Result<Vec<Notification>, String> {
    let saved: SavedHistory = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if saved.version != HISTORY_VERSION {
        return Err(format!(
            "version {} is not {HISTORY_VERSION}",
            saved.version
        ));
    }
    let picture = |image: String| {
        let path = match image.strip_prefix("file://") {
            Some(rest) => file_url_path(rest),
            None => PathBuf::from(&image),
        };
        if path.is_absolute() && !exists(&path) {
            return None;
        }
        Some(image)
    };
    Ok(saved
        .notifications
        .into_iter()
        .zip(1i64..)
        .map(|(s, id)| Notification {
            id,
            // Cut as at arrival: a file written before the caps.
            app: NotificationApp {
                name: clip(s.app_name, MAX_TEXT),
                icon: clip(s.app_icon, MAX_HINT),
            },
            summary: clip(s.summary, MAX_TEXT),
            body: clipped(&s.body, MAX_BODY).into(),
            image: s.image.map(|i| clip(i, MAX_HINT)).and_then(picture),
            urgency: match s.urgency.as_str() {
                "low" => Urgency::Low,
                "critical" => Urgency::Critical,
                _ => Urgency::Normal,
            },
            timeout: s.timeout_ms.map(Duration::from_millis),
            persistent: s.persistent,
            time: Date {
                year: s.time.year,
                month: s.time.month,
                day: s.time.day,
                weekday: s.time.weekday,
                hour: s.time.hour,
                minute: s.time.minute,
            },
            actions: Vec::new(),
            progress: s.progress,
            category: s.category.map(|c| clip(c, MAX_HINT)),
            desktop_entry: s.desktop_entry.map(|d| clip(d, MAX_HINT)),
            // Its sender cannot hear a reply.
            can_reply: false,
            // Nor a default action.
            can_activate: false,
        })
        .collect())
}

/// The file a `file://` URL's rest names, percent-decoded as the
/// renderer reads it (`file:///home/me/My%20Pictures/cat.png` is
/// `/home/me/My Pictures/cat.png`); a `%` not followed by two hex digits
/// is kept as written.
fn file_url_path(rest: &str) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let b = rest.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(hex) = rest.get(i + 1..i + 3)
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    PathBuf::from(std::ffi::OsString::from_vec(out))
}

/// The history's next save: `remember`, and what `all` held (`None`:
/// the file is removed).
#[derive(Debug)]
struct Pending {
    generation: u64,
    remember: bool,
    all: Option<Snapshot>,
}

/// `all` as it was, with what saving it needs.
#[derive(Debug)]
struct Snapshot {
    all: Vec<Notification>,
    transient: HashSet<i64>,
    ours: HashSet<i64>,
}

/// Every save of this process is numbered: the latest wins.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// The latest generation written (held while writing, so saves run one
/// at a time and an older one finishing last never lands).
static WRITTEN: Mutex<u64> = Mutex::new(0);

/// What the run and its drop guard share.
#[derive(Debug)]
struct HistoryShared {
    dir: Option<PathBuf>,
    /// The save not yet made.
    pending: Mutex<Option<Pending>>,
}

impl HistoryShared {
    /// Make the pending save, if any (blocking).
    fn save_pending(&self) {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let (Some(dir), Some(p)) = (&self.dir, pending) {
            save(dir, p);
        }
    }
}

/// Write `p` under `dir` unless a later save was written already.
fn save(dir: &Path, p: Pending) {
    let mut written = WRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
    if *written >= p.generation {
        return;
    }
    let store = strand_core::PersistStore::new(dir);
    let flag: &[u8] = if p.remember { b"1" } else { b"0" };
    if let Err(e) = store.save(REMEMBER_PATH, b"1", flag) {
        log::warn!("notifications: `remember` not kept: {e}");
    }
    let r = match p.all {
        Some(s) => store.save(
            HISTORY_PATH,
            b"",
            history_text(&s.all, &s.transient, &s.ours).as_bytes(),
        ),
        None => store.remove(HISTORY_PATH),
    };
    if let Err(e) = r {
        log::warn!("notifications: the history not kept: {e}");
    }
    *written = p.generation;
}

/// The run's side of the history: the debounced save.
struct History {
    shared: Arc<HistoryShared>,
    due: std::pin::Pin<Box<tokio::time::Sleep>>,
    armed: bool,
    /// While `armed`: when the save must be made at the latest
    /// ([`SAVE_WITHIN`] after the first change it holds).
    latest: tokio::time::Instant,
}

impl History {
    fn new(dir: Option<PathBuf>) -> History {
        History {
            shared: Arc::new(HistoryShared {
                dir,
                pending: Mutex::new(None),
            }),
            due: Box::pin(tokio::time::sleep(Duration::ZERO)),
            armed: false,
            latest: tokio::time::Instant::now(),
        }
    }

    /// `remember` and the remembered notifications (none while it is
    /// off), read off the runtime. A history that does not read is
    /// logged and starts empty; the next save replaces it.
    async fn load(&self) -> (bool, Vec<Notification>) {
        let Some(dir) = self.shared.dir.clone() else {
            return (false, Vec::new());
        };
        tokio::task::spawn_blocking(move || {
            // After any save still being written (a run that just ended).
            let _written = WRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
            // Read-only: a file that does not read is left where it is
            // rather than set aside as a `.corrupt` copy the store keeps
            // for its retention, since the history holds notification
            // bodies; the next save replaces it, `remember = false`
            // removes it.
            let store = strand_core::PersistStore::read_only(&dir);
            let remember = match store.load(REMEMBER_PATH) {
                Ok(Some(v)) => v.value != b"0",
                Ok(None) => true,
                Err(e) => {
                    log::warn!("notifications: `remember` not read: {e}");
                    true
                }
            };
            if !remember {
                return (false, Vec::new());
            }
            // Not read at all when larger than a save ever writes.
            let size = store
                .file_of(HISTORY_PATH)
                .ok()
                .and_then(|f| std::fs::metadata(f).ok())
                .map_or(0, |m| m.len());
            if size > HISTORY_FILE_MAX {
                log::warn!(
                    "notifications: the history not read: {size} bytes, more than {HISTORY_FILE_MAX}"
                );
                return (true, Vec::new());
            }
            let restored = match store.load(HISTORY_PATH) {
                Ok(Some(v)) => restore(&String::from_utf8_lossy(&v.value), Path::exists)
                    .unwrap_or_else(|e| {
                        log::warn!("notifications: the history not read: {e}");
                        Vec::new()
                    }),
                Ok(None) => Vec::new(),
                Err(e) => {
                    log::warn!("notifications: the history not read: {e}");
                    Vec::new()
                }
            };
            (true, restored)
        })
        .await
        .unwrap_or_default()
    }

    fn snapshot(state: &Notifications, kept: &Kept) -> Snapshot {
        Snapshot {
            all: state.all.clone(),
            transient: kept.transient.clone(),
            ours: kept.images.keys().copied().collect(),
        }
    }

    fn set(&self, remember: bool, all: Option<Snapshot>) {
        let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
        *self
            .shared
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Pending {
            generation,
            remember,
            all,
        });
    }

    /// `all` changed: saved [`SAVE_AFTER`] after the last change, but
    /// no later than [`SAVE_WITHIN`] after the first unsaved one, while
    /// `remember` is on.
    fn changed(&mut self, state: &Notifications, kept: &Kept) {
        if !state.remember || self.shared.dir.is_none() {
            return;
        }
        self.set(true, Some(History::snapshot(state, kept)));
        let now = tokio::time::Instant::now();
        if !self.armed {
            self.latest = now + SAVE_WITHIN;
        }
        self.due.as_mut().reset((now + SAVE_AFTER).min(self.latest));
        self.armed = true;
    }

    /// `remember` written: kept, with `all` saved (on) or erased (off),
    /// now.
    fn remember(&mut self, on: bool, state: &Notifications, kept: &Kept) {
        if self.shared.dir.is_none() {
            return;
        }
        self.set(on, on.then(|| History::snapshot(state, kept)));
        self.armed = false;
        self.flush();
    }

    /// Make the pending save off the runtime.
    fn flush(&self) {
        let shared = self.shared.clone();
        tokio::task::spawn_blocking(move || shared.save_pending());
    }
}

/// Makes the history's last save as the run ends (a stopped body is
/// dropped): queued as a finalizer, so a stop or shutdown loses nothing.
struct SaveOnStop(Arc<HistoryShared>);

impl Drop for SaveOnStop {
    fn drop(&mut self) {
        let pending = self.0.pending.lock().map(|p| p.is_some()).unwrap_or(false);
        if !pending {
            return;
        }
        let shared = self.0.clone();
        crate::client::finalize(async move {
            let _ = tokio::task::spawn_blocking(move || shared.save_pending()).await;
        });
    }
}

/// `n` into `list`: in place when it replaces one, else at the end.
fn arrive(list: &mut Vec<Notification>, n: Notification) {
    match list.iter_mut().find(|m| m.id == n.id) {
        Some(m) => *m = n,
        None => list.push(n),
    }
}

/// Notification `n` arrived: published, and handed to [`SaveOnStop`], which
/// saves only what it was given. `false` once the service was stopped.
fn received(
    cx: &mut Cx<Notifications>,
    history: &mut History,
    kept: &Kept,
    n: &Notification,
    shown: bool,
) -> bool {
    let sent = cx.update(|s| {
        arrive(&mut s.all, n.clone());
        if shown {
            arrive(&mut s.popups, n.clone());
            let over = s.popups.len().saturating_sub(SHOWN);
            s.popups.drain(..over);
        }
        s.count = s.all.len() as i64;
    });
    history.changed(cx.state(), kept);
    sent
}

/// Close notification `id` (gone from `popups` and `all`) and tell the
/// sender why. `false` once the service was stopped.
async fn close(
    cx: &mut Cx<Notifications>,
    conn: &zbus::Connection,
    ids: &Arc<Mutex<Ids>>,
    kept: &mut Kept,
    history: &mut History,
    id: i64,
    why: Closed,
) -> bool {
    close_all(cx, conn, ids, kept, history, &[id], why).await
}

/// Close the notifications `gone` in one update (one list change and one
/// history snapshot however many: `clear()` with 1,000 kept), then tell
/// each sender why. `false` once the service was stopped.
async fn close_all(
    cx: &mut Cx<Notifications>,
    conn: &zbus::Connection,
    ids: &Arc<Mutex<Ids>>,
    kept: &mut Kept,
    history: &mut History,
    gone: &[i64],
    why: Closed,
) -> bool {
    let (alive, told) = forget(cx, ids, kept, history, gone);
    for (id, to) in told {
        signal_closed(conn, &to, id, why).await;
    }
    alive
}

/// What [`close_all`] does before its waits, on which a stop can drop the
/// body: the state and the history change first, so what was closed stays
/// closed at the next boot whichever the stop lands on. Returns whether the
/// service still runs, and who to tell of which.
fn forget(
    cx: &mut Cx<Notifications>,
    ids: &Arc<Mutex<Ids>>,
    kept: &mut Kept,
    history: &mut History,
    gone: &[i64],
) -> (bool, Vec<(i64, String)>) {
    let present: HashSet<i64> = cx.state().all.iter().map(|n| n.id).collect();
    let senders: Vec<Option<String>> = {
        let mut ids = ids.lock().ok();
        gone.iter()
            .map(|&id| {
                let ids = ids.as_mut()?;
                ids.live.remove(&(id as u32));
                ids.senders.remove(&(id as u32))
            })
            .collect()
    };
    let mut told = Vec::new();
    let mut images = Vec::new();
    let mut known = HashSet::new();
    for (&id, to) in gone.iter().zip(senders) {
        kept.resident.remove(&id);
        kept.default.remove(&id);
        kept.transient.remove(&id);
        let restored = kept.restored.remove(&id);
        // The file goes once the state no longer names it.
        images.push(kept.images.remove(&id));
        if !present.contains(&id) {
            continue;
        }
        known.insert(id);
        // A restored one's sender is not told: it never knew this id.
        if let Some(to) = to.filter(|_| !restored) {
            told.push((id, to));
        }
    }
    if known.is_empty() {
        return (!cx.stopped(), Vec::new());
    }
    let alive = cx.update(|s| {
        s.popups.retain(|n| !known.contains(&n.id));
        s.all.retain(|n| !known.contains(&n.id));
        s.count = s.all.len() as i64;
    });
    history.changed(cx.state(), kept);
    drop(images);
    (alive, told)
}

/// Record `from` as the sender of notification `id` ([`Ids::senders`]),
/// returning the one recorded before.
fn record_sender(ids: &Mutex<Ids>, id: i64, from: Option<String>) -> Option<String> {
    let mut ids = ids.lock().ok()?;
    if let Some(from) = &from {
        unqueue(&mut ids, id as u32, from);
    }
    match from {
        Some(s) => ids.senders.insert(id as u32, s),
        None => ids.senders.remove(&(id as u32)),
    }
}

/// One replacement of `id` by `from` is no longer queued
/// ([`Ids::queued`]).
fn unqueue(ids: &mut Ids, id: u32, from: &str) {
    if let Some(i) = ids.queued.iter().position(|(q, s)| *q == id && s == from) {
        ids.queued.swap_remove(i);
    }
}

/// The sender of live notification `id`, the one peer its signals go to
/// ([`Ids::senders`]); `None` for one restored from an earlier run.
fn sender(ids: &Mutex<Ids>, id: i64) -> Option<String> {
    let ids = ids.lock().ok()?;
    ids.senders.get(&(id as u32)).cloned()
}

async fn signal_closed(conn: &zbus::Connection, to: &str, id: i64, why: Closed) {
    let r = conn
        .emit_signal(
            Some(to),
            PATH,
            NAME,
            "NotificationClosed",
            &(id as u32, why as u32),
        )
        .await;
    if let Err(e) = r {
        log::debug!("notifications: NotificationClosed not sent: {e}");
    }
}

/// (services-round) KDE's `NotificationReplied(id, text)`, to its sender
/// alone, as KDE's server sends it.
async fn replied(conn: &zbus::Connection, to: &str, id: i64, text: &str) {
    let r = conn
        .emit_signal(
            Some(to),
            PATH,
            NAME,
            "NotificationReplied",
            &(id as u32, text),
        )
        .await;
    if let Err(e) = r {
        log::debug!("notifications: NotificationReplied not sent: {e}");
    }
}

/// `ActionInvoked`, after (M5) spec 1.2's `ActivationToken` when the
/// press that invoked it got a token.
/// Both to the notification's sender alone: an activation token lets its
/// holder raise a window, so no other peer may take it.
async fn invoked(conn: &zbus::Connection, to: &str, id: i64, key: &str, token: Option<&str>) {
    for (member, text) in [("ActivationToken", token), ("ActionInvoked", Some(key))] {
        let Some(text) = text else {
            continue;
        };
        let r = conn
            .emit_signal(Some(to), PATH, NAME, member, &(id as u32, text))
            .await;
        if let Err(e) = r {
            log::debug!("notifications: {member} not sent: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (review) A flood of texts: once [`WAITING_BYTES`] wait for the body,
    /// `Notify` is an error, until the body has taken some; and a text cut
    /// to its bound holds no more than it.
    #[tokio::test]
    async fn texts_waiting_to_be_shown_are_bounded() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let server = Server {
            ids: Arc::default(),
            tx,
            images: Arc::default(),
            waiting: Arc::default(),
        };
        let call = zbus::message::Message::method_call(PATH, "Notify")
            .unwrap()
            .build(&())
            .unwrap();
        let send = |body: String| {
            let (app, icon, summary) = ("app".into(), String::new(), "s".into());
            let hints = Hints::new(HashMap::new(), HashMap::new());
            server.notify(
                app,
                0,
                icon,
                summary,
                body,
                vec![],
                hints,
                -1,
                call.header(),
            )
        };
        let mut sent = 0;
        while send("x".repeat(4 * MAX_BODY)).await.is_ok() {
            sent += 1;
            assert!(sent < 10_000, "no bound");
        }
        assert_eq!(
            sent,
            WAITING_BYTES / (MAX_BODY + 4 + size_of::<Arrival>()) + 1
        );
        assert_eq!(server.ids.lock().unwrap().live.len(), sent);
        let Some(FromBus::Notify(a, waiting)) = rx.recv().await else {
            panic!("nothing waits");
        };
        assert_eq!(a.n.body.len(), MAX_BODY);
        assert!(clip("x".repeat(1 << 20), MAX_TEXT).capacity() <= 2 * MAX_TEXT);
        drop(waiting);
        send("x".into()).await.unwrap();
    }

    /// A flood of pictures: once [`IMAGES_QUEUED`] wait to be written,
    /// a new notification arrives without its picture (or with its
    /// `image-path`), and the count of those waiting stays bounded.
    #[test]
    fn pictures_waiting_to_be_written_are_bounded() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let server = Server {
            ids: Arc::default(),
            tx,
            images: Arc::new(AtomicUsize::new(0)),
            waiting: Arc::default(),
        };
        let pixels = || {
            let d: ImageData = (1, 1, 4, true, 8, 4, vec![1, 2, 3, 4]);
            Hints::new(
                HashMap::new(),
                HashMap::from([("image-data".to_string(), Typed::Image(d))]),
            )
        };
        let arrive = |hints| {
            server
                .arrival(
                    "a".into(),
                    0,
                    String::new(),
                    "s".into(),
                    String::new(),
                    vec![],
                    hints,
                    -1,
                )
                .unwrap()
        };
        for _ in 0..IMAGES_QUEUED {
            assert!(matches!(arrive(pixels()).image, Image::Data(_)));
        }
        assert_eq!(server.images.load(Ordering::Acquire), IMAGES_QUEUED);
        // Full: left out, and the count does not grow.
        assert!(matches!(arrive(pixels()).image, Image::None));
        assert_eq!(server.images.load(Ordering::Acquire), IMAGES_QUEUED);
        // An image-path is still shown.
        let mut hints = pixels();
        hints.values.insert(
            "image-path".into(),
            OwnedValue::try_from(zbus::zvariant::Value::from("/tmp/p.png")).unwrap(),
        );
        assert!(matches!(arrive(hints).image, Image::Path(p) if p == "/tmp/p.png"));
        // One written: room for one more.
        server.images.fetch_sub(1, Ordering::AcqRel);
        assert!(matches!(arrive(pixels()).image, Image::Data(_)));
        assert!(rx.try_recv().is_err(), "arrival() itself sends nothing");
        // The run ended: nothing more is taken (no id for a notification
        // nobody shows).
        server.ids.lock().unwrap().closed = true;
        let none = server.arrival(
            "a".into(),
            0,
            String::new(),
            "s".into(),
            String::new(),
            vec![],
            Hints::default(),
            -1,
        );
        assert!(none.is_none());
    }

    /// A sender's text and actions are cut as they arrive, at a char
    /// boundary: the body to [`MAX_BODY`], summary and app name to
    /// [`MAX_TEXT`], the icon and string hints to [`MAX_HINT`], each
    /// action's label to [`MAX_ACTION_TEXT`], the buttons to
    /// [`MAX_ACTIONS`] (a `default` past them still counts).
    #[test]
    fn an_oversized_notification_is_stored_cut() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let server = Server {
            ids: Arc::default(),
            tx,
            images: Arc::new(AtomicUsize::new(0)),
            waiting: Arc::default(),
        };
        // Three-byte chars, so no cap falls on a char boundary.
        let big = |bytes: usize| "€".repeat(bytes / 3 + 1);
        let mut actions: Vec<String> = (0..100)
            .flat_map(|i| [format!("k{i}"), big(1000)])
            .collect();
        actions.extend(["default".to_string(), "Open".to_string()]);
        let hint = |s: String| OwnedValue::try_from(zbus::zvariant::Value::from(s)).unwrap();
        let hints = Hints::new(
            HashMap::from([
                ("category".to_string(), hint(big(10_000))),
                ("desktop-entry".to_string(), hint(big(10_000))),
                ("image-path".to_string(), hint(big(10_000))),
            ]),
            HashMap::new(),
        );
        let n = server
            .arrival(
                big(10_000),
                0,
                big(10_000),
                big(10_000),
                big(8 << 20),
                actions,
                hints,
                -1,
            )
            .unwrap()
            .n;
        let cut = |s: &str, max: usize| {
            assert!(s.len() <= max && s.len() > max - 3, "{} of {max}", s.len());
            assert!(s.chars().all(|c| c == '€'));
        };
        cut(&n.body, MAX_BODY);
        cut(&n.summary, MAX_TEXT);
        cut(&n.app.name, MAX_TEXT);
        cut(&n.app.icon, MAX_HINT);
        cut(n.category.as_deref().unwrap(), MAX_HINT);
        cut(n.desktop_entry.as_deref().unwrap(), MAX_HINT);
        cut(n.image.as_deref().unwrap(), MAX_HINT);
        assert_eq!(n.actions.len(), MAX_ACTIONS);
        assert_eq!(n.actions[0].id, "k0");
        assert_eq!(n.actions[MAX_ACTIONS - 1].id, "k15");
        for a in &n.actions {
            cut(&a.label, MAX_ACTION_TEXT);
        }
        assert!(n.can_activate, "a default past the cap still counts");
        // Short text is kept whole.
        let n = server
            .arrival(
                "Mail".into(),
                0,
                String::new(),
                "s".into(),
                "b".into(),
                vec!["a".into(), "A".into()],
                Hints::default(),
                -1,
            )
            .unwrap()
            .n;
        assert_eq!((n.app.name.as_str(), n.summary.as_str()), ("Mail", "s"));
        assert_eq!(&*n.body, "b");
        assert_eq!(n.actions.len(), 1);
    }

    /// `all` keeps at most [`KEPT_BYTES`] of text beside [`KEPT`]
    /// notifications (the oldest close first, the newest never), and
    /// the remembered history is at most that much JSON.
    #[test]
    fn the_kept_history_is_bounded_in_bytes() {
        let button = NotificationAction {
            id: "x".repeat(MAX_ACTION_TEXT),
            label: "x".repeat(MAX_ACTION_TEXT),
            notification: 0,
        };
        let hint = Some("x".repeat(MAX_HINT));
        let large = |id: i64| Notification {
            body: "\u{1}".repeat(MAX_BODY).into(),
            actions: vec![button.clone(); MAX_ACTIONS],
            category: hint.clone(),
            desktop_entry: hint.clone(),
            ..sent(id, &format!("n{id}"), None)
        };
        let all: Vec<Notification> = (1..=KEPT as i64).map(large).collect();
        let over = over_kept(&all);
        let left = &all[over..];
        assert!(!left.is_empty() && left.len() < KEPT);
        assert!(left.iter().map(text_bytes).sum::<usize>() <= KEPT_BYTES);
        assert!(
            all[over - 1..].iter().map(text_bytes).sum::<usize>() > KEPT_BYTES,
            "no more closes than the bound needs"
        );
        // Small ones: only the count bounds them.
        let small: Vec<Notification> = (1..=KEPT as i64 + 3).map(|i| sent(i, "s", None)).collect();
        assert_eq!(over_kept(&small), 3);
        assert_eq!(over_kept(&all[..1]), 0, "the newest always stays");

        // `\u{1}` is six bytes of JSON: the file is bounded, not the text.
        let text = history_text(&all, &HashSet::new(), &HashSet::new());
        assert!(text.len() <= KEPT_BYTES + 1024, "{}", text.len());
        let back = restore(&text, |_| true).unwrap();
        assert!(!back.is_empty());
        assert_eq!(
            back.last().unwrap().summary,
            format!("n{KEPT}"),
            "the newest kept"
        );
    }

    /// A remembered history larger than a save ever writes is not read
    /// (the run starts with none); one written before the caps, under
    /// that size, comes back cut as at arrival.
    #[tokio::test]
    async fn a_remembered_history_over_the_limit_loads_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let store = strand_core::PersistStore::new(dir.path());
        let saved = |body: String| {
            serde_json::to_string(&SavedHistory {
                version: HISTORY_VERSION,
                notifications: vec![Saved {
                    app_name: "x".repeat(4096),
                    app_icon: String::new(),
                    summary: "s".into(),
                    body,
                    image: None,
                    urgency: "normal".into(),
                    timeout_ms: None,
                    persistent: false,
                    time: SavedTime {
                        year: 2026,
                        month: 11,
                        day: 10,
                        weekday: 2,
                        hour: None,
                        minute: None,
                    },
                    progress: None,
                    category: None,
                    desktop_entry: None,
                }],
            })
            .unwrap()
        };
        let history = History::new(Some(dir.path().to_path_buf()));

        let huge = saved("x".repeat(HISTORY_FILE_MAX as usize + 1));
        store.save(HISTORY_PATH, b"", huge.as_bytes()).unwrap();
        assert_eq!(history.load().await, (true, Vec::new()));

        store
            .save(HISTORY_PATH, b"", saved("x".repeat(4 << 20)).as_bytes())
            .unwrap();
        let (remember, back) = history.load().await;
        assert!(remember);
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].body.len(), MAX_BODY);
        assert_eq!(back[0].app.name.len(), MAX_TEXT);
    }

    #[test]
    fn the_conflict_names_the_owner_and_how_to_stop_it() {
        // Run by a systemd user service: that unit is named.
        let m = conflict_message(Some(Owner {
            pid: 42,
            comm: Some("mako".into()),
            unit: Some("mako.service".into()),
        }));
        assert!(m.contains("`mako` (pid 42)"), "{m}");
        assert!(m.contains("systemctl --user stop mako.service"), "{m}");
        assert!(m.contains("systemctl --user mask mako.service"), "{m}");
        assert!(m.contains("dbus-1/services"), "{m}");
        assert!(m.contains(NAME), "{m}");
        // Started some other way (a compositor's exec, a terminal): no
        // unit to name, the process is.
        let m = conflict_message(Some(Owner {
            pid: 7,
            comm: Some("python3.12".into()),
            unit: None,
        }));
        assert!(!m.contains("systemctl"), "{m}");
        assert!(m.contains("`kill 7`"), "{m}");
        assert!(!m.contains("pkill"), "an interpreter is not pkilled: {m}");
        assert!(m.contains("dbus-1/services"), "{m}");
        let m = conflict_message(Some(Owner {
            pid: 9,
            comm: Some("dunst".into()),
            unit: None,
        }));
        assert!(
            m.contains("`kill 9`") && m.contains("pkill -x dunst"),
            "{m}"
        );
        // A desktop's own shell: never stopped, not even by its unit.
        let m = conflict_message(Some(Owner {
            pid: 3,
            comm: Some("gnome-shell".into()),
            unit: Some("org.gnome.Shell@wayland.service".into()),
        }));
        assert!(m.contains("its own settings"), "{m}");
        assert!(!m.contains("kill") && !m.contains("systemctl"), "{m}");
        for i in ["python3", "python3.12", "perl", "node", "bash", "sh", "gjs"] {
            assert!(interpreter(i), "{i}");
        }
        assert!(!interpreter("mako") && !interpreter("swaync"));
        assert!(conflict_message(None).contains("another process"));
    }

    /// A notification as a sender's `Notify` leaves it in `all`.
    fn sent(id: i64, summary: &str, image: Option<&str>) -> Notification {
        Notification {
            id,
            app: NotificationApp {
                name: "Mail".into(),
                icon: "mail-unread".into(),
            },
            summary: summary.into(),
            body: "You have <b>mail</b>".into(),
            image: image.map(str::to_string),
            urgency: Urgency::Critical,
            timeout: Some(Duration::from_millis(4500)),
            persistent: false,
            time: Date {
                year: 2026,
                month: 10,
                day: 15,
                weekday: 4,
                hour: Some(9),
                minute: Some(41),
            },
            actions: vec![NotificationAction {
                id: "reply".into(),
                label: "Reply".into(),
                notification: id,
            }],
            progress: Some(0.25),
            category: Some("email.arrived".into()),
            desktop_entry: Some("mail".into()),
            can_reply: true,
            can_activate: true,
        }
    }

    /// (gap 35, m6-service-gaps) What is remembered comes back, oldest
    /// first, renumbered 1..=n, without actions: its senders cannot hear
    /// an answer (services-round: nor a reply), while its hints are
    /// kept.
    #[test]
    fn the_history_round_trips_without_actions() {
        let all = vec![sent(7, "First", None), sent(9, "Second", None)];
        let text = history_text(&all, &HashSet::new(), &HashSet::new());
        let back = restore(&text, |_| true).unwrap();
        assert_eq!(back.len(), 2);
        for (i, (b, a)) in back.iter().zip(&all).enumerate() {
            assert_eq!(b.id, i as i64 + 1, "renumbered");
            assert!(b.actions.is_empty(), "no buttons");
            assert!(!b.can_reply, "no replies");
            assert!(!b.can_activate, "no default action");
            assert_eq!(b.progress, Some(0.25));
            assert_eq!(
                Notification {
                    id: a.id,
                    actions: a.actions.clone(),
                    can_reply: a.can_reply,
                    can_activate: a.can_activate,
                    ..b.clone()
                },
                *a
            );
        }
    }

    /// The newest [`KEPT`] are remembered, `transient` ones never.
    #[test]
    fn the_history_keeps_the_newest_and_never_a_transient_one() {
        let all: Vec<Notification> = (1..=KEPT as i64 + 5)
            .map(|i| sent(i, &format!("n{i}"), None))
            .collect();
        let transient = HashSet::from([KEPT as i64 + 5, 3]);
        let back = restore(&history_text(&all, &transient, &HashSet::new()), |_| true).unwrap();
        assert_eq!(back.len(), KEPT);
        assert_eq!(back.last().unwrap().summary, format!("n{}", KEPT + 4));
        assert_eq!(back[0].summary, "n5", "the oldest beyond KEPT left out");
        assert!(back.iter().all(|n| n.summary != "n3"));
    }

    /// Our own pictures (written from `image-data` into the runtime
    /// directory) are never remembered; a sender's `image-path` is, and
    /// is dropped at restore when its file is gone (an icon name stays).
    #[test]
    fn only_a_senders_existing_picture_is_remembered() {
        let all = vec![
            sent(1, "ours", Some("/run/user/1000/strand/pixmaps/a.png")),
            sent(2, "path", Some("/home/me/Pictures/cat.png")),
            sent(3, "url", Some("file:///home/me/Pictures/gone.png")),
            sent(4, "icon", Some("dialog-information")),
        ];
        let text = history_text(&all, &HashSet::new(), &HashSet::from([1]));
        let exists = |p: &Path| p == Path::new("/home/me/Pictures/cat.png");
        let back = restore(&text, exists).unwrap();
        let images: Vec<Option<&str>> = back.iter().map(|n| n.image.as_deref()).collect();
        assert_eq!(
            images,
            [
                None,
                Some("/home/me/Pictures/cat.png"),
                None,
                Some("dialog-information")
            ]
        );
        assert!(!text.contains("pixmaps"), "{text}");
    }

    /// (gap 35, review round 2) A `file://` picture is looked for at the
    /// path it names, percent-decoded as the renderer reads it, so a
    /// picture under a folder with a space or a non-ASCII name survives
    /// the restart; the URL itself is kept as the sender wrote it.
    #[test]
    fn a_percent_encoded_file_url_picture_is_found_at_restore() {
        let all = vec![
            sent(1, "space", Some("file:///home/me/My%20Pictures/cat.png")),
            sent(2, "utf8", Some("file:///home/me/Bilder/K%C3%A4tzchen.png")),
            sent(3, "gone", Some("file:///home/me/My%20Pictures/gone.png")),
        ];
        let text = history_text(&all, &HashSet::new(), &HashSet::new());
        let exists = |p: &Path| {
            p == Path::new("/home/me/My Pictures/cat.png")
                || p == Path::new("/home/me/Bilder/Kätzchen.png")
        };
        let back = restore(&text, exists).unwrap();
        let images: Vec<Option<&str>> = back.iter().map(|n| n.image.as_deref()).collect();
        assert_eq!(
            images,
            [
                Some("file:///home/me/My%20Pictures/cat.png"),
                Some("file:///home/me/Bilder/K%C3%A4tzchen.png"),
                None
            ]
        );
    }

    /// A history that is not this version's JSON does not restore.
    #[test]
    fn a_history_that_does_not_read_is_refused() {
        assert!(restore("{not json", |_| true).is_err());
        assert!(restore("", |_| true).is_err());
        assert!(restore(r#"{"version":2,"notifications":[]}"#, |_| true).is_err());
        assert!(restore(r#"{"version":1,"notifications":[{"summary":1}]}"#, |_| true).is_err());
        assert_eq!(
            restore(r#"{"version":1,"notifications":[]}"#, |_| true),
            Ok(Vec::new())
        );
    }

    /// (gap 35, review round 1) The save waits [`SAVE_AFTER`] after the
    /// last change, but a sender replacing a notification every half
    /// second (a progress bar) does not postpone it past [`SAVE_WITHIN`]
    /// after the first unsaved change; after a save the bound starts
    /// again.
    #[tokio::test(start_paused = true)]
    async fn a_history_changing_without_pause_is_saved_within_its_bound() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = History::new(Some(dir.path().to_path_buf()));
        let state = Notifications {
            remember: true,
            ..Notifications::default()
        };
        let kept = Kept::default();
        // When each save fell due, from `start`, while `all` changes every
        // half second for 20 s.
        let start = tokio::time::Instant::now();
        let mut saves = Vec::new();
        history.changed(&state, &kept);
        while start.elapsed() < Duration::from_secs(20) {
            tokio::select! {
                () = &mut history.due, if history.armed => {
                    history.armed = false;
                    saves.push(start.elapsed());
                }
                () = tokio::time::sleep(SAVE_AFTER / 2) => history.changed(&state, &kept),
            }
        }
        assert!(saves.len() >= 3, "{saves:?}");
        assert!(saves[0] <= SAVE_WITHIN, "{saves:?}");
        for w in saves.windows(2) {
            assert!(w[1] - w[0] <= SAVE_WITHIN + SAVE_AFTER, "{saves:?}");
        }

        // One change alone is still saved SAVE_AFTER after it.
        if history.armed {
            (&mut history.due).await;
            history.armed = false;
        }
        let at = tokio::time::Instant::now();
        history.changed(&state, &kept);
        (&mut history.due).await;
        assert_eq!(at.elapsed(), SAVE_AFTER);
    }

    /// A body whose run has stopped: nothing reads what it sends.
    fn stopped() -> Cx<Notifications> {
        let (tx, _) = std::sync::mpsc::channel();
        let (_, msgs) = mpsc::unbounded_channel();
        Cx::new(
            Notifications {
                remember: true,
                ..Notifications::default()
            },
            crate::cx::Out {
                tx,
                wake: Arc::new(crate::cx::Wake::new(|| {})),
                applied: tokio::sync::watch::channel(0).1,
            },
            msgs,
            crate::Buses::none(),
            Arc::default(),
            Vec::new(),
            Arc::default(),
        )
    }

    /// The titles the next save holds.
    fn to_save(history: &History) -> Vec<String> {
        let pending = history.shared.pending.lock().unwrap();
        let all = pending.as_ref().and_then(|p| p.all.as_ref());
        all.expect("a save for `SaveOnStop`")
            .all
            .iter()
            .map(|n| n.summary.clone())
            .collect()
    }

    /// A notification arriving and one closing as the service stops are in
    /// what `SaveOnStop` saves, each as its update changed the state, though
    /// that update found nobody to hear it (the stress job's
    /// `forgetting_erases_the_history_and_stays_off`, for the arrival; a closed
    /// one came back at the next boot). Telling a sender is the one wait, and
    /// comes after.
    #[test]
    fn what_arrives_or_closes_as_the_service_stops_is_saved_so() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let _in_it = runtime.enter();
        let dir = tempfile::tempdir().unwrap();
        let mut history = History::new(Some(dir.path().to_path_buf()));
        let mut kept = Kept::default();
        let ids = Arc::new(Mutex::new(Ids::default()));
        let mut cx = stopped();
        for (id, title) in [(1, "kept"), (2, "dismissed"), (3, "cleared")] {
            let n = sent(id, title, None);
            assert!(!received(&mut cx, &mut history, &kept, &n, true), "stopped");
        }
        assert_eq!(to_save(&history), ["kept", "dismissed", "cleared"]);

        let (alive, to) = forget(&mut cx, &ids, &mut kept, &mut history, &[2]);
        assert_eq!((alive, to), (false, Vec::new()));
        assert_eq!(to_save(&history), ["kept", "cleared"]);

        ids.lock().unwrap().senders.insert(3, ":1.1".to_string());
        let (alive, to) = forget(&mut cx, &ids, &mut kept, &mut history, &[3]);
        assert_eq!((alive, to), (false, vec![(3, ":1.1".to_string())]));
        assert_eq!(
            to_save(&history),
            ["kept"],
            "noted before the sender is told"
        );
    }

    /// `remember = false` landing as the service stops still erases the file,
    /// though its answer has nobody to hear it.
    #[tokio::test(flavor = "multi_thread")]
    async fn forgetting_as_the_service_stops_still_erases() {
        let dir = tempfile::tempdir().unwrap();
        let store = strand_core::PersistStore::new(dir.path());
        store.save(HISTORY_PATH, b"", b"secret").unwrap();
        let file = store.file_of(HISTORY_PATH).unwrap();
        let mut history = History::new(Some(dir.path().to_path_buf()));
        let mut cx = stopped();
        let write = crate::Write {
            field: "remember",
            key: None,
            path: Vec::new(),
            value: crate::Data::Bool(false),
            field_value: crate::Data::Bool(false),
            held: None,
            generation: strand_core::Generation(1),
        };
        assert!(!write_remember(
            &mut cx,
            &write,
            &mut history,
            &Kept::default()
        ));
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while file.exists() {
            assert!(std::time::Instant::now() < deadline, "never erased");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// (gap 35, review round 2) A history file that does not read is not
    /// set aside as a `.corrupt` copy (which would keep every body for
    /// the store's retention): it stays where it is, the run starts
    /// empty, and `remember = false` erases it with the rest, leaving no
    /// file in the directory that holds a notification's text.
    #[tokio::test]
    async fn a_broken_history_is_erased_by_forgetting_not_kept_aside() {
        let dir = tempfile::tempdir().unwrap();
        let store = strand_core::PersistStore::new(dir.path());
        let file = store.file_of(HISTORY_PATH).unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"not a persisted value: 2FA code 123456").unwrap();

        let history = History::new(Some(dir.path().to_path_buf()));
        assert_eq!(history.load().await, (true, Vec::new()));

        save(
            dir.path(),
            Pending {
                generation: GENERATION.fetch_add(1, Ordering::Relaxed) + 1,
                remember: false,
                all: None,
            },
        );
        let mut left = Vec::new();
        for entry in walk(dir.path()) {
            let bytes = std::fs::read(&entry).unwrap();
            if String::from_utf8_lossy(&bytes).contains("123456") {
                left.push(entry);
            }
        }
        assert_eq!(left, Vec::<PathBuf>::new());
        assert!(!file.exists());
    }

    /// Every file under `dir`.
    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
        out
    }

    /// The `transient` hint, a boolean by the spec or an integer.
    #[test]
    fn the_transient_hint_is_read() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let server = Server {
            ids: Arc::default(),
            tx,
            images: Arc::new(AtomicUsize::new(0)),
            waiting: Arc::default(),
        };
        let arrive = |hints: HashMap<String, OwnedValue>| {
            let hints = Hints::new(hints, HashMap::new());
            server
                .arrival(
                    "a".into(),
                    0,
                    String::new(),
                    "s".into(),
                    String::new(),
                    vec![],
                    hints,
                    -1,
                )
                .unwrap()
                .transient
        };
        let hint = |v: zbus::zvariant::Value<'static>| {
            HashMap::from([("transient".to_string(), OwnedValue::try_from(v).unwrap())])
        };
        assert!(arrive(hint(true.into())));
        assert!(arrive(hint(1i32.into())));
        assert!(!arrive(hint(false.into())));
        assert!(!arrive(HashMap::new()));
    }
}
