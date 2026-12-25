#!/usr/bin/env bash
# Tests what a branch changed: the workspace crates with a changed file
# since the merge base with BASE (default main), committed or not, and
# with --deep every crate that depends on them. The inner loop's check
# before a commit (CLAUDE.md); the whole suite stays `run.sh ci`, once
# per branch. Run through scripts/container/run.sh affected [--deep]
# [--list] [BASE] [-- TEST ARGS...].
#
# A change to the root Cargo.toml, Cargo.lock or .cargo/ tests every
# crate. A change under docs/ adds the crates whose tests read the docs
# (strand-dev's reference, strand-compiler's spec and design snippets,
# strand's guide and architecture checks, strand-site's whole-site
# build), and so does a change to the site's own sources (site/,
# eval/scenarios/docs/). A change under examples/ adds strand-dev, whose
# gallery test checks those shells. Other files outside crates/
# (scripts, .github) test nothing here; ci covers them.
#
# site/claims.toml quotes lines of crates and scripts, so rewording one can
# fail the site's build. A changed file a `source` of the ledger names adds
# the pseudo-target `strand-site:build`: strand-site's build test alone,
# unless strand-site is picked already.
#
# The animation evaluation sandbox (eval/, its own workspace) is the
# pseudo-target `eval`: a change under eval/ or scripts/eval/, or to the
# root Cargo.toml or Cargo.lock (its lock and profiles are checked
# against them), runs scripts/eval/ci.sh (every step: its fmt and
# clippy, lock and isolation, its tests, the scenario gate, the effect
# matrix against its references) before the crates' tests. A product change does not pull it in. A change to
# strand-render's code builds strand-render with its `eval-hooks`
# feature as well (`cargo check`: the sandbox's hooks are compiled by
# nothing else in the root workspace) and prints the command that runs
# the sandbox's scenarios on it.
#
# --list prints the crates and runs nothing. The crates' tests run through
# cargo-nextest's default profile (no retries, .config/nextest.toml), with
# the fuzzer and the 100 reloads skipped as in ci's workspace step, then
# their doc-tests. Test args after `--` go to the test binaries instead,
# through `cargo test`, the fuzzer and the reloads included unless they
# say otherwise. A crate without a test passes (`--no-tests warn`): a branch
# changing only that crate has its doc-tests to run, and nothing is wrong.

set -euo pipefail
cd "$(dirname "$0")/../.."

deep=0 list=0 base=main
while [ "$#" -gt 0 ]; do
  case "$1" in
    --deep) deep=1 ;;
    --list) list=1 ;;
    --) shift; break ;;
    -*) echo "affected.sh: unknown option $1" >&2; exit 2 ;;
    *) base=$1 ;;
  esac
  shift
done
test_args=("$@")

# AFFECTED_FILES (one path a line) stands in for the diff: the tests'.
if [ -n "${AFFECTED_FILES+set}" ]; then
  mb=$base
  changed=$AFFECTED_FILES
else
  mb=$(git merge-base HEAD "$base")
  changed=$( { git diff --name-only "$mb"; git ls-files --others --exclude-standard; } | sort -u)
fi
if [ -z "$changed" ]; then
  echo "affected: nothing changed since $base ($mb)"
  exit 0
fi

