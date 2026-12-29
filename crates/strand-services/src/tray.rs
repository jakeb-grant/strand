//! `tray`: a StatusNotifierItem host, with our own zbus client
//! (decisions.md, wave4-a2: system-tray always connects to the
//! machine's session bus and leaves detached tasks running after it is
//! dropped).
//!
//! On a session-bus connection of its own (the names go with it when the
//! service stops), the service owns `org.kde.StatusNotifierHost-<pid>-<n>`
//! and either registers with the session's watcher
//! (`org.kde.StatusNotifierWatcher`) or, when there is none, becomes the
//! watcher itself ([`Watcher`]: items register with it, and it tells them
//! when the host is there). Each item is read (`org.kde.StatusNotifierItem`
//! properties) and followed (`NewIcon`, `NewTitle`, `NewToolTip`,
//! `NewStatus`, … read it again), with its menu
//! (`com.canonical.dbusmenu` `GetLayout`, again on `LayoutUpdated` and
//! `ItemsPropertiesUpdated`); an item whose connection goes is removed.
//!
//! **One app cannot hold up the tray.** Apps freeze (a blocked main loop,
//! a modal dialog opened before replying), so nothing the service asks an
//! item waits in its loop: every read and action is a task of its own
//! (dropped with the service), each call given up after
//! [`dbus::CALL_TIMEOUT`], and reads come back as results the loop
//! applies. An item has at most one property read and one menu read in
//! flight; signals arriving meanwhile ask for one more read after it (an
//! animated icon is not a queue of reads).
//!
//! Icons: an icon name (looked up first in the item's `IconThemePath`),
//! else its largest pixmap written as a PNG file (`image` shows both);
//! `NeedsAttention` shows the attention icon when the item has one. They
//! are resolved off the runtime thread when the item's properties are
//! read, and kept with the item until it changes.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures_lite::StreamExt;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use zbus::fdo::RequestNameReply;
use zbus::message::Type as MessageType;
use zbus::zvariant::{OwnedValue, Value};
use zbus::{MatchRule, MessageStream};

use crate::dbus::{self, timed};
use crate::lean::{Keys, Lean, Typed};
use crate::pixmap::Pinned;
use crate::{Call, Cx, Msg, ServiceError, Store, service};

/// The schema the `tray` service serves.
pub const SCHEMA: &str = strand_services_schema::TRAY;

/// The watcher's bus name, path and interface.
pub const WATCHER: &str = "org.kde.StatusNotifierWatcher";
/// The watcher's object path.
pub const WATCHER_PATH: &str = "/StatusNotifierWatcher";
/// The items' interface.
pub const ITEM: &str = "org.kde.StatusNotifierItem";
/// An item's default object path.
pub const ITEM_PATH: &str = "/StatusNotifierItem";
/// The menus' interface.
pub const MENU: &str = "com.canonical.dbusmenu";

/// An entry of a tray item's menu.
#[derive(crate::Data, Clone, Debug, Default, PartialEq)]
#[data(name = "TrayMenuItem", key = id)]
pub struct TrayMenuItem {
    pub id: i64,
    pub item: String,
    pub label: String,
    pub enabled: bool,
    pub kind: String,
    pub toggle: String,
    pub checked: bool,
    pub icon: Option<String>,
    pub shortcut: Option<String>,
    pub children: Vec<TrayMenuItem>,
}

/// A tray item's menu.
#[derive(crate::Data, Clone, Debug, Default, PartialEq)]
#[data(name = "TrayMenu")]
pub struct TrayMenu {
    pub item: String,
    pub items: Vec<TrayMenuItem>,
    pub opened: bool,
}

/// An item in the tray.
#[derive(crate::Data, Clone, Debug, Default, PartialEq)]
#[data(name = "TrayItem", key = id)]
pub struct TrayItem {
    pub id: String,
    pub title: String,
    pub icon: String,
    pub tooltip: Option<String>,
    pub status: String,
    pub menu: TrayMenu,
}

/// `tray`'s actions.
#[derive(Call, Debug)]
pub enum TrayAction {
    /// `item.activate()`.
    Activate { item: TrayItem },
    /// `item.secondary()`.
    Secondary { item: TrayItem },
    /// `item.scroll(dy)`: `dy` in wheel notches (one click is 1, positive
    /// down), sent to the app as 120 per notch, positive up
    /// ([`scroll_delta`]).
    Scroll { item: TrayItem, dy: f64 },
    /// `item.menu.open()`.
    Open { item: TrayMenu },
    /// `item.menu.close()`.
    Close { item: TrayMenu },
    /// `entry.activate()` for an entry of a menu.
    #[call(name = "activate")]
    ActivateEntry { item: TrayMenuItem },
    /// `entry.open()`: a submenu opens.
    #[call(name = "open")]
    OpenEntry { item: TrayMenuItem },
}

/// A tray action with the point it is sent at (`Activate`,
/// `SecondaryActivate` and `ContextMenu` take one): the click point the
/// shell's host set ([`set_click_point`]) when the action is called from
/// a handler of an input event, else `(0, 0)`, the point when none is
/// known. Taken when the call is made, on the logic thread, so a timer,
/// an `on change` or an IPC write that calls `item.activate()` never
/// sends an earlier press's point.
#[derive(Debug)]
pub struct TrayCall {
    pub action: TrayAction,
    pub at: (i32, i32),
}

impl crate::FromCall for TrayCall {
    const NAMES: &'static [&'static str] = TrayAction::NAMES;

    fn signatures() -> Vec<crate::CallSig> {
        TrayAction::signatures()
    }

    fn from_call(
        name: &str,
        item: Option<&crate::Data>,
        args: &[crate::Data],
    ) -> Result<Self, crate::DataError> {
        let action = TrayAction::from_call(name, item, args)?;
        let at = if in_input() { click_point() } else { (0, 0) };
        Ok(TrayCall { action, at })
    }

    fn item_records() -> Vec<String> {
        TrayAction::item_records()
    }
}

/// See the module docs.
#[service(name = "tray", action = TrayCall)]
#[derive(Store, Clone, Debug, Default, PartialEq)]
pub struct Tray {
    /// The tray's items, keyed by `id`: `for item in tray.items`.
    #[store(keyed)]
    pub items: Vec<TrayItem>,
}

/// What the SNI `Scroll` delta counts per wheel notch: angle units of an
/// eighth of a degree, 15 degrees a notch (Qt's wheel `angleDelta`, which
/// KDE's host sends; apps that read only the sign work the same).
pub const SCROLL_NOTCH: f64 = 120.0;

/// How long after a failed first read of a registered item it is read
/// once more (an app registering before it exported its item, or busy
/// as it starts).
pub const RETRY_READ: std::time::Duration = std::time::Duration::from_secs(2);

/// The SNI `Scroll` delta for `dy` notches (a shell's `on scroll(dy)`:
/// positive is down): 120 a notch, positive up as KDE's host sends it (a
/// wheel's `angleDelta`), at least one unit in its direction.
pub fn scroll_delta(dy: f64) -> i32 {
    if !dy.is_finite() || dy == 0.0 {
        return 0;
    }
    let d = (-dy * SCROLL_NOTCH)
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    if d == 0 { -(dy.signum() as i32) } else { d }
}

