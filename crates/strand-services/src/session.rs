//! `session`: the login session and the machine's power, from logind
//! (`org.freedesktop.login1`) on the system bus (owner-testing gaps 1 and
//! 17, decisions.md m6-w2-services).
//!
//! `available` is logind owning its name on the system bus (owner-testing
//! gap 20). `can_*` are logind's `CanSuspend`, `CanHibernate`, `CanReboot` and
//! `CanPowerOff`, asked when the service starts and again when logind
//! restarts (they are methods: logind signals no change). `yes` and
//! `challenge` (polkit asks first) are true; `no` and `na` false.
//!
//! The actions are logind's: `Suspend`, `Hibernate`, `Reboot` and
//! `PowerOff` with `interactive` true (so polkit may ask for a password),
//! and `LockSession` and `TerminateSession` on this process's own
//! session (`GetSession("auto")`: the caller's session, else the user's
//! graphical one). Each is a task of its own, so a polkit dialog holds
//! up nothing; a failure is `failed(action, error)`. A power action
//! waits for logind's answer however long polkit's dialog stays open
//! (it is never reported failed while logind may still act). logind's `Lock`
//! signal on that session is `lock_requested`. Nothing polls.

use std::time::Duration;

use tokio::task::JoinSet;

use crate::dbus::{self, Daemon, DaemonEvent};
use crate::{Call, Cx, Event, Msg, ServiceError, Store, service};

/// The schema the `session` service serves.
pub const SCHEMA: &str = strand_services_schema::SESSION;

/// logind's bus name.
pub const LOGIND: &str = "org.freedesktop.login1";
/// logind's manager object.
pub const MANAGER: &str = "/org/freedesktop/login1";
const MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";
const SESSION_IFACE: &str = "org.freedesktop.login1.Session";

/// How long `lock()` and `log_out()` may take. The power actions are not
/// bounded: polkit's password dialog may stay open as long as the user
/// leaves it, and logind acts once it is answered, so a bound would report
/// a failure for an action that then happens (review minor 13). Their
/// `failed` comes only from logind's refusal.
const ACTION_TIMEOUT: Duration = Duration::from_secs(120);

/// `session`'s actions.
#[derive(Call, Debug, Clone, Copy, PartialEq)]
pub enum SessionAction {
    /// `session.suspend()`.
    Suspend,
    /// `session.hibernate()`.
    Hibernate,
    /// `session.reboot()`.
    Reboot,
    /// `session.power_off()`.
    PowerOff,
    /// `session.lock()`.
    Lock,
    /// `session.log_out()`.
    LogOut,
}

impl SessionAction {
    /// Its name as the schema spells it.
    pub fn name(self) -> &'static str {
        match self {
            SessionAction::Suspend => "suspend",
            SessionAction::Hibernate => "hibernate",
            SessionAction::Reboot => "reboot",
            SessionAction::PowerOff => "power_off",
            SessionAction::Lock => "lock",
            SessionAction::LogOut => "log_out",
        }
    }

    /// The manager's method for a power action.
    fn power_method(self) -> Option<&'static str> {
        Some(match self {
            SessionAction::Suspend => "Suspend",
            SessionAction::Hibernate => "Hibernate",
            SessionAction::Reboot => "Reboot",
            SessionAction::PowerOff => "PowerOff",
            SessionAction::Lock | SessionAction::LogOut => return None,
        })
    }
}

/// See the module docs.
#[service(name = "session", action = SessionAction, refused = refused)]
#[derive(Store, Clone, Debug, Default, PartialEq)]
pub struct Session {
    /// Suspending is allowed (logind's `CanSuspend` is `yes`, or
    /// `challenge`: polkit asks for a password first).
    pub can_suspend: bool,
    /// Hibernating is allowed (`CanHibernate`, as `can_suspend`).
    pub can_hibernate: bool,
    /// Rebooting is allowed (`CanReboot`, as `can_suspend`).
    pub can_reboot: bool,
    /// Powering off is allowed (`CanPowerOff`, as `can_suspend`).
    pub can_power_off: bool,
    /// logind answers: false without it (or without a system bus), when
    /// every action fails with `session.failed`.
    pub available: bool,
    /// logind asks this session's locker to lock it (`session.lock()`,
    /// `loginctl lock-session`, an idle daemon): `on
    /// session.lock_requested { locked = true }` puts a shell's own `lock`
    /// up.
    pub lock_requested: Event<()>,
    /// An action failed (polkit refused it, no login session to lock or
    /// end, logind or the system bus missing): `on session.failed(action,
    /// error) { … }`, `action` as written (`"reboot"`). A power action
    /// waiting on polkit's password dialog has not failed: it fails only
    /// when logind refuses it.
    pub failed: Event<(String, String)>,
}

