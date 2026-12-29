#!/usr/bin/env bash
# Runs a command in the CI image (scripts/container/Dockerfile: the CI
# test jobs' Ubuntu 24.04 packages and Rust 1.97.0) as the host user,
# with the checkout mounted at its own absolute path.
#
# Usage: scripts/container/run.sh ci            every step of CI's lint, test,
#                                               budgets, acceptance, timing,
#                                               eval and site jobs (CI_JOB=NAME:
#                                               one job)
#        scripts/container/run.sh affected      the tests of the crates this
#                                               branch changed (affected.sh:
#                                               --deep, --list, BASE)
#        scripts/container/run.sh eval CMD ...  the animation evaluation
#                                               sandbox (scripts/eval/eval.sh:
#                                               strand-eval's commands, `selftest`:
#                                               scripts/eval/ci.sh, `mutants`, `ab-revs`,
#                                               `matrix-all`, `repeat`: their .sh;
#                                               `local`: with the local configs
#                                               and host fonts read-only,
#                                               scripts/eval/local-mounts.sh;
#                                               `replay`: a glitch report and
#                                               its files, replay-mounts.sh,
#                                               with no network and the
#                                               checkout read-only)
#        scripts/container/run.sh CMD [ARGS...] e.g. cargo test -p strand-watch
#        scripts/container/run.sh shell         an interactive bash
# Env:   CARGO_BUILD_JOBS (default: the cores shared among the strand
#        builds running, at least 4); RUN_SCCACHE=0 builds without the
#        compile cache; every STRAND_* variable set on the
#        host is passed in (STRAND_REQUIRE_SWAY/DBUS/PIPEWIRE/GPU default
#        to 1, as in CI; the GPU tier is lavapipe, the image's only
#        Vulkan driver, accepted with STRAND_GPU_SOFTWARE=1), and so
#        is every SIZE_REPORT_* (scripts/size-report.sh's options).
#
# Builds land in <checkout>/target/container (apart from any native
# target/); the cargo registry and git checkouts are the named volumes
# strand-cargo-registry and strand-cargo-git, and sccache's compile cache
# the volume strand-sccache, shared by every worktree (decisions.md,
# ci-speed).
# The image is the one GitHub's jobs run, published under the Dockerfile's
# hash: pulled when it isn't here, built when it can't be pulled (image.sh
# says when, on GitHub).
# Under GITHUB_ACTIONS, the runner's cache and paths instead of the volumes
# (see below).
# Works from a git worktree: the main repository's .git is mounted too.

set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
[ "$#" -gt 0 ] || { sed -n '2,43p' "$0"; exit 2; }

IMAGE=$("$HERE/image.sh")

