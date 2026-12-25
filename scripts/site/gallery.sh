#!/usr/bin/env bash
# gallery.sh SHELL [PART...]: films a shell of examples/ for the site's
# gallery. gallery/SHELL.pl PART prints a scenario (gallery/Kit.pm has the
# invented desktop), eval draws it on its virtual clock, and strand-site
# clip lays the frames over the wallpaper. The parts (`SHELL.pl` with no
# argument lists them) run side by side; their clips are joined in order.
#
#   target/gallery/SHELL/PART.mp4  one part
#   target/gallery/SHELL.mp4       all of them (only when no PART is named)
#   target/gallery/SHELL.jpg       a frame of it for the page, at POSTER seconds
#
# Run it by hand. It needs ffmpeg, ImageMagick and the fonts the shell
# names on this machine; FONTS is a folder of them (target/gallery/fonts).
# BIN is where strand-eval and strand-site are (target/container/debug).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cd "$ROOT"
for t in ffmpeg magick perl; do command -v "$t" >/dev/null || { echo "gallery: needs $t" >&2; exit 1; }; done
[ "$#" -gt 0 ] || { sed -n '2,14p' "$0"; exit 2; }
name=$1; shift
G=target/gallery; OUT=$G/$name; BIN=${BIN:-target/container/debug}; KIT=scripts/site/gallery
export STRAND_EVAL_FONTS=${FONTS:-$ROOT/$G/fonts}
# SHELL.vf: a filter for its joined clip, such as a crop to where it draws.
cut=$(cat "$KIT/$name.vf" 2>/dev/null || echo null)
# The second each page picture is taken at.
declare -A still=([island]=13 [desktop]=11 [rail]=6 [pocket]=4.9)
all=0; [ "$#" -gt 0 ] || { all=1; read -ra list <<<"$(perl -I"$KIT" "$KIT/$name.pl")"; set -- "${list[@]}"; }
mkdir -p "$OUT" "$G/icons" eval/scenarios/local
cp "$KIT"/icons/*.svg "$G/icons/"
[ ! -d "examples/$name/icons" ] || cp "examples/$name/icons/"* "$G/icons/"
[ -f "$G/back.png" ] || magick scripts/site/readme-clip/wallpaper.png -resize 1920x1080^ -gravity center -extent 1920x1080 "$G/back.png"
[ -f "$G/pointer.png" ] || magick -background none "$KIT/pointer.svg" "$G/pointer.png"
for p in "$@"; do perl -I"$KIT" "$KIT/$name.pl" "$p" >"eval/scenarios/local/gallery-$name-$p.scn"; done

# A surface reaching past the screen (a popup, a shadow) makes the frames
# larger than the backdrop, which clip refuses: the backdrop is grown to
# them, and the film is cropped to the screen.
scripts/container/run.sh bash -c 'n=$1 out=$2 bin=$3; shift 3; for p in "$@"; do
  rm -rf "$out/run-$p" "$out/frames-$p"
  "$bin/strand-eval" run "eval/scenarios/local/gallery-$n-$p.scn" --out "$out/run-$p" >"$out/$p.log" 2>&1 &
done; wait' _ "$name" "$OUT" "$BIN" "$@"
clip() { scripts/container/run.sh "$BIN/strand-site" clip "$OUT/run-$1/gallery-$name-$1" "$2" "$OUT/frames-$1" 2>&1; }
film() {
  local p=$1 said size at long over=()
  if ! said=$(clip "$p" "$G/back.png"); then
    size=$(sed -n 's/.*the backdrop is [0-9x]* and the frames \([0-9x]*\).*/\1/p' <<<"$said")
    if [ -n "$size" ]; then
      magick "$G/back.png" -background black -gravity northwest -extent "$size" "$OUT/back-$p.png"
      said=$(clip "$p" "$OUT/back-$p.png") || size=
    fi
    [ -n "$size" ] || { printf 'gallery: %s %s drew no clip\n%s\n' "$name" "$p" "$said"; tail -20 "$OUT/$p.log" | cut -c1-300; return 1; } >&2
  fi
  # The pointer, over the part, where its scenario moves one.
  perl "$KIT/pointer.pl" "eval/scenarios/local/gallery-$name-$p.scn" "$OUT/run-$p/gallery-$name-$p/trace.json" 1.5 >"$OUT/$p.pointer"
  local filter="[0:v]crop=1920:1080:0:0,fps=60[v]"
  if [ -s "$OUT/$p.pointer" ]; then
    at=$(sed -n '1s/.* x \([0-9.-]*\),.* y \([0-9.-]*\);/x=\1:y=\2/p' "$OUT/$p.pointer")
    over=(-loop 1 -i "$G/pointer.png")
    filter="[0:v]crop=1920:1080:0:0,fps=60,sendcmd=f=$OUT/$p.pointer[u];[u][1:v]overlay@p=$at:shortest=1[v]"
  fi
  # clip holds a part's last frame for a second: between parts, for less.
  long=$(awk -v cut="$2" '/^duration/ { t += $2 } END { print t - cut }' "$OUT/frames-$p/frames.txt")
  ffmpeg -v error -y -safe 0 -f concat -i "$OUT/frames-$p/frames.txt" "${over[@]}" \
    -filter_complex "$filter;[v]scale=1440:-2:flags=lanczos,format=yuv420p" \
    -c:v libx264 -preset medium -crf 14 -tune animation -t "$long" "$OUT/$p.mp4"
}
jobs=()
for p in "$@"; do film "$p" "$([ "$p" = "${!#}" ] && echo 0 || echo 0.45)" & jobs+=($!); done
for j in "${jobs[@]}"; do wait "$j"; done
if [ "$all" = 1 ]; then
  for p in "$@"; do echo "file '$name/$p.mp4'"; done >"$G/$name.txt"
  ffmpeg -v error -y -safe 0 -f concat -i "$G/$name.txt" -vf "fps=30,$cut,scale=trunc(iw/2)*2:trunc(ih/2)*2" -c:v libx264 -preset slow -crf 25 -tune animation \
    -x264-params aq-mode=3 -movflags +faststart -an "$G/$name.mp4"
  ffmpeg -v error -y -ss "${POSTER:-${still[$name]:-3}}" -i "$G/$name.mp4" -frames:v 1 -q:v 3 "$G/$name.jpg"
  ls -l "$G/$name.mp4" "$G/$name.jpg"
fi
