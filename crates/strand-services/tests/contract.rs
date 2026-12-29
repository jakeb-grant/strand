//! The service contract: `#[derive(Store)]`, `#[derive(Data)]`,
//! `#[derive(Call)]` and `#[service]`, patches applied on the logic
//! thread, echo suppression of local writes, actions and async calls,
//! the shared runtime and a service on its own thread, and the lifecycle
//! (start on the first reader, refcount, stop 5 s after the last on the
//! logic clock, visibility).

use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use strand_core::{Runtime, VecDiff};
use strand_services::{
    Applied, Buses, Call, Cells, Cx, Data, DataError, Event, FromCall, FromData, Keyed, Msg, Patch,
    STOP_GRACE, SchemaType, Service, ServiceError, Services, Step, Store, Target, ToData, service,
};

#[derive(strand_services::Data, Clone, Copy, Debug, Default, PartialEq)]
pub enum Urgency {
    #[default]
    Low,
    Normal,
    VeryHigh,
}

/// A workspace.
#[derive(strand_services::Data, Clone, Debug, Default, PartialEq)]
#[data(name = "Workspace", key = id)]
pub struct Ws {
    pub id: i64,
    pub name: String,
    pub urgency: Urgency,
    #[data(rename = "type")]
    pub kind: Option<String>,
}

fn ws(id: i64, name: &str) -> Ws {
    Ws {
        id,
        name: name.into(),
        ..Ws::default()
    }
}

#[derive(Call, Debug, PartialEq)]
pub enum ProbeAction {
    Bump,
    Focus { item: Ws },
    Rename(String, i64),
}

#[derive(Call, Debug, PartialEq)]
pub enum ProbeCall {
    Echo { text: String },
}

const SCHEMA: &str = "service probe { level: float rw }";

/// What a test tells the probe service to do.
enum Cmd {
    Update(Box<dyn FnOnce(&mut Probe) + Send>),
    Send(Vec<ProbePatch>),
    Emit(ProbeEvent),
    Ready,
    /// Raise a notice for the user ([`Cx::notice`]).
    Notice(String),
    /// The notice no longer holds, the run going on ([`Cx::resolve`]).
    Resolve,
    /// A one-off failure ([`Cx::warn`]).
    Warn(String),
    /// A failure that holds while the run goes on ([`Cx::failing`]).
    Failing(String),
    /// End the run with an error.
    Fail(String),
}

/// The test's end of the probe service.
struct Script {
    cmds: tokio::sync::mpsc::UnboundedSender<Cmd>,
    seen: std::sync::mpsc::Receiver<String>,
}

static CMDS: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<Cmd>>> = Mutex::new(None);
static SEEN: Mutex<Option<std::sync::mpsc::Sender<String>>> = Mutex::new(None);
/// The probe tests run one at a time (one global script).
static SERIAL: Mutex<()> = Mutex::new(());

fn script() -> (Script, MutexGuard<'static, ()>) {
    let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (seen_tx, seen) = std::sync::mpsc::channel();
    *CMDS.lock().unwrap() = Some(rx);
    *SEEN.lock().unwrap() = Some(seen_tx);
    (Script { cmds: tx, seen }, guard)
}

fn log(s: String) {
    if let Some(tx) = SEEN.lock().unwrap().as_ref() {
        let _ = tx.send(s);
    }
}

impl Script {
    fn cmd(&self, c: Cmd) {
        self.cmds.send(c).unwrap();
    }

    /// The next thing the service saw. A stopped run's "stopped" may land
    /// after the next run's script replaced the log (the old body ends on
    /// the services thread whenever it is polled): skipped.
    fn next(&self) -> String {
        loop {
            let s = self
                .seen
                .recv_timeout(Duration::from_secs(10))
                .expect("the service saw nothing");
            if s != "stopped" {
                return s;
            }
        }
    }

    fn quiet(&self) -> bool {
        loop {
            match self.seen.recv_timeout(Duration::from_millis(200)) {
                Ok(s) if s == "stopped" => {}
                Ok(_) => return false,
                Err(_) => return true,
            }
        }
    }
}

/// A probe: one field of each kind, events of each arity.
#[service(
    name = "probe",
    schema = SCHEMA,
    action = ProbeAction,
    call = ProbeCall,
    fns = probe_fns,
    refused = probe_refused
)]
#[derive(Store, Clone, Debug, Default, PartialEq)]
pub struct Probe {
    /// A writable level.
    #[store(rw)]
    pub level: f64,
    /// A label, if any.
    pub label: Option<String>,
    /// The focused workspace.
    pub focus: Ws,
    /// Every workspace, keyed.
    #[store(keyed)]
    pub all: Vec<Ws>,
    /// A second writable value.
    #[store(rw)]
    pub gain: f64,
    /// A scan's result: produced only while a visible reader reads it.
    #[store(stream)]
    pub scan: Option<String>,
    /// A workspace arrived.
    pub received: Event<Ws>,
    /// Nothing but a ping.
    pub pinged: Event<()>,
    /// Two arguments.
    pub pair: Event<(i64, String)>,
}

/// An action the probe cannot take: `pair(0, why)`, as a service's own
/// failure event would carry it.
fn probe_refused(_action: &ProbeAction, error: &str) -> Option<ProbeEvent> {
    Some(ProbeEvent::Pair((0, error.to_string())))
}

fn probe_fns(
    cells: &ProbeCells,
    rt: &Runtime,
    method: &str,
    args: &[Data],
) -> Option<Result<Data, strand_core::Error>> {
    match method {
        "named" => {
            let want = String::from_data(args.first()?).ok()?;
            Some(cells.all.with(rt, |v| {
                Data::List(
                    v.items()
                        .iter()
                        .filter(|(_, w)| w.name == want)
                        .map(|(_, w)| w.to_data())
                        .collect(),
                )
            }))
        }
        _ => None,
    }
}

impl Probe {
    async fn run(mut cx: Cx<Self>) -> Result<(), ServiceError> {
        let rx = CMDS.lock().unwrap().take();
        let Some(mut cmds) = rx else {
            return Err("no script".into());
        };
        log(format!("start visible={}", cx.visible()));
        if cx.watched("scan") {
            log("scan watched at start".into());
        }
        if let Some(k) = cx.kept() {
            log(format!("kept at start {k:?}"));
        }
        loop {
            tokio::select! {
                c = cmds.recv() => match c {
                    Some(Cmd::Update(f)) => { cx.update(f); }
                    Some(Cmd::Send(p)) => { cx.send(p); }
                    Some(Cmd::Emit(p)) => { cx.emit(p); }
                    Some(Cmd::Ready) => { cx.ready(); }
                    Some(Cmd::Notice(m)) => { cx.notice(m); }
                    Some(Cmd::Resolve) => { cx.resolve(); }
                    Some(Cmd::Warn(m)) => { cx.warn(m); }
                    Some(Cmd::Failing(m)) => { cx.failing(m); }
                    Some(Cmd::Fail(m)) => return Err(ServiceError(m)),
                    None => return Ok(()),
                },
                m = cx.recv() => match m {
                    None => {
                        log("stopped".into());
                        return Ok(());
                    }
                    Some(Msg::Write(w)) if w.key.is_some() => {
                        // An item write: `w.path` below the item with key
                        // `w.key` of the list `w.field`.
                        let key = w.key.clone().unwrap_or(Data::Null);
                        let item: Ws = w.field_value().map_err(ServiceError::from)?;
                        log(format!(
                            "write item {} {key:?}{} {:?}",
                            w.field,
                            w.path.iter().map(ToString::to_string).collect::<String>(),
                            w.value
                        ));
                        cx.report(&w, |s| {
                            if let Some(x) = s.all.iter_mut().find(|x| x.id.to_data() == key) {
                                // The service refuses empty names.
                                if !item.name.is_empty() {
                                    *x = item;
                                }
                            }
                        });
                    }
                    Some(Msg::Write(w)) => {
                        let v: f64 = w.value().map_err(ServiceError::from)?;
                        if v == 13.0 {
                            // The system call behind the write fails.
                            log("write failed".into());
                            return Err("the write failed".into());
                        }
                        log(format!("write {}{} {v}", w.field, w.path.iter().map(ToString::to_string).collect::<String>()));
                        if w.field == "level" {
                            // The service clamps; 0.25 also moves the
                            // gain (one answer changing two fields).
                            cx.report(&w, |s| {
                                s.level = v.min(1.0);
                                if v == 0.25 {
                                    s.gain = 42.0;
                                }
                            });
                        } else if w.field == "gain" {
                            cx.report(&w, |s| s.gain = v);
                        }
                    }
                    Some(Msg::Action(a)) => log(format!("action {a:?}")),
                    Some(Msg::Call(ProbeCall::Echo { text }, reply)) => {
                        reply.send(Ok::<_, String>(text.to_uppercase()));
                    }
                    Some(Msg::Visible(v)) => log(format!("visible {v}")),
                    Some(Msg::Watch { field, on }) => {
                        assert_eq!(cx.watched(field), on);
                        log(format!("watch {field} {on}"));
                    }
                    Some(Msg::Keep(k)) => {
                        assert_eq!(cx.kept(), k);
                        log(format!("keep {k:?}"));
                    }
                    // `Msg` is non-exhaustive: messages added later.
                    Some(_) => {}
                },
            }
        }
    }
}

#[test]
fn the_derives_describe_the_store() {
    let names: Vec<&str> = Probe::FIELDS.iter().map(|f| f.name).collect();
    assert_eq!(names, ["level", "label", "focus", "all", "gain", "scan"]);
    let types: Vec<String> = Probe::FIELDS.iter().map(|f| (f.ty)()).collect();
    assert_eq!(
        types,
        [
            "float",
            "text?",
            "Workspace",
            "[Workspace]",
            "float",
            "text?"
        ]
    );
    assert!(Probe::FIELDS[0].rw && !Probe::FIELDS[1].rw);
    assert!(Probe::FIELDS[3].keyed && !Probe::FIELDS[2].keyed);
    assert!(Probe::FIELDS[5].stream && !Probe::FIELDS[4].stream);
    // Events are their own type: `Cx::emit` takes no field patch.
    let p: ProbePatch = ProbeEvent::Pinged(()).into();
    assert_eq!(p.target(), Target::Event(1));
    assert_eq!(Probe::FIELDS[0].doc, "A writable level.");
    let events: Vec<(&str, usize)> = Probe::EVENTS.iter().map(|e| (e.name, e.arity)).collect();
    assert_eq!(events, [("received", 1), ("pinged", 0), ("pair", 2)]);
    assert_eq!(<Probe as Service>::NAME, "probe");
    assert_eq!(<Probe as Service>::schema(), SCHEMA);
    assert_eq!(ProbeAction::NAMES, ["bump", "focus", "rename"]);
    assert_eq!(ProbeAction::item_records(), ["Workspace"]);
    assert_eq!(ProbeCall::NAMES, ["echo"]);
    assert_eq!(<Vec<Ws>>::schema_type(), "[Workspace]");
    assert_eq!(Urgency::schema_type(), "Urgency");
}

