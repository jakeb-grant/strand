//! `notifications`: the shell's notification server on a private bus,
//! driven by a client the way apps do (`Notify`, `CloseNotification`),
//! with the store's popups, events and actions checked and the spec's
//! signals heard; and the name conflict with another server
//! (python-dbusmock's `notification_daemon` standing in for dunst or
//! mako) failing with a diagnostic that names it; and the history kept
//! across restarts in a temporary state directory (never the real
//! `$XDG_STATE_HOME`: every test sets [`notifications::set_config`]).

mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_lite::StreamExt;
use strand_core::Runtime;
use strand_services::notifications::{self, Date, NAME, Notification, PATH, Urgency};
use strand_services::testing::{DbusMock, PrivateBus};
use strand_services::{Data, ToData};
use support::*;
use zbus::zvariant::{SerializeValue, Value};

/// Every allocation of this binary counted, so a test can bound what one
/// call cost at its peak.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let now = LIVE.fetch_add(l.size(), Relaxed) + l.size();
        PEAK.fetch_max(now, Relaxed);
        unsafe { System.alloc(l) }
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

fn notify(
    tokio: &tokio::runtime::Runtime,
    conn: &zbus::Connection,
    replaces: u32,
    summary: &str,
    actions: &[&str],
    hints: HashMap<&str, Value<'_>>,
    timeout: i32,
) -> u32 {
    notify_as(
        tokio, conn, "Mail", replaces, summary, actions, hints, timeout,
    )
}

/// [`notify`] from the app `app`.
#[allow(clippy::too_many_arguments)]
fn notify_as(
    tokio: &tokio::runtime::Runtime,
    conn: &zbus::Connection,
    app: &str,
    replaces: u32,
    summary: &str,
    actions: &[&str],
    hints: HashMap<&str, Value<'_>>,
    timeout: i32,
) -> u32 {
    call(
        tokio,
        conn,
        NAME,
        PATH,
        NAME,
        "Notify",
        &(
            app,
            replaces,
            "mail-unread",
            summary,
            "You have <b>mail</b>",
            actions,
            hints,
            timeout,
        ),
    )
    .body()
    .deserialize()
    .unwrap()
}

fn popups(b: &strand_services::Builtin, rt: &Runtime) -> Vec<Notification> {
    b.notifications
        .cells()
        .popups
        .get_untracked(rt)
        .unwrap()
        .items()
        .iter()
        .map(|(_, n)| n.clone())
        .collect()
}

/// The server's signals, as `Closed id reason` / `Invoked id key` /
/// `Token id token`.
fn hear(tokio: &tokio::runtime::Runtime, conn: &zbus::Connection) -> Arc<Mutex<Vec<String>>> {
    let heard = Arc::new(Mutex::new(Vec::new()));
    let h = heard.clone();
    let conn = conn.clone();
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(NAME)
        .unwrap()
        .build();
    let mut stream = tokio
        .block_on(zbus::MessageStream::for_match_rule(rule, &conn, None))
        .unwrap();
    tokio.spawn(async move {
        while let Some(Ok(m)) = stream.next().await {
            let member = m
                .header()
                .member()
                .map(|m| m.to_string())
                .unwrap_or_default();
            let line = match member.as_str() {
                "NotificationClosed" => {
                    let (id, why): (u32, u32) = m.body().deserialize().unwrap();
                    format!("Closed {id} {why}")
                }
                "ActionInvoked" => {
                    let (id, key): (u32, String) = m.body().deserialize().unwrap();
                    format!("Invoked {id} {key}")
                }
                "NotificationReplied" => {
                    let (id, text): (u32, String) = m.body().deserialize().unwrap();
                    format!("Replied {id} {text}")
                }
                "ActivationToken" => {
                    let (id, token): (u32, String) = m.body().deserialize().unwrap();
                    format!("Token {id} {token}")
                }
                other => other.to_string(),
            };
            h.lock().unwrap().push(line);
        }
    });
    heard
}

fn wait_heard(heard: &Arc<Mutex<Vec<String>>>, line: &str) {
    assert!(
        strand_test_support::wait::within(
            Duration::from_secs(10),
            Duration::from_millis(10),
            || heard.lock().unwrap().iter().any(|l| l == line)
        ),
        "never heard {line}: {:?}",
        heard.lock().unwrap()
    );
}

