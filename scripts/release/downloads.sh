#!/usr/bin/env bash
# downloads.sh: adds today's download counts to downloads.csv on the
# `stats` branch (.github/workflows/downloads.yml runs it once a day).
#
#   date,build,archive,checksum
#
# The numbers are GitHub's own count of each release file, a total since
# the build was published. Strand reports nothing, and no more than these
# totals is kept (decisions.md, downloads).
#
#   archive    the build's archive: every install and update, by
#              install.sh, by the AUR package or by hand
#   checksum   its .sha256, which install.sh fetches and the AUR package
#              does not
#
# An edge build's rows end when its files go (publish.sh keeps the two
# newest). Run again on the same day, it replaces that day's rows.
#
# Env: GITHUB_REPOSITORY, GH_TOKEN (contents: write). test-downloads.sh
# runs it against a stand-in `gh`.
set -euo pipefail
FILE=repos/$GITHUB_REPOSITORY/contents/downloads.csv
HEADER=date,build,archive,checksum
today=$(date -u +%F)

assets=$(gh api --paginate "repos/$GITHUB_REPOSITORY/releases" \
  --jq '.[].assets[] | [.name, .download_count] | @tsv')
rows=$(awk -F'\t' -v day="$today" '
  match($1, /^strand-.*-x86_64-linux\.tar\.gz/) {
    build = substr($1, 8, RLENGTH - 7 - length("-x86_64-linux.tar.gz"))
    if ($1 ~ /\.tar\.gz$/) archive[build] = $2
    else if ($1 ~ /\.tar\.gz\.sha256$/) checksum[build] = $2
  }
  END { for (b in archive) print day "," b "," archive[b] "," checksum[b] + 0 }
' <<<"$assets" | sort)
[ -n "$rows" ] || { echo "downloads: GitHub lists no release archive" >&2; exit 1; }

# The file and its id, which the write below names: a write made in
# between is refused, not lost.
now=$(gh api "$FILE?ref=stats" --jq '.sha, .content')
sha=${now%%$'\n'*}
before=$(base64 -d <<<"${now#*$'\n'}")
[ "${before%%$'\n'*}" = "$HEADER" ] || { echo "downloads: downloads.csv does not start with $HEADER" >&2; exit 1; }
after=$(grep -v "^$today," <<<"$before"; echo "$rows")
if [ "$after" = "$before" ]; then
  echo "downloads: nothing new for $today"
  exit 0
fi
gh api -X PUT "$FILE" -f branch=stats -f sha="$sha" -f message="Downloads, $today" \
  -f content="$(base64 -w0 <<<"$after")" --silent
echo "$rows"
