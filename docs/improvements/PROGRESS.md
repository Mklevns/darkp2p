# Improvement progress

The plan is in [`PLAN.md`](PLAN.md). One entry per phase.

## Log

### Phase 0: Bound the server's memory on the signaling path (2026-12-04)
- **Tasks:** 0.A, 0.B, 0.C
- **Files changed:** `server.js`, `README.md` (config row, "Signaling limits" table, `stalls` description), `docs/improvements/PLAN.md` (new), `docs/improvements/PROGRESS.md` (new), `test/signaling-limits.test.mjs` (new).
- **Start gate:** `npm run check` PASS, `npm test` 191/191 PASS.
- **0.A queue cap:**
  - `sendJson` now refuses to send to a socket with more than `SIGNAL_QUEUE_CAP` (2 MB) queued. It terminates that socket, which frees the queue at once; a graceful close could not complete on a socket that is not reading.
  - The normal `close` path then runs `cleanupSocket`, and its peer gets `peer-left`.
  - Each such close counts towards `stalls`.
  - This covers every JSON message the server sends, not only forwarded signaling.
- **0.B caps on forwarded signaling:**
  - `MAX_SDP_BYTES` 32 KB (`sdp-too-large`).
  - `MAX_SDP_PER_PEER` 20 offers and answers per pairing (`too-many-sdp`). `sdpCount` resets wherever `candidateCount` does: on join, on a new pairing, and for the remaining peer on `leaveRoom`.
  - `MAX_CANDIDATE_BYTES` 2 KB over `candidate`, `sdpMid` and `usernameFragment` (`candidate-too-large`).
  - Every violation closes the sender with 1008, and the offending message is not forwarded.
- **0.C join deadline:**
  - `JOIN_TIMEOUT_MS` (env, 1000–120000, default 15000). A per-socket timer starts on connection and is cleared by the first `join` message of any kind, and in `cleanupSocket`. When it fires, the socket is closed with `1008 join-timeout`.
- **Tests (5, `test/signaling-limits.test.mjs`):**
  - **Paused receiver:** a receiver that stops reading while successive peers send their full per-pairing allowance is terminated, and the stall is counted. With `TRUST_PROXY=1` each peer uses its own `X-Forwarded-For` address, so the connection rate limit does not end the test early.
  - **SDP size:** an `sdp` at exactly 32 KB is forwarded, and 1 byte more closes the sender.
  - **SDP count:** 20 answers are forwarded and the 21st closes the sender. The count resets on a new peer.
  - **Candidate size:** a candidate at 2 KB is forwarded, and 1 byte more closes the sender.
  - **Join timeout:** fires on a silent socket, but not on sockets answered `full` or `invalid-room`, nor on joined ones.
  - Every test has a timeout. Every close wait gives up after 5 s, and every socket is terminated in `finally`, so a failing test cannot hang the runner.
- **Verified:**
  - All 5 tests fail against the previous `server.js`, run in a separate worktree of `HEAD`. Against it, the paused-receiver test pushed 62 MB into one socket's queue and that socket was still paired.
  - **Real browsers:** two headless Chromium pages ran against the new server through `test/interop/chromium.mjs`, with a 5 MB transfer over direct WebRTC and another over the forced WebSocket relay. Both hashes matched, neither page logged an error, and none of the new close reasons appeared in the server log. This run was a scratch script, not a committed test.
- **End gate:**
  - `npm run check` PASS.
  - `npm test` 196/196 PASS.
  - `npm run check:compose` PASS.
- **SKIPPED:** `./gradlew check`, because this phase does not touch `android/`. The Android interop tests send one offer or answer per pairing and join on open, so they stay within the new limits.
- **Open questions:**
  1. `SIGNAL_QUEUE_CAP` is a constant, not an env setting. The relay pauses senders at 512 KB queued, so a working receiver stays far below 2 MB. Make it tunable only if a real deployment shows a need.
  2. Memory is now bounded per socket (about 2 MB plus one message), not globally. 1000 connections × 2 MB is still above the 384 MB container limit in theory. Reaching it needs about 170 client addresses (6 sockets each) all paused at once. The aggregate limits in Phase 5 (5.H, 5.I) are the next layer.

### Phase 1: Link and file-name safety (web) (2026-12-04)
- **Tasks:** 1.A, 1.B, 1.C. Decision 1.A taken with its default (user, 2026-12-04): the fragment is removed from the address bar.
- **Files changed:**
  - `public/index.html`.
  - `public/how-it-works.html`, `public/security.html`.
  - `server.js`: `lastmod` of `/`, `/how-it-works` and `/security` only.
  - `README.md` (Architecture).
  - `docs/improvements/PLAN.md` (1.C wording).
  - `test/helpers/page.mjs`: `sessionStorage`, `performance`, `navigator`, and the hidden buttons.
  - `test/sharelink.test.mjs` (rewritten for the new behaviour).
  - `test/vectors/export.mjs`.
  - `test/filenames.test.mjs` (new).
- **Start gate:** `npm run check` PASS, `npm test` 196/196 PASS.
- **1.A link out of the URL:**
  - `initRoomAndKey` takes the room from the fragment. On a reload or back/forward visit (Navigation Timing `type`) it falls back to the tab's `sessionStorage['darkp2p_room']`. Otherwise it makes a new room.
  - The parsing is now `parseRoomFragment`, with the same rules as before.
  - The page no longer assigns `location.hash`. If the URL had a fragment, `history.replaceState` replaces it with `pathname + search`.
  - The payment-return cleanup now replaces the URL with `pathname` alone (before: `pathname#fragment`).
  - The fresh-visit check stops a tab that once had a room from reusing it when the user opens the bare address again.
- **1.B hostile names:**
  - `FileNames` (`safe`, `safeMime`, `extension`) is in the framing block. It ports `android/service/.../Files.kt` rule for rule, using Unicode property escapes for Java's character types and `isWhitespace`.
  - It is applied once in `onIncomingMeta`, right after `parseMeta`. Every later use (offer, logs, save picker, download name, Blob type) sees the cleaned values.
  - `parseMeta` is unchanged: its output is pinned by `v3.json` and ported in Android `:protocol`.
  - The offer reads `INCOMING FILE: <name> (type .EXT, … MB, …)`, or `no file extension` when there is none.
- **1.C clipboard and share:**
  - **Deviation from the plan:** instead of clearing after a minute, Copy reveals a **Clear clipboard** button, and the log says to clear it after pasting. A page cannot see what is on the clipboard without a permission prompt, so a timer could erase something the user copied since.
  - A **Share** button (`navigator.share({url})`) is shown only where the browser has it. A cancelled share sheet is not reported as an error.
- **`test/vectors/export.mjs`:** it extracted `initRoomAndKey` by regex, which now calls helpers outside it. It now extracts `parseRoomFragment`. `v3.json` is byte-identical: the drift test passes with no regeneration, so the Android link vectors are unchanged.
- **Tests:** 7 in `filenames.test.mjs` and 12 in `sharelink.test.mjs` (10 replacing 7, plus Copy/Clear and Share).
  - **Filename cases:** every Kotlin `FilesTest` case; long names with exact expected results (CJK, emoji, an over-long extension); 20 000 seeded random names; MIME types; extensions; `parseMeta` left as is.
  - **End to end:** two harness pages over a real server, where `../invoice-‮fdp.exe` with `text/html` arrives as `_invoice-fdp.exe`, `application/octet-stream`.
  - Against the previous page, 9 of the new and changed tests fail and the filename file fails to load (`FileNames` undefined). The 4 that pass cover unchanged behaviour.
- **Verified in headless Chromium** against a real server (scratch script, not committed):
  - a fresh page's URL has no fragment;
  - an opened link is removed from the address bar while the share box shows it;
  - a reload keeps the room, and a new visit in the same tab gets a new one;
  - a hostile name shows as `_invoice-fdp.exe (type .EXE, …)` and downloads under that name;
  - the Share button is hidden where `navigator.share` is missing;
  - there were no console errors.
- **End gate:**
  - `npm run check` PASS.
  - `npm test` 206/206 PASS.
  - `npm run check:compose` PASS.
- **SKIPPED:** `./gradlew check`, because `android/` is unchanged and `v3.json` is unchanged.
- **Open questions:**
  1. Browsers record a link's visit before any page script runs, so a link someone *opens* stays in their browsing history. The security page now says so. The only full fix would be a link format the browser never records, such as one the user pastes into the page instead of opening. That is a UX change, left for a decision.
  2. `sessionStorage` is written to disk by some browsers' session restore. Before this phase the key was in the URL, which they save as well, so nothing new is exposed.
  3. A Chromium "Duplicate tab" copies `sessionStorage` and the history entry. The duplicate would rejoin the same room, as it did before with the URL.

### Phase 2: Safety number (web and Android) (2026-12-04)
- **Tasks:** 2.A, 2.B, 2.C. Decision taken with its default (user, 2026-12-04): 6 digits in two groups of 3. The user also asked for the desktop client to be added to the plan: see "Track D" in `PLAN.md`.
- **Files changed:**
  - Web:
    - `public/index.html`;
    - `public/security.html`;
    - `README.md` (wire-format section).
  - Tests:
    - `test/sas.test.mjs` (new);
    - `test/caps.test.mjs`;
    - `test/vectors.test.mjs`;
    - `test/vectors/export.mjs`;
    - `test/vectors/v3.json` (new `sas` group only);
    - `test/helpers/page.mjs`.
  - Android:
    - `:protocol`: `Sas.kt` (new), `Ctrl.kt`, `Frames.kt`, `RoomMachine.kt`, `RoomTypes.kt`;
    - `:app`: `RoomTexts.kt`, `RoomScreen.kt`, `strings.xml`;
    - `:service`: `RoomController.kt` (attention notice);
    - tests: `SasTest.kt` (new), `RoomHarness.kt` (relay tamper hook), `AppLogicTest.kt`.
  - Docs: `docs/android/TECHNICAL_DESIGN.md` (§1.10, new §1.11), `docs/improvements/PLAN.md`.
