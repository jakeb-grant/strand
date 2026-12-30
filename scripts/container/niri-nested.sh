#!/usr/bin/env bash
# A command against a real niri on this machine: niri nested in a headless
# sway, as the compositor matrix starts it (scripts/compositor-matrix.sh),
# all in software and with no device passed in. The matrix image
# (Dockerfile.matrix) with foot, jq, wtype and python added.
#
# The command runs on a session bus of its own with WAYLAND_DISPLAY and
# NIRI_SOCKET set to niri's, target/container/debug on PATH and the checkout
# at its own path; build with run.sh first. niri has one 1280x720 output.
# `wtype` types into niri, and scripts/container/virtual-pointer.py moves
# and clicks a pointer over it.
#
# Usage: scripts/container/niri-nested.sh <command> [args...], e.g.
#   scripts/container/niri-nested.sh strand run examples/rail
# Env:   NIRI_CONFIG: a file of niri config added to the script's own.
#        FONTS: a folder of fonts, mounted read-only.
#        MATRIX_TODAY=1: today's niri, from the image matrix.sh built with the
#        same variable, not the pinned one.
#        Logs: target/niri-nested/{sway,niri}.log.

set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
[ "$#" -gt 0 ] || { sed -n '/^# Usage/,/^# *Logs/p' "$0" >&2; exit 2; }

today=
[ "${MATRIX_TODAY:-0}" != 1 ] || today=strand-matrix:today-$(date -u +%F)
image=strand-niri-nested:${today:+today-}$( (echo "$today"; sha256sum "$HERE/Dockerfile.matrix" "$0"; id -u) | sha256sum | cut -c1-12)
if ! docker image inspect "$image" >/dev/null 2>&1; then
  base=${today:-$(STRAND_IMAGE_FILE=Dockerfile.matrix "$HERE/image.sh")}
  # setcap -r: Docker's bounding set lacks the file capabilities they carry,
  # so exec(2) of them fails (compositor-matrix-ci.sh does the same).
  docker build -t "$image" - <<EOF
FROM $base
RUN pacman -Sy --noconfirm --needed foot jq wtype python \\
 && pacman -Scc --noconfirm >/dev/null \\
 && for b in /usr/bin/sway /usr/bin/niri; do setcap -r "\$b" 2>/dev/null || true; done \\
 && { getent passwd $(id -u) >/dev/null || useradd -u $(id -u) nested; } # dbus-daemon looks its user up
EOF
fi

logs=$ROOT/target/niri-nested
mkdir -p "$logs"
mounts=(-v "$ROOT:$ROOT")
[ -z "${FONTS:-}" ] || mounts+=(-v "$(realpath "$FONTS"):/usr/share/fonts/extra:ro")
extra=/dev/null
[ -z "${NIRI_CONFIG:-}" ] || { extra=/tmp/extra.kdl; mounts+=(-v "$(realpath "$NIRI_CONFIG"):$extra:ro"); }
# shellcheck disable=SC2016 # Expanded in the container.
exec docker run --rm --init --user "$(id -u):$(id -g)" "${mounts[@]}" -w "$ROOT" \
  -e LOGS="$logs" -e EXTRA="$extra" -e PATH="$ROOT/target/container/debug:/usr/local/bin:/usr/bin" \
  "$image" bash -c '
set -euo pipefail
export HOME=/tmp/home LIBGL_ALWAYS_SOFTWARE=1
mkdir -p "$HOME" /tmp/host /tmp/run
chmod 700 /tmp/host /tmp/run

printf "xwayland disable\ndefault_border none\noutput HEADLESS-1 resolution 1280x720 position 0 0 scale 1\n" >/tmp/host/sway.cfg
XDG_RUNTIME_DIR=/tmp/host WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 \
  sway -c /tmp/host/sway.cfg >"$LOGS/sway.log" 2>&1 &
for _ in $(seq 100); do [ -S /tmp/host/wayland-1 ] && break; sleep 0.1; done

cat - "$EXTRA" >/tmp/run/niri.kdl <<N
hotkey-overlay {
    skip-at-startup
}
prefer-no-csd
N
niri validate -c /tmp/run/niri.kdl
export XDG_RUNTIME_DIR=/tmp/run XDG_CURRENT_DESKTOP=niri
WAYLAND_DISPLAY=/tmp/host/wayland-1 niri -c /tmp/run/niri.kdl >"$LOGS/niri.log" 2>&1 &
for _ in $(seq 150); do
  NIRI_SOCKET=$(ls /tmp/run/niri.*.sock 2>/dev/null | head -1) && [ -n "$NIRI_SOCKET" ] &&
    NIRI_SOCKET=$NIRI_SOCKET niri msg version >/dev/null 2>&1 && break
  sleep 0.2
done
[ -n "$NIRI_SOCKET" ] || { echo "niri-nested: niri did not start; see $LOGS/niri.log" >&2; exit 1; }
export NIRI_SOCKET
export WAYLAND_DISPLAY=$(cd /tmp/run && ls -d wayland-* | grep -v lock | head -1)
exec dbus-run-session -- "$@"
' niri-nested "$@"