#[test]
fn records_and_enums_convert_by_name() {
    let w = Ws {
        id: 3,
        name: "web".into(),
        urgency: Urgency::VeryHigh,
        kind: Some("tiled".into()),
    };
    let d = w.to_data();
    assert_eq!(d.field("type"), Some(&Data::text("tiled")));
    assert_eq!(
        d.field("urgency"),
        Some(&Data::Enum {
            ty: "Urgency".into(),
            variant: "very_high".into()
        })
    );
    assert_eq!(Ws::from_data(&d), Ok(w.clone()));
    // A record without an optional field reads it as null.
    let partial = Data::Record {
        ty: "Workspace".into(),
        fields: vec![
            ("id".into(), Data::Int(1)),
            ("name".into(), Data::text("a")),
            ("urgency".into(), Urgency::Low.to_data()),
        ],
    };
    assert_eq!(Ws::from_data(&partial).unwrap().kind, None);
    let bad = d
        .with_path(&[Step::Field("id".into())], Data::text("x"))
        .unwrap();
    let e: DataError = Ws::from_data(&bad).unwrap_err();
    assert!(e.0.starts_with("id:"), "{e}");
    assert_eq!(w.key(), 3);
}

#[test]
fn calls_are_typed_from_name_item_and_arguments() {
    assert_eq!(
        ProbeAction::from_call("bump", None, &[]),
        Ok(ProbeAction::Bump)
    );
    assert_eq!(
        ProbeAction::from_call("focus", Some(&ws(2, "b").to_data()), &[]),
        Ok(ProbeAction::Focus { item: ws(2, "b") })
    );
    assert_eq!(
        ProbeAction::from_call("rename", None, &[Data::text("x"), Data::Int(4)]),
        Ok(ProbeAction::Rename("x".into(), 4))
    );
    assert!(ProbeAction::from_call("focus", None, &[]).is_err());
    assert!(ProbeAction::from_call("rename", None, &[Data::Int(1)]).is_err());
    assert!(ProbeAction::from_call("nope", None, &[]).is_err());
    // Each call's arity and item record, for the schema to match.
    let sig = |name, arity, item: Option<&str>| strand_services::CallSig {
        name,
        arity,
        item: item.map(String::from),
    };
    assert_eq!(
        ProbeAction::signatures(),
        vec![
            sig("bump", 0, None),
            sig("focus", 0, Some("Workspace")),
            sig("rename", 2, None)
        ]
    );
    assert_eq!(ProbeCall::signatures(), vec![sig("echo", 1, None)]);
}

#[test]
fn diffs_carry_only_what_changed() {
    let old = Probe {
        level: 0.5,
        all: vec![ws(1, "a"), ws(2, "b")],
        ..Probe::default()
    };
    let mut new = old.clone();
    new.label = Some("hi".into());
    new.all.remove(0);
    new.all.push(ws(3, "c"));
    let mut patches = Vec::new();
    Probe::diff(&old, &new, &mut patches);
    assert_eq!(patches.len(), 2, "{patches:?}");
    assert_eq!(patches[0], ProbePatch::Label(Some("hi".into())));
    let ProbePatch::All(d) = &patches[1] else {
        panic!("{patches:?}")
    };
    assert!(
        d.iter().all(|d| !matches!(d, VecDiff::Reset { .. })),
        "{d:?}"
    );
    assert_eq!(patches[1].target(), Target::Field(3));
    assert_eq!(ProbePatch::Pinged(()).target(), Target::Event(1));
    let mut replay = old.clone();
    for p in &patches {
        replay.apply(p);
    }
    assert_eq!(replay, new);
    // A whole field as one patch.
    assert_eq!(new.field_patch(0), Some(ProbePatch::Level(0.5)));
    assert!(
        matches!(new.field_patch(3), Some(ProbePatch::All(d)) if matches!(d[0], VecDiff::Reset { .. }))
    );
    assert_eq!(new.field_patch(9), None);
}

#[test]
fn cells_apply_reports_and_ignore_echoes_of_local_writes() {
    let rt = Runtime::new();
    let cells = ProbeCells::new(&rt, "probe", &Probe::default());
    let gens: Arc<Mutex<Vec<strand_core::Generation>>> = Arc::default();
    let write = |v: f64| {
        let gens = gens.clone();
        cells
            .write(
                &rt,
                0,
                &Data::Float(v),
                Box::new(move |_, g| gens.lock().unwrap().push(g)),
            )
            .unwrap();
    };
    write(0.8);
    write(0.9);
    assert_eq!(cells.level.get_untracked(&rt), Ok(0.9));
    let g = gens.lock().unwrap().clone();
    assert_eq!(g.len(), 2);
    // The echo of the first write arrives late: ignored, the slider stays.
    let how = strand_services::How::Report(Some(g[0]));
    cells.apply(&rt, &ProbePatch::Level(0.8), how).unwrap();
    assert_eq!(cells.level.get_untracked(&rt), Ok(0.9));
    // The second's answer: the service settled on 0.9.
    let how = strand_services::How::Report(Some(g[1]));
    cells.apply(&rt, &ProbePatch::Level(0.9), how).unwrap();
    assert_eq!(cells.level.pending_writes(&rt), 0);
    // An outside change wins.
    let how = strand_services::How::Report(None);
    cells.apply(&rt, &ProbePatch::Level(0.3), how).unwrap();
    assert_eq!(cells.level.get_untracked(&rt), Ok(0.3));
    // A wrongly typed write is refused before anything is sent.
    assert!(
        cells
            .write(&rt, 0, &Data::text("x"), Box::new(|_, _| panic!("sent")))
            .is_err()
    );
    // Keyed lists apply diffs and say so; events say so too.
    let applied = cells
        .apply(
            &rt,
            &ProbePatch::All(vec![VecDiff::Insert {
                index: 0,
                key: 7,
                value: ws(7, "g"),
            }]),
            strand_services::How::Report(None),
        )
        .unwrap();
    assert!(matches!(
        applied,
        Some(Applied::Keyed { field: 3, ref diffs, .. }) if diffs.len() == 1
    ));
    assert_eq!(
        cells.all.get_key(&rt, &7).unwrap().map(|w| w.name),
        Some("g".into())
    );
    let applied = cells
        .apply(
            &rt,
            &ProbePatch::Pair((4, "x".into())),
            strand_services::How::Report(None),
        )
        .unwrap();
    assert_eq!(
        applied,
        Some(Applied::Event {
            event: 2,
            args: vec![Data::Int(4), Data::text("x")]
        })
    );
    let snap = cells.snapshot(&rt).unwrap();
    assert_eq!(snap.level, 0.3);
    assert_eq!(snap.all, vec![ws(7, "g")]);
}

/// A boot read that predates a local write still in flight (the write
/// started the service) does not snap the cell back: the write's answer
/// comes next. Without a write in flight a boot read applies. A keyed
/// boot read keeps an item written in flight the same way.
#[test]
fn a_boot_read_keeps_a_write_in_flight() {
    let rt = Runtime::new();
    let cells = ProbeCells::new(&rt, "probe", &Probe::default());
    let g: Arc<Mutex<Option<strand_core::Generation>>> = Arc::default();
    let g2 = g.clone();
    cells
        .write(
            &rt,
            0,
            &Data::Float(0.7),
            Box::new(move |_, tag| *g2.lock().unwrap() = Some(tag)),
        )
        .unwrap();
    let initial = strand_services::How::Initial;
    cells.apply(&rt, &ProbePatch::Level(0.2), initial).unwrap();
    assert_eq!(cells.level.get_untracked(&rt), Ok(0.7), "no snap-back");
    let answer = strand_services::How::Report(*g.lock().unwrap());
    cells.apply(&rt, &ProbePatch::Level(0.7), answer).unwrap();
    assert_eq!(cells.level.get_untracked(&rt), Ok(0.7));
    assert_eq!(cells.level.pending_writes(&rt), 0);
    cells.apply(&rt, &ProbePatch::Level(0.4), initial).unwrap();
    assert_eq!(cells.level.get_untracked(&rt), Ok(0.4));
    // Keyed: an item written in flight survives the boot read.
    let boot = |names: [&str; 2]| {
        ProbePatch::All(vec![VecDiff::Reset {
            items: vec![(1, ws(1, names[0])), (2, ws(2, names[1]))],
        }])
    };
    cells.apply(&rt, &boot(["a", "b"]), initial).unwrap();
    cells
        .write_item(
            &rt,
            3,
            &Data::Int(2),
            &[Step::Field("name".into())],
            &Data::text("x"),
            Box::new(|_, _, _, _| {}),
        )
        .unwrap();
    cells.apply(&rt, &boot(["a2", "b"]), initial).unwrap();
    assert_eq!(cells.all.get_key(&rt, &1).unwrap().unwrap().name, "a2");
    assert_eq!(cells.all.get_key(&rt, &2).unwrap().unwrap().name, "x");
    // Forgotten (the run ended), the next boot read wins.
    cells.forget_echoes(&rt);
    assert_eq!(cells.level.pending_writes(&rt), 0);
    cells.apply(&rt, &boot(["a2", "b"]), initial).unwrap();
    assert_eq!(cells.all.get_key(&rt, &2).unwrap().unwrap().name, "b");
}

/// A registry whose waker counts.
fn services(rt: &Runtime) -> (Services, Arc<Mutex<u32>>) {
    let woken = Arc::new(Mutex::new(0u32));
    let w = woken.clone();
    let s = Services::new(rt, Buses::none(), move || *w.lock().unwrap() += 1);
    (s, woken)
}