- **Start gate:** `npm run check` PASS, `npm test` 206/206 PASS, `npm run check:compose` PASS.
- **Deviation from the plan, commit and reveal:**
  - The plan derived the number from the session nonces alone. Someone in the middle chooses one of the nonces in each half of the attack, so they could try nonces until both halves give the same six digits (about 10⁶ HKDF calls, well under a second).
  - So each hello now commits to a separate 32-byte SAS nonce (`sasCommit` = SHA-256(`"darkp2p/v3/sas-commit"` ‖ nonce)). The hello-ack reveals it (`sasNonce`) only after the peer's commitment has arrived, and never twice for one nonce. A reveal that does not match its commitment fails the session for good (`SafetyCheckFailed` until the next pairing).
  - The number: HKDF-SHA256(room key, salt = initNonce ‖ respNonce ‖ initSasNonce ‖ respSasNonce, info = `"darkp2p/v3/sas:"` + lowercase room ID). The first 4 bytes, big endian, mod 10⁶, are shown as `ddd ddd`. The room ID is in it, so a link altered only in its room ID also shows.
  - The new fields are optional, under `"caps":["sas"]`. A peer without them ignores them and shows *peer's app too old*; the v3 format is unchanged for it.
  - A session renewed by one side only (no fresh hello from the other) has no number: *reload both sides*.
- **Web:**
  - A badge next to the mode badge.
  - Log lines for a first number and for a changed number. A new pairing resets "changed".
  - `deriveSafetyNumber` and `sasCommit` are in the framing block, so the vectors exporter can run them.
- **Android:**
  - `Ctrl.Hello.sasCommit` and `Ctrl.HelloAck(sasNonce)`; the encoders keep the page's field order.
  - `Capabilities.SAS`, offered always: `["chat","sas"]` or `["sas"]`.
  - `RoomState.Ready.safetyNumber` (`Shown`, `PeerTooOld`, `Renewed`), a new `RoomState.SafetyCheckFailed`, and the notices `SAFETY_NUMBER`, `SAFETY_NUMBER_CHANGED` (detail: the digits), `SAFETY_NUMBER_PEER_TOO_OLD`, `SAFETY_NUMBER_RENEWED` and `SAFETY_CHECK_FAILED`.
  - The room screen shows the number in the status card. A failed check is an attention notice.
- **Tests:**
  - Node: 10 in `sas.test.mjs`:
    - the commitment and HKDF derivation against `node:crypto`;
    - two pages showing the same number over direct and over the relay;
    - a scripted peer with a correct reveal, with no extension, with a wrong reveal (fails), with no reveal, and the rehello case;
    - a link altered in transit, which gives different numbers on each side.
  - The `vectors.test.mjs` check against `node:crypto`; `caps.test.mjs` updated for the page's new hello.
  - Kotlin: 7 in `SasTest`:
    - every `sas` vector, including the page's exact hello and hello-ack text;
    - the number format and the room-ID dependence;
    - decoding older messages;
    - two machines showing the same number (direct, relay, without chat);
    - a relay that rewrites a reveal makes the receiver fail and stay failed;
    - a peer stripped of the extension gets no number, and files still flow;
    - no reveal goes out before the peer's commitment.
- **Verified in headless Chromium** against a real server (scratch script): both pages showed the same number (direct `617 622`, relay `194 389`), and a 1 MB file arrived with a matching hash and no errors.
- **End gate:**
  - `npm run check` PASS.
  - `npm test` 217/217 PASS.
  - `npm run check:compose` PASS.
  - Android: `:protocol:check` PASS (75 tests, 0 failures). `checkModuleGraph`, `checkProtocolPurity`, `checkForbiddenApis`, `checkDependencies`, `checkTests` and `checkStructure` PASS.
- **SKIPPED:** the Android SDK modules (`:transport`, `:storage`, `:service`, `:app`), because this container has no Android SDK. Installing one meant accepting Google's SDK licences, which was not approved here. These still need `./gradlew check`:
  - the `:app` and `:service` edits (`RoomTexts`, `RoomScreen`, strings, `AppLogicTest`, the attention set);
  - `:transport`'s `InteropTest`, which runs the real page against the app and would exercise the SAS fields live.

  CI runs all of it on the push.
- **Open questions:**
  1. The safety number does not help against someone who has the real link *and* controls the signaling server: they can join both seats with the real key and pass every frame through. The security page and README say so.
  2. The badge says *reload both sides* after a one-sided renewal. A transport switch makes both sides send a new hello, so both reveal fresh nonces. How often a one-sided renewal happens in practice has not been measured. Answering every new peer hello with a fresh hello of our own would remove it, at the cost of more renewals.

### Phase 3: Web reliability and accessibility (2026-12-04)
- **Tasks:** 3.A–3.F. Track D decisions D-1 to D-6 were all accepted with their defaults (user, 2026-12-04), and `PLAN.md` D.5 now records that.
- **Files changed:**
  - `public/index.html`, `public/how-it-works.html`, `public/security.html`, `README.md` (Hide my IP).
  - `docs/improvements/PLAN.md`.
  - `test/helpers/page.mjs`: `setAttribute`, `focus`, `activeElement`, `location.reload`, `pasteHash`, `window.confirm`, `blockStorage`, `setHideIp`, window drag events, and `localStore`.
  - `test/interop/chromium.mjs`: keyboard helpers.
  - `test/reliability.test.mjs` (new), `test/browser.test.mjs` (new).
- **Start gate:** `npm run check` PASS, `npm test` 217/217 PASS, `npm run check:compose` PASS.
- **3.A drops:**
  - The window handles `dragover`/`drop` for file drags only. Dragged text and links are left to the browser.
  - A file dropped anywhere is sent like one dropped on the box. Before the key is verified it is refused with a log line instead of opening in the tab.
  - The box's own drag handlers were folded into these.
- **3.B leaving:** `beforeunload` asks while a send or receive is in progress, the receive including the offer stage. A leave confirmed through 3.C is not asked about twice.
- **3.C pasted links:**
  - On `hashchange` with a valid link to another room, the page reloads. The load path from Phase 1 reads the link and removes it from the address bar again, so all state starts clean.
  - The same room (any case) or a fragment that is not a room link is removed from the address bar, and the page stays.
  - During a transfer the page asks first. Declining keeps the room and removes the pasted fragment.
- **3.D OPFS and space:**
  - A finished OPFS download is no longer removed after 60 s. Its name goes on a list in `localStorage` (`darkp2p_opfs_done`, at most 64 entries). A later page load in any tab removes the listed files that finished more than an hour ago (`OPFS_DONE_GRACE_MS`); the hour protects a download another tab is still saving.
  - Without site storage, the existing 24 h stale-file sweep removes it.
  - Before an OPFS receive is offered, and again when Accept falls back to OPFS, `navigator.storage.estimate()` must show room for the file plus 1 MB. Otherwise the page declines with `size` and releases the prepared temp file.
  - With a save picker no check is possible: the disk is outside the browser's quota.
- **3.E settings and token:**
  - Hide my IP mid-room follows Android's `setPolicy`:
    - On: a non-relay WebRTC tunnel is closed and the room rejoined, and the page warns if the address was already shared.
    - Off: a relay or TURN-only connection is rejoined to try direct, with a warning that the address will show.
    - Without a peer the next pairing reads the box, so nothing happens.
  - **Behaviour change:** Hide my IP without Pro now uses the WebSocket relay instead of refusing to connect, as Android does and as Track D requires. The label, FAQ, README, how-it-works and security pages say so.
  - Saving or clearing a token always rejoins the room when a peer is there, whether or not storage works. During a transfer it says the token applies at the next join instead of cutting the transfer off.
- **3.F accessibility:**
  - The drop zone is `role="button"`, `tabindex="0"`, labelled by its text, with `aria-disabled` kept in step. Enter and Space open the picker.
  - `:focus-visible` outlines.
  - The log is `role="log"` with `aria-live="polite"`.
  - An offer is a labelled group that takes focus (not while the user is typing in a field); Tab then reaches Accept.
  - The Pro dialog focuses its close button, traps Tab and Shift+Tab, and returns focus on Escape, close or a backdrop click. The close button is labelled.
  - `shareUrl`, `proToken` and both progress bars are labelled.
- **Tests:**
  - 10 in `reliability.test.mjs`: pure OPFS-list and quota helpers; window drops; the leave warning; pasted links (same room, junk, a new room, during a transfer with the question declined and accepted); the OPFS download kept and later swept; the decline for space; Hide my IP without Pro and toggled mid-room; the token rejoin with and without storage, and during a transfer; keyboard and focus hooks and the markup.
  - Against the previous page the file fails to load (the new pure helpers are missing).
  - 2 in `browser.test.mjs`, in real headless Chromium: a file sent and accepted with the keyboard only, and the Pro dialog's focus trap and return. They are skipped where Playwright is missing; CI adds it in Phase 6.C.
  - The keyboard send waits until the drop zone is enabled and retries Enter. Under load a slow WebRTC attempt can fall back to the relay and briefly disable the box, and a stress run (5 copies at once) showed one miss before this change and none after.
- **Verified in headless Chromium** (scratch script): pasting a new room link into an open tab joined that room with no fragment left in the URL; a junk fragment was refused and the room kept; no page errors.
- **End gate:**
  - `npm run check` PASS.
  - `npm test` 229/229 PASS, including the Chromium tests.
  - `npm run check:compose` PASS.
- **SKIPPED:** `./gradlew check`, because `android/` is unchanged.
- **Open questions:**
  1. Windows 11 and some Linux desktops deliver drags from certain apps without `'Files'` in `types` until the drop. Those are left to the browser, as before.
  2. The OPFS grace time (1 h) is a guess at how long a browser can take to copy a very large file out. A file that big still takes up the origin's quota until a later visit.

