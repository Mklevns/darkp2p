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
# 5. last, latest.json is copied beside and renamed over <root>/latest.json,
#    so the updater sees the old manifest or the new one, never half of one;
# 6. only the newest two version directories are kept.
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
keys=$repo/desktop/packaging/keys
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
trap 'remote '"'"'rmdir "$1/.publish.lock"'"'"' "$root" || echo "publish-desktop: could not remove $root/.publish.lock" >&2' EXIT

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

# 4. The public keys, for people verifying by hand.
remote 'mkdir -p "$1/keys"' "$root"
for k in release.pub updater.pub release-gpg.asc; do
  [ -f "$keys/$k" ] || continue
  if [ "$target" = local ]; then
    cp -- "$keys/$k" "$root/keys/.$k.tmp"
  else
    rsync -a -e 'ssh -o BatchMode=yes' -- "$keys/$k" "$target:$root/keys/.$k.tmp"
  fi
  remote 'mv -f -- "$1/keys/.$2.tmp" "$1/keys/$2"' "$root" "$k"
done

# 5. Switch the manifest last, with one rename.
remote 'cp -- "$1/v$2/latest.json" "$1/.latest.json.tmp" && mv -f -- "$1/.latest.json.tmp" "$1/latest.json"' \
  "$root" "$version"
echo "publish-desktop: latest.json now names $version"

# 6. Keep the newest two versions.
remote '
  cd "$1"
  ls -d v[0-9]*.[0-9]*.[0-9]* 2> /dev/null | sort -V -r | tail -n +3 | while read -r old; do
    [ "$old" = "v$2" ] && continue
    rm -rf -- "$old"
    echo "publish-desktop: removed $old"
  done' "$root" "$version"
echo "publish-desktop: done"
