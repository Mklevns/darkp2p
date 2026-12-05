# darkp2p desktop client

A native client for Windows and Linux that joins the same rooms as the web
page and the Android app. It talks to the existing server and peers exactly as
they do: no backend or wire changes. The plan, its invariants and its phases
are Track D in [`docs/improvements/PLAN.md`](../docs/improvements/PLAN.md).

**Status: Phase D0, scaffolding.** The crates are empty. `darkp2p --version`
works; `send` and `receive` arrive in Phase D2.

## Crates

| Crate | Role | Phase |
|---|---|---|
| `protocol` | Pure darkp2p/v3 core: frames, control messages, links, keys, safety number, relay budget, backoff, candidate policy, room state machine. No I/O. | D1 |
| `transport` | Signaling WebSocket, WebRTC DataChannel, WebSocket relay, SOCKS5h dialer, ICE candidate filter. | D2 |
| `storage` | `.part` files with fsync and rename, streaming SHA-256, free-space checks, safe names, tar. | D3 |
| `os-integration` | Tray, notifications, sleep inhibition, deep links, single instance, file-manager entries, keychain. | D4 |
| `app` | The Tauri shell and its local UI. | D4 |
| `cli` | `darkp2p send`, `darkp2p receive`, `darkp2p --version`. | D2 |

## Build and check

The toolchain is pinned in `rust-toolchain.toml`; rustup installs it on first
use. From this directory:

```bash
cargo fmt --all --check
```

```bash
cargo clippy --workspace --all-targets --locked -- -D warnings
```

```bash
cargo test --workspace --locked
```

```bash
scripts/check-purity.sh && scripts/check-purity.sh --self-test
```

```bash
cargo deny check
```

`cargo deny` needs `cargo install --locked cargo-deny` once. CI runs all five
on every change under `desktop/` or `test/vectors/`
(`.github/workflows/desktop.yml`); format, clippy and tests run on Ubuntu and
Windows.

## Gates

* **Purity** (`scripts/check-purity.sh`): `protocol` may not depend on an I/O,
  runtime, network, TLS, OS-randomness or file crate, and its `src/` may not
  name `std::net`, `std::fs`, `std::process`, `std::env` or `std::thread`.
  Tests may (dev-dependencies are not checked), so they can read the vector
  files. `--self-test` proves the gate refuses a `tokio` dependency and such
  imports.
* **Dependencies** (`deny.toml`):
  * permissive licences only (webrtc-rs and Arti are MIT/Apache-2.0);
  * every RustSec advisory fails the check, unmaintained crates included;
  * no OpenSSL or native-tls, because rustls is the only TLS stack;
  * one version of each crypto crate;
  * crates.io as the only source.
* **Vectors:** `../test/vectors/README.md` documents every group of `v3.json`
  and `android-v3.json`. Phase D1 makes `protocol` pass all of them.
