#!/usr/bin/env bash
# Rewrites a .deb so that the same files always give the same bytes:
#
#   desktop/packaging/normalize-deb.sh <in.deb> <out.deb>
#
# Tauri's bundler stores each file's own mtime, so two builds of the same
# commit differ only in times. dpkg-deb rebuilds the package with every time
# clamped to SOURCE_DATE_EPOCH (the commit's time), names sorted, root as
# owner and gzip without a time stamp. The files, modes and control data are
# unchanged. Phase D5's reproducibility check compares two such builds.
set -euo pipefail

die() { echo "normalize-deb: $*" >&2; exit 1; }
[ $# -eq 2 ] || die "usage: normalize-deb.sh <in.deb> <out.deb>"
[ -n "${SOURCE_DATE_EPOCH:-}" ] || die "SOURCE_DATE_EPOCH is not set"
command -v dpkg-deb > /dev/null || die "dpkg-deb is not installed"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
dpkg-deb -R "$1" "$tmp/root"
# dpkg-deb clamps mtimes to SOURCE_DATE_EPOCH; set them all anyway, so
# nothing depends on the clamp.
find "$tmp/root" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +
dpkg-deb --root-owner-group -Zgzip -z9 --build "$tmp/root" "$tmp/out.deb" > /dev/null
mv -f "$tmp/out.deb" "$2"
