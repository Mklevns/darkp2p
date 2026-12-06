# darkp2p desktop client

A native client for Windows and Linux that joins the same rooms as the web
page and the Android app. It talks to the existing server and peers exactly as
they do: no backend or wire changes. The plan, its invariants and its phases
are Track D in [`docs/improvements/PLAN.md`](../docs/improvements/PLAN.md).

**Status: D0 to D6 done; first release, 0.1.0, in progress.** Installers
for Windows (NSIS, MSI) and Linux (AppImage, `.deb`, `.rpm`, AUR) are built,
signed and smoke-tested by `.github/workflows/desktop-release.yml`, and
published at [darkp2p.com/download](https://darkp2p.com/download). Every
package holds both the app and the CLI. The manual desktop QA checklist
(`docs/improvements/D4-QA.md`) has not been run yet.

## The app

A Tauri window with a tray icon. It joins a room from a pasted link or a
`darkp2p://` link (always asking first), sends files and folders by drag and
drop, the file picker or "Send to darkp2p" in Explorer and the Linux file
managers, and notifies when an offer or a message arrives (without the file
name, unless that is turned on). Settings cover the download folder, unpacking
received folders, hiding this device's address, the relay, and Tor mode through
a local Tor (port 9050 or 9150, or another). A Pro token and a pending purchase
are kept in the system keychain. It keeps the machine awake while a file
moves.

Updates: the app checks only when asked, or at startup if the user agreed on
first run, over Tor in Tor mode. An update is installed only if it carries the
updater key's signature for that exact version, and never while a room is
open.

## The CLI

```bash
cargo run -p cli -- link
```

```bash
cargo run -p cli -- send '<link>' report.pdf photo.jpg ~/Pictures/album
```

```bash
cargo run -p cli -- receive '<link>' --dir ~/Downloads --count 3 --extract
```

The link is the whole URL with its `#fragment`; quote it. Options:

* `--relay` always uses the server's WebSocket relay.
* `--hide-ip` hides this device's address: TURN only with a Pro token, otherwise the relay.
* `--tor` (or `--socks 127.0.0.1:9150`) connects only through Tor, naming every host through SOCKS5h. WebRTC is never created and nothing is resolved locally.
* `--token-file <path>` reads a Pro token from a file (or from `DARKP2P_TOKEN`), never from the command line.
* `--extract` (receive) unpacks each received `.tar` into a folder beside it and deletes the archive. Only files and folders are made, under names made safe; an archive with an absolute path, a `..`, a link or a device is refused whole and kept as it is. It is also refused past 100 000 entries or 64 levels.
* `--control` reads `hide-ip on|off` and `tor on|off` on standard input and rejoins the room under the new setting.

Status goes to standard error. Standard output has a few stable lines:
`transport direct|turn|relay`, `safety-number 123 456`, `sha256 <hex>`,
`sent n/m`, `saved n/m` and `extracted n files`. Each `sha256` line is the
hash of the file just sent or saved, for comparing with the peer's. (Each frame
is already authenticated; this is for people.)

Sending:
* A folder goes as one `<folder>.tar`. Any receiver, a browser included, gets that archive. Links and special files in it are left out, and it carries no times or owners.
* A file that changes while it is sent fails the transfer.

Receiving:
* A received file appears under its final name only once verified. Until then it is a hidden `.darkp2p-*.part` file, which is deleted if the transfer fails.
* An existing file is never replaced: the new one gets ` (2)`.
* A file that would leave less than 64 MB free is declined with `size`, and the sender sees "too large".

## Crates

| Crate | Role | Phase |
|---|---|---|
| `protocol` | Pure darkp2p/v3 core: frames, control messages, links, keys, safety number, relay budget, backoff, candidate policy, room state machine. No I/O. | D1 |
| `transport` | Signaling WebSocket, WebRTC DataChannel, WebSocket relay, SOCKS5h dialer, ICE candidate filter. | D2 |
| `storage` | `.part` files with fsync and rename, streaming SHA-256, free-space checks, safe names, tar. | D3 |
| `os-integration` | Tray, notifications, sleep inhibition, deep links, single instance, file-manager entries, keychain. | D4 |
| `app` | The Tauri shell and its local UI. | D4 |
| `cli` | `darkp2p send`, `darkp2p receive`, `darkp2p --version`. | D2, D3 |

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

`cargo deny` needs `cargo install --locked cargo-deny` once. The live interop
gate needs Playwright's Chromium (see `test/interop/chromium.mjs`); from the
repository root:

```bash
node --test test/interop/desktop.mjs
```

CI runs all of these on every change under `desktop/`, `test/vectors/`,
`test/interop/`, `server.js` or the page (`.github/workflows/desktop.yml`);
format, clippy and tests run on Ubuntu and Windows.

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
  and `android-v3.json`; `protocol/tests/` checks all of them.
  `protocol/tests/drift.rs` pins both files by SHA-256, so a change to either
  fails until the pin is updated after the other tests pass against it.

## Installers and releases (Phase D5)

`.github/workflows/desktop-release.yml` builds the installers from a tag
`desktop-vX.Y.Z`, where `X.Y.Z` is the version in `Cargo.toml`
(`[workspace.package]`): NSIS and MSI on Windows, and the AppImage, `.deb` and
`.rpm` on Ubuntu 22.04. Every package carries the app and the `darkp2p` CLI.
Each installer is installed, run and removed on a clean machine or container,
the `.deb` is built twice and compared, and a draft release gets the
installers, their updater signatures, `latest.json`, an AUR `PKGBUILD` and
`SHA256SUMS.txt`. The same jobs run, without a release and with throwaway
keys, on a pull request that touches the packaging.

A local build of one OS's installers (with `cargo install tauri-cli
--version 2.13.0 --locked` and, on Linux, the system libraries above):

```bash
SOURCE_DATE_EPOCH=$(git log -1 --format=%ct) packaging/build.sh linux 0.0.0 ../dist
```

Releasing, after the keys exist (`packaging/keys/README.md`):

1. Set the version in `Cargo.toml`, merge, then tag the merge commit
   `desktop-vX.Y.Z` on `main` and push the tag.
2. Approve the `desktop-release` environment when the release job asks.
3. Download the draft (`gh release download desktop-vX.Y.Z -D desktop-X.Y.Z`),
   compare its `SHA256SUMS.txt` with the release notes, and sign it on the
   offline machine: `minisign -Sm desktop-X.Y.Z/SHA256SUMS.txt -s <release key>`.
4. `../scripts/publish-desktop.sh desktop-X.Y.Z <user@droplet>` verifies
   everything against the pinned keys, uploads to
   `/srv/darkp2p-downloads/vX.Y.Z/`, switches `latest.json` last and keeps
   two versions. Then attach the `.minisig` to the draft and publish it.
