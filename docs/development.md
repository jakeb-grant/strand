# Developing Strand

How the repository is laid out, how to build it, and how it is tested.
[CONTRIBUTING.md](../CONTRIBUTING.md) says what changes Strand takes
and how to propose one. Read that first.

The user documentation is the site (`site/`, built by
`crates/strand-site`, published at https://strand.jacobgrant.dev). The
documents that say what Strand is are beside this file:

- `design.md`: behaviour, syntax and budgets, the source of truth;
- `spec.md` and `grammar.md`: the language, precisely;
- `architecture.md`: the crates, their boundaries and interfaces;
- `guide/`: the guide the site publishes, level by level;
- `reference/`: the services and types, generated from their schemas
  (`strand-dev reference`);
- `eval.md`: the animation evaluation sandbox;
- `live-examples.md`: the site's in-browser examples.

`internal/` holds the project's working records, kept as they were
written: `decisions.md` (one dated paragraph per decision, which
comments in the code cite by track), `features.md` (the feature
checklist, each box with its test) and `benchmarks.md` (measured
numbers, updated by hand, so they go stale: the gates themselves are
tests). [Its README](internal/README.md) says how to read them.

To change Strand you need Docker and nothing else: every build and
test runs in the image CI uses, through `scripts/container/run.sh`
("Development" below). The three checks before a commit are

```sh
scripts/container/run.sh cargo fmt --all
scripts/container/run.sh cargo clippy --workspace --all-targets -- -D warnings
scripts/container/run.sh affected     # the tests of the crates you changed
```

"Development" below shows how to run one test. To see a change on
screen, build `strand` and run it in your own Wayland session:

```sh
scripts/container/run.sh cargo build -p strand
target/container/debug/strand new target/scratch/bar     # writes a starter bar
STRAND_SOCKET=$XDG_RUNTIME_DIR/strand-scratch.sock \
  STRAND_STATE_DIR=$PWD/target/scratch/state \
  target/container/debug/strand run target/scratch/bar   # Ctrl-C stops it
```

The two variables keep it apart from a Strand shell you already run.
The binary is built on Ubuntu 24.04, so your system needs glibc 2.39 or
newer and the libraries site/start/install.md lists. Do not run a config
with a `lock` this way, since a fault there can leave you locked out:
lock screen changes run only in the lock VM
(`scripts/container/lockvm.sh`).

## Layout

The picture shows the parts of a running shell and what passes between
them. The table after it lists every crate: a part can be several crates,
and some crates are tools or test helpers that belong to no part.

![Runtime architecture](images/architecture.png)

| Crate | Role |
| --- | --- |
| `strand-watch` | inotify directory watches, portal, outputs, compositor events, IPC |
| `strand-compiler` | Parser, type checker, bytecode, reconciler; shared by runtime, `strand check` and LSP |
| `strand-core` | Reactive graph on the logic thread: signals, state, handlers, timers |
| `strand-services` | Lazy, refcounted services over zbus, PipeWire and compositor IPC |
| `strand-services-macros` | `#[service]`, `#[derive(Store)]`, `#[derive(Data)]`, `#[derive(Call)]` |
| `strand-services-schema` | The builtin services' schema texts, for the checker and LSP without the service runtime |
| `strand-fuzzy` | The fuzzy matcher `apps.search` and `xs.fuzzy` share: nucleo's, with ranges in characters |
| `strand-icons` | freedesktop icon theme lookup shared by the renderer and the apps service |
| `strand-introspect` | D-Bus introspection that checks no-code `from dbus` services |
| `strand-text` | parley shaping and per-scale glyph atlases on a worker thread |
| `strand-scene` | Shared vocabulary: ids, geometry, colour, damage, the scene protocol and `Painter` |
| `strand-theme` | Palettes: Material 3 roles, `material(seed:/image:)`, `palette(…)`'s fill, importers, the contrast guard |
| `strand-render` | Springs, tokens, layout, damage, vello_cpu; lowering to the GPU, effects, promotion |
| `strand-gpu` | The GPU thread: one wgpu device, vello_gpu frames, shader passes, readback and WSI presents |
| `strand-surface` | Layer-shell and xdg toplevel windows, poses, blur, input, frame timing, session lock |
| `strand-auth` | The lock screen's PAM helper and the client that spawns it: the lock's security boundary |
| `strand-fake-wayland` | A fake Wayland compositor for tests (toplevels, workspaces, layer surfaces) |
| `strand-test-support` | What test files share: deadlines, short private directories, a headless sway, a private session bus; a dev-dependency on std alone |
| `strand` | The runtime binary and CLI |
| `strand-dev` | LSP and inspector, kept out of the runtime binary |
| `strand-site` | The docs site's generator (`site/` to `target/site`); a developer tool, never shipped |
| `strand-web` | The site's live examples: the render path in a browser, on a virtual clock with mock services |

Beside the workspace, `eval/` is the animation evaluation sandbox: a Cargo
workspace of its own, never part of the shipped binary, that runs a config
on a virtual clock and checks every frame's nodes (docs/eval.md).

Strand is not at 1.0: the language may still change before it.

## Building and installing

Most people install a release with the install script
(`scripts/install.sh`, served at `https://strand.jacobgrant.dev/install.sh`;
site/start/install.md says what it does), which needs no Rust. From a
checkout:

```sh
cargo build --release                    # target/release/strand and strand-auth
cargo install --locked --path crates/strand
cargo install --locked --path crates/strand-auth   # the lock's PAM helper
```

A config with a `lock` needs `strand-auth`: run both install commands.
The lock screen checks passwords in that separate helper, the binary of
its own package, so `cargo install --path crates/strand` alone does not
install it (cargo takes one `--path` per install). Installing from the
repository takes both in one command:
`cargo install --locked --git https://github.com/jakeb-grant/strand strand strand-auth`.
Without the helper no password can unlock a `lock`:
`strand check` reports an error (`check::lock_no_helper`), and
`strand run` warns at start, in its log and to `strand watch`, and still
locks when asked (failing closed), leaving a TTY as the only way out.
strand looks for it beside its own executable (`~/.cargo/bin` after the
commands above, `target/release` in the build tree), then in
`/usr/libexec/strand`, `/usr/lib/strand` and `/usr/local/libexec/strand`.
A package installs it at one of those.

The helper authenticates with the PAM service `strand`, read from
`/etc/pam.d/strand`. Without that file, or when it cannot be read, it
uses `login` and says so once
(design.md, "Lock screen"). A minimal file includes the system's usual
stack: on Debian and Ubuntu (the lock VM's file)

```
@include common-auth
@include common-account
```

and on Arch and Fedora `auth include system-auth` and
`account include system-auth`. A file in `/usr/lib/pam.d` counts
only where the system keeps its own `login` there (decisions.md,
m4-audit). A fingerprint module ahead of `pam_unix` works: while the
lock is shown PAM's conversation runs, its texts reach the lock as
`auth.message` ("Place your finger on the fingerprint reader") and its
password prompt as `auth.prompt`, so show them in your `lock`
(`if auth.message != "" { text auth.message }`). A finger unlocks with
no password. Once `pam_fprintd` stops waiting (30 s by default;
`timeout=10` on its line shortens that, as Ubuntu's
`pam-auth-update` does) PAM asks for the password, and the reader
listens again only when the lock is woken: press a key or move the
pointer, then touch the reader. A password typed while `pam_fprintd`
waits is tried once it stops waiting, the first key on a lock whose
reader gave up starts that wait again, and after a wrong password PAM
starts over with the reader. Keep `timeout=` under 90 s: a password
typed while the reader waits must be answered within 90 s (three times
the helper's 30 s), so a longer wait leaves only the finger, and the
fallback field, which goes through the same stack, times out too. If
you want the password checked at once, write the `strand` file with
`pam_unix` alone (`auth required pam_unix.so` and
`account required pam_unix.so`).

If strand dies while the session is locked, the compositor keeps it
locked and a restarted strand shows the password field again, so run
it under a supervisor that restarts it. docs/architecture.md
("Threads", the lock's entry) has the systemd user unit. Its
`ExecStart` is `%h/.cargo/bin/strand run`, for the install above;
change it to where strand is if it is installed elsewhere
(`%h/.local/bin/strand run` for the install script, whose link follows
each update). Its
`StartLimitIntervalSec=0` matters: systemd's default start limit
would otherwise stop restarting a strand that keeps dying and leave
the lock with no password field.

Release builds use the workspace's `[profile.release]` in the root
`Cargo.toml`: fat LTO, one codegen unit, `strand` and the code people
wait on (rendering, image and SVG decoding, Wayland dispatch) at
opt-level 3, and 24 per-package `opt-level` overrides that build the
event-rate glue (D-Bus, services, settings parsing) for size
(`docs/internal/decisions.md`, wave4-exitMemory, m4-integration-w2, which moved
to fat LTO, and m5-speed-profile, which re-chose the levels for
speed). Copy the
tables from `Cargo.toml` itself, not from this paragraph. The memory figures in the docs
(the bar's 42 MB target, the full shell's 76 MB) are measured with
exactly these settings and hold for our builds only. The commands above,
and `cargo install --git` of this repository, read them. A build that
does not read the root manifest's profile tables does not get them: a
crate packaged for a registry (packaging drops workspace profiles),
Strand built as a dependency of another workspace, or a distribution
package that sets its own `CARGO_PROFILE_RELEASE_*`, `opt-level` or LTO
flags. Such a build works, but its code size and memory differ; copy the
profile tables to reproduce ours.

## Releasing

The install script installs one of two kinds of build from GitHub's
releases, both made by CI from the same archive
(`scripts/release/package.sh`: strand, strand-auth, strand-dev and
strand-eval built with the release profile, the licenses and every
dependency's license in `THIRD-PARTY-LICENSES.txt`):

- **edge**: a push to `main` whose every CI job passed replaces the
  build on the `edge` pre-release, unless a newer push has come by then,
  whose own run publishes it (`scripts/release/publish.sh`). Its
  archive is `strand-edge-<12 hex digits of the commit>-x86_64-linux.tar.gz`.
  The `edge` tag stays at the commit the pre-release was first made
  from, since moving a tag breaks `git fetch` for anyone who has it.
- **a tagged release**: to release version X,
  1. set `version = "X"` under `[workspace.package]` in `Cargo.toml` and
     in `eval/Cargo.toml`, update both lock files
     (`cargo update -w` and `cargo update -w --manifest-path eval/Cargo.toml`),
     and land that on `main` as usual;
  2. once `main`'s CI has passed on that commit, tag it and push the tag:
     `git tag -a vX -m "Strand X" <commit>` and `git push origin vX`.

  CI runs every job again on the tag; the `package` job fails when the
  tag is not the workspace's version, and the `release` job publishes
  the release `vX`. Its notes say how to install it; edit them on
  GitHub to say what changed. Before step 1, move `CHANGELOG.md`'s
  "Unreleased" entries under a heading for X. Then the `aur` job
  (`scripts/release/aur.sh`) fills X and the archive's checksum in to
  `packaging/aur/strand-bin/PKGBUILD`, builds, installs and starts that
  on Arch, and pushes it to the AUR as `strand-bin`.

The archive's layout (one `strand-<version>/` directory holding the four
programs) is what every installer reads, the one on the site and those
attached to older releases alike: keep it, or teach `scripts/install.sh`
both layouts. The programs must not need a newer glibc than
`MIN_GLIBC` in `scripts/install.sh` (package.sh checks); raising it
drops the systems site/start/install.md lists, so change both together.

`scripts/release/ci.sh` runs the `package` job on this machine: the
archive built in the dev container, then the installer against it in
fresh Ubuntu 24.04, Ubuntu 22.04 and Arch containers on the host's
Docker (`scripts/release/smoke.sh`).

## Development

```sh
scripts/container/run.sh cargo fmt --all --check
scripts/container/run.sh cargo clippy --workspace --all-targets -- -D warnings
scripts/container/run.sh cargo nextest run --workspace --profile ci
scripts/container/run.sh cargo test --doc --workspace
```

The debug tests run through [cargo-nextest](https://nexte.st/), pinned in the
CI image: each test in a process of its own, binaries side by side
(`.config/nextest.toml`). One test, through the container as everything is:

```sh
scripts/container/run.sh cargo nextest run -p strand-watch --test saves save_in_place
scripts/container/run.sh cargo test -p strand-watch --test saves save_in_place -- --nocapture
```

A static `Mutex` keeps nothing apart under nextest, since no two tests share a
process: state of the process needs no lock there, and anything outside it (a
fixed path, a port, a wall-clock window) wants a directory of the test's own or
a test group in `.config/nextest.toml`. A test that asserts a quiet window keeps
its shell's config in `strand_test_support::dir::own_dir`, because the watcher
watches each of its ancestors for children going. `scripts/container/nextest-filters.sh`
fails on a filter that matches no test. It also fails on a retry that reaches a
budget, a pixel reference, or a test whose source, with the modules it includes,
holds a timing gate or a count of wakes or of work done unread. It finds those by
the test's name, its comments and messages, and a quiet window asserted zero. A
test that passes only on its retry is named FLAKY in the log and in the job's
summary. A test over 60 s is named SLOW as it runs, and one over 40 min ends in a
TIMEOUT that names it, 15 min for the tests with a retry. CI runs six at a time
on its four vCPUs (`-j 6`, measured in decisions.md robustness), a local run one
per core.

CI runs these on every push, with headless sway, grim and DejaVu fonts
installed so the Wayland integration tests and those of the built-in demo
bar (`strand run --demo`) run (set
`STRAND_REQUIRE_SWAY=1` to make a missing sway fail instead of skip), in
check jobs side by side: `lint` (fmt and clippy), `test` (the debug
workspace tests, the 100 reloads and the short fuzzer run), `budgets`
(demo, services and budgets on the release profile), `acceptance`,
`timing` (the theme swap and latency benches on the `timing` profile:
release's opt-levels without link-time optimisation), `eval` (the sandbox's
gate), `site` (the site built and its media checked), `wasm` (the live
examples in a browser), `compositors`, `lock-vm` and `package` (the release
archive built, installed and started). On `main`, `deploy` and `release`
wait for all of them, and `nightly` runs on the schedule. They wait
through one job, `checks`. On a push to `main`, `prior` looks for a green
run of the same commit pushed to another branch, and each check job that
passed there is skipped on `main`. A `lock-vm` that its path filter emptied
does not count as passed, and `package` and `wasm`, which build what is
published, always run. Nothing is skipped when a cache input (the lockfile,
a manifest, the image, the workflow or the setup action) changed since
`main`'s previous head, or on any error or doubt in the lookup. `checks`
passes a skipped job
only with that proof (`scripts/container/prior-run.sh`, `checks-gate.sh`;
decisions.md audit-main-rerun). On other pushes `prior` only prints what it
would skip.
`scripts/container/run.sh ci` runs the steps of the first seven in order in
an image that matches CI (`CI_JOB=NAME` for one of them); `compositors` and
`lock-vm` have `matrix.sh` and `lockvm.sh`, below. The steps:

- fmt and clippy as above;
- `scripts/container/workspace-tests.sh`: `cargo nextest run --workspace
  --profile ci`, skipping `random_edits_through_five_save_styles` and
  `a_hundred_reloads_reconnect_and_restart_nothing` (the workspace tests,
  offline render tests included, without the reload fuzzer and the 100
  reloads; the acceptance tests run here in debug too, but for the OSD's,
  whose 1.2 s window is release-only), then `cargo test --doc --workspace`;
- `cargo test --release -p strand --test demo` for the 42 MB PSS budget
  (the demo bar and design.md's bar);
- `cargo test --release -p strand --test acceptance -- --test-threads=1`:
  the four design shells, unchanged, on sway with two outputs against
  the mock services, screenshots compared with
  `crates/strand/tests/refs/acceptance` (`STRAND_UPDATE_REFS=1` rewrites
  them; a mismatch is uploaded from `target/acceptance`);
- `cargo test --profile timing -p strand-render --test theme_swap_bench`
  for the 5 ms theme swap;
- `cargo test --profile timing -p strand --lib reload_latency --
  --test-threads=1` with `STRAND_LATENCY_ROUNDS=50` for the save-to-pixels
  budget;
- the reload fuzzer's short run in a step of its own: `cargo test -p
  strand --lib random_edits_through_five_save_styles --
  --test-threads=1` (60 edits through the five save styles and the sway
  pipeline, on tmpfs) with `STRAND_FUZZ_MAX_GAP_MS=20`, a delete-to-create
  gap of at most 20 ms.

A nightly job runs the fuzzer for 10,000 edits (`STRAND_FUZZ_EDITS`,
`STRAND_FUZZ_SEED`), the instance-level fuzzers long, and the latency
benches for 200 edits per kind. The services tier runs every push: python-dbusmock's
UPower, NetworkManager, BlueZ, logind and notification daemon and small zbus mocks on a
private `dbus-daemon`, and a private PipeWire with WirePlumber and a null
sink (`STRAND_REQUIRE_DBUS=1` and `STRAND_REQUIRE_PIPEWIRE=1` make a
missing tool fail instead of skip; locally `STRAND_DBUSMOCK_PYTHON`
names an interpreter that imports `dbusmock`). Three more suites have
steps of their own: `cargo test -p strand --test reloads` (100 live
reloads, no reconnects), `cargo test --release -p strand --test
services` (the real services idle) and `cargo test --release -p strand
--test budgets` (memory and idle wakeups of design.md's bar and the full
shell on the real services). The `compositors` job runs
`crates/strand/tests/compositor_matrix.rs` on sway, niri, Hyprland and
labwc in an Arch Linux container (`scripts/compositor-matrix-ci.sh`): on
every push in the image of `scripts/container/Dockerfile.matrix`, pinned by
digest to a dated archive snapshot, and nightly against `archlinux:latest`, so
a new compositor release can fail a nightly run but never a push. The nightly
run also fails once the pin is over 30 days old: move it with
`scripts/container/matrix-pin.sh refresh`, then test it with `matrix.sh` and a
push. ["A compositor's new release"](#a-compositors-new-release) says what to
do about one.
`scripts/container/matrix.sh` runs it locally (Hyprland only where it
gets a KMS card), on today's packages with `MATRIX_TODAY=1`, and `scripts/container/hyprland-nested.sh <command>` runs
a command against a real Hyprland nested in a headless labwc, with only the
render node, for presenting that only shows there (its monitors are headless,
not DRM). `scripts/container/niri-nested.sh <command>` does the same with a
real niri, all in software; `scripts/container/virtual-pointer.py` clicks in
it. The lock screen's fault matrix runs only in a QEMU
guest with real PAM: `scripts/container/lockvm.sh bash
scripts/lockvm/scenarios/all.sh` after `scripts/container/run.sh bash
scripts/lockvm/scenarios/build.sh` (CI's `lock-vm` job where KVM is
available).

The nightly `stress` job runs the tests over and over with no retry and the
CPU deliberately short, for three hours, through nextest's stress mode:
mostly the tests that talk to a compositor or a bus and the ones
`decisions.md` records failing under load, and the whole workspace one block
in four. Its job summary names each test that failed, with its rate. The night
is red when a test failed three times, or twice when it had also failed twice
on one of the seven nights before, or once by a crash or a timeout. A failure
short of that is a warning. It runs
here as `scripts/container/run.sh scripts/container/stress.sh`
(`STRAND_STRESS_MINUTES`, 30 by default; `STRAND_STRESS_TIER=record` for one
tier; `STRAND_STRESS_SEED` replays a night's choices). It holds up no push. A
failure in a nightly run (`stress`, `nightly`, `lock-vm`, the
compositors on today's packages, `validation`, and `eval-matrix.yml`'s matrix
and mutants) shows on no push, so a job that is red two nights in a row opens
an issue (`gh issue list --label nightly-red`). One red night opens none: it
shows on the Actions page. While the issue is open, another job that goes red
twice comments on it, and the same one adds nothing. Close it by hand once
triaged.

### A compositor's new release

The table under "Compositors" in `site/start/install.md` says which version of
each compositor Strand is tested with. When Arch ships a newer one (niri 26.12,
Hyprland 0.58; not a point release), the night opens an issue for it, whether
its tests passed or not (`gh issue list --label compositor-release`). For each:

1. Read the release notes for what Strand uses: the IPC, new or changed
   Wayland protocols, layer surfaces, and the syntax of the config lines the
   docs give.
2. Run `MATRIX_TODAY=1 scripts/container/matrix.sh <compositor>`, then the same
   without `MATRIX_TODAY` for the version before. Both have to pass: people
   don't all update on the same day.
3. If its IPC changed, record it: `MATRIX_TODAY=1
   scripts/container/capture-niri.sh`, or `scripts/capture-hyprland.sh`. The
   recording goes in `crates/strand-services/tests/fixtures/` beside the older
   ones, and the adapter's tests replay them all.
4. Look at the example shells on it, with several windows open:
   `MATRIX_TODAY=1 scripts/container/niri-nested.sh strand run examples/rail`,
   or `hyprland-nested.sh`.
5. Read the files the issue lists for what is no longer true.
6. Move the pin with `matrix-pin.sh refresh` once Arch's archive has the
   release, a day after it. Put the version in the table and close the issue.

The nightly `validation` job runs the GPU tests under Khronos's validation
layer on lavapipe, and a validation error fails the run:
`scripts/container/run.sh scripts/container/validation.sh`, a couple of minutes.
It first runs a test that makes a bad call, to prove that one fails. The layer is in the image but off the
loader's search path, so no other test loads it; `strand-gpu::validation` fails if
one does. Memory and wall-clock gates don't run in it, and a pixel comparison
doesn't hold in a process that has the layer. To suppress something, add the exact
message to `validation-summary.py`'s `ALLOWED` with its reason and a line in
`decisions.md`.

Animation changes are checked by the evaluation sandbox (docs/eval.md):
`scripts/container/run.sh eval check eval/scenarios/curated` runs the
curated scenarios, and `scripts/container/run.sh eval selftest` runs its
whole gate, which CI's `eval` job runs on every push (`CI_JOB=eval` runs
only that job's steps in `run.sh ci`, which prints each step's number). The effect matrix at 60 and 144 Hz and the
mutants run nightly (`.github/workflows/eval-matrix.yml`); a report's
`index.html` scrubs every frame.

`scripts/m0-exit.sh` and `scripts/m2-exit.sh` measure the memory, idle
and damage gates over whole minutes on a release build (the demo bar and
design.md's bar, and the full shell with the launcher open).
`scripts/m3-shots.sh` takes screenshots of the full shell on the real
services.

## Environment variables

These change what a shipped binary or a script does. The first group is
for users, and the site documents all but `STRAND_NO_CACHE`, which only gives
up the last-good fallback.

| Variable | Read by | What it does |
| --- | --- | --- |
| `STRAND_LOG` | `strand` | A level and topics, comma-separated; default `warn` |
| `STRAND_SOCKET` | `strand`, `strand-dev` | The shell's socket, absolute; no program the shell starts inherits it |
| `STRAND_STATE_DIR` | `strand` | The shell's state directory, absolute; no program the shell starts inherits it |
| `STRAND_EDITOR` | `strand`'s overlay | The command that opens a file at an error, a template with `{file}`, `{line}` and `{col}` |
| `STRAND_ICON_THEME` | `strand` | The icon theme, over the settings portal and GTK's settings |
| `STRAND_NO_CACHE` | `strand run` | Any value: no last-good cache, so a config broken at start shows only the overlay |

The rest are for tests and development. All but the last four are read at
run time, also by a release build:

| Variable | Read by | What it does |
| --- | --- | --- |
| `STRAND_MOCK` | `strand run` | `desktop` or `acceptance`: a mock desktop in place of the real services, with a focused input's caret held steady for screenshots |
| `STRAND_MOCK_SCREEN` | `strand run` | With a mock, the output its first four workspaces are on; default `HEADLESS-1` |
| `STRAND_MOCK_APPS` | `strand run` | With a mock, how many apps are installed, at most 100,000; default three |
| `STRAND_BACKLIGHT_DIR` | the `brightness` service | A directory read in place of `/sys/class/backlight` |
| `STRAND_LEDS_DIR` | the `brightness` service | A directory read in place of `/sys/class/leds` (the keyboard's backlight) |
| `STRAND_GPU_SOFTWARE` | `strand` | `1` accepts a software adapter (lavapipe) as a device |
| `STRAND_GPU_FIFO` | `strand` | `1` keeps a presented surface on `Fifo` where it would use `Mailbox` |
| `STRAND_EVAL_APPROVER`, `STRAND_EVAL_CHECKOUT`, `STRAND_EVAL_FONTS`, `STRAND_EVAL_RULE_STATS` | `strand-eval` | See `docs/eval.md` |
| `STRAND_INSTALL_API` | `scripts/install.sh` | The release API's base URL, in place of GitHub's; only with it set may that be `file://` |
| `STRAND_REPORTS` | `scripts/report-view.sh` | Where the newest report is looked for |
| `STRAND_CHANNEL` | the build | `edge` or `release`, exported by `scripts/release/package.sh`; `strand --version` shows `edge` |
| `STRAND_COMMIT` | the build | Set by `crates/strand/build.rs`, for `strand --version` and reports; not an input |

Every other `STRAND_*` is one of two things. A test or script reads it, and
its name is explained where it is read (`STRAND_REQUIRE_*`,
`STRAND_UPDATE_REFS`, `STRAND_BLESS`, `STRAND_FUZZ_*`, `STRAND_LOCK_VM*`,
`STRAND_MATRIX*`, `STRAND_TEST_PIPEWIRE_*`, the benches' counts, and `STRAND_FAULT` and
`STRAND_AUTH_PAM_CONFDIR`, compiled only with `strand-auth`'s `faults`
feature). Or it is not a variable at all: `STRAND_MIME`,
`STRAND_SELECTION_MIME` and `STRAND_REFUSED` are constants,
`STRAND_GLOBAL`, `STRAND_NO_THP` and `STRAND_GPU_ENV` are statics in
`process_setup!`'s expansion, and `STRAND_SEARCH` and `STRAND_WASM` are
the site's `window` globals.
