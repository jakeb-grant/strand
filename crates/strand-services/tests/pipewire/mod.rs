//! A private PipeWire for the audio tests: its own runtime directory and
//! session bus (`dbus-daemon`), `pipewire` with two null sinks and a null
//! source from a config of its own, and WirePlumber (which creates the
//! `default` metadata and applies `default.configured.*`). Driven with
//! `wpctl`, `pw-cli`, `pw-metadata` and `pw-play`, as a user would. Never
//! the machine's own daemon or buses. A bare daemon (no devices of its
//! own, as on hardware, where the session manager creates them) is
//! [`PipeWire::start_bare_daemon`] plus [`PipeWire::create_devices`].
#![allow(dead_code)]

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use strand_services::audio::AudioConfig;

/// The daemon's config: no hardware, a dummy driver, and three devices.
const CONFIG: &str = r#"
context.properties = {
    core.daemon = true
    core.name   = pipewire-0
    default.clock.rate = 48000
    default.clock.quantum = 1024
}
context.spa-libs = {
    audio.convert.* = audioconvert/libspa-audioconvert
    support.*       = support/libspa-support
}
context.modules = [
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-profiler }
    { name = libpipewire-module-metadata }
    { name = libpipewire-module-spa-node-factory }
    { name = libpipewire-module-spa-device-factory }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-client-device }
    { name = libpipewire-module-access }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-link-factory }
    { name = libpipewire-module-session-manager }
]
context.objects = [
    { factory = spa-node-factory
        args = {
            factory.name    = support.node.driver
            node.name       = Dummy-Driver
            node.group      = pipewire.dummy
            priority.driver = 20000
        }
    }
    { factory = adapter
        args = {
            factory.name     = support.null-audio-sink
            node.name        = "strand-sink-a"
            node.description = "Strand Sink A"
            media.class      = "Audio/Sink"
            audio.position   = [ FL FR ]
            priority.session = 2000
        }
    }
    { factory = adapter
        args = {
            factory.name     = support.null-audio-sink
            node.name        = "strand-sink-b"
            node.description = "Strand Sink B"
            media.class      = "Audio/Sink"
            audio.position   = [ FL FR ]
            priority.session = 1000
        }
    }
    { factory = adapter
        args = {
            factory.name     = support.null-audio-sink
            node.name        = "strand-source"
            node.description = "Strand Source"
            media.class      = "Audio/Source/Virtual"
            audio.channels   = 1
            audio.position   = [ MONO ]
            # Above the sinks' monitors, which WirePlumber also ranks as
            # sources.
            priority.session = 3000
        }
    }
]
"#;

/// The bare daemon's config: the dummy driver only. Devices come from
/// [`PipeWire::create_devices`], as a session manager creates them.
fn bare_config() -> String {
    let start = CONFIG
        .find("    { factory = adapter")
        .expect("the first device");
    let end = CONFIG.rfind(']').expect("the end of context.objects");
    format!("{}{}", &CONFIG[..start], &CONFIG[end..])
}

/// The devices of [`CONFIG`], as `pw-cli create-node` arguments.
const DEVICES: [&str; 3] = [
    "{ factory.name=support.null-audio-sink node.name=strand-source \
     node.description=\"Strand Source\" media.class=Audio/Source/Virtual \
     audio.channels=1 audio.position=[MONO] priority.session=3000 object.linger=true }",
    "{ factory.name=support.null-audio-sink node.name=strand-sink-a \
     node.description=\"Strand Sink A\" media.class=Audio/Sink \
     audio.position=[FL FR] priority.session=2000 object.linger=true }",
    "{ factory.name=support.null-audio-sink node.name=strand-sink-b \
     node.description=\"Strand Sink B\" media.class=Audio/Sink \
     audio.position=[FL FR] priority.session=1000 object.linger=true }",
];

