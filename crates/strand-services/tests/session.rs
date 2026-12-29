//! `session` against python-dbusmock's `logind` template on a private
//! bus (owner-testing gaps 17): `can_*` from logind's answers, the power
//! actions, lock and log out on this process's own session, logind's
//! `Lock` signal as `lock_requested`, and a refused action as `failed`.

mod support;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use strand_core::Runtime;
use strand_services::session::{LOGIND, MANAGER};
use strand_services::testing::{DbusMock, PrivateBus};
use strand_services::{Applied, Data, Store, session};
use support::*;

const MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";

/// The events seen: name and arguments.
type Events = Vec<(String, Vec<String>)>;

#[test]
fn session_reads_logind_and_acts_through_it() {
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    // Hibernation is not supported here; suspending asks polkit first.
    let Some(_logind) = DbusMock::start(
        &bus,
        "logind",
        true,
        Some(r#"{"CanHibernate": "na", "CanSuspend": "challenge"}"#),
        LOGIND,
    ) else {
        return;
    };
    // This process's session, `c2`, which `GetSession("auto")` names (the
    // template would answer `…/session/auto`): lock and log out must go
    // by its id, not by "auto" (review minor 8).
    let session: String = mock(
        &tokio,
        &conn,
        LOGIND,
        MANAGER,
        "AddSession",
        &("c2", "seat0", 1000u32, "user", true),
    )
    .body()
    .deserialize()
    .unwrap();

    mock(
        &tokio,
        &conn,
        LOGIND,
        MANAGER,
        "AddMethod",
        &(
            MANAGER_IFACE,
            "GetSession",
            "s",
            "o",
            "ret = '/org/freedesktop/login1/session/c2' if args[0] == 'auto' else \
             '/org/freedesktop/login1/session/' + args[0]",
        ),
    );
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    let cells = b.session.cells();
    let seen: Arc<Mutex<Events>> = Arc::default();
    let log = seen.clone();
    b.session.dynamic().observe(Box::new(move |_, a| {
        if let Applied::Event { event, args } = a {
            let name = <session::Session as Store>::EVENTS[*event].name;
            let args = args
                .iter()
                .map(|d| match d {
                    Data::Text(t) => t.to_string(),
                    d => format!("{d:?}"),
                })
                .collect();
            log.lock().unwrap().push((name.to_string(), args));
        }
    }));
    b.session.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert_eq!(cells.can_suspend.get_untracked(&rt), Ok(true), "challenge");
    assert_eq!(cells.can_hibernate.get_untracked(&rt), Ok(false), "na");
    assert_eq!(cells.can_reboot.get_untracked(&rt), Ok(true));
    assert_eq!(cells.can_power_off.get_untracked(&rt), Ok(true));
    assert_eq!(
        cells.available.get_untracked(&rt),
        Ok(true),
        "logind answers"
    );

    let act = |name: &str| {
        b.session
            .dynamic()
            .action(&rt, name, None, &[], Default::default())
            .unwrap();
        rt.flush();
    };
    let called = |method: &str| -> Vec<Vec<zbus::zvariant::OwnedValue>> {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            s.pump(&rt);
            let calls = mock_calls(&tokio, &conn, LOGIND, MANAGER, method);
            if !calls.is_empty() {
                return calls;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "never called: {method}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    // The power actions, interactive (polkit may ask).
    for (action, method) in [
        ("suspend", "Suspend"),
        ("hibernate", "Hibernate"),
        ("power_off", "PowerOff"),
    ] {
        act(action);
        let calls = called(method);
        assert_eq!(calls.len(), 1, "{method}");
        assert_eq!(
            calls[0][0],
            zbus::zvariant::OwnedValue::from(true),
            "{method}"
        );
    }
    // Lock and log out: on this process's own session, by its id.
    act("lock");
    assert_eq!(
        called("LockSession")[0][0],
        zbus::zvariant::OwnedValue::try_from(zbus::zvariant::Value::from("c2")).unwrap()
    );
    act("log_out");
    assert_eq!(
        called("TerminateSession")[0][0],
        zbus::zvariant::OwnedValue::try_from(zbus::zvariant::Value::from("c2")).unwrap()
    );

    // logind asks the session's locker to lock (`loginctl lock-session`):
    // `lock_requested`.
    call(
        &tokio,
        &conn,
        LOGIND,
        &session,
        "org.freedesktop.login1.Session",
        "Lock",
        &(),
    );
    until(&rt, &s, "lock_requested", || {
        seen.lock()
            .unwrap()
            .iter()
            .any(|(n, _)| n == "lock_requested")
    });

    // polkit refuses a reboot: `failed` says so.
    mock(
        &tokio,
        &conn,
        LOGIND,
        MANAGER,
        "AddMethod",
        &(
            MANAGER_IFACE,
            "Reboot",
            "b",
            "",
            "raise dbus.exceptions.DBusException('Access denied', \
             name='org.freedesktop.DBus.Error.AccessDenied')",
        ),
    );
    act("reboot");
    until(&rt, &s, "the refusal", || {
        seen.lock().unwrap().iter().any(|e| {
            *e == (
                "failed".to_string(),
                vec!["reboot".to_string(), "Access denied".to_string()],
            )
        })
    });
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|(n, _)| n == "failed")
            .count(),
        1,
        "only the reboot failed: {:?}",
        seen.lock().unwrap()
    );
    s.shutdown();
}

/// (review) logind too busy to say which session this is (a start under
/// load) is asked again: else its `Lock` was never heard, and `loginctl
/// lock-session` or an idle daemon locked nothing, without a word.
#[test]
fn a_logind_that_is_slow_at_first_still_locks() {
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let Some(_logind) = DbusMock::start(&bus, "logind", true, Some("{}"), LOGIND) else {
        return;
    };
    let user = ("c2", "seat0", 1000u32, "user", true);
    let added = mock(&tokio, &conn, LOGIND, MANAGER, "AddSession", &user);
    let session: String = added.body().deserialize().unwrap();
    // The first call takes longer than a call is waited for.
    let slow = "import time\nif not hasattr(self, 'asked'):\n  self.asked = 1\n  time.sleep(3)\n\
                ret = '/org/freedesktop/login1/session/c2'";
    let get = (MANAGER_IFACE, "GetSession", "s", "o", slow);
    mock(&tokio, &conn, LOGIND, MANAGER, "AddMethod", &get);
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    let seen = record(&b);
    b.session.acquire(&rt);
    let locked = |seen: &Events| seen.iter().any(|(n, _)| n == "lock_requested");
    let began = std::time::Instant::now();
    while !locked(&seen.lock().unwrap()) {
        assert!(began.elapsed() < Duration::from_secs(30), "never heard");
        let iface = "org.freedesktop.login1.Session";
        call(&tokio, &conn, LOGIND, &session, iface, "Lock", &());
        s.pump(&rt);
        rt.flush();
        std::thread::sleep(Duration::from_millis(200));
    }
    s.shutdown();
}

/// A logind whose first `CanSuspend`, second `CanReboot` and second
/// `GetSession` take longer than a call is waited for.
#[derive(Default)]
struct Slow {
    suspend: AtomicU32,
    reboot: AtomicU32,
    session: Arc<AtomicU32>,
    locked: Arc<Mutex<Vec<String>>>,
}

const SLOW: Duration = Duration::from_secs(3);

#[zbus::interface(name = "org.freedesktop.login1.Manager")]
impl Slow {
    async fn can_suspend(&self) -> &str {
        if self.suspend.fetch_add(1, Ordering::SeqCst) == 0 {
            tokio::time::sleep(SLOW).await;
        }
        "yes"
    }
    fn can_hibernate(&self) -> &str {
        "yes"
    }
    async fn can_reboot(&self) -> &str {
        if self.reboot.fetch_add(1, Ordering::SeqCst) == 1 {
            tokio::time::sleep(SLOW).await;
        }
        "yes"
    }
    fn can_power_off(&self) -> &str {
        "yes"
    }
    async fn get_session(&self, _id: String) -> zbus::zvariant::ObjectPath<'static> {
        if self.session.fetch_add(1, Ordering::SeqCst) == 1 {
            tokio::time::sleep(SLOW).await;
        }
        zbus::zvariant::ObjectPath::from_static_str_unchecked(SESSION)
    }
    fn lock_session(&self, id: String) {
        self.locked.lock().unwrap().push(id);
    }
}