/// Pump until `cond` holds (10 s at most).
fn until(rt: &Runtime, s: &Services, what: &str, cond: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        s.pump(rt);
        rt.flush();
        if cond() {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "never: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_service_patches_its_cells_through_the_shared_runtime() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, woken) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    assert!(!probe.running() && !s.runtime_started());
    let dynamic = probe.dynamic();
    let events: Arc<Mutex<Vec<Applied>>> = Arc::default();
    let e = events.clone();
    dynamic.observe(Box::new(move |_, a| e.lock().unwrap().push(a.clone())));
    let typed = Arc::new(Mutex::new(Vec::new()));
    let t = typed.clone();
    probe
        .cells()
        .received
        .on(&rt, move |_, w: &Ws| {
            t.lock().unwrap().push(w.id);
            Ok(())
        })
        .unwrap();
    probe.acquire(&rt);
    assert!(probe.running() && s.runtime_started());
    assert_eq!(sc.next(), "start visible=true");
    // Not ready until it says so: the first frame's wait times out.
    assert!(!s.wait_ready(&rt, Duration::from_millis(50)));
    sc.cmd(Cmd::Update(Box::new(|p| {
        p.level = 0.25;
        p.all = vec![ws(1, "a"), ws(2, "b")];
    })));
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(
        *woken.lock().unwrap() >= 2,
        "the host was woken per envelope"
    );
    assert_eq!(probe.cells().level.get_untracked(&rt), Ok(0.25));
    assert_eq!(dynamic.read(&rt, 0), Ok(Data::Float(0.25)));
    assert_eq!(
        dynamic.keyed_items(&rt, 3).unwrap(),
        vec![ws(1, "a").to_data(), ws(2, "b").to_data()]
    );
    // The first update's keyed change was mirrored too.
    assert!(matches!(
        events.lock().unwrap().as_slice(),
        [Applied::Keyed { field: 3, .. }]
    ));
    events.lock().unwrap().clear();
    // A keyed change by hand and events: mirrored to observers, and the
    // typed queue delivers on the next flush.
    sc.cmd(Cmd::Send(vec![ProbePatch::All(vec![VecDiff::Remove {
        index: 0,
        key: 1,
    }])]));
    sc.cmd(Cmd::Emit(ProbeEvent::Received(ws(9, "z"))));
    sc.cmd(Cmd::Emit(ProbeEvent::Pinged(())));
    until(&rt, &s, "the events", || typed.lock().unwrap().len() == 1);
    assert_eq!(*typed.lock().unwrap(), [9]);
    until(&rt, &s, "the ping", || events.lock().unwrap().len() >= 3);
    let ev = events.lock().unwrap().clone();
    assert!(
        matches!(&ev[0], Applied::Keyed { field: 3, diffs, .. } if matches!(diffs[0], VecDiff::Remove { key: Data::Int(1), .. }))
    );
    assert_eq!(
        ev[1],
        Applied::Event {
            event: 0,
            args: vec![ws(9, "z").to_data()]
        }
    );
    assert_eq!(
        ev[2],
        Applied::Event {
            event: 1,
            args: vec![]
        }
    );
    // `fn` methods run on the logic thread over the cells.
    assert_eq!(
        dynamic.call(&rt, "named", &[Data::text("b")]),
        Some(Ok(Data::List(vec![ws(2, "b").to_data()])))
    );
    assert_eq!(dynamic.call(&rt, "nope", &[]), None);
    s.shutdown();
    assert!(!probe.running());
}

#[test]
fn writes_actions_and_async_calls_reach_the_service() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    let dynamic = probe.dynamic();
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    // A write shows at once, goes to the service, and its clamped answer
    // replaces it.
    dynamic.write(&rt, 0, &[], Data::Float(1.5)).unwrap();
    assert_eq!(probe.cells().level.get_untracked(&rt), Ok(1.5));
    assert_eq!(sc.next(), "write level 1.5");
    until(&rt, &s, "the clamped level", || {
        probe.cells().level.get_untracked(&rt) == Ok(1.0)
    });
    // A leaf below a field: the service gets the leaf and the path.
    dynamic
        .write(&rt, 2, &[Step::Field("id".into())], Data::Int(5))
        .unwrap();
    assert_eq!(probe.cells().focus.get_untracked(&rt).unwrap().id, 5);
    assert_eq!(sc.next(), "write focus.id 5");
    // Actions, typed.
    dynamic
        .action(&rt, "bump", None, &[], Default::default())
        .unwrap();
    assert_eq!(sc.next(), "action Bump");
    dynamic
        .action(
            &rt,
            "focus",
            Some(&ws(4, "d").to_data()),
            &[],
            Default::default(),
        )
        .unwrap();
    assert_eq!(
        sc.next(),
        format!("action {:?}", ProbeAction::Focus { item: ws(4, "d") })
    );
    assert!(
        dynamic
            .action(&rt, "rename", None, &[], Default::default())
            .is_err()
    );
    // An async call completes with the service's answer.
    let fut = dynamic.fetch(&rt, "echo", &[Data::text("hi")]);
    let tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    assert_eq!(tokio.block_on(fut), Ok(Data::text("HI")));
    let bad = dynamic.fetch(&rt, "echo", &[Data::Int(1)]);
    assert!(tokio.block_on(bad).is_err());
    s.shutdown();
    // Shut down: a call made now fails instead of hanging.
    let late = dynamic.fetch(&rt, "echo", &[Data::text("x")]);
    assert!(tokio.block_on(late).is_err());
}

#[test]
fn a_write_answer_tags_only_the_written_field() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    let dynamic = probe.dynamic();
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    // Two writes of `gain`, both answered: its generations move on.
    for v in [1.0, 2.0] {
        dynamic.write(&rt, 4, &[], Data::Float(v)).unwrap();
        assert_eq!(sc.next(), format!("write gain {v}"));
        until(&rt, &s, "the gain's answer", || {
            probe.cells().gain.pending_writes(&rt) == 0
        });
    }
    // A write of `level` whose answer also moves `gain`: the gain's change
    // is an outside change, not an echo of anything.
    dynamic.write(&rt, 0, &[], Data::Float(0.25)).unwrap();
    assert_eq!(sc.next(), "write level 0.25");
    until(&rt, &s, "the gain the service set", || {
        probe.cells().gain.get_untracked(&rt) == Ok(42.0)
    });
    assert_eq!(probe.cells().level.get_untracked(&rt), Ok(0.25));
    s.shutdown();
}

/// An outside change that reaches the logic thread before the service's
/// answer to a local write does not leave the cell on the outside value:
/// the service handled the write after that change, so the answer settles.
#[test]
fn a_write_answered_after_an_outside_change_ends_on_the_answer() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    let dynamic = probe.dynamic();
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    // Another app moves the gain; its patch waits in the channel.
    sc.cmd(Cmd::Update(Box::new(|p| {
        p.gain = 0.3;
        log("outside".into());
    })));
    assert_eq!(sc.next(), "outside");
    // The shell writes before the logic thread has seen that change; the
    // service answers the write after it.
    dynamic.write(&rt, 4, &[], Data::Float(0.6)).unwrap();
    assert_eq!(sc.next(), "write gain 0.6");
    until(&rt, &s, "the answer settles", || {
        probe.cells().gain.get_untracked(&rt) == Ok(0.6)
    });
    for _ in 0..10 {
        s.pump(&rt);
        rt.flush();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(probe.cells().gain.get_untracked(&rt), Ok(0.6));
    assert_eq!(probe.cells().gain.pending_writes(&rt), 0);
    s.shutdown();
}

#[test]
fn writes_and_actions_start_a_stopped_service_for_a_moment() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    let dynamic = probe.dynamic();
    let now = std::cell::Cell::new(Duration::ZERO);
    let at = |d: Duration| {
        now.set(now.get() + d);
        rt.tick(now.get());
    };
    // `strand set brightness.level` with nothing reading it: started,
    // the write delivered, stopped 5 s later.
    dynamic.write(&rt, 0, &[], Data::Float(0.5)).unwrap();
    assert_eq!(sc.next(), "start visible=true");
    assert_eq!(sc.next(), "visible false");
    assert_eq!(sc.next(), "write level 0.5");
    assert_eq!(probe.readers(), 0);
    assert!(probe.running());
    // Still inside its grace: the action goes to the running service.
    dynamic
        .action(&rt, "bump", None, &[], Default::default())
        .unwrap();
    assert_eq!(sc.next(), "action Bump");
    assert_eq!(probe.starts(), 1);
    at(STOP_GRACE + Duration::from_millis(1));
    assert!(!probe.running());
    assert_eq!(probe.stops(), 1);
    s.shutdown();
}

#[test]
fn a_stream_field_is_watched_only_while_a_visible_reader_reads_it() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    // A bar reads `level` (a plain field: nobody is told).
    probe.acquire(&rt);
    probe.acquire_field(0);
    assert_eq!(sc.next(), "start visible=true");
    assert!(sc.quiet(), "a plain field's readers are not announced");
    // A popup opens reading `scan`: its stream starts; a second reader
    // changes nothing.
    probe.acquire(&rt);
    probe.acquire_field(5);
    assert_eq!(sc.next(), "watch scan true");
    probe.acquire_field(5);
    assert!(sc.quiet());
    probe.release_field(5);
    assert!(sc.quiet());
    // It closes: the stream stops at once, the service carries on.
    probe.release_field(5);
    probe.release(&rt);
    assert_eq!(sc.next(), "watch scan false");
    assert!(probe.running());
    assert_eq!(probe.field_readers(5), 0);
    // A run started while the field is read starts watching it.
    probe.release_field(0);
    probe.release(&rt);
    assert_eq!(sc.next(), "visible false");
    s.shutdown();
    let sc2 = script_again();
    probe.acquire(&rt);
    probe.acquire_field(5);
    assert_eq!(sc2.next(), "start visible=true");
    assert_eq!(sc2.next(), "watch scan true");
    probe.release_field(5);
    probe.release(&rt);
    s.shutdown();
    let sc3 = script_again();
    probe.acquire_field(5);
    probe.acquire(&rt);
    assert_eq!(sc3.next(), "start visible=true");
    assert_eq!(sc3.next(), "scan watched at start");
    s.shutdown();
}

