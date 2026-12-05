#!/usr/bin/env bash
# Purity gate for the protocol crate (docs/improvements/PLAN.md, Track D).
#
#   scripts/check-purity.sh              check desktop/protocol
#   scripts/check-purity.sh --self-test  prove the gate fails on a tokio
#                                        dependency and on a std::net import
#
# protocol must stay a pure core: no I/O, no async runtime, no OS randomness.
# Two checks:
#  1. its normal and build dependency tree (dev-dependencies are allowed: tests
#     may read the vector files) holds none of the crates below;
#  2. its src/ never names std::net, std::fs, std::process, std::env or
#     std::thread (or the same modules through ::std or core-less paths).
set -euo pipefail

HERE=$(cd "$(dirname "$0")/.." && pwd)

# I/O, runtimes, networking, TLS, OS randomness, files, OS integration.
DENY='^(tokio|tokio-.+|async-std|async-io|async-net|async-fs|smol|futures|futures-.+|mio|socket2|polling|hyper|hyper-.+|reqwest|ureq|http|tungstenite|webrtc|webrtc-.+|interceptor|arti|arti-.+|tor-.+|rustls|native-tls|openssl|openssl-sys|ring|getrandom|tempfile|fs4|fs2|tar|keyring|zbus|tauri|tauri-.+|notify|signal-hook|ctrlc)$'
STD_MODULES='net|fs|process|env|thread'

check() {
  local ws=$1 bad=0 deps hits
  deps=$(cargo tree --manifest-path "$ws/Cargo.toml" -p protocol -e normal,build \
    --prefix none --format '{p}' --all-features 2>&1) || { echo "$deps" >&2; return 2; }
  hits=$(printf '%s\n' "$deps" | sed 's/[[:space:]].*//' | sort -u | grep -E "$DENY" || true)
  if [ -n "$hits" ]; then
    echo "protocol depends on I/O or runtime crates:" >&2
    printf '  %s\n' $hits >&2
    bad=1
  fi
  # std::net, ::std::fs, and the grouped form `use std::{fs, ...}`; comment lines
  # (// and //!, doc comments included) are skipped.
  hits=$(grep -rnE "(^|[^[:alnum:]_])std::($STD_MODULES)([^[:alnum:]_]|$)|std::\{[^}]*\b($STD_MODULES)\b" \
    "$ws/protocol/src" | grep -vE '^[^:]+:[0-9]+:[[:space:]]*//' || true)
  if [ -n "$hits" ]; then
    echo "protocol/src uses std I/O, process or thread modules:" >&2
    printf '%s\n' "$hits" >&2
    bad=1
  fi
  return "$bad"
}

# Must fail with status 1 (a finding), not 2 (cargo could not read the workspace).
expect_refused() {
  local what=$1 rc=0
  check "$tmp/ws" 2>"$tmp/err" || rc=$?
  if [ "$rc" -ne 1 ]; then
    echo "self-test: $what gave status $rc, not 1 (refused)" >&2
    cat "$tmp/err" >&2
    exit 1
  fi
}

self_test() {
  # Global, not local: the EXIT trap runs after this function has returned.
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  copy() {
    rm -rf "$tmp/ws"
    mkdir "$tmp/ws"
    (cd "$HERE" && tar --exclude=./target -cf - .) | tar -C "$tmp/ws" -xf -
  }

  copy
  check "$tmp/ws" || { echo "self-test: the unmodified workspace fails the gate" >&2; exit 1; }

  copy
  sed -i.bak '/^\[dependencies\]$/a tokio = "1"' "$tmp/ws/protocol/Cargo.toml"
  expect_refused "a tokio dependency in protocol"
  grep -q '^  tokio$' "$tmp/err" || { echo "self-test: tokio was not the finding" >&2; cat "$tmp/err" >&2; exit 1; }

  for line in 'use std::net::TcpStream;' 'use std::{collections::HashMap, fs};' 'pub fn f() { let _ = ::std::env::var("X"); }'; do
    copy
    printf '%s\n' "$line" >> "$tmp/ws/protocol/src/lib.rs"
    expect_refused "'$line' in protocol/src"
  done
  echo "purity gate self-test: ok (tokio and std I/O imports are refused)"
}

case "${1:-}" in
  "") check "$HERE" && echo "purity gate: ok" ;;
  --self-test) self_test ;;
  *) echo "usage: $0 [--self-test]" >&2; exit 2 ;;
esac