### Phase 4: Web features (2026-12-04)
- **Tasks:** 4.A–4.G with both defaults: no service worker, and a handwritten QR encoder. Track D's D0 was held back at the user's request.
- **Files changed:**
  - `public/index.html`, `public/manifest.webmanifest` (new), `public/icon-192.png` and `public/icon-512.png` (new, rendered by `scripts/render-images.mjs`), `public/compare.html` and `public/how-it-works.html` (outdated sentences).
  - `server.js`: serves the manifest and icons, adds `manifest-src 'self'` to the page CSP, and bumps the compare `lastmod`.
  - `README.md`, `docs/android/TECHNICAL_DESIGN.md` (§1.10 and the D7 row), `docs/improvements/PLAN.md` (as-built notes).
  - `test/helpers/page.mjs`: a canvas recorder, `document.hidden`/`title`/`visibilitychange`, `window.Notification` and `window.focus`.
  - `test/vectors/export.mjs` and `v3.json`: a new `qr` group.
  - `android/protocol`: `QrVectorsTest`, with ZXing core as a test-only dependency.
  - `android/transport`: `InteropTest` now expects chat with the page (it asserted none). `Harness.kt` gains `WebPage.chat`, `chatLines` and `chatStates`, backed by a new `chat` command in `test/interop/peer.mjs` and `chromium.mjs`.
  - Tests: `test/caps.test.mjs` (chat), and new `test/transfers.test.mjs`, `test/qr.test.mjs` and `test/alerts.test.mjs`.
- **Start gate:** the tree was Phase 3's end state: `npm run check` PASS, `npm test` 229/229 PASS, `npm run check:compose` PASS.
- **4.A several files:**
  - The picker takes several files, and a drop takes them all. They are offered one after another, and the label shows how many wait (at most 100).
  - A declined or blocked file does not stop the rest. A cancel, an abort or a lost connection drops the rest with one log line.
  - The Pro dialog opens for a relay-blocked file only when nothing else is waiting.
- **4.B speed and ETA:**
  - Both sides show "512 KB of 1.0 MB • 256 KB/s • 2 s left".
  - The speed is measured over the last 3 s, at most 256 samples, and is shown only once 250 ms have passed. The line updates at most 4 times a second.
- **4.C faster sending:**
  - The sender reads 64 chunks (1,024,000 bytes) per `slice()` and keeps 8 frames encrypted ahead of the one being sent.
  - The frames on the wire are the same bytes as before: frame `i` is still seq `i+1`, and the page checks it.
  - A file that shrinks or fails to read mid-send aborts with `disk`.
  - Speed old vs new in a real browser was **not measured**.
- **4.D QR code:**
  - The encoder is about 250 lines in the framing block: byte mode, level M, versions 1–15 (up to 412 bytes; a share link needs 6–8). The mask is chosen by the standard penalty.
  - A "QR" button draws it on a canvas with a 4-module quiet zone. No image is requested, and the link is not logged.
  - Checked three ways:
    - ZXing 3.5.4's decoder reads all 15 vectors to the exact bytes at level M with **0 errors corrected** (`QrVectorsTest`, which runs here because `:protocol` is pure JVM).
    - A scratch run of 48 more cases across every version edge passed the same way.
    - ZXing's full detector scanned the canvas pixels rendered in headless Chromium back to the share link.
- **4.E background alerts:**
  - An offer or a chat message in a hidden tab puts a count in the title ("(2) New chat message — …"), which clears when the tab is shown again.
  - A notification appears only after the user ticks "Notify me…", which asks for permission. A refusal unticks the box. The choice is remembered only while the permission holds.
  - The notification says "A file is being offered" or "New chat message", never a file name or message text, because the system may keep its notification history.
  - A screen wake lock is held while a file is sent (the whole queue) or received after Accept, released when it ends, and taken again when the tab returns. A refusal is ignored.
- **4.F chat:**
  - The page's hello offers `["chat","sas"]` and implements TECHNICAL_DESIGN §1.10 exactly, so chat works page ↔ app and page ↔ page.
  - The chat box shows only when both sides offer it. Only the next frame number of the peer's single stream is accepted. At most 8 messages wait for a receipt, each is at most 8192 bytes, and on the relay a message is refused when it would leave less than 4096 bytes of budget.
  - When the session changes, unconfirmed messages are marked "not confirmed (connection renewed)".
  - Text is set with `textContent` and never logged. A refused chat frame never ends a transfer.
- **4.G installable:**
  - `manifest.webmanifest` (standalone, `start_url` `/`) and 192 and 512 px icons are served from memory like the other assets.
  - There is no service worker, so every start loads the current page from the server. A browser that requires a service worker before it offers "Install" can still add the page to the home screen.
- **Tests:** 229 → 250. caps has 4 chat tests (replacing the old refusal test), transfers 8, qr 4, alerts 5, static 1.
- **End gate:**
  - `npm run check` PASS.
  - `npm test` 250/250 PASS, including the Chromium tests.
  - `npm run check:compose` PASS.
  - `./gradlew :protocol:check checkStructure` PASS: the module graph, protocol purity, forbidden APIs, dependencies and tests checks, and all `:protocol` tests including `QrVectorsTest`.
- **SKIPPED:** the Android SDK modules (`:transport`, `:storage`, `:service`, `:app`), because this container has no Android SDK, as in Phase 2. Only `:transport`'s tests changed:
  - `InteropTest` now checks app ↔ page chat both ways, receipts on both sides, no chat text in the page's log, and the readiness flag `chat = true` with the page.
  - It is **not compiled or run here**; CI runs it on the push.
  - Its new driver command was exercised here instead: a Node page and a Chromium page chatted both ways through `peer.mjs`, with receipts and no errors.
- **Open questions:**
  1. The 1 MB read block and 8-frame lead were chosen, not tuned. Measuring them in Chromium and Firefox on a real link would show whether larger blocks help.

### Phase 5: Server hardening, second pass (2026-12-04)
- **Tasks:** 5.A–5.F and 5.I, with the defaults for 5.H–5.J. For 5.G the user left the old tokens to our discretion, since none were sold: only `v2.` tokens are accepted.
- **Files changed:**
  - `server.js`, `docker-compose.yml` (`ONION_PROXY_PROTOCOL=1`, `stop_grace_period: 30s`), `tor/torrc` (`HiddenServiceExportCircuitID haproxy`), `.env.example`.
  - `README.md`: settings, health and metrics, payments, token format and rotation, upgrade steps 8–10. `docs/improvements/PLAN.md` (decisions), `docs/android/TECHNICAL_DESIGN.md` (the join token shape).
  - Android: `RoomTexts.kt` (token shape and expiry), `AppLogicTest`; `VaultTest`, `ClaimsTest` and `ServerApiTest` fixtures moved to the v2 shape.
  - Tests:
    - `test/helpers/server.mjs`: `mintTestToken`, and `DRAIN_MS=0` by default. `test/interop/peer.mjs` gets the same.
    - New `test/helpers/ws.mjs`.
    - New `test/tokens.test.mjs` and `test/hardening.test.mjs`.
    - `baseline`, `claim`, `relay`, `static` and `compose` updated.
- **Start gate:** `npm run check` PASS, `npm test` 250/250 PASS, `npm run check:compose` PASS.
- **5.G tokens:**
  - The format is `v2.<key ID>.<expiry>.<signature>`. The key ID is the first 8 hex of HMAC(secret, `darkp2p/pro-token/key-id`); the signature is HMAC-SHA256 over `v2.<key ID>.<expiry>`.
  - `PRO_TOKEN_SECRET_PREVIOUS` keeps the previous secret's tokens valid while the current secret mints new ones.
  - The first format is refused, and the README upgrade step says how a self-hoster replaces any tokens they issued.
  - No revocation list and no per-token room limit (not in the default).
  - The Android app's shape check and expiry parser follow the new format.
- **5.A webhook:**
  - A per-client limit of 120 per minute (onion clients together 120) is checked before the body is read, so a refused client costs no parse and no HMAC. The answer is 429 with `Retry-After`, which NOWPayments retries.
  - IPN JSON nested deeper than 32 levels gets 400. The check is iterative.
  - The old recursive sort threw `RangeError` from a depth of 5,000 (checked); the test sends depths of 33, 10,000 and 30,000.
  - The claim, checkout and webhook limiters now share one fixed-window helper.
- **5.B relay fairness:**
  - A client bucket (IPv4 address or IPv6 /64) holds at most `MAX_RELAY_ROOMS_PER_CLIENT` (3) relay rooms. More get the existing `relay-busy`, which both clients already retry.
  - Free-room relay bytes are also charged to the sender's bucket over a rolling window (`RELAY_CLIENT_FREE_MB`, default 4 × the room cap = 200 MB, over `RELAY_CLIENT_WINDOW_HOURS` 24, in hourly slots, at most 20,000 buckets).
  - `ready`'s `wsRelayRemaining` is the smaller of the room's and the peers' remaining budget, so clients plan with the real figure and no client change is needed.
  - Pro rooms and onion clients are exempt.
- **5.C:** a checkout over the onion listener sets `success_url`/`cancel_url` to `http://<ONION_HOST>/`. The IPN URL stays clearnet.
- **5.D:** `Permissions-Policy` now also denies `payment`, `usb`, `serial`, `hid`, `display-capture`, `browsing-topics` and `interest-cohort`.
  - `bluetooth` is left out: Chromium logs "Unrecognized feature: 'bluetooth'" for it, checked in headless Chromium.
  - `screen-wake-lock` stays allowed, because the page uses it.
- **5.E drain:**
  - On SIGTERM the listeners stop accepting. Each room is closed at a random moment within `DRAIN_MS` (10 s), both peers together, with `1012 Server restarting`. Whatever is left is cut off 5 s later.
  - Compose's `stop_grace_period` is now 30 s.
  - The page and the app reconnect on any close with their jittered back-off, so no client change is needed.
