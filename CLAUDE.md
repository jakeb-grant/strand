# Strand

Rust toolkit for Wayland shells. `docs/design.md` is the source of truth for
behaviour, syntax and budgets; `docs/architecture.md` fixes the crate
boundaries and cross-crate interfaces; `docs/internal/features.md` is the feature
checklist every milestone is measured against. If code and those docs
disagree, the docs win unless you update them in the same commit with a
reason.

## Rules

- Stay true to the design doc. Do not invent syntax or drop features; when
  the doc is ambiguous, pick the reading most consistent with its stated
  principles ("does it remove a concept, or add one?") and record the
  decision in `docs/internal/decisions.md` (one dated paragraph per decision).
- Work only inside the crates your task owns. Cross-crate interface changes
  go through `docs/architecture.md`.
- Add third-party dependencies in the owning crate's `Cargo.toml` with an
  explicit version; check the current version with `cargo search <name>` and
  prefer the version the design names when it exists.
- No `unwrap()`/`expect()` on runtime paths that handle external input
  (files, Wayland, D-Bus). Tests may unwrap.
- No `todo!()` in committed code. Unimplemented paths return a typed error.
- Every feature lands with tests. Rendering lands with offline PNG tests.
- Tick `docs/internal/features.md` boxes for features you finish, with the test that
  proves them.
- A citation of `owner-testing.md` ("bug N", "gap N") means the retired file
  as it is at 3c11916b: `git show 3c11916b:docs/owner-testing.md`.
- `scripts/decisions-index.sh` lists `docs/internal/decisions.md`'s tracks with their
  dates and first lines; grep it to find a track.

## Checks

Before every commit, the inner loop:

```sh
scripts/container/run.sh cargo fmt --all
scripts/container/run.sh cargo clippy --workspace --all-targets -- -D warnings
scripts/container/run.sh affected     # the tests of the crates you changed
```

`affected` runs cargo-nextest's default profile, then the doc-tests, for each workspace crate with a changed file
since the merge base with `main` (committed or not), and for the crates
whose tests read `docs/` when docs changed. Add `--deep` when you change
an interface other crates use (it adds every crate depending on yours),
`--list` to see the choice without running it. A changed file that
`site/claims.toml` cites adds strand-site's build test (`strand-site:build`),
since rewording a line the ledger quotes fails the site's build. While fixing one failure,
rerun that test alone (`run.sh cargo test -p <crate> --test <file>
<name>`), not a suite.

The whole suite, `scripts/container/run.sh ci`, runs once per branch,
before the branch is handed off or merged, and not after each fix. When
it fails at step N: fix it, rerun that test alone, then resume with
`CI_FROM=N scripts/container/run.sh ci` (`affected` and clippy have
checked the fix). Run it from the start again only if the fix touched
what an earlier step checks (formatting, lints, another crate's tests).
The commit that goes to `main` needs one whole run from step 1; that is
the integration's, not each stream's. On GitHub, that commit's push to
`main` skips each check job a green run of the same commit on its branch
already passed (`prior` and `checks` in ci.yml, decisions.md
audit-main-rerun): push the branch and let its run go green first.

Run them, and every build and test, through the container below, never
natively.

## Building and testing (the container suite)

Everything builds and tests in Docker images that match CI:

```sh
scripts/container/run.sh cargo test -p strand-watch   # any command
scripts/container/run.sh ci        # every step of CI's check jobs, in order
CI_JOB=timing scripts/container/run.sh ci   # one job: lint, test, budgets,
                                             # acceptance, timing, eval or site
scripts/container/run.sh shell     # a bash in the image
scripts/container/matrix.sh        # CI's compositors job: sway, niri, Hyprland, labwc
scripts/container/gpu.sh           # advisory real-GPU leg (renderD128 only)
scripts/container/lockvm.sh <cmd>  # a command in the lock VM (KVM); CI's lock-vm job
```

- `run.sh` uses one image with GitHub's jobs, so pixel references can't
  differ between the two: `scripts/container/Dockerfile` (Ubuntu 24.04 by
  digest, sway 1.9, grim, DejaVu core only, Adwaita, dbus, python3-dbusmock,
  PipeWire, lavapipe, libpam0g-dev, Rust 1.97.0), lavapipe the only Vulkan
  driver in it, published at `ghcr.io/jakeb-grant/strand-ci:<Dockerfile
  hash>` by CI's `image-publish` job and frozen there: `publish-image.sh`
  won't write a tag it finds there (the registry itself doesn't enforce it), and
  nothing is pushed from a laptop. `run.sh` pulls that tag and builds locally
  only when it can't be pulled (`image.sh`; on GitHub only when the registry
  says the tag is absent, any other failed pull failing the job); a local
  build gives way to the published image once there is one.
  It runs as your uid with the checkout at its own path (worktrees
  included), CI's env (`STRAND_REQUIRE_SWAY/DBUS/PIPEWIRE/GPU=1`,
  `RUSTFLAGS=-D warnings`, no debug info), the cores shared among the
  strand builds running (`CARGO_BUILD_JOBS` overrides), and builds into
  `target/container`, with sccache's compile cache in the
  `strand-sccache` volume shared by every worktree (`RUN_SCCACHE=0` turns
  it off). Debug builds optimise dependencies and compile the workspace's
  own crates incrementally. Host `STRAND_*` variables are passed in. Tests
  start their own headless sway, buses and PipeWire inside the container.
