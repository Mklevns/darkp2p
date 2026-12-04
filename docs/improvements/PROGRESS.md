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
