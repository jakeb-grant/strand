use super::sleep::{Inbox, Sleeper};
use super::*;
use strand_compiler::instantiate::SceneMirror;
use strand_compiler::reconcile::loader::Loader;
use strand_scene::{NodeKind, Prop, PropValue};

pub(crate) fn screen(id: &str, name: &str) -> ScreenInfo {
    ScreenInfo {
        id: id.into(),
        name: name.into(),
        make: "Make".into(),
        model: id.into(),
        description: String::new(),
        scale: 1.0,
        width: 1920.0,
        height: 1080.0,
        x: 0.0,
        y: 0.0,
    }
}

/// The config in `dir` loaded once (no watcher, no cache).
fn load(dir: &Path) -> Outcome {
    let out = Loader::new(dir, crate::services::schema().clone(), None).boot();
    assert_eq!(out.errors(), 0, "{:?}", out.diagnostics);
    out
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("strand-run-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A calloop channel is read through a loop: one on a thread of its
/// own hands the diffs to a plain receiver.
pub(crate) fn inbox(rx: Channel<SceneDiff>) -> std::sync::mpsc::Receiver<SceneDiff> {
    let (tx, inbox) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut el = EventLoop::<bool>::try_new().unwrap();
        el.handle()
            .insert_source(rx, move |event, _, closed| match event {
                Event::Msg(d) => {
                    let _ = tx.send(d);
                }
                Event::Closed => *closed = true,
            })
            .unwrap();
        let mut closed = false;
        while !closed {
            el.dispatch(None, &mut closed).unwrap();
        }
    });
    inbox
}

/// The scene as the main thread sees it, fed from the diff channel.
struct Mirror {
    inbox: std::sync::mpsc::Receiver<SceneDiff>,
    scene: SceneMirror,
    /// Every diff must leave the bar up and the error overlay shut
    /// (saves that are valid once complete never flash it).
    steady: bool,
    /// Set while a save may really have removed a file (it was missing
    /// past the watcher's removal grace): the blank and steady
    /// checks are off.
    excused: bool,
    /// The last `reduced_motion` a diff carried.
    reduced: Option<bool>,
}

impl Mirror {
    fn new(rx: Channel<SceneDiff>) -> Self {
        Self {
            inbox: inbox(rx),
            scene: SceneMirror::new(),
            steady: false,
            excused: false,
            reduced: None,
        }
    }

    /// Apply one diff, checking what every diff must keep.
    fn apply(&mut self, what: &str, diff: &SceneDiff) {
        let had = !self.scene.roots().is_empty();
        if diff.reduced_motion.is_some() {
            self.reduced = diff.reduced_motion;
        }
        self.scene.apply(diff).unwrap();
        // No blank frame: once something shows, a diff never leaves
        // nothing.
        assert!(
            self.excused || !had || !self.scene.roots().is_empty(),
            "{what}: a blank frame"
        );
        if self.steady && !self.excused {
            assert_eq!(
                self.scene.of_kind(strand_scene::NodeKind::Bar).len(),
                1,
                "{what}: the bar went\n{}",
                self.scene.render()
            );
            assert!(
                self.scene.of_kind(strand_scene::NodeKind::Panel).is_empty(),
                "{what}: the error overlay flashed\n{}",
                self.scene.render()
            );
        }
    }

    /// Apply whatever diffs come for `d`.
    fn settle(&mut self, what: &str, d: Duration) {
        let deadline = Instant::now() + d;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            if let Ok(diff) = self.inbox.recv_timeout(left) {
                self.apply(what, &diff);
            }
        }
    }

    /// Apply diffs until `done` holds (10 s at most).
    fn until(&mut self, what: &str, done: impl Fn(&SceneMirror) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(&self.scene) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.inbox.recv_timeout(left) {
                Ok(diff) => self.apply(what, &diff),
                Err(_) => panic!("{what}:\n{}", self.scene.render()),
            }
        }
    }

    /// Until a diff tells render `reduced_motion` is `want`.
    fn until_reduced(&mut self, want: bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.reduced != Some(want) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.inbox.recv_timeout(left) {
                Ok(diff) => self.apply("reduced motion", &diff),
                Err(_) => panic!("reduced_motion never {want}: {:?}", self.reduced),
            }
        }
    }

    fn texts(&self) -> Vec<String> {
        let mut t = self.scene.texts();
        t.sort();
        t
    }
}

