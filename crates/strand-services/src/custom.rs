//! No-code services (design.md: `service ppd from dbus system
//! "net.hadess.PowerProfiles" { profile: text rw = ActiveProfile }`, and
//! `from file`, `from listen`, `from poll`): a [`Spec`] the language side
//! builds from the declaration, run on the service contract like any
//! builtin service (start on the first reader, stop 5 s after the last,
//! retried with backoff when the run fails, failures as diagnostics).
//!
//! Each declared service is one [`Custom`] store (registered once per
//! declaration): its fields are the items of one keyed list, `values`,
//! keyed by the field's index, holding what the source said as untyped
//! [`Data`]; the language side converts each to its declared type (this
//! crate never sees the language's types). A write of an `rw` field is an
//! item write: the D-Bus property is `Set` and the item reported.
//!
//! - **dbus**: the object at the path (by default the bus name with `.` as
//!   `/`) is introspected; each field reads the property its key names
//!   (the interface named like the bus name first, else the first that
//!   has it), and `PropertiesChanged` drives the fields. The daemon is
//!   followed across restarts; nothing polls.
//! - **file**: the file is read now and whenever it changes (an inotify
//!   watch on it and its directory: atomic replacements, sysfs
//!   notifications); nothing polls.
//! - **listen**: the command runs while the service runs; each line it
//!   prints is a document (read leniently: bytes that are not UTF-8 do not
//!   stop it). (services-round) Each line is also the `line` event, lossless
//!   (a field's value may be merged away by the next line within a frame;
//!   an event never is), once the host said a handler hears it
//!   ([`hear_lines`]). It ending is a failure (retried with backoff). Commands run
//!   in a process group of their own, ended whole (`SIGTERM`, then
//!   `SIGKILL` after [`KILL_GRACE`]) when the service stops or restarts,
//!   strand's exit included (the services' shutdown waits for it).
//! - **poll**: the command (or file) is read every interval, only while a
//!   reader is visible.
//! - **dir**: (services-round) the directory's files, listed now and
//!   whenever an entry is added, removed, renamed or rewritten (an
//!   inotify watch on the directory, and on the way to it while it does
//!   not exist); nothing polls. The document is `{"files": [File]}`
//!   ([`list_dir`]).
//!
//! A document ([`Document`]) is JSON when it parses as JSON, else
//! (doc-formats) XML when it starts with `<` and parses as XML (bounded
//! first: [`xml`]), else `key=value` (or `key: value`) lines when every
//! line is one (blank and `#` comment lines aside; a key starting with
//! no digit; a value's double or single quotes removed, as os-release(5)
//! writes them), else plain text. Text starting with `<` that is not XML
//! (an HTML page served in place of a feed) is text, never pairs, and
//! the source logs why once until a document is something else. A
//! `text` field reads an XML fragment as written where the element tree
//! has nothing for it ([`Document::fields`]). A field's key path walks a JSON object (a
//! first key the top level lacks is searched for below it) or an XML
//! root element by [`lookup`] (exact names, then attributes and local
//! names; the last segment's matches all, several a list: [`xml::get`]);
//! in lines it is the key; a scalar document (a number, a word, an
//! element of text alone) is every field's value. A string key (`=
//! "dc:creator"`, `= "@state"`) is one exact segment.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use zbus::zvariant::{OwnedValue, Value as ZValue};

use crate::dbus::{self, Daemon, DaemonEvent};
use crate::proc::{self, Framer, Stream, Tail};

pub mod xml;
use crate::{
    CallSig, Cx, Data, DataError, Event, FromCall, Msg, ServiceError, Store, Write, service,
};
pub use xml::{ELEMENT, element_text, is_element, lookup};

/// The schema text of the [`Custom`] store. Never added to the
/// language's schema: each declaration is its own record there.
pub const SCHEMA: &str = "\
/// One field's value of a no-code service, by the field's index.
record CustomValue key index {
  /// The field's index in its declaration.
  index: int
  /// What the source said.
  value: any
}

/// A no-code service's fields.
service custom {
  /// Which declaration it runs.
  spec: int
  /// Its fields' values, by index.
  values: [CustomValue]
  /// (services-round) One line a `from listen` command printed: its
  /// fields' values from that line alone, by index (null where the line
  /// has none). Sent only once a handler listens.
  event line(doc: any)
}
";

/// How long a polled command may run before it is killed.
pub const POLL_TIMEOUT: Duration = Duration::from_secs(10);

/// Longest document read (a file, a line, a command's output):
/// (doc-formats) 4 MiB, room for a large feed or a CLI's XML; a larger
/// one is refused whole, never cut (a cut document is not one).
pub const MAX_DOCUMENT: usize = 1 << 22;

/// (doc-formats) A document's bytes as text: UTF-8 when they are; else,
/// when an XML declaration at its start names ISO-8859-1 (Latin-1),
/// windows-1252 or US-ASCII, windows-1252, as browsers read all three
/// (a feed declaring Latin-1 often holds 1252's quotes); else UTF-8
/// with what is not replaced by U+FFFD.
pub fn decode_document(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    if let Ok(t) = std::str::from_utf8(bytes) {
        return std::borrow::Cow::Borrowed(t);
    }
    if declares_latin1(bytes) {
        return std::borrow::Cow::Owned(bytes.iter().map(|b| windows_1252(*b)).collect());
    }
    String::from_utf8_lossy(bytes)
}

/// The encoding an XML declaration at the start of `bytes` names is one
/// read as windows-1252.
fn declares_latin1(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(256)];
    let start = head
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(0);
    let head = &head[start..];
    if !head.starts_with(b"<?xml") {
        return false;
    }
    let Some(end) = head.windows(2).position(|w| w == b"?>") else {
        return false;
    };
    let decl = String::from_utf8_lossy(&head[..end]).to_ascii_lowercase();
    let Some(at) = decl.find("encoding") else {
        return false;
    };
    let rest = decl[at + "encoding".len()..].trim_start();
    let Some(rest) = rest.strip_prefix('=') else {
        return false;
    };
    let rest = rest.trim_start();
    let Some(quote) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') else {
        return false;
    };
    let name = rest[1..].split(quote).next().unwrap_or("");
    matches!(
        name,
        "iso-8859-1"
            | "iso8859-1"
            | "iso_8859-1"
            | "latin1"
            | "latin-1"
            | "l1"
            | "windows-1252"
            | "cp1252"
            | "us-ascii"
            | "ascii"
    )
}

/// One windows-1252 byte as its character (the five bytes 1252 leaves
/// undefined as the C1 control of their value, as WHATWG does).
fn windows_1252(b: u8) -> char {
    const HIGH: [u16; 32] = [
        0x20AC, 0x81, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160,
        0x2039, 0x0152, 0x8D, 0x017D, 0x8F, 0x90, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013,
        0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x9D, 0x017E, 0x0178,
    ];
    match b {
        0x80..=0x9F => char::from_u32(u32::from(HIGH[usize::from(b - 0x80)])).unwrap_or('\u{FFFD}'),
        _ => char::from(b),
    }
}

/// The shortest interval a command is polled at (each poll forks it): a
/// shorter `every` runs at this. The checker warns about one
/// (`check::poll_too_fast`, strand-compiler's `hir::MIN_COMMAND_POLL`).
pub const MIN_COMMAND_POLL: Duration = Duration::from_millis(100);

/// What a declaration reads from.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Dbus {
        system: bool,
        name: String,
        path: Option<String>,
    },
    File {
        path: PathBuf,
    },
    /// (services-round) A directory's files.
    Dir {
        path: PathBuf,
    },
    Listen {
        command: Vec<String>,
    },
    Poll {
        target: PollTarget,
        every: Duration,
        /// (proc-ok) The exit statuses of a polled command that are no
        /// failure (`ok 0, 1`): `[0]` unless written.
        ok: Vec<i32>,
    },
    /// (proc-run) An action's block (`action backup(…) […] { … }`): no
    /// command of its own; the host sets its fields from the action's
    /// runs ([`crate::Client::seed`]) and sends its lines itself
    /// ([`read_line`]).
    Fed,
}

/// What a `poll` service reads.
#[derive(Clone, Debug, PartialEq)]
pub enum PollTarget {
    Command(Vec<String>),
    File(PathBuf),
}

/// One field: its name, the key path it reads, whether it is written.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldSpec {
    pub name: String,
    pub key: Vec<String>,
    pub rw: bool,
    /// (doc-formats) Whether its declared type is `text`, which this
    /// crate otherwise never sees: such a field reads XML as written
    /// ([`Document::fields`]).
    pub text: TextField,
    /// (lines-list) Whether its declared type is a list, and of what: a
    /// whole document of text (or `key=value` pairs holding none of the
    /// fields) read by it is a list of its lines ([`lines_data`]).
    pub lines: Lines,
}

/// (lines-list) A field's declared type as far as reading a document of
/// text by line needs it.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Lines {
    /// Not a list.
    #[default]
    No,
    /// A list of values read from text (numbers, enums, `text`, a
    /// `Date`): each line is an item's text.
    Values,
    /// A list of records with these fields: each line is read as a
    /// `from listen` line is ([`read_line`]).
    Records(Vec<FieldSpec>),
}

/// (doc-formats) A field's declared type as far as [`Document::fields`]
/// needs it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextField {
    /// Not text.
    #[default]
    No,
    /// `text?`.
    Optional,
    /// `text`.
    Required,
}

/// (M6) One `action name(params) = Method` of a `from dbus` declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionSpec {
    /// Its name in the language (`hold`).
    pub name: String,
    /// The D-Bus method it calls (`HoldProfile`).
    pub method: String,
}

/// A no-code service declaration, as the language side hands it over.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    /// The service's name (`ppd`).
    pub name: String,
    pub source: Source,
    pub fields: Vec<FieldSpec>,
    /// (M6) Its actions (`from dbus` only), by index.
    pub actions: Vec<ActionSpec>,
}

/// (M6) A call of a declaration's action (`ppd.hold("performance")`):
/// its index in [`Spec::actions`] and its arguments, sent as the method's
/// in-arguments' D-Bus types. The host builds it ([`crate::Client::act_with`]);
/// it is never typed from a call by name, since each declaration has
/// actions of its own.
#[derive(Clone, Debug, PartialEq)]
pub struct CustomAction {
    pub index: usize,
    pub args: Vec<Data>,
}

impl FromCall for CustomAction {
    const NAMES: &'static [&'static str] = &[];

    fn signatures() -> Vec<CallSig> {
        Vec::new()
    }

    fn from_call(name: &str, _: Option<&Data>, _: &[Data]) -> Result<Self, DataError> {
        Err(DataError::new(format!(
            "a declared service's action `{name}` is sent by index"
        )))
    }
}

static SPECS: Mutex<Option<HashMap<i64, Arc<Spec>>>> = Mutex::new(None);
static NEXT_SPEC: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1);

/// Make `spec` known to the bodies; the id goes in the store's `spec`
/// field ([`Custom::seeded`]).
pub fn register(spec: Spec) -> i64 {
    let id = NEXT_SPEC.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    SPECS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(HashMap::new)
        .insert(id, Arc::new(spec));
    id
}

/// Forget spec `id` (a declaration replaced or removed).
pub fn forget(id: i64) {
    if let Some(l) = LINES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        l.remove(&id);
    }
    if let Some(m) = SPECS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        m.remove(&id);
    }
}

fn spec_of(id: i64) -> Option<Arc<Spec>> {
    SPECS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()?
        .get(&id)
        .cloned()
}

/// One field's value.
#[derive(crate::Data, Clone, Debug, Default, PartialEq)]
#[data(name = "CustomValue", key = index)]
pub struct CustomValue {
    pub index: i64,
    pub value: Data,
}

/// (dbus-action-run) One `from dbus` action's run, as a declared command
/// action's is (`bolt.enroll.running`, `.started`, `.error`): its calls
/// whose answer has not come, when the oldest of those was made (Unix
/// seconds), and why its last call failed (the daemon's error name and
/// message), cleared by a new call and by an answer that is no error.
#[derive(crate::Data, Clone, Debug, Default, PartialEq)]
#[data(name = "CustomRun", key = index)]
pub struct CustomRun {
    pub index: i64,
    pub running: i64,
    pub started: Option<i64>,
    pub error: Option<String>,
}

/// See the module docs.
#[service(name = "custom", action = CustomAction, refused = refused)]
#[derive(Store, Clone, Debug, Default, PartialEq)]
pub struct Custom {
    /// Which declaration it runs.
    pub spec: i64,
    /// Its fields' values, by index.
    #[store(keyed)]
    pub values: Vec<CustomValue>,
    /// (dbus-action-run) Its actions' runs, by index: only those called
    /// since the service started (one never called reads as not running,
    /// with no error).
    #[store(keyed)]
    pub runs: Vec<CustomRun>,
    /// (services-round) One line a `from listen` command printed: its
    /// fields' values from that line alone, by index (null where the line
    /// has none). Sent only once a handler listens.
    pub line: Event<Data>,
    /// (dbus-action-run) An action the service could not take at all
    /// (its body failed and backs off, its bus is turned off, or its run
    /// ended before reading it): its index and why. The host makes it
    /// the action's run's `error`, as a refusal the body makes is.
    pub refused: Event<(i64, String)>,
}

/// (dbus-action-run) An action the service could not take: `refused`,
/// which the host reads as the action's `.error`.
fn refused(action: &CustomAction, error: &str) -> Option<CustomEvent> {
    Some(CustomEvent::Refused((
        action.index as i64,
        error.to_string(),
    )))
}

/// How many handlers hear each spec's `line` event.
static LINES: Mutex<Option<HashMap<i64, usize>>> = Mutex::new(None);

/// (services-round) A handler hears spec `id`'s `line` event (`on
/// svc.line(doc)`): while one does, its `from listen` command's every line
/// is sent as one. Until then, and again once the last has gone
/// ([`unhear_lines`]), a line costs no event, so a declaration only read
/// through its fields wakes the logic thread at most once a frame.
pub fn hear_lines(id: i64) {
    *LINES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(Default::default)
        .entry(id)
        .or_default() += 1;
}

/// A handler [`hear_lines`] counted for spec `id` went (its scope was
/// disposed).
pub fn unhear_lines(id: i64) {
    let mut lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(l) = lines.as_mut() else { return };
    if let Some(n) = l.get_mut(&id) {
        *n = n.saturating_sub(1);
        if *n == 0 {
            l.remove(&id);
        }
    }
}

/// Some handler hears spec `id`'s lines.
pub fn hears_lines(id: i64) -> bool {
    LINES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_some_and(|l| l.contains_key(&id))
}

/// (proc-lines) The `line` events sent for each spec and not yet taken
/// by the host: their sizes, oldest first, and their total.
/// Each spec's waiting lines' sizes, and their total.
type Backlogs = HashMap<i64, (VecDeque<usize>, usize)>;
static BACKLOG: Mutex<Option<Backlogs>> = Mutex::new(None);

/// (proc-lines) A `line` event of `bytes` bytes was sent for spec `id`.
pub fn sent_line(id: i64, bytes: usize) {
    let mut b = BACKLOG.lock().unwrap_or_else(PoisonError::into_inner);
    let (sizes, total) = b.get_or_insert_with(HashMap::new).entry(id).or_default();
    sizes.push_back(bytes);
    *total += bytes;
}

/// (proc-lines) The host took spec `id`'s oldest `line` event (queued
/// for its handlers, or dropped with none to hear it).
pub fn took_line(id: i64) {
    let mut b = BACKLOG.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(m) = b.as_mut() else { return };
    if let Some((sizes, total)) = m.get_mut(&id) {
        if let Some(n) = sizes.pop_front() {
            *total = total.saturating_sub(n);
        }
        if sizes.is_empty() {
            m.remove(&id);
        }
    }
}

/// (proc-lines) Spec `id`'s run starts afresh: what an earlier run sent
/// is not waited for.
fn clear_backlog(id: i64) {
    if let Some(m) = BACKLOG
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        m.remove(&id);
    }
}

/// (proc-lines) How many of spec `id`'s `line` events wait for the host,
/// and their bytes.
pub fn backlog(id: i64) -> (usize, usize) {
    BACKLOG
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .and_then(|m| m.get(&id))
        .map_or((0, 0), |(sizes, total)| (sizes.len(), *total))
}

/// (proc-lines) Whether more than [`proc::BACKLOG_LINES`] lines or
/// [`proc::BACKLOG_BYTES`] bytes of spec `id` wait for its handlers: its
/// command's stdout is then not read until they are heard.
pub fn backlogged(id: i64) -> bool {
    BACKLOG
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .and_then(|m| m.get(&id))
        .is_some_and(|(sizes, total)| {
            sizes.len() > proc::BACKLOG_LINES || *total > proc::BACKLOG_BYTES
        })
}

/// (proc-lines) The values of `fields` a command's ended line holds
/// (`None` where it holds none), its text as framed: what a `from
/// listen` line and an action block's line both merge and send.
pub fn read_line(fields: &[FieldSpec], line: &str) -> Vec<Option<Data>> {
    let doc = Document::parse(line);
    let written = line.strip_prefix('\u{feff}').unwrap_or(line).trim();
    doc.fields(written, fields)
}

