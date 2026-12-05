#!/usr/bin/env bash
# Checks a desktop release directory before anything trusts it:
#
#   desktop/packaging/verify.sh <dir> <updater.pub> [<release.pub>]
#
# * SHA256SUMS.txt lists every file in <dir> except SHA256SUMS.txt and its
#   signatures, and every hash matches.
# * Every installer is there under its fixed name, with an updater .sig that
#   verifies against <updater.pub> (minisign format).
# * latest.json names this version, and each platform's URL and signature
#   are exactly that installer and its .sig.
# * With <release.pub>: SHA256SUMS.txt.minisig verifies against it, and an
#   OpenPGP SHA256SUMS.txt.asc, if present, verifies against
#   <dir of release.pub>/release-gpg.asc.
#
# Used by the release workflow (desktop-release.yml) and by
# scripts/publish-desktop.sh. Needs bash, sha256sum, base64, minisign and node.
set -euo pipefail

die() { echo "verify: $*" >&2; exit 1; }

if [ $# -lt 2 ] || [ $# -gt 3 ]; then die "usage: verify.sh <dir> <updater.pub> [<release.pub>]"; fi
dir=$1
updater_pub=$2
release_pub=${3:-}
[ -d "$dir" ] || die "$dir is not a directory"
[ -f "$updater_pub" ] || die "no updater public key at $updater_pub"
if [ -n "$release_pub" ]; then
  [ -f "$release_pub" ] || die "no release public key at $release_pub"
fi
for tool in sha256sum base64 minisign node; do
  command -v "$tool" > /dev/null || die "$tool is not installed"
done

here=$(cd "$(dirname "$0")" && pwd)
updater_pub=$(cd "$(dirname "$updater_pub")" && pwd)/$(basename "$updater_pub")
[ -z "$release_pub" ] || release_pub=$(cd "$(dirname "$release_pub")" && pwd)/$(basename "$release_pub")
cd "$dir"

[ -f latest.json ] || die "no latest.json"
version=$(node -e '
  const m = JSON.parse(require("fs").readFileSync("latest.json", "utf8"));
  if (typeof m.version !== "string") process.exit(1);
  console.log(m.version);
') || die "latest.json has no version"
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "latest.json version $version is not X.Y.Z"

# shellcheck source-path=SCRIPTDIR source=names.sh
. "$here/names.sh"
mapfile -t installers < <(installer_names "$version")

# 1. The checksum file covers the whole directory, nothing more or less.
[ -f SHA256SUMS.txt ] || die "no SHA256SUMS.txt"
listed=$(awk '{ n = $2; sub(/^\*/, "", n); print n }' SHA256SUMS.txt | LC_ALL=C sort)
present=$(find . -maxdepth 1 -type f ! -name 'SHA256SUMS.txt' ! -name 'SHA256SUMS.txt.minisig' \
  ! -name 'SHA256SUMS.txt.asc' -printf '%f\n' | LC_ALL=C sort)
if [ "$listed" != "$present" ]; then
  diff <(echo "$listed") <(echo "$present") >&2 || true
  die "SHA256SUMS.txt does not list exactly the files in $dir (< listed, > present)"
fi
if find . -mindepth 1 -maxdepth 1 ! -type f | grep -q .; then
  die "$dir holds something other than plain files"
fi
sha256sum --strict --quiet -c SHA256SUMS.txt || die "a checksum does not match"
echo "verify: $(wc -l < SHA256SUMS.txt) checksums match"

# 2. Every installer, and its updater signature (Tauri's .sig is a
# base64-wrapped minisign signature).
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
for f in "${installers[@]}"; do
  [ -f "$f" ] || die "missing $f"
  [ -f "$f.sig" ] || die "missing $f.sig"
  base64 -d < "$f.sig" > "$tmp/sig" 2> /dev/null || die "$f.sig is not base64"
  minisign -Vq -m "$f" -x "$tmp/sig" -p "$updater_pub" > /dev/null || die "$f.sig does not verify against the updater key"
done
echo "verify: ${#installers[@]} updater signatures verify"

# 3. latest.json points at exactly these files and signatures.
node - "$version" "${installers[@]}" <<'EOF' || die "latest.json does not match the files"
const fs = require('fs');
const [version, ...files] = process.argv.slice(2);
const m = JSON.parse(fs.readFileSync('latest.json', 'utf8'));
const want = {
  'windows-x86_64': files[0], 'windows-x86_64-nsis': files[0], 'windows-x86_64-msi': files[1],
  'linux-x86_64': files[2], 'linux-x86_64-appimage': files[2],
  'linux-x86_64-deb': files[3], 'linux-x86_64-rpm': files[4],
};
const got = Object.keys(m.platforms || {}).sort();
if (JSON.stringify(got) !== JSON.stringify(Object.keys(want).sort())) {
  console.error(`platforms: ${got.join(', ')}`);
  process.exit(1);
}
for (const [platform, file] of Object.entries(want)) {
  const p = m.platforms[platform];
  const url = new URL(p.url);
  if (url.protocol !== 'https:' || !url.pathname.endsWith(`/v${version}/${file}`)) {
    console.error(`${platform}: url ${p.url} is not .../v${version}/${file}`);
    process.exit(1);
  }
  if (p.signature !== fs.readFileSync(`${file}.sig`, 'utf8').trim()) {
    console.error(`${platform}: signature is not ${file}.sig`);
    process.exit(1);
  }
}
EOF
echo "verify: latest.json names $version and its signatures"

# 4. The maintainer's offline signatures over the checksum file.
if [ -n "$release_pub" ]; then
  [ -f SHA256SUMS.txt.minisig ] || die "no SHA256SUMS.txt.minisig (sign SHA256SUMS.txt with the release key first)"
  minisign -Vq -m SHA256SUMS.txt -x SHA256SUMS.txt.minisig -p "$release_pub" > /dev/null \
    || die "SHA256SUMS.txt.minisig does not verify against the release key"
  echo "verify: SHA256SUMS.txt is signed by the release key"
  if [ -f SHA256SUMS.txt.asc ]; then
    gpg_key=$(dirname "$release_pub")/release-gpg.asc
    [ -f "$gpg_key" ] || die "SHA256SUMS.txt.asc is present but there is no pinned $gpg_key"
    command -v gpgv > /dev/null || die "gpgv is not installed"
    command -v gpg > /dev/null || die "gpg is not installed"
    gpg --batch --quiet --dearmor < "$gpg_key" > "$tmp/release.gpg"
    gpgv --quiet --keyring "$tmp/release.gpg" SHA256SUMS.txt.asc SHA256SUMS.txt 2> /dev/null \
      || die "SHA256SUMS.txt.asc does not verify against $gpg_key"
    echo "verify: SHA256SUMS.txt.asc verifies against the pinned OpenPGP key"
  fi
fi
echo "verify: $dir is darkp2p desktop $version"