#[test]
fn the_server_serves_the_spec_and_the_store() {
    let _serial = serial();
    history_in(None);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let heard = hear(&tokio, &conn);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    let received = Arc::new(Mutex::new(Vec::new()));
    let r = received.clone();
    b.notifications.dynamic().observe(Box::new(move |_, a| {
        if let strand_services::Applied::Event { args, .. } = a {
            r.lock().unwrap().push(args.clone());
        }
    }));
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));

    // What the server says about itself.
    let caps: Vec<String> = call(&tokio, &conn, NAME, PATH, NAME, "GetCapabilities", &())
        .body()
        .deserialize()
        .unwrap();
    for c in ["body", "body-markup", "actions"] {
        assert!(caps.iter().any(|x| x == c), "{caps:?}");
    }
    let info: (String, String, String, String) =
        call(&tokio, &conn, NAME, PATH, NAME, "GetServerInformation", &())
            .body()
            .deserialize()
            .unwrap();
    assert_eq!(info.0, "strand");
    assert_eq!(info.3, "1.2", "with ActivationToken (M5)");

    // A notification with a default action, a button, a critical
    // urgency, an image and a timeout.
    let image = Value::from((
        2i32,
        1i32,
        8i32,
        false,
        8i32,
        3i32,
        vec![255u8, 0, 0, 0, 255, 0, 0, 0],
    ));
    let before = chrono::Local::now().naive_local();
    let id = notify(
        &tokio,
        &conn,
        0,
        "Hello",
        &["default", "Open", "reply", "Reply"],
        HashMap::from([("urgency", Value::from(2u8)), ("image-data", image)]),
        4000,
    );
    assert!(id > 0);
    until(&rt, &s, "the popup", || popups(&b, &rt).len() == 1);
    let n = popups(&b, &rt).remove(0);
    assert_eq!(n.id, i64::from(id));
    assert_eq!(n.summary, "Hello");
    assert_eq!(&*n.body, "You have <b>mail</b>");
    assert_eq!(n.app.name, "Mail");
    assert_eq!(n.app.icon, "mail-unread");
    assert_eq!(n.urgency, Urgency::Critical);
    assert_eq!(n.timeout, Some(Duration::from_millis(4000)));
    // When it arrived, with its time of day to the minute (a
    // notification centre's "12:04"; m6-services).
    let after = chrono::Local::now().naive_local();
    let moment = |d: &Date| (d.year, d.month, d.day, d.hour, d.minute);
    assert!(
        n.time.hour.is_some() && n.time.minute.is_some(),
        "{:?}",
        n.time
    );
    assert!(
        moment(&Date::at(before)) <= moment(&n.time) && moment(&n.time) <= moment(&Date::at(after)),
        "{:?} not between {before} and {after}",
        n.time
    );
    assert_eq!(n.actions.len(), 1, "the default action is not a button");
    assert_eq!(n.actions[0].id, "reply");
    assert_eq!(n.actions[0].label, "Reply");
    let image = n.image.clone().unwrap();
    assert!(
        std::fs::read(&image).unwrap().starts_with(b"\x89PNG"),
        "{image}"
    );
    assert_eq!(b.notifications.cells().count.get_untracked(&rt), Ok(1));
    assert_eq!(received.lock().unwrap().len(), 1, "received fired once");
    assert_eq!(received.lock().unwrap()[0], vec![n.to_data()]);

    // The same id replaces it in place.
    let again = notify(&tokio, &conn, id, "Hello again", &[], HashMap::new(), -1);
    assert_eq!(again, id);
    until(&rt, &s, "the replacement", || {
        popups(&b, &rt)
            .first()
            .is_some_and(|n| n.summary == "Hello again")
    });
    assert_eq!(popups(&b, &rt).len(), 1);
    assert_eq!(
        popups(&b, &rt)[0].timeout,
        None,
        "-1 leaves it to the shell"
    );

    // A button: the sender hears it, the notification closes.
    let id2 = notify(
        &tokio,
        &conn,
        0,
        "Second",
        &["ok", "OK"],
        HashMap::new(),
        -1,
    );
    until(&rt, &s, "two popups", || popups(&b, &rt).len() == 2);
    let action = popups(&b, &rt)[1].actions[0].clone();
    b.notifications
        .dynamic()
        .action(
            &rt,
            "invoke",
            Some(&action.to_data()),
            &[],
            Default::default(),
        )
        .unwrap();
    wait_heard(&heard, &format!("Invoked {id2} ok"));
    wait_heard(&heard, &format!("Closed {id2} 2"));
    until(&rt, &s, "one popup", || popups(&b, &rt).len() == 1);

    // Expired: out of the popups, kept open in `all` (not closed yet).
    let first = popups(&b, &rt)[0].to_data();
    b.notifications
        .dynamic()
        .action(&rt, "expire", Some(&first), &[], Default::default())
        .unwrap();
    until(&rt, &s, "no popups", || popups(&b, &rt).is_empty());
    assert_eq!(b.notifications.cells().count.get_untracked(&rt), Ok(1));

    // The sender closes it: closed once, when it leaves `all`.
    call(&tokio, &conn, NAME, PATH, NAME, "CloseNotification", &(id,));
    wait_heard(&heard, &format!("Closed {id} 3"));
    until(&rt, &s, "none kept", || {
        b.notifications.cells().count.get_untracked(&rt) == Ok(0)
    });
    let closed = |id: u32| {
        heard
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.starts_with(&format!("Closed {id} ")))
            .count()
    };
    assert_eq!(closed(id), 1, "{:?}", heard.lock().unwrap());
    // Closing it again, or an id never given, is an error (the spec).
    for gone in [id, 9999] {
        let r = tokio.block_on(conn.call_method(
            Some(NAME),
            PATH,
            Some(NAME),
            "CloseNotification",
            &(gone,),
        ));
        assert!(r.is_err(), "closing {gone} succeeded");
    }

    // 0 is "never expire": `persistent`; an urgency sent as another
    // integer type still counts.
    let kept = notify(
        &tokio,
        &conn,
        0,
        "Kept",
        &[],
        HashMap::from([("urgency", Value::from(0i32))]),
        0,
    );
    until(&rt, &s, "the persistent one", || {
        popups(&b, &rt).iter().any(|n| n.id == i64::from(kept))
    });
    let k = popups(&b, &rt)
        .into_iter()
        .find(|n| n.id == i64::from(kept))
        .unwrap();
    assert!(k.persistent && k.timeout.is_none());
    assert_eq!(k.urgency, Urgency::Low);
    b.notifications
        .dynamic()
        .action(&rt, "dismiss", Some(&k.to_data()), &[], Default::default())
        .unwrap();
    wait_heard(&heard, &format!("Closed {kept} 2"));
    assert_eq!(closed(id2), 1, "{:?}", heard.lock().unwrap());
    until(&rt, &s, "none kept", || {
        b.notifications.cells().count.get_untracked(&rt) == Ok(0)
    });

    // Do not disturb: kept, not shown, unless critical.
    b.notifications
        .dynamic()
        .write(&rt, 3, &[], Data::Bool(true))
        .unwrap();
    rt.flush();
    let quiet = notify(&tokio, &conn, 0, "Quiet", &[], HashMap::new(), -1);
    let loud = notify(
        &tokio,
        &conn,
        0,
        "Loud",
        &[],
        HashMap::from([("urgency", Value::from(2u8))]),
        -1,
    );
    until(&rt, &s, "both kept", || {
        b.notifications.cells().count.get_untracked(&rt) == Ok(2)
    });
    let shown: Vec<i64> = popups(&b, &rt).iter().map(|n| n.id).collect();
    assert_eq!(shown, [i64::from(loud)], "only the critical one shows");
    assert_eq!(received.lock().unwrap().len(), 6, "received fires for each");

    // Activate: its default action (none here: nothing invoked), closed.
    let l = popups(&b, &rt)[0].to_data();
    b.notifications
        .dynamic()
        .action(&rt, "activate", Some(&l), &[], Default::default())
        .unwrap();
    wait_heard(&heard, &format!("Closed {loud} 2"));
    // Clear: every one closes.
    b.notifications
        .dynamic()
        .action(&rt, "clear", None, &[], Default::default())
        .unwrap();
    wait_heard(&heard, &format!("Closed {quiet} 2"));
    until(&rt, &s, "cleared", || {
        b.notifications.cells().count.get_untracked(&rt) == Ok(0)
    });
    assert!(
        !heard
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with("Invoked") && l.ends_with("default")),
        "no default action was offered: {:?}",
        heard.lock().unwrap()
    );
    assert!(s.take_diagnostics().is_empty());
    // Exactly one NotificationClosed per notification.
    for n in [id, id2, kept, quiet, loud] {
        assert_eq!(closed(n), 1, "{n}: {:?}", heard.lock().unwrap());
    }

    // Stopped: the name is released with its connection.
    b.notifications.release(&rt);
    s.shutdown();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let dbus = tokio.block_on(zbus::fdo::DBusProxy::new(&conn)).unwrap();
    while tokio
        .block_on(dbus.name_has_owner(NAME.try_into().unwrap()))
        .unwrap()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the name stayed owned"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `all` keeps 1,000 notifications (owner, 2026-10-10: a bound on a
/// client sending in a loop, not the memory budget's 100; decisions.md
/// m4-owner-docs), the oldest beyond it closing as expired, and lying
/// pictures are refused.
/// (services-round) A notification's progress (`value`, a percentage),
/// category and desktop entry hints; while the program offers replies,
/// an `inline-reply` action is no button but `can_reply`, and
/// `n.reply(text)` sends KDE's `NotificationReplied` and closes it; one
/// without it takes no reply. The reply and the closing go to the sender
/// alone: another peer listening for the server's signals hears neither.
/// (bead #20) `can_activate` says whether a `default` action was given.
#[test]
fn hints_and_inline_replies() {
    let _serial = serial();
    history_in(None);
    notifications::offer_replies(true);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let heard = hear(&tokio, &conn);
    let other = connect(&tokio, &bus.address);
    let overheard = hear(&tokio, &other);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));
    let caps: Vec<String> = call(&tokio, &conn, NAME, PATH, NAME, "GetCapabilities", &())
        .body()
        .deserialize()
        .unwrap();
    assert!(caps.iter().any(|c| c == "inline-reply"), "{caps:?}");

    let id = notify(
        &tokio,
        &conn,
        0,
        "Copying",
        &["inline-reply", "Reply", "ok", "OK", "default", "Open"],
        HashMap::from([
            ("value", Value::from(42i32)),
            ("category", Value::from("transfer")),
            ("desktop-entry", Value::from("org.gnome.Nautilus")),
        ]),
        -1,
    );
    until(&rt, &s, "the popup", || popups(&b, &rt).len() == 1);
    let n = popups(&b, &rt).remove(0);
    assert_eq!(n.progress, Some(0.42));
    assert_eq!(n.category.as_deref(), Some("transfer"));
    assert_eq!(n.desktop_entry.as_deref(), Some("org.gnome.Nautilus"));
    assert!(n.can_reply);
    assert!(n.can_activate, "it gave a default action");
    let buttons: Vec<&str> = n.actions.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(buttons, ["ok"], "the reply is no button");

    // Progress moves by replacement; past 100 is whole.
    notify(
        &tokio,
        &conn,
        id,
        "Copying",
        &["inline-reply", "Reply"],
        HashMap::from([("value", Value::from(140u32))]),
        -1,
    );
    until(&rt, &s, "the progress", || {
        popups(&b, &rt)
            .first()
            .is_some_and(|n| n.progress == Some(1.0) && n.category.is_none())
    });

    let item = popups(&b, &rt)[0].to_data();
    b.notifications
        .dynamic()
        .action(
            &rt,
            "reply",
            Some(&item),
            &[Data::text("on my way")],
            Default::default(),
        )
        .unwrap();
    wait_heard(&heard, &format!("Replied {id} on my way"));
    wait_heard(&heard, &format!("Closed {id} 2"));
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        overheard.lock().unwrap().is_empty(),
        "another peer hears nothing: {:?}",
        overheard.lock().unwrap()
    );

    // No `inline-reply`: no reply, and it stays.
    let plain = notify(&tokio, &conn, 0, "Plain", &[], HashMap::new(), -1);
    until(&rt, &s, "the plain one", || popups(&b, &rt).len() == 1);
    let n = popups(&b, &rt).remove(0);
    assert!(!n.can_reply && n.progress.is_none());
    assert!(!n.can_activate, "it gave no default action");
    b.notifications
        .dynamic()
        .action(
            &rt,
            "reply",
            Some(&n.to_data()),
            &[Data::text("hello")],
            Default::default(),
        )
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    s.pump(&rt);
    assert_eq!(popups(&b, &rt).len(), 1);
    assert!(
        !heard
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with(&format!("Replied {plain} "))),
        "{:?}",
        heard.lock().unwrap()
    );
    s.shutdown();
}

