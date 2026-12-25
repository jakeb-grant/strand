#!/usr/bin/env bash
# readme-clip.sh: renders the clip at the top of README.md
# (docs/images/shell.gif) and the picture a shared link shows
# (site/assets/social.png). The shell in it is the guide's, whole: its
# files are taken from the site's scenarios (readme-clip/scene.pl), so
# they are the ones the guide prints, and eval draws every frame on its
# virtual clock. `strand-site clip` stacks the surfaces over
# readme-clip/wallpaper.png.
#
# Run it by hand after a change to the guide's files that shows. It needs
# ffmpeg and ImageMagick on this machine: the CI image has neither.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cd "$ROOT"
for t in ffmpeg magick perl; do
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
# The control centre open: 5 s in, cut to the 2:1 a link preview takes.
ffmpeg -v error -y -safe 0 -f concat -i "$OUT/frames/frames.txt" -vf "$scale" -ss 5 -frames:v 1 "$OUT/still.png"
magick "$OUT/still.png" -gravity north -crop 1280x640+0+0 +repage -strip site/assets/social.png
ls -l docs/images/shell.gif site/assets/social.png