- **5.F health and metrics:**
  - `/health` keeps `ok` as its first line, for the container healthcheck, then `connections:` and `relay:` as `low`/`high`/`full`. The levels are coarse on purpose: exact counts on a public, quiet server would show when one person connects.
  - Exact aggregate counters (Prometheus text) are on `127.0.0.1:METRICS_PORT/metrics` only. It is off by default.
- **5.I onion circuits:**
  - With `ONION_PROXY_PROTOCOL=1` (compose), the onion port is a TCP listener that requires tor's PROXY v1 line, up to 107 bytes and within 5 s, and hands the socket to the onion HTTP server.
  - Each circuit (its address, hashed with the boot salt and never logged) gets the clearnet per-client limits for connections, claims, checkouts and the webhook, under the existing shared onion totals.
  - `PROXY UNKNOWN` is the shared bucket. A missing or malformed line drops the connection.
- **Tests:** 250 → 263.
  - tokens: 3.
  - hardening: 6 (relay bytes per client, relay rooms per client, onion circuit limits, PROXY parsing, health and metrics, drain).
  - claim: 3 (onion return URL, webhook limit, deep JSON).
  - static: 1 (headers).
  - `/health` and compose assertions were updated.
- **End gate:**
  - `npm run check` PASS.
  - `npm test` 263/263 PASS.
  - `npm run check:compose` PASS.
  - `./gradlew :protocol:check checkStructure` PASS.
- **SKIPPED:**
  - The Android SDK modules, as before (no SDK here). The token-shape change in `:app` (`RoomTexts`, `AppLogicTest`) and the v2 fixtures in `:storage` and `:transport` tests are **not compiled or run here**; CI runs them on the push.
  - **Not tested against a real tor:** there is no tor binary here. The PROXY parser was written to the PROXY v1 spec, accepts any valid source address, and was tested with lines in the form tor documents (`PROXY TCP6 fc00:dead:beef:4dad::…`). After deploying, open the onion address once. If it fails, recreate `tor` and `darkp2p` together (upgrade step 9).
- **Open questions:**
  1. The relay byte allowance per client (200 MB a day by default) also applies to people behind one NAT, such as an office or a carrier, who share an address. Pro rooms are exempt, and `RELAY_CLIENT_FREE_MB=0` turns it off.
  2. Per-circuit limits slow down one Tor client but not a determined one: a new circuit is cheap. The shared onion totals remain the real ceiling.

## Phase 6: CI, supply chain and operations

- **Start gate:** `npm run check` PASS, `npm test` 263/263 PASS, `npm run check:compose` PASS.
- **6.A:** `.github/dependabot.yml`, weekly: npm, GitHub Actions (grouped), Docker (`/` and `/tor`), docker-compose, Gradle (`/android`).
- **6.B:**
  - `ci.yml`: top-level `permissions: contents: read`, `persist-credentials: false` on checkout, every action pinned by commit SHA with its version in a comment.
  - `npm audit --omit=dev` (0 vulnerabilities today).
  - Trivy scans the built image with the `aquasec/trivy` image pinned by digest; HIGH/CRITICAL with a fix fail the job.
  - The smoke test polls `/health` for up to 30 s and prints the container log on failure, instead of `sleep 2`.
  - `codeql.yml`: JavaScript (no build) and Kotlin (Gradle `:app:assembleFullDebug`), on push, pull request and weekly.
- **6.C:** `browser` job: `npm install --no-save playwright@1.63.0`, Chromium with its system packages, `node --test test/browser.test.mjs`. The android job runs `ChromiumInteropTest` the same way. Playwright stays out of `package.json`.
- **6.D:** `scripts/backup-onion-keys.sh backup|restore` and a README section.
  - Backup streams the three key files out of the `tor_data` volume as the `tor` user into a 0600 archive. It never overwrites an existing one.
  - Restore first checks that the archive holds exactly `hostname`, `hs_ed25519_public_key` and `hs_ed25519_secret_key`, all regular files, with a valid v3 hostname. It then stops tor, writes the keys as root, sets `tor:tor` ownership and 700/600 modes, and starts tor.
  - Checked against a stand-in tor container (Alpine, `tor` user, real compose volume). The secret key survived `docker compose down -v` byte for byte, and the ownership and modes came back right. Tested from another working directory too.
- **6.E:** `.github/workflows/release.yml` on `v*` tags.
  - It checks the tag against `package.json`, runs audit, check and tests, then builds and pushes `ghcr.io/<owner>/darkp2p:<version>` and `:latest` with OCI labels.
  - It runs `gh release create` with notes giving the image digest and the page's CSP hash.
  - New `scripts/page-hash.mjs`. README section "CI and Releases" covers how to cut a release. No tag was pushed.
- **Tests:** 263 → 266 (`test/scripts.test.mjs`: page hash; backup and restore through a stand-in `docker`; restore refuses bad archives without touching docker).
- **End gate:** `npm run check` PASS, `npm test` 266/266 PASS (including the 2 browser tests, run here against the local Playwright), `npm run check:compose` PASS. `android/` was not touched.
- **SKIPPED / NOT VERIFIED HERE:**
  - The image build and the Trivy scan could not run in this sandbox: its HTTPS proxy re-signs TLS, so `npm ci` inside the build and Trivy's database download both fail certificate checks. The pull request's CI run is the first real check of both.
  - The release workflow has not run; it needs a pushed tag.
  - Phases 0–4 were merged and ran CI through pull request #27. This pull request is the first CI run of Phase 5, including its Android SDK module changes (v2 token fixtures and `RoomTexts`).