/// (audit-notify-sender) A replacement from another peer (`notify-send
/// -r` from a new process) keeps the id and shows the new content, and the
/// first sender is told its notification closed (reason 3): what is done
/// with the popup from then on (a reply typed into it) goes to the peer
/// whose content it shows, and the first sender is never left holding an
/// id whose signals another peer now hears. Another peer's
/// `CloseNotification` closes one, as the spec allows, and its sender
/// alone is told.
#[test]
fn a_replacement_by_another_peer_closes_the_first_senders_notification() {
    let _serial = serial();
    history_in(None);
    notifications::offer_replies(true);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let first = connect(&tokio, &bus.address);
    let heard_first = hear(&tokio, &first);
    let other = connect(&tokio, &bus.address);
    let heard_other = hear(&tokio, &other);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));

    let reply = ["inline-reply", "Reply"];
    let id = notify(&tokio, &first, 0, "Hi", &reply, HashMap::new(), -1);
    until(&rt, &s, "the popup", || popups(&b, &rt).len() == 1);
    let again = notify(&tokio, &other, id, "Replaced", &reply, HashMap::new(), -1);
    assert_eq!(again, id, "another peer's replacement keeps the id");
    until(&rt, &s, "the replacement", || {
        popups(&b, &rt)
            .first()
            .is_some_and(|n| n.summary == "Replaced")
    });
    wait_heard(&heard_first, &format!("Closed {id} 3"));

    let item = popups(&b, &rt)[0].to_data();
    b.notifications
        .dynamic()
        .action(
            &rt,
            "reply",
            Some(&item),
            &[Data::text("typed")],
            Default::default(),
        )
        .unwrap();
    wait_heard(&heard_other, &format!("Replied {id} typed"));
    wait_heard(&heard_other, &format!("Closed {id} 2"));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        *heard_first.lock().unwrap(),
        [format!("Closed {id} 3")],
        "the first sender hears its closing alone"
    );

    let mine = notify(&tokio, &first, 0, "Mine", &[], HashMap::new(), -1);
    until(&rt, &s, "the second popup", || {
        popups(&b, &rt).iter().any(|n| n.id == i64::from(mine))
    });
    call(
        &tokio,
        &other,
        NAME,
        PATH,
        NAME,
        "CloseNotification",
        &(mine,),
    );
    wait_heard(&heard_first, &format!("Closed {mine} 3"));
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        !heard_other
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with(&format!("Closed {mine} "))),
        "{:?}",
        heard_other.lock().unwrap()
    );
    s.shutdown();
}

/// (audit-notify-sender) A `Notify` replacing an id whose
/// `CloseNotification` was sent just before it (both read before the
/// server closes it) is a new notification under that id, its sender
/// recorded: its buttons are heard, where they went nowhere.
#[test]
fn a_replacement_queued_behind_its_close_is_its_senders() {
    let _serial = serial();
    history_in(None);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let heard = hear(&tokio, &conn);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));

    // The close may be applied before the `Notify` is read, which then
    // makes a new id: tried until both are read first.
    for _ in 0..20 {
        let id = notify(&tokio, &conn, 0, "First", &[], HashMap::new(), -1);
        until(&rt, &s, "the first", || {
            all(&b, &rt).iter().any(|n| n.id == i64::from(id))
        });
        let close = (id,);
        let replace = (
            "Mail",
            id,
            "",
            "Second",
            "",
            vec!["open", "Open"],
            HashMap::<&str, Value<'_>>::new(),
            -1i32,
        );
        let (closed, again) = tokio.block_on(async {
            tokio::join!(
                conn.call_method(Some(NAME), PATH, Some(NAME), "CloseNotification", &close),
                conn.call_method(Some(NAME), PATH, Some(NAME), "Notify", &replace),
            )
        });
        closed.unwrap();
        let again: u32 = again.unwrap().body().deserialize().unwrap();
        wait_heard(&heard, &format!("Closed {id} 3"));
        // Read in the other order, the replacement is closed in turn.
        let shown = strand_test_support::wait::within(
            Duration::from_secs(2),
            Duration::from_millis(5),
            || {
                s.pump(&rt);
                rt.flush();
                all(&b, &rt)
                    .iter()
                    .any(|n| n.id == i64::from(again) && n.summary == "Second")
            },
        );
        if again != id || !shown {
            continue;
        }
        let n = all(&b, &rt)
            .into_iter()
            .find(|n| n.id == i64::from(id))
            .unwrap();
        b.notifications
            .dynamic()
            .action(
                &rt,
                "invoke",
                Some(&n.actions[0].to_data()),
                &[],
                Default::default(),
            )
            .unwrap();
        wait_heard(&heard, &format!("Invoked {id} open"));
        wait_heard(&heard, &format!("Closed {id} 2"));
        s.shutdown();
        return;
    }
    panic!("the close was applied before the replacement was read every time");
}

/// (services-round) A program that names neither `can_reply` nor
/// `reply` shows no reply field, so the server does not advertise
/// `inline-reply` (an app told of it drops its own "Reply" button), and
/// an `inline-reply` action an app sends anyway is an ordinary button.
#[test]
fn no_reply_field_no_inline_reply() {
    let _serial = serial();
    history_in(None);
    notifications::offer_replies(false);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));
    let caps: Vec<String> = call(&tokio, &conn, NAME, PATH, NAME, "GetCapabilities", &())
        .body()
        .deserialize()
        .unwrap();
    assert!(!caps.iter().any(|c| c == "inline-reply"), "{caps:?}");
    assert!(caps.iter().any(|c| c == "actions"), "{caps:?}");
    notify(
        &tokio,
        &conn,
        0,
        "Chat",
        &["inline-reply", "Reply"],
        HashMap::new(),
        -1,
    );
    until(&rt, &s, "the popup", || popups(&b, &rt).len() == 1);
    let n = popups(&b, &rt).remove(0);
    assert!(!n.can_reply);
    let buttons: Vec<&str> = n.actions.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(buttons, ["inline-reply"], "a button like any other");
    s.shutdown();
}

/// (audit-notify-bounds) An action's key is what `ActionInvoked` sends
/// back, so one longer than the cap is left out whole rather than cut
/// into a key its sender never registered; the label is cut.
#[test]
fn an_action_with_an_overlong_key_is_left_out() {
    let _serial = serial();
    history_in(None);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));
    let long = format!("open:{}", "k".repeat(notifications::MAX_ACTION_TEXT));
    let same_start = format!("{long}-other");
    let label = "L".repeat(2 * notifications::MAX_ACTION_TEXT);
    notify(
        &tokio,
        &conn,
        0,
        "Keys",
        &[&long, "Long", &same_start, "Long too", "ok", &label],
        HashMap::new(),
        -1,
    );
    until(&rt, &s, "the popup", || popups(&b, &rt).len() == 1);
    let n = popups(&b, &rt).remove(0);
    let buttons: Vec<&str> = n.actions.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(buttons, ["ok"], "no key is cut");
    assert_eq!(n.actions[0].label.len(), notifications::MAX_ACTION_TEXT);
    s.shutdown();
}

