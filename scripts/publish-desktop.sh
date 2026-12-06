#!/usr/bin/env bash
# Publishes a signed desktop release to the downloads directory on the
# Droplet, which Caddy serves as /downloads/ (Phase D6):
#
#   scripts/publish-desktop.sh <release-dir> <user@host | local> [<remote-root>]
#
# <release-dir> is the GitHub release draft's assets (`gh release download
# desktop-vX.Y.Z -D <dir>`) plus SHA256SUMS.txt.minisig, which the maintainer
# made offline with the release key after checking CI's hashes (decision D-3).
# <remote-root> defaults to /srv/darkp2p-downloads. "local" runs the remote
# steps on this machine (on the Droplet itself, or in a test).
#
# In order, stopping at the first failure:
# 1. verify.sh against the keys pinned in desktop/packaging/keys/: every
#    checksum, every updater signature, latest.json, and the release key's
#    signature over SHA256SUMS.txt (and the OpenPGP one, if present);
# 2. one publish at a time (<root>/.publish.lock), and the version must be
#    newer than the live latest.json;
# 3. rsync into <root>/.incoming-v<version>/, check every hash there, then
#    rename it to <root>/v<version>/ (one rename: a partial upload is never
#    a version directory). A run that stopped after the rename can be
#    run again: it checks the version directory and carries on;
# 4. the pinned public keys go to <root>/keys/;
# 5. <root>/index.html, a plain list of this version's files, and, when
#    ONION_HOST is set (the onion service's host name), <root>/latest.onion.json:
#    the manifest with that host's URLs, which Caddy's onion listener serves
#    as /downloads/latest.json;
# 6. last, latest.json is copied beside and renamed over <root>/latest.json,
#    so the updater sees the old manifest or the new one, never half of one.
#    A run that stops between 5 and 6 leaves the onion manifest one version
#    ahead (both name files in place); running it again finishes the switch;
# 7. only the newest two version directories are kept.
#
# Needs bash, node, minisign, sha256sum and base64, and for a remote host ssh
# and rsync (with sha256sum on the host).
# The remote scripts are single-quoted on purpose: they expand on the host.
# shellcheck disable=SC2016
set -euo pipefail

die() { echo "publish-desktop: $*" >&2; exit 1; }