/// The logic side of `strand run` without Wayland: monitors arrive as
/// messages and each gets its bar; surface input (hover, pressed,
/// click, secondary, scroll with its `dy, dx`) and sizes reach it;
/// an unplugged monitor's bar is parked and comes back with its
/// state, and once forgotten comes back fresh; `Shutdown` ends the
/// thread after the persisted state reached the disk.
#[test]
fn the_logic_thread_follows_the_monitors() {
    let dir = temp_dir("monitors");
    std::fs::write(
        dir.join("bar.strand"),
        "state total = 0 persist\nbar Top {\n  state n = 0\n  state e = \"-\"\n  opacity: hover ? 0.5 : 1\n  height: self.width > 1000 ? 40 : 32\n  when pressed { opacity: 0.25 }\n  on click {\n    n += 1\n    total += 1\n  }\n  on secondary { e = \"secondary\" }\n  on scroll(dy, dx) { e = join(\",\", dy, dx) }\n  text join(\" \", screen.name, n, total, e)\n}\n",
    )
    .unwrap();
    let program = load(&dir);
    let storage = Storage::in_dirs(dir.join("state"), &dir);
    let persist = storage.persist.clone().unwrap();
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t = std::thread::spawn(move || logic(program, storage, from_main, tx, Live::default()));
    let mut m = Mirror::new(rx);
    m.until("A's bar", |s| s.texts() == ["DP-1 0 0 -"]);
    let a = m.scene.roots()[0];
    let send = |msg| to_logic.send(msg).unwrap();
    // Surface input and size reach the bar's node.
    send(ToLogic::Flag {
        node: a,
        flag: NodeFlag::Hover,
        on: true,
    });
    send(ToLogic::Size {
        node: a,
        width: 1920.0,
        height: 32.0,
    });
    m.until("hover and size", |s| {
        s.prop(a, Prop::Opacity) == Some(&PropValue::Number(0.5))
            && s.prop(a, Prop::Height) == Some(&PropValue::Number(40.0))
    });
    // Layout facts are answered with their batch number, even when
    // they change nothing (render holds a query's frame for it).
    send(ToLogic::Layout {
        seq: 7,
        sizes: vec![(a, strand_scene::LogicalRect::new(0.0, 0.0, 1920.0, 40.0))],
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let diff = m.inbox.recv_timeout(left).expect("an answer to the facts");
        m.apply("facts", &diff);
        if diff.layout_seen == Some(7) {
            break;
        }
    }
    send(ToLogic::Flag {
        node: a,
        flag: NodeFlag::Pressed,
        on: true,
    });
    m.until("pressed", |s| {
        s.prop(a, Prop::Opacity) == Some(&PropValue::Number(0.25))
    });
    send(ToLogic::Flag {
        node: a,
        flag: NodeFlag::Pressed,
        on: false,
    });
    // A right click runs `on secondary` (not `on click`), and a
    // scroll runs `on scroll(dy, dx)` with its deltas in that order.
    send(ToLogic::Event {
        input: None,
        node: a,
        event: NodeEvent::Secondary,
    });
    m.until("a right click", |s| s.texts() == ["DP-1 0 0 secondary"]);
    send(ToLogic::Event {
        input: None,
        node: a,
        event: NodeEvent::Scroll { dy: 1.5, dx: -2.5 },
    });
    m.until("a scroll", |s| s.texts() == ["DP-1 0 0 1.5,-2.5"]);
    send(ToLogic::Event {
        input: None,
        node: a,
        event: NodeEvent::Click,
    });
    m.until("a click", |s| s.texts() == ["DP-1 1 1 1.5,-2.5"]);
    let two = || vec![screen("A", "DP-1"), screen("B", "HDMI-A-1")];
    send(ToLogic::Screens(two()));
    m.until("B's bar", |s| s.roots().len() == 2);
    let b = *m.scene.roots().iter().find(|&&r| r != a).unwrap();
    send(ToLogic::Event {
        input: None,
        node: b,
        event: NodeEvent::Click,
    });
    m.until("a click on B", |s| {
        let mut t = s.texts();
        t.sort();
        t == ["DP-1 1 2 1.5,-2.5", "HDMI-A-1 1 2 -"]
    });
    // B unplugged: its bar is parked; back within 30 s, with its `n`.
    send(ToLogic::Screens(vec![screen("A", "DP-1")]));
    m.until("B parked", |s| s.roots().len() == 1);
    send(ToLogic::Screens(two()));
    m.until("B back", |s| s.roots().len() == 2);
    assert_eq!(m.texts(), ["DP-1 1 2 1.5,-2.5", "HDMI-A-1 1 2 -"]);
    // Unplugged and forgotten: B comes back fresh (the top-level
    // `total` stays).
    send(ToLogic::Screens(vec![screen("A", "DP-1")]));
    m.until("B parked again", |s| s.roots().len() == 1);
    send(ToLogic::Forget("B".into()));
    send(ToLogic::Screens(two()));
    m.until("B fresh", |s| s.roots().len() == 2);
    assert_eq!(m.texts(), ["DP-1 1 2 1.5,-2.5", "HDMI-A-1 0 2 -"]);
    // Shutdown: the thread ends, and the persisted `total`, written
    // less than the 250 ms debounce ago, is on disk.
    send(ToLogic::Shutdown);
    assert_eq!(t.join().unwrap(), Ok(()));
    let stored = std::fs::read(persist.file_of("bar.total").unwrap()).unwrap();
    assert!(String::from_utf8_lossy(&stored).contains('2'), "{stored:?}");
    drop(persist);
    let _ = std::fs::remove_dir_all(dir);
}

/// Waits for `f` on this thread (10 s at most), woken by its `Waker`.
fn block_on<F: std::future::Future + Unpin>(mut f: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark {
        fn wake(self: std::sync::Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = std::task::Waker::from(std::sync::Arc::new(Unpark(std::thread::current())));
    let mut cx = std::task::Context::from_waker(&waker);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let std::task::Poll::Ready(v) = std::pin::Pin::new(&mut f).poll(&mut cx) {
            return v;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "no answer in 10 s");
        std::thread::park_timeout(left);
    }
}

/// (M5 0b) The request channel from another thread (S-ipc's D-Bus front
/// end) reaches the same dispatch as the socket: each call is answered
/// through its reply, M5's commands as the socket answers them until
/// their streams land (unknown, and `reset{node}` M4's "`reset` needs a
/// `path`"); `reload` and `watch` are the socket's. The events the
/// socket's watchers get reach the event sink with no socket bound (the
/// D-Bus `Changed` signal's feed), and main's pick events are taken.
#[test]
fn requests_from_another_thread_are_answered_by_the_logic_loop() {
    let dir = temp_dir("bus-requests");
    std::fs::write(
        dir.join("bar.strand"),
        "export state label = \"hi\"\nbar Top {\n  text label\n}\n",
    )
    .unwrap();
    let program = load(&dir);
    let storage = Storage::in_dirs(dir.join("state"), &dir);
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let (give, take) = std::sync::mpsc::channel();
    let (heard, events) = std::sync::mpsc::channel();
    let heard = std::sync::Mutex::new(heard);
    let (unmount_tx, unmount_rx) = std::sync::mpsc::channel();
    let live = Live {
        requests_to: Some(logic::RequestsTo(Box::new(move |r| {
            // Runs on the logic thread: as the unmount starts, a call is
            // already refused, before the services shut down.
            let late = r.clone();
            logic::UNMOUNTING.with(|h| {
                *h.borrow_mut() = Some(Box::new(move || {
                    let _ =
                        unmount_tx.send(late.call(ipc::Request::Report { save: None }).is_err());
                }));
            });
            let _ = give.send(r);
        }))),
        events_to: Some(ipc::EventSink::new(move |ev| {
            let _ = heard.lock().unwrap().send(ev.clone());
        })),
        ..Live::default()
    };
    let t = std::thread::spawn(move || logic(program, storage, from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| s.texts() == ["hi"]);
    let requests = take.recv_timeout(Duration::from_secs(10)).unwrap();
    let ask = |req: ipc::Request| {
        let requests = requests.clone();
        std::thread::spawn(move || block_on(requests.call(req).unwrap()))
            .join()
            .unwrap()
    };
    for (req, cmd) in [
        (ipc::Request::Report { save: None }, "report"),
        (ipc::Request::InspectFlash { on: true }, "inspect.flash"),
        (ipc::Request::Watch, "watch"),
    ] {
        assert_eq!(
            ask(req),
            json!({"ok": false, "error": format!("unknown command `{cmd}`")})
        );
    }
    // (S-ipc) A bus `reload` is served: this shell has no compiler
    // worker, so it says so rather than waiting for a load.
    assert_eq!(
        ask(ipc::Request::Reload { hard: false }),
        json!({"ok": false, "error": "this shell does not reload"})
    );
    // (S-ipc) `reset{node}` is served, and reads a node ref.
    assert_eq!(
        ask(ipc::Request::ResetNode { node: "1v0".into() }),
        json!({"ok": false, "error":
            "`1v0` is not a node id (`index.generation`, as the inspector spells it)"})
    );
    // An event reaches the sink without a socket.
    to_logic
        .send(ToLogic::Picked(PickEvent::Ended { seq: 0 }))
        .unwrap();
    to_logic.send(ToLogic::Notice("from main".into())).unwrap();
    let ev = loop {
        let ev = events.recv_timeout(Duration::from_secs(10)).unwrap();
        if ev["notices"] == json!(["from main"]) {
            break ev;
        }
    };
    assert_eq!(
        ev,
        json!({"event": "notices", "kept_over_default": [], "notices": ["from main"]})
    );
    // A served command's own answer reaches the caller, and acts.
    assert_eq!(
        ask(ipc::Request::Set {
            path: "bar.label".into(),
            value: "yo".into(),
        }),
        json!({"ok": true})
    );
    m.until("the set label", |s| s.texts() == ["yo"]);
    // (S-ipc) `get` is served from the channel too.
    assert_eq!(
        ask(ipc::Request::Get {
            path: "bar.label".into()
        }),
        json!({"ok": true, "value": "yo", "text": "yo", "layer": null})
    );
    let ans = ask(ipc::Request::Set {
        path: "nowhere.x".into(),
        value: "1".into(),
    });
    let why = ans["error"].as_str().unwrap_or_default();
    assert_eq!(ans["ok"], false, "{ans}");
    assert!(
        why.contains("nowhere") && !why.contains("dropped"),
        "the set's own refusal: {ans}"
    );
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    // The channel closed as the loop ended, not when `logic` returned.
    assert_eq!(
        unmount_rx.recv_timeout(Duration::from_secs(1)),
        Ok(true),
        "a call during the unmount is refused with IpcClosed"
    );
    // The loop is gone: nothing answers.
    assert!(requests.call(ipc::Request::Report { save: None }).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

/// (dictionary) `strand get` and `strand set` reach a dictionary over
/// the shell's request channel: `get` of the whole dictionary answers an
/// object keyed by each key's text, `get` of one entry (the rest of the
/// path one key, so a dotted app id is one) answers it or null, and `set`
/// of one entry writes it; a whole dictionary, a `null` (an entry's
/// removal) or a value that does not read is refused, saying why.
#[test]
fn strand_get_and_set_reach_one_dictionary_entry() {
    let dir = temp_dir("ipc-dict");
    std::fs::write(
        dir.join("bar.strand"),
        "export state scale: [text: float] = [\"kitty\": 0.9]\nbar Top {\n  text scale.entries.map(e => join(\"=\", e.key, e.value)).join(\",\")\n}\n",
    )
    .unwrap();
    let program = load(&dir);
    let storage = Storage::in_dirs(dir.join("state"), &dir);
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let (give, take) = std::sync::mpsc::channel();
    let live = Live {
        requests_to: Some(logic::RequestsTo(Box::new(move |r| {
            let _ = give.send(r);
        }))),
        ..Live::default()
    };
    let t = std::thread::spawn(move || logic(program, storage, from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| s.texts() == ["kitty=0.9"]);
    let requests = take.recv_timeout(Duration::from_secs(10)).unwrap();
    let ask = |req: ipc::Request| {
        let requests = requests.clone();
        std::thread::spawn(move || block_on(requests.call(req).unwrap()))
            .join()
            .unwrap()
    };
    let set = |path: &str, value: &str| {
        ask(ipc::Request::Set {
            path: path.into(),
            value: value.into(),
        })
    };
    let get = |path: &str| ask(ipc::Request::Get { path: path.into() });
    assert_eq!(
        set("bar.scale.org.gnome.Nautilus", "0.5"),
        json!({"ok": true})
    );
    m.until("the entry", |s| {
        s.texts() == ["kitty=0.9,org.gnome.Nautilus=0.5"]
    });
    let all = get("bar.scale");
    assert_eq!(all["ok"], true, "{all}");
    assert_eq!(
        all["value"],
        json!({"kitty": 0.9, "org.gnome.Nautilus": 0.5}),
        "{all}"
    );
    assert_eq!(
        get("bar.scale.org.gnome.Nautilus"),
        json!({"ok": true, "value": 0.5, "text": "0.5", "layer": null})
    );
    assert_eq!(get("bar.scale.nope")["value"], json!(null));
    for (path, value, why) in [
        (
            "bar.scale",
            "{}",
            "`bar.scale` is a dictionary, `[text: float]`: `strand set` writes one entry, \
             `strand set bar.scale.<key> <value>`",
        ),
        (
            "bar.scale.kitty",
            "null",
            "`bar.scale.kitty`: `strand set` does not remove an entry (a dictionary's values \
             are never `null`); a handler removes it with `scale.remove(k)`",
        ),
        ("bar.scale.kitty", "big", "`big` is not a float"),
    ] {
        assert_eq!(
            set(path, value),
            json!({"ok": false, "error": why}),
            "{path} {value}"
        );
    }
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(dir);
}

/// (spec.md 4.2, 13) `strand set` on a config's own `service power`,
/// which shadows the builtin `power`, writes the config's `text rw`
/// field: `power-saver` is a text, not the builtin's `PowerProfile`
/// enum, and reaches the daemon.
#[test]
fn strand_set_writes_a_config_service_that_shadows_a_builtin() {
    use strand_services::testing::{DbusMock, PrivateBus};
    let Some(bus) = PrivateBus::start() else {
        return;
    };
    let Some(_ppd) = DbusMock::start(
        &bus,
        "power_profiles_daemon",
        true,
        None,
        "net.hadess.PowerProfiles",
    ) else {
        return;
    };
    let dir = temp_dir("set-shadow");
    std::fs::write(
        dir.join("bar.strand"),
        "service power from dbus system \"net.hadess.PowerProfiles\" { profile: text rw = ActiveProfile }\nbar Top {\n  text power.profile\n}\n",
    )
    .unwrap();
    let program = load(&dir);
    let storage = Storage::in_dirs(dir.join("state"), &dir);
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let (give, take) = std::sync::mpsc::channel();
    let live = Live {
        buses: Some(bus.buses()),
        requests_to: Some(logic::RequestsTo(Box::new(move |r| {
            let _ = give.send(r);
        }))),
        ..Live::default()
    };
    let t = std::thread::spawn(move || logic(program, storage, from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the daemon's profile", |s| s.texts() == ["balanced"]);
    let requests = take.recv_timeout(Duration::from_secs(10)).unwrap();
    let ans = std::thread::spawn(move || {
        block_on(
            requests
                .call(ipc::Request::Set {
                    path: "power.profile".into(),
                    value: "power-saver".into(),
                })
                .unwrap(),
        )
    })
    .join()
    .unwrap();
    assert_eq!(ans, json!({"ok": true}), "the config's text field");
    m.until("the written profile", |s| s.texts() == ["power-saver"]);
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(dir);
}

/// (S-tools) `strand report` goes through the snapshot hop: logic asks
/// main, main's half comes back, and the socket's answer is it with
/// logic's half added (the PSS, the version, the compositor's name); an
/// answer no request waits for is dropped.
#[test]
fn a_report_is_mains_snapshot_with_logics_half() {
    let dir = temp_dir("report");
    std::fs::write(dir.join("bar.strand"), "bar Top {\n  text \"hi\"\n}\n").unwrap();
    let program = load(&dir);
    let socket = dir.join("ipc.sock");
    let (to_main, from_logic) = calloop::channel::channel::<ToMain>();
    let live = Live {
        socket: Some(socket.clone()),
        to_main: Some(to_main),
        tokens: None,
        drawn: None,
        ..Live::default()
    };
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t = std::thread::spawn(move || logic(program, Storage::none(), from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| s.texts() == ["hi"]);
    let client = std::thread::spawn(move || {
        let mut c =
            std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
        ipc::request(
            &mut c,
            &ipc::Request::Report { save: None },
            Duration::from_secs(10),
        )
        .unwrap()
    });
    // Main: takes the snapshot it is asked for.
    let mut main = calloop::EventLoop::<Vec<ToMain>>::try_new().unwrap();
    main.handle()
        .insert_source(from_logic, |e, _, got| {
            if let Event::Msg(msg) = e {
                got.push(msg);
            }
        })
        .unwrap();
    let mut got = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while got.is_empty() {
        assert!(Instant::now() < deadline, "main was never asked");
        main.dispatch(Some(Duration::from_millis(50)), &mut got)
            .unwrap();
    }
    let ToMain::Snapshot {
        kind: SnapshotKind::Report,
        reply,
    } = got.remove(0)
    else {
        panic!("{got:?}");
    };
    let mains = json!({"compositor": {"globals": [{"interface": "wl_output", "version": 4}]},
                       "outputs": [], "surfaces": [], "gpu": {"status": "unused"}});
    to_logic
        .send(ToLogic::Snapshot(Snapshot {
            reply,
            data: mains,
            bundle: None,
        }))
        .unwrap();
    let ans = client.join().unwrap();
    assert_eq!(ans["ok"], true, "{ans}");
    let r = &ans["report"];
    assert_eq!(r["compositor"]["globals"][0]["interface"], "wl_output");
    assert_eq!(r["gpu"]["status"], "unused");
    assert!(r["compositor"].get("name").is_some(), "{ans}");
    assert!(
        r["memory"]["pss_kb"].as_u64().is_some_and(|kb| kb > 0),
        "{ans}"
    );
    assert_eq!(r["strand"], env!("CARGO_PKG_VERSION"));
    to_logic
        .send(ToLogic::Snapshot(Snapshot {
            reply,
            data: json!({}),
            bundle: None,
        }))
        .unwrap();
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(dir);
}

/// (M5, design.md Paint) `inspect.node` on a `shader` node that draws
/// nothing says why, from the GPU status main told logic: no device and
/// its reason, or the device starting; once the GPU is up it says
/// nothing, and a node that is not a shader never does.
#[test]
fn a_shader_node_pane_says_why_it_draws_nothing() {
    let dir = temp_dir("inspect-shader-why");
    std::fs::write(
        dir.join("bar.strand"),
        "bar Top {\n  shader \"still.wgsl\" { width: 20; height: 20 }\n  box { width: 20 }\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("still.wgsl"),
        "@fragment\nfn main(v: StrandVertex) -> @location(0) vec4<f32> {\n    \
         return vec4<f32>(0.5, 0.25, 0.0, 0.5);\n}\n",
    )
    .unwrap();
    let program = load(&dir);
    let socket = dir.join("ipc.sock");
    let live = Live {
        socket: Some(socket.clone()),
        ..Live::default()
    };
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    to_logic
        .send(ToLogic::GpuStatus(strand_scene::GpuStatus::Unavailable {
            reason: "no Vulkan adapter".into(),
        }))
        .unwrap();
    let t = std::thread::spawn(move || logic(program, Storage::none(), from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| {
        !s.of_kind(NodeKind::Shader).is_empty() && !s.of_kind(NodeKind::Box).is_empty()
    });
    let node = |k| strand_compiler::instantiate::inspect::node_ref(m.scene.of_kind(k)[0]);
    let (shader, boxed) = (node(NodeKind::Shader), node(NodeKind::Box));
    let mut c = std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    let mut pane = |id: &str| -> Json {
        let req = ipc::Request::InspectNode { id: id.into() };
        let ans = ipc::request(&mut c, &req, Duration::from_secs(10)).unwrap();
        assert_eq!(ans["ok"], true, "{ans}");
        ans
    };
    assert_eq!(
        pane(&shader)["why"],
        "its file does not run: no GPU (no Vulkan adapter); the CPU draws everything else"
    );
    assert_eq!(pane(&boxed).get("why"), None);
    // The GPU starting, then up (main's status reaches logic on its own
    // channel: asked again until it has).
    let mut until = |status: strand_scene::GpuStatus, want: Option<&str>| {
        to_logic.send(ToLogic::GpuStatus(status)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let got = pane(&shader);
            if got.get("why").and_then(Json::as_str) == want {
                return;
            }
            assert!(Instant::now() < deadline, "never {want:?}: {got}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    until(
        strand_scene::GpuStatus::Starting,
        Some("its file does not run yet: the GPU is starting"),
    );
    until(
        strand_scene::GpuStatus::Up(strand_scene::AdapterInfo {
            name: "a GPU".into(),
            driver: "a driver".into(),
            software: false,
        }),
        None,
    );
    drop(c);
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// (S-inspect, wave 3) The inspector over the socket: pick mode, the
/// outline and the flash go to main and belong to the client that asked;
/// a pick on main reaches it as a `picked` event; `inspect.node` carries
/// main's layouts; and the client's disconnect ends all three on main.
/// A second client taking pick mode tells the first it ended; an end or
/// a pick main sent before acting on a newer `inspect.pick` is ignored.
#[test]
fn the_inspector_belongs_to_its_client() {
    use std::io::{BufRead as _, Write as _};
    let dir = temp_dir("inspector");
    std::fs::write(
        dir.join("bar.strand"),
        "bar Top {\n  box { id: t\n    width: 20 }\n}\n",
    )
    .unwrap();
    let program = load(&dir);
    let socket = dir.join("ipc.sock");
    let (to_main, from_logic) = calloop::channel::channel::<ToMain>();
    let live = Live {
        socket: Some(socket.clone()),
        to_main: Some(to_main),
        ..Live::default()
    };
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t = std::thread::spawn(move || logic(program, Storage::none(), from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| !s.of_kind(NodeKind::Box).is_empty());
    let target = m.scene.of_kind(NodeKind::Box)[0];
    let id = strand_compiler::instantiate::inspect::node_ref(target);
    let mut main = calloop::EventLoop::<Vec<ToMain>>::try_new().unwrap();
    main.handle()
        .insert_source(from_logic, |e, _, got| {
            if let Event::Msg(msg) = e {
                got.push(msg);
            }
        })
        .unwrap();
    let mut got = Vec::new();
    let mut told = |n: usize| -> Vec<ToMain> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while got.len() < n {
            assert!(Instant::now() < deadline, "main was told only {got:?}");
            main.dispatch(Some(Duration::from_millis(20)), &mut got)
                .unwrap();
        }
        std::mem::take(&mut got)
    };
    let connect = || {
        let s = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        (s.try_clone().unwrap(), std::io::BufReader::new(s))
    };
    let send = |w: &mut std::os::unix::net::UnixStream, req: &ipc::Request| {
        w.write_all(ipc::encode(req).as_bytes()).unwrap();
    };
    let read = |r: &mut std::io::BufReader<std::os::unix::net::UnixStream>| -> Json {
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let (mut aw, mut ar) = connect();
    send(&mut aw, &ipc::Request::InspectPick { on: true });
    assert_eq!(read(&mut ar), json!({"ok": true}));
    assert!(matches!(
        told(1)[..],
        [ToMain::PickMode { on: true, seq: 1 }]
    ));
    // A pick on main: the client hears it.
    to_logic
        .send(ToLogic::Picked(PickEvent::Picked {
            surface: SurfaceId(4),
            node: Some(target),
            seq: 1,
        }))
        .unwrap();
    assert_eq!(
        read(&mut ar),
        json!({"event": "picked", "surface": 4, "node": id})
    );
    send(
        &mut aw,
        &ipc::Request::InspectHighlight {
            id: Some(id.clone()),
        },
    );
    assert_eq!(read(&mut ar), json!({"ok": true}));
    send(&mut aw, &ipc::Request::InspectFlash { on: true });
    assert_eq!(read(&mut ar), json!({"ok": true}));
    let msgs = told(2);
    assert!(
        matches!(msgs[..], [ToMain::Highlight(Some(n)), ToMain::DamageFlash(true)] if n == target),
        "{msgs:?}"
    );
    // `inspect.node`: the pane, with main's layouts.
    send(&mut aw, &ipc::Request::InspectNode { id: id.clone() });
    let msgs = told(1);
    let [
        ToMain::Snapshot {
            kind: SnapshotKind::Layout { node },
            reply,
        },
    ] = msgs[..]
    else {
        panic!("{msgs:?}");
    };
    assert_eq!(node, target);
    let layout = json!([{"surface": 4, "x": 0.0, "y": 0.0, "width": 20.0, "height": 30.0}]);
    to_logic
        .send(ToLogic::Snapshot(Snapshot {
            reply,
            data: layout.clone(),
            bundle: None,
        }))
        .unwrap();
    let pane = read(&mut ar);
    assert_eq!(pane["ok"], true, "{pane}");
    assert_eq!(pane["node"]["id"], id.as_str());
    assert_eq!(pane["node"]["identity"]["id"], "t");
    assert_eq!(pane["layout"], layout);
    // Another client takes pick mode: the first hears it ended. A
    // click main picked in the first's pick mode, read after the second
    // took it, is stale: it reaches neither (inspect-r2-2).
    let (mut bw, mut br) = connect();
    send(&mut bw, &ipc::Request::InspectPick { on: true });
    assert_eq!(read(&mut br), json!({"ok": true}));
    assert_eq!(read(&mut ar), json!({"event": "pick_ended"}));
    to_logic
        .send(ToLogic::Picked(PickEvent::Picked {
            surface: SurfaceId(4),
            node: Some(target),
            seq: 1,
        }))
        .unwrap();
    assert!(matches!(
        told(1)[..],
        [ToMain::PickMode { on: true, seq: 2 }]
    ));
    // The first goes: its outline and flash end; pick mode is the
    // second's and stays.
    drop((aw, ar));
    let msgs = told(2);
    assert!(
        matches!(
            msgs[..],
            [ToMain::Highlight(None), ToMain::DamageFlash(false)]
        ),
        "{msgs:?}"
    );
    // Main ends pick mode (a lock, an unmap): the second hears it, and
    // its going then tells main nothing more.
    // An end main sent for the first's pick mode, read after the
    // second's took it (main has turned pick mode on again), is stale:
    // the second keeps pick mode and its picks (inspect-r1-2).
    to_logic
        .send(ToLogic::Picked(PickEvent::Ended { seq: 1 }))
        .unwrap();
    to_logic
        .send(ToLogic::Picked(PickEvent::Picked {
            surface: SurfaceId(4),
            node: None,
            seq: 2,
        }))
        .unwrap();
    assert_eq!(
        read(&mut br),
        json!({"event": "picked", "surface": 4, "node": null})
    );
    to_logic
        .send(ToLogic::Picked(PickEvent::Ended { seq: 2 }))
        .unwrap();
    assert_eq!(read(&mut br), json!({"event": "pick_ended"}));
    drop((bw, br));
    let mut rest = Vec::new();
    let quiet = Instant::now() + Duration::from_millis(300);
    while Instant::now() < quiet {
        main.dispatch(Some(Duration::from_millis(20)), &mut rest)
            .unwrap();
    }
    assert!(rest.is_empty(), "{rest:?}");
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(dir);
}

/// (S-inspect, wave 3; inspect-r1-5) The outline across a lock: while a
/// lock is shown `inspect.highlight` of a node is refused (as
/// `inspect.pick` is) and the outline its client asked before the lock
/// is hidden (main clears it), then drawn again after the unlock, so
/// the client is never left believing a node is outlined when nothing
/// is; pick mode ends with the lock and its client hears so.
#[test]
fn the_outline_hides_while_locked_and_returns_after() {
    use std::io::{BufRead as _, Write as _};
    use strand_compiler::instantiate::SessionLock;
    let dir = temp_dir("inspector-lock");
    std::fs::write(
        dir.join("bar.strand"),
        "export state locked = false\nlock L {\n  open: <-> locked\n  on key(k) { auth.submit(k.name) }\n  text \"l\"\n}\nbar Top {\n  on click { locked = true }\n  box { id: t\n    width: 20 }\n}\n",
    )
    .unwrap();
    let program = load(&dir);
    let socket = dir.join("ipc.sock");
    let (to_main, from_logic) = calloop::channel::channel::<ToMain>();
    let live = Live {
        socket: Some(socket.clone()),
        to_main: Some(to_main),
        ..Live::default()
    };
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t = std::thread::spawn(move || logic(program, Storage::none(), from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| !s.of_kind(NodeKind::Box).is_empty());
    let target = m.scene.of_kind(NodeKind::Box)[0];
    let bar = m.scene.of_kind(NodeKind::Bar)[0];
    let id = strand_compiler::instantiate::inspect::node_ref(target);
    let mut main = calloop::EventLoop::<Vec<ToMain>>::try_new().unwrap();
    main.handle()
        .insert_source(from_logic, |e, _, got| {
            if let Event::Msg(msg) = e {
                got.push(msg);
            }
        })
        .unwrap();
    let mut got = Vec::new();
    let mut told = |n: usize| -> Vec<ToMain> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while got.len() < n {
            assert!(Instant::now() < deadline, "main was told only {got:?}");
            main.dispatch(Some(Duration::from_millis(20)), &mut got)
                .unwrap();
        }
        std::mem::take(&mut got)
    };
    let s = std::os::unix::net::UnixStream::connect(&socket).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let (mut w, mut r) = (s.try_clone().unwrap(), std::io::BufReader::new(s));
    let mut ask = |req: &ipc::Request| {
        w.write_all(ipc::encode(req).as_bytes()).unwrap();
    };
    let mut read = || -> Json {
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let highlight = ipc::Request::InspectHighlight {
        id: Some(id.clone()),
    };
    ask(&highlight);
    assert_eq!(read(), json!({"ok": true}));
    ask(&ipc::Request::InspectPick { on: true });
    assert_eq!(read(), json!({"ok": true}));
    let msgs = told(2);
    assert!(
        matches!(msgs[..], [ToMain::Highlight(Some(n)), ToMain::PickMode { on: true, .. }] if n == target),
        "{msgs:?}"
    );
    // The bar locks the session; the compositor reports it.
    to_logic
        .send(ToLogic::Event {
            node: bar,
            input: None,
            event: NodeEvent::Click,
        })
        .unwrap();
    m.until("the lock", |s| !s.of_kind(NodeKind::Lock).is_empty());
    to_logic
        .send(ToLogic::LockState(SessionLock::Locked))
        .unwrap();
    assert_eq!(read(), json!({"event": "pick_ended"}));
    ask(&highlight);
    assert_eq!(
        read(),
        json!({"ok": false, "error": "the session is locked: nothing is outlined"})
    );
    // Unlocked: the outline its client still owns is drawn again.
    to_logic
        .send(ToLogic::LockState(SessionLock::Unlocked))
        .unwrap();
    let msgs = told(1);
    assert!(
        matches!(msgs[..], [ToMain::Highlight(Some(n))] if n == target),
        "{msgs:?}"
    );
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(dir);
}

/// Live reload without Wayland: the watcher and the compiler worker
/// feed the logic thread. A prop edit and an added node keep the
/// bar's state; a broken save keeps the last good tree and, after
/// 250 ms, opens the overlay listing the error with its fix; the fix
/// takes it away; `strand watch` streams each reload and `strand
/// reload` answers with its event.
/// A config that compiles with warnings (a check that could not run,
/// a `from poll` path naming a program): logged, and told to each
/// `strand watch` that subscribes, the boot's included; the reload
/// event that no longer has them resolves them.
#[test]
fn check_warnings_reach_strand_watch_and_are_resolved() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("warnings");
    let prog = dir.join("prog");
    std::fs::write(&prog, "#!/bin/sh\necho a=1\n").unwrap();
    std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(dir.join("doc"), "a=1\n").unwrap();
    let src = |path: &str| {
        format!(
            "service t from poll \"{path}\" every 5s {{ a: text = a }}\nbar Top {{ text \"x\" }}\n"
        )
    };
    let file = dir.join("bar.strand");
    std::fs::write(&file, src("./prog")).unwrap();
    let socket = dir.join("ipc.sock");
    let (wtx, wrx) = calloop::channel::channel();
    let (compiler, boot) = Worker::spawn(&dir, None, wtx).unwrap();
    assert!(boot.build.is_some());
    assert_eq!(
        boot.diagnostics
            .iter()
            .map(|d| d.code.to_string())
            .collect::<Vec<_>>(),
        ["check::poll_program"]
    );
    let live = Live {
        worker: Some(wrx),
        jobs: Some(compiler.jobs()),
        socket: Some(socket.clone()),
        buses: None,
        icon_theme_switched: None,
        requests_to: None,
        events_to: None,
        own_writes: None,
        to_main: None,
        tokens: None,
        drawn: None,
    };
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t = std::thread::spawn(move || logic(boot, Storage::none(), from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| s.texts() == ["x"]);
    let mut events =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    let ok = ipc::request(&mut events, &ipc::Request::Watch, Duration::from_secs(10)).unwrap();
    assert_eq!(ok["ok"], true);
    let mut next_event = || {
        let mut line = String::new();
        std::io::BufRead::read_line(&mut events, &mut line).unwrap();
        serde_json::from_str::<Json>(&line).unwrap()
    };
    // The boot's warning, at once.
    let ev = next_event();
    assert_eq!(ev["event"], "notices", "{ev}");
    assert_eq!(ev["diagnostics"][0]["severity"], "warning", "{ev}");
    assert_eq!(ev["diagnostics"][0]["code"], "check::poll_program", "{ev}");
    assert!(ipc::describe(&ev).contains("is a program"), "{ev}");
    // Fixed: the reload commits with no warning (resolved).
    std::fs::write(&file, src("./doc")).unwrap();
    let ev = next_event();
    assert_eq!(ev["event"], "reload", "{ev}");
    assert_eq!(ev["diagnostics"], json!([]), "{ev}");
    // A watcher subscribing now hears nothing more.
    let mut late =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    let ok = ipc::request(&mut late, &ipc::Request::Watch, Duration::from_secs(10)).unwrap();
    assert_eq!(ok["ok"], true);
    // Broken again by a reload: the reload event carries it.
    std::fs::write(&file, src("./prog")).unwrap();
    let ev = next_event();
    assert_eq!(ev["diagnostics"][0]["code"], "check::poll_program", "{ev}");
    let mut line = String::new();
    std::io::BufRead::read_line(&mut late, &mut line).unwrap();
    let ev: Json = serde_json::from_str(&line).unwrap();
    assert_eq!(
        ev["event"], "reload",
        "the late watcher's first event: {ev}"
    );
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// (build-ready review) A handler failing the same way is reported once
/// (decisions.md handler-fault-repeat), but a `strand watch` started
/// after that hears it at its next failing run, then once only
/// (decisions.md handler-fault-repeat-watch). Each step is read up to a
/// host notice sent after it, so "nothing heard" is a sequence, not a
/// quiet window.
#[test]
fn a_late_watch_hears_a_handler_still_failing_the_same_way() {
    let dir = temp_dir("fault-late-watch");
    std::fs::write(
        dir.join("bar.strand"),
        "state zero = 0\nstate tries = 0\nstate n = 0\n\
         bar Top {\n  box { on click { tries += 1; n = 1 / zero } }\n  \
         text join(\"\", \"t\", tries)\n}\n",
    )
    .unwrap();
    let socket = dir.join("ipc.sock");
    let (compiler, to_logic, t, mut m) = spawn_live(&dir, Some(socket.clone()));
    m.until("the bar", |s| s.texts() == ["t0"]);
    let boxes = m.scene.of_kind(NodeKind::Box);
    let watch = || {
        let s = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut r = std::io::BufReader::new(s);
        let ok = ipc::request(&mut r, &ipc::Request::Watch, Duration::from_secs(10)).unwrap();
        assert_eq!(ok["ok"], true);
        r
    };
    // The events `w` hears up to the host notice `mark`: whether a fault
    // came first.
    let faulted_before = |w: &mut std::io::BufReader<std::os::unix::net::UnixStream>,
                          mark: &str| {
        let mut fault = false;
        loop {
            let mut line = String::new();
            std::io::BufRead::read_line(w, &mut line)
                .unwrap_or_else(|e| panic!("no `{mark}`: {e}"));
            let ev: Json = serde_json::from_str(&line).unwrap();
            if ev["event"] == "fault" {
                assert!(
                    ev["message"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("on click"),
                    "{ev}"
                );
                fault = true;
            } else if ev["notices"] == json!([mark]) {
                return fault;
            }
        }
    };
    let mut click = |n: usize| {
        to_logic
            .send(ToLogic::Event {
                input: None,
                node: boxes[0],
                event: NodeEvent::Click,
            })
            .unwrap();
        let want = format!("t{n}");
        m.until(&want, |s| s.texts().contains(&want));
        to_logic
            .send(ToLogic::Notice(format!("after {n}")))
            .unwrap();
    };
    let mut early = watch();
    click(1);
    assert!(faulted_before(&mut early, "after 1"), "the first failure");
    click(2);
    assert!(
        !faulted_before(&mut early, "after 2"),
        "the same failure again"
    );
    let mut late = watch();
    click(3);
    assert!(
        faulted_before(&mut late, "after 3"),
        "a watch started since hears the failure at its next run"
    );
    assert!(faulted_before(&mut early, "after 3"), "the early watch too");
    click(4);
    assert!(!faulted_before(&mut late, "after 4"), "then once only");
    assert!(!faulted_before(&mut early, "after 4"), "then once only");
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn saves_reload_live_with_state_kept() {
    let dir = temp_dir("live");
    let bar = |opacity: &str, extra: &str| {
        format!(
            "bar Top {{\n  state n = 0\n  on click {{ n += 1 }}\n  text join(\" \", \"n\", n) {{ opacity: {opacity} }}\n{extra}}}\n"
        )
    };
    let file = dir.join("bar.strand");
    std::fs::write(&file, bar("0.5", "")).unwrap();
    let socket = dir.join("ipc.sock");
    let (wtx, wrx) = calloop::channel::channel();
    let (compiler, boot) = Worker::spawn(&dir, None, wtx).unwrap();
    let (give, take) = std::sync::mpsc::channel();
    let live = Live {
        worker: Some(wrx),
        jobs: Some(compiler.jobs()),
        socket: Some(socket.clone()),
        buses: None,
        icon_theme_switched: None,
        requests_to: Some(logic::RequestsTo(Box::new(move |r| {
            let _ = give.send(r);
        }))),
        events_to: None,
        own_writes: None,
        to_main: None,
        tokens: None,
        drawn: None,
    };
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t = std::thread::spawn(move || logic(boot, Storage::none(), from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| s.texts() == ["n 0"]);
    let root = m.scene.roots()[0];
    to_logic
        .send(ToLogic::Event {
            input: None,
            node: root,
            event: NodeEvent::Click,
        })
        .unwrap();
    m.until("a click", |s| s.texts() == ["n 1"]);
    // A watcher.
    let mut events =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    let ok = ipc::request(&mut events, &ipc::Request::Watch, Duration::from_secs(10)).unwrap();
    assert_eq!(ok["ok"], true);
    let mut next_event = || {
        let mut line = String::new();
        std::io::BufRead::read_line(&mut events, &mut line).unwrap();
        serde_json::from_str::<Json>(&line).unwrap()
    };
    // A prop edit: patched in place, the state kept.
    let text = m.scene.of_kind(strand_scene::NodeKind::Text)[0];
    std::fs::write(&file, bar("0.75", "")).unwrap();
    m.until("the new opacity", |s| {
        s.prop(text, strand_scene::Prop::Opacity) == Some(&PropValue::Number(0.75))
    });
    assert_eq!(m.texts(), ["n 1"]);
    let ev = next_event();
    assert_eq!(ev["event"], "reload");
    assert_eq!(ev["classes"], json!(["prop"]), "{ev}");
    assert!(ev["timing"]["total_ms"].as_f64().is_some(), "{ev}");
    // A node added: created, the old ones kept.
    std::fs::write(&file, bar("0.75", "  text \"new\"\n")).unwrap();
    m.until("the new node", |s| s.texts().len() == 2);
    assert_eq!(m.texts(), ["n 1", "new"]);
    assert_eq!(next_event()["classes"], json!(["node-added"]));
    // Broken: the bar keeps running; after 250 ms the overlay.
    std::fs::write(&file, bar("0.75", "  txet \"new\"\n")).unwrap();
    let ev = next_event();
    assert!(ev["held"].as_array().is_some_and(|h| h.len() == 1), "{ev}");
    assert_eq!(ev["diagnostics"][0]["severity"], "error", "{ev}");
    assert_eq!(ev["diagnostics"][0]["help"], "did you mean `text`?", "{ev}");
    m.until("the overlay", |s| {
        s.of_kind(strand_scene::NodeKind::Panel).len() == 1
    });
    let listed = m.texts().join("\n");
    assert!(listed.contains("bar.strand:5:3: error"), "{listed}");
    assert!(listed.contains("did you mean `text`?"), "{listed}");
    assert!(
        m.texts().contains(&"n 1".to_string()),
        "the last good tree runs"
    );
    // Fixed: committed, the overlay gone, the state still kept.
    std::fs::write(&file, bar("0.75", "  text \"fixed\"\n")).unwrap();
    m.until("the fix", |s| {
        s.of_kind(strand_scene::NodeKind::Panel).is_empty() && s.texts().len() == 2
    });
    assert_eq!(m.texts(), ["fixed", "n 1"]);
    let ev = next_event();
    assert_eq!(ev["diagnostics"], json!([]), "{ev}");
    assert_eq!(ev["kept_over_default"], json!([]), "{ev}");
    assert_eq!(ev["ambiguous"], json!([]), "{ev}");
    // A new default while the cell holds another value: kept, and
    // `strand watch` names the cell (not only in prose).
    std::fs::write(
        &file,
        bar("0.75", "  text \"fixed\"\n").replace("state n = 0", "state n = 7"),
    )
    .unwrap();
    let ev = next_event();
    assert_eq!(ev["classes"], json!(["state-default"]), "{ev}");
    let kept = &ev["kept_over_default"];
    assert_eq!(kept.as_array().map(Vec::len), Some(1), "{ev}");
    assert!(
        kept[0]["path"].as_str().is_some_and(|p| p.ends_with(".n")),
        "{ev}"
    );
    assert_eq!(kept[0]["shown"], "1", "{ev}");
    assert_eq!(m.texts(), ["fixed", "n 1"]);
    // `strand reload`: answered with its event once done.
    let mut client =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    let ans = ipc::request(
        &mut client,
        &ipc::Request::Reload { hard: false },
        Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(ans["ok"], true, "{ans}");
    assert_eq!(ans["event"]["requested"], true, "{ans}");
    // A client that half-closes after its request (`nc -N`) still
    // gets its answer.
    {
        use std::io::{Read, Write};
        let mut raw = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        raw.write_all(ipc::encode(&ipc::Request::Reload { hard: false }).as_bytes())
            .unwrap();
        raw.shutdown(std::net::Shutdown::Write).unwrap();
        raw.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut answer = String::new();
        raw.read_to_string(&mut answer).unwrap();
        let ans: Json = serde_json::from_str(answer.trim()).unwrap();
        assert_eq!(ans["ok"], true, "{ans}");
    }
    // (M5 0b) The commands M5 adds are answered as unknown until their
    // streams serve them, M4's answer word for word; the connection
    // stays open (the reload below uses it).
    // S-ipc serves `get`, `toggle`, `call` and `clear`: a path this
    // shell lacks is refused on its merits, and the connection stays.
    for (req, why) in [
        (ipc::Request::Get { path: "a.b".into() }, "a.b"),
        (ipc::Request::Toggle { path: "a.b".into() }, "a.b"),
        (
            ipc::Request::Call {
                target: "notifications.claer".into(),
                args: vec![],
            },
            "did you mean `clear`?",
        ),
        (
            ipc::Request::Clear {
                path: "$nothing".into(),
            },
            "no token `$nothing`",
        ),
    ] {
        let ans = ipc::request(&mut client, &req, Duration::from_secs(10)).unwrap();
        assert_eq!(ans["ok"], false, "{req:?}");
        let said = ans["error"].as_str().unwrap();
        assert!(said.contains(why), "{req:?}: {said}");
    }
    // (S-tools) `report` is served; with no main thread to ask, it says
    // so.
    let ans = ipc::request(
        &mut client,
        &ipc::Request::Report { save: None },
        Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(
        ans,
        json!({"ok": false, "error": "no display thread to report on"})
    );
    // (S-inspect, wave 3) Pick mode, the outline and the flash are
    // served; with no main thread to draw them, they say so.
    for (req, why) in [
        (
            ipc::Request::InspectPick { on: true },
            "no display thread to pick on",
        ),
        (
            ipc::Request::InspectHighlight { id: None },
            "no display thread to draw on",
        ),
        (
            ipc::Request::InspectHighlight {
                id: Some("999999.0".into()),
            },
            "no node `999999.0`",
        ),
        (
            ipc::Request::InspectFlash { on: false },
            "no display thread to draw on",
        ),
    ] {
        let ans = ipc::request(&mut client, &req, Duration::from_secs(10)).unwrap();
        assert_eq!(ans, json!({"ok": false, "error": why}), "{req:?}");
    }
    // (S-ipc, wave 2) The inspector's `inspect.node`, `inspect.dump` and
    // `reset{node}` are served: a node they cannot read or find is
    // refused, and the connection stays.
    for (req, why) in [
        (
            ipc::Request::InspectNode { id: "1v0".into() },
            "`1v0` is not a node id",
        ),
        (
            ipc::Request::InspectNode {
                id: "999999.0".into(),
            },
            "no node `999999.0`",
        ),
        (
            ipc::Request::InspectDump {
                surface: Some("999999.0".into()),
            },
            "no node `999999.0`",
        ),
        (
            ipc::Request::ResetNode {
                node: "999999.0".into(),
            },
            "no node `999999.0`",
        ),
    ] {
        let ans = ipc::request(&mut client, &req, Duration::from_secs(10)).unwrap();
        assert_eq!(ans["ok"], false, "{req:?}");
        let said = ans["error"].as_str().unwrap();
        assert!(said.contains(why), "{req:?}: {said}");
    }
    // The dump of every surface: the bar's root first, in tree order.
    let ask = |req: &ipc::Request| {
        let mut c =
            std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
        ipc::request(&mut c, req, Duration::from_secs(10)).unwrap()
    };
    let all = ask(&ipc::Request::InspectDump { surface: None });
    assert_eq!(all["ok"], true, "{all}");
    let nodes = all["nodes"].as_array().unwrap();
    let bar_ref = strand_compiler::instantiate::inspect::node_ref(root);
    assert_eq!(nodes[0]["id"], bar_ref.as_str(), "{all}");
    assert_eq!(nodes[0]["parent"], Json::Null, "{all}");
    let files = all["files"].as_object().unwrap();
    assert!(
        files.len() == 1 && files.keys().all(|f| f.ends_with("bar.strand")),
        "{all}"
    );
    // One surface's dump is its tree; one node's pane is that node.
    let one = ask(&ipc::Request::InspectDump {
        surface: Some(bar_ref.clone()),
    });
    assert_eq!(one["nodes"], all["nodes"], "{one}");
    let pane = ask(&ipc::Request::InspectNode {
        id: bar_ref.clone(),
    });
    assert_eq!(pane["ok"], true, "{pane}");
    assert_eq!(pane["node"], nodes[0], "{pane}");
    // Reset subtree: `n`, kept at 1 over its new default, then clicked
    // to 2 (no longer the kept value, so no `kept` badge, but its row
    // stays), goes to 7, and the reload overlay's kept row for it goes,
    // as `reset{path}`'s does.
    let kept_row = |s: &SceneMirror| s.texts().iter().any(|t| t.contains("(default changed)"));
    m.until("the kept row", |s| kept_row(s));
    to_logic
        .send(ToLogic::Event {
            input: None,
            node: root,
            event: NodeEvent::Click,
        })
        .unwrap();
    m.until("a click past the kept value, its row kept", |s| {
        s.texts().contains(&"n 2".to_string()) && kept_row(s)
    });
    let reset = ask(&ipc::Request::ResetNode {
        node: bar_ref.clone(),
    });
    assert_eq!(reset, json!({"ok": true, "reset": 1}), "{reset}");
    m.until("the subtree reset, its kept row gone", |s| {
        s.texts().contains(&"n 7".to_string()) && !kept_row(s)
    });
    // (S-ipc) A reload from the request channel (D-Bus) waits for its
    // load and is answered with its event, as a socket client's is.
    let requests = take.recv_timeout(Duration::from_secs(10)).unwrap();
    let ans = std::thread::spawn(move || {
        block_on(requests.call(ipc::Request::Reload { hard: false }).unwrap())
    })
    .join()
    .unwrap();
    assert_eq!(ans["ok"], true, "{ans}");
    assert_eq!(ans["event"]["event"], "reload", "{ans}");
    assert_eq!(ans["event"]["requested"], true, "{ans}");
    // `--hard`: state dropped, every surface recreated.
    let ans = ipc::request(
        &mut client,
        &ipc::Request::Reload { hard: true },
        Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(ans["event"]["classes"], json!(["hard"]), "{ans}");
    m.until("a fresh bar", |s| s.texts().contains(&"n 7".to_string()));
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    assert!(!socket.exists(), "the socket is removed at exit");
    let _ = std::fs::remove_dir_all(dir);
}

/// (removed-state-notice) The owner's save: `notify.strand` dropped
/// cells while `launcher.strand` gained one. The removed cells are no
/// rename (their file gained nothing), so the reload resets nothing and
/// opens no overlay. A rename then resets its cell with a warning, and
/// the overlay lists exactly the `reload` event's `notices`, the rows
/// `strand watch --json` reports.
#[test]
fn a_removed_cell_opens_no_overlay_and_the_overlay_lists_what_watch_says() {
    let dir = temp_dir("removed-state");
    let notify = "export state open_key = false\nexport state shown = false\n\
                  export state grown = false\n";
    let launcher = |cells: &[&str]| -> String {
        cells
            .iter()
            .map(|c| format!("export state {c} = false\n"))
            .collect()
    };
    let bar = |cells: &str| format!("bar Top {{ text join(\" \", \"b\", {cells}) }}\n");
    std::fs::write(dir.join("notify.strand"), notify).unwrap();
    std::fs::write(dir.join("launcher.strand"), launcher(&["wide"])).unwrap();
    std::fs::write(
        dir.join("bar.strand"),
        bar("launcher.wide, notify.open_key, notify.shown, notify.grown"),
    )
    .unwrap();
    let socket = dir.join("ipc.sock");
    let (compiler, to_logic, t, mut m) = spawn_live(&dir, Some(socket.clone()));
    m.until("the bar", |s| s.texts() == ["b false false false false"]);
    let mut events =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    let ok = ipc::request(&mut events, &ipc::Request::Watch, Duration::from_secs(10)).unwrap();
    assert_eq!(ok["ok"], true);
    // The next reload that committed (a save split across two loads
    // holds the first).
    let mut committed = || loop {
        let mut line = String::new();
        std::io::BufRead::read_line(&mut events, &mut line).unwrap();
        let ev = serde_json::from_str::<Json>(&line).unwrap();
        if ev["event"] == "reload"
            && ev["held"].as_array().is_some_and(Vec::is_empty)
            && ev["committed"].as_array().is_some_and(|c| !c.is_empty())
        {
            return ev;
        }
    };
    let notices = |ev: &Json| -> Vec<String> {
        ev["notices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap().to_string())
            .collect()
    };
    // Cells removed from one file, one added to another: nothing reset,
    // and no overlay through its quiet period (250 ms) and well past it.
    m.steady = true;
    std::fs::write(dir.join("notify.strand"), "export state open_key = false\n").unwrap();
    std::fs::write(dir.join("launcher.strand"), launcher(&["wide", "out"])).unwrap();
    std::fs::write(
        dir.join("bar.strand"),
        bar("launcher.wide, launcher.out, notify.open_key"),
    )
    .unwrap();
    let ev = committed();
    assert_eq!(ev["reset"], json!([]), "{ev}");
    assert_eq!(ev["notices"], json!([]), "{ev}");
    m.until("the saved bar", |s| s.texts() == ["b false false false"]);
    m.settle("after the save", Duration::from_millis(1000));
    m.steady = false;
    // A rename: its cell reset, with a warning in both.
    std::fs::write(dir.join("launcher.strand"), launcher(&["wider", "out"])).unwrap();
    std::fs::write(
        dir.join("bar.strand"),
        bar("launcher.wider, launcher.out, notify.open_key, \"r\""),
    )
    .unwrap();
    let ev = committed();
    assert_eq!(
        ev["reset"],
        json!([{"cell": "launcher.wide", "why": "renamed"}]),
        "{ev}"
    );
    assert_eq!(notices(&ev), ["launcher.wide: reset (renamed)"], "{ev}");
    m.until("the overlay", |s| {
        s.of_kind(strand_scene::NodeKind::Panel).len() == 1
    });
    let rows: Vec<String> = m
        .texts()
        .into_iter()
        .filter(|t| !t.starts_with("strand: ") && t != "×" && !t.starts_with("b "))
        .collect();
    assert_eq!(rows, notices(&ev), "the overlay's rows are watch's notices");
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(dir);
}

/// The live pipeline on `dir` (no cache): the compiler worker, the
/// logic thread with one monitor, a mirror of its scene.
fn spawn_live(
    dir: &Path,
    socket: Option<PathBuf>,
) -> (
    Worker,
    calloop::channel::Sender<ToLogic>,
    std::thread::JoinHandle<Result<(), String>>,
    Mirror,
) {
    spawn_live_with(dir, socket, None, Storage::none())
}

/// [`spawn_live`] with the services on `buses`, with storage.
fn spawn_live_with(
    dir: &Path,
    socket: Option<PathBuf>,
    buses: Option<strand_services::Buses>,
    storage: Storage,
) -> (
    Worker,
    calloop::channel::Sender<ToLogic>,
    std::thread::JoinHandle<Result<(), String>>,
    Mirror,
) {
    spawn_live_quiet(dir, socket, buses, storage, None)
}

/// [`spawn_live`] on a machine with the `strand-auth` helper or without.
fn spawn_live_helper(
    dir: &Path,
    socket: Option<PathBuf>,
    helper: bool,
) -> (
    Worker,
    calloop::channel::Sender<ToLogic>,
    std::thread::JoinHandle<Result<(), String>>,
    Mirror,
) {
    spawn_live_on(dir, socket, None, Storage::none(), None, helper)
}

/// [`spawn_live_with`] whose logic thread's overlay waits `quiet`
/// instead of `overlay::QUIET` (`None`: the real one).
fn spawn_live_quiet(
    dir: &Path,
    socket: Option<PathBuf>,
    buses: Option<strand_services::Buses>,
    storage: Storage,
    quiet: Option<Duration>,
) -> (
    Worker,
    calloop::channel::Sender<ToLogic>,
    std::thread::JoinHandle<Result<(), String>>,
    Mirror,
) {
    // (robustness) What these tests assert is the pipeline's own, on any
    // target: a helper is taken as installed, built here or not.
    spawn_live_on(dir, socket, buses, storage, quiet, true)
}

/// [`spawn_live_quiet`] with the logic thread told whether the `strand-auth`
/// helper is installed, whatever this target holds.
fn spawn_live_on(
    dir: &Path,
    socket: Option<PathBuf>,
    buses: Option<strand_services::Buses>,
    storage: Storage,
    quiet: Option<Duration>,
    helper: bool,
) -> (
    Worker,
    calloop::channel::Sender<ToLogic>,
    std::thread::JoinHandle<Result<(), String>>,
    Mirror,
) {
    let (wtx, wrx) = calloop::channel::channel();
    let (compiler, boot) = Worker::spawn(dir, None, wtx).unwrap();
    compiler.register_own_writes(&storage);
    let live = Live {
        worker: Some(wrx),
        jobs: Some(compiler.jobs()),
        socket,
        buses,
        icon_theme_switched: None,
        requests_to: None,
        events_to: None,
        own_writes: None,
        to_main: None,
        tokens: None,
        drawn: None,
    };
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t = std::thread::spawn(move || {
        crate::overlay::QUIET_ON_THIS_THREAD.with(|q| q.set(quiet));
        super::lock::HELPER_ON_THIS_THREAD.with(|h| h.set(Some(helper)));
        logic(boot, storage, from_main, tx, live)
    });
    (compiler, to_logic, t, Mirror::new(rx))
}

/// (m6-owner-fixes, review of the integration) `strand call` (and its
/// D-Bus front end) answers a refusal for an action the service could
/// not take, here `session.lock` while the system bus is unreachable
/// and `session` backs off; the program still hears it as
/// `session.failed`, as a handler's would be.
#[test]
fn strand_call_hears_an_action_the_service_could_not_take() {
    let dir = temp_dir("call-refused");
    std::fs::write(
        dir.join("bar.strand"),
        "state heard = \"\"\nbar Top {\n  on session.failed(a, e) { heard = heard + a + \";\" }\n  text session.available ? \"up\" : \"down\"\n  text heard\n}\n",
    )
    .unwrap();
    let gone = strand_services::Bus::Address("unix:path=/nonexistent/strand-test-bus".into());
    let socket = dir.join("ipc.sock");
    let (compiler, to_logic, t, mut m) = spawn_live_with(
        &dir,
        Some(socket.clone()),
        Some(strand_services::Buses {
            session: gone.clone(),
            system: gone,
        }),
        Storage::none(),
    );
    m.until("the bar", |s| s.texts() == ["down", ""]);
    let mut client =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    let ans = ipc::request(
        &mut client,
        &ipc::Request::Call {
            target: "session.lock".into(),
            args: vec![],
        },
        Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(ans["ok"], false, "{ans}");
    let said = ans["error"].as_str().unwrap_or_default();
    assert!(said.starts_with("session.lock: `lock`: "), "{said}");
    m.until("the program heard it", |s| s.texts() == ["down", "lock;"]);
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(dir);
}

/// A first config with a typo and no last good version: nothing runs
/// but the overlay; the fix mounts the per-monitor bar with `screen`
/// in scope (the builtin services are there from the start).
#[test]
fn a_config_broken_at_first_boot_runs_once_fixed() {
    let dir = temp_dir("first-boot");
    let file = dir.join("bar.strand");
    std::fs::write(&file, "bar Top {\n  txet screen.name\n}\n").unwrap();
    let (compiler, to_logic, t, mut m) = spawn_live(&dir, None);
    m.until("the overlay", |s| {
        s.of_kind(strand_scene::NodeKind::Panel).len() == 1
    });
    std::fs::write(&file, "bar Top {\n  text screen.name\n}\n").unwrap();
    m.until("the bar", |s| {
        s.of_kind(strand_scene::NodeKind::Panel).is_empty() && s.texts() == ["DP-1"]
    });
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(dir);
}

/// While the lock is shown, saves that change it wait: `strand watch`
/// and `strand reload` hear `"deferred": true` at once, a second
/// deferred save absorbs the first, and after the unlock both the
/// lock edit and the bar edit land. The lock is driven as the binary
/// drives it (`run/lock.rs`): the compositor's `Locked` and, after an
/// `auth` success, `Unlocked` reach logic as `ToLogic::LockState`; while
/// locked a config write of `false` changes nothing, and the unlock
/// writes the two-way `open` false itself.
#[test]
fn lock_edits_wait_for_the_unlock_and_then_land() {
    use strand_compiler::instantiate::SessionLock;
    let dir = temp_dir("lock");
    let src = |lock: &str, bar: &str| {
        format!(
            "export state locked = true\nlock L {{\n  open: <-> locked\n  on click {{ locked = false }}\n  on key(k) {{ auth.submit(k.name) }}\n  text \"{lock}\"\n}}\nbar Top {{\n  on click {{ locked = true }}\n  text \"{bar}\"\n}}\n"
        )
    };
    let file = dir.join("shell.strand");
    std::fs::write(&file, src("lock a", "bar a")).unwrap();
    let socket = dir.join("ipc.sock");
    let (compiler, to_logic, t, mut m) = spawn_live(&dir, Some(socket.clone()));
    m.until("lock and bar", |s| {
        let mut t = s.texts();
        t.sort();
        t == ["bar a", "lock a"]
    });
    // The compositor locks the session.
    to_logic
        .send(ToLogic::LockState(SessionLock::Locked))
        .unwrap();
    let mut events =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    let ok = ipc::request(&mut events, &ipc::Request::Watch, Duration::from_secs(10)).unwrap();
    assert_eq!(ok["ok"], true);
    let mut next_event = || heard(&mut events);
    // An edit that leaves the lock alone commits at once, lock shown.
    std::fs::write(&file, src("lock a", "bar a2")).unwrap();
    let ev = next_event();
    assert_eq!(ev["deferred"], false, "{ev}");
    m.until("the bar edit while locked", |s| {
        s.texts().contains(&"bar a2".to_string())
    });
    std::fs::write(&file, src("lock b", "bar b")).unwrap();
    let ev = next_event();
    assert_eq!(ev["deferred"], true, "{ev}");
    assert_eq!(ev["classes"], json!(["lock-deferred"]), "{ev}");
    assert_eq!(
        ev["notices"],
        json!(["shell.strand: waits for the unlock (the lock changed while it is shown)"]),
        "{ev}"
    );
    // Once a lock edit waits, a later save waits with it (the
    // loader's sources carry the lock edit; decisions.md).
    // `strand reload --hard` while locked: answered at once,
    // deferred (and it absorbs the deferred save).
    let mut client =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    std::fs::write(&file, src("lock b", "bar c")).unwrap();
    let ev = next_event();
    assert_eq!(ev["deferred"], true, "{ev}");
    // A save that waits only because a lock edit does is told so.
    assert!(
        ev["notices"].as_array().is_some_and(|n| n.contains(&json!(
            "shell.strand: waits for the unlock (a lock edit is waiting)"
        ))),
        "{ev}"
    );
    let ans = ipc::request(
        &mut client,
        &ipc::Request::Reload { hard: true },
        Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(ans["event"]["deferred"], true, "{ans}");
    let _ = next_event();
    assert_eq!(m.texts(), ["bar a2", "lock a"], "nothing committed yet");
    // A config write of `false` while locked: the lock stays shown and
    // the edits keep waiting (only a password unlocks).
    let lock = m.scene.of_kind(strand_scene::NodeKind::Lock)[0];
    to_logic
        .send(ToLogic::Event {
            input: None,
            node: lock,
            event: NodeEvent::Click,
        })
        .unwrap();
    // `strand watch` hears why (and the overlay says so).
    let ev = next_event();
    assert_eq!(ev["event"], "notices", "{ev}");
    assert_eq!(
        ev["notices"],
        json!([strand_compiler::instantiate::IGNORED_CLOSE]),
        "{ev}"
    );
    m.until("the ignored close's notice", |s| {
        s.texts()
            .contains(&strand_compiler::instantiate::IGNORED_CLOSE.to_string())
    });
    m.settle("the ignored close", Duration::from_millis(300));
    let texts = m.texts();
    assert!(
        texts.contains(&"bar a2".to_string()) && texts.contains(&"lock a".to_string()),
        "still locked: {texts:?}"
    );
    assert!(
        !texts.contains(&"bar c".to_string()),
        "nothing committed: {texts:?}"
    );
    assert_eq!(m.scene.of_kind(strand_scene::NodeKind::Lock), [lock]);
    // Unlock (`auth`'s token released the compositor's lock): the
    // newest deferred build lands, with both edits.
    to_logic
        .send(ToLogic::LockState(SessionLock::Unlocked))
        .unwrap();
    m.until("the bar edit", |s| s.texts().contains(&"bar c".to_string()));
    let ev = next_event();
    assert_eq!(ev["deferred"], false, "{ev}");
    assert!(
        ev["files"].as_array().is_some_and(|f| f
            .iter()
            .any(|p| p.as_str().is_some_and(|p| p.ends_with("shell.strand")))),
        "{ev}"
    );
    // The unlock wrote `locked` false through the two-way `open`.
    // Locked again: the lock shows its edit.
    let bar = m.scene.of_kind(strand_scene::NodeKind::Bar)[0];
    to_logic
        .send(ToLogic::Event {
            input: None,
            node: bar,
            event: NodeEvent::Click,
        })
        .unwrap();
    m.until("the lock edit", |s| {
        s.texts().contains(&"lock b".to_string())
    });
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(dir);
}

/// A runtime fault whose message holds a password input's value, here
/// transformed (`secret.upper()`, which no search for the value finds),
/// reaches `strand watch` and the log with its error redacted whole
/// while the password input is mounted, its location kept
/// (architecture.md, "The lock"; `lock::Secrets`).
#[test]
fn a_password_value_is_redacted_from_fault_messages() {
    let dir = temp_dir("redact");
    std::fs::write(
        dir.join("shell.strand"),
        "bar Top {\n  state secret = \"\"\n  input { type: password; text: <-> secret }\n  \
         text clock.format(secret.upper())\n}\n",
    )
    .unwrap();
    let socket = dir.join("ipc.sock");
    let (_compiler, to_logic, t, mut m) = spawn_live(&dir, Some(socket.clone()));
    m.until("the input", |s| {
        !s.of_kind(strand_scene::NodeKind::Input).is_empty()
    });
    let input = m.scene.of_kind(strand_scene::NodeKind::Input)[0];
    let mut next = watch(&socket);
    // `%Q` is no time pattern: `clock.format` fails, quoting it.
    let password = "pa%Qss";
    to_logic
        .send(ToLogic::Write {
            node: input,
            prop: Prop::Text,
            value: PropValue::Text(password.into()),
            input: None,
        })
        .unwrap();
    let ev = loop {
        let ev = next();
        if ev["event"] == "fault" {
            break ev;
        }
    };
    let message = ev["message"].as_str().unwrap_or_default();
    assert!(
        message.ends_with(": <redacted>")
            && !message.contains(password)
            && !message.contains(&password.to_uppercase()),
        "{ev}"
    );
    assert!(ev["at"].as_str().is_some_and(|a| !a.is_empty()), "{ev}");
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A password input nested in a container that unmounts (the guide's
/// lock: `col { input { type: password } }`) gets no `Remove` of its
/// own: once it is gone, a fault's message is no longer redacted whole,
/// since no password input is mounted (architecture.md, "Redaction";
/// decisions.md audit-nested-password).
#[test]
fn a_fault_after_a_nested_password_input_unmounts_keeps_its_message() {
    let dir = temp_dir("redact-nested");
    std::fs::write(
        dir.join("shell.strand"),
        "bar Top {\n  state f = \"\"\n  input { text: <-> f }\n           if f == \"\" { col { input { type: password } } }\n           text clock.format(f)\n}\n",
    )
    .unwrap();
    let socket = dir.join("ipc.sock");
    let (_compiler, to_logic, t, mut m) = spawn_live(&dir, Some(socket.clone()));
    m.until("both inputs", |s| {
        s.of_kind(strand_scene::NodeKind::Input).len() == 2
    });
    let plain = m
        .scene
        .of_kind(strand_scene::NodeKind::Input)
        .into_iter()
        .find(|n| m.scene.prop(*n, Prop::InputType).is_none())
        .unwrap();
    let mut next = watch(&socket);
    // `%Q` is no time pattern: `clock.format` fails, quoting it, as the
    // `if` unmounts the column holding the password input.
    to_logic
        .send(ToLogic::Write {
            node: plain,
            prop: Prop::Text,
            value: PropValue::Text("%Q".into()),
            input: None,
        })
        .unwrap();
    let ev = loop {
        let ev = next();
        if ev["event"] == "fault" {
            break ev;
        }
    };
    let message = ev["message"].as_str().unwrap_or_default();
    assert!(
        !message.contains("<redacted>") && message.contains("%Q"),
        "{ev}"
    );
    m.until("the password input gone", |s| {
        s.of_kind(strand_scene::NodeKind::Input) == [plain]
    });
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A watcher on `socket`: the next event it hears, past the `auth`
/// service's warning that no helper is installed ([`heard`]).
fn watch(socket: &Path) -> impl FnMut() -> Json {
    let mut events =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(socket).unwrap());
    let ok = ipc::request(&mut events, &ipc::Request::Watch, Duration::from_secs(10)).unwrap();
    assert_eq!(ok["ok"], true);
    move || heard(&mut events)
}

/// The next event on `events`. (build-ready) A watcher hears the service
/// diagnostics still open as it subscribes: the `auth` service's warning
/// that no `strand-auth` helper is installed is one on a target that has
/// none built, whatever [`spawn_live_on`] tells the logic thread, so an
/// event of that warning alone is passed over, as the lock tests' events
/// are the same on any target.
fn heard(events: &mut std::io::BufReader<std::os::unix::net::UnixStream>) -> Json {
    loop {
        let mut line = String::new();
        std::io::BufRead::read_line(events, &mut line).unwrap();
        let ev = serde_json::from_str::<Json>(&line).unwrap();
        let only_auth = ev["event"] == "notices"
            && ev["notices"].as_array().is_some_and(|n| {
                !n.is_empty()
                    && n.iter().all(|n| {
                        n.as_str()
                            .is_some_and(|n| n.starts_with("service `auth`: no `strand-auth`"))
                    })
            })
            && ev["diagnostics"].as_array().is_none_or(Vec::is_empty);
        if !only_auth {
            return ev;
        }
    }
}

/// (robustness) A config with a `lock` and no helper: a watcher hears the
/// notice first, from the kept ones, and with the helper it hears none. The
/// lock tests above take the second, so a target with no `strand-auth` built
/// doesn't change what their watch events are.
#[test]
fn a_watcher_hears_of_a_missing_helper_only_without_one() {
    for helper in [false, true] {
        let dir = temp_dir(if helper { "helper-on" } else { "helper-off" });
        std::fs::write(
            dir.join("shell.strand"),
            "state locked = true\nlock L {\n  open: locked\n  on key(k) { auth.submit(k.name) }\n  text \"lock\"\n}\n",
        )
        .unwrap();
        let socket = dir.join("ipc.sock");
        let (compiler, to_logic, t, mut m) = spawn_live_helper(&dir, Some(socket.clone()), helper);
        m.until("the lock", |s| s.texts() == ["lock"]);
        let mut next_event = watch(&socket);
        if !helper {
            let ev = next_event();
            assert_eq!(ev["event"], "notices", "{ev}");
            assert!(
                ev["notices"][0]
                    .as_str()
                    .is_some_and(|n| n.contains("no `strand-auth` helper is installed")),
                "{ev}"
            );
        }
        // The next event is the save's, nothing kept before it.
        std::fs::write(
            dir.join("shell.strand"),
            "state locked = true\nlock L {\n  open: locked\n  on key(k) { auth.submit(k.name) }\n  text \"edit\"\n}\n",
        )
        .unwrap();
        let ev = next_event();
        assert_eq!(ev["deferred"], true, "{ev}");
        to_logic.send(ToLogic::Shutdown).unwrap();
        assert_eq!(t.join().unwrap(), Ok(()));
        drop(compiler);
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn panels(s: &SceneMirror) -> usize {
    s.of_kind(strand_scene::NodeKind::Panel).len()
}

/// design.md: "The fix commits and the overlay vanishes", also when
/// the fix is an undo back to the last good text (nothing to commit).
#[test]
fn a_revert_to_the_last_good_text_closes_the_overlay() {
    let dir = temp_dir("revert");
    let file = dir.join("bar.strand");
    let good = "bar Top {\n  text \"a\"\n}\n";
    std::fs::write(&file, good).unwrap();
    let socket = dir.join("ipc.sock");
    let (compiler, to_logic, t, mut m) = spawn_live(&dir, Some(socket.clone()));
    m.until("the bar", |s| s.texts() == ["a"]);
    let mut next_event = watch(&socket);
    std::fs::write(&file, "bar Top {\n  txet \"a\"\n}\n").unwrap();
    let ev = next_event();
    assert_eq!(ev["diagnostics"][0]["severity"], "error", "{ev}");
    m.until("the overlay", |s| panels(s) == 1);
    std::fs::write(&file, good).unwrap();
    let ev = next_event();
    assert_eq!(ev["diagnostics"], json!([]), "{ev}");
    assert_eq!(ev["held"], json!([]), "{ev}");
    m.until("the overlay gone", |s| panels(s) == 0);
    assert_eq!(m.texts(), ["a"]);
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(dir);
}

/// A deferred lock edit replayed after the unlock does not take away
/// the overlay of a broken save made after it: the config on disk is
/// still broken.
#[test]
fn an_unlock_replay_keeps_the_newer_errors() {
    let dir = temp_dir("lock-errors");
    let src = |lock: &str, bar: &str, el: &str| {
        format!(
            "export state locked = true\nlock L {{\n  open: locked\n  on click {{ locked = false }}\n  on key(k) {{ auth.submit(k.name) }}\n  text \"{lock}\"\n}}\nbar Top {{\n  {el} \"{bar}\"\n}}\n"
        )
    };
    let file = dir.join("shell.strand");
    std::fs::write(&file, src("lock a", "bar a", "text")).unwrap();
    let socket = dir.join("ipc.sock");
    let (compiler, to_logic, t, mut m) = spawn_live(&dir, Some(socket.clone()));
    m.until("lock and bar", |s| s.texts().len() == 2);
    let mut next_event = watch(&socket);
    std::fs::write(&file, src("lock b", "bar b", "text")).unwrap();
    assert_eq!(next_event()["deferred"], true);
    std::fs::write(&file, src("lock b", "bar b", "txet")).unwrap();
    let ev = next_event();
    assert_eq!(ev["diagnostics"][0]["severity"], "error", "{ev}");
    m.until("the overlay", |s| panels(s) == 1);
    let lock = m.scene.of_kind(strand_scene::NodeKind::Lock)[0];
    to_logic
        .send(ToLogic::Event {
            input: None,
            node: lock,
            event: NodeEvent::Click,
        })
        .unwrap();
    m.until("the deferred edit", |s| {
        s.texts().contains(&"bar b".to_string())
    });
    let ev = next_event();
    assert_eq!(ev["deferred"], false, "{ev}");
    assert_eq!(ev["diagnostics"][0]["severity"], "error", "{ev}");
    assert_eq!(ev["held"].as_array().map(Vec::len), Some(1), "{ev}");
    // The replay's diff (the one with `bar b`) left the overlay up.
    assert_eq!(panels(&m.scene), 1, "the config is still broken");
    assert!(
        m.texts().join("\n").contains("unknown element"),
        "{:?}",
        m.texts()
    );
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(dir);
}

/// A hard reload asked for while locked, made stale by a bar edit
/// committed meanwhile, is still owed after the unlock; its replayed
/// event reports the newest attempt's problems (a broken save after
/// it), not a clean reload.
#[test]
fn a_replayed_hard_reload_reports_the_newer_errors() {
    let dir = temp_dir("hard-replay");
    let src = |bar: &str, el: &str| {
        format!(
            "export state locked = true\nlock L {{\n  open: locked\n  on click {{ locked = false }}\n  on key(k) {{ auth.submit(k.name) }}\n  text \"lock\"\n}}\nbar Top {{\n  {el} \"{bar}\"\n}}\n"
        )
    };
    let file = dir.join("shell.strand");
    std::fs::write(&file, src("bar a", "text")).unwrap();
    let socket = dir.join("ipc.sock");
    let (compiler, to_logic, t, mut m) = spawn_live(&dir, Some(socket.clone()));
    m.until("lock and bar", |s| s.texts().len() == 2);
    let mut next_event = watch(&socket);
    let mut client =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    let ans = ipc::request(
        &mut client,
        &ipc::Request::Reload { hard: true },
        Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(ans["event"]["deferred"], true, "{ans}");
    assert_eq!(next_event()["deferred"], true);
    // A bar edit commits at once (the hard reload is still owed).
    std::fs::write(&file, src("bar b", "text")).unwrap();
    assert_eq!(next_event()["deferred"], false);
    m.until("the bar edit", |s| s.texts().contains(&"bar b".to_string()));
    // Broken.
    std::fs::write(&file, src("bar c", "txet")).unwrap();
    let ev = next_event();
    assert_eq!(ev["diagnostics"][0]["severity"], "error", "{ev}");
    let lock = m.scene.of_kind(strand_scene::NodeKind::Lock)[0];
    to_logic
        .send(ToLogic::Event {
            input: None,
            node: lock,
            event: NodeEvent::Click,
        })
        .unwrap();
    let ev = next_event();
    assert_eq!(ev["classes"], json!(["hard"]), "{ev}");
    assert_eq!(ev["diagnostics"][0]["severity"], "error", "{ev}");
    assert_eq!(ev["held"].as_array().map(Vec::len), Some(1), "{ev}");
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(dir);
}

/// design.md: "Format-on-save and delete-then-create saves never
/// flash it": a broken text fixed within 100 ms (a formatter's second
/// write) lands without the overlay ever opening.
///
/// (m4-audit) The fix must reach the logic thread within the quiet
/// period, which on the real 250 ms rests on the wall clock: a starved
/// runner flashed the overlay twice (GitHub runs 37874718084 and
/// 38072311030). The logic thread here waits 2 s instead, so a flash
/// needs a stall of seconds; that the period itself opens and closes on
/// time is `overlay::tests::the_quiet_period_and_dismissal`'s, on given
/// instants. The final 2.5 s settle still catches a broken save whose
/// pending overlay the fix did not take away.
#[test]
fn a_save_fixed_at_once_never_opens_the_overlay() {
    let dir = temp_dir("format-on-save");
    let file = dir.join("bar.strand");
    std::fs::write(&file, "bar Top {\n  text \"a\"\n}\n").unwrap();
    let (compiler, to_logic, t, mut m) = spawn_live_quiet(
        &dir,
        None,
        None,
        Storage::none(),
        Some(Duration::from_secs(2)),
    );
    m.until("the bar", |s| s.texts() == ["a"]);
    m.steady = true;
    for (i, gap) in [5u64, 40, 90].into_iter().enumerate() {
        // The editor's write, then the formatter's.
        std::fs::write(&file, format!("bar Top {{\ntext \"b{i}\"\n")).unwrap();
        std::thread::sleep(Duration::from_millis(gap));
        std::fs::write(&file, format!("bar Top {{\n  text \"b{i}\"\n}}\n")).unwrap();
        let want = format!("b{i}");
        m.until("the formatted save", |s| s.texts() == [want.as_str()]);
    }
    m.settle("after the saves", Duration::from_millis(2500));
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(dir);
}

/// `strand reload` on a broken config: one compile and one event
/// (the watcher's own re-listing that follows finds nothing new).
#[test]
fn a_reload_of_a_broken_config_is_one_event() {
    use std::io::BufRead;
    let dir = temp_dir("reload-broken");
    let file = dir.join("bar.strand");
    std::fs::write(&file, "bar Top {\n  text \"a\"\n}\n").unwrap();
    let socket = dir.join("ipc.sock");
    let (compiler, to_logic, t, mut m) = spawn_live(&dir, Some(socket.clone()));
    m.until("the bar", |s| s.texts() == ["a"]);
    let mut events =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    let ok = ipc::request(&mut events, &ipc::Request::Watch, Duration::from_secs(10)).unwrap();
    assert_eq!(ok["ok"], true);
    let mut next = |wait: Duration| -> Option<Json> {
        events.get_ref().set_read_timeout(Some(wait)).unwrap();
        let mut line = String::new();
        match events.read_line(&mut line) {
            Ok(n) if n > 0 => Some(serde_json::from_str(&line).unwrap()),
            _ => None,
        }
    };
    std::fs::write(&file, "bar Top {\n  txet \"a\"\n}\n").unwrap();
    let ev = next(Duration::from_secs(10)).expect("the broken save");
    assert_eq!(ev["diagnostics"][0]["severity"], "error", "{ev}");
    let mut client =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    let ans = ipc::request(
        &mut client,
        &ipc::Request::Reload { hard: false },
        Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(ans["event"]["requested"], true, "{ans}");
    assert_eq!(
        ans["event"]["diagnostics"][0]["severity"], "error",
        "the reload still reports the error: {ans}"
    );
    let ev = next(Duration::from_secs(10)).expect("the reload's event");
    assert_eq!(ev["requested"], true, "{ev}");
    if let Some(ev) = next(Duration::from_millis(500)) {
        panic!("a second event: {ev}");
    }
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(dir);
}

/// p95 of `v` (milliseconds).
pub(crate) fn p95(v: &[f64]) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    let i = ((v.len() as f64 * 0.95).ceil() as usize).clamp(1, v.len()) - 1;
    v[i]
}

/// Save to pixels through the real pipeline: each edit is written
/// in place, goes through the watcher (its 15 ms coalescing
/// included), the compiler worker and the logic thread, and its diff
/// is applied to a renderer and the bar painted (2560×40 at 1×).
/// Returns the token edits' and the markup edits' times (ms).
fn reload_latency(rounds: usize) -> (Vec<f64>, Vec<f64>) {
    use std::sync::Arc;
    use strand_scene::{NodeKind, PaintTarget, Painter, Scale, SceneOp, Size, SurfaceId};
    let dir = temp_dir("latency");
    let file = dir.join("bar.strand");
    let src = |bg: &str, extra: bool| {
        format!(
            "tokens base {{ bar.bg: {bg} }}\n\
             bar Top {{\n\
             \x20 state n = 0\n\
             \x20 edge: top; height: 40\n\
             \x20 bg: $bar.bg\n\
             \x20 on click {{ n += 1 }}\n\
             \x20 split {{\n\
             \x20   start  {{ text \"start\" }}\n\
             \x20   center {{ text clock.format(\"%H:%M\") }}\n\
             \x20   end    {{ text join(\"\", n) }}\n\
             {}\
             \x20 }}\n\
             }}\n",
            if extra { "    text \"extra\"\n" } else { "" }
        )
    };
    std::fs::write(&file, src("#204080", false)).unwrap();
    let (compiler, to_logic, t, mut m) = spawn_live(&dir, None);
    let font = std::fs::read(strand_text::test_font_path()).unwrap();
    let engine = strand_text::TextEngine::new(FontConfig::isolated(vec![Arc::new(font)]));
    let mut r = Renderer::new(TextBackend::Inline(Box::new(engine)));
    let size = Size::new(2560, 40);
    let mut px = vec![0u8; (size.w * size.h * 4) as usize];
    let mut attached = false;
    // Apply diffs until `done` holds for one, painting each; the
    // time the matching one is painted.
    let mut until = |m: &mut Mirror, done: &dyn Fn(&SceneDiff) -> bool| -> (Instant, SceneDiff) {
        loop {
            let d = m
                .inbox
                .recv_timeout(Duration::from_secs(10))
                .expect("a diff");
            m.scene.apply(&d).unwrap();
            let hit = done(&d);
            let kept = hit.then(|| d.clone());
            r.apply(d);
            if !attached && let Some(&bar) = m.scene.of_kind(NodeKind::Bar).first() {
                r.attach_surface(SurfaceId(1), bar);
                attached = true;
            }
            let mut target = PaintTarget::new(&mut px, size, size.w * 4, Scale::ONE, 1).unwrap();
            r.paint(SurfaceId(1), &mut target);
            if let Some(d) = kept {
                return (Instant::now(), d);
            }
        }
    };
    until(&mut m, &|_| true);
    // The clock's text may tick during a token edit; nothing else
    // may change with it.
    let clock = m
        .scene
        .of_kind(NodeKind::Text)
        .into_iter()
        .find(|&n| {
            matches!(m.scene.prop(n, strand_scene::Prop::Text),
                Some(PropValue::Text(t)) if t.contains(':'))
        })
        .expect("the clock");
    let (mut tokens, mut markup) = (Vec::new(), Vec::new());
    let mut extra = false;
    for i in 1..=rounds {
        std::thread::sleep(Duration::from_millis(40));
        // A token edit: the bar's colour.
        let bg = format!("#{:02x}4080", (i * 7) % 256);
        let saved = Instant::now();
        std::fs::write(&file, src(&bg, extra)).unwrap();
        let (painted, d) = until(&mut m, &|d| {
            d.ops.iter().any(|o| matches!(o, SceneOp::SetTokens { .. }))
        });
        // A pure token edit: the token swap and nothing else.
        assert!(
            d.ops.iter().all(|o| match o {
                SceneOp::SetTokens { .. } => true,
                SceneOp::SetProp { id, .. } => *id == clock,
                _ => false,
            }),
            "{:#?}",
            d.ops
        );
        tokens.push(painted.duration_since(saved).as_secs_f64() * 1e3);
        std::thread::sleep(Duration::from_millis(40));
        // A markup edit: a node added or removed.
        extra = !extra;
        let saved = Instant::now();
        std::fs::write(&file, src(&bg, extra)).unwrap();
        let (painted, _) = until(&mut m, &|d| {
            d.ops
                .iter()
                .any(|o| matches!(o, SceneOp::Create { .. } | SceneOp::Remove { .. }))
        });
        markup.push(painted.duration_since(saved).as_secs_f64() * 1e3);
    }
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(dir);
    (tokens, markup)
}

/// design.md, "Live reload": at p95 a token edit shows within 35 ms
/// of save and a markup edit within 50 ms. Measured save → painted
/// buffer through the real watcher, compiler worker, logic thread
/// and renderer (the compositor's present is not in it). Checked on
/// an optimised build only, against the budget itself: CI runs
/// `cargo test --profile timing -p strand --lib reload_latency`
/// (an unoptimised repaint alone takes about half the token budget,
/// so a debug run would measure the build, not the design).
/// `STRAND_LATENCY_ROUNDS` sets the edits per kind (20).
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "a budget test: run optimised (cargo test --release)"
)]
fn reload_latency_meets_its_budget() {
    use crate::bench::GATE_MISS;
    let rounds = std::env::var("STRAND_LATENCY_ROUNDS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(20);
    let (tokens, markup) = reload_latency(rounds);
    let (pt, pm) = (p95(&tokens), p95(&markup));
    eprintln!(
        "reload latency over {rounds} edits each: token p95 {pt:.1} ms (max {:.1}), markup p95 {pm:.1} ms (max {:.1})",
        tokens.iter().copied().fold(0.0, f64::max),
        markup.iter().copied().fold(0.0, f64::max),
    );
    assert!(
        pt <= 35.0,
        "{GATE_MISS}: token edits: p95 {pt:.1} ms: {tokens:?}"
    );
    assert!(
        pm <= 50.0,
        "{GATE_MISS}: markup edits: p95 {pm:.1} ms: {markup:?}"
    );
}

/// design.md, "Live reload": monitor changes show on the next frame.
/// The logic thread answers a plug, a scale change, an unplug and a
/// replug each in the first diff it sends after hearing of it (no
/// reload pipeline, no coalescing), with the whole change in it; the
/// main thread paints that diff in its next frame
/// (`bench.rs::reload_latency_to_the_presented_frame` times a plug on
/// sway).
#[test]
fn a_monitor_change_is_in_the_next_diff() {
    let dir = temp_dir("next-frame");
    std::fs::write(
        dir.join("bar.strand"),
        "bar Top {\n  state n = 0\n  on click { n += 1 }\n  text join(\" \", screen.name, screen.scale, n)\n}\n",
    )
    .unwrap();
    let (compiler, to_logic, t, mut m) = spawn_live(&dir, None);
    m.until("the bar", |s| s.texts() == ["DP-1 1 0"]);
    let a = m.scene.roots()[0];
    to_logic
        .send(ToLogic::Event {
            input: None,
            node: a,
            event: NodeEvent::Click,
        })
        .unwrap();
    m.until("a click", |s| s.texts() == ["DP-1 1 1"]);
    // Nothing else is coming: no clock, no animation.
    m.settle("quiet", Duration::from_millis(100));
    let next = |m: &mut Mirror, what: &str, msg: ToLogic| {
        to_logic.send(msg).unwrap();
        let d = m
            .inbox
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| panic!("{what}: no diff"));
        m.apply(what, &d);
        m.texts()
    };
    let b = screen("B", "HDMI-A-1");
    let mut b2 = b.clone();
    b2.scale = 2.0;
    let a1 = screen("A", "DP-1");
    assert_eq!(
        next(
            &mut m,
            "a plug",
            ToLogic::Screens(vec![a1.clone(), b.clone()])
        ),
        ["DP-1 1 1", "HDMI-A-1 1 0"]
    );
    assert_eq!(
        next(
            &mut m,
            "a scale change",
            ToLogic::Screens(vec![a1.clone(), b2.clone()])
        ),
        ["DP-1 1 1", "HDMI-A-1 2 0"]
    );
    assert_eq!(
        next(&mut m, "an unplug", ToLogic::Screens(vec![a1.clone()])),
        ["DP-1 1 1"]
    );
    assert_eq!(
        next(&mut m, "a replug", ToLogic::Screens(vec![a1, b2])),
        ["DP-1 1 1", "HDMI-A-1 2 0"]
    );
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(dir);
}

/// The scene as text with surfaces in a fixed order.
pub(crate) fn canonical(scene: &SceneMirror) -> String {
    let mut blocks: Vec<String> = Vec::new();
    for line in scene.render().lines() {
        if !line.starts_with(' ') || blocks.is_empty() {
            blocks.push(String::new());
        }
        if let Some(b) = blocks.last_mut() {
            b.push_str(line);
            b.push('\n');
        }
    }
    blocks.sort();
    blocks.concat()
}

/// What a cold boot of `dir` shows (on one monitor `A`).
fn cold_boot(dir: &Path) -> String {
    let out = load(dir);
    let build = out.build.unwrap();
    let rt = Runtime::new();
    let host = Rc::new(SchemaHost::real(&rt, &build.program.types));
    set_screens(&rt, &host, &[screen("A", "DP-1")], None);
    let inst = Instance::from_build(&rt, &build, host, Storage::none());
    let mut m = SceneMirror::new();
    m.apply(&inst.flush().diff).unwrap();
    canonical(&m)
}

/// The reload fuzzer at the process level: random valid edits of a
/// two-file config, each saved in one of five editor styles (in
/// place, rename over, backup-then-rename, delete-then-create, a
/// symlink swapped to a new target), go through the real watcher and
/// compiler worker; after each the running scene equals a cold boot
/// of the same files, and no diff ever blanks it.
#[test]
fn five_save_styles_land_on_a_cold_boot() {
    let dir = temp_dir("styles");
    let store = dir.join("store");
    std::fs::create_dir_all(&store).unwrap();
    let config = dir.join("config");
    std::fs::create_dir_all(&config).unwrap();
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut rnd = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    // Valid variants of each file, chosen at random.
    let bar = |r: &mut dyn FnMut(u64) -> u64| -> String {
        let mut s = String::from("bar Top {\n  state n = ");
        s.push_str(&r(5).to_string());
        s.push_str("\n  height: ");
        s.push_str(&(24 + r(3) * 8).to_string());
        s.push('\n');
        if r(2) == 0 {
            s.push_str("  opacity: 0.");
            s.push_str(&(1 + r(9)).to_string());
            s.push('\n');
        }
        s.push_str("  row {\n");
        for i in 0..r(4) {
            s.push_str(&format!("    text join(\" \", theme.label, n, {i})\n"));
        }
        if r(2) == 0 {
            s.push_str("    Pill\n");
        }
        s.push_str("  }\n}\n");
        s
    };
    let theme = |r: &mut dyn FnMut(u64) -> u64| -> String {
        format!(
            "export let label = \"v{}\"\ntokens base {{ pill.gap: {}px }}\ncomponent Pill {{\n  state on = false\n  box {{ width: {}; on click {{ on = !on }} }}\n}}\n",
            r(7),
            r(9),
            10 + r(5)
        )
    };
    let bar_path = config.join("bar.strand");
    let theme_path = config.join("theme.strand");
    let first_bar = bar(&mut rnd);
    std::fs::write(&bar_path, &first_bar).unwrap();
    // theme.strand is a link into the store, as home-manager makes it.
    let mut version = 0;
    let target = store.join(format!("theme-{version}.strand"));
    std::fs::write(&target, theme(&mut rnd)).unwrap();
    std::os::unix::fs::symlink(&target, &theme_path).unwrap();
    let (wtx, wrx) = calloop::channel::channel();
    let (compiler, boot) = Worker::spawn(&config, None, wtx).unwrap();
    let live = Live {
        worker: Some(wrx),
        jobs: Some(compiler.jobs()),
        socket: None,
        buses: None,
        icon_theme_switched: None,
        requests_to: None,
        events_to: None,
        own_writes: None,
        to_main: None,
        tokens: None,
        drawn: None,
    };
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t = std::thread::spawn(move || logic(boot, Storage::none(), from_main, tx, live));
    let mut m = Mirror::new(rx);
    let expect = cold_boot(&config);
    m.until("the boot", |s| canonical(s) == expect);
    // From here on every diff keeps the bar and never opens the
    // error overlay: a delete-then-create or backup-then-rename save
    // is briefly a missing file, never shown as an error.
    m.steady = true;
    let rounds = std::env::var("STRAND_SAVE_FUZZ")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(25);
    // How long a delete-then-create save leaves the file missing
    // (`STRAND_SAVE_GAP_MS`, 5 by default: an editor's). Past the
    // watcher's removal grace (a stalled machine, or a longer gap
    // set here to prove the excuse) the round is excused.
    let missing = Duration::from_millis(
        std::env::var("STRAND_SAVE_GAP_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(5),
    );
    let grace = strand_watch::Options::default().removal_grace;
    let mut excused = 0;
    for round in 0..rounds {
        let which = rnd(2);
        let style = round % 5;
        let (path, text) = if which == 0 {
            (bar_path.clone(), bar(&mut rnd))
        } else {
            (theme_path.clone(), theme(&mut rnd))
        };
        // How long a delete-then-create file was missing: past the
        // watcher's 50 ms removal grace (a stalled machine) the
        // removal is real and may show, so a failure names it.
        let mut gap = String::new();
        match style {
            // In place: truncate and write.
            0 => std::fs::write(&path, &text).unwrap(),
            // Rename over (Helix, VS Code's atomic save).
            1 => {
                let tmp = config.join(".tmp-save");
                std::fs::write(&tmp, &text).unwrap();
                std::fs::rename(&tmp, &path).unwrap();
            }
            // Backup then rename (Vim's backupcopy=no).
            2 => {
                let backup = path.with_extension("strand~");
                std::fs::rename(&path, &backup).unwrap();
                std::fs::write(&path, &text).unwrap();
                std::fs::remove_file(&backup).unwrap();
            }
            // Delete, then create.
            3 => {
                // Taken before the removal and after the write, so
                // the gap read is never shorter than the real one.
                let removed = Instant::now();
                std::fs::remove_file(&path).unwrap();
                std::thread::sleep(missing);
                std::fs::write(&path, &text).unwrap();
                let elapsed = removed.elapsed();
                gap = format!(", missing {} ms", elapsed.as_millis());
                // Past the grace the removal is real: the bar may go
                // (or the overlay open, for an imported file) until
                // the file is back. CI run 37810171999 stalled here.
                m.excused = elapsed >= grace;
            }
            // A symlink swapped to a new target.
            _ => {
                version += 1;
                let target = store.join(format!("v{version}.strand"));
                std::fs::write(&target, &text).unwrap();
                let link = config.join(".link-tmp");
                let _ = std::fs::remove_file(&link);
                std::os::unix::fs::symlink(&target, &link).unwrap();
                std::fs::rename(&link, &path).unwrap();
            }
        }
        let expect = cold_boot(&config);
        let what = format!("round {round} (style {style}{gap})");
        m.until(&what, |s| canonical(s) == expect);
        if m.excused {
            // What the real removal sent may still be on its way (the
            // new text can equal the old, and an overlay opens 250 ms
            // after an error): let it land, then the scene must be
            // the cold boot's again.
            m.settle(&what, Duration::from_millis(400));
            m.until(&what, |s| canonical(s) == expect);
            m.excused = false;
            excused += 1;
        }
    }
    eprintln!("{excused} of {rounds} rounds missing a file past the removal grace");
    // An overlay a save had armed would open 250 ms after it.
    m.settle("after the saves", Duration::from_millis(400));
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(dir);
}

/// The main thread gone without a word (every sender dropped) ends
/// the logic thread too: the runtime's wake hook holds no sender.
#[test]
fn the_logic_thread_ends_with_the_main_thread() {
    let dir = temp_dir("orphan");
    std::fs::write(dir.join("bar.strand"), "bar Top { text \"hi\" }\n").unwrap();
    let program = load(&dir);
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t =
        std::thread::spawn(move || logic(program, Storage::none(), from_main, tx, Live::default()));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| s.texts() == ["hi"]);
    drop(to_logic);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !t.is_finished() {
        assert!(Instant::now() < deadline, "the logic thread did not end");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(dir);
}

/// The sleep ends at the wall-clock wake even when the logic clock
/// has nothing due for long: the wake is a `CLOCK_REALTIME` timer,
/// so a deadline already past (a resume after a suspend, a clock set
/// forward) steps at once instead of after a monotonic countdown.
#[test]
fn a_wall_clock_wake_in_the_past_steps_at_once() {
    let (_tx, rx) = calloop::channel::channel::<ToLogic>();
    let (mut sleeper, _ping) = Sleeper::new(rx).unwrap();
    let mut inbox = Inbox::default();
    let now = SystemTime::now();
    let started = Instant::now();
    // The clock jumped past the wake: due an hour ago.
    sleeper
        .sleep(
            Some(Duration::from_secs(60)),
            Some(now - Duration::from_secs(3600)),
            now,
            &mut inbox,
        )
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    // Due shortly: woken by the timer, not the 60 s timeout.
    let started = Instant::now();
    sleeper
        .sleep(
            Some(Duration::from_secs(60)),
            Some(SystemTime::now() + Duration::from_millis(50)),
            SystemTime::now(),
            &mut inbox,
        )
        .unwrap();
    let waited = started.elapsed();
    assert!(waited >= Duration::from_millis(40), "{waited:?}");
    assert!(waited < Duration::from_secs(5), "{waited:?}");
    // The clock set back after the step: no wait at all.
    let started = Instant::now();
    sleeper
        .sleep(
            Some(Duration::from_secs(60)),
            Some(SystemTime::now() + Duration::from_secs(60)),
            SystemTime::now() + Duration::from_secs(3600),
            &mut inbox,
        )
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(inbox.msgs.is_empty() && !inbox.closed);
}

/// No state directory: persisted state is not kept, but settings
/// files still are.
#[test]
fn settings_survive_a_missing_state_directory() {
    let dir = Path::new("/etc/strand-config");
    let s = storage_or(dir, Err(strand_core::PersistError::NoStateDir));
    assert!(s.persist.is_none());
    assert!(s.settings.is_some());
    assert_eq!(s.config_dir.as_deref(), Some(dir));
}

/// A settings file edited by hand with a bad value: the field keeps
/// its last good value and the overlay says so; the fix applies.
/// (Saved whole, as editors do: a truncate-then-write save can be
/// read empty in between, and an empty file is every default.)
#[test]
fn a_bad_settings_value_is_kept_and_shown() {
    fn save(path: &Path, text: &str) {
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, text).unwrap();
        std::fs::rename(&tmp, path).unwrap();
    }
    let dir = temp_dir("settings-notice");
    std::fs::write(dir.join("prefs.toml"), "# mine\ngap = 6\n").unwrap();
    std::fs::write(
        dir.join("bar.strand"),
        "state prefs from \"prefs.toml\" { gap: int = 4 }\nbar Top { text join(\" \", \"gap\", prefs.gap) }\n",
    )
    .unwrap();
    let storage = Storage::in_dirs(dir.join("state"), &dir);
    let (compiler, to_logic, t, mut m) = spawn_live_with(&dir, None, None, storage);
    m.until("the file's value", |s| s.texts() == ["gap 6"]);
    save(&dir.join("prefs.toml"), "# mine\ngap = \"wide\"\n");
    m.until("the notice", |s| {
        s.texts()
            .iter()
            .any(|t| t.contains("gap") && t.contains("keeping its last good value"))
    });
    assert!(m.scene.texts().contains(&"gap 6".to_string()), "kept");
    // A settings-only overlay says so (no `[reset]` here).
    m.until("the settings header", |s| {
        s.texts()
            .iter()
            .any(|t| t.starts_with("strand: settings files"))
    });
    assert!(
        !m.scene.texts().iter().any(|t| t.contains("[reset]")),
        "{:?}",
        m.scene.texts()
    );
    save(&dir.join("prefs.toml"), "# mine\ngap = 8\n");
    m.until("the fix", |s| s.texts().contains(&"gap 8".to_string()));
    // Fixed: its notice goes, and the overlay with it.
    m.until("the notice gone", |s| {
        !s.texts()
            .iter()
            .any(|t| t.contains("keeping its last good value") || t.starts_with("strand:"))
    });
    // A syntax error, then the file parses again: same.
    save(&dir.join("prefs.toml"), "# mine\ngap = = 8\n");
    m.until("the syntax notice", |s| {
        s.texts()
            .iter()
            .any(|t| t.contains("keeping every last good value"))
    });
    save(&dir.join("prefs.toml"), "# mine\ngap = 9\n");
    m.until("parsed again", |s| {
        s.texts().contains(&"gap 9".to_string())
            && !s.texts().iter().any(|t| t.starts_with("strand:"))
    });
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(dir);
}

/// A binding that faults on a value set from outside (`strand set`, its
/// D-Bus call) is outlined red at once: the outline, pushed when the
/// shell froze the component after the step's diff was taken, goes out in
/// one more step, not at the next unrelated wake (audit-pending-ops). The
/// overlay waits a minute here, so nothing else wakes the loop.
#[test]
fn a_fault_is_outlined_without_another_wake() {
    let dir = temp_dir("fault-outline-wake");
    std::fs::write(
        dir.join("bar.strand"),
        "export state zero = 1\nbar Top {\n  text join(\" \", \"n\", 10 / zero)\n}\n",
    )
    .unwrap();
    let program = load(&dir);
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let (give, take) = std::sync::mpsc::channel();
    let live = Live {
        requests_to: Some(logic::RequestsTo(Box::new(move |r| {
            let _ = give.send(r);
        }))),
        ..Live::default()
    };
    let t = std::thread::spawn(move || {
        crate::overlay::QUIET_ON_THIS_THREAD.with(|q| q.set(Some(Duration::from_secs(60))));
        logic(program, Storage::none(), from_main, tx, live)
    });
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| s.texts() == ["n 10"]);
    let outlined = |s: &SceneMirror| {
        s.of_kind(NodeKind::Bar)
            .into_iter()
            .chain(s.of_kind(NodeKind::Text))
            .any(|n| s.prop(n, Prop::Border).is_some())
    };
    assert!(!outlined(&m.scene), "{}", m.scene.render());
    // The trim the bar's Create armed has woken the loop and gone.
    std::thread::sleep(Duration::from_millis(1200));
    let requests = take.recv_timeout(Duration::from_secs(10)).unwrap();
    let ans = std::thread::spawn(move || {
        block_on(
            requests
                .call(ipc::Request::Set {
                    path: "bar.zero".into(),
                    value: "0".into(),
                })
                .unwrap(),
        )
    })
    .join()
    .unwrap();
    assert_eq!(ans, json!({"ok": true}));
    m.until("the outline", outlined);
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(dir);
}

/// A shell of `src` on the real services with no bus, its clock the bar's
/// first text, and the faults it reports (for a failing test's message).
struct ClockShell {
    dir: PathBuf,
    socket: PathBuf,
    to_logic: calloop::channel::Sender<ToLogic>,
    thread: std::thread::JoinHandle<Result<(), String>>,
    mirror: Mirror,
    faults: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    _compiler: Worker,
}

impl ClockShell {
    fn start(tag: &str, src: &str) -> ClockShell {
        ClockShell::start_in(temp_dir(tag), src)
    }

    fn start_in(dir: PathBuf, src: &str) -> ClockShell {
        std::fs::write(dir.join("bar.strand"), src).unwrap();
        let (wtx, wrx) = calloop::channel::channel();
        let (compiler, boot) = Worker::spawn(&dir, None, wtx).unwrap();
        assert!(boot.build.is_some(), "{:?}", boot.diagnostics);
        let faults = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let heard = faults.clone();
        let socket = dir.join("ipc.sock");
        let live = Live {
            worker: Some(wrx),
            jobs: Some(compiler.jobs()),
            socket: Some(socket.clone()),
            events_to: Some(ipc::EventSink::new(move |ev| {
                if ev["event"] == "fault" {
                    heard.lock().unwrap().push(ev["message"].to_string());
                }
            })),
            ..Live::default()
        };
        let (to_logic, from_main) = calloop::channel::channel();
        let (tx, rx) = calloop::channel::channel::<SceneDiff>();
        to_logic
            .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
            .unwrap();
        let thread = std::thread::spawn(move || logic(boot, Storage::none(), from_main, tx, live));
        ClockShell {
            dir,
            socket,
            to_logic,
            thread,
            mirror: Mirror::new(rx),
            faults,
            _compiler: compiler,
        }
    }

    /// Diffs until `done` holds, 8 s at most; else what stands.
    fn until(&mut self, what: &str, done: impl Fn(&SceneMirror) -> bool) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !done(&self.mirror.scene) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.mirror.inbox.recv_timeout(left) {
                Ok(diff) => self.mirror.apply(what, &diff),
                Err(_) => {
                    return Err(format!(
                        "never: {what}; faults {:?}\n{}",
                        self.faults.lock().unwrap(),
                        self.mirror.scene.render()
                    ));
                }
            }
        }
        Ok(())
    }

    /// The texts after the clock are `want`, then the clock changes twice
    /// and nothing is outlined.
    fn runs_on(&mut self, want: &dyn Fn(&[String]) -> bool) -> Result<(), String> {
        self.until("the values", |s| {
            let t = s.texts();
            !t.is_empty() && want(&t[1..])
        })?;
        for n in ["first", "second"] {
            let was = self.mirror.scene.texts()[0].clone();
            self.until(&format!("the clock's {n} change after the values"), |s| {
                s.texts()[0] != was
            })?;
        }
        let s = &self.mirror.scene;
        let outlined = s
            .walk()
            .into_iter()
            .any(|n| s.prop(n, Prop::Border).is_some());
        if outlined {
            return Err(format!("a fault still outlined\n{}", s.render()));
        }
        Ok(())
    }

    fn set(&self, path: &str, value: &str) {
        let mut conn =
            std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&self.socket).unwrap());
        let ans = ipc::request(
            &mut conn,
            &ipc::Request::Set {
                path: path.into(),
                value: value.into(),
            },
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(ans["ok"], json!(true), "{ans}");
    }

    fn stop(self) {
        self.to_logic.send(ToLogic::Shutdown).unwrap();
        assert_eq!(self.thread.join().unwrap(), Ok(()));
        let _ = std::fs::remove_dir_all(self.dir);
    }
}

/// (review) `pkill strand; strand run &`: the shell before this one still
/// answers on the socket for a moment. The new one takes it once that is
/// over.
#[test]
fn a_shell_started_before_the_last_one_ended_gets_its_socket() {
    let dir = temp_dir("socket-restart");
    let path = dir.join("ipc.sock");
    let last = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let mut s = ClockShell::start_in(dir, &clock_and("export state n = 1\n", "text num(n)"));
    s.runs_on(&|t| t == ["1"]).unwrap();
    // A regular shell answers; this listener took every connection too.
    last.set_nonblocking(true).unwrap();
    assert!(last.accept().is_ok(), "the new shell asked who answers");
    drop(last);
    let ran = s.until("a set through the socket", |_| {
        std::os::unix::net::UnixStream::connect(&path).is_ok()
    });
    ran.unwrap();
    s.set("bar.n", "2");
    let ran = s.runs_on(&|t| t == ["2"]);
    s.stop();
    ran.unwrap();
}

/// A bar of a clock and `second`, with `before` above it.
fn clock_and(before: &str, second: &str) -> String {
    format!("{before}bar Top {{\n  row {{ text clock.format(\"%H:%M:%S\"); {second} }}\n}}\n")
}

fn percent(t: &[String]) -> bool {
    t.len() == 1 && t[0].ends_with('%')
}

/// A `from poll` service of two numbers whose first answer takes `delay`
/// seconds, so past the hold the first frame waits (100 ms) when it is 1.
fn two_numbers(delay: &str, used: u32, total: u32) -> String {
    format!(
        "permit exec \"sh\"\nservice box from poll [\"sh\", \"-c\", \"sleep {delay}; echo used={used}; echo total={total}\"] every 1s {{ used: float = used; total: float = total }}\n"
    )
}

/// Two numbers of a service divided in a bar: 0/0 until its first values,
/// which are in before the first frame. The bar shows the ratio and its
/// clock goes on.
#[test]
fn a_ratio_of_service_numbers_at_start_leaves_the_bar_running() {
    let src = clock_and("", "text pct(memory.used / memory.total)");
    let mut s = ClockShell::start("ratio-start", &src);
    let ran = s.runs_on(&percent);
    s.stop();
    ran.unwrap();
}

/// The same with the ratio behind `ready`: passes without the fix.
#[test]
fn a_ratio_behind_ready_at_start_leaves_the_bar_running() {
    let src = clock_and(
        "",
        "text memory.ready ? pct(memory.used / memory.total) : \"\"",
    );
    let mut s = ClockShell::start("ratio-guarded", &src);
    let ran = s.runs_on(&percent);
    s.stop();
    ran.unwrap();
}

/// A save that first reads the service: its values come after the reload.
#[test]
fn a_ratio_added_by_a_save_leaves_the_bar_running() {
    let mut s = ClockShell::start("ratio-save", &clock_and("", "text \"-\""));
    s.runs_on(&|t| t == ["-"]).unwrap();
    std::fs::write(
        s.dir.join("bar.strand"),
        clock_and("", "text pct(memory.used / memory.total)"),
    )
    .unwrap();
    let ran = s.runs_on(&percent);
    s.stop();
    ran.unwrap();
}

/// The same save while the bar already reads `memory`: passes without the
/// fix, so a config that works as it is written can fail at the next start.
#[test]
fn a_ratio_added_by_a_save_to_a_running_service_leaves_the_bar_running() {
    let mut s = ClockShell::start("ratio-save-up", &clock_and("", "text pct(memory.usage)"));
    s.runs_on(&percent).unwrap();
    std::fs::write(
        s.dir.join("bar.strand"),
        clock_and(
            "",
            "text join(\"\", \"r\", pct(memory.used / memory.total))",
        ),
    )
    .unwrap();
    let ran = s.runs_on(&|t| t.len() == 1 && t[0].starts_with('r') && t[0].ends_with('%'));
    s.stop();
    ran.unwrap();
}

/// A service whose first values come a second after the bar shows.
#[test]
fn a_ratio_of_a_slow_services_numbers_leaves_the_bar_running() {
    let src = clock_and(&two_numbers("1", 1, 4), "text pct(box.used / box.total)");
    let mut s = ClockShell::start("ratio-slow", &src);
    let ran = s.runs_on(&|t| t == ["25%"]);
    s.stop();
    ran.unwrap();
}

/// A total that is 0 for a while: the ratio has no value, so the bar is
/// held and outlined, and it runs on by itself once there is one.
#[test]
fn a_ratio_over_a_total_of_zero_runs_on_once_there_is_one() {
    let src = clock_and(
        "export state total = 0\n",
        "text total == 0 ? \"-\" : \"+\"; text pct(1 / total)",
    );
    let mut s = ClockShell::start("ratio-zero", &src);
    s.until("the outline", |s| {
        s.walk()
            .into_iter()
            .any(|n| s.prop(n, Prop::Border).is_some())
    })
    .unwrap();
    s.set("bar.total", "4");
    let ran = s.runs_on(&|t| t == ["+", "25%"]);
    s.stop();
    ran.unwrap();
}

/// The slow service and the total of 0 with a guard: pass without the fix.
#[test]
fn a_guarded_ratio_leaves_the_bar_running() {
    let ratio = "text box.total > 0 ? pct(box.used / box.total) : \"none\"";
    for (tag, delay, used, total, want) in [
        ("ratio-slow-guarded", "1", 1, 4, "25%"),
        ("ratio-zero-guarded", "0", 0, 0, "none"),
    ] {
        let mut s = ClockShell::start(tag, &clock_and(&two_numbers(delay, used, total), ratio));
        let ran = s.runs_on(&|t| t == [want]);
        s.stop();
        ran.unwrap();
    }
}

/// A `for` whose list holds one key twice for a while, in the bar: once its
/// keys differ again it shows the list, and the clock beside it goes on.
#[test]
fn a_for_whose_keys_repeat_follows_its_list_once_they_differ() {
    let src = clock_and(
        "export state other = \"b\"\n",
        "for t in [\"a\", other] key t { text t }",
    );
    let mut s = ClockShell::start("for-repeat", &src);
    s.runs_on(&|t| t == ["a", "b"]).unwrap();
    // Never the same key twice: passes without the fix.
    s.set("bar.other", "c");
    s.runs_on(&|t| t == ["a", "c"]).unwrap();
    s.set("bar.other", "a");
    s.mirror.settle("one key twice", Duration::from_millis(300));
    s.set("bar.other", "d");
    let ran = s.runs_on(&|t| t == ["a", "d"]);
    s.stop();
    ran.unwrap();
}

/// The same `for` in a component of its own: the clock outside it never
/// stops, and the list comes back too.
#[test]
fn a_for_in_a_component_whose_keys_repeat_follows_its_list_once_they_differ() {
    let src = clock_and(
        "export state other = \"b\"\ncomponent Names { row { for t in [\"a\", other] key t { text t } } }\n",
        "Names",
    );
    let mut s = ClockShell::start("for-repeat-component", &src);
    s.runs_on(&|t| t == ["a", "b"]).unwrap();
    s.set("bar.other", "a");
    s.mirror.settle("one key twice", Duration::from_millis(300));
    for _ in 0..2 {
        let was = s.mirror.scene.texts()[0].clone();
        s.until("the clock while a key repeats", |s| s.texts()[0] != was)
            .unwrap();
    }
    s.set("bar.other", "d");
    let ran = s.runs_on(&|t| t == ["a", "d"]);
    s.stop();
    ran.unwrap();
}

/// A mock `org.freedesktop.portal.Settings` for the theme test.
pub(crate) struct MockPortal {
    pub(crate) values: std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
}

#[zbus::interface(name = "org.freedesktop.portal.Settings")]
impl MockPortal {
    async fn read_one(
        &self,
        namespace: &str,
        key: &str,
    ) -> zbus::fdo::Result<zbus::zvariant::OwnedValue> {
        if namespace != "org.freedesktop.appearance" {
            return Err(zbus::fdo::Error::Failed("not found".into()));
        }
        self.values
            .get(key)
            .map(|v| v.try_clone().unwrap())
            .ok_or_else(|| zbus::fdo::Error::Failed("not found".into()))
    }

    #[zbus(property)]
    fn version(&self) -> u32 {
        2
    }
}

pub(crate) struct Bus {
    _daemon: strand_test_support::bus::SessionDaemon,
    pub(crate) address: String,
}

/// A private session bus (skipped without `dbus-daemon` unless
/// `STRAND_REQUIRE_DBUS` is set).
pub(crate) fn private_bus(dir: &Path) -> Option<Bus> {
    let daemon = strand_test_support::bus::SessionDaemon::start(dir)?;
    Some(Bus {
        address: daemon.address.clone(),
        _daemon: daemon,
    })
}

fn png(major: [u8; 3], minor: [u8; 3]) -> Vec<u8> {
    let img = image::RgbImage::from_fn(320, 180, |x, _| {
        image::Rgb(if x < 240 { major } else { minor })
    });
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn accent(s: &SceneMirror) -> Option<strand_scene::Color> {
    match s.tokens.lookup("accent") {
        Some(PropValue::Color(c)) => Some(c),
        _ => None,
    }
}

/// design.md's theme.strand in `strand run`, end to end: the portal's
/// boot read and changes (`system.dark`, `system.accent`), `strand
/// set theme.look …` over IPC, a wallpaper palette that follows the
/// file, its symlink and the link's target, and a restart that boots
/// straight into the last palette.
#[test]
fn the_theme_follows_the_portal_the_wallpaper_and_strand_set() {
    use strand_theme::{Options, Role, from_seed};
    use zbus::zvariant::{OwnedValue, Value as ZValue};
    let dir = temp_dir("theme");
    let config = dir.join("config");
    let walls = dir.join("walls");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir_all(&walls).unwrap();
    let Some(bus) = private_bus(&dir) else {
        return;
    };
    let theme = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../strand-compiler/tests/fixtures/theme.strand"
    ))
    .unwrap()
    .replace("~/.config/strand/prefs.toml", "prefs.toml");
    std::fs::write(config.join("theme.strand"), theme).unwrap();
    std::fs::write(
        config.join("bar.strand"),
        "bar Top {\n  bg: $surface\n  text \"themed\" { color: $fg }\n}\n",
    )
    .unwrap();
    // The wallpaper is a link into the wallpapers directory.
    let (blue, red, green) = (
        png([30, 90, 200], [240, 200, 40]),
        png([200, 40, 40], [20, 20, 20]),
        png([40, 170, 60], [230, 230, 230]),
    );
    std::fs::write(walls.join("blue.png"), &blue).unwrap();
    std::fs::write(walls.join("red.png"), &red).unwrap();
    let wall = dir.join("wall.png");
    std::os::unix::fs::symlink(walls.join("blue.png"), &wall).unwrap();
    std::fs::write(
        config.join("prefs.toml"),
        format!("# my prefs\nwallpaper = \"{}\"\n", wall.display()),
    )
    .unwrap();

    // The portal: dark, a red accent.
    let tokio = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let owned = |v: ZValue<'_>| -> OwnedValue { v.try_into().unwrap() };
    let values = std::collections::HashMap::from([
        ("color-scheme".to_string(), owned(ZValue::from(1u32))),
        (
            "accent-color".to_string(),
            owned(ZValue::from((0.88f64, 0.11f64, 0.14f64))),
        ),
        ("contrast".to_string(), owned(ZValue::from(0u32))),
        ("reduced-motion".to_string(), owned(ZValue::from(1u32))),
    ]);
    let conn = tokio.block_on(async {
        zbus::connection::Builder::address(bus.address.as_str())
            .unwrap()
            .name("org.freedesktop.portal.Desktop")
            .unwrap()
            .serve_at("/org/freedesktop/portal/desktop", MockPortal { values })
            .unwrap()
            .build()
            .await
            .unwrap()
    });
    let state = dir.join("state");
    let storage = Storage::in_dirs(&state, &config);
    let socket = dir.join("s.sock");
    let (compiler, to_logic, t, mut m) = spawn_live_with(
        &config,
        Some(socket.clone()),
        Some(strand_services::Buses::private(&bus.address)),
        storage,
    );
    let portal_accent = strand_scene::Color::rgb(0.88, 0.11, 0.14);
    let seeded = |dark| {
        from_seed(
            // The portal's accent arrives as f64 sRGB.
            portal_accent,
            Options {
                dark,
                ..Options::default()
            },
        )
        .get(Role::Accent)
    };
    // look: auto → the portal's dark and accent.
    m.until("the portal's boot read", |s| {
        accent(s) == Some(seeded(true))
    });
    // The portal's `reduced-motion` reaches render (it snaps every
    // spring), and its change too.
    m.until_reduced(true);
    tokio
        .block_on(conn.emit_signal(
            None::<&str>,
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
            "SettingChanged",
            &(
                "org.freedesktop.appearance",
                "reduced-motion",
                ZValue::from(0u32),
            ),
        ))
        .unwrap();
    m.until_reduced(false);
    // The desktop switches to light.
    tokio
        .block_on(conn.emit_signal(
            None::<&str>,
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
            "SettingChanged",
            &(
                "org.freedesktop.appearance",
                "color-scheme",
                ZValue::from(2u32),
            ),
        ))
        .unwrap();
    m.until("light", |s| accent(s) == Some(seeded(false)));

    let mut ipc_conn =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    let mut ask = |look: &str| -> Json {
        ipc::request(
            &mut ipc_conn,
            &ipc::Request::Set {
                path: "theme.look".into(),
                value: look.into(),
            },
            Duration::from_secs(10),
        )
        .unwrap()
    };
    let mut set = |look: &str| {
        let ans = ask(look);
        assert_eq!(ans["ok"], json!(true), "{ans}");
        ans
    };
    // strand set theme.look mocha.
    set("mocha");
    m.until("mocha", |s| {
        accent(s) == strand_scene::Color::from_hex("#cba6f7")
    });
    // The wallpaper: quantised, then its palette.
    let image_accent = |bytes: &[u8]| {
        let seed = strand_theme::image::seed_from_bytes(bytes).unwrap();
        from_seed(
            seed,
            Options {
                dark: true,
                ..Options::default()
            },
        )
        .get(Role::Accent)
    };
    set("wallpaper");
    m.until("the blue wallpaper", |s| {
        accent(s) == Some(image_accent(&blue))
    });
    // swww-style: the link swapped to another file.
    let tmp = dir.join("wall.png.new");
    std::os::unix::fs::symlink(walls.join("red.png"), &tmp).unwrap();
    std::fs::rename(&tmp, &wall).unwrap();
    m.until("the link swapped to red", |s| {
        accent(s) == Some(image_accent(&red))
    });
    // The link's target replaced in its own directory.
    std::fs::write(walls.join("next.png"), &green).unwrap();
    std::fs::rename(walls.join("next.png"), walls.join("red.png")).unwrap();
    m.until("the target replaced by green", |s| {
        accent(s) == Some(image_accent(&green))
    });
    set("auto");
    m.until("auto again", |s| accent(s) == Some(seeded(false)));
    // Bad input is refused without closing anything.
    let ans = ask("sepia");
    assert_eq!(ans["ok"], json!(false), "{ans}");
    assert!(ans["error"].as_str().unwrap().contains("sepia"), "{ans}");
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    drop(conn);
    drop(bus);

    // A restart without the portal: the last values are in the boot
    // table itself (no default-colour frame while a portal answers).
    let storage = Storage::in_dirs(&state, &config);
    let (compiler, to_logic, t, mut m) = spawn_live_with(&config, None, None, storage);
    m.until("the first table", |s| accent(s).is_some());
    assert_eq!(accent(&m.scene), Some(seeded(false)));
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(dir);
}

/// An app installed together with its icon, in a theme directory
/// deeper than the icon watch sees and without touching the theme's
/// `icon-theme.cache`: the icon's name, looked up (and missed) before,
/// resolves after the `applications/` change, and the renderer is told
/// to drop its icons too.
#[test]
fn an_app_installed_with_its_icon_resolves_it() {
    let root = std::env::temp_dir().join(format!("strand-app-icon-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let theme = format!("StrandAppIcon{}", std::process::id());
    let base = root.join("icons");
    std::fs::create_dir_all(base.join(&theme)).unwrap();
    std::fs::write(
        base.join(&theme).join("index.theme"),
        "[Icon Theme]\nName=T\nDirectories=256x256/apps\n\n[256x256/apps]\nSize=256\nType=Fixed\n",
    )
    .unwrap();
    // The defaults too: other tests resolve the system's icons.
    let mut bases = strand_icons::default_base_dirs();
    bases.push(base.clone());
    strand_icons::set_base_dirs(Some(bases));
    let name = "strand-new-app";
    assert_eq!(strand_icons::resolve(name, 256, 1, Some(&theme)), None);
    let icon = base.join(&theme).join("256x256/apps/strand-new-app.png");
    std::fs::create_dir_all(icon.parent().unwrap()).unwrap();
    std::fs::write(&icon, b"png").unwrap();
    assert_eq!(
        strand_icons::resolve(name, 256, 1, Some(&theme)),
        None,
        "the miss is remembered"
    );
    assert_eq!(cache_changed(CacheKind::Apps), CacheKind::Icons);
    assert_eq!(
        strand_icons::resolve(name, 256, 1, Some(&theme)),
        Some(icon)
    );
    strand_icons::set_base_dirs(None);
    let _ = std::fs::remove_dir_all(&root);
}

/// A notice from the main thread (`ToLogic::Notice`: the blur
/// fallback's reason) is sent at boot, before anyone watches: each
/// `strand watch` that subscribes later hears it at once, and the same
/// notice again is not repeated.
#[test]
fn main_thread_notices_reach_watchers_that_come_later() {
    let dir = temp_dir("notices");
    std::fs::write(dir.join("bar.strand"), "bar Top { text \"x\" }\n").unwrap();
    let socket = dir.join("ipc.sock");
    let (wtx, wrx) = calloop::channel::channel();
    let (compiler, boot) = Worker::spawn(&dir, None, wtx).unwrap();
    assert!(boot.build.is_some() && boot.diagnostics.is_empty());
    let live = Live {
        worker: Some(wrx),
        jobs: Some(compiler.jobs()),
        socket: Some(socket.clone()),
        buses: None,
        icon_theme_switched: None,
        requests_to: None,
        events_to: None,
        own_writes: None,
        to_main: None,
        tokens: None,
        drawn: None,
    };
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let said = "strand-Top asks for blur: the compositor does not blur";
    to_logic.send(ToLogic::Notice(said.into())).unwrap();
    to_logic.send(ToLogic::Notice(said.into())).unwrap();
    let t = std::thread::spawn(move || logic(boot, Storage::none(), from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| s.texts() == ["x"]);
    let watch = || {
        let mut events =
            std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
        let ok = ipc::request(&mut events, &ipc::Request::Watch, Duration::from_secs(10)).unwrap();
        assert_eq!(ok["ok"], true);
        events
    };
    let next = |events: &mut std::io::BufReader<std::os::unix::net::UnixStream>| {
        let mut line = String::new();
        std::io::BufRead::read_line(events, &mut line).unwrap();
        serde_json::from_str::<Json>(&line).unwrap()
    };
    let mut first = watch();
    let ev = next(&mut first);
    assert_eq!(ev["event"], "notices", "{ev}");
    assert_eq!(ev["notices"], json!([said]), "once, at once: {ev}");
    assert_eq!(ev["diagnostics"], json!([]), "{ev}");
    // A new notice reaches the watcher already there; a second watcher
    // hears both.
    to_logic.send(ToLogic::Notice("another".into())).unwrap();
    let ev = next(&mut first);
    assert_eq!(ev["notices"], json!(["another"]), "{ev}");
    let mut second = watch();
    let ev = next(&mut second);
    assert_eq!(ev["notices"], json!([said, "another"]), "{ev}");
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// (M4) The blur ladder's inspector half: the main thread tells logic a
/// surface's `blur` boxes the compositor does not blur behind
/// (`ToLogic::BlurFallback`), and each becomes a `strand watch` notice
/// naming its place in the source, what it draws instead and why; kept
/// for watchers that come later, and not repeated.
#[test]
fn each_blur_box_says_where_it_is_and_why_it_fell_back() {
    let dir = temp_dir("blur-notices");
    std::fs::write(
        dir.join("bar.strand"),
        "bar Top {\n  box { blur: 24; width: 10; height: 10 }\n  \
         box { blur: 8; blur_fallback: none; width: 10; height: 10 }\n}\n",
    )
    .unwrap();
    let socket = dir.join("ipc.sock");
    let (wtx, wrx) = calloop::channel::channel();
    let (compiler, boot) = Worker::spawn(&dir, None, wtx).unwrap();
    assert!(boot.build.is_some() && boot.diagnostics.is_empty());
    let live = Live {
        worker: Some(wrx),
        jobs: Some(compiler.jobs()),
        socket: Some(socket.clone()),
        buses: None,
        icon_theme_switched: None,
        requests_to: None,
        events_to: None,
        own_writes: None,
        to_main: None,
        tokens: None,
        drawn: None,
    };
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t = std::thread::spawn(move || logic(boot, Storage::none(), from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the boxes", |s| s.of_kind(NodeKind::Box).len() == 2);
    let boxes = m.scene.of_kind(NodeKind::Box);
    let why = "the compositor does not offer ext-background-effect-v1 with blur";
    let tell = || ToLogic::BlurFallback {
        surface: "strand-Top".into(),
        nodes: vec![
            (boxes[0], NodeKind::Box, true),
            (boxes[1], NodeKind::Box, false),
        ],
        why: why.into(),
    };
    to_logic.send(tell()).unwrap();
    to_logic.send(tell()).unwrap();
    let mut events =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    let ok = ipc::request(&mut events, &ipc::Request::Watch, Duration::from_secs(10)).unwrap();
    assert_eq!(ok["ok"], true);
    let mut line = String::new();
    std::io::BufRead::read_line(&mut events, &mut line).unwrap();
    let ev: Json = serde_json::from_str(&line).unwrap();
    assert_eq!(ev["event"], "notices", "{ev}");
    let file = dir.join("bar.strand").display().to_string();
    assert_eq!(
        ev["notices"],
        json!([
            format!(
                "{file}:2:3: `box` in strand-Top asks for blur and draws its tint fallback \
                 (alpha + 0.15; `blur_fallback: none` turns it off): {why}"
            ),
            format!(
                "{file}:3:3: `box` in strand-Top asks for blur and draws no blur and no tint \
                 (`blur_fallback: none`): {why}"
            ),
        ]),
        "once each, at once: {ev}"
    );
    // A reload that moves the first box down a line and removes the
    // second: the moved box is told at its new place, once, and the old
    // notices are no longer replayed.
    std::fs::write(
        dir.join("bar.strand"),
        "state pad = 0\nbar Top {\n  box { blur: 24; width: 10; height: 10 }\n}\n",
    )
    .unwrap();
    m.until("one box", |s| s.of_kind(NodeKind::Box).len() == 1);
    assert_eq!(m.scene.of_kind(NodeKind::Box)[0], boxes[0], "kept");
    let moved = format!(
        "{file}:3:3: `box` in strand-Top asks for blur and draws its tint fallback \
         (alpha + 0.15; `blur_fallback: none` turns it off): {why}"
    );
    let mut told = Vec::new();
    loop {
        let mut line = String::new();
        std::io::BufRead::read_line(&mut events, &mut line).unwrap();
        let ev: Json = serde_json::from_str(&line).unwrap();
        if ev["event"] == "reload" {
            break;
        }
        assert_eq!(ev["event"], "notices", "{ev}");
        told.extend(ev["notices"].as_array().unwrap().clone());
    }
    assert_eq!(told, [json!(moved)], "the new place only");
    // The same report again says nothing new; a later watcher hears the
    // current notices only.
    to_logic
        .send(ToLogic::BlurFallback {
            surface: "strand-Top".into(),
            nodes: vec![(boxes[0], NodeKind::Box, true)],
            why: why.into(),
        })
        .unwrap();
    let mut late =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    let ok = ipc::request(&mut late, &ipc::Request::Watch, Duration::from_secs(10)).unwrap();
    assert_eq!(ok["ok"], true);
    let mut line = String::new();
    std::io::BufRead::read_line(&mut late, &mut line).unwrap();
    let ev: Json = serde_json::from_str(&line).unwrap();
    assert_eq!(ev["notices"], json!([moved]), "{ev}");
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// (M4) A GPU status from the main thread (`ToLogic::GpuStatus`): an
/// unavailable device's reason is a `strand watch` notice once, however
/// often it is reported, and a device that comes up says nothing there.
#[test]
fn an_unavailable_gpu_is_a_notice_once() {
    let dir = temp_dir("gpu-status");
    std::fs::write(dir.join("bar.strand"), "bar Top { text \"x\" }\n").unwrap();
    let socket = dir.join("ipc.sock");
    let (wtx, wrx) = calloop::channel::channel();
    let (compiler, boot) = Worker::spawn(&dir, None, wtx).unwrap();
    let live = Live {
        worker: Some(wrx),
        jobs: Some(compiler.jobs()),
        socket: Some(socket.clone()),
        buses: None,
        icon_theme_switched: None,
        requests_to: None,
        events_to: None,
        own_writes: None,
        to_main: None,
        tokens: None,
        drawn: None,
    };
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let gone = strand_scene::GpuStatus::Unavailable {
        reason: "no Vulkan adapter".into(),
    };
    to_logic.send(ToLogic::GpuStatus(gone.clone())).unwrap();
    to_logic.send(ToLogic::GpuStatus(gone)).unwrap();
    to_logic
        .send(ToLogic::GpuStatus(strand_scene::GpuStatus::Up(
            strand_scene::AdapterInfo {
                name: "a GPU".into(),
                driver: "a driver".into(),
                software: false,
            },
        )))
        .unwrap();
    let t = std::thread::spawn(move || logic(boot, Storage::none(), from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| s.texts() == ["x"]);
    let mut events =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    let ok = ipc::request(&mut events, &ipc::Request::Watch, Duration::from_secs(10)).unwrap();
    assert_eq!(ok["ok"], true);
    let mut line = String::new();
    std::io::BufRead::read_line(&mut events, &mut line).unwrap();
    let ev: Json = serde_json::from_str(&line).unwrap();
    assert_eq!(ev["event"], "notices", "{ev}");
    assert_eq!(
        ev["notices"],
        json!(["GPU unavailable: no Vulkan adapter; shaders draw nothing (CPU fallback)"]),
        "{ev}"
    );
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// (S-ipc review) A persisted cell kept over a changed default at boot
/// reaches the event sink (the D-Bus `Changed` signal) where it reaches a
/// `strand watch` client that came after the boot: once, in the next
/// reload event, and not in a boot `notices` signal nobody subscribed in
/// time to hear. A bus `reload` is answered with that event as a socket
/// `strand reload` is, the cell named.
/// Cells kept over a changed default at boot, with nobody watching, and
/// then reset or set over IPC: the next reload event (the sink's
/// D-Bus `Changed`, a bus `Reload`'s answer) no longer lists them, as the
/// overlay no longer does (S-ipc review round 3).
#[test]
fn a_boot_kept_cell_reset_or_set_over_ipc_is_not_reported_kept() {
    let dir = temp_dir("boot-kept-reset");
    let src = "export state hits = 0 persist\nexport state level = 0 persist\n\
               bar Top {\n  text join(\" \", hits, level) {\n    \
               on click {\n      hits += 1\n      level = 3\n    }\n  }\n}\n";
    let file = dir.join("bar.strand");
    std::fs::write(&file, src).unwrap();
    let storage = || Storage::in_dirs(dir.join("state"), &dir);
    // A first run persists `hits = 1` and `level = 3`.
    {
        let program = load(&dir);
        let st = storage();
        let (to_logic, from_main) = calloop::channel::channel();
        let (tx, rx) = calloop::channel::channel::<SceneDiff>();
        to_logic
            .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
            .unwrap();
        let t = std::thread::spawn(move || logic(program, st, from_main, tx, Live::default()));
        let mut m = Mirror::new(rx);
        m.until("the bar", |s| s.texts() == ["0 0"]);
        let text = m.scene.of_kind(NodeKind::Text)[0];
        to_logic
            .send(ToLogic::Event {
                input: None,
                node: text,
                event: NodeEvent::Click,
            })
            .unwrap();
        m.until("a click", |s| s.texts() == ["1 3"]);
        to_logic.send(ToLogic::Shutdown).unwrap();
        assert_eq!(t.join().unwrap(), Ok(()));
    }
    // Every default changes: the persisted values are kept over them at
    // boot, with nobody watching.
    std::fs::write(
        &file,
        src.replace("hits = 0", "hits = 5")
            .replace("level = 0", "level = 9"),
    )
    .unwrap();
    let socket = dir.join("ipc.sock");
    let (wtx, wrx) = calloop::channel::channel();
    let (compiler, boot) = Worker::spawn(&dir, None, wtx).unwrap();
    let st = storage();
    compiler.register_own_writes(&st);
    let (give, take) = std::sync::mpsc::channel();
    let live = Live {
        worker: Some(wrx),
        jobs: Some(compiler.jobs()),
        socket: Some(socket.clone()),
        buses: None,
        icon_theme_switched: None,
        requests_to: Some(logic::RequestsTo(Box::new(move |r| {
            let _ = give.send(r);
        }))),
        events_to: None,
        own_writes: None,
        to_main: None,
        tokens: None,
        drawn: None,
    };
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t = std::thread::spawn(move || logic(boot, st, from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the kept values", |s| s.texts() == ["1 3"]);
    // Each put back to its default over IPC: one reset, one set.
    let requests = take.recv_timeout(Duration::from_secs(10)).unwrap();
    for req in [
        ipc::Request::Reset {
            path: "bar.hits".into(),
        },
        ipc::Request::Set {
            path: "bar.level".into(),
            value: "9".into(),
        },
    ] {
        let mut c =
            std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
        let ans = ipc::request(&mut c, &req, Duration::from_secs(10)).unwrap();
        assert_eq!(ans["ok"], true, "{req:?}: {ans}");
    }
    m.until("the defaults", |s| s.texts() == ["5 9"]);
    let ans = std::thread::spawn(move || {
        block_on(requests.call(ipc::Request::Reload { hard: false }).unwrap())
    })
    .join()
    .unwrap();
    assert_eq!(ans["ok"], true, "{ans}");
    assert_eq!(
        ans["event"]["kept_over_default"],
        json!([]),
        "cells back at their defaults are not kept: {ans}"
    );
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A cell kept over a changed default at boot, with nobody watching, and
/// then put back by the overlay's own `[reset]`: the next reload event
/// no longer lists it, as after an IPC `reset` (audit-overlay-reset).
#[test]
fn a_boot_kept_cell_reset_from_the_overlay_is_not_reported_kept() {
    let dir = temp_dir("boot-kept-overlay-reset");
    let src = "export state hits = 0 persist\nbar Top {\n  \
               text join(\"\", \"h\", hits) { on click { hits += 1 } }\n}\n";
    let file = dir.join("bar.strand");
    std::fs::write(&file, src).unwrap();
    let storage = || Storage::in_dirs(dir.join("state"), &dir);
    // A first run persists `hits = 1`.
    {
        let program = load(&dir);
        let st = storage();
        let (to_logic, from_main) = calloop::channel::channel();
        let (tx, rx) = calloop::channel::channel::<SceneDiff>();
        to_logic
            .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
            .unwrap();
        let t = std::thread::spawn(move || logic(program, st, from_main, tx, Live::default()));
        let mut m = Mirror::new(rx);
        m.until("the bar", |s| s.texts() == ["h0"]);
        let text = m.scene.of_kind(NodeKind::Text)[0];
        to_logic
            .send(ToLogic::Event {
                input: None,
                node: text,
                event: NodeEvent::Click,
            })
            .unwrap();
        m.until("a click", |s| s.texts() == ["h1"]);
        to_logic.send(ToLogic::Shutdown).unwrap();
        assert_eq!(t.join().unwrap(), Ok(()));
    }
    // The default changes: the persisted 1 is kept over it at boot, with
    // nobody watching.
    std::fs::write(&file, src.replace("hits = 0", "hits = 5")).unwrap();
    let (wtx, wrx) = calloop::channel::channel();
    let (compiler, boot) = Worker::spawn(&dir, None, wtx).unwrap();
    let st = storage();
    compiler.register_own_writes(&st);
    let (give, take) = std::sync::mpsc::channel();
    let live = Live {
        worker: Some(wrx),
        jobs: Some(compiler.jobs()),
        requests_to: Some(logic::RequestsTo(Box::new(move |r| {
            let _ = give.send(r);
        }))),
        ..Live::default()
    };
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t = std::thread::spawn(move || logic(boot, st, from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the kept value", |s| s.texts().contains(&"h1".to_string()));
    let row = |s: &SceneMirror| {
        s.of_kind(NodeKind::Text).into_iter().find(|n| {
            matches!(s.prop(*n, Prop::Text), Some(PropValue::Text(t))
                if t.contains("hits") && t.contains("[reset]"))
        })
    };
    m.until("the overlay's [reset] row", |s| row(s).is_some());
    let node = row(&m.scene).unwrap();
    to_logic
        .send(ToLogic::Event {
            input: None,
            node,
            event: NodeEvent::Click,
        })
        .unwrap();
    m.until("the default", |s| s.texts() == ["h5"]);
    let requests = take.recv_timeout(Duration::from_secs(10)).unwrap();
    let ans = std::thread::spawn(move || {
        block_on(requests.call(ipc::Request::Reload { hard: false }).unwrap())
    })
    .join()
    .unwrap();
    assert_eq!(ans["ok"], true, "{ans}");
    assert_eq!(
        ans["event"]["kept_over_default"],
        json!([]),
        "a cell back at its default is not kept: {ans}"
    );
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_cell_kept_at_boot_reaches_the_event_sink_as_a_late_watcher_hears_it() {
    let dir = temp_dir("boot-kept-sink");
    let src = "state hits = 0 persist\nbar Top {\n  \
               text join(\"\", \"h\", hits) { on click { hits += 1 } }\n}\n";
    let file = dir.join("bar.strand");
    std::fs::write(&file, src).unwrap();
    let storage = || Storage::in_dirs(dir.join("state"), &dir);
    // A first run persists `hits = 1`.
    {
        let program = load(&dir);
        let st = storage();
        let (to_logic, from_main) = calloop::channel::channel();
        let (tx, rx) = calloop::channel::channel::<SceneDiff>();
        to_logic
            .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
            .unwrap();
        let t = std::thread::spawn(move || logic(program, st, from_main, tx, Live::default()));
        let mut m = Mirror::new(rx);
        m.until("the bar", |s| s.texts() == ["h0"]);
        let text = m.scene.of_kind(NodeKind::Text)[0];
        to_logic
            .send(ToLogic::Event {
                input: None,
                node: text,
                event: NodeEvent::Click,
            })
            .unwrap();
        m.until("a click", |s| s.texts() == ["h1"]);
        to_logic.send(ToLogic::Shutdown).unwrap();
        assert_eq!(t.join().unwrap(), Ok(()));
    }
    // The default changes: the persisted 1 is kept over it at boot, with
    // a socket bound and nobody watching it.
    std::fs::write(&file, src.replace("hits = 0", "hits = 5")).unwrap();
    let socket = dir.join("ipc.sock");
    let (wtx, wrx) = calloop::channel::channel();
    let (compiler, boot) = Worker::spawn(&dir, None, wtx).unwrap();
    let st = storage();
    compiler.register_own_writes(&st);
    let (heard, sunk) = std::sync::mpsc::channel();
    let heard = std::sync::Mutex::new(heard);
    let (give, take) = std::sync::mpsc::channel();
    let live = Live {
        worker: Some(wrx),
        jobs: Some(compiler.jobs()),
        socket: Some(socket.clone()),
        buses: None,
        icon_theme_switched: None,
        requests_to: Some(logic::RequestsTo(Box::new(move |r| {
            let _ = give.send(r);
        }))),
        events_to: Some(ipc::EventSink::new(move |ev| {
            let _ = heard.lock().unwrap().send(ev.clone());
        })),
        own_writes: None,
        to_main: None,
        tokens: None,
        drawn: None,
    };
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t = std::thread::spawn(move || logic(boot, st, from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the kept value", |s| s.texts() == ["h1"]);
    let kept_paths = |ev: &Json| -> Vec<String> {
        ev["kept_over_default"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k["path"].as_str().unwrap_or_default().to_string())
            .collect()
    };
    // A socket watcher and a D-Bus client come after the boot; the D-Bus
    // client asks for a reload.
    let mut events =
        std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
    let ok = ipc::request(&mut events, &ipc::Request::Watch, Duration::from_secs(10)).unwrap();
    assert_eq!(ok["ok"], true);
    let requests = take.recv_timeout(Duration::from_secs(10)).unwrap();
    let ans = std::thread::spawn(move || {
        block_on(requests.call(ipc::Request::Reload { hard: false }).unwrap())
    })
    .join()
    .unwrap();
    assert_eq!(ans["ok"], true, "{ans}");
    let paths = kept_paths(&ans["event"]);
    assert!(
        paths.len() == 1 && paths[0].ends_with("hits"),
        "the bus reload's answer names the kept cell: {ans}"
    );
    let socket_ev = loop {
        let mut line = String::new();
        std::io::BufRead::read_line(&mut events, &mut line).unwrap();
        let ev: Json = serde_json::from_str(&line).unwrap();
        if ev["event"] == "reload" {
            break ev;
        }
    };
    assert_eq!(
        kept_paths(&socket_ev),
        paths,
        "the late watcher's reload names the cell: {socket_ev}"
    );
    // Everything the sink was sent up to that reload: the cell once, in
    // the reload event, as the late watcher heard it.
    let mut before = Vec::new();
    let sunk_ev = loop {
        let ev = sunk.recv_timeout(Duration::from_secs(10)).unwrap();
        if ev["event"] == "reload" {
            break ev;
        }
        before.push(ev);
    };
    assert_eq!(
        kept_paths(&sunk_ev),
        paths,
        "the sink's reload names the cell: {sunk_ev}"
    );
    for ev in &before {
        assert!(
            ev["kept_over_default"]
                .as_array()
                .is_none_or(|k| k.is_empty())
                && !ev.to_string().contains("hits"),
            "the cell is not sent to the sink before the reload: {ev}"
        );
    }
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(&dir);
}

/// (M5, S-platform) The services' token source queues an ask for the
/// main thread with the press's surface and serial and wakes it, and the
/// token main answers is what the services' future gives; main gone
/// (the queue dropped with the asks in it), the future gives `None`.
#[test]
fn the_token_source_asks_main_and_hears_its_answer() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let asks = TokenAsks::default();
    let (ping, ping_source) = calloop::ping::make_ping().unwrap();
    let source = token_source(asks.clone(), ping);
    let token = source(3, 99);
    let mut el = calloop::EventLoop::<Vec<TokenAsk>>::try_new().unwrap();
    let queue = asks.clone();
    el.handle()
        .insert_source(ping_source, move |_, _, got: &mut Vec<TokenAsk>| {
            got.extend(take_token_asks(&queue));
        })
        .unwrap();
    let mut got = Vec::new();
    el.dispatch(Some(Duration::from_secs(1)), &mut got).unwrap();
    assert_eq!(got.len(), 1, "woken for it");
    let ask = got.remove(0);
    assert_eq!((ask.surface, ask.serial), (3, 99));
    ask.answer.send(Some("tok".into()));
    assert_eq!(rt.block_on(token).as_deref(), Some("tok"));
    // Asked, then dropped unanswered (main's loop gone with its queue).
    let token = source(3, 100);
    drop(el);
    asks.lock().unwrap().clear();
    assert_eq!(rt.block_on(token), None);
}

/// (M6, m6-edges) A drop that names the rows render could not see
/// (`HiddenRows`) reaches the handler through the logic thread as the
/// binary sends it (`ToLogic::Event` with `NodeEvent::Drop`), its `at`
/// made exact there: two windowed lists of 60 pins, the second moved
/// to rows 40..60; `p5` of the first, dropped with render's 43 and rows
/// 0..40 hidden, reaches `on drop` as 42, as its copy at row 5 is left
/// out.
#[test]
fn a_drop_reaches_its_handler_with_the_hidden_rows_judged() {
    let dir = temp_dir("drop-hidden");
    let mut pins = String::new();
    for i in 0..60 {
        pins.push_str(&format!("Pin(app: \"p{i}\"), "));
    }
    let src = format!(
        "type Pin {{ app: text }}\nbar Top {{\n  state pins: [Pin] key app = [{pins}]\n  state got = -1\n  col {{\n    text join(\" \", \"got\", got)\n    list {{ for p in pins {{ box {{ height: 10; drag: p }} }} }}\n    list {{\n      on drop(p: Pin, i: int) {{ got = i }}\n      for p in pins {{ box {{ height: 10; drag: p }} }}\n    }}\n  }}\n}}\n"
    );
    std::fs::write(dir.join("bar.strand"), src).unwrap();
    let (compiler, to_logic, t, mut m) = spawn_live(&dir, None);
    m.until("the bar", |s| s.texts() == ["got -1"]);
    let lists = m.scene.of_kind(NodeKind::List);
    let [one, two] = lists[..] else {
        panic!("{lists:?}\n{}", m.scene.render());
    };
    to_logic
        .send(ToLogic::ListWindow {
            list: two,
            first: 40,
            count: 20,
        })
        .unwrap();
    m.until("the window", |s| {
        s.prop(two, Prop::RowFirst) == Some(&PropValue::Number(40.0))
    });
    let source = m.scene.children(one)[5];
    let dropped = |hidden| ToLogic::Event {
        input: None,
        node: two,
        event: NodeEvent::Drop {
            payload: strand_scene::DropPayload::Node(source),
            at: 43,
            hidden,
        },
    };
    to_logic
        .send(dropped(Some(strand_render::HiddenRows {
            list: two,
            before: 40,
        })))
        .unwrap();
    m.until("the drop", |s| s.texts() == ["got 42"]);
    to_logic.send(dropped(None)).unwrap();
    m.until("the drop with nothing hidden", |s| s.texts() == ["got 43"]);
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(dir);
}

/// An app dropped from another program reaches `on drop` with its `App`
/// under the real services: the lookup reads `apps.all` through the
/// host the instance runs against, the composite, where it read the
/// schema host's own `apps.all`, which only the mock fills, and `d.app`
/// was always null (audit-drop-app).
#[test]
fn an_app_dropped_from_another_program_names_the_installed_app() {
    let _serial = crate::services::tests::APPS_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = temp_dir("drop-app");
    let apps = dir.join("applications");
    std::fs::create_dir_all(&apps).unwrap();
    std::fs::write(
        apps.join("firefox.desktop"),
        "[Desktop Entry]\nType=Application\nName=Firefox\nExec=true\n",
    )
    .unwrap();
    strand_services::apps::set_config(Some(strand_services::apps::Config {
        dirs: vec![apps],
        desktops: Vec::new(),
        state: None,
    }));
    std::fs::write(
        dir.join("bar.strand"),
        "bar Top {\n  state got = \"\"\n  row {\n    \
         on drop(d: Drop, i: int) { got = d.app?.name ?? \"-\" }\n    \
         for a in apps.all { text a.name }\n    \
         text join(\" \", \"got\", got)\n  }\n}\n",
    )
    .unwrap();
    let (compiler, to_logic, t, mut m) = spawn_live(&dir, None);
    m.until("the app listed", |s| {
        s.texts().contains(&"Firefox".to_string())
    });
    let row = m.scene.of_kind(NodeKind::Row)[0];
    to_logic
        .send(ToLogic::Event {
            input: None,
            node: row,
            event: NodeEvent::Drop {
                payload: strand_scene::DropPayload::External {
                    kind: strand_scene::DropKind::App,
                    files: Vec::new(),
                    text: String::new(),
                    app_id: Some("firefox.desktop".into()),
                },
                at: 0,
                hidden: None,
            },
        })
        .unwrap();
    m.until("the drop", |s| {
        s.texts()
            .iter()
            .any(|t| t.starts_with("got ") && t != "got ")
    });
    let got = m.scene.texts();
    strand_services::apps::set_config(None);
    assert!(got.contains(&"got Firefox".to_string()), "{got:?}");
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    drop(compiler);
    let _ = std::fs::remove_dir_all(dir);
}

/// (M6, the review of the owner's ruling) A declared action's command
/// that fails is a `strand watch` notice naming the action, and the bar
/// goes on.
#[test]
fn a_failing_actions_command_is_a_watch_notice() {
    let dir = temp_dir("exec-notice");
    std::fs::write(
        dir.join("bar.strand"),
        "permit exec \"sh\"\naction fail() [\"sh\", \"-c\", \"exit 3\"]\nbar Top {\n  state n = 0\n  on click {\n    n += 1\n    fail()\n  }\n  text join(\"\", n)\n}\n",
    )
    .unwrap();
    let program = load(&dir);
    let storage = Storage::in_dirs(dir.join("state"), &dir);
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let (heard, events) = std::sync::mpsc::channel();
    let heard = std::sync::Mutex::new(heard);
    let live = Live {
        events_to: Some(ipc::EventSink::new(move |ev| {
            let _ = heard.lock().unwrap().send(ev.clone());
        })),
        ..Live::default()
    };
    let t = std::thread::spawn(move || logic(program, storage, from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| s.texts() == ["0"]);
    let a = m.scene.roots()[0];
    to_logic
        .send(ToLogic::Event {
            input: None,
            node: a,
            event: NodeEvent::Click,
        })
        .unwrap();
    m.until("the click", |s| s.texts() == ["1"]);
    let ev = loop {
        let ev = events.recv_timeout(Duration::from_secs(10)).unwrap();
        if ev["event"] == "notices" {
            break ev;
        }
    };
    let notice = ev["notices"][0].as_str().unwrap_or_default();
    assert!(
        notice.starts_with("action fail: `sh` failed") && notice.contains('3'),
        "{ev}"
    );
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(dir);
}

/// (lockmon) A recorder's toggle: `rec.running` reads true once its
/// command runs, `rec.stop()` ends it (SIGINT), and the bar shows it
/// stopped, with no failure notice; `rec.started` holds its start.
#[test]
fn an_actions_run_shows_and_stop_ends_it() {
    let dir = temp_dir("exec-run");
    std::fs::write(
        dir.join("bar.strand"),
        "permit exec \"sh\"\naction rec() [\"sh\", \"-c\", \"exec sleep 30\"]\nbar Top {\n  on click {\n    if rec.running {\n      rec.stop()\n    } else {\n      rec()\n    }\n  }\n  text rec.running ? join(\"\", \"on \", rec.started?.year ?? 0) : \"off\"\n}\n",
    )
    .unwrap();
    let program = load(&dir);
    let storage = Storage::in_dirs(dir.join("state"), &dir);
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let (heard, events) = std::sync::mpsc::channel();
    let heard = std::sync::Mutex::new(heard);
    let live = Live {
        events_to: Some(ipc::EventSink::new(move |ev| {
            let _ = heard.lock().unwrap().send(ev.clone());
        })),
        ..Live::default()
    };
    let t = std::thread::spawn(move || logic(program, storage, from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| s.texts() == ["off"]);
    let a = m.scene.roots()[0];
    let click = || ToLogic::Event {
        input: None,
        node: a,
        event: NodeEvent::Click,
    };
    to_logic.send(click()).unwrap();
    let year = chrono::Local::now().format("%Y").to_string();
    m.until("running", |s| s.texts() == [format!("on {year}")]);
    to_logic.send(click()).unwrap();
    m.until("stopped", |s| s.texts() == ["off"]);
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    while let Ok(ev) = events.try_recv() {
        assert_ne!(ev["event"], "notices", "a stop is no failure: {ev}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// (action-error) A shell learns its action failed: `rec.error` says why
/// it exited non-zero, the next run ending well leaves it null, and a
/// program that cannot start is said the same way. That the call itself
/// clears it, before the run ends, is `an_actions_error_clears_at_a_new_call`.
#[test]
fn an_actions_error_says_why_it_failed() {
    let dir = temp_dir("exec-error");
    std::fs::write(
        dir.join("bar.strand"),
        "permit exec \"sh\"\npermit exec \"strand-no-such-program\"\n\
         action rec(code: text) [\"sh\", \"-c\", \"exit $0\", code]\n\
         action gone() [\"strand-no-such-program\"]\n\
         state n = 0\n\
         bar Top {\n  on click {\n    n += 1\n    if n == 1 { rec(\"3\") }\n    \
         if n == 2 { rec(\"0\") }\n    if n == 3 { gone() }\n  }\n  \
         text rec.error ?? \"none\"\n  text gone.error ?? \"none\"\n}\n",
    )
    .unwrap();
    let program = load(&dir);
    let storage = Storage::in_dirs(dir.join("state"), &dir);
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let live = Live::default();
    let t = std::thread::spawn(move || logic(program, storage, from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| s.texts() == ["none", "none"]);
    let a = m.scene.roots()[0];
    let click = || ToLogic::Event {
        input: None,
        node: a,
        event: NodeEvent::Click,
    };
    to_logic.send(click()).unwrap();
    m.until("its failure", |s| {
        s.texts() == ["`sh` failed (exit status: 3)", "none"]
    });
    to_logic.send(click()).unwrap();
    m.until("a good end clears it", |s| s.texts() == ["none", "none"]);
    to_logic.send(click()).unwrap();
    m.until("a failure to start", |s| {
        s.texts()[0] == "none"
            && s.texts()[1].starts_with("could not start `strand-no-such-program`")
    });
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(dir);
}

/// (action-error) Runs `src`'s shell, hands `body` its mirror and a click
/// on its bar, and shuts it down.
fn with_action_shell(dir: &Path, src: &str, body: impl FnOnce(&mut Mirror, &dyn Fn())) {
    std::fs::write(dir.join("bar.strand"), src).unwrap();
    let program = load(dir);
    let storage = Storage::in_dirs(dir.join("state"), dir);
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let live = Live::default();
    let t = std::thread::spawn(move || logic(program, storage, from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| !s.texts().is_empty());
    let a = m.scene.roots()[0];
    let click = || {
        to_logic
            .send(ToLogic::Event {
                input: None,
                node: a,
                event: NodeEvent::Click,
            })
            .unwrap();
    };
    body(&mut m, &click);
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
}

/// An action whose command exits with `code`, once `gate` exists (at once
/// when it is empty). A handler's two calls go together, so the second is
/// queued behind the first and clears nothing when the first ends.
const QUEUED_ACTION: &str = "permit exec \"sh\"\n\
     action rec(code: text, gate: text) [\"sh\", \"-c\", \
     \"[ -z \\\"$1\\\" ] || while [ ! -e \\\"$1\\\" ]; do sleep 0.01; done; exit $0\", code, gate]\n";

const SH_FAILED: &str = "`sh` failed (exit status: 3)";

/// (action-error) `rec.error` is null from the moment the action is called
/// again (spec.md 5.7), while that call's command is still running, not
/// only once it ends.
#[test]
fn an_actions_error_clears_at_a_new_call() {
    let dir = temp_dir("exec-error-call");
    let gate = dir.join("gate");
    let src = format!(
        "{QUEUED_ACTION}state n = 0\nbar Top {{\n  on click {{\n    n += 1\n    \
         if n == 1 {{ rec(\"3\", \"\") }}\n    if n == 2 {{ rec(\"0\", \"{}\") }}\n  }}\n  \
         text rec.error ?? \"none\"\n  text rec.running ? \"running\" : \"ended\"\n}}\n",
        gate.display()
    );
    with_action_shell(&dir, &src, |m, click| {
        click();
        m.until("its failure", |s| s.texts() == [SH_FAILED, "ended"]);
        click();
        m.until("the call clears it, its command still blocked", |s| {
            s.texts() == ["none", "running"]
        });
        std::fs::write(&gate, "").unwrap();
        // Its command polls for the gate, so it has to see it before the
        // directory goes, or it polls on as an orphan: no one kills an action.
        m.until("its command ended", |s| s.texts() == ["none", "ended"]);
    });
    let _ = std::fs::remove_dir_all(dir);
}

/// (action-error, proc-run) A failed command followed by a queued re-run:
/// the re-run starting resets the run (spec.md 5.7: a queued re-run
/// included), so its `error` and `code` are null while it runs, and its
/// good end leaves them so, its code 0.
#[test]
fn a_queued_re_run_starting_resets_the_run() {
    let dir = temp_dir("exec-error-end");
    let (first, second) = (dir.join("first"), dir.join("second"));
    let src = format!(
        "{QUEUED_ACTION}bar Top {{\n  on click {{\n    rec(\"3\", \"{}\")\n    \
         rec(\"0\", \"{}\")\n  }}\n  text rec.error ?? \"none\"\n  \
         text join(\"\", rec.code ?? -1)\n  text rec.running ? \"running\" : \"ended\"\n}}\n",
        first.display(),
        second.display()
    );
    with_action_shell(&dir, &src, |m, click| {
        click();
        m.until("the first runs", |s| s.texts() == ["none", "-1", "running"]);
        std::fs::write(&first, "").unwrap();
        // The first fails and the re-run starts in one step: its failure
        // was reset with the run.
        m.settle("the re-run runs", Duration::from_millis(500));
        assert_eq!(m.scene.texts(), ["none", "-1", "running"]);
        std::fs::write(&second, "").unwrap();
        m.until("the good end", |s| s.texts() == ["none", "0", "ended"]);
    });
    let _ = std::fs::remove_dir_all(dir);
}

/// (action-error) A stopped command: a stop is no failure, so `error`
/// stays null; (proc-run) its code is how it ended, 130 for SIGINT.
#[test]
fn a_stop_clears_the_error() {
    let dir = temp_dir("exec-error-stop");
    let gate = dir.join("never");
    let src = format!(
        "{QUEUED_ACTION}state n = 0\nbar Top {{\n  on click {{\n    n += 1\n    \
         if n == 1 {{ rec(\"3\", \"\") }}\n    if n == 2 {{ rec(\"0\", \"{}\") }}\n    \
         if n == 3 {{ rec.stop() }}\n  }}\n  text rec.error ?? \"none\"\n  \
         text join(\"\", rec.code ?? -1)\n}}\n",
        gate.display()
    );
    with_action_shell(&dir, &src, |m, click| {
        click();
        m.until("its failure", |s| s.texts() == [SH_FAILED, "3"]);
        click();
        m.until("the call clears it", |s| s.texts() == ["none", "-1"]);
        click();
        m.until("the stop", |s| s.texts() == ["none", "130"]);
    });
    let _ = std::fs::remove_dir_all(dir);
}

/// (proc-run) An action's block, end to end: `on act.line(doc)` hears
/// every stdout line its run printed, in order, none lost however fast
/// they came (2000 lines at once); stderr reaches neither the handler
/// nor the fields, the block's field holds the last line's value, and a
/// run's end comes after its last line (`on change rec.running` sees it
/// all). A second run starting resets the field.
#[test]
fn an_action_line_handler_hears_every_line() {
    let dir = temp_dir("exec-block-lines");
    let gate = dir.join("gate");
    let src = format!(
        "permit exec \"sh\"\n\
         action job(gate: text) [\"sh\", \"-c\", \"[ -z \\\"$0\\\" ] || while [ ! -e \\\"$0\\\" ]; \
         do sleep 0.01; done; i=0; while [ $i -lt 2000 ]; do i=$((i+1)); echo n=$i; done; \
         echo n=-5 >&2\", gate] {{\n  n: int?\n}}\n\
         state heard = 0\nstate bad = 0\nstate at_end = -1\nstate runs = 0\n\
         on job.line(d) {{\n  if d.n != heard + 1 {{ bad += 1 }}\n  heard += 1\n}}\n\
         on change job.running {{ if !job.running {{ at_end = heard }} }}\n\
         bar Top {{\n  on click {{\n    runs += 1\n    if runs == 1 {{ job(\"\") }} else {{ heard = 0; at_end = -1; job(\"{}\") }}\n  }}\n  \
         text join(\" \", heard, bad, at_end, job.n ?? -1, job.code ?? -1)\n}}\n",
        gate.display()
    );
    with_action_shell(&dir, &src, |m, click| {
        click();
        m.until("every line heard, in order", |s| {
            s.texts() == ["2000 0 2000 2000 0"]
        });
        click();
        // Its command waits for the gate before printing: the field and
        // the code were reset when it started.
        m.until("the next run resets the field", |s| {
            s.texts() == ["0 0 -1 -1 -1"]
        });
        std::fs::write(&gate, "").unwrap();
        m.until("the second run heard whole", |s| {
            s.texts() == ["2000 0 2000 2000 0"]
        });
    });
    let _ = std::fs::remove_dir_all(dir);
}

/// (action-error) A failing action with a result says so on its call's
/// `.error`; its own `.error` stays null, also on the tick after.
#[test]
fn a_failing_action_with_a_result_leaves_its_error_null() {
    let dir = temp_dir("exec-error-result");
    let src = "permit exec \"sh\"\n\
         action calc(code: text) -> text [\"sh\", \"-c\", \"exit $0\", code]\n\
         let answer = calc(\"3\")\nstate n = 0\n\
         bar Top {\n  on click { n += 1 }\n  text answer.error ?? \"none\"\n  \
         text calc.error ?? \"none\"\n  text join(\"\", n)\n}\n";
    with_action_shell(&dir, src, |m, click| {
        m.until("the call's error", |s| s.texts()[0] == SH_FAILED);
        click();
        m.until("the next tick", |s| s.texts() == [SH_FAILED, "none", "1"]);
    });
    let _ = std::fs::remove_dir_all(dir);
}

/// (handler-fault) A handler's error is a value (spec.md 8.3): an awaited
/// action that fails (a non-zero exit, output that does not read as its
/// `-> int`) or an expression that fails in a handler ends that run
/// only. Each is reported as a fault that froze nothing, and the bar's
/// other handlers, and the failed one clicked again, still run. Before,
/// the shell froze the bar's instance for it, outlined red, so no click
/// reached it again.
#[test]
fn a_failed_await_in_a_handler_stops_no_other_handler() {
    let dir = temp_dir("handler-fault");
    let src = "permit exec \"false\", \"echo\"\n\
         action fails() -> int [\"false\"]\n\
         action num() -> int [\"echo\", \"abc\"]\n\
         state zero = 0\nstate f = 0\nstate p = 0\nstate e = 0\n\
         bar Top {\n  row {\n    \
         box { on click { f += 1; let n = await fails(); f = n } }\n    \
         box { on click { p += 1 } }\n    \
         box { on click { e += 1; let n = await num(); e = n } }\n    \
         box { on click { e += 1; e = 1 / zero } }\n  }\n  \
         text join(\" \", f, p, e)\n}\n";
    std::fs::write(dir.join("bar.strand"), src).unwrap();
    let program = load(&dir);
    let storage = Storage::in_dirs(dir.join("state"), &dir);
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let (heard, events) = std::sync::mpsc::channel();
    let heard = std::sync::Mutex::new(heard);
    let live = Live {
        events_to: Some(ipc::EventSink::new(move |ev| {
            let _ = heard.lock().unwrap().send(ev.clone());
        })),
        ..Live::default()
    };
    let t = std::thread::spawn(move || logic(program, storage, from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| s.texts() == ["0 0 0"]);
    let boxes = m.scene.of_kind(NodeKind::Box);
    assert_eq!(boxes.len(), 4, "{}", m.scene.render());
    let click = |node| {
        to_logic
            .send(ToLogic::Event {
                input: None,
                node,
                event: NodeEvent::Click,
            })
            .unwrap();
    };
    // The next fault event, which must say it froze nothing.
    let fault = |want: &str| loop {
        let ev = events
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| panic!("no fault for {want}"));
        if ev["event"] == "fault" {
            let message = ev["message"].as_str().unwrap_or_default();
            assert!(message.contains(want), "{ev}");
            assert_eq!(ev["frozen"], false, "{ev}");
            return;
        }
    };
    let outlined = |s: &SceneMirror| {
        s.of_kind(NodeKind::Bar)
            .into_iter()
            .chain(s.of_kind(NodeKind::Row))
            .chain(s.of_kind(NodeKind::Box))
            .any(|n| s.prop(n, Prop::Border).is_some())
    };
    // Each failing run: its write before the `await` lands and its error
    // is reported; then a click on the plain box still runs.
    click(boxes[0]);
    fault("`false` failed (exit status: 1)");
    m.until("the failed exit's run", |s| s.texts() == ["1 0 0"]);
    click(boxes[1]);
    m.until("the plain box after a failed exit", |s| {
        s.texts() == ["1 1 0"]
    });
    click(boxes[2]);
    fault("on click");
    m.until("the run that reads no int", |s| s.texts() == ["1 1 1"]);
    click(boxes[1]);
    m.until("the plain box after a bad result", |s| {
        s.texts() == ["1 2 1"]
    });
    click(boxes[3]);
    fault("has no value");
    m.until("the run that divides by zero", |s| s.texts() == ["1 2 2"]);
    // (build-ready review) Failing the same way again, it runs and is
    // not reported twice.
    click(boxes[0]);
    click(boxes[1]);
    m.until("the failed box runs again, and the plain one", |s| {
        s.texts() == ["2 3 2"]
    });
    assert!(!outlined(&m.scene), "nothing froze:\n{}", m.scene.render());
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(dir);
}

/// (M6, decisions.md m6-w2-surface) A popup grabs by its cause: the diff
/// a click's handler produces carries that click's serial
/// (`SceneDiff::press`, and so does every diff after it until a hover
/// change, for a menu a service opens in answer), so the menu it opens
/// is caused by the press (`demo::popup_causes`), as is a submenu Right
/// opens by a two-way write; the diff a hover change produces carries
/// none, so the island it opens is caused by nothing and never grabs.
/// (M6, review r2 major 1) A press keeps its cause through messages that
/// carry none: a hover change or an input-less write handled after it in
/// the same drain leaves the step its press, and a service's answer to a
/// pressed action (the tray's `opened`) carries that action's press up to
/// `GRAB_WINDOW` after it, whatever was handled in between.
#[test]
fn a_press_keeps_its_cause_through_input_less_messages() {
    use super::shell::PressCause;
    use strand_compiler::vm::InputCtx;
    let input = |serial| Some(InputCtx { surface: 1, serial });
    let now = Instant::now();
    let mut p = PressCause::default();
    // A click, then a hover change and an input-less write, one drain.
    p.handled(input(42));
    p.handled(None);
    p.handled(None);
    assert_eq!(p.take(None, now), Some(42), "the click's step");
    assert_eq!(p.take(None, now), None, "stamped on one step");
    // The services answer a pressed action later, a hover change handled
    // since: that action's press.
    p.handled(None);
    let action = Some((43, now));
    let soon = now + Duration::from_millis(100);
    assert_eq!(p.take(action, soon), Some(43), "the answer's step");
    assert_eq!(
        p.take(action, now + strand_surface::GRAB_WINDOW),
        None,
        "too late an answer"
    );
    // A press handled since is newer: its own step carries it.
    p.handled(input(44));
    assert_eq!(p.take(action, soon), Some(44));
}

/// (M6, review r2 major 1) A click's handler opens a menu while a hover
/// change and an input-less write follow it at once (in its drain, or
/// the next): the diff that opens the menu carries the click's press.
#[test]
fn a_hover_between_a_click_and_its_menu_keeps_the_press() {
    use strand_compiler::vm::InputCtx;
    let dir = temp_dir("press-hover");
    std::fs::write(
        dir.join("bar.strand"),
        "bar Top {\n  height: 30\n  state menu = false\n  state n = 0\n  row {\n    box { id: item; size: 20\n      on click { menu = true }\n      popup { open: menu; box { size: 40 } }\n    }\n    box { id: other; size: 20; opacity: other.hover ? 1 : 0.5 }\n    slider { value: <-> n }\n  }\n}\n",
    )
    .unwrap();
    let program = load(&dir);
    let storage = Storage::none();
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t = std::thread::spawn(move || logic(program, storage, from_main, tx, Live::default()));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| {
        s.of_kind(strand_scene::NodeKind::Slider).len() == 1
    });
    let menu = m.scene.of_kind(strand_scene::NodeKind::Popup)[0];
    let item = m.scene.parent(menu).unwrap();
    let slider = m.scene.of_kind(strand_scene::NodeKind::Slider)[0];
    let other = m.scene.children(m.scene.parent(item).unwrap())[1];
    for msg in [
        ToLogic::Event {
            node: item,
            event: NodeEvent::Click,
            input: Some(InputCtx {
                surface: 1,
                serial: 42,
            }),
        },
        ToLogic::Flag {
            node: other,
            flag: NodeFlag::Hover,
            on: true,
        },
        ToLogic::Write {
            node: slider,
            prop: Prop::Value,
            value: PropValue::Number(0.5),
            input: None,
        },
    ] {
        to_logic.send(msg).unwrap();
    }
    let press = loop {
        let diff = m
            .inbox
            .recv_timeout(Duration::from_secs(10))
            .expect("a diff opening the menu");
        m.apply("open", &diff);
        if m.scene.prop(menu, Prop::Open) == Some(&PropValue::Bool(true)) {
            break diff.press;
        }
    };
    assert_eq!(press, Some(42));
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
}

#[test]
fn a_diff_carries_the_press_whose_handlers_made_it() {
    use strand_compiler::vm::InputCtx;
    let dir = temp_dir("press-cause");
    std::fs::write(
        dir.join("bar.strand"),
        "bar Top {\n  height: 30\n  state menu = false\n  state sub = false\n  row {\n    box { id: item; size: 20\n      on click { menu = true }\n      popup { open: menu; box { size: 40 } }\n    }\n    box { id: other; size: 20\n      popup { open: other.hover; box { size: 40 } }\n    }\n    box { size: 20; popup { open: <-> sub; box { size: 40 } } }\n  }\n}\n",
    )
    .unwrap();
    let program = load(&dir);
    let storage = Storage::none();
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t = std::thread::spawn(move || logic(program, storage, from_main, tx, Live::default()));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| {
        s.of_kind(strand_scene::NodeKind::Popup).len() == 3
    });
    let popups = m.scene.of_kind(strand_scene::NodeKind::Popup);
    let (menu, island, sub) = (popups[0], popups[1], popups[2]);
    let item = m.scene.parent(menu).unwrap();
    let other = m.scene.parent(island).unwrap();
    // The diff that opens `popup`, and what `popup_causes` makes of it.
    let opened = |m: &mut Mirror, popup| loop {
        let diff = m
            .inbox
            .recv_timeout(Duration::from_secs(10))
            .expect("a diff opening the popup");
        m.apply("open", &diff);
        let causes = crate::demo::popup_causes(&diff);
        if let Some((_, cause)) = causes.iter().find(|(n, _)| *n == popup)
            && m.scene.prop(popup, Prop::Open) == Some(&PropValue::Bool(true))
        {
            break (diff.press, *cause);
        }
    };
    let input = Some(InputCtx {
        surface: 1,
        serial: 42,
    });
    to_logic
        .send(ToLogic::Event {
            node: item,
            event: NodeEvent::Click,
            input,
        })
        .unwrap();
    assert_eq!(
        opened(&mut m, menu),
        (Some(42), Some(42)),
        "the click's menu"
    );
    to_logic
        .send(ToLogic::Flag {
            node: other,
            flag: NodeFlag::Hover,
            on: true,
        })
        .unwrap();
    assert_eq!(opened(&mut m, island), (None, None), "the hover's island");
    to_logic
        .send(ToLogic::Write {
            node: sub,
            prop: Prop::Open,
            value: PropValue::Bool(true),
            input: Some(InputCtx {
                surface: 1,
                serial: 43,
            }),
        })
        .unwrap();
    assert_eq!(opened(&mut m, sub), (Some(43), Some(43)), "Right's submenu");
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
}

/// (strand-fixes) An empty config directory compiles, to nothing: `strand
/// run` says it has nothing to run yet (once, at boot), as it does for a
/// boot with no build; a config with a file, or one whose errors the
/// overlay shows, is not "nothing".
#[test]
fn an_empty_config_has_nothing_to_run() {
    let dir = temp_dir("empty-config");
    assert!(nothing_to_run(&load(&dir)));
    std::fs::write(dir.join("prefs.toml"), "a = 1\n").unwrap();
    assert!(nothing_to_run(&load(&dir)), "no .strand file yet");
    std::fs::write(dir.join("bar.strand"), "bar B { text \"hi\" }\n").unwrap();
    assert!(!nothing_to_run(&load(&dir)));
    std::fs::write(dir.join("bar.strand"), "bar B { text nope }\n").unwrap();
    let broken = Loader::new(&dir, crate::services::schema().clone(), None).boot();
    assert!(broken.errors() > 0);
    assert!(!nothing_to_run(&broken));
    let _ = std::fs::remove_dir_all(dir);
    assert!(not_a_config_dir(&std::env::temp_dir()).is_none());
}

/// (build-ready review) A failing service's diagnostic no longer reaches
/// a later `strand watch` once a reload fixes the service or removes it,
/// and the same failure after a fix is reported again; a service the
/// reloads leave alone keeps its open failure.
#[test]
fn a_reload_that_fixes_or_removes_a_service_takes_its_failure_away() {
    let dir = temp_dir("service-notices-reload");
    let config = |gone: Option<&str>| {
        let (decl, read) = match gone {
            Some(argv) => (
                format!("service gone from poll [{argv}] every 1h {{ n: int = n }}\n"),
                ", gone.n",
            ),
            None => (String::new(), ""),
        };
        format!(
            "permit exec \"false\", \"echo\"\n\
             {decl}\
             service still from poll [\"false\"] every 1h {{ n: int = n }}\n\
             bar Top {{ text join(\" \", \"n\"{read}, still.n) }}\n"
        )
    };
    let failing = r#""false""#;
    std::fs::write(dir.join("bar.strand"), config(Some(failing))).unwrap();
    let socket = dir.join("ipc.sock");
    let (wtx, wrx) = calloop::channel::channel();
    let (compiler, boot) = Worker::spawn(&dir, None, wtx).unwrap();
    assert!(boot.build.is_some(), "{:?}", boot.diagnostics);
    let live = Live {
        worker: Some(wrx),
        jobs: Some(compiler.jobs()),
        socket: Some(socket.clone()),
        buses: None,
        icon_theme_switched: None,
        requests_to: None,
        events_to: None,
        own_writes: None,
        to_main: None,
        tokens: None,
        drawn: None,
    };
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t = std::thread::spawn(move || logic(boot, Storage::none(), from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| s.texts() == ["n 0 0"]);
    let watch = || {
        let mut events =
            std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
        let ok = ipc::request(&mut events, &ipc::Request::Watch, Duration::from_secs(10)).unwrap();
        assert_eq!(ok["ok"], true);
        events
            .get_ref()
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        events
    };
    let next = |events: &mut std::io::BufReader<std::os::unix::net::UnixStream>| {
        let mut line = String::new();
        std::io::BufRead::read_line(events, &mut line).unwrap();
        serde_json::from_str::<Json>(&line).unwrap()
    };
    let gone = json!("service `gone`: `false` failed (exit status: 1)");
    let still = json!("service `still`: `false` failed (exit status: 1)");
    // Until every one of `want` has been said.
    let hears = |events: &mut std::io::BufReader<std::os::unix::net::UnixStream>,
                 want: &[&Json]| {
        let mut left: Vec<&Json> = want.to_vec();
        while !left.is_empty() {
            let ev = next(events);
            if ev["event"] == "notices"
                && let Some(n) = ev["notices"].as_array()
            {
                left.retain(|w| !n.contains(w));
            }
        }
    };
    let mut first = watch();
    hears(&mut first, &[&gone, &still]);
    let mut late = watch();
    let ev = next(&mut late);
    assert_eq!(ev["event"], "notices", "{ev}");
    let mut open = ev["notices"].as_array().cloned().unwrap_or_default();
    open.sort_by_key(ToString::to_string);
    assert_eq!(open, [gone.clone(), still.clone()], "{ev}");
    // Fixed by a reload: a later watcher hears only `still`.
    std::fs::write(
        dir.join("bar.strand"),
        config(Some(r#""echo", "{\"n\": 7}""#)),
    )
    .unwrap();
    m.until("the fixed service", |s| s.texts() == ["n 7 0"]);
    let mut late = watch();
    let ev = next(&mut late);
    assert_eq!(ev["notices"], json!([still]), "after the fix: {ev}");
    // Failing again after the fix is news again.
    std::fs::write(dir.join("bar.strand"), config(Some(failing))).unwrap();
    hears(&mut first, &[&gone]);
    // Removed by a reload: its failure goes with it.
    std::fs::write(dir.join("bar.strand"), config(None)).unwrap();
    m.until("the service removed", |s| s.texts() == ["n 0"]);
    let mut late = watch();
    let ev = next(&mut late);
    assert_eq!(ev["notices"], json!([still]), "after the removal: {ev}");
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// (build-ready) A service diagnostic (here a `from poll` command that
/// fails) names the service, reaches the watcher already there, and is
/// heard at once by a `strand watch` that subscribes after it was said,
/// as the `file` outputs' standing notices are.
#[test]
fn open_service_diagnostics_reach_watchers_that_come_later() {
    let dir = temp_dir("service-notices");
    std::fs::write(
        dir.join("bar.strand"),
        "permit exec \"false\"\n\
         service gone from poll [\"false\"] every 1h { n: int = n }\n\
         bar Top { text join(\" \", \"n\", gone.n) }\n",
    )
    .unwrap();
    let socket = dir.join("ipc.sock");
    let (wtx, wrx) = calloop::channel::channel();
    let (compiler, boot) = Worker::spawn(&dir, None, wtx).unwrap();
    assert!(boot.build.is_some(), "{:?}", boot.diagnostics);
    let live = Live {
        worker: Some(wrx),
        jobs: Some(compiler.jobs()),
        socket: Some(socket.clone()),
        buses: None,
        icon_theme_switched: None,
        requests_to: None,
        events_to: None,
        own_writes: None,
        to_main: None,
        tokens: None,
        drawn: None,
    };
    let (to_logic, from_main) = calloop::channel::channel();
    let (tx, rx) = calloop::channel::channel::<SceneDiff>();
    to_logic
        .send(ToLogic::Screens(vec![screen("A", "DP-1")]))
        .unwrap();
    let t = std::thread::spawn(move || logic(boot, Storage::none(), from_main, tx, live));
    let mut m = Mirror::new(rx);
    m.until("the bar", |s| s.texts() == ["n 0"]);
    let watch = || {
        let mut events =
            std::io::BufReader::new(std::os::unix::net::UnixStream::connect(&socket).unwrap());
        let ok = ipc::request(&mut events, &ipc::Request::Watch, Duration::from_secs(10)).unwrap();
        assert_eq!(ok["ok"], true);
        // Nothing said: an error, not a hang.
        events
            .get_ref()
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        events
    };
    let next = |events: &mut std::io::BufReader<std::os::unix::net::UnixStream>| {
        let mut line = String::new();
        std::io::BufRead::read_line(events, &mut line).unwrap();
        serde_json::from_str::<Json>(&line).unwrap()
    };
    let said = json!("service `gone`: `false` failed (exit status: 1)");
    let mut first = watch();
    loop {
        let ev = next(&mut first);
        if ev["event"] == "notices" && ev["notices"].as_array().is_some_and(|n| n.contains(&said)) {
            break;
        }
    }
    let mut late = watch();
    let ev = next(&mut late);
    assert_eq!(ev["event"], "notices", "{ev}");
    assert_eq!(ev["notices"], json!([said]), "at once: {ev}");
    to_logic.send(ToLogic::Shutdown).unwrap();
    assert_eq!(t.join().unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// (review) An end that does not come is not waited for.
#[test]
fn what_does_not_end_in_time_is_left() {
    let soon = |ms| std::time::Instant::now() + std::time::Duration::from_millis(ms);
    assert_eq!(super::within(soon(10_000), || 7), Some(7));
    let (hold, held) = std::sync::mpsc::channel::<()>();
    assert_eq!(super::within(soon(50), move || held.recv().is_ok()), None);
    drop(hold);
}