/// An action the service could not take (no system bus, its run backing
/// off): `failed(action, error)`, as logind refusing it is.
fn refused(action: &SessionAction, error: &str) -> Option<SessionEvent> {
    Some(SessionEvent::Failed((
        action.name().to_string(),
        error.to_string(),
    )))
}

/// Whether a `Can*` answer allows it.
pub fn allowed(answer: &str) -> bool {
    matches!(answer, "yes" | "challenge")
}

/// This process's login session: its object and its id.
#[derive(Debug, Clone)]
struct Own {
    path: String,
    id: String,
}

/// (review) How long after logind did not answer in time (a busy start) it is
/// asked again. Without its answer nothing hears that the session is to be
/// locked, and nothing else would say so.
const AGAIN: std::time::Duration = std::time::Duration::from_secs(5);

/// Ask logind what is allowed, and which session is ours; and whether it
/// answered it all. What it did not answer stays as `was` and `known`, its
/// answers before: a session it named is still there to lock.
async fn read(
    conn: &zbus::Connection,
    was: &Session,
    known: Option<Own>,
) -> (Session, Option<Own>, bool) {
    let answered = &std::sync::atomic::AtomicBool::new(true);
    let late = move |e: &zbus::Error| {
        let late = dbus::is_timeout(e);
        if late {
            answered.store(false, std::sync::atomic::Ordering::Relaxed);
        }
        late
    };
    let can = |method: &'static str, was: bool| async move {
        let r =
            dbus::timed(conn.call_method(Some(LOGIND), MANAGER, Some(MANAGER_IFACE), method, &()))
                .await
                .and_then(|m| m.body().deserialize::<String>());
        match r {
            Ok(answer) => allowed(&answer),
            Err(e) => {
                log::debug!("session: {method}: {e}");
                late(&e) && was
            }
        }
    };
    let own = async {
        let path: zbus::zvariant::OwnedObjectPath = dbus::timed(conn.call_method(
            Some(LOGIND),
            MANAGER,
            Some(MANAGER_IFACE),
            "GetSession",
            &("auto",),
        ))
        .await
        .and_then(|m| m.body().deserialize())?;
        let path = path.to_string();
        let id = dbus::timed(dbus::get(conn, LOGIND, &path, SESSION_IFACE, "Id")).await?;
        let id = id.downcast_ref::<&str>()?.to_string();
        Ok(Own { path, id })
    };
    let own = async move {
        match own.await {
            Ok(own) => Some(own),
            Err(e) if late(&e) && known.is_some() => known,
            Err(e) => {
                log::info!("session: no login session ({e}): lock and log out fail");
                None
            }
        }
    };
    let (can_suspend, can_hibernate, can_reboot, can_power_off, own) = tokio::join!(
        can("CanSuspend", was.can_suspend),
        can("CanHibernate", was.can_hibernate),
        can("CanReboot", was.can_reboot),
        can("CanPowerOff", was.can_power_off),
        own
    );
    let state = Session {
        can_suspend,
        can_hibernate,
        can_reboot,
        can_power_off,
        available: true,
        ..Session::default()
    };
    let answered = answered.load(std::sync::atomic::Ordering::Relaxed);
    (state, own, answered)
}

/// What a failed call says.
fn error_text(e: zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(name, text, _) => text.unwrap_or_else(|| name.to_string()),
        zbus::Error::Failure(text) => text,
        e => e.to_string(),
    }
}