const SESSION: &str = "/org/freedesktop/login1/session/c2";

struct SlowSession;

#[zbus::interface(name = "org.freedesktop.login1.Session")]
impl SlowSession {
    #[zbus(property)]
    fn id(&self) -> &str {
        "c2"
    }
}

/// (final-review) logind asked again that does not answer in time says
/// nothing about the session it named before: its `Lock` is still heard,
/// `session.lock()` still locks it, and what it allowed still is. Each was
/// gone until the next answer, 5 seconds or more later. A `Lock` that comes
/// while it is asked is heard too, once it has been.
#[test]
fn a_logind_slow_to_answer_again_forgets_nothing() {
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let logind = Slow::default();
    let (asked, locked) = (logind.session.clone(), logind.locked.clone());
    tokio.block_on(async {
        let at = conn.object_server();
        at.at(MANAGER, logind).await.unwrap();
        at.at(SESSION, SlowSession).await.unwrap();
        conn.request_name(LOGIND).await.unwrap();
    });
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    let cells = b.session.cells();
    let seen = record(&b);
    b.session.acquire(&rt);
    let iface = "org.freedesktop.login1.Session";
    let lock = || {
        let sent = conn.emit_signal(None::<&str>, SESSION, iface, "Lock", &());
        tokio.block_on(sent).unwrap();
    };
    let heard = || {
        let seen = seen.lock().unwrap();
        seen.iter().filter(|(n, _)| n == "lock_requested").count()
    };
    until(&rt, &s, "asked again", || asked.load(Ordering::SeqCst) == 2);
    lock();
    // `CanSuspend` answered this time: the second answer is in, without the
    // session.
    until(&rt, &s, "the second answer", || {
        cells.can_suspend.get_untracked(&rt) == Ok(true)
    });
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert_eq!(cells.can_reboot.get_untracked(&rt), Ok(true));
    until(&rt, &s, "the `Lock` while it was asked", || heard() == 1);
    lock();
    until(&rt, &s, "the `Lock` after", || heard() == 2);
    b.session
        .dynamic()
        .action(&rt, "lock", None, &[], Default::default())
        .unwrap();
    rt.flush();
    until(&rt, &s, "the session locked", || {
        *locked.lock().unwrap() == ["c2"]
    });
    assert_eq!(asked.load(Ordering::SeqCst), 2, "before it is asked again");
    s.shutdown();
}

