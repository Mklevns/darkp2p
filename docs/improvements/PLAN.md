# Improvement plan

This plan applies the findings of the December 2026 review of the server, the web client, operations and the site's pages. Each phase is a separate change set that ends with a gate. `docs/remediation/RULES.md` applies here too, read with these differences:

* Progress goes to `docs/improvements/PROGRESS.md`.
* "Step" there means "phase" here.
* A phase stops for a decision when its **Decisions** list has an open item. The default given there is what gets built if the answer is "go ahead".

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
  * Derive `HKDF-SHA256(room key, salt = initNonce ‖ respNonce, info = "darkp2p/v3/sas")` and show it as digits or words for the two people to compare out of band.
  * This defeats a party that alters the link in transit and sits between two rooms. Each half of the attack derives a different code.
  * No frame changes: the code is local to each side.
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
  * Changing "Hide my IP" mid-room says what happens, or rejoins, as Android does.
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
* **4.G Installable page.** Add a web app manifest and icons.
* **Decisions:**
  * 4.G service worker. *Default:* none. A cached page would make a malicious update stick, and it gives no trust anchor.
  * 4.D: a handwritten QR encoder (about 400 lines, tested) versus a vendored, hash-pinned library. *Default:* handwritten, because of rule 5.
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
