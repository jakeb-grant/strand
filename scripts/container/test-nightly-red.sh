#!/usr/bin/env bash
# Tests nightly-red.sh against a stand-in `gh`: a job red two nights in a row
# opens the issue and one red for the first time doesn't, a night before that
# can't be read counts as red, only a job the open issue doesn't name comments
# on it, only the jobs that went red are named, every
# artifact's summary is quoted though they share a file name, or when the only
# artifact found was put straight in the directory, and a failed call fails the
# script.
# Run: scripts/container/run.sh scripts/container/test-nightly-red.sh

set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
DIR=$(mktemp -d)
trap 'rm -rf "$DIR"' EXIT
bad=0
ok() { echo "ok   $1"; }
no() { echo "FAIL $1"; sed 's/^/     /' "$DIR/calls"; bad=1; }

mkdir -p "$DIR/bin" "$DIR/summaries/nightly-summary-stress" "$DIR/summaries/nightly-summary-validation"
cat >"$DIR/bin/gh" <<'STUB'
#!/usr/bin/env bash
echo "gh $*" >>"$DIR/calls"
[ -z "${GH_FAIL:-}" ] || exit 1
case "$1 $2" in
  "run list") [ -z "${NO_RUNS:-}" ] || exit 1; echo 41 ;;
  "run view") cat "$DIR/last" ;;
  "issue view") cat "$DIR/told" ;;
  "label create") ;;
  "issue list") cat "$DIR/open" ;;
  "issue comment" | "issue create")
    while [ "$#" -gt 0 ]; do [ "$1" = --body-file ] && cp "$2" "$DIR/body"; shift; done ;;
  *) echo "gh: unexpected: $*" >&2; exit 1 ;;
esac
STUB
chmod +x "$DIR/bin/gh"
export DIR PATH="$DIR/bin:$PATH" RUN_URL=https://example.invalid/run/1 WORKFLOW=ci.yml
printf '%s\n' stress "compositors (nightly: archlinux:latest niri)" "eval matrix and mutants" \
  image-publish lock-vm >"$DIR/last"
echo "- \`stress: failure\`" >"$DIR/told"
run() { : >"$DIR/calls"; rm -f "$DIR/body"; "$HERE/nightly-red.sh" "$@" >/dev/null 2>&1; }

: >"$DIR/open"
run "validation: failure" "compositor-release: cancelled" && ok "a first red night is no error" || no "a first red night fails"
grep -q 'issue' "$DIR/calls" && no "a first red night files an issue" || ok "and files nothing"
NO_RUNS=1 run "validation: failure"
grep -q 'issue create' "$DIR/calls" && ok "a night before that can't be read counts as red" || no "an unread night hid a failure"
run "stress: failure" "compositors: success" "validation: failure"
grep -q 'issue create.*--label nightly-red' "$DIR/calls" && ok "the second red night opens the issue" || no "no issue opened"
grep -q 'validation' "$DIR/body" && no "a job red for the first time is named" || ok "without the job red for the first time"
grep -q 'stress: failure' "$DIR/body" && ok "it names the job that failed" || no "stress not named"
grep -q 'compositors' "$DIR/body" && no "a green job is named" || ok "it leaves out the green one"
grep -q 'example.invalid/run/1' "$DIR/body" && ok "it links the run" || no "no link"

echo 7 >"$DIR/open"
echo "| \`strand::demo x\` | 2/40 (5.0%) |" >"$DIR/summaries/nightly-summary-stress/summary.md"
echo "the layer said nothing new" >"$DIR/summaries/nightly-summary-validation/summary.md"
run "stress: failure"
grep -q 'issue \(comment\|create\)' "$DIR/calls" && no "a job the issue names is told again" || ok "a job the open issue names adds nothing"
SUMMARIES=$DIR/summaries run "compositors: failure" "stress: failure"
grep -q 'issue comment 7' "$DIR/calls" && ok "another job comments on the open one" || no "no comment"
grep -q 'stress: failure' "$DIR/body" && no "with the job it names" || ok "and leaves out the one it names"
grep -q 'issue create' "$DIR/calls" && no "a second issue" || ok "and opens no second"
grep -q '2/40 (5.0%)' "$DIR/body" && ok "a summary is quoted" || no "no summary"
grep -q 'the layer said' "$DIR/body" && ok "and the other job's, of the same name" || no "one summary lost"
# download-artifact@v8 gives a pattern's one match no directory of its own
# (41536101190, which so quoted nothing).
mkdir "$DIR/one"
echo "| matrix | failure |" >"$DIR/one/steps.md"
SUMMARIES=$DIR/one run "eval matrix and mutants: failure"
grep -q '| matrix | failure |' "$DIR/body" && ok "the one artifact found is quoted" || no "the one artifact lost"
run "image-publish: failure" "stress: skipped"
grep -q 'image-publish: failure' "$DIR/body" && ok "a publish that failed is named" || no "image-publish not named"
grep -q 'stress: skipped' "$DIR/body" && no "a skipped job is named" || ok "and what it skipped isn't"
run "lock-vm: cancelled"
grep -q 'lock-vm: cancelled' "$DIR/body" && ok "a job at its timeout is named" || no "a cancelled job not named"

GH_FAIL=1 run "stress: failure" && no "a failed call passed" || ok "a failed call fails it"
run && no "no argument passed" || ok "no job named is a usage error"
exit "$bad"