/// Records `session`'s events as (name, texts).
fn record(b: &strand_services::Builtin) -> Arc<Mutex<Events>> {
    let seen: Arc<Mutex<Events>> = Arc::default();
    let log = seen.clone();
    b.session.dynamic().observe(Box::new(move |_, a| {
        if let Applied::Event { event, args } = a {
            let name = <session::Session as Store>::EVENTS[*event].name;
            let args = args
                .iter()
                .map(|d| match d {
                    Data::Text(t) => t.to_string(),
                    d => format!("{d:?}"),
                })
                .collect();
            log.lock().unwrap().push((name.to_string(), args));
        }
    }));
    seen
}

/// (M6, owner-testing gap 20) Without logind `available` is false and
/// an action is `failed(action, error)`, never the caller's error: with
/// a bus that has no logind (no login session), with no system bus at
/// all (the body idles at its defaults), and with a bus that cannot be
/// reached (the body fails and backs off, so the action never reaches a
/// run: refused on the logic thread). Before, the last was an error the
/// handler faulted on, and the second was dropped without a word.
#[test]
fn without_logind_session_is_unavailable_and_its_actions_fail_as_events() {
    let check = |buses: strand_services::Buses, why: &str, fails: bool| {
        let rt = Runtime::new();
        let (s, b) = services(&rt, buses);
        let seen = record(&b);
        b.session.acquire(&rt);
        assert!(s.wait_ready(&rt, Duration::from_secs(10)), "{why}");
        rt.flush();
        if fails {
            // Its body failed: the action never reaches a run.
            until(&rt, &s, "the failed body", || !b.session.running());
        }
        assert_eq!(
            b.session.cells().available.get_untracked(&rt),
            Ok(false),
            "{why}"
        );
        b.session
            .dynamic()
            .action(&rt, "lock", None, &[], Default::default())
            .unwrap_or_else(|e| panic!("{why}: the action is no error: {e}"));
        until(&rt, &s, why, || {
            seen.lock()
                .unwrap()
                .iter()
                .any(|(n, a)| n == "failed" && a.first().is_some_and(|x| x == "lock"))
        });
        let failed = seen.lock().unwrap().clone();
        s.shutdown();
        failed
    };
    if let Some(bus) = PrivateBus::start() {
        let failed = check(bus.buses(), "a bus without logind", false);
        assert!(
            failed
                .iter()
                .any(|(_, a)| a[1].contains("no login session")),
            "{failed:?}"
        );
    }
    let failed = check(strand_services::Buses::none(), "no system bus", false);
    assert!(
        failed.iter().any(|(_, a)| a[1] == "no system bus"),
        "{failed:?}"
    );
    let gone = strand_services::Bus::Address("unix:path=/nonexistent/strand-test-bus".into());
    let failed = check(
        strand_services::Buses {
            session: gone.clone(),
            system: gone,
        },
        "an unreachable bus",
        true,
    );
    assert!(
        failed.iter().any(|(_, a)| a[1].contains("not running")),
        "{failed:?}"
    );
}

