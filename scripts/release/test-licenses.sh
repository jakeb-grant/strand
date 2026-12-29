#!/usr/bin/env bash
# test-licenses.sh: licenses.py on cargo-about output made up here: one text
# written once for all its crates, a template's "<copyright holders>" filled
# in from the crate's own license file or from NOTICES, and a crate with
# neither named and refused.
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

T='MIT License\n\nCopyright (c) <year> <copyright holders>\n\nPermission is hereby granted'
json() { # OUT CRATE...: the crates under the template, serde under its own
  local out=$1 used="" c
  shift
  for c in "$@"; do
    used+="${used:+,}{\"crate\":{\"name\":\"$c\",\"version\":\"1.0.0\",\"repository\":null,\"manifest_path\":\"$W/$c/Cargo.toml\"}}"
  done
  cat >"$out" <<EOF
{"licenses":[
 {"id":"MIT","name":"MIT License","text":"$T","used_by":[$used]},
 {"id":"MIT","name":"MIT License","text":"Copyright (c) 2014 Serde","used_by":[{"crate":{"name":"serde","version":"1.0.0","repository":"https://example.org"}}]}
]}
EOF
}
mkdir -p "$W/libm"
printf 'Copyright (c) 2018 Jorge Aparicio\n\nIts own words.\n' >"$W/libm/LICENSE.txt"

json "$W/a.json" taffy cookie-factory libm
json "$W/b.json" taffy
check "crates with a known notice pass" python3 -I "$HERE/licenses.py" "$W/out" "$W/a.json" "$W/b.json"
check "no template is left" bash -c '! grep -q "<copyright holders>\|<year>" "$1"' _ "$W/out"
check "taffy's notice is there, both lines" grep -qzF $'Copyright (c) 2018 Visly Inc.\nCopyright (c) 2026 Taffy Authors\n\nPermission' "$W/out"
check "cookie-factory's too" grep -q "2017-2023 Geoffroy Couprie" "$W/out"
check "a crate's own file wins" grep -q "Its own words" "$W/out"
check "a text from two programs is written once" test "$(grep -c "Visly" "$W/out")" = 1
check "a complete text stays as it is" grep -q "2014 Serde" "$W/out"

json "$W/c.json" taffy newcomer
if python3 -I "$HERE/licenses.py" "$W/out2" "$W/c.json" 2>"$W/err"; then check "a crate with no notice is refused" false; else
  check "a crate with no notice is refused" test ! -e "$W/out2"
fi
check "and named" grep -q "newcomer 1.0.0" "$W/err"
check "and only that one" bash -c '! grep -q taffy "$1"' _ "$W/err"
exit "$bad"