#[test]
fn history_is_bounded_and_lying_pictures_are_refused() {
    let _serial = serial();
    history_in(None);
    use strand_services::notifications::KEPT;
    // Written out, not `KEPT`: a smaller bound must fail here.
    const HISTORY: usize = 1_000;
    assert_eq!(KEPT, HISTORY);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let heard = hear(&tokio, &conn);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));

    // image-data claiming 100000x100000 pixels in four bytes: answered,
    // shown without the picture, and the server lives on.
    let liar = Value::from((100_000i32, 100_000i32, 0i32, true, 8i32, 4i32, vec![0u8; 4]));
    let lied = notify(
        &tokio,
        &conn,
        0,
        "Liar",
        &[],
        HashMap::from([("image-data", liar)]),
        -1,
    );
    until(&rt, &s, "the liar's notification", || {
        popups(&b, &rt).iter().any(|n| n.id == i64::from(lied))
    });
    assert_eq!(popups(&b, &rt)[0].image, None);

    // A picture of its own on the first kept one: its file goes with it.
    // (Pixels no other test in this binary sends: the files are
    // content-addressed per process, and a parallel test's handle on the
    // same picture would keep the file.)
    let image = Value::from((1i32, 1i32, 4i32, true, 8i32, 4i32, vec![201u8, 77, 13, 255]));
    let pictured = notify(
        &tokio,
        &conn,
        0,
        "Pictured",
        &[],
        HashMap::from([("image-data", image)]),
        -1,
    );
    until(&rt, &s, "the picture", || {
        popups(&b, &rt)
            .iter()
            .any(|n| n.id == i64::from(pictured) && n.image.is_some())
    });
    let file = popups(&b, &rt)
        .into_iter()
        .find(|n| n.id == i64::from(pictured))
        .and_then(|n| n.image)
        .unwrap();
    assert!(std::path::Path::new(&file).exists());

    // 1,010 more: the oldest close as expired, and `all` holds 1,000.
    let mut sent = vec![lied, pictured];
    for i in 0..HISTORY + 10 {
        let id = notify(&tokio, &conn, 0, &format!("n{i}"), &[], HashMap::new(), -1);
        sent.push(id);
    }
    let last = sent[sent.len() - 1];
    // It arrives, and the oldest close in the update after.
    until(&rt, &s, "the last one, and the oldest gone", || {
        popups(&b, &rt)
            .last()
            .is_some_and(|n| n.id == i64::from(last))
            && b.notifications.cells().count.get_untracked(&rt) == Ok(HISTORY as i64)
    });
    // (review) Of them the newest 100 are up: a shell goes through the popups
    // for each that arrives.
    let up = popups(&b, &rt);
    assert_eq!(up.len(), 100);
    assert_eq!(up[0].id, i64::from(last) - 99);
    // Each sender is told after its notification has left `all`.
    let oldest: Vec<String> = sent[..12].iter().map(|n| format!("Closed {n} 1")).collect();
    wait_heard(&heard, &oldest[11]);
    assert_eq!(*heard.lock().unwrap(), oldest, "the 12 oldest closed");
    until(&rt, &s, "the picture's file removed", || {
        !std::path::Path::new(&file).exists()
    });
    s.shutdown();
}

/// (audit-byte-arrays) An 8 MiB `image-data` costs a few copies of its
/// bytes at the peak, from the call to the picture shown, where a `Value`
/// a byte cost 60 or more times its size (half a GiB) on the services
/// thread before anything looked at it; one of another shape is left out
/// and the notification is still shown.
#[test]
fn image_data_costs_its_bytes_and_a_mistyped_one_is_left_out() {
    let _serial = serial();
    history_in(None);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));

    const W: i32 = 1024;
    const H: i32 = 2048;
    let pixels: Vec<u8> = (0..W * H * 4).map(|i| (i % 251) as u8).collect();
    // Sent as bytes: a `Value` here would cost this side what it cost
    // the server.
    let image = SerializeValue(&(W, H, W * 4, true, 8i32, 4i32, &pixels));
    let hints = HashMap::from([("image-data", image)]);
    let base = LIVE.load(Relaxed);
    PEAK.store(base, Relaxed);
    let big: u32 = call(
        &tokio,
        &conn,
        NAME,
        PATH,
        NAME,
        "Notify",
        &("Viewer", 0u32, "", "Big", "", &[] as &[&str], hints, -1i32),
    )
    .body()
    .deserialize()
    .unwrap();
    until(&rt, &s, "the big picture", || {
        popups(&b, &rt)
            .iter()
            .any(|n| n.id == i64::from(big) && n.image.is_some())
    });
    let peak = PEAK.load(Relaxed).saturating_sub(base);
    assert!(
        peak < 16 * pixels.len(),
        "{} MiB of pixels peaked at {} MiB",
        pixels.len() >> 20,
        peak >> 20
    );

    // image-data of another shape: left out, the rest read.
    let mistyped = notify(
        &tokio,
        &conn,
        0,
        "Mistyped",
        &[],
        HashMap::from([
            ("image-data", Value::from((1i32, 2i32))),
            ("urgency", Value::from(2u8)),
        ]),
        -1,
    );
    until(&rt, &s, "the mistyped one", || {
        popups(&b, &rt).iter().any(|n| n.id == i64::from(mistyped))
    });
    let n = popups(&b, &rt)
        .into_iter()
        .find(|n| n.id == i64::from(mistyped))
        .unwrap();
    assert_eq!(n.image, None);
    assert_eq!(n.urgency, Urgency::Critical);
    s.shutdown();
}

#[test]
fn another_notification_server_fails_clearly() {
    let _serial = serial();
    history_in(None);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    // dunst or mako, played by python-dbusmock.
    let Some(other) = DbusMock::start(&bus, "notification_daemon", false, None, NAME) else {
        return;
    };
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    b.notifications.acquire(&rt);
    let d = std::cell::RefCell::new(Vec::new());
    until(&rt, &s, "the notice", || {
        d.borrow_mut().extend(s.take_diagnostics());
        !d.borrow().is_empty()
    });
    let d = d.into_inner();
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].service, "notifications");
    assert!(
        d[0].notice && !d[0].resolved,
        "for the overlay: the user must act"
    );
    let msg = d[0].to_string();
    // The owner's process, by pid and command name.
    let pid = other.pid();
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap();
    assert!(msg.contains(&format!("(pid {pid})")), "{msg}");
    assert!(msg.contains(&format!("`{}`", comm.trim())), "{msg}");
    // Not a systemd user service (no systemd on the private bus): the
    // exact process is named for kill (python-dbusmock is an
    // interpreter: no pkill, which would stop every script it runs), and
    // the activation override given.
    assert!(msg.contains(&format!("`kill {pid}`")), "{msg}");
    assert!(!msg.contains("pkill"), "{msg}");
    assert!(!msg.contains("systemctl"), "{msg}");
    assert!(msg.contains("dbus-1/services"), "{msg}");
    assert!(msg.contains(NAME), "{msg}");
    // The other server keeps the name: no second server. The run waits
    // for the name, polling nothing: no timer, no restart.
    assert!(bus.wait_for_name(NAME, Duration::from_millis(100)));
    assert!(b.notifications.running());
    assert_eq!(rt.next_deadline(), None, "no retry timer");
    std::thread::sleep(Duration::from_millis(1500));
    s.pump(&rt);
    assert_eq!(b.notifications.starts(), 1, "not restarted");
    assert!(s.take_diagnostics().is_empty(), "reported once");
    // The other daemon stops: the name is taken over at once.
    let stopped = std::time::Instant::now();
    drop(other);
    until(&rt, &s, "the notice resolved", || {
        let d = s.take_diagnostics();
        assert!(d.iter().all(|d| d.resolved), "{d:?}");
        !d.is_empty()
    });
    let took = stopped.elapsed();
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));
    assert_eq!(b.notifications.starts(), 1, "the same run");
    // It serves: a notification arrives.
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    notify(&tokio, &conn, 0, "Taken over", &[], HashMap::new(), -1);
    until(&rt, &s, "the notification", || {
        popups(&b, &rt).iter().any(|n| n.summary == "Taken over")
    });
    s.shutdown();
    let mut gates = strand_test_support::gate::Gates::default();
    gates.check(took < Duration::from_secs(3), || {
        format!("took the name over in {took:?}")
    });
    gates.hold();
}

