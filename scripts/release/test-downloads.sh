#!/usr/bin/env bash
# test-downloads.sh: downloads.sh against a stand-in `gh`: a row for each
# build and no other file, the days before kept, a second run on the same
# day in place of the first, nothing written when nothing changed or when
# GitHub's answer has no archive.
set -uo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT
bad=0
check() {
  local name=$1
  shift
  if "$@"; then echo "ok   $name"; else
    echo "FAIL $name"
    bad=1
  fi
}
mkdir "$W/bin"
# The stand-in: assets.tsv is what the releases hold, file.csv the branch's
# file, whose id is its checksum; each write is counted.
cat >"$W/bin/gh" <<'EOF_GH'
#!/usr/bin/env bash
set -euo pipefail
id() { sha256sum "$W/file.csv" | cut -c1-40; }
case "$*" in
"api --paginate repos/o/strand/releases --jq "*) cat "$W/assets.tsv" ;;
"api repos/o/strand/contents/downloads.csv?ref=stats --jq "*) id; base64 "$W/file.csv" ;;
"api -X PUT repos/o/strand/contents/downloads.csv -f branch=stats "*)
  for a in "$@"; do
    case $a in
    sha=*) [ "${a#sha=}" = "$(id)" ] || exit 1 ;;
    content=*) base64 -d <<<"${a#content=}" >"$W/new.csv" ;;
    esac
  done
  mv "$W/new.csv" "$W/file.csv"
  echo x >>"$W/writes"
  ;;
*) echo "stub gh: $*" >&2; exit 2 ;;
esac
EOF_GH
chmod +x "$W/bin/gh"
export W PATH=$W/bin:$PATH GITHUB_REPOSITORY=o/strand
T=$(date -u +%F)
run() { "$HERE/downloads.sh" >"$W/log" 2>&1; }
refused() { ! "$@"; }
file() { test "$(cat "$W/file.csv")" = "$(printf '%s\n' "$@")"; }
writes() { test "$(wc -l <"$W/writes")" = "$1"; }
assets() { printf '%s\t%s\n' "$@" >"$W/assets.tsv"; }

H=date,build,archive,checksum
printf '%s\n' $H 2026-01-01,0.1.0,3,2 >"$W/file.csv"
assets install.sh 9 strand-0.2.0-x86_64-linux.tar.gz 12 strand-0.2.0-x86_64-linux.tar.gz.sha256 7 \
  strand-edge-0e8f781e36f6-x86_64-linux.tar.gz 1 strand-edge-0e8f781e36f6-x86_64-linux.tar.gz.sha256 0
check "a day's counts" run
check "  a row for each build, after the days before" file $H 2026-01-01,0.1.0,3,2 "$T,0.2.0,12,7" "$T,edge-0e8f781e36f6,1,0"
check "the same counts again: no failure" run
check "  and nothing written" writes 1
assets strand-0.2.0-x86_64-linux.tar.gz 15 strand-0.2.0-x86_64-linux.tar.gz.sha256 8
check "later that day" run
check "  in place of the day's rows" file $H 2026-01-01,0.1.0,3,2 "$T,0.2.0,15,8"
assets install.sh 9
check "no archive listed: refused" refused run
echo "<html>" >"$W/file.csv"
assets strand-0.2.0-x86_64-linux.tar.gz 15
check "a file that is not the counts: refused" refused run
check "  and neither wrote" writes 2

[ $bad = 0 ] && echo "test-downloads: all passed"
exit $bad
