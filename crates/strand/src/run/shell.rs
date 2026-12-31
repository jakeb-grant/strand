//! The logic thread's state between steps: messages, loads, reloads,
//! IPC requests and the events `strand watch` streams.

use super::*;

/// What a load attempt found wrong (held and unreadable files, its
/// diagnostics with their sources).
#[derive(Debug, Default)]
pub(super) struct Problems {
    pub(super) held: Vec<PathBuf>,
    pub(super) unreadable: Vec<(PathBuf, String)>,
    pub(super) diagnostics: Vec<strand_compiler::diagnostic::Diagnostic>,
    pub(super) sources: std::sync::Arc<strand_compiler::source::SourceMap>,
}

impl Problems {
    pub(super) fn of(o: &Outcome) -> Self {
        Problems {
            held: o.held.clone(),
            unreadable: o.unreadable.clone(),
            diagnostics: o.diagnostics.clone(),
            sources: o.sources.clone(),
        }
    }

    /// Put these on `o` in place of its own.
    pub(super) fn onto(&self, o: &mut Outcome) {
        o.held = self.held.clone();
        o.unreadable = self.unreadable.clone();
        o.diagnostics = self.diagnostics.clone();
        o.sources = self.sources.clone();
    }
}

/// (tests) When a load reached the logic thread, told for each load
/// [`Shell::apply`] applies, in the order of their reload events: the
/// reload fuzzer judges the overlay's 250 ms of quiet on this thread's
/// own timeline (decisions.md, m6-integration-w1).
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Applied {
    /// The load's latest file event, as the watcher saw it.
    pub(crate) saved: Option<Instant>,
    /// When the worker started compiling it.
    pub(crate) started: Instant,
    /// When its diagnostics went to the overlay (the instant its quiet
    /// period runs from, when they changed it).
    pub(crate) at: Instant,
}

#[cfg(test)]
thread_local! {
    /// Where this logic thread tells [`Applied`] (none: not told).
    pub(crate) static LOADS_APPLIED: std::cell::RefCell<Option<std::sync::mpsc::Sender<Applied>>> =
        const { std::cell::RefCell::new(None) };
}