#[test]
fn a_service_stops_five_seconds_after_its_last_reader() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    let now = std::cell::Cell::new(Duration::ZERO);
    let at = |d: Duration| {
        now.set(now.get() + d);
        rt.tick(now.get());
    };
    probe.acquire(&rt);
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    assert_eq!((probe.readers(), probe.starts()), (2, 1));
    probe.release(&rt);
    // One reader left: still visible, no timer.
    assert!(sc.quiet());
    assert_eq!(rt.next_deadline(), None);
    probe.release(&rt);
    assert_eq!(sc.next(), "visible false");
    assert_eq!(rt.next_deadline(), Some(now.get() + STOP_GRACE));
    at(Duration::from_millis(4900));
    assert!(probe.running(), "still inside the grace");
    // Back inside the 5 s: the stop is cancelled, nothing restarts.
    probe.acquire(&rt);
    assert_eq!(sc.next(), "visible true");
    // The pending stop went with it: nothing wakes 5 s later.
    assert_eq!(rt.next_deadline(), None);
    at(Duration::from_secs(10));
    assert!(probe.running());
    assert_eq!((probe.starts(), probe.stops()), (1, 0));
    // The last reader again: 5 s on the logic clock, then it stops.
    probe.release(&rt);
    assert_eq!(sc.next(), "visible false");
    at(Duration::from_millis(4999));
    assert!(probe.running());
    at(Duration::from_millis(2));
    assert!(!probe.running());
    assert_eq!((probe.starts(), probe.stops()), (1, 1));
    // Nothing more is scheduled: an idle shell sleeps.
    assert_eq!(rt.next_deadline(), None);
    // A new reader starts it again, from the values it had.
    let sc2 = script_again();
    probe.acquire(&rt);
    assert_eq!(sc2.next(), "start visible=true");
    assert_eq!(probe.starts(), 2);
    // An unbalanced release is ignored.
    probe.release(&rt);
    probe.release(&rt);
    assert_eq!(probe.readers(), 0);
    s.shutdown();
}

/// (history) A service kept for a graph's history runs while nobody
/// reads it, hidden, told how often to sample; it never stops for lack
/// of readers until let go, and then stops 5 s later as after its last
/// reader. Nothing keeps it otherwise: no timer, no run.
#[test]
fn a_kept_service_runs_hidden_until_let_go() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    let now = std::cell::Cell::new(Duration::ZERO);
    let at = |d: Duration| {
        now.set(now.get() + d);
        rt.tick(now.get());
    };
    // Letting go of what was never kept starts nothing.
    probe.keep(&rt, None);
    assert!(!probe.running());
    assert_eq!(rt.next_deadline(), None);
    let three = Some(Duration::from_secs(3));
    probe.keep(&rt, three);
    assert_eq!(sc.next(), "start visible=false");
    assert_eq!(sc.next(), "kept at start 3s");
    assert_eq!((probe.readers(), probe.kept()), (0, three));
    assert_eq!(rt.next_deadline(), None, "no stop while kept");
    // A reader comes and goes: visible, then hidden, never stopped.
    probe.acquire(&rt);
    assert_eq!(sc.next(), "visible true");
    probe.release(&rt);
    assert_eq!(sc.next(), "visible false");
    assert_eq!(rt.next_deadline(), None);
    at(Duration::from_secs(10));
    assert!(probe.running());
    // The same period again says nothing; another is told.
    probe.keep(&rt, three);
    assert!(sc.quiet());
    probe.keep(&rt, Some(Duration::from_secs(5)));
    assert_eq!(sc.next(), "keep Some(5s)");
    // Let go with no reader: it stops 5 s later.
    probe.keep(&rt, None);
    assert_eq!(sc.next(), "keep None");
    assert_eq!(rt.next_deadline(), Some(now.get() + STOP_GRACE));
    at(Duration::from_millis(4999));
    assert!(probe.running());
    at(Duration::from_millis(2));
    assert!(!probe.running());
    assert_eq!((probe.starts(), probe.stops()), (1, 1));
    assert_eq!(rt.next_deadline(), None);
    // Kept while read: it runs on when the reader leaves, and the last
    // reader's grace starts only once it is let go.
    let sc2 = script_again();
    probe.acquire(&rt);
    assert_eq!(sc2.next(), "start visible=true");
    probe.keep(&rt, three);
    assert_eq!(sc2.next(), "keep Some(3s)");
    probe.release(&rt);
    assert_eq!(sc2.next(), "visible false");
    assert_eq!(rt.next_deadline(), None);
    probe.keep(&rt, None);
    assert_eq!(sc2.next(), "keep None");
    assert_eq!(rt.next_deadline(), Some(now.get() + STOP_GRACE));
    s.shutdown();
}

/// A fresh script for a second run, under the lock the test holds.
fn script_again() -> Script {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (seen_tx, seen) = std::sync::mpsc::channel();
    *CMDS.lock().unwrap() = Some(rx);
    *SEEN.lock().unwrap() = Some(seen_tx);
    Script { cmds: tx, seen }
}

#[test]
fn a_seeded_value_is_where_the_service_starts() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    probe.seed(&rt, |p| p.level = 0.7).unwrap();
    assert_eq!(probe.cells().level.get_untracked(&rt), Ok(0.7));
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    // The service's copy starts at the seed: setting the same value
    // sends nothing; another value is sent.
    sc.cmd(Cmd::Update(Box::new(|p| {
        assert_eq!(p.level, 0.7);
        p.label = Some("seen".into());
    })));
    until(&rt, &s, "the label", || {
        probe.cells().label.get_untracked(&rt) == Ok(Some("seen".into()))
    });
    assert_eq!(probe.cells().level.get_untracked(&rt), Ok(0.7));
    s.shutdown();
}

/// A service on its own thread (as PipeWire's will be).
#[service(name = "threaded", schema = "service threaded { n: int }", thread)]
#[derive(Store, Clone, Debug, Default, PartialEq)]
pub struct Threaded {
    pub n: i64,
}

static NOTIFIED: Mutex<u32> = Mutex::new(0);

impl Threaded {
    fn run(mut cx: Cx<Self>) -> Result<(), ServiceError> {
        cx.set_notify(|| *NOTIFIED.lock().unwrap() += 1);
        cx.update(|t| t.n = 1);
        cx.ready();
        while let Some(m) = cx.blocking_recv() {
            if let Msg::Visible(false) = m {
                cx.update(|t| t.n += 1);
            }
        }
        assert!(cx.stopped());
        Ok(())
    }
}

#[test]
fn a_service_on_its_own_thread_speaks_the_same_protocol() {
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let t = s.register::<Threaded>(&rt);
    t.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert_eq!(t.cells().n.get_untracked(&rt), Ok(1));
    assert!(!s.runtime_started(), "no shared runtime for it");
    t.release(&rt);
    until(&rt, &s, "n = 2", || t.cells().n.get_untracked(&rt) == Ok(2));
    assert!(*NOTIFIED.lock().unwrap() >= 1);
    let before = *NOTIFIED.lock().unwrap();
    s.shutdown();
    assert!(!t.running());
    assert!(*NOTIFIED.lock().unwrap() > before, "told it stopped");
}

/// (review) What a loop that takes what programs send does between two.
#[service(name = "held", schema = "service held { n: int }")]
#[derive(Store, Clone, Debug, Default, PartialEq)]
pub struct Held {
    pub n: i64,
}

/// How many updates [`Held`] has sent.
static HELD: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

impl Held {
    async fn run(mut cx: Cx<Self>) -> Result<(), ServiceError> {
        cx.ready();
        for i in 1..=1000 {
            cx.room().await;
            cx.update(|t| t.n = i);
            HELD.store(i, std::sync::atomic::Ordering::SeqCst);
        }
        while cx.recv().await.is_some() {}
        Ok(())
    }
}

/// (review) A service that waits for room sends no more than 64 or so
/// updates ahead of the shell, and all of them in the end.
#[test]
fn a_service_waits_for_the_shell_to_catch_up() {
    let rt = Runtime::new();
    let (s, _woken) = services(&rt);
    let h = s.register::<Held>(&rt);
    h.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    let sent = || HELD.load(std::sync::atomic::Ordering::SeqCst);
    let at = std::time::Instant::now();
    while sent() < 65 && at.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(100));
    let applied = h.cells().n.get_untracked(&rt).unwrap();
    assert_eq!(sent(), applied + 65, "one past 64, then it waits");
    until(&rt, &s, "the rest", || {
        h.cells().n.get_untracked(&rt) == Ok(1000)
    });
    s.shutdown();
}

/// (review) A service told more, faster, than a shell takes.
#[service(name = "flooded", schema = "service flooded { n: int }", thread)]
#[derive(Store, Clone, Debug, Default, PartialEq)]
pub struct Flooded {
    pub n: i64,
}

impl Flooded {
    fn run(mut cx: Cx<Self>) -> Result<(), ServiceError> {
        cx.ready();
        for _ in 0..1500 {
            cx.update(|t| t.n += 1);
        }
        while cx.blocking_recv().is_some() {}
        Ok(())
    }
}

/// (review) A flood of reports is taken a part at a time, the loop woken for
/// the rest: until its end the shell took no input and drew nothing.
#[test]
fn a_flood_of_reports_does_not_hold_the_loop() {
    let rt = Runtime::new();
    let (s, woken) = services(&rt);
    let f = s.register::<Flooded>(&rt);
    // Each report takes the shell a while.
    s.tap(Some(Box::new(|_| {
        std::thread::sleep(Duration::from_millis(2))
    })));
    f.acquire(&rt);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    std::thread::sleep(Duration::from_millis(200));
    let before = *woken.lock().unwrap();
    let at = std::time::Instant::now();
    assert!(s.pump(&rt));
    let held = at.elapsed();
    let n = f.cells().n.get_untracked(&rt).unwrap();
    assert!(n < 1500, "all in one go, {held:?}");
    assert!(*woken.lock().unwrap() > before, "woken for the rest");
    s.tap(None);
    until(&rt, &s, "the rest", || {
        f.cells().n.get_untracked(&rt) == Ok(1500)
    });
    s.shutdown();
}