/// The server stops (nobody read `notifications` for 5 s) and starts
/// again: what the first run held was closed with it (one
/// `NotificationClosed`, reason 3, before the name went), and the new run
/// starts with none, so an id it hands out again never names an old
/// notification.
#[test]
fn a_restarted_server_starts_with_no_notifications() {
    let _serial = serial();
    history_in(None);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let heard = hear(&tokio, &conn);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));
    let image = Value::from((1i32, 1i32, 4i32, true, 8i32, 4i32, vec![1u8, 2, 3, 4]));
    let first = notify(
        &tokio,
        &conn,
        0,
        "First",
        &[],
        HashMap::from([("image-data", image)]),
        -1,
    );
    until(&rt, &s, "the first", || {
        popups(&b, &rt).iter().any(|n| n.image.is_some())
    });
    // Its last reader leaves; past the grace the server stops.
    b.notifications.release(&rt);
    rt.tick(strand_services::STOP_GRACE + Duration::from_secs(1));
    until(&rt, &s, "stopped", || !b.notifications.running());
    wait_heard(&heard, &format!("Closed {first} 3"));
    // A reader again: a new server, with nothing from the old one.
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));
    assert_eq!(b.notifications.cells().count.get_untracked(&rt), Ok(0));
    assert!(popups(&b, &rt).is_empty());
    let second = notify(&tokio, &conn, 0, "Second", &[], HashMap::new(), -1);
    until(&rt, &s, "the second", || popups(&b, &rt).len() == 1);
    let all: Vec<(i64, String)> = b
        .notifications
        .cells()
        .all
        .get_untracked(&rt)
        .unwrap()
        .items()
        .iter()
        .map(|(_, n)| (n.id, n.summary.clone()))
        .collect();
    assert_eq!(all, [(i64::from(second), "Second".to_string())]);
    // The old id names nothing on this server (it was closed).
    let closed = heard
        .lock()
        .unwrap()
        .iter()
        .filter(|l| *l == &format!("Closed {first} 3"))
        .count();
    assert_eq!(closed, 1, "closed once: {:?}", heard.lock().unwrap());
    assert!(s.take_diagnostics().is_empty());
    s.shutdown();
}

/// strand exiting (`Services::shutdown`) closes what the server holds:
/// one `NotificationClosed` (reason 3) each, sent before the services'
/// runtime goes.
#[test]
fn shutdown_closes_the_notifications_still_open() {
    let _serial = serial();
    history_in(None);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let heard = hear(&tokio, &conn);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));
    let one = notify(&tokio, &conn, 0, "One", &[], HashMap::new(), -1);
    let two = notify(&tokio, &conn, 0, "Two", &[], HashMap::new(), 0);
    until(&rt, &s, "both", || popups(&b, &rt).len() == 2);
    s.shutdown();
    wait_heard(&heard, &format!("Closed {one} 3"));
    wait_heard(&heard, &format!("Closed {two} 3"));
}

/// (audit-notify-sender) A replacement from another peer still queued
/// behind the body's work (pictures being written) when strand exits:
/// its sender was answered with the id, so it is told the id closed too,
/// as is the first sender.
#[test]
fn shutdown_tells_a_queued_replacements_sender() {
    let _serial = serial();
    history_in(None);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let first = connect(&tokio, &bus.address);
    let heard_first = hear(&tokio, &first);
    let other = connect(&tokio, &bus.address);
    let heard_other = hear(&tokio, &other);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));
    let id = notify(&tokio, &first, 0, "Hi", &[], HashMap::new(), -1);
    until(&rt, &s, "the popup", || popups(&b, &rt).len() == 1);
    // The body is kept busy writing pictures, the replacement behind them.
    const W: i32 = 2048;
    const H: i32 = 2048;
    let pixels: Vec<u8> = (0..W * H * 4).map(|i| (i % 251) as u8).collect();
    for _ in 0..notifications::IMAGES_QUEUED - 1 {
        let image = SerializeValue(&(W, H, W * 4, true, 8i32, 4i32, &pixels));
        let hints = HashMap::from([("image-data", image)]);
        let _: u32 = call(
            &tokio,
            &first,
            NAME,
            PATH,
            NAME,
            "Notify",
            &("Viewer", 0u32, "", "Big", "", &[] as &[&str], hints, -1i32),
        )
        .body()
        .deserialize()
        .unwrap();
    }
    let again = notify(&tokio, &other, id, "Replaced", &[], HashMap::new(), -1);
    assert_eq!(again, id);
    s.shutdown();
    wait_heard(&heard_first, &format!("Closed {id} 3"));
    wait_heard(&heard_other, &format!("Closed {id} 3"));
}

/// (M5) A handler's press: surface 2, serial 77, invocation `n`.
fn pressed(invocation: u64) -> strand_core::ActionCtx {
    strand_core::ActionCtx {
        input: Some(strand_core::InputCtx {
            surface: 2,
            serial: 77,
        }),
        invocation,
    }
}

/// (M5) A token source answering `tok-<surface>-<serial>` after `after`.
fn tokens_after(after: Duration) -> strand_services::activation::TokenSource {
    Arc::new(move |surface, serial| {
        Box::pin(async move {
            tokio::time::sleep(after).await;
            Some(format!("tok-{surface}-{serial}"))
        })
    })
}

/// The lines heard about notification `id`, in order.
fn heard_of(heard: &Arc<Mutex<Vec<String>>>, id: u32) -> Vec<String> {
    heard
        .lock()
        .unwrap()
        .iter()
        .filter(|l| l.split(' ').nth(1) == Some(&id.to_string()))
        .cloned()
        .collect()
}

/// (review) What the bus sends waits while the shell is behind; the
/// shell's own actions do not.
#[test]
fn an_action_is_taken_while_arrivals_wait() {
    let _serial = serial();
    history_in(None);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let heard = hear(&tokio, &conn);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));
    // No pump from here on: the shell is busy, and falls behind.
    for i in 0..100 {
        let summary = format!("n{i}");
        notify(&tokio, &conn, 0, &summary, &[], HashMap::new(), -1);
    }
    std::thread::sleep(Duration::from_millis(500));
    b.notifications
        .dynamic()
        .action(&rt, "clear", None, &[], Default::default())
        .unwrap();
    wait_heard(&heard, "Closed 1 2");
    s.shutdown();
}