/// Make `action`'s call; why it failed, if it did.
async fn act(
    conn: zbus::Connection,
    action: SessionAction,
    own: Option<Own>,
) -> Option<(String, String)> {
    let call = |method: &'static str, id: Option<String>| {
        let conn = conn.clone();
        async move {
            let r = match id {
                Some(id) => {
                    conn.call_method(Some(LOGIND), MANAGER, Some(MANAGER_IFACE), method, &(id,))
                        .await
                }
                None => {
                    conn.call_method(Some(LOGIND), MANAGER, Some(MANAGER_IFACE), method, &(true,))
                        .await
                }
            };
            r.map(|_| ())
        }
    };
    let r = match (action.power_method(), own) {
        (Some(method), _) => call(method, None).await,
        (None, Some(own)) => {
            let method = if action == SessionAction::Lock {
                "LockSession"
            } else {
                "TerminateSession"
            };
            dbus::timed_for(ACTION_TIMEOUT, call(method, Some(own.id))).await
        }
        (None, None) => Err(zbus::Error::Failure(
            "this process is in no login session".into(),
        )),
    };
    let e = r.err()?;
    log::warn!("session: {} failed: {e}", action.name());
    Some((action.name().to_string(), error_text(e)))
}

impl Session {
    async fn run(mut cx: Cx<Self>) -> Result<(), ServiceError> {
        let conn = match cx.system().await {
            Ok(c) => c,
            Err(e) => return crate::dbus::idle_without_bus(&mut cx, "system", e).await,
        };
        let mut daemon = Daemon::new(&conn, LOGIND).await?;
        let mut acting: JoinSet<Option<(String, String)>> = JoinSet::new();
        let (mut was, mut known) = (Session::default(), None);
        loop {
            let heard = known.clone();
            let (state, own, answered) = if daemon.owner().is_some() {
                read(&conn, &was, known).await
            } else {
                (Session::default(), None, true)
            };
            let again = tokio::time::Instant::now() + AGAIN;
            // Its `Lock` signal (sent to the session's locker). The same
            // session's stays as it is: one that came while logind was
            // asked waits in it, and would go with it.
            let path = |o: &Option<Own>| o.as_ref().map(|o| o.path.clone());
            let same = path(&own) == path(&heard) && daemon.subscribed("session");
            match path(&own).map(|p| dbus::path_rule(&p)) {
                Some(Ok(_)) if same => {}
                Some(Ok(rule)) => {
                    if let Err(e) = daemon.subscribe("session", rule).await {
                        log::debug!("session: no Lock signals: {e}");
                    }
                }
                _ => daemon.unsubscribe("session"),
            }
            was = state.clone();
            known = own.clone();
            if !cx.update(|s| *s = state) {
                return Ok(());
            }
            cx.ready();
            loop {
                tokio::select! {
                    () = tokio::time::sleep_until(again), if !answered => break,
                    ev = daemon.next() => match ev {
                        None => return Err(ServiceError("the system bus connection ended".into())),
                        // logind restarted (or went): ask again.
                        Some(DaemonEvent::Owner) => break,
                        Some(DaemonEvent::Signal(m)) => {
                            if dbus::interface(&m).as_deref() == Some(SESSION_IFACE)
                                && dbus::member(&m).as_deref() == Some("Lock")
                                && !cx.emit(SessionEvent::LockRequested(()))
                            {
                                return Ok(());
                            }
                        }
                    },
                    Some(done) = acting.join_next(), if !acting.is_empty() => {
                        if let Ok(Some(failure)) = done
                            && !cx.emit(SessionEvent::Failed(failure))
                        {
                            return Ok(());
                        }
                    }
                    m = cx.recv() => match m {
                        None => return Ok(()),
                        Some(Msg::Action(a)) => {
                            acting.spawn(act(conn.clone(), a, own.clone()));
                        }
                        Some(_) => {}
                    },
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yes_and_challenge_are_allowed() {
        assert!(allowed("yes"));
        assert!(allowed("challenge"));
        assert!(!allowed("no"));
        assert!(!allowed("na"));
        assert!(!allowed(""));
    }
}
