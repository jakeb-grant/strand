# (report) Sourced by scripts/container/run.sh for `run.sh eval replay …`
# alone, after scripts/eval/local-mounts.sh (which mounts the bundle
# itself, an absolute path among the arguments, read-only, and the host
# fonts for `fonts = "local"`). Adds to run.sh's `mounts`, read-only,
# each directory of the bundle's files/ tree that holds a file, at the
# path it was copied from, so the replay reads a wallpaper or a settings
# file where the live shell read it (docs/eval.md, "Replaying a glitch
# report"). Paths inside the checkout are run.sh's already.
# (review) Only where people keep configs and pictures (`replay_may`): the
# bundle may be a stranger's, and a file of theirs at a path the image runs
# programs, loads code or reads settings from would be theirs to use. The
# replay names a file left out as one that is not there.
# Expects ROOT and mounts (run.sh's) and the command's arguments.

replay_may() { # PATH: a bundle may put files there
  # Over the checkout, its mount point would be missing.
  case "$ROOT/" in "$1"/*) return 1 ;; esac
  case "$1/" in
    */.. | */../* | */./* | *:* | *$'\n'*) return 1 ;;
    /home/?*/* | /var/home/?*/* | /mnt/?* | /media/?* | /run/media/?* | /srv/?* | /data/?* | /nix/store/?*) return 0 ;;
    /opt/cargo/* | /opt/rustup/* | /opt/sccache/* | /opt/host-fonts/* | /opt/vulkan-validation/*) return 1 ;;
    /opt/?*) return 0 ;;
    /usr/share/backgrounds/* | /usr/share/wallpapers/* | /usr/share/icons/* | /usr/share/pixmaps/*) return 0 ;;
    *) return 1 ;;
  esac
}

replay_bundle=""
for arg in "$@"; do
  case "$arg" in
    -*) ;;
    *)
      if [ -f "$arg/bundle.json" ]; then
        replay_bundle=$(cd "$arg" && pwd -P)
        break
      fi
      ;;
  esac
done
replay_seen=()
replay_left=()
if [ -n "$replay_bundle" ] && [ -d "$replay_bundle/files" ]; then
  while IFS= read -r -d '' d; do
    at=${d#"$replay_bundle/files"}
    [ -n "$at" ] || continue
    case "$at" in "$ROOT" | "$ROOT"/*) continue ;; esac
    [ -n "$(find "$d" -maxdepth 1 -type f -print -quit)" ] || continue
    if replay_may "$at"; then
      mounts+=(-v "$d:$at:ro")
      replay_seen+=("$at")
    else
      replay_left+=("$at")
    fi
  done < <(find "$replay_bundle/files" -type d -print0 | sort -z)
fi
if [ "${#replay_seen[@]}" -gt 0 ]; then
  echo "eval replay: the bundle's files read-only at: ${replay_seen[*]}" >&2
fi
if [ "${#replay_left[@]}" -gt 0 ]; then
  printf 'eval replay: files left out, at a path no config or picture lives: %q\n' "${replay_left[@]}" >&2
fi