/// (M5, S-platform) Spec 1.2: an `invoke` or `activate` from a handler
/// a press started sends `ActivationToken` with the press's token before
/// `ActionInvoked`; one from no press (an IPC call, a timer) sends none.
#[test]
fn activation_token_precedes_action_invoked() {
    let _serial = serial();
    history_in(None);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let heard = hear(&tokio, &conn);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    s.set_token_source(Some(tokens_after(Duration::from_millis(20))));
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));
    let id = notify(
        &tokio,
        &conn,
        0,
        "Button",
        &["reply", "Reply"],
        HashMap::new(),
        -1,
    );
    let def = notify(
        &tokio,
        &conn,
        0,
        "Default",
        &["default", "Open"],
        HashMap::new(),
        -1,
    );
    let plain = notify(&tokio, &conn, 0, "Plain", &["ok", "OK"], HashMap::new(), -1);
    until(&rt, &s, "three popups", || popups(&b, &rt).len() == 3);
    let all = popups(&b, &rt);
    let find = |id: u32| all.iter().find(|n| n.id == i64::from(id)).unwrap().clone();

    let reply = find(id).actions[0].to_data();
    let d = b.notifications.dynamic();
    d.action(&rt, "invoke", Some(&reply), &[], pressed(11))
        .unwrap();
    wait_heard(&heard, &format!("Closed {id} 2"));
    assert_eq!(
        heard_of(&heard, id),
        [
            format!("Token {id} tok-2-77"),
            format!("Invoked {id} reply"),
            format!("Closed {id} 2"),
        ]
    );

    d.action(
        &rt,
        "activate",
        Some(&find(def).to_data()),
        &[],
        pressed(12),
    )
    .unwrap();
    wait_heard(&heard, &format!("Closed {def} 2"));
    assert_eq!(
        heard_of(&heard, def),
        [
            format!("Token {def} tok-2-77"),
            format!("Invoked {def} default"),
            format!("Closed {def} 2"),
        ]
    );

    // No press: no token, and no wait for one.
    let ok = find(plain).actions[0].to_data();
    d.action(&rt, "invoke", Some(&ok), &[], Default::default())
        .unwrap();
    wait_heard(&heard, &format!("Closed {plain} 2"));
    assert_eq!(
        heard_of(&heard, plain),
        [format!("Invoked {plain} ok"), format!("Closed {plain} 2")]
    );
    assert!(s.take_diagnostics().is_empty());
}

/// (M5, S-platform) The ordering rule: `a.invoke(); n.dismiss()` in one
/// handler reaches the server in that order while the invoke waits for
/// its token (a dismiss sent at once would close the notification
/// first, and the invoke would then find nothing). A token that never
/// comes holds the invoke 200 ms; it then goes without one, the dismiss
/// still behind it.
#[test]
fn invoke_then_dismiss_keeps_order_while_waiting_for_a_token() {
    let _serial = serial();
    history_in(None);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let heard = hear(&tokio, &conn);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    s.set_token_source(Some(tokens_after(Duration::from_millis(100))));
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));
    // Resident: invoking it leaves it open, so the dismiss closes it.
    let resident = || HashMap::from([("resident", Value::from(true))]);
    let first = notify(&tokio, &conn, 0, "One", &["go", "Go"], resident(), -1);
    let second = notify(&tokio, &conn, 0, "Two", &["go", "Go"], resident(), -1);
    until(&rt, &s, "two popups", || popups(&b, &rt).len() == 2);
    let all = popups(&b, &rt);
    let find = |id: u32| all.iter().find(|n| n.id == i64::from(id)).unwrap().clone();
    let d = b.notifications.dynamic();

    let n = find(first);
    d.action(
        &rt,
        "invoke",
        Some(&n.actions[0].to_data()),
        &[],
        pressed(21),
    )
    .unwrap();
    d.action(&rt, "dismiss", Some(&n.to_data()), &[], pressed(21))
        .unwrap();
    wait_heard(&heard, &format!("Closed {first} 2"));
    assert_eq!(
        heard_of(&heard, first),
        [
            format!("Token {first} tok-2-77"),
            format!("Invoked {first} go"),
            format!("Closed {first} 2"),
        ]
    );

    // A compositor that never answers: the bound, then on in order.
    s.set_token_source(Some(Arc::new(|_, _| Box::pin(std::future::pending()))));
    let n = find(second);
    let start = std::time::Instant::now();
    d.action(
        &rt,
        "invoke",
        Some(&n.actions[0].to_data()),
        &[],
        pressed(22),
    )
    .unwrap();
    d.action(&rt, "dismiss", Some(&n.to_data()), &[], pressed(22))
        .unwrap();
    wait_heard(&heard, &format!("Closed {second} 2"));
    let took = start.elapsed();
    assert!(
        took >= strand_services::activation::TOKEN_WAIT,
        "the invoke waited for its token: {took:?}"
    );
    assert_eq!(
        heard_of(&heard, second),
        [format!("Invoked {second} go"), format!("Closed {second} 2")]
    );
    assert!(s.take_diagnostics().is_empty());
}

/// Tests here share the process-wide history config (and a stopped
/// server's last save): one at a time.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The services started from now on remember into `dir` (`None`:
/// nothing is remembered, never the real `$XDG_STATE_HOME`).
fn history_in(dir: Option<&std::path::Path>) {
    notifications::set_config(Some(notifications::Config {
        state: dir.map(std::path::Path::to_path_buf),
    }));
}

/// (bead #21) `all` lists what is kept in the order it arrived, oldest
/// first, as its schema says; a replacement keeps its place.
#[test]
fn all_is_oldest_first() {
    let _serial = serial();
    history_in(None);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));
    let first = notify(&tokio, &conn, 0, "First", &[], HashMap::new(), -1);
    notify(&tokio, &conn, 0, "Second", &[], HashMap::new(), -1);
    notify(&tokio, &conn, 0, "Third", &[], HashMap::new(), -1);
    let summaries = || -> Vec<String> { all(&b, &rt).iter().map(|n| n.summary.clone()).collect() };
    until(&rt, &s, "all three", || all(&b, &rt).len() == 3);
    assert_eq!(summaries(), ["First", "Second", "Third"]);
    notify(&tokio, &conn, first, "First again", &[], HashMap::new(), -1);
    until(&rt, &s, "the replacement", || {
        all(&b, &rt).iter().any(|n| n.summary == "First again")
    });
    assert_eq!(summaries(), ["First again", "Second", "Third"]);
}

/// Every notification in `all`, oldest first.
fn all(b: &strand_services::Builtin, rt: &Runtime) -> Vec<Notification> {
    b.notifications
        .cells()
        .all
        .get_untracked(rt)
        .unwrap()
        .items()
        .iter()
        .map(|(_, n)| n.clone())
        .collect()
}

/// Services on `bus` with `notifications` read and its name owned, its
/// `received` events collected.
fn serve(
    rt: &Runtime,
    bus: &PrivateBus,
) -> (
    strand_services::Services,
    strand_services::Builtin,
    Arc<Mutex<Vec<Vec<Data>>>>,
) {
    let (s, b) = services(rt, bus.buses());
    let received = Arc::new(Mutex::new(Vec::new()));
    let r = received.clone();
    b.notifications.dynamic().observe(Box::new(move |_, a| {
        if let strand_services::Applied::Event { args, .. } = a {
            r.lock().unwrap().push(args.clone());
        }
    }));
    b.notifications.acquire(rt);
    assert!(s.wait_ready(rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));
    (s, b, received)
}

fn remember_field() -> usize {
    use strand_services::Store;
    notifications::Notifications::FIELDS
        .iter()
        .position(|f| f.name == "remember")
        .unwrap()
}