/// The logic thread's state between steps (see [`logic`]).
pub(super) struct Shell {
    pub(super) inst: Instance,
    /// The schema host: the mock under `STRAND_MOCK`, else the fallback
    /// of the composite host (the names no service serves yet: `screens`,
    /// the clock).
    pub(super) host: Rc<SchemaHost>,
    /// The real services (not under `STRAND_MOCK`).
    pub(super) real: Option<crate::services::Real>,
    pub(super) build: Build,
    pub(super) overlay: Overlay,
    pub(super) server: Option<ipc::Server>,
    /// (M5) Where every event the socket's watchers get also goes (the
    /// D-Bus `Changed` signal, S-ipc): [`Shell::broadcast`].
    pub(super) event_sink: Option<ipc::EventSink>,
    pub(super) jobs: Option<std::sync::mpsc::Sender<Job>>,
    /// A build that changes a lock while one is shown: committed after
    /// the unlock.
    pub(super) deferred: Option<Box<Loaded>>,
    /// A hard reload asked for while a lock was shown, owed after the
    /// unlock (its load went stale under a newer commit).
    pub(super) deferred_hard: bool,
    /// Reload events waiting for the step that draws them (their total
    /// time ends when its diff is sent), with the clients whose
    /// `strand reload` each answers.
    pub(super) events: Vec<(Json, Instant, Vec<ipc::ClientId>)>,
    /// (M5) `reload`s from the request channel (the D-Bus front end)
    /// waiting for their load: each a client id of their own
    /// (`BUS_RELOAD` set, `run/request/reload.rs`, so no socket client
    /// has it) with its reply.
    pub(super) bus_reloads: Vec<(ipc::ClientId, strand_core::ipc::Reply)>,
    /// The newest load attempt's problems: a deferred load replayed after
    /// the unlock reports these, not its own older ones.
    pub(super) latest: Problems,
    /// The referenced files last given to the watcher.
    pub(super) watched: Vec<(PathBuf, Role)>,
    /// Cells kept over a changed default outside a reload while no socket
    /// watcher was there (at boot): the next reload event lists them, to
    /// the socket's watchers and the event sink alike.
    pub(super) unheard: Vec<strand_compiler::reconcile::KeptCell>,
    /// The running config's check warnings (`check::dbus_unchecked`: a
    /// bus that did not answer), as `strand watch` events list them: a
    /// watcher that subscribes later hears them at once; a later reload
    /// event with none resolves them.
    pub(super) warnings: Vec<Json>,
    /// Notices from the main thread (`ToLogic::Notice`: the blur
    /// fallback's reason), said once per run: usually sent at boot, before
    /// anyone watched, so each watcher that subscribes hears them too.
    pub(super) host_notices: Vec<String>,
    /// (M4) The last `ToLogic::BlurFallback` of each surface (its `blur`
    /// nodes and the reason), so a reload can say them again from the
    /// new source.
    pub(super) blur_reports: std::collections::HashMap<String, (BlurNodes, String)>,
    /// The notices made from [`Shell::blur_reports`]: each logged once,
    /// kept for later watchers, replaced on a reload.
    pub(super) blur_notices: Vec<String>,
    /// (build-ready) The service diagnostics not resolved yet (a field
    /// that does not convert, a failing poll, a run that failed), as
    /// `strand watch` words them: a watcher that subscribes later hears
    /// them at once, as it does the `file` outputs' standing notices.
    pub(super) service_open: Vec<(String, String)>,
    /// Settings files (and their runtime overlays) read again since the
    /// last step, as notices name them.
    pub(super) settings_reread: Vec<String>,
    /// The last layout fact batch taken in since the last diff went out.
    pub(super) layout_seen: Option<u64>,
    /// (M6) Which press the next diff's popups were opened by
    /// (`SceneDiff::press`, see [`PressCause`]).
    pub(super) press: PressCause,
    /// (M6) The services reported a change since the last step.
    pub(super) pumped: bool,
    /// (M4) The GPU status render last reported.
    pub(super) gpu: strand_scene::GpuStatus,
    /// The password inputs' values, redacted from fault messages
    /// (`lock.rs`).
    pub(super) secrets: super::lock::Secrets,
    /// (M5, S-tools) `export` requests waiting for their other mode's
    /// palette (`request/export.rs`).
    pub(super) exports: Vec<super::request::Waiting>,
    /// (M5, S-tools) `file` outputs' writer (`outputs.rs`).
    pub(super) files: super::outputs::Files,
    /// (M6) Declared actions' commands (`exec.rs`).
    pub(super) execs: super::exec::Execs,
    /// (M5, S-tools) Where snapshots are asked for (`strand report`);
    /// `None` without a main thread.
    pub(super) to_main: Option<Sender<ToMain>>,
    /// (M5, S-tools) `report` requests waiting for main's snapshot;
    /// (report) with the words of a glitch report to save.
    pub(super) reports: Vec<(SnapshotId, super::request::Caller, Option<String>)>,
    /// (M5) The next `SnapshotId`.
    pub(super) next_snapshot: u64,
    /// (M5, S-inspect) Pick mode's, the outline's and the flash's
    /// clients, and `inspect.node`s waiting for layouts.
    pub(super) inspector: super::request::Inspector,
    /// (report) The glitch report's changes ring (`record.rs`), shared
    /// with the taps it installed.
    pub(super) recorder: std::rc::Rc<std::cell::RefCell<super::record::ChangeRecorder>>,
    /// (report) `system.replay` as last read.
    pub(super) replay_on: bool,
    /// (services-round) Whether a password dialog or login screen was
    /// last told to the recorders as shown.
    pub(super) secret_sent: bool,
    /// (report) The config directory (a report copies its files).
    pub(super) config_dir: Option<PathBuf>,
    /// (kept-size) The hash of the config a reload just committed, for the
    /// diff that carries it (`SceneDiff::config`).
    pub(super) committed_config: Option<u64>,
    /// (report) Wakes the loop when a report is written.
    pub(super) report_ping: calloop::ping::Ping,
    /// (report) The `strand-report` threads' outcomes.
    pub(super) written: crate::report::bundle::Done,
    /// (report) Glitch reports being written, with their callers.
    pub(super) saving: Vec<(SnapshotId, super::request::Caller)>,
    /// (strand-fixes) Whether the running build has a `lock`, as
    /// [`Shell::tell_lock_helper`] last saw it.
    pub(super) has_lock: bool,
    /// (screens-focus) The `screens` service's monitors and the
    /// compositor's focus (`focus.rs`).
    pub(super) focus: super::focus::Focus,
}

/// (M6) Which press a diff's popups were opened by, stamped on it as
/// `SceneDiff::press` (the host grabs for a popup only when that press is
/// the seat's last, within `GRAB_WINDOW`). Two causes, each kept apart
/// from messages that carry no press:
///
/// - the last press among the messages handled since the last step (an
///   event or a two-way write with an `input`): the handlers it ran
///   changed what that step sends. A hover change or an input-less write
///   handled after it in the same drain does not take it away;
/// - a service's answer to a handler's action that carried a press (`on
///   secondary { item.menu.open() }`, answered by the tray's `opened`):
///   the step after the services reported a change carries the press of
///   the last such action ([`crate::services::Composite::action_press`]),
///   up to `GRAB_WINDOW` after it, however the pointer moved meanwhile.
#[derive(Debug, Default)]
pub(crate) struct PressCause {
    drained: Option<u32>,
}

impl PressCause {
    /// A message with `input` was handled.
    pub(crate) fn handled(&mut self, input: Option<strand_compiler::vm::InputCtx>) {
        if let Some(i) = input {
            self.drained = Some(i.serial);
        }
    }

    /// The press the step about to go out carries: the drained one, else
    /// `answered` (the press of the last action that carried one, and
    /// when it ran) if the services reported a change since the last step
    /// and it is no older than `GRAB_WINDOW` at `now`. Forgets the drained
    /// one.
    pub(crate) fn take(&mut self, answered: Option<(u32, Instant)>, now: Instant) -> Option<u32> {
        let recent = |(serial, at): (u32, Instant)| {
            (now.saturating_duration_since(at) < strand_surface::GRAB_WINDOW).then_some(serial)
        };
        self.drained.take().or_else(|| answered.and_then(recent))
    }
}

