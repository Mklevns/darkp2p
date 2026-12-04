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