/// (gap 35, m6-service-gaps) What `all` held comes back after a restart,
/// oldest first and below every new id: without buttons (their senders
/// cannot hear an answer), without the pictures written for this run, a
/// `transient` one never, as no popup and with no `received`. Closing
/// one tells no sender, activating one only dismisses it, and what was
/// dismissed stays gone after the next restart.
#[test]
fn remembered_notifications_come_back_after_a_restart() {
    let _serial = serial();
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    history_in(Some(dir.path()));
    let picture = dir.path().join("cat.png");
    std::fs::write(&picture, b"\x89PNG").unwrap();
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let heard = hear(&tokio, &conn);

    let rt = Runtime::new();
    let (s, b, _) = serve(&rt, &bus);
    assert_eq!(
        b.notifications.cells().remember.get_untracked(&rt),
        Ok(true)
    );
    notify(
        &tokio,
        &conn,
        0,
        "First",
        &["default", "Open", "reply", "Reply"],
        HashMap::from([("urgency", Value::from(2u8))]),
        4000,
    );
    notify(
        &tokio,
        &conn,
        0,
        "Second",
        &[],
        HashMap::from([("image-path", Value::from(picture.to_str().unwrap()))]),
        -1,
    );
    let pixels = Value::from((1i32, 1i32, 4i32, true, 8i32, 4i32, vec![1u8, 2, 3, 4]));
    notify(
        &tokio,
        &conn,
        0,
        "Third",
        &[],
        HashMap::from([("image-data", pixels)]),
        0,
    );
    notify(
        &tokio,
        &conn,
        0,
        "Fourth",
        &[],
        HashMap::from([("transient", Value::from(true))]),
        -1,
    );
    until(&rt, &s, "all four", || all(&b, &rt).len() == 4);
    let before = all(&b, &rt);
    s.shutdown();

    // A new run (a restart of strand) on the same state directory.
    let rt = Runtime::new();
    let (s, b, received) = serve(&rt, &bus);
    let back = all(&b, &rt);
    let summaries: Vec<&str> = back.iter().map(|n| n.summary.as_str()).collect();
    assert_eq!(summaries, ["First", "Second", "Third"], "no transient one");
    assert_eq!(back.iter().map(|n| n.id).collect::<Vec<_>>(), [1, 2, 3]);
    for (b, a) in back.iter().zip(&before) {
        assert_eq!(
            (&b.app, &b.body, b.urgency, &b.time, b.timeout, b.persistent),
            (&a.app, &a.body, a.urgency, &a.time, a.timeout, a.persistent)
        );
        assert!(b.actions.is_empty(), "no buttons: {b:?}");
    }
    assert_eq!(
        back[1].image.as_deref(),
        picture.to_str(),
        "a sender's file"
    );
    assert_eq!(back[2].image, None, "this run's picture is gone");
    assert_eq!(b.notifications.cells().count.get_untracked(&rt), Ok(3));
    assert!(popups(&b, &rt).is_empty(), "never as popups");
    assert!(received.lock().unwrap().is_empty(), "no `received`");

    // A new one is numbered above them.
    let new = notify(&tokio, &conn, 0, "Fifth", &[], HashMap::new(), -1);
    assert!(new > 3, "{new}");
    until(&rt, &s, "the fifth", || all(&b, &rt).len() == 4);
    // A sender's old id names nothing: its close is refused.
    let closing = tokio.block_on(conn.call_method(
        Some(NAME),
        PATH,
        Some(NAME),
        "CloseNotification",
        &(1u32,),
    ));
    assert!(closing.is_err(), "a restored id is not the sender's");

    // Dismissed and activated: gone, with no signal to anyone (the
    // first run's own closes of ids 1 and 2 were heard before).
    std::thread::sleep(Duration::from_millis(200));
    let heard_before = heard.lock().unwrap().len();
    let d = b.notifications.dynamic();
    d.action(
        &rt,
        "dismiss",
        Some(&back[0].to_data()),
        &[],
        Default::default(),
    )
    .unwrap();
    d.action(
        &rt,
        "activate",
        Some(&back[1].to_data()),
        &[],
        Default::default(),
    )
    .unwrap();
    until(&rt, &s, "two gone", || all(&b, &rt).len() == 2);
    std::thread::sleep(Duration::from_millis(200));
    let about_restored: Vec<String> = heard.lock().unwrap()[heard_before..]
        .iter()
        .filter(|l| {
            ["Closed 1 ", "Closed 2 ", "Invoked 1 ", "Invoked 2 "]
                .iter()
                .any(|p| l.starts_with(p))
        })
        .cloned()
        .collect();
    assert!(about_restored.is_empty(), "{about_restored:?}");
    s.shutdown();

    // Another restart: the dismissed ones stay gone.
    let rt = Runtime::new();
    let (s, b, _) = serve(&rt, &bus);
    let summaries: Vec<String> = all(&b, &rt).into_iter().map(|n| n.summary).collect();
    assert_eq!(summaries, ["Third", "Fifth"]);
    s.shutdown();
    notifications::set_config(None);
}