/// A surface's `blur` nodes as `ToLogic::BlurFallback` carries them.
pub(super) type BlurNodes = Vec<(NodeId, strand_scene::NodeKind, bool)>;

impl Shell {
    /// Apply one message from the main thread.
    pub(super) fn handle(&mut self, msg: ToLogic) {
        let inst = &self.inst;
        match msg {
            ToLogic::Screens(list) => {
                self.focus
                    .screens(inst.runtime(), &self.host, list, self.to_main.as_ref());
            }
            ToLogic::Forget(id) => {
                inst.forget_screen(&id);
            }
            ToLogic::Event { node, event, input } => {
                if event == NodeEvent::Click
                    && let Some(c) = self.overlay.click(node, inst)
                {
                    match c {
                        Click::Open(file, line, col) => overlay::open_editor(&file, line, col),
                        Click::Reset(path) => match inst.reset(&path) {
                            // The overlay dropped its rows itself.
                            Ok(()) => self.reset_done(&path),
                            Err(e) => log::warn!("[reset] {path}: {e}"),
                        },
                        Click::Clear(file, field) => {
                            inst.clear_settings_overlay(&file, &field);
                        }
                        Click::Replace(target) => self.files.replace(target),
                        Click::Dismissed | Click::Nothing => {}
                    }
                    return;
                }
                if let NodeEvent::Drop {
                    payload,
                    at,
                    hidden,
                } = &event
                {
                    let live = super::logic::live_host(&self.host, &self.real);
                    let args =
                        super::lists::drop_args(inst, &self.host, &*live, payload, *at, *hidden);
                    if let Some(args) = args {
                        inst.event(node, "drop", args);
                    }
                    return;
                }
                self.press.handled(input);
                let args = event.args_with(&self.host);
                if let NodeEvent::Claim { handler, key } = &event {
                    inst.claim(node, *handler, key, args, input);
                } else {
                    inst.event_with(node, event.name(), args, input);
                }
            }
            ToLogic::Layout { seq, sizes } => {
                for (node, rect) in sizes {
                    inst.set_box(node, rect);
                }
                self.layout_seen = Some(seq);
            }
            ToLogic::Pointer(at) => {
                for (node, p) in at {
                    inst.set_pointer(node, p);
                }
            }
            ToLogic::Write {
                node,
                prop,
                value,
                input,
            } => {
                self.press.handled(input);
                self.secrets.see_write(node, prop, &value);
                if let Err(e) = inst.write(node, prop, value) {
                    log::debug!("write to {prop}: {}", self.secrets.redact_error(&e));
                }
            }
            ToLogic::PressAway { node, on, input } => {
                self.press.handled(input);
                if let Err(e) = inst.press_away(node, on) {
                    log::debug!("click away: {}", self.secrets.redact_error(&e));
                }
            }
            ToLogic::Scroll(at) => {
                for (node, x, y) in at {
                    inst.set_scroll(node, x, y);
                }
            }
            ToLogic::Flag { node, flag, on } => {
                inst.set_flag(node, flag, on);
            }
            ToLogic::SelectedIndex { list, index, moved } => {
                inst.set_selected_index(list, index, moved);
            }
            ToLogic::Size {
                node,
                width,
                height,
            } => inst.set_size(node, width, height),
            ToLogic::ListWindow { list, first, count } => {
                super::lists::set_window(inst, list, first, count);
            }
            ToLogic::Notice(text) if !self.host_notices.contains(&text) => {
                if self.listened() {
                    self.broadcast(&json!({
                        "event": "notices",
                        "kept_over_default": [],
                        "notices": [&text],
                    }));
                }
                self.host_notices.push(text);
            }
            ToLogic::Notice(_) => {}
            ToLogic::BlurFallback {
                surface,
                nodes,
                why,
            } => {
                let mut all = std::mem::take(&mut self.blur_notices);
                for text in self.blur_texts(&surface, &nodes, &why, false) {
                    if !all.contains(&text) {
                        all.push(text);
                    }
                }
                self.blur_reports.insert(surface, (nodes, why));
                self.set_blur_notices(all);
            }
            ToLogic::GpuStatus(status) => self.gpu_status(status),
            ToLogic::LockState(state) => {
                self.lock_state(state);
                // (report) The changes ring pauses while locked.
                self.record_lock();
                // (M5, S-inspect) Pick mode ends and the outline hides
                // while locked; the outline comes back after.
                self.inspector_lock_changed();
            }
            ToLogic::Beat(seq) => super::lock::beat(seq),
            // (M5) An `inspect.node`'s layouts (S-inspect), else `strand
            // report`'s half from main (S-tools).
            ToLogic::Snapshot(snap) if self.inspector.waits_for(snap.reply) => {
                self.layout_answered(snap)
            }
            ToLogic::Snapshot(snap) => self.snapshot_answered(snap),
            // (M5, S-inspect) A pick, or pick mode ended on main's side.
            ToLogic::Picked(event) => self.picked(event),
            ToLogic::Hit(node) => self.record_hit(node),
            ToLogic::Shutdown => {}
        }
    }