mounts=(-v "$ROOT:$ROOT")
# A worktree's .git is a file pointing into the main repository's
# common dir: mount that too, at its own path.
common=$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)
case "$common" in
  "" | "$ROOT"/*) ;;
  *) mounts+=(-v "$common:$common") ;;
esac
# GitHub's jobs: Swatinem/rust-cache saves and restores ~/.cargo's registry
# and git checkouts, which a named volume would hide from it, and a target
# directory it restores already holds what sccache would give back, so
# there is no compile cache (RUN_SCCACHE=1 still asks for one). RUNNER_TEMP,
# which holds GITHUB_STEP_SUMMARY's file and the jobs' own paths, appears at
# its own path (decisions.md ci-speed-2).
ci_envs=()
if [ -n "${GITHUB_ACTIONS:-}" ]; then
  mkdir -p "$HOME/.cargo/registry" "$HOME/.cargo/git"
  mounts+=(-v "$HOME/.cargo/registry:/opt/cargo/registry" -v "$HOME/.cargo/git:/opt/cargo/git")
  [ -z "${RUNNER_TEMP:-}" ] || mounts+=(-v "$RUNNER_TEMP:$RUNNER_TEMP")
  RUN_SCCACHE=${RUN_SCCACHE:-0}
  # ci.yml's top env and what the setup action's steps add, as the tests saw
  # them on the runner (test-run-env.sh holds this to ci.yml).
  for name in CI GITHUB_ACTIONS GITHUB_STEP_SUMMARY RUNNER_TEMP \
    CARGO_INCREMENTAL CARGO_PROFILE_DEV_DEBUG CARGO_PROFILE_TEST_DEBUG RUSTFLAGS RUST_BACKTRACE \
    VK_DRIVER_FILES VK_ICD_FILENAMES LP_NATIVE_VECTOR_WIDTH; do
    [ -z "${!name+set}" ] || ci_envs+=(-e "$name")
  done
else
  mounts+=(-v strand-cargo-registry:/opt/cargo/registry -v strand-cargo-git:/opt/cargo/git)
fi

# dbus-daemon drops a client whose uid has no name, and some tests read the
# name. The image names 1000 (`ubuntu`, the laptop's uid); any other, such as
# the runner's 1001, gets its passwd and group plus a line for this user.
uid=$(id -u)
gid=$(id -g)
if [ "$uid" != 1000 ]; then
  names=$ROOT/target/container-names/${IMAGE##*:}
  if [ ! -f "$names/group" ]; then
    mkdir -p "$names"
    docker run --rm "$IMAGE" cat /etc/passwd >"$names/passwd"
    echo "$(id -un):x:$uid:$gid::/tmp/home:/bin/bash" >>"$names/passwd"
    docker run --rm "$IMAGE" cat /etc/group >"$names/group.new"
    echo "$(id -gn):x:$gid:" >>"$names/group.new"
    mv "$names/group.new" "$names/group"
  fi
  mounts+=(-v "$names/passwd:/etc/passwd:ro" -v "$names/group:/etc/group:ro")
fi

# Cores: a build alone takes them all; with others running (at most three
# worktrees build at once, CLAUDE.md) each takes its share.
if [ -z "${CARGO_BUILD_JOBS:-}" ]; then
  others=$(docker ps -q --filter label=strand.build=1 | wc -l)
  CARGO_BUILD_JOBS=$(($(nproc) / (others + 1)))
  [ "$CARGO_BUILD_JOBS" -ge 4 ] || CARGO_BUILD_JOBS=4
fi

# CARGO_TARGET_DIR is relative to the checkout (the container's working
# directory): sccache hashes CARGO_* variables, and an absolute path would
# keep each worktree's builds out of the others' cache.
envs=(
  -e HOME=/tmp/home
  -e CARGO_TARGET_DIR=target/container
  -e CARGO_BUILD_JOBS="$CARGO_BUILD_JOBS"
  -e CARGO_TERM_COLOR="${CARGO_TERM_COLOR:-always}"
  -e RUSTFLAGS="-D warnings"
  -e CARGO_PROFILE_DEV_DEBUG=0
  -e CARGO_PROFILE_TEST_DEBUG=0
  -e STRAND_REQUIRE_SWAY=1
  -e STRAND_REQUIRE_DBUS=1
  -e STRAND_REQUIRE_PIPEWIRE=1
  -e STRAND_REQUIRE_GPU=1
  -e STRAND_GPU_SOFTWARE=1
)
# The compile cache: paths under the checkout are hashed relative to it
# (SCCACHE_BASEDIRS), so every worktree shares one cache.
if [ "${RUN_SCCACHE:-1}" != 0 ]; then
  mounts+=(-v strand-sccache:/opt/sccache)
  envs+=(
    -e RUSTC_WRAPPER=/usr/local/bin/sccache
    -e SCCACHE_DIR=/opt/sccache
    -e SCCACHE_CACHE_SIZE=40G
    -e SCCACHE_BASEDIRS="$ROOT"
  )
fi
# The host's STRAND_* (overriding the defaults above) and
# scripts/size-report.sh's SIZE_REPORT_*.
while IFS='=' read -r name _; do
  envs+=(-e "$name")
done < <(env | grep -E '^(STRAND|SIZE_REPORT)_[A-Z0-9_]*=' || true)
envs+=("${ci_envs[@]}")
[ -n "${CI_FROM:-}" ] && envs+=(-e CI_FROM)
[ -n "${CI_JOB:-}" ] && envs+=(-e CI_JOB)

# The advisory hardware GPU leg (scripts/container/gpu.sh sets
# RUN_GPU_HARDWARE to the hardware ICD's JSON): the render node and
# nothing else from /dev/dri (never a card*, CLAUDE.md), and that ICD in
# place of lavapipe.
devices=()
if [ -n "${RUN_GPU_HARDWARE:-}" ]; then
  devices=(--device /dev/dri/renderD128)
  envs+=(
    -e VK_DRIVER_FILES="$RUN_GPU_HARDWARE"
    -e VK_ICD_FILENAMES="$RUN_GPU_HARDWARE"
    -e STRAND_GPU_HARDWARE=1
  )
fi
for arg in "${devices[@]}"; do
  case "$arg" in *card*) echo "run.sh: refusing to pass $arg (render node only)" >&2; exit 2 ;; esac
done

tty=()
[ -t 0 ] && [ -t 1 ] && tty=(-it)

# (review) `eval replay <bundle>`: the bundle may be a stranger's, attached to
# a public issue. strand-eval is built before anything of it is mounted, and
# then runs by its own path with no network, no cache volumes and the checkout
# read-only, but for the three directories a replay writes.
run_as=(bash)
if [ "$1" = eval ] && [ "${2:-}" = replay ]; then
  "$HERE/run.sh" cargo build -q --locked --manifest-path eval/Cargo.toml --bin strand-eval
  mounts=(--network none -v "$ROOT:$ROOT:ro")
  case "$common" in "" | "$ROOT"/*) ;; *) mounts+=(-v "$common:$common:ro") ;; esac
  for d in target/report-view target/eval eval/scenarios/local; do
    mkdir -p "$ROOT/$d"
    mounts+=(-v "$ROOT/$d:$ROOT/$d")
  done
  [ "$uid" = 1000 ] || mounts+=(-v "$names/passwd:/etc/passwd:ro" -v "$names/group:/etc/group:ro")
  run_as=(/usr/bin/bash)
  # Where the scenario goes: strand-eval looks for no checkout itself.
  envs+=(-e STRAND_EVAL_CHECKOUT="$ROOT")
fi

# `eval local`: the configs the gitignored local scenarios name and the
# host's font directories, read-only, for this command alone
# (scripts/eval/local-mounts.sh). `eval replay`: the bundle and the fonts.
if [ "$1" = eval ] && { [ "${2:-}" = local ] || [ "${2:-}" = replay ]; }; then
  replaying=
  [ "$2" = local ] || replaying=1
  # shellcheck source=scripts/eval/local-mounts.sh
  source "$HERE/../eval/local-mounts.sh" "${@:3}"
fi
# `eval replay <bundle>`: also each directory of the bundle's files/
# tree at the path it was copied from, read-only
# (scripts/eval/replay-mounts.sh).
if [ "$1" = eval ] && [ "${2:-}" = replay ]; then
  # shellcheck source=scripts/eval/replay-mounts.sh
  source "$HERE/../eval/replay-mounts.sh" "${@:3}"
fi

case "$1" in
  ci) set -- bash "$HERE/ci.sh" ;;
  affected) shift; set -- bash "$HERE/affected.sh" "$@" ;;
  eval)
    shift
    if [ "${1:-}" = replay ]; then
      set -- "$ROOT/target/container/debug/strand-eval" "$@"
    else
      set -- bash "$HERE/../eval/eval.sh" "$@"
    fi
    ;;
  shell) set -- bash ;;
esac

mkdir -p "$ROOT/target/container"
exec docker run --rm --init "${tty[@]}" \
  --label strand.build=1 \
  --user "$uid:$gid" \
  --shm-size=2g \
  "${devices[@]}" "${mounts[@]}" "${envs[@]}" \
  -w "$ROOT" \
  "$IMAGE" "${run_as[@]}" -c 'mkdir -p "$HOME" && exec "$@"' bash "$@"