/// Where the shell's last press was, packed (`x` high, `y` low): the
/// `x`/`y` sent with `Activate`, `SecondaryActivate` and `ContextMenu`.
static CLICK_POINT: AtomicU64 = AtomicU64::new(0);

/// Sets the point sent with the next item actions (`Activate`,
/// `SecondaryActivate`, `ContextMenu`): the shell's host calls it on
/// every press, with the bottom-left corner of the node pressed in its
/// output's logical coordinates (where an app placing a menu of its own
/// should put it). An action takes it when a handler of an input event
/// calls it ([`TrayCall`]); `(0, 0)` until the first press, and for
/// every action no input caused.
pub fn set_click_point(x: i32, y: i32) {
    let packed = (u64::from(x as u32) << 32) | u64::from(y as u32);
    CLICK_POINT.store(packed, Ordering::Relaxed);
}

/// The point [`set_click_point`] last set.
pub fn click_point() -> (i32, i32) {
    let packed = CLICK_POINT.load(Ordering::Relaxed);
    ((packed >> 32) as u32 as i32, packed as u32 as i32)
}

/// Says whether the calling thread runs a handler of an input event now
/// (the binary hands it the instance's own probe): only then does an
/// action take the click point ([`TrayCall`]).
static INPUT_PROBE: std::sync::OnceLock<fn() -> bool> = std::sync::OnceLock::new();

thread_local! {
    /// Set by [`input_scope`].
    static IN_INPUT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Sets how the tray tells that the calling thread runs a handler of an
/// input event (`strand_compiler::vm::in_input_handler`). Only the first
/// call counts.
pub fn set_input_probe(probe: fn() -> bool) {
    let _ = INPUT_PROBE.set(probe);
}

/// Runs `f` as the handler of an input event: actions called in it take
/// the click point.
pub fn input_scope<R>(f: impl FnOnce() -> R) -> R {
    let was = IN_INPUT.with(|c| c.replace(true));
    let r = f();
    IN_INPUT.with(|c| c.set(was));
    r
}

/// True while the calling thread runs a handler of an input event.
fn in_input() -> bool {
    IN_INPUT.with(std::cell::Cell::get) || INPUT_PROBE.get().is_some_and(|p| p())
}

/// An item's bus name and object path from what it registered: a bus
/// name (its path is the default), an object path (its bus name is the
/// sender's), or both run together (`:1.42/org/ayatana/NotificationItem/x`).
pub fn parse_registration(service: &str, sender: &str) -> (String, String) {
    if service.starts_with('/') {
        return (sender.to_string(), service.to_string());
    }
    match service.find('/') {
        Some(i) => (service[..i].to_string(), service[i..].to_string()),
        None => (service.to_string(), ITEM_PATH.to_string()),
    }
}

/// A label without its mnemonic underscores (`_Open` → `Open`, `__` →
/// `_`).
pub fn strip_mnemonic(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' {
            if chars.peek() == Some(&'_') {
                out.push('_');
                chars.next();
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// A DBusMenu `shortcut` (`aas`: each a key combination, e.g.
/// `[["Control", "S"]]`) as text (`Control+S`; combinations comma
/// separated), as [`Typed::Combos`] read it.
fn shortcut(props: &MenuProps) -> Option<String> {
    match props.typed.get("shortcut") {
        Some(Typed::Combos(text)) if !text.is_empty() => Some(text.clone()),
        _ => None,
    }
}

/// The properties of a menu entry the shell reads.
#[derive(Debug)]
struct MenuKeys;

impl Keys for MenuKeys {
    const KEYS: &'static [&'static str] = &[
        "visible",
        "type",
        "toggle-type",
        "icon-name",
        "icon-data",
        "label",
        "enabled",
        "toggle-state",
        "shortcut",
    ];
}

/// A menu entry's properties, read without a `Value` per byte of its
/// `icon-data` ([`Lean`]).
type MenuProps = Lean<MenuKeys>;

/// The longest label of a menu entry, in bytes.
const MENU_LABEL: usize = 1024;

/// (review) The most entries read of one menu, those of its submenus
/// counted: any program may register an item, and its menu is read then.
const MENU_ENTRIES: usize = 1000;

/// One menu node of a `GetLayout` reply: `(ia{sv}av)`.
#[derive(Debug)]
struct Node(i32, MenuProps, Vec<Node>);

/// A `GetLayout` reply, `(u(ia{sv}av))`: its root node, at most
/// [`MENU_ENTRIES`] nodes under it.
#[derive(Debug)]
struct MenuLayout(Node);

impl zbus::zvariant::Type for MenuLayout {
    const SIGNATURE: &'static zbus::zvariant::Signature =
        <(u32, (i32, dbus::Props, Vec<OwnedValue>)) as zbus::zvariant::Type>::SIGNATURE;
}

impl<'de> serde::Deserialize<'de> for MenuLayout {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = MenuLayout;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a menu's revision and its root")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<MenuLayout, A::Error> {
                let left = std::cell::Cell::new(MENU_ENTRIES);
                let _revision: Option<u32> = seq.next_element()?;
                seq.next_element_seed(Menu::Node(&left))?
                    .and_then(|mut n| n.pop())
                    .map(MenuLayout)
                    .ok_or_else(|| serde::de::Error::custom("a menu without its root"))
            }
        }
        d.deserialize_tuple(2, V)
    }
}

/// How a part of a menu is read, with the entries left of the whole one.
#[derive(Clone, Copy)]
enum Menu<'a> {
    /// `(ia{sv}av)`: the node.
    Node(&'a std::cell::Cell<usize>),
    /// `av`: the nodes in it, while entries are left. What is no node, and
    /// what comes after the last one, is skipped unread.
    Children(&'a std::cell::Cell<usize>),
    /// `v`: its node, if it holds one. A node in a further variant is
    /// unwrapped.
    Child(&'a std::cell::Cell<usize>),
}

impl<'de> serde::de::DeserializeSeed<'de> for Menu<'_> {
    type Value = Vec<Node>;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Vec<Node>, D::Error> {
        match self {
            Menu::Node(_) => d.deserialize_tuple(3, self),
            Menu::Children(_) => d.deserialize_seq(self),
            Menu::Child(_) => d.deserialize_any(self),
        }
    }
}

impl<'de> serde::de::Visitor<'de> for Menu<'_> {
    type Value = Vec<Node>;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a menu node")
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<Node>, A::Error> {
        use serde::de::{Error as _, IgnoredAny};
        let mut out = Vec::new();
        match self {
            Menu::Node(left) => {
                let missing = || A::Error::custom("a menu node cut short");
                let id = seq.next_element()?.ok_or_else(missing)?;
                let props = seq.next_element()?.ok_or_else(missing)?;
                let children = seq
                    .next_element_seed(Menu::Children(left))?
                    .ok_or_else(missing)?;
                out.push(Node(id, props, children));
            }
            Menu::Children(left) => loop {
                if left.get() == 0 {
                    while seq.next_element::<IgnoredAny>()?.is_some() {}
                    break;
                }
                match seq.next_element_seed(Menu::Child(left))? {
                    Some(node) => out.extend(node),
                    None => break,
                }
            },
            Menu::Child(left) => {
                left.set(left.get().saturating_sub(1));
                let missing = || A::Error::custom("a variant without its value");
                let sig: zbus::zvariant::Signature = seq.next_element()?.ok_or_else(missing)?;
                if sig == "(ia{sv}av)" {
                    out = seq
                        .next_element_seed(Menu::Node(left))?
                        .ok_or_else(missing)?;
                } else if sig == "v" {
                    out = seq
                        .next_element_seed(Menu::Child(left))?
                        .ok_or_else(missing)?;
                } else {
                    seq.next_element::<IgnoredAny>()?;
                }
            }
        }
        Ok(out)
    }
}