/// Each thread of `pid`, from `/proc`: its id, name and state, the system
/// call it is in with its arguments, and the file a first argument that
/// is a descriptor names.
fn threads_of(pid: u32) -> String {
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return "  gone\n".to_owned();
    };
    let mut tids: Vec<String> = tasks
        .flatten()
        .map(|t| t.file_name().to_string_lossy().into_owned())
        .collect();
    tids.sort();
    let mut out = String::new();
    for tid in tids {
        let read = |f: &str| {
            std::fs::read_to_string(format!("/proc/{pid}/task/{tid}/{f}"))
                .map(|t| t.trim().to_owned())
                .unwrap_or_else(|e| format!("({e})"))
        };
        let state = read("status")
            .lines()
            .find_map(|l| l.strip_prefix("State:").map(|v| v.trim().to_owned()))
            .unwrap_or_default();
        let syscall = read("syscall");
        let fd = syscall
            .split_whitespace()
            .nth(1)
            .and_then(|a| u64::from_str_radix(a.trim_start_matches("0x"), 16).ok())
            .filter(|fd| *fd < 4096)
            .and_then(|fd| std::fs::read_link(format!("/proc/{pid}/fd/{fd}")).ok())
            .map(|l| format!(" [{}]", l.display()))
            .unwrap_or_default();
        out += &format!("  {tid} {} {state}: {syscall}{fd}\n", read("comm"));
    }
    out
}

/// Whether a missing tool fails the test instead of skipping it (CI).
fn required() -> bool {
    ["STRAND_REQUIRE_PIPEWIRE", "STRAND_REQUIRE_DBUS"]
        .iter()
        .any(|v| std::env::var(v).is_ok_and(|v| v == "1"))
}