/// (lines-list) A document of text read as a list: its lines (as
/// [`proc::Framer`] frames them: `\n` or `\r\n` ends one, a bare `\r`
/// redraws it), each trimmed, blank ones dropped, so a trailing newline
/// makes no item. For [`Lines::Records`] a line is read as a `from listen`
/// line is ([`read_line`]): JSON lines are a record each, a `key=value`
/// line a record of its pairs; a line holding none of the record's fields
/// is its text, for the binary's conversion to read or refuse. Otherwise
/// a line is an item's text, a JSON string's quotes removed (`jq
/// '.[].name'` prints `"a"`), as a listen line holding one is read.
/// Whitespace, `\0` and commas separate nothing: one item per line.
pub fn lines_data(text: &str, lines: &Lines) -> Data {
    let items = framed_lines(text)
        .into_iter()
        .map(|line| match lines {
            Lines::Records(fs) => {
                let got = read_line(fs, &line);
                if got.iter().all(Option::is_none) {
                    Data::text(line)
                } else {
                    Data::Record {
                        ty: "".into(),
                        fields: fs
                            .iter()
                            .zip(got)
                            .filter_map(|(f, g)| Some((f.name.clone().into(), g?)))
                            .collect(),
                    }
                }
            }
            Lines::No | Lines::Values => match line
                .starts_with('"')
                .then(|| serde_json::from_str::<String>(&line).ok())
                .flatten()
            {
                Some(unquoted) => Data::text(unquoted),
                None => Data::text(line),
            },
        })
        .collect();
    Data::List(items)
}

/// (lines-list) The lines of `text` as [`proc::Framer`] frames them,
/// each trimmed, blank ones and ones over [`MAX_DOCUMENT`] left out.
fn framed_lines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut take = |l: proc::Framed| {
        if l.over {
            return;
        }
        let text = l.text();
        let line = text.trim();
        if !line.is_empty() {
            lines.push(line.to_string());
        }
    };
    let mut framer = Framer::new();
    framer.push(text.as_bytes(), &mut take);
    framer.finish(&mut take);
    lines
}

impl Document {
    /// (lines-list) Whether a list (`lines`) read from it whole, `written`,
    /// is a list of its lines: it is text, or `key=value` pairs holding
    /// none of `fs`' keys (as a `text` field reads such pairs as written)
    /// nor, for records, of the item record's (pairs naming the record's
    /// fields are one record), and not blank (nothing printed reads as
    /// before: `[]`, or null for an optional list). JSON and XML keep
    /// their reading. A list of records splits only where its lines are
    /// records: some line structurally names one of the record's fields
    /// (a JSON object, `key=value` pairs or XML holding it), or the record
    /// has a `text` field, which reads any line; otherwise plain text (an
    /// error page, `pacman -Q`'s `name version`) keeps the whole-document
    /// reading and its report, and so does text starting with `<` that is
    /// not XML (an HTML page served in place of a feed).
    pub fn by_line(&self, written: &str, fs: &[FieldSpec], lines: &Lines) -> bool {
        let holds = |fs: &[FieldSpec]| fs.iter().any(|f| self.get(&f.key).is_some());
        let text = match (self, lines) {
            (_, Lines::No) => return false,
            (Document::NotXml { .. }, Lines::Records(_)) => return false,
            (Document::Text(t) | Document::NotXml { text: t, .. }, _) => !t.trim().is_empty(),
            (Document::Pairs(_), Lines::Records(item)) => !holds(fs) && !holds(item),
            (Document::Pairs(_), _) => !holds(fs),
            (Document::Json(_) | Document::Xml(..), _) => false,
        };
        match lines {
            Lines::Records(item) if text => {
                item.iter()
                    .any(|f| f.name == "text" && f.text != TextField::No)
                    || framed_lines(written).iter().any(|l| {
                        let line = Document::parse(l);
                        matches!(
                            line,
                            Document::Json(serde_json::Value::Object(_))
                                | Document::Pairs(_)
                                | Document::Xml(..)
                        ) && item.iter().any(|f| line.get(&f.key).is_some())
                    })
            }
            _ => text,
        }
    }
}

impl Custom {
    /// The state a host seeds for spec `id` with `fields` fields, all
    /// null.
    pub fn seeded(id: i64, fields: usize) -> Custom {
        Custom {
            spec: id,
            values: (0..fields)
                .map(|i| CustomValue {
                    index: i as i64,
                    value: Data::Null,
                })
                .collect(),
            runs: Vec::new(),
            line: Default::default(),
            refused: Default::default(),
        }
    }

    /// (dbus-action-run) Action `index`'s run, made on its first call.
    fn run_mut(&mut self, index: usize) -> &mut CustomRun {
        let i = index as i64;
        let at = match self.runs.iter().position(|r| r.index == i) {
            Some(at) => at,
            None => {
                self.runs.push(CustomRun {
                    index: i,
                    ..CustomRun::default()
                });
                self.runs.len() - 1
            }
        };
        &mut self.runs[at]
    }

    fn set(&mut self, i: usize, v: Data) {
        if let Some(slot) = self.values.get_mut(i) {
            slot.value = v;
        }
    }
}

// --- Documents --------------------------------------------------------------

/// A source's output, parsed.
#[derive(Clone, Debug, PartialEq)]
pub enum Document {
    Json(serde_json::Value),
    /// (doc-formats) An XML document's root element as data
    /// ([`xml`]), and the document as written (trimmed), which a `text`
    /// field may read ([`Document::fields`]): `None` when anything
    /// precedes the root element (an XML declaration, a DOCTYPE, a
    /// comment), which a markup fragment never has.
    Xml(Data, Option<Arc<str>>),
    Pairs(Vec<(String, String)>),
    Text(String),
    /// (doc-formats) Text starting with `<` that is not XML, and why:
    /// read as [`Document::Text`] is, the reason logged once by its
    /// source.
    NotXml {
        text: String,
        why: String,
    },
}

impl Document {
    /// See the module docs.
    pub fn parse(text: &str) -> Document {
        let t = text.strip_prefix('\u{feff}').unwrap_or(text).trim();
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(t) {
            return Document::Json(v);
        }
        if t.starts_with('<') {
            return match xml::parse(t, MAX_DOCUMENT) {
                Ok((root, start)) => Document::Xml(root, (start == 0).then(|| t.into())),
                Err(why) => Document::NotXml {
                    text: t.to_string(),
                    why,
                },
            };
        }
        // Blank lines and `#` comment lines (os-release(5), hostname(5))
        // are not lines of the document's pairs.
        let lines: Vec<&str> = t
            .lines()
            .filter(|l| {
                let l = l.trim_start();
                !l.is_empty() && !l.starts_with('#')
            })
            .collect();
        let pairs: Option<Vec<(String, String)>> = lines
            .iter()
            .map(|l| {
                let (k, v) = l.split_once('=').or_else(|| l.split_once(':'))?;
                let k = k.trim();
                // (doc-formats) A key starts with no digit: a time
                // (`12:30`) or a date (`2026-11-07T21:05:09+01:00`) is
                // text, not a pair.
                let key = !k.is_empty()
                    && !k.starts_with(|c: char| c.is_ascii_digit())
                    && !k.contains(char::is_whitespace);
                key.then(|| (k.to_string(), unquote(v.trim())))
            })
            .collect();
        match pairs {
            Some(p) if !p.is_empty() => Document::Pairs(p),
            _ => Document::Text(t.to_string()),
        }
    }

    /// Whether it is nothing but whitespace (an empty file).
    pub fn is_blank(&self) -> bool {
        matches!(self, Document::Text(t) if t.is_empty())
    }

    /// (doc-formats) Why text starting with `<` was not read as XML.
    pub fn not_xml(&self) -> Option<&str> {
        match self {
            Document::NotXml { why, .. } => Some(why),
            _ => None,
        }
    }

    /// (doc-formats) The whole document as data, as an action's `-> T`
    /// reads it: JSON as [`json_data`], pairs as a record of their
    /// texts, XML as its root, text as itself.
    pub fn into_data(self) -> Data {
        match self {
            Document::Json(v) => json_data(&v),
            Document::Xml(root, _) => root,
            Document::Pairs(pairs) => Data::Record {
                ty: "".into(),
                fields: pairs
                    .into_iter()
                    .map(|(k, v)| (k.into(), Data::text(v)))
                    .collect(),
            },
            Document::Text(t) | Document::NotXml { text: t, .. } => Data::text(t),
        }
    }

    /// The value at `key` (see the module docs); `None`: not in it.
    pub fn get(&self, key: &[String]) -> Option<Data> {
        match self {
            Document::Json(v) => match v {
                serde_json::Value::Object(_) => json_path(v, key).map(json_data),
                other => Some(json_data(other)),
            },
            Document::Pairs(p) => {
                let k = key.join(".");
                p.iter()
                    .find(|(n, _)| *n == k)
                    .or_else(|| p.iter().find(|(n, _)| n.eq_ignore_ascii_case(&k)))
                    .map(|(_, v)| Data::text(v.as_str()))
            }
            Document::Xml(root, _) => xml::get(root, key),
            Document::Text(t) | Document::NotXml { text: t, .. } => Some(Data::text(t.as_str())),
        }
    }

    /// (doc-formats) The values of the fields `fs` ([`Document::get`] at
    /// each key), except that a `text` field reads a document as
    /// `written` (trimmed), markup and all, where its structure has
    /// nothing better for it:
    ///
    /// - an XML document of one element of text alone (`<b>CPU</b>`),
    ///   for `text` and `text?`;
    /// - (proc-format) a structured document (a JSON object, `key=value`
    ///   lines, an XML fragment) holding nothing at the key of any of
    ///   `fs`, for `text` but not `text?`: pacman.log's `[2026-11-08T16:04]
    ///   [ALPM] …`, an `error: …` line, `<span foreground="red">92%</span>`
    ///   from a script (the root's own text read by a field named `text`
    ///   holds nothing, [`xml::by_text_alias`]);
    /// - a JSON number, bool or array, for `text` and `text?`: the whole
    ///   document as written (`1.10`), a value at a key as serde writes
    ///   it.
    ///
    /// Markup a source prints so stays markup for `markup:`, as any text
    /// document does; `text?` keeps null for a key the document lacks.
    /// A document that holds some field is data, so a key it lacks is
    /// absent there: a `from listen` line that updates some fields leaves
    /// a `text` one alone. An XML document with a declaration or a
    /// DOCTYPE is data, never read as written ([`Document::Xml`]).
    pub fn fields(&self, written: &str, fs: &[FieldSpec]) -> Vec<Option<Data>> {
        let got: Vec<Option<Data>> = fs.iter().map(|f| self.get(&f.key)).collect();
        let written: Arc<str> = match self {
            Document::Xml(_, Some(w)) => w.clone(),
            Document::Xml(_, None) => return got,
            _ => written.into(),
        };
        let as_written = || Some(Data::Text(written.clone()));
        match self {
            Document::Xml(root, _) => {
                let alone = matches!(root, Data::Text(_));
                let none = fs
                    .iter()
                    .zip(&got)
                    .all(|(f, g)| g.is_none() || xml::by_text_alias(root, &f.key));
                fs.iter()
                    .zip(got)
                    .map(|(f, got)| match f.text {
                        TextField::Optional | TextField::Required if alone => as_written(),
                        TextField::Required if none => as_written(),
                        _ => got,
                    })
                    .collect()
            }
            Document::Json(serde_json::Value::Object(_)) => {
                let none = got.iter().all(Option::is_none);
                fs.iter()
                    .zip(got)
                    .map(|(f, got)| match f.text {
                        TextField::Required if none => as_written(),
                        TextField::Optional | TextField::Required => self.json_text(&f.key).or(got),
                        TextField::No => got,
                    })
                    .collect()
            }
            Document::Json(
                serde_json::Value::Number(_)
                | serde_json::Value::Bool(_)
                | serde_json::Value::Array(_),
            ) => fs
                .iter()
                .zip(got)
                .map(|(f, got)| match f.text {
                    TextField::Optional | TextField::Required => as_written(),
                    TextField::No => got,
                })
                .collect(),
            Document::Pairs(_) => {
                let none = got.iter().all(Option::is_none);
                fs.iter()
                    .zip(got)
                    .map(|(f, got)| match f.text {
                        TextField::Required if none => as_written(),
                        _ => got,
                    })
                    .collect()
            }
            _ => got,
        }
    }

    /// (proc-format) A JSON number, bool or array at `key` as text, as
    /// serde writes it (`[1,2]`), which a `text` field reads.
    fn json_text(&self, key: &[String]) -> Option<Data> {
        let Document::Json(v) = self else {
            return None;
        };
        match json_path(v, key)? {
            n @ (serde_json::Value::Number(_)
            | serde_json::Value::Bool(_)
            | serde_json::Value::Array(_)) => Some(Data::text(n.to_string())),
            _ => None,
        }
    }
}

/// (doc-formats) Log why `doc` (of the service `name`) is not XML, once
/// until a document is something else again (`last`: the one before was
/// not XML either). Not once per reason: roxmltree's reasons hold a
/// position, so a `from listen` stream of `<6>…` kernel lines would log
/// every line.
fn note_not_xml(name: &str, doc: &Document, last: &mut bool) {
    let why = doc.not_xml();
    if let Some(w) = why
        && !*last
    {
        log::warn!("`{name}`: not XML ({w}); read as text");
    }
    *last = why.is_some();
}

/// A pair's value without the quotes around it, as os-release(5) writes
/// them: in double quotes, `\"`, `\\`, `\$` and `` \` `` are the
/// character after the backslash; single quotes keep everything between
/// them.
fn unquote(v: &str) -> String {
    if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        return v[1..v.len() - 1].to_string();
    }
    let Some(inner) = v.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else {
        return v.to_string();
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('\\', Some(&n)) if matches!(n, '"' | '\\' | '$' | '`') => {
                out.push(n);
                chars.next();
            }
            _ => out.push(c),
        }
    }
    out
}

fn json_path<'a>(v: &'a serde_json::Value, key: &[String]) -> Option<&'a serde_json::Value> {
    let (first, rest) = key.split_first()?;
    let start = match v.get(first.as_str()) {
        Some(s) => s,
        None => find_key(v, first, 0)?,
    };
    rest.iter().try_fold(start, |cur, k| match cur {
        serde_json::Value::Array(a) => k.parse::<usize>().ok().and_then(|i| a.get(i)),
        _ => cur.get(k.as_str()),
    })
}

/// The first value under key `k` below `v`, depth first.
fn find_key<'a>(v: &'a serde_json::Value, k: &str, depth: usize) -> Option<&'a serde_json::Value> {
    if depth > 16 {
        return None;
    }
    match v {
        serde_json::Value::Object(m) => m
            .get(k)
            .or_else(|| m.values().find_map(|c| find_key(c, k, depth + 1))),
        serde_json::Value::Array(a) => a.iter().find_map(|c| find_key(c, k, depth + 1)),
        _ => None,
    }
}

/// JSON as untyped data: objects are records of no type name.
pub fn json_data(v: &serde_json::Value) -> Data {
    match v {
        serde_json::Value::Null => Data::Null,
        serde_json::Value::Bool(b) => Data::Bool(*b),
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) => Data::Int(i),
            None => Data::Float(n.as_f64().unwrap_or(0.0)),
        },
        serde_json::Value::String(s) => Data::text(s.as_str()),
        serde_json::Value::Array(a) => Data::List(a.iter().map(json_data).collect()),
        serde_json::Value::Object(m) => Data::Record {
            ty: "".into(),
            fields: m
                .iter()
                .map(|(k, v)| (k.clone().into(), json_data(v)))
                .collect(),
        },
    }
}

/// Replace `state` with `doc`: a whole document (a `file`, a `poll`
/// result) is the source's state, so a field it no longer holds reads
/// null (its type's default), not its last value.
///
/// (lines-list) A list field reads a document of text by line
/// ([`Document::by_line`], [`lines_data`]).
fn replace_doc(spec: &Spec, doc: &Document, written: &str, state: &mut Custom) {
    let got = doc.fields(written, &spec.fields);
    for (i, (f, v)) in spec.fields.iter().zip(got).enumerate() {
        let v = if doc.by_line(written, &spec.fields, &f.lines) {
            Some(lines_data(written, &f.lines))
        } else {
            v
        };
        state.set(i, v.unwrap_or(Data::Null));
    }
}

// --- D-Bus values -----------------------------------------------------------

