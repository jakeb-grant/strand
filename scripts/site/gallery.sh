#!/usr/bin/env bash
# gallery.sh SHELL [--stills [NAME...]] [--draft]: films a shell of examples/
# for the site's gallery. gallery/SHELL.py is its scene; eval runs the shell on
# a virtual clock and keeps its surfaces; gallery/compose.py lays them with a
# desktop's windows, pointer, blur and camera (gallery/film.py says how).
#
#   target/gallery/SHELL.mp4, SHELL.jpg   the film and a frame of it for the page
#   target/gallery/SHELL/NAME.png         with --stills: the moments it marks
#
# Run it by hand. It needs docker and ImageMagick, and the fonts the shells name in
# target/gallery/fonts (or FONTS). The drawing takes up to 14 GB of memory.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cd "$ROOT"
[ "$#" -gt 0 ] || { sed -n '2,13p' "$0"; exit 2; }
for t in magick docker; do command -v "$t" >/dev/null || { echo "gallery: needs $t" >&2; exit 1; }; done
name=$1; shift
G=target/gallery; KIT=scripts/site/gallery; BIN=${BIN:-target/container/release}; OUT=$G/$name; STAGE=$OUT/stage
DRAW=strand-gallery:$(sha256sum "$KIT/Dockerfile" | cut -c1-12)
docker image inspect "$DRAW" >/dev/null 2>&1 || docker build -q -t "$DRAW" -f "$KIT/Dockerfile" "$KIT" >&2
# Held to 14 GB, and the first to go if the machine runs short: it draws at three
# times the size, and must not take the desktop down with it.
draw() {
  docker run --rm --init --network none --user "$(id -u):$(id -g)" -e HOME=/tmp -e PYTHONDONTWRITEBYTECODE=1 -e JOBS \
    --memory 14g --memory-swap 14g --oom-score-adj 1000 --cpu-shares 256 --shm-size 1g -v "$ROOT:$ROOT" -w "$ROOT" "$DRAW" "$@"
}
mkdir -p "$OUT/windows" "$G/icons" eval/scenarios/local

# The stage: the icons, the art, the fonts and the page the windows are drawn by.
cp "$KIT"/icons/*.svg "$G/icons/"
[ "$G/pointer.png" -nt "$KIT/pointer.svg" ] || magick -background none -density 384 "$KIT/pointer.svg" "$G/pointer.png"
rm -rf "$STAGE"; mkdir -p "$STAGE/out" "$G/shells"
cp -r "$KIT/art" "$KIT/icons" "$KIT/windows.html" "$KIT/page.py" "$STAGE/"
cp -r "${FONTS:-$G/fonts}" "$STAGE/fonts"
# The shell, on a copy that may be written to, with the album covers it shows.
rm -rf "$G/shells/$name"; cp -r "examples/$name" "$G/shells/$name"; cp -r "$KIT/art" "$G/shells/$name/"

draw python3 "$KIT/film.py" "$name"
IMAGE=strand-viewer-check:$(sha256sum scripts/eval/Dockerfile.viewer | cut -c1-12)
docker image inspect "$IMAGE" >/dev/null 2>&1 || docker build -q -t "$IMAGE" -f scripts/eval/Dockerfile.viewer scripts/eval >&2
pages() {
  [ -s "$OUT/pages.json" ] || return 0
  docker run --rm --init --network none --user "$(id -u):$(id -g)" -e HOME=/tmp --shm-size=1g \
    -v "$ROOT/$STAGE:/stage:ro" -v "$ROOT/$OUT:/stage/out" "$IMAGE" python3 /stage/page.py /stage/out/pages.json
}
pages & pages=$!
rm -rf "$OUT/run"
STRAND_EVAL_FONTS=${FONTS:-$ROOT/$G/fonts} scripts/container/run.sh \
  "$BIN/strand-eval" run "eval/scenarios/local/gallery-$name.scn" --out "$OUT/run" >"$OUT/eval.log" 2>&1 ||
  { grep -v '^ *|' "$OUT/eval.log" | cut -c1-300 | tail -30 >&2; [ -f "$OUT/run/gallery-$name/trace.json" ] || exit 1; }
wait "$pages"
draw python3 "$KIT/compose.py" "$name" "$@"
case " $* " in *" --stills "*) exit ;; esac
draw ffmpeg -v error -y -i "$OUT/whole.mkv" -vf "scale=1920:1080:flags=lanczos:out_range=tv:out_color_matrix=bt709,format=yuv420p" -c:v libx264 -preset slower -crf "${CRF:-25}" \
  -x264-params aq-mode=3 -color_primaries bt709 -color_trc bt709 -colorspace bt709 -movflags +faststart -an "$G/$name.mp4"
draw ffmpeg -v error -y -ss "$(cat "$OUT/poster")" -i "$OUT/whole.mkv" -vf scale=1920:1080:flags=lanczos -frames:v 1 -q:v 3 "$G/$name.jpg"
ls -l "$G/$name.mp4" "$G/$name.jpg"