#[test]
fn errors_from_a_body_end_the_run_and_a_reader_restarts_it() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    // No script: the probe's body fails at once.
    *CMDS.lock().unwrap() = None;
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    let now = std::cell::Cell::new(Duration::ZERO);
    let at = |d: Duration| {
        now.set(now.get() + d);
        rt.tick(now.get());
    };
    probe.acquire(&rt);
    // Ended counts as ready: the first frame does not wait for it.
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    assert!(!probe.running(), "an ended body is not running");
    // Still read: started again after 1 s, then 2 s (backoff).
    assert_eq!(rt.next_deadline(), Some(now.get() + Duration::from_secs(1)));
    // (M6, owner-testing gap 20) A write while it backs off is dropped
    // (it does not restart a failing body early) and the field keeps the
    // service's value; an action is its refusal event with the reason.
    // Neither is the caller's error: a handler never faults on them
    // (spec.md 12).
    let heard = Rc::new(std::cell::RefCell::new(Vec::new()));
    let h = heard.clone();
    probe.dynamic().observe(Box::new(move |_, a| {
        if let strand_services::Applied::Event { args, .. } = a {
            h.borrow_mut().push(args.clone());
        }
    }));
    probe
        .dynamic()
        .write(&rt, 0, &[], Data::Float(0.1))
        .unwrap();
    assert_eq!(probe.cells().level.get_untracked(&rt), Ok(0.0));
    probe
        .dynamic()
        .action(&rt, "bump", None, &[], Default::default())
        .unwrap();
    {
        let heard = heard.borrow();
        assert_eq!(heard.len(), 1, "{heard:?}");
        assert_eq!(heard[0][0], Data::Int(0));
        let why = format!("{:?}", heard[0][1]);
        assert!(why.contains("backoff"), "{why}");
    }
    // (m6-owner-fixes review) A caller outside the program (`strand
    // call`) hears the refusal: only actions no run took are caught.
    let ((), caught) = strand_services::catch_refusals(|| {
        probe
            .dynamic()
            .action(&rt, "bump", None, &[], Default::default())
            .unwrap();
    });
    assert_eq!(caught.len(), 1, "{caught:?}");
    assert!(caught[0].starts_with("`bump`: "), "{caught:?}");
    assert!(caught[0].contains("backoff"), "{caught:?}");
    assert_eq!(heard.borrow().len(), 2, "the program heard it too");
    assert_eq!(probe.starts(), 1, "nothing restarted it early");
    at(Duration::from_secs(1));
    assert_eq!(probe.starts(), 2);
    until(&rt, &s, "the second failure", || {
        rt.next_deadline() == Some(now.get() + Duration::from_secs(2))
    });
    // A run that comes up and says it is ready.
    let sc = script_again();
    at(Duration::from_secs(2));
    assert_eq!(sc.next(), "start visible=true");
    assert_eq!(probe.starts(), 3);
    assert!(probe.running());
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    drop(sc);
    // Its script gone, the body returns Ok: no retry for a clean end.
    until(&rt, &s, "the clean end", || !probe.running());
    assert_eq!(rt.next_deadline(), None);
    probe.release(&rt);
    // A new reader starts an ended service at once.
    let sc = script_again();
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    assert_eq!(probe.starts(), 4);
    // It ends cleanly again and its reader leaves: a write inside the
    // grace starts it again for the write (an ended run is a stopped one).
    drop(sc);
    until(&rt, &s, "the second clean end", || !probe.running());
    probe.release(&rt);
    let sc = script_again();
    probe
        .dynamic()
        .write(&rt, 0, &[], Data::Float(0.5))
        .unwrap();
    assert_eq!(sc.next(), "start visible=true");
    assert_eq!(sc.next(), "visible false");
    assert_eq!(sc.next(), "write level 0.5");
    assert_eq!(probe.starts(), 5);
    // Past the grace it stops; nothing stays scheduled.
    at(STOP_GRACE + Duration::from_millis(1));
    assert!(!probe.running());
    assert_eq!(rt.next_deadline(), None);
    s.shutdown();
}

#[test]
fn keyed_helpers_dedupe_and_diff() {
    let kv = strand_services::keyed_vec_of(vec![ws(1, "a"), ws(1, "dup"), ws(2, "b")]);
    assert_eq!(kv.len(), 2);
    let d = strand_services::keyed_changes(&[ws(1, "a")], &[ws(1, "A")]);
    assert!(matches!(d[0], VecDiff::Update { key: 1, .. }));
    let mut items = vec![ws(1, "a")];
    strand_services::apply_keyed(&mut items, &d);
    assert_eq!(items, vec![ws(1, "A")]);
    let as_data = strand_services::diff_data(&d[0]);
    assert!(matches!(
        as_data,
        VecDiff::Update {
            key: Data::Int(1),
            ..
        }
    ));
}

/// An item of a keyed list written from the language side (`s.volume =
/// 0.5` for `s` in `audio.sinks`): the item changes at once (and the
/// language side's mirror hears of it), the service gets the write with
/// the item's key, its answer settles, and a refusal puts the item back.
#[test]
fn item_writes_reach_the_service_with_the_items_key() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    let dynamic = probe.dynamic();
    assert!(dynamic.item_records().contains(&"Workspace".to_string()));
    let mirrored: Arc<Mutex<Vec<Applied>>> = Arc::default();
    let m = mirrored.clone();
    dynamic.observe(Box::new(move |_, a| m.lock().unwrap().push(a.clone())));
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Update(Box::new(|p| {
        p.all = vec![ws(1, "a"), ws(2, "b")]
    })));
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    mirrored.lock().unwrap().clear();
    let name = |k: i64| probe.cells().all.get_key(&rt, &k).unwrap().unwrap().name;
    let path = [Step::Field("name".into())];
    dynamic
        .write_item(
            &rt,
            "Workspace",
            &ws(2, "b").to_data(),
            &path,
            Data::text("x"),
        )
        .unwrap();
    assert_eq!(name(2), "x", "applied at once");
    assert_eq!(
        mirrored.lock().unwrap().first(),
        Some(&Applied::Keyed {
            field: 3,
            diffs: vec![VecDiff::Update {
                index: 1,
                key: Data::Int(2),
                value: ws(2, "x").to_data(),
            }],
            initial: false,
        })
    );
    assert_eq!(sc.next(), "write item all Int(2).name Text(\"x\")");
    until(&rt, &s, "the answer", || {
        probe.cells().all.pending_item_writes(&rt, &2) == 0
    });
    assert_eq!(name(2), "x");
    // The service refuses an empty name: its answer puts the old one back.
    dynamic
        .write_item(
            &rt,
            "Workspace",
            &ws(2, "x").to_data(),
            &path,
            Data::text(""),
        )
        .unwrap();
    assert_eq!(name(2), "");
    assert_eq!(sc.next(), "write item all Int(2).name Text(\"\")");
    until(&rt, &s, "the refusal", || name(2) == "x");
    // An outside rename applies.
    sc.cmd(Cmd::Update(Box::new(|p| p.all[1].name = "y".into())));
    until(&rt, &s, "the outside rename", || name(2) == "y");
    // An item the lists do not hold, or a record they do not hand out.
    assert!(
        dynamic
            .write_item(
                &rt,
                "Workspace",
                &ws(9, "z").to_data(),
                &path,
                Data::text("q")
            )
            .is_err()
    );
    assert!(
        dynamic
            .write_item(&rt, "Window", &ws(1, "a").to_data(), &path, Data::text("q"))
            .is_err()
    );
    s.shutdown();
}

/// A write whose run fails handling it is never answered: the cell
/// forgets it, so the next run's boot read and a later outside value
/// equal to the lost write both apply (a brightness key after a failed
/// slider write).
#[test]
fn a_write_lost_with_its_run_does_not_swallow_later_reports() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    let dynamic = probe.dynamic();
    let now = std::cell::Cell::new(Duration::ZERO);
    let at = |d: Duration| {
        now.set(now.get() + d);
        rt.tick(now.get());
    };
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    dynamic.write(&rt, 0, &[], Data::Float(13.0)).unwrap();
    assert_eq!(sc.next(), "write failed");
    until(&rt, &s, "the failed run", || !probe.running());
    assert_eq!(probe.cells().level.pending_writes(&rt), 0, "forgotten");
    // The retry boots reading 0.3.
    let sc = script_again();
    at(Duration::from_secs(1));
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Update(Box::new(|p| p.level = 0.3)));
    sc.cmd(Cmd::Ready);
    until(&rt, &s, "the boot read", || {
        probe.cells().level.get_untracked(&rt) == Ok(0.3)
    });
    // The system then moves to the lost write's value on its own.
    sc.cmd(Cmd::Update(Box::new(|p| p.level = 13.0)));
    until(&rt, &s, "the outside value", || {
        probe.cells().level.get_untracked(&rt) == Ok(13.0)
    });
    s.shutdown();
}

/// A write the rate guard held commits when the run it was meant for has
/// ended: a run is started for it, as for a write to a stopped service.
#[test]
fn a_held_write_committing_after_its_run_ended_starts_one() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    let dynamic = probe.dynamic();
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    // A handler writing the level 40 times in 200 ms: throttled after 30,
    // the latest held.
    let events = rt.events::<f64>();
    let d = dynamic.clone();
    events
        .on(&rt, move |rt, v| d.write(rt, 4, &[], Data::Float(*v)))
        .unwrap();
    let mut t = Duration::ZERO;
    for v in 1..=40 {
        events.emit(&rt, f64::from(v)).unwrap();
        t += Duration::from_millis(5);
        rt.tick(t);
    }
    assert_ne!(
        probe.cells().gain.get_untracked(&rt),
        Ok(40.0),
        "the last write is held"
    );
    // The run ends (cleanly) before the held write commits.
    drop(sc);
    until(&rt, &s, "the clean end", || !probe.running());
    let sc = script_again();
    rt.tick(t + Duration::from_secs(1));
    assert_eq!(probe.cells().gain.get_untracked(&rt), Ok(40.0));
    assert_eq!(sc.next(), "start visible=true");
    assert_eq!(sc.next(), "write gain 40");
    until(&rt, &s, "the answer", || {
        probe.cells().gain.pending_writes(&rt) == 0
    });
    s.shutdown();
}

/// What ends a `gated` run: the run fails when it is sent (or dropped).
static GATED: Mutex<Option<tokio::sync::oneshot::Receiver<()>>> = Mutex::new(None);

/// A service with `available`: up and answering until the test ends its
/// run with an error (a hung daemon, the bus connection gone).
#[service(name = "gated", schema = "service gated { available: bool\n n: int }")]
#[derive(Store, Clone, Debug, Default, PartialEq)]
pub struct Gated {
    pub available: bool,
    pub n: i64,
}

