#!/usr/bin/env bash
# readme-loop.sh [OUT]: cuts the loop at the top of README.md
# (docs/images/shells.webp) from the gallery's films, a few seconds of each
# shell joined by straight cuts. An .mp4 as OUT gets the same cut at full size,
# to look at frame by frame.
#
# Run it by hand after a film is taken again (gallery.sh), and look at the
# frames round each cut: nothing large should still be moving there. It needs
# ffmpeg on this machine, built with libwebp: the CI image has none.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cd "$ROOT"
command -v ffmpeg >/dev/null || { echo "readme-loop: needs ffmpeg" >&2; exit 1; }
OUT=${1:-docs/images/shells.webp}
# film, from (s), for (s), first picture held for (s), last picture held for (s)
SHOTS=(
  "island  6.05 3.5  0    0"
  "rail    2.05 3.45 0    0"
  "pocket  1.8  2.75 0.35 0.1"
  "desktop 9.55 3.6  0    0"
)
case $OUT in
  # RGB in: libwebp takes YUV as BT.601 and the films are BT.709, so passing
  # theirs through dulls the reds. Below 85 the dark areas break into blocks.
  *.webp) size=1280 fps=30 pix=bgra
    enc=(-c:v libwebp_anim -lossless 0 -q:v 85 -compression_level 6 -preset default -loop 0) ;;
  *.mp4) size=1920 fps=60 pix=yuv420p
    enc=(-c:v libx264 -crf 12 -preset fast) ;;
  *) echo "readme-loop: OUT ends in .webp or .mp4" >&2; exit 2 ;;
esac
in=() graph="" joined=""
for i in "${!SHOTS[@]}"; do
  read -r film from for first last <<<"${SHOTS[$i]}"
  in+=(-i "site/assets/gallery/$film.mp4")
  graph+="[$i:v]trim=start=$from:duration=$for,setpts=PTS-STARTPTS,"
  graph+="tpad=start_mode=clone:start_duration=$first:stop_mode=clone:stop_duration=$last,"
  graph+="fps=$fps,scale=$size:-2:flags=lanczos:in_color_matrix=bt709:in_range=tv,format=$pix[v$i];"
  joined+="[v$i]"
done
ffmpeg -v error -y "${in[@]}" -filter_complex "$graph${joined}concat=n=${#SHOTS[@]}:v=1[o]" \
  -map "[o]" "${enc[@]}" -an "$OUT"
ls -l "$OUT"
