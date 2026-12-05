#!/usr/bin/env bash
# Builds the desktop installers of one OS and gives them their fixed names:
#
#   desktop/packaging/build.sh linux|windows <version> <out-dir> [<bundles>]
#
# linux: AppImage, .deb and .rpm; windows: NSIS and MSI (<bundles>, a Tauri
# --bundles list, narrows it, as the reproducibility check does with "deb").
# The CLI is built first and goes into every package as darkp2p
# (tauri.release.json). The .deb is rewritten with normalize-deb.sh.
#
# Needs the pinned toolchain, the Tauri CLI (`cargo tauri`) and, on Linux,
# the app's system libraries. SOURCE_DATE_EPOCH must be set (the commit's
# time). Builds are --locked.
set -euo pipefail

die() { echo "build: $*" >&2; exit 1; }
if [ $# -lt 3 ] || [ $# -gt 4 ]; then die "usage: build.sh linux|windows <version> <out-dir> [<bundles>]"; fi
os=$1
version=$2
out=$3
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "version $version is not X.Y.Z"
[ -n "${SOURCE_DATE_EPOCH:-}" ] || die "SOURCE_DATE_EPOCH is not set"

here=$(cd "$(dirname "$0")" && pwd)
desktop=$(cd "$here/.." && pwd)
mkdir -p "$out"
out=$(cd "$out" && pwd)

case $os in
  linux)
    triple=x86_64-unknown-linux-gnu
    exe=
    bundles=${4:-appimage,deb,rpm}
    ;;
  windows)
    triple=x86_64-pc-windows-msvc
    exe=.exe
    bundles=${4:-nsis,msi}
    ;;
  *) die "unknown OS $os" ;;
esac

cd "$desktop"
cargo_version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml)
[ "$cargo_version" = "$version" ] || die "desktop/Cargo.toml says $cargo_version, not $version"

# The CLI, as the sidecar Tauri expects: binaries/darkp2p-<triple>.
cargo build --release --locked -p cli
mkdir -p app/binaries
cp "target/release/darkp2p$exe" "app/binaries/darkp2p-$triple$exe"

# The app and its bundles; --ci answers no prompt.
rm -rf target/release/bundle
(cd app && cargo tauri build --ci --bundles "$bundles" --config ../packaging/tauri.release.json -- --locked)

# Exactly one of each, under its fixed name.
one() {
  local found=()
  mapfile -t found < <(compgen -G "$1" || true)
  [ ${#found[@]} -eq 1 ] || die "expected one $1, found ${#found[@]}"
  printf '%s' "${found[0]}"
}
b=target/release/bundle
for kind in ${bundles//,/ }; do
  case $kind in
    appimage) cp "$(one "$b/appimage/*.AppImage")" "$out/darkp2p-$version-linux-x86_64.AppImage" ;;
    deb) "$here/normalize-deb.sh" "$(one "$b/deb/*.deb")" "$out/darkp2p-$version-linux-amd64.deb" ;;
    rpm) cp "$(one "$b/rpm/*.rpm")" "$out/darkp2p-$version-linux-x86_64.rpm" ;;
    nsis) cp "$(one "$b/nsis/*-setup.exe")" "$out/darkp2p-$version-windows-x64-setup.exe" ;;
    msi) cp "$(one "$b/msi/*.msi")" "$out/darkp2p-$version-windows-x64.msi" ;;
    *) die "unknown bundle $kind" ;;
  esac
done
(cd "$out" && sha256sum -- *)