impl Gated {
    async fn run(mut cx: Cx<Self>) -> Result<(), ServiceError> {
        cx.update(|s| {
            s.available = true;
            s.n = 7;
        });
        cx.ready();
        let rx = GATED.lock().unwrap().take();
        if let Some(rx) = rx {
            let _ = rx.await;
        }
        Err("the bus connection ended".into())
    }
}

/// (m6-owner-fixes review, gap 20) A run that said `available: true` and
/// then fails backs off reading `available` false, as it answers nothing
/// meanwhile (spec.md 12); its other fields keep their last values, and
/// a run that comes up says true again.
#[test]
fn a_failed_run_is_not_available_while_it_backs_off() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (end, rx) = tokio::sync::oneshot::channel();
    *GATED.lock().unwrap() = Some(rx);
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let gated = s.register::<Gated>(&rt);
    gated.acquire(&rt);
    until(&rt, &s, "the run answers", || {
        gated.cells().available.get_untracked(&rt) == Ok(true)
    });
    let _ = end.send(());
    until(&rt, &s, "the run fails", || !gated.running());
    assert_eq!(gated.cells().available.get_untracked(&rt), Ok(false));
    assert_eq!(gated.cells().n.get_untracked(&rt), Ok(7), "kept");
    // The retry (no gate: it says true, then fails again).
    let next = rt.next_deadline().expect("a retry");
    rt.tick(next);
    until(&rt, &s, "the retry answers", || gated.starts() == 2);
    until(&rt, &s, "and fails", || {
        !gated.running() && gated.cells().available.get_untracked(&rt) == Ok(false)
    });
    s.shutdown();
}

/// What lets a `deaf` run's connect fail.
static DEAF: Mutex<Option<tokio::sync::oneshot::Receiver<()>>> = Mutex::new(None);

/// A service whose body is still connecting (a system bus that does not
/// answer) and fails before it reads a message.
#[service(
    name = "deaf",
    schema = "service deaf { n: int }",
    action = OtherAction,
    refused = deaf_refused
)]
#[derive(Store, Clone, Debug, Default, PartialEq)]
pub struct Deaf {
    pub n: i64,
    /// An action failed, with why.
    pub failed: Event<String>,
}

fn deaf_refused(_action: &OtherAction, error: &str) -> Option<DeafEvent> {
    Some(DeafEvent::Failed(error.to_string()))
}

impl Deaf {
    async fn run(cx: Cx<Self>) -> Result<(), ServiceError> {
        let rx = DEAF.lock().unwrap().take();
        if let Some(rx) = rx {
            let _ = rx.await;
        }
        drop(cx);
        Err("the system bus did not answer".into())
    }
}

/// (m6-owner-fixes review, gap 20) An action sent to a run that is up
/// but fails before reading it (still connecting to a bus that does not
/// answer) is refused as the run ends, its failure event heard, not lost
/// with the run's channel.
#[test]
fn an_action_a_failing_run_never_read_is_refused() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (fail, rx) = tokio::sync::oneshot::channel();
    *DEAF.lock().unwrap() = Some(rx);
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let deaf = s.register::<Deaf>(&rt);
    let heard = Rc::new(std::cell::RefCell::new(Vec::new()));
    let h = heard.clone();
    deaf.dynamic().observe(Box::new(move |_, a| {
        if let strand_services::Applied::Event { args, .. } = a {
            h.borrow_mut().push(args.clone());
        }
    }));
    deaf.acquire(&rt);
    assert!(deaf.running());
    // Taken by the run: nothing refused yet.
    let ((), caught) = strand_services::catch_refusals(|| {
        deaf.dynamic()
            .action(&rt, "pause", None, &[], Default::default())
            .unwrap();
    });
    assert!(caught.is_empty(), "{caught:?}");
    assert!(heard.borrow().is_empty());
    let _ = fail.send(());
    until(&rt, &s, "the run fails", || !deaf.running());
    let heard = heard.borrow();
    assert_eq!(heard.len(), 1, "{heard:?}");
    let why = format!("{:?}", heard[0][0]);
    assert!(why.contains("did not answer"), "{why}");
    drop(heard);
    s.shutdown();
}

/// A service that says it is ready and fails at once.
#[service(name = "flaky", schema = "service flaky { n: int }")]
#[derive(Store, Clone, Debug, Default, PartialEq)]
pub struct Flaky {
    pub n: i64,
}

impl Flaky {
    async fn run(mut cx: Cx<Self>) -> Result<(), ServiceError> {
        cx.ready();
        Err("the daemon is gone".into())
    }
}

/// The diagnostics said since the last call, after pumping until there
/// are some.
fn said(rt: &Runtime, s: &Services, what: &str) -> Vec<strand_services::ServiceDiagnostic> {
    let seen = std::cell::RefCell::new(Vec::new());
    until(rt, s, what, || {
        seen.borrow_mut().extend(s.take_diagnostics());
        !seen.borrow().is_empty()
    });
    seen.into_inner()
}

/// (build-ready review) A failure the live run raised with
/// [`Cx::failing`] stays open until something says it no longer holds,
/// and a restart (a reload changed the declaration) or a stop for good
/// (a reload removed it) is that: each resolves it, and the same
/// failure from the next run is reported again. A one-off warning
/// ([`Cx::warn`]) is never open, so nothing resolves it.
#[test]
fn a_restart_or_a_stop_resolves_a_live_runs_failure() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Ready);
    sc.cmd(Cmd::Failing("the feed failed".into()));
    let d = said(&rt, &s, "the failure");
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(d[0].standing && !d[0].resolved && !d[0].notice, "{d:?}");
    sc.cmd(Cmd::Warn("a copied image was not kept".into()));
    let d = said(&rt, &s, "the one-off warning");
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(!d[0].standing && !d[0].resolved, "{d:?}");
    // Its repeat is dropped; the standing failure's repeat too, though
    // the one-off came between.
    sc.cmd(Cmd::Warn("a copied image was not kept".into()));
    sc.cmd(Cmd::Failing("the feed failed".into()));
    sc.cmd(Cmd::Warn("the last one".into()));
    let d = said(&rt, &s, "the last warning");
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].message, "the last one", "{d:?}");
    // The declaration changed: a new run, and the old run's failure goes.
    let sc = script_again();
    probe.restart(&rt);
    assert_eq!(sc.next(), "start visible=true");
    let d = said(&rt, &s, "the failure resolved by the restart");
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(d[0].resolved && d[0].message == "the feed failed", "{d:?}");
    sc.cmd(Cmd::Ready);
    sc.cmd(Cmd::Failing("the feed failed".into()));
    let d = said(&rt, &s, "the same failure from the new run");
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(!d[0].resolved && d[0].message == "the feed failed", "{d:?}");
    // The declaration removed: it goes too.
    probe.stop_now(&rt);
    let d = said(&rt, &s, "the failure resolved by the stop");
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(d[0].resolved && d[0].message == "the feed failed", "{d:?}");
    s.shutdown();
    assert!(s.take_diagnostics().is_empty(), "resolved once");
}

/// (build-ready review) A run's end failure is resolved once a later run
/// has stayed up [`RETRY_MAX`], not when it says it is ready: a run that
/// fails right after its first read would otherwise resolve and report
/// it again on every retry.
#[test]
fn an_earlier_runs_failure_is_resolved_once_a_later_run_stays_up() {
    let (first, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    let now = std::cell::Cell::new(Duration::ZERO);
    let at = |d: Duration| {
        now.set(now.get() + d);
        rt.tick(now.get());
    };
    probe.acquire(&rt);
    assert_eq!(first.next(), "start visible=true");
    first.cmd(Cmd::Fail("the daemon is gone".into()));
    let d = said(&rt, &s, "the failed run");
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(!d[0].resolved && d[0].standing, "{d:?}");
    until(&rt, &s, "the retry armed", || {
        !probe.running() && rt.next_deadline().is_some()
    });
    let sc = script_again();
    at(Duration::from_secs(1));
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Ready);
    until(&rt, &s, "the new run ready", || probe.ready(&rt));
    assert!(
        s.take_diagnostics().is_empty(),
        "resolved as it said it is ready"
    );
    // Up for RETRY_MAX (30 s) since it started: resolved.
    at(Duration::from_secs(29));
    s.pump(&rt);
    assert!(
        s.take_diagnostics().is_empty(),
        "resolved before it stayed up"
    );
    at(Duration::from_secs(1));
    let d = said(&rt, &s, "the failure resolved");
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(
        d[0].resolved && d[0].message == "the daemon is gone",
        "{d:?}"
    );
    s.shutdown();
}

/// (build-ready review) A body that fails right after saying it is
/// ready is reported once over its retries: no retry resolves it.
#[test]
fn a_body_failing_right_after_ready_is_reported_once() {
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let flaky = s.register::<Flaky>(&rt);
    let now = std::cell::Cell::new(Duration::ZERO);
    flaky.acquire(&rt);
    let mut seen = Vec::new();
    for _ in 0..30 {
        until(&rt, &s, "the failed run", || {
            !flaky.running() && rt.next_deadline().is_some()
        });
        seen.extend(s.take_diagnostics());
        now.set(now.get() + Duration::from_secs(1));
        rt.tick(now.get());
    }
    s.shutdown();
    seen.extend(s.take_diagnostics());
    assert!(flaky.starts() >= 5, "{} starts", flaky.starts());
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(!seen[0].resolved, "{seen:?}");
}

/// A body that fails right after saying it is ready keeps backing off
/// (1, 2, 4, 8, 16 s): about six starts in 30 s, not one a second. Only
/// a run that stayed up resets the backoff.
/// A failed run's notice (another notification server, say) is taken
/// away once nobody reads the service any more: it stops after the
/// grace, and a resolved diagnostic follows.
#[test]
fn a_notice_is_resolved_when_its_service_stops_for_lack_of_readers() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    let now = std::cell::Cell::new(Duration::ZERO);
    let at = |d: Duration| {
        now.set(now.get() + d);
        rt.tick(now.get());
    };
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Notice("another server owns the name".into()));
    sc.cmd(Cmd::Ready);
    sc.cmd(Cmd::Fail("another server owns the name".into()));
    until(&rt, &s, "the failed run", || !probe.running());
    let d = s.take_diagnostics();
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(d[0].notice && !d[0].resolved, "{d:?}");
    // Its reader leaves (a live reload took the toasts away): past the
    // grace the service stops, and the notice no longer holds.
    probe.release(&rt);
    at(STOP_GRACE + Duration::from_millis(1));
    until(&rt, &s, "the resolved notice", || {
        let d = s.take_diagnostics();
        assert!(d.iter().all(|d| d.resolved), "{d:?}");
        !d.is_empty()
    });
    assert!(!probe.running());
    assert_eq!(rt.next_deadline(), None);
    s.shutdown();
    assert!(s.take_diagnostics().is_empty(), "resolved once");
}