/// A DBusMenu node's entries (its visible children), for tray item
/// `item`; the files of entries' `icon-data` go to `pins`.
fn entries(
    item: &str,
    children: &[Node],
    depth: usize,
    pins: &mut Vec<Pinned>,
) -> Vec<TrayMenuItem> {
    if depth > 8 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for Node(id, props, kids) in children {
        let (id, values) = (*id, &props.values);
        if dbus::boolean(values, "visible") == Some(false) {
            continue;
        }
        let kind = dbus::text(values, "type").unwrap_or_else(|| "standard".into());
        let toggle = match dbus::text(values, "toggle-type").as_deref() {
            Some("checkmark") => "checkmark",
            Some("radio") => "radio",
            _ => "none",
        };
        // An icon name, else the PNG the app sent.
        let icon = dbus::text(values, "icon-name")
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let Some(Typed::Bytes(data)) = props.typed.get("icon-data") else {
                    return None;
                };
                let pinned = crate::pixmap::write_png(data)
                    .map_err(|e| log::debug!("tray: menu icon of {item} not shown: {e}"))
                    .ok()?;
                let text = pinned.text();
                pins.push(pinned);
                Some(text)
            });
        out.push(TrayMenuItem {
            id: i64::from(id),
            item: item.to_string(),
            label: strip_mnemonic(dbus::clipped(
                &dbus::text(values, "label").unwrap_or_default(),
                MENU_LABEL,
            )),
            enabled: dbus::boolean(values, "enabled").unwrap_or(true),
            kind: if kind == "separator" {
                kind
            } else {
                "standard".into()
            },
            toggle: toggle.to_string(),
            checked: dbus::number(values, "toggle-state") == Some(1.0),
            icon,
            shortcut: shortcut(props),
            children: entries(item, kids, depth + 1, pins),
        });
    }
    out
}

/// (public-release review) How many directory entries one lookup under an
/// item's `IconThemePath` reads before it gives up: an app's own icon
/// directory holds a few dozen, and one that holds more than this (`/`,
/// a home directory) is not searched to its end each time the item's
/// icon changes.
const THEME_ENTRIES: usize = 4096;

/// (public-release review) `name` is one file's name, as an icon name is:
/// not a path (an absolute one would replace the directory it is joined
/// to, a `..` would leave it).
fn plain_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\0']) && name != "." && name != ".."
}

/// An icon named `name` the app ships under `theme` (its
/// `IconThemePath`), searched a few levels deep. (public-release review)
/// Any program on the session bus names both, so the search stays inside
/// `theme`: only a plain name is looked for ([`plain_name`]), a
/// directory that is a symbolic link is not entered (a link out of the
/// tree, or back up it), and at most [`THEME_ENTRIES`] entries are read.
fn themed_icon(theme: &Path, name: &str) -> Option<PathBuf> {
    themed_icon_within(theme, name, THEME_ENTRIES)
}