    /// (M4) The blur ladder's inspector half: for each `blur` box the
    /// compositor does not blur behind, where it is in the source, what
    /// it draws instead and why.
    /// `live`: only the nodes still mounted (a reload's retelling; a
    /// fresh report's node without a source place names its surface).
    fn blur_texts(&self, surface: &str, nodes: &BlurNodes, why: &str, live: bool) -> Vec<String> {
        nodes
            .iter()
            .filter_map(|&(node, kind, tint)| {
                let origin = self.inst.origin(node);
                if live && origin.is_none() {
                    return None;
                }
                let at = origin
                    .and_then(|(f, _, sp)| {
                        let file = self.build.sources.get(f)?;
                        let (l, c) = overlay::line_col(&file.text, sp.start);
                        Some(format!("{}:{l}:{c}", file.name))
                    })
                    .unwrap_or_else(|| surface.to_string());
                let draws = if tint {
                    "draws its tint fallback (alpha + 0.15; `blur_fallback: none` turns it off)"
                } else {
                    "draws no blur and no tint (`blur_fallback: none`)"
                };
                Some(format!(
                    "{at}: `{}` in {surface} asks for blur and {draws}: {why}",
                    kind.name()
                ))
            })
            .collect()
    }

    /// Makes `all` the blur notices: the ones not said before are logged
    /// and sent to the watchers, once.
    fn set_blur_notices(&mut self, all: Vec<String>) {
        let fresh: Vec<&String> = all
            .iter()
            .filter(|t| !self.blur_notices.contains(t))
            .collect();
        for text in &fresh {
            log::info!("{text}");
        }
        if !fresh.is_empty() && self.listened() {
            self.broadcast(&json!({
                "event": "notices",
                "kept_over_default": [],
                "notices": fresh,
            }));
        }
        self.blur_notices = all;
    }

    /// After a committed reload: the blur notices again from the kept
    /// reports, for the nodes still mounted, at their new places (a
    /// moved box's old place, or a removed box, is no longer told).
    fn retell_blur(&mut self) {
        let mut all = Vec::new();
        for (surface, (nodes, why)) in &self.blur_reports {
            for text in self.blur_texts(surface, nodes, why, true) {
                if !all.contains(&text) {
                    all.push(text);
                }
            }
        }
        all.sort();
        self.blur_notices.retain(|t| all.contains(t));
        self.set_blur_notices(all);
    }

    /// (strand-fixes) A running build that has a `lock` the one before
    /// did not (at boot: any `lock`), with no `strand-auth` helper
    /// installed: logged and a `strand watch` notice
    /// ([`super::lock::helper_notice`]).
    pub(super) fn tell_lock_helper(&mut self) {
        let lock = super::lock::has_lock(&self.build.program);
        let before = std::mem::replace(&mut self.has_lock, lock);
        if !lock || before {
            return;
        }
        let helper = super::lock::helper_installed();
        let mocked = crate::mock::requested().is_some();
        let exe = std::env::current_exe().ok();
        if let Some(text) = super::lock::helper_notice(lock, before, helper, mocked, exe.as_deref())
        {
            log::warn!("{text}");
            self.handle(ToLogic::Notice(text));
        }
    }

    /// (M4) The GPU status render reported: kept (for `strand report`),
    /// and each reason the CPU fallback draws is logged and made a
    /// `strand watch` notice once per run.
    pub(super) fn gpu_status(&mut self, status: strand_scene::GpuStatus) {
        let text = match &status {
            strand_scene::GpuStatus::Unavailable { reason } => Some(format!(
                "GPU unavailable: {reason}; shaders draw nothing (CPU fallback)"
            )),
            strand_scene::GpuStatus::Up(info) => {
                log::info!("GPU: {} ({})", info.name, info.driver);
                None
            }
            _ => None,
        };
        self.gpu = status;
        if let Some(text) = text
            && !self.host_notices.contains(&text)
        {
            log::warn!("{text}");
            self.handle(ToLogic::Notice(text));
        }
    }

    /// Service failures and notices: `strand watch` notices, and overlay
    /// rows for what the user must act on (another notification server
    /// owns the name), under a `strand: services` header; a resolved
    /// notice (the name taken over) takes its rows away and is a `strand
    /// watch` notice of its own (each is logged where it is made).
    pub(super) fn service_diagnostics(
        &mut self,
        diagnostics: Vec<strand_services::ServiceDiagnostic>,
    ) {
        let texts: Vec<String> = diagnostics.iter().map(ToString::to_string).collect();
        for d in &diagnostics {
            keep_open(&mut self.service_open, d);
        }
        // The overlay shows what the user must act on; a failure the
        // service retries (no session bus) is a log line and a `strand
        // watch` notice.
        for d in diagnostics.iter().filter(|d| d.notice) {
            self.overlay.forget_service(&d.service, &self.inst);
            if !d.resolved {
                let row = overlay::service_line(&d.service, &d.to_string());
                self.overlay.note(vec![row], Instant::now(), &self.inst);
            }
        }
        if self.listened() {
            self.broadcast(&json!({
                "event": "notices",
                "kept_over_default": [],
                "notices": texts,
            }));
        }
    }