/// A run that waits out what its notice names (the other server's
/// name to come free) and goes on resolves it itself: the host takes it
/// away at once, with no restart.
#[test]
fn a_live_run_resolves_its_own_notice() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Notice("another server owns the name".into()));
    sc.cmd(Cmd::Ready);
    until(&rt, &s, "the notice", || {
        let d = s.take_diagnostics();
        assert!(d.iter().all(|d| d.notice && !d.resolved), "{d:?}");
        !d.is_empty()
    });
    sc.cmd(Cmd::Resolve);
    until(&rt, &s, "the resolved notice", || {
        let d = s.take_diagnostics();
        assert!(d.iter().all(|d| d.resolved), "{d:?}");
        !d.is_empty()
    });
    assert!(probe.running());
    assert_eq!(probe.starts(), 1, "no restart");
    // The same notice raised again is reported again.
    sc.cmd(Cmd::Notice("another server owns the name".into()));
    until(&rt, &s, "the notice again", || {
        let d = s.take_diagnostics();
        assert!(d.iter().all(|d| !d.resolved), "{d:?}");
        !d.is_empty()
    });
    s.shutdown();
}

#[test]
fn a_body_failing_right_after_ready_backs_off() {
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let flaky = s.register::<Flaky>(&rt);
    let now = std::cell::Cell::new(Duration::ZERO);
    flaky.acquire(&rt);
    for _ in 0..30 {
        until(&rt, &s, "the failed run", || {
            !flaky.running() && rt.next_deadline().is_some()
        });
        now.set(now.get() + Duration::from_secs(1));
        rt.tick(now.get());
    }
    let starts = flaky.starts();
    assert!((5..=6).contains(&starts), "{starts} starts in 30 s");
    s.shutdown();
}

/// (M5, S-platform) An action held for its xdg-activation token whose
/// run is stopped meanwhile (a reload's `stop_now`, or a run that ended)
/// is not lost: it goes to the run that is up when its token comes,
/// started for it, and the invocation's later action still follows it.
#[test]
fn an_action_held_for_its_token_reaches_the_run_up_when_it_goes() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let (answers_tx, answers) = std::sync::mpsc::channel();
    let answers_tx = Mutex::new(answers_tx);
    s.set_token_source(Some(Arc::new(move |_, _| {
        let (answer, fut) = strand_services::activation::token_reply();
        answers_tx.lock().unwrap().send(answer).unwrap();
        fut
    })));
    let probe = s.register::<Probe>(&rt);
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    let ctx = strand_core::ActionCtx {
        input: Some(strand_core::InputCtx {
            surface: 1,
            serial: 2,
        }),
        invocation: 31,
    };
    probe.act_with(&rt, ProbeAction::Bump, ctx, true).unwrap();
    probe
        .act_with(&rt, ProbeAction::Rename("x".into(), 1), ctx, false)
        .unwrap();
    let answer = answers.recv_timeout(Duration::from_secs(5)).unwrap();
    // The run is stopped while both wait for the token.
    probe.stop_now(&rt);
    let sc2 = script_again();
    answer.send(Some("tok".into()));
    until(&rt, &s, "a new run", || probe.starts() == 2);
    assert_eq!(sc2.next(), "start visible=true");
    assert_eq!(sc2.next(), "action Bump");
    assert_eq!(
        sc2.next(),
        format!("action {:?}", ProbeAction::Rename("x".into(), 1))
    );
    s.shutdown();
}

/// (M5, S-platform) The invocation's later action, submitted after the
/// run it would have gone to was stopped (so it was handed the new run),
/// still follows the held one: it does not overtake it while the held
/// one goes back through the logic thread.
#[test]
fn a_later_action_on_a_new_run_does_not_overtake_a_held_one() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let (answers_tx, answers) = std::sync::mpsc::channel();
    let answers_tx = Mutex::new(answers_tx);
    s.set_token_source(Some(Arc::new(move |_, _| {
        let (answer, fut) = strand_services::activation::token_reply();
        answers_tx.lock().unwrap().send(answer).unwrap();
        fut
    })));
    let probe = s.register::<Probe>(&rt);
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    let ctx = strand_core::ActionCtx {
        input: Some(strand_core::InputCtx {
            surface: 1,
            serial: 2,
        }),
        invocation: 32,
    };
    probe.act_with(&rt, ProbeAction::Bump, ctx, true).unwrap();
    let answer = answers.recv_timeout(Duration::from_secs(5)).unwrap();
    // The run is stopped while the first waits for its token; the
    // handler goes on (after an `await`) and its next action starts a
    // new run.
    probe.stop_now(&rt);
    let sc2 = script_again();
    probe
        .act_with(&rt, ProbeAction::Rename("x".into(), 1), ctx, false)
        .unwrap();
    assert_eq!(probe.starts(), 2);
    assert_eq!(sc2.next(), "start visible=true");
    answer.send(Some("tok".into()));
    until(&rt, &s, "both actions", || {
        sc2.seen
            .recv_timeout(Duration::ZERO)
            .is_ok_and(|l| match l.as_str() {
                // The old run's body going away.
                "stopped" => false,
                l => {
                    assert_eq!(l, "action Bump", "the later action overtook");
                    true
                }
            })
    });
    assert_eq!(
        sc2.next(),
        format!("action {:?}", ProbeAction::Rename("x".into(), 1))
    );
    s.shutdown();
}

/// (M5, S-platform) A plain action (no token wait) sent to a run whose
/// body has ended, before its `Ended` is pumped, is the caller's error,
/// not an `Ok` that a retry backoff then drops.
#[test]
fn a_plain_action_to_an_ended_body_is_refused_not_lost() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    sc.cmd(Cmd::Fail("gone".into()));
    // Not pumped: the run is still in place, its body gone.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if probe.act(&rt, ProbeAction::Bump).is_err() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "an action to an ended body was never refused"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    s.shutdown();
}

#[derive(Call, Debug, PartialEq)]
pub enum OtherAction {
    Pause,
}

/// A second service whose actions land in the probe's log ("other …"),
/// for an invocation's line across services.
#[service(name = "other", schema = "service other { n: int }", action = OtherAction)]
#[derive(Store, Clone, Debug, Default, PartialEq)]
pub struct Other {
    pub n: i64,
}

impl Other {
    async fn run(mut cx: Cx<Self>) -> Result<(), ServiceError> {
        cx.ready();
        while let Some(m) = cx.recv().await {
            if let Msg::Action(a) = m {
                log(format!("other {a:?}"));
            }
        }
        Ok(())
    }
}

/// A token source whose answers the test sends, one per ask.
fn token_source(
    s: &Services,
) -> std::sync::mpsc::Receiver<strand_services::activation::TokenAnswer> {
    let (answers_tx, answers) = std::sync::mpsc::channel();
    let answers_tx = Mutex::new(answers_tx);
    s.set_token_source(Some(Arc::new(move |_, _| {
        let (answer, fut) = strand_services::activation::token_reply();
        answers_tx.lock().unwrap().send(answer).unwrap();
        fut
    })));
    answers
}

/// Waits `for_` on `sc`'s log, not pumping, and returns what came.
fn seen_within(sc: &Script, for_: Duration) -> Vec<String> {
    let deadline = std::time::Instant::now() + for_;
    let mut seen = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match sc.seen.recv_timeout(left) {
            Ok(l) => seen.push(l),
            Err(_) => return seen,
        }
    }
}