/// [`themed_icon`], reading at most `entries` directory entries.
fn themed_icon_within(theme: &Path, name: &str, entries: usize) -> Option<PathBuf> {
    fn walk(dir: &Path, name: &str, depth: usize, left: &mut usize) -> Option<PathBuf> {
        for ext in ["png", "svg", "xpm"] {
            let p = dir.join(format!("{name}.{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
        if depth == 0 || *left == 0 {
            return None;
        }
        let mut dirs: Vec<PathBuf> = Vec::new();
        for entry in std::fs::read_dir(dir).ok()? {
            if *left == 0 {
                break;
            }
            *left -= 1;
            // The entry's own type: a link to a directory is a link.
            if let Ok(e) = entry
                && e.file_type().is_ok_and(|t| t.is_dir())
            {
                dirs.push(e.path());
            }
        }
        dirs.sort();
        // Larger sizes sort later; prefer scalable, then the largest.
        dirs.reverse();
        dirs.iter().find_map(|d| walk(d, name, depth - 1, left))
    }
    if !plain_name(name) {
        return None;
    }
    let mut left = entries;
    let found = walk(theme, name, 4, &mut left);
    if found.is_none() && left == 0 {
        log::debug!(
            "tray: {} holds too much to search for the icon {name}",
            theme.display()
        );
    }
    found
}

/// The largest pixmap of an `a(iiay)` property, as a PNG file.
fn pixmap_icon(props: &ItemProps, key: &str) -> Option<Pinned> {
    let Some(Typed::Pixmaps(list)) = props.typed.get(key) else {
        return None;
    };
    let (w, h, data) = list
        .iter()
        .filter(|(w, h, _)| *w > 0 && *h > 0)
        .max_by_key(|(w, h, _)| i64::from(*w) * i64::from(*h))?;
    let written = crate::pixmap::from_argb32(*w, *h, data)
        .and_then(|(w, h, rgba)| crate::pixmap::write_rgba(w, h, &rgba));
    match written {
        Ok(p) => Some(p),
        Err(e) => {
            log::debug!("tray: pixmap not shown: {e}");
            None
        }
    }
}

/// The icon to show for an item's properties (and the file it wrote, if
/// any). A name no theme here has gives way to the pixmap the item sends
/// beside it, as an app in a sandbox does whose icons the host never sees;
/// with no pixmap the name stays. Blocking: file lookups and PNG encoding.
fn icon(props: &ItemProps) -> (String, Option<Pinned>) {
    let theme = dbus::text(&props.values, "IconThemePath").filter(|t| !t.is_empty());
    let named = |key: &str| {
        let name = dbus::text(&props.values, key).filter(|n| !n.is_empty())?;
        if let Some(t) = &theme
            && let Some(p) = themed_icon(Path::new(t), &name)
        {
            return Some(p.to_string_lossy().into_owned());
        }
        Some(name)
    };
    let shown = |name: &str, pixmap: &str| {
        let named = named(name);
        // (review) A path may be one of the app's sandbox, not here.
        let draws = |n: &String| match n.contains('/') {
            true => Path::new(n.strip_prefix("file://").unwrap_or(n)).exists(),
            false => strand_icons::exists(n),
        };
        if named.as_ref().is_some_and(draws) {
            return named.map(|n| (n, None));
        }
        pixmap_icon(props, pixmap)
            .map(|p| (p.text(), Some(p)))
            .or_else(|| named.map(|n| (n, None)))
    };
    let attention = dbus::text(&props.values, "Status").as_deref() == Some("NeedsAttention");
    let attention_icon = attention
        .then(|| shown("AttentionIconName", "AttentionIconPixmap"))
        .flatten();
    attention_icon
        .or_else(|| shown("IconName", "IconPixmap"))
        .unwrap_or_default()
}

/// An item's tooltip: its title, and its description under it.
fn tooltip(props: &ItemProps) -> Option<String> {
    let Some(Typed::Tip { title, body }) = props.typed.get("ToolTip") else {
        return None;
    };
    let text = match (title.trim(), body.trim()) {
        ("", "") => return None,
        (t, "") => t.to_string(),
        ("", b) => b.to_string(),
        (t, b) => format!("{t}\n{b}"),
    };
    Some(text)
}

/// What an item's properties show, resolved once per read.
#[derive(Debug, Default)]
struct Look {
    title: String,
    icon: String,
    /// The icon's file, when it is pixels the item sent.
    _pin: Option<Pinned>,
    tooltip: Option<String>,
    status: String,
    menu_path: Option<String>,
    /// `ItemIsMenu`: the item only shows a menu (libappindicator and
    /// ayatana items); a click opens it.
    is_menu: bool,
}

/// The properties of a tray item the shell reads.
#[derive(Debug)]
struct ItemKeys;

impl Keys for ItemKeys {
    const KEYS: &'static [&'static str] = &[
        "IconThemePath",
        "Status",
        "AttentionIconName",
        "AttentionIconPixmap",
        "IconName",
        "IconPixmap",
        "ToolTip",
        "Title",
        "Id",
        "Menu",
        "ItemIsMenu",
    ];
}

/// A tray item's properties, read without a `Value` per byte of its
/// pixmaps ([`Lean`]).
type ItemProps = Lean<ItemKeys>;

impl Look {
    /// Blocking (icon lookups, PNG encoding): run off the runtime thread.
    fn of(item: &ItemProps) -> Look {
        let (icon, pin) = icon(item);
        let props = &item.values;
        Look {
            title: dbus::text(props, "Title")
                .filter(|t| !t.is_empty())
                .or_else(|| dbus::text(props, "Id"))
                .unwrap_or_default(),
            icon,
            _pin: pin,
            tooltip: tooltip(item),
            status: dbus::text(props, "Status").unwrap_or_else(|| "Active".into()),
            menu_path: props
                .get("Menu")
                .and_then(|v| v.downcast_ref::<zbus::zvariant::ObjectPath<'_>>().ok())
                .map(|p| p.to_string())
                .filter(|p| p != "/"),
            is_menu: props
                .get("ItemIsMenu")
                .and_then(|v| v.downcast_ref::<bool>().ok())
                .unwrap_or(false),
        }
    }
}

/// An item's menu as read, with the files of its entries' icons.
#[derive(Debug, Default)]
struct MenuModel {
    items: Vec<TrayMenuItem>,
    _pins: Vec<Pinned>,
}

/// A read in flight, and whether another is wanted after it.
#[derive(Debug, Default, Clone, Copy)]
struct Reading {
    busy: bool,
    again: bool,
}

/// One tray item as followed.
#[derive(Debug)]
struct Entry {
    bus: String,
    path: String,
    /// The unique name behind `bus` (signals come from it).
    owner: String,
    /// Tells this entry's reads from those of an entry of the same id
    /// before it.
    generation: u64,
    look: Look,
    menu: MenuModel,
    props_read: Reading,
    menu_read: Reading,
    /// Its menu is open (`item.menu.open()` until `close()`).
    menu_open: bool,
    /// Its connection going away.
    gone: MessageStream,
}

impl Entry {
    fn id(&self) -> String {
        format!("{}{}", self.bus, self.path)
    }

    fn item(&self) -> TrayItem {
        let id = self.id();
        TrayItem {
            title: self.look.title.clone(),
            icon: self.look.icon.clone(),
            tooltip: self.look.tooltip.clone(),
            status: self.look.status.clone(),
            menu: TrayMenu {
                item: id.clone(),
                items: self.menu.items.clone(),
                opened: self.menu_open,
            },
            id,
        }
    }

    fn target(&self) -> Target {
        Target {
            id: self.id(),
            generation: self.generation,
            bus: self.bus.clone(),
            path: self.path.clone(),
            menu_path: self.look.menu_path.clone(),
            is_menu: self.look.is_menu,
        }
    }
}

/// Where a task's calls go: an item, as it was when the task started.
#[derive(Clone, Debug)]
struct Target {
    id: String,
    generation: u64,
    bus: String,
    path: String,
    menu_path: Option<String>,
    is_menu: bool,
}

/// An item's properties, read and resolved (`GetAll`, then the icon off
/// the runtime thread).
async fn read_look(conn: &zbus::Connection, bus: &str, path: &str) -> zbus::Result<Look> {
    let props: ItemProps = timed(dbus::get_all_as(conn, bus, path, ITEM)).await?;
    tokio::task::spawn_blocking(move || Look::of(&props))
        .await
        .map_err(|e| zbus::Error::Failure(format!("icon lookup failed: {e}")))
}

/// An item's menu (`GetLayout`; empty without one, or when it does not
/// answer).
async fn read_menu(conn: &zbus::Connection, t: &Target) -> MenuModel {
    let Some(path) = &t.menu_path else {
        return MenuModel::default();
    };
    let props: Vec<&str> = Vec::new();
    let reply = timed(conn.call_method(
        Some(t.bus.as_str()),
        path.as_str(),
        Some(MENU),
        "GetLayout",
        &(0i32, -1i32, props),
    ))
    .await;
    let id = t.id.clone();
    // Read off the runtime thread too: a reply may be long to skip.
    let read = tokio::task::spawn_blocking(move || {
        let MenuLayout(Node(_, _, children)) = reply?.body().deserialize()?;
        let mut pins = Vec::new();
        let items = entries(&id, &children, 0, &mut pins);
        zbus::Result::Ok(MenuModel { items, _pins: pins })
    });
    match read.await {
        Ok(Ok(menu)) => menu,
        Ok(Err(e)) => {
            log::debug!("tray: no menu for {}: {e}", t.id);
            MenuModel::default()
        }
        Err(_) => MenuModel::default(),
    }
}

/// What a task hands back to the loop.
#[derive(Debug)]
enum Done {
    /// A registered item, read (`None`: it could not be). `retry`: this
    /// was its second read.
    Added {
        id: String,
        bus: String,
        path: String,
        entry: Option<Box<Entry>>,
        retry: bool,
    },
    /// An item's properties read again.
    Look(String, u64, Option<Look>),
    /// An item's menu read again.
    Menu(String, u64, MenuModel),
    /// An action asked for the menu to be read again (the app updated it
    /// before showing it).
    Relayout(String, u64),
    /// `Activate` was refused by an item with a DBusMenu: open the menu.
    OpenMenu(String, u64),
    /// An action was sent.
    Sent,
}

/// From the bus (our watcher, or the session's) to the body.
#[derive(Debug)]
enum Registry {
    Registered { service: String, sender: String },
}

/// (review) The most items registered at once: each one more tells every
/// host the whole list, and those signals wait in memory together (512
/// names of 16 KB took gigabytes).
pub const ITEMS: usize = 128;

/// (review) The longest name of an item, its path included: a bus name has
/// at most 255 bytes.
const MAX_NAME: usize = 1024;

/// Our own `org.kde.StatusNotifierWatcher`, when the session has none.
struct Watcher {
    items: Arc<Mutex<Vec<String>>>,
    tx: mpsc::UnboundedSender<Registry>,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    async fn register_status_notifier_item(
        &self,
        service: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
    ) {
        let sender = header.sender().map(|s| s.to_string()).unwrap_or_default();
        let (bus, path) = parse_registration(service, &sender);
        let id = format!("{bus}{path}");
        {
            let Ok(mut items) = self.items.lock() else {
                return;
            };
            if items.contains(&id) {
                return;
            }
            if items.len() >= ITEMS || id.len() > MAX_NAME {
                log::debug!("tray: an item of {sender} is one too many, or named too long");
                return;
            }
            items.push(id.clone());
        }
        let _ = Self::status_notifier_item_registered(&emitter, &id).await;
        let _ = self
            .registered_status_notifier_items_changed(&emitter)
            .await;
        let _ = self.tx.send(Registry::Registered {
            service: service.to_string(),
            sender,
        });
    }

    async fn register_status_notifier_host(&self, _service: &str) {}

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.items.lock().map(|i| i.clone()).unwrap_or_default()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_item_unregistered(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_host_registered(
        emitter: &zbus::object_server::SignalEmitter<'_>,
    ) -> zbus::Result<()>;
}

/// Our watcher lost item `id`: unlisted, and the bus told.
async fn unregistered(conn: &zbus::Connection, id: &str) {
    let Ok(iface) = conn
        .object_server()
        .interface::<_, Watcher>(WATCHER_PATH)
        .await
    else {
        return;
    };
    let emitter = iface.signal_emitter();
    let watcher = iface.get().await;
    if let Ok(mut s) = watcher.items.lock() {
        s.retain(|i| i != id);
    }
    let _ = Watcher::status_notifier_item_unregistered(emitter, id).await;
    let _ = watcher
        .registered_status_notifier_items_changed(emitter)
        .await;
}

fn signal_rule(iface: &str) -> zbus::Result<MatchRule<'static>> {
    Ok(MatchRule::builder()
        .msg_type(MessageType::Signal)
        .interface(iface.to_string())?
        .build())
}

/// A host name of our own: `org.kde.StatusNotifierHost-<pid>-<n>`.
/// A host serves no interface, but the connection's object server is set
/// up first so the watcher's interface is never late for its name.
async fn own_host_name(conn: &zbus::Connection) -> zbus::Result<String> {
    let _ = conn.object_server();
    for n in 1..100 {
        let name = format!("org.kde.StatusNotifierHost-{}-{n}", std::process::id());
        let flags = zbus::fdo::RequestNameFlags::DoNotQueue;
        match conn
            .request_name_with_flags(name.as_str(), flags.into())
            .await
        {
            Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => return Ok(name),
            Ok(_) | Err(zbus::Error::NameTaken) => {}
            Err(e) => return Err(e),
        }
    }
    Err(zbus::Error::Failure("no free host name".into()))
}

/// The loop's own state besides the connection's streams.
struct Host {
    conn: zbus::Connection,
    entries: BTreeMap<String, Entry>,
    /// Items being read before they are added.
    adding: HashSet<String>,
    /// Items given up on (unreadable twice), for the watcher to unlist.
    failed: Vec<String>,
    tasks: JoinSet<Done>,
    generation: u64,
}

impl Host {
    /// Read and follow a registered item, in a task of its own.
    fn add(&mut self, service: &str, sender: &str) {
        let (bus, path) = parse_registration(service, sender);
        let id = format!("{bus}{path}");
        if bus.is_empty() || self.entries.contains_key(&id) || !self.adding.insert(id.clone()) {
            return;
        }
        self.read_new(id, bus, path, false);
    }

    /// Read item `id` (being added) in a task; a retry waits
    /// [`RETRY_READ`] first.
    fn read_new(&mut self, id: String, bus: String, path: String, retry: bool) {
        self.generation += 1;
        let generation = self.generation;
        let conn = self.conn.clone();
        self.tasks.spawn(async move {
            if retry {
                tokio::time::sleep(RETRY_READ).await;
            }
            let entry = new_entry(&conn, bus.clone(), path.clone(), generation).await;
            Done::Added {
                id,
                bus,
                path,
                entry: entry.map(Box::new),
                retry,
            }
        });
    }

    /// Read an item's properties again (one read at a time).
    fn reread(&mut self, id: &str) {
        let Some(e) = self.entries.get_mut(id) else {
            return;
        };
        if e.props_read.busy {
            e.props_read.again = true;
            return;
        }
        e.props_read = Reading {
            busy: true,
            again: false,
        };
        let t = e.target();
        let conn = self.conn.clone();
        self.tasks.spawn(async move {
            let look = read_look(&conn, &t.bus, &t.path).await;
            if let Err(err) = &look {
                log::debug!("tray: {} unreadable: {err}", t.id);
            }
            Done::Look(t.id, t.generation, look.ok())
        });
    }

    /// Read an item's menu again (one read at a time).
    fn relayout(&mut self, id: &str) {
        let Some(e) = self.entries.get_mut(id) else {
            return;
        };
        if e.menu_read.busy {
            e.menu_read.again = true;
            return;
        }
        e.menu_read = Reading {
            busy: true,
            again: false,
        };
        let t = e.target();
        let conn = self.conn.clone();
        self.tasks.spawn(async move {
            let menu = read_menu(&conn, &t).await;
            Done::Menu(t.id, t.generation, menu)
        });
    }

    /// The entry `id` of `generation`, if it is still the one followed.
    fn current(&mut self, id: &str, generation: u64) -> Option<&mut Entry> {
        self.entries
            .get_mut(id)
            .filter(|e| e.generation == generation)
    }

    /// Apply a task's result; whether the state changed.
    fn done(&mut self, d: Done) -> bool {
        match d {
            Done::Added {
                id,
                bus,
                path,
                entry,
                retry,
            } => match entry {
                Some(e) => {
                    self.adding.remove(&id);
                    self.entries.insert(id, *e);
                    true
                }
                // Read once more a little later (still being added: a
                // registration meanwhile is the same one).
                None if !retry => {
                    self.read_new(id, bus, path, true);
                    false
                }
                // Given up: our watcher lists it no more, so the app
                // registering again is heard.
                None => {
                    self.adding.remove(&id);
                    self.failed.push(id);
                    false
                }
            },
            Done::Look(id, generation, look) => {
                let Some(e) = self.current(&id, generation) else {
                    return false;
                };
                let again = e.props_read.again;
                e.props_read = Reading::default();
                let mut changed = false;
                if let Some(look) = look {
                    let menu_moved = look.menu_path != e.look.menu_path;
                    e.look = look;
                    changed = true;
                    if menu_moved {
                        self.relayout(&id);
                    }
                }
                if again {
                    self.reread(&id);
                }
                changed
            }
            Done::Menu(id, generation, menu) => {
                let Some(e) = self.current(&id, generation) else {
                    return false;
                };
                let again = e.menu_read.again;
                e.menu_read = Reading::default();
                let changed = e.menu.items != menu.items;
                e.menu = menu;
                if again {
                    self.relayout(&id);
                }
                changed
            }
            Done::Relayout(id, generation) => {
                if self.current(&id, generation).is_some() {
                    self.relayout(&id);
                }
                false
            }
            Done::OpenMenu(id, generation) => {
                self.current(&id, generation).is_some() && self.open_menu(&id)
            }
            Done::Sent => false,
        }
    }

    /// The entry a signal is about: from its owner, at its item (or menu)
    /// path.
    fn find(&self, m: &zbus::Message, menu: bool) -> Option<String> {
        let sender = m.header().sender()?.to_string();
        let path = dbus::path(m)?;
        self.entries
            .iter()
            .find(|(_, e)| {
                e.owner == sender
                    && if menu {
                        e.look.menu_path.as_deref() == Some(path.as_str())
                    } else {
                        e.path == path
                    }
            })
            .map(|(id, _)| id.clone())
    }

    /// Send a call to an item in a task of its own, given up after
    /// [`dbus::CALL_TIMEOUT`]; `then` is what the loop does with its
    /// reply.
    fn send<B>(
        &mut self,
        t: &Target,
        path: &str,
        iface: &'static str,
        method: &'static str,
        body: B,
        then: Then,
    ) where
        B: zbus::export::serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
    {
        let conn = self.conn.clone();
        let t = t.clone();
        let path = path.to_string();
        self.tasks.spawn(async move {
            let r = timed(conn.call_method(
                Some(t.bus.as_str()),
                path.as_str(),
                Some(iface),
                method,
                &body,
            ))
            .await;
            match (r, then) {
                (Ok(reply), Then::RelayoutIfTrue) => {
                    if reply.body().deserialize::<bool>().unwrap_or(false) {
                        return Done::Relayout(t.id, t.generation);
                    }
                }
                // Refused (a menu-only item not marked `ItemIsMenu`): its
                // DBusMenu opens in the shell's popup, as for
                // `item.menu.open()`. An app that did not answer in time
                // (frozen) is asked nothing more.
                (Err(zbus::Error::MethodError(..)), Then::MenuOnError(_))
                    if t.menu_path.is_some() =>
                {
                    return Done::OpenMenu(t.id, t.generation);
                }
                // Without one the app shows its own.
                (Err(zbus::Error::MethodError(..)), Then::MenuOnError(at)) => {
                    let _ = timed(conn.call_method(
                        Some(t.bus.as_str()),
                        t.path.as_str(),
                        Some(ITEM),
                        "ContextMenu",
                        &at,
                    ))
                    .await;
                }
                (Err(e), _) => log::debug!("tray: {method} on {}: {e}", t.id),
                _ => {}
            }
            Done::Sent
        });
    }

    /// Run an action (each call a task of its own); whether the state
    /// changed (a menu opened or closed).
    fn act(&mut self, call: TrayCall) -> bool {
        let target = |id: &str| self.entries.get(id).map(Entry::target);
        let TrayCall { action, at } = call;
        match action {
            TrayAction::Activate { item } => {
                let Some(t) = target(&item.id) else {
                    return false;
                };
                let path = t.path.clone();
                match (t.is_menu, &t.menu_path) {
                    // `ItemIsMenu` (the SNI spec: the host shows the menu
                    // on activation, as KDE and waybar do): its DBusMenu
                    // opens, as `item.menu.open()` does.
                    (true, Some(_)) => return self.open_menu(&item.id),
                    (true, None) => {
                        self.send(&t, &path, ITEM, "ContextMenu", at, Then::Nothing);
                    }
                    (false, _) => {
                        self.send(&t, &path, ITEM, "Activate", at, Then::MenuOnError(at));
                    }
                }
            }
            TrayAction::Secondary { item } => {
                if let Some(t) = target(&item.id) {
                    let path = t.path.clone();
                    self.send(&t, &path, ITEM, "SecondaryActivate", at, Then::Nothing);
                }
            }
            TrayAction::Scroll { item, dy } => {
                let steps = scroll_delta(dy);
                if steps != 0
                    && let Some(t) = target(&item.id)
                {
                    let path = t.path.clone();
                    self.send(
                        &t,
                        &path,
                        ITEM,
                        "Scroll",
                        (steps, "vertical"),
                        Then::Nothing,
                    );
                }
            }
            TrayAction::Open { item } => {
                let Some(t) = target(&item.item) else {
                    return false;
                };
                match t.menu_path.clone() {
                    // No DBusMenu: the app shows its own.
                    None => {
                        let path = t.path.clone();
                        self.send(&t, &path, ITEM, "ContextMenu", at, Then::Nothing);
                    }
                    Some(_) => return self.open_menu(&item.item),
                }
            }
            TrayAction::OpenEntry { item } => {
                if let Some(t) = target(&item.item)
                    && let Some(menu) = t.menu_path.clone()
                {
                    self.opened(&t, &menu, item.id as i32);
                }
            }
            TrayAction::Close { item } => {
                if let Some(t) = target(&item.item)
                    && let Some(menu) = t.menu_path.clone()
                {
                    self.event(&t, &menu, 0, "closed");
                }
                if let Some(e) = self.entries.get_mut(&item.item)
                    && e.menu_open
                {
                    e.menu_open = false;
                    return true;
                }
            }
            TrayAction::ActivateEntry { item } => {
                if let Some(t) = target(&item.item)
                    && let Some(menu) = t.menu_path.clone()
                {
                    self.event(&t, &menu, item.id as i32, "clicked");
                }
            }
        }
        false
    }

    /// Item `id`'s DBusMenu opens: the app is told (`AboutToShow`,
    /// `opened`) and the shell's popup shows it (`open:
    /// item.menu.opened`). Whether the state changed.
    fn open_menu(&mut self, id: &str) -> bool {
        let Some(t) = self.entries.get(id).map(Entry::target) else {
            return false;
        };
        let Some(menu) = t.menu_path.clone() else {
            return false;
        };
        self.opened(&t, &menu, 0);
        match self.entries.get_mut(id) {
            Some(e) if !e.menu_open => {
                e.menu_open = true;
                true
            }
            _ => false,
        }
    }

    /// Menu entry `id` (0: the root) opens: the app may update it first
    /// (`AboutToShow` answering true: read again), and is told.
    fn opened(&mut self, t: &Target, menu: &str, id: i32) {
        self.send(t, menu, MENU, "AboutToShow", (id,), Then::RelayoutIfTrue);
        self.event(t, menu, id, "opened");
    }

    /// A DBusMenu `Event` for entry `id`.
    fn event(&mut self, t: &Target, menu: &str, id: i32, what: &'static str) {
        self.send(
            t,
            menu,
            MENU,
            "Event",
            (id, what, Value::from(0i32), 0u32),
            Then::Nothing,
        );
    }
}

/// What the loop does with a sent call's reply.
#[derive(Clone, Copy, Debug)]
enum Then {
    Nothing,
    /// `AboutToShow`: read the menu again when it answers true.
    RelayoutIfTrue,
    /// `Activate`: open the DBusMenu when refused, else `ContextMenu` at
    /// the activate's point.
    MenuOnError((i32, i32)),
}

/// A registered item, read: its owner followed, its properties and menu
/// read (each call with its timeout). `None` when it cannot be.
async fn new_entry(
    conn: &zbus::Connection,
    bus: String,
    path: String,
    generation: u64,
) -> Option<Entry> {
    let id = format!("{bus}{path}");
    let dbus_proxy = zbus::fdo::DBusProxy::new(conn).await.ok()?;
    let name = zbus::names::BusName::try_from(bus.as_str()).ok()?;
    let owner = timed(async { Ok(dbus_proxy.get_name_owner(name).await?) })
        .await
        .ok()?
        .to_string();
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender("org.freedesktop.DBus")
        .and_then(|b| b.interface("org.freedesktop.DBus"))
        .and_then(|b| b.member("NameOwnerChanged"))
        .and_then(|b| b.arg(0, owner.as_str()))
        .map(|b| b.build())
        .ok()?;
    let gone = MessageStream::for_match_rule(rule, conn, Some(4))
        .await
        .ok()?;
    let look = match read_look(conn, &bus, &path).await {
        Ok(l) => l,
        Err(err) => {
            log::debug!("tray: {id} unreadable: {err}");
            return None;
        }
    };
    let mut e = Entry {
        bus,
        path,
        owner,
        generation,
        look,
        menu: MenuModel::default(),
        props_read: Reading::default(),
        menu_read: Reading::default(),
        menu_open: false,
        gone,
    };
    e.menu = read_menu(conn, &e.target()).await;
    Some(e)
}

impl Tray {
    async fn run(mut cx: Cx<Self>) -> Result<(), ServiceError> {
        let conn = match crate::bus::own_session(cx.buses()).await {
            Ok(c) => c,
            Err(e) => return crate::dbus::idle_without_bus(&mut cx, "session", e).await,
        };
        let host_name = own_host_name(&conn).await?;
        let (tx, mut rx) = mpsc::unbounded_channel();
        // The session's watcher's signals (when it is not ours).
        let mut watcher_signals =
            MessageStream::for_match_rule(signal_rule(WATCHER)?, &conn, Some(64)).await?;
        let mut item_signals =
            MessageStream::for_match_rule(signal_rule(ITEM)?, &conn, Some(256)).await?;
        let mut menu_signals =
            MessageStream::for_match_rule(signal_rule(MENU)?, &conn, Some(256)).await?;
        let dbus_proxy = zbus::fdo::DBusProxy::new(&conn).await?;
        let mut watcher_owner_changes = dbus_proxy
            .receive_name_owner_changed_with_args(&[(0, WATCHER)])
            .await?;
        let shared: Arc<Mutex<Vec<String>>> = Arc::default();
        // Dropped with the body: no task outlives the service.
        let mut host = Host {
            conn: conn.clone(),
            entries: BTreeMap::new(),
            adding: HashSet::new(),
            failed: Vec::new(),
            tasks: JoinSet::new(),
            generation: 0,
        };
        'session: loop {
            // Be the watcher when there is none; else register with it.
            // The interface is served before the name is asked for: an
            // app registering as soon as the name appears must find it.
            if let Ok(mut s) = shared.lock() {
                s.clear();
            }
            let served = conn
                .object_server()
                .at(
                    WATCHER_PATH,
                    Watcher {
                        items: shared.clone(),
                        tx: tx.clone(),
                    },
                )
                .await?;
            let flags = zbus::fdo::RequestNameFlags::DoNotQueue;
            let ours = matches!(
                conn.request_name_with_flags(WATCHER, flags.into()).await,
                Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner)
            );
            if !ours && served {
                conn.object_server()
                    .remove::<Watcher, _>(WATCHER_PATH)
                    .await?;
            }
            let watcher_owner = dbus_proxy
                .get_name_owner(WATCHER.try_into()?)
                .await
                .map(|o| o.to_string())
                .ok();
            host.entries.clear();
            host.adding.clear();
            host.failed.clear();
            if ours {
                if let Ok(emitter) = zbus::object_server::SignalEmitter::new(&conn, WATCHER_PATH) {
                    let _ = Watcher::status_notifier_host_registered(&emitter).await;
                }
            } else {
                let registered = timed(conn.call_method(
                    Some(WATCHER),
                    WATCHER_PATH,
                    Some(WATCHER),
                    "RegisterStatusNotifierHost",
                    &(host_name.as_str(),),
                ))
                .await;
                if let Err(e) = registered {
                    log::warn!("tray: the session's watcher refused our host: {e}");
                }
                let listed = timed(dbus::get(
                    &conn,
                    WATCHER,
                    WATCHER_PATH,
                    WATCHER,
                    "RegisteredStatusNotifierItems",
                ))
                .await
                .ok()
                .and_then(|v| Vec::<String>::try_from(v).ok())
                .unwrap_or_default();
                for service in listed {
                    host.add(&service, "");
                }
                // The items listed are shown at once (each read bounded by
                // its timeouts).
                while !host.adding.is_empty() {
                    match host.tasks.join_next().await {
                        Some(Ok(d)) => {
                            host.done(d);
                        }
                        Some(Err(_)) => {}
                        None => break,
                    }
                }
            }
            if !cx.update(|s| s.items = host.entries.values().map(Entry::item).collect()) {
                return Ok(());
            }
            cx.ready();
            loop {
                cx.room().await;
                let entries = &mut host.entries;
                let gone = std::future::poll_fn(|ctx| {
                    for (id, e) in entries.iter_mut() {
                        if let std::task::Poll::Ready(m) = e.gone.poll_next(ctx) {
                            return std::task::Poll::Ready((id.clone(), m.is_some()));
                        }
                    }
                    std::task::Poll::Pending
                });
                let changed = tokio::select! {
                    Some(d) = host.tasks.join_next(), if !host.tasks.is_empty() => {
                        let changed = match d {
                            Ok(d) => host.done(d),
                            Err(_) => false,
                        };
                        for id in std::mem::take(&mut host.failed) {
                            if ours {
                                unregistered(&conn, &id).await;
                            }
                        }
                        changed
                    }
                    r = rx.recv() => match r {
                        Some(Registry::Registered { service, sender }) => {
                            host.add(&service, &sender);
                            false
                        }
                        None => return Err(ServiceError("the tray watcher stopped".into())),
                    },
                    (id, _) = gone => {
                        // Its connection went: unregistered.
                        let removed = host.entries.remove(&id).is_some();
                        if ours {
                            unregistered(&conn, &id).await;
                        }
                        removed
                    }
                    o = watcher_owner_changes.next() => {
                        if o.is_none() {
                            return Err(ServiceError("the session bus connection ended".into()));
                        }
                        // The session's watcher went or was replaced: be
                        // it, or register with the new one.
                        if !ours {
                            continue 'session;
                        }
                        false
                    }
                    m = watcher_signals.next() => {
                        let Some(Ok(m)) = m else {
                            return Err(ServiceError("the session bus connection ended".into()));
                        };
                        let from_watcher = !ours
                            && m.header().sender().map(|s| s.to_string()) == watcher_owner;
                        if !from_watcher {
                            false
                        } else {
                            let service: String = m.body().deserialize().unwrap_or_default();
                            match dbus::member(&m).as_deref() {
                                Some("StatusNotifierItemRegistered") => {
                                    host.add(&service, "");
                                    false
                                }
                                Some("StatusNotifierItemUnregistered") => {
                                    let (bus, path) = parse_registration(&service, "");
                                    host.entries.remove(&format!("{bus}{path}")).is_some()
                                }
                                _ => false,
                            }
                        }
                    }
                    m = item_signals.next() => {
                        let Some(Ok(m)) = m else {
                            return Err(ServiceError("the session bus connection ended".into()));
                        };
                        // `NewIcon`, `NewTitle`, …: read it again.
                        if let Some(id) = host.find(&m, false) {
                            host.reread(&id);
                        }
                        false
                    }
                    m = menu_signals.next() => {
                        let Some(Ok(m)) = m else {
                            return Err(ServiceError("the session bus connection ended".into()));
                        };
                        let member = dbus::member(&m);
                        let relayout = matches!(member.as_deref(), Some("LayoutUpdated" | "ItemsPropertiesUpdated"));
                        if relayout && let Some(id) = host.find(&m, true) {
                            host.relayout(&id);
                        }
                        false
                    }
                    m = cx.recv() => match m {
                        None => return Ok(()),
                        Some(Msg::Action(a)) => host.act(a),
                        Some(_) => false,
                    },
                };
                if changed
                    && !cx.update(|s| s.items = host.entries.values().map(Entry::item).collect())
                {
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registrations_and_labels_parse() {
        assert_eq!(
            parse_registration(":1.4", ""),
            (":1.4".to_string(), ITEM_PATH.to_string())
        );
        assert_eq!(
            parse_registration("/org/ayatana/NotificationItem/x", ":1.9"),
            (
                ":1.9".to_string(),
                "/org/ayatana/NotificationItem/x".to_string()
            )
        );
        assert_eq!(
            parse_registration(":1.9/org/x", ""),
            (":1.9".to_string(), "/org/x".to_string())
        );
        // A notch down is -120 (KDE: positive up); up is +120.
        assert_eq!(scroll_delta(1.0), -120);
        assert_eq!(scroll_delta(-2.0), 240);
        assert_eq!(scroll_delta(0.25), -30);
        assert_eq!(scroll_delta(-0.001), 1, "at least one unit");
        assert_eq!(scroll_delta(0.0), 0);
        assert_eq!(scroll_delta(f64::NAN), 0);
        assert_eq!(scroll_delta(-1e30), i32::MAX);
        assert_eq!(strip_mnemonic("_Open"), "Open");
        assert_eq!(strip_mnemonic("Save__As"), "Save_As");
        let p = std::collections::HashMap::from([(
            "shortcut",
            Value::from(vec![vec!["Control", "S"]]),
        )]);
        let ctxt = zbus::zvariant::serialized::Context::new_dbus(zbus::zvariant::LE, 0);
        let bytes = zbus::zvariant::to_bytes(ctxt, &p).unwrap();
        let (p, _): (MenuProps, _) = bytes.deserialize().unwrap();
        assert_eq!(shortcut(&p).as_deref(), Some("Control+S"));
    }

    /// An item's properties as it would answer `GetAll`.
    fn item(pairs: &[(&str, &str)]) -> ItemProps {
        let p: std::collections::HashMap<&str, Value<'_>> =
            pairs.iter().map(|(k, v)| (*k, Value::from(*v))).collect();
        let ctxt = zbus::zvariant::serialized::Context::new_dbus(zbus::zvariant::LE, 0);
        let bytes = zbus::zvariant::to_bytes(ctxt, &p).unwrap();
        let (p, _): (ItemProps, _) = bytes.deserialize().unwrap();
        p
    }

    /// (public-release review) Any program on the session bus names an
    /// item's `IconThemePath` and its icon: the lookup stays inside that
    /// directory, and a name that is a path is not joined to it.
    #[test]
    fn an_items_icon_is_looked_for_only_inside_its_theme_path() {
        let dir = tempfile::tempdir().unwrap();
        let theme = dir.path().join("theme");
        let sized = theme.join("hicolor/22x22/apps");
        std::fs::create_dir_all(&sized).unwrap();
        std::fs::write(sized.join("app-tray.png"), b"").unwrap();
        let shows = |name: &str| {
            icon(&item(&[
                ("IconThemePath", theme.to_str().unwrap()),
                ("IconName", name),
            ]))
            .0
        };
        // The app's own icon, a few levels deep; a name it does not ship
        // is left to the icon theme.
        assert_eq!(
            themed_icon(&theme, "app-tray"),
            Some(sized.join("app-tray.png"))
        );
        assert_eq!(
            shows("app-tray"),
            sized.join("app-tray.png").to_str().unwrap()
        );
        assert_eq!(shows("network-wireless"), "network-wireless");

        // A name that is a path: absolute, it would replace the
        // directory; with `..`, leave it.
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.png"), b"").unwrap();
        let absolute = outside.join("secret");
        for name in [
            absolute.to_str().unwrap(),
            "../outside/secret",
            "hicolor/22x22/apps/app-tray",
            "..",
            ".",
            "",
        ] {
            assert!(!plain_name(name), "{name:?}");
            assert_eq!(themed_icon(&theme, name), None, "{name:?}");
        }
        // An item whose icon is a file's whole path still shows it, as
        // given (`image` takes a path).
        let whole = outside.join("secret.png");
        assert_eq!(shows(whole.to_str().unwrap()), whole.to_str().unwrap());

        // A directory that is a link is not entered: out of the tree, or
        // back up it.
        std::os::unix::fs::symlink(&outside, theme.join("zz-link")).unwrap();
        assert_eq!(themed_icon(&theme, "secret"), None);
        std::os::unix::fs::symlink(&theme, sized.join("up")).unwrap();
        assert_eq!(themed_icon(&theme, "no-such-icon"), None);
        // An icon that is a link to another is still one (themes name an
        // icon twice so).
        std::os::unix::fs::symlink(sized.join("app-tray.png"), sized.join("app-alias.png"))
            .unwrap();
        assert_eq!(
            themed_icon(&theme, "app-alias"),
            Some(sized.join("app-alias.png"))
        );
    }

    /// (public-release review) A theme path that is no icon directory
    /// (`/`, a home directory) is not read to its end: the lookup stops
    /// once it has read its count of entries.
    #[test]
    fn a_theme_path_is_searched_only_so_far() {
        let dir = tempfile::tempdir().unwrap();
        // One entry a level: `a`, `a/b`, `a/b/c`, and the icon in `c`.
        let deep = dir.path().join("a/b/c");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("deep.svg"), b"").unwrap();
        assert_eq!(
            themed_icon_within(dir.path(), "deep", 3),
            Some(deep.join("deep.svg"))
        );
        // Two entries read (`a`, then `b`): `c` is never listed.
        assert_eq!(themed_icon_within(dir.path(), "deep", 2), None);
        assert_eq!(themed_icon_within(dir.path(), "deep", 0), None);
        assert_eq!(themed_icon(dir.path(), "deep"), Some(deep.join("deep.svg")));
    }
}
