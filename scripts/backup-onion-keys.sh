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
# docker-compose.yml and .env. restore stops tor, replaces the keys and starts
# tor again, so the address changes to the one in the archive.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)

# The repository's compose project and .env, from whatever directory this runs in.
compose() {
  docker compose --project-directory "$ROOT" -f "$ROOT/docker-compose.yml" "$@"
}

DIR=/var/lib/tor/hidden_service
FILES=(hostname hs_ed25519_public_key hs_ed25519_secret_key)

usage() {
  sed -n '2,6p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 2
}

backup() {
  local out=${1:-onion-keys-$(date -u +%Y%m%d-%H%M%S).tar}
  if [ -e "$out" ]; then
    echo "refusing to overwrite $out" >&2
    exit 1
  fi
  umask 077
  local tmp="$out.partial"
  trap 'rm -f "$tmp"' EXIT
  # The image runs as the tor user, which owns the keys.
  compose run --rm --no-deps -T --entrypoint tar tor \
    -C "$DIR" -cf - "${FILES[@]}" > "$tmp"
  check_archive "$tmp"
  chmod 600 "$tmp"
  mv "$tmp" "$out"
  trap - EXIT
  echo "wrote $out ($(tar -xOf "$out" hostname))"
}

# Only the three expected regular files, nothing else.
check_archive() {
  local listing
  listing=$(tar -tvf "$1") || { echo "$1 is not a tar archive" >&2; exit 1; }
  local names
  names=$(tar -tf "$1" | sort | tr '\n' ' ')
  if [ "$names" != "hostname hs_ed25519_public_key hs_ed25519_secret_key " ]; then
    echo "$1 must hold exactly: ${FILES[*]}" >&2
    exit 1
  fi
  if printf '%s\n' "$listing" | grep -qv '^-'; then
    echo "$1 holds something other than regular files" >&2
    exit 1
  fi
  if ! tar -xOf "$1" hostname | grep -Eq '^[a-z2-7]{56}\.onion$'; then
    echo "$1 has no valid v3 onion hostname" >&2
    exit 1
  fi
}

restore() {
  local in=${1:-}
  [ -n "$in" ] || usage
  [ -f "$in" ] || { echo "no such file: $in" >&2; exit 1; }
  check_archive "$in"
  compose stop tor
  # As root, so that ownership and modes can be set whatever the volume's state.
  compose run --rm --no-deps -T --user root --entrypoint sh tor -c "
    set -e
    mkdir -p $DIR
    rm -f $DIR/hs_ed25519_secret_key $DIR/hs_ed25519_public_key $DIR/hostname
    tar -C $DIR -xf -
    chown -R tor:tor /var/lib/tor
    chmod 700 /var/lib/tor $DIR
    chmod 600 $DIR/hs_ed25519_secret_key $DIR/hs_ed25519_public_key $DIR/hostname
  " < "$in"
  compose up -d tor
  echo "restored $(tar -xOf "$in" hostname); set ONION_HOST to it in .env if it changed"
}

case "${1:-}" in
  backup) shift; backup "$@" ;;
  restore) shift; restore "$@" ;;
  *) usage ;;
esac