    /// A result from the compiler worker.
    pub(super) fn worker(&mut self, msg: FromWorker) {
        match msg {
            FromWorker::Settings(changes) => {
                for c in changes {
                    let p = c.path;
                    if self.inst.reload_settings_with(&p, c.read) {
                        // The next step's notices say what is still wrong
                        // in them; the rest of their rows go.
                        self.settings_reread.push(p.to_string_lossy().into_owned());
                        for o in self.inst.settings_overlay_paths(&p) {
                            self.settings_reread.push(o.to_string_lossy().into_owned());
                        }
                    }
                }
            }
            FromWorker::Theme(paths) => {
                self.inst.theme_files_changed(&paths);
            }
            FromWorker::Loaded(l) => self.commit(l),
        }
    }

    /// Commit a load: the new build into the running instance (a hard
    /// reload recreates everything), its diagnostics and reload notices
    /// to the overlay, its event queued for the watchers.
    ///
    /// While a lock is shown, a build that changes a lock (or a hard
    /// reload) is not committed (decisions.md, wave2-runtime): it waits
    /// in [`Shell::deferred`], a newer deferred load absorbing it, and is
    /// committed after the unlock; its event goes out at once (classes
    /// `lock-deferred`, `"deferred": true`), answering `strand reload`.
    /// A build committed meanwhile makes the deferred one stale: it is
    /// dropped (a deferred hard reload is still owed).
    pub(super) fn commit(&mut self, l: Box<Loaded>) {
        self.latest = Problems::of(&l.outcome);
        self.apply(l, true);
    }