/// Sends each of `to` (unique names) a signal whose header has something
/// the specification does not define yet and says to ignore, a flag or a
/// field. Any user may send one on the system bus. Written to the socket
/// by hand: no library sends such a message. False when the bus refuses
/// it and drops the sender (dbus-daemon 1.14 and a field; dbus-broker
/// passes one on).
fn send_undefined(address: &str, to: &[String], kind: &str) -> bool {
    const SEND: &str = r#"
import os, socket, sys
from gi.repository import Gio
address, kind, *to = sys.argv[1:]
s = socket.socket(socket.AF_UNIX)
s.connect(dict(p.split('=', 1) for p in address.split(':', 1)[1].split(','))['path'])
s.sendall(b'\0AUTH EXTERNAL ' + str(os.getuid()).encode().hex().encode() + b'\r\n')
assert s.recv(1024).startswith(b'OK')
s.sendall(b'BEGIN\r\n')
def blob(m, serial):
    m.set_serial(serial)
    return bytearray(m.to_blob(Gio.DBusCapabilityFlags.NONE))
s.sendall(blob(Gio.DBusMessage.new_method_call('org.freedesktop.DBus',
    '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'Hello'), 1))
assert s.recv(4096)
for n, name in enumerate(to):
    m = Gio.DBusMessage.new_signal('/x', 'a.b', 'C')
    m.set_destination(name)
    if kind == 'field':
        m.set_error_name('a.b')
    b = blob(m, n + 2)
    if kind == 'field':
        assert b.count(b'\x04\x01s\0') == 1
        b = b.replace(b'\x04\x01s\0', b'\x0a\x01s\0')
    else:
        b[2] |= 0x80
    s.sendall(b)
    s.settimeout(0.3)
    try:
        while s.recv(4096): pass
        sys.exit('refused')
    except TimeoutError:
        pass
"#;
    let py = strand_services::testing::dbusmock_python().unwrap();
    let out = std::process::Command::new(py)
        .args(["-c", SEND, address, kind])
        .args(to)
        .output()
        .unwrap();
    let refused = String::from_utf8_lossy(&out.stderr).trim() == "refused";
    assert!(out.status.success() || refused, "{out:?}");
    !refused
}

/// (review) A message with a header flag or field nobody has defined yet
/// closed the connection every service on the bus shares, so any user of
/// the machine could keep the screen from locking: logind's `Lock` came
/// while the services waited to connect again.
#[test]
fn an_undefined_header_does_not_cost_the_connection() {
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let tokio = tokio();
    let conn = connect(&tokio, &bus.address);
    let Some(_logind) = DbusMock::start(&bus, "logind", true, None, LOGIND) else {
        return;
    };
    let session: String = mock(
        &tokio,
        &conn,
        LOGIND,
        MANAGER,
        "AddSession",
        &("c2", "seat0", 1000u32, "user", true),
    )
    .body()
    .deserialize()
    .unwrap();
    mock(
        &tokio,
        &conn,
        LOGIND,
        MANAGER,
        "AddMethod",
        &(
            MANAGER_IFACE,
            "GetSession",
            "s",
            "o",
            "ret = '/org/freedesktop/login1/session/c2'",
        ),
    );
    let rt = Runtime::new();
    let (s, b) = services(&rt, bus.buses());
    let locks = Arc::new(Mutex::new(0));
    let seen = locks.clone();
    b.session.dynamic().observe(Box::new(move |_, a| {
        if let Applied::Event { event, .. } = a
            && <session::Session as Store>::EVENTS[*event].name == "lock_requested"
        {
            *seen.lock().unwrap() += 1;
        }
    }));
    b.session.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));

    let own = conn.unique_name().unwrap().to_string();
    let mut lost = Vec::new();
    for (n, kind) in ["none", "flag", "field"].into_iter().enumerate() {
        if kind != "none" {
            // The mock's connection and the services' own.
            let names: Vec<String> = call(
                &tokio,
                &conn,
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "ListNames",
                &(),
            )
            .body()
            .deserialize()
            .unwrap();
            let to: Vec<String> = names
                .into_iter()
                .filter(|n| n.starts_with(':') && *n != own)
                .collect();
            if to.len() < 2 {
                lost.push(kind);
                continue;
            }
            let sent = send_undefined(&bus.address, &to, kind);
            assert!(sent || kind == "field", "the bus refused a {kind}");
            s.pump(&rt);
        }
        call(
            &tokio,
            &conn,
            LOGIND,
            &session,
            "org.freedesktop.login1.Session",
            "Lock",
            &(),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while *locks.lock().unwrap() <= n - lost.len() {
            if std::time::Instant::now() > deadline {
                lost.push(kind);
                break;
            }
            s.pump(&rt);
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert!(lost.is_empty(), "no lock_requested after: {lost:?}");
}
