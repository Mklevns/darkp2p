# Improvement plan

This plan applies the findings of the December 2026 review of the server, the web client, operations and the site's pages. Each phase is a separate change set that ends with a gate. `docs/remediation/RULES.md` applies here too, read with these differences:

* Progress goes to `docs/improvements/PROGRESS.md`.
* "Step" there means "phase" here.
* A phase stops for a decision when its **Decisions** list has an open item. The default given there is what gets built if the answer is "go ahead".

A desktop client for Windows and Linux is planned as a separate track, [Track D](#track-d-desktop-client-windows-and-linux), with phases D0–D6.

The gate of every phase includes `npm run check`, `npm test` and `npm run check:compose`. A phase that touches `android/` adds `./gradlew check` in `android/`. Wire-format or token-format changes are marked **MIGRATE**.

---

## Phase 0: Bound the server's memory on the signaling path

The review found that one client can make the server run out of memory. Every room on the server is lost when it does. That makes this phase the first one.

* **0.A Queue cap on every JSON message the server sends.**
  * `sendJson` sends without looking at the receiver's queue. A receiver that keeps sending but never reads stays "alive" (any inbound message sets `isAlive`), so the queue grows without bound.
  * Fix: before sending, check the receiver's `bufferedAmount`. Above `SIGNAL_QUEUE_CAP` (2 MB) the server drops the message and terminates the receiver.
  * The cap sits well above the binary relay's own pause threshold (512 KB queued), so a slow but working receiver never reaches it.
  * Each such close counts towards the `stalls` stats counter.
* **0.B Size and count caps on forwarded signaling.**
  * An offer or answer `sdp` over 32 KB closes the sender with `1008 sdp-too-large`.
  * More than 20 offers and answers from one socket in one pairing close it with `1008 too-many-sdp`. The count resets with each new pairing, like the candidate count.
  * A candidate whose fields together exceed 2 KB closes the sender with `1008 candidate-too-large`.
  * Real clients send one offer or answer of a few KB per pairing (`public/index.html`, the Android `RoomMachine`) and candidates of a few hundred bytes.
* **0.C Join deadline.**
  * A socket that has not sent any `join` message within `JOIN_TIMEOUT_MS` (default 15 s, env-tunable) is closed with `1008 join-timeout`.
  * Any `join` counts, including one refused as `full` or `invalid-room`. The page keeps its socket open after `full`, and closing it would start a reconnect loop.
  * The page waits at most 5 s before joining (`CLAIM_JOIN_WAIT_MS`). Android joins on open.
* **Tests** (`test/signaling-limits.test.mjs`):
  * a receiver that stops reading while its peer streams offers is terminated, and server memory stays bounded;
  * the SDP size cap, the SDP count cap and its reset on a new peer;
  * the candidate size cap;
  * the join timeout, and that a `full` reply does not trigger it.
* **Docs:** a README config row for `JOIN_TIMEOUT_MS`, a "Signaling limits" table, and the `stalls` description. `.env.example` lists only deployment settings, like the other tuning knobs (`HEARTBEAT_MS`), so it is unchanged.
* **Gate:** the standard gate. Each new test must fail against the server as it was before this phase.

## Phase 1: Link and file-name safety (web)

* **1.A Keep the key out of browser history.**
  * `location.hash = shareFragment` adds a history entry that holds the key, and a joiner's history keeps the full link too. Both can sync to other devices.
  * Fix: after reading the fragment, remove it from the address bar with `history.replaceState`. Keep it in `sessionStorage` so a reload rejoins the same room. Show the link only in the share field.
* **1.B Clean hostile file names.**
  * Port the Android `FileNames` rules to the page: path separators, control and bidi characters (U+202A–U+202E, U+2066–U+2069), leading dots and length.
  * Show the extension separately in the offer prompt.
  * Use the same rules for the saved file name.
* **1.C Clipboard and sharing.**
  * After copying, show a **Clear clipboard** button. (Android clears after a minute. A page cannot check what is on the clipboard without a permission prompt, so a timer could wipe something copied since.)
  * On devices that support it, add a Share button using `navigator.share()`.
* **Decisions:**
  * 1.A: removing the fragment means the address bar no longer shows a shareable link. *Default:* remove it; the share field and the copy button remain.
* **Gate:** the standard gate, plus the existing Chromium interop run, with a new test for each item.

## Phase 2: Safety number (web and Android)

* **2.A Derive and show a short code after `hello-ack`.**
  * Derive `HKDF-SHA256(room key, salt = initNonce ‖ respNonce ‖ initSasNonce ‖ respSasNonce, info = "darkp2p/v3/sas:" + room ID)` and show it as digits for the two people to compare out of band.
  * This defeats a party that alters the link in transit and sits between two rooms. Each half of the attack derives a different code.
  * **As built:** the session nonces alone would let that party pick its own nonce until both halves match (a million tries is cheap). So each hello commits to a separate SAS nonce (`sasCommit`) and the hello-ack reveals it (`sasNonce`), as in ZRTP. These are optional fields under `"caps":["sas"]`: a peer without the extension ignores them, so the v3 wire format is unchanged for it.
* **2.B Vectors and Android.**
  * Add SAS vectors to `test/vectors/v3.json`.
  * Implement the derivation in `:protocol` and show the code in the Android room screen.
* **2.C Docs.** Update the security page and the README wire-format section.
* **Decisions:**
  * Code format. *Default:* 6 digits in two groups of 3, which needs no word list and works in any language.
* **Gate:** the standard gate and `./gradlew check`, with the web and Android vectors matching.

## Phase 3: Web reliability and accessibility

* **3.A Drops outside the drop zone.** Add window-level `dragover`/`drop` handlers, so a file dropped beside the box no longer opens in the tab and ends the session.
* **3.B Leaving mid-transfer.** Show a `beforeunload` warning while a transfer is running.
* **3.C Pasted links.** Add a `hashchange` handler, so a newly pasted link in an open tab joins the new room. Phase 1.A changes how the fragment is read, so this builds on it.
* **3.D OPFS downloads and disk space.**
  * Remove the OPFS temp file on the next page load (the existing stale-file sweep) instead of after a fixed 60 s, which can cut off a large download.
  * Check `navigator.storage.estimate()` before accepting, and decline with `size` when the file cannot fit.
* **3.E Feedback on settings and tokens.**
  * Changing "Hide my IP" mid-room says what happens, or rejoins, as Android does. Without a Pro token, Hide my IP uses the WebSocket relay instead of refusing to connect, also as Android does.
  * Saving a Pro token behaves the same whether or not storage works.
* **3.F Accessibility.**
  * The drop zone becomes a focusable button (keyboard opens the file picker).
  * Add visible `:focus-visible` styles.
  * The log gets `role="log"` and `aria-live`, and incoming offers are announced and take focus.
  * The Pro dialog moves and traps focus, and its close button gets a label.
  * Label `shareUrl`, `proToken` and both progress bars.
* **Gate:** the standard gate and the Chromium interop run. Add a keyboard-only send in the browser test.

## Phase 4: Web transfer features

* **4.A Several files at once.**
  * Add `multiple` to the file input and accept a multi-file drop.
  * Files are sent one after another from a queue, with no protocol change.
* **4.B Speed, ETA and byte counts** for both directions.
* **4.C Faster sending.** Read about 1 MB blocks and encrypt a few frames ahead of the send. The frames on the wire stay the same.
* **4.D QR code for the share link.**
  * The page stays dependency-free, so this needs a small inline encoder (byte mode, error correction M).
  * Test it against the Android decoder through the shared test vectors.
* **4.E Background alerts.**
  * An offer that arrives in a background tab changes the title and, if the user allowed it, shows a Notification.
  * A Wake Lock is held while a transfer runs.
* **4.F Chat with Android.**
  * Offer `"caps":["chat"]` in the hello and implement the chat stream of TECHNICAL_DESIGN §1.10.
  * Show the chat box only when both sides offer it.
  * *As built:* the page's hello offers `["chat","sas"]`, so chat also works page ↔ page. §1.10 now describes it as an extension of both clients.
* **4.G Installable page.** Add a web app manifest and icons.
* **Decisions:**
  * 4.G service worker. *Default:* none. A cached page would make a malicious update stick, and it gives no trust anchor.
  * 4.D: a handwritten QR encoder (about 400 lines, tested) versus a vendored, hash-pinned library. *Default:* handwritten, because of rule 5.
  * *Decided (user, 2026-12-04):* both defaults. No service worker, and a handwritten encoder (about 250 lines). ZXing decodes the encoder's output in `:protocol`'s `QrVectorsTest`, which uses ZXing as a test-only dependency.
* **Gate:** the standard gate, the Chromium interop run, and `./gradlew check`.

## Phase 5: Server hardening, second pass

* **5.A Webhook.**
  * Add a per-client rate limit on `/webhook/nowpayments`.
  * Make `sortKeysDeep` iterative or depth-limited, so deeply nested JSON gets a 400 instead of a stack overflow.
* **5.B Relay fairness.**
  * Limit relay rooms per client bucket.
  * Charge the free relay cap per client bucket over a rolling window, so a fresh room ID no longer resets it.
* **5.C Onion checkout.** Use the onion origin for `success_url`/`cancel_url` on onion requests, so Tor buyers come back to the origin that holds their pending claim.
* **5.D Headers.**
  * Extend `Permissions-Policy`: `payment`, `usb`, `serial`, `bluetooth`, `display-capture`, `browsing-topics`, `interest-cohort`.
* **5.E Graceful drain.**
  * Add `stop_grace_period` in compose.
  * On SIGTERM, tell clients to reconnect with jitter, instead of closing everyone at once.
* **5.F Internal metrics.**
  * Serve the existing aggregate counters on an internal-only `/metrics`.
  * Make `/health` report saturation (connections, relay slots).
* **Decisions:**
  * 5.G Pro tokens: a key-ID prefix, a revocation list, and possibly a limit on concurrent rooms per token (**MIGRATE**: token format). *Default:* add a `v2.` key-ID prefix and keep accepting old tokens until they expire.
  * 5.H IPv6 aggregate limit per /48. Mobile carriers can put many subscribers in one /48. *Default:* not built.
  * 5.I Per-circuit limits on the onion listener (tor `HiddenServiceExportCircuitID haproxy`, plus PROXY-protocol parsing). *Default:* build it, so one Tor client cannot lock the onion mirror out.
  * 5.J HSTS `preload`. This is a long-term commitment to HTTPS on every subdomain. *Default:* not added.
  * *Decided (user, 2026-12-04):* the defaults for 5.H–5.J. For 5.G the user left the old tokens to our discretion, since none had been sold: only `v2.` tokens are accepted, with no grace period for the first format. A key ID and `PRO_TOKEN_SECRET_PREVIOUS` allow rotation. No revocation list and no per-token room limit.
* **Gate:** the standard gate.

## Phase 6: CI, supply chain and operations

* **6.A Dependabot** for npm, GitHub Actions, Docker (the Dockerfiles and compose images) and Gradle.
* **6.B CI hardening.**
  * Pin actions by commit SHA.
  * Add a top-level `permissions: contents: read`.
  * Add CodeQL (JavaScript and Kotlin) and `npm audit --omit=dev`.
  * Scan the built image with Trivy.
  * Replace `sleep 2` in the smoke test with a wait on `/health`.
* **6.C Browser end-to-end job in the Node workflow.** Run `test/interop/chromium.mjs` with Playwright (CI-only; not a project dependency).
* **6.D Tor key backup.** A `scripts/backup-onion-keys.sh` and a README section on exporting and restoring the `hs_ed25519_*` keys.
* **6.E Releases.**
  * Version tags, and a release workflow that publishes the image to GHCR with its digest.
  * Record the CSP hash of the main script in the release notes. Phase 8.A builds on this.
* **Gate:** the standard gate and the workflow passing on a pull request.
* **As built:**
  * Trivy runs as its own image pinned by digest (`aquasec/trivy:0.77.0@sha256:…`), not through a third-party action. It fails on HIGH or CRITICAL findings that have a fix.
  * 6.C: a `browser` job runs `test/browser.test.mjs`, which drives `test/interop/chromium.mjs`. The android job also installs Playwright and sets `DARKP2P_CHROMIUM=1`, so `ChromiumInteropTest` runs too.
  * 6.E: `scripts/page-hash.mjs` computes the hash; `test/baseline.test.mjs` uses the same function, so the published hash and the served CSP cannot drift apart. The release job refuses a tag that does not match `package.json`.

## Phase 7: Site pages

* **7.A Comparison page.** Fill in the Wormhole and ToffeeShare cells from primary sources, or remove those columns. No "Not verified" cell stays published.
* **7.B Android app link** on the home page and on `/how-it-works`, once Android Phase 6 (signed builds, F-Droid, `assetlinks.json`) ships.
* **Gate:** the standard gate (`test/static.test.mjs`).

## Phase 8: Larger projects

Each item needs its own design note before work starts.

* **8.A Verifying the served page.**
  * Publish the main script's CSP hash for each release (6.E).
  * Add a verify CLI (`scripts/verify-page.mjs`) that fetches the page over clearnet and onion, then compares the hashes.
  * Optionally, a browser extension.
* **8.B Resume an interrupted transfer.**
  * A file fingerprint and an offset in `meta`, and keeping the partial OPFS file (**MIGRATE**: wire format).
  * Android needs the same.
* **8.C Split the page script** into modules that are inlined at build time. The CSP hash approach keeps working. The transfer glue moves behind a controller that can be tested without a browser.
* **8.D Translations** of the page and the content pages.
* **8.E Horizontal scaling.**
  * Route each room to one node.
  * Move rate limits and payment budgets to shared state.
  * Only needed if one node stops being enough. *Default:* not planned.

---

# Track D: Desktop client (Windows and Linux)

A native client that joins the same rooms as the page and the Android app. It is a separate track: its phases are numbered D0–D6 and can run alongside Phases 3–8. It builds on Phase 2 (the safety number is part of what it must interoperate with) and shares Phase 6's CI and release work.

## D.1 Invariants (`darkp2p/v3`)

These hold in every D phase. A change that breaks one is out of scope for this track.

* **No backend or wire changes.** The desktop talks to the existing `server.js`, coturn and WebSocket relay, and to browsers (Chrome, Firefox, Tor Browser) and Android, exactly as they talk to each other:
  * the v3 frame format, hello/hello-ack handshake and control messages of the README;
  * the optional `caps` extensions only as the other clients use them: `sas` with every peer (Phase 2), `chat` only with a peer that offers it;
  * the `Origin` header of the room's server on the WebSocket upgrade and on `/api/*` calls, as Android does (`ALLOWED_ORIGINS` needs no new entry).
* **Link.** `#<roomId>:<base64urlKey>`:
  * `roomId` is 16 random bytes in lowercase hex; a joined link may carry 16–64 hex characters;
  * the key is 32 bytes, Base64URL without padding;
  * the fragment never leaves the machine. Nothing the desktop sends to any server contains it, including update checks, `/api/*` calls and the deep-link handler.
* **Keys.**
  * Hello key: `HKDF-SHA256(ikm = roomKey, salt = transferId, info = "darkp2p/v3/hello")`.
  * Transfer key: `HKDF-SHA256(ikm = roomKey, salt = transferId ‖ initNonce ‖ respNonce, info = "darkp2p/v3/transfer")`, held in an LRU of `TRANSFER_KEY_CACHE_MAX` entries.
  * Safety number: as in Phase 2.
* **Privacy modes.**
  * *Direct* (default): STUN, then the WebSocket relay as fallback.
  * *Hide my IP*: with a Pro token, ICE policy `relay` (TURN only). Without one, the encrypted WebSocket relay (50 MB per room, 500 MB with Pro) instead of refusing.
  * *Tor*: all HTTP and WebSocket traffic through SOCKS5h with remote DNS, to an external Tor (`127.0.0.1:9050` or `9150`) or an embedded Arti (decision D-1). No WebRTC stack is created at all, so no UDP socket or ICE gathering can happen; the room uses the WebSocket relay.
* **Resilience.**
  * The reconnect backoff resets only after the connection has been stable for a sustained window (the `reconnectDelay` vectors), because onion clients share 120 connections per minute.
  * Every binary frame is charged to the relay budget, and control frames keep their reserve (`RelayBudget`, `RELAY_MIN_REMAINING`).
  * A spent budget is the terminal `RelayExhausted` state, never a reconnect loop.
  * A full relay shows *relay busy* with a retry.
  * Sending is enabled only after a verified handshake. Sticky failures (`KeyMismatch`, `PeerOutdated`, `SafetyCheckFailed`) are never overwritten until the next pairing.
* **Pro tokens and claims.**
  * `darkp2p_token` and pending claims (`orderId`, `invoiceId`, `paymentId`, timestamp) live in the OS keychain: Windows Credential Manager, or the Secret Service (libsecret) on Linux. There is no plaintext fallback: without a keychain, the token is asked for each session.
  * `/api/checkout` opens the invoice in the default browser.
  * `/api/claim` is polled in the background at most every 5 minutes, for at most 48 hours, and handles `partially_paid`.

## D.2 Architecture and stack

**Stack: Tauri v2 and Rust.**
* Installers stay at roughly 5–15 MB on Windows and for `.deb`/`.rpm`, because Tauri uses the system webview (WebView2 on Windows, WebKitGTK 4.1 on Linux).
* The webview draws the UI only. Crypto, WebRTC and file I/O run in Rust, so the client never depends on the webview's own WebRTC, which WebKitGTK builds often lack.
* Electron would let the page's script be reused as is. It was not chosen because it ships a whole Chromium (100 MB or more) and a Node runtime next to the UI.
* **Caveat:** an AppImage bundles WebKitGTK and comes out at about 70–90 MB. The 5–15 MB target applies to the other formats.

**Cargo workspace `desktop/`**, in this repository so it reads `test/vectors/` directly:

| Crate | Role | Main libraries |
|---|---|---|
| `protocol` | Pure core, no I/O and no async runtime. Contains the frame codec, control messages, link parsing, the transfer-key LRU, the safety number, `RelayBudget`, backoff, the candidate policy and the room state machine. The state machine is a port of Android's `RoomMachine`: inputs in, effects out, with time and randomness injected. | `aes-gcm`, `hkdf`, `sha2`, `serde_json` (`preserve_order`, so JSON field order matches the page byte for byte), `zeroize` |
| `transport` | Signaling WebSocket with `Origin`, WebRTC DataChannel, the WebSocket relay, the SOCKS5h dialer, and the ICE candidate filter. Executes `protocol` effects. | `tokio`, `tokio-tungstenite` (rustls), `webrtc` (webrtc-rs, decision D-6), `tokio-socks`, optionally `arti-client` |
| `storage` | Streams to a `.part` file next to the destination with fsync and atomic rename. Also computes an incremental SHA-256, checks free space before accepting, ports `FileNames`, and does safe tar writing and extraction. | `tempfile`, `fs4`, `tar` |
| `os-integration` | Tray, notifications, sleep inhibition, the deep-link and single-instance hand-off, file-manager entries, and the keychain. | `tauri-plugin-{notification,deep-link,single-instance}`, `windows` (`SetThreadExecutionState`), `zbus` (logind `Inhibit`, with `systemd-inhibit` as fallback), `keyring` |
| `app` (`ui/`) | Tauri shell. The UI is local HTML/TS with no framework, a strict CSP and no remote content. IPC is limited to an allowlist of commands. | `tauri` v2 |
| `cli` | `darkp2p send <path…>`, `darkp2p receive <link> [--dir]`, `darkp2p --version`. Uses `protocol`, `transport` and `storage` without Tauri. If the GUI is running, it hands the request over through single-instance. | `clap` |

The `protocol` crate's purity is checked the way `:protocol`'s is on Android: a `cargo tree` gate refuses `tokio`, `std::net`, `std::fs` or any I/O crate in it.

## D.3 Direct download and release architecture

**URL layout** (all on `darkp2p.com`; the onion mirror has the same paths):

```
/download                                   download page (OS detection, links, verification help)
/downloads/latest.json                      updater manifest (signed per artifact, static URL: no version or OS in the request)
/downloads/keys/minisign.pub                release key (fingerprint also printed on /download and in README)
/downloads/keys/darkp2p-release.asc         OpenPGP key, for people and distros that verify with GPG
/downloads/v1.2.3/darkp2p_1.2.3_x64-setup.exe        NSIS
/downloads/v1.2.3/darkp2p_1.2.3_x64_en-US.msi        WiX
/downloads/v1.2.3/darkp2p_1.2.3_amd64.AppImage
/downloads/v1.2.3/darkp2p_1.2.3_amd64.deb
/downloads/v1.2.3/darkp2p-1.2.3-1.x86_64.rpm         optional
/downloads/v1.2.3/SHA256SUMS.txt (+ .minisig, + .asc)
/downloads/v1.2.3/*.sig                      Tauri updater signatures
```

The `PKGBUILD` is published to the AUR and points to the `.deb` or the source tarball with its SHA-256.

**Hosting on the Droplet:**
* Caddy serves `/downloads/*` with `file_server` from a read-only bind mount (`/srv/darkp2p-downloads`). The `darkp2p` image does not grow, and Node never streams installers.
* Caddy uses `sendfile`, so 50 parallel downloads add little memory. The Droplet's monthly transfer (about 1 TB) is about 100 000 Windows or `.deb` downloads.
* Only the latest two versions stay on disk (about 250 MB including the AppImages).
* At scale, `DOWNLOADS_UPSTREAM` switches `/downloads/v*` to a 302 redirect to GitHub Releases. Then `latest.json`, `SHA256SUMS*` and the keys are still served from `darkp2p.com`, so the trust anchor does not move with the bytes.
* **Onion mirror:**
  * Today `torrc` forwards to `darkp2p:3001`.
  * Add an internal-only Caddy listener (`:8081`, not published) that serves `/downloads/*` and reverse-proxies everything else to `darkp2p:3001`. Then point `HiddenServicePort 80` at `caddy:8081`.
  * Node still sees onion traffic only on its onion listener, so its onion limits keep working.
  * This changes the deployment, not the protocol, and `npm run check:compose` covers it.

**Signing and checksums:**
* `SHA256SUMS.txt` lists every artifact. It is signed with minisign (Ed25519), and optionally with OpenPGP.
* The Tauri updater verifies its own minisign signature for each artifact against a public key compiled into the app.
* The release key and the updater key are separate. Key custody is part of decision D-3.
* Windows Authenticode is decision D-2. Without it, the download page explains the SmartScreen prompt.
* Builds are reproducible as far as each format allows: pinned `rust-toolchain.toml`, `cargo build --locked`, `SOURCE_DATE_EPOCH`, and fixed artifact names. The `.deb` and the AppImage aim for bit-for-bit reproducibility. NSIS and MSI are documented as "same inputs, same hashes on the same runner image".

**Update-check privacy:**
* The check is a GET of the static `latest.json`, with no version, OS, ID or cookie in the request. Caddy keeps no access log.
* In Tor mode it goes over Tor to the onion mirror. It never goes over clearnet while Tor mode is on.
* Whether it runs without being asked is decision D-3. A downgrade, or a manifest whose signature fails, is refused and reported.

## D.4 Phases

### Phase D0: Scaffolding and shared vectors
* **Goal:** a workspace that builds empty crates on both OSes in CI, and vectors the desktop can consume.
* **Deliverables:**
  * `desktop/` workspace with the six crates, `rust-toolchain.toml`, and `deny.toml` (licences, advisories, no duplicate crypto crates).
  * A CI job `desktop` (Ubuntu and Windows) running fmt, clippy, test and `cargo deny`.
  * The purity gate on `protocol`.
  * `test/vectors/README` documenting each group's fields for a third implementation.
* **Files:** `desktop/Cargo.toml`, `desktop/*/Cargo.toml`, `.github/workflows/desktop.yml`, `test/vectors/README.md`.
* **Edge cases:** none on the wire yet. The licence check must allow webrtc-rs and Arti (MIT/Apache).
* **Gate:** CI green on both OSes; the purity gate fails when a `tokio` dependency is added to `protocol` on purpose.
* **As built:**
  * **Toolchain:** Rust 1.97.0, edition 2024.
  * **Crates:** all six are empty, and none has a dependency yet; each later phase adds what it needs. `app` gets Tauri only in D4, so builds before then need no webview libraries. `cli` builds the `darkp2p` binary, which answers `--version` and `--help` only.
  * **Purity gate:** `desktop/scripts/check-purity.sh`. It reads `cargo tree` (normal and build dependencies) and greps `src/` for `std::{net,fs,process,env,thread}`. Its `--self-test` runs on a copy of the workspace and must refuse a `tokio` dependency and three forms of std import.
  * **`deny.toml`:**
    * licences limited to a permissive list; webrtc-rs, Arti, tokio-tungstenite, keyring and zbus were checked against it;
    * every RustSec advisory fails the check, unmaintained included;
    * OpenSSL and native-tls are banned;
    * `deny-multiple-versions` on each crypto crate;
    * crates.io is the only source.
  * **CI:** `desktop.yml` runs fmt, clippy and test on Ubuntu and Windows. A `gates` job runs the purity gate, its self-test and `cargo-deny-action` (pinned SHA). It runs on changes under `desktop/` or `test/vectors/`, and weekly for new advisories.
  * **Dependabot:** now also updates `cargo` in `/desktop`.

### Phase D1: `protocol` crate at parity
* **Goal:** a pure core that reproduces the page byte for byte.
* **Deliverables:**
  * Frame codec, control messages (field order as the page), link parsing (`parseRoomFragment` rules), `FileNames`, and the transfer-key LRU.
  * `Sas`, `RelayBudget`, `Backoff` and `CandidatePolicy`.
  * The room state machine, ported from `RoomMachine.kt` with its handshake, sticky failures, relay states, transfer window and chat.
* **Files:** `desktop/protocol/src/{frame,ctrl,link,names,keys,sas,budget,backoff,candidates,room}.rs`, `desktop/protocol/tests/vectors.rs`.
* **Edge cases:**
  * JSON quirks the page tolerates (`v:3.0`, arrays as control messages, `caps` that is not a list);
  * `seq` at `0xFFFFFFFF`;
  * a hello-ack from a superseded session;
  * the safety-number reveal-once rule;
  * relay charging of every binary frame with control headroom;
  * zeroizing keys on drop.
* **Gate:**
  * `cargo test -p protocol` passes every group of `test/vectors/v3.json` (`links`, `hkdf`, `aad`, `frames`, `framesBad`, `meta`, `rxTraces`, `txTraces`, `relayBudget`, `reconnectDelay`, `candidates`, `transferKeyCache`, `sas`) and `android-v3.json`.
  * A drift test fails if either file changes without the crate being re-run.
  * The machine tests are ported from `RoomMachineTest`, `ChatTest` and `SasTest`.
* **As built:**
  * **Dependencies:** `aes-gcm` (AES only, with zeroize), `hkdf`, `sha2` and `zeroize` 1.9. No I/O or runtime crate; the purity gate passes. D1 used the 0.11 generation of RustCrypto; D2 moved to `aes-gcm` 0.10, `hkdf` 0.12 and `sha2` 0.10 to match webrtc-rs, because `deny.toml` allows one version of each crypto crate (D2 "As built").
  * **JSON:** the crate has its own parser instead of serde_json, because the page's `JSON.parse` semantics decide what is accepted. It follows them: depth capped at 64, a leading BOM dropped, invalid UTF-8 replaced as `TextDecoder` does, a repeated key keeping its first position and last value, lone surrogates replaced, and numbers printed as ECMAScript prints them.
  * **Files:** `bytes`, `constants`, `json`, `frame` (codec, keys and the transfer-key LRU), `ctrl`, `link`, `sas`, `budget`, `backoff`, `candidates`, `transfers` (`RxStateMachine`, `TxWindow`), `signaling`, and `room/{types,machine}.rs`. There is no separate `keys.rs`: the keys live with the codec, as in `Frames.kt`.
  * **`FileNames` moved to D3.** Its rules need Unicode general categories, which belong with the code that writes files, so `storage` ports them there. `parse_meta` already makes the page's name decisions (non-text values, separators, the default name) and passes the page's `meta` vectors.
  * **Room machine:** `room::RoomMachine` is `RoomMachine.kt` with the same fields and handlers, in the same order. Time and randomness come from a `RoomEnv` the host provides. Its constructor refuses a room ID that is not 16 to 64 hex digits. The room key, session nonces, safety-number nonces and stored token are zeroized on drop; the `join` message hands the host a plain copy of the token to send.
  * **Descriptions:** no `Debug` output shows a room ID, key, nonce, token, file name, chat text, SDP, candidate line, TURN credential or file contents; tests check this.
  * **Tests** (101 in the workspace):
    * vector groups in `tests/vectors.rs` and `tests/traces.rs`;
    * `android-v3.json` in `tests/android_vectors.rs`: every frame opens, re-encrypts to the same bytes with its own IV, and the 70-chunk transfer passes `RxStateMachine`;
    * the pins in `tests/drift.rs`;
    * ports of `RoomMachineTest`, `ChatTest`, `SasTest` and `RobustnessTest`, on a port of `RoomHarness` (`tests/harness`).

### Phase D2: Transport and live interop
* **Goal:** the CLI joins real rooms with the page and with Android in every privacy mode.
* **Deliverables:**
  * Signaling over WebSocket with `Origin`, and join on open within the server's 15 s join deadline.
  * The WebRTC DataChannel (16 000-byte chunks, the `bufferedAmount` threshold, credit window), the WebSocket relay, and TURN-only mode for Pro.
  * Tor mode through SOCKS5h with no WebRTC object.
  * A strict ICE filter: in relay mode no host or srflx candidate is ever signalled, and remote candidates follow `CandidatePolicy`.
  * A clean rejoin when Hide my IP or Tor changes mid-room (as `setPolicy` on Android).
  * `darkp2p send` and `darkp2p receive`, headless.
* **Files:** `desktop/transport/src/{signaling,webrtc,relay,socks,ice_filter,runner}.rs`, `desktop/cli/src/main.rs`, `test/interop/desktop.mjs`.
* **Edge cases:**
  * The server's signaling caps (SDP ≤ 32 KB, ≤ 20 SDP per pairing, candidate ≤ 2 KB).
  * `full`, `invalid-room` and `relay-busy` replies.
  * The relay budget running out mid-file.
  * A peer leaving during the handshake.
  * Onion origins only in Tor mode.
  * DNS: in Tor mode no local resolver call is made.
* **Gate:**
  * `node --test test/interop/desktop.mjs` starts the real `server.js` and headless Chromium (`test/interop/chromium.mjs`), and moves files both ways with matching hashes and matching safety numbers. It runs over direct WebRTC, forced WebSocket relay, and Tor mode (through a local SOCKS5 test double that records every request).
  * The test asserts that no request carries the fragment and that Tor mode opened no UDP socket.
  * A CLI ↔ Android-protocol run reuses `:transport`'s interop harness.
* **As built:**
  * **Dependencies** (`transport`): tokio, tokio-tungstenite 0.29 with rustls on *ring* and Mozilla's roots (webpki-roots), webrtc-rs 0.21, futures-util, bytes, async-trait and getrandom.
    * **One copy of each crypto crate:** webrtc-rs 0.21 is built on the 0.10 generation of RustCrypto, so `protocol` moved to `aes-gcm` 0.10.3, `hkdf` 0.12 and `sha2` 0.10. Its tests and vectors pass unchanged. tokio-tungstenite is held at 0.29, because 0.30 brings `sha1` 0.11.
    * **ring, not aws-lc-rs,** for TLS: aws-lc carries OpenSSL-licensed C, which `deny.toml` refuses, and needs cmake. rustls 0.23.48 marks ring's provider deprecated (no post-quantum key exchange); the one use is marked `#[allow(deprecated)]` with that reason. `cargo deny check` passes.
  * **SOCKS5h** is our own (`socks.rs`, RFC 1928/1929): the destination always goes as a name (address type 3), the proxy is an address so reaching it needs no lookup, and a per-room isolation value goes as user name and password (Tor's `IsolateSOCKSAuth`). `--tor` finds the proxy on 127.0.0.1:9050 or 9150; `--socks` names it. Arti is not built (decision D-1).
  * **Runner** (`runner.rs`): `RoomSession.kt` in tokio.
    * One task owns the machine. A bounded inbox (1 024) means socket readers wait when it is full, so a slow machine slows the relay sender through TCP.
    * Timers are generation-checked, so a cancelled timer that already fired is ignored.
    * File I/O runs one operation at a time on a blocking thread. Its queue is capped at 1 024, and an operation past the cap fails as an I/O error.
    * Inputs the loop gives itself are queued locally, so it never waits on its own inbox.
    * `Room::close` closes each WebRTC connection (at most 3 s) before signaling, so a browser peer sees the tunnel close instead of waiting for ICE consent to expire. The interop gate found this.
  * **Relay and signaling writer** (`relay.rs`): one ordered queue per socket for JSON and binary frames. It is capped at 16 MiB: past that the socket is not draining and is closed. A frame's `FrameSent` is posted once it has been written to the socket.
  * **WebRTC** (`webrtc.rs`):
    * The initiator creates `"darkdrop"` (ordered) and the offer. Remote candidates wait for the remote description (at most 200).
    * webrtc-rs's send-buffer limit is set to the page's `HIGH_WATER` (1 MiB), so `send` waits above it and `FrameSent` follows. This is the page's `bufferedAmount` backpressure.
    * The selected route (TURN or direct) comes from the stats' selected candidate pair.
    * Local candidates go out with `sdpMLineIndex` 0 and no `sdpMid`, which every browser accepts for the single m-section.
  * **ICE filter** (`ice_filter.rs`): in relay mode the connection is built with `iceTransportPolicy: relay`, and any local candidate that is not `typ relay` is dropped before the machine sees it. The machine's `candidates::to_signal` then blanks the related address. That makes three layers.
  * **Signaling caps** (`signaling.rs`, `SignalBudget`): an offer or answer over 32 KB, or a 21st in one pairing, is not sent; that WebRTC attempt fails and the room falls back to the relay. An unchecked message would make the server close the socket (1008), and the machine would read that as a lost connection. A candidate over 2 KB is dropped. The count resets on each `ready`.
  * **Tor mode:** `Room::start` refuses WebRTC on a Tor profile and an onion origin on a clearnet one. The interop gate shows that the CLI opens no UDP socket (from `/proc`), that the SOCKS double sees only address type 3 with the host name, and that each room has its own isolation value.
  * **Rejoin:** `--control` lines change Hide my IP (`SetPolicy`; the machine rejoins as on Android) or Tor (the room is closed and joined again on the other profile). A file that was on its way is offered again.
  * **CLI:** `link`, `send` and `receive`.
    * A received file is written to a hidden part file. It is fsynced and renamed to a free name (`name (2).ext`) only after verification; it is never overwritten and nothing is left behind on failure.
    * Names are made safe for Windows, macOS and Linux: separators and reserved characters, control characters, leading dots, trailing dots and spaces, device names, and 200 bytes with the extension kept. The full `FileNames` port is still D3.
    * The Pro token comes from a file or the environment, never from argv.
  * **Interop gate** (`test/interop/desktop.mjs`, 13 tests; a CI job in `desktop.yml`): every CLI connection passes through a recording forwarder. It reads the HTTP request and unmasks the client's WebSocket frames, so the tests check what the CLI sent: `GET /`, the server's own `Origin`, every frame masked, and the fragment or key nowhere.
    * Files both ways with matching SHA-256 and matching safety numbers over direct WebRTC, the forced relay, Hide my IP without Pro (no candidate at all), Hide my IP with Pro and unreachable TURN (a relay-only attempt, then the relay; no host or srflx candidate), and Tor.
    * No UDP socket in Tor mode, with the same check showing that WebRTC mode does open one.
    * An onion link refused outside Tor.
    * The relay budget spent mid-file by another room in the same client bucket.
    * `full`, and `relay-busy` (the CLI waits for a slot).
    * A peer leaving during the handshake.
    * Hide my IP and Tor toggled mid-room.
    * `invalid-room` cannot come from this client: `RoomLink::parse` and `RoomMachine::new` refuse such IDs first, and D1's tests cover the machine's handling of the reply.
  * **Not done here:** the CLI ↔ Android run. It needs gradle and the Android SDK, whose installation was declined in this environment. `:transport`'s interop harness (`InteropTest` through `test/interop/peer.mjs`) drives copies of the page, so the run needs `peer.mjs` to start the CLI as one more kind of peer. That change is left open until it can be run against Android.

### Phase D3: Storage and transfer features
* **Goal:** large and many files, with no size cap beyond the disk.
* **Deliverables:**
  * Receiving streams to `.part` with a bounded write queue, then fsync and rename. Free space is checked before accepting, and the client declines with `size` when the file cannot fit.
  * The SHA-256 of each sent and received file is computed while streaming and shown in the UI and CLI for comparison. Frames are already authenticated by AES-GCM, so this is for people, not the protocol.
  * Several files go one after another from a queue, as web 4.A.
  * Folders go as one tar built on the fly, with its size known in advance, so a browser receiver gets `<folder>.tar`. A desktop receiver can extract safely: no absolute paths, `..`, links or devices, and a size and entry-count cap (decision D-5).
* **Files:** `desktop/storage/src/{sink,source,hash,space,tar,names}.rs`.
* **Edge cases:**
  * hostile names and tar entries (path traversal, reserved Windows names `CON` and `NUL`, trailing dots, bidi characters);
  * a full disk mid-file (abort with `disk`);
  * an existing destination (never overwritten: ` (1)` suffix);
  * long paths on Windows (`\\?\`);
  * files that change while being sent (size re-checked at `done`).
* **Gate:**
  * A 4 GB transfer to and from Chromium with resident memory under 150 MB and a matching SHA-256.
  * A 10 000-file folder.
  * Hostile-name and tar-traversal unit tests.
  * A simulated full disk.
* **As built:**
  * **Dependencies** (`storage`): `fs4` 1.1 (free space with no `unsafe`, through rustix; the workspace forbids `unsafe`), `sha2` 0.10 (the copy `protocol` already uses) and getrandom. `fs4` brings a second `windows-link`, which `cargo deny` warns about but allows: it is not a crypto crate.
  * **Modules:** `names` (safe names, free names, the `\\?\` destination), `hash`, `space`, `sink`, `source` and `tar`. `cli/src/files.rs` is now a thin `TransferIo` over them.
  * **Receiving** (`sink.rs`):
    * Chunks go to a hidden `.darkp2p-<random>.part` through a 1 MiB write buffer. The runner's file queue (1 024 operations, D2) and the transfer's credit window bound what waits in memory.
    * At commit the part file is flushed and fsynced, a free final name is reserved with an exclusive create, the part file is renamed over it, and the directory is fsynced (Linux and macOS).
    * A part file that is not committed is deleted, also on drop.
    * A write error (`ENOSPC` included) is `SinkFailed`, which the machine already turns into an abort with `disk` (D1).
  * **Free space** (`space.rs`): an offer is declined with `size` unless it leaves 64 MiB free. With `--extract`, a `.tar` must fit twice, since the unpacked folder sits beside the archive until the archive is deleted. The CLI keeps waiting after a decline; the sender sees the page's "too large for the peer" notice.
  * **Destination:** `names::destination` canonicalizes the directory once. On Windows that is the `\\?\` form, so paths under it may pass 260 characters without a per-path prefix.
  * **SHA-256** (`hash.rs`):
    * Taken over the bytes as they are written or read. The CLI prints `sha256 <hex>` before `sent n/m` and `saved n/m`.
    * A chunk read twice (a retry) is hashed once. A read that skips ahead leaves no hash rather than a wrong one.
  * **Sending** (`source.rs`): a file's size and modification time are checked again at its last byte, and a shorter file fails the read. Either way the transfer ends with `ChunkReadFailed` rather than sending a file that is not the one offered.
  * **Folders** (`tar.rs`, decision D-5):
    * `TarSource::scan` lists the folder once without following links, in name order, and lays the archive out. Its exact size is known before the offer, and any byte range is produced on demand (`read_at`), holding one open file at a time.
    * Each file is checked when opened (on Unix, the device and inode listed, so a file swapped for a link is not read) and at its last byte (size and modification time), as single files are.
    * The format is POSIX ustar, with pax records for paths over 100 bytes or not ASCII (Windows' tar reads a bare ustar name in the console code page) and sizes past 8 GiB. A `\` in a Unix name is written as `_`.
    * Every entry has mtime 0, uid and gid 0, no owner names, and mode 644 or 755: nothing about the sender's machine but names and content.
    * Links and special files are left out, and the CLI says how many. Past 100 000 entries, 64 levels or 4 096-byte paths the folder is refused before the offer.
  * **Unpacking** (`tar::extract`, `receive --extract`):
    * The archive is unpacked into a hidden staging folder, then moved to a free name: its single top folder's name, or the archive's.
    * Only regular files and folders are made, each name through `safe_component` (`safe_file_name` that keeps a leading dot). Nothing is ever created as a link, so nothing can lead out of the staging folder.
    * Two folders whose safe names are the same (`a?` and `a*`) stay two folders, `a_` and `a_ (2)`.
    * The whole archive is refused, and nothing is left, on any of:
      * an absolute path, a drive letter, a `..` (with `/` or `\\` as separator);
      * a symbolic or hard link, a device or a FIFO, an unknown entry type;
      * a bad checksum, or a pax or long-name record over 64 KiB, or a global pax `path` or `size`;
      * more than 100 000 entries, 64 levels or 4 096-byte paths, or more content than the archive's own size.
    * A refused or failed archive is kept, and the CLI says so. An unpacked one is deleted.
  * **Hostile names** (`names.rs`, for files and for each folder entry):
    * Removed: direction and zero-width characters (U+200B–200F, 202A–202E, 2060–2064, 2066–2069, 061C, FEFF).
    * Replaced with `_`: separators and characters Windows refuses.
    * Trimmed: leading dots (files only), and trailing dots and spaces.
    * Prefixed with `_`: reserved device names, with any extension (`CON`, `nul.txt`, `COM1`–`COM9`, `COM¹`–`COM³`, `LPT…`, `CONIN$`).
    * Length: at most 200 bytes, with the extension kept.
  * **Closing a WebRTC connection** (`transport`, found by this gate): the queued frames are written and the DataChannel drained before the connection closes, within the 3 s close timeout. Otherwise an abort sent just before exit (such as `disk`) could be lost.
  * **Queue:** `send` already took several paths one after another (D2), and now folders among them. The page's queue (4.A) is unchanged.
  * **Gate** (`test/interop/desktop.mjs`, three new tests):
    * **Large file:** both ways with the page; the CLI's peak resident memory is read from `/proc`, and both sides' SHA-256 must match. The size is `DARKP2P_BIG_MB`: 256 in CI, 4 096 for this phase's gate (run with the release build; see PROGRESS).
    * **Folder:** a 10 001-file folder from the CLI is one `.tar` that the browser downloads and the system `tar` lists and unpacks to the same tree. CLI to CLI with `--extract`, the same folder appears with no archive left.
    * **Full disk:** on a 640 MB tmpfs, a 512 MB file that would not leave 64 MB is declined with `size`. Once room is made, the disk is filled as soon as the part file appears: the CLI aborts with `disk`, the page shows it, and no part file is left.
      * In CI the tmpfs comes from passwordless sudo; `DARKP2P_REQUIRE_TMPFS=1` makes that test fail rather than skip if it cannot mount one.

### Phase D4: Desktop app and OS integration
* **Goal:** the everyday app on both OSes.
* **Deliverables:**
  * UI: room, share link (copy, Clear clipboard, QR from Phase 4.D's encoder), safety number, transfer list with speed and ETA, chat when available, and the privacy switches with the same wording as the page.
  * Tray with background transfers and native notifications.
  * Sleep inhibited while a transfer runs.
  * `darkp2p://` handler that accepts `darkp2p://<origin-host>#<room>:<key>` and pasted `https://` links. It asks before joining, so a web page cannot silently put the app in a room.
  * "Send with darkp2p":
    * Windows: a classic context verb under `HKCU\Software\Classes\*\shell` and a Send To shortcut. The Windows 11 modern menu needs a packaged extension and is left out.
    * Linux: a Nautilus script and a Dolphin service menu. The `.deb`/`.rpm` install them system-wide.
  * Keychain storage of the token and claims, the checkout hand-off, and the claim poller.
* **Files:** `desktop/app/src/{main,commands,state}.rs`, `desktop/app/ui/*`, `desktop/os-integration/src/{tray,notify,inhibit,deeplink,keychain,shell}.rs`, `desktop/app/tauri.conf.json`, `desktop/app/capabilities/*.json`.
* **Edge cases:**
  * Single instance: a second launch, the CLI or a deep link hands over to the running app.
  * A Linux session without a Secret Service: no plaintext storage, and the user is told.
  * Wayland tray support varies, so the app falls back to a window.
  * WebView2 missing on Windows 10: the NSIS bootstrapper downloads it from Microsoft. The download page says so, and it is not done in Tor mode.
  * The claim poller survives restarts and stops at 48 h.
  * Notifications never contain file names unless the user allows it, because notification text can sync to other devices.
* **Gate:**
  * Unit tests for the poller schedule (5 min, 48 h, `partially_paid`), the deep-link parser (the fragment is never forwarded) and the keychain wrapper (against a mock).
  * A Tauri IPC allowlist test.
  * A written manual QA checklist run on Windows 11, Windows 10, Ubuntu 24.04 (GNOME, Wayland) and Fedora or KDE (X11), recorded in PROGRESS.
* **As built:**
  * **Where things live** (differs from *Files* above):
    * `os-integration`: `deeplink` (arguments and links), `keychain` (a `SecretStore` trait, the system store, a mock in tests), `claims` (the poller's schedule as pure functions), `notify` (notification text), `inhibit` (sleep) and `shell` ("Send with darkp2p" entries).
    * `app`: the tray (`tray.rs`) and single instance live here, because both are Tauri plugins or APIs. `session.rs` is the CLI's room driver kept running (queue, history, chat, privacy switches); `pro.rs` reads the checkout and claim answers; `qr.rs` is a Rust port of the page's 4.D encoder and matches all of `test/vectors/v3.json`'s QR vectors (the `qrcode` crate chose other masks for 7 of 15).
    * `transport::http`: a small HTTP/1.1 client over the signaling dialer (direct or SOCKS5h, rustls), for `/api/checkout` and `/api/claim` only. Responses are capped at 64 KiB.
  * **Tauri 2.13** with the single-instance (deep-link feature), deep-link, notification, dialog and opener plugins. There is no bundler: the window is plain `ui/{index.html,app.js,style.css}` with `withGlobalTauri`, a strict CSP (`script-src 'self'`, no inline script or eval, `connect-src` IPC only) and `freezePrototype`.
  * **IPC allowlist:** the 22 commands are listed once in `src/command_names.rs`. `build.rs` makes an `allow-<name>` permission of each, and `capabilities/main.json` grants exactly those plus event listening, to the `main` window only. A test checks that list against the `#[tauri::command]` functions, `generate_handler!` and the capability file, that no other capability file exists, and the CSP.
  * **Links:** `darkp2p://<host>[:port]#<room>:<key>` maps to `https://` (`http://` for `.onion`, `127.0.0.1` and `localhost`); pasted `https://` links work too. Every link, from a click, a second launch, `darkp2p open` or a paste, is held until the user answers "Join a darkp2p room on <server>?". The scheme is registered at run time on Linux and Windows (D5's installers will register it too).
  * **CLI:** `darkp2p open <link> | <path>...` starts the sibling `darkp2p-app`, which hands over to the running one. `send` and `receive` stay headless.
  * **Keychain:** Windows Credential Manager through `keyring` 3; on Linux the Secret Service through `dbus-secret-service` 4 over libdbus (which the webview already links), with a plain session: any process of the user can read the item through the API anyway, and the encrypted session would add a second set of crypto crates. With no Secret Service, the token and a pending claim are kept in memory (at most 8 tokens) and the Pro panel says so; nothing is written to disk.
  * **Claim poller:** the claim is saved before the invoice opens. It is polled every 5 minutes (or the server's `Retry-After`, up to 1 h) until 48 h after the checkout, across restarts; `partially_paid` is told once per run of the app. In Tor mode the invoice link is shown to copy, not opened in the clearnet browser, and claims go over Tor.
  * **Close and tray:** with a tray, closing hides the window and transfers go on (Quit is in the tray menu). Without one (GNOME Wayland without AppIndicator), closing during a transfer minimizes instead.
  * **Sleep:** `keepawake` (`SetThreadExecutionState` on a dedicated thread; logind on Linux), falling back to `systemd-inhibit`. If neither works, the log says the computer may sleep.
  * **Notifications** only while the window is not in front, and with no file names unless "Show file names in notifications" is on.
  * **"Send with darkp2p"** is installed per user from Settings (`HKCU` verb for `*` and `Directory`, a Send To shortcut; a Nautilus script and a Dolphin service menu under `$XDG_DATA_HOME`). D5's packages add the system-wide copies.
  * **`cargo deny` exceptions** (in `deny.toml`, with reasons):
    * RUSTSEC-2026-0370, 0371 and 0372: `zvariant`, `zbus_names` and `zvariant_derive` are unmaintained (merged into zbus 6). They come through zbus 5 in Tauri's plugins and `keepawake`.
    * `sha2` 0.11 and `digest` 0.11 are allowed beside 0.10: Tauri 2.13's `wry` and `tauri-codegen` hash Tauri's own assets with them. `protocol`'s `sha2` 0.10 remains the only one that touches files, keys or frames. Tauri 2.12 was tried and has the same codegen dependency plus an unmaintained `proc-macro-error`.
  * **Not done in D4:** the WebView2 bootstrapper (D5's NSIS installer) and the manual QA run (`docs/improvements/D4-QA.md`), which needs the four desktops.

### Phase D5: Packaging and release pipeline
* **Goal:** signed, checksummed artifacts from a tag, with no hand steps.
* **Deliverables:**
  * A GitHub Actions matrix on `windows-latest` and `ubuntu-22.04` (for the glibc baseline), building NSIS and MSI, AppImage, `.deb` and `.rpm`, plus a `PKGBUILD` template.
  * Fixed artifact names, `SHA256SUMS.txt`, minisign and optional GPG signatures, and the updater `.sig` files and `latest.json`.
  * A release draft with the CSP hash of the web page (Phase 6.E) and the SHA-256 of every artifact.
  * `scripts/publish-desktop.sh`: verifies the signatures against the pinned public keys, uploads to the Droplet with rsync over SSH into a new version directory, then switches `latest.json` last, atomically.
* **Files:** `.github/workflows/desktop-release.yml`, `desktop/app/tauri.conf.json` (bundle section), `desktop/packaging/{nautilus,dolphin,aur}/*`, `scripts/publish-desktop.sh`.
* **Edge cases:**
  * CI never holds the release key unless decision D-3 says so.
  * A failed or partial upload never becomes the `latest.json` target.
  * The version must increase.
  * AppImage needs FUSE or `--appimage-extract-and-run`.
* **Gate:**
  * Install smoke tests in CI: Windows silent install (`/S`, `msiexec /qn`) then `darkp2p --version`; `.deb` in a clean Ubuntu container and `.rpm` in Fedora; the AppImage run with `--appimage-extract-and-run --version`.
  * A verification step that recomputes and checks every checksum and signature.
  * A reproducibility check: two builds of the `.deb` compared.
* **As built:**
  * **Tags:** desktop releases are tagged `desktop-vX.Y.Z`, apart from the server's `vX.Y.Z`. The version lives in `desktop/Cargo.toml` (`[workspace.package]`) only: `tauri.conf.json` no longer has one and takes Cargo's. The tag must match it, be on `main`, and be newer than every earlier `desktop-v*` tag.
  * **Workflow** (`desktop-release.yml`): `meta` (version and checks) → `build` (Windows; Ubuntu 22.04; and the `.deb` again on a second runner) → `reproducible`, `smoke-windows`, `smoke-linux` → `release`. The same jobs run on every pull request that touches the packaging, where `release` is replaced by `assemble-dry-run`: throwaway updater and release keys, the full sign, verify and publish path against a local directory, and a tampered `.deb` that must be refused.
  * **Scripts** in `desktop/packaging/`: `build.sh` (one OS's installers under fixed names), `normalize-deb.sh`, `assemble.sh` (updater `.sig` files, `latest.json`, the PKGBUILD, `SHA256SUMS.txt`), `verify.sh` (shared by the workflow and the publish script), `smoke-linux.sh`, `names.sh`. `scripts/publish-desktop.sh` as planned; its target `local` runs on the Droplet itself or in the dry run.
  * **Names:** `darkp2p-X.Y.Z-windows-x64-setup.exe`, `-windows-x64.msi`, `-linux-x86_64.AppImage`, `-linux-amd64.deb`, `-linux-x86_64.rpm`, `-PKGBUILD`, each installer's `.sig`, `latest.json` and `SHA256SUMS.txt`.
  * **Contents:** every package carries the app (`darkp2p-app`) and the CLI (`darkp2p`, a Tauri sidecar from `packaging/tauri.release.json`, so plain `cargo build` needs no CLI binary). The app answers `--version` before it opens anything, for the AppImage check. Windows: NSIS per user (`%LOCALAPPDATA%\darkp2p`) and MSI per machine, both with the WebView2 bootstrapper (silent download) and the `darkp2p://` handler; "Send with darkp2p" comes from `packaging/windows/hooks.nsh` (HKCU) and `send-with.wxs` (HKLM), with the same verb as the app's Settings switch so it never shows twice. Linux: the `.deb` and `.rpm` add the `darkp2p://` handler, the Dolphin service menu under `/usr/share/kio/servicemenus/` (same file name as the per-user one, which overrides it) and a nautilus-python extension (recommended dependency), since Nautilus has no system-wide scripts folder; the extension stays quiet when the per-user script exists.
  * **The Settings switch and the installers' entries:** they are on after install, and the switch shows them as on. Off hides them for that user only (`shell.rs`): an HKCU `LegacyDisable` over the MSI's HKLM verb (the NSIS verbs are the user's own and are removed), and on Linux a hidden user Dolphin entry under the system one's name plus `$XDG_DATA_HOME/darkp2p/file-manager-off`, which the Nautilus extension honours. On again lifts both. The switch no longer needs the Send To shortcut to show as on on Windows, since the installers do not add it.
  * **Signing** (D-2, D-3): no Authenticode. Each installer gets a Tauri updater signature with the app version bound into its trusted comment (`signer sign --app-version`); the key is only in the `desktop-release` environment. CI writes `SHA256SUMS.txt` unsigned, and the release is a **draft**. The maintainer signs `SHA256SUMS.txt` offline (minisign, optionally GPG), and `publish-desktop.sh` refuses to upload without that signature verifying against `desktop/packaging/keys/release.pub`. The keys are not in the repository yet: `desktop/packaging/keys/README.md` says how to make them, and the release job stops while `updater.pub` is missing.
  * **Reproducibility:** `SOURCE_DATE_EPOCH` is the commit's time. Tauri's bundler stores each file's own mtime in the `.deb`, so `normalize-deb.sh` rebuilds it with `dpkg-deb` (times clamped, names sorted, root owner). The AppImage, `.rpm`, NSIS and MSI are not compared.
  * **NSIS then MSI:** Tauri's NSIS uninstaller keeps the install folder in `HKCU\Software\darkp2p\darkp2p` unless "delete app data" is ticked, and the MSI reads it, so an MSI after an NSIS install goes to `%LOCALAPPDATA%\darkp2p` instead of Program Files. The download page (D6) should steer people to one installer; the Windows smoke job runs the MSI first, on a clean machine.
  * **Left to D6, done there:** the onion `latest.json` and compiling `updater.pub` into the app. Tauri's bundler also adds its own hash-pinned `libgsttauriasset.so` GStreamer plugin to the Linux packages, with no switch to leave it out; darkp2p plays no media through `asset://`.

### Phase D6: Distribution on darkp2p.com, updates, and the onion mirror
* **Goal:** people can download, verify and update from the site, over clearnet and onion.
* **Deliverables:**
  * The Caddy `/downloads/*` route with its bind mount, and the internal `:8081` onion listener with the `torrc` change.
  * `public/download.html`:
    * OS detection from `navigator.userAgentData` or the user agent, with every link listed anyway;
    * SHA-256 instructions (PowerShell `Get-FileHash`, `sha256sum -c`) and `minisign -V`;
    * the key fingerprint;
    * SmartScreen notes and `chmod +x` for the AppImage;
    * no third-party resources, and a CSP like the other pages.
  * The page goes in `SITE_PAGES` and the sitemap.
  * The in-app updater as decided in D-3.
  * The `DOWNLOADS_UPSTREAM` redirect option.
* **Files:** `Caddyfile`, `docker-compose.yml` (mount and onion listener), `tor/torrc`, `public/download.html`, `server.js` (`SITE_PAGES` only), `README.md` (deployment and verification), `test/static.test.mjs`.
* **Edge cases:**
  * The trust anchor stays on darkp2p.com when binaries are redirected.
  * Range requests and resumed downloads.
  * Caddy memory under parallel downloads.
  * Onion users get onion links only.
  * The download page must not leak the visitor's OS choice anywhere: detection is local.
* **Gate:**
  * The standard gate, plus `caddy validate`.
  * A compose smoke test: `curl` of `/downloads/latest.json` and an artifact through Caddy and through the internal onion listener, then signature verification of the fetched `SHA256SUMS.txt`.
  * An updater end-to-end test against a local copy of the layout: it updates n−1 to n, and refuses a bad signature, a downgrade and a truncated file.
  * Caddy's memory measured during 50 parallel 15 MB downloads and recorded in PROGRESS.
* **As built:**
  * **Caddy** (`Caddyfile`): one `(downloads)` snippet, imported by the site and by the onion listener. `file_server` on the read-only mount `${DOWNLOADS_DIR:-/srv/darkp2p-downloads}` → `/srv/downloads`; no listing, dot names answer 404, fixed content types, `nosniff`, `no-cache` except under `/downloads/vX.Y.Z/`.
  * **Onion listener:** `http://:8081`, on the compose network only. tor's PROXY line is required (`fallback_policy require`, no `allow` list, which would make it optional). Everything but `/downloads/` goes to `darkp2p:3001` with a PROXY line of Caddy's own that carries the circuit address on, one upstream connection per request (`keepalive off`), so `server.js` is unchanged and limits each circuit as before. `/downloads/latest.json` is `latest.onion.json` there when the publish script wrote one (`ONION_HOST=… scripts/publish-desktop.sh`). `tor/torrc` points at `caddy:8081`; tor must be restarted when caddy is recreated, no longer when darkp2p is.
  * **`DOWNLOADS_UPSTREAM`:** a Caddy environment value. The installers under `/downloads/vX.Y.Z/` (`.exe`, `.msi`, `.AppImage`, `.deb`, `.rpm`) are redirected to `<value>/desktop-vX.Y.Z/<file>` on the public listener only; `latest.json`, `SHA256SUMS.txt*`, the `.sig` files, the PKGBUILD, the keys and the onion listener are not. The updater follows such a hop only to `https`, at most three times; the signature check is what makes the bytes trusted.
  * **`/download`** (`public/download.html`): the one content page with a script. It reads `/downloads/latest.json`, takes only the version from it and builds every link from the fixed names, so the files always come from the page's own origin (onion on the onion service). The system guess stays in the page. Without JavaScript the page links to `/downloads/`, a plain list that `publish-desktop.sh` writes. The key box says that no release is signed yet; a test fails as soon as `release.pub` is pinned and the page and README do not print it.
  * **Updater** (`desktop/app/src/update.rs`): Tauri's updater plugin (`rustls-tls` only, no system proxy), with `requireSignedVersion`. The manifest address is fixed (`https://darkp2p.com`, or the onion address from `packaging/keys/onion-host` in Tor mode); in Tor mode every request goes through SOCKS5h with its own isolation credentials. Before any download the app checks that the manifest's URL is this version's file under `/downloads/` on the manifest's own origin. A redirect from there (`DOWNLOADS_UPSTREAM`) is followed only to `https`, at most three times. Check only when asked; "look at startup" is a first-run question and a Settings switch, off by default; a found version is announced, never installed on its own; no install while a room is open. A build without `packaging/keys/updater.pub` has no updater.
  * **Gate:** `scripts/downloads-smoke.mjs` (CI's Node job) is the `caddy validate` and compose smoke test; the updater end-to-end test is in `update.rs` (a local site, AppImage replace).
  * **Not done:** the keys and the onion address are not in the repository, so the updater is compiled out and `/download` shows no key until the maintainer adds them (`desktop/packaging/keys/README.md`). The plugin installs a `.deb` or `.rpm` through `pkexec`; that and the Windows installers' hand-over are not exercised by a test.

## D.5 Product and release decisions

**Decided (user, 2026-12-04):** all six defaults below were accepted. They are what Track D builds; reopening one needs a new decision recorded here.

* **D-1 Tor: embedded Arti or an external proxy in v1.** *Default:* an external SOCKS5h proxy in v1, auto-detecting `9050` (tor daemon) and `9150` (Tor Browser), with a field for another port. Arti stays behind a build feature until its onion-service client is proven against this server. It would add about 10 MB and a second Tor implementation to keep updated.
* **D-2 Windows code signing.** Azure Trusted Signing or an OV certificate, or unsigned with checksums and minisign. *Default:* unsigned for the beta, with the SmartScreen steps on the download page. Buy signing before 1.0, because unsigned installers keep warning until they build reputation.
* **D-3 Updater default and key custody.** *Default:*
  * The app checks only when asked, and offers "check at startup" as an opt-in on first run.
  * Signatures are verified, and the check goes over Tor in Tor mode.
  * The updater key is a CI secret limited to the `desktop-release` environment, with required reviewers.
  * The release key (`SHA256SUMS`) stays offline with the maintainer, who signs after checking CI's hashes.
* **D-4 Hosting: Caddy static volume or GitHub Releases.** *Default:* the Caddy static volume, keeping two versions. Switch binaries to the GitHub redirect when monthly egress passes half the Droplet's allowance. Manifests and keys always stay on darkp2p.com.
* **D-5 Folders.** An on-the-fly tar, which any browser receives, or a desktop-only `caps:["paths"]` extension that keeps the structure. *Default:* tar. It needs no extension, and the extension can come later as `chat` did.
* **D-6 WebRTC stack.** webrtc-rs (pure Rust, small) or Google's libwebrtc through bindings (closest to the browsers, but tens of MB and a C++ toolchain). *Default:* webrtc-rs, with the WebSocket relay as the fallback the protocol already has. Revisit if D2's interop runs show ICE or SCTP failures against Chrome or Firefox.