    /// [`Shell::commit`]; `overlay`: the load's diagnostics replace the
    /// overlay's (not for a hard reload replayed after an unlock, whose
    /// load carries none).
    pub(super) fn apply(&mut self, mut l: Box<Loaded>, overlay: bool) {
        let began = Instant::now();
        let build = l.outcome.build.clone();
        // (proc-run) The actions' blocks are served before the program
        // mounts, as the services it declares are.
        let next = match (&build, l.hard) {
            (Some(b), _) => Some(b.clone()),
            (None, true) => Some(self.build.clone()),
            (None, false) => None,
        };
        if let (Some(b), Some(r)) = (&next, &self.real) {
            r.custom.declare_blocks(self.inst.runtime(), &b.program);
        }
        let report = match (&build, l.hard) {
            (Some(b), false) => Some(self.inst.reload(b)),
            (b, true) => {
                let b = b.clone().unwrap_or_else(|| self.build.clone());
                Some(self.inst.reload_hard(&b))
            }
            (None, false) => None,
        };
        // Kept values and notices never show a password (`lock::Secrets`).
        let report = report.map(|mut r| {
            r.kept_over_default = self.secrets.redact_kept(&r.kept_over_default);
            r.notices = self.secrets.redact_lines(&r.notices);
            r
        });
        let deferred = report
            .as_ref()
            .is_some_and(|r| r.classes == [EditClass::LockDeferred]);
        if deferred {
            // Said in the event, the log and the overlay: an edit synced
            // in while locked (over ssh, a home-manager switch) does not
            // land until the unlock, also when it does not touch the
            // lock itself (decisions.md, wave2-runtime).
            let what = if l.files.is_empty() {
                "the reload".to_string()
            } else {
                l.files
                    .iter()
                    .map(|f| f.file_name().unwrap_or(f.as_os_str()).to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let why = if self.deferred.is_some() {
                "a lock edit is waiting"
            } else {
                "the lock changed while it is shown"
            };
            let notice = format!("{what}: waits for the unlock ({why})");
            log::info!("{notice}");
            self.overlay.note(
                vec![overlay::Line {
                    cell: Some(overlay::WAITS_FOR_UNLOCK.to_string()),
                    ..overlay::notice_line(&notice)
                }],
                Instant::now(),
                &self.inst,
            );
            l.notices.push(notice);
            if let Some(old) = self.deferred.take() {
                absorb(&mut l, &old);
            }
        } else if report.is_some() {
            self.overlay
                .forget_cell(overlay::WAITS_FOR_UNLOCK, &self.inst);
            // Committed: an older deferred build is stale (this one is
            // newer and has everything it had, the lock edit aside,
            // which this one either reverted or kept).
            if let Some(old) = self.deferred.take()
                && old.hard
                && !l.hard
            {
                self.deferred_hard = true;
            }
            if l.hard {
                self.deferred_hard = false;
            }
            if let Some(b) = build.or_else(|| l.hard.then(|| self.build.clone())) {
                crate::services::follow_program(&b.program);
                if let Some(r) = &self.real {
                    r.custom.prune_blocks(self.inst.runtime(), &b.program);
                }
                self.execs.set_ok(&b.program);
                self.build = b;
                self.committed_config = self.config_dir.as_deref().map(super::kept::config_hash);
                self.overlay.set_running(true);
                self.tell_lock_helper();
            }
            self.retell_blur();
            // (report) The reload, and the new program's literals.
            if let Some(r) = &report {
                self.record_reload(r);
            }
        }
        let commit = began.elapsed();
        let now = Instant::now();
        #[cfg(test)]
        LOADS_APPLIED.with(|h| {
            if let Some(tx) = h.borrow().as_ref() {
                let _ = tx.send(Applied {
                    saved: l.saved,
                    started: l.started,
                    at: now,
                });
            }
        });
        if overlay {
            // The overlay: every diagnostic of the attempt (none when it
            // all committed).
            let lines = overlay::lines(
                &l.outcome.diagnostics,
                &l.outcome.sources,
                &l.outcome.unreadable,
            );
            let errors = l.outcome.errors();
            self.overlay.set(
                if errors > 0 || !l.outcome.unreadable.is_empty() {
                    lines
                } else {
                    Vec::new()
                },
                now,
                &self.inst,
            );
        }
        if let Some(r) = report.as_ref().filter(|_| !deferred) {
            for n in &r.notices {
                log::info!("{n}");
            }
            // Kept-over-a-new-default cells (with their `[reset]`),
            // renamed or retyped cells reset, cancelled `await`s:
            // overlay rows, after the same quiet period.
            self.overlay
                .note(overlay::report_lines(r), Instant::now(), &self.inst);
        }
        if !l.outcome.diagnostics.is_empty() {
            log::warn!(
                "{}",
                render(&l.outcome.diagnostics, &l.outcome.sources, Style::Plain)
            );
        }
        self.watch_settings();
        let mut ev = reload_event(&l, report.as_ref(), commit);
        if l.outcome.errors() == 0 {
            // What the running config is warned about now (none: the
            // earlier warnings are resolved).
            self.warnings = ev["diagnostics"].as_array().cloned().unwrap_or_default();
        }
        ev["deferred"] = json!(deferred);
        if !self.unheard.is_empty()
            && let Some(k) = ev["kept_over_default"].as_array_mut()
        {
            // Kept when no socket watcher was there (the boot's persisted
            // cells): the socket's watchers and the event sink hear them
            // here.
            if let Json::Array(cells) = kept_json(&std::mem::take(&mut self.unheard)) {
                k.splice(0..0, cells);
            }
        }
        let clients = std::mem::take(&mut l.clients);
        self.events
            .push((ev, l.saved.unwrap_or(l.started), clients));
        if deferred {
            self.deferred = Some(l);
        }
    }

    /// Give the worker the files the program now reads: its settings
    /// files, the wallpapers and palette files its theme read (a
    /// wallpaper's link target is watched too), and (M6) the local files
    /// its `image`s, `svg`s and `lottie`s draw.
    pub(super) fn watch_settings(&mut self) {
        let (images, imports) = self.inst.theme_files();
        let assets = self.inst.asset_files();
        let files: Vec<(PathBuf, Role)> = self
            .inst
            .settings_files()
            .into_iter()
            .map(|f| (f, Role::Settings))
            .chain(images.into_iter().map(|f| (f, Role::Wallpaper)))
            .chain(imports.into_iter().map(|f| (f, Role::Other)))
            .chain(assets.into_iter().map(|f| (f, Role::Asset)))
            .collect();
        if files != self.watched {
            self.watched = files.clone();
            if let Some(j) = &self.jobs {
                let _ = j.send(Job::Referenced {
                    files,
                    settings: self.inst.settings_sources(),
                    at: std::time::SystemTime::now(),
                });
            }
        }
    }

    /// Where runtime fault `e` is in the source, `bar.strand:3:5`.
    fn fault_at(&self, e: &strand_compiler::instantiate::RuntimeError) -> Option<String> {
        let (file, span) = (self.build.sources.get(e.file?)?, e.span?);
        let (l, c) = overlay::line_col(&file.text, span.start);
        Some(format!("{}:{l}:{c}", file.name))
    }

    /// After a step: send the reload events it drew (and answer the
    /// clients waiting for a reload), report runtime faults.
    pub(super) fn after_step(&mut self, update: &strand_compiler::instantiate::Update) {
        self.lock_faults(&update.errors);
        for e in &update.errors {
            // A password's value read by a failing expression is never
            // printed (`lock::Secrets`).
            let message = self.secrets.redact_fault(e);
            log::error!("{message}");
            // A runtime fault freezes its component, outlined red.
            let frozen = self.inst.freeze(e);
            if self.listened() {
                self.broadcast(&json!({
                    "event": "fault",
                    "message": message,
                    "at": self.fault_at(e),
                    "frozen": frozen,
                }));
            }
        }
        for e in &update.recovered {
            let message = self.secrets.redact_fault(e);
            log::info!("recovered: {message}");
            if self.listened() {
                self.broadcast(&json!({
                    "event": "recovered",
                    "message": message,
                    "at": self.fault_at(e),
                }));
            }
        }
        let mut settings = Vec::new();
        for d in &update.diagnostics {
            match d {
                strand_core::Diagnostic::Settings(n) => {
                    log::warn!("{n}");
                    settings.push(n);
                }
                d => log::warn!("{d:?}"),
            }
        }
        let reread = std::mem::take(&mut self.settings_reread);
        if !settings.is_empty() || !reread.is_empty() {
            // Settings files: a bad value kept, a syntax error, a
            // read-only file going to an overlay, a file change shadowed
            // by the runtime overlay (with its `[clear]`). A file read
            // again without its old problem loses its row.
            let rows: Vec<_> = settings.iter().map(|n| overlay::settings_line(n)).collect();
            self.overlay
                .settings_read(&reread, rows, Instant::now(), &self.inst);
        }
        if !settings.is_empty() && self.listened() {
            let texts: Vec<String> = settings.iter().map(|n| n.to_string()).collect();
            self.broadcast(&json!({
                "event": "notices",
                "kept_over_default": [],
                "notices": texts,
            }));
        }
        // Kept values and notices never show a password (`lock::Secrets`).
        let notices = self.secrets.redact_lines(&update.notices);
        let kept = self.secrets.redact_kept(&update.kept);
        for n in &notices {
            log::info!("{n}");
        }
        if !notices.is_empty() || !kept.is_empty() {
            // Persisted cells kept over a changed default at boot (their
            // `[reset]` from the structured record), lowering's warnings.
            let rows = overlay::kept_and_notices(&kept, &notices);
            self.overlay.note(rows, Instant::now(), &self.inst);
            // `strand watch` hears them as they happen; with no socket
            // watcher (at boot), the next reload event carries the kept
            // cells instead, to the socket and the event sink alike, so a
            // D-Bus client that subscribes after the boot hears them where
            // a late `strand watch` does, and each once. The sink still
            // hears the notices now (its `kept_over_default` empty then).
            let heard = self.server.as_ref().is_some_and(|s| s.watchers() > 0);
            if heard {
                self.broadcast(&json!({
                    "event": "notices",
                    "kept_over_default": kept_json(&kept),
                    "notices": notices,
                }));
            } else {
                // Without the kept cells' own prose: the reload event
                // names them.
                let texts: Vec<&String> = notices
                    .iter()
                    .filter(|n| !kept.iter().any(|k| k.notice() == **n))
                    .collect();
                if let Some(sink) = self.event_sink.as_ref().filter(|_| !texts.is_empty()) {
                    sink.send(&json!({
                        "event": "notices",
                        "kept_over_default": [],
                        "notices": texts,
                    }));
                }
                self.unheard.extend(kept);
            }
        }
        let now = Instant::now();
        for (mut ev, since, clients) in std::mem::take(&mut self.events) {
            ev["timing"]["total_ms"] = json!(ms(now.saturating_duration_since(since)));
            log::info!("{}", ipc::describe(&ev).trim_end());
            if let Some(sink) = &self.event_sink {
                sink.send(&ev);
            }
            if let Some(s) = &mut self.server {
                s.broadcast(&ev);
            }
            // Each `strand reload` (socket or bus) gets the event of its
            // own load.
            for id in clients {
                self.reloaded(id, json!({"ok": true, "event": ev.clone()}));
            }
        }
    }
}

/// A newer deferred load `l` takes in an older one it replaces: the
/// files it named and committed, and whether it was asked for (hard).
pub(super) fn absorb(l: &mut Loaded, old: &Loaded) {
    for f in &old.files {
        if !l.files.contains(f) {
            l.files.push(f.clone());
        }
    }
    for f in &old.outcome.committed {
        if !l.outcome.committed.contains(f) {
            l.outcome.committed.push(f.clone());
        }
    }
    // A deferred hard reload of the same sources has no build of its
    // own: it applies the deferred one.
    if l.outcome.build.is_none() {
        l.outcome.build = old.outcome.build.clone();
    }
    l.requested |= old.requested;
    l.hard |= old.hard;
    l.saved = match (l.saved, old.saved) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    for n in &old.notices {
        if !l.notices.contains(n) {
            l.notices.push(n.clone());
        }
    }
}

/// Cells kept over a changed default, as `strand watch` lists them.
impl Shell {
    /// The cell at `path` (or a field of it) was reset or set over IPC:
    /// it no longer holds the value it kept at boot, so the next reload
    /// event does not list it in `kept_over_default`, as the overlay no
    /// longer does.
    pub(super) fn forget_unheard(&mut self, path: &str) {
        if self.unheard.is_empty() {
            return;
        }
        self.unheard.retain(|k| {
            !(path == k.path
                || path
                    .strip_prefix(k.path.as_str())
                    .is_some_and(|f| f.starts_with('.')))
        });
    }
}

pub(super) fn kept_json(kept: &[strand_compiler::reconcile::KeptCell]) -> Json {
    kept.iter()
        .map(|k| json!({"path": k.path, "shown": k.shown}))
        .collect()
}

pub(super) fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 1e5).round() / 100.0
}

