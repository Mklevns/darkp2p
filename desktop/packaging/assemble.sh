#!/usr/bin/env bash
# Turns the five installers of a desktop build into a release directory:
#
#   desktop/packaging/assemble.sh <dir> <version> <updater.pub>
#
# <dir> holds the installers under their fixed names (names.sh). This adds:
# * an updater signature <installer>.sig for each, made with the updater key
#   in TAURI_SIGNING_PRIVATE_KEY (and TAURI_SIGNING_PRIVATE_KEY_PASSWORD),
#   through `cargo tauri signer sign`;
# * latest.json, the updater manifest, with URLs under
#   ${DOWNLOADS_BASE:-https://darkp2p.com/downloads}/v<version>/;
# * darkp2p-<version>-PKGBUILD, the AUR template with the .deb's hash;
# * SHA256SUMS.txt over all of it.
# Then it runs verify.sh against <updater.pub>. The release key never comes
# here: the maintainer signs SHA256SUMS.txt offline (decision D-3).
#
# SOURCE_DATE_EPOCH, when set, is latest.json's pub_date, so the same build
# gives the same manifest.
set -euo pipefail

die() { echo "assemble: $*" >&2; exit 1; }

[ $# -eq 3 ] || die "usage: assemble.sh <dir> <version> <updater.pub>"
dir=$1
version=$2
updater_pub=$3
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "version $version is not X.Y.Z"
[ -d "$dir" ] || die "$dir is not a directory"
[ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ] || die "TAURI_SIGNING_PRIVATE_KEY is not set"
base=${DOWNLOADS_BASE:-https://darkp2p.com/downloads}
[[ $base =~ ^https://[A-Za-z0-9.-]+(:[0-9]+)?(/[A-Za-z0-9._/-]*)?$ ]] || die "DOWNLOADS_BASE $base is not a plain https URL"
base=${base%/}

here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source-path=SCRIPTDIR source=names.sh
. "$here/names.sh"
mapfile -t installers < <(installer_names "$version")

cd "$dir"
for f in "${installers[@]}"; do
  [ -f "$f" ] || die "missing $f"
done
extra=$(find . -mindepth 1 -maxdepth 1 -printf '%f\n' | grep -vxF -f <(printf '%s\n' "${installers[@]}") || true)
[ -z "$extra" ] || die "unexpected files in $dir: $extra"

# Updater signatures.
for f in "${installers[@]}"; do
  # The version goes into the trusted comment, which the signature covers.
  cargo tauri signer sign --app-version "$version" "$f" > /dev/null
  [ -s "$f.sig" ] || die "no signature was written for $f"
done

# The updater manifest.
pub_date=$(date -u -d "@${SOURCE_DATE_EPOCH:-$(date +%s)}" +%Y-%m-%dT%H:%M:%SZ)
node - "$version" "$base" "$pub_date" "${installers[@]}" > latest.json <<'EOF'
const fs = require('fs');
const [version, base, pubDate, nsis, msi, appimage, deb, rpm] = process.argv.slice(2);
const entry = (f) => ({
  signature: fs.readFileSync(`${f}.sig`, 'utf8').trim(),
  url: `${base}/v${version}/${f}`,
});
// The plain "<os>-<arch>" keys are what an updater without an installer
// preference takes: the NSIS installer and the AppImage.
const platforms = {
  'linux-x86_64': entry(appimage),
  'linux-x86_64-appimage': entry(appimage),
  'linux-x86_64-deb': entry(deb),
  'linux-x86_64-rpm': entry(rpm),
  'windows-x86_64': entry(nsis),
  'windows-x86_64-msi': entry(msi),
  'windows-x86_64-nsis': entry(nsis),
};
process.stdout.write(JSON.stringify({
  version,
  notes: `darkp2p desktop ${version}. Verify downloads as https://darkp2p.com/download explains.`,
  pub_date: pubDate,
  platforms,
}, null, 2) + '\n');
EOF

# The AUR template.
deb_sha=$(sha256sum "${installers[3]}" | cut -d' ' -f1)
sed -e "s/@VERSION@/$version/g" -e "s/@DEB_SHA256@/$deb_sha/g" \
  "$here/aur/PKGBUILD.in" > "darkp2p-$version-PKGBUILD"
! grep -q '@[A-Z0-9_]*@' "darkp2p-$version-PKGBUILD" || die "PKGBUILD has an unfilled placeholder"

# Checksums of everything, in a fixed order.
find . -maxdepth 1 -type f ! -name 'SHA256SUMS.txt' -printf '%f\n' | LC_ALL=C sort \
  | xargs -d '\n' sha256sum > SHA256SUMS.txt

cd - > /dev/null
"$here/verify.sh" "$dir" "$updater_pub"