/// A D-Bus value as untyped data: integers as `Int`, `a{sv}` (and any
/// dictionary with text keys) as a record of no type name, structs as
/// lists, variants unwrapped.
pub fn dbus_data(v: &ZValue<'_>) -> Data {
    match v {
        ZValue::U8(n) => Data::Int(i64::from(*n)),
        ZValue::Bool(b) => Data::Bool(*b),
        ZValue::I16(n) => Data::Int(i64::from(*n)),
        ZValue::U16(n) => Data::Int(i64::from(*n)),
        ZValue::I32(n) => Data::Int(i64::from(*n)),
        ZValue::U32(n) => Data::Int(i64::from(*n)),
        ZValue::I64(n) => Data::Int(*n),
        ZValue::U64(n) => Data::Int(i64::try_from(*n).unwrap_or(i64::MAX)),
        ZValue::F64(f) => Data::Float(*f),
        ZValue::Str(s) => Data::text(s.as_str()),
        ZValue::Signature(s) => Data::text(s.to_string()),
        ZValue::ObjectPath(p) => Data::text(p.as_str()),
        ZValue::Value(inner) => dbus_data(inner),
        ZValue::Array(a) => Data::List(a.iter().map(dbus_data).collect()),
        ZValue::Dict(d) => Data::Record {
            ty: "".into(),
            fields: d
                .iter()
                .map(|(k, v)| {
                    let key = match dbus_data(k) {
                        Data::Text(t) => t.to_string(),
                        other => format!("{other:?}"),
                    };
                    (key.into(), dbus_data(v))
                })
                .collect(),
        },
        ZValue::Structure(s) => Data::List(s.fields().iter().map(dbus_data).collect()),
        #[allow(unreachable_patterns)]
        _ => Data::Null,
    }
}