/// An attempt's diagnostics as `strand watch` events list them.
pub(super) fn diagnostics_json(o: &Outcome) -> Vec<Json> {
    o.diagnostics
        .iter()
        .map(|d| {
            // One rendering per diagnostic: a multi-line one cannot
            // shift the others.
            let short = render_short(std::slice::from_ref(d), &o.sources);
            let line = short.trim_end();
            let at = d.primary().and_then(|lab| {
                o.sources.get(lab.file).map(|f| {
                    let (ln, col) = overlay::line_col(&f.text, lab.span.start);
                    json!({"file": f.name, "line": ln, "column": col})
                })
            });
            json!({
                "severity": if d.is_error() { "error" } else { "warning" },
                "code": d.code,
                "message": d.message,
                "help": d.help,
                "at": at,
                "labels": d.labels.iter().map(|lab| {
                    let at = o.sources.get(lab.file).map(|f| {
                        let (ln, col) = overlay::line_col(&f.text, lab.span.start);
                        json!({"file": f.name, "line": ln, "column": col})
                    });
                    json!({"message": lab.message, "primary": lab.primary, "at": at})
                }).collect::<Vec<_>>(),
                "short": line,
            })
        })
        .collect()
}

/// A load as `strand watch` streams it (`timing.total_ms` is filled in
/// when the step that draws it has sent its diff).
pub(super) fn reload_event(l: &Loaded, report: Option<&Report>, commit: Duration) -> Json {
    let paths =
        |v: &[PathBuf]| -> Vec<String> { v.iter().map(|p| p.display().to_string()).collect() };
    let diagnostics = diagnostics_json(&l.outcome);
    let r = report.cloned().unwrap_or_default();
    json!({
        "event": "reload",
        "requested": l.requested,
        "hard": l.hard,
        "files": paths(&l.files),
        "committed": paths(&l.outcome.committed),
        "held": paths(&l.outcome.held),
        "unreadable": l.outcome.unreadable.iter().map(|(p, e)| json!({"file": p.display().to_string(), "error": e})).collect::<Vec<_>>(),
        "from_cache": l.outcome.from_cache,
        "classes": r.classes.iter().map(|c| c.name()).collect::<Vec<_>>(),
        "kept": r.kept,
        "kept_over_default": kept_json(&r.kept_over_default),
        "reset": r.reset.iter().map(|(c, w)| json!({"cell": c, "why": w})).collect::<Vec<_>>(),
        "ambiguous": r.ambiguous,
        "notices": r.notices.iter().chain(&l.notices).collect::<Vec<_>>(),
        "restarted": r.restarted,
        "cancelled": r.cancelled,
        "timing": {
            "watch_ms": l.saved.map(|s| ms(l.started.saturating_duration_since(s))),
            "compile_ms": ms(l.outcome.compile_time),
            "commit_ms": ms(commit),
            "total_ms": Json::Null,
        },
        "diagnostics": diagnostics,
    })
}

