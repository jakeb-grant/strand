# Architecture

How the design in `design.md` maps onto crates, threads and interfaces. This
file fixes boundaries; each crate is free inside its own boundary.

A name in parentheses, such as (lock-int), is a track of
`internal/decisions.md`, which records why that part is the way it is.
M4 or M5 in a heading or label is the milestone of `internal/features.md`
that added the part.

## Threads

| Thread | Crates | Owns | Never does |
| --- | --- | --- | --- |
| Main: render + surface | `strand-render`, `strand-surface` | Wayland connection (calloop), springs, per-frame token evaluation, layout, damage, paint, presentation | Wait on logic, run handlers, evaluate bytecode |
| Logic (`strand-logic`) | `strand-core`, `strand-compiler` (VM, reconciler) | Reactive graph, state, handlers, timers, the live program; the IPC socket and the D-Bus request channel as loop sources; `file` outputs rendered after each tick's diff ("The theming hub") | Touch Wayland or pixels |
| Compiler worker (`strand-compile`) | `strand-compiler` | Parse, check, lower changed modules | Mutate live state (it hands logic a `Program`) |
| Text worker (`strand-text`) | `strand-text` | parley shaping, swash rasterisation (vello_cpu for a colour font's layers), per-scale glyph atlases | Block render: a surface draws its last layout (or a stand-in) until the new one arrives |
| Image worker (`strand-image`, one per renderer; failing to start stops the shell) | `strand-render` (`image.rs`, `media/`) | Image and icon decodes, `svg`/`lottie` file jobs (`ImageStore::load_file`), the idle trim hook; each result pings render | Block render; read a file without a size bound |
| Render timer (`strand-tooltip`) | `strand-render` (`renderer/wake.rs`) | One wake at the latest due time sent (tooltip delay, a stalled surface's exit) | Any work: `Renderer::update` runs on main |
| Watcher (`strand-watch`) | `strand-watch` | inotify watches and polling (decisions.md wave2-watch) | Parse files (it sends paths and hashes) |
| Persist IO (`strand-persist`, one per `PersistStore`) | `strand-core` | Atomic writes of persisted cells, settings edits, overlays, last-good snapshots; announces each through `PersistStore::on_written` | Block logic (failures return as later diagnostics) |
| Services | `strand-services` | The `strand-services` tokio current-thread runtime: async service bodies, the compositor hub and its IPC adapters, the portal and icon-theme followers. `Start::Thread` services on their own threads asleep in `poll(2)` or a PipeWire loop (`strand-audio`, `strand-video`, `strand-clipboard`, `strand-idle`, `strand-outputs`); the process-wide `strand-clipboard-keep` keeper holding a copied value; the hub's `strand-toplevel` Wayland client (joined at the next start or stop and on `Services::shutdown`) | Block logic: patches and events go over channels to `Services::pump` |
| Lock auth (`strand-lock-auth`, first fallback submit to end of lock session) | `strand-auth`, the binary's `run/lock.rs` | The fallback lock's `strand_auth::Client`; each check one blocking PAM conversation within the client's deadlines | Run while no fallback shows; make main wait on PAM |
| GPU (`strand-gpu`, while a device can exist) | `strand-gpu` | wgpu device, vello_gpu, pipelines, promoted swapchains, offscreen passes, readbacks ("`strand-gpu`") | Touch the scene; make main wait while the shell runs (one wait at exit, at most `GPU_SHUTDOWN`, 3 s) |
| Theme quantiser (`strand-quantise`, per `Quantiser`) | `strand-theme` (`image.rs`), driven by `vm/theme.rs` | Wallpaper decodes, palette quantisation and cache; a `strand-quantise-grace` sleeper per torn wallpaper | Run on the logic tick (logic polls, keeps the last palette) |
| Token overlay writer (`strand-tokens`, until idle) | `strand-compiler` (`instantiate/overlay.rs`) | Atomic writes of `tokens.toml`, newest text wins; bounded wait at exit | Block logic (a failure is settings' `WriteFailed` notice) |
| File output writer (`strand-files`) | the binary's `run/outputs.rs` | Each `file` output's bytes (atomic, following symlinks, keeping the mode), its manifest, retries (1 s doubling to 10 s), `run:` (200 ms debounce, one queued, 10 s timeout killing the group, waited on `strand-files-run`); outcomes to logic via a shared list and a ping | Render templates, touch the scene, block logic; it has no channel to main |
| State writer (`strand-state-write`, per `FileWriter`) | `strand-theme` (`writer.rs`) | Batched atomic writes of the last palette and portal settings | Block logic (a failure is a WARN) |
| Introspection asks (`strand-introspect`, per uncached ask; `strand lsp` only) | `strand-introspect` (`Cache::properties_or_ask`) | One D-Bus introspection call, remembered for `TTL` | Block the LSP (it answers from memory or not at all) |
| Action commands (`strand-exec`, one per running command) | the binary's `run/exec.rs` | A declared action's command, or a command output's capture, with its timeout and kill grace | Block logic (results are taken after a tick) |
| Raster helpers (`strand-raster`, scoped to one CPU frame or one filter) | `strand-render` (`raster/`, `offscreen.rs`) | A large frame's cells, drawn in parallel and joined before the frame ends; a large blur's and colour matrix's bands of rows, joined before the filter returns (decisions.md blur-ready) | Outlive the frame or the filter |
| Short-lived waiters | `overlay.rs` (`strand-editor`), services' `custom.rs` (`strand-kill`), `wm/screen.rs` (`strand-screenshot`) | Reap `$EDITOR`; SIGKILL a dropped `permit exec` group after its grace; one screen shot until its frame or `SHOT_WAIT` | Anything but that wait |
| Report writer (`strand-report`, per saved report) | the binary's `report/bundle.rs` | One glitch report's bundle and pruning ("Glitch reports"); outcome via a shared slot and a ping | Touch Wayland, the scene or the rings; block logic or main |

Two library handles have threads the shell does not start:
`strand_watch::PortalSettings` (`strand-portal`; the shell uses
`follow` on the services runtime) and `strand_services::audio::Audio::spawn`
(`strand-pipewire`). Tests and benches spawn unnamed threads.

**Channels are the only coupling between threads**; no lock is shared on
a hot path.

- **Logic → render**: one `SceneDiff` per tick, carrying besides its ops
  `layout_seen` (the last layout batch logic took in), `reduced_motion`,
  `press: Option<u32>` (`run::PressCause`: the serial of the press that
  caused it, or of the last action a handler ran with one, up to
  `GRAB_WINDOW` after; the host marks each popup the diff opens with it,
  `State::set_popup_cause`, so a surface grabs only for its own press)
  and `window_asks: Vec<(NodeId, WindowAsk)>` (applied with
  `State::window_ask(node, ask, press)` after the diff), and `asks:
  Vec<(NodeId, NodeAsk)>` (`results.next()`, `node.focus()`, `node.reveal()`,
  `s.scroll_to(y)`: `Router::observe` keeps them and `Router::settle` does each
  in order on the scene the diff made, a move in flight included, so none is
  lost; a position waits there for its surface's layout, `Renderer::scroll_move`). A diff whose
  `layout_seen` or `reduced_motion` changed is sent even with no ops.
- **Render → logic**: routed input (flags, node events, two-way writes,
  `Renderer::take_scroll_facts` as `ToLogic::Scroll` for `s.scroll_y`, only
  for nodes it is read of (`Prop::Watch` with `scroll`),
  `Intent::SelectedIndex { list, index, moved }` as
  `ToLogic::SelectedIndex` for `results.selected_index`, sent when the
  place or `moved` (the user moved it since the list last started)
  changes, and after each start the router is given, changed or not;
  `Instance::set_selected_index(list, index, moved)`), layout facts
  (`Renderer::take_layout_facts`, changed boxes of `Prop::Watch` nodes,
  sent as `ToLogic::Layout { seq, sizes }`) and pointer facts
  (`Renderer::take_pointer_facts`, sent as `ToLogic::Pointer`, applied
  with `Instance::set_pointer`). The host feeds render the pointer after
  routing (`Renderer::pointer_input`) and hands facts over before the
  event's intents; every `LoopHost`, eval's too, does so through
  `facts()`, so a replay orders them as the shell does. While the left
  button is held the frame of reference is the press's, so a drag does
  not feed back. Render holds a frame whose layout resized a
  `watch: query` node until logic echoes the batch in `layout_seen`, or
  for `QUERY_WAIT` (`Renderer::set_query_wait`; zero offline), so
  container queries settle inside the frame.
- **Windows**: `SurfaceHost::window_state(surface, &ToplevelState)`
  reports each configure that changes the window's state; the host
  passes the sized axes to `Renderer::set_window_sized`, the bounds to
  `set_surface_bounds`, `ToplevelState::framed` (tiled, maximized or
  fullscreen: no shadow overhang, the buffer its box; window-edge) to
  `Renderer::set_window_framed`, and changed states to logic as `NodeFlag`s
  (`Focused`, `Maximized`, `Fullscreen`, `Tiled`, `Decorated`) on the
  root, so an interactive resize wakes no logic.
  `SurfaceHost::window_closed` precedes the compositor-close
  `ClickAway`.
- **Cursor**: `SurfaceHost::cursor(surface) -> CursorShape` is pulled
  (answered by `Renderer::cursor`) after pointer frames and paints, and
  set through `ThemedPointer::set_cursor` only when it changes.

`strand run [dir]` (`crates/strand/src/run/`) is this wiring. Input is
routed on main by `strand_render::input::Router` (`handle(&InputEvent,
&mut dyn InputScene) -> Vec<Intent>`; the `Renderer` is the
`InputScene`): hover and press chains, focus, selection, `nav`, `input`
edits, and closing a two-way `open` on Escape, focus loss and
click-away, never a `lock`'s (only `auth` closes one; lock-int review).
A `window` closes only on click-away, its compositor's close
or `WindowAsk::Close`, and the router never writes its root's
`Focused`. `PressAway { node, on }` is a left press on `on` beside the
open `keyboard: exclusive` surface `node`, or on the element the open
popup `node` hangs from: `Instance::press_away` writes `node`'s `open`
false (a popup's `on dismiss` runs too), unless a click on `on` runs a
handler that writes the cell it is bound to, which only logic knows. An `Intent` is `Flag`,
`Event`, `Write`, `SelectedIndex`, `PressAway` or
`Clipboard(ClipboardAsk)`; the binary's host (`demo/host.rs`, `Forward`)
maps them to `ToLogic` and keeps clipboard asks for
`SurfaceHost::take_clipboard_asks`. The host passes each diff to
`Router::observe` before applying it and calls `Router::settle` after.
`NodeEvent` has a variant per input kind (`Click`, `Secondary`,
`Middle`, `Scroll`, `Activate`, `Key`, `Dismiss`, `Drop`); logic
bubbles it to the nearest handler.

**Loading.** `live::Worker::spawn` starts the watcher, boots the
`Loader` (a build, a cached last good one, or none) and starts
`strand-compile`, which sends `live::FromWorker::{Loaded, Settings,
Theme}`; logic sends it `Job::{Reload, Referenced}` (the settings,
wallpapers and imports the program reads). A load that only clears
problems (`Outcome::cleared`) is sent; a repeat on the same files
(`Outcome::repeated`) is not. `on_written` registers Strand's own
writes. While a lock is shown the newest load waits for the unlock.

**The logic thread** owns the runtime, `SchemaHost::real` and the
`Instance`; keeps the error overlay (`overlay.rs`, 250 ms quiet);
freezes faulting components; serves the IPC socket (`ipc/`); loops on
`Instance::step`; and sleeps in its own calloop loop until a message,
the runtime's wake ping, `Wake::deadline`, or `Wake::wall` on a
`CLOCK_REALTIME` timerfd (`TFD_TIMER_CANCEL_ON_SET`). Without
`STRAND_MOCK` it runs the real services (`Real::start` registers every
builtin behind a composite host whose fallback is the `SchemaHost`),
calls `Services::pump` after every sleep, before the step, holds a
reader of `system` (render needs `system.reduced_motion`), seeds
`system` with the values it last kept in the state directory (written
back on a `strand-state-write` thread), and the first frame waits up to
100 ms (`Services::wait_ready`).
`STRAND_MOCK=desktop|acceptance` runs a mock desktop (`mock.rs`; the
latter with a frozen clock) and accepts the IPC `mock` command.

**Memory.** After a structural diff, logic and main each force one
allocator collect 500 ms after their last wake, at most 5 s after it
(`run::trim::Trimmer`, `mi_collect(true)`); otherwise each trims inline
at most once per 5 s, never while `Renderer::in_motion()` (decisions.md
wave4-exitMemory). The text and image workers run the same hook as their
queues drain (`set_idle_hook`, ruled by `strand_text::HookGate`, so an
idle worker never wakes). The services runtime ends an idle
blocking-pool thread 500 ms after its last task
(`client::BLOCKING_KEEP_ALIVE`). The memory budget rests on the root
`Cargo.toml`'s `[profile.release.package]` opt-levels (decisions.md
m5-speed-profile), which packagers' profiles do not carry, so packages
build from the workspace. `budgets.rs` holds `.text` to 31,195,136 B
(27,262,976 B without the GPU backend; re-bases are dated decisions.md
entries). Every program strand starts gets back the inherited THP
setting (`strand_services::child`).

**Shutdown.** SIGINT, SIGTERM (a `signalfd`; the signals are blocked in
every thread) and the compositor going away send `ToLogic::Shutdown`;
main joins logic, which unmounts, runs `Runtime::shutdown` and drops its
stores, so debounced writes reach the disk.

`crates/strand/src/run/`: `mod.rs` (messages, the main thread, `run`),
`logic.rs` (`Live`, logic's loop), `sleep.rs`, `shell.rs` (`Shell`:
commits, IPC requests, watch events), `request/` (one module per IPC
command), `lock.rs`, `feeds.rs`, `lists.rs`, `gpu.rs` (`GpuHost`),
`outputs.rs`, `exec.rs`, `record.rs`, `trim.rs`, `tests.rs`.

**IPC** (`crates/strand/src/ipc/`, types in `strand_core::ipc`): a Unix
socket (`socket_path()`), newline-delimited JSON. A request `{"v": 1,
"cmd": …}` gets one line, `{"ok": true, …}` or `{"ok": false, "error":
…}`; an unknown `cmd` or newer `v` is refused without closing the
connection. Commands: `set`, `reload` (answered once committed or held;
`"deferred": true` while locked), `reset`, `watch` (then one `reload`,
`notices`, `fault` or `recovered` event per line) and those in "M5 interfaces". A
new watcher first gets a `notices` event with the running config's
check warnings, when it has any. A reload event's `total_ms` runs from
the watcher's last event behind the save to the send of the diff
holding the reload. A client that cannot take its output gets a write
source on the logic loop; one that left more than 1 MiB unwritten at
the last flush is dropped when another line is queued (lines queued in
one loop turn never count against it), and a line of any size is queued
whole (decisions.md ipc-large-answer, audit-ipc-turn-backlog).

**M4 additions.** The GPU thread, promotion and hand-off are in
"`strand-gpu`".
- `ToLogic::ListWindow { list, first, count }` (from
  `Renderer::take_list_windows`, applied with
  `Instance::set_list_window`); `ToLogic::LockState(LockState)` feeds
  `lock_shown`.
- **The lock in the binary.** While a lock is shown, main outlives logic:
  logic ending or hanging (`ToLogic::Beat(seq)` 1 s after the last
  answer, 3 s to answer), SIGTERM, a runtime fault inside the lock, the
  text worker stopping, `auth` failing, `finished` after `locked`, no
  `lock` open, or no first frame within 1 s of its first content surface
  (none while no output exists) leave the session locked and
  show `strand_render::lock_fallback`. Its checks run on
  `strand-lock-auth` (`Checker`) and answer as `LockMsg::Checked`; each
  carries its lock session (`LockScreen::session`,
  `AuthConfig::session`), and a verdict for an ended session is dropped.
  `lock::Guard::wire` connects `AuthConfig::sink` and `failed` before
  calling `State::enable_session_lock`, and tells `auth` through
  `auth::LockSignal` whether a lock is shown and when input wakes it;
  `lock::LockScreen` forwards `SurfaceHost::lock_changed` as
  `ToLogic::LockState`. SIGINT and SIGTERM end `strand
  run` only while no lock is shown. Faults are injectable under the
  `faults` feature (`STRAND_FAULT`) for `tests/lock.rs` (lock VM only).
  (lock-polish) `auth`'s token goes to `State::unlock_after_exit`, the
  fallback's to `State::unlock`; while the lock plays its way out
  (`State::lock_leaving`) `Guard::check` counts no fault, heartbeat or
  first-frame deadline and tells `auth` no lock is shown.
- A marker, `$XDG_RUNTIME_DIR/strand-<display>.locked`, exists from a
  lock being asked for until none is asked for or held; a strand started
  while it exists locks at once with the fallback.
- **Redaction.** While a `type: password` input is mounted, every
  runtime fault that can carry values is logged and streamed as
  `<redacted>`; otherwise known values are replaced, and a message is
  redacted whole when any 4-byte run of one remains (lower-cased,
  escapes undone). Known values are the inputs' current ones and the
  newest four replaced (`lock::Secrets`, zeroized); values under 4 bytes
  are never matched. A password input is mounted while strand-compiler's
  `Instance::is_password_input` says so: `Secrets` prunes by it after
  each step, since a `Remove` names only a removed subtree's top.
  (public-release) An input that was `type: password` at any time since
  it mounted counts as one until it unmounts (`Emitter::passwords`,
  and `SceneTree::is_password` on the drawing side): a "show password"
  switch changes how it is drawn and not what is in it.
  Residual risk: a password typed into a config's field is ordinary
  text in the process while the field holds it (the VM's value, the
  scene's prop, the inspector's own list), and up to four recent ones
  outlive the lock in memory. (public-release review) From the first
  lock or password field shown, strand sets its own soft `RLIMIT_CORE`
  to 0 (`strand_services::child::core_off`; a program it starts gets
  the inherited limit back), so a crash leaves no core dump holding
  them where the limit is honoured: a file pattern, and
  systemd-coredump. The unit sets no `LimitCORE=0`: every app opened
  from the shell would inherit it.
- **Supervisor.** If the process dies while locked, the compositor keeps
  the session locked with no password field until strand starts again;
  strand ships no supervisor, so a session using the lock must run one.
  `tests/lock.rs::a_supervised_strand_dying_while_locked_keeps_the_session_locked`
  runs the unit below, read from this file. A user unit for it:

  ```ini
  [Unit]
  Description=Strand shell
  PartOf=graphical-session.target
  After=graphical-session.target
  StartLimitIntervalSec=0

  [Service]
  ExecStart=%h/.cargo/bin/strand run
  Restart=on-failure
  RestartSec=100ms
  RestartSteps=5
  RestartMaxDelaySec=2s
  TimeoutStopSec=10
  KillMode=process
  OOMPolicy=continue

  [Install]
  WantedBy=graphical-session.target
  ```

  `ExecStart` needs an absolute path (systemd does not search `$PATH`).
  `StartLimitIntervalSec=0` keeps a crash loop from ending the lock's
  way out (`tests/lock.rs::the_supervisor_gives_up_as_systemd_does_unless_the_unit_lifts_the_limit`);
  the delay growing from 100 ms to 2 s is the brake instead.
  Strand does not end on SIGTERM while the session is locked, so
  `TimeoutStopSec=10` is how long a power-off from the lock screen
  waits for it (systemd's own is 90 s).
  (public-release) A launched app is double-forked and not given a
  systemd scope, so it stays in the unit's control group:
  `KillMode=process` keeps a restart of strand from ending every app
  opened from the shell, and `OOMPolicy=continue` keeps one of them
  running out of memory from stopping strand. What strand starts for
  itself ends with it all the same (`PR_SET_PDEATHSIG` on listeners and
  calls, the closed socketpair for `strand-auth`). `site/start/running.md`
  gives the same unit, held to this one by the test.
- The PAM helper is a process: the `strand-auth` binary, fork+exec'd
  over a socketpair by `strand_auth::Client`, one per lock session,
  respawned when it dies, with `child::restore_in_child` as `pre_exec`.
  Only it links libpam.
- **Media feeds.** Spectrum bins and thumbnail frames are produced off
  main and reach render through the binary (`Renderer::feed`,
  `feed_frame`); render says which fed nodes a painted surface drew
  (`take_feed_demand() -> Option<Vec<FeedDemand>>`, none under
  `reduced_motion`) and producers run only for those (`run/feeds.rs`,
  one `audio::tap_levels` per visible spectrum).

## Crate graph

Each line is a crate's normal dependencies on other Strand crates, read from
its `Cargo.toml`; a dependency flows only down this list, and `?` marks an
optional one.

```
No Strand dependency:
  strand-scene            shared vocabulary: ids, geometry, colour, scene protocol, Painter,
                          key patterns and text markup (shared by checker, VM and render)
  strand-core             the reactive graph; its `ipc` (serde_json) is shared by
                          strand, strand-services and strand-dev; its `command`
                          (which program a command runs past `stdbuf`/`env`) by
                          strand-compiler's `permit exec` and the runtimes' headlines;
                          its `limits` (memory and processor time) hold `strand check`,
                          `strand fmt` and `strand-dev lsp`, which read configs nobody
                          has trusted yet
  strand-watch            EventSink, CompositorEvent; portal follow
  strand-fuzzy            nucleo's matcher wrapped
  strand-icons            the icon theme lookup
  strand-introspect       D-Bus introspection; zbus, tokio and log only
  strand-services-macros  #[service], #[derive(Store, Data, Call)]
  strand-services-schema  the builtin services' schema texts, and the
                          runtime's bounds the eval sandbox mirrors
                          (`POLLED`; `RING_LINES`, `RING_BYTES`: an
                          action's `lines`)
  strand-auth             lib: wire protocol, Client, UnlockToken (libc, zeroize)
                          bin: the PAM helper, the only code that links libpam
  strand-fake-wayland     (tests only; publish = false) a fake compositor
  strand-test-support     (tests only; publish = false; std alone, no Strand
                          crate) deadlines, short private directories, a
                          headless sway, a private session bus
  tree-sitter-strand      the grammar

Rendering and surfaces:
  strand-text     -> strand-scene
  strand-theme    -> strand-scene   (palette schema, material(), importers;
                                     colour maths in strand-scene)
  strand-gpu      -> strand-scene
  strand-render   -> strand-scene, strand-text, strand-icons, strand-gpu?
  strand-surface  -> strand-scene, strand-auth   (layer-shell, xdg toplevels,
                     shm, damage submit, input, frame timing; the unlock gate)

Language and services:
  strand-compiler -> strand-core, strand-scene, strand-theme, strand-fuzzy
  strand-services -> strand-core, strand-watch, strand-auth (`auth`),
                     strand-fuzzy (`apps.search`, the matcher `xs.fuzzy` uses),
                     strand-icons (apps' icons, the renderer's lookup),
                     strand-introspect, strand-services-macros, strand-services-schema

Binaries:
  strand          -> strand-scene, strand-core, strand-watch, strand-icons,
                     strand-introspect, strand-auth (`strand-lock-auth`),
                     strand-text, strand-theme, strand-gpu?, strand-render,
                     strand-surface, strand-compiler, strand-services
                     It wires them; its ServiceHost adapters join strand-services'
                     stores to strand-compiler's VM. It has a [lib] target for
                     plugin binaries. strand-auth's `Client` owners pass
                     `child::restore_in_child` as `pre_exec`.
  strand-dev      -> strand-compiler, strand-core, strand-services-schema,
                     strand-introspect   (LSP, inspector; `strand` never links it)

The site:
  strand-site     -> strand-compiler, strand-dev, strand-scene, strand-theme,
                     tree-sitter-strand   (the generator; a developer tool, never
                     shipped)
  strand-web      -> strand-compiler, strand-core, strand-icons, strand-render,
                     strand-scene, strand-services-schema, strand-text
                     (the render path in a browser, cdylib + rlib; never on
                     strand-surface; no `gpu`, `shaders` or `eval-hooks`)

Dev-dependencies, tests only:
  strand-compiler ~> strand-render, strand-scene, strand-text
  strand-render   ~> strand-compiler, strand-core, strand-theme
  strand-surface  ~> strand-fake-wayland, strand-render, strand-text
  strand-services ~> strand-fake-wayland, strand-icons
  strand-watch    ~> strand-compiler
  strand, strand-auth, strand-compiler, strand-core, strand-gpu,
  strand-introspect, strand-render, strand-scene, strand-services, strand-surface,
  strand-theme, strand-watch and eval's tests ~> strand-test-support
  strand-dev      ~> strand-render, strand-scene, strand-services, strand-text,
                     tree-sitter-strand
  strand-web      ~> strand-site

eval/ (strand-eval)  the animation evaluation sandbox, its own workspace; it
                     uses strand-compiler, strand-core, strand-fake-wayland,
                     strand-gpu, strand-icons, strand-render, strand-scene,
                     strand-services-schema, strand-surface and strand-text,
                     strand-theme in its tests, and nothing under crates/
                     depends on it
```

`strand-scene` has no heavy dependencies: render and surface build
without the language, and the language without pixels; only their tests
meet (the dev-dependencies above).
`strand_scene::placement` is the pure half of the compositor side
(`LayerConfig`, `WindowConfig`, `PopupConfig`, `popup_shift`; no
Wayland), re-exported as `strand_surface::placement`.

**wasm** (docs/live-examples.md). The render path's monotonic clock is
`strand_scene::time::Instant` (web-time's on wasm, std's natively), so
every signature taking an `Instant` follows; the wall clock is
`strand_scene::time::system_now()`. `scripts/wasm/lint.sh` (CI's `wasm`
job) fails any call to std's `Instant::now()` or `SystemTime::now()` in
a crate strand-web builds. A host without a file system supplies icon
files through `strand_icons::set_files` (also read by render's
`image::read_capped`).

**`strand-site`** (`site/` to `target/site`) depends on strand-dev,
strand-compiler, strand-scene, strand-theme and tree-sitter-strand. It
renders `site/*.md`, `docs/guide/*.md` and the generated reference
(`strand_dev::reference::pages`) to relative-link HTML plus a search
index and llms.txt markdown copies (`llms.rs`), and fails, writing
nothing, on a dead link, an example that does not check clean or is not
formatted, a text colour under 4.5:1, a `site/claims.toml` claim its
page or source does not bear out, a stale CLI capture, or example media
not tied to their scenario, dark twin and approved recording. A claim's
source is `path "snippet"`, a quote of at least 8 characters that must
occur in the file with whitespace runs as one space, `path.md#heading`,
or a bare `path`; `path:line` fails, naming the claim, since it only says
a line is in range. Figures
are eval scenarios (`eval/scenarios/docs/`) rendered by
`scripts/site/media.sh`; the generator never runs the renderer. CI's
`deploy` job uploads the site to Railway (deploy/railway/README.md).
The site also serves the installer, `scripts/install.sh`, at
`/install.sh` (`strand_site::INSTALLER`; docs/development.md,
"Releasing").

**`strand-fake-wayland`** is a test fixture: no root crate depends on it
outside `[dev-dependencies]`. It serves what strand-services' wm,
capture and clipboard clients and strand-surface speak, records each
commit (`Fake::commits`) and can present only at refreshes the test
sends (`SurfaceGlobals::vblank`); `src/lib.rs` lists the globals. It
posts the protocol errors a compositor kills a client for when popups
are destroyed or grab out of order, a buffer comes before the first
`ack_configure` or is not a multiple of its scale
(`tests/protocol_errors.rs`).

**`eval/`** (`strand-eval`; docs/eval.md) runs scenarios on a virtual
clock against `Renderer` and the logic VM, through
`strand_render::host_loop` as the shell's main thread does. As its own
Cargo workspace, root `--workspace` builds and feature unification
never see it; it pins the root's lock versions
(`scripts/eval/check-lock.sh`), profiles and lints (`eval/tests/drift.rs`).
`scripts/eval/check-isolation.sh` checks that no `crates/*/Cargo.toml`
names `strand-eval`, `eval/` or `eval-hooks` (strand-render's
`[features]` aside), that root resolution never enables `eval-hooks`,
that every `cfg(feature = "eval-hooks")` is in strand-render, and that
strand-fake-wayland is only a dev-dependency. Its surface leg drives
`strand_surface::SurfaceManager` through its public interface only;
strand-surface has no eval-only code.

**`strand-auth`** is the lock's whole security boundary: its lib depends
on `libc` and `zeroize` only, its binary adds a hand-written PAM FFI.
The lib holds the framed protocol (`protocol`, version 2), a blocking
`Client` (`new(helper, pre_exec: fn())`, `converse`, `submit`,
`submit_saying`), `answers() -> (Answers, Inbox)`, zeroizing
`Password`, `Verdict { Unlocked(UnlockToken), Denied, Failed }`.
`UnlockToken` is minted only by `Client` from a success reply, `Send`,
neither `Clone` nor constructible elsewhere; strand-surface releases a
session lock only for one. No deadline runs while PAM holds no
password (it may wait on a reader); once it has one it must send a frame
within the timeout (30 s), and a password must be answered within
`LIMIT_FACTOR` (3) timeouts; a missed deadline or bad frame kills the
helper and its children. The PAM service is `strand` when libpam will
read its file, else `login` with a one-time warning (`choose_service`);
every other PAM error fails closed. The `faults` feature (never in
default or release builds) adds `STRAND_FAULT` and a private PAM
confdir for tests.

**`strand-gpu`** holds every GPU crate (wgpu, vello_gpu, naga through
wgpu); its only Strand dependency is `strand-scene`. `strand-render`
depends on it under `gpu` and lowers its display lists into
`strand-gpu`'s frame type, so the GPU crate never sees render's types.
`strand-surface` hands out raw Wayland handles under `gpu` and never
depends on it; the binary owns the thread and joins the three
(`run/gpu.rs`). `strand-compiler`'s `shaders` feature uses naga at
wgpu's version (a second version in `Cargo.lock` is a merge blocker).
The binary's default `gpu` feature enables render's and surface's `gpu`
and the compiler's `shaders` (which `strand-dev` also turns on, so the
LSP checks shaders); with `--no-default-features` it links
none of wgpu, vello_gpu, naga or libwayland-client, which the CPU-only
`.text` gate measures (27,262,976 B).

```
strand-scene <── strand-gpu (wgpu, vello_gpu, vello_common, raw-window-handle)
                   ^
                   strand-render [gpu]      strand-surface [gpu]: raw handles,
                   strand (binary) [gpu]       wayland-backend client_system
strand-compiler [shaders] ──> naga (check-time; same version as wgpu's)
```

**`strand-fuzzy`** is the one fuzzy matcher, `Fuzzy`: nucleo-matcher
wrapped, with ranges in characters. `apps.search` uses it on the services
runtime and `xs.fuzzy` on the logic thread, so they rank and mark alike.
It depends on no Strand crate and builds for wasm, so the compiler can
link it; the `Range` record each builds from its ranges stays its own.

**`strand-icons`** is the Icon Theme Specification lookup (`lookup`,
`resolve`, `exists`, `invalidate`, `set_desktop_theme`), used by the
renderer and the `apps` service. It has no dependencies, so `strand
run` names the config's `icons/` folder (`set_config_icons`, tried
before the theme) and watches it (`live::config_icons_source`);
`strand_services::icon_theme::spawn` follows the portal's icon theme.
`xml::scan` is the one bounded pass over XML from outside (its size, its
depth, its entities): the services read `from file` and `from exec` XML
through it, and the renderer an SVG before `usvg` parses it.

**`strand-introspect`** reads properties and methods from D-Bus
introspection (`properties_on`, `members_on`; blocking `properties`
and `methods` with a 2 s bound over one kept connection per bus;
`Cache<T>` remembering answers for `TTL`, 10 s). A `Property` carries
its `emits: Emits` (`True`, `Invalidates`, `Const`, `False`), read from
the `EmitsChangedSignal` annotation on the property or its interface
(dbus-unfollowed). `from dbus` services
are checked against it (`strand check`, the loader, the LSP, whose
`check::dbus::Introspect` answers `None` while a question is out) and
the running service binds its actions' methods with it.

### `strand-render` module map

Large files are directories of modules so parallel work owns disjoint
files; each `mod.rs` re-exports what the crate uses.

- `renderer/`: the `Renderer` (`mod.rs`), frames and damage
  (`frame.rs`), the timer (`wake.rs`), text slots (`text.rs`), layout,
  size springs and flattening (`layout_pass.rs`), facts (`facts.rs`,
  `pointer.rs`), diffs (`apply.rs`), surface specs (`specs.rs`;
  `resize_share` is public for `crates/strand/tests/resize_parity.rs`),
  `surfaces.rs`, `pose.rs`, `lists.rs`, `tooltip.rs`, `swap.rs`,
  `summary.rs`, `feed.rs`, `assets.rs` (local files a config draws,
  read again when saved), `backend.rs` (the GPU backend: promotion,
  lowering, `shader` passes), `probe.rs`.
- `media/` (graph, spectrum, animated images, `svg`, `lottie`,
  thumbnails), `promote.rs`, `canvas.rs`, `flatten/` (display lists),
  `raster/`, `anim/` (springs, poses, keyframes, stagger, `morph:`
  across surfaces via `Renderer::set_surface_origin`, which the
  binary's host calls from `SurfaceHost::surface_placed`), `effects/`,
  `backdrop.rs`, `shapes/`, `layout/`, `inspect/`, and top-level files,
  among them `cache.rs`, `layers.rs`, `offscreen.rs`, `clock.rs`,
  `time.rs`.
- `lock_fallback.rs`: the built-in fallback lock, drawn with no text
  worker (PAM's text in its own bitmap font; `LockFallback::set_message`).
- `host_loop.rs` (public as `strand_render::host_loop`): the loop's
  reactions and the `LoopHost` and `LoopSync` traits, run by the shell's
  main thread and `eval/`'s driver ("Render loop").
- The `eval-hooks` feature, enabled only by `eval/`, adds the probe and
  changes nothing a frame draws (but for a test-only damage mutant):
  `strand_render::probe` (`FrameTrace` per `Painter::paint`,
  `NodeTrace` per drawn or hidden node; fields in `probe.rs`, built in
  `flatten/probe.rs` without sampling motion), the trace and text-hold
  switches (`set_frame_trace`, `take_frame_traces`,
  `set_text_hold_with`, `held_text`, `release_text`), the `redraw`
  check's read-only repaints (`set_keep_frames`, `repaint_fresh`,
  `fresh_gpu_frame`, `repaint_unblended`) and `set_damage_inset`. Only
  `eval/` consumes them.
- Virtual clocks, on every build, for hosts on their own clock (eval,
  strand-web; never the shell): `Renderer::set_now(Option<Instant>)`,
  `Renderer::take_inline_shaped()` and `Router::set_now`. They change a
  frame only through the time they set (decisions.md live-examples).

## M5 interfaces

The interfaces of IPC, the inspector, the handler input context and
plugins (decisions.md m5-owner, m5-core, m5-ipc, m5-inspect,
m5-platform, m5-plugins).

**Which program a command runs, in `strand-core`**
(`strand_core::command::program_at`, `program`; decisions.md
proc-permit): the item past a leading `stdbuf` with buffering options
alone or an `env` with harmless `NAME=value` items alone, both as bare
words or `/usr/bin/…`/`/bin/…`. strand-compiler checks that program
against `permit exec`; strand and strand-services name it in a failing
command's headline (``"`rsync` failed (exit status: 23)"`` for
`["stdbuf", "-oL", "rsync", …]`). One rule, pure and wasm-clean, in the
one crate both sides already depend on.

**IPC protocol in `strand-core`** (`strand_core::ipc`): request, answer
and event types and their JSON-line codec; no I/O, no threads. The
binary (server and CLI), strand-services (D-Bus) and strand-dev
(`strand-dev inspect`, through a direct `strand-core` dependency) all
name them.
- `socket_path()` (`$STRAND_SOCKET`, else
  `$XDG_RUNTIME_DIR/strand-<display>.sock`) and
  `strand_core::persist::state_dir()` (`$STRAND_STATE_DIR`, else
  `$XDG_STATE_HOME/strand`, else `~/.local/state/strand`) are the one
  rule for finding a shell and its state. `child::child_env` removes
  them, and greetd's `GREETD_SOCK` (`child::INSTANCE_VARS`), from every
  program the shell starts.
- Version 1 also has `get{path}`, `toggle{path}`, `call{target, args}`,
  `clear{path}`, `report{save?}` ("Glitch reports"), `export{kind,
  template?, name?}` ("The theming hub"), `inspect.pick{on}`,
  `inspect.node{id}`, `inspect.dump{surface?}`,
  `inspect.highlight{id?}`, `inspect.flash{on}` and `reset{node}`
  (`Instance::reset_subtree`). Node ids are node refs; `call`'s `args`
  are strings read by each parameter's type.
- `ipc::parse` reads `set`, `reload`, `reset`, `watch` and `mock` and
  hands the rest to `ipc::parse_m5`; a `reset` with only a `node`
  resets the subtree, one with both resets the path, one with neither
  hears "`reset` needs a `path`". A command a transport does not
  serve is answered as unknown (`not_served`).
- `get` reads what `set` writes (exported values, settings fields, token
  overlays, and (dictionary) one dictionary entry, the rest of the path
  after a dictionary one key: `Instance::get`/`set`/`set_text`/`toggle`
  share `Instance::path_to`; a dictionary is an object in `get`'s
  answer). `call` reaches service-level actions only. `toggle` is bool
  only. Token paths are spelled `$accent`.
- `MAX_LINE` (64 KiB) bounds requests; an answer is delivered whole,
  whatever its size: the connection's 1 MiB queue drops a client only
  when the last flush left that much unread and another line is queued,
  or when 16 MiB is queued for it at all (one loop turn's pipelined
  answers) (decisions.md ipc-large-answer, audit-ipc-turn-backlog).
- **The D-Bus name**: `DBUS_NAME` (`io.github.jakeb_grant.Strand`), bus
  and interface name, object path `/`; its only spelling (a
  strand-services test holds any zbus literal equal to it). It may be
  renamed before 1.0.

**Request channel from the services thread to logic** (`IpcRequests`).
- `ipc::channel(wake) -> (IpcRequests, IpcReceiver)`:
  `IpcRequests::call(request) -> Result<ReplyFuture, IpcClosed>` queues
  an `IpcCall` and calls the binary's wake (logic's sleeper ping), so
  strand-core needs neither calloop nor tokio. Dropping the receiver
  refuses queued and later calls; a `Reply` dropped unanswered completes
  with a refusal, so a caller never hangs.
- Logic answers each through `Shell::request`, as the socket's
  (`Caller::Bus(reply)`), never waiting on the services thread. A bus
  `reload` waits for its load under a client id with the top bit set
  (`BUS_RELOAD`); `watch` is answered as unknown.
- **Events the other way**: logic hands every watcher event to each
  `strand_core::ipc::EventSink` (`Live::events_to`, the front end's),
  whether or not anyone watches; `Shell::broadcast` is the one fan-out.
  A sink runs on logic and must not block.
- **The D-Bus front end**: `strand_services::ipc_bus::spawn(&Services,
  IpcRequests) -> (FrontEnd, EventSink)`, a task on the services runtime
  with its own session connection, serving until the `FrontEnd` drops;
  logic starts it with the real services. It serves the object before
  asking for the name (`DoNotQueue`); an instance that cannot own the
  name runs without it. Methods return the socket's answer as JSON text
  (refusals as `org.freedesktop.DBus.Error.Failed`): `Get(s)`, `Set(s,
  s)`, `Toggle(s)`, `Clear(s)`, `Reset(s)`, `Call(s, as)`, `Reload(b)`,
  each `→ s`; the signal is `Changed(s event, s data)`. Inspector
  commands, `report` and `export` are socket-only.

**Snapshot hop and the inspector's messages between logic and main**
(`run/mod.rs`, over `Live::to_main`):
- `ToMain::Snapshot { kind, reply: SnapshotId }` → `ToLogic::Snapshot(
  Snapshot { reply, data, bundle })`, for `SnapshotKind::Report`
  (`report::main_part`), `Layout { node }` (`Renderer::node_layout` on
  each of `surfaces_of(node)`) and `Bundle` ("Glitch reports"). Main
  answers between frames and never waits on logic.
- `ToMain::Highlight(Option<NodeId>)`, `ToMain::DamageFlash(bool)`.
- `ToMain::PickMode { on, seq }`; main sends
  `ToLogic::Picked(PickEvent::Picked { surface, node, seq })` on a click
  and `PickEvent::Ended { seq }` when it ends pick mode (an unmap, a
  lock). Logic ignores either when `seq` is not its last.
- (screens-focus) `ToMain::FocusedScreen(Option<String>)`: the
  `Screen.id` of the monitor the compositor names as focused, sent when
  it changes; main calls `State::set_focused_monitor` with that monitor
  (plugged in or remembered), `None` when none is named. Only surfaces
  with `SurfaceSpec::follows_focus` (and the lock's focused content) go
  there.
- Logic names nodes, never surfaces: a `SurfaceId` is main's and a root
  may show on several, so no logic→main message carries one.
- (review) Queues between the threads that a program's reports fill have
  a bound. `Services::pump` takes one service's reports for 25 ms at
  most and wakes the loop for the rest; logic pumps nothing while more
  than 32 diffs wait for main (`run/drawn.rs`, `Live::drawn`); and a
  service that takes what programs send awaits `Cx::room` before the
  next, which waits while more than 64 of its updates are not applied
  (fewer for one whose updates are large, `Cx::room_for`). The bus hands
  `Notify` calls over all the same, so past 16 MiB of them waiting a call
  is answered with an error.
  Input, requests and frames go on meanwhile.

**`strand-compiler` `Instance` inspection** (read-only, never read by
evaluation; `instantiate/inspect.rs`): `identity(node)`,
`cells_of(node)` (with the kept badges), `reset_subtree(node) ->
Result<usize, Error>` (settings untouched), `source_hash(file)`,
`inspect_node(node)` and `dump(root)` (`{"nodes", "files": {name:
blake3}}` over every compiled file). `inspect::node_ref` and
`parse_node_ref` spell a node as `index.generation` (`12.0`). A dump
redacts password inputs by the `Secrets` rule.

**The token overlay layer** (`strand-compiler`).
`Instance::set_token_overlay(path, value)` and `clear_token_overlay`
mirror settings' `set_overlay`/`clear_overlay`: global, persisted in
`tokens.toml` (by `strand-tokens`), taking the token swap path
(design.md, "Reload"). Clearing an unknown name is refused with the
closest name; a stale entry is cleared (`cleared: true`). An unreadable
`tokens.toml` is never written over; a hand edit is read again before
the next write. An overlaid path's origin is
`strand_scene::tokens::OVERLAY_ORIGIN` (`overlay`). A save the overlay
shadows raises `accent: file changed but runtime overlay wins [clear]`.

**`strand-scene`: `TokenTable::provenance(path, scope) ->
Vec<ProvenanceStep>`** walks `TokenExpr::Ref` through the `TokenScope`
chain (the global table, then `set { }` levels outermost first), adding
overlay and contrast-guard steps.

**`strand-render`** (`src/inspect/`, `renderer/summary.rs`):
`Renderer::pick(surface, point)` (topmost node of the last frame; never
on a lock surface), `node_layout(surface, node) -> LayoutInfo`,
`surfaces_of(node)`, `set_highlight` (a 2 px ring on every surface
showing the node) and `set_damage_flash` (each frame's damage, fading
over 300 ms; off costs nothing), drawn as display items after
flattening so both backends draw them; they are the only inspector UI
the shell draws. `Router::set_picking(on, scene)` withholds pointer
events and drags from handlers; `Renderer::pick_input` outlines and
picks, `pick_ended()` drops the outline. Pick mode ends with its
client, the unmap of its surface and a lock; `inspect.pick` and a
node's `inspect.highlight` are refused while locked.
`frame_summary(surface)`: nearest-rank p50/p95/p99 over frames drawn
among the last 600 paints, with `drawn` and `unchanged` counts; a GPU
frame runs to its `Presented` (minus `waited`) plus its GPU run from a
later `Presented`'s `ran`, or to `Pixels`; vsync is not timed. Beside
it, `Renderer::gpu_lost_devices()` and `State::globals()`.

As served: `inspect.pick`, `.highlight` and `.flash` belong to the
client that asked and end with it; one client picks at a time (the
displaced one hears `{"event": "pick_ended"}`), and a pick arrives as
`{"event": "picked", "surface": n, "node": "12.0" | null}`. An answer
to `inspect.pick` means logic has told main, not that main has turned
it on. An outline asked before a lock is hidden while it lasts and
drawn again after the unlock. `inspect.node` adds `layout` (through
the snapshot hop) and, for a
`shader` drawing nothing, `why` (from `ToLogic::GpuStatus`).

**Handler input context** (`strand-compiler`, cross-crate; decisions.md
m5-platform).
- The VM records `InputCtx { surface, serial }` of the event that
  started a handler, for its actions until its first `await`.
  strand-surface tracks press serials (`State::note_press`) and reports
  each through `SurfaceHost::press_serial` before the press; the host
  joins it to the node events a press causes (button press or release,
  key press or repeat, click-away) as `ToLogic::Event`'s `input`.
- `Instance::event_with(node, event, args, input)` sits beside `event`.
  Invocations are numbered from one process-wide counter from 1
  (`ActionCtx::invocation`), kept for the whole run; invocation 0
  (`ActionCtx::default()`) is unordered. The host reads the running
  context with `strand_compiler::vm::action_ctx()`.
- `ActionCtx { input, invocation }` and `InputCtx { surface: u32, serial:
  u32 }` live in `strand_core::action` (re-exported by
  `strand_compiler::vm::host`), so strand-services needs neither the
  compiler nor strand-scene. `ServiceHost::action` and
  `DynService::action` take it last. `Service::ACTIVATION`
  (`#[service(activation = …)]`) names actions that want a token;
  `Cx::activation_token()` reads it.
- The ordering queue (`strand_services::activation`, one for all
  services) asks main for a token through the `TokenSource` given to
  `Services::set_token_source`; the binary queues a `run::TokenAsk` with
  a ping, and main calls `State::activation_token(surface, serial,
  done)` (a callback; `done(None)` at once without
  `xdg_activation_v1`, after 5 s if unanswered).
- **Launches.** A launched program gets the press's token in
  `XDG_ACTIVATION_TOKEN` and `DESKTOP_STARTUP_ID`
  (`apps::spawn_launched`), never the one strand inherited:
  `child::child_env` removes both before every `fork`.
- **Ordering rule.** An action needing a token waits up to 200 ms
  (`TOKEN_WAIT`, a deadline) then goes without one; every later action
  of the same invocation, any service, across `await`s, queues behind
  it. Logic never blocks, and no action is dropped or reordered. An
  action whose service run ended while it waited goes back to logic for
  the run up then, and while that hand-back queue holds anything every
  action joins it at the back.

**`strand-compiler` `Suggestion`** has `title: Option<String>` (`None`:
"Change to `…`"); a zero-width span is an insertion.

**`strand-dev`.**
- `strand-dev inspect` (`strand_dev::inspect::{client, pane, write}`): a
  line-mode terminal client over the socket (`p` pick, `r` reset
  subtree, `e` `$EDITOR`, `set`, `token`, `f` flash, `q`). Write-back
  changes one literal (a prop at the node's own element, or a token in
  the block its provenance names; palettes, the built-in theme and
  overlays refused) only if the file still hashes to `source_hash`. It
  swaps a temporary file in with `renameat2(RENAME_EXCHANGE)` and undoes
  the swap unless the file swapped out is the one hashed, keeping an
  editor's save made meanwhile; `ENOENT` refuses as `Changed`; without
  exchange support it checks just before a plain rename.
  `write::write_with(edit, Swap, hook)` is the test hook.
- `strand-dev reference [dir]` writes `docs/reference/` from the builtin
  and service schemas (never plugin files), touching only pages with
  the generated note; `reference::tests::the_reference_is_current` fails
  on any difference.
- **tree-sitter layout.** `crates/strand-dev/tree-sitter-strand/` is a
  separate package (`publish = false`, listed in `members`):
  `grammar.js`, the committed generated `src/` (`grammar.json`,
  `parser.c`, `node-types.json`, `tree_sitter/`), the external scanner
  `src/scanner.c` that places SEP (decisions.md m5-lsp),
  `queries/*.scm`, `tree-sitter.json`, and Rust bindings exposing
  `LANGUAGE` and the queries. It is strand-dev's dev-dependency only, so
  no runtime binary links it (`strand-site` does, for highlighting).
  `scripts/check-tree-sitter.sh` (CI's lint job and the container, with
  a pinned tree-sitter CLI 0.27.0) regenerates `src/` from `grammar.js`
  (`--js-runtime native`) and fails on any difference.

**Plugins: `strand` has a `[lib]` target.** The module tree lives under
`lib.rs`; `main.rs` is `strand::process_setup!(); fn main() -> ExitCode
{ strand::Shell::builder().run() }`, and the command line is
`src/entry.rs`, reached only through `Builder::run`. A plugin is a
user binary linking `strand` that registers its own `#[service]` types
(git-only, unstable; no dylib is loaded) and writes their schemas to
`$XDG_DATA_HOME/strand/schemas/` (`--write-schemas`), where `strand
check`, `strand run` and the LSP read them. It must copy the
workspace's release profile and invoke `strand::process_setup!()` once
at its crate root (mimalloc, THP off before the first allocation), or
the size and PSS figures do not hold; a library cannot do it alone
(decisions.md m5-w0-harden). The binary reaches the library through the
hidden `strand::cli` module.

**Plugin builder** (decisions.md m5-plugins).
- **Public surface, all of it.** `strand::Shell`, `Shell::builder() ->
  Builder`, `Builder::service::<S: strand_services::Service>(self) ->
  Self`, `Builder::run(self) -> ExitCode`, `process_setup!`, and the
  hidden `cli` and `__process`. Errors are printed, not public types. A
  plugin takes `strand` and `strand-services` from the same git rev.
- **One CLI.** `Builder::run` is the whole command line, so a plugin
  answers every `strand` command against its own schema.
  `--write-schemas` is one call in `entry::main`, not a COMMANDS row;
  the builder is `src/plugin.rs`.
- **Registration.** `service::<S>()` appends a private `Registration`;
  `run` checks the list and stores it in a process-wide `OnceLock`
  (`plugin::extras()`, empty in `strand`) via `plugin::install`.
  `services::schema_with(extras, files) -> Served { schema, unserved,
  warnings }` builds the served schema (`services::served()` is its
  process-wide `OnceLock`, `schema()` is `&served().schema`);
  `Real::start_with(…, extras, served)` adds the extras as `StoreHost`s
  after the builtins; `set_text_with` is `set_text`'s twin. Tests use
  the twins, never the process-wide lists. `Real::served(name)` is the
  one lookup `strand set` and `strand call` use to start a service and
  wait for its first read.
- **The served schema**: builtin texts, linked plugin texts in
  `service` order, then plugin files by name, skipping a file whose stem
  names a linked service. `Schema::extend` is atomic; a file that does
  not apply is skipped with a warning. The fingerprint chains every
  applied text. A service declared only by a file is served by an
  `UnservedHost` over the `SchemaHost` defaults that refuses writes,
  calls and actions with the notice; its first `acquire` raises a
  `ServiceDiagnostic` notice ("`hello` is declared by `<path>` but this
  binary does not serve it; …") which the last `release` resolves; like
  every service diagnostic still open it is sent to a `strand watch`
  that subscribes later (`Shell::service_open`, decisions.md
  build-ready). A
  linked service whose file differs logs "stale; run `<binary>
  --write-schemas`".
- **Schema files** (`strand_compiler::schema::plugins`, std only):
  `dir()` (`$XDG_DATA_HOME/strand/schemas/`, else
  `$HOME/.local/share/strand/schemas/`), `load(dir)` (non-dot
  `*.schema`, regular files, at most 1 MiB, UTF-8), `apply`, `writer`,
  `beyond_its_service` (a text reaching beyond its own service is
  skipped or refused, `PluginError::Schema`). Files are read once per
  process, so a running shell or LSP sees a new file after a restart.
- **`--write-schemas`**: checks each registered service's text applies
  and is documented, then writes `<name>.schema` atomically with the
  header `// strand plugin schema, written by <exe> --write-schemas; do
  not edit` (`<exe>` the canonical `current_exe()`, else `unknown`). It
  removes files this exact path wrote for services it no longer
  registers and lists others untouched. `strand --write-schemas` writes
  nothing.
- **Errors** (`plugin::PluginError`, printed `<binary>: <error>`):
  `DuplicateService`, `BadName` (not `[a-z_][a-z0-9_]*`), `Schema`,
  `Undocumented`, `NoDataDir`, `Write`; the first three fail every
  subcommand before it runs, files never.
- **Process setup check.** `run` warns, naming `process_setup!()`, when
  the heap is not mimalloc's or THP is on (`plugin::setup_warning`).
- **Examples.** `crates/strand/examples/plugin_hello.rs` (a `hello`
  service) and `plugin_bare.rs` (no setup, no services); built by
  `cargo test`, never linked into `strand`.

**Shared dispatch points**: `ipc::parse`/`parse_m5`, `Shell::request`
(`run/request/mod.rs`), `ToMain`/`ToLogic`, `Shell::handle`, `Live`'s
fields, `lib.rs`'s modules and `strand::cli`, and `entry.rs`'s COMMANDS
rows take one-line entries per feature.

## Glitch reports (decisions.md report)

design.md "Reporting a glitch" as interfaces; features.md "Glitch
reports" names the proving tests. No crate gains a dependency: the
record format is in `strand-core`, and every hook is a callback the
binary installs.

**Two rings, one per thread.** Main records input, surfaces, outputs and
late frames; logic records service changes, the config's writes, calls,
actions, reloads and surface roots. Each owns its ring outright, so
nothing is shared or sent until a report asks; both stamp from one
epoch (`flight::epoch()`) and a report merges them by time.

| Ring | Records | Names | Arena | Bytes |
| --- | --- | --- | --- | --- |
| Input (main) | 6,144 × 24 B | 64 × 64 B | 4,096 B | 155,648 |
| Changes (logic) | 1,024 × 24 B | 256 × 64 B | 65,536 B | 106,496 |
| **Both** | | | | **262,144** (256 KiB) |

Each is allocated once, zeroed, when `strand run` starts and never
allocates while recording; records are written on paths that already
run, so no timer, wakeup or flush exists.

**`strand_core::flight`: types and codec only, no I/O, no threads.**
`epoch()`, `now_ns()`, `epoch_unix_ns()`; `RingSpec` (`INPUT`,
`CHANGES`); `Ring::new(spec, which)` with `push`, `merge_motion`,
`merge_text`, `name` (interned, else `NAME_IN_ARENA`), `value` (written
into the arena by a bounded writer; past `VALUE_CAP`, 8,192 B, dropped
and marked truncated), `named_value`, `push_named`, `pause`/`resume`
(a gap), `clear`, and `dump(now_ns)`, the only allocation; `read(&[u8])
-> Result<Dump, FlightError>` (newer versions refused) and
`Dump::entries()`.
- **Records** are 24 bytes, little-endian: `t` u64 (ns since the epoch),
  `kind` u8, `flags` u8 (truncated, redacted, lost, boot value,
  `LOCAL`), `slot` u16, 12 payload bytes with any arena reference
  (`ARef`) at 6..12. Kinds and payloads are the constants in
  `flight::kind` and their docs: input `0x01`–`0x0D`, surfaces and
  outputs `0x20`–`0x31` (a `window`'s configure is `0x27`), changes
  `0x40`–`0x4B`, gaps `0x3E`/`0x3F` and `0x4E`/`0x4F` (why in
  `flight::gap`). A ring keeps no change record whose value the arena
  lapped, so a dump holds a suffix with every value in it.
- **Values** are compact JSON typed by the schema or program; a field
  change is `[old, new]` or shorter `{"e": …}` edits, a keyed one
  `{"d", "r"}` or `{"patch": …}`, an edit's path naming the n-th of an
  XML element's repeated name `name.n` as its JSON's array does; a
  held-back text is `{"~text": N}`;
  (dictionary) a dictionary is an array of `[key, value]` pairs in key
  order, a text key held back as any text is.
- **Coalescing.** A motion merges into a newest same-surface motion
  under one refresh period old; a text key into newest same-surface
  text.
- **The dump** (`input.flight`, `changes.flight`): a 64-byte header
  (magic `STRNDFLT`, version 4; 1 to 3 still read), names, arena,
  records oldest first.

**Main side** (`run/record.rs`, `InputRecorder` in `demo::host::Host`).
- Input is recorded after routing (`Host::intents`). A press is followed
  by its `hit`, also sent as `ToLogic::Hit(NodeId)` so logic keeps the
  identity of the newest 256 hit nodes for `nodes.json`.
- **Typed text is never recorded.** A text key is counted, never named;
  in a password input (`Router::focused_input`) keys are one uncounted
  span. A paste records its length (none into a password), a drop its
  kinds. A key release is recorded only when its press was.
- **The lock.** From `Host::lock_started` to the unlock the ring is in a
  gap; lock-surface events are never recorded; picking is a gap. While
  `Real::secret_shown` holds (polkit, greetd), `ToMain::Secret(bool)`
  puts both rings in a `gap::SECRET` gap and reports are refused.
- Surfaces, outputs and windows come from the `SurfaceHost` callbacks,
  refresh and lateness from `Host::painted` (`State::refresh`).

**Logic side** (`run/record.rs`, `ChangeRecorder`, in the logic `Shell`).
- **Services.** `Services::tap(Some(Tap))` installs one callback for every
  patch `Services::pump` applies (`TapEvent { service, change }`,
  `Change::{Field, Keyed, Event}`, with `initial` and `local`); a local
  write is told as applied (`local: true`), and its echo is never a
  patch. `Services::snapshot(rt)` reads every service's fields;
  `Data::write_json` takes a per-text keep closure. Fields the program
  never reads (`Program::reads`, `ServiceReads`) are not recorded;
  events, config services and `system` always are.
- **The config's writes.** `Instance::set_cell_tap(Some(CellTap))`
  (`CellTap` is `Box<dyn FnMut(CellWrite<'_>)>`) tells each state cell,
  settings field or token overlay written in a tick once (`CellWrite { path,
  old, new }`), from the tick's own write list. Cells under a `lock` surface
  and cells bound to a password input are left out of the tap and
  `cells_snapshot` (`Ctx::secret_cells`). `Program::is_text_literal` and
  `vm::json::{to_json, from_json}` serve redaction and replay.
- **Calls and actions** are recorded where the binary handles them
  (`services/adapter.rs`, `custom.rs`, `run/exec.rs`, `composite.rs`).
- **Redaction.** `auth`, `polkit` and `greetd` are never recorded or
  snapshotted (`strand_services::secret(name)`); `clipboard` texts are
  held back; the config's own texts are kept only when
  `Program::is_text_literal` holds; call and action arguments are never
  recorded, and a call given a non-literal text has its answer's texts
  held back.
- Reloads, surface roots (never a `lock` root), lock gaps and successful
  `set`, `toggle` and `reset` requests (`ChangeRecorder::request`) are
  recorded too.

**On and off.** `system.replay: bool rw` (default true, kept in the
state directory). A change clears and pauses or resumes logic's ring
and sends main `ToMain::Recording(bool)`. Off frees both rings and
removes the taps; on allocates them anew, starting with a gap's end
(`gap::OFF`) and the outputs, surfaces and roots shown then.

**Saving a report.** `{"v": 1, "cmd": "report", "save": {"words":
"…"}}` (`Request::Report { save }`):
1. Logic refuses while a lock is asked for or shown. Otherwise it sends
   `ToMain::Snapshot { kind: SnapshotKind::Bundle, reply }`; main answers
   between frames with `bundle: Some(Box<MainBundle>)` (its ring dump,
   frames, image sources, surfaces). A frame is the newest committed shm
   buffer (`State::frame_pixels(surface) -> Option<FramePixels>`) or a
   GPU surface's scene repainted on the CPU
   (`Renderer::repaint_offscreen`); `FramePixels` is `strand-scene`'s;
   images come from `Renderer::image_sources() -> DrawnSources`,
   resolved on `strand-report`. No lock surface is included.
2. Logic adds `report::logic_part`, its dump, `Services::snapshot`,
   `Instance::cells_snapshot()`, the module and read files, version and
   commit (`env!("STRAND_COMMIT")`), wall time, `now_ns` and the words.
3. A `strand-report` thread writes the bundle and pings logic, which
   answers `{"ok": true, "bundle", "paste", "report"}` or the error.

**The bundle**: `<state_dir>/reports/<YYYY-MM-DD_HH-MM-SS>/` (0700,
files 0600):

| Path | What |
| --- | --- |
| `bundle.json` | format, words, wall and ring times, version and commit, `config_dir`, outputs, surfaces, `replay`, file hashes, `missing` |
| `words.txt` | the words |
| `diagnostics.json`, `diagnostics.txt` | `strand report --json` and `strand report` |
| `input.flight`, `changes.flight` | the dumps (absent with replay off) |
| `services.json`, `cells.json` | the snapshots |
| `history.json` | each `graph` history (`Instance::histories`) on the boot clock; always written |
| `drawn.json` | each surface's nodes as last drawn (`Renderer::drawn_nodes`) |
| `nodes.json` | origin, id and key of each node the input ring names and each surface root |
| `frames/<n>-<namespace or popup>.png` | each surface's last frame; (public-release review) none for a surface with a `type: password` input mounted on it, whose `surfaces` entry says `"withheld"` (the field draws a bullet for each character) |
| `config/`, `files/<absolute path>` | the config and every other file read (2 MiB each, 16 MiB in all; the rest in `missing`); (public-release review) a file an `image`, `svg` or `lottie` names is among them only when it decoded as one, since such a path can be another program's choice (a notification's `image-path`) |
| `replay/` | written later by `strand replay` or `scripts/report-view.sh` |

The bundle is written as `reports/.<stamp>-<n>.partial` and renamed once
`bundle.json` is in; on an error the partial directory is removed, and
a `.partial` older than 10 minutes (a crash's) is pruned. Paths
under `files/` are lexically normalised, so `..` never escapes. Pruning
keeps the 20 newest directories with a `bundle.json`. The `paste` line
says to run `scripts/report-view.sh --no-open <dir>` or `strand replay
<dir>`.

`Renderer::drawn_nodes(SurfaceId) -> Option<DrawnFrame>` flattens the
surface's scene at its last paint, and a frame period later for each
node's `travel` and `fade`, peeking at motion without advancing it; it
runs only when a report asks, on main between frames. (caret) A focused
`input` whose caret blinks carries the caret's box (`DrawnNode::caret`),
which the replay, holding the caret steady, leaves out of its pixels.

**The replay** is eval's (`strand-eval replay <bundle>`; docs/eval.md
"Replaying a glitch report"): it reads dumps with `flight::read` and
values with `vm::json::from_json`, writes a local scenario, and drives
it through `SchemaHost::mock_at`, `take_fetches`, `answer`,
`answers_left`, `Instance::seed_cell`, `cell_type` and `cell_mounted`.
`scripts/report-view.sh` runs it in the container with the bundle
read-only. `strand replay [report-dir] …` and `strand replay clip …`
(`report/replay.rs`) `exec` a `strand-eval` beside the binary, else on
`PATH`, with the huge-page setting restored, and exit 1 without one.
Nothing under `crates/` depends on eval.

**Budgets.** The 256 KiB count against the PSS budgets; `budgets.rs`
fills both rings and holds anonymous PSS on minus off to at most
320 KiB (`RINGS_KB`). No thread, timer or wakeup exists while no report
is being saved, so the idle-wakeup windows hold.

## Contracts

### `strand-scene`

- **Geometry**: `Rect { x, y, w, h }` in physical pixels (`i32`/`u32`),
  `Size`, `Point`, and logical-pixel `f32` variants; `Scale` is the
  fractional scale as numerator/120 (`wp_fractional_scale_v1`).
- **Props**: `Prop::affects_layout` says which props layout reads; render
  relays out for them (`strand_render::affects_layout`), and the
  compiler's box-dependency graph (`check::box_layout_loop`) uses it for
  bindings on `id.box`.
- **Local sources**: `source_is_file(&str)` says whether an `image`'s
  `Prop::Source` is a file or an icon name; render's `image::is_icon`
  and the compiler's `check::assets` both use it. A relative `Source` of
  an `image`, `svg` or `lottie` reaches render already absolute under the
  config directory (`check::assets::local_source`); render reads the
  path it is handed.
- **Colour**: `Color` is straight-alpha sRGB `f32` with exact OKLab/OKLCH
  conversions; springs interpolate in OKLab.
- **Motion** (`strand_scene::motion`, shared by render's prop springs and
  the theme swap's palette springs): `Spring { stiffness, damping }` is a
  unit-mass damped oscillator (damping is a *ratio*), `Spring::step` its
  closed form; `SPATIAL`, `EFFECTS`, `BOUNCY` are the design's
  `$motion.*` springs. `Curve` (`Instant`, `Spring`, `Timed { duration,
  easing }`) is a resolved transition; `ease(Easing, p)` evaluates it.
  `Easing::named` (in `protocol.rs`, beside `Easing`) knows exactly
  `Easing::NAMES`; the checker's `enum
  Curve` in `builtin.schema` must stay a subset of it, so a name it
  accepts never runs as `STANDARD`. `Motion<N>` is an `N`-channel value
  in flight: `retarget`/`shift` (a FLIP jump) take effect at the next
  `sample(at)`, starting one frame before `at` (at most `START_LEAD`,
  never before the previous sample), so one frame's changes start
  together (decisions.md launcher-flip-pass); a retarget *keeps its
  velocity*; `peek`, `velocity`, `is_settled` and `probe` start nothing.
  `steer` is for a target that moves by itself, frame after frame, with
  nothing set: a `Timed` curve keeps its clock, starts from its place at
  its last sample and ends on the target on time; any other curve
  retargets, and so does, in the second half of the time, a target that
  stood still and is at once more than a quarter of the curve's way
  further: it jumped (decisions.md theme-colours).
  A spring is settled once each channel's amplitude is within its
  tolerance, and stays settled, independent of frame rate (decisions.md
  roll-rate). Everything is a pure function of the timestamps sampled,
  so frames are testable as images. `TokenScope::transition` falls back
  to `SPATIAL`/`EFFECTS`/`BOUNCY` when the table lacks the token.
- **Damage**: `Damage` is at most 8 `Rect`s; a ninth merges the pair
  whose union grows area least. `Damage::area()` is what the ≤2,000 px²
  per clock tick budget is measured on.
- **Painter** (render implements, surface calls): `PaintTarget` (`wl_shm`
  ARGB8888 premultiplied, little-endian) and the `Painter` trait are in
  `crates/strand-scene/src/paint.rs`, documented there.

  Buffer-age rule: a non-empty `paint` result is a new frame, and the
  caller must commit that buffer with exactly that damage; an empty
  result means nothing was drawn, so the caller does not commit (or does
  not count it). `age` counts commits of that surface. If a painted
  buffer cannot be committed, call `Renderer::invalidate`.
  `PaintTarget::new` sets `time` to zero; the surface manager sets the
  predicted presentation time (`.at(t)`), tests pass fixed values.
  `opaque_region` is in buffer pixels; convert with
  `Scale::inner_logical_region`, which rounds inward. The input region
  defaults to the box inside the shadow overhang: render puts the shadow
  reach into `SurfaceSpec::overhang` and the surface manager sets the
  region from it, unless `Painter::input_region` returns the rects the
  last frame drew (a popup that draws nothing itself takes input only
  where its content is; an empty list takes none).

- **Input**: `InputEvent` (pointer, keyboard, `Key { key: KeyInput }`
  whose `latin` keysym shortcuts match through `KeyInput::shortcut()`,
  `ClickAway`, `Paste`, drag-and-drop) is in surface-local logical
  pixels per `SurfaceId`. `strand-surface` produces it; render hit-tests
  it on the main thread and forwards node events to logic. Wayland
  serials stay in `strand-surface`.

- **Scene protocol** (logic → render, one batch per tick): `SceneDiff`
  holds ordered `SceneOp`s over a retained tree: `Create`, `Remove`
  (render plays `exit` before unmounting), `Move`, `SetProp { id, prop,
  value, transition }`, `SetTokens { table, transition }` (`Instant` for
  the boot table, `Default` after). Node ids are generational; a removed
  id is dead at once and its slot may be reused in the same diff.
  `Move`'s `index` counts the new parent's children after the node is
  detached. `parent: None` marks a surface root; `PropValue::Unset`
  reverts a prop; comma shorthands may arrive as a `List` of 1–4 values
  expanded like CSS; call-shaped values are `PropValue::Call`; a prop
  naming another node (`nav: results`) is `PropValue::Node(id)`; a
  surface's declared name is `Prop::Name`, set by the compiler; `rotate`
  is a `PropValue::Angle` in degrees; `marks:` arrives as a list of
  `[start, end]` pairs (the compiler's scene conversion of a `Range`).
  `transition` matches `~`; `TokenScope::transition` resolves `Default`
  and `Token(path)` through `$motion.*` at render time (class `Snap`
  props always snap). `Renderer::attach_surface` maps a surface root to
  Wayland surfaces. A surface-kind node under a parent (a `popup` in a
  `bar`) is its own root: it inherits tokens, colour and font but paints
  only on its own surface.

  Tokens travel unresolved as `PropValue::Token(TokenExpr)` (also nested
  in `List`, `Pose`, `Call`, and `Template` for composite values), and
  `TokenScope::resolve` resolves them. The `TokenTable` holds plain
  values (palette roots, scales, fonts, springs) and derived tokens as
  expressions that render evaluates at flatten time every frame, so only
  palette roots need to spring. Palette extras read outside templates
  (`lower::Program::palette_reads`) are plain colours at
  `palette.<name>`; logic reads them through `VmHooks::palette`. Derived
  colours are gamut-mapped. `TokenTable::contrast` holds the contrast
  guard's pairs: a text token's lightness is solved to 3:1 over its
  backgrounds in the node's scope (`Color::with_contrast`, memoised on
  the render thread), so a palette mid-spring and subtree overrides stay
  readable. `TokenTable::origins` is provenance only. Text with no
  `color`/`font` draws in `$fg`/`$font.ui`; a `bar` with no `bg` paints
  `$surface`. Logic resolves which theme applies.

  Subtree overrides (`set { }`, a component's `tokens { }`) are the
  `tokens` prop (`PropValue::Tokens`), resolved through the `TokenScope`
  chain (global table, then each ancestor's override, nearest first). An
  override's right-hand side sees its parent scope (`set { $surface:
  $surface.alpha(0.5) }` is not a cycle), and global derived tokens are
  evaluated in the asking node's scope. `TokenTable::freeze()` caches
  every token's value except those reading time (`time_paths`); render
  freezes when `SetTokens` lands and each swap frame; a clone is not
  frozen, `insert` thaws, a direct field write needs `freeze()` again.
  `enter`/`exit` hold a `PropValue::Pose` or a preset keyword.

- **Surfaces**: `SurfaceSpec` (`crates/strand-scene/src/surface.rs`) is
  what a surface-kind node asks of Wayland, with `thickness()`,
  `exclusive_edge()`, `exclusive_zone()` and `needs_recreate()`. A
  `panel` or `osd` of `100%` by `100%` has `covers`: no size, anchor or
  edge of its own, all four anchors and zone -1 in its `LayerConfig`, and
  render sizes it by its output, as a lock. Logic
  pins each per-monitor instance of a `bar`, `panel` or `osd` whose
  `screens:` picks monitors (`Screens::Named`); a `lock` has one
  instance per monitor its `screens:` picks, and with `screens: focused`
  (or nothing it picks plugged in) one instance with `screen` bound to
  the focused (else first) monitor and no pin (decisions.md lockmon); a
  `window` is one instance, unpinned. A surface without a size of its
  own gets it from a content layout pass before the spec is reported;
  `stretch` names the axes render leaves to the compositor (a `panel`
  or `osd` anchored to one edge and sized by its content along it);
  `closing` (lock-polish) marks a `lock` render holds open only while
  its exit plays. Render resolves specs through the node's token scope after every
  `apply`: `Renderer::surface_spec(node)` reads one, and
  `take_surface_changes()` returns `(NodeId, SurfaceChange)`s
  (`Created`, `Updated { spec, recreate }`, `Removed`) in order. A popup
  with `anchor: pointer` is anchored at the press that opened it: the
  host calls `Renderer::pressed_at` for each press before routing it
  (`released_at`, `key_step` for other input steps).
- **Layout**: taffy 0.14 on the render thread: one pass per surface whose
  layout inputs changed (paint-only props never relayout), boxes in
  surface logical pixels (`Renderer::boxes`), `x`/`y` applied at flatten
  time as paint offsets. `Renderer::scroll` and `scroll_into_view(list,
  row)`; a `list` lays out only the rows in view. Text takes no room
  until its first layout arrives (decisions.md late-text-dip). The pass
  that sizes a content-sized surface asks for each wrapping text's
  layout at its box's width too (`natural_texts`), so its size never
  depends on a surface drawing it (decisions.md build-ready).
- **Animation** (`anim/`): the render thread owns every spring. A prop in
  `ANIMATED` (`x`, `y`, `opacity`, `scale`, `rotate`, `bg`, `color`,
  `border`, `shadow`, `radius`, `value`, `track`, `stroke`, `trim`,
  `wave`, `glow`, a text's solid `fill`, and a `shader`'s uniforms) set on a
  surface shown with a clock springs along `TokenScope::transition`;
  `width`/`height`/`size` spring the laid-out size. Other layout lengths
  snap and the boxes they move glide (FLIP), as do siblings of created,
  removed and moved nodes and every box after a `SetTokens`; text changes
  never glide. A glide takes the `$motion.spatial` in scope at its node
  (`flatten::scope_tables`, so a `set` reaches it), or, while its
  surface's box springs over a step, the step's curve, the glides of the
  pass that starts the step included; a wheel step or snap of a `scroll`
  or `list` takes the one in scope at that node, never the step's
  (`Renderer::scroll_curve`; decisions.md glide-curve). A target changed by tokens or inheritance snaps at rest and
  steers a motion in flight (`Motion::steer`). A `canvas`'s `draw`
  changes at once, but in a diff whose `SetTokens` springs its solid
  paints move as a `bg` does, while its shapes are the new list's. Each
  paint is judged by itself (`PropMotion::redraw`): one the new list
  gives alike (by the same tokens, or in the same colour) goes on as it
  was, at rest on its token or steered to it; one it gives another colour
  springs there in such a diff, and in any other shows it at once, its
  motion dropped. A prop springs from what it showed
  before the diff, whichever of the prop and the table (`SetTokens`, a
  scope's `Tokens`) the diff has first (`apply.rs`, `Recolour`).

  `enter` plays for a node created on a shown surface or in the diff that
  opens it. `Remove` of a node with a pose makes its subtree a ghost
  (`SceneTree::ghost`: dead to logic, slot free at once, drawn but never
  hit; the `Router` drops its focus) that unmounts when the pose
  settles; a surface whose `open` goes false stays open in its spec
  until its exit or its ghosts settle. Exits are bounded:
  `MAX_GHOSTS_PER_PARENT` (8), and an exit on a surface no frame
  sampled for `EXIT_STALL` (1 s) (a delegated pose's frames that draw
  nothing count) or older than `MAX_MOTION` + 1 s ends
  at the next `apply`/`update`. (lock-polish) A `lock` closing keeps the
  content logic removes with it that has no pose drawn as it was
  (`Renderer::lock_closing`) while what has one plays it, and while it
  is held open for that its spec says `closing: true`. (panel-exit) A
  `bar`, `panel`, `osd` or `window` closing with no pose of its own keeps
  its content mounted, frozen, so nothing in it becomes a ghost: the
  nodes it shows that have an `exit` play it as `ExitKind::Content`
  (`Renderer::leave_by_content`), each resting at its pose until the last
  has, the spec open and its `keyboard` `None` until then.
  `Renderer::next_wake()` is the earliest
  such instant; the renderer arms its own timer and wakes the loop
  through the text worker's waker, so a surface whose output stopped
  sending frame callbacks still closes.

  A content-sized panel, OSD or popup whose content's size steps springs
  its root's box over the step (`Renderer::lay_out_stepped`); the buffer
  is configured at the larger size so the anchored edge stays put, and
  meanwhile `Painter::input_region` is the box as drawn. A content-sized
  surface never shrinks while something on it moves; a panel or OSD
  anchored to one edge and sized by its content along it is stretched
  there by the compositor and never resizes on that axis
  (`SurfaceSpec::stretch`, decisions.md centred-surface). One sized by its content with a `~` on its
  size also keeps, on the axes its content sizes, the largest size it has
  had, unless `exclusive: true` or `~ instant`; a size written out with a
  `~` still resizes (`refresh_specs`, decisions.md kept-size). The paint that
  finishes an exit or lets a held surface shrink refreshes the specs, so
  the host must check `has_surface_changes()` after every `paint`. A
  surface just attached previews at time zero, so `enter` plays from its
  first painted frame. Not animated: gradients, `mark_color` (span
  colours are part of the shaping request) and `blur` (the
  compositor's).

  `PaintTarget::time` zero and `reduced_motion` snap everything. `strand
  run` sends each change of `system.reduced_motion` (the portal's
  `SystemSetting::ReducedMotion`) with the next diff
  (`SceneDiff::reduced_motion`, applied as
  `Renderer::set_reduced_motion`); a theme can also set `motion.reduced`.
  `Painter::wants_frame` is true while anything moves.
- **Theme swaps** (`renderer/swap.rs`): a `SetTokens` with a non-`Instant`
  transition, on a surface with a clock and motion not reduced, springs
  the palette roots that differ in premultiplied OKLab along
  `TokenScope::transition(t, Prop::Color)`; every other plain token
  snaps. Each frame writes the roots into `SceneTree::tokens` before
  flattening, so derived tokens and the contrast guard follow exactly;
  a newer table retargets with velocity. Span colours are slot
  stand-ins, so a springing `$accent` never reshapes text. The planned
  roots are first played through in the global scope and each `set { }`
  scope that reaches a declared background (at most 32, bounded work);
  where a readable pair would dip below 3:1, the global case snaps and
  crossfades every shown surface, a scope case crossfades only the
  surfaces drawing it. A crossfade blends from a snapshot of the old
  frame (on the GPU, the GPU's last frame). `Renderer::swapping()` and
  `swap_crossfades()` report it.
- **Hit testing**: `Renderer::hit(surface, LogicalPoint) -> Vec<NodeId>`
  is the topmost node under a point in the last frame and its ancestors
  up to the surface root. A node is hit inside its laid-out rounded box,
  grown by `hit: grow(n)` and cut by ancestors' clips; shadows never
  count; transforms are undone (`HitBox::inverse`).

- **Render loop** (the binary wires this; surface calls `Painter`): the
  steps that touch the renderer and the input router are
  `strand_render::host_loop`'s reactions (`apply`, `woke`, `input`,
  `attached`, `configured`, `detached`, `painted`), which the shell's
  main thread (`crates/strand/src/demo`) and the eval driver
  (`eval/src/harness.rs`) both run behind `host_loop::LoopHost`; no host
  takes them by hand outside tests (`eval/tests/drift.rs`). The router
  side: `Router::tick` before `update` on every wake, `Router::repoint`
  in `painted` when `Renderer::take_hits_moved` says the frame moved
  hit boxes under the pointer (decisions.md still-pointer), and
  `Renderer::set_input_wake(Router::next_wake())` after routing.
  0. After each `apply`, drain `take_surface_changes()` into the surface
     manager: create per matching output for `Created`, reconfigure or
     recreate for `Updated`, destroy and `detach_surface` for `Removed`.
  1. Spawn the text worker with `TextWorker::spawn_with_waker(config,
     Some(waker))` (the waker pings the main loop) and build
     `Renderer::try_new(TextBackend::Worker(worker))`, which also starts
     the image worker (`Renderer::new` decodes inline: tests and offline
     tools).
  2. When the ping fires, call `Renderer::update()`, which collects
     delivered layouts and marks surfaces dirty.
  3. Call `apply(diff)` once per logic tick.
  4. On output and configure events call `attach_surface`,
     `configure_surface(size, scale)` (before the first paint) and
     `detach_surface`.
  5. Request a frame callback while `wants_frame(surface)` and `paint`
     in it; afterwards, if `has_surface_changes()`, run step 2. Commit
     only a non-empty result with exactly that damage and the converted
     `opaque_region`; on a failed commit call `invalidate`. A surface
     that has never painted holds its first frame for its text up to
     50 ms (`set_first_frame_wait`), a lock's (its root a `lock`) at
     most `LOCK_FIRST_FRAME_TEXT_WAIT` (100 ms) whatever that is set to,
     its size hold too (decisions.md lock-4k): arm a timer for
     `frame_deadline(surface)`. An idle surface holds a frame for new
     text up to `NEW_TEXT_WAIT` (16 ms); a surface in motion paints at
     once and the glyphs follow (decisions.md wave2-exit).
  6. A host that keeps panel sizes across sessions (`strand run`,
     `run/kept.rs`, decisions.md kept-size) calls `set_kept_sizes` before
     the first `apply` with what `$STATE/panel-sizes.json` holds for this
     config: each namespace's largest size, under a hash of the config's
     `.strand` files. After each paint it asks `take_kept_sizes`, `Some`
     when one grew, and writes the file. Logic puts the hash of a config a
     reload commits in that reload's diff (`SceneDiff::config`); where the
     hash changes the host calls `forget_kept_sizes` before it applies the
     diff, and saves under the new hash from then on.
  7. A host whose loop keeps real time calls `set_quiet_frames(true)`
     (`strand run`; decisions.md wave-cost). Where only size springs move
     on a surface, `plan_quiet` then puts its next frame at the first
     where a spring has moved `SIZE_STEP` or settles, at most `QUIET_MOST`
     (250 ms) on: `frame_deadline` says when, `wants_frame` is false until
     then, and no frame callback is asked for. A host that paints while
     `wants_frame` holds, on its own clock (a test, a replay), leaves it
     off and draws every frame; builds with `eval-hooks` ignore the call,
     as eval's checks read every frame, so only
     `strand-render/tests/wave_cost.rs` proves the skipping.

- **Widgets and paint** (decisions.md wave3-pixels): widget state the
  router owns but widgets draw (hover, press, focus, caret, a dragged
  slider's value) lives in render (`strand_render::widgets::Widgets`),
  written through `InputScene`, so widgets answer on the frame the input
  arrives; logic still gets flags and two-way writes. (caret) A focused
  `input`'s caret blinks on its surface's turns (`Clocks::turn`;
  `widgets::caret_blink`: 600 ms shown, 600 ms hidden, steady 10.8 s
  after its blink restarted), restarted by `Renderer::set_caret`,
  `InputScene::restart_caret_blink` (every key its surface takes, the
  keyboard back), focus gained or a change of its text. A scene keeps
  its carets apart (`Flattened::carets`, `NodeRecord::caret`): every
  frame turns them in place, the scene it reuses included
  (`Flattened::turn_carets`), so a turn flattens nothing and damages
  the caret alone.
  `Renderer::set_caret_blink(false)` holds every caret steady (the
  evaluation sandbox, `strand run` under `STRAND_MOCK`), as
  `reduced_motion` and a frame at time zero do.
  Images decode at
  the box's physical size into a 32 MB LRU on a worker; the paint cache
  (32 MB) frees entries unused for `IDLE_FREE` (30 s) at the next paint
  or `update`, never by a wake of its own, so an idle shell does zero
  work between ticks. A paint of at least `PARALLEL_CELLS` cells draws
  them on up to `MAX_THREADS` threads, joined before `paint` returns;
  each cell is drawn alone, so the thread changes no pixel. A large
  blur (and a large colour matrix) runs in bands of rows on the same
  helpers, each band summing each pixel as the whole filter does, joined
  before the filter returns (decisions.md blur-ready).
  `Renderer::last_paint_times` says where a paint spent its time.
  Painting a surface moves other surfaces' holds on by the time it took
  (`Renderer::pause_holds`, at most `MAX_HOLD_PAUSE` in all), except a
  lock's first frame's: the compositor's dead-lock timer runs from the
  lock request whatever Strand paints (decisions.md lock-4k). A
  `popup`'s spec gets `parent` and `anchor_rect` (`None` until that box
  is laid out; decisions.md popup-boot-wake); `tooltip: expr` makes a
  render-owned popup after `TOOLTIP_DELAY`.
- Text is shaped once without a width bound per (node, scale) and
  aligned at flatten time; only a box narrower than it asks for a layout
  of its width (decisions.md wave3-pixels).

- **M4 vocabulary**. The scene types for time, effects, media, lists,
  drag and drop and surface poses; `strand-compiler/tests/
  scene_catalogue.rs` checks them against builtin.schema. `Prop` stays a
  `Copy` enum. The GPU backend, shader ABI and `Effect::Shader` are in
  "`strand-gpu`".
  - **Time-bound values** (design.md, "Motion and time"). `TokenExpr`
    has the leaves `Time` (`t`, seconds since the node appeared), `Wave`,
    `Noise`, `Index` and `Count`, and `Math` for a maths builtin of one;
    `Template::numbers` holds numeric slots, so `glow: 10 * wave(2s),
    $accent` travels as one value. A scope reads a per-node
    `TimeContext` through `TokenScope::with_time`; under
    `reduced_motion` it is `TimeContext::frozen`. `TimeContext::t` is
    f64 seconds, and `t`, `wave`, `noise` and arithmetic on them are
    evaluated in f64 (`wave` modulo its period, a time-bound angle slot
    of a template modulo 360) before a value narrows to its f32
    `PropValue`; animated images and Lottie pick frames from the f64
    (decisions.md, audit-time-precision). A prop that reads time
    (`PropValue::reads_time`, also through a global token) repaints its
    node each frame while visible, and only it.
  - **Per-node clocks with frame caps.** A node that reads time or plays
    frames has a clock (`strand-render`'s `clock.rs`); a clock not due
    by the next frame leaves `wants_frame` false and puts its due instant
    in `next_wake()`. Hidden nodes have no clock, and the frame loop
    stops when every clock is idle. A focused `input`'s caret blink is
    one too, due at its next turn (decisions.md caret).
  - **Shader uniforms.** `u_*` props travel as one `Prop::Uniforms`,
    each entry springing as its type would, along its own `~`
    (`Transition::Uniforms`, by name; uniform-moves), one a value lacks
    being zero in it, and a pose's are laid over the node's own; the checked WGSL is
    `Prop::Shader` (`PropValue::Shader(Arc<ShaderCode>)`), set by the
    compiler.
  - **Canvas.** `Prop::Draw` holds `PropValue::DrawList(Arc<[DrawOp]>)`,
    what the VM recorded running `draw: (c) => …` over a `Canvas` of the
    node's laid-out size. `DrawOp` (`strand_scene::canvas`,
    `#[non_exhaustive]`) has one variant per `Canvas` method
    (`DrawOp::METHODS`, checked by the catalogue test), themed variants
    whose paints name tokens, and path ops (decisions.md flex).
  - **Effect layers** (design.md, "Runtime changes these need").
    `strand_scene::effect::Effect` is a group effect (`ColorMatrix`,
    `Blur`, `Blend`, `Mask`, `Opacity`, `Shader(ShaderPass)`);
    `Effect::reach(scale)` is how far it spreads damage. Render brackets
    a group with `Item::PushLayer`/`PopLayer` and lowers it per backend
    (masks always on the CPU). `Item::Raster` is a CPU raster node's
    pixels (particles, graphs, spectrum, animated frames), or its grain
    drawn over them (a pixmap of its own), each cached at its clock's
    rate through a `RasterSource`; sources that name the same content
    (`RasterSource::content`: thumbnails fed one frame) share one pixmap
    at one size, held weakly so it lives as long as a node keeps it
    (decisions.md blur-ready). Offscreen groups
    (`offscreen.rs`, `OFFSCREEN_BYTES`) redraw only when their content
    changes; fade layers (`offscreen/fade.rs`) draw a group that only
    moves or fades once and reuse it, matching a re-raster within the
    PNG tolerance. Media nodes (`graph`, `spectrum`, `svg`, `lottie`,
    `thumbnail`) get their sources from render.
  - **SVG parts.** An `svg "icon.svg" { #needle { … } }` selector block is
    a child of kind `NodeKind::SvgPart` carrying the id as `Prop::Name`;
    render applies its props to that layer.
  - **Keyframes.** `Prop::Play` holds `PropValue::Keyframes(Arc<
    Keyframes>)`, the compiled block inline, so render keeps no keyframe
    table. Keyframes are offsets composed with the node's springs; a new
    `seq` restarts them.
  - **Backlog** (decisions.md history). `Prop::Backlog` holds a `graph`'s
    history (`strand_scene::Backlog`), points stamped on the boot clock
    (`CLOCK_BOOTTIME`), a non-finite value marking a gap. Logic sends it
    on mount and when it gains a point; render fills only the columns it
    did not sample, and it repaints nothing by itself.
    `Renderer::set_history_clock` replaces the boot clock (tests, eval).
    `DEFAULT_HISTORY` (60 s) is the unset `history` on both sides.
  - **Ranges** (decisions.md graph-follow). `Prop::Range` on a `slider`,
    `meter`, `arc` or `graph` is two ends (numbers or `auto`); unset, 0
    to 1. A slider's drag writes in range units (`Range::at`, rounded
    by `Prop::Step`). A graph's `Value` does not spring.
  - **A slider's shape** (decisions.md slider-shape). `Prop::TrackWidth`
    and `Prop::Knob` on a `slider` are `Number`s of logical pixels
    (unset, 4 and 14; held to 0 to 1000; a knob of 0 is none): layout
    props, since a slider that sets no size is as tall as they make it,
    and they snap. `strand_render::widgets::SliderShape` is what layout,
    drawing and the drag read them through (`of_tree` through the
    tokens in scope at the node), and `slider_span` takes it, so the
    three agree on where the knob runs. Its `Prop::Radius`, when
    written, rounds the track and not only its box. Eval records a
    written `knob` as drawn in `UiRec::knob`.
  - **Shadow room** (shadow-buffer). Logic sets `Prop::ShadowRoom` on a
    node whose shadow or glow may change, or whose box casting one may
    change its size or place: a `List` of every `shadow:` value (a
    `List`), every `glow:` value (a `List`), each evaluated whichever
    `when` holds, and a `Bool`, true when its `width`, `height` or
    `size` is bound or set in a `when`. Render counts those shadows
    only in `Boxes::reach`, the room a panel's or OSD's buffer reserves.
    A panel or OSD whose `x` or `y` is bound or set in a `when` gets it
    too, with two more `List`s, every `x` value and every `y` value
    (empty on any other node): where its moves are painted (Hyprland),
    its buffer reserves their room from its first frame.
  - **Layout and input props** (flex). `Prop::Wrap`, `Prop::Axis`,
    `Prop::Snap`; `Prop::Cursor` is resolved by the Router and handed to
    strand-surface (`SurfaceHost::cursor`).
  - **Key claims** (keyboard). `strand_scene::KeyPattern` is the one parse
    and match of `on key "ctrl+n"`, shared by the checker and the Router.
    Logic sets an element's active claims as `Prop::KeyClaims`
    (`PropValue::KeyClaims`, each claim's number and patterns, in source
    order), again when a `when` around one flips. The Router walks from
    the focused node out to its surface before any default, and sends
    `NodeEvent::Claim { handler, key }`, which the host hands to
    `Instance::claim`: that claim's handler alone runs, never `route`'s
    bubbling through observers.
  - **Markup** (doc-formats). `strand_scene::markup::parse(text, level,
    limit)` is the one reading of a text's `markup:` (`Level::Basic`,
    `Level::Html`): the shown text, its styled runs (bold, italic,
    underline, strike, mono, link; ordered, never overlapping) and the
    links' hrefs as written. Render maps the runs to `TextSpan`s (passing
    `MAX_TEXT_BYTES` as the limit); the VM's `plain(markup)` and
    `links(markup)` call it with no limit. The named character references
    are a generated static table (`scripts/gen-html-entities.py`), since
    the compiler builds to wasm. Pure, linear in its input, never fails.
  - **Virtualised lists.** On a `list` whose direct child is a `for`,
    logic sets `Prop::RowCount` and `Prop::RowFirst`, and `Create`/
    `Remove` carry `window: true` for rows the window mounts or unmounts
    (no `enter`, `exit`, FLIP or ghost). Render lays rows out at their
    global indexes, never shows past the mounted rows, and reports the
    rows it wants with `Renderer::take_list_windows()`, sent as
    `ToLogic::ListWindow`. `Renderer::list_frames()` counts frames, gaps
    and stalls for the list checks.
  - **Directional pages** (design.md, "Pages"). Logic sets
    `Prop::RowFirst` on a `pages` node one more or less when it swaps the
    page (only the direction counts); render slides the pages
    accordingly. `Renderer::page_swap(pages)` pairs the two pages.
  - **Drag and drop** (design.md, "Drag and drop"). `Prop::Drag` is a
    `List` of the dragged value's type, kind, exported texts and
    identity; only `strand_scene::drag_type`, `drag_export` and
    `drag_identity` may look inside it. `Prop::Accepts` lists the types
    an `on drop` takes. `DropPayload` lives here because
    `strand-surface` produces the external one: `Node(NodeId)` (a
    `drag:` source in Strand, mapped back to its value by logic) or
    `External { kind: DropKind, files, text, app_id }`; logic resolves
    `app_id` to an `App` through the `apps` service when it builds the
    `Drop` value (null when no app has that id). `NodeEvent::Drop {
    payload, at, hidden }` carries `at` a global row index, with the
    dragged source's row left out of its own list and another list's
    first copy of the dragged item out of that list; `hidden` covers a
    windowed list's unmounted rows, resolved by `Instance::drop_at`.
    The binary forwards it unchanged as `run::NodeEvent::Drop`, and
    `run/lists.rs` makes the handler's arguments on the logic thread.
    `Prop::DropRows` and `Prop::NotRow` mark which children are rows.
    The Router starts a drag past `DRAG_THRESHOLD` (6 px);
    `Renderer::drag_image` draws the drag icon.
  - **Surface poses** (design.md, "Compositor-animated poses"). When the
    compositor allows it and a root's motion is only its opacity, scale
    and x/y, render paints at rest and reports a `SurfacePose` through
    `Painter::surface_pose`, applied with `wp_alpha_modifier_v1`, the
    viewporter and layer-shell margins. A pose change with no damage is
    a pose-only commit (no buffer, `age` unchanged).
  - **Compositor capabilities.** `CompositorCaps`, reported through
    `SurfaceHost::compositor_caps`; the host hands render
    `set_compositor_blur`, `set_compositor_poses`,
    `set_compositor_pose_scale(!hyprland)` and
    `set_compositor_pose_offset(!hyprland)` (Hyprland animates margin
    changes: moves are painted there).
  - **Backends** (`strand_scene::backend`): `Backend`, `BackendChange`,
    `GpuStatus` and `AdapterInfo` live here so render, logic and the
    binary name them in a CPU-only build (decisions.md m4-scene).
  - **Scrims and fillets.** `SurfaceSpec::scrim: Option<Color>` (`popup`
    and `panel`; a single-pixel buffer, so `color`, not `paint`). `attach`
    fillets are drawn outside the box: render adds their radius to
    `overhang`, so the input region stays the box.
  - **Input.** `InputEvent`'s `DragEnter`, `DragMotion`, `DragLeave` and
    `DragDrop` come from `wl_data_device` (external drops and drags
    between Strand surfaces).

- **Router hooks** (`strand_render::input`). The `Router` is the one
  place input is routed. New `InputScene` methods always have no-op
  defaults.
  - `Router::pointer(surface)`: the last pointer position, handed to
    render with `Renderer::set_pointer` for `parallax` and `tilt`.
  - `Router::drag() -> Option<DragView>`: the drag in flight.
  - `Router::drop_target(surface)`: where a drop would land; the surface
    manager accepts an offer only while it is `Some`.
  - Virtualised `nav`: `Router::selected_index(list)` is the selection's
    global index, mounted or not; a row not mounted is revealed with
    `InputScene::reveal_index` and the selection lands in
    `Router::settle` once logic mounts it.
  - A list's start (decisions.md list-selection): `selected_index:` on
    a `list` is lowered to `Prop::SelectedIndex` (a `Number`, unset when
    null). `Router::observe` notes each list it is set on (mounts
    included), and `Router::settle` selects that row unless the user
    moved the selection since; the first-row rule of a `nav:` list
    starts on it too. A start past the rows waits for its own row (an
    `Away` marked `exact`, never clamped to the last row). A selected row
    a `Remove` without `window` takes out leaves the selection at its
    global index, landed as a row on its way, while rows the same diff
    did not `Create` stay in the list; with none left, the list starts
    again, and forgets the user's move. A list whose selection is
    `away` starts again the same way when a diff removes rows of it and
    none from before stays: the router notes the rows of such lists at
    the end of a routing, since a `Remove` names only its row, and
    notes them again only after a diff that creates, removes or moves
    nodes or a change of which lists are away (never per pointer
    motion). A Return waiting on such a selection goes with the rows.
    (decisions.md list-start) Logic reads a start as the list's
    `selected_index` in the tick that sets it: a changed one the user has
    not moved away from in the flush that changes it, by an effect per
    list with a `selected_index:` that declares its write
    (`instantiate/mount.rs`, `read_start`, writing through
    `rt.as_input` so the write-rate guard does not count it), and the
    rest at the tick's end (`instantiate/starts.rs`,
    run at the end of `Instance::tick`, which flushes again for what
    reads it, at most `MAX_START_PASSES` times, and sends a prop set
    again then once): as the list mounts with one, when it changes while
    the last `moved` it heard is false and no handler asked the list to
    move in that tick, and when every row the list has came in that tick
    and it had a selection (rows a `Remove` without `window` took out
    are noted by the emitter, `Emitter::left_rows`) or the tick set the
    text of the focused `input` whose `nav:` it is. The router tells
    the place of every list whose start it was given or whose selected
    row (or a row, while its selection is away) logic removed
    (`retell`), so a start logic read that it did not take is put
    right.
  - Submenus: Right opens the first closed two-way `popup` under the
    selected row (else the hovered chain); Left in a nested popup closes
    it as Escape does (decisions.md m4-lists-w1).
  - The lock: keys on a lock surface while render's built-in fallback is
    shown never reach the `Router`; the binary (`run/lock.rs`) hands
    them to `strand_render::lock_fallback`. A `type: password` value is
    redacted by the binary in `strand watch`, logs and the inspector.
  - `trigger: hover` popups (spec.md 6.3): the router opens and closes
    them by `Intent::Write { prop: Open }` (which `Instance::write`
    accepts for such a popup only) after `Prop::Delay` and
    `Prop::Grace` (default `HOVER_GRACE`, 200 ms); `Router::observe`
    tells its own writes from logic's; the program's `open:` is lowered
    to `Prop::Hold`, which opens it at once. `Router::next_wake()` and
    `Router::tick` drive the timers. `SurfaceSpec::hover_trigger` tells
    the surface manager never to grab for it.

### `strand-theme`

Palettes, used by the compiler's VM (`material()`, `import()`) and by
the instance's built-in theme; render reaches it only through the token
table.

- `Role` (49 Material 3 system roles, then the 13 hue roles of "The
  theming hub" below: 62), `Palette` (every role a colour;
  `insert_into(&mut TokenTable)` writes the roots, origins and contrast
  pairs; `to_text`/`from_text` the persisted form), `Partial` (what an
  importer found; `fill()` derives the rest, then guards).
- `material::from_seed(Color, Options)`: `material-colors` 0.5, spec
  2021 pinned (`material::SPEC`); each thread keeps its last eight
  palettes (`forget_kept_palettes()` for the timing gates).
- `image::Quantiser`: `lookup(path)` (`Ready`, `Pending { last }`,
  `Failed { error, last }`) costs a `stat` on the calling thread; a
  worker hashes the file and decodes only unseen content into a seed,
  kept in a versioned index under `$XDG_STATE_HOME/strand/palettes`.
  `set_waker`, `poll()`, `invalidate(path)`.
- `writer::FileWriter`: atomic writes on a worker (latest per path
  wins), `flush(timeout)`; drop waits up to 1 s.
- `import(source, base_dir)`: `catppuccin:<flavour>[:<accent>]`,
  `base16:`, `base24:`, `matugen:`, `w3c:` + a file of at most 1 MiB
  (decisions.md wave3-theme).
- `Palette::with_roles(given, dark)`: `palette(from:)`, its given roles in
  place and what they derive derived again (decisions.md palette-value).
- `contrast::{PAIRS, guard, ratio, solve}`, `defaults::base_tokens()`
  (design.md's `tokens base`), `gamut::map`.

#### The theming hub

The design and its reasons are in decisions.md m5-tools ("the
owner-approved theming design" and after) and m5-palette.

- **strand-theme.** 13 hue roles after the Material 3 ones
  (`Role::HUES`, `is_hue()`; `m3()` is `None` for them); `Partial::fill`
  derives missing hues by harmonising toward the accent and never
  changes given ones; hue roles are not contrast pairs.
  `Palette::extras()` and `name()` are the palette's extras and identity.
  `export::{json, base24}(&Palette, &TokenTable)` are pure writers over
  the resolved table (overlays included). `Quantiser::read_only(dir)`
  never writes the index.
- **strand-scene.** `TokenTable` has the hue roots (`HUE_ROOTS`) and
  reserves `palette` as a first segment (`is_palette_path`;
  `check::reserved_token`). Identity and extras are held apart in
  `TokenTable::palette` (`palette_value(name)`): they never spring, are
  never frozen and no token expression reads them. The template-only
  methods never reach the render thread.
- **strand-compiler.**
  - `Instance::palette()` evaluates `use palette` with no fallback; a
    pending wallpaper gives its last value or `PALETTE_PENDING`
    (`is_pending`), the one sentinel the outputs, the IPC request and
    the offline mount share. `Instance::tokens_now()` is the current
    table, overlays included.
  - The offline mount uses the persisted palette and a read-only
    `ThemeHost` (`Storage::read_only`), which writes nothing.
  - The other mode: the theme evaluated with `system.dark` negated, in a
    child env with fresh slots for the `let`s that reach it, never
    remembering a palette. It is one counted memo per instance
    (`hold_other_mode()`, `release_other_mode`, `other_table()`), held by
    each output or IPC `export` whose template reads `.light()`/`.dark()`
    and pulled on the logic thread after the tick's diff.
  - `template::Template::compile(file, src)` and `compile_expr` make a
    pure IR over a token-only scope plus the template-only methods
    `.red()`, `.green()`, `.blue()`, `.opacity()`, `.light()`, `.dark()`;
    `Template::render(current, other)` is pure and `Send`.
  - The `file` element (grammar.md `top_file`), checked by
    `check/files.rs`, lowers to `lower::ElementKind::File`.
    `check::files::templates` and `check::assets::check` touch the disk,
    so `strand check` and the LSP run them, not the loader.
  - Outputs are pulled: each mounted `file` is a content memo, and
    `Instance::take_outputs()`, called after the tick's diff, renders
    the changed ones on the logic thread (`OutputContent::Write` or
    `Failed`; (live-files) `Waiting { services }` while a service it
    reads is not `ServiceHost::ready`, `Leave` for a null `text:`).
    `Instance::output_targets` names the paths written now, and the
    writer drops its retries of every other path.
  - (live-files) A `text:` that `compile_expr` refuses only for reading
    the scope lowers to an ordinary chunk (`lower::FilePart::Value`),
    its value written by `template::write_value`; each `file` element
    carries the services its chunks read (`Element::services`, its own
    lowering frame merged into the enclosing one). `hex`/`argb` are VM
    builtins too; a token they get is read through
    `VmHooks::token(self: Rc<Self>, rt, expr)`, the instance's current
    token table.
- **strand-core.** A read-only `PersistStore` for the offline mount.
- **strand (binary).**
  - `strand export json | base24 | --template <file> [--palette
    <expr>] [-o <file>]` (`src/export.rs`); the socket request
    `Request::Export` renders against the live table through the same
    `export::produce`, and the CLI falls back to the offline mount when
    no shell answers.
  - The output host (`run/outputs.rs`) is on the logic side; rendered
    bytes go to the file writer thread (`strand-files`, Threads), so
    logic never waits on a disk or a child, and main never sees an
    output. The writer writes atomically, pre-registers its writes with
    the watcher (`Live::own_writes`), keeps a manifest in
    `$XDG_STATE_HOME/strand/files`, refuses unowned and `.strand`
    targets (an unowned one's notice offers `[replace]`), and retries
    failures. `run:` is debounced 200 ms, one run per file plus one
    queued, killed after 10 s; failures become notices and `strand
    watch` events, and the last good file stays. (live-files) A path is
    written at most once per 500 ms (`PACE`, the newest content landing
    at the window's end), and a `run:` written into by its own runs
    three rounds in a row is held (`LOOP_ROUNDS`, a standing notice).
    A `Waiting` output whose service has no run up
    (`Services::snapshot`) is a standing notice, and (build-ready) so is
    one still waiting after `SLOW_WAIT` (10 s) on a service that is up
    (`Files::slow_due`, the loop woken at `Files::wait`); a wait whose
    path no output writes any more (a reload removed or moved the
    `file`) is let go with its notice (`Files::let_go`).
  - `entry.rs` serves every one-shot command from one table
    (`entry::one_shot`).

### `strand-core`

A fine-grained push-pull graph, generic over value types
(`T: Clone + PartialEq + 'static`): `Signal` (state), `Memo` (lazy
derived), `Effect` (observer at the edge, e.g. the scene emitter),
batching into ticks, generational handles where a stale read returns an
error. Keyed collections publish `VecDiff`s and incremental
`filter/map/take/sort_by` keep keys. `Async<T>` keeps its last value and
exposes `pending`/`error`. The dynamic `Value` used by the VM is defined
by `strand-compiler`, not here. See `crates/strand-core/src/lib.rs`.

- One `Runtime` per logic thread, passed as `&Runtime`; it is `Rc`-based
  and not `Send`. Reads and memo closures return `Result<T, Error>`.
- The host loop calls `rt.tick(now)` and sleeps until
  `rt.next_deadline()` or the wake hook (`rt.set_wake_hook`);
  `rt.is_idle()` with no deadline means idle. When it wakes it calls
  `rt.stamp(now)` (raises the clock, runs nothing) before it applies
  the input it woke for, so a write that pauses an `after T while c`
  counts the time up to the wake; the harnesses that model the loop
  (eval, strand-web) stamp before an input's writes too. Each `Tick` carries the
  `errors` and `diagnostics` raised since the last one.
- The scene emitter calls `rt.watch(id)` per bound prop and turns
  `Tick::changed` (creation order) into `SetProp`s; `for` loops turn a
  collection's diffs into keyed `Create`/`Remove`/`Move`. A `for` over a
  plain list expression uses `rt.keyed_memo(key_fn, f)`.
- Mounting runs inside `rt.scope(..)`; `scope.dispose(rt)` drops its
  nodes, timers and handlers.
- Reload identity: `rt.reparent(id, new_owner)` moves a node before the
  old owner is disposed. A runtime fault freezes one component with
  `rt.suspend(scope)` (state kept, service events kept up to
  `MAX_FROZEN_EVENTS` per listener, input dropped); the value computing
  again (`Instance::thaw_recovered`) or the fixing reload calls
  `rt.resume(scope)`, or the reload reparents and disposes. A closed
  surface's content is frozen with `rt.suspend_closed(scope)` instead:
  the same, except that a sink marked `rt.keep_up_while_closed(id)`
  (the compiler's `on change` effects; a `persist` or settings tracker
  is not marked) is run at the end of each flush that dirtied it rather
  than held, an `on change` only noting the flush's value, and once
  more on resume, when it runs for what it missed or for a change in
  the flush that resumes it (decisions.md panel-change-closed).
  `rt.renumber(id)` renumbers a subtree after every node, as a
  reparent does, without moving it. Reloaded timers take over the old
  countdown with `rescale_from`.
- Handlers: each listener, timer and `on change` handler has a site
  (`rt.handler_site()`, `rt.site_of`) owning its tasks; disposing it
  cancels them at their `await`. `rt.spawn_for(site, fut)` runs
  graph-triggered events, rate-counted per site (the 30 writes/s
  guard); `rt.spawn_input(Some(site), fut)` runs external input, not
  counted up to its first suspending `await` and counted per run after.
  A service event's handler runs as input when its host made the queue
  with `rt.input_events` or `rt.external_events`
  (`EventQueue::is_input`): a command's `line` events are on an
  external queue, whose events, unlike a click's, are kept for a frozen
  listener (at most `MAX_FROZEN_EVENTS`) as a service's are
  (decisions.md proc-lines, proc-output).
  `<->` writes are not counted, nor those `f` makes in
  `rt.as_input(f)` (a sink mirroring what the host takes as input: the
  compiler's `read_start`, decisions.md list-start). Timers are
  `rt.after/every(_dyn)`; `on change` is `rt.on_change_each`
  (`rt.on_change_after_each` for the
  late phase), each target paired with the
  identity of the keyed object it reads, so it never fires on a sink
  switch; `on change` handlers run after the tick's other effects
  settle.
- Ordering: sinks run in a computed topological order over read edges,
  ownership and handler write edges. The compiler declares
  `rt.reads_from(node, &sources)` (the syntactic read set over every
  branch, even empty) and `rt.writes_to(handler, target)` before the
  first flush; then every sink runs exactly once per flush with final
  values. Undeclared edges are learned when first seen (a sink may
  re-run once). `writes_to` returns `WriteEdge::Ranked | Feedback`: a
  write edge that closes a loop is a feedback edge bounded by the
  runtime cycle guard, not an error. Listeners and woken tasks are
  ranked like sinks (at one rank, tasks before listeners before sinks);
  tasks woken from other threads are polled at the start of the next
  flush, never between sinks.
- Reload writes: `signal.set_reloaded(rt, v)` (and
  `xs.replace_all_reloaded`) change a cell while every downstream `on
  change` takes the value as its baseline instead of firing ("`on
  change` fires on changes, never at boot or reload").
- Keyed writes from throttled handlers land as one keyed diff
  re-applied by key (`Diagnostic::KeyedConflict` counts what no longer
  applies). Read collections without copying through `xs.with`,
  `with_untracked`, `get_key`.
- Service writes: `write_tagged(value, send)` with reports through
  `receive`; keyed list items through `KeyedSignal::write_item_tagged`
  and `receive_items(diffs, echo_of)`, which drops a write's echo
  (latest write wins per item); `forget_echoes()` when a service run
  ended unanswered. An async service call is `rt.async_memo(input,
  fetch)`.
- Service lifecycle (start on first reader, stop 5 s after the last
  leaves or goes invisible) is driven by the VM through `acquire` on
  mount or show and `release` in `rt.on_cleanup` or on hide.
- Introspection for the inspector, `strand watch` and the LSP:
  `rt.sources/observers/owned(id)`, `rt.site_of(handler)`.
- `state x = d persist` is `rt.persisted(&store, path, d, encode,
  decode)`: one `PersistStore::from_env()` per process
  (`$XDG_STATE_HOME/strand/persist`, one file per cell path), writing
  through one persist IO thread, so `fsync` never stalls a tick. `path`
  names one live cell, instance-qualified (`list[<key>].x`). A second
  live cell on a path in use is `Diagnostic::PersistPathInUse` and waits
  for the first to go. The `Persisted` handle offers `redeclare` (adopt a
  new default only when the value still holds the old one),
  `reset_reloaded` (`@reset`, a reload write) and `reset` (the overlay's
  `[reset]`). A write is never lost to the debounce: unmount,
  `rt.shutdown()` and dropping the last handle queue the live value.
  Instance-qualified files unclaimed for 90 days
  (`PERSIST_RETENTION`) are swept; plain paths never expire.
  `rt.persisted_keyed` persists a keyed list.
- Strand's own writes: `persist_store.on_written(..)` runs on the persist
  IO thread for every file about to be replaced or removed, before the
  rename; the binary hashes the content and pre-registers it with
  `strand-watch`.
- `state prefs from "prefs.toml" { … }` is `rt.settings_file(&store,
  path, fields)` (`strand_core::settings`), one `FieldSpec` per field
  over `toml_edit::Item` (re-exported). The `Settings<V>` handle gives
  each field a `Signal` whose writes are saved after 250 ms of quiet,
  keeping comments and order (a table written over a table, a
  dictionary's section or an inline table, is merged key by key); `reload(rt)` when the file changes (a
  syntax error keeps the last good values; unsaved writes never undone);
  `set_overlay`/`clear_overlay` (overlay over file over default; a
  read-only target's writes go to the overlay); a last-good snapshot
  per file; `redeclare(rt, fields)` for a changed declaration, a field
  keeping its type carried into the new program through
  `FieldSpec::with_carry` (the compiler's `value::translate`), each
  layer and the cell, one that no longer fits read again. Reports
  are `Diagnostic::Settings(SettingsNotice)`. Watcher hand-off: see
  `strand-watch`.

### `strand-compiler`

`syntax` (lossless lexer and parser with spans and recovery), `schema`
(builtin elements, services, functions and tokens as data), `ty`
(types), `check` (names, types, did-you-mean) producing `hir` (the typed
program), `lower` (bytecode), `vm` (evaluates bytecode against
`strand-core` signals and services; codecs for persistence and settings
files), `instantiate` (mounts a program and emits scene diffs),
`reconcile` (old program + new program → identity map → `SceneDiff` and
state migration). One crate serves runtime, `strand check` and the LSP.
The grammar is in `docs/grammar.md`.

Public interfaces:

- **Files** (`strand_compiler::source`): `FileId(u32)` indexes a
  `SourceMap`; a `Span { start, end }` is a byte range in one file.
- **Parsing** (`strand_compiler::syntax`): `parse(file, src) -> Parse`.
  Never panics. `Parse::tokens` is the lossless token stream. Trees are
  at most 256 levels deep (grammar.md, "Error recovery"), so passes may
  recurse on a 2 MiB stack; the checker's and the lowerer's expression
  recursion still grow the stack on demand (`stacker`), so a miss in that
  bound costs heap, not an abort.
- **Lowering into `strand-core`** (the VM's obligations): declare every
  read set with `rt.reads_from` and every assignment and `emit` with
  `rt.writes_to` as nodes are created; read keyed collections with
  `with`/`with_untracked`/`get_key`; tests (and debug builds) run with
  `rt.set_strict_edges(true)`, which reports each learned edge as
  `Diagnostic::UndeclaredWrite`/`UndeclaredRead`; `WriteEdge::Feedback`
  is not an error (only a static cycle among `let`s is); an async
  `let`'s input reads go on `memo.effect_id()`, a debounce's on
  `d.effect`/`d.timer`; keep `Persisted` handles for reload and reset;
  adopt other changed defaults with `set_reloaded`; node closures use
  their `rt` parameter or a `WeakRuntime`, never a captured `Runtime`
  clone (an `Rc` cycle that loses debounced writes); the binary calls
  `rt.shutdown()` on SIGTERM, SIGINT and normal exit before dropping
  the stores. The compiler meets this with `lower::reads`
  (`Program::reads(chunk)`, `Program::writes(chunk)`), resolved to core
  nodes by the instantiator (`ServiceHost::sources` for service fields).
- **Identity and change detection.** AST `PartialEq` compares spans, so
  reload identity and "did this handler change" use a span-insensitive
  structural hash over the significant tokens in a node's span;
  `reconcile` owns it.
- **Reconcile** (`strand_compiler::reconcile`): `Build` is a compiled
  config, plain data (`Send`): `Build::compile(prev, SourceMap)`
  inherits identities from `prev`. `Identity` gives every element,
  surface, call, `for`, `if`, `match`, handler and timer a `Sid` (source
  text through a token diff, then `id:`, then position). `Hashes` are
  Merkle hashes per handler and timer over everything they reach.
  `Report` is what a reload did (`EditClass` names design.md's edit
  table rows). `reconcile::loader::Loader` is the compiler worker's
  state (`.with_check(ExtraCheck)`: `strand run`'s D-Bus
  introspection); `boot()`, `changed(..)`, `rescan()`, `recheck()`
  commit the largest consistent set of changed files and hold the rest.
  A commit is cached under `$XDG_CACHE_HOME/strand/last-good/`, keyed
  by source hashes, `COMPILER_VERSION` and `Schema::fingerprint()`, and
  a config broken at boot starts from it; `store_cache()` runs after the
  build is sent on, so the disk write is never on the save-to-pixels
  path (decisions.md m5-open-reload).
- **Dates from text** (`strand_compiler::vm::clock`, doc-formats):
  `date_from_text(text, Zone)` and `date_from_number(n, Zone)` (a
  number read as its digits are; Unix time through the private
  `date_from_unix`) read a document's date text and numbers into
  `DateParts` (a date and its hour and minute, if any) in the zone
  given, which tests fix and `Zone::Local` takes from the system; `is_date(types, r)` says whether `r` is the schema's
  `Date`, and `date_value(r, parts)` builds one.
  `instantiate::parse_text` reads a `Date` with them, and the binary's
  `custom::coerce` reads a number as one.
- **Diagnostics** (`strand_compiler::diagnostic`): `Diagnostic {
  severity, code, message, labels, help, suggestions }`.
  `Severity::Note` is never a load notice. Editors and the overlay read
  `suggestions` (the proposed replacement as data), never the help
  text. `render` draws miette reports; `render_short` gives one
  `file:line:col: severity[code]: message; help` line each.
  `suggest`/`closest` are the shared, deterministic near-miss logic.
- **Schema** (`strand_compiler::schema`): everything the language knows
  before reading a config, as data, written in `schema/builtin.schema`
  and parsed once by `Schema::builtin()`. Service crates clone it and
  call `Schema::extend(text)`, which only adds (a duplicate is "declared
  twice"; atomic on error), then check with `compile_with`.
  `provisional` stubs are replaced in place by the first extension that
  declares the name. `handle record`s compare but `persist` and settings
  refuse them. Configs see contributed names as a prelude their
  declarations shadow; a config `service` named like a builtin shadows
  it with `check::shadows_builtin`, the runtime's own reads still
  reaching the builtin (spec.md 4.2). Members after `.` come from
  `schema::members_of`, the one table the checker and the LSP use; `///`
  comments document entries (`Schema::doc(&DocKey)`), and every builtin
  entry is documented (a test enforces it). `Schema::fingerprint()` is
  part of the compiled-output cache key. The schema's element kinds and
  props are the scene's, checked by `tests/scene_catalogue.rs`.
  `check::dbus::check(&hir::Program, &dyn Introspect)` and
  `check::paths::check` touch the outside world, so they are not part
  of `compile`; `strand check`, the loader and the LSP run them, each
  bringing the bus as its own `Introspect` (`properties`, `methods`).
  A `check::dbus::BusProperty` carries `emits: check::dbus::Emits`, the
  compiler's copy of strand-introspect's (crates/strand's `bus_emits`
  and strand-dev's workspace convert), for `check::dbus_unfollowed`.
  A top-level `action` is `hir::Item::Action`.
  `check::names::{is_identifier, nameable, listed, naming}` are public
  for the language server's hover and completion.
  `lower::Program::members` (`names_member(record, member)`) are the
  members the program names anywhere, for a host that changes what it
  offers other programs by whether a member is named.
  A shared name in two files: `check::names::notes` gives the
  `check::same_name` note; `lower::Program::owner_key` (`module.Name`)
  keys a component's cells and reload identity, so a name becoming
  shared re-keys nothing (decisions.md m6-w2-language).
- **Types** (`strand_compiler::ty`): `Ty` is `Error` (already reported,
  accepted everywhere), `Any`, `Null`, `Unit`, `Prim`, `Opaque`,
  `Enum`, `EnumType`, `Record`, `List(T, keyed)`, `Dict(K, V)`,
  `Optional`, `Async`, `Fn`, `Tuple` and `Union` (schema props only),
  with records and enums in a `TypeTable`.
- **Checking**: `strand_compiler::compile(&SourceMap) -> Compiled`
  checks every file as one program. It never panics and always returns
  a program: an unresolved name or ill-typed expression becomes
  `Ty::Error`, so one mistake gives one diagnostic. Scoping: components,
  surfaces, enums, `type`s, `fn`s, token sets, keyframes and custom
  services are global; top-level `state`/`let` belong to their file and
  are reachable elsewhere (and from the CLI) only as `file.name` when
  exported; tree `state`/`let` belong to their component, surface or
  list item. Checking is safe on small worker stacks
  (`stacker::maybe_grow`).
- **HIR** (`strand_compiler::hir`): the typed, resolved program the VM
  lowering, the reconciler and the LSP consume. Declarations are
  `DefId`s, local names `LocalId`s, every element has a program-unique
  `NodeIdx`; every `Expr` is typed. `Program::reference_at(file, offset)`
  serves go-to-definition, hover and rename; `Program::exports()` lists
  `file.name` paths for the CLI.
- **Lowering** (`strand_compiler::lower`): `lower(&hir::Program,
  &Schema) -> lower::Program`, plain data (`Send`), built by the
  compiler worker and handed to logic. Expressions are `Chunk`s of
  stack-machine bytecode (`Op`); the tree around them is a small
  structure the instantiator mounts (`lower::Node`).
- **VM** (`strand_compiler::vm`): `Value` is the dynamic value;
  token-bound values stay symbolic as `strand_scene::TokenExpr`, so
  `$surface.alpha(0.72)` reaches render unresolved. `Vm::eval` runs a
  chunk synchronously, tracking only what the run read; `Vm::handler` is
  a handler body as a future for `rt.spawn*`, cancelled by dropping.
  Errors are values: a failing binding keeps the prop's last good
  value, a failing handler's task returns an `Err`; calls nest at most
  `MAX_CALL_DEPTH` (200). A loop's frame is constant size.
- **Time-bound values**: `t`, `wave(…)`, `noise(…)` and a letter's
  `index`/`count` travel like tokens (`Value::Time`, "M4 vocabulary"
  above), and render evaluates them per node per frame. A time-bound
  value reaching logic (a comparison, condition, index, computing
  builtin, service argument, handler store) is an error value
  (`vm::value::time_in_logic`).
- **Services** (`strand_compiler::vm::ServiceHost`): the VM's only way
  to services; every method has a default.
  - `declare(rt, &lower::CustomService, types)` mounts a no-code service
    once at instantiation; `restart`/`stop` follow a reload that changed
    or removed it (only that one); `retype` hands a surviving service the
    new type table without restarting.
  - `keep(rt, service, Option<Duration>)`: a `graph` keeps history of
    the service's value, so it keeps running unseen, sampling at that
    period; `sampled` says whether its values are exact or polled.
  - `read(rt, service, field)` and `call(..)` (`fn` methods) must read
    through the graph (a `Signal<Value>` per field) so bindings depend on
    exactly that field. `read_keyed` publishes a list field as a keyed
    collection, so a `for` over it follows its `VecDiff`s.
  - (service-ready) `ready(rt, service) -> bool`, tracked: every
    service's `ready` (spec.md 5.6), which no schema declares; the
    checker types `svc.ready` as `bool` (`schema::READY`) and the VM
    reads it here, never through `read` (`vm::host::read_member`).
    `sources(rt, service, Some("ready"))` gives its cell. The default is
    `true`; the mock's is a settable cell per service
    (`SchemaHost::set_ready`, true from the start, so `strand export`'s
    files never wait); `StoreHost` and the config's own services answer
    from their `Client`'s live cell, `Composite` routes it as `read`,
    and an unserved plugin service is never ready.
  - `sources(rt, service, field)` and `action_writes(rt, service)`: the
    core nodes a read depends on and an action can write, declared
    before the first flush (a superset is fine).
  - `read_builtin`, `sources_builtin`, `acquire_builtin`,
    `release_builtin`: the runtime's own reads reach the builtin service
    even when the program declares one of that name.
  - `write(rt, service, path, value)` writes one `rw` leaf, so a
    concurrent sibling change is not overwritten; `write_item` writes a
    leaf below a keyed list item found by its schema `key`. Hosts tag
    writes and ignore their echo. The checker accepts an `rw` field only
    from a `state`/settings, a service or such an item.
  - `fetch(rt, service, method, args)`: an async method, run through a
    per-scope `rt.async_memo` created on first read; an argument change
    starts one fetch and cancels the superseded one; the value keeps its
    last result while pending. `call` is never asked for an async
    method. `fetch_reads` reads what a result depends on besides its
    arguments.
  - `action(rt, ActionTarget::{Service, Item(&record)}, name, args,
    ctx)` and
    `event(rt, service, event) -> EventQueue<Vec<Value>>`, the lossless
    queue an `on svc.event` listens to. A `from dbus` service's actions
    reach the custom service as `strand_services::custom::CustomAction`;
    (dbus-action-run) each one's run comes back as the store's keyed
    `runs` (`custom::CustomRun`: calls in flight, the oldest's Unix
    seconds, the last failure), which `CustomHost::read` answers as an
    `ActionRun` for `bolt.enroll` read without a call; an action the
    service could not take comes back as its `refused` event (index,
    why), the run's error until a run takes the next call, and
    `CustomHost::action` sends through `Client::act_or_refuse`, as
    `DynService::action` does.
  - A top-level `action`'s command is not a host call: the VM queues an
    `ExecRequest`, logic takes them after each tick's diff
    (`Instance::take_execs()`), and the strand crate's `Execs`
    (`run/exec.rs`) runs each on its own thread, one run per action plus
    one queued; a call of `action name(params) -> T` is an `Async<T>`
    answered from the command's bounded stdout. The capture thread owns
    the command's end (SIGTERM to the group, `KILL_GRACE`, SIGKILL, then
    reap), so no signal reaches a recycled group. `rec.running`,
    `rec.started`, `rec.error` and `rec.stop()` read and stop an action's
    run (`ActionRun`; `Instance::set_action_run`, `set_action_error`;
    decisions.md lockmon, action-error).
  - (proc-run, proc-ok, proc-list; decisions.md proc-run) What the
    compiler gives the host for a command action, `lower::ExecAction`:
    `argv` (`hir::ArgvPart::Text`, `Param(i)` one argument, `Spread(i)`
    a list parameter's items, one argument each, which the VM expands
    into `ExecRequest::argv`, so the host never sees a list), `paths`
    (the `path` and `[path]` parameters whose `~/` the VM expands, per
    item for a list), `ret`, `ok: Vec<i32>` (the exit statuses that are
    no failure, `[0]` unless `ok` is written; the host applies them to
    a command action's run and a `-> T` call; a polled command's are
    `hir::SourceSpec::Poll`'s `ok`, which the strand crate hands to
    strand-services' `custom::Source::Poll`), and `fields: Option<lower::ActionFields>` (the
    action's block: `record`, the block's record in the program's type
    table, and `fields`, each a `lower::CustomField` with its key path,
    as a `from listen` service's). The host serves a block exactly as
    it serves a `from listen` service named after the action: reads of
    `backup.percent_done` reach its service host under the name
    `backup` (`read`, `sources`, `acquire`/`release`), and `on
    backup.line(doc)` is `event(rt, "backup", "line")`, which says a
    handler hears the lines (`hear_lines`); global names are unique, so
    the name never collides with a service's. The strand crate feeds
    that entry from the run's stdout lines, through `LineSink` as a
    listen service's lines go (services/custom.rs), and a read never
    starts a command. (proc-language) The instance tells the host of
    each block through `ServiceHost::declare_block(rt, name,
    &ActionFields, types)`, at instantiation and on every reload (the
    record one of the new program's types), and calls `stop(rt, name)`
    for a block a reload removed when no block or service of that name
    remains; the default does nothing. `SchemaHost` mounts the block's
    cells as a declared service's (fed by `set` and `emit`), remounting
    them when the record or its fields' types moved.
  - (proc-run) A run's output reaches the program through
    `Instance::update_action_run(action, RunUpdate)`, applied in one
    flush: `reset` (a run started: `lines` emptied, `code` and `error`
    null), then `keep_from` (lines numbered below it left the front)
    and `lines` (each a `RunLine { n, text, stderr, open }`, replacing
    the kept line of its `n`, the open line redrawn or ended, or added
    after the last), then `code: Option<i64>`, then `error:
    Option<Option<String>>`, then `running: Option<(bool,
    Option<NaiveDateTime>)>`, each `None` leaving it as it is. The
    strand crate sends a run's end as one update (`exec::Ended`) after its last
    line, so the end order (spec.md 5.7) holds within that flush, after
    the block's last field merge and `line` events. `ActionRun` reads
    `running`, `started`, `error`, `code`, `lines` (in that order, the
    schema's), a `from dbus` action's run `code` null and `lines` `[]`.
  - `acquire`/`release(rt, service)`: a reader count. Mounted components
    and the top level hold what their body reads; a surface holds its
    body's services only while shown; a parked bar lets go of
    everything; a `let` or `fn` holds nothing itself. The service starts
    on its first reader and stops 5 s after the last leaves; a host arms
    the stop with core's timers on `release` (no synchronous disposal in
    scope cleanup). `acquire_field`/`release_field` hold each field read
    directly, which is what a `#[store(stream)]` field's stream runs
    for. A top-level surface's `open:` is lowered in the file's scope,
    before the surface's own, so a field it reads is held while the
    surface is closed (`bluetooth.request`'s pairing agent stays
    registered under a closed dialog; decisions.md bt-agent). Boot holds `instantiate::HELD_ANYWHERE` (`clipboard.history`)
    for the program's life when read anywhere (spec.md 8.1).
  - Several service crates, one host: `Instance::new` takes one
    `Rc<dyn ServiceHost>`, and `ServiceHost` (with `Value` and the VM's
    dynamic types) stays in `strand-compiler`: `strand-services`
    depends only on `strand-core` and never sees `Value`. A service runs
    on its own thread and never holds logic-thread cells:
    `#[derive(Store)]` generates a `Send` patch type the service thread
    sends over a channel, and a logic-side store applies the patches to
    its cells. Writes, actions and methods go the other way as messages;
    a method's result comes back as a patch completing its `Async`. The
    binary adapts each store to `ServiceHost` (a `Memo<Value>` per typed
    field), and a composite host routes each call by service name to the
    one member serving it (`SchemaHost::real` answers the rest at
    defaults), unions `next_wake` and fans out `wake`. No edge from
    `strand-services` to `strand-compiler`.
  - `next_wake(rt) -> Option<SystemTime>` and `wake(rt, now)` let
    wall-clock services wake the host loop only at minute boundaries
    (seconds only while a binding shows them).
  - `vm::schema_host::SchemaHost` serves every schema service at its
    defaults: `SchemaHost::mock` for tests (clock fixed at 2026-10-05
    09:41:07 UTC) and `SchemaHost::real`.
- **Storage** (`strand_compiler::instantiate::Storage`): `from_env`
  (one IO thread for persist and settings), `in_dirs` for tests,
  `none()`. Persisted cells use the VM's codec (`vm::persist`) and a
  path qualified by instance (`Clock.open`, `TopBar[<monitor
  id>].expanded`, `Row[<item key>].open`); `Instance::reset(path)` is
  `@reset` and the overlay's `[reset]`. Settings fields are each their
  own signal (`prefs.compact`). The watcher gets the files from
  `Instance::settings_files()`/`settings_sources()`, reads a changed file
  on its own thread, and logic calls `Instance::reload_settings_with`.
- **Instantiation** (`strand_compiler::instantiate`): `Instance::new(rt,
  Arc<lower::Program>, Rc<dyn ServiceHost>, Storage)` mounts the
  program. `Instance::tick(now)` (or `flush()`) returns `Update { diff,
  errors, diagnostics, notices, kept }`: one diff per tick, the boot one
  starting with `SetTokens { transition: Instant }`, later tables
  `Default`. The table is the built-in base tokens under the chosen
  token set, with the `use palette` palette (else `material(seed:
  system.accent ?? #7aa2f7, dark: system.dark, contrast:
  system.contrast)`).
  - History: each boot and reload works out the series the `graph`s
    keep, keeps a ring per series across reloads, binds `Prop::Backlog`
    and calls `ServiceHost::keep`; `histories()`, `set_history_clock`
    and `seed_history` (a glitch report's replay) expose it.
  - Theming (`vm::theme::ThemeHost`, kept across reloads):
    `material(image:)` returns an `Async<Palette>` holding the last
    image palette while one is quantised; `Instance::theme_files()` and
    `theme_files_changed` serve the watcher. A `use palette` that fails
    or has no value takes the last palette (`palettes/palette`), else
    the built-in.
  - `Instance::set_text(path, text)` is `strand set`; `get`/`set(path)`
    read and write exported `file.name` values, type-checked.
  - Each bound prop is one watched memo folding the base binding and its
    `when` blocks in source order (later wins); `if`/`match` are effects
    swapping branch fragments.
  - `for` keeps one item per key with its own value cell, following a
    keyed source's diffs (else `rt.keyed_memo`); a `.filter`/`.map`/
    `.take`/`.sort_by`/`.fuzzy` chain on a keyed source, or a `let`
    holding one, is one incremental view, so one new notification is one
    diff from the service to the scene. A `.fuzzy` step is core's map (an
    item to its `Match<T>` or null), filter and stable sort by score, and
    the lowering gives it the record it makes. Reads like `xs.len` are `Op::Keyed`,
    never building the list.
  - `await` on a pending value with nothing to wait on is an error
    value, never a silent null.
  - A `bar` is a keyed instance per `screens.all` item its `screens:`
    picks, keyed by `Screen.id`, with `screen` in scope. A bar whose
    monitor leaves is parked (nodes removed, scope frozen, services
    released) and returns as it was, or is dropped by
    `Instance::forget_screen(id)`. Every surface gets `Prop::Name`.
  - A surface's `on show`/`on hide`/`on dismiss` are always live; the
    rest of its body mounts when first shown, in the order written,
    except that a surface that starts closed mounts its body's
    `on change` handlers with it, each in its own scope, renumbered
    (`Runtime::renumber`) where it is written when the rest mounts.
    Hidden, it is frozen with `Runtime::suspend_closed`, under which an
    `on change` effect (and a debounce's duration) marked
    `keep_up_while_closed` is not held but run at the end of each flush
    that dirtied it, noting the value and running no handler, then once
    more on resume: it runs for what it missed and for a change in the
    tick that opens it, compared with the tick before (decisions.md
    panel-change-closed). A `popup`'s and (lock-polish) the `lock`'s
    content unmount instead; the lock's logic (`lock_logic`) uses
    plain `suspend`. The instance, not render,
    sends `show`/`hide`.
  - Runtime errors are located values (`RuntimeError`), the span the
    innermost failing operation's. `Instance::origin(node)` maps a scene
    node to its element. `Instance::freeze(&err)` suspends the faulting
    component and outlines it in red; `thaw` and reloads clear it. Each
    `flush` also tries the frozen faults' own expressions again
    (`RuntimeError::source`, the core node that failed) and thaws a
    component once all of them compute, listed in `Update.recovered`:
    not while a `lock` is shown, whose built-in field took over, nor a
    parked bar. A
    top-level fault is outlined and nothing is frozen. A handler's error
    (`RuntimeError::handler`, set by the handler's `reporting` wrapper)
    freezes and outlines nothing (decisions.md handler-fault); the
    wrapper reports a handler's error only when it differs from the one
    its last failing run reported with no run completing between
    (`Site::reported`, decisions.md handler-fault-repeat), or was
    reported in an earlier fault epoch: each `strand watch` that starts
    calls `Instance::report_faults_again`, which bumps it (decisions.md
    handler-fault-repeat-watch).
  - The host loop: `Instance::step(now, wall) -> (Update, Wake)`. The
    `strand run` logic thread feeds `screens` from the surface layer's
    monitor hooks, maps render's input to `event(node, name, args)`
    (delivered to the innermost element with a handler), `set_flag`,
    `set_size`, `set_box` and `write(node, prop, value)` (`<->` writes,
    type-checked), calls `step`, sends the diff, and sleeps until the
    logic deadline, the wall deadline (a realtime timer), input, a
    monitor hook or the wake hook. These take scene `NodeId`s from
    `Renderer::hit`. `SceneMirror` renders diffs as text for snapshots.
  - Live reload: `Instance::from_build` mounts a build;
    `Instance::reload(&Build) -> Report` mounts the new program beside
    the old, which hands over by reload key (the scope's path in the
    instance tree plus the node's `Sid`): scene nodes keep their ids,
    state cells are reparented (a changed default adopted only where the
    value still held the old one), handlers with an unchanged hash keep
    their tasks, timers rescale. While a `lock` is shown a build that
    changes a lock is not committed (`LockDeferred`), and every later
    build waits too until `lock_shown()` turns false (decisions.md
    wave2-runtime). `reload_hard` mounts afresh, keeping the old tree's
    service holds until the end of the next tick so no service stops.
  - Nodes outside the program (the error overlay): `external_create`,
    `external_set`, `external_remove`, `is_external`; they survive
    reloads, and input on them is the caller's.

- **M4 additions**.
  - Shaders (`check/shaders.rs`, feature `shaders`): a `shader "x.wgsl"`
    file is registered with the watcher (`Role::Shader`) and checked
    with naga as `strand_scene::shader::PRELUDE` followed by the file
    (diagnostics point into the file, the prelude's lines subtracted):
    one `@fragment`, no `@vertex`, each `@group(1)` uniform a `u_*`
    `f32` or `vec2`–`vec4<f32>` matching a prop (a prop the file lacks
    is an error; a uniform no prop sets is a warning and zero-filled).
    `Prop::Shader` carries
    the checked text and its slots, so render never re-reads the file;
    a failing save keeps the last good build. Without `shaders` the node
    draws nothing.
  - List windows: a `for` that is a `list`'s direct child mounts only the
    rows of the list's window, row state kept by key;
    `Instance::set_list_window(list, first, count)` (from
    `ToLogic::ListWindow`) mounts and unmounts rows and marks those ops
    `window` (decisions.md m4-lists-w1).
  - Drag and drop: the instance sets `Prop::Drag`, `Prop::Accepts`,
    `Prop::DropRows` and `Prop::NotRow`; a `Drop` from a Strand source
    is delivered with its `drag:` value, an external one as a `Drop`
    record.
  - The lock: only an `auth` success unlocks; the runtime then writes the
    lock's `open` false (at `SessionLock::Unlocking`, lock-polish, and
    again at every `Unlocked`, lock-int review, so a `true` written as
    it left that the unlock spent is not left standing), and a config write of
    `false` while locked is ignored with a warning. A lock's content is
    unmounted when it closes, as a popup's (its `state`s are the lock
    scope's), so its exit poses play. `lock_shown()` follows
    `ToLogic::LockState`, the compositor's state, not the `open` prop
    (shown while `Locked` or `Unlocking`):
    `Instance::set_session_lock(SessionLock::{Locked, Unlocking,
    Finished, Unlocked})`, which the binary maps from strand-surface's
    `LockState` (the compiler does not depend on strand-surface;
    decisions.md m4-lock-w1). Before any report since the lock last
    opened, `lock_shown()` is true while a `lock` on the scene is not
    `open: false`. A lock mounts one instance per monitor its
    `screens:` picks (`focused`, or a pick no monitor matches, mounts
    one on the focused monitor), sharing one
    lock-level `Env` of `state`s (one password, one attempt) and one copy
    of its timers and handlers (`instantiate::lock::lock_logic`); that
    `Env` is a fault bound, so a fault freezes only its instance
    (`Instance::fault_nodes`). An `input` bound to a shared `state`
    carries `Prop::Twin`, so the `Router` shares its text and caret
    across monitors. Checks: `check::lock_twice`, `check::lock_prop`
    (`layer`, `anchor`, `keyboard` on a lock), `check::lock_state_screen`,
    `check::lock_no_auth`, `check::lock_popup`, `check::secret_flow`
    (where a password's text may leak), and `check::lock_no_helper`,
    made by the binary's `strand check` (`check.rs`) when
    `strand_auth::default_helper` finds no helper, not by the compiler,
    the LSP or reload (decisions.md lockmon).
  - `compositor-rules`: `blur_rules(&Build)` (`strand/src/rules.rs`)
    lists the surfaces that blur, by namespace: a layer surface's own
    `blur` gives `blur`, a nested popup's `blur_popups` on its layer.
  - Checks live in per-concern submodules (`check/surfaces.rs`,
    `effects.rs`, `lock.rs`, `shaders.rs` and the rest); `attach` and
    `scrim` are allowed only on `popup` and `panel`.

- **Formatting** (`strand_compiler::fmt`): `format(src) -> Result<String,
  FormatError>`, the one formatter behind `strand fmt` and LSP
  formatting. It never changes a file's meaning: syntax errors give
  `FormatError::Syntax`, and a result whose tree differs from the input's
  up to spans is `FormatError::Unstable`. The output is idempotent,
  keeps comments and line breaks, and ends with one `\n`.

### Config files

`strand_compiler::source::find_files(dir) -> io::Result<Discovery>`
defines a config's **`.strand` module set**, and only that: `.strand`
files at most `MAX_DEPTH` (3) directories below the config directory,
dot-names skipped, symlinks followed, each file and directory claimed
once at its shallowest path; unreadable directories and dangling
`*.strand` links go in `errors`, too-deep directories holding `.strand`
files in `too_deep` (`strand check` warns), and `dirs` lists every
directory scanned by canonical path, link targets included. The loader
and `strand check` both call it, never a reimplementation, so they never
disagree on the module set. `strand-watch` does not depend on
`strand-compiler`: the binary calls `find_files` and hands the watcher
plain paths through its constructor and a `rescan` callback. `strand
check <file>` checks the file with the rest of its config (the default
config directory if the file is in it, else the file's own directory)
and reports only diagnostics with a label in that file.

It is not the watch set. Per design.md ("Change sources") the watcher
also watches `.wgsl` shaders, settings TOML, the wallpaper and other
referenced paths (collected by the compiler, not this scan), and the
canonical targets of linked files and directories.

### `strand-text`

Request/response over a channel on the text worker: `TextRequest { key,
text, style, max_width, scale }` → `TextLayout` (size, glyph runs,
caret stops). `TextStyle` (font, line height, alignment, ellipsis,
`max_lines`, `spans`) is documented in `strand-text/src/lib.rs`; weight
picks a face by CSS font matching and synthesises bold only for 600+ on
a face lighter than 600. A `TextSpan` sets a range's weight, italic,
colour, underline, strikethrough and (doc-formats) font family (a CSS
list, a generic appended when it names none, as for the style's font);
each `GlyphRun` carries its span's `underline` and `strike` rects, which
render paints in the run's colour. A run is either glyphs painted in
that colour or, `colored`, glyphs with their own (an emoji), which take
its alpha alone. Render draws the last delivered layout.

Contracts render relies on:

- Each `TextLayout` carries the `AtlasUpload`s for glyphs rasterised
  while producing it (render applies them to its atlas mirror in
  arrival order; their `GlyphPixels` are a mask or premultiplied RGBA,
  on the same pages), leases on the pages it uses (the worker never recycles
  a page a live layout draws from), and `atlas_pages` (the scale's live
  pages, so the mirror drops trimmed ones). Page generations are unique
  per process.
- The request channel also carries, in order, `drop_scale(scale)` (free
  a scale's atlas; render drops its mirror pages at the same time). The
  requests themselves wait in a map beside it, so `cancel(key)` frees one
  that has not started at once, its text with it.
- A panicking request does not kill the worker: it starts a fresh engine
  and answers with a layout whose `is_reset()` is true, on which render
  drops its mirror and every layout and re-requests. `reload_fonts()`
  (watcher's `CacheKind::Fonts`, via `Renderer::fonts_changed`) does the
  same with key 0. `Renderer::icons_changed` is the icon counterpart
  (`strand_icons::invalidate`, decodes dropped, icon surfaces repainted).
- Hostile-input bounds: `AtlasConfig::max_bytes` per scale (8 MiB;
  glyphs that do not fit are skipped and the layout `is_incomplete()`,
  which render re-asks a bounded number of times), `MAX_FONT_PX` (512),
  `MAX_TEXT_BYTES` (64 KiB) per request. A colour glyph past the bounds
  in `color.rs` (its paint graph's steps, the work of drawing it, its
  sides) is left out, as a damaged one is (decisions.md emoji-color).
- `TextLayout::carets` lists every cluster boundary per line (byte
  offset, logical x), from which render draws an `input`'s caret and
  selection and hit-tests clicks.
- `TextWorker::waker()` hands out the render loop's waker for render's
  other workers (image decoder, tooltip timer), so the binary wires one
  waker. Dropping the worker discards its queue.

### `strand-surface`

Owns the Wayland connection (smithay-client-toolkit): layer-shell
surfaces per output, `xdg_toplevel` windows and `xdg_popup`s, a 2–3
buffer shm pool per surface with buffer age, damage, opaque regions,
fractional scale + viewporter, frame callbacks only while
`Painter::wants_frame`, `wp_presentation` timing, output hotplug and
input as `InputEvent`s. It creates and updates surfaces from the
`SurfaceSpec`s and `SurfaceChange`s render reports (namespace
`strand-<Name>`, anchor, margin, size, exclusive zone, keyboard
interactivity, outputs from `screens`, mapping by `open`), and applies
compositor-animated poses.

Interface (main thread; `SurfaceManager<H>` owns the calloop
`EventLoop` and the connection):

- `trait SurfaceHost: Painter` (`src/manager/mod.rs`) is what the
  manager calls: `Painter`'s `paint`/`wants_frame`/`opaque_region`/
  `blur_region`/`surface_pose`/`input_region`, plus hooks with no-op
  defaults for surface lifecycle (`surface_attached`,
  `surface_entered`, `surface_configured` once per wakeup right before
  the first paint at that size, `surface_detached`, `surface_placed`),
  monitors (`monitor_added/changed/removed/forgotten`, the last 30 s
  after an unplug), frames (`frame_deadline`, `frame_dropped`), input
  (`input`, `cursor`, `press_serial`, `keyboard_state`,
  `take_clipboard_asks`), drag and drop, windows (`window_state`,
  `window_closed`), `compositor_caps`, `gpu_release`, `before_lock`,
  (lock-int) `settle_for_lock`/`lock_settle_owed`/`lock_settle_changes`/
  `lock_settle_ended`
  and `lock_changed`. The binary implements it on a wrapper around
  `Renderer`.
- `SurfaceManager::connect(host, Config)` / `with_connection`;
  `dispatch(timeout)` blocks while idle. Other sources go on
  `loop_handle()`; their callbacks get `&mut State<H>` and call
  `apply_surface_change(node, change)` for each `take_surface_changes()`
  entry, then `poll()` or `repaint(surface)`. `repaint_handle()` gives a
  `Send` `RepaintHandle` (`Request::{Repaint, RepaintAll, Poll}`);
  `take_input()` creates the `InputEvent` receiver (nothing is queued
  before it).
- **Frame pacing.** After a buffer commit a surface paints again only
  after that frame's callback or its presentation feedback; changes
  meanwhile coalesce. Exceptions: a new size or scale paints at once,
  and a frame unanswered for `THROTTLE_GIVE_UP` (1 s) no longer blocks
  (`Stats::throttle_given_up`), so a surface the compositor does not
  show paints at most once a second (decisions.md, m4-audit round 7).
- **Holds.** While `wants_frame` is false and `frame_deadline` is
  `Some`, no buffer is committed; a timer at the deadline asks again.
- `FrameClock` (`now`, `presented`, `discarded`, `predict`) is fed by
  `wp_presentation`; `PresentationClock` is the real one, `FakeClock`
  the injectable one; `predict` becomes `PaintTarget::time`.
  `PresentationClock::set_clock_id` also sets
  `strand_scene::backlog::set_presentation_clock`.
- **Monitors.** `MonitorId` is `"make | model | description"` without
  the output's own connector (wlroots' trailing ` (<connector>)` or
  ` (<connector> via <sub>)`, smithay's ` - <connector>`), each part
  trimmed and an empty description left out with its separator
  (`Unknown | Unknown`); identical monitors get ` #2`, ` #3`;
  `Screens::Named` matches it or the connector. (output-id-order)
  Identical monitors are numbered by their connectors' names
  (`connector_order`, a copy of `strand_services::outputs::by_name`),
  on or off, never by plug order. The `outputs` service's numbering
  counts the monitors connected but off: `SurfaceHost::output_ids()`
  (default empty; the binary's host returns
  `strand_services::outputs::ids()`, the running snapshot's connector
  and `Output.id` of every monitor connected, on or off, and empty
  while no run of `outputs` is up) gives `Screen.id` those ids when it
  names every monitor of an identity shown; else they are numbered by
  name among those shown and the connectors the list gives that
  identity. It is read at each plug and unplug and at each
  `State::poll` (where a list gone empty, the run stopped, renames
  nothing), and logic sends an empty diff when only the list changed,
  so a poll follows; a monitor shown whose id that changes (an identical
  one plugged in on a port named before its own, one unplugged, the
  list arriving) is unplugged and plugged in again with the new id, as
  one whose description changed is, so `Screen.id` is `Output.id`.
  (review round 2) With no list (no run of `outputs` up), a plug,
  unplug or new description renumbers only the monitors of the
  identity it changes (`Monitors::renumbering_after`), so an unrelated
  plug renames none; and nothing then says a monitor that is off is
  still connected, so it does not count: identical monitors shown are
  numbered among themselves, and `Screen.id` can differ from the
  `Output.id` a run gives once one is up (which renumbers them). `SurfaceId`s are
  stable per (node, monitor) while the monitor is remembered. The binary
  forwards the `monitor_*` hooks to logic as the `screens` service.
  (screen-position) `ScreenInfo` carries the monitor's
  `Monitor::position` (xdg-output's logical position, 0 while unknown)
  as `Screen.x` and `Screen.y`; `run/focus.rs` puts the list main sends
  in layout order (`run::layout_order`: by `x`, then `y`, a stable sort
  so plug order breaks ties), so `screens.all` and the first-monitor
  fallback of `screens.focused` follow it. A monitor moved is a
  `monitor_changed`, so the order follows the layout. The eval
  sandbox's screens take their place from the scenario's `x` and `y`
  (a replay's: each live output's position).
  `screens: focused` is one layer surface created without an output.
  (screens-focus) `SurfaceSpec::follows_focus` (`Prop::Screens` is the
  compiler's `FOLLOW_FOCUS` keyword, given to an instance of a `screens:`
  that evaluates to `focused` and to the lock's single instance) marks one
  whose `screen` is the focused monitor: `State::set_focused_monitor`
  pins it (and moves an open one), which the binary calls from
  `ToMain::FocusedScreen`. Any other `screens: focused` surface (a
  `panel` or `osd` with no `screens:`, or `focused` written) is the
  compositor's to place, focus set or not. An `osd` has an empty input
  region.
  (final-review) `SurfaceSpec::on_demand_panel` marks a panel with
  `keyboard: on_demand` that closes as it loses the keyboard. On sway the
  binary sets `Config::takes_keyboard_back` and
  `Router::set_takes_keyboard_back`, and such a panel is shown and closed
  as an `exclusive` one.
- **Placement** (`strand_scene::placement`, clamped to ±`MAX_LOGICAL`).
  A spec's `overhang` grows the buffer and moves the margins out,
  keeping margin + exclusive zone; the input region is the box inside
  (`SurfaceInfo::input_region`). A painter may replace it
  (`Painter::input_region`, applied at each commit,
  `SurfaceInfo::painted_input`): render does so for a `trigger: hover`
  popup that draws nothing itself and for a content-sized surface drawn
  short of its buffer. Render keeps the overhang even on centred axes
  and no larger than the margin on an anchored side, so a buffer never
  passes its output's edge. (centred-surface) On an axis in
  `SurfaceSpec::stretch` (render fills it, `placement::stretch_axes`)
  placement anchors both ends with size 0 (render keeps the overhang
  there within the margins), the configure giving the length, and `spec.width`/`height` there is only
  the content's. (shadow-buffer) A panel's or OSD's overhang only grows
  (`Renderer::reserve_reach`, from `Boxes::reach`), until
  `forget_kept_sizes` on a reload; a bar's, popup's or window's is held
  while its shadows spring and released at rest. `LayerConfig::fit` clamps a layer box to
  its output; the host passes the output's size
  (`Renderer::set_surface_bounds`) and render holds a content-sized
  surface's frame for the configure at its new size
  (`Renderer::set_resize_wait`, `RESIZE_WAIT`). A GPU-presented surface
  is held too: the manager sets its new size without a commit and render
  asks the GPU thread to present the last frame again
  (`GpuRequest::Commit`), the held frame waking the loop through
  `GpuHost::wait`. Spec changes render makes while the manager calls in
  are reported by `Renderer::has_surface_changes`; the host pings its
  loop so they apply at once.
- **Click-away catchers** (`SurfaceInfo::click_away`): a transparent
  layer surface on the same layer and output with where the surface
  takes input holed (`LayerConfig::hole_in`: the bounding box of
  `SurfaceInfo::painted_input`, else `LayerConfig::box_in`), and a whole-output one on every other
  output showing no surface of that node.
- **Keyboard.** One `wl_keyboard` per seat with xkbcommon keymaps and
  repeat, delivered as `InputEvent::Key` on the focused surface. Each
  keymap is also compiled with `xkbcommon` 0.8 (the release SCTK links;
  `seat::compile_keymap`) into `seat::LatinKeys`, so a non-ASCII key
  carries `KeyInput::latin` and `KeyInput::shortcut()` matches Ctrl+V
  under `ru` as `v` (`name`, what `on key(k)` sees, is unchanged). A
  press's `text` comes from `compose::KeyText`, each keyboard's own xkb
  and compose state from the locale's table, since SCTK's compose state
  can't be reset (decisions.md keyboard, piece 5). The focused keyboard's
  lock keys, layout names and modifiers are reported
  as `KeyboardState` through `SurfaceHost::keyboard_state` (`None` when
  none of ours has the keys); the host forwards them to
  `strand_services::keyboard::focused`.
- **Windows** (`NodeKind::Window`, `manager/window.rs`): an
  `xdg_toplevel` through sctk's `XdgShell` (with `xdg-decoration`),
  built from `placement::window_config` (a `max_*` below its `min_*`
  is raised, since `invalid_size` ends the connection); window geometry
  is the box inside the overhang. Which configure sizes are taken is
  `placement::window_kept_size` (with `Toplevel::echoes`); state goes to
  `SurfaceHost::window_state`, and `close` is `InputEvent::ClickAway`
  after `window_closed`. `State::window_ask` sends move/resize with the
  press serial, then hands the host an `InputEvent::PointerLeave` of the
  window (the press is the compositor's grab now), and the rest only
  where `wm_capabilities` lists them; asks before the window exists wait
  in `State::window_asks`. An unplugged output leaves its windows alone
  (the compositor moves them). Windows (and popups in them) are never
  placed (`surface_placed`).
- **Popups** (`NodeKind::Popup`): an `xdg_popup` nested in a mapped
  surface of `SurfaceSpec::parent` (the one last pressed), positioned by
  `placement::popup_config` with slide and flip; the gap is the popup's
  margin on its anchor side, 6 px only while `margin_set` is false (a
  tooltip 4; spec.md 5.1). Size or anchor changes reposition it. The
  manager shifts the box inside its parent's output itself
  (`placement::popup_shift`); a configure elsewhere than asked counts in
  `Stats::popups_moved`. A popup in a popup opens beside its anchor
  (`PopupConfig::aligned`, right unless `anchor:` says otherwise).
  Grabs: a popup grabs only when the press that opened it
  (`State::set_popup_cause`, from `SceneDiff::press`) is the seat's last
  press and within `GRAB_WINDOW` (500 ms), never under a non-grabbing
  parent popup, never for `trigger: hover` or a tooltip
  (`Stats::grabs`). One made again for a new size (`xdg_wm_base` below 3)
  grabs again with the press it had, at any age. Over a layer surface
  that has not the keyboard, it is made once the keyboard is there, or
  after 200 ms (`State::opening`). A `KeyboardLeave` of a layer surface or
  its popups is held for 50 ms and dropped when the keyboard comes back
  within the same tree (`State::held_leave`). Only a grabbing popup dismisses other grabbing
  chains, makes its layer surface `exclusive`
  (`State::holds_keyboard_for_popup`) and takes the keys (with
  `KeyboardEnter`/`KeyboardLeave` as focus moves). `popup_done` is sent
  as `InputEvent::ClickAway` before the popup and its children are
  destroyed innermost first; it is not shown again until its spec
  closes. A popup is placed again whenever its parent's origin changes.

**Compositor protocols** (`caps.rs` and `manager/`):

- *Capabilities* (`caps.rs`): the manager binds `wp_alpha_modifier_v1`,
  `wp_single_pixel_buffer_v1` and `ext_background_effect_manager_v1`
  when offered, notes `ext_session_lock_manager_v1`,
  `wl_data_device_manager` and `hyprland_*` globals, and calls
  `SurfaceHost::compositor_caps(&CompositorCaps)` at the end of its
  first wakeup (before any configure) and on every change
  (`background_effect` only once its `capabilities` event names blur).
  While the compositor does not blur, the host sends logic
  `ToLogic::BlurFallback` (`caps::blur_missing`) per surface whose blur
  regions change, which logic turns into `strand watch` notices.
- *Poses* (`manager/pose.rs`): right after `paint` the manager reads
  `Painter::surface_pose` and sets what changed as pending state (alpha
  modifier, viewport destination, margins via `placement::posed_margin`)
  on that frame's commit, or a bare commit. `SurfacePose` keeps the
  top-left corner; render's `strand_render::pose` decides what a
  placement can take. `State::clear_pose` drops a pose's scale and
  offset for the GPU hand-off. Render holds `Removed`/`open: false` until an exit settles.
- *Origins* (`manager/origin.rs`): `SurfaceHost::surface_placed(surface,
  (x, y))` gives a surface's buffer origin in the global logical layout
  when it changes (layer surfaces by `placement::arranged_area`, the
  wlroots order with our own exclusive zones only; popups from their
  configure). The host uses it for the tray's click point
  (`strand_services::tray::set_click_point`); a tray action takes that
  point only from a handler of an input event
  (`tray::set_input_probe(strand_compiler::vm::in_input_handler)`,
  `vm::INPUT_EVENTS`), else (0, 0).
- *Solid surfaces and scrims* (`solid.rs`, `manager/scrim.rs`): a
  single-pixel buffer scaled by the viewporter (shm fallback). A panel's
  `scrim` is a layer surface over the output's usable area one layer
  below the panel (a `top` panel with a scrim is raised to `overlay`);
  it doubles as the click-away catcher when the panel has one. A
  popup's scrim sits on its root surface's layer and takes no clicks.
- *Idle inhibition* (`manager/idle.rs`): `SurfaceSpec::inhibit_idle`
  gives each of the node's Wayland surfaces (lock surfaces included) a
  `zwp_idle_inhibitor_v1` once it is shown (the compositor has answered
  a frame: a frame callback or presentation feedback; Hyprland 0.57
  counts a layer's only once its alpha is above zero, decisions.md
  hypr-057), or when turned on in place; destroyed when turned off and
  before the surface goes (`SurfaceInfo::inhibits_idle`).
- *Fillets*: placement puts an `attach`ed box at its margin from that
  edge (0 while unset); render's `fillet.rs` grows the overhang along
  the edge and lets a clip group's fillets through
  (`Flattener::let_fillets_through`, `hold_to_box`).
- *Blur ladder* (`blur.rs`, `manager/effect.rs`): after each paint
  `Painter::blur_region` becomes a `wl_region` (`blur::region_rects`)
  sent with `ext_background_effect_surface_v1.set_blur_region` on that
  commit only when it changed; nothing while the compositor cannot
  blur, and resent when it starts (`SurfaceInfo::blur_region`,
  `Stats::blur_updates`). The binary logs one warning on the first
  frame that wants blur on a compositor that cannot
  (`caps::blur_fallback_reason`) and sends it as a `ToLogic::Notice`,
  which logic keeps for later `strand watch` subscribers.
- **Session lock** (`manager/session_lock.rs`). `State::lock()` asks
  `ext_session_lock_v1`; the host hears `lock_changed(LockState)`
  (`Locked`, `Finished`, `Unlocked`). Each lock instance is its own spec
  pinned to its output; every output with a live instance gets that
  instance's `Role::Lock` content surface (painted by the host like any
  other; `LOCK_FALLBACK_NODE` when there is no `lock` spec), the rest a
  manager-painted solid in `set_lock_color`'s colour, outputs plugged in
  while locked included. `State::lock_contents()`,
  `lock_content_on(output)` and `lock_content()` (the focused output's,
  else the first) name them. (screen-position) "The first" output, where
  the lock's single instance shows while no monitor is focused, is the
  leftmost in the layout (`first_in_layout`: least `Monitor::position`
  by `x`, then `y`, an unknown one as 0, 0, the lowest global at one
  place, an output with no monitor yet last), the key logic's
  `run::layout_order` sorts `screens.all` by, so the instance shows on
  the monitor whose `screen` logic gave it, also after a monitor moves
  while locked (`update_output` places the lock's surfaces again). `State::lock_instance_failed(node)` puts an
  instance's output back on the solid for the session; the binary calls
  it for a faulted, unmounted or never-drawn instance (not drawn
  `INSTANCE_FIRST_FRAME`, 3 s, after its configure while another has).
  A spec removed while locked leaves its content in place until a new
  spec wants that output. Keyboard focus is the compositor's; a focus on
  a solid is delivered as the focused output's content's (else the
  first's). `before_lock()` runs just before the request (the binary
  takes pre-lock stills there).
  (lock-int) A request a `lock` spec opening makes waits for Strand's own
  surfaces to settle first (`lock_settle.rs`):
  `SurfaceHost::settle_for_lock() -> Option<LockSettled>` (default
  `None`) settles them and names the surfaces to wait for
  (`LockSettled { surfaces, what }`); `None` asks for the lock at once,
  in the same call, adding no wait. Otherwise the request waits until
  each named surface is settled (gone, a GPU-held one once the GPU
  thread let go of it; unmapped; or no longer
  `SurfaceHost::lock_settle_owed`: its settled frame committed, a
  GPU-presented one's presented, which the host owes until the GPU
  thread's `Presented`), the host has handed over its surface changes
  (`SurfaceHost::lock_settle_changes`), and a `wl_display.sync` sent
  after that has come back (the stills are taken on another
  connection), looked at again after each paint, frame shown, surface
  gone or taken back and surface change (and `State::lock_settle_look`,
  which the host calls at such a present), or `LOCK_SETTLE_CAP` (25 ms)
  after the spec opened by a calloop timer of the manager's own; then
  `before_lock()` and the request. No frame callback is waited for: a
  surface whose settled frame is owed paints it at once, a callback
  still owed for the frame before notwithstanding (and `present_due` is
  true for it where the compositor has `wp_fifo_manager_v1`).
  `State::lock_settling()` says it waits. `State::lock()` called
  directly (a restart's fail-closed lock, the lock asked for again after
  `finished`) never settles and ends a settle in progress; the spec
  closing or going meanwhile ends it and asks for the lock all the same.
  However it ends, `SurfaceHost::lock_settle_ended(LockSettleEnd::{Settled,
  Cap, Closed, Stopped})` follows, and the binary's drops every mark
  (`Renderer::end_lock_settle`; `Renderer::lock_session_ended` does too),
  so a settled frame never painted snaps nothing later. The binary's
  `settle_for_lock` settles only for a lock that
  takes stills (a `thumbnail screen` in it, none kept yet):
  `Renderer::settle_for_lock() -> LockSettle { exits, closed, settled,
  going }` ends every running `exit` not under a lock (a closing
  surface's spec reports closed at once, and `demo::Main::sync` hands
  that change over in the same sync, before any paint) and marks each
  other surface not under a lock with a motion toward an end
  (`Animator::settles`: `busy` less looping `play`s) for one settled
  frame, its next painted one, where `Animator::set_settle` snaps every
  finite motion as `reduced_motion` does while clocks, loops and carets
  run on; `Renderer::lock_settle_owed(surface)` is true until it has
  painted it, or while it shows a closed non-lock node.
  (lock-polish) `State::unlock_after_exit(token)` holds the token while
  the lock plays its way out: the host hears `LockState::Unlocking`, the
  lock nodes shown with a two-way `open` are waited for until render
  reports each closed (`SurfaceSpec::closing` while it holds one open
  for its exit), and the token is spent once each mapped content
  surface has drawn the exit's end (`SurfaceHost::lock_end_drawn`, true
  by default; the binary's asks `Renderer::lock_end_drawn`) and that
  frame has shown (no frame callback or presentation it waits for: its
  own commit's, or the one asked for the GPU thread's present; one
  unmapped or gone waits for nothing; lock-int), looked at again after
  each lock paint and each frame shown, or `LOCK_EXIT_CAP` (1 s) after
  it came by a calloop timer of the manager's own, whose warning names
  the surfaces still owed. Render settles a lock that closed after its
  exit: each of its surfaces owes one more frame, the exit's end (what
  had no pose kept drawn), which a paint draws, or a preview finding
  the scene as last painted says was drawn, and then draws nothing new
  (`Renderer::lock_frozen`); what invalidates a surface (a new size, a
  new surface id under the root, a backend or asset change, a failed
  commit) draws that end again, never anything else. The settling and
  what the lock kept last until the lock opens again or the host calls
  `Renderer::lock_session_ended` (on `Unlocked` and `Finished`), so a
  renewal's detach and attach, or a refresh between them, keep it, and
  a lock made after `finished` draws afresh. Meanwhile
  `send_input` drops every event but focus and pointer enter/leave,
  contents stay on their outputs (a new output gets the solid), a waited
  node seen leaving and then open again (the lock asked for again) drops
  the token and the host hears `Locked`, and `finished` drops the token
  and is answered as any `finished` after `locked` (`Finished`, a new
  lock asked for; lock-int review). With nothing waited for, no timer
  or the lock still pending it is `unlock`. After an exit, as after any
  unlock, a lock spec open and not leaving is spent until it closes
  (logic slow to close it at the cap looks the same); the exit is
  followed on spec changes and when the outputs are reconciled.
  Invariants: `State::unlock(strand_auth::UnlockToken)` and
  `State::unlock_after_exit` are the only ways
  to unlock; a spec closing or going away never unlocks (a closed spec
  re-arms, so an open spec locks again only after it closed);
  `finished` without `locked` is a diagnostic and the lock counts as
  not shown; `Finished`
  after `Locked` is answered with `unlock_and_destroy` and a new lock is
  asked for once per session; nothing locks until
  `State::enable_session_lock()` (else `LockError::NotEnabled`), which
  the binary calls only once `auth`'s tokens reach `unlock`; a token
  given while pending is spent when `locked` arrives; without the
  protocol (`session_lock_supported()` false) an open spec gets
  `LockError::Unsupported` and the host hears `Finished`. Session-lock
  tests run only in the lock VM (`scripts/lockvm/scenarios/`).
  (lock-gpu) A content surface is drawn by the GPU thread
  like a panel's once render promotes it, never read back
  ("Surface hand-off" below). `State::renew_lock_content(surface) ->
  Option<SurfaceId>` gives up on the GPU for one: the old surface is
  destroyed as any held surface is (`gpu_release`), its
  `ext_session_lock_surface_v1` at once and its `wl_surface` once the GPU
  thread lets go, and its output gets a fresh content surface with a new
  id, drawn on the CPU until the lock ends (its handles never lent), the
  keyboard focus moved to it; the session stays locked (a
  `wl_keyboard.leave` of a `wl_surface` no longer ours, the old one's
  among them, is ignored; only a solid's counts as the focused
  content's). `State::is_lock_content(surface)` names a content surface.
  (lock-int review) Render holds a lock surface's clock across its
  hand-off to the GPU thread: its first presented frame, and the one
  after it, are drawn one period after the frame shown before them,
  and every later one behind the time asked by the time lost
  (`Renderer::presented_lag`), by at most `strand_render::HAND_OFF_MOST`
  (2 s, lock-4k), which the binary's `LOCK_GPU_BOUND` equals (a unit
  test in `run/gpu.rs` holds them together). (lock-4k) `Renderer::hand_off_took`
  is what the hand-off lost uncapped, for the log only, and
  `State::lock_asked() -> Option<Instant>` is when the lock asked for
  or held was asked for (right after `ext_session_lock_manager_v1.lock`),
  from which each lock surface's first commit, each renewal and each
  lend to the GPU thread are logged.
- *Drag and drop* (`src/dnd.rs`, as `manager::dnd`): a
  `wl_data_device` per seat yields `InputEvent::Drag*` (external
  payloads read through calloop without blocking, at most
  `MAX_DROP_BYTES`). Host hooks `drop_accepted`, `drag_source`,
  `drag_data` and `drag_image` drive acceptance and outgoing drags,
  which offer `dnd::exports_of` types plus a private
  `dnd::STRAND_MIME` type (another Strand process's drag is read
  through its exports). `State::carrying_drag()`.
- *Copy and paste* (`src/selection.rs`, `manager/pipes.rs`): after a
  key press reaches the host the seat drains
  `SurfaceHost::take_clipboard_asks()`. A copy is a `wl_data_source`
  with the text types and a private `STRAND_SELECTION_MIME`; a paste of
  our own selection is answered from memory, another program's read
  through calloop (`MAX_PASTE_BYTES` 1 MiB, `PASTE_READ_TIMEOUT` 5 s) as
  `InputEvent::Paste`. Neither runs on a lock surface nor while a lock
  is asked for or held (`State::clipboard_shut`).

Module map (`src/manager/`; the public API is re-exported from
`lib.rs`): `mod.rs` (`SurfaceHost`, `Config`, `SurfaceError`,
`Request`, `RepaintHandle`, `Stats`, `SurfaceInfo`, `State`,
`SurfaceManager`, node reconciliation), `layer.rs`, `window.rs`,
`popup.rs`, `catcher.rs`, `outputs.rs` (hotplug, identity, expiry),
`commit.rs` (geometry, paint, commit, callbacks, deadlines, feedback),
`seat.rs`, `protocols.rs`, `session_lock.rs`, `scrim.rs`, `pose.rs`,
`effect.rs`, `origin.rs`, `idle.rs` and `pipes.rs`; beside it in
`src/` but part of it: `dnd.rs`, `selection.rs` and `gpu_handoff.rs`.

### `strand-gpu`

The GPU backend is in every build and falls back to the CPU
(decisions.md m4-owner, gpu-first). vello_cpu into `wl_shm` draws every
still surface; the GPU draws a surface once it animates a large area,
from then on (decisions.md gpu-stay), and shaders. The binary starts the thread as the shell starts and keeps
it for the process; nothing in this crate runs, and no Vulkan library is
mapped, before `Gpu::spawn`.

**Boundary.** `strand-gpu` depends on `strand-scene`, wgpu 30
(`vulkan`, `wgsl`, `std`; no default features), vello_gpu 0.3 (`wgpu`,
`std`; no `text`: glyphs arrive as atlas images), vello_common 0.3,
raw-window-handle 0.6 and pollster; on no other Strand crate and no
Wayland crate. Its interface (`strand-gpu/src/lib.rs`):

- `Gpu::spawn(waker, GpuOptions) -> Gpu` starts the `strand-gpu`
  thread, which creates the instance, adapter and device, then draws a
  warm-up frame offscreen exercising every pipeline a first frame would
  build and records the present blit for both swapchain formats, before
  answering `Ready` (failure: `Unavailable`). `Gpu::send(GpuRequest)`
  never blocks; `Gpu::try_recv()` is drained when the waker fires on
  the main loop.
- Shutdown: dropping the `Gpu` (or `GpuRequest::Shutdown`) drops every
  GPU resource and the thread ends; while the shell runs the binary
  joins it after `Exited`, never blocking on a device drop. At exit,
  `run` calls `GpuHost::shutdown(GPU_SHUTDOWN)` (3 s) before the
  `SurfaceManager` drops, since a presenting thread holds the display
  and lent `wl_surface`s; a thread still running then leaks the manager
  (`std::mem::forget`). This is how "no swapchain outlives its
  `wl_surface` or display" holds at exit (decisions.md m4-audit).
- `GpuRequest`: `Attach { surface, handles: Option<RawHandles>, size,
  scale, opaque }` (no handles: readback only), `Resize`, `Release`,
  `Commit` (present the last frame again so pending state applies,
  answered `Committed`),
  `Frame(Frame)`, `Pass(PassFrame)` (a shader pass for a surface the
  GPU does not draw, drawn offscreen and read back; `input` is the CPU
  pixels a `Content` or `Backdrop` pass reads, `then` chains passes),
  `Shutdown`.
- `GpuReply`: `Ready(AdapterInfo)`, `Unavailable(GpuError)`,
  `Attached { surface, mode: GpuMode }`, `Released`, `Presented { at,
  waited, ran, .. }` (`ran` from timestamp queries; the thread never
  waits for a presented frame's GPU work), `Committed { surface,
  committed }` (false: it presented nothing), `Pixels`, `PassPixels`,
  `Failed { surface, key, error }` (the device stays up), `Lost`,
  `Leaked(Vec<SurfaceId>)` (a hung thread's presented surfaces, whose
  swapchains it leaks; between `Lost` and `Exited`), `Exited`. Every
  frame, commit and pass is answered, a panic included.
- Hangs: a readback waits at most `HUNG_AFTER` (10 s); past it, or on
  a wgpu panic after a driver reset, the request answers `Failed`, then
  `Lost` and `Exited`, and a hung device is leaked rather than dropped.
  (audit-hung-renew) Its swapchains are leaked too, with what the
  driver made on their `wl_surface`s (Mesa's explicit-sync surface), so
  the thread names them (`Leaked`) and the binary gives each a new
  `wl_surface` at `Exited` (`State::renew_surface`, same id) instead of
  taking it back to commit `wl_shm` on the old one.
  Render never reruns a shader file answered `Failed` with kind `Lost`
  in that process (`ShaderResults::lost`), so a looping file leaks at
  most one device. The thread keeps at most 64 pipelines and 16 pass
  readback buffers, LRU.
- `Frame` (`surface`, `id`, `size`, `scale`, `ops`, `uploads`,
  `retire`, `clear`, `snapshot`) is what render lowers its display list
  into (`strand-render/src/renderer/backend.rs`); the GPU thread builds
  the vello_gpu scene from the ops. `Upload`s (atlas pages, cached
  pixmaps; masks are always CPU-rasterised) live on the GPU until a
  frame lists them in `retire` or the device drops. An `Upload` wider
  or taller than vello_gpu's image atlas (4096 px, or the device's
  limit if smaller), or one the full atlas has no room for, is not
  uploaded and its frame is answered `Failed` with kind `Render`;
  render then forgets every upload that frame sent, uploading it again
  when a later frame draws it, and lists it in the next `retire`
  (audit-upload-size). `Op::BlurredRect`,
  `Op::Backdrop` and `Op::Snapshot` draw on the GPU what the CPU would
  have uploaded; `Op::Backdrop`'s `key` lets an unchanged backdrop
  reuse the last frame's pixels, and its textures come from a
  per-surface `pass::Pool` so steady animation allocates nothing;
  `Op::Pass`'s steps draw into a second per-surface pool
  (audit-pass-pool).
  `FrameSnapshot` is `None`, `Take` or `Keep` (the crossfade
  snapshot). The op and field contracts are documented on `Op` and
  `Frame`.
- `Readback` is `Bgra8Unorm` premultiplied rows (`wl_shm` ARGB8888
  byte order), padded to 256-byte rows, with its stride.
- `record_frame_phases`/`take_frame_phases` serve the animation bench
  (`strand-render/tests/anim_bench.rs`); off by default.

**Thread.** One thread and one device per process, shared by every
surface, started as the shell starts (`BackendChange::Start`) or on
first demand after a failure. The adapter is requested without a
surface (readback works whatever the WSI can do) and with
`PowerPreference::LowPower` (on a hybrid laptop, the integrated GPU
that composites). A software adapter (`DeviceType::Cpu`, lavapipe)
counts as no device unless `STRAND_GPU_SOFTWARE=1`, which CI's lavapipe
tier sets beside `STRAND_REQUIRE_GPU=1`. The thread waits only on its
channel and on presents, never on a timer.

**Promotion** (`strand-render/src/promote.rs`, a pure per-surface state
machine; decisions.md gpu-first). `Renderer` reports
`take_backend_changes() -> Vec<BackendChange>` and
`take_gpu_requests() -> Vec<GpuRequest>`, which the binary carries out
after every dispatch (starting the `Gpu` when requests come and none
runs), and hands every reply to `Renderer::deliver_gpu(GpuReply)`.

- Promote: when a device can exist, a surface goes to the GPU at the
  first large frame (≥ 0.2 Mpx of CPU damage) of an animation: a frame
  with a spring in flight, or the third large frame in a row 250 ms
  apart with no spring (a clock). A lone large frame is not an
  animation, nor is the frame a last spring rests on. Shader passes
  need the device without promoting.
- A promoted surface stays promoted for the rest of its life
  (decisions.md gpu-stay): `Promotion::frame` answers only whether this
  frame promotes, and nothing idle or small takes it back. Only a real
  failure does (`Promotion::force_cpu`, `BackendChange::Demote`): a frame
  that cannot be drawn (`GpuReply::Failed`), a lost device, an attach a
  failure overtook. A promoted surface that paints nothing asks for no
  wake, no frame and no request. The `Release`/`Released`/`take_back`
  machinery serves those failures and a destroyed surface; no route
  releases a live, healthy surface's swapchain.
- The device is kept for the process. `strand run` calls
  `Renderer::warm_gpu()`, or `Renderer::gpu_absent(reason)` when
  `strand_gpu::device_possible(&GpuOptions)` is false (no render node,
  no software adapter accepted): the device is then `Absent` and never
  asked for, as after an `Unavailable` of kind `NoAdapter`/`Software`.
  Other failures retry once at `promote::Device::retry_at`, then on
  demand at most every 30 s.
- A failed start or lost device is `GpuStatus::Unavailable`; promoted
  surfaces go back to the CPU at once with a full repaint. After
  `LOST_CAP` (3) `GpuReply::Lost`s the GPU is off until restart
  (`promote::GPU_OFF`); the count survives reloads.
- The Vulkan loader filter: before any thread starts (a
  `.init_array.00101` constructor) the binary sets
  `VK_LOADER_DRIVERS_DISABLE` from `strand_gpu::loader_disable(..)`:
  software drivers unless accepted, and the drivers of vendors with no
  render node (`strand_gpu::render_vendors()` from sysfs; nothing kept
  out when unreadable). It appends to an inherited list and sets
  nothing when `VK_DRIVER_FILES`, `VK_ICD_FILENAMES` or
  `VK_LOADER_DRIVERS_SELECT` is set. Spawned programs get the variable
  as inherited (`strand_services::child::set_own_var`).
- Under `reduced_motion` shader time stays 0 (`TimeContext::frozen`).

**Backends** (`strand_scene::Backend`, set by
`Renderer::set_backend(surface, Backend)` once the GPU thread answers):

- `Cpu`: vello_cpu into the surface's shm buffer.
- `GpuPresent`: the GPU thread presents through wgpu's WSI, chosen when
  the surface's capabilities offer `PreMultiplied` alpha (or it is
  opaque) and a non-sRGB `Bgra8Unorm`/`Rgba8Unorm` format; `Fifo`, full
  damage.
- `GpuReadback`: rendered offscreen and copied into the shm buffer by
  the main thread, committed as a CPU frame; for a surface an ending
  thread holds, and compositors the WSI cannot present to (a pixman sway
  with ANV). Never for a lock surface (decisions.md lock-gpu).

Negotiation: render reports `Promote(surface)`; the binary sends
`Attach` with `State::raw_handles` (none for readback-only surfaces);
the reply's `GpuMode` becomes the backend. A lock's content surface is
attached only with handles, to a device that is up and a thread that has
not stalled under a lock (below); its handles are asked for only then,
since a lent surface skips the manager's paints. A refusal that lasts
(its output renewed in this lock, `State::lock_kept_on_cpu`, or an
`Attached { Readback }`, released at once) keeps it on the CPU:
`Renderer::keep_on_cpu(surface)` pins it there (`Promotion::pin_cpu`).
One that passes (not mapped yet, a configure pending at another size,
the device starting, the thread stalled or ending) only undoes the
promotion (`Renderer::refuse_promotion`), so a later large frame asks
again. A surface's frames wait from
`Attach` until the reply, since its handles are lent to a WSI that may own
its buffers by then (decisions.md syncobj-lend): attaching costs about 2 to
28 ms on the GPU thread, once per surface.

**Frames.** Readback: `Painter::paint` copies in the last frame's
pixels and sends the current one, so frames run one behind and the main
thread never waits on the GPU; `Pixels` marks the surface via
`Renderer::deliver_gpu`. Present: the manager does not call `paint`;
the binary sends `Renderer::paint_gpu(surface, at) -> Option<Frame>`
once `Presented` has come for its last frame and `State::present_due`
says that frame's frame callback has too (decisions.md gpu-pace):
`State::ask_present_callback` asks for it as pending state before the
frame goes, and the present commits it. The swapchain is `Mailbox` where the
driver has it, since that callback already paces it, and `Fifo` otherwise or with
`STRAND_GPU_FIFO=1` (decisions.md gpu-mailbox). A `GpuRequest::Commit` is a present
too: where the compositor has no `wp_fifo_manager_v1` (`State::pace_commit`)
it asks for its callback and is in flight until `Committed`, which forgets the
callback if it presented nothing; with that protocol, where Mesa does not wait
for callbacks, the next frame goes along with it. One
present in flight per surface, and no surface's FIFO wait on the one GPU
thread. A callback is given up
on only where the compositor offers `wp_fifo_manager_v1`, after 1 s and twice
that for each present still unanswered (up to 64 s), since each goes into
the compositor's FIFO; where it does not, Mesa's present waits for it with no
timeout. A paint that
draws nothing returns no frame (wave-cost);
`Renderer::presented_due(surface) -> Option<Duration>` says one is due, so
the binary still runs the frame's reaction and gives the next one a wake
(decisions.md presented-quiet).

**Surface hand-off** (`strand-surface/src/gpu_handoff.rs`). One
`wl_surface` moves between shm and the WSI; it is never recreated, but
for a lock's content surface, renewed instead of taken back (below).

- `State::raw_handles(surface) -> Option<RawHandles>` lends the
  display and `wl_surface`. A lock's content surface is lent only after
  its first frame, the CPU's (the compositor counts the session locked
  once every output has one), with no configure pending at another size
  than its frames', and never once its output's content was renewed in
  this lock. From then until `take_back`, a destroy goes through
  `gpu_release` and the manager attaches no buffer (bare configure acks
  still go), since a WSI with explicit sync owns its buffers
  (decisions.md syncobj-lend). Needs `wayland-backend`'s
  `client_system` (strand-surface's `gpu` feature, on by default), which
  switches every crate to libwayland-client; the CPU-only build keeps
  the Rust backend.
- `State::hand_off(surface)`: the GPU thread becomes the only committer.
  The manager stops attaching, frame callbacks and `paint`, but still
  handles configures (`surface_configured` → host sends `Resize`) and
  sets pending state without committing; `State::sync_presented`
  (after each paint, sent or not) sets that paint's fade and its opaque,
  input and blur regions (decisions.md gpu-regions). What is pending with no frame
  to carry it, `State::take_owed_commit(surface) -> bool` reports, and the
  binary sends `GpuRequest::Commit` (decisions.md presented-quiet). A
  pose's scale and offset are painted into the GPU frames; its fade is
  delegated and set by `sync_presented` too (decisions.md
  example-shells).
- `State::take_back(surface)` after `Released` (or an `Attached {
  Readback }` for lent handles, or the thread's end) paints a full shm
  frame and resumes callbacks and pose delegation. Between `Release` and
  that commit nothing commits the surface.
- A handed-off surface the manager must destroy goes through
  `SurfaceHost::gpu_release`; the `wl_surface` lives until `take_back`,
  so the swapchain is always dropped first. A lock surface's
  `ext_session_lock_surface_v1` goes at once, so its output may get a new
  one (one per output, `duplicate_output`); so do a popup's `xdg_popup`
  and `xdg_surface`, so it is gone before its parent popup and before
  the next grab (decisions.md audit-popup-roles).
- (lock-gpu) A lent or presented lock content surface is never taken
  back for `wl_shm` once the GPU thread may have presented to it
  (decisions.md gpu-stay): it is renewed (`State::renew_lock_content`).
  The manager renews it itself for a configure at a new size or a new
  scale (a commit of the old size after the ack would be a protocol
  error), and acks a configure at its size at once. The binary
  (`GpuHost`) renews every lock surface the thread holds when the thread
  answers nothing for `LOCK_GPU_BOUND` (2 s, lock-4k) while a lock surface's
  `Attach` or frame waits on it: each request is timed from its sending
  or the thread's last reply of any kind, whichever is later, since the
  thread works through its requests in order (the bound times the
  thread's silence, never other outputs' requests queued ahead); the
  loop wakes for it, since a stalled thread sends nothing. (lock-4k) It
  is judged at the start of `GpuHost::pump`, on the replies just read and
  before the pump paints its presented surfaces, so a long paint is never
  taken for the thread's silence. That thread
  then gets no lock content until it replies again or a new one starts
  (`lock_stalled`). The binary also renews one lock surface on
  `GpuReply::Failed` (render's `Demote`), when the thread ends
  (`Exited`, the old `wl_surface` then goes at once), and when the
  built-in fallback shows on it (the fallback is painted by the main
  thread only). An `Attached { Readback
  }` for a lock (no swapchain was made) is taken back, released and
  pinned to the CPU.
- The binary's side is `strand/src/run/gpu.rs` (`GpuHost::pump` after
  every dispatch). A new `Gpu` starts only once every dropped thread has
  ended; then the binary calls `malloc_trim(0)` and mimalloc's collect.

**Shaders and effects.**
`strand_scene::effect::Effect::Shader(ShaderPass { code: ShaderRef,
uniforms, input: ShaderInput })`. `ShaderRef` is `Bundled(Bundled)`
(nine variants for design.md's eight effects; WGSL in
`strand-gpu/src/bundled.rs`; knobs in decisions.md m4-gpu-effects) or
`File(Arc<ShaderCode>)`. `ShaderInput` is `None` (draws in its box),
`Content` (a `filter:` pass reads its subtree) or `Backdrop`. Render
packs `uniforms` each frame in slot order and buffer units;
`ShaderCode::packed` lays slots out densely, and the GPU thread copies
each slot to its own binding. A bundled pass's reach is
`Bundled::reach(uniforms, scale)`; a file's pass draws inside its box.

The ABI (`strand_scene::shader::PRELUDE`, prepended by the checker and
the GPU thread alike via `ShaderCode::module()`): Strand supplies the
vertex stage over the node's box; the file supplies one `@fragment`
taking `StrandVertex` (`uv` 0..1, `pos` in buffer pixels) and returning
premultiplied `vec4<f32>`. `@group(0)` is Strand's (`strand: Strand`
with `time`, `size`, `scale`, `pointer` or -1; `strand_input`, 1×1
transparent for `None`; `strand_sampler`). `@group(1)` holds the file's
`u_*` uniforms, each its own `var<uniform>` of `f32`/`vec2`–`vec4<f32>`.
Values are in buffer units: lengths px × scale, angles radians,
durations seconds, colours premultiplied sRGB, the space Strand
composites and reads output in (decisions.md, m4-gpu-w2 review).

On an unpromoted surface a pass is drawn offscreen and read back into
the CPU frame, holding up to `GPU_WAIT` (8 ms), else the previous
result. On a promoted surface a node's own pass runs in the GPU frame;
a layer's bundled passes are `Pass` requests attached to the layer
(`strand_render::layers::Layer::gpu`), except backdrops a GPU frame
draws itself (`Op::Backdrop`). A backdrop blur is never a pass of its
own: a GPU frame draws it at the CPU's reduction (`Op::Backdrop`'s
`reduce`), and any other frame is the CPU's (lock-blur). A large
`filter: blur` is the CPU's offscreen group, kept at its reduction
(`offscreen::Drawn::k`): a GPU frame uploads it at that size and draws
it scaled up (`Op::Image` with `smooth` and the scaling in its
`image_transform`), as the CPU's raster does (lock-int). Render asks
for a bundled pass only while its node shows.

(shader-children) A `shader` that holds children is a layer of its own:
they are laid out as a `stack`'s, drawn into a texture of the node's box,
and the file reads that as `strand_input`. On a promoted surface this is
one `Op::Backdrop` over what the children draw, in the GPU frame, so one
may hold another; on any other the children are rasterised as a group and
sent as the pass's input. Such a surface is promoted at its first frame,
whatever its size and moving or not (`holds_shaded`), unless the GPU
failed a frame of it. Its first frame waits up to 60 ms for the pass
(a lock's, 8 ms);
until the pass's pixels are there, and where there is no device, the
children are drawn as they are. A nested surface (a `popup`) does not
count as a child. Input goes by the layout, not by where the shader
draws.

**CPU fallback** (no device yet, none, lost, or a build without `gpu`):
bundled effects use CPU versions (bloom → glow, glass → blur and tint,
particles capped at 1,000, tilt 2D, aurora static; CRT, chromatic and
wobble draw unfiltered); a `shader`
node keeps its box and draws nothing. A first frame never waits for
the device. `Renderer::gpu_status() -> GpuStatus` (`Unused`,
`Starting`, `Up`, `Unavailable { reason }`) goes to logic as
`ToLogic::GpuStatus` when it changes while `gpu_in_demand()` or once
`gpu_off()`; logic logs it once per reason, reports it to `strand
watch`, and keeps it for `strand report` and the inspector.

**Budgets and tests.**

- `.text` (`strand/tests/budgets.rs`, `TEXT_GATE_GPU`/`TEXT_GATE_CPU`):
  the default build at most 31,195,136 B, `--no-default-features` at
  most 27,262,976 B (decisions.md audit-text-gate-cpu, 2026-11-10, the CPU-only build's; audit-text-gate, 2026-11-10, the default build's; blocks-ci, 2026-11-07; services-merge, 2026-11-03; wave-cost,
  2026-10-30; services-round,
  2026-10-24, records each earlier re-base).
- Memory (`budgets.rs`), two legs since the device is warm wherever one
  can start (decisions.md gpu-first). Warm, under `STRAND_REQUIRE_GPU=1`
  with lavapipe: the bar warns above 242 MiB and fails above 252 MiB,
  the full shell 296 / 324 MiB, debug 288 MiB (decisions.md perf). Cold
  (`the_design_bar_with_no_gpu_keeps_the_cold_budget`,
  `the_full_shell_with_no_gpu_keeps_the_cold_budget`; no render node):
  no device is asked for, 42 / 52 MB and 76 MB / 128 MiB (96 / 92 MiB
  debug), no `libvulkan` or `libLLVM` mapped; skipped where a render
  node exists.
- `strand/tests/gpu_cold.rs`: wgpu, vello_gpu and naga reach `strand`
  only through `strand-gpu` (naga also through `strand-compiler`'s
  `shaders`), none in `--no-default-features`.
- `strand/tests/gpu_idle.rs::a_promoted_surface_stays_on_the_gpu_and_the_device_stays_warm`
  (CI, lavapipe): a large animated shader panel is promoted and
  presented once, matches the CPU strip, and hidden stays on the GPU with
  its swapchain (no `Released`, no second attach), the thread stays up,
  the process takes no wakeups for 4 s, and strand's own PSS after every
  later cycle is within 4 MiB of the first (decisions.md m5-open-budgets,
  pss-flake, gpu-stay).
- Hardware leg (`gpu.sh`, advisory): the same over three cycles on
  `/dev/dri/renderD128`, with backstops over the warm baseline of
  12 MiB readback and 16 MiB presenting (`STRAND_GPU_PRESENT=1`), and
  the promoted PSS printed against design.md's memory table. PSS leaves
  out the device's own memory; that is `drm-total-gtt` in fdinfo
  (decisions.md gpu-memory), and `strand-gpu`'s
  `a_warm_device_reserves_little_beyond_what_it_uses` bounds its idle part.
- GPU frames are compared with the CPU frame under their own documented
  tolerance, not `assert_matches_ref`'s.

### `strand-dev`

The developer tooling binary; `strand` never links it. It depends on
`strand-compiler` (with `shaders`), `strand-services-schema` (the
services' schema texts, not their runtime), `strand-introspect` and
`strand-core` (the inspector's socket protocol). So it shares the language
and the reactive core with `strand`, and links none of `strand`,
`strand-services`, `strand-render` or `strand-surface`, though its tests use
`strand-services` and `strand-render`.

The language server, `strand-dev lsp` (stdio, `lsp-server` and
`lsp-types`): `strand_dev::serve(&Connection)` runs the protocol against
the builtin schema; `serve_with(&Connection, Arc<Schema>)` takes the
schema chosen by the caller; `run_stdio()` serves stdin/stdout;
`capabilities()` is what it advertises. It uses only `strand-compiler`'s
public interfaces: `compile_with` per config, `hir::Program` for hover,
definition, rename and completion, `Schema::doc`,
`Diagnostic::suggestions` for quick fixes, `schema::members_of`,
`fmt::format`, and `source::find_files` for which files a document is
checked with (the default config directory if the file is in it, else
a workspace folder that is a config, else the file's directory, else
the file alone; decisions.md wave2-lsp). Open documents replace their
files' text; disk files are re-read on size or mtime change. Positions
are UTF-16, sync is full-document, diagnostics are published per config
after a 200 ms debounce (`initializationOptions.debounceMs`) and at once
on open and save; `initializationOptions.configDir` overrides the
config directory.

Code actions: each `Diagnostic::suggestions` entry is a quick fix in
its own file (one preferred, several not, except
`check::missing_key`'s first). `refactor::extract` is "extract
component" (`refactor.extract`): the element moves into
`NewComponent` with what it reads becoming named parameters; writes to
the parent's state, an outside `id:`, the `slot`, or a result that
would add an error refuse it (a disabled action where supported). With
`codeAction/resolve` the action is offered without an edit
(`refactor::offer`) and checked when chosen. `context.only` filters
both kinds.

Also here: the tree-sitter package (`crates/strand-dev/tree-sitter-strand/`,
linked into no binary), the reference generator (`strand-dev
reference`, `src/reference.rs`) and the inspector client (`strand-dev
inspect`, `src/inspect/`; protocol and write-back in "M5
interfaces").

### `strand-services`

The service contract. `strand-services` depends on `strand-core`,
`strand-watch`, `strand-auth`, `strand-fuzzy`, `strand-icons`,
`strand-introspect`, its
proc-macro crate `strand-services-macros` (re-exported) and
`strand-services-schema` (the builtin services' schema texts as
constants and `schemas()`, with no dependencies: what `strand-dev`
links instead of the runtime; each service module's `SCHEMA` is its
constant there). It never depends on `strand-compiler` and never sees
`Value`. Service state is typed Rust; where something is handled by
name it is `strand_services::Data` (`src/data.rs`), with `ToData` /
`FromData` / `SchemaType` for primitives, `Option`, `Vec` and derived
types. A `duration` below zero crosses as `Data::NegDuration` (its
size): `strand_services::Offset` reads it with its sign, for an action
that moves by a time (`media.seek(by: -15s)`), and `Duration` reads it
as zero (decisions.md player-raise-seek).

(proc-lines, proc-streams, proc-reason; decisions.md) `strand_services::proc`
reads every program Strand reads (a `from listen` or polled command,
an action's command, a `file`'s `run:`): `Framer` (bytes in, ended
lines and the one open line out, as a terminal shows them: `\r`
rewrites, `\b`, escape codes removed; spec.md 5.8), `Tail` (why a run
failed: stderr whole up to 4 KiB, else its first 1 KiB and last 3 KiB
at line boundaries, else stdout's last 1 KiB), `Ring` (an action's
last 1000 lines, at most 256 KiB) and `Reader` (`poll(2)` over a
command's stdout and stderr, each line tagged with its stream, with
backpressure: stdout is not read while more than 4096 lines or 4 MiB
wait for `line` handlers, stderr always is).
(proc-keeper) The keeper is the strand binary's own
hidden subcommand, `/proc/self/exe __keep`, dispatched first in
`main`, started on the first command action's run and joined to strand
by a socketpair: strand sends it a duplicate of each run's pipe read
ends (`Hold { run, fds }`, `SCM_RIGHTS` through `rustix`) and tells it
when it has read them to their end (`Release { run }`); when the
socket reaches its end (strand exited, crashed or was restarted) the
keeper reads every pipe it still holds to its end, drops the bytes and
exits when none is left. Its argv never matches `^strand run`.
(final-review) SVGs are drawn the same way, by `/proc/self/exe __svg`
(`crates/strand/src/apart.rs`):
`main` gives the renderer `strand_render::image::draw_svgs_apart`, the
image thread asks one drawing at a time over a socket pair, and the
process is ended after 5 s or past 1.5 GiB and otherwise when the thread
runs out of pictures; when it cannot be started, the picture is missing.
A program that does not call `draw_svgs_apart`
(strand-eval, a test, the site) draws them itself, as `svg` elements
always are, within `media/svg_guard.rs`'s bounds.

`strand_services::child` is the spawn contract: every program Strand
starts, in any crate, the keeper included, must run `child::restore_in_child()` as its
`CommandExt::pre_exec`, since the kernel keeps `MMF_DISABLE_THP` (set
once by `child::thp_off()` from `strand`'s ELF constructor) across
`fork` and `execve`. `child::INSTANCE_VARS` are kept from every child
(`GREETD_SOCK`); `child::set_own_var` restores variables Strand set for
itself.

- **A service** is a state struct with `#[service(name = "…")]`
  (options: `schema`, `action`, `call`, `fns`, `refused`, `thread`)
  and `#[derive(Store)]`; field attributes `#[store(rw)]`,
  `#[store(keyed)]`, `#[store(stream)]` (produced only while a visible
  reader reads it); events are `Event<T>` fields. The derive generates
  the `…Patch` (`Send`), `…Event` and `…Cells` (logic thread: `Signal`,
  `KeyedSignal`, `EventQueue`) types and the `Store`/`Cells` impls;
  field docs are held equal to the schema text's by test.
  `#[derive(Data)]` covers records (`#[data(name, key)]`, `key`
  implements `Keyed`) and unit enums; `#[derive(Call)]` covers action
  and async-method enums (a field named `item` takes the item called
  on; `#[call(name = "…")]` lets variants share a name across item
  records), with `FromCall::signatures()` held to the schema by test.
  `#[service]` implements `Service` (`NAME`, `schema()`, `Action`,
  `Call`, `call` for `fn` methods on the logic thread, `start`).
- **Service side** (`Cx<S>`, `src/cx.rs`): `state()`, `update(|s| …)`
  (changed fields as one envelope, one tick), `send(patches)`,
  `emit(event)`, `report(&write, |s| …)` (answers a write, tagged with
  field index and generation so the logic thread ignores the echo and
  drops a refused optimistic value), `ready()` (ends the boot phase:
  earlier updates are boot values `on change` takes as baseline; also
  ends the first frame's wait), `unready()` (service-ready: the values
  no longer hold, sent before an update that clears them; later updates
  are boot values again until the next `ready()`),
  `recv()`/`blocking_recv()`/`try_recv()`
  of `Msg::{Write, Action, Call, Visible, Watch, Keep}`
  (`#[non_exhaustive]`; `None` once stopped), `visible()`, `kept()`,
  `period(visible)` (how often a polled service samples now; `Ticker`
  follows it), `watched(field)`, `session()`/`system()` (one zbus
  connection per bus per runtime thread, pinged before reuse; an error
  without a tokio runtime), `notice`/`warn`/`resolve`, and
  `set_notify(f)` for a thread service with its own event loop. A body
  returns when stopped; one that errs while read restarts after a
  backoff (1 s doubling to 30 s, reset only after 30 s up).
- **Threads.** `Start::Shared`: the body runs on the one tokio
  current-thread runtime thread (`strand-services`, a `LocalSet`, so
  bodies need not be `Send`), started lazily and joined by
  `Services::shutdown`; stopping drops the future. `Start::Thread`
  (`#[service(thread)]`, a blocking `fn run(cx)`): a thread per run
  (`strand-<name>`), stopped by closing its messages; the next run
  joins the previous, and `shutdown` joins them (2 s at most).
- **Logic side.** `Services::new(rt, Buses, wake)` (`wake` called from
  any thread after every envelope); `register::<S>(rt) -> Client<S>` /
  `register_as`; `pump(rt)` applies waiting envelopes outside handlers;
  `wait_ready(rt, limit)` / `wait_ready_of`; `report` and
  `take_diagnostics`; `shutdown()`. `Client<S>` (`src/client.rs`):
  `ready(rt)`/`ready_cell()` (service-ready: the language's `ready`, a
  `Signal<bool>` per client, separate from the run's boot-hold flag; it
  is set true by the first pump after a flush has passed since the run's
  `Ready` arrived, as an ordinary write, so the boot values' rebaseline
  is spent and `on change svc.ready` runs; `Ready` wakes the loop once
  for that pump. It is set false at once on `Unready`, when the run
  ends and when it is stopped);
  `acquire`/`release` (reader count: the first acquire starts it; the
  last release sends `Visible(false)` and arms a `STOP_GRACE` (5 s)
  core timer that stops it; `release` disposes nothing, so it is safe in
  scope cleanup), `keep`/`kept` (a kept service runs with no reader),
  `polls`/`sampled` (from `strand_services_schema::POLLED`),
  `acquire_field`/`release_field` (stream fields get `Watch`), `seed`,
  `act`, `request` (both start a stopped service for that operation),
  counters (`readers`, `running`, `starts`, `stops`, `reports`), and
  `dynamic() -> Rc<dyn DynService>`, the by-index view the language
  side drives (`read`, `write`, `write_item`, `action`, `call`,
  `fetch`, `observe(f)` of `Applied::{Keyed, Event}`). When a run ends
  the cells forget its unanswered writes (`Cells::forget_echoes`). An
  action or write that reaches no run is not an error to the VM: the
  write is dropped and logged, the action logged and applied as
  `Service::refused(&action, error) -> Option<Event>` (e.g.
  `network.failed`); `dbus::idle_without_bus` does the same.
  A body that ends without reading its queue leaves the queued actions
  refused the same way as its `Cx` drops.
  `Client::act` still returns the refusal to Rust callers, and
  `strand_services::catch_refusals(f)` lets `strand call` answer
  refusals.
- **Failures are diagnostics.** A run that errs or panics is a
  `ServiceDiagnostic { service, message, notice: false, .. }`;
  `Cx::notice` raises one the user must act on (`notice: true`),
  `Cx::failing` one that holds while the run goes on (a failing poll;
  build-ready-standing: the compositor adapter not understanding the
  compositor, resolved when it does again, and no `strand-auth`
  helper), `Cx::warn` a one-off event the run survives (a copied image
  not kept, a password that could not be checked; `standing: false`,
  every other diagnostic is `standing: true`).
  `take_diagnostics()` yields each distinct message once (until a run
  stays up `RETRY_MAX` or ends cleanly); a notice that no longer holds
  comes back once with `resolved: true`, and (build-ready) so does a
  standing failure: a run's end, or an earlier run's `Cx::failing`,
  once a later run that said it is ready has stayed up `RETRY_MAX` since
  it started (`ClientInner::arm_settle`, so a run failing right after
  its first read is reported once over its retries); a `Cx::failing` by
  the run's `Cx::resolve`; any by a clean end, another failure in its
  place, `Client::restart`, `Client::stop_now` (a reload changing or
  removing a no-code service) or the stop after the last reader left.
  `strand run` logs them, sends them to `strand watch`, keeps the
  standing ones still open for a later watcher (`Shell::service_open`),
  and shows notices as overlay rows under `strand: services`.
- **Calls of one name on several records.** Variants sharing a
  `#[call(name)]` and taking items of different records
  (`TrayItem.activate()`, `TrayMenuItem.activate()`) are told apart by
  the item's record type.
- **Builtin services.** `Builtin::register(&services, rt)` registers
  them all; `strand_services::schemas()` lists their schema texts
  (`strand_services_schema::schemas()`, less audio and video without
  the `pipewire` feature). A real service keeps every field, `rw` mark
  and event of its provisional stub in builtin.schema. A new service
  adds its text to `strand-services-schema` and its store to `Builtin`.
  Each module's doc comment gives its sources, fields and limits:
  `system`, `cpu`, `memory`, `disk`, `keyboard`, `battery`,
  `brightness` (the screen's and the keyboard's backlights), `network`
  (NetworkManager, else iwd, never D-Bus-activated), `bluetooth` (BlueZ; its pairing agent,
  `bluetooth::agent`, registered while `request` is read; not a secret
  service, since action arguments are never recorded), `drives`
  (UDisks2, D-Bus-activated; its ObjectManager's signals and a
  `PropertiesChanged` rule per interface it reads,
  `dbus::properties_rule`), `notifications` (our own server;
  history in the persist store), `apps`, `idle`, `polkit` (our own
  authentication agent), `greetd`, `auth`, `media` (MPRIS; remote art
  through `art`; a player's icon and app from its `DesktopEntry`
  through `apps::AppIndex`, looked up on the blocking pool and again on
  `apps::changes()`), `tray`, `session` (logind), `outputs`, `clipboard`,
  `workspaces`/`windows`/`wm`, `audio`, `video` and `power`
  (power-profiles-daemon under either bus name, never D-Bus-activated).
  `auth`, `polkit` and
  `greetd` are `strand_services::secret` services
  (`strand_services_schema::SECRET`): never recorded, snapshotted,
  reported, or run from `strand call`; their answers are
  `strand_auth::Password`s in `Zeroizing` buffers. No-code services
  (`from dbus`, `file`, `dir`, `listen`, `poll`) run on the same
  contract as `custom::Custom`, one store per declaration;
  (doc-formats) a source's output is a `custom::Document` (`Json`,
  `Xml` (the root element as `Data`, and the document as written),
  `Pairs`, `Text`, and `NotXml`, text starting with `<` that is not
  XML, with why, logged once by its source), read by key path through
  `Document::get`, the fields' values through `Document::fields(&[FieldSpec])`
  (a `FieldSpec` whose `text: TextField` the binary sets from the
  declared type reads an XML fragment as written: one element of text
  alone, or, for `text`, a document holding none of the fields' keys,
  the root's own text through a field named `text` not counting; an
  `Xml` whose written text is `None`, a prolog before its root, is
  always data; (lines-list) a `FieldSpec` whose `lines: custom::Lines`
  the binary sets from a list type reads a whole document that is text,
  or pairs holding none of the fields' keys (`Document::by_line`), as
  its lines through `custom::lines_data`, `Lines::Records` reading each
  line as `read_line` reads a listen line), and
  whole through `Document::into_data` (an action's `-> T`, whose
  `-> [T]` over text the binary reads by `lines_data` too). An XML element is a
  `Data::Record` whose `ty` is `custom::ELEMENT` (`"<element>"`, which
  no identifier can be), holding `@attribute`s, then child elements
  and `#text` runs in document order; `custom::lookup(record, name)`
  is the one name rule (exact, `@name`, `p:name`, `@p:name`, then an
  element's text for `text`) used by XML key paths and by the binary's
  record conversion (a JSON key path stays exact), and `custom::element_text` an element's text
  content. `custom::xml` bounds what roxmltree is given (depth 128, 64
  attributes, DTD entities) before it parses; `Data::write_json` writes
  an element's repeated names as one array; a document is at most
  `custom::MAX_DOCUMENT` (4 MiB), a larger file refused whole, and
  `custom::decode_document` (also the binary's for an action's output)
  turns its bytes into text, windows-1252 under a Latin-1 declaration;
  `Client::restart`, `stop_now` and `unregister` serve their reloads,
  and commands run in their own process group, ended whole.
  Hooks the binary sets: `keyboard::focused` (from
  `SurfaceHost::keyboard_state`), `notifications::offer_replies` (from
  `services::follow_program`: whether the program reads
  `Notification.can_reply` or `reply`), `apps::changed()` (the
  watcher's `Apps`/`Icons` caches), `greetd::configure` (its `started`
  hook, which `strand run` sets to raise SIGTERM on itself),
  `auth::configure` (below) and `tray::set_click_point`/
  `set_input_probe` (see "`strand-surface`", origins).
- **Shared D-Bus plumbing** (`strand_services::dbus`, `bus`): `Daemon`
  follows a bus name through `NameOwnerChanged` and checks signals
  against the current owner; property reads are bounded by
  `READ_TIMEOUT` (5 s), calls to apps by `CALL_TIMEOUT` (2 s) or a
  caller's bound (`timed_for`). The shared thread's connections are
  counted per running body (`bus::with_user`) and close with the last;
  a service owning a bus name uses its own (`bus::own_session`). What a
  dropped body still has to say is a finalizer (`client::finalize`),
  awaited up to `FINALIZE_LIMIT` (500 ms) as the thread ends; blocking
  work still running then (an art fetch, a `statvfs` on a hung disk) is
  waited for up to `JOIN_LIMIT` (2 s) and left. Calls
  that may wait on an app run as tasks in a body-owned `JoinSet`.
  Pixels from D-Bus become bounded, content-addressed PNGs under
  `$XDG_RUNTIME_DIR/strand/pixmaps/<pid>` (`strand_services::pixmap`),
  each living while a `Pinned` handle does.
- **Language side** (`crates/strand/src/services`, the binary).
  `services::schema()` is `Schema::builtin_with(&strand_services::
  schemas())`, used by `strand check`, the live loader and `strand
  run`; `strand-dev lsp` serves the same through `strand_dev::schema()`.
  `StoreHost` is one store as a `ServiceHost`: a `Memo<Value>` per
  plain field (converted by `services::convert`), a `KeyedSignal` per
  keyed field fed by `Applied::Keyed`, an `EventQueue` per event;
  `write` refuses a non-`rw` field written whole. An async call made
  while nothing reads the service waits for a reader (decisions.md
  wave4-a3). `CustomHost` serves no-code services (`custom::coerce`
  to the declared types, which decide a list or one value and an
  element's text or its fields, `custom::coerce_noting` also naming
  the first value inside that did not convert, with its path; a `from
  listen` service's `line` event).
  No reload waits on a bus (`custom::dbus_check`).
  `services::set_text` is `strand set`
  (a signed number steps from the current value). `Composite` routes by
  service name, item actions by record, declared services first (a
  config's `service battery` shadows the builtin, spec.md 4.2, except
  `*_builtin` reads), and the rest (clock, calendar, `screens`) to the
  `SchemaHost` fallback. A service added to `Builtin` is served with no
  change here.
- **Tests** (`strand_services::testing`): `PrivateBus::start()` (a
  private `dbus-daemon` with no service directories;
  `start_activating` adds python-dbusmock activation) and
  `DbusMock::start(..)` (python-dbusmock). Both skip without their
  tool unless `STRAND_REQUIRE_DBUS` is set (CI), where they fail.

- **Compositor (`strand_services::wm`, the `workspaces`, `windows` and
  `wm` services).** Typed records in a `WmState`, and `wm::run(WmConfig
  { backend, wayland, events, desktop }, sink, requests)`, a future on
  the shared runtime stopped by dropping it. `sink` gets one non-empty
  `Vec<WmChange>` batch per change (keyed `VecDiff`s with a `Reset`
  first; focus, name, mode, keyboard layouts and rules, configured
  slots, `ConfigReloaded`, and `Sources` always in the first batch);
  state goes out once the adapter's first state arrives, or once the
  protocols have spoken when there is no usable adapter.
  `wm.config_reloaded` has one owner: the `wm` store emits it from
  `WmChange::ConfigReloaded`; the copy sent to `events` as
  `ChangeEvent::Compositor(ConfigReloaded)` is only the live-reload
  change source and must not become a second event.
  The stores share one run through `wm::WmHub` (one per `Services`
  runtime, `wm::hub()`): `subscribe() -> WmSubscription` starts it on
  the first subscriber, replays the current state to a later one (never
  a past reload) and stops it when the last drops. Runs are numbered so
  a stopped run's batch never reaches the next run. A subscriber's
  queue is bounded (`MAX_QUEUED` = 64): a store that stops draining gets
  one rebuilding batch instead. Each store subscribes from its body, so
  its 5 s grace keeps the adapter and the `strand-toplevel` thread
  across a read/unread/read cycle
  (`tests/wm_services.rs::the_compositor_stores_follow_sway_through_one_hub`).
  The hub owns the protocol thread (`ProtocolClient::spawn`); a stop
  only sends `request_stop`, and dropping the hub joins it (2 s at
  most). Each start takes `wm::configure`'s config, else
  `WmConfig::from_env(None)` afresh.
  Requests: `WmRequest { action: WmAction, reply }` /
  `WmSubscription::request(action) -> WmReply`, answered `Ok` or a
  `WmError`; a request dropped unanswered reads as `NotConnected`.
  Window actions (`focus`, `close`, `minimize`, `maximize` and
  `fullscreen` as toggles, `move_to`), workspace focus by id, number
  or name, and (ws-move) a workspace's move to a screen
  (`WmAction::MoveWorkspace`, failing `WmError::UnknownScreen` for a
  screen that is not on; `WorkspaceAction::MoveTo` takes the `Screen`
  record as a `ScreenName`) are translated per adapter (Hyprland in both dialects, sway,
  niri, the protocols); unsupported combinations answer `Unsupported`.
  `wm::detect()` picks the `Backend` (Hyprland, niri behind the
  default-on `niri` feature, sway through swayipc-types). The protocol
  client runs `ext-foreign-toplevel-list-v1`,
  `zwlr_foreign_toplevel_management_v1` and `ext-workspace-v1` on its
  own `strand-toplevel` thread and connection; `wm::merge` joins it with
  the adapter (decisions.md wave4-wm, laptop-toplevel, laptop-open).
  Source order: the adapter, then the wlr protocol (ids `wlr-<key>`),
  then `ext-foreign-toplevel-list-v1` read-only. An adapter that is
  connected but does not understand its compositor (`wm::understood`)
  sends `AdapterMsg::Degraded(text)`: the run serves the protocols as if
  disconnected, sets `Sources::degraded`, and retries on its backoff
  without flapping ids (`understood::Degradation`); the oldest store's
  subscription (`WmHub::subscribe_reporting`; a follower's plain
  `subscribe()` never reports) raises each new text with `Cx::failing`,
  and when it leaves, the next oldest store is sent the current
  `Sources` again and raises what still holds. Unknown events are
  ignored; a known one that cannot be read triggers a re-read
  (decisions.md laptop-resilience). Windows carry `app` and `icon` from
  `apps::AppIndex`, read on the blocking pool and refreshed by
  `apps::changed()`; `AppIndex::shared` gives `apps`, `windows` and
  `media` one read while any of them holds it. `Window::toplevel` (not a schema field) is the
  identifier thumbnails capture by. `wm::follow_focused_screen(&Services,
  Fn(Option<String>)) -> FocusFollower` holds one hub subscription on the
  services runtime until dropped and calls back with each new
  `WmChange::FocusedScreen` (a connector name, `None` when none is
  named). The binary's `screens` (`run/focus.rs`) holds a follower while
  the program reads the focus (the `screens.focused` cell has an
  observer, or the program names `Screen.focused`), let go
  `STOP_GRACE` after the last reader: `screens.focused` and
  `Screen.focused` are the monitor whose `name` the follower gives, else
  the first, and main hears it as `ToMain::FocusedScreen`. Schema texts:
  `strand_services_schema::{WINDOWS, WORKSPACES, WM}`.

- **Monitor configuration (`strand_services::outputs`, the `outputs`
  service).** `outputs::Outputs` runs on its own `strand-outputs`
  thread and Wayland connection and binds `zwlr_output_manager_v1`
  (≤ 4), the `wl_output`s (v4) and `zxdg_output_manager_v1` (≤ 3).
  `all` and `available` are published at each manager `done`, and
  again at a `wl_output`'s `done` that changed its name or mode (a head
  naming no current mode takes the `wl_output`'s). The outputs are read
  again (`Client::resync`, decisions.md outputs-resync, outputs-apply)
  when a change has no `done` for 250 ms, or when its heads disagree
  with the `wl_output`s and xdg-outputs 250 ms after they last changed:
  on a short connection of its own that binds the manager alone, reads
  to its first `done` and closes (`outputs::read_again`), its values
  taken into the heads of the same name. The manager bound at start is
  never stopped and every configuration is made on it (Hyprland 0.57
  keeps a stopped manager while its client is connected and follows
  the oldest manager that configured a monitor).
  `OutputsAction::{Apply, Test}` queue in order, one configuration in
  flight against the last `done`'s serial, every head included (the
  protocol's rule), made after a read when the heads may be behind;
  changes are validated before sending, since the
  protocol ends the connection on those errors, and a mode is the
  listed one nearest within 0.5 Hz (`outputs::pick`), else custom; a
  head on not given one is sent the mode it shows, or none when it
  shows none Strand can name (a Hyprland mirror), keeping its own.
  An apply answered `succeeded` is `succeeded` once the `wl_output`s
  and xdg-outputs show what it asked (its scale as sent, within 1/128;
  a head on with no `wl_output`, a Hyprland mirror, checked by its
  head for the place, transform and scale the apply changed of it until
  it has one), the heads read again and published before it when they may
  be behind, `failed` naming how they differ once they are quiet for
  1 s without it (`Client::unlike`).
  `cancelled` is retried from the new state up to `MAX_TRIES` (3). A
  lost connection empties `all`, fails what is in flight and ends the
  run. `outputs::configure` points later runs at a socket (tests:
  `crates/strand-services/tests/outputs.rs`).

- **Clipboard (`strand_services::clipboard`, the `clipboard`
  service).** Runs on its own `strand-clipboard` thread and connection
  over `ext_data_control_manager_v1` or `zwlr_data_control_manager_v1`
  (v1, no primary selection). Fields `available`, `text`,
  `holds_image`, and `history` (keyed, stream). A selection marked by
  `x-kde-passwordManagerHint` (or whose hint is unreadable) is secret:
  read no further, recorded and logged nowhere. The selection found at
  bind is not a copy and is never recorded; the run is ready only once
  that bind's sync is answered. History (`clipboard/history.rs`) is
  kept only while watched, bounded (`Caps::DEFAULT`) and saved under
  `<state>/strand/clipboard/` (0700/0600, atomic writes; a corrupt file
  is an empty history and a `Cx::warn`). A copy is held by the
  process-wide `strand-clipboard-keep` thread (`clipboard/keeper.rs`),
  so it outlives the run's stop. Without data control `available` is
  false and actions fail as `failed`. Tests:
  `crates/strand-services/tests/clipboard.rs`, `compositor_matrix.rs`.

- **Audio (`strand_services::audio`, the `audio` service; cargo feature
  `pipewire`, on by default).** `Audio::spawn(AudioConfig, sink)` runs
  pipewire 0.10.1 (`v1_0_0`) on its own `strand-pipewire` thread (the
  `audio` store runs the same loop, `thread::run`, on its service
  thread). Dropping the handle asks it to stop and returns at once
  (safe on the shared runtime); `stop()` also joins, which blocks
  briefly and belongs off the logic thread. `sink` gets one non-empty
  `Vec<AudioChange>`
  batch per burst on that thread and must never block: `Connected`
  (first in the first batch), keyed `Sinks`/`Sources` diffs by
  PipeWire id (an id reused for another device is a `Remove` and an
  `Insert`) and `Streams` by `object.serial`, the defaults,
  `Serials`, and `Levels` (at most one per meter per `audio::FRAME`).
  `AudioDevice` is exactly the schema's record; `audio::Mirror`
  applies the stream.
  `request(AudioAction::{SetVolume, SetMuted, MakeDefault, MoveStream,
  SetProfile}) -> AudioReply` (`.await`, or `wait()` outside a runtime)
  answers `Ok` once PipeWire was asked, or an `AudioError`; dropped
  unanswered reads as `NotConnected`. Actions before a connection settles wait in order;
  with no connection they answer `NotConnected` after `audio::GRACE`
  (2 s). A connection settles once its syncs and the `default`
  metadata are back, or after `audio::SETTLE` (3 s); until then the
  last state stays, so a daemon restart never flashes an empty sink. A
  daemon that never answers its first sync is dropped after
  `audio::UNANSWERED` (6 s). The `default` metadata is re-bound
  `audio::REREAD` (250 ms) after a client comes or goes. `DeviceRef::
  Id { id, serial }` names a device only while that id holds that
  `object.serial`, else `UnknownDevice`.
  Every language-side write arrives as `SetVolume`/`SetMuted`; relative
  `strand set` steps are resolved generically by `services::set_text`
  (there is no relative action; decisions.md m6-services). Volume and
  mute go to the card's active `Route` when there is one, else the
  node's `Props`. The thread reports a volume it wrote exactly as
  written (within the last `audio::ECHOES` writes).
  (audio-routing) `MoveStream { stream, to }` writes on the `default`
  metadata what pipewire-pulse writes for `pactl move-sink-input`
  (subject the stream's node: `target.node` cleared, `target.object` the
  device's `object.serial` as `Spa:Id`, both cleared for a move onto the
  default of its direction, so the stream follows the default again),
  through `set_property_cstr` with fallible `CString`s; a player moves
  only to a sink, a recorder of a source to a source, a `monitor` to a
  sink, else `WrongDirection`; a stream as target, a device as stream or
  an ended stream is `UnknownDevice`, no metadata `NoDefaultMetadata`.
  `AudioStream.device` is read from the Link globals, which `Follow::
  Audio` now keeps too (no binding; they mark the state for publishing
  only while streams are followed): the listed device with the most
  links, the lowest id on a tie, else null. Each card (`Audio/Device`)
  subscribes `Route`, `EnumProfile` and `Profile` and keeps its
  `object.serial`; a new set of profiles, announced by the params'
  flags, is shown only once the core sync issued after it is back.
  `AudioDevice.profiles` lists its node's card's (`device.id`) best
  first, without `off`; `AudioProfile.card` is the card's
  `object.serial` (else its global id), a field the schema declares,
  since the language side keeps only declared fields of an item it
  hands back. `SetProfile { card, profile }` writes the card's
  `Profile { index, save: true }` (`wpctl set-profile`), else
  `UnknownCard` or `UnknownProfile`.
  The store (`audio::AudioStore`) maps writes of `audio.sink`/`source`
  to the default device and item writes to `DeviceRef::Id`, refusing a
  write from an item held past its device (`Write::held`). Each write is
  answered tagged by the first batch that shows its value, or with the
  device as it is when refused or unseen within `audio::ANSWER_WAIT`
  (1 s); answers go in write order per cell. Streams (`audio.streams`,
  keyed by `object.serial`) are bound only while watched; this shell's
  own meters are left out. (nightly-green) The meters' streams ride a
  connection of their own, made with the first meter and closed with
  the last: a stream never shares the client that binds the `default`
  metadata, since PipeWire stops reading each while it waits for the
  other's pong. (audio-routing) `AudioDeviceAction::{MoveTo,
  Select}` map `st.move_to(dev)` (refused, logged, when the stream item
  or the device item names one that left, as `make_default()` is) and
  `p.select()` to `MoveStream` and `SetProfile`; the thread's refusals
  are logged. `strand_services::video` runs the same loop
  following only video nodes and links (`camera` or `screencast`).
  `levels(device, bars)` is a service fn over `meters` (64-band
  spectra), leased per evaluation (`ask_levels`/`release_levels`,
  `audio::LEVELS_LEASE` 1 s); `audio::bars` maps bands to at most
  `MAX_BARS` (512). `set_levels(targets)` replaces the meter set; the
  store passes only what visible readers want. `audio::tap_levels(
  target, f) -> LevelTap` is the `spectrum` element's hook (held by
  `run/feeds.rs`): it asks the running store to meter `target`, passed
  to the loop only while a reader is visible (`Cx::visible`).
  `audio::configure` points later stores (`video`'s too) at a socket
  (tests). The taps and the `audio::configure`/`wm::configure` targets
  are process-wide (decisions.md wave4-wm fixes r1). Without
  `pipewire` the module is
  absent and `audio.*` answers at the schema's defaults.

- **Auth, spectrum and capture feeds.**
  - `auth` (`auth.rs`, schema
    `strand-services-schema/src/auth.schema`, `AUTH`): its store runs a
    `strand_auth::Client` (helper started with `restore_in_child`,
    killed when the store stops); each conversation is a blocking task
    whose texts and prompts become `message` and `prompt`. While
    `auth::LockSignal` says a lock is shown the store keeps a
    conversation open; `LockSignal::wake` (each key and pointer event on
    a shown lock) restarts one stuck on a prompt PAM asked after
    `READER_WAIT` (2 s) (decisions.md m6-lock). The password is a
    `strand_auth::Password` from arrival at the service, that copy wiped
    once sent (the copies logic made on its way are ordinary text,
    "Residual risk" above). A success
    hands the `UnlockToken` to the `auth::UnlockSink` set by
    `auth::configure(AuthConfig { .. })`, which passes it to the
    surface manager's unlock (a conversation with no password in it, a
    finger's, mints one too). A submit arriving during a check is
    dropped. A refused password sets `failed`; one with no password in
    it leaves `failed` as it was; a check with a password that could not
    be made goes to the `auth::FailureSink`. The blocking
    task calls the sinks itself with the `auth::SessionTag` read at its
    start, so a check outlives a store that stops mid-check.
  - Spectrum: each meter's data thread keeps 4,096 mono samples in a
    ring (`audio::spectrum::Ring`); a reading with sound carries
    `Levels::bins`, a Hann-windowed 2,048-point FFT
    (`audio::spectrum::Fft`) folded into `spectrum::BANDS` (64) bands
    from 40 Hz to 16 kHz, −72 dBFS..0 as 0..1. Silence sends nothing, so
    no FFT runs (`tests/audio.rs::a_test_tone_lights_its_spectrum_band`).
  - Window thumbnails: `wm::capture::capture_window(window, max,
    on_frame) -> CaptureTap` captures through ext-image-copy-capture on
    the `strand-toplevel` thread, one session per window while any tap
    lives, frames only on damage and at most `capture::MAX_FPS` (15);
    `on_frame(None)` once when the window closes. `CaptureFrame` is
    premultiplied BGRA scaled to cover `max`; the callback runs on the
    protocol thread. Frames reach render through the binary
    (`Renderer::feed_frame`) only while the thumbnail is visible
    (`take_feed_demand`, `FeedKind::Thumbnail`, sizes rounded to
    `THUMBNAIL_STEP`); `run/feeds.rs` holds one tap per node.
  - Screen thumbnails: `wm::screen::capture_screen(connector, max, f)
    -> ScreenShot` takes one frame on a `strand-screenshot` thread
    (ext output capture source, else `zwlr_screencopy_manager_v1`);
    `f(None)` on any failure or after `SHOT_WAIT` (3 s); a dropped
    `ScreenShot` never calls `f`. `run/feeds.rs` maps `Screen` ids to
    connectors and takes a shot each time the node becomes visible.
    Before a non-lock surface maps, `Feeds::before_map` takes stills of
    the monitors its thumbnails name and holds its first frame (`HOLD`
    300 ms), so a thumbnail never captures the surface showing it;
    `Feeds::feed_first_frame` feeds them to that frame, as it does a
    lock's, and a thumbnail fed one keeps it at any later size.
  - Lock stills: in `before_lock` the host calls
    `Feeds::take_lock_stills` (`LOCK_STILL_WAIT`, 500 ms, blocking); a
    lock thumbnail shows only that still, never a live frame, and the
    stills go at the lock's end (`Feeds::lock_ended`). A monitor
    unplugged or changing connector during the lock loses its still. A
    thumbnail fed nothing is `blank` (`NodeFlag::Blank`, `t.blank`).
    Bounds (`STILL_MAX`, `STILL_KEEP`, `SHOT_GIVE_UP`) are in
    `run/feeds.rs`.

### `strand-watch`

Produces typed events, never parsed content; logic turns them into
writes. It depends on neither `strand-compiler` nor `strand-core`.

- **One channel.** `strand_watch::channel() -> (EventSink,
  Receiver<ChangeEvent>)`; `EventSink` is `Clone + Send`, and
  `.with_waker(Fn())` calls a waker after each send. `ChangeEvent` is
  `Files(FileBatch)`, `System(SystemBatch)` or
  `Compositor(CompositorEvent)`.
- **Files.** `Watcher::spawn(Option<ConfigWatch>, Options, EventSink)`
  runs the `strand-watch` thread (raw inotify plus a control eventfd
  under `poll(2)`; everything polled without inotify). Dropping the
  `Watcher` stops it; `Watcher::join` also reports a panic.
  `ConfigWatch { root, modules: ModuleSet, rescan }` is `find_files`'s
  `Discovery` plus a callback the binary implements with `find_files`,
  called when names, directories or links change in a config directory
  or on a rescan. When `spawn` returns every watch is in place and every
  module's baseline hash was read after its watch: start the watcher,
  then load. The set is listed once more at the first quiet period, so
  a module created in between is reported `Created`.
  - `set_referenced(items)` replaces the loader's set of `(path, role[,
    hash])` for every `Role::{Shader, Settings, Wallpaper, Other,
    Asset}` the program references; a file no longer holding the
    `hash` the loader read is reported. `watch_file(path, role)` /
    `unwatch_file` add counted ad-hoc registrations that
    `set_referenced` never replaces (the wallpaper owner);
    `watch_file_loaded(path, role, hash)` is read-then-register. Neither
    a referenced file nor its directory need exist yet, nor its
    filesystem be mounted: the thread polls `/proc/self/mountinfo` and
    looks again when the mount table changes, and a polled directory
    that errors without being gone (a network share whose server is
    away) is polled until it answers. Module-set membership is separate
    from roles.
  - Caches: `watch_tree(dir, depth, CacheKind::{Apps, Icons, Fonts})`
    and `watch_file(path, Role::Cache(kind))`. `strand run`'s compiler
    worker takes them as `live::Job::Caches` and calls `changed(kind)`
    once per kind a batch touched (all three after an overflow); the
    binary then tells the `apps` service, `strand_icons::invalidate` and
    the renderer (`run::cache_changed` treats `Apps` and `Icons` alike).
  - Assets: `Role::Asset` is a local file a mounted `image`, `svg` or
    `lottie` draws (`Instance::asset_files()`, with
    `take_assets_changed()` checked after each step), joining the
    logic thread's `Job::Referenced` list. The worker hands changed
    asset files to `live::Job::Assets`' sink, which reaches
    `Renderer::assets_changed(&paths)` on the main thread: no reload;
    the old decode or text is drawn until the new one replaces it. A
    file held only as an asset is registered with its stat stamp, never
    read: its first change is reported `Modified` even when its bytes
    are the same.
  - **Blocking:** `watch_file`, `set_referenced` and `watch_tree` wait
    for the watcher thread; call them from the loader, compile worker,
    boot or a service thread, never from logic. `watch_file_loaded`,
    `unwatch_file`, `register_own_write` and `rescan` return at once
    and are safe on the logic thread.
  - `register_own_write(path, hash_bytes(&bytes))` before Strand writes
    a file makes the matching write silent, under every registered path
    resolving to that file. Own writes should be atomic (temporary file
    renamed over).
  - Torn reads: a file with a write in progress (a `MODIFY` in a config
    directory, or a created file not yet closed) is never read; after
    `Options::stalled_write` (5 s) with no change it is read anyway with
    `Notice::StalledWrite`. A file a write may have reached during its
    read is left out and read at a later quiet period, but within
    500 ms of the event that made it due. In config directories no
    batch carries a torn read; elsewhere (watched without `MODIFY`) an
    in-place writer pausing over 15 ms can be read torn, and its
    `CLOSE_WRITE` reports the whole file next batch. A watched file put
    off twice running (rewritten faster than the quiet period) gives its
    directory `MODIFY` until 2 s pass without a touch, and its read isn't
    forced until 500 ms after that, so a file rewritten without pause is
    never read torn there either.
  - Ancestors of each watched directory get a light watch (moves and
    deletes) up to `Options::home` (default `$HOME`), or outside it up
    to its mount's root (design.md "Watch directories, not files";
    decisions.md laptop-decisions); moving `$HOME` itself is not seen.
  - `rescan()` is `strand reload`.
- **`FileBatch { changes, rescan, notices, first_event, last_event }`.**
  One batch per quiet period: 15 ms after the last completed write
  (50 ms when the latest event removed a watched file; at most 500 ms
  after the first event). A watched file or module whose removal was
  heard less than the removal grace ago is never reported `Removed`,
  whichever flush finds it gone (one cut at 500 ms, or 15 ms after
  another file's put-off read): it stays pending, unread, and the next
  flush comes the grace after that removal. A flush whose read finds a
  watched file gone, or whose module-set listing leaves a module out,
  takes the inotify queue first, so a removal queued but not yet heard
  counts too (as does a re-creation queued there). While a module the
  listing left out waits so, the module set is unchanged that flush,
  nothing leaving or joining it, every module it left out kept back with
  it. So a delete-then-create save made as an earlier batch is cut is
  still one `Modified`, and a rename then one batch (decisions.md
  save-blank; a polled directory has no queue, and a removal no poll has
  seen yet is its listing's to decide).
  `changes` is sorted by path then role, one
  `FileChange { path, canonical, kind, hash, role, error }` per role;
  unchanged hashes and own writes are dropped, so every change is real.
  A `Modified` with an unchanged hash means a link now resolves
  elsewhere. `path` is as registered (module files as `find_files`
  returned them); only regular files are hashed (others get `error:
  Some(InvalidInput)`), cache-tree entries never. `rescan` is
  `Some(Overflow | Requested)`; `notices` covers polled directories,
  rescan failures, backend errors, stalled writes and
  `Notice::ModuleSet { errors, too_deep }` (complete lists, when they
  change). Latency measurements use `sent − last_event` as the
  watcher's share of save-to-pixels.
- **System settings.** `strand_watch::follow(&zbus::Connection,
  EventSink)` is the async portal client, which `strand-services` runs
  on its shared runtime; `PortalSettings::spawn(Bus::Session, sink)`
  runs it on its own `strand-portal` thread. It sends one `SystemBatch {
  settings, at_boot: true, received }` within `BOOT_READ_TIMEOUT`
  (500 ms; empty without a portal; `on change` must not fire for it),
  then one per `SettingChanged`, plus `at_boot: false` batches for late
  boot reads and full re-reads when the portal (re)starts.
  `SystemSetting::{Dark, Accent, Contrast}`, each with `.path()`
  (`system.dark`, `system.accent`, `system.contrast`).
- **Compositor.** `CompositorEvent::ConfigReloaded { failed:
  Option<bool> }` is the compositor-reload change source (`None` from
  Hyprland and sway). `wm.config_reloaded` comes from the `wm` store,
  not this copy. The adapters live in `strand-services` and send it
  through a clone of the same `EventSink`, so `strand-services` depends
  on `strand-watch`, never the reverse.

Settings files (the Threads table holds: the watcher reads and hashes,
it never parses). On a change event the watcher hashes the file
(BLAKE3); an unchanged hash stops there, including Strand's own writes:
the binary registers `persist_store.on_written(..)` and passes each
`OwnWrite`'s content hash to the watcher for its `target` (and `path`
when a link) before the rename. A changed hash goes to the logic thread
as (path, hash), which calls `settings.reload(rt)` on every `Settings`
handle on that path; `reload` takes the write mark before reading, so a
concurrent own write is never undone. `Settings::sources()`,
`SettingsSources::read_from` and `Settings::reload_with` remain for a
thread allowed to parse. Strand's temp files beside a settings file are
`.<name>.tmp.<pid>.<n>`, renamed over it (the watcher sees `MOVED_TO`
for the file). The temp file's own events name no watched file, and its
leading dot keeps it out of a config directory's module scan
(`paths::is_hidden`), so it never reads as an edit.
