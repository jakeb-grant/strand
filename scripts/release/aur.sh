#!/usr/bin/env bash
# aur.sh: CI's aur job (.github/workflows/ci.yml) puts a release in the
# AUR as strand-bin, once the release job has published it on GitHub:
#
#   aur.sh prepare DIST OUT   the recipe (packaging/aur/strand-bin) for the
#                             archive in DIST, in OUT: its version and
#                             checksum filled in, then built from the
#                             published release, installed and started in a
#                             fresh Arch container, which writes .SRCINFO
#   aur.sh push OUT           OUT pushed to the AUR, unless strand-bin is at
#                             that version or a newer one there (a tag's job
#                             run again)
#
# Env, for push alone: AUR_SSH_PRIVATE_KEY, a key of the AUR account.
# AUR_URL takes the place of the repository in test-aur.sh.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
RECIPE=$HERE/../../packaging/aur/strand-bin
usage="usage: aur.sh prepare DIST OUT | aur.sh push OUT"
die() {
  echo "aur: $*" >&2
  exit 1
}

prepare() {
  local dist=$1 out=$2 archive version sum
  archive=$(ls "$dist"/strand-*-x86_64-linux.tar.gz)
  version=${archive##*/strand-}
  version=${version%-x86_64-linux.tar.gz}
  # pacman's versions have no `-`, and an edge build is no release.
  [[ $version =~ ^[0-9]+(\.[0-9]+)*$ ]] || die "$version is not a release's version"
  sum=$(sha256sum "$archive" | cut -d' ' -f1)
  mkdir -p "$out"
  out=$(cd "$out" && pwd)
  cp "$RECIPE/PKGBUILD" "$RECIPE/strand.pam" "$out/"
  sed -i -e "s/^pkgver=.*/pkgver=$version/" -e "s/^pkgrel=.*/pkgrel=1/" \
    -e "s/^sha256sums=('[0-9a-f]*'/sha256sums=('$sum'/" "$out/PKGBUILD"
  if ! grep -qx "pkgver=$version" "$out/PKGBUILD" || ! grep -q "^sha256sums=('$sum'" "$out/PKGBUILD"; then
    die "the recipe has no pkgver or sha256sums line to fill in"
  fi
  # makepkg refuses to run as root. Only .SRCINFO goes to stdout.
  # shellcheck disable=SC2016
  docker run --rm -v "$out:/recipe:ro" archlinux:latest bash -c '
    set -e
    {
      pacman -Syu --noconfirm --needed base-devel
      useradd -m b
      echo "b ALL=(ALL) NOPASSWD: ALL" >/etc/sudoers.d/b
      cp -r /recipe /home/b/w
      chown -R b /home/b/w
      su b -c "cd ~/w && makepkg --noconfirm -si"
      got=$(su b -c "strand --version")
      echo "$got"
      [[ $got == "strand $1 ("* ]]
      test -x /usr/lib/strand/strand-auth
    } >&2
    su b -c "cd ~/w && makepkg --printsrcinfo"
  ' bash "$version" >"$out/.SRCINFO.new" || die "strand-bin $version does not build and run on Arch"
  grep -q "pkgver = $version\$" "$out/.SRCINFO.new" || die "makepkg wrote no .SRCINFO"
  mv "$out/.SRCINFO.new" "$out/.SRCINFO"
  echo "aur: strand-bin $version builds, installs and starts"
}

push() {
  local out=$1 version now
  version=$(sed -n 's/^pkgver=//p' "$out/PKGBUILD")
  [ -s "$out/.SRCINFO" ] || die "$out has no .SRCINFO: run prepare first"
  [ -n "${AUR_SSH_PRIVATE_KEY:-}" ] || die "AUR_SSH_PRIVATE_KEY is not set"
  work=$(mktemp -d)
  trap 'rm -rf "$work"' EXIT
  (umask 077 && printf '%s\n' "$AUR_SSH_PRIVATE_KEY" >"$work/key")
  # The Ed25519 key whose fingerprint https://aur.archlinux.org shows
  # (SHA256:RFzBCUItH9LZS0cKB5UE6ceAYhBD5C8GeOBip8Z11+4).
  echo "aur.archlinux.org ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEuBKrPzbawxA/k2g6NcyV5jmqwJ2s+zpgZGZ7tpLIcN" >"$work/known"
  export GIT_SSH_COMMAND="ssh -i $work/key -o IdentitiesOnly=yes -o BatchMode=yes -o UserKnownHostsFile=$work/known -o StrictHostKeyChecking=yes"
  git -c init.defaultBranch=master clone -q "${AUR_URL:-ssh://aur@aur.archlinux.org/strand-bin.git}" "$work/aur"
  now=$(sed -n 's/^pkgver=//p' "$work/aur/PKGBUILD" 2>/dev/null || true)
  if [ -n "$now" ] && [ "$(printf '%s\n' "$now" "$version" | sort -V | tail -1)" = "$now" ]; then
    echo "::notice::strand-bin is at $now in the AUR: $version is not pushed"
    return
  fi
  cp "$out/PKGBUILD" "$out/strand.pam" "$out/.SRCINFO" "$work/aur/"
  git -C "$work/aur" add PKGBUILD strand.pam .SRCINFO
  git -C "$work/aur" -c user.name='github-actions[bot]' \
    -c user.email='github-actions[bot]@users.noreply.github.com' commit -q -m "strand-bin $version"
  git -C "$work/aur" push -q origin HEAD:master
  echo "aur: strand-bin is $version"
}

case "${1:-} $#" in
"prepare 3") prepare "$2" "$3" ;;
"push 2") push "$2" ;;
*) die "$usage" ;;
esac