/// Pumps until `sc`'s log has shown every line of `want` (in any order:
/// two bodies on the shared runtime), skipping the old run's "stopped".
fn until_seen(rt: &Runtime, s: &Services, sc: &Script, mut want: Vec<String>) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !want.is_empty() {
        s.pump(rt);
        rt.flush();
        while let Ok(l) = sc.seen.try_recv() {
            if l != "stopped" {
                let at = want.iter().position(|w| *w == l);
                assert!(at.is_some(), "unexpected: {l} (left: {want:?})");
                want.retain(|w| *w != l);
            }
        }
        assert!(std::time::Instant::now() < deadline, "never: {want:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// (M5, S-platform, review round 3) A held action whose run is stopped
/// during its token wait is handed back to the logic thread; the
/// invocation's next action, queued behind it but for another service
/// whose run is up, joins it there instead of going to that run at once:
/// `n.invoke("default"); mpris.pause()` across a reload's stop never
/// pauses before the invoke goes.
#[test]
fn a_held_action_handed_back_keeps_another_services_action_behind_it() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let answers = token_source(&s);
    let probe = s.register::<Probe>(&rt);
    let other = s.register::<Other>(&rt);
    probe.acquire(&rt);
    other.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    let ctx = strand_core::ActionCtx {
        input: Some(strand_core::InputCtx {
            surface: 1,
            serial: 2,
        }),
        invocation: 60,
    };
    probe.act_with(&rt, ProbeAction::Bump, ctx, true).unwrap();
    other.act_with(&rt, OtherAction::Pause, ctx, false).unwrap();
    let answer = answers.recv_timeout(Duration::from_secs(5)).unwrap();
    // The probe's run is stopped while both wait for the token.
    probe.stop_now(&rt);
    let sc2 = script_again();
    answer.send(Some("tok".into()));
    // Not pumped: the invoke is handed back, so the pause waits too.
    let early = seen_within(&sc2, Duration::from_millis(300));
    assert!(
        !early.iter().any(|l| l.starts_with("other")),
        "the other service's action overtook the held one: {early:?}"
    );
    until_seen(
        &rt,
        &s,
        &sc2,
        vec![
            "start visible=true".into(),
            "action Bump".into(),
            format!("other {:?}", OtherAction::Pause),
        ],
    );
    s.shutdown();
}

/// (M5, S-platform, review round 3) An action sent at once (no token
/// wait) while a held action is handed back and not yet sent on joins it
/// at the back instead of going to its run first: the window between
/// `act_with`'s own redelivery and its send, where the shared runtime may
/// hand a held action back, cannot let it overtake. Here the handed-back
/// action cannot go on yet (its body ended and its `Ended` is not
/// pumped), which holds that window open.
#[test]
fn an_action_sent_at_once_waits_behind_a_handed_back_one() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, woken) = services(&rt);
    let answers = token_source(&s);
    let probe = s.register::<Probe>(&rt);
    let other = s.register::<Other>(&rt);
    probe.acquire(&rt);
    other.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    let ctx = strand_core::ActionCtx {
        input: Some(strand_core::InputCtx {
            surface: 1,
            serial: 2,
        }),
        invocation: 61,
    };
    probe.act_with(&rt, ProbeAction::Bump, ctx, true).unwrap();
    let answer = answers.recv_timeout(Duration::from_secs(5)).unwrap();
    // The probe's body ends while the invoke waits (not pumped: its run
    // stays in place, unable to take anything).
    let before = *woken.lock().unwrap();
    sc.cmd(Cmd::Fail("gone".into()));
    let wait_woken = |past: u32| {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while *woken.lock().unwrap() <= past {
            assert!(std::time::Instant::now() < deadline, "never woken");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait_woken(before);
    // The token comes: the invoke finds no body and is handed back.
    std::thread::sleep(Duration::from_millis(50));
    let before = *woken.lock().unwrap();
    answer.send(Some("tok".into()));
    wait_woken(before);
    // Sent at once, it joins the handed-back invoke instead of going.
    other.act(&rt, OtherAction::Pause).unwrap();
    let early = seen_within(&sc, Duration::from_millis(300));
    assert!(
        !early.iter().any(|l| l.starts_with("other")),
        "an action sent at once overtook a handed-back one: {early:?}"
    );
    // The next pump: the probe's body waits out its backoff, so the
    // invoke is dropped with a warning (as `act` refuses), and the pause
    // follows it.
    until_seen(
        &rt,
        &s,
        &sc,
        vec![format!("other {:?}", OtherAction::Pause)],
    );
    s.shutdown();
}

/// (report) What the tap heard, as plain values.
#[derive(Debug, PartialEq)]
enum Heard {
    Field(&'static str, Data, Data, bool),
    Keyed(&'static str, usize, Vec<Data>, bool),
    Event(&'static str, Vec<Data>),
    /// (services) A local write's change: a field's old and new value,
    /// or a keyed field's diffs and the items they replaced.
    WroteField(&'static str, Data, Data),
    WroteKeyed(&'static str, Vec<VecDiff<Data, Data>>, Vec<Data>),
}

fn tap_into(s: &Services) -> Rc<std::cell::RefCell<Vec<(String, Heard)>>> {
    let heard: Rc<std::cell::RefCell<Vec<(String, Heard)>>> = Rc::default();
    let h = heard.clone();
    s.tap(Some(Box::new(move |e: &strand_services::TapEvent<'_>| {
        use strand_services::Change;
        let what = match &e.change {
            Change::Field {
                field,
                old,
                new,
                local: true,
                ..
            } => Heard::WroteField(field, (*old).clone(), (*new).clone()),
            Change::Field {
                field,
                old,
                new,
                initial,
                local: false,
            } => Heard::Field(field, (*old).clone(), (*new).clone(), *initial),
            Change::Keyed {
                field,
                diffs,
                removed,
                local: true,
                ..
            } => Heard::WroteKeyed(field, diffs.to_vec(), removed.to_vec()),
            Change::Keyed {
                field,
                diffs,
                removed,
                initial,
                local: false,
            } => Heard::Keyed(field, diffs.len(), removed.to_vec(), *initial),
            Change::Event { event, args } => Heard::Event(event, args.to_vec()),
        };
        h.borrow_mut().push((e.service.to_string(), what));
    })));
    heard
}

/// (report) The tap hears every patch the pump applies that changed
/// something: a plain field with the value it replaced (a boot value
/// marked initial), a keyed field's diffs with the items they removed
/// or replaced, and events with their arguments; a report equal to what
/// the field holds changes nothing and is not told.
#[test]
fn the_tap_sees_every_applied_patch_with_its_old_value() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    let heard = tap_into(&s);
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Update(Box::new(|p| {
        p.level = 0.25;
        p.all = vec![ws(1, "a"), ws(2, "b")];
    })));
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    sc.cmd(Cmd::Update(Box::new(|p| {
        p.level = 0.5;
        p.all = vec![ws(2, "B"), ws(3, "c")];
    })));
    sc.cmd(Cmd::Update(Box::new(|p| p.level = 0.5)));
    sc.cmd(Cmd::Emit(ProbeEvent::Pair((7, "x".into()))));
    until(&rt, &s, "the event", || heard.borrow().len() >= 5);
    let p = |h: Heard| ("probe".to_string(), h);
    assert_eq!(
        *heard.borrow(),
        [
            p(Heard::Field(
                "level",
                Data::Float(0.0),
                Data::Float(0.25),
                true
            )),
            p(Heard::Keyed("all", 2, vec![], true)),
            p(Heard::Field(
                "level",
                Data::Float(0.25),
                Data::Float(0.5),
                false
            )),
            // `a` removed, `b` replaced by `B`, in the order they went.
            p(Heard::Keyed(
                "all",
                3,
                vec![ws(1, "a").to_data(), ws(2, "b").to_data()],
                false
            )),
            p(Heard::Event("pair", vec![Data::Int(7), Data::text("x")])),
        ],
        "the second `level = 0.5` changed nothing"
    );
    // The snapshot holds every field by name, keyed lists as their items.
    let snap = s.snapshot(&rt);
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].name, "probe");
    assert!(snap[0].running);
    let field = |n: &str| {
        snap[0]
            .fields
            .iter()
            .find(|(f, _)| *f == n)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(field("level"), Some(Data::Float(0.5)));
    assert_eq!(
        field("all"),
        Some(Data::List(vec![ws(2, "B").to_data(), ws(3, "c").to_data()]))
    );
    assert_eq!(field("received"), None, "events are no fields");
    s.shutdown();
}

/// (report) The echo of a local write is no patch: the write changed
/// the field already, its echo changes nothing and is never told; the
/// write's own answer, when it differs (a clamp), is a change.
/// (services) The write itself is told as it lands, as the change it
/// made (`local`), so a recording holds the value it replaced.
#[test]
fn an_echo_of_a_local_write_is_not_tapped() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    let dynamic = probe.dynamic();
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    let heard = tap_into(&s);
    dynamic.write(&rt, 4, &[], Data::Float(2.0)).unwrap();
    assert_eq!(sc.next(), "write gain 2");
    until(&rt, &s, "the gain's answer", || {
        probe.cells().gain.pending_writes(&rt) == 0
    });
    let p = |h: Heard| ("probe".to_string(), h);
    assert_eq!(
        *heard.borrow(),
        [p(Heard::WroteField(
            "gain",
            Data::Float(0.0),
            Data::Float(2.0)
        ))],
        "the write, not its echo"
    );
    dynamic.write(&rt, 0, &[], Data::Float(1.5)).unwrap();
    assert_eq!(sc.next(), "write level 1.5");
    until(&rt, &s, "the clamped level", || {
        probe.cells().level.get_untracked(&rt) == Ok(1.0)
    });
    assert_eq!(
        heard.borrow()[1..],
        [
            p(Heard::WroteField(
                "level",
                Data::Float(0.0),
                Data::Float(1.5)
            )),
            p(Heard::Field(
                "level",
                Data::Float(1.5),
                Data::Float(1.0),
                false
            )),
        ]
    );
    s.shutdown();
}

/// (services) A local write of an item of a keyed list (`s.volume =
/// 0.5` for `s` in `audio.sinks`) is told as the update it made at the
/// item's index, with the item it replaced; its echo never.
#[test]
fn a_local_item_write_is_tapped_with_the_item_it_replaced() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    let dynamic = probe.dynamic();
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Update(Box::new(|p| {
        p.all = vec![ws(1, "a"), ws(2, "b")]
    })));
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    let heard = tap_into(&s);
    let path = [Step::Field("name".into())];
    dynamic
        .write_item(
            &rt,
            "Workspace",
            &ws(2, "b").to_data(),
            &path,
            Data::text("x"),
        )
        .unwrap();
    assert_eq!(sc.next(), "write item all Int(2).name Text(\"x\")");
    until(&rt, &s, "the answer", || {
        probe.cells().all.pending_item_writes(&rt, &2) == 0
    });
    assert_eq!(
        *heard.borrow(),
        [(
            "probe".to_string(),
            Heard::WroteKeyed(
                "all",
                vec![VecDiff::Update {
                    index: 1,
                    key: Data::Int(2),
                    value: ws(2, "x").to_data(),
                }],
                vec![ws(2, "b").to_data()],
            )
        )]
    );
    s.shutdown();
}

/// (report) Without a tap the pump reads nothing a patch replaces; with
/// one it reads one value per field patch, and taking it away stops the
/// reads.
#[test]
fn no_tap_costs_no_read() {
    let (sc, _guard) = script();
    let rt = Runtime::new();
    let (s, _) = services(&rt);
    let probe = s.register::<Probe>(&rt);
    probe.acquire(&rt);
    assert_eq!(sc.next(), "start visible=true");
    sc.cmd(Cmd::Ready);
    assert!(s.wait_ready(&rt, Duration::from_secs(10)));
    for v in [0.1, 0.2] {
        sc.cmd(Cmd::Update(Box::new(move |p| p.level = v)));
    }
    until(&rt, &s, "the level", || {
        probe.cells().level.get_untracked(&rt) == Ok(0.2)
    });
    assert_eq!(s.tap_reads(), 0);
    let heard = tap_into(&s);
    sc.cmd(Cmd::Update(Box::new(|p| p.level = 0.3)));
    until(&rt, &s, "the tapped level", || heard.borrow().len() == 1);
    assert_eq!(s.tap_reads(), 1);
    s.tap(None);
    sc.cmd(Cmd::Update(Box::new(|p| p.level = 0.4)));
    until(&rt, &s, "the untapped level", || {
        probe.cells().level.get_untracked(&rt) == Ok(0.4)
    });
    assert_eq!(s.tap_reads(), 1);
    assert_eq!(heard.borrow().len(), 1);
    s.shutdown();
}
