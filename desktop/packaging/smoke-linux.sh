#!/usr/bin/env bash
# Install smoke test of a Linux package, run as root in a clean container:
#
#   smoke-linux.sh deb|rpm <package> <version>
#   smoke-linux.sh appimage <AppImage> <version>   (any user, no FUSE needed)
#
# Installs the package with the distribution's own tool (so its dependencies
# must resolve), runs `darkp2p --version` and `darkp2p-app --version`, checks
# the desktop entry, the darkp2p:// handler and the file-manager entries,
# then removes the package and checks that its files went with it.
set -euo pipefail

die() { echo "smoke: $*" >&2; exit 1; }
[ $# -eq 3 ] || die "usage: smoke-linux.sh deb|rpm|appimage <file> <version>"
kind=$1
file=$(cd "$(dirname "$2")" && pwd)/$(basename "$2")
version=$3

expect_version() {
  local got
  got=$("$@") || die "$* failed"
  [ "$got" = "$(basename "$1") $version" ] || die "$* printed '$got', not '$(basename "$1") $version'"
  echo "smoke: $* -> $got"
}

if [ "$kind" = appimage ]; then
  chmod +x "$file"
  # No FUSE in a container or on a CI runner: AppRun runs from a temp copy.
  got=$("$file" --appimage-extract-and-run --version) || die "the AppImage did not run"
  [ "$got" = "darkp2p-app $version" ] || die "the AppImage printed '$got'"
  echo "smoke: AppImage --version -> $got"
  work=$(mktemp -d)
  (cd "$work" && "$file" --appimage-extract > /dev/null)
  expect_version "$work/squashfs-root/usr/bin/darkp2p" --version
  rm -rf "$work"
  echo "smoke: AppImage ok"
  exit 0
fi

files=(
  /usr/bin/darkp2p
  /usr/bin/darkp2p-app
  /usr/share/applications/darkp2p.desktop
  /usr/share/kio/servicemenus/darkp2p-send.desktop
  /usr/share/nautilus-python/extensions/darkp2p_send.py
)

case $kind in
  deb)
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    apt-get install -y -qq --no-install-recommends "$file" > /dev/null
    ;;
  rpm)
    dnf install -y -q --setopt=install_weak_deps=False "$file" > /dev/null
    ;;
  *) die "unknown kind $kind" ;;
esac

for f in "${files[@]}"; do
  [ -e "$f" ] || die "$f is not installed"
done
expect_version /usr/bin/darkp2p --version
expect_version /usr/bin/darkp2p-app --version
grep -qx 'MimeType=x-scheme-handler/darkp2p' /usr/share/applications/darkp2p.desktop \
  || die "the desktop entry does not handle darkp2p:// links"
grep -qx 'Exec=/usr/bin/darkp2p-app --send %F' /usr/share/kio/servicemenus/darkp2p-send.desktop \
  || die "the Dolphin entry does not run darkp2p-app --send"
grep -q '^APP = "/usr/bin/darkp2p-app"$' /usr/share/nautilus-python/extensions/darkp2p_send.py \
  || die "the Nautilus extension does not run /usr/bin/darkp2p-app"

case $kind in
  deb) apt-get remove -y -qq darkp2p > /dev/null ;;
  rpm) dnf remove -y -q darkp2p > /dev/null ;;
esac
for f in "${files[@]}"; do
  [ ! -e "$f" ] || die "$f is still there after removal"
done
echo "smoke: $kind installs, runs and removes cleanly"