- **Merged** `main` into the branch. It had gained the on-device emulator job (`android-device`) and a relay-handshake fix in `InteropTest`. The emulator job's actions are now pinned by SHA too (`android-emulator-runner` v2.38.0, `upload-artifact` v7.0.2).
- **First CI run (PR #30): Trivy failed the image**:
  - 7 HIGH findings in Alpine's busybox and ssl_client, fixed in `1.37.0-r32`.
  - Dozens in the npm and yarn shipped with the `node` base image (`tar`, `cross-spawn`, `brace-expansion`, ...).
  - None in `ws` or the server.
  - **Fix:** the `Dockerfile` now runs `apk upgrade` and deletes npm, npx, corepack and yarn after `npm ci`. The server only needs `node`, and nothing ran npm in the container.
  - **Checked locally**, with the sandbox CA as a build secret and the `apk` step left out because it cannot reach the Alpine mirrors here:
    - `ws` loads, and `/health` answers `ok`;
    - the healthcheck reports `healthy`;
    - Trivy reports only the 7 Alpine findings that `apk upgrade` removes.
- **Sourcery review on PR #30 (11 comments): what was changed.**
  - **Limiter (`allowInWindows`)** fixes three things:
    - It evicts only buckets whose window has ended, and refuses a new bucket while the map is full of live windows. Before, a flood of new keys could reset other clients' counts, including the shared onion total; onion circuits are cheap to create.
    - It checks every bucket before charging any, so a request refused by the shared onion total no longer costs the circuit its own quota.
    - The block is marked `darkp2p-limiter` and tested on its own (`test/limiter.test.mjs`, 4 tests; 3 of them fail on the old code).
  - **Other buckets:** connection buckets now prefer evicting one whose window is empty. Relay byte buckets prefer one whose 24-hour window has emptied, then fall back to the oldest. Refusing instead would let one holder of an IPv6 /48 deny free relay to everyone for a day.
  - **Pro token secrets:** two different secrets with the same 32-bit key ID now stop the server at startup. The docs say to keep `PRO_TOKEN_SECRET_PREVIOUS` for `PRO_TOKEN_DAYS`, not a fixed 30 days.
  - **Drain:** the docs say to raise `stop_grace_period` when `DRAIN_MS` is above 25 s.
  - **`backup-onion-keys.sh`:**
    - **Restore as the `tor` user.** Restore ran as root to chown. Under the service's `cap_drop: ALL`, root can neither chown nor enter tor's 0700 directory (confirmed in a container), so restore failed and left tor stopped. It now runs as `tor`.
    - **Safe swap.** Restore unpacks to a staging directory, swaps it in and keeps `hidden_service.prev`. It restarts tor however it ends, then checks that tor serves the archive's hostname.
    - **Archive check.** The archive check now also requires the hostname to encode the archive's public key.
    - **Lock and atomic backup.** `flock` serialises backup and restore. Each backup writes its own `mktemp` file and publishes it with a no-clobber hard link.
    - **Checked** against a stand-in tor service with `cap_drop: ALL` and `no-new-privileges`, using a real v3 key set: the key was restored byte for byte, with `tor` ownership.
  - **README upgrade step 2:** the one-time `chown` of the tor volume has the same capability problem. It now adds `--cap-add CHOWN --cap-add DAC_OVERRIDE --cap-add FOWNER`, checked in the same container.
  - **Release workflow:** the tagged commit must be on `main`. `:latest` moves only for the highest version tag. Runs are serialised, and the job uses a `release` environment, where an approval can be required.
- **Sourcery re-review.** Two comments on the earlier head were already fixed by the commit above: the backup temporary file and root under `cap_drop`.
- **New finding fixed:** `relayRoomsOfClients` counted the union of both peers' rooms, so two clients with 1 room each were refused a shared third room under a limit of 2. It also switched the room limit off with `RELAY_CLIENT_FREE_MB=0`.
  - It now counts each clearnet client's rooms on its own, takes the highest, and does not depend on byte metering.
  - New test in `hardening.test.mjs`; it fails on the old code. `wsPair` gained `headersB` to give the two peers different addresses.
- **Android CI on PR #30** (the first run with the SDK modules):
  - **`TorTest` (`:transport`):** it compared the whole `/health` body with `ok`. Phase 5.F added two level lines, so it now checks the first line, as the container healthcheck does. This was the only Android reader of `/health`, and it failed on every run; a later run only hid it because Gradle stopped at the `:app` failure first.
  - **`AppLogicTest` QR round trip (`:app`), flaky:**
    - The link is random, and ZXing's single-code reader misreads about 1 code in 150 rendered at 4 px per module. A run of data modules looks like a finder pattern and the reader picks the wrong three. Reproduced at 40 in 6,000, and the same with a 4-module margin.
    - `QrCodes.decode` now falls back to `QRCodeMultiReader`, which tries the other combinations of finder patterns. That also helps camera scans.
    - The test keeps a random link and adds two links that the single-code reader alone misreads.
    - Checked by compiling `QrCodes.kt` with Kotlin 2.4.21 against ZXing 3.5.4 here: 0 failures in 2,002 links, including those two. A blank picture still reads as null.
- **Copilot follow-up (2 comments):**
  - **Restore hostname:** restore now deletes the staged `hostname`, so the final check reads the one tor writes from the secret key it loaded, not the archive's copy. Checked against a stand-in that, like tor, writes `hostname` from the key it holds. A matching archive restores. A mismatched one is reported, with the old keys left in `hidden_service.prev`, and tor keeps running.
  - **Release queue:** the `concurrency` group is gone, because a group keeps only one pending run and a third tag would have dropped the waiting one. The build pushes only the version tag. A last step fetches the tags again and moves `:latest` (with `buildx imagetools create`) only if this is still the highest version.
- **CI on a7b4146:** `relay.test.mjs` "a sender that keeps sending far past the cap is closed with 1008" timed out after 25 s. It takes about 8 s here and in every other CI run (8,087 ms on the previous commit), and nothing it exercises changed in that commit.
  - It was not reproduced in 12 isolated parallel runs or 6 concurrent full-suite runs. Reading the pause/resume paths (rate throttle, receiver backpressure, peer leaving, idle expiry) turned up no way to leave the sender paused.
  - The test now reports, if it times out, the notices the sender got, its buffered bytes, its socket state and what the receiver received, so a repeat says where it stuck.
  - **Not resolved:** cause unknown.
- **Found while trying to reproduce it:** `test/scripts.test.mjs` failed when two suites ran at once, because the script's `flock` file in `/tmp` was shared ("another backup or restore is running"). Each test sandbox now sets its own `TMPDIR`. Three concurrent full runs: 271/271 each.
- **Copilot: onion HTTP timeouts (confirmed, fixed).** With `ONION_PROXY_PROTOCOL=1` the onion HTTP server never calls `listen()`; sockets are handed to it from `onionTcp`. Node starts the checks behind `headersTimeout` and `requestTimeout` only on `'listening'`, so unfinished onion requests never timed out: still open at 50 s, against 408 at 30 s on clearnet.
  - `onionTcp` now passes its `'listening'` on to the onion HTTP server.
  - Both servers check every 5 s (`connectionsCheckingInterval`), so the 15 s header limit applies within 20 s instead of up to 45 s.
  - New test in `hardening.test.mjs`: unfinished headers get `408` after 15–25 s on both listeners. It fails on the old code.
- **Copilot: `:latest` race.** Checking and then moving `:latest` within each release run was not atomic, so an older run could pass the check and move it after a newer one had. Moving `:latest` is now a separate `latest` job, serialized with `concurrency: release-latest`. It promotes the newest `vX.Y.Z` tag whose image exists, not the release that started it. A run GitHub drops from the queue, or one that runs last, therefore still leaves `:latest` on the newest published version, and version releases are never dropped.

## Phase D0: Desktop scaffolding and shared vectors (Track D)

- **Start gate:** `npm run check` PASS, `npm test` 272/272 PASS, `npm run check:compose` PASS.
- **Workspace** (`desktop/`):
  - `Cargo.toml` with the six crates (`protocol`, `transport`, `storage`, `os-integration`, `app`, `cli`), all `publish = false`, MIT.
  - Workspace lints forbid `unsafe` and deny `todo!`, `unimplemented!` and `dbg!`.
  - `rust-toolchain.toml` pins 1.97.0 with rustfmt and clippy. `Cargo.lock` is committed.
  - The crates have no dependencies yet. `cli` builds `darkp2p`, which answers `--version` and `--help` and exits 2 with usage otherwise; 3 integration tests.
- **Purity gate** (`desktop/scripts/check-purity.sh`):
  - It refuses I/O, runtime, network, TLS, OS-randomness, file and OS-integration crates in `protocol`'s normal and build dependency tree, and `std::net`, `std::fs`, `std::process`, `std::env` or `std::thread` in `protocol/src` (comment lines are skipped).
  - `--self-test` works on a copy. It requires exit status 1 (a finding), not 2 (cargo could not read the workspace), for a `tokio` dependency and for three std-import forms.
  - Two bugs in my first draft, caught by the self-test:
    - the tokio line was appended under `[lints]`, so cargo failed and the test passed for the wrong reason;
    - the doc comment that names `std::net` tripped the source check.
- **`deny.toml`:**
  - Permissive licences only. A scratch copy with webrtc, arti-client (onion-service-client), tokio-tungstenite (rustls), tokio-socks, keyring, zbus, tar, fs4 and tempfile added gave `licenses ok`.
  - All advisories fatal; OpenSSL and native-tls banned; one version of each crypto crate; crates.io only.
  - Checked on a scratch copy: a second `sha2` version and `openssl` each fail the check.
- **CI:** `.github/workflows/desktop.yml`:
  - Jobs:
    - fmt, clippy (`-D warnings`) and test (`--locked`) on `ubuntu-latest` and `windows-latest`;
    - `gates` on Ubuntu: purity gate, its self-test, and `cargo-deny-action` v2.1.5 pinned by SHA.
  - Runs on changes to `desktop/**`, `test/vectors/**` or the workflow itself, and weekly.
  - Read-only permissions, `persist-credentials: false`.
- **Dependabot:** `cargo` in `/desktop`, weekly.
- **Docs:**
  - `test/vectors/README.md` documents every group and field of `v3.json` and `android-v3.json`, with a wire summary (frame, AAD, keys, safety number), for a third implementation. Each claim about the data was checked against the files. Three were wrong in the first draft and were fixed:
    - type-byte flips also give `legacy` and `auth`;
    - `parseMeta` already sanitizes names and defaults `mime`;
    - the page uses `candidateExposesIp` for its IP badge, not to filter.
  - `desktop/README.md` covers the crates, the commands and the gates.
  - PLAN D0 "As built".
- **End gate:**
  - `npm run check` PASS, `npm test` 272/272 PASS, `npm run check:compose` PASS.
  - In `desktop/`: `cargo fmt --check` PASS, `cargo clippy --workspace --all-targets --locked -D warnings` PASS, `cargo test --workspace --locked` 3/3 PASS, purity gate and self-test PASS, `cargo deny check` (0.22.3) PASS.
  - `android/` was not touched.
- **CI on PR #30 (b7f10c9):** every job passed. That includes `desktop (ubuntu-latest)`, `desktop (windows-latest)` (the first Windows build; this sandbox is Linux), and `gates` (purity gate, its self-test, and `cargo-deny-action`).

## Phase D1: `protocol` crate at parity (Track D)

- **Start gate:** `npm run check` PASS, `npm test` 272/272 PASS, `npm run check:compose` PASS; the purity gate passes with the new crypto dependencies.
- **Primitives:**
  - hex and the page's lenient Base64URL (`atob` rules, padded by UTF-16 length);
  - a JSON parser and printer with `JSON.parse` and `JSON.stringify` semantics (see PLAN D1 "As built" for why not serde_json);
  - frame codec, HKDF keys and the transfer-key LRU;
  - control messages;
  - links and origins;
  - safety number, relay budget, reconnect backoff and candidate policy;
  - `RxStateMachine` and `TxWindow`.
- **Room machine:**
  - `room::RoomMachine` ports `RoomMachine.kt` handler by handler, with time and randomness injected through `RoomEnv`;
  - `signaling` ports the server messages;
  - `room::types` holds the inputs, effects, notices and states.
- **Bounded state** (RULES): seen IDs 64, ended IDs 16, inbound frames 256 data plus 32 control, chat receipts 8, reflexive addresses 16 per side, candidates 150 per pairing, key cache 8. Each evicts the oldest or refuses the newest, as on Android.
- **Logging** (RULES): every `Debug` that could carry a room ID, key, token, file name, chat text, SDP, candidate, TURN credential or file bytes prints `***` or a length; three tests check this.
- **Tests:** 101 in the workspace, all passing:
  - `vectors.rs` (14): every `v3.json` group but the traces, plus the constants;
  - `traces.rs` (2): every step and state of the 23 `rxTraces` and 24 `txTraces`;
  - `android_vectors.rs` (1);
  - `drift.rs` (2), the SHA-256 pins;
  - `room_machine.rs` (33), `chat.rs` (11), `sas.rs` (7), `robustness.rs` (8);
  - 20 unit tests in the crate; 3 `cli` tests.
- **Checks on the tests:**
  - Removing the relay charge in `send_frame` fails two machine tests.
  - A unit test of mine was wrong: it expected `"AQ I="` to decode. The page pads by length before `atob` drops the space, so it fails there too; the test was corrected, not the decoder.
- **Deferred:** `FileNames` moves to D3 (`storage`); PLAN says why.
- **End gate:**
  - `npm run check` PASS, `npm test` 272/272 PASS, `npm run check:compose` PASS.
  - In `desktop/`: `cargo fmt --check` PASS, `cargo clippy --workspace --all-targets --locked -D warnings` PASS, `cargo test --workspace --locked` 101/101 PASS, purity gate and self-test PASS, `cargo deny check` PASS.
  - `android/` was not touched.

## Phase D2: transport and live interop (Track D)

- **Start gate:** `npm run check` PASS, `npm test` 272/272 PASS, `npm run check:compose` PASS. PR #39 (D1) was green on Ubuntu and Windows.
- **Dependencies and the crypto rule:** webrtc-rs 0.21 is built on the 0.10 generation of RustCrypto, and `deny.toml` allows one version of each crypto crate. `protocol` therefore moved to `aes-gcm` 0.10.3, `hkdf` 0.12 and `sha2` 0.10. All of D1's tests and vectors pass unchanged. tokio-tungstenite is held at 0.29 (0.30 brings `sha1` 0.11). TLS is rustls on *ring*; aws-lc-rs carries OpenSSL-licensed C. The purity gate still passes: only `protocol` is held to it.
- **transport:** `endpoint`, `socks` (SOCKS5h with per-room isolation), `signaling` (WebSocket with `Origin`, the signaling caps), `relay` (ordered writer with `FrameSent`), `webrtc` (webrtc-rs peer, 1 MiB send-buffer backpressure, route from stats), `ice_filter`, and `runner` (`RoomSession.kt` in tokio).
- **cli:** `darkp2p link`, `send` and `receive`, with `--relay`, `--hide-ip`, `--no-webrtc`, `--tor`, `--socks`, `--token-file`, `--timeout` and `--control` (Hide my IP and Tor changed mid-room).
- **Bounded state** (RULES): inbox 1 024; updates 1 024; file-operation queue 1 024 (past it the operation fails); outgoing bytes per socket or DataChannel 16 MiB (past it the socket closes or the frame is dropped); pending remote candidates 200 (newer ones dropped); control lines 8. The server's signaling caps are kept on the client side.
- **Logging** (RULES): the CLI prints notice names, the transport, the safety number and counts, never a room ID, key, token or file name. `Debug` on transport types shows lengths or `***` for signaling text (SDP, candidates, the token), chat text, the Pro token and the Tor isolation value; two tests check this. The CLI's options have no `Debug` (the link holds the key).
- **Defect the gate found:** a CLI that exited after a direct transfer dropped its peer connection unclosed. The page kept the "tunnel still up" state until ICE consent expired, and the next pairing in that room waited. `Room::close` now closes each connection (at most 3 s) before signaling. The direct test then passed 3 runs of 3, and the whole file 2 runs of 2.
- **Tests:**
  - **Rust:** 118 in the workspace. transport 10 (endpoint, SOCKS exchange and isolation, refusals, relay queue cap, ICE filter, signaling budget, two `Debug` checks). cli 10 (arguments, control lines, safe names, part file commit and discard, exact reads, usage, refused links, `link`).
  - **Interop:** `node --test test/interop/desktop.mjs`, 13 tests, all passing. They cover direct, relay, Hide my IP with and without Pro, Tor through the SOCKS double, no UDP in Tor mode, onion refusal, the budget running out mid-file, `full`, `relay-busy`, a peer leaving during the handshake, mid-room Hide my IP and Tor, and the recorder's frame parser. CI runs them in the new `interop` job of `desktop.yml`.
- **Not done:** the CLI ↔ Android run. It needs the Android SDK, whose installation was declined here. PLAN D2 "As built" says what it takes.
- **End gate:**
  - `npm run check` PASS, `npm test` 272/272 PASS, `npm run check:compose` PASS.
  - In `desktop/`: `cargo fmt --check` PASS, `cargo clippy --workspace --all-targets --locked -D warnings` PASS, `cargo test --workspace --locked` 118/118 PASS, purity gate and self-test PASS, `cargo deny check` PASS.
  - `node --test test/interop/desktop.mjs` 13/13 PASS.
  - `android/` was not touched.
- **Review fixes (PR #39):**
  - `Debug` on D1 protocol types now shows no peer or room text. `ValidMeta` shows the size and chunk count only. `DecodedFrame` shows the payload length. `JsonValue`/`JsonObject` show their shape. `RoomLink` is `RoomLink(***)`. `Ctrl::Hello` shows the number of caps. Decline and abort reasons, and the server's `error` reasons, are named only when they are known words, otherwise `other`.
  - `js_number_to_string` breaks ties between two equally short digit strings toward the even digit, as ECMAScript does: Rust's `{:e}` gave `2.9802322387695313e-8` for 2⁻²⁵, V8 gives `…312e-8`. A run over 250 000 doubles against Node found 423 differences before the fix and none after it. Three of those cases are now unit tests.
  - The interop file's `Origin` regex escapes every regex metacharacter in the host (CodeQL).
  - Not changed: a malformed frame on the peer's chat stream still aborts an incoming file. The page and Android do the same, so changing only the desktop would break parity; this is left as a separate cross-client task.
  - Gates: cargo 122/122 with fmt, clippy, purity and deny; npm 272/272; interop 13/13.

## Phase D3: storage and transfer features (Track D)

- **Start gate:** passed on f9eb4bd before any change. npm 272/272, cargo 122/122 with fmt, clippy, purity (and self-test) and deny, interop 13/13. PR #39 was green on that commit.
- **storage** (`desktop/storage`): `names`, `hash`, `space`, `sink`, `source` and `tar`; PLAN D3 "As built" has the details. The CLI's file code is now a thin `TransferIo` over it.
  - **Dependencies:** `fs4` 1.1 for free space without `unsafe` (the workspace forbids it); `sha2` 0.10, the copy `protocol` already uses; getrandom. `fs4` brings a second `windows-link`, which `cargo deny` warns about and allows (not a crypto crate). `cargo deny check` passes.
- **cli:**
  - `send` takes folders, each sent as one `<folder>.tar`.
  - `receive --extract` unpacks received archives.
  - An offer that would leave under 64 MiB free is declined with `size`.
  - New stdout lines: `sha256 <hex>` for each file sent or saved, and `extracted n files`.
- **Bounded state** (RULES):
  - write buffer 1 MiB per incoming file, behind the D2 file queue (1 024 operations) and the credit window;
  - folder listings capped at 100 000 entries, 64 levels and 4 096-byte paths;
  - pax and long-name records capped at 64 KiB;
  - unpacked content capped at the archive's own size;
  - free-name attempts capped at 1 000.
- **Logging** (RULES): `Debug` on `PartFile`, `Saved`, `Source`, `TarSource`, `Extracted` and `StreamHash` shows sizes and counts only. The CLI never prints a name or a path; extraction errors carry no path.
- **Gate:**
  - **4 GB transfer** (release CLI, `DARKP2P_BIG_MB=4096`; persistent browser profile): CLI to page 256 s and page to CLI 65 s, both SHA-256 matching. The CLI's peak resident memory was 13 MB sending and 11 MB receiving, against a 150 MB limit.
    - The first run used a fresh browser context and failed. The page streamed into its private storage, which a fresh context keeps in memory with a small quota, and aborted with "Writing to disk failed". The CLI ended cleanly with `ReceiverAborted`.
    - The test now gives the page a profile on disk (`persistent: true` in `chromium.mjs`). CI runs the same test at 256 MB.
  - **10 001-file folder:** CLI to page, the browser's download is one archive that the system `tar` lists (10 001 files) and unpacks to the same tree, with the same SHA-256 as the CLI's. CLI to CLI with `--extract`, the same tree appears and no archive is left.
  - **Hostile names and tar traversal:** storage unit tests cover:
    - bidi and zero-width characters, `CON`/`nul.txt`/`COM¹`, trailing dots, separators;
    - `..`, nested `..`, absolute paths, backslash and drive paths, through pax as well;
    - symbolic and hard links, character devices, FIFOs, unknown types;
    - a bad checksum, an oversized pax size, a path past 64 levels.
    Each archive is refused and leaves nothing. Archives we build are also checked against the system `tar`.
  - **Full disk:** a part-file store that fails with `StorageFull` (unit), and end to end on a 640 MB tmpfs. A 512 MB file that would not leave 64 MB is declined, and the page shows "too large for the peer". Once there is room, the disk is filled as soon as the part file appears: the CLI ends with `ReceiveAborted`, the page logs "Receiver aborted … (disk)", and only the filler is left.
    - CI mounts the tmpfs through sudo, and `DARKP2P_REQUIRE_TMPFS=1` keeps that test from skipping there.
  - **Defect the gate found:** in the full suite, the page sometimes never learned of the CLI's `disk` abort and saw only "Send interrupted". The CLI exits as soon as the transfer is aborted. Closing its WebRTC connection aborted the DataChannel writer and closed the connection while the abort frame was still queued.
    - Fix: on a clean close, `PeerHandle::closed` now closes the frame queue. The writer finishes what is queued, and the task waits until the DataChannel has nothing outstanding before closing the connection, all within the existing 3 s close timeout.
    - The free-space and direct tests then passed 3 runs of 3, and the whole file passed (below).
  - **Long paths:** a unit test unpacks and re-reads a path of over 400 characters. On the Windows CI job that goes through the canonicalized `\\?\` destination.
  - **Not covered:** the CLI ↔ Android run (no SDK here, as in D2).
- **PR #39 merged before D3 was pushed.** The branch was restarted from `main` and D3 applied on top. It sits on Copilot's bounded DataChannel handoff (PR #40): extra channels are closed, and the one used is flushed before closing.
- **Copilot's second review of #39** (on f9eb4bd), checked against the code:
  - **Fixed by D3 itself:** the part file's cleanup on drop, removing the reserved name when the rename fails, and the derived `Debug` on the old `Part`.
  - **AES key schedule not wiped** (confirmed: `aes` 0.8.4 was built without `zeroize`). `protocol` now enables `aes/zeroize`. A test requires `Aes256: ZeroizeOnDrop`, and it does not build without the feature.
  - **Truncated names could end in a space or dot:** they are trimmed again after the cut, with two tests.
  - **`CliIo` derived `Debug`, with the destination path:** it now has its own `Debug`, with counts and redacted parts only, and a test.
  - **A WebRTC connection that failed to start was not closed:** it is now.
  - **Hide my IP changed during a transfer ended the CLI** (`SendInterrupted` and `ReceiveInterrupted` were fatal). An interrupted send is now offered again on the new connection, as after a Tor rejoin, and an interrupted receive keeps waiting. Aborts and declines still end the CLI.
    - New interop test, both ways: Hide my IP is turned on mid-file, and the file arrives over the relay with the same hash.
    - Against the CLI without the change, the test did not pass (the harness stopped it at its time limit).
- **End gate:**
  - `npm run check` PASS, `npm test` 272/272 PASS, `npm run check:compose` PASS.
  - In `desktop/`: `cargo fmt --check` PASS, `cargo clippy --workspace --all-targets --locked -D warnings` PASS, `cargo test --workspace --locked` 144/144 PASS (storage 21), purity gate and self-test PASS, `cargo deny check` PASS.
  - `test/interop/desktop.mjs` (debug CLI, `DARKP2P_REQUIRE_TMPFS=1`): 16/16 PASS in two full runs before the review fixes, and 17/17 after them (4 new in D3).
  - `DARKP2P_BIG_MB=4096` with the release CLI: PASS.
  - `android/` was not touched.
- **Review of PR #42** (Sourcery and Copilot on ab02b71; 23 comments, about 15 distinct findings), checked against the code:
  - **CI (Windows):** `system_tar_reads_the_archive` failed. Windows' tar read the bare ustar name `é ü.bin` in the console code page. A name that is not ASCII now also goes in a pax `path` record, which every reader takes as UTF-8; the same fix applies to the folders the page receives.
  - **Fixed:**
    - A listed file swapped for a symbolic link (or reached through a parent folder replaced by one) was read and sent. On Unix the opened file must have the listed device and inode; on Windows only the modification-time check below applies. A test swaps a file for a link to one outside the folder.
    - A same-size edit to a file in a sent folder went unnoticed. The modification time is checked as for single files.
    - Stale I/O jobs of an interrupted receive could write into, or delete, the retry's part file. `TransferProgress` now carries this side's transfer number (local only, not on the wire), and the CLI's and the app's part file is bound to it.
    - The folder scanner held a directory's whole listing before applying the 100 000-entry cap. It now counts while listing.
    - A file 64 folders down was sent but refused by the receiver; the scanner now counts the file's name as the receiver does.
    - Folders whose safe names are the same (`a?` and `a*`) were merged. Each folder of an archive now gets its own (`a_`, `a_ (2)`), with at most 100 000 folders and 16 MiB of names kept.
    - A name cut to 200 bytes could end as a device name (`CON` and spaces). The device-name check now runs after the cut.
    - On Linux and macOS an unpacked folder's final name is reserved with an exclusive `mkdir` before the rename, so it can no longer replace another process's empty folder. Windows' rename never replaces a folder.
    - A Unix name with `\` made the receiver refuse the archive; the sender writes `_` instead.
    - A global pax header with `path` or `size` is refused rather than ignored.
    - The free-space check used the offered name to decide whether a `.tar` would be unpacked; it now uses the name it is saved under.
    - Flushing a DataChannel on close is bounded at 2 s inside the 3 s close timeout, so the connection is always closed.
    - **Found by the interop run, not by the review:** leaving a room aborted the signaling sockets' writers at once. A relay frame still queued, such as a receiver's completion, could be lost, and the sender ended with `SentUnconfirmed` (the relay-budget test, once in a full run). Each writer now gets up to 2 s to write its queue and close the socket, as the DataChannel does since D3.
  - **Not changed** (replied on the threads):
    - A part file's commit renames over its own exclusive reservation; `std::fs::rename` replaces a file on Windows too, and the Windows job passes.
    - Free space that cannot be read does not refuse the file: some file systems cannot report it, and a full disk still aborts cleanly with `disk` (the D3 gate).
    - Names that are not UTF-8 are sent lossily rather than refused; unpacking never overwrites, so nothing is lost.
    - An empty file that grows after being listed is sent as listed.
    - A commit interrupted before the sender hears of it can be saved twice on a retry. The page and Android behave the same, so a change belongs to all three clients.
    - An `outstanding_bytes` error ends the flush: the channel is closed and nothing more can leave it.
  - **Gates:** cargo 152/152 for these fixes alone (8 new tests); with D4, 196/196.
  - **Second review round** (Copilot on 6e2ebbb; fixed on top of D4, in the CLI and the app alike):
    - `Room::close` now waits for the room's file worker, and the worker runs no job left queued once its room has closed. A Tor switch makes a new room whose transfer numbers start again while the CLI keeps its I/O state; a late write or commit from the old room could have hit the new room's part file.
    - A read left from an interrupted send could reach the retry's source and break its running SHA-256 (no `sha256` line). The hash now ignores a read past what it has hashed, so the retry's reads from offset 0 still make it whole.
    - An offer posted while the room had just stopped being ready (the peer left during a long folder scan) was ignored by the machine, and the send waited for its timeout. `Room::offer` now says whether the room took the file, was not ready, or refused it with a notice; a file not taken stays queued (the CLI keeps it open) and is offered at the next ready snapshot.
    - The top folder's own name now goes through `safe_component`, so a folder called `..\album` or `C:album` makes an archive the receiver extracts.
    - A name changed for the archive (a `\`, or not UTF-8) could equal a sibling's (`a\b.txt` and `a_b.txt`), and a standard extractor would overwrite one with the other. Names that need no change keep them; a changed one takes the first free `name (2)`.
    - **Left open for the maintainer:** a folder swapped for a link after the scan queued it and before it is listed is listed through the link. Closing that needs listing through no-follow directory handles on each platform.
  - **Third review round** (Copilot on 0301efd, the first review of the D4 app):
    - `Room::offer` could deadlock: the host waited for its answer while the loop waited for the host to take an update (a busy receive fills the 1 024-update queue). The answer is now an update of its own, `RoomUpdate::Offered`, in order with the others; the CLI and the app keep reading meanwhile and offer nothing else until it comes.
    - Answering the join prompt joined whatever link was waiting, which another deep link or paste could have replaced. Each waiting join has a number, the window answers by it, and an answer to a replaced join is refused.
    - Privacy switches went to the session as three commands with `try_send`, so a full queue could drop them while the setting was saved. They are now one `SetPrivacy`, queued with backpressure (outside the state lock). Clearing the queue, the extract setting, files, and token changes are queued the same way.
    - A token saved or cleared for the configured server was handed to the open room even when that room was on another server. It now reaches the room only if the room's server is the token's.
    - The invoice opened in the clearnet browser if Tor was turned on during the checkout; the Tor setting is now read just before.
    - A new download folder only applied to the next room; the open room now saves its next files there (a file being received stays where it started).
    - Relative `--send` paths from a second launch were read against the running app's directory; they are now resolved against the second launch's.
    - On Linux, a `systemd-inhibit` that exited at once (no logind, or refused) counted as holding the sleep lock. One that exits within 500 ms is now a failure, retried on the next change.
    - The privacy switches lived in the room panel, which a room that never started (Tor on, no proxy) never showed, so Tor could not be turned off, nor on before a first join. They are now a box of their own, always shown; a room that cannot start still shows (connecting) with Leave.
    - A drop of more than 1 000 items was cut to 1 000 silently; it is now refused whole with "send a folder instead", as a launch is.
    - `Source::open` opened anything that was not a folder, and a FIFO blocks until a writer comes. A FIFO, socket or device is now refused before it is opened.
    - Text inputs had `outline: none`, which beat the shared `:focus-visible` outline; removed.
    - A second checkout replaced the one stored claim, so a first invoice paid afterwards could not be collected. As decided by the maintainer, a checkout is now refused while a claim waits (until it is paid or its 48 hours pass), checkouts run one at a time, and the window disables the tier buttons meanwhile.

## Phase D4: desktop app and OS integration (Track D)

- **Start gate:** passed on ab02b71 (PR #42's head) before any change: npm 272/272, check and compose; cargo 144/144 with fmt, clippy, purity (and self-test) and deny.
- **os-integration:** `deeplink`, `keychain`, `claims`, `notify`, `inhibit`, `shell`; **transport:** `http` (checkout and claim over the signaling dialer, clearnet or SOCKS5h); **app:** the Tauri app (window, tray, single instance, deep links, notifications, drag and drop, claim poller); **cli:** `darkp2p open`. PLAN D4 "As built" has the design and where it differs from the plan.
- **Dependencies:** Tauri 2.13.0 with the single-instance 2.5.5, deep-link 2.6.3, notification 2.8.1, dialog 2.9.0 and opener 2.7.3 plugins; `keepawake` 0.6.1; `dbus-secret-service` 4.2.0 (Linux); `keyring` 3.6.3, `winreg` 0.56 and `mslnk` 0.1.8 (Windows); `tokio-rustls` 0.26 in transport. `cargo deny check` passes with three advisory ignores (unmaintained zbus 5 helpers) and a `skip` for `sha2`/`digest` 0.11 in Tauri's build-time asset hashing; PLAN D4 "As built" gives the reasons. The ubuntu CI job now installs WebKitGTK, GTK, AppIndicator, librsvg, libdbus and libxdo.
- **Bounded state** (RULES): send queue 1 000 paths (files waiting for a room too); finished-transfer list 50; session command channel 64; in-memory tokens 8; chat input 16 KiB; the window keeps 200 log lines, 200 chat lines and 200 undelivered chat IDs; HTTP responses 64 KiB, request bodies 1 KiB; settings file 16 KiB; keychain values 8 KiB; links 2 048 bytes; `--send` 1 000 paths.
- **Logging and storage** (RULES): the app writes no log file and prints nothing but a start failure. `settings.json` holds the download folder, switches, server and Tor port only. Tokens and the pending claim go to the system keychain or memory, never to disk. `Debug` on `JoinRequest`, `Alert`, `Response`, `CheckoutResult`, `Inner`, `AppState` and `SessionHandle` shows no link, token, name or path. Notifications carry no file name unless the user turns that on; the tray tooltip never does.
  - The deep-link plugin emits a `deep-link://new-url` event, with the link, to the app's own window. The window does not listen for it; nothing leaves the machine.
- **Tests:** cargo 204/204 with the three review rounds above (196 before the second, 199 before the third); D4 adds 44: os-integration 21 (poller schedule: 576 polls in 48 h, `Retry-After`, `partially_paid` once, expiry; deep-link parser: the fragment stays in the link and `server()` never has it; keychain against a mock, including no Secret Service and a damaged claim; notification text; inhibitor; shell entry contents), transport `http` 5, app 17 (IPC allowlist and CSP, QR vectors, settings, checkout and claim answers, session queue, wording, speed), cli 1 (`open`).
- **Run here** (Ubuntu container, Xvfb with a D-Bus session, no tray host and no Secret Service): the real app started and rendered; a second launch with a `darkp2p://` link handed over and the window asked before joining; `--send` while not in a room queued the file and sent it after joining. Against a local `server.js`, the CLI sent a 3 MB file to the app over direct WebRTC, and the app sent a file and a folder to `darkp2p receive --extract`; every SHA-256 matched. The Linux scheme handler (`darkp2p-app-handler.desktop`) was written on start. `cargo clippy` for app and cli also passes for `x86_64-pc-windows-gnu`.
- **Manual QA** (`docs/improvements/D4-QA.md`): **not run**. It needs Windows 11, Windows 10, Ubuntu 24.04 GNOME Wayland and Fedora or KDE X11 desktops, which this environment does not have.
- **Not covered:** the CLI ↔ Android run (no SDK, as in D2 and D3); the WebView2 bootstrapper (D5).

## Phase 7.A: Comparison page

- **Done 2026-12-05.** All 15 "Not verified" cells in `public/compare.html` now carry facts from each project's own site or repository, read on 2026-12-05: wormhole.app (home page, `/faq`, `/security`, `/roadmap`), toffeeshare.com (home page, `/faq`), FilePizza's README, and PairDrop's `docs/faq.md` and `docs/host-your-own.md`. Both columns stay; none was removed.
- The VERIFY comments and the unused `.unk` style are gone. The cells name their source page in text instead of linking it, because `test/static.test.mjs` rejects external URLs on content pages unless they are on its `ALLOWED_EXTERNAL` list. The sitemap `lastmod` for `/compare` moves to 2026-12-05.
- Tor Browser cells for FilePizza and ToffeeShare say "Not documented": neither project addresses Tor, and both send over WebRTC, which Tor Browser lacks (`/tor#webrtc`). The note under the table says that reasoning is ours.
- The stale branch `claude/upbeat-ptolemy-0imqt2` (9edec17) was not merged: it replaced the cells with "Check their docs" labels rather than facts. Its README and PROGRESS edits (relay caps, server-visible metadata) are outside 7.A and are left for their own change.
- **Gate:** `node --test test/static.test.mjs` 15/15, `npm run check`.

## Security audit #1 (Android): links and shares from other apps

- **Done 2026-12-05.** From a third-party audit: `MainActivity` is exported for `ACTION_VIEW` and `ACTION_SEND*`, acted on them before the app lock was passed, joined a default-server link with no question, and sent shared URIs straight to the open room (or the next one joined). `ContentFileStore.source` opened any URI, `file://` included, with the app's own rights. Any app on the device could make DarkP2P join a room of its choosing and send the app's private files there.
- **app:** links and shares that arrive while the app is locked are held (the latest only) and acted on after unlock. A room link from an intent always asks first (new "Join this room?" dialog; the other-server dialog is unchanged). Shared files never go to a room on their own: they wait, capped at 50, until the user taps "Send to this room" or "Discard" (room card and home screen). `join()` no longer sends waiting shares. The activity drops every intake intent it keeps, not only links.
- **service:** `SendableUris` (pure, tested): only `content://` URIs whose provider is another app's; this app's own authorities are refused by owner and by name. After opening, the descriptor's real path (`/proc/self/fd`) is checked against the app's data, device-protected and external app directories.
- **Tests:** `SendableUrisTest` (2 tests). The pure logic was compiled and run here with kotlinc 2.2.21. `npm run check` and `npm test` 272/272.
- **Not run here:** `./gradlew check` and the APK builds (no Android SDK: dl.google.com is not reachable from this environment). CI's `android` job is the gate. Not exercised on a device.

## Security audit #2 and #15 (Android): onion drop server

- **Done 2026-12-05.** From a third-party audit of `FileDropServer` (the onion file drop). Only someone with the drop link (onion address and token) can reach it, so these are Medium, not High.
- **#2, one download:** downloads ran in parallel (up to four), so a link could fetch the file more than once before the first one counted as delivered. A download now holds a slot from before the file is opened until it ends; a parallel one gets 503, and one that starts just after a delivery gets 410. The page and HEAD are unaffected.
- **#2, slow clients:** the request head had a 60 s timeout per byte and no overall limit, and the worker queue was unbounded. The whole head must now arrive within 15 s (`HEAD_DEADLINE_MS`; 400 otherwise), and the four workers have a queue of 8: further connections are closed at once.
- **#15, unreadable file:** `DropFile.open` throwing `SecurityException` (a revoked grant) escaped the worker, which on Android ends the process. The file is now opened before the response head is written; `IOException` or `SecurityException` there is a 500. Any other `RuntimeException` in a worker is caught too.
- **Tests:** `FileDropServerTest` 10 (4 new: parallel download refused, trickled head cut off, queue overflow closed, unreadable file is a 500). Compiled and run here with kotlinc 2.2.21, all passing on six runs. `npm run check`, `npm test` 272/272.
- **Not run here:** `./gradlew check` (no Android SDK in this environment); CI's `android` job is the gate.

## Phase D5: packaging and release pipeline (Track D)

- **Done 2026-12-05**, by the pull requests that added `.github/workflows/desktop-release.yml`, `desktop/packaging/` and `scripts/publish-desktop.sh`. What was built is under "As built" in `PLAN.md`, Phase D5. This entry was added with D6, which found none here.
- **Keys, 2026-12-06:** both keys are in `desktop/packaging/keys/`, so a release can be cut. The updater key (Tauri, minisign format, key ID 80595B4E3965CC90) is compiled into the app; its private half is the `TAURI_SIGNING_PRIVATE_KEY` secret of the `desktop-release` environment, which the maintainer created. The release key was added the same day (minisign Ed25519, key ID 9F7B8A08CD41F75E), and is printed on `/download` and in the README. The maintainer's first key was SLH-DSA (minisign 2.0's default), which minisign 0.11 in Ubuntu and Debian, and so CI, cannot verify; it was replaced with an Ed25519 key (`minisign -G -E`).

## Phase D6: downloads on darkp2p.com, updates and the onion mirror (Track D)

- **Done 2026-12-06**, except the parts of the gate that need Docker (below). What was built is under "As built" in `PLAN.md`, Phase D6.
- **Server side:** Caddy serves `/downloads/` from a read-only mount on the site and on a new internal onion listener (`:8081`); tor forwards to Caddy, and Caddy passes the circuit's PROXY line on to `darkp2p:3001`, one connection per request. `server.js` changed by one `SITE_PAGES` line. `DOWNLOADS_UPSTREAM` redirects installers only, on the public listener only.
- **`/download`:** new page, in the sitemap and every page's nav. Its script was run in headless Chromium here against a mocked `latest.json`: Windows, Linux and Android user agents, no release (404), and a malformed version (the static text and the `/downloads/` link stay).
- **`publish-desktop.sh`:** also writes `/downloads/index.html` (the list for visitors without JavaScript) and, with `ONION_HOST`, `latest.onion.json`. Run here against a local directory for two versions, with a stand-in for `minisign` (not installed here), so the script's steps ran but no signature was checked. `PUBLISH_KEYS_DIR` lets the smoke test use throwaway keys; a real publish never sets it, and the script says so on stderr when it is set.
- **Updater:** Tauri's updater plugin, which D5's signatures and manifest keys were made for. 21 more crates (reqwest 0.13, hyper, tower, `rustls-platform-verifier`, `minisign-verify`, `tokio-socks`); `cargo deny` passes with no new exception. Its TLS trust comes from the system's store, unlike the rest of the app (webpki-roots): the signature, not TLS, is what an update is trusted by.
- **Tests:** Node 273/273 (one new: `/download`; the compose test now covers the Caddy onion listener). Cargo 214/214 (10 new in `update.rs`: n−1 → n replaces the AppImage; a downgrade and the same version are not offered; another key, a truncated file, a changed file and a signature made for another version are refused with the installed file untouched; a manifest that points to another host, version or folder downloads nothing; the manifest request names no version or system; Tor mode asks the SOCKS proxy for `darkp2p.com:443` and for the onion address by name, with its own credentials). fmt, clippy for Linux and `x86_64-pc-windows-gnu`, the purity gate and `cargo deny` pass.
- **Not run here, run in CI:** `scripts/downloads-smoke.mjs` needs Docker and `minisign`, which this environment lacks, and running a downloaded Caddy binary was not permitted. CI's Node job runs it, and it passed on the PR (a6f847c): `caddy validate` with and without `DOWNLOADS_UPSTREAM`; both listeners (manifest, a 15 MB artifact, ranges, signature check, index, hidden paths); the PROXY line required and each circuit keeping its own limit through Caddy; installers only redirected, on the public listener only. **Caddy's peak memory during 50 parallel 15 MB downloads (3 rounds): 79.3 MiB.**
- **PR review fixes:** the updater follows a redirect only to `https`, at most three times; install asks the site again and installs only the version shown; no room opens during an install; a version found at startup also shows in Settings; `DOWNLOADS_UPSTREAM` covers the five installer types only. Cargo 215/215 (one new: a 302 to http is not followed). The inline-script end-tag pattern in `server.js` and its four copies is now `<\/script\b[^>]*>` (CodeQL js/bad-tag-filter); the pages' CSP hashes are unchanged.
- **Not covered:** the plugin's install step for `.deb`/`.rpm` (pkexec) and for the Windows installers; the updater against the real site (no release exists); the first-run question and Settings controls in the window were not clicked through (they build and the IPC allowlist test passes).
- **Needs the maintainer:** the two keys and, optionally, `onion-host` (`desktop/packaging/keys/README.md`); then the key line in `public/download.html` and `README.md` (a test fails until they agree). On the server: create `/srv/darkp2p-downloads`, `docker compose up -d`, `docker compose restart tor` (README, 3d item 11 and 3e).