meta=$(cargo metadata --format-version 1 --offline 2>/dev/null || cargo metadata --format-version 1)
root=$(pwd)
# "dir name" for every workspace member, dir relative to the root.
members=$(jq -r --arg root "$root/" '
  . as $m | $m.workspace_members[] as $id
  | $m.packages[] | select(.id == $id)
  | "\(.manifest_path | ltrimstr($root) | rtrimstr("/Cargo.toml")) \(.name)"' <<<"$meta")

declare -A pick=()
all=0 eval=0 anim=0
while IFS= read -r f; do
  case "$f" in
    eval/* | scripts/eval/*) eval=1 ;;
    crates/strand-render/src/* | crates/strand-render/Cargo.toml) anim=1 ;;
  esac
  case "$f" in
    Cargo.toml | Cargo.lock) all=1 eval=1 ;;
    .cargo/*) all=1 ;;
    examples/*) pick[strand-dev]=1 ;;
    docs/*) pick[strand-dev]=1; pick[strand-compiler]=1; pick[strand]=1; pick[strand-site]=1 ;;
    site/* | eval/scenarios/docs/*) pick[strand-site]=1 ;;
    crates/*)
      while read -r dir name; do
        case "$f" in "$dir"/*) pick[$name]=1 ;; esac
      done <<<"$members"
      ;;
  esac
done <<<"$changed"

if [ "$all" = 1 ]; then
  while read -r _ name; do pick[$name]=1; done <<<"$members"
elif [ "$deep" = 1 ] && [ "${#pick[@]}" -gt 0 ]; then
  # Reverse dependents, to a fixed point, over the resolved graph.
  while :; do
    seeds=$(printf '%s\n' "${!pick[@]}" | jq -R . | jq -s .)
    more=$(jq -r --argjson seeds "$seeds" '
      . as $m
      | ($m.packages | map({key: .id, value: .name}) | from_entries) as $names
      | $m.resolve.nodes[]
      | select(.id as $id | $m.workspace_members | index($id))
      | select([.deps[].pkg | $names[.]] | any(. as $d | $seeds | index($d)))
      | $names[.id]' <<<"$meta" | sort -u)
    grew=0
    for name in $more; do
      [ -n "${pick[$name]:-}" ] || { pick[$name]=1; grew=1; }
    done
    [ "$grew" = 1 ] || break
  done
fi

# The changed files the ledger's sources name: each source is a quote, the
# path, then ` "snippet"`, `#heading` or the closing quote. A snippet can look
# like a source, which costs one needless run. AFFECTED_LEDGER stands in for
# the file: the tests'.
ledger=${AFFECTED_LEDGER:-site/claims.toml}
sitebuild=0
if [ -z "${pick[strand-site]:-}" ] && [ -f "$ledger" ]; then
  cited=$(awk '/^source *=/,/]$/' "$ledger" |
    { grep -oE "[\"'][A-Za-z0-9_./+@-]+( \"|#|[\"'])" || true; } |
    sed -E "s/^[\"']//; s/( \"|#|[\"'])\$//" | sort -u)
  quoted=$(comm -12 <(sort -u <<<"$changed") <(cat <<<"$cited"))
  if [ -n "$quoted" ]; then
    sitebuild=1
    echo "affected: $ledger quotes $(echo $quoted): strand-site's build test runs"
  fi
fi

[ "$anim" = 1 ] && [ "$eval" = 0 ] &&
  echo "affected: strand-render changed: its eval-hooks build is checked; \`scripts/container/run.sh eval check eval/scenarios/curated eval/scenarios/regressions\` runs the sandbox's scenarios on it"
if [ "${#pick[@]}" -eq 0 ] && [ "$eval" = 0 ] && [ "$sitebuild" = 0 ]; then
  echo "affected: no crate changed since $base ($mb); ci covers the rest"
  exit 0
fi

crates=$(printf '%s\n' "${!pick[@]}" | sed '/^$/d' | sort)
targets=$crates
[ "$sitebuild" = 1 ] && targets=$(printf 'strand-site:build\n%s\n' "$targets" | sed '/^$/d')
[ "$eval" = 1 ] && targets=$(printf 'eval\n%s\n' "$targets" | sed '/^$/d')
echo "affected since $base ($(git rev-parse --short "$mb" 2>/dev/null || echo "$mb")): $(echo $targets)"
[ "$list" = 1 ] && exit 0
if [ "$eval" = 1 ]; then
  bash scripts/eval/ci.sh
elif [ "$anim" = 1 ]; then
  cargo check -p strand-render --features eval-hooks
fi
[ "$sitebuild" = 0 ] || cargo test -p strand-site --test build
[ -n "$crates" ] || exit 0
args=()
for c in $crates; do args+=(-p "$c"); done
if [ "${#test_args[@]}" -gt 0 ]; then
  exec cargo test "${args[@]}" -- "${test_args[@]}"
fi
cargo nextest run "${args[@]}" --no-tests warn \
  -E 'not (test(random_edits_through_five_save_styles) or test(a_hundred_reloads_reconnect_and_restart_nothing))'
exec cargo test --doc "${args[@]}"
