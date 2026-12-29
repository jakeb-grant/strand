#!/usr/bin/env bash
# readme-clip.sh: renders the clip at the top of README.md
# (docs/images/shell.gif). The shell in it is the guide's, whole: its
# files are taken from the site's scenarios (readme-clip/scene.pl), so
# they are the ones the guide prints, and eval draws every frame on its
# virtual clock. `strand-site clip` stacks the surfaces over
# readme-clip/wallpaper.png.
#
# Run it by hand after a change to the guide's files that shows. It needs
# ffmpeg on this machine: the CI image has none.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cd "$ROOT"
for t in ffmpeg perl; do
  command -v "$t" >/dev/null || { echo "readme-clip: needs $t" >&2; exit 1; }
done
OUT=target/readme-clip
rm -rf "$OUT"
mkdir -p "$OUT"
perl scripts/site/readme-clip/scene.pl >"$OUT/readme-shell.scn"
scripts/container/run.sh eval run "$OUT/readme-shell.scn" --frames all --out "$OUT/run"
scripts/container/run.sh cargo run -q -p strand-site -- \
  clip "$OUT/run/readme-shell" scripts/site/readme-clip/wallpaper.png "$OUT/frames"
scale='fps=30,scale=1280:-1:flags=lanczos'
palette='split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=sierra2_4a:diff_mode=rectangle'
ffmpeg -v error -y -safe 0 -f concat -i "$OUT/frames/frames.txt" -vf "$scale,$palette" docs/images/shell.gif
ls -l docs/images/shell.gif