- `matrix.sh` builds the matrix test there and runs it in an Arch image
  (`Dockerfile.matrix`). Hyprland gets only `/dev/dri/renderD128`; CI's
  vkms card needs modprobe, so Hyprland is skipped when it cannot start
  without a KMS card.
- `gpu.sh` runs a command in the same image with the machine's real GPU
  (only `/dev/dri/renderD128`) and its own headless sway; failures WARN
  unless `STRAND_STRICT_GPU=1`. `lockvm.sh` boots the lock VM
  (`Dockerfile.lockvm`, only `/dev/kvm` passed in) and runs a command in
  the guest; `LOCKVM_TCG=1` emulates without KVM.
- `ci` treats the wall-clock gates in the timing job's seven steps
  (theme_swap_bench, reload_latency, list_scroll_bench, the frame-time tests
  of motion, morph and anim_bench, and strand-compiler's theme swap) as advisory: when every failure in a step is a gate
  miss (a panic starting "timing gate missed", `gate-misses.sh`), it
  prints WARN with its numbers and the run goes on; any other failure in
  those steps fails. GitHub's `timing` job enforces the gates.
  `STRAND_STRICT_TIMING=1` makes them fail here too. A new wall-clock
  gate starts its message with `GATE_MISS` and is checked once at the
  test's end, after its functional assertions (`Gates` in
  theme_swap_bench, `failed` in bench.rs); a functional assertion never
  does. Memory budgets, pixel tests and the rest stay strict.
- CI's jobs run through `run.sh` too (`wasm` alone stays on the runner);
  under `GITHUB_ACTIONS` it takes `~/.cargo` for rust-cache in place of the
  volumes, leaves sccache off, mounts `RUNNER_TEMP` at its own path and
  passes CI's env (`test-run-env.sh` holds that to `ci.yml`).
- A changed Dockerfile is a new hash, so a new image with that day's apt
  packages, published by the first run of CI that sees it: the pixel tests
  must pass on it there. Edit it together with `.github/workflows/ci.yml`.

## Working rules

- Lock-screen code runs only inside the lock VM
  (`scripts/container/lockvm.sh`), never against a host or container
  compositor outside it.
- Commit on your own branch and push only that branch after each commit;
  never push `main`, never force-push.
- A commit's subject line is at most 72 characters and says what
  changed; why, and what proves it, go in the body. `CONTRIBUTING.md`
  holds the rules an outside contributor shares with you (tests with
  every fix, the three checks, what Strand declines).
- Rules for one machine (what may run on its host, its session, its
  resources) go in a git-ignored `CLAUDE.local.md` beside this file.
  Read it when it is there: an agent that does not load it by itself is
  held to it all the same.
- `AGENTS.md` is a link to this file, so every coding agent works by the
  same rules.