/// Writing `remember = false` erases the remembered notifications at
/// once and stays off after a restart; `true` remembers again.
#[test]
fn forgetting_erases_the_history_and_stays_off() {
    let _serial = serial();
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    history_in(Some(dir.path()));
    let store = strand_core::PersistStore::new(dir.path());
    let file = store.file_of(notifications::HISTORY_PATH).unwrap();
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);

    let rt = Runtime::new();
    let (s, b, _) = serve(&rt, &bus);
    notify(
        &tokio,
        &conn,
        0,
        "Secret code 1234",
        &[],
        HashMap::new(),
        -1,
    );
    until(&rt, &s, "kept", || all(&b, &rt).len() == 1);
    // Saved a moment after the change.
    assert!(
        strand_test_support::wait::within(
            Duration::from_secs(5),
            Duration::from_millis(20),
            || file.exists()
        ),
        "never saved"
    );
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("Secret code 1234")
    );
    // Forget: the file goes now; memory keeps `all`.
    b.notifications
        .dynamic()
        .write(&rt, remember_field(), &[], Data::Bool(false))
        .unwrap();
    until(&rt, &s, "remember off", || {
        b.notifications.cells().remember.get_untracked(&rt) == Ok(false)
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while file.exists() {
        assert!(std::time::Instant::now() < deadline, "never erased");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(all(&b, &rt).len(), 1, "memory keeps them");
    // New ones are not saved either, through the stop.
    notify(&tokio, &conn, 0, "Another", &[], HashMap::new(), -1);
    until(&rt, &s, "two", || all(&b, &rt).len() == 2);
    s.shutdown();
    assert!(!file.exists(), "nothing saved while off");

    // Restarted: still off, nothing back.
    let rt = Runtime::new();
    let (s, b, _) = serve(&rt, &bus);
    assert_eq!(
        b.notifications.cells().remember.get_untracked(&rt),
        Ok(false)
    );
    assert!(all(&b, &rt).is_empty());
    // On again: remembered from now on.
    b.notifications
        .dynamic()
        .write(&rt, remember_field(), &[], Data::Bool(true))
        .unwrap();
    until(&rt, &s, "remember on", || {
        b.notifications.cells().remember.get_untracked(&rt) == Ok(true)
    });
    notify(&tokio, &conn, 0, "Kept again", &[], HashMap::new(), -1);
    until(&rt, &s, "one", || all(&b, &rt).len() == 1);
    s.shutdown();
    let rt = Runtime::new();
    let (s, b, _) = serve(&rt, &bus);
    let summaries: Vec<String> = all(&b, &rt).into_iter().map(|n| n.summary).collect();
    assert_eq!(summaries, ["Kept again"]);
    s.shutdown();
    notifications::set_config(None);
}

/// `clear()` forgets every remembered notification too.
#[test]
fn clear_forgets_every_remembered_notification() {
    let _serial = serial();
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    history_in(Some(dir.path()));
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let rt = Runtime::new();
    let (s, b, _) = serve(&rt, &bus);
    notify(&tokio, &conn, 0, "One", &[], HashMap::new(), -1);
    notify(&tokio, &conn, 0, "Two", &[], HashMap::new(), -1);
    until(&rt, &s, "two", || all(&b, &rt).len() == 2);
    s.shutdown();
    let rt = Runtime::new();
    let (s, b, _) = serve(&rt, &bus);
    assert_eq!(all(&b, &rt).len(), 2, "remembered");
    b.notifications
        .dynamic()
        .action(&rt, "clear", None, &[], Default::default())
        .unwrap();
    until(&rt, &s, "cleared", || all(&b, &rt).is_empty());
    s.shutdown();
    let rt = Runtime::new();
    let (s, b, _) = serve(&rt, &bus);
    assert!(all(&b, &rt).is_empty(), "forgotten");
    s.shutdown();
    notifications::set_config(None);
}

/// (audit-notify-clear) `clear()` closes every kept notification in one
/// change of `all`, where each closed in an update of its own (1,000
/// list changes, each copying the whole history, for a full one); every
/// sender is still told.
#[test]
fn clear_closes_every_notification_in_one_change() {
    let _serial = serial();
    history_in(None);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let heard = hear(&tokio, &conn);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    let changes = Arc::new(Mutex::new(0usize));
    let c = changes.clone();
    let all_field = {
        use strand_services::Store;
        notifications::Notifications::FIELDS
            .iter()
            .position(|f| f.name == "all")
            .unwrap()
    };
    b.notifications.dynamic().observe(Box::new(move |_, a| {
        if let strand_services::Applied::Keyed { field, .. } = a
            && *field == all_field
        {
            *c.lock().unwrap() += 1;
        }
    }));
    b.notifications.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(bus.wait_for_name(NAME, Duration::from_secs(5)));
    let ids: Vec<u32> = (0..50)
        .map(|i| notify(&tokio, &conn, 0, &format!("n{i}"), &[], HashMap::new(), -1))
        .collect();
    until(&rt, &s, "all fifty", || all(&b, &rt).len() == 50);
    *changes.lock().unwrap() = 0;
    b.notifications
        .dynamic()
        .action(&rt, "clear", None, &[], Default::default())
        .unwrap();
    until(&rt, &s, "cleared", || all(&b, &rt).is_empty());
    for id in &ids {
        wait_heard(&heard, &format!("Closed {id} 2"));
    }
    s.pump(&rt);
    assert_eq!(*changes.lock().unwrap(), 1, "one change of `all`");
    s.shutdown();
}

/// The popups' summaries once `last` is among them.
fn summaries_with(
    b: &strand_services::Builtin,
    s: &strand_services::Services,
    rt: &Runtime,
    last: &str,
) -> Vec<String> {
    until(rt, s, last, || {
        popups(b, rt).iter().any(|n| n.summary == last)
    });
    popups(b, rt).into_iter().map(|n| n.summary).collect()
}

/// A volume script's `notify-send -h string:<hint>:volume`, once a key
/// press: each takes the place of the app's last one with that tag, as in
/// mako and dunst. Another app's, another tag's and an untagged one are
/// left alone. Every call is a process, so a connection, of its own.
fn a_tag_replaces(hint: &str) {
    let _serial = serial();
    history_in(None);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let rt = Runtime::new();
    let (s, b, _) = serve(&rt, &bus);
    let send = |app: &str, tag: Option<&str>, summary: &str| {
        let conn = connect(&tokio, &bus.address);
        let hints = tag.map(|t| (hint, Value::from(t.to_string())));
        notify_as(
            &tokio,
            &conn,
            app,
            0,
            summary,
            &[],
            hints.into_iter().collect(),
            -1,
        )
    };
    send("other", Some("volume"), "Another app");
    send("osd", Some("brightness"), "Another tag");
    send("osd", None, "No tag");
    send("osd", Some("volume"), "Volume 10%");
    let mut left = summaries_with(&b, &s, &rt, "Volume 10%");
    assert_eq!(left, ["Another app", "Another tag", "No tag", "Volume 10%"]);
    let id = send("osd", Some("volume"), "Volume 20%");
    left = summaries_with(&b, &s, &rt, "Volume 20%");
    assert_eq!(
        left,
        ["Another app", "Another tag", "No tag", "Volume 20%"],
        "{hint}"
    );
    let shown = popups(&b, &rt).pop().unwrap();
    assert_eq!(shown.id, i64::from(id), "the id its sender was given");
}

#[test]
fn a_canonical_synchronous_tag_replaces_the_apps_last_popup() {
    a_tag_replaces("x-canonical-private-synchronous");
}

#[test]
fn a_dunst_stack_tag_replaces_the_apps_last_popup() {
    a_tag_replaces("x-dunst-stack-tag");
}

/// A script's `notify-send -r 9999`, three times, an id the server never
/// gave: the notification has that id (the spec: "If replaces_id is not
/// 0, the returned value is the same value as replaces_id"), so each
/// takes the last one's place.
#[test]
fn an_id_never_given_is_kept_so_the_next_replaces_it() {
    three_with_one_id(|_| 9999);
}

/// The same with the id the first call was given (`notify-send -p`, then
/// `-r`).
#[test]
fn an_id_the_server_gave_replaces_from_other_processes() {
    three_with_one_id(|first| first.unwrap_or(0));
}

/// Three notifications, each from a process of its own, replacing the id
/// `replaces` makes of the first one's (`None` for the first): one popup,
/// the last.
fn three_with_one_id(replaces: impl Fn(Option<u32>) -> u32) {
    let _serial = serial();
    history_in(None);
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let rt = Runtime::new();
    let (s, b, _) = serve(&rt, &bus);
    let mut ids = Vec::new();
    for summary in ["One", "Two", "Three"] {
        let conn = connect(&tokio, &bus.address);
        let r = replaces(ids.first().copied());
        ids.push(notify(&tokio, &conn, r, summary, &[], HashMap::new(), -1));
    }
    let left = summaries_with(&b, &s, &rt, "Three");
    assert_eq!(left, ["Three"], "the ids given: {ids:?}");
    assert_eq!(ids, [ids[0]; 3]);
}

/// The session bus restarts under the server (`dbus-broker` crashed;
/// systemd's socket starts it again at the same address): the run fails,
/// and the next owns the name on the new bus and shows what is sent.
#[test]
fn notifications_are_served_again_after_the_bus_restarts() {
    let _serial = serial();
    history_in(None);
    let Some(mut bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let rt = Runtime::new();
    let (s, b, _) = serve(&rt, &bus);
    let conn = connect(&tokio, &bus.address);
    notify(&tokio, &conn, 0, "Before", &[], HashMap::new(), -1);
    summaries_with(&b, &s, &rt, "Before");
    assert!(bus.restart());
    // The new bus takes connections.
    let conn = connect(&tokio, &bus.address);
    // The retry's backoff (1 s) is on the logic clock.
    let mut now = Duration::ZERO;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !bus.wait_for_name(NAME, Duration::from_millis(50)) {
        assert!(
            std::time::Instant::now() < deadline,
            "{NAME} has no owner 20 s after the bus came back (running {}, starts {}, said {:?})",
            b.notifications.running(),
            b.notifications.starts(),
            s.take_diagnostics()
        );
        now += Duration::from_millis(250);
        rt.tick(now);
        s.pump(&rt);
    }
    notify(&tokio, &conn, 0, "After", &[], HashMap::new(), -1);
    summaries_with(&b, &s, &rt, "After");
    s.shutdown();
}

/// (review) After a restart a sender may ask to replace an id that a
/// remembered notification has now (`notify-send -r 1`, an app that still
/// holds an id of the run before): the remembered one stays, and the new
/// one's buttons and its closing reach the sender.
#[test]
fn a_remembered_notification_is_not_replaced_by_a_stale_id() {
    let _serial = serial();
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    history_in(Some(dir.path()));
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let heard = hear(&tokio, &conn);
    let rt = Runtime::new();
    let (s, b, _) = serve(&rt, &bus);
    for summary in ["First", "Second", "Third"] {
        notify(&tokio, &conn, 0, summary, &[], HashMap::new(), -1);
    }
    until(&rt, &s, "all three", || all(&b, &rt).len() == 3);
    s.shutdown();

    let rt = Runtime::new();
    let (s, b, _) = serve(&rt, &bus);
    until(&rt, &s, "the three back", || all(&b, &rt).len() == 3);
    let id = notify(
        &tokio,
        &conn,
        2,
        "New",
        &["open", "Open"],
        HashMap::new(),
        -1,
    );
    assert_eq!(id, 2, "the id asked for, as the specification says");
    until(&rt, &s, "the new one", || {
        all(&b, &rt).iter().any(|n| n.summary == "New")
    });
    let kept = all(&b, &rt);
    let summaries: Vec<&str> = kept.iter().map(|n| n.summary.as_str()).collect();
    assert_eq!(summaries, ["First", "Second", "Third", "New"]);
    let ids: std::collections::HashSet<i64> = kept.iter().map(|n| n.id).collect();
    assert_eq!(ids.len(), 4, "each its own id: {kept:?}");
    let new = kept.iter().find(|n| n.summary == "New").unwrap();
    b.notifications
        .dynamic()
        .action(
            &rt,
            "invoke",
            Some(&new.actions[0].to_data()),
            &[],
            Default::default(),
        )
        .unwrap();
    wait_heard(&heard, "Invoked 2 open");
    wait_heard(&heard, "Closed 2 2");
    s.shutdown();
    notifications::set_config(None);
}