impl Shell {
    /// Whether an event reaches anyone: a bound socket or the event sink.
    fn listened(&self) -> bool {
        self.server.is_some() || self.event_sink.is_some()
    }

    /// Send `event` to the socket's watchers and the event sink.
    fn broadcast(&mut self, event: &Json) {
        if let Some(s) = &mut self.server {
            s.broadcast(event);
        }
        if let Some(sink) = &self.event_sink {
            sink.send(event);
        }
    }
}

/// (build-ready) The most open service diagnostics kept for a later
/// watcher; past it the oldest goes (the log has every one).
const SERVICE_OPEN_MAX: usize = 64;

/// (build-ready) `d` kept in `open`, keyed by its service and message,
/// or (resolved) taken out; (build-ready review) a one-off event's
/// warning (`standing: false`) is not kept.
fn keep_open(open: &mut Vec<(String, String)>, d: &strand_services::ServiceDiagnostic) {
    if !d.standing && !d.resolved {
        return;
    }
    let key = format!("{}\0{}", d.service, d.message);
    open.retain(|(k, _)| *k != key);
    if !d.resolved {
        if open.len() >= SERVICE_OPEN_MAX {
            open.remove(0);
        }
        open.push((key, d.to_string()));
    }
}

#[cfg(test)]
mod open_tests {
    use super::*;

    fn diag(service: &str, message: &str, resolved: bool) -> strand_services::ServiceDiagnostic {
        strand_services::ServiceDiagnostic {
            service: service.into(),
            message: message.into(),
            notice: false,
            resolved,
            standing: true,
        }
    }

    /// (build-ready) An open service diagnostic is kept until it is
    /// resolved, once however often it is said, so a `strand watch`
    /// started after the shell read a broken field still hears of it.
    #[test]
    fn open_service_diagnostics_are_kept_until_resolved() {
        let mut open = Vec::new();
        keep_open(&mut open, &diag("news", "`news.posts`: bad", false));
        keep_open(
            &mut open,
            &diag("rate", "`curl` failed (exit status: 22)", false),
        );
        keep_open(&mut open, &diag("news", "`news.posts`: bad", false));
        // (build-ready review) A one-off event's warning is not kept.
        keep_open(
            &mut open,
            &strand_services::ServiceDiagnostic {
                standing: false,
                ..diag("clipboard", "cannot keep a copied image", false)
            },
        );
        let texts: Vec<&str> = open.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(
            texts,
            [
                "service `rate`: `curl` failed (exit status: 22)",
                "service `news`: `news.posts`: bad",
            ]
        );
        keep_open(&mut open, &diag("news", "`news.posts`: bad", true));
        keep_open(&mut open, &diag("rate", "another", true));
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].1, "service `rate`: `curl` failed (exit status: 22)");
        for i in 0..SERVICE_OPEN_MAX + 5 {
            keep_open(&mut open, &diag("many", &i.to_string(), false));
        }
        assert_eq!(open.len(), SERVICE_OPEN_MAX);
        assert_eq!(open[0].1, "service `many`: 5");
    }
}