fn text_of(d: &Data) -> Option<String> {
    match d {
        Data::Text(t) => Some(t.to_string()),
        Data::Enum { variant, .. } => Some(variant.to_string()),
        Data::Int(n) => Some(n.to_string()),
        Data::Float(f) => Some(f.to_string()),
        Data::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn int_of(d: &Data) -> Option<i64> {
    match d {
        Data::Int(n) => Some(*n),
        Data::Float(f) if f.is_finite() => Some(f.round() as i64),
        Data::Bool(b) => Some(i64::from(*b)),
        Data::Text(t) => t.trim().parse().ok(),
        _ => None,
    }
}

/// `d` as a D-Bus value of type `signature`, for `Set`. Basic types and
/// arrays of strings; anything else cannot be written.
pub fn to_dbus(d: &Data, signature: &str) -> Result<OwnedValue, String> {
    let bad = || format!("a {} cannot be written as a D-Bus `{signature}`", d.kind());
    let int = || int_of(d).ok_or_else(bad);
    let v: ZValue<'static> = match signature {
        "b" => match d {
            Data::Bool(b) => ZValue::Bool(*b),
            _ => ZValue::Bool(int()? != 0),
        },
        "y" => ZValue::U8(u8::try_from(int()?).map_err(|_| bad())?),
        "n" => ZValue::I16(i16::try_from(int()?).map_err(|_| bad())?),
        "q" => ZValue::U16(u16::try_from(int()?).map_err(|_| bad())?),
        "i" => ZValue::I32(i32::try_from(int()?).map_err(|_| bad())?),
        "u" => ZValue::U32(u32::try_from(int()?).map_err(|_| bad())?),
        "x" => ZValue::I64(int()?),
        "t" => ZValue::U64(u64::try_from(int()?).map_err(|_| bad())?),
        "d" => match d {
            Data::Float(f) => ZValue::F64(*f),
            Data::Int(n) => ZValue::F64(*n as f64),
            Data::Text(t) => ZValue::F64(t.trim().parse().map_err(|_| bad())?),
            _ => return Err(bad()),
        },
        "s" => ZValue::from(text_of(d).ok_or_else(bad)?),
        "o" => ZValue::ObjectPath(
            zbus::zvariant::ObjectPath::try_from(text_of(d).ok_or_else(bad)?)
                .map_err(|e| e.to_string())?,
        ),
        "as" => match d {
            Data::List(items) => ZValue::from(
                items
                    .iter()
                    .map(|i| text_of(i).ok_or_else(bad))
                    .collect::<Result<Vec<String>, String>>()?,
            ),
            _ => return Err(bad()),
        },
        _ => return Err(bad()),
    };
    OwnedValue::try_from(v).map_err(|e| e.to_string())
}

// --- The body ---------------------------------------------------------------

impl Custom {
    async fn run(mut cx: Cx<Self>) -> Result<(), ServiceError> {
        let id = cx.state().spec;
        let Some(spec) = spec_of(id) else {
            // A declaration replaced meanwhile: nothing to run.
            cx.ready();
            while cx.recv().await.is_some() {}
            return Ok(());
        };
        let r = match &spec.source {
            Source::Dbus { system, name, path } => {
                let path = path
                    .clone()
                    .unwrap_or_else(|| strand_introspect::default_path(name));
                run_dbus(&mut cx, &spec, *system, name, &path).await
            }
            Source::File { path } => run_file(&mut cx, &spec, path).await,
            Source::Dir { path } => run_dir(&mut cx, &spec, path).await,
            Source::Listen { command } => run_listen(&mut cx, &spec, command).await,
            Source::Poll { target, every, ok } => {
                run_poll(&mut cx, &spec, target, *every, ok).await
            }
            // (proc-run) Fed by the host: it answers, and refuses writes.
            Source::Fed => {
                cx.ready();
                loop {
                    match cx.recv().await {
                        None => break Ok(()),
                        Some(Msg::Write(w)) => {
                            if !refuse(&mut cx, &w) {
                                break Ok(());
                            }
                        }
                        Some(_) => {}
                    }
                }
            }
        };
        r.map_err(|e| ServiceError(format!("`{}`: {}", spec.name, e.0)))
    }
}

/// A write this source cannot take (only D-Bus properties are written;
/// the checker refuses `rw` elsewhere): reported as it is, so the
/// optimistic value goes.
fn refuse(cx: &mut Cx<Custom>, w: &Write) -> bool {
    cx.report(w, |_| {})
}

/// The property each field reads: its interface and signature.
type Bound = Vec<Option<(String, String, String)>>;

/// (M6) The method each action calls: its interface, name and
/// in-arguments' signatures.
type Calls = Vec<Option<(String, String, Vec<String>)>>;

fn bind_methods(spec: &Spec, name: &str, methods: &[strand_introspect::Method]) -> Calls {
    spec.actions
        .iter()
        .map(|a| {
            let found = methods
                .iter()
                .filter(|m| m.name == a.method)
                .min_by_key(|m| m.interface != name);
            match found {
                Some(m) => Some((m.interface.clone(), m.name.clone(), m.inputs.clone())),
                None => {
                    log::warn!("custom service: `{name}` has no method `{}`", a.method);
                    None
                }
            }
        })
        .collect()
}

/// (dbus-action-run) The calls a run left in flight, lost when it ended:
/// each action that was waiting runs no more, its error saying the
/// answer from `name` never came; the others keep their last failure.
fn lose_calls(s: &mut Custom, name: &str) {
    for r in &mut s.runs {
        if r.running > 0 {
            r.error = Some(format!(
                "the service stopped before `{name}` answered; whether the call took is unknown"
            ));
        }
        r.running = 0;
        r.started = None;
    }
}

/// (M6) Calls `method` of `iface` at `path` of `dest` with `args`, each
/// sent as its in-argument's D-Bus type. An enum argument is sent as
/// each of its spellings in turn ([`Seen::arg_spellings`]) while the
/// daemon answers `InvalidArgs`, as a field write tries them. The answer
/// is waited for however long it takes, as the `session` service's power
/// actions are: the method may be one polkit asks a password for, and a
/// call is never reported refused while the daemon may still act; only
/// the daemon's error is a failure. Each call is a task of its own
/// ([`run_dbus`]), so a waiting one holds up nothing.
async fn call_method(
    conn: zbus::Connection,
    dest: String,
    path: String,
    (iface, method, inputs): (String, String, Vec<String>),
    args: Vec<Vec<Data>>,
) -> Result<(), String> {
    if inputs.len() != args.len() {
        return Err(format!(
            "`{method}` takes {} arguments, and {} were given",
            inputs.len(),
            args.len()
        ));
    }
    let tries = args.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let mut last = Err(String::new());
    for t in 0..tries {
        let pick: Vec<&Data> = args
            .iter()
            .map(|ways| &ways[t.min(ways.len().saturating_sub(1))])
            .collect();
        let r = if pick.is_empty() {
            conn.call_method(
                Some(dest.as_str()),
                path.as_str(),
                Some(iface.as_str()),
                method.as_str(),
                &(),
            )
            .await
            .map(drop)
        } else {
            let mut body = zbus::zvariant::StructureBuilder::new();
            for (sig, d) in inputs.iter().zip(&pick) {
                let v = to_dbus(d, sig)?;
                body = body.append_field(ZValue::from(v));
            }
            let body = body.build().map_err(|e| e.to_string())?;
            conn.call_method(
                Some(dest.as_str()),
                path.as_str(),
                Some(iface.as_str()),
                method.as_str(),
                &body,
            )
            .await
            .map(drop)
        };
        match r {
            Ok(()) => return Ok(()),
            Err(zbus::Error::MethodError(name, text, _))
                if name.as_str() == "org.freedesktop.DBus.Error.InvalidArgs" =>
            {
                last = Err(match text {
                    Some(t) if !t.is_empty() => format!("{name}: {t}"),
                    _ => name.to_string(),
                });
            }
            // (dbus-action-run) The daemon's error name and its message:
            // `org.freedesktop.bolt.Error.Exists: device already stored`.
            Err(zbus::Error::MethodError(name, text, _)) => {
                return Err(match text {
                    Some(t) if !t.is_empty() => format!("{name}: {t}"),
                    _ => name.to_string(),
                });
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    last
}

/// (dbus-action-run) A `from dbus` action's method call answered: which
/// action, when it was made, and how it went.
struct Answer {
    index: usize,
    made: i64,
    /// `ppd.hold`, for the log.
    label: String,
    method: String,
    result: Result<(), String>,
}

/// Now, in Unix seconds.
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn bind(spec: &Spec, name: &str, props: &[strand_introspect::Property]) -> Bound {
    spec.fields
        .iter()
        .map(|f| {
            let prop = f.key.first()?;
            let found = props
                .iter()
                .filter(|p| p.name == *prop)
                .min_by_key(|p| p.interface != name);
            match found {
                Some(p) => Some((p.interface.clone(), p.name.clone(), p.signature.clone())),
                None => {
                    log::warn!("custom service: `{name}` has no property `{prop}`");
                    None
                }
            }
        })
        .collect()
}

/// The strings each field's property has held, so an enum variant is
/// written back as the daemon spells it.
struct Seen(Vec<Vec<Arc<str>>>);

/// How many spellings a field remembers.
const SEEN_MAX: usize = 64;

impl Seen {
    fn new(fields: usize) -> Seen {
        Seen(vec![Vec::new(); fields])
    }

    /// Remember `d` (read from field `i`'s property), and hand it back.
    fn note(&mut self, i: usize, d: Data) -> Data {
        if let (Data::Text(t), Some(seen)) = (&d, self.0.get_mut(i))
            && !seen.contains(t)
            && t.len() <= 256
        {
            if seen.len() == SEEN_MAX {
                seen.remove(0);
            }
            seen.push(t.clone());
        }
        d
    }

    /// (M6) The ways to send `d` as an action's argument, in the order to
    /// try them: an enum variant as any field's property has spelled it
    /// (any case, `-` for `_`), else as [`Seen::spellings`] says.
    fn arg_spellings(&self, d: &Data) -> Vec<Data> {
        let Data::Enum { variant, .. } = d else {
            return vec![d.clone()];
        };
        let norm = |s: &str| s.to_ascii_lowercase().replace('-', "_");
        let want = norm(variant);
        if let Some(t) = self
            .0
            .iter()
            .flat_map(|seen| seen.iter().rev())
            .find(|t| norm(t) == want)
        {
            return vec![Data::Text(t.clone())];
        }
        self.spellings(usize::MAX, d)
    }

    /// The ways to write `d` to field `i`, in the order to try them. An
    /// enum variant is the string read before that names it (any case,
    /// `-` for `_`), else its name, else its name with `-` for `_`.
    fn spellings(&self, i: usize, d: &Data) -> Vec<Data> {
        let Data::Enum { variant, .. } = d else {
            return vec![d.clone()];
        };
        let norm = |s: &str| s.to_ascii_lowercase().replace('-', "_");
        let want = norm(variant);
        if let Some(t) = self
            .0
            .get(i)
            .and_then(|seen| seen.iter().rev().find(|t| norm(t) == want))
        {
            return vec![Data::Text(t.clone())];
        }
        let mut out = vec![Data::text(&**variant)];
        let hyphens = variant.replace('_', "-");
        if hyphens != **variant {
            out.push(Data::text(hyphens));
        }
        out
    }
}

/// The values written to each field lately, oldest first, until the
/// daemon's PropertiesChanged for the latest comes back: a signal for an
/// earlier write that arrives after a later write was reported (a slider
/// dragged, a quick double click) is that write's late echo, not news,
/// and must not show the old value until the latest echo arrives.
struct Echoes(Vec<Vec<(Data, std::time::Instant)>>);

/// How long a written value waits for its echo (a daemon that does not
/// signal a change it was asked for leaves nothing behind for long).
const ECHO_WAIT: Duration = Duration::from_secs(2);

/// How many writes to one field wait for their echoes.
const ECHO_MAX: usize = 8;

impl Echoes {
    fn new(fields: usize) -> Echoes {
        Echoes(vec![Vec::new(); fields])
    }

    /// `d` was written to field `i` (as the daemon will signal it).
    fn wrote(&mut self, i: usize, d: Data) {
        if let Some(ring) = self.0.get_mut(i) {
            if ring.len() == ECHO_MAX {
                ring.remove(0);
            }
            ring.push((d, std::time::Instant::now()));
        }
    }

    /// The daemon signalled `d` for field `i`: whether to show it. Echoes
    /// come back in the order of their writes, so `d` is the echo of the
    /// oldest pending write of that value: if a later write is pending,
    /// it is not shown (the writes up to it are settled); the latest's
    /// echo, or anything else, is.
    fn shows(&mut self, i: usize, d: &Data) -> bool {
        let Some(ring) = self.0.get_mut(i) else {
            return true;
        };
        ring.retain(|(_, at)| at.elapsed() < ECHO_WAIT);
        match ring.iter().position(|(w, _)| w == d) {
            Some(p) if p + 1 < ring.len() => {
                ring.drain(..=p);
                false
            }
            _ => {
                ring.clear();
                true
            }
        }
    }
}

async fn run_dbus(
    cx: &mut Cx<Custom>,
    spec: &Spec,
    system: bool,
    name: &str,
    path: &str,
) -> Result<(), ServiceError> {
    // (dbus-action-run) A run starts from the service's last state, and
    // the calls a run that ended had in flight ended with it (its tasks
    // were dropped): their answers are lost, so no action runs now, and
    // one that was waiting says why it never heard back.
    if !cx.update(|s| lose_calls(s, name)) {
        return Ok(());
    }
    let conn = if system {
        cx.system().await
    } else {
        cx.session().await
    };
    let conn = match conn {
        Ok(c) => c,
        Err(e) => {
            return dbus::idle_without_bus(cx, if system { "system" } else { "session" }, e).await;
        }
    };
    let mut daemon = Daemon::new(&conn, name).await?;
    daemon
        .subscribe(
            "props",
            zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(dbus::PROPERTIES)?
                .member("PropertiesChanged")?
                .path(path.to_string())?
                .build(),
        )
        .await?;
    // The strings each field's property has held: an enum variant is
    // written as the one it was read from (`power_saver` as
    // `power-saver`).
    let mut seen = Seen::new(spec.fields.len());
    let mut echoes = Echoes::new(spec.fields.len());
    // (M6) The actions' method calls in flight, each a task, answering
    // with its action's index and when it was made.
    let mut acting: tokio::task::JoinSet<Answer> = tokio::task::JoinSet::new();
    // (dbus-action-run) When each action's calls in flight were made.
    let mut flying: Vec<Vec<i64>> = vec![Vec::new(); spec.actions.len()];
    loop {
        // (Re)read everything from the current owner.
        let mut bound: Bound = vec![None; spec.fields.len()];
        let mut calls: Calls = vec![None; spec.actions.len()];
        let mut state = cx.state().clone();
        for v in &mut state.values {
            v.value = Data::Null;
        }
        if daemon.owner().is_some() {
            let (props, methods) = dbus::timed_for(dbus::READ_TIMEOUT, async {
                strand_introspect::members_on(&conn, name, path)
                    .await
                    .map_err(zbus::Error::Failure)
            })
            .await
            .map_err(|e| ServiceError(format!("{name} did not answer: {e}")))?;
            bound = bind(spec, name, &props);
            calls = bind_methods(spec, name, &methods);
            let mut ifaces: Vec<&String> = bound.iter().flatten().map(|(i, _, _)| i).collect();
            ifaces.sort();
            ifaces.dedup();
            for iface in ifaces {
                let all = dbus::get_all(&conn, name, path, iface)
                    .await
                    .map_err(|e| ServiceError(format!("{name} did not answer: {e}")))?;
                for (i, b) in bound.iter().enumerate() {
                    if let Some((bi, prop, _)) = b
                        && bi == iface
                        && let Some(v) = all.get(prop)
                    {
                        state.set(i, seen.note(i, dbus_data(v)));
                    }
                }
            }
        }
        if !cx.update(|s| *s = state) {
            return Ok(());
        }
        // The first read is complete (the first frame need not wait);
        // (service-ready) its values hold only while the daemon is there
        // to answer: with no owner, `ready` stays false until one comes.
        cx.ready();
        if daemon.owner().is_none() {
            cx.unready();
        }
        loop {
            cx.room().await;
            tokio::select! {
                ev = daemon.next() => match ev {
                    None => return Err(ServiceError("the bus connection ended".into())),
                    Some(DaemonEvent::Owner) => {
                        // Not ready until the new owner (if any) is read;
                        // the values it clears are boot values again.
                        cx.unready();
                        break;
                    }
                    Some(DaemonEvent::Signal(m)) => {
                        let Some(c) = dbus::properties_changed(&m) else { continue };
                        if c.path != path {
                            continue;
                        }
                        let iface = c.iface.clone();
                        let mut props = dbus::Props::new();
                        dbus::apply_changed(&conn, name, &mut props, c).await;
                        let mut state = cx.state().clone();
                        let mut any = false;
                        for (i, b) in bound.iter().enumerate() {
                            if let Some((bi, prop, _)) = b
                                && *bi == iface
                                && let Some(v) = props.get(prop)
                            {
                                let d = dbus_data(v);
                                if !echoes.shows(i, &d) {
                                    continue;
                                }
                                state.set(i, seen.note(i, d));
                                any = true;
                            }
                        }
                        if any && !cx.update(|s| *s = state) {
                            return Ok(());
                        }
                    }
                },
                Some(done) = acting.join_next(), if !acting.is_empty() => {
                    let Ok(done) = done else { continue };
                    if let Err(e) = &done.result {
                        log::warn!("{}: {name} refused `{}`: {e}", done.label, done.method);
                    }
                    // (dbus-action-run) Its run: one call fewer in flight,
                    // and why it failed, or no failure.
                    if let Some(f) = flying.get_mut(done.index)
                        && let Some(at) = f.iter().position(|t| *t == done.made)
                    {
                        f.remove(at);
                    }
                    let left = flying.get(done.index).cloned().unwrap_or_default();
                    let error = done.result.err();
                    if !cx.update(|s| {
                        let r = s.run_mut(done.index);
                        r.running = left.len() as i64;
                        r.started = left.iter().min().copied();
                        r.error = error;
                    }) {
                        return Ok(());
                    }
                }
                m = cx.recv() => match m {
                    None => return Ok(()),
                    // (M6) `ppd.hold("performance")`: the method, its
                    // arguments as it takes them; a refusal is logged,
                    // and (dbus-action-run) is the action's `.error`.
                    Some(Msg::Action(a)) => {
                        let label = spec.actions.get(a.index).map_or("?", |x| x.name.as_str());
                        let refused = match calls.get(a.index).cloned().flatten() {
                            Some(call) => {
                                let args = a.args.iter().map(|d| seen.arg_spellings(d)).collect();
                                let made = unix_now();
                                let label = format!("{}.{label}", spec.name);
                                let (index, method) = (a.index, call.1.clone());
                                let go = call_method(conn.clone(), name.to_string(), path.to_string(), call, args);
                                acting.spawn(async move {
                                    let result = go.await;
                                    Answer { index, made, label, method, result }
                                });
                                if let Some(f) = flying.get_mut(a.index) {
                                    f.push(made);
                                }
                                None
                            }
                            // The daemon is not on the bus, or its object
                            // has no such method.
                            None if daemon.owner().is_none() => Some(format!("`{name}` is not running")),
                            None => {
                                let method = spec.actions.get(a.index).map_or("?", |x| x.method.as_str());
                                Some(format!("`{name}` has no method `{method}`"))
                            }
                        };
                        if let Some(why) = &refused {
                            log::warn!("{}.{label}: {why}", spec.name);
                        }
                        // A new call clears the last one's failure.
                        let left = flying.get(a.index).cloned().unwrap_or_default();
                        if !cx.update(|s| {
                            let r = s.run_mut(a.index);
                            r.running = left.len() as i64;
                            r.started = left.iter().min().copied();
                            r.error = refused;
                        }) {
                            return Ok(());
                        }
                    }
                    Some(Msg::Write(w)) => {
                        let i = w.key.as_ref().and_then(|k| match k { Data::Int(n) => usize::try_from(*n).ok(), _ => None });
                        let target = i.and_then(|i| bound.get(i).cloned().flatten().map(|b| (i, b)));
                        let writable = i.and_then(|i| spec.fields.get(i)).is_some_and(|f| f.rw);
                        let Some((i, (iface, prop, sig))) = target.filter(|_| writable) else {
                            if !refuse(cx, &w) {
                                return Ok(());
                            }
                            continue;
                        };
                        let value = match &w.field_value {
                            Data::Record { .. } => w.field_value.field("value").cloned().unwrap_or(Data::Null),
                            _ => w.value.clone(),
                        };
                        // Each way to spell it, until one is taken.
                        let mut set = Err(String::new());
                        for value in seen.spellings(i, &value) {
                            set = match to_dbus(&value, &sig) {
                                Ok(v) => {
                                    // As the daemon will signal it back.
                                    let echo = dbus_data(&v);
                                    dbus::set(&conn, name, path, &iface, &prop, ZValue::from(v)).await.map(|()| (value, echo)).map_err(|e| e.to_string())
                                }
                                Err(e) => Err(e),
                            };
                            if set.is_ok() {
                                break;
                            }
                        }
                        // What the property holds now: the written value,
                        // or (refused) a fresh read.
                        let now = match set {
                            Ok((value, echo)) => {
                                echoes.wrote(i, echo);
                                seen.note(i, value)
                            }
                            Err(e) => {
                                log::warn!("{}.{}: {name} refused the write: {e}", spec.name, spec.fields[i].name);
                                match dbus::timed(dbus::get(&conn, name, path, &iface, &prop)).await {
                                    Ok(v) => seen.note(i, dbus_data(&v)),
                                    Err(_) => cx.state().values.get(i).map(|v| v.value.clone()).unwrap_or_default(),
                                }
                            }
                        };
                        if !cx.report(&w, |s| s.set(i, now)) {
                            return Ok(());
                        }
                    }
                    Some(_) => {}
                },
            }
        }
    }
}

/// How long reading a `from file` (or polled) file may take: a hung
/// network or FUSE mount fails the run instead of holding the services
/// thread.
const READ_WAIT: Duration = Duration::from_secs(5);

/// What reading a file found.
#[derive(Debug, PartialEq)]
enum Got {
    /// It is not there.
    Gone,
    /// The document, and its text as written (trimmed), which a `text`
    /// field may read (proc-format, [`Document::fields`]).
    Doc(Document, Arc<str>),
    /// (doc-formats) More than [`MAX_DOCUMENT`] bytes (its size, as far
    /// as it is known): refused whole, never cut.
    Over(u64),
}

/// Read `path` as a document. Opened without blocking, and only a
/// regular file is read (sysfs and procfs attributes are): a FIFO or a
/// device would block the reader.
fn read_doc(path: &Path) -> Result<Got, String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let f = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Got::Gone),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let (executable, size) = match f.metadata() {
        Ok(m) if m.is_file() => {
            use std::os::unix::fs::PermissionsExt;
            (m.permissions().mode() & 0o111 != 0, m.len())
        }
        Ok(_) => return Err(format!("{}: not a regular file", path.display())),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let mut buf = Vec::new();
    f.take(MAX_DOCUMENT as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if buf.len() > MAX_DOCUMENT {
        return Ok(Got::Over(size.max(buf.len() as u64)));
    }
    // `from poll "/usr/local/bin/gpu-temp" every 5s` reads a path as a
    // file; a program there was meant to run: say so rather than parse
    // its bytes.
    if executable && (buf.starts_with(b"\x7fELF") || buf.starts_with(b"#!")) {
        return Err(format!(
            "{0} is a program, not a document: a path is read as a file; to run it, \
             write the command as a list (`[\"{0}\"]`) and `permit exec`",
            path.display()
        ));
    }
    Ok(parsed(&decode_document(&buf)))
}

/// `text` as a document, with its text as written.
fn parsed(text: &str) -> Got {
    let written = text.strip_prefix('\u{feff}').unwrap_or(text).trim();
    Got::Doc(Document::parse(text), written.into())
}

/// (doc-formats) Log once that the service `name`'s file is too large,
/// when its size differs from what `last` said; a read document clears
/// it.
fn note_over(name: &str, path: &Path, got: &Got, last: &mut Option<u64>) {
    let over = match got {
        Got::Over(n) => Some(*n),
        _ => None,
    };
    if let Some(n) = over
        && over != *last
    {
        log::warn!(
            "`{name}`: {} is {n} bytes, more than the {} MiB a document may be; \
             its last value is kept",
            path.display(),
            MAX_DOCUMENT >> 20
        );
    }
    *last = over;
}

/// [`read_doc`] off the services thread, at most [`READ_WAIT`].
async fn read_doc_bounded(path: &Path) -> Result<Got, ServiceError> {
    let p = path.to_path_buf();
    match tokio::time::timeout(READ_WAIT, tokio::task::spawn_blocking(move || read_doc(&p))).await {
        Ok(Ok(r)) => r.map_err(ServiceError),
        Ok(Err(e)) => Err(ServiceError(format!("{}: {e}", path.display()))),
        Err(_) => Err(ServiceError(format!(
            "{}: not read within {READ_WAIT:?}",
            path.display()
        ))),
    }
}

/// An inotify watch on a file's directory (its replacement, creation and
/// removal) and on the file itself (writes in place, sysfs
/// notifications). While the directory does not exist (a cache directory
/// an app makes on its first run), its nearest existing ancestor is
/// watched for the next directory toward it instead, and the watch
/// descends as they appear; a directory removed later is followed the
/// same way.
struct FileWatch {
    fd: tokio::io::unix::AsyncFd<std::os::fd::OwnedFd>,
    path: PathBuf,
    /// The watched directory's watch: the file's directory, or (while
    /// that is missing) its nearest existing ancestor.
    dir_wd: i32,
    /// The name that matters in it: the file's, or the next directory
    /// toward it.
    name: Vec<u8>,
    /// The watched directory is the file's own.
    complete: bool,
    /// The file's own inode watch (`-1` while there is none): only
    /// events of this watch and of `dir_wd` count; a watch removed or
    /// replaced (its `IN_IGNORED` included) is not news.
    file_wd: i32,
    /// The watched directory's ancestors, watched for their own move or
    /// removal only: `mv a a.old` for the file `a/b/f.json` moves the
    /// watched `a/b` along without an event of its own, and the watch
    /// would follow `a.old/b` for ever.
    ancestors: Vec<i32>,
    /// (services-round) The path is a directory whose entries matter
    /// ([`watch_dir`]), not a file whose contents do.
    dir: bool,
}

/// The directory a file's path names (`.` for a bare name).
fn dir_of(path: &Path) -> &Path {
    path.parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn watch_file(path: &Path) -> std::io::Result<FileWatch> {
    watch_path(path, false)
}

/// (services-round) A [`FileWatch`] on a directory: its own watch hears
/// every entry added, removed, renamed or rewritten.
fn watch_dir(path: &Path) -> std::io::Result<FileWatch> {
    watch_path(path, true)
}

fn watch_path(path: &Path, dir: bool) -> std::io::Result<FileWatch> {
    use rustix::fs::inotify;
    let fd = inotify::init(inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK)?;
    let mut w = FileWatch {
        fd: tokio::io::unix::AsyncFd::new(fd)?,
        path: path.to_path_buf(),
        dir_wd: -1,
        name: Vec::new(),
        complete: false,
        file_wd: -1,
        ancestors: Vec::new(),
        dir,
    };
    w.arm()?;
    Ok(w)
}

impl FileWatch {
    /// Watch the deepest existing directory on the way to the file (its
    /// own, once it exists), and the file itself when that is reached.
    fn arm(&mut self) -> std::io::Result<()> {
        // Watches this turn may leave behind: let go at the end, on every
        // way out, unless they are kept (the same inode answers the same
        // wd, so a directory watched before as the way down may be an
        // ancestor now, and the other way round).
        let mut stale = std::mem::take(&mut self.ancestors);
        let placed = self.place(&mut stale);
        if let Ok(watched) = &placed {
            self.watch_ancestors(watched);
        }
        for wd in stale {
            if wd != self.dir_wd && !self.ancestors.contains(&wd) {
                let _ = rustix::fs::inotify::remove_watch(self.fd.get_ref(), wd);
            }
        }
        placed.map(|_| ())
    }

    /// Places the directory watch of [`FileWatch::arm`]: the directory
    /// watched, or the error that ends the watch. A directory removed
    /// between its check and its watch (`ENOENT`, `ENOTDIR`) is climbed
    /// past on the next turn.
    fn place(&mut self, stale: &mut Vec<i32>) -> std::io::Result<PathBuf> {
        use rustix::fs::inotify::{self, WatchFlags};
        use std::os::unix::ffi::OsStrExt;
        let own = dir_of(&self.path).to_path_buf();
        let mut watched = None;
        // A directory created (or removed) while the watch was being
        // placed is descended into (climbed past) at once, bounded by
        // the path's depth.
        for _ in 0..=self.path.components().count() {
            let mut dir = own.as_path();
            let mut name = self
                .path
                .file_name()
                .map(|n| n.as_bytes().to_vec())
                .unwrap_or_default();
            while !dir.is_dir() {
                name = dir
                    .file_name()
                    .map(|n| n.as_bytes().to_vec())
                    .unwrap_or_default();
                dir = match dir.parent().filter(|d| !d.as_os_str().is_empty()) {
                    Some(d) => d,
                    None => Path::new("."),
                };
                if dir == Path::new(".") && !dir.is_dir() {
                    return Err(std::io::Error::other("no directory on the way exists"));
                }
            }
            let complete = dir == own.as_path();
            // The directory already watched keeps its watch (`add_watch`
            // answers the same wd for the same inode): removing and
            // re-adding it would queue an `IN_IGNORED` per turn.
            #[cfg(test)]
            tests::before_watch(dir);
            let wd = match inotify::add_watch(
                self.fd.get_ref(),
                dir,
                WatchFlags::CLOSE_WRITE
                    | WatchFlags::MOVED_TO
                    | WatchFlags::MOVED_FROM
                    | WatchFlags::CREATE
                    | WatchFlags::DELETE
                    | WatchFlags::DELETE_SELF
                    | WatchFlags::MOVE_SELF,
            ) {
                Ok(wd) => wd,
                // Removed since its check: climb again.
                Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR) => continue,
                Err(e) => return Err(e.into()),
            };
            if self.dir_wd >= 0 && self.dir_wd != wd {
                stale.push(self.dir_wd);
            }
            self.dir_wd = wd;
            self.name = name;
            self.complete = complete;
            watched = Some(dir.to_path_buf());
            if complete {
                self.watch_inode();
                break;
            }
            if self.file_wd >= 0 {
                // Its directory went: the file is waited for again.
                let _ = inotify::remove_watch(self.fd.get_ref(), self.file_wd);
                self.file_wd = -1;
            }
            let next = dir.join(std::ffi::OsStr::from_bytes(&self.name));
            if !next.is_dir() {
                break;
            }
        }
        watched.ok_or_else(|| std::io::Error::other("the directories kept going while watched"))
    }

    /// Watch each ancestor of the watched directory for its own move or
    /// removal (one that cannot be watched, unreadable, is skipped).
    fn watch_ancestors(&mut self, dir: &Path) {
        use rustix::fs::inotify::{self, WatchFlags};
        self.ancestors.clear();
        for a in dir.ancestors().skip(1) {
            if a.as_os_str().is_empty() {
                break;
            }
            if let Ok(wd) = inotify::add_watch(
                self.fd.get_ref(),
                a,
                WatchFlags::MOVE_SELF | WatchFlags::DELETE_SELF | WatchFlags::ONLYDIR,
            ) && wd != self.dir_wd
            {
                self.ancestors.push(wd);
            }
        }
    }

    /// Watch the file now at the path (again after it was replaced or
    /// created; the same inode keeps its watch).
    fn watch_inode(&mut self) {
        use rustix::fs::inotify::{self, WatchFlags};
        let flags = if self.dir {
            // A directory's entries: what changes its listing.
            WatchFlags::CREATE
                | WatchFlags::DELETE
                | WatchFlags::MOVED_FROM
                | WatchFlags::MOVED_TO
                | WatchFlags::CLOSE_WRITE
                | WatchFlags::ATTRIB
                | WatchFlags::ONLYDIR
        } else {
            WatchFlags::MODIFY | WatchFlags::CLOSE_WRITE
        };
        let wd = inotify::add_watch(self.fd.get_ref(), &self.path, flags).unwrap_or(-1);
        if self.file_wd >= 0 && self.file_wd != wd {
            // The inode replaced (moved away, still linked) is let go.
            let _ = inotify::remove_watch(self.fd.get_ref(), self.file_wd);
        }
        self.file_wd = wd;
    }

    /// Reads every queued event: `Some(true)` when one concerns the file
    /// (not another file of its directory) or the way to it changed (a
    /// directory toward it appeared, its directory went), `None` when the
    /// watch failed.
    fn drain(&mut self) -> Option<bool> {
        let mut buf = [0u8; 4096];
        let mut any = false;
        let mut rearm = false;
        loop {
            match rustix::io::read(self.fd.get_ref(), &mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let seen = &buf[..n];
                    if self.ancestors.iter().any(|&a| dir_gone(seen, a)) {
                        // A directory on the way moved or went: the
                        // watched one may be elsewhere now.
                        rearm = true;
                    }
                    if dir_gone(seen, self.dir_wd) {
                        // Its watch ended with it (a directory moved away
                        // keeps one: let it go).
                        let _ = rustix::fs::inotify::remove_watch(self.fd.get_ref(), self.dir_wd);
                        self.dir_wd = -1;
                        rearm = true;
                    } else if concerns(seen, self.dir_wd, self.file_wd, &self.name) {
                        if self.complete {
                            any = true;
                        } else {
                            rearm = true;
                        }
                    }
                }
                Err(rustix::io::Errno::AGAIN) => break,
                Err(rustix::io::Errno::INTR) => {}
                Err(_) => return None,
            }
        }
        if rearm {
            // The file may have appeared with its directory: read it.
            self.arm().ok()?;
            return Some(true);
        }
        if any {
            self.watch_inode();
        }
        Some(any)
    }
}

/// Whether raw inotify events `buf` say the directory watched as
/// `dir_wd` itself went (removed or moved; its watch ended).
fn dir_gone(buf: &[u8], dir_wd: i32) -> bool {
    const HEADER: usize = 16;
    const GONE: u32 = 0x400 | 0x800 | 0x8000; // DELETE_SELF, MOVE_SELF, IGNORED
    let mut at = 0;
    while at + HEADER <= buf.len() {
        let word = |i: usize| {
            let b = &buf[at + i..at + i + 4];
            [b[0], b[1], b[2], b[3]]
        };
        let wd = i32::from_ne_bytes(word(0));
        let mask = u32::from_ne_bytes(word(4));
        let len = u32::from_ne_bytes(word(12)) as usize;
        if wd == dir_wd && mask & GONE != 0 {
            return true;
        }
        at = (at + HEADER).saturating_add(len).min(buf.len());
    }
    false
}

/// Whether raw inotify events `buf` concern the file `name` of the
/// directory watched as `dir_wd`: any event of the file's own watch
/// `file_wd`, a directory event naming it, or a queue overflow (anything
/// may have changed). Events of other watches (the `IN_IGNORED` of one
/// just removed or replaced) do not.
fn concerns(buf: &[u8], dir_wd: i32, file_wd: i32, name: &[u8]) -> bool {
    const HEADER: usize = 16;
    const Q_OVERFLOW: u32 = 0x4000;
    let mut at = 0;
    while at + HEADER <= buf.len() {
        let word = |i: usize| {
            let b = &buf[at + i..at + i + 4];
            [b[0], b[1], b[2], b[3]]
        };
        let wd = i32::from_ne_bytes(word(0));
        let mask = u32::from_ne_bytes(word(4));
        let len = u32::from_ne_bytes(word(12)) as usize;
        let end = (at + HEADER).saturating_add(len).min(buf.len());
        let raw = &buf[at + HEADER..end];
        let named = &raw[..raw.iter().position(|&b| b == 0).unwrap_or(raw.len())];
        if mask & Q_OVERFLOW != 0
            || (file_wd >= 0 && wd == file_wd)
            || (wd == dir_wd && named == name)
        {
            return true;
        }
        at = end;
    }
    false
}

async fn run_file(cx: &mut Cx<Custom>, spec: &Spec, path: &Path) -> Result<(), ServiceError> {
    // Watch first, then read: no change is lost in between.
    let mut watch = watch_file(path)
        .map_err(|e| ServiceError(format!("cannot watch {}: {e}", path.display())))?;
    let mut last: Option<(Document, Arc<str>)> = None;
    let mut not_xml = false;
    let mut over = None;
    let mut first = true;
    loop {
        // Read (first, or after a change to the file itself).
        let mut got = read_doc_bounded(path).await?;
        if !first && matches!(&got, Got::Doc(d, _) if d.is_blank()) {
            // A file emptied by a change is most often a write in
            // progress (`echo 5 > f`, a plain rewrite: truncated, then
            // written), which `MODIFY` shows between the two: read it
            // again once it settles, so a value does not flicker to its
            // default and back (a file left empty is read empty then).
            tokio::time::sleep(FILE_SETTLE).await;
            let _ = watch.drain();
            got = read_doc_bounded(path).await?;
        }
        // (audit-file-torn) A JSON or XML file a change leaves as text or
        // `key=value` lines is most often one written in more than one
        // write (a large document, `curl -o`): read it again as it
        // settles, until it parses as it did or `FILE_TORN_LIMIT` has
        // passed, when what it holds is taken (a file that did change
        // kind is read late, never lost).
        let torn_until = std::time::Instant::now() + FILE_TORN_LIMIT;
        while !first && torn(last.as_ref(), &got) && std::time::Instant::now() < torn_until {
            tokio::time::sleep(FILE_SETTLE).await;
            let _ = watch.drain();
            got = read_doc_bounded(path).await?;
        }
        note_over(&spec.name, path, &got, &mut over);
        // Too large: the last value stays (none yet: the defaults).
        let doc = match got {
            Got::Gone => Some(None),
            Got::Doc(d, w) => Some(Some((d, w))),
            Got::Over(_) => None,
        };
        if let Some(doc) = doc
            && (first || doc != last)
        {
            let mut state = cx.state().clone();
            match &doc {
                Some((d, w)) => {
                    note_not_xml(&spec.name, d, &mut not_xml);
                    replace_doc(spec, d, w, &mut state);
                }
                // Gone: every field null until it is back.
                None => state.values.iter_mut().for_each(|v| v.value = Data::Null),
            }
            last = doc;
            if !cx.update(|s| *s = state) {
                return Ok(());
            }
        }
        if first {
            cx.ready();
            first = false;
        }
        // Until something happens to the file.
        loop {
            tokio::select! {
                r = watch.fd.readable() => {
                    let changed = match r {
                        Ok(mut g) => {
                            g.clear_ready();
                            watch.drain()
                        }
                        Err(_) => None,
                    };
                    match changed {
                        None => return Err(ServiceError("the file watch failed".into())),
                        Some(true) => break,
                        // Another file of the directory.
                        Some(false) => {}
                    }
                }
                m = cx.recv() => match m {
                    None => return Ok(()),
                    Some(Msg::Write(w)) => if !refuse(cx, &w) { return Ok(()) },
                    Some(_) => {}
                },
            }
        }
    }
}

/// How long a `from file` service waits before taking a file a change
/// left empty as empty (a truncate-then-write shows empty in between).
pub const FILE_SETTLE: Duration = Duration::from_millis(50);

/// (audit-file-torn) How long a `from file` service reads a JSON or XML
/// file again, every [`FILE_SETTLE`], while a change leaves it parsing as
/// less (text, `key=value` lines): a write in progress.
pub const FILE_TORN_LIMIT: Duration = Duration::from_millis(500);

/// Whether `got` reads as a document torn by a write in progress: the
/// last one read was JSON or XML and this one is not either.
fn torn(last: Option<&(Document, Arc<str>)>, got: &Got) -> bool {
    matches!(last, Some((Document::Json(_) | Document::Xml(..), _)))
        && matches!(
            got,
            Got::Doc(
                Document::Pairs(_) | Document::Text(_) | Document::NotXml { .. },
                _
            )
        )
}

/// (services-round) The most files a `from dir` service lists (the
/// first by name); more are left out, with a warning.
pub const MAX_DIR_FILES: usize = 10_000;

/// (services-round) The files of `dir` as a `from dir` document's
/// `files`: each regular file (a link to one counts; a hidden one,
/// starting with `.`, does not) as a `File` record (`path`, `name`,
/// `modified` to the minute in the local zone, `size` in bytes), by
/// name, the first [`MAX_DIR_FILES`] of them. The names are read and
/// sorted first, and only those listed are looked at (`stat`), so a huge
/// directory costs its names, not a `stat` of every entry. `None` while
/// the directory does not exist.
pub fn list_dir(dir: &Path) -> std::io::Result<Option<Vec<Data>>> {
    use std::os::unix::ffi::OsStrExt;
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut names: Vec<std::ffi::OsString> = entries
        .filter_map(Result::ok)
        .map(|e| e.file_name())
        .filter(|n| n.as_bytes().first() != Some(&b'.'))
        .collect();
    names.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    let mut files: Vec<Data> = Vec::new();
    let mut rest = names.into_iter();
    for name in rest.by_ref() {
        let path = dir.join(&name);
        // Followed: a link to a file is a file.
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta
            .modified()
            .ok()
            .map(|t| chrono::DateTime::<chrono::Local>::from(t).naive_local())
            .map(crate::notifications::Date::at)
            .unwrap_or_default();
        files.push(Data::Record {
            ty: "File".into(),
            fields: vec![
                ("path".into(), Data::text(path.to_string_lossy())),
                ("name".into(), Data::text(name.to_string_lossy())),
                ("modified".into(), crate::ToData::to_data(&modified)),
                (
                    "size".into(),
                    Data::Int(i64::try_from(meta.len()).unwrap_or(i64::MAX)),
                ),
            ],
        });
        if files.len() == MAX_DIR_FILES {
            break;
        }
    }
    if rest.next().is_some() {
        log::warn!(
            "{}: {MAX_DIR_FILES} files listed; the entries after them by name are not",
            dir.display()
        );
    }
    Ok(Some(files))
}

/// The document of a directory: `{"files": [...]}`, or none while it
/// does not exist.
fn dir_doc(files: Option<Vec<Data>>) -> Option<Data> {
    files.map(|f| Data::Record {
        ty: "".into(),
        fields: vec![("files".into(), Data::List(f))],
    })
}

/// (services-round) `from dir`: the directory's files now and after
/// every change to its entries.
async fn run_dir(cx: &mut Cx<Custom>, spec: &Spec, path: &Path) -> Result<(), ServiceError> {
    // Watch first, then list: no change is lost in between.
    let mut watch = watch_dir(path)
        .map_err(|e| ServiceError(format!("cannot watch {}: {e}", path.display())))?;
    let mut last: Option<Option<Data>> = None;
    loop {
        let p = path.to_path_buf();
        let listed_at = tokio::time::Instant::now();
        // One listing at a time: one slower than READ_WAIT (a huge
        // directory on a slow disk) is waited for, not started again.
        let mut listing = tokio::task::spawn_blocking(move || list_dir(&p));
        let mut slow = false;
        let listed = loop {
            tokio::select! {
                r = &mut listing => break r,
                _ = tokio::time::sleep(READ_WAIT), if !slow => {
                    slow = true;
                    log::warn!("{}: not listed within {READ_WAIT:?}; still listing", path.display());
                }
                m = cx.recv() => match m {
                    None => return Ok(()),
                    Some(Msg::Write(w)) => if !refuse(cx, &w) { return Ok(()) },
                    Some(_) => {}
                },
            }
        };
        let listed = match listed {
            Ok(Ok(files)) => files,
            Ok(Err(e)) => return Err(ServiceError(format!("{}: {e}", path.display()))),
            Err(e) => return Err(ServiceError(format!("{}: {e}", path.display()))),
        };
        let doc = dir_doc(listed);
        let first = last.is_none();
        if last.as_ref() != Some(&doc) {
            let mut state = cx.state().clone();
            for (i, f) in spec.fields.iter().enumerate() {
                let v = match (&doc, f.key.as_slice()) {
                    (Some(d), [k]) => d.field(k).cloned().unwrap_or(Data::Null),
                    _ => Data::Null,
                };
                state.set(i, v);
            }
            last = Some(doc);
            if !cx.update(|s| *s = state) {
                return Ok(());
            }
        }
        if first {
            cx.ready();
        }
        // Until something happens to the directory.
        loop {
            tokio::select! {
                r = watch.fd.readable() => {
                    let changed = match r {
                        Ok(mut g) => {
                            g.clear_ready();
                            watch.drain()
                        }
                        Err(_) => None,
                    };
                    match changed {
                        None => return Err(ServiceError("the directory watch failed".into())),
                        Some(true) => break,
                        Some(false) => {}
                    }
                }
                m = cx.recv() => match m {
                    None => return Ok(()),
                    Some(Msg::Write(w)) => if !refuse(cx, &w) { return Ok(()) },
                    Some(_) => {}
                },
            }
        }
        // A burst (a copy of many files) is listed once, and a directory
        // that keeps changing (a download, a cache) at most every
        // DIR_RELIST.
        tokio::time::sleep(DIR_SETTLE).await;
        tokio::time::sleep_until(listed_at + DIR_RELIST).await;
        let _ = watch.drain();
    }
}

/// (services-round) How long a `from dir` service waits after a change
/// before listing again, so a burst of changes is listed once.
pub const DIR_SETTLE: Duration = Duration::from_millis(50);

/// (services-round) The shortest time between the starts of two
/// listings of one `from dir` directory: one that keeps changing is
/// listed (and its list sent) at most this often.
pub const DIR_RELIST: Duration = Duration::from_millis(500);

/// How long a stopped command's process group has to end after
/// `SIGTERM` before it is sent `SIGKILL`.
pub const KILL_GRACE: Duration = Duration::from_millis(500);

/// A command running in a process group of its own: dropped (the
/// service stopped or restarted, a poll timed out or finished), the
/// whole group is ended, so nothing it started outlives it.
struct Proc {
    child: tokio::process::Child,
    pgid: Option<i32>,
}

impl Proc {
    /// Starts `argv`, its stdout and (proc-streams) its stderr piped.
    fn spawn(
        argv: &[String],
    ) -> Result<
        (
            Proc,
            tokio::process::ChildStdout,
            tokio::process::ChildStderr,
        ),
        ServiceError,
    > {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| ServiceError("no command".into()))?;
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .kill_on_drop(false);
        // (M5) Never strand's own inherited activation token, nor the
        // variables that address this shell (`child_env`).
        crate::child::child_env(cmd.as_std_mut(), None);
        // Its own group keeps it from the terminal's signals, and a crash
        // or SIGKILL of strand skips `Drop`: the kernel sends it SIGTERM
        // when the thread that started it ends (the shared services
        // thread lives as long as the process). A parent already gone
        // before the setting took hold is seen as a new parent.
        let parent = std::process::id();
        // SAFETY: only async-signal-safe calls (`prctl`, `getppid`)
        // between fork and exec, as `pre_exec` requires.
        unsafe {
            cmd.pre_exec(move || {
                crate::child::restore_in_child();
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if u32::try_from(libc::getppid()).ok() != Some(parent) {
                    return Err(std::io::Error::other("strand ended"));
                }
                Ok(())
            });
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| ServiceError(format!("could not start `{program}`: {e}")))?;
        let pgid = child.id().and_then(|p| i32::try_from(p).ok());
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let proc = Proc { child, pgid };
        // Without its output, dropping `proc` ends the group.
        let stdout = stdout.ok_or_else(|| ServiceError("no output".into()))?;
        let stderr = stderr.ok_or_else(|| ServiceError("no output".into()))?;
        Ok((proc, stdout, stderr))
    }

    /// How it ended, waiting a moment for it (it closed its output).
    async fn status(&mut self) -> Result<std::process::ExitStatus, String> {
        match tokio::time::timeout(Duration::from_millis(200), self.child.wait()).await {
            Ok(Ok(s)) => Ok(s),
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => Err("its output closed; killed".into()),
        }
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let Some(pgid) = self.pgid.filter(|p| *p > 1) else {
            return;
        };
        // SAFETY: kill(2) on our own child's process group; no memory is
        // involved. ESRCH (the group is gone) is the common answer.
        let alive = unsafe { libc::kill(-pgid, libc::SIGTERM) } == 0;
        if !alive {
            return;
        }
        // (audit-kill-exit) Listed until its `SIGKILL` is sent, so a
        // strand exiting before then sends it ([`end_stopped_groups`]).
        let deadline = std::time::Instant::now() + KILL_GRACE;
        pending_kills().push((pgid, deadline));
        let kill = move || {
            std::thread::sleep(KILL_GRACE);
            // SAFETY: as above.
            unsafe { libc::kill(-pgid, libc::SIGKILL) };
            pending_kills().retain(|&(p, d)| (p, d) != (pgid, deadline));
        };
        if std::thread::Builder::new()
            .name("strand-kill".into())
            .spawn(kill)
            .is_err()
        {
            // SAFETY: as above.
            unsafe { libc::kill(-pgid, libc::SIGKILL) };
            pending_kills().retain(|&(p, d)| (p, d) != (pgid, deadline));
        }
    }
}

/// The groups sent `SIGTERM` whose `SIGKILL` is not sent yet, each with
/// when it is due.
fn pending_kills() -> std::sync::MutexGuard<'static, Vec<(i32, std::time::Instant)>> {
    static PENDING: Mutex<Vec<(i32, std::time::Instant)>> = Mutex::new(Vec::new());
    PENDING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// (audit-kill-exit) Ends the stopped commands' groups still waiting for
/// their `SIGKILL`, at its time, before strand exits (which would take
/// the `strand-kill` threads with it): a group whose every process has
/// ended (a zombie is ended) is left at once, so this waits only for one
/// that ignored `SIGTERM`, [`KILL_GRACE`] at most. Called once the
/// services are stopped.
pub(crate) fn end_stopped_groups() {
    let limit = std::time::Instant::now() + KILL_GRACE;
    loop {
        let now = std::time::Instant::now();
        let mut pending = std::mem::take(&mut *pending_kills());
        if !pending.is_empty() {
            let live = live_groups();
            pending.retain(|&(pgid, due)| {
                if !live.contains(&pgid) {
                    return false;
                }
                if due <= now || limit <= now {
                    // SAFETY: kill(2) on a group a `Proc` started.
                    unsafe { libc::kill(-pgid, libc::SIGKILL) };
                    return false;
                }
                true
            });
        }
        if pending.is_empty() {
            return;
        }
        // Back for the `strand-kill` threads too (it is theirs while
        // listed); they send theirs, these are sent here first.
        pending_kills().extend(pending);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The process groups with a process that has not ended (a zombie has),
/// from `/proc`.
fn live_groups() -> Vec<i32> {
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    dir.filter_map(|e| {
        let e = e.ok()?;
        let name = e.file_name();
        name.to_str()?.parse::<u32>().ok()?;
        let stat = std::fs::read_to_string(e.path().join("stat")).ok()?;
        // `pid (comm) state ppid pgrp …`, `comm` holding any byte.
        let (_, rest) = stat.rsplit_once(')')?;
        let mut f = rest.split_whitespace();
        let state = f.next()?;
        let pgrp = f.nth(1)?.parse::<i32>().ok()?;
        (state != "Z" && state != "X").then_some(pgrp)
    })
    .collect()
}

/// (proc-ok) Whether `status` is a success: an exit with a status `ok`
/// lists (`[0]` unless written); a signal never is.
pub fn status_ok(status: std::process::ExitStatus, ok: &[i32]) -> bool {
    match status.code() {
        Some(c) if ok.is_empty() => c == 0,
        Some(c) => ok.contains(&c),
        None => false,
    }
}

/// (proc-streams) A command's stderr, read as it comes: framed, each
/// line logged at debug and kept for why it failed ([`Tail`]).
struct ErrLines {
    framer: Framer,
    program: String,
}

impl ErrLines {
    fn new(program: &str) -> ErrLines {
        ErrLines {
            framer: Framer::new(),
            program: program.to_string(),
        }
    }

    fn push(&mut self, bytes: &[u8], tail: &mut Tail) {
        let program = &self.program;
        self.framer.push(bytes, &mut |l| {
            let text = l.text();
            if !l.is_blank() {
                log::debug!("`{program}`: {}", text.trim_end());
            }
            tail.push(Stream::Err, &text);
        });
    }

    fn finish(&mut self, tail: &mut Tail) {
        self.framer
            .finish(&mut |l| tail.push(Stream::Err, &l.text()));
    }
}

/// How often a `from listen` service sends what its command printed, at
/// most: one frame. A command printing faster (`while :; do echo …;
/// done`) has its lines merged, the latest value of each field kept, so
/// the logic thread wakes at most once a frame for it.
pub const LISTEN_FLUSH: Duration = Duration::from_micros(16_667);

/// (proc-lines) How often a command whose stdout is held back (its
/// `line` handlers' backlog) is looked at again.
pub const BACKLOG_TICK: Duration = Duration::from_millis(5);

async fn run_listen(cx: &mut Cx<Custom>, spec: &Spec, argv: &[String]) -> Result<(), ServiceError> {
    use tokio::io::AsyncReadExt;
    let (mut proc, mut stdout, mut stderr) = Proc::spawn(argv)?;
    // (proc-reason) Named past `stdbuf`/`env`, as `permit exec` checks it.
    let program = strand_core::command::program(argv);
    let id = cx.state().spec;
    clear_backlog(id);
    cx.ready();
    // Lines read since the last send, merged; and when the next send may
    // go. A line after a quiet frame is sent at once.
    let mut pending: Option<Custom> = None;
    let mut next_send = tokio::time::Instant::now();
    let mut not_xml = false;
    let mut out = Framer::new();
    let mut err = ErrLines::new(program);
    let mut tail = Tail::new();
    let (mut out_open, mut err_open) = (true, true);
    let mut obuf = vec![0u8; 16 * 1024];
    let mut ebuf = vec![0u8; 4 * 1024];
    // Ended lines read and not yet sent: sent while the handlers'
    // backlog allows, stdout read again only once they all are.
    let mut waiting: VecDeque<proc::Framed> = VecDeque::new();
    loop {
        while !waiting.is_empty() && !backlogged(id) {
            let Some(l) = waiting.pop_front() else { break };
            if l.over {
                log::warn!(
                    "`{}`: a line longer than {MAX_DOCUMENT} bytes was skipped",
                    spec.name
                );
                continue;
            }
            // (proc-output) Its stdout is its data, read for hours: no
            // part of why it ended (only stderr is), so a restart's
            // diagnostic is never the last lines of a journal.
            let text = l.text();
            if text.trim().is_empty() {
                continue;
            }
            let doc = Document::parse(&text);
            note_not_xml(&spec.name, &doc, &mut not_xml);
            let written = text.strip_prefix('\u{feff}').unwrap_or(&text).trim();
            let values = doc.fields(written, &spec.fields);
            // (services-round) The line itself, before any merge.
            if hears_lines(id) {
                let line = values
                    .iter()
                    .map(|v| v.clone().unwrap_or(Data::Null))
                    .collect();
                sent_line(id, text.len());
                if !cx.emit(CustomEvent::Line(Data::List(line))) {
                    return Ok(());
                }
            }
            let mut state = pending.take().unwrap_or_else(|| cx.state().clone());
            for (i, v) in values.into_iter().enumerate() {
                if let Some(v) = v {
                    state.set(i, v);
                }
            }
            pending = Some(state);
        }
        let now = tokio::time::Instant::now();
        if pending.is_some() && now >= next_send {
            next_send = now + LISTEN_FLUSH;
            if let Some(state) = pending.take()
                && !cx.update(|s| *s = state)
            {
                return Ok(());
            }
        }
        if !out_open && waiting.is_empty() {
            // Ended: what it printed last is sent first, its last words
            // on stderr read, and the failure retried with backoff (its
            // group ends with `proc`).
            if let Some(state) = pending.take()
                && !cx.update(|s| *s = state)
            {
                return Ok(());
            }
            let grace = tokio::time::Instant::now() + proc::STDERR_GRACE;
            while err_open {
                match tokio::time::timeout_at(grace, stderr.read(&mut ebuf)).await {
                    Ok(Ok(n)) if n > 0 => err.push(&ebuf[..n], &mut tail),
                    _ => err_open = false,
                }
            }
            err.finish(&mut tail);
            let headline = match proc.status().await {
                Ok(s) => format!("`{program}` ended ({s})"),
                Err(e) => format!("`{program}` ended ({e})"),
            };
            return Err(ServiceError(tail.explain(&headline)));
        }
        let held = !waiting.is_empty();
        tokio::select! {
            r = stdout.read(&mut obuf), if out_open && !held => {
                let n = r.map_err(|e| ServiceError(format!("reading `{program}`: {e}")))?;
                if n == 0 {
                    out_open = false;
                    out.finish(&mut |l| waiting.push_back(l));
                } else {
                    out.push(&obuf[..n], &mut |l| waiting.push_back(l));
                }
            },
            r = stderr.read(&mut ebuf), if err_open => match r {
                Ok(n) if n > 0 => err.push(&ebuf[..n], &mut tail),
                _ => {
                    err_open = false;
                    err.finish(&mut tail);
                }
            },
            () = tokio::time::sleep(BACKLOG_TICK), if held => {}
            () = tokio::time::sleep_until(next_send), if pending.is_some() => {
                next_send = tokio::time::Instant::now() + LISTEN_FLUSH;
                if let Some(state) = pending.take()
                    && !cx.update(|s| *s = state)
                {
                    return Ok(());
                }
            }
            m = cx.recv() => match m {
                None => return Ok(()),
                Some(Msg::Write(w)) => if !refuse(cx, &w) { return Ok(()) },
                Some(_) => {}
            },
        }
    }
}

/// Run `argv` once and parse what it printed, framed (`Err`: why it
/// failed, its headline and why after it, for the caller to report
/// under the service's name). At most [`MAX_DOCUMENT`] bytes are read (a
/// command printing more is ended at once, its output ignored); its
/// stderr is read beside it, kept for the reason; (proc-ok) a status
/// `ok` lists is no failure; the command's group ends with it.
/// (build-ready, proc-reason) Why a poll got no document: `headline`,
/// the kind of failure (`` `cmd` failed (exit status: 1) ``, a timeout),
/// and `why`, the headline with the reason from what the command
/// printed. A failing poll is reported again only when its headline
/// changes: a reason that differs each run (curl's "timed out after N
/// milliseconds", a timestamp) is the same failure.
#[derive(Debug)]
struct PollFailed {
    headline: String,
    why: String,
}

impl From<String> for PollFailed {
    fn from(headline: String) -> PollFailed {
        PollFailed {
            why: headline.clone(),
            headline,
        }
    }
}

async fn poll_command(argv: &[String], ok: &[i32]) -> Result<Got, PollFailed> {
    use tokio::io::AsyncReadExt;
    let (mut proc, mut stdout, mut stderr) =
        Proc::spawn(argv).map_err(|e| PollFailed::from(e.0))?;
    // (proc-reason) Named past `stdbuf`/`env`, as `permit exec` checks it.
    let cmd = strand_core::command::program(argv);
    let mut tail = Tail::new();
    let mut err = ErrLines::new(cmd);
    let run = async {
        let mut out = Vec::new();
        let mut obuf = vec![0u8; 16 * 1024];
        let mut ebuf = vec![0u8; 4 * 1024];
        let (mut out_open, mut err_open) = (true, true);
        while out_open {
            tokio::select! {
                r = stdout.read(&mut obuf) => match r {
                    Ok(0) => out_open = false,
                    Ok(n) => {
                        out.extend_from_slice(&obuf[..n]);
                        // More than a document: no wait for it to end (it
                        // would block on its full pipe until the
                        // timeout); its group ends with `proc`.
                        if out.len() > MAX_DOCUMENT {
                            return Err(format!(
                                "`{cmd}` printed more than {MAX_DOCUMENT} bytes; ignored and ended"
                            )
                            .into());
                        }
                    }
                    Err(e) => return Err(format!("reading `{cmd}`: {e}").into()),
                },
                r = stderr.read(&mut ebuf), if err_open => match r {
                    Ok(n) if n > 0 => err.push(&ebuf[..n], &mut tail),
                    _ => err_open = false,
                },
            }
        }
        let status = loop {
            tokio::select! {
                s = proc.child.wait() => break s.map_err(|e| format!("waiting for `{cmd}`: {e}"))?,
                r = stderr.read(&mut ebuf), if err_open => match r {
                    Ok(n) if n > 0 => err.push(&ebuf[..n], &mut tail),
                    _ => err_open = false,
                },
            }
        };
        // Its last words, for at most the grace: a child it left behind
        // may hold the pipe.
        let grace = tokio::time::Instant::now() + proc::STDERR_GRACE;
        while err_open {
            match tokio::time::timeout_at(grace, stderr.read(&mut ebuf)).await {
                Ok(Ok(n)) if n > 0 => err.push(&ebuf[..n], &mut tail),
                _ => err_open = false,
            }
        }
        err.finish(&mut tail);
        let framed = Framer::whole(&out);
        if !status_ok(status, ok) {
            for l in String::from_utf8_lossy(&framed).lines() {
                tail.push(Stream::Out, l);
            }
            let headline = format!("`{cmd}` failed ({status})");
            return Err(PollFailed {
                why: tail.explain(&headline),
                headline,
            });
        }
        let doc = decode_document(&framed);
        // (call-code) A listed status other than 0 that printed nothing
        // but stderr is no answer, as a call's is not.
        if !status.success() && doc.trim().is_empty() && tail.reason().is_some() {
            let headline = format!("`{cmd}` failed ({status})");
            return Err(PollFailed {
                why: tail.explain(&headline),
                headline,
            });
        }
        if !status.success()
            && let Some(why) = tail.reason()
        {
            log::info!("`{cmd}` ({status}, which it may end with): {why}");
        }
        Ok(parsed(&doc))
    };
    match tokio::time::timeout(POLL_TIMEOUT, run).await {
        Ok(d) => d,
        Err(_) => Err(PollFailed::from(format!(
            "`{cmd}` took more than {POLL_TIMEOUT:?}; killed"
        ))),
    }
}

async fn run_poll(
    cx: &mut Cx<Custom>,
    spec: &Spec,
    target: &PollTarget,
    every: Duration,
    ok: &[i32],
) -> Result<(), ServiceError> {
    let every = match target {
        PollTarget::Command(_) => every.max(MIN_COMMAND_POLL),
        PollTarget::File(_) => every,
    };
    // Ready with the first poll's value, or at once when nothing shows
    // it yet.
    let mut first = true;
    // When the last poll began: shown again sooner than `every` after it
    // (a hover popup flickering), the next poll still waits for `every`.
    let mut last: Option<tokio::time::Instant> = None;
    let mut not_xml = false;
    let mut over = None;
    // Whether the values are a document's, which a file gone clears.
    let mut held = false;
    // (build-ready) The failure last reported, until a poll answers: a
    // command failing the same way every poll is reported once. (proc-
    // reason) The same way is the same headline: what it printed may
    // differ each run (a timeout's milliseconds, a timestamp).
    let mut failing: Option<String> = None;
    // Whether the first frame's hold was ended by a failed first poll.
    let mut hold_ended = false;
    loop {
        // (build-ready review) Not after a failed first poll ended the
        // hold: the service is ready only once a poll answers.
        if first && !hold_ended && cx.period(every).is_none() {
            cx.ready();
            first = false;
        }
        // Until the next poll is due: `every` after the last while shown,
        // the kept hidden period while a `graph` keeps history of it and
        // nothing shows it (history), never otherwise. Each message may
        // change which.
        loop {
            let due = cx
                .period(every)
                .map(|p| last.map_or_else(tokio::time::Instant::now, |t| t + p));
            let sleep = async {
                match due {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = sleep => break,
                m = cx.recv() => match m {
                    None => return Ok(()),
                    Some(Msg::Write(w)) => if !refuse(cx, &w) { return Ok(()) },
                    Some(_) => {}
                },
            }
        }
        last = Some(tokio::time::Instant::now());
        // The poll itself answers messages: a stop ends it (and the
        // command's group) at once, writes are refused meanwhile.
        let fetch = async {
            match target {
                PollTarget::Command(argv) => Ok(poll_command(argv, ok).await),
                PollTarget::File(path) => read_doc_bounded(path).await.map(Ok),
            }
        };
        tokio::pin!(fetch);
        let doc = loop {
            tokio::select! {
                d = &mut fetch => break d?,
                m = cx.recv() => match m {
                    None => return Ok(()),
                    Some(Msg::Write(w)) => if !refuse(cx, &w) { return Ok(()) },
                    Some(_) => {}
                },
            }
        };
        // A file too large keeps the last value (as a command's output
        // past the cap does), said once per size.
        if let (PollTarget::File(path), Ok(got)) = (target, &doc) {
            note_over(&spec.name, path, got, &mut over);
        }
        let doc = match doc {
            Ok(d) => {
                // The failure reported no longer holds.
                if failing.take().is_some() && !cx.resolve() {
                    return Ok(());
                }
                d
            }
            // (build-ready) A failed poll keeps the last values. It is
            // a warning under the service's name (the log, `strand
            // watch`), once until a poll answers; a service whose polls
            // have never answered is not `ready` (spec.md 5.6).
            Err(PollFailed { headline, why }) => {
                if failing.as_deref() != Some(headline.as_str()) {
                    if !cx.failing(why) {
                        return Ok(());
                    }
                    failing = Some(headline);
                }
                if first && !hold_ended {
                    // The first frame need not wait for it.
                    cx.ready();
                    cx.unready();
                    hold_ended = true;
                }
                continue;
            }
        };
        match doc {
            Got::Doc(doc, written) => {
                let mut state = cx.state().clone();
                note_not_xml(&spec.name, &doc, &mut not_xml);
                replace_doc(spec, &doc, &written, &mut state);
                held = true;
                if !cx.update(|s| *s = state) {
                    return Ok(());
                }
            }
            // (audit-poll-gone) A file removed after a poll read it:
            // every field null until it is back, as under `from file`
            // (a file never there already reads as the defaults).
            Got::Gone if held => {
                held = false;
                let mut state = cx.state().clone();
                state.values.iter_mut().for_each(|v| v.value = Data::Null);
                if !cx.update(|s| *s = state) {
                    return Ok(());
                }
            }
            Got::Gone | Got::Over(_) => {}
        }
        if first {
            cx.ready();
            first = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(k: &str) -> Vec<String> {
        k.split('.').map(str::to_string).collect()
    }

    #[test]
    fn documents_are_json_lines_or_text() {
        let j = Document::parse(
            r#"{"cpu": {"temp": 41.5, "cores": [1, 2]}, "name": "x", "nested": {"package": 7}}"#,
        );
        assert_eq!(j.get(&key("cpu.temp")), Some(Data::Float(41.5)));
        assert_eq!(j.get(&key("cpu.cores.1")), Some(Data::Int(2)));
        assert_eq!(j.get(&key("name")), Some(Data::text("x")));
        assert_eq!(j.get(&key("package")), Some(Data::Int(7)), "searched below");
        assert_eq!(j.get(&key("missing")), None);
        let n = Document::parse("45000\n");
        assert_eq!(n.get(&key("anything")), Some(Data::Int(45000)));
        let p = Document::parse("NAME=\"Arch Linux\"\nID=arch\n\n");
        assert_eq!(p.get(&key("NAME")), Some(Data::text("Arch Linux")));
        assert_eq!(p.get(&key("id")), Some(Data::text("arch")), "any case");
        let m = Document::parse("MemTotal:       16303392 kB\nMemFree: 1 kB");
        assert_eq!(m.get(&key("MemTotal")), Some(Data::text("16303392 kB")));
        let t = Document::parse("  performance \n");
        assert_eq!(t.get(&key("profile")), Some(Data::text("performance")));
        let words = Document::parse("hello world\nsecond line");
        assert!(matches!(words, Document::Text(_)));
        // (doc-formats) A date or a time printed alone is text, not a
        // pair keyed by its first digits.
        for t in ["2026-11-07T21:05:09+01:00", "12:30", "20261107T195510Z"] {
            assert_eq!(Document::parse(t), Document::Text(t.into()), "{t}");
        }
    }

    fn field(name: &str, text: TextField) -> FieldSpec {
        FieldSpec {
            name: name.into(),
            key: key(name),
            rw: false,
            text,
            lines: Lines::No,
        }
    }

    /// (proc-format) A structured document holding none of the source's
    /// fields is read as written by a required `text` field, every other
    /// field absent; one holding some field's key is data; a `text`
    /// field reads a JSON number, bool or array as written; `null` holds
    /// nothing (spec.md 5.6; the plan's table).
    #[test]
    fn structured_documents_naming_no_field_are_text_as_written() {
        use TextField::{No, Optional, Required};
        let line = [field("line", Required)];
        let read = |text: &str, fs: &[FieldSpec]| read_line(fs, text);
        let t = |s: &str| Some(Data::text(s));
        for l in [
            "[2026-11-08T16:04:17-0700] [ALPM] transaction completed",
            "error: failed to commit transaction (conflicting files)",
            "warning: foo: local (1.0-1) is newer than core (0.9-1)",
            "fatal: not a git repository",
            "curl: (7) Failed to connect to example.com port 443",
            "make: *** [Makefile:3: all] Error 1",
            "remote: Enumerating objects: 5, done.",
            "tail: '/x' has been replaced; following new file",
            "key=value here",
            "http://example.com/x",
            r#"{"other": 1}"#,
            "<span foreground=\"red\">92%</span>",
        ] {
            assert_eq!(read(l, &line), vec![t(l)], "{l}");
        }
        // Scalars and arrays as written, `null` nothing.
        assert_eq!(read("1.10", &line), vec![t("1.10")]);
        assert_eq!(read("true", &line), vec![t("true")]);
        assert_eq!(read("[1, 2]", &line), vec![t("[1, 2]")]);
        assert_eq!(read("null", &line), vec![Some(Data::Null)]);
        assert_eq!(read("1.10", &[field("v", Optional)]), vec![t("1.10")]);
        assert_eq!(
            read("1.10", &[field("v", No)]),
            vec![Some(Data::Float(1.1))],
            "a number field reads the number"
        );
        // `text?` stays null; other fields are absent.
        let opt = [field("line", Optional), field("n", No)];
        assert_eq!(read("error: x", &opt), vec![None, None]);
        let both = [field("line", Required), field("n", No)];
        assert_eq!(read("error: x", &both), vec![t("error: x"), None]);
        // A key the config names makes the line data.
        let named = [field("error", Optional), field("line", Required)];
        assert_eq!(read("error: x", &named), vec![t("x"), None]);
        let ff = [field("frame", No), field("progress", Required)];
        assert_eq!(read("progress=end", &ff), vec![None, t("end")]);
        let jsonl = [field("kind", Required), field("line", Optional)];
        assert_eq!(
            read(r#"{"kind":"out","line":"hi"}"#, &jsonl),
            vec![t("out"), t("hi")]
        );
        // A JSON number, bool or array at a key, read by text, as serde
        // writes it.
        let v = [field("version", Required), field("tags", Optional)];
        assert_eq!(
            read(r#"{"version": 3, "tags": [1, 2]}"#, &v),
            vec![t("3"), t("[1,2]")]
        );
        // A whole poll output: one document.
        let out = [field("out", Required)];
        let doc = Document::parse("error: x\n");
        assert_eq!(doc.fields("error: x", &out), vec![t("error: x")]);
    }

    /// (lines-list) A whole document of text (or pairs naming no field)
    /// read by a list field is its lines, framed as a listen line is,
    /// blank ones dropped; a record list reads each line as a listen
    /// line; JSON, XML and a blank document keep their reading, and so
    /// do the other fields.
    #[test]
    fn a_text_document_read_as_a_list_is_its_lines() {
        let t = |s: &str| Data::text(s);
        assert_eq!(
            lines_data("a\r\nb\n\n \t\n10%\r100%\n", &Lines::Values),
            Data::List(vec![t("a"), t("b"), t("100%")])
        );
        let rec = Lines::Records(vec![
            field("name", TextField::No),
            field("size", TextField::No),
        ]);
        assert_eq!(
            lines_data("{\"name\":\"a\",\"size\":1}\nname=b\n{\"error\":1}\n", &rec),
            Data::List(vec![
                Data::Record {
                    ty: "".into(),
                    fields: vec![("name".into(), t("a")), ("size".into(), Data::Int(1))],
                },
                Data::Record {
                    ty: "".into(),
                    fields: vec![("name".into(), t("b"))],
                },
                t("{\"error\":1}"),
            ])
        );
        let list = |name: &str| FieldSpec {
            lines: Lines::Values,
            ..field(name, TextField::No)
        };
        let fs = [list("names"), field("all", TextField::Required)];
        let by = |d: &str, l: &Lines| Document::parse(d).by_line(d, &fs, l);
        let v = &Lines::Values;
        assert!(by("a\nb", v));
        assert!(!by("a\nb", &Lines::No), "not a list");
        assert!(by("a=1\nb=2", v));
        assert!(!by("names=1\nb=2", v), "a key named");
        assert!(!by("[1, 2]", v));
        assert!(!by("<a>1</a>", v));
        assert!(!by("  \n", v), "blank");
        assert!(by("<6>a\n<6>b", v), "kernel lines are text");
        assert!(!by("<!doctype html>\n<p>x", &rec), "a page is no records");
        // Records: only lines that name a field, or a record with a
        // `text` field; pairs naming the record's fields are one record.
        assert!(by("{\"name\":\"a\"}\n{\"name\":\"b\"}", &rec));
        assert!(by("{\"error\":1}\n{\"name\":\"b\"}", &rec));
        assert!(!by("{\"error\":1}\n{\"error\":2}", &rec));
        assert!(!by("Too Many Requests", &rec), "an error body");
        assert!(!by("linux 6.1-1\nmesa 24.0-1", &rec), "`pacman -Q`");
        assert!(!by("name=a\nsize=3", &rec), "one record of pairs");
        let note = Lines::Records(vec![field("text", TextField::Required)]);
        assert!(by("Too Many Requests\nplain", &note));
        // A JSON string's line is its text, unquoted; other lines as
        // printed.
        assert_eq!(
            lines_data("\"a b\"\n\"c\\\"d\"\n1.10\n\"x\" y\n", &Lines::Values),
            Data::List(vec![t("a b"), t("c\"d"), t("1.10"), t("\"x\" y")])
        );
        let spec = Spec {
            name: "s".into(),
            source: Source::Fed,
            fields: fs.to_vec(),
            actions: Vec::new(),
        };
        let mut state = Custom::seeded(1, 2);
        let doc = Document::parse("a\nb\n");
        replace_doc(&spec, &doc, "a\nb", &mut state);
        assert_eq!(state.values[0].value, Data::List(vec![t("a"), t("b")]));
        assert_eq!(
            state.values[1].value,
            t("a\nb"),
            "a text field reads it whole"
        );
        let doc = Document::parse("[\"x y\", \"z\"]");
        replace_doc(&spec, &doc, "[\"x y\", \"z\"]", &mut state);
        assert_eq!(state.values[0].value, Data::List(vec![t("x y"), t("z")]));
    }

    /// os-release(5) and hostname(5): `#` comment lines are not lines of
    /// the pairs, and a value's quotes go, double (with the shell's
    /// escapes in them) or single. A file of one word and comments is
    /// still text, read whole.
    #[test]
    fn pairs_skip_comments_and_lose_their_quotes() {
        let os = Document::parse(
            "NAME=\"openSUSE Tumbleweed\"\n# VERSION=\"20240101\"\n  # indented\nID='opensuse-tumbleweed'\n\
             PRETTY_NAME=\"Say \\\"hi\\\" for \\$5 \\\\ \\`x\\` \\n\"\nEMPTY=''\nONE='\n",
        );
        let Document::Pairs(p) = &os else {
            panic!("not pairs: {os:?}");
        };
        assert_eq!(p.len(), 5, "{p:?}");
        assert_eq!(
            os.get(&key("NAME")),
            Some(Data::text("openSUSE Tumbleweed"))
        );
        assert_eq!(os.get(&key("VERSION")), None, "a comment");
        assert_eq!(os.get(&key("ID")), Some(Data::text("opensuse-tumbleweed")));
        assert_eq!(
            os.get(&key("PRETTY_NAME")),
            Some(Data::text("Say \"hi\" for $5 \\ `x` \\n")),
            "only the four escapes"
        );
        assert_eq!(os.get(&key("EMPTY")), Some(Data::text("")));
        assert_eq!(
            os.get(&key("ONE")),
            Some(Data::text("'")),
            "one quote stays"
        );
        let host = Document::parse("# set by the installer\nmylaptop\n");
        assert_eq!(
            host,
            Document::Text("# set by the installer\nmylaptop".into())
        );
        assert!(matches!(
            Document::parse("# only\n# comments\n"),
            Document::Text(_)
        ));
    }

    #[test]
    fn dbus_values_convert_both_ways() {
        assert_eq!(dbus_data(&ZValue::U32(5)), Data::Int(5));
        assert_eq!(dbus_data(&ZValue::from("balanced")), Data::text("balanced"));
        assert_eq!(
            dbus_data(&ZValue::new(ZValue::Bool(true))),
            Data::Bool(true),
            "variants unwrapped"
        );
        let v = to_dbus(&Data::text("power-saver"), "s").unwrap();
        assert_eq!(String::try_from(v).unwrap(), "power-saver");
        let v = to_dbus(&Data::Float(3.0), "u").unwrap();
        assert_eq!(u32::try_from(v).unwrap(), 3);
        assert!(to_dbus(&Data::Int(-1), "u").is_err());
        assert!(to_dbus(&Data::text("x"), "a{sv}").is_err());
        let e = Data::Enum {
            ty: "P".into(),
            variant: "performance".into(),
        };
        assert_eq!(
            String::try_from(to_dbus(&e, "s").unwrap()).unwrap(),
            "performance"
        );
    }

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }

    /// Lines that are not UTF-8 are read leniently and reading goes on;
    /// a line longer than a document is skipped up to its newline.
    #[test]
    fn lines_are_lenient_and_bounded() {
        let mut input = b"a=1\na=\xff\r\n".to_vec();
        input.extend(std::iter::repeat_n(b'x', MAX_DOCUMENT + 10));
        input.extend(b"\na=3\nlast");
        let mut framer = Framer::new();
        let mut got = Vec::new();
        for chunk in input.chunks(8192) {
            framer.push(chunk, &mut |l| got.push(l));
        }
        framer.finish(&mut |l| got.push(l));
        let kept: Vec<String> = got.iter().filter(|l| !l.over).map(|l| l.text()).collect();
        assert_eq!(kept, ["a=1", "a=\u{fffd}", "a=3", "last"]);
        assert_eq!(
            got.iter().filter(|l| l.over).count(),
            1,
            "the long line, over"
        );
    }

    /// Two quick writes A then B: A's late echo is not shown (B was
    /// reported already), B's is; then a change from elsewhere is news,
    /// even one back to A.
    #[test]
    fn late_echoes_of_earlier_writes_are_not_shown() {
        let (a, b) = (Data::text("power-saver"), Data::text("performance"));
        let mut e = Echoes::new(2);
        e.wrote(0, a.clone());
        e.wrote(0, b.clone());
        assert!(!e.shows(0, &a), "A's late echo");
        assert!(e.shows(0, &b), "B's echo");
        assert!(e.shows(0, &a), "A from elsewhere, nothing pending");
        // A write whose echo is the latest is shown; another field is
        // untouched.
        e.wrote(0, a.clone());
        assert!(e.shows(1, &b));
        assert!(e.shows(0, &a));
        // An echo that never comes is forgotten.
        e.wrote(0, a.clone());
        e.wrote(0, b.clone());
        for w in &mut e.0[0] {
            w.1 -= ECHO_WAIT;
        }
        assert!(e.shows(0, &a), "no write waits any more");
    }

    /// A value repeated among the pending writes: each echo settles the
    /// oldest equal write, so only the last write's echo shows (a slider
    /// dragged 50, 51, 52, 51, 50 never flickers back).
    #[test]
    fn repeated_values_settle_their_oldest_write() {
        let (a, b) = (Data::text("a"), Data::text("b"));
        let mut e = Echoes::new(1);
        e.wrote(0, a.clone());
        e.wrote(0, b.clone());
        e.wrote(0, a.clone());
        let got: Vec<bool> = [&a, &b, &a].iter().map(|d| e.shows(0, d)).collect();
        assert_eq!(got, [false, false, true]);
        let v: Vec<Data> = [50, 51, 52, 51, 50].into_iter().map(Data::Int).collect();
        for d in &v {
            e.wrote(0, d.clone());
        }
        let got: Vec<bool> = v.iter().map(|d| e.shows(0, d)).collect();
        assert_eq!(got, [false, false, false, false, true]);
    }

    /// A FIFO (or any file that is not regular) is refused at once, not
    /// waited on; a missing file is no document; a program is refused.
    #[test]
    fn only_regular_files_are_read() {
        let dir = std::env::temp_dir().join(format!("strand-custom-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("pipe");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        // On a thread, so that one opening the FIFO fails here and not at the
        // test run's limit: nothing ever writes to it.
        let (tx, rx) = std::sync::mpsc::channel();
        let path = fifo.clone();
        std::thread::spawn(move || tx.send(read_doc(&path)));
        let e = rx
            .recv_timeout(Duration::from_secs(30))
            .expect("the read blocked on the FIFO")
            .unwrap_err();
        assert!(e.contains("not a regular file"), "{e}");
        assert_eq!(read_doc(&dir.join("none")), Ok(Got::Gone));
        // A program (executable, a script or ELF) is not read as a
        // document; an executable data file (a vfat mount) still is.
        {
            use std::os::unix::fs::PermissionsExt;
            let script = dir.join("gpu-temp");
            std::fs::write(&script, "#!/bin/sh\necho 40\n").unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            let e = read_doc(&script).unwrap_err();
            assert!(
                e.contains("is a program") && e.contains("permit exec"),
                "{e}"
            );
            let data = dir.join("data");
            std::fs::write(&data, "temp=40\n").unwrap();
            std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(matches!(read_doc(&data), Ok(Got::Doc(..))));
        }
        std::fs::write(dir.join("doc"), "{\"a\": 1}").unwrap();
        assert!(matches!(read_doc(&dir.join("doc")), Ok(Got::Doc(..))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (doc-formats) A file over [`MAX_DOCUMENT`] is refused whole, its
    /// size said, never read cut short; one of exactly the cap is read.
    #[test]
    fn an_oversized_file_is_refused_not_cut() {
        let dir = std::env::temp_dir().join(format!("strand-custom-over-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Valid JSON either way: cut at the cap, it would read `a` as 1.
        let mut big = b"{\"a\": 1".to_vec();
        big.resize(MAX_DOCUMENT, b' ');
        big.extend_from_slice(b", \"b\": 2}");
        std::fs::write(dir.join("big"), &big).unwrap();
        assert_eq!(read_doc(&dir.join("big")), Ok(Got::Over(big.len() as u64)));
        let mut log = None;
        note_over("s", &dir.join("big"), &Got::Over(5), &mut log);
        assert_eq!(log, Some(5));
        note_over("s", &dir.join("big"), &Got::Gone, &mut log);
        assert_eq!(log, None, "a read clears it, so the next is said again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (doc-formats) The cap is 4 MiB, and a document of exactly that
    /// many bytes reads whole (an XML one too).
    #[test]
    fn a_document_just_under_the_cap_is_read() {
        assert_eq!(MAX_DOCUMENT, 4 * 1024 * 1024);
        let dir = std::env::temp_dir().join(format!("strand-custom-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut json = b"{\"a\": 1".to_vec();
        json.resize(MAX_DOCUMENT - 1, b' ');
        json.push(b'}');
        std::fs::write(dir.join("json"), &json).unwrap();
        let Ok(Got::Doc(d, _)) = read_doc(&dir.join("json")) else {
            panic!("not read")
        };
        assert_eq!(d.get(&key("a")), Some(Data::Int(1)));
        let item = "<item><title>t</title></item>\n";
        let n = (MAX_DOCUMENT - 20) / item.len();
        let xml = format!("<rss>{}</rss>", item.repeat(n));
        assert!(xml.len() <= MAX_DOCUMENT && xml.len() > MAX_DOCUMENT - 100);
        std::fs::write(dir.join("xml"), &xml).unwrap();
        let Ok(Got::Doc(d, _)) = read_doc(&dir.join("xml")) else {
            panic!("not read")
        };
        let Some(Data::List(items)) = d.get(&key("item")) else {
            panic!("no items")
        };
        assert_eq!(items.len(), n);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (doc-formats) Bytes that are not UTF-8 under an XML declaration
    /// naming Latin-1 or windows-1252 are read as windows-1252; without
    /// one they stay lossy UTF-8; UTF-8 is never re-read.
    #[test]
    fn a_latin1_feed_decodes() {
        let feed = b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?>\n<rss><item><title>Caf\xe9 \x93news\x94 \x80 5</title></item></rss>";
        assert_eq!(
            decode_document(feed),
            "<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?>\n<rss><item><title>Café “news” € 5</title></item></rss>"
        );
        let d = Document::parse(&decode_document(feed));
        assert_eq!(
            d.get(&key("item.title")),
            Some(Data::text("Café “news” € 5"))
        );
        for decl in [
            "encoding='windows-1252'",
            "encoding = \"latin1\"",
            "encoding=\"US-ASCII\"",
        ] {
            let doc = format!("  <?xml version=\"1.0\" {decl} ?><a>").into_bytes();
            let mut doc = doc;
            doc.extend_from_slice(b"\xe9</a>");
            assert!(decode_document(&doc).ends_with("<a>é</a>"), "{decl}");
        }
        // No declaration, or another encoding: lossy UTF-8.
        assert_eq!(decode_document(b"<a>\xe9</a>"), "<a>\u{FFFD}</a>");
        assert_eq!(
            decode_document(b"<?xml version=\"1.0\" encoding=\"KOI8-R\"?><a>\xe9</a>"),
            "<?xml version=\"1.0\" encoding=\"KOI8-R\"?><a>\u{FFFD}</a>"
        );
        // UTF-8 stays UTF-8 whatever it declares.
        let utf8 = "<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><a>é</a>";
        assert_eq!(decode_document(utf8.as_bytes()), utf8);
        // Every byte has a character; the undefined five are C1's.
        let all: Vec<u8> = (0..=255).collect();
        let mut doc = b"<?xml encoding=\"cp1252\"?>".to_vec();
        doc.extend_from_slice(&all);
        assert_eq!(decode_document(&doc).chars().count(), 25 + 256);
        assert_eq!(windows_1252(0x81), '\u{81}');
        assert_eq!(windows_1252(0x9F), 'Ÿ');
        // A listen line decodes the same way.
        assert_eq!(
            proc::decode(feed),
            String::from_utf8(decode_document(feed).as_bytes().to_vec()).unwrap()
        );
    }

    /// Directory events re-read the file only when they name it; the
    /// file's own watch and an overflow always do.
    #[test]
    fn directory_events_count_only_for_the_file() {
        fn event(wd: i32, mask: u32, name: &str) -> Vec<u8> {
            let mut b = Vec::new();
            let len = if name.is_empty() {
                0
            } else {
                (name.len() + 1).next_multiple_of(16)
            };
            b.extend(wd.to_ne_bytes());
            b.extend(mask.to_ne_bytes());
            b.extend(0u32.to_ne_bytes());
            b.extend((len as u32).to_ne_bytes());
            let mut n = name.as_bytes().to_vec();
            n.resize(len, 0);
            b.extend(n);
            b
        }
        let (dir, file, old) = (1, 2, 3);
        let other = [event(dir, 0x8, "other.json"), event(dir, 0x100, "x")].concat();
        assert!(!concerns(&other, dir, file, b"state.json"));
        let named = [other.clone(), event(dir, 0x80, "state.json")].concat();
        assert!(concerns(&named, dir, file, b"state.json"));
        assert!(concerns(&event(file, 0x2, ""), dir, file, b"state.json"));
        assert!(concerns(&event(-1, 0x4000, ""), dir, file, b"state.json"));
        // A prefix of the name is another file.
        assert!(!concerns(
            &event(dir, 0x8, "state.json.tmp"),
            dir,
            file,
            b"state.json"
        ));
        // The end of a watch removed or replaced is not news, nor is a
        // watch the file no longer has.
        assert!(!concerns(&event(old, 0x8000, ""), dir, file, b"state.json"));
        assert!(!concerns(&event(old, 0x2, ""), dir, -1, b"state.json"));
        assert!(!concerns(&event(file, 0x2, ""), dir, -1, b"state.json"));
    }

    /// Drains `w` for `ms` milliseconds: how many turns said "read it".
    fn drain_for(w: &mut FileWatch, ms: u64) -> usize {
        let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        let mut reads = 0;
        while std::time::Instant::now() < end {
            match w.drain() {
                Some(true) => reads += 1,
                Some(false) => {}
                None => panic!("the watch failed"),
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        reads
    }

    /// A file several directories short, with only some of them made
    /// yet (an app made its cache directory but not the one below), is
    /// waited for quietly: the watch moves one level down and stays.
    #[test]
    fn a_file_partly_on_its_way_is_waited_for_quietly() {
        let dir = std::env::temp_dir().join(format!("strand-custom-way-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a/b/c/f.json");
        block_on(async {
            let mut w = watch_file(&file).unwrap();
            std::fs::create_dir(dir.join("a")).unwrap();
            let reads = drain_for(&mut w, 300);
            assert!(reads <= 2, "{reads} reads while a/b is missing");
            assert!(!w.complete);
            std::fs::create_dir(dir.join("a/b")).unwrap();
            let reads = drain_for(&mut w, 300);
            assert!((1..=2).contains(&reads), "{reads} reads for a/b");
            std::fs::create_dir(dir.join("a/b/c")).unwrap();
            let reads = drain_for(&mut w, 300);
            assert!((1..=2).contains(&reads), "{reads} reads for a/b/c");
            assert!(w.complete, "the file's own directory is watched");
            std::fs::write(&file, "{}").unwrap();
            assert!(drain_for(&mut w, 200) >= 1, "the file is seen");
            std::fs::write(dir.join("a/b/c/other"), "x").unwrap();
            assert_eq!(drain_for(&mut w, 200), 0, "another file is not");
            // Its directories go: the watch climbs back, quietly.
            std::fs::remove_dir_all(dir.join("a/b")).unwrap();
            let reads = drain_for(&mut w, 300);
            assert!((1..=3).contains(&reads), "{reads} reads for the removal");
            assert!(!w.complete);
            assert_eq!(drain_for(&mut w, 200), 0, "then nothing");
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    type Hook = Box<dyn FnMut(&Path)>;

    thread_local! {
        /// Runs before each directory watch is placed (this thread's
        /// watches only): a test's way into the check-then-watch race.
        static BEFORE_WATCH: std::cell::RefCell<Option<Hook>> =
            const { std::cell::RefCell::new(None) };
    }

    pub(super) fn before_watch(dir: &Path) {
        BEFORE_WATCH.with(|h| {
            if let Some(hook) = h.borrow_mut().as_mut() {
                hook(dir);
            }
        });
    }

    /// The inotify watches the watch's descriptor holds, from its fdinfo.
    fn watches(w: &FileWatch) -> usize {
        use std::os::fd::AsRawFd;
        let fd = w.fd.get_ref().as_raw_fd();
        std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}"))
            .unwrap()
            .lines()
            .filter(|l| l.starts_with("inotify wd:"))
            .count()
    }

    /// The watches the watch means to hold: its directory, the
    /// directory's ancestors and the file's inode.
    fn meant(w: &FileWatch) -> usize {
        1 + w.ancestors.len() + usize::from(w.file_wd >= 0)
    }

    /// A directory removed between its check and its watch (`ENOENT`
    /// from `add_watch`) is climbed past, on the first arm and on a
    /// re-arm, and no watch of the turn is left behind; the file is then
    /// waited for as if the directory had never been there.
    #[test]
    fn a_directory_removed_while_it_is_watched_is_climbed_past() {
        let dir = std::env::temp_dir().join(format!("strand-custom-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        let file = dir.join("a/b/f.json");
        // Removes `a/b` (then `a`) just before its watch, once each.
        let racing = |victims: Vec<PathBuf>| {
            let mut victims = victims;
            BEFORE_WATCH.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |d: &Path| {
                    if let Some(i) = victims.iter().position(|v| v == d) {
                        std::fs::remove_dir_all(victims.remove(i)).unwrap();
                    }
                }))
            });
        };
        block_on(async {
            racing(vec![dir.join("a/b")]);
            let mut w = watch_file(&file).expect("a removed directory is climbed past");
            assert!(!w.complete);
            assert_eq!(watches(&w), meant(&w), "no watch left behind");
            // A re-arm (a/b made again, then raced away with a) climbs
            // past both.
            racing(vec![dir.join("a/b"), dir.join("a")]);
            std::fs::create_dir(dir.join("a/b")).unwrap();
            drain_for(&mut w, 300);
            assert!(!w.complete);
            assert_eq!(watches(&w), meant(&w), "no watch left behind");
            BEFORE_WATCH.with(|h| *h.borrow_mut() = None);
            std::fs::create_dir_all(dir.join("a/b")).unwrap();
            std::fs::write(&file, "{}").unwrap();
            assert!(drain_for(&mut w, 300) >= 1, "the file is seen");
            assert!(w.complete);
            assert_eq!(watches(&w), meant(&w));
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `mv a a.old` for the file `a/b/f.json` moves the watched `a/b`
    /// along without an event of its own: the ancestors' watches notice,
    /// the watch climbs back to what is at the path now, and a new
    /// `a/b/f.json` is read.
    #[test]
    fn a_file_whose_ancestor_is_renamed_is_followed_at_its_path() {
        let dir = std::env::temp_dir().join(format!("strand-custom-mv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        let file = dir.join("a/b/f.json");
        std::fs::write(&file, "{\"t\": 1}").unwrap();
        block_on(async {
            let mut w = watch_file(&file).unwrap();
            assert!(w.complete);
            std::fs::rename(dir.join("a"), dir.join("a.old")).unwrap();
            assert!(drain_for(&mut w, 300) >= 1, "the move is seen");
            assert!(!w.complete, "the watch climbed back");
            // The old directory is not followed any more.
            std::fs::write(dir.join("a.old/b/f.json"), "{\"t\": 2}").unwrap();
            assert_eq!(drain_for(&mut w, 200), 0, "a.old is not the path");
            std::fs::create_dir_all(dir.join("a/b")).unwrap();
            std::fs::write(&file, "{\"t\": 3}").unwrap();
            assert!(drain_for(&mut w, 300) >= 1, "the new file is seen");
            assert!(w.complete);
            std::fs::write(&file, "{\"t\": 4}").unwrap();
            assert!(drain_for(&mut w, 200) >= 1, "and its writes");
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enum_writes_use_the_spelling_read() {
        let e = |v: &'static str| Data::Enum {
            ty: "Profile".into(),
            variant: v.into(),
        };
        let mut seen = Seen::new(2);
        assert_eq!(
            seen.spellings(0, &e("power_saver")),
            [Data::text("power_saver"), Data::text("power-saver")]
        );
        assert_eq!(seen.spellings(0, &e("balanced")), [Data::text("balanced")]);
        seen.note(0, Data::text("Power-Saver"));
        assert_eq!(
            seen.spellings(0, &e("power_saver")),
            [Data::text("Power-Saver")]
        );
        assert_eq!(seen.spellings(1, &e("power_saver")).len(), 2, "per field");
        assert_eq!(seen.spellings(0, &Data::Int(3)), [Data::Int(3)]);
        for n in 0..SEEN_MAX * 2 {
            seen.note(0, Data::text(format!("v{n}")));
        }
        assert_eq!(seen.0[0].len(), SEEN_MAX, "bounded");
    }

    fn gone(pid: &str) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => true,
            // A zombie waiting for its reaper has ended.
            Ok(stat) => stat
                .rsplit_once(')')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
        }
    }

    fn wait_gone(pid: &str) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if gone(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// A poll of a command that prints more than a document ends at
    /// once, not after [`POLL_TIMEOUT`] blocked on its full pipe.
    #[test]
    fn an_oversized_poll_ends_at_once() {
        let started = std::time::Instant::now();
        let why = block_on(poll_command(&["yes".to_string()], &[0]))
            .unwrap_err()
            .why;
        assert!(why.starts_with("`yes` printed more than"), "{why}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "blocked on the full pipe, towards POLL_TIMEOUT: {:?}",
            started.elapsed()
        );
    }

    /// A command outlives no strand that dies without cleaning up
    /// (SIGKILL): this test runs itself as that strand, starts `sleep`
    /// through [`Proc`], is killed, and the `sleep` must end.
    #[test]
    fn a_command_ends_when_strand_is_killed() {
        use std::io::{BufRead, Write};
        const HELPER: &str = "STRAND_PDEATHSIG_HELPER";
        if std::env::var_os(HELPER).is_some() {
            block_on(async {
                // (bead #17) As strand does for its signalfd: the death
                // signal is SIGTERM, and a child that inherited this mask
                // would never hear it.
                // SAFETY: `set` is initialised by `sigemptyset`; the calls
                // change only this thread's mask.
                unsafe {
                    let mut set: libc::sigset_t = std::mem::zeroed();
                    libc::sigemptyset(&mut set);
                    libc::sigaddset(&mut set, libc::SIGTERM);
                    libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
                }
                let argv = ["sleep".to_string(), "30".to_string()];
                let (proc, _out, _err) = Proc::spawn(&argv).unwrap();
                println!("PID {}", proc.child.id().unwrap());
                let _ = std::io::stdout().flush();
                std::thread::sleep(Duration::from_secs(60));
            });
            return;
        }
        let mut helper = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "custom::tests::a_command_ends_when_strand_is_killed",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(HELPER, "1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let out = std::io::BufReader::new(helper.stdout.take().unwrap());
        let pid = out
            .lines()
            .map_while(Result::ok)
            // libtest prints its own `test … ... ` before it on the line.
            .find_map(|l| l.split_once("PID ").map(|(_, p)| p.trim().to_string()))
            .expect("the helper started its command");
        assert!(!gone(&pid));
        helper.kill().unwrap();
        helper.wait().unwrap();
        let ended = wait_gone(&pid);
        if !ended && let Ok(p) = pid.parse::<i32>() {
            // SAFETY: kill(2) of the test's own leftover.
            unsafe { libc::kill(p, libc::SIGKILL) };
        }
        assert!(ended, "the command {pid} ended with its strand");
    }

    /// A command's whole process group ends with it: what it started
    /// does not outlive it.
    #[test]
    fn a_dropped_command_ends_its_whole_group() {
        let argv: Vec<String> = ["sh", "-c", "sleep 30 & echo $!; trap '' TERM; wait"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let grandchild = block_on(async {
            use tokio::io::AsyncBufReadExt;
            let (proc, stdout, _err) = Proc::spawn(&argv).unwrap();
            let mut lines = tokio::io::BufReader::new(stdout);
            let mut pid = String::new();
            lines.read_line(&mut pid).await.unwrap();
            let pid = pid.trim().to_string();
            assert!(!gone(&pid));
            drop(proc);
            pid
        });
        assert!(wait_gone(&grandchild), "the grandchild {grandchild} ended");
        // A poll that times out ends its group too (here: one that
        // finished, leaving something behind).
        let dir = std::env::temp_dir().join(format!("strand-pgid-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pid");
        let argv: Vec<String> = vec![
            "sh".into(),
            "-c".into(),
            format!("sleep 30 >/dev/null & echo $! > {}; echo 1", file.display()),
        ];
        let doc = block_on(poll_command(&argv, &[0]));
        assert!(doc.is_ok());
        let pid = std::fs::read_to_string(&file).unwrap();
        assert!(wait_gone(pid.trim()), "the poll's leftover {pid} ended");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
