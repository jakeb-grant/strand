#!/usr/bin/env bash
# A nightly job that keeps failing, where a maintainer sees it: one open issue
# labelled `nightly-red`, closed by hand once triaged. A job is reported on its
# second red night in a row, not its first: at night the tests run with the CPU
# short and on packages nobody here chose, so one red night in a row of green
# ones is mostly the runner's or a mirror's, and shows on the Actions page all
# the same. While the issue is open, only a job it doesn't name yet adds a
# comment. A compositor's new release has an issue of its own
# (compositor-releases.sh).
#
# GitHub's own mail for a scheduled run goes only to whoever last edited
# the cron line, and only if their settings ask for it; an issue reaches every
# watcher, and `gh issue list --label nightly-red` lists it in a terminal
# (docs/development.md). Runs on the runner, in the `nightly-red` jobs of ci.yml
# and eval-matrix.yml.
#
# Usage: nightly-red.sh "JOB: RESULT"...   JOB is the job's name on the run's
#        page, or what comes before " (" in it.
# Env:   GH_TOKEN, GH_REPO, RUN_URL; WORKFLOW, the workflow's file, whose last
#        scheduled run is the night before; SUMMARIES, where download-artifact put the
#        jobs' summary files to quote, if anywhere: a directory per artifact, or
#        the files themselves when the pattern found one artifact.
# Self-test: scripts/container/test-nightly-red.sh

set -euo pipefail

[ "$#" -gt 0 ] || { echo "usage: $0 'JOB: RESULT'..." >&2; exit 2; }
: "${WORKFLOW:?}" "${RUN_URL:?}"

# The night before's red jobs. This run isn't completed, so it isn't found. A
# night that can't be read counts as red for all: better told once too often.
known=1
before=$(gh run list --workflow "$WORKFLOW" --event schedule --status completed --limit 1 \
  --json databaseId --jq '.[0].databaseId // empty') || known=0
last=
if [ "$known" = 1 ] && [ -n "$before" ]; then
  last=$(gh run view "$before" --json jobs \
    --jq '.jobs[] | select(.conclusion | IN("failure", "cancelled", "timed_out")) | .name') || known=0
fi

red=()
for line in "$@"; do
  case "$line" in *": failure" | *": cancelled") ;; *) continue ;; esac
  job=${line%: *}
  if [ "$known" = 0 ] || awk -v job="$job" '$0 == job || index($0, job " (") == 1 { found = 1 }
      END { exit !found }' <<<"$last"; then
    red+=("$line")
  else
    echo "$line: not red the night before; no issue"
  fi
done
[ "${#red[@]}" -gt 0 ] || exit 0

gh label create nightly-red --color B60205 \
  --description "A nightly CI job keeps failing: scripts/container/nightly-red.sh" --force
open=$(gh issue list --label nightly-red --state open --limit 1 --json number --jq '.[0].number // empty')
if [ -n "$open" ]; then
  told=$(gh issue view "$open" --json body,comments --jq '.body, .comments[].body')
  fresh=()
  for line in "${red[@]}"; do
    grep -qF -- "- \`${line%: *}: " <<<"$told" || fresh+=("$line")
  done
  [ "${#fresh[@]}" -gt 0 ] || { echo "issue $open already names: ${red[*]}"; exit 0; }
  red=("${fresh[@]}")
fi

body=$(mktemp)
trap 'rm -f "$body"' EXIT
{
  echo "Red two nights in a row: $RUN_URL"
  echo
  for line in "${red[@]}"; do echo "- \`$line\`"; done
  if [ -n "${SUMMARIES:-}" ] && [ -d "$SUMMARIES" ]; then
    for file in "$SUMMARIES"/*.md "$SUMMARIES"/*/*.md; do
      [ -f "$file" ] || continue
      echo
      # An issue's comment holds 65,536 characters: four of these and the rest.
      head -c 15000 "$file"
    done
  fi
} >"$body"

if [ -n "$open" ]; then
  gh issue comment "$open" --body-file "$body"
else
  gh issue create --title "Nightly CI is red" --label nightly-red --body-file "$body"
fi
