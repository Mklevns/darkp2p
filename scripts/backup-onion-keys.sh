#!/usr/bin/env bash
# Back up or restore the onion service keys in the tor_data volume.
#
#   scripts/backup-onion-keys.sh backup  [FILE]   # default: onion-keys-<date>.tar
#   scripts/backup-onion-keys.sh restore FILE
#
# The archive holds hostname, hs_ed25519_public_key and hs_ed25519_secret_key.
# Whoever has hs_ed25519_secret_key can run the .onion address: the file is
# written with mode 0600; keep it offline or encrypted, never in the repository.
#
# Run from anywhere on the server; the script uses the repository's
# docker-compose.yml and .env. restore stops tor, swaps the keys in (the
# replaced ones are kept as hidden_service.prev in the volume) and starts tor
# again, whether or not the swap succeeded.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)

# The repository's compose project and .env, from whatever directory this runs in.
compose() {
  docker compose --project-directory "$ROOT" -f "$ROOT/docker-compose.yml" "$@"
}

BASE=/var/lib/tor
DIR=$BASE/hidden_service
FILES=(hostname hs_ed25519_public_key hs_ed25519_secret_key)

usage() {
  sed -n '2,6p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 2
}

# One backup or restore at a time on this machine.
lock() {
  command -v flock >/dev/null || return 0
  exec 9>"${TMPDIR:-/tmp}/darkp2p-onion-keys.lock"
  flock -n 9 || { echo "another backup or restore is running" >&2; exit 1; }
}

backup() {
  local out=${1:-onion-keys-$(date -u +%Y%m%d-%H%M%S).tar}
  if [ -e "$out" ]; then
    echo "refusing to overwrite $out" >&2
    exit 1
  fi
  umask 077
  # Global, not local: the EXIT trap runs after this function has returned.
  TMP_ARCHIVE=$(mktemp "$out.XXXXXX")
  trap 'rm -f "$TMP_ARCHIVE"' EXIT
  local tmp=$TMP_ARCHIVE
  # The image runs as the tor user, which owns the keys.
  compose run --rm --no-deps -T --entrypoint tar tor \
    -C "$DIR" -cf - "${FILES[@]}" > "$tmp"
  check_archive "$tmp"
  chmod 600 "$tmp"
  # A hard link publishes the whole file at once and fails if $out appeared meanwhile.
  ln "$tmp" "$out" 2>/dev/null || { echo "refusing to overwrite $out" >&2; exit 1; }
  echo "wrote $out ($(tar -xOf "$out" hostname))"
}

# Exactly the three expected regular files, a v3 hostname, and a public key
# that is the one the hostname encodes (so keys and hostname come from one service).
check_archive() {
  local listing names host
  listing=$(tar -tvf "$1" 2>/dev/null) || { echo "$1 is not a tar archive" >&2; exit 1; }
  names=$(tar -tf "$1" | sort | tr '\n' ' ')
  if [ "$names" != "hostname hs_ed25519_public_key hs_ed25519_secret_key " ]; then
    echo "$1 must hold exactly: ${FILES[*]}" >&2
    exit 1
  fi
  if printf '%s\n' "$listing" | grep -qv '^-'; then
    echo "$1 holds something other than regular files" >&2
    exit 1
  fi
  host=$(tar -xOf "$1" hostname)
  if ! printf '%s\n' "$host" | grep -Eq '^[a-z2-7]{56}\.onion$'; then
    echo "$1 has no valid v3 onion hostname" >&2
    exit 1
  fi
  # A v3 address is base32(public key || checksum || version); the key file
  # is a 32-byte header followed by the 32-byte key.
  if command -v base32 >/dev/null && command -v od >/dev/null; then
    local from_host from_file
    from_host=$(printf '%s' "${host%.onion}" | tr 'a-z' 'A-Z' | base32 -d 2>/dev/null | head -c 32 | od -An -tx1 | tr -d ' \n')
    from_file=$(tar -xOf "$1" hs_ed25519_public_key | tail -c 32 | od -An -tx1 | tr -d ' \n')
    if [ "${#from_host}" -ne 64 ] || [ "$from_host" != "$from_file" ]; then
      echo "$1: hostname and hs_ed25519_public_key belong to different services" >&2
      exit 1
    fi
  fi
}

restore() {
  local in=${1:-}
  [ -n "$in" ] || usage
  [ -f "$in" ] || { echo "no such file: $in" >&2; exit 1; }
  check_archive "$in"
  local host
  host=$(tar -xOf "$in" hostname)
  compose stop tor
  # From here on, start tor again however this ends.
  trap 'compose up -d tor' EXIT
  # As the tor user, which owns the volume: the compose service drops every
  # capability, so root in it could neither chown nor enter tor's 0700 directory.
  # The keys go to a staging directory first; the live one is swapped only
  # once they are all in place, and the old one is kept as hidden_service.prev.
  compose run --rm --no-deps -T --entrypoint sh tor -c "
    set -e
    umask 077
    stage=$BASE/.restore
    rm -rf \"\$stage\"
    mkdir \"\$stage\"
    tar -C \"\$stage\" -xf -
    for f in ${FILES[*]}; do test -s \"\$stage/\$f\"; done
    # tor writes hostname itself from the secret key it loads; checked below.
    rm \"\$stage/hostname\"
    chmod 600 \"\$stage\"/*
    rm -rf $DIR.prev
    if [ -d $DIR ]; then mv $DIR $DIR.prev; fi
    mv \"\$stage\" $DIR
  " < "$in"
  trap - EXIT
  compose up -d tor
  # The staged hostname was removed: this is the one tor wrote from the secret
  # key it loaded, and it must be the archive's.
  local now="" i
  for i in $(seq 1 15); do
    now=$(compose exec -T tor cat "$DIR/hostname" 2>/dev/null || true)
    [ "$now" = "$host" ] && break
    sleep 1
  done
  if [ "$now" != "$host" ]; then
    echo "tor is serving '${now:-nothing}', not $host: the secret key does not match." >&2
    echo "The previous keys are in $DIR.prev in the tor_data volume." >&2
    exit 1
  fi
  echo "restored $host; set ONION_HOST to it in .env if it changed"
}

case "${1:-}" in
  backup) shift; lock; backup "$@" ;;
  restore) shift; lock; restore "$@" ;;
  *) usage ;;
esac
