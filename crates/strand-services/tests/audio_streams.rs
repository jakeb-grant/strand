//! (services-round) `audio.streams` against a private PipeWire (null
//! sinks, WirePlumber): a player (`pw-play`) and a recorder
//! (`pw-record`) are listed while a reader reads the field, with their
//! programs' names and directions (a recorder of a sink's sound a
//! `monitor`, not an `input`); Strand's own peak meter is not; a
//! stream's volume and mute writes land where `wpctl` reads them; a
//! stream that ends leaves the list; and nothing is followed (no stream
//! node bound) while nobody reads it. (audio-routing) Each names the
//! device its links reach.

#![cfg(feature = "pipewire")]

mod pipewire;

use std::time::{Duration, Instant};

use pipewire::PipeWire;
use strand_core::Runtime;
use strand_services::audio::{self, AudioStore, AudioStream, LevelTarget, StreamDirection};
use strand_services::{Builtin, Buses, Cells, Data, Services, Step, Store, ToData};

/// Which PipeWire the service talks to is one setting of the process.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Pump until `cond` holds (10 s at most).
fn until(rt: &Runtime, s: &Services, what: &str, mut cond: impl FnMut() -> bool) {
    strand_test_support::wait::until(
        what,
        Duration::from_secs(10),
        Duration::from_millis(5),
        || {
            s.pump(rt);
            rt.flush();
            cond()
        },
    );
}

fn state(b: &Builtin, rt: &Runtime) -> AudioStore {
    b.audio.cells().snapshot(rt).unwrap()
}

fn field(name: &str) -> usize {
    AudioStore::FIELDS
        .iter()
        .position(|f| f.name == name)
        .unwrap()
}

fn stream(b: &Builtin, rt: &Runtime, app: &str) -> Option<AudioStream> {
    state(b, rt).streams.into_iter().find(|s| s.app == app)
}

