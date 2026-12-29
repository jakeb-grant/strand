#!/usr/bin/env bash
# brand.sh: draws the pictures made of the mark (site/assets/mark.svg):
#
#   site/assets/social.png      what a link to the site shows (og:image), and
#                               the repository's social preview on GitHub
#   site/assets/touch-icon.png  the icon on a phone's home screen
#
# Run it by hand after a change to the mark. It needs docker and
# ImageMagick; brand.py lays them out.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cd "$ROOT"
OUT=target/brand
mkdir -p "$OUT"
IMAGE=strand-viewer-check:$(sha256sum scripts/eval/Dockerfile.viewer | cut -c1-12)
docker image inspect "$IMAGE" >/dev/null 2>&1 || docker build -q -t "$IMAGE" -f scripts/eval/Dockerfile.viewer scripts/eval >&2
docker run --rm --init --network none --user "$(id -u):$(id -g)" -e HOME=/tmp --memory 2g --shm-size=512m \
  -v "$ROOT/site/assets:/assets:ro" -v "$ROOT/scripts/site/brand.py:/brand.py:ro" -v "$ROOT/$OUT:/out" \
  "$IMAGE" python3 -I /brand.py
for f in social touch-icon; do
  magick "$OUT/$f.png" -strip -colors 64 -define png:compression-level=9 "PNG8:site/assets/$f.png"
done
ls -l site/assets/social.png site/assets/touch-icon.png