fn have(tool: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {tool}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// A running private PipeWire.
pub struct PipeWire {
    /// The runtime directory (short, under /tmp: a socket path has a
    /// 108-byte limit).
    pub dir: tempfile::TempDir,
    bus: String,
    dbus: Option<Child>,
    pipewire: Option<Child>,
    wireplumber: Option<Child>,
}

impl PipeWire {
    /// Starts the bus, the daemon and WirePlumber, or `None` (after saying
    /// why) when a tool is missing and the tier is not required.
    pub fn start(test: &str) -> Option<PipeWire> {
        let tools = ["dbus-daemon", "pipewire", "wireplumber", "wpctl", "pw-cli"];
        if let Some(t) = tools.iter().find(|t| !have(t)) {
            assert!(
                !required(),
                "{test}: {t} is missing (STRAND_REQUIRE_PIPEWIRE)"
            );
            eprintln!("{test}: skipped, {t} is missing");
            return None;
        }
        let dir = tempfile::Builder::new()
            .prefix("strand-pw.")
            .tempdir_in("/tmp")
            .expect("a runtime directory");
        std::fs::write(dir.path().join("pipewire.conf"), CONFIG).expect("the config");
        for d in ["state", "config"] {
            std::fs::create_dir(dir.path().join(d)).expect("a state directory");
        }
        let bus_path = dir.path().join("bus");
        let bus = format!("unix:path={}", bus_path.display());
        let mut pw = PipeWire {
            dir,
            bus,
            dbus: None,
            pipewire: None,
            wireplumber: None,
        };
        let dbus = pw
            .command("dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile"])
            .arg(format!("--address={}", pw.bus))
            .spawn()
            .expect("dbus-daemon starts");
        pw.dbus = Some(dbus);
        wait_for(&bus_path, "the session bus");
        pw.start_daemon();
        Some(pw)
    }

    /// The service's config: our socket, by absolute path.
    pub fn config(&self) -> AudioConfig {
        AudioConfig {
            remote: Some(self.socket().display().to_string()),
        }
    }

    /// The daemon's socket.
    pub fn socket(&self) -> PathBuf {
        self.dir.path().join("pipewire-0")
    }

    /// A command in this instance's environment (and nobody else's).
    pub fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        let d = self.dir.path();
        cmd.env("XDG_RUNTIME_DIR", d)
            .env("PIPEWIRE_RUNTIME_DIR", d)
            .env_remove("PIPEWIRE_REMOTE")
            .env("DBUS_SESSION_BUS_ADDRESS", &self.bus)
            // No system bus: WirePlumber's logind and BlueZ parts fail
            // quietly instead of reaching the machine's.
            .env(
                "DBUS_SYSTEM_BUS_ADDRESS",
                format!("unix:path={}", d.join("no-system-bus").display()),
            )
            .env("XDG_STATE_HOME", d.join("state"))
            .env("XDG_CONFIG_HOME", d.join("config"))
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: only an async-signal-safe prctl between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                rustix::process::set_parent_process_death_signal(Some(
                    rustix::process::Signal::KILL,
                ))
                .map_err(std::io::Error::from)
            });
        }
        cmd
    }

    /// Starts `pipewire` (waiting until its socket accepts), then
    /// WirePlumber.
    pub fn start_daemon(&mut self) {
        self.spawn_daemon("pipewire.conf", CONFIG.to_owned());
        self.start_wireplumber();
    }

    /// Starts `pipewire` with no devices of its own (waiting until its
    /// socket accepts), and no session manager.
    pub fn start_bare_daemon(&mut self) {
        self.spawn_daemon("pipewire-bare.conf", bare_config());
    }

    fn spawn_daemon(&mut self, file: &str, config: String) {
        let conf = self.dir.path().join(file);
        std::fs::write(&conf, config).expect("the config");
        let mut cmd = self.command("pipewire");
        // `STRAND_TEST_PIPEWIRE_DEBUG=4` (a `PIPEWIRE_DEBUG` value): the
        // daemon logs to a file whose end `stuck_state` prints.
        if let Ok(level) = std::env::var("STRAND_TEST_PIPEWIRE_DEBUG") {
            cmd.env("PIPEWIRE_DEBUG", level)
                .env("PIPEWIRE_LOG", self.daemon_log());
        }
        let child = cmd.arg("-c").arg(&conf).spawn().expect("pipewire starts");
        self.pipewire = Some(child);
        // Connectable, not merely there: a crashed daemon leaves its
        // socket behind.
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::os::unix::net::UnixStream::connect(self.socket()).is_err() {
            assert!(
                Instant::now() < deadline,
                "the PipeWire socket did not open"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Creates the three devices of the usual config with `pw-cli` (they
    /// linger after it exits), as a session manager's device monitor
    /// would.
    pub fn create_devices(&self) {
        for d in DEVICES {
            self.run("pw-cli", &["create-node", "adapter", d]);
        }
    }

    /// Starts WirePlumber and waits for it to choose both defaults (it
    /// may write one well before the other on a busy machine, and the
    /// tests count the batches of a first state that has both).
    pub fn start_wireplumber(&mut self) {
        self.spawn_wireplumber();
        self.wait_for_defaults();
    }

    /// Starts WirePlumber without waiting for it.
    pub fn spawn_wireplumber(&mut self) {
        let child = self
            .command("wireplumber")
            .spawn()
            .expect("wireplumber starts");
        self.wireplumber = Some(child);
    }

    /// Waits until the `default` metadata exists.
    pub fn wait_for_metadata(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self
            .run("pw-cli", &["ls", "Metadata"])
            .contains("metadata.name = \"default\"")
        {
            assert!(
                Instant::now() < deadline,
                "WirePlumber made no default metadata"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits until WirePlumber has chosen both defaults.
    pub fn wait_for_defaults(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !["default.audio.sink", "default.audio.source"]
            .iter()
            .all(|k| self.metadata().contains(k))
        {
            assert!(
                Instant::now() < deadline,
                "WirePlumber chose no default sink and source"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Stops the daemon (WirePlumber goes with it) and removes its
    /// socket.
    pub fn kill_daemon(&mut self) {
        self.crash_daemon();
        let _ = std::fs::remove_file(self.socket());
    }

    /// Kills the daemon and WirePlumber (`SIGKILL`), leaving the daemon's
    /// socket behind, as a crash does.
    pub fn crash_daemon(&mut self) {
        for c in [self.wireplumber.take(), self.pipewire.take()]
            .into_iter()
            .flatten()
        {
            let mut c = c;
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Stops WirePlumber alone.
    pub fn kill_wireplumber(&mut self) {
        if let Some(mut c) = self.wireplumber.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Runs a tool and returns its output; panics when it fails.
    ///
    /// A tool that doesn't end fails here, not at nextest's 15 minutes: a
    /// session could stop answering a bind, and `pw-cli`, `wpctl` and `pw-dump`
    /// all waited for good (decisions.md robustness). That was the service's
    /// own client and WirePlumber each waiting for the other (decisions.md
    /// nightly-green); should one stick again, the failure says what every
    /// thread of the session was doing ([`PipeWire::stuck_state`]).
    pub fn run(&self, program: &str, args: &[&str]) -> String {
        use std::io::Read;
        let mut child = self
            .command(program)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("{program}: {e}"));
        let drain = |mut r: Box<dyn Read + Send>| {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                let _ = r.read_to_end(&mut bytes);
                bytes
            })
        };
        let out = drain(Box::new(child.stdout.take().unwrap()));
        let err = drain(Box::new(child.stderr.take().unwrap()));
        let ended = strand_test_support::wait::within(
            Duration::from_secs(30),
            Duration::from_millis(5),
            || !matches!(child.try_wait(), Ok(None)),
        );
        // Read while the tool still waits: its threads are part of it.
        let stuck = (!ended).then(|| {
            format!(
                "{program} (pid {}):\n{}{}",
                child.id(),
                threads_of(child.id()),
                self.stuck_state()
            )
        });
        if !ended {
            let _ = child.kill();
        }
        let status = child.wait().unwrap_or_else(|e| panic!("{program}: {e}"));
        let (out, err) = (out.join().unwrap(), err.join().unwrap());
        assert!(
            ended,
            "{program} {args:?} never ended: the session is stuck; it had said:\n{}\n{}\n{}",
            String::from_utf8_lossy(&out),
            String::from_utf8_lossy(&err),
            stuck.unwrap_or_default()
        );
        assert!(
            status.success(),
            "{program} {args:?}: {}",
            String::from_utf8_lossy(&err)
        );
        String::from_utf8_lossy(&out).into_owned()
    }

    /// `wpctl args…`.
    pub fn wpctl(&self, args: &[&str]) -> String {
        self.run("wpctl", args)
    }

    /// `pw-metadata` (the `default` metadata, as text).
    pub fn metadata(&self) -> String {
        let out = self.command("pw-metadata").stdout(Stdio::piped()).output();
        out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    }

    /// What a timeout waiting for a default prints: the `default`
    /// metadata (`pw-metadata`) and every metadata object (`pw-cli ls
    /// Metadata`), so a stall names its side: the session manager (no
    /// `default.audio.sink`), or the service (the key set, not seen).
    pub fn session_state(&self) -> String {
        let objects = self
            .command("pw-cli")
            .args(["ls", "Metadata"])
            .stdout(Stdio::piped())
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        format!(
            "pw-metadata default:\n{}\npw-cli ls Metadata:\n{objects}",
            self.metadata()
        )
    }

    /// `wpctl get-volume id`: `(volume, muted)`.
    pub fn volume(&self, id: u32) -> (f64, bool) {
        self.volume_of(&id.to_string())
    }

    /// `wpctl get-volume node` (an id, or `@DEFAULT_AUDIO_SINK@`).
    pub fn volume_of(&self, node: &str) -> (f64, bool) {
        let out = self.wpctl(&["get-volume", node]);
        // "Volume: 0.40" or "Volume: 0.40 [MUTED]"
        let v = out
            .split_whitespace()
            .nth(1)
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| panic!("wpctl get-volume: {out}"));
        (v, out.contains("[MUTED]"))
    }

    /// (services-round) The global id of the node whose `object.serial`
    /// is `serial` (`pw-cli ls Node`), what `wpctl` takes.
    pub fn node_of_serial(&self, serial: u32) -> u32 {
        let listing = self.run("pw-cli", &["ls", "Node"]);
        let mut id = None;
        for line in listing.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("id ") {
                id = rest.split(',').next().and_then(|n| n.trim().parse().ok());
            } else if line == format!("object.serial = \"{serial}\"") {
                return id.unwrap_or_else(|| panic!("serial {serial} before any id"));
            }
        }
        panic!("no node has serial {serial}: {listing}")
    }

    /// Whether a node named `name` exists.
    pub fn has_node(&self, name: &str) -> bool {
        self.run("pw-cli", &["ls", "Node"])
            .contains(&format!("node.name = \"{name}\""))
    }

    /// Plays `wav` to the node named `target`, in the background. Pinned
    /// there (`node.dont-reconnect`): WirePlumber does not move it when
    /// the default changes.
    pub fn play(&self, wav: &Path, target: &str) -> Child {
        self.play_with(wav, target, &[])
    }

    /// [`PipeWire::play`] with more `pw-play` arguments.
    pub fn play_with(&self, wav: &Path, target: &str, args: &[&str]) -> Child {
        let mut cmd = self.command("pw-play");
        // What it says goes to a file `playing_state` reads.
        if let Ok(log) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.player_log())
        {
            cmd.stderr(log);
        }
        cmd.arg("--target")
            .arg(target)
            .args(["-P", "{ node.dont-reconnect = true }"])
            .args(args)
            .arg(wav)
            .spawn()
            .expect("pw-play starts")
    }

    fn player_log(&self) -> PathBuf {
        self.dir.path().join("pw-play.log")
    }

    /// What a timeout waiting for a playing sound's reading prints, so it
    /// names its side: the player (ended, or what it said), the session
    /// (no link from the player to the sink, or into the meter's
    /// `strand-levels`, or `pw-link` itself never answering), or the
    /// service (everything linked and no reading). The nightly's stress
    /// job timed out there with nothing to tell them apart
    /// (decisions.md nightly-green).
    pub fn playing_state(&self, player: &mut Child) -> String {
        let said = std::fs::read_to_string(self.player_log()).unwrap_or_default();
        format!(
            "pw-play: {:?}\npw-play said:\n{said}\npw-link -l:\n{}\npw-cli ls Node:\n{}\n{}",
            player.try_wait(),
            self.answer("pw-link", &["-l"]),
            self.answer("pw-cli", &["ls", "Node"]),
            self.stuck_state(),
        )
    }

    /// `program`'s output, or that it did not end in ten seconds: for a
    /// failure's message, where a stuck session is itself the answer.
    fn answer(&self, program: &str, args: &[&str]) -> String {
        use std::io::Read;
        let Ok(mut child) = self
            .command(program)
            .args(args)
            .stdout(Stdio::piped())
            .spawn()
        else {
            return format!("{program} did not start");
        };
        let out = child.stdout.take().map(|mut r| {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                let _ = r.read_to_end(&mut bytes);
                bytes
            })
        });
        let ended = strand_test_support::wait::within(
            Duration::from_secs(10),
            Duration::from_millis(20),
            || !matches!(child.try_wait(), Ok(None)),
        );
        if !ended {
            let _ = child.kill();
        }
        let _ = child.wait();
        let text = out
            .and_then(|t| t.join().ok())
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        if ended {
            text
        } else {
            format!(
                "{program} {args:?} did not end in 10 s; it had said:\n{text}\n{}",
                self.stuck_state()
            )
        }
    }

    /// What each thread of the daemon, of WirePlumber and of this test
    /// (the service's threads among them) is doing, from `/proc`: its
    /// name, its state and the system call it is in, with the file a
    /// first argument that is a descriptor names. For a session that
    /// stopped answering (`PipeWire::run`): robustness left "which of its
    /// clients is the cause isn't known", and this is what says whether
    /// the daemon is blocked (on whom), spinning, or idle and deaf.
    pub fn stuck_state(&self) -> String {
        let procs = [
            ("pipewire", self.pipewire.as_ref().map(Child::id)),
            ("wireplumber", self.wireplumber.as_ref().map(Child::id)),
            ("this test", Some(std::process::id())),
        ];
        let mut out = String::from("threads (tid name state: syscall args, its first fd):\n");
        for (name, pid) in procs {
            match pid {
                Some(pid) => out += &format!("{name} (pid {pid}):\n{}", threads_of(pid)),
                None => out += &format!("{name}: not running\n"),
            }
        }
        if let Ok(log) = std::fs::read_to_string(self.daemon_log()) {
            // `STRAND_TEST_PIPEWIRE_KEEP=dir`: the whole log is kept there.
            if let Ok(dir) = std::env::var("STRAND_TEST_PIPEWIRE_KEEP") {
                let to = Path::new(&dir).join(format!("pipewire-{}.log", std::process::id()));
                let _ = std::fs::write(&to, &log);
                out += &format!("the daemon's whole log: {}\n", to.display());
            }
            let lines: Vec<&str> = log.lines().collect();
            out += &format!(
                "the daemon's log, its last lines of {}:\n{}\n",
                lines.len(),
                lines[lines.len().saturating_sub(400)..].join("\n")
            );
        }
        out
    }

    fn daemon_log(&self) -> PathBuf {
        self.dir.path().join("pipewire.log")
    }

    /// (audio-routing) Plays `wav` as program `app` (its `node.name` and
    /// `application.name` too), in the background, to whatever the
    /// session manager chooses: no `--target` and no
    /// `node.dont-reconnect`, so it follows the default and may be moved,
    /// as most programs' streams are.
    pub fn play_following(&self, wav: &Path, app: &str) -> Child {
        self.command("pw-play")
            .args([
                "-P",
                &format!("{{ application.name = \"{app}\", node.name = \"{app}\" }}"),
            ])
            .arg(wav)
            .spawn()
            .expect("pw-play starts")
    }

    /// Every object of the session (`pw-dump`). The tool can print more
    /// than one array (2 runs in 28 on GitHub's stress job of 2026-12-21,
    /// "trailing characters" after a first array of 6 lines and after one
    /// of 3407; never seen here): each array's objects are taken, a later
    /// copy of an object replacing the earlier one.
    fn dump(&self) -> Vec<serde_json::Value> {
        let text = self.run("pw-dump", &[]);
        let mut objects: Vec<serde_json::Value> = Vec::new();
        for array in serde_json::Deserializer::from_str(&text).into_iter::<Vec<serde_json::Value>>()
        {
            for object in array.unwrap_or_else(|e| panic!("pw-dump prints JSON: {e}:\n{text}")) {
                match objects.iter_mut().find(|o| o["id"] == object["id"]) {
                    Some(old) => *old = object,
                    None => objects.push(object),
                }
            }
        }
        objects
    }

    /// The ids of the clients process `pid` has in the session.
    pub fn clients_of(&self, pid: u32) -> Vec<u64> {
        let number = |v: &serde_json::Value| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        };
        self.dump()
            .iter()
            .filter(|o| o["type"] == "PipeWire:Interface:Client")
            .filter(|o| number(&o["info"]["props"]["pipewire.sec.pid"]) == Some(u64::from(pid)))
            .filter_map(|o| o["id"].as_u64())
            .collect()
    }

    /// The client whose node is named `name`.
    pub fn client_of_node(&self, name: &str) -> Option<u64> {
        self.dump()
            .iter()
            .filter(|o| o["type"] == "PipeWire:Interface:Node")
            .find(|o| o["info"]["props"]["node.name"] == name)
            .and_then(|o| {
                let id = &o["info"]["props"]["client.id"];
                id.as_u64()
                    .or_else(|| id.as_str().and_then(|s| s.parse().ok()))
            })
    }

    /// `pw-cli create-node` of a lingering null sink named `name`.
    pub fn create_sink(&self, name: &str) {
        self.run(
            "pw-cli",
            &[
                "create-node",
                "adapter",
                &format!(
                    "{{ factory.name=support.null-audio-sink node.name={name} \
                     media.class=Audio/Sink audio.position=[FL FR] object.linger=true }}"
                ),
            ],
        );
    }

    /// (audio-routing) The `default` metadata's `key` for subject `id`
    /// (`pw-metadata` prints `update: id:57 key:'target.object'
    /// value:'1234' type:'Spa:Id'`): its value, or `None` when unset.
    pub fn metadata_of(&self, id: u32, key: &str) -> Option<String> {
        let subject = format!("id:{id} ");
        let key = format!("key:'{key}'");
        self.metadata()
            .lines()
            .filter(|l| l.contains(&subject) && l.contains(&key))
            .find_map(|l| {
                let v = l.split_once("value:'")?.1;
                Some(v.split_once('\'')?.0.to_owned())
            })
    }

    /// (audio-routing) The `object.serial` of the node whose global id is
    /// `id` (`pw-cli info`).
    pub fn serial_of(&self, id: u32) -> u64 {
        let info = self.run("pw-cli", &["info", &id.to_string()]);
        info.lines()
            .find_map(|l| {
                let v = l.trim().trim_start_matches('*').trim();
                v.strip_prefix("object.serial = \"")?
                    .strip_suffix('"')?
                    .parse()
                    .ok()
            })
            .unwrap_or_else(|| panic!("no object.serial for {id}: {info}"))
    }

    /// The node names `node`'s output ports are linked to (`pw-link -l`).
    pub fn linked_to(&self, node: &str) -> Vec<String> {
        self.peers(node, "|-> ")
    }

    /// The node names linked into `node`'s input ports (`pw-link -l`):
    /// what a capture stream such as strand's meter (`strand-levels`)
    /// hears.
    pub fn linked_from(&self, node: &str) -> Vec<String> {
        self.peers(node, "|<- ")
    }

    /// The peers `pw-link -l` lists under `node`'s ports with `arrow`.
    fn peers(&self, node: &str, arrow: &str) -> Vec<String> {
        let out = self.run("pw-link", &["-l"]);
        let mut peers = Vec::new();
        let mut at_node = false;
        for line in out.lines() {
            let line = line.trim_start();
            if let Some(peer) = line.strip_prefix(arrow) {
                if at_node && let Some((n, _)) = peer.split_once(':') {
                    peers.push(n.to_owned());
                }
            } else if !line.starts_with("|<-") && !line.starts_with("|->") {
                at_node = line.split_once(':').is_some_and(|(n, _)| n == node);
            }
        }
        peers.sort();
        peers.dedup();
        peers
    }
}

impl Drop for PipeWire {
    fn drop(&mut self) {
        for c in [
            self.wireplumber.take(),
            self.pipewire.take(),
            self.dbus.take(),
        ]
        .into_iter()
        .flatten()
        {
            let mut c = c;
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn wait_for(path: &Path, what: &str) {
    assert!(
        strand_test_support::wait::within(
            Duration::from_secs(10),
            Duration::from_millis(10),
            || path.exists()
        ),
        "{what} did not appear"
    );
}

/// A 16-bit stereo WAV of a ±`amplitude` square wave at 48 kHz.
pub fn square_wav(path: &Path, secs: f32, amplitude: f32) {
    let level = (amplitude * 32768.0).round().clamp(0.0, 32767.0) as i16;
    wav(
        path,
        secs,
        |i| if (i / 48) % 2 == 0 { level } else { -level },
    );
}

/// Writes a stereo 48 kHz WAV of a sine at `hz` and `amplitude` (a test
/// tone for the spectrum).
#[allow(dead_code)]
pub fn sine_wav(path: &Path, secs: f32, hz: f32, amplitude: f32) {
    wav(path, secs, |i| {
        let v = amplitude * (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin();
        (v * 32767.0).round() as i16
    });
}

/// Writes a stereo 48 kHz 16-bit WAV of `secs` whose frame `i` holds
/// `sample(i)` on both channels.
fn wav(path: &Path, secs: f32, sample: impl Fn(u32) -> i16) {
    let frames = (48_000.0 * secs) as u32;
    let mut data = Vec::with_capacity(frames as usize * 4);
    for i in 0..frames {
        let s = sample(i);
        data.extend_from_slice(&s.to_le_bytes());
        data.extend_from_slice(&s.to_le_bytes());
    }
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&2u16.to_le_bytes()); // channels
    wav.extend_from_slice(&48_000u32.to_le_bytes());
    wav.extend_from_slice(&(48_000u32 * 4).to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
    wav.extend_from_slice(&data);
    std::fs::write(path, wav).expect("the wav file");
}

impl PipeWire {
    /// WirePlumber's process id, while it runs.
    pub fn wireplumber_pid(&self) -> Option<u32> {
        self.wireplumber.as_ref().map(Child::id)
    }
}