#[test]
fn streams_are_listed_while_read_and_written() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let Some(pw) = PipeWire::start("streams_are_listed_while_read_and_written") else {
        return;
    };
    pw.wait_for_defaults();
    audio::configure(Some(pw.config()));
    let wav = pw.dir.path().join("long.wav");
    pipewire::square_wav(&wav, 120.0, 0.01);
    let mut player = pw.play_with(
        &wav,
        "strand-sink-a",
        &["-P", "{ application.name = \"strand-player\" }"],
    );
    let mut recorder = pw
        .command("pw-record")
        .args(["--target", "strand-source"])
        .args(["-P", "{ application.name = \"strand-recorder\" }"])
        .arg(pw.dir.path().join("rec.wav"))
        .spawn()
        .expect("pw-record starts");
    // (services-round) A recorder of what a sink plays (a visualiser):
    // no microphone.
    let mut visualiser = pw
        .command("pw-record")
        .args(["--target", "strand-sink-a"])
        .args([
            "-P",
            "{ application.name = \"strand-visualiser\", stream.capture.sink = true }",
        ])
        .arg(pw.dir.path().join("vis.wav"))
        .spawn()
        .expect("pw-record starts");
    assert!(
        strand_test_support::wait::within(
            Duration::from_secs(10),
            Duration::from_millis(20),
            || pw.has_node("pw-play")
                || pw.run("pw-cli", &["ls", "Node"]).contains("strand-player")
        ),
        "pw-play never made its stream"
    );

    let rt = Runtime::new();
    let s = Services::new(&rt, Buses::none(), || {});
    let b = Builtin::register(&s, &rt);
    let dynamic = b.audio.dynamic();
    b.audio.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)), "the first read");
    until(&rt, &s, "the devices", || state(&b, &rt).sinks.len() == 2);
    // Read the devices, not the streams: none followed.
    std::thread::sleep(Duration::from_millis(300));
    s.pump(&rt);
    rt.flush();
    assert!(state(&b, &rt).streams.is_empty(), "followed while not read");

    b.audio.acquire_field(field("streams"));
    until(&rt, &s, "the player and the recorders", || {
        stream(&b, &rt, "strand-player").is_some()
            && stream(&b, &rt, "strand-recorder").is_some()
            && stream(&b, &rt, "strand-visualiser").is_some()
    });
    // (audio-routing) Each names the device it plays to or records
    // from, once linked: the player and the visualiser sink a, the
    // recorder the source.
    let sink_a = state(&b, &rt)
        .sinks
        .iter()
        .find(|d| d.name == "strand-sink-a")
        .map(|d| d.id);
    let source = state(&b, &rt)
        .sources
        .iter()
        .find(|d| d.name == "strand-source")
        .map(|d| d.id);
    assert!(sink_a.is_some() && source.is_some());
    until(&rt, &s, "each stream's device", || {
        stream(&b, &rt, "strand-player").is_some_and(|s| s.device == sink_a)
            && stream(&b, &rt, "strand-recorder").is_some_and(|s| s.device == source)
            && stream(&b, &rt, "strand-visualiser").is_some_and(|s| s.device == sink_a)
    });
    let played = stream(&b, &rt, "strand-player").unwrap();
    let recorded = stream(&b, &rt, "strand-recorder").unwrap();
    assert_eq!(played.direction, StreamDirection::Output);
    assert_eq!(recorded.direction, StreamDirection::Input);
    assert_eq!(
        stream(&b, &rt, "strand-visualiser").unwrap().direction,
        StreamDirection::Monitor
    );
    let _ = visualiser.kill();
    let _ = visualiser.wait();
    until(&rt, &s, "the visualiser gone", || {
        stream(&b, &rt, "strand-visualiser").is_none()
    });
    assert!(!played.icon.is_empty());
    // (services-round) An item's id is its serial; wpctl takes the
    // global id.
    let played_node = pw.node_of_serial(played.id);
    let recorded_node = pw.node_of_serial(recorded.id);
    assert_eq!(pw.volume(played_node).0, played.volume);

    // Strand's own meter is a capture stream too, and is left out.
    let tap = audio::tap_levels(LevelTarget::DefaultSink, |_| {});
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pw.has_node("strand-levels") {
        assert!(Instant::now() < deadline, "the meter never started");
        s.pump(&rt);
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(300));
    s.pump(&rt);
    rt.flush();
    let apps: Vec<String> = state(&b, &rt).streams.into_iter().map(|s| s.app).collect();
    assert_eq!(apps.len(), 2, "{apps:?}");
    drop(tap);

    // `st.volume = 0.5` and `st.muted = true` on an item.
    dynamic
        .write_item(
            &rt,
            "AudioStream",
            &played.to_data(),
            &[Step::Field("volume".into())],
            Data::Float(0.5),
        )
        .unwrap();
    until(&rt, &s, "the stream's volume in PipeWire", || {
        pw.volume(played_node).0 == 0.5
    });
    until(&rt, &s, "the stream's volume shown", || {
        stream(&b, &rt, "strand-player").is_some_and(|s| s.volume == 0.5)
    });
    dynamic
        .write_item(
            &rt,
            "AudioStream",
            &played.to_data(),
            &[Step::Field("muted".into())],
            Data::Bool(true),
        )
        .unwrap();
    until(&rt, &s, "the stream muted in PipeWire", || {
        pw.volume(played_node).1
    });
    until(&rt, &s, "the stream shown muted", || {
        stream(&b, &rt, "strand-player").is_some_and(|s| s.muted)
    });
    // An outside change is shown too.
    pw.wpctl(&["set-volume", &recorded_node.to_string(), "0.3"]);
    until(&rt, &s, "wpctl's stream volume", || {
        stream(&b, &rt, "strand-recorder").is_some_and(|s| s.volume == 0.3)
    });

    // A stream that ends leaves the list.
    let _ = recorder.kill();
    let _ = recorder.wait();
    until(&rt, &s, "the recorder gone", || {
        stream(&b, &rt, "strand-recorder").is_none()
    });

    // (services-round) An item kept past its stream: a write from it
    // reaches no later stream of the same program, though PipeWire may
    // give that one the same global id.
    let _ = player.kill();
    let _ = player.wait();
    until(&rt, &s, "the player gone", || {
        stream(&b, &rt, "strand-player").is_none()
    });
    let mut player = pw.play_with(
        &wav,
        "strand-sink-a",
        &["-P", "{ application.name = \"strand-player\" }"],
    );
    until(&rt, &s, "the second player", || {
        stream(&b, &rt, "strand-player").is_some()
    });
    let second = stream(&b, &rt, "strand-player").unwrap();
    assert_ne!(second.id, played.id, "a serial is never taken again");
    let second_node = pw.node_of_serial(second.id);
    eprintln!("global ids: {played_node} then {second_node}");
    // WirePlumber restores the volume it keeps for the program (0.5,
    // from above) once the stream appears: wait until that is shown.
    until(&rt, &s, "the second player's restored volume shown", || {
        stream(&b, &rt, "strand-player").is_some_and(|p| p.volume == pw.volume(second_node).0)
    });
    let before = pw.volume(second_node);
    // Its key names no stream now: refused.
    assert!(
        dynamic
            .write_item(
                &rt,
                "AudioStream",
                &played.to_data(),
                &[Step::Field("volume".into())],
                Data::Float(0.2),
            )
            .is_err()
    );
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(600) {
        s.pump(&rt);
        rt.flush();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(pw.volume(second_node), before, "the later stream untouched");
    assert_eq!(
        stream(&b, &rt, "strand-player").unwrap().volume,
        before.0,
        "the later stream shown untouched"
    );

    // Nobody reads it: the stream nodes are let go, and listed as none.
    b.audio.release_field(field("streams"));
    until(&rt, &s, "the streams let go", || {
        state(&b, &rt).streams.is_empty()
    });
    assert!(stream(&b, &rt, "strand-player").is_none());

    let _ = player.kill();
    let _ = player.wait();
    b.audio.release(&rt);
    s.shutdown();
    audio::configure(None);
}

