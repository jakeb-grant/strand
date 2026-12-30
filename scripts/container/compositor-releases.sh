#!/usr/bin/env bash
# A compositor's new release, as one issue. Every night the matrix runs on the
# Arch packages of the day; this compares their versions with the table under
# "Compositors" in site/start/install.md, which is what the docs say Strand is
# tested with. A newer one (its first two numbers: niri 26.12, Hyprland 0.58)
# opens an issue with the night's result and what to read again
# (docs/development.md, "A compositor's new release"), whether the night passed
# or not: a test can't tell that a page is out of date. A point release opens
# none. One issue per release, ever: closing it, or the table's new version,
# ends it.
#
# Usage: compositor-releases.sh SUMMARY   the night's target/matrix/summary.md
# Env:   GH_TOKEN, GH_REPO, RUN_URL; GITHUB_OUTPUT, which gets `explained=true`
#        when compositors failed and all of them are such releases, so that the
#        nightly-red issue doesn't say it a second time (nightly-red.sh).
#        COMPOSITORS_PAGE: the page with the table (the self-test's own).
# Self-test: scripts/container/test-compositor-releases.sh

set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
SUMMARY=${1:?usage: $0 SUMMARY}
PAGE=${COMPOSITORS_PAGE:-$ROOT/site/start/install.md}
OUTPUT=${GITHUB_OUTPUT:-/dev/null}

# The table's version of compositor $1, its name in any case.
documented() {
  awk -F'|' -v kind="$1" '
    { name = tolower($2); gsub(/[ *]/, "", name) }
    name == kind { v = $3; gsub(/ /, "", v); print v; exit }' "$PAGE"
}

# "1:1.12-4" and "26.12.1-1" as "1.12" and "26.12".
feature() { sed -E 's/^[0-9]+://; s/^([0-9]+\.[0-9]+).*/\1/' <<<"$1"; }

newer() { [ "$1" != "$2" ] && [ "$(printf '%s\n' "$1" "$2" | sort -V | tail -1)" = "$1" ]; }

notes() {
  case "$1" in
    niri) echo https://github.com/niri-wm/niri/releases ;;
    hyprland) echo https://github.com/hyprwm/Hyprland/releases ;;
    sway) echo https://github.com/swaywm/sway/releases ;;
    labwc) echo https://github.com/labwc/labwc/releases ;;
  esac
}

if [ ! -s "$SUMMARY" ]; then
  echo "no summary of the compositor matrix: nothing to compare"
  echo "explained=false" >>"$OUTPUT"
  exit 0
fi

failed=0 unexplained=0 new=()
while IFS='|' read -r _ kind version result _; do
  kind=${kind// /} version=${version// /} result=$(xargs <<<"$result")
  case "$kind" in sway | niri | hyprland | labwc) ;; *) continue ;; esac
  was=$(documented "$kind")
  [ -n "$was" ] || { echo "no version of $kind in the table of $PAGE" >&2; exit 1; }
  now=$(feature "$version")
  is_new=0
  if [[ "$now" =~ ^[0-9]+\.[0-9]+$ ]] && newer "$now" "$was"; then is_new=1; fi
  case "$result" in
    FAILED*)
      failed=$((failed + 1))
      [ "$is_new" = 1 ] || unexplained=$((unexplained + 1))
      ;;
  esac
  echo "$kind $version: $result; the docs say $was"
  [ "$is_new" = 0 ] || new+=("$kind|$now|$was|$version|$result")
done <"$SUMMARY"

explained=false
[ "$failed" -eq 0 ] || [ "$unexplained" -ne 0 ] || explained=true

if [ "${#new[@]}" -gt 0 ]; then
  gh label create compositor-release --color 1D76DB \
    --description "A compositor's new release to check Strand against" --force
  # Closed ones too: a release that was dealt with is not opened again.
  titles=$(gh issue list --label compositor-release --state all --limit 500 --json title --jq '.[].title')
  body=$(mktemp)
  trap 'rm -f "$body"' EXIT
  for entry in "${new[@]}"; do
    IFS='|' read -r kind now was version result <<<"$entry"
    title="$kind $now is out"
    if grep -qxF "$title" <<<"$titles"; then
      echo "$title: has its issue"
      continue
    fi
    {
      echo "Arch ships $kind $version. The docs say Strand is tested with $was."
      echo
      echo "- Last night's compositor tests on it: **$result** (${RUN_URL:?})"
      echo "- Release notes: $(notes "$kind")"
      echo
      echo "What to do is in docs/development.md, \"A compositor's new release\":"
      echo
      echo "- [ ] Read the release notes for its IPC, its protocols, its config's syntax and layer surfaces."
      echo "- [ ] Make \`MATRIX_TODAY=1 scripts/container/matrix.sh $kind\` pass, on $was too."
      echo "- [ ] Read again what Strand says of $kind, in the files below."
      echo "- [ ] Move the pushes' packages to it: \`scripts/container/matrix-pin.sh refresh\`."
      echo "- [ ] Put $now in the table of site/start/install.md, and close this."
      echo
      echo "| file | lines that name $kind |"
      echo "|---|---|"
      git -C "$ROOT" grep -c -i -w -e "$kind" -- README.md site docs/guide docs/reference \
        examples .github/ISSUE_TEMPLATE ':!site/claims.toml' |
        sort -t: -k2,2nr | sed -E 's/^(.*):([0-9]+)$/| \1 | \2 |/'
    } >"$body"
    gh issue create --title "$title" --label compositor-release --body-file "$body"
  done
fi
echo "explained=$explained" >>"$OUTPUT"