if [ $# -lt 2 ] || [ $# -gt 3 ]; then die "usage: publish-desktop.sh <release-dir> <user@host | local> [<remote-root>]"; fi
dir=$(cd "$1" && pwd) || die "$1 is not a directory"
target=$2
root=${3:-/srv/darkp2p-downloads}
if ! [[ $root =~ ^/[A-Za-z0-9._/-]+$ ]] || [[ $root == *..* ]]; then
  die "remote root $root must be an absolute plain path"
fi
root=${root%/}
if [ "$target" != local ]; then
  [[ $target =~ ^[A-Za-z0-9._-]+@[A-Za-z0-9.-]+$ ]] || die "target $target must be user@host or local"
fi

repo=$(cd "$(dirname "$0")/.." && pwd)
# The pinned keys. PUBLISH_KEYS_DIR points a test at throwaway keys
# (scripts/downloads-smoke.mjs); a real publish never sets it.
keys=${PUBLISH_KEYS_DIR:-$repo/desktop/packaging/keys}
[ -z "${PUBLISH_KEYS_DIR:-}" ] || echo "publish-desktop: NOT the pinned keys: using $keys" >&2
"$repo/desktop/packaging/verify.sh" "$dir" "$keys/updater.pub" "$keys/release.pub"

version=$(node -p 'JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).version' "$dir/latest.json")

# Runs a remote shell script, with arguments, on the target.
remote() {
  local script=$1
  shift
  if [ "$target" = local ]; then
    bash -c "$script" remote "$@"
  else
    # The script goes on standard input, so the remote login shell never
    # parses it; ssh joins the arguments into one command line, and they are
    # plain paths and versions (checked above), quoted anyway.
    printf '%s\n' "$script" | ssh -o BatchMode=yes "$target" "bash -s -- $(printf '%q ' "$@")"
  fi
}

copy_dir() {
  if [ "$target" = local ]; then
    mkdir -p "$2"
    cp -p -- "$1"/* "$2"/
  else
    rsync -a --checksum --delete -e 'ssh -o BatchMode=yes' -- "$1"/ "$target:$2/"
  fi
}

# One publish at a time per root: from the version check to the manifest
# switch. mkdir is atomic; a crashed run leaves the lock for a person to look at.
remote 'mkdir -p "$1" && mkdir "$1/.publish.lock"' "$root" \
  || die "$root/.publish.lock exists: another publish is running, or one crashed (check, then rmdir it)"
work=
cleanup() {
  [ -z "$work" ] || rm -rf -- "$work"
  remote 'rmdir "$1/.publish.lock"' "$root" || echo "publish-desktop: could not remove $root/.publish.lock" >&2
}
trap cleanup EXIT

# 2. Newer than what is live, and not already there.
live=$(remote 'f=$1/latest.json; if [ -f "$f" ]; then cat "$f"; fi' "$root")
live_version=$(printf '%s' "$live" | node -e '
  let s = ""; process.stdin.on("data", (d) => (s += d)).on("end", () => {
    if (!s.trim()) return console.log("");
    const v = JSON.parse(s).version;
    if (!/^\d+\.\d+\.\d+$/.test(v)) process.exit(1);
    console.log(v);
  });') || die "the live latest.json has no readable version"
if [ -n "$live_version" ]; then
  node -e '
    const [a, b] = process.argv.slice(1).map((v) => v.split(".").map(Number));
    const newer = a[0] - b[0] || a[1] - b[1] || a[2] - b[2];
    process.exit(newer > 0 ? 0 : 1);' "$version" "$live_version" \
    || die "$version is not newer than the live $live_version"
  echo "publish-desktop: live is $live_version, publishing $version"
else
  echo "publish-desktop: nothing is live yet, publishing $version"
fi
# 3. Upload into a staging directory, check it there, then rename. A run
# that stopped after the rename resumes here: the version directory must
# then hold exactly this release, checked again.
final=$root/v$version
sums=$(sha256sum < "$dir/SHA256SUMS.txt" | cut -d' ' -f1)
if remote '[ -e "$1" ]' "$final"; then
  remote 'cd "$1" && [ "$(sha256sum < SHA256SUMS.txt | cut -d" " -f1)" = "$2" ] && sha256sum --strict --quiet -c SHA256SUMS.txt && [ -f SHA256SUMS.txt.minisig ]' \
    "$final" "$sums" || die "$final exists and is not this release; look at it before publishing again"
  echo "publish-desktop: $final is already uploaded and intact; resuming"
else
  incoming=$root/.incoming-v$version
  # A leftover from a failed run is started over.
  remote 'rm -rf -- "$1"' "$incoming"
  copy_dir "$dir" "$incoming"
  remote 'cd "$1" && sha256sum --strict --quiet -c SHA256SUMS.txt && [ -f SHA256SUMS.txt.minisig ]' "$incoming" \
    || die "the upload in $incoming does not match SHA256SUMS.txt; nothing was published"
  remote 'mv -T -- "$1" "$2"' "$incoming" "$final"
  echo "publish-desktop: uploaded $final"
fi

# Copies one local file to <root>/<name>, under a dot name first and then
# with one rename (Caddy never serves dot names).
put_file() {
  local src=$1 name=$2 tmp
  tmp=$root/$(dirname "$name")/.$(basename "$name").tmp
  if [ "$target" = local ]; then
    cp -- "$src" "$tmp"
  else
    rsync -a -e 'ssh -o BatchMode=yes' -- "$src" "$target:$tmp"
  fi
  remote 'chmod 644 -- "$1" && mv -f -- "$1" "$2"' "$tmp" "$root/$name"
}

# 4. The public keys, for people verifying by hand.
remote 'mkdir -p "$1/keys"' "$root"
for k in release.pub updater.pub release-gpg.asc; do
  [ -f "$keys/$k" ] || continue
  put_file "$keys/$k" "keys/$k"
done

# 5. The plain list at /downloads/ (what /download links to when JavaScript
# is off), and the onion service's manifest. Both name only files that are
# already in place.
work=$(mktemp -d)
node - "$version" "$dir" "$work" "${ONION_HOST:-}" <<'EOF_NODE'
const fs = require('fs');
const path = require('path');
const [version, dir, work, onion] = process.argv.slice(2);
const names = fs.readFileSync(path.join(dir, 'SHA256SUMS.txt'), 'utf8').split('\n').filter(Boolean)
  .map((l) => l.replace(/^[0-9a-f]{64} [ *]/, ''))
  .filter((n) => !n.endsWith('.sig') && n !== 'latest.json')
  .concat(['SHA256SUMS.txt', 'SHA256SUMS.txt.minisig'])
  .concat(fs.existsSync(path.join(dir, 'SHA256SUMS.txt.asc')) ? ['SHA256SUMS.txt.asc'] : []);
for (const n of names) {
  if (!/^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(n)) throw new Error(`unexpected file name ${n}`);
}
const item = (href, text) => `<li><a href="${href}">${text}</a></li>`;
fs.writeFileSync(path.join(work, 'index.html'), `<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="UTF-8" />
<meta name="viewport" content="width=device-width, initial-scale=1.0" />
<meta name="robots" content="noindex" />
<title>DarkP2P desktop ${version}: files</title>
</head>
<body>
<h1>DarkP2P desktop ${version}</h1>
<p><a href="/download">How to check a download before running it</a></p>
<ul>
${names.map((n) => item(`v${version}/${n}`, n)).join('\n')}
${item('keys/release.pub', 'keys/release.pub')}
</ul>
</body>
</html>
`);
if (onion) {
  if (!/^[a-z2-7]{56}\.onion$/.test(onion)) throw new Error('ONION_HOST is not a v3 onion host name');
  const m = JSON.parse(fs.readFileSync(path.join(dir, 'latest.json'), 'utf8'));
  for (const p of Object.values(m.platforms)) {
    p.url = `http://${onion}/downloads/v${version}/${path.posix.basename(new URL(p.url).pathname)}`;
  }
  fs.writeFileSync(path.join(work, 'latest.onion.json'), JSON.stringify(m, null, 2) + '\n');
}
EOF_NODE
put_file "$work/index.html" index.html
if [ -f "$work/latest.onion.json" ]; then
  put_file "$work/latest.onion.json" latest.onion.json
else
  # Without it, the onion service serves latest.json itself. An onion
  # manifest left from an earlier publish would name the old version.
  remote 'rm -f -- "$1/latest.onion.json"' "$root"
fi

# 6. Switch the manifest last, with one rename.
# Two manifests cannot switch at once: if this step fails, the onion one
# already names $version and the public one the version before. Both name
# files that are in place, and running the script again (latest.json still
# names the older version, so step 2 lets it) finishes the switch.
remote 'cp -- "$1/v$2/latest.json" "$1/.latest.json.tmp" && mv -f -- "$1/.latest.json.tmp" "$1/latest.json"' \
  "$root" "$version" \
  || die "latest.json was not switched; the onion manifest may already name $version. Run this again to finish."
echo "publish-desktop: latest.json now names $version"

# 7. Keep the newest two versions.
remote '
  cd "$1"
  ls -d v[0-9]*.[0-9]*.[0-9]* 2> /dev/null | sort -V -r | tail -n +3 | while read -r old; do
    [ "$old" = "v$2" ] && continue
    rm -rf -- "$old"
    echo "publish-desktop: removed $old"
  done' "$root" "$version"
echo "publish-desktop: done"