/// (review) Any client the session lets manage others can send Strand's an
/// error, its text whatever bytes it likes: the text is read as it is, and
/// the devices are still followed after it.
#[test]
fn an_error_that_is_no_text_does_not_end_the_shell() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let Some(pw) = PipeWire::start("an_error_that_is_no_text_does_not_end_the_shell") else {
        return;
    };
    pw.wait_for_defaults();
    audio::configure(Some(pw.config()));
    let rt = Runtime::new();
    let s = Services::new(&rt, Buses::none(), || {});
    let b = Builtin::register(&s, &rt);
    b.audio.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)), "the first read");
    until(&rt, &s, "the devices", || state(&b, &rt).sinks.len() == 2);

    let socket = pw.socket();
    let sent = std::thread::spawn(move || send_errors(socket.to_str().unwrap(), c"\xff\xfe"))
        .join()
        .unwrap();
    assert!(sent > 0, "no client to send to");
    pw.create_sink("strand-sink-c");
    until(&rt, &s, "a sink made after the error", || {
        state(&b, &rt).sinks.len() == 3
    });
    s.shutdown();
}

/// Sends every client of this process an error on every node, as a
/// session's manager may; how many clients.
fn send_errors(remote: &str, text: &std::ffi::CStr) -> usize {
    use ::pipewire::{client::Client, context::ContextRc, main_loop::MainLoopRc};
    use ::pipewire::{core::PW_ID_CORE, properties::PropertiesBox, types::ObjectType};
    use std::{cell::RefCell, rc::Rc};
    let mainloop = MainLoopRc::new(None).unwrap();
    let context = ContextRc::new(&mainloop, None).unwrap();
    let mut props = PropertiesBox::new();
    props.insert("remote.name", remote);
    let core = context.connect_rc(Some(props)).unwrap();
    let registry = core.get_registry_rc().unwrap();
    let clients: Rc<RefCell<Vec<Client>>> = Rc::default();
    let nodes: Rc<RefCell<Vec<u32>>> = Rc::default();
    let pid = std::process::id().to_string();
    let _globals = registry
        .add_listener_local()
        .global({
            let (clients, nodes, registry) = (clients.clone(), nodes.clone(), registry.clone());
            move |g| match g.type_ {
                ObjectType::Node => nodes.borrow_mut().push(g.id),
                ObjectType::Client
                    if g.props.and_then(|p| p.get("pipewire.sec.pid")) == Some(&pid) =>
                {
                    clients.borrow_mut().push(registry.bind(g).unwrap());
                }
                _ => {}
            }
        })
        .register();
    let roundtrip = || {
        let done = core.sync(0).unwrap();
        let _listener = core
            .add_listener_local()
            .done({
                let mainloop = mainloop.clone();
                move |id, seq| {
                    if id == PW_ID_CORE && seq == done {
                        mainloop.quit();
                    }
                }
            })
            .register();
        mainloop.run();
    };
    roundtrip();
    for c in clients.borrow().iter() {
        for n in nodes.borrow().iter() {
            c.error_cstr(*n, -5, text);
        }
    }
    roundtrip();
    clients.borrow().len()
}
