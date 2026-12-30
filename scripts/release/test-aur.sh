#!/usr/bin/env bash
# test-aur.sh: aur.sh against a stand-in `docker` and a repository in a
# directory in place of the AUR's: the recipe filled in for a release and
# for nothing else, nothing left to push when it does not build, a newer
# version pushed, the same or an older one not, and the key not printed or
# left behind.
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
mkdir -p "$W/bin" "$W/tmp"
# The stand-in: prints the .SRCINFO of the version it is given, or fails.
cat >"$W/bin/docker" <<'EOF_DOCKER'
#!/usr/bin/env bash
[ -z "${STUB_FAIL:-}" ] || exit 1
printf 'pkgbase = strand-bin\n\tpkgver = %s\n' "${@: -1}"
EOF_DOCKER
chmod +x "$W/bin/docker"
export PATH=$W/bin:$PATH TMPDIR=$W/tmp AUR_URL=$W/aur.git
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
git init -q --bare -b master "$AUR_URL"

# prepare VERSION: the recipe for VERSION's archive, in $W/out.
prepare() {
  rm -rf "$W/dist" "$W/out" && mkdir "$W/dist"
  echo "$1" >"$W/dist/strand-$1-x86_64-linux.tar.gz"
  "$HERE/aur.sh" prepare "$W/dist" "$W/out" >"$W/log" 2>&1
}
push() { AUR_SSH_PRIVATE_KEY=sekrit "$HERE/aur.sh" push "$W/out" >"$W/log" 2>&1; }
refused() { ! "$@"; }
at() { git -C "$AUR_URL" show "master:$1" 2>/dev/null; }
commits() { git -C "$AUR_URL" rev-list --count master; }

check "a release's recipe" prepare 9.1.0
sum=$(sha256sum "$W/dist/strand-9.1.0-x86_64-linux.tar.gz" | cut -d' ' -f1)
check "  has its version" grep -qx "pkgver=9.1.0" "$W/out/PKGBUILD"
check "  and its first build" grep -qx "pkgrel=1" "$W/out/PKGBUILD"
check "  and its archive's checksum" grep -q "^sha256sums=('$sum'\$" "$W/out/PKGBUILD"
check "  and the PAM file's own" grep -q "'$(sha256sum "$HERE/../../packaging/aur/strand-bin/strand.pam" | cut -d' ' -f1)')" "$W/out/PKGBUILD"
check "  and is a shell script still" bash -n "$W/out/PKGBUILD"
check "no key: refused" refused env -u AUR_SSH_PRIVATE_KEY "$HERE/aur.sh" push "$W/out" 2>/dev/null
check "the first push" push
check "  is the recipe" diff <(at PKGBUILD) "$W/out/PKGBUILD"
check "  with its .SRCINFO and PAM file" test "$(git -C "$AUR_URL" ls-tree --name-only master | sort | tr '\n' ' ')" = ".SRCINFO PKGBUILD strand.pam "
check "  the key is not printed" refused grep -q sekrit "$W/log"
check "  nor left behind" test -z "$(ls -A "$W/tmp")"
check "the same version again: no failure" push
check "  and nothing pushed" test "$(commits)" = 1
prepare 9.0.9
check "an older version: no failure" push
check "  and nothing pushed" test "$(at PKGBUILD | grep ^pkgver=)" = pkgver=9.1.0
check "  says why" grep -q "strand-bin is at 9.1.0 in the AUR: 9.0.9 is not pushed" "$W/log"
prepare 9.10.0
check "a newer version, 9.10 after 9.1" push
check "  is pushed" test "$(at PKGBUILD | grep ^pkgver=) $(commits)" = "pkgver=9.10.0 2"
check "a pre-release: refused" refused prepare 9.11.0-rc.1
check "an edge build: refused" refused prepare edge-aaaaaaaaaaaa
STUB_FAIL=1 check "a recipe that does not build: refused" refused prepare 9.12.0
check "  and nothing to push" refused push
check "  so the AUR stays" test "$(commits)" = 2

[ $bad = 0 ] && echo "test-aur: all passed"
exit $bad
