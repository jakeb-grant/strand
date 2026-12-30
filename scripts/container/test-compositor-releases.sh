#!/usr/bin/env bash
# Tests compositor-releases.sh against a stand-in `gh`: a new release opens one
# issue, passed or failed, with the docs that name the compositor; a point
# release, a known one and one with an issue already, closed or open, open none;
# and a failure counts as explained only when a new release is all that failed.
# The page's own table is read too.
# Run: scripts/container/run.sh scripts/container/test-compositor-releases.sh

set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
DIR=$(mktemp -d)
trap 'rm -rf "$DIR"' EXIT
bad=0
ok() { echo "ok   $1"; }
no() { echo "FAIL $1"; sed 's/^/     /' "$DIR/calls" "$DIR/out"; bad=1; }
check() { if eval "$2"; then ok "$1"; else no "$1"; fi; }

mkdir -p "$DIR/bin"
cat >"$DIR/bin/gh" <<'STUB'
#!/usr/bin/env bash
echo "gh $*" >>"$DIR/calls"
[ -z "${GH_FAIL:-}" ] || exit 1
case "$1 $2" in
  "label create") ;;
  "issue list") cat "$DIR/titles" ;;
  "issue create")
    while [ "$#" -gt 0 ]; do [ "$1" = --body-file ] && cp "$2" "$DIR/body"; shift; done ;;
  *) echo "gh: unexpected: $*" >&2; exit 1 ;;
esac
STUB
chmod +x "$DIR/bin/gh"
cat >"$DIR/page.md" <<'PAGE'
| Compositor | Tested with |
| --- | --- |
| Hyprland | 0.57 |
| niri | 26.04 |
| sway | 1.12 |
| labwc | 0.20 |
PAGE
export DIR PATH="$DIR/bin:$PATH" RUN_URL=https://example.invalid/run/1

# night "KIND VERSION RESULT"...: the script on that night's summary.
night() {
  {
    echo "### Compositor matrix (archlinux:latest)"
    echo
    echo "| compositor | package version | result |"
    echo "|---|---|---|"
    for row in "$@"; do read -r k v r <<<"$row"; echo "| $k | $v | $r |"; done
  } >"$DIR/summary.md"
  : >"$DIR/calls"; : >"$DIR/github"; rm -f "$DIR/body"
  GITHUB_OUTPUT=$DIR/github COMPOSITORS_PAGE=${PAGE-$DIR/page.md} \
    "$HERE/compositor-releases.sh" "$DIR/summary.md" >"$DIR/out" 2>&1
}
created() { grep -c 'issue create' "$DIR/calls"; }
explained() { grep -qx "explained=$1" "$DIR/github"; }

: >"$DIR/titles"
night "sway 1:1.12-4 passed" "niri 26.12-1 FAILED (exit 101)" "hyprland 0.57.2-6 passed" "labwc 0.20.4-1 passed"
check "a release that fails opens its issue, and only it" '[ "$(created)" = 1 ] && grep -q "title niri 26.12 is out" "$DIR/calls"'
check "it gives the result, the run and the notes" 'grep -q "FAILED (exit 101)" "$DIR/body" && grep -q "invalid/run/1" "$DIR/body" && grep -q "niri-wm/niri/releases" "$DIR/body"'
check "it lists the pages that name the compositor" 'grep -q "| docs/reference/types.md | [0-9]* |" "$DIR/body"'
check "it is all that failed: explained" 'explained true'

night "niri 26.12-1 passed"
check "one that passes opens its issue too" '[ "$(created)" = 1 ]'
check "with nothing failed, nothing is explained" 'explained false'

echo "niri 26.12 is out" >"$DIR/titles"
night "niri 26.12-2 FAILED (exit 101)"
check "a release with an issue, open or closed, opens no second" '[ "$(created)" = 0 ] && explained true'
check "closed ones are asked for" 'grep -q "issue list.*--state all" "$DIR/calls"'

night "niri 26.12-1 FAILED (exit 101)" "sway 1:1.12-4 FAILED (exit 1)"
check "a failure of a known release beside it is not explained" 'explained false'

: >"$DIR/titles"
night "niri 26.04.1-1 FAILED (exit 1)" "hyprland 0.57.3-1 passed" "sway 1:1.12.1-1 passed"
check "a point release opens none, and explains no failure" '[ "$(created)" = 0 ] && explained false'
night "hyprland 0.100.0-1 passed" "sway 1:1.9-1 passed"
check "versions compare as numbers, and an older one is not new" '[ "$(created)" = 1 ] && grep -q "title hyprland 0.100 is out" "$DIR/calls"'

GH_FAIL=1 night "niri 26.12-1 passed" && no "a failed call passed" || ok "a failed call fails it"
echo "| niri | 26.04 |" >"$DIR/short.md"
PAGE=$DIR/short.md night "sway 1:1.12-4 passed" && no "a compositor missing from the table passed" || ok "a compositor missing from the table fails it"
: >"$DIR/github"
GITHUB_OUTPUT=$DIR/github "$HERE/compositor-releases.sh" "$DIR/none.md" >"$DIR/out" 2>&1
check "a night with no summary is no error" '[ "$?" = 0 ] && explained false'

PAGE= night "sway 1:1.0-1 passed" "niri 1.0-1 passed" "hyprland 0.1.0-1 passed" "labwc 0.1.0-1 passed"
check "the install page has a version of all four" '[ "$(grep -c "the docs say [0-9]*\.[0-9]*$" "$DIR/out")" = 4 ]'
exit "$bad"
