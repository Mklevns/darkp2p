# DARKP2P

End-to-end encrypted peer-to-peer file transfer directly in the browser. Files stream browser-to-browser over WebRTC `RTCDataChannel`. The server stores no files and has no database, and it cannot read file contents, names or types. It does see network metadata (addresses, timing and, in relay mode, sizes): see **Threat Model & Limitations** and the [security page](https://darkp2p.com/security).

Direct transfers have no size cap set by the server. The WebSocket relay is capped per room (50 MB, 500 MB with Pro), and a browser that cannot stream to disk is limited to 512 MB.

In the page: several files can be chosen or dropped at once and are offered one after another (up to 100 waiting); both sides see speed and time left; the share link can be shown as a QR code (drawn by the page itself, no image request); a tab in the background counts new offers and messages in its title and, if the user turns it on, shows a notification that names neither file nor text; and a screen wake lock is held while a file moves.

Live instance: [darkp2p.com](https://darkp2p.com)

---

## Architecture

* **Zero Server Storage:** `server.js` is a stateless Node.js WebSocket signaling broker (`ws` only) that pairs two peers in RAM and relays SDP offers/answers and ICE candidates. File payloads never touch the server.
* **Client-Side E2EE (Anti-MITM):** Standard WebRTC DTLS protects against passive observers, but a compromised signaling server could swap SDP certificate fingerprints. DARKP2P adds an application-layer **AES-256-GCM** stream using a 256-bit key generated locally in the URL fragment:
  ```text
  https://darkp2p.com/#<32-hex-roomId>:<base64url-256bit-key>
  ```
  Browsers never transmit URL fragments (`#...`) over HTTP or WebSockets. Only `<roomId>` is sent to the signaling server.
  The page keeps the link out of its own address bar and history: a new room's link is shown only in the share box, and an opened link is removed from the address bar (`history.replaceState`) once read. The tab's `sessionStorage` (`darkp2p_room`) holds the room so a reload or a back/forward return rejoins it; any other visit without a link gets a new room.
* **Hostile file names:** the name and type a peer announces are cleaned before they are shown or used to save the file (`FileNames`, a port of the Android client's rules): no path separators or reserved characters, no control or bidi/invisible formatting characters, no leading dots, at most 200 UTF-8 bytes with the extension kept, and a type that is not a plain `type/subtype` becomes `application/octet-stream`. The offer shows the extension on its own.
* **Low-RAM Disk Streaming:** Incoming chunks stream directly to disk: to a file the receiver picks (`showSaveFilePicker`) where supported, otherwise to the browser's Origin Private File System (OPFS), and only as a last resort to an in-memory `Blob` (capped at 512 MB). Multi-gigabyte transfers do not crash browser tabs.
* **Back-Pressure & Chunking:** Files are sliced into `16,000`-byte chunks (leaving headroom for the 49-byte encryption envelope under the 16 KB cross-browser SCTP limit). Flow control uses `bufferedAmount` (capped at 1 MB) plus an end-to-end credit window: at most 256 unacknowledged chunks in flight.
* **Privacy-Preserving Rate Limiting:** Connection and message limits use a per-boot random salt to HMAC-hash client IPs in RAM—raw IP addresses are never stored or logged.
* **Isolated Onion Listener:** Tor hidden-service traffic reaches the server on a dedicated port (`ONION_PORT`, `3001` in Docker Compose). Onion clients are identified by that listener alone, never by the `Host` or `X-Forwarded-For` headers, so they cannot pose as clearnet clients to dodge rate limits. With `ONION_PROXY_PROTOCOL` (on in compose), tor names each connection's circuit, and each circuit gets its own limits under the shared onion totals, so one Tor client cannot lock the others out.

---

## Wire Format (AES-256-GCM Framing)

Wire format **v3**. Every control message (`hello`, `hello-ack`, `meta`, `accept`, `decline`, `ack`, `done`, `complete`, `abort`) and binary file chunk is a separate frame, encrypted with Web Crypto (`AES-GCM`) and a fresh random 12-byte IV:

```text
+---------+-----------------+--------------+----------+-----------------------------------+
| 1B type | 16B transferId  | 4B seq (BE)  | 12B IV   | AES-256-GCM ciphertext + 16B tag  |
+---------+-----------------+--------------+----------+-----------------------------------+
|<---------------- 33B header ----------------------->|
```

* `type`: `0x20` = hello, `0x21` = JSON control frame, `0x22` = binary file chunk. Frames of the older formats (v1 types `1`/`2`, v2 types `0x11`/`0x12`) are reported as an outdated peer.
* `transferId`: 16 random bytes, new for every file and every `hello`.
* `seq`: big-endian 32-bit counter within a transfer, per direction (see **Transfer** below).
* **Session- and transfer-bound keys:** every control frame and file chunk is encrypted with `HKDF-SHA256(ikm = 32-byte room key, salt = transferId ‖ initNonce ‖ respNonce, info = "darkp2p/v3/transfer")`, an AES-GCM-256 key. `initNonce` and `respNonce` are the two peers' 32-byte session nonces from their hellos, initiator first. Frames from one file never decrypt under another, and frames recorded in an earlier session (or page load) never decrypt in a later one, even with the same link.
* **Hello key:** hello frames are sent before the session exists, so they use `HKDF-SHA256(room key, salt = transferId, info = "darkp2p/v3/hello")`.
* **AAD** = `"DP3" ‖ type ‖ senderRole ‖ transferId ‖ seq`. `senderRole` (`0x01` initiator, `0x02` responder, from the signaling `ready` message) is not sent on the wire. The receiver authenticates with its peer's role, so a frame reflected back to its sender fails.
* Overhead is 49 bytes per frame: a 16,000-byte chunk becomes a 16,049-byte frame, under the 16 KB SCTP limit.

**Handshake (hello → hello-ack).**
1. When a transport opens (DataChannel, or the WebSocket relay), each side picks a new random 32-byte nonce and sends `{type:"hello", v:3, nonce}` as a hello frame (new `transferId`, `seq 0`).
2. When a side knows both nonces, it derives the session and sends `{type:"hello-ack", v:3}` as a control frame under the session key.
3. File selection is enabled only after the peer's hello-ack decrypts. That proves the peer holds the same room key and derived the same session.

If either side sends a new hello (for example after switching to the WebSocket relay), the session is renewed, and transfers of the old session stop. A hello-ack from a superseded session is ignored.

* A hello that fails authentication shows *"Key mismatch — the link was altered"*.
* An older-format frame, a hello with `v` other than 3, or no hello within 5 s shows *"Peer is running an outdated DARKP2P page — both sides reload"*.
* A valid hello with no hello-ack within 5 s logs *"Peer did not confirm the session key — both sides reload"*. A hello-ack that arrives later still completes the handshake.

In each of these failure cases file selection stays disabled.

**Safety number (optional extension, `"caps":["sas"]`).** Both the page and the Android app add it; a peer without it ignores the extra fields and simply gets no number.
1. The hello also carries `caps:["sas"]` and `sasCommit` = `SHA-256("darkp2p/v3/sas-commit" ‖ sasNonce)`, the commitment to a fresh random 32-byte `sasNonce`.
2. The hello-ack reveals that `sasNonce`, but only once the peer's own commitment has arrived, and each side reveals a given nonce at most once. A revealed nonce that does not match its commitment fails the session with *"Safety check failed"*, which stays until the next pairing.
3. Both sides then show `HKDF-SHA256(room key, salt = initNonce ‖ respNonce ‖ initSasNonce ‖ respSasNonce, info = "darkp2p/v3/sas:" + lowercase room ID)`: the first 4 bytes, big endian, modulo 10⁶, as `123 456`.

The two people compare the number by voice or over a channel other than the link's. Someone who altered the link in transit and joined both rooms in the middle ends up with two sessions that show different numbers; commit-and-reveal stops them from trying nonces until the numbers match. It does not catch someone who has the real link *and* runs the signaling server: they can join with the real key and pass every frame through, and both sides then see the same number. A session renewed without a fresh hello on one side has no number (*"reload both sides"*). Vectors: the `sas` group of `test/vectors/v3.json`.

**Chat (optional extension, `"caps":["chat"]`).** Short text messages inside the same encrypted session, between any two clients that both offer it (the page and the Android app do). Each side has one stream of CTRL frames per session, numbered from 0; a message is `{"type":"chat","text":…}` (1–8192 UTF-8 bytes) and its receipt is `{"type":"chat-ack","seq":n}`. Only the next number is accepted, at most 8 messages wait for a receipt, and on the relay each frame counts against the room budget. Messages live in the page only: they are not stored and never written to the log. Full rules: `docs/android/TECHNICAL_DESIGN.md` §1.10.

**Transfer.** All frames of one file use one `transferId`. The sender's frames are numbered by `seq`: `meta` (`{type, name, size, mime, chunks: N}`) at `0`, data chunks `1..N`, `done` (`{type, chunks, size}`) at `N+1`, and an `abort` takes the next `seq`. The receiver's replies go under the same `transferId` and its own role, numbered `1, 2, 3, …`. The sender rejects any reply that is not the next number.

```text
sender                                   receiver
  meta (seq 0)  ───────────────────────►  prompt: Accept / Decline
                ◄───────────────────────  accept | decline {reason}
  data 1..N     ───────────────────────►  (≤ 256 unacknowledged)
                ◄───────────────────────  ack {seq} every 64 chunks
  done (N+1)    ───────────────────────►  verify counts and size
                ◄───────────────────────  ack {seq: N, done: true}, then complete
"Delivered"
```

* **Accept / decline:** the sender waits up to 5 minutes for an answer, then aborts with `timeout`. `decline` reasons are `user`, `size` and `busy`. A receiver without disk streaming (no save picker and no OPFS) declines files over 512 MB automatically (`size`), and a peer that is already receiving a file declines with `busy`. Sending and receiving are independent, so both peers can send at the same time.
* **Credit window:** the receiver acknowledges every 64 chunks and after `done`. The sender keeps at most 256 chunks unacknowledged, in addition to the `bufferedAmount` limit. If more than 256 chunks are waiting to be processed, the receiver aborts. If the window stays full for 60 seconds with no new acknowledgement, the sender aborts with `timeout`.
* **Completion:** the sender shows *"Sent, awaiting confirmation"* after `done`, and *"Delivered"* only once the receiver's `complete` arrives (after it has verified and saved the file). The receiver's acknowledgement of `done` carries `done: true`, so it cannot be mistaken for a chunk ack.
  * If `done` was acknowledged but `complete` never arrives (the peer closed the tab, or 5 minutes pass), the sender ends with a neutral status: *"Sent — peer closed before final confirmation"* or *"Sent — no final confirmation from the peer"*. No abort is sent.
  * If `done` itself was never acknowledged, the transfer ends as an interruption, or as a `timeout` abort after 5 minutes.
* **Abort:** either side can send `{type:"abort", reason}` with a reason of `user`, `integrity`, `disk` or `timeout`. Both sides then release the transfer's state, storage and UI. Late frames of an ended transfer are dropped quietly.

The receiver rejects:
* a data chunk or `done` from any transfer other than the active one;
* any `seq` other than the next expected one;
* a chunk that would take the byte count past `meta.size`;
* a `done` whose chunk or byte counts differ from what was announced and received;
* a `meta` reusing a `transferId` already seen in this page session, so a whole earlier file cannot be replayed within a session. Replay across sessions fails decryption because of the session-bound keys.

---

## Containers

`docker-compose.yml` runs four containers. Every one has `no-new-privileges`.

| Service | Image | Role | Hardening and logging |
|---|---|---|---|
| `caddy` | `caddy:2.11.9-alpine` (tag + digest) | TLS termination and reverse proxy for `DOMAIN` (and the `www.` redirect). Serves `/downloads/` from a read-only mount, and has an internal listener (`8081`, not published) for the onion service. Publishes `80/tcp`, `443/tcp` and `443/udp` (HTTP/3). | `cap_drop: ALL` plus `NET_BIND_SERVICE`. Strips the `Server` header, a 10 s header read timeout, a 64 KB body limit on `/webhook/nowpayments`, and keeps proxied WebSockets open for up to 5 min after a Caddy config reload (`stream_close_delay`). No access log. Docker `local` log driver, 3 × 10 MB. |
| `darkp2p` | built from `Dockerfile` (`node:26.14.0-alpine3.24`, tag + digest) | The signaling server: page, WebSocket signaling and relay, `/api/checkout`, `/api/claim`, `/webhook/nowpayments`, `/health`. Listens on `3000` (via Caddy) and the onion-only `3001`. | Runs as `node` with `NODE_ENV=production`, without npm, npx, corepack or yarn (removed after the build), a read-only root, `cap_drop: ALL`, tmpfs `/tmp`, `mem_limit: 384m`, `pids_limit: 128`, and a `/health` healthcheck. `local` logs, 3 × 10 MB. Logs contain no addresses, room IDs, payment/invoice/order IDs or tokens. |
| `tor` | built from `tor/Dockerfile` (`alpine:3.23.8`, `tor=0.4.9.17-r0`) | v3 onion service: `http://<onion>/` forwards to Caddy's internal listener (`caddy:8081`), which serves `/downloads/` and passes the rest to `darkp2p:3001`. No SOCKS port. | Runs as user `tor`. `tor/torrc` is mounted read-only. `cap_drop: ALL`, `mem_limit: 256m`, `pids_limit: 128`. Keys persist in the `tor_data` volume. `HiddenServiceMaxStreams 256` with `HiddenServiceMaxStreamsCloseCircuit 1`. `local` logs, 3 × 10 MB. |
| `coturn` | `coturn/coturn:4.6.3-r3-alpine` (tag + digest) | STUN on `3478` and TURN with ephemeral credentials for Pro rooms. UDP relay ports `49160-49200`. Host networking. | Runs as `nobody` with a read-only root and tmpfs state, `cap_drop: ALL` plus `NET_BIND_SERVICE`, `mem_limit: 256m`, `pids_limit: 128`. All flags, including the secret, come from a generated `coturn/turnserver.conf` (see below). Docker logging driver `none`. |

coturn binds no port below 1024, but it keeps `NET_BIND_SERVICE` because the image sets that file capability on `/usr/bin/turnserver`: with it dropped, the kernel refuses to start the binary (`operation not permitted`, exit 126).

`.dockerignore` is an allowlist. The `darkp2p` image is built from `package.json`, `package-lock.json`, `server.js` and `public/` only, so `.env`, `coturn/turnserver.conf` and `.git` never enter the build context. A new file that the `Dockerfile` copies must be added there too.

---

## Static Pages, Assets and Crawl Files

`server.js` serves a fixed set of files from `public/`, read into memory at boot. Nothing else in `public/` is reachable.

| URL | Source |
|---|---|
| `/` | `public/index.html` (the app) |
| `/how-it-works`, `/security`, `/tor`, `/compare`, `/download`, `/abuse` | `public/<name>.html`. `/download` runs one inline script (hashed in its CSP) that reads `/downloads/latest.json` and lists the files; the other content pages run none. A trailing slash redirects (301) to the clean URL. |
| `/og-image.png`, `/favicon.svg`, `/apple-touch-icon.png`, `/icon-192.png`, `/icon-512.png` | Same names in `public/`. The PNGs are rendered from the SVGs by `scripts/render-images.mjs`. |
| `/manifest.webmanifest` | `public/manifest.webmanifest`, so the page can be installed as an app. There is no service worker: every start loads the page from the server, as a tab does, so a cached copy can never outlive a fix. |
| `/<key>.txt` | The IndexNow key file, `public/<32 hex>.txt`. |
| `/robots.txt`, `/sitemap.xml` | Generated from `DOMAIN` and the `SITE_PAGES` list in `server.js`. |
| anything else | `public/404.html` with status 404. |

* **Adding or editing a page:** add it to `SITE_PAGES` in `server.js` and bump its `lastmod` when the content changes. Pages are plain HTML with inline CSS and no script; `https://darkp2p.com/` in them is replaced with `https://<DOMAIN>/` at boot.
* **Onion address:** `public/tor.html` shows the block between `<!--onion:on-->` markers when `ONION_HOST` is set (`{{ONION_HOST}}` is the hostname) and the `<!--onion:off-->` block otherwise.
* **Images:** `assets/og-image.svg` is the source of `public/og-image.png`. After editing it, run `node scripts/render-images.mjs` (needs Playwright with Chromium; not a project dependency).
* **IndexNow:** after a deploy that changed page content, run `scripts/indexnow.sh` by hand (`--dry-run` prints the request). Nothing runs it automatically.

---

## Threat Model & Limitations

* **IP Exposure:** Direct WebRTC P2P connections expose each peer's IP address to the other peer during ICE/NAT traversal. There are three ways to avoid it, and each protects only the peer who uses it:
  * *Force WebSocket relay*, ticked before the peer joins: the browser never starts WebRTC. The relay's size cap applies.
  * *Hide my IP from peer*: with a Pro token the browser offers only TURN routes; without one the room uses the encrypted WebSocket relay (within the free relay budget).
  * A VPN or Tor Browser: the peer and the server see the VPN's or Tor's address.
* **What the server sees:** peers' IP addresses (used only for rate limiting, as a salted hash, and never logged), room IDs, join and leave times, the WebRTC setup messages and, in relay mode, the size and timing of encrypted frames. It never has the link secret. A visitor cannot verify what a running server logs.
* **Accounts and payments:** there are no accounts. A Pro token is bought through a third-party payment processor (NOWPayments), which keeps its own records.
* **Trust in the served page:** the encryption runs in JavaScript the site delivers on each visit, so whoever controls the server could deliver different code. Review the source and self-host if that matters.
* **Synchronous Transfer:** Both peers must keep their browser tabs open until the transfer completes.
* **TURN Relay:** Direct STUN works for ~80% of connections. For strict corporate firewalls or CGNAT, the stack includes `coturn` with ephemeral HMAC-SHA1 credentials (optionally gated behind stateless HMAC-signed Pro tokens). Relaying is UDP-only (`--no-tcp-relay`; clients can still reach coturn over TCP 3478), and private, loopback, reserved, NAT64/6to4 and IPv4-mapped addresses are denied as peers.
* **No TURN Logs:** coturn logs every client and peer address, so its logging is disabled. See **coturn configuration and logging policy** below.

### coturn configuration and logging policy

`docker-compose.yml` contains no TURN secret and no coturn flags. Instead `scripts/gen-turnserver-conf.sh` reads `TURN_HOST`, `TURN_PUBLIC_IP` and `TURN_SECRET` from `.env` and writes `coturn/turnserver.conf`. The file is mode `0600` and owned by coturn's container user (`65534:65533`), so run the script with `sudo`. coturn starts with `-c /etc/coturn/turnserver.conf`, and the file is mounted read-only and gitignored.

```bash
sudo scripts/gen-turnserver-conf.sh          # reads .env, writes coturn/turnserver.conf
docker compose up -d --force-recreate coturn  # pick up the new file
```

Re-run it whenever `TURN_HOST`, `TURN_PUBLIC_IP`, `TURN_LISTEN_IP`, `TURN_EXTERNAL_IP` or `TURN_SECRET` changes. The script refuses a missing or malformed value, and the secret must be at least 16 printable characters with no spaces or `#`.

`--force-recreate` is required. The script replaces the file by renaming a new one into place, and a running container keeps the old file through its bind mount. A plain `docker compose up -d coturn` sees no change in `docker-compose.yml` and leaves the container as it is.

**Run the script before the first `docker compose up`.** If `coturn/turnserver.conf` does not exist, Docker creates a *directory* with that name for the bind mount, and coturn starts without a config. The script refuses to write into such a directory and prints the fix:

```bash
docker compose rm -sf coturn
```

```bash
sudo rmdir coturn/turnserver.conf
```

```bash
sudo scripts/gen-turnserver-conf.sh
```

```bash
docker compose up -d coturn
```

#### Rotating `TURN_SECRET`

`darkp2p` signs TURN credentials with the secret and coturn verifies them, so both must restart with the new value. Recreating `darkp2p` also gives it a new container address, which tor does not notice by itself (see **Enable the Onion Mirror**).

1. Set the new `TURN_SECRET` in `.env`.
2. `sudo scripts/gen-turnserver-conf.sh`
3. `docker compose up -d darkp2p` (compose recreates it because `.env` changed)
4. `docker compose up -d --force-recreate coturn`
5. `docker compose restart tor`
6. `sudo scripts/check-turn-relay.sh`

Credentials issued under the old secret stop working at step 4. Open pages get new ones on their next room join; a transfer that is relaying through TURN at that moment is cut.

The generated file:
* sets UDP-only relaying (`no-tcp-relay`), per-user and total quotas, bandwidth caps, and no TLS/DTLS listener;
* denies relaying to private, loopback, link-local, CGNAT, reserved, NAT64, 6to4, IPv4-mapped and ULA ranges. The server's own public address is deliberately **not** denied: when both peers relay ("Hide my IP" on each side), each one's peer is the server's own relay address. Because relaying is UDP-only, this exposes only the host's public UDP services (coturn itself and Caddy's `443/udp`);
* disables logging with `no-stdout-log`, `simple-log` and `log-file=/dev/null`. Without `simple-log`, coturn would append a date to the file name, fail to open `/dev/null_<date>.log`, and fall back to writing a log in `/var/tmp`.

Docker's logging driver for coturn is `none`, so nothing reaches the host disk. To debug temporarily, follow the comment on the `coturn` service in `docker-compose.yml`, then revert and remove the container.

#### Reserved IPs and other 1:1 NAT

By default coturn listens on every interface and puts the address it received the request on into the relay address. That is correct when the public IPv4 is configured on the server itself, as with a Droplet's own address. Nothing needs setting.

It is wrong when the public address exists only in the provider's network and reaches the server through 1:1 NAT (a DigitalOcean Reserved IP, an AWS Elastic IP). coturn then hands out the private address as the relay address, and peers cannot reach it. Two optional `.env` values fix that:

| Variable | Value | Lines written to `turnserver.conf` |
|---|---|---|
| `TURN_LISTEN_IP` | The local IPv4 the public address is mapped to. On DigitalOcean this is the Droplet's **anchor IP**. | `listening-ip=` and `relay-ip=` |
| `TURN_EXTERNAL_IP` | The public IPv4 (the Reserved IP). Needs `TURN_LISTEN_IP`. | `external-ip=<external>/<listen>` |

On a Droplet, the anchor IP comes from the metadata service:

```bash
curl -s http://169.254.169.254/metadata/v1/interfaces/public/0/anchor_ipv4/address
```

Then, for a Reserved IP `203.0.113.10` with anchor IP `10.20.0.5`:

```text
TURN_PUBLIC_IP=203.0.113.10
TURN_LISTEN_IP=10.20.0.5
TURN_EXTERNAL_IP=203.0.113.10
```

Notes:
* The simpler setup is to leave both unset and point `TURN_HOST` at the Droplet's own public IPv4, keeping the Reserved IP for `DOMAIN` only. Use the two variables only if `TURN_HOST` must resolve to the Reserved IP.
* With `TURN_LISTEN_IP` set, coturn listens on that one IPv4 address and no longer on the Droplet's own public address or on IPv6. `TURN_HOST` must then have no `AAAA` record.
* `scripts/check-turn-relay.sh` tests `TURN_LISTEN_IP` when it is set, because the check runs on the server and the public address is not on an interface there. It shows that coturn relays. It does not show that the Reserved IP reaches coturn, or that relayed packets leave with the Reserved IP as their source: check both from outside (see **Manual checks on the server**).
* `TURN_LISTEN_IP` is a private address, and private ranges are denied as peers. In the pinned image, the listening address itself is still accepted as a peer once `external-ip` maps it (other addresses in its range get `403`). The exposure is the same as for the public address: UDP services on the host.

The relay port range (`49160-49200`) is defined in both `scripts/gen-turnserver-conf.sh` and `setup-ufw.sh`. Change them together; a test checks that they match.

---

## Configuration (environment variables)

All configuration lives in `.env`. Compose passes the whole file to `darkp2p` (`env_file`). `docker-compose.yml` itself sets only `PORT=3000`, `ONION_PORT=3001` and `ONION_PROXY_PROTOCOL=1`, and uses `DOMAIN` for Caddy (required: compose stops with `set DOMAIN in .env` when it is missing). An integer outside its range logs a warning and falls back to the default. Every other invalid value listed as fatal stops the server at boot.

| Variable | Default | Description |
|---|---|---|
| `DOMAIN` | `darkp2p.com` | Public hostname. It is used by Caddy, the default `ALLOWED_ORIGINS`, and the canonical/OG URLs in the page. Fatal if it is not a hostname. The default applies to `server.js` run by hand; `docker compose` refuses to run with `DOMAIN` unset or empty. |
| `PORT` | `3000` | Main HTTP/WS listener (1–65535). Set by compose. |
| `ONION_PORT` | `0` (off) | Onion-only listener; compose sets `3001`. Anything arriving here is treated as onion traffic, whatever its headers say. Must differ from `PORT`. |
| `ONION_PROXY_PROTOCOL` | `0` (off) | `1`: every connection to `ONION_PORT` must start with a PROXY protocol v1 line, which tor sends with `HiddenServiceExportCircuitID haproxy` (set in `tor/torrc`). Each onion circuit is then limited like a clearnet address (`MAX_CONNS_PER_IP` and the claim, checkout and webhook limits), and all onion clients together still share the onion totals. A connection without a valid line is dropped. Compose sets it; the torrc line and this variable must change together. Fatal without `ONION_PORT`. |
| `ONION_HOST` | empty | The service's v3 `.onion` hostname. It enables `Onion-Location` and the onion origin. Fatal if it is not a v3 onion, or if it is set without `ONION_PORT`. |
| `ALLOWED_ORIGINS` | `https://${DOMAIN}` | Comma-separated http(s) origins allowed to open the WebSocket. `http://${ONION_HOST}` is added whenever `ONION_HOST` is set. |
| `DOWNLOADS_UPSTREAM` | empty | Read by Caddy, not by `server.js`. An `https://` URL with no trailing slash and no spaces or quotes, such as `https://github.com/<owner>/<repo>/releases/download`: the installers (`.exe`, `.msi`, `.AppImage`, `.deb`, `.rpm`) under `/downloads/vX.Y.Z/` are then redirected (302) to `<URL>/desktop-vX.Y.Z/<file>`. `latest.json`, `SHA256SUMS.txt`, every signature (`.sig`, `.minisig`), the PKGBUILD and the keys are always served from here, and the onion service never redirects. See **Desktop downloads**. |
| `DOWNLOADS_DIR` | `/srv/darkp2p-downloads` | Read by compose: the host directory mounted read-only into Caddy as `/downloads/`. |
| `TRUST_PROXY` | `auto` | Trust `X-Forwarded-For`: `auto` only from a loopback/private peer (the bundled Caddy), `1`/`true` always, `0`/`false` never. Never applied on the onion listener. |
| `TURN_HOST` | empty | coturn hostname. It enables TURN for Pro rooms (with `TURN_SECRET`) and `stun:${TURN_HOST}:3478` as the STUN server. |
| `TURN_SECRET` | empty | coturn shared secret for ephemeral HMAC credentials. It is read by `darkp2p` and by `scripts/gen-turnserver-conf.sh`. Use ≥ 32 characters (`openssl rand -hex 32`). To change it, follow **Rotating `TURN_SECRET`**. |
| `TURN_PUBLIC_IP` | — (**required for coturn**) | The server's public IPv4. It is read only by `scripts/gen-turnserver-conf.sh`, which refuses to run without it, and by `scripts/check-turn-relay.sh`, which tests the relay at that address. |
| `TURN_LISTEN_IP` | empty | Optional local IPv4 for coturn to bind (listening and relaying) instead of every interface. Read only by `scripts/gen-turnserver-conf.sh` and `scripts/check-turn-relay.sh`. See **Reserved IPs and other 1:1 NAT**. |
| `TURN_EXTERNAL_IP` | empty | Optional public IPv4 that coturn advertises for `TURN_LISTEN_IP` behind 1:1 NAT. Needs `TURN_LISTEN_IP`. Read only by `scripts/gen-turnserver-conf.sh`. |
| `TURN_TTL` | `3600` | Lifetime of TURN credentials in seconds (60–86400). |
| `STUN_URLS` | empty | Comma-separated `stun:`/`stuns:` URLs that override the STUN server. Without it and without `TURN_HOST`, the page falls back to `stun.l.google.com` (with a warning). |
| `PRO_TOKEN_SECRET` | empty | HMAC key for Pro tokens. Without it, Pro is disabled. Required if `NOWPAYMENTS_API_KEY` is set. |
| `PRO_TOKEN_SECRET_PREVIOUS` | empty | The secret before the last rotation. Tokens it signed stay valid until they expire; new tokens always use `PRO_TOKEN_SECRET`. Keep it until `PRO_TOKEN_DAYS` (the longest tier) have passed since the rotation; removing it earlier ends the tokens it signed. Rotating again within that time does the same for the tokens of the secret it replaces. |
| `PRO_TOKEN_DAYS` | `30` | Lifetime of the `pro-30d` tier, in days (1–3650). `pro-1d` is always 1 day. |
| `CLAIM_TTL_HOURS` | `48` | How long a paid token can be claimed (1–168), counted from when the payment settled. See **Pro payments and claims**. |
| `NOWPAYMENTS_API_KEY` | empty | Enables checkout (`POST /api/checkout`), the IPN webhook (`POST /webhook/nowpayments`) and payment lookups. Without it the checkout buttons are hidden. |
| `NOWPAYMENTS_IPN_SECRET` | empty | IPN secret from the NOWPayments dashboard. Verifies `x-nowpayments-sig` (HMAC-SHA512 over the key-sorted JSON). Required with `NOWPAYMENTS_API_KEY`, and fatal without it. |
| `NOWPAYMENTS_API_URL` | `https://api.nowpayments.io` | API base URL (https, no query or credentials), e.g. `https://api-sandbox.nowpayments.io` for testing. |
| `NOWPAYMENTS_MAX_LOOKUPS_PER_MIN` | `60` | Global budget (1–6000) for `GET /v1/payment` calls made for `/api/claim`, across all clients. When it is spent, claims that need a lookup get `503` with `Retry-After`. Lookups for a signed IPN are exempt. |
| `NOWPAYMENTS_MAX_CHECKOUTS_PER_MIN` | `30` | Global budget (1–6000) for invoices created through `/api/checkout`, across all clients. When it is spent, checkout gets `503` with `Retry-After`. |
| `PRO_1D_PRICE_USD` | `2` | Price of the 24-hour pass in USD (positive, ≤ 2 decimals). Shown on the page and charged. |
| `PRO_30D_PRICE_USD` | `5` | Price of the 30-day pass in USD. |
| `TIP_XMR_ADDRESS` | empty | Monero address for the tip button: mainnet standard (`4…`) or subaddress (`8…`), 95 characters, or integrated (106). The button is hidden when unset. |
| `TIP_BTC_ADDRESS` | empty | Bitcoin address for the tip button: mainnet lowercase `bc1q…`/`bc1p…` (Taproot), or legacy `1…`/`3…`. The button is hidden when unset. |
| `MAX_TOTAL_CONNS` | `1000` | Global WebSocket cap (2–100000). |
| `MAX_CONNS_PER_IP` | `6` | Concurrent WebSockets per hashed client address (1–10000). |
| `MAX_ONION_CONNS` | `100` | Concurrent WebSockets on the onion listener, all onion clients together (2–10000). |
| `RELAY_CAP_FREE_MB` | `50` | WebSocket-relay byte budget per free room, both directions (0 disables the relay). |
| `RELAY_CAP_PRO_MB` | `500` | Relay budget per Pro room. |
| `MAX_RELAY_ROOMS` | `50` | Rooms that may use the relay at once (1–10000). Others get `relay-busy`, and the page retries every 30 s. |
| `MAX_RELAY_ROOMS_PER_CLIENT` | `3` | Relay rooms one client address (or IPv6 /64) may hold at once (1–10000). More get `relay-busy`. Onion clients are exempt. |
| `RELAY_CLIENT_FREE_MB` | 4 × `RELAY_CAP_FREE_MB` | What one client address may send through **free** relay rooms in `RELAY_CLIENT_WINDOW_HOURS`, whatever room IDs it uses, so a fresh room does not buy a fresh free cap. `ready` reports the smaller of the room's and the clients' remaining budget as `wsRelayRemaining`. `0` turns this off. Pro rooms and onion clients are exempt. |
| `RELAY_CLIENT_WINDOW_HOURS` | `24` | The rolling window for `RELAY_CLIENT_FREE_MB`, in hourly steps (1–168). |
| `RELAY_IDLE_MS` | `360000` | A relay room that relays no frame for this long gives its slot back (1000–3600000). Both peers get `relay-idle`; either can ask for the relay again, and the page does so on a click. Keep it above 5 minutes, the longest the page waits for a peer to accept or confirm a file. |
| `RELAY_STALL_MS` | `60000` | A relay receiver that stops reading for this long is closed with `relay-stalled` (1000–600000). |
| `HEARTBEAT_MS` | `30000` | WebSocket ping interval (1000–300000). |
| `JOIN_TIMEOUT_MS` | `15000` | A WebSocket that has sent no `join` by then is closed with `1008 join-timeout` (1000–120000). Any `join` counts, including one answered with `full` or `invalid-room`. |
| `SWEEP_MS` | `300000` | Interval of the cleanup sweep and of the stats line (1000–3600000). |
| `DRAIN_MS` | `10000` | On `SIGTERM`, new connections are refused and each room is closed at a random moment within this time, with `1012 Server restarting`, so clients reconnect spread out; anything left is cut off 5 s later (0–120000). Compose's `stop_grace_period` (30 s) must cover both: above `25000`, raise it in `docker-compose.yml` to at least `DRAIN_MS` + 5 s, or Docker kills the server mid-drain. |
| `METRICS_PORT` | `0` (off) | Serves `GET /metrics` (Prometheus text, aggregate counters only) on `127.0.0.1` at this port, never on a public listener. In compose: `docker compose exec darkp2p wget -qO- http://127.0.0.1:<port>/metrics`. Must differ from `PORT` and `ONION_PORT`. |

Every `SWEEP_MS` the server logs one counters-only line:

```text
[darkp2p] stats conns=N rooms=N relayRooms=N relayMB=N.N rejected429=N stalls=N
```

`GET /health` answers `ok` on its first line (the container healthcheck greps for it), then `connections:` and `relay:` as `low`, `high` (80 % or more) or `full`. The levels are coarse on purpose: exact counts on a quiet public server would show when one person connects. The exact numbers are on `/metrics` (see `METRICS_PORT`).

`conns`, `rooms` and `relayRooms` are current values. `relayMB` (relayed binary data), `rejected429` (WebSocket upgrades and `/api/claim` requests refused with 429) and `stalls` (`relay-stalled` closes, plus receivers terminated for not reading their signaling queue; see **Signaling limits**) count the last interval only.

### Signaling limits

Offers, answers and candidates are forwarded only within these limits, which real clients stay far below:

| Limit | Value | When exceeded |
|---|---|---|
| Control messages per socket | 120 per 10 s | The socket is closed with `1008`. |
| Offer or answer `sdp` | 32 KB | The sender is closed with `1008 sdp-too-large`. |
| Offers and answers per socket, per pairing | 20 | The sender is closed with `1008 too-many-sdp`. |
| Candidate (`candidate`, `sdpMid` and `usernameFragment` together) | 2 KB | The sender is closed with `1008 candidate-too-large`. |
| Candidates per socket, per pairing | 200 | The sender is closed with `1008 too-many-candidates`. |
| Data queued for one receiver | 2 MB | Nothing more is sent to it, and it is terminated: it has stopped reading. |

The per-pairing counts start again when a new peer joins.

---

## Pro payments and claims

Payments run on [NOWPayments](https://nowpayments.io). darkp2p creates the invoices itself, so the only dashboard setup is an API key and an IPN secret (`NOWPAYMENTS_API_KEY`, `NOWPAYMENTS_IPN_SECRET`). Nothing about NOWPayments needs to run on this server or share `DOMAIN`.

1. **Checkout.** The buyer picks a tier. The page sends `POST /api/checkout {"tier":"pro-1d"|"pro-30d"}`, which:
   * is rate-limited per client (10 per minute; all onion clients together 60) and capped at 4 KB, and needs `Content-Type: application/json`, so other sites cannot trigger it;
   * also draws on a global budget (`NOWPAYMENTS_MAX_CHECKOUTS_PER_MIN`), so many addresses together cannot spend the NOWPayments API quota;
   * calls NOWPayments `POST /v1/invoice` with:
     * `price_amount` (`PRO_1D_PRICE_USD` / `PRO_30D_PRICE_USD`), `price_currency: "usd"`;
     * `order_id` set to `<tier>:<32 random hex>`. This order ID is also the buyer's claim secret;
     * `ipn_callback_url: https://<DOMAIN>/webhook/nowpayments`;
     * `success_url` and `cancel_url` set to `https://<DOMAIN>/`, or to `http://<ONION_HOST>/` for a checkout made over the onion listener, so the buyer returns to the origin that holds the pending claim;
   * returns `{invoiceUrl, invoiceId, orderId}`. The page saves a pending claim (`orderId` and `invoiceId`) in `localStorage` and then navigates to the invoice, so the token can still be claimed if the buyer never comes back through the redirect.
2. **Return.** After paying, NOWPayments sends the buyer back to `https://<DOMAIN>/?NP_id=<payment id>`.
   * The page adds the payment ID to the pending claim and removes it from the address bar, so the claim resumes after a reload or a browser restart. A return in a browser that did not start the checkout has no order ID and cannot claim.
   * It polls `GET /api/claim?paymentId=…&orderId=…` with back-off (3 s up to 30 s) for up to 6 hours, honours `Retry-After`, and gives up after 48 hours. Before the buyer has returned it polls `?invoiceId=…&orderId=…` instead, at most every 5 minutes.
   * **Every claim must present the order ID.** A payment or invoice ID alone, or with the wrong order ID, gets the same `404` as an unknown one.
3. **IPN.** NOWPayments posts each status change to `/webhook/nowpayments`, signed in `x-nowpayments-sig`. The webhook is rate-limited per client before the body is read (120 per minute; NOWPayments retries a refused IPN), and JSON nested deeper than 32 levels gets `400`. The signature is an HMAC-SHA512 with `NOWPAYMENTS_IPN_SECRET` over the JSON body with its keys sorted recursively, compared in constant time.
   * Only `payment_status: "finished"` mints a token.
   * `waiting`, `confirming`, `confirmed`, `sending`, `failed` and `expired` get `200 {"ok":true,"ignored":true}`.
   * `partially_paid` (the buyer sent less than the invoice amount) gets the same answer and mints nothing, but is remembered: `/api/claim` then answers `200 {"ready":false,"status":"partially_paid"}` and the page tells the buyer, instead of polling in silence. A later `finished` IPN mints as usual.

**Deterministic, restart-safe tokens.** A token is minted only for a finished payment whose `order_id` is one of ours (`pro-1d:`/`pro-30d:` + 32 hex), in USD, with `price_amount` at least the tier's price. Its expiry is `settlement time + tier days`, so the buyer gets the full duration however long the payment took to settle, and the same payment record always yields the same token:
* the settlement time is the finished payment's `updated_at`, kept between `created_at` and `created_at + 7 days` so a later update to the record cannot keep extending a token. If NOWPayments sends no `updated_at`, `created_at + 6 h` is used;
* the IPN carries `created_at`, so it mints without an API call; an IPN without it is resolved through `GET /v1/payment/{payment_id}`;
* a claim by payment ID that misses the in-memory record is answered from `GET /v1/payment/{payment_id}`, if that payment's `order_id` is the one presented. That covers a claim after a server restart, or one that arrives before the IPN, and returns the same token;
* those lookups draw on a global budget (`NOWPAYMENTS_MAX_LOOKUPS_PER_MIN`). When it is spent the claim gets `503` with `Retry-After`. Tokens already recorded from an IPN are served without a lookup, and a lookup made for a signed IPN is exempt;
* a claim by `invoiceId` is answered only from the record of a received IPN, because NOWPayments has no lookup by invoice ID with an API key;
* the claim window is the settlement time plus `CLAIM_TTL_HOURS`;
* if NOWPayments is unreachable, a claim gets `503` with `Retry-After: 30`, and an IPN that needed a lookup gets `502` (so NOWPayments retries);
* "not finished yet" answers are cached for 30 s, per payment ID and order ID pair;
* a redelivered IPN never mints twice.

After the window, `/api/claim` returns `404`. Logs never contain payment, invoice or order IDs, tokens, the API key or lookup URLs.

**Token format.** `v2.<key ID>.<expiry>.<signature>`: the key ID is the first 8 hex digits of `HMAC-SHA256(secret, "darkp2p/pro-token/key-id")` and names the secret without revealing it; the expiry is Unix seconds; the signature is the hex `HMAC-SHA256(secret, "v2.<key ID>.<expiry>")`. Case and surrounding spaces do not matter.

**Rotating the secret.** Move the old value to `PRO_TOKEN_SECRET_PREVIOUS`, set a new `PRO_TOKEN_SECRET`, and restart. Tokens already sold keep working until they expire, new ones are signed with the new secret, and once `PRO_TOKEN_DAYS` (30 by default) have passed the previous secret can be removed. Only one previous secret is kept, so do not rotate twice within that time unless the tokens signed by the oldest secret should end. There is no revocation list: a leaked token stays valid until its expiry, unless the secret is rotated and the previous one dropped at once, which ends every token sold so far.

---

## Self-Hosting with Docker

### Prerequisites
* A Linux VPS (1 GB RAM / 1 vCPU is sufficient) with Docker and Docker Compose installed.
* DNS `A` records for `yourdomain.com` and `turn.yourdomain.com` pointing to the server's public IPv4 address.

### 1. Clone & Configure Environment

```bash
git clone https://github.com/YOUR_USERNAME/darkp2p.git
cd darkp2p

cat <<EOF> .env
DOMAIN=yourdomain.com
ONION_HOST=
TURN_HOST=turn.yourdomain.com
TURN_PUBLIC_IP=203.0.113.10
TURN_SECRET=$(openssl rand -hex 32)
TURN_TTL=3600
PRO_TOKEN_SECRET=$(openssl rand -hex 32)
PRO_TOKEN_DAYS=30
CLAIM_TTL_HOURS=48
NOWPAYMENTS_API_KEY=
NOWPAYMENTS_IPN_SECRET=
EOF
chmod 600 .env
```

Replace `203.0.113.10` with the server's public IPv4. `scripts/gen-turnserver-conf.sh` refuses to run without `TURN_PUBLIC_IP`. All configuration lives in `.env`: Compose passes it to the `darkp2p` container as-is (`env_file`), and `docker-compose.yml` itself holds no secrets. See **Configuration** above and `.env.example`.

Then generate coturn's config from `.env`. Do this before step 3: if `docker compose up` runs first, Docker creates `coturn/turnserver.conf` as a directory (see **coturn configuration and logging policy** for the fix).

```bash
sudo scripts/gen-turnserver-conf.sh
```

If `TURN_HOST` resolves to a DigitalOcean Reserved IP or another 1:1-NAT address, also set `TURN_LISTEN_IP` and `TURN_EXTERNAL_IP` first (see **Reserved IPs and other 1:1 NAT**).

### 2. Configure Firewall (Ubuntu/Debian)

Opens only SSH (rate-limited), Caddy (`80/tcp`, `443/tcp`, `443/udp`), and `coturn` (`3478/tcp+udp`, `49160-49200/udp`). It also sets `IPV6=yes` in `/etc/default/ufw` so IPv6 is filtered too. Set `SSH_PORT` if SSH is not on 22:

```bash
sudo SSH_PORT=22 ./setup-ufw.sh
```

Ports published by Docker (Caddy's `80`/`443`) bypass UFW, because Docker inserts its own iptables rules ahead of UFW's. coturn uses host networking, so UFW does govern its ports.

#### Cloud firewall (DigitalOcean)

Because of that bypass, UFW alone does not decide what reaches the Docker-published ports. A firewall in front of the server does. On DigitalOcean, attach a Cloud Firewall to the Droplet with these rules, and keep UFW as the second layer. Use `0.0.0.0/0` and `::/0` as sources unless noted.

| Direction | Protocol | Ports | For |
|---|---|---|---|
| Inbound | TCP | `22` (or `SSH_PORT`) | SSH. Restrict the source to your own addresses if you can. |
| Inbound | TCP | `80`, `443` | Caddy (ACME HTTP-01, HTTPS) |
| Inbound | UDP | `443` | Caddy HTTP/3 |
| Inbound | TCP and UDP | `3478` | coturn STUN/TURN |
| Inbound | UDP | `49160-49200` | coturn relay range |
| Outbound | TCP, UDP, ICMP | all | tor circuits, coturn relaying to peers on any UDP port, ACME, NOWPayments, DNS |

A Cloud Firewall denies inbound traffic that no rule allows, so a missing relay range or `3478/udp` rule breaks TURN while every container still looks healthy. Outbound UDP must stay open to all ports: peers choose their own. Nothing else should be published: `darkp2p`'s `3000`/`3001` and tor have no published ports.

#### IPv6

* **Compose network.** The `internal` bridge network is IPv4-only. Caddy's published ports are still bound on the host's IPv6 addresses. Depending on the Docker version, an IPv6 client is then either not forwarded at all, or forwarded by Docker's userland proxy and seen by Caddy as coming from the bridge gateway address. In the second case every IPv6 visitor shares one rate-limit bucket (`MAX_CONNS_PER_IP`, 6 by default) and they lock each other out.
* **`AAAA` for `DOMAIN`.** Do not publish one unless the compose network has IPv6 (`enable_ipv6: true` on `internal`, with a Docker daemon that manages `ip6tables`) and you have confirmed that two IPv6 clients are counted separately. Without an `AAAA` record everything runs over IPv4.
* **`AAAA` for `TURN_HOST`.** coturn uses host networking and, without `TURN_LISTEN_IP`, listens on the host's IPv6 addresses too. `TURN_PUBLIC_IP` and the relay check cover IPv4 only, so IPv6 TURN is untested: leave the record out. With `TURN_LISTEN_IP` set there is no IPv6 listener at all.
* **Firewalls.** `setup-ufw.sh` sets `IPV6=yes`, so its rules cover both families. A Cloud Firewall needs `::/0` in the sources for IPv6 to pass. A Droplet with IPv6 enabled is reachable over it whether or not DNS says so, so filter it in either case.

### 3. Launch

`package-lock.json` is committed, so there is nothing to generate.

```bash
docker compose up -d --build
```

Verify that Caddy obtained a TLS certificate and all four containers (`caddy`, `darkp2p`, `tor`, `coturn`) are running. `coturn` has no logs by design.

```bash
docker compose ps
docker compose logs -f caddy
```

A running `coturn` container does not prove that it relays: a bad `denied-peer-ip` rule starts cleanly and then answers every peer with `403 Forbidden IP`, and with logging off nothing shows it. Check the relay itself:

```bash
sudo scripts/check-turn-relay.sh
```

It reads `TURN_PUBLIC_IP` and `TURN_SECRET` from `.env` and uses the `turnutils_uclient` and `turnutils_peer` tools from the pinned coturn image to send packets through the running server two ways: to an echo peer on the host, and relay-to-relay (both peers on TURN, as when each ticks "Hide my IP"). Both lines must read `PASS`. Run it again after changing `scripts/gen-turnserver-conf.sh` or the coturn image.

### 3b. Enable the Onion Mirror (Optional)

The `tor` container publishes a v3 hidden service that forwards to Caddy's internal listener (`caddy:8081`), and Caddy passes everything except `/downloads/` on to the server's onion listener (`darkp2p:3001`). Its keys live in the `tor_data` volume, so the address survives restarts and rebuilds. Leave `ONION_HOST` empty on first launch. Once tor has generated the address:

```bash
docker compose exec tor cat /var/lib/tor/hidden_service/hostname
# set ONION_HOST=<that hostname> in .env, then:
docker compose up -d darkp2p
docker compose restart tor
```

Recreating `darkp2p` makes it send `Onion-Location` and allow the onion origin.

The page needs JavaScript. Tor Browser's "Safest" security level turns it off, on both the domain and the onion address: the share-link field then stays empty and the page shows a notice saying to switch to "Standard" (shield icon) and reload.

**Restart tor every time `caddy` is recreated** — after a change to `DOMAIN`, `DOWNLOADS_UPSTREAM` or the caddy image, or a `--force-recreate`. tor resolves `caddy` in `tor/torrc` (`HiddenServicePort 80 caddy:8081`) once, when it starts. A recreated `caddy` can come back with a different container address, and tor would keep forwarding to the old one (Caddy itself looks `darkp2p` up for each connection, so recreating `darkp2p` alone needs nothing): the onion site then fails while the clearnet site works. `docker compose restart tor` keeps the keys and the address. `docker compose up -d` on its own does not restart tor, because nothing in tor's own configuration changed. Onion clients are always identified by the `3001` listener, never by headers.

#### Backing up the onion keys

The `.onion` address is derived from `hs_ed25519_secret_key` in the `tor_data` volume. If that volume is lost (`docker compose down -v`, a new server, a disk failure), the address is gone for good and every bookmark and link to it stops working. Export the keys once, after tor has created them:

```bash
scripts/backup-onion-keys.sh backup            # writes onion-keys-<date>.tar, mode 0600
```

The archive holds `hostname`, `hs_ed25519_public_key` and `hs_ed25519_secret_key`. **Anyone with the secret key can run your onion address.** Move the file off the server to offline or encrypted storage (for example `gpg -c onion-keys-*.tar`, then delete the plain file), and never commit it.

To restore on a new server or after the volume was lost, with the repository and `.env` in place:

```bash
scripts/backup-onion-keys.sh restore onion-keys-<date>.tar
```

It checks that the archive holds exactly those three files, and that the hostname is the one the public key gives. It then stops `tor`, unpacks the keys into a staging directory in the volume as the `tor` user (mode 600), swaps that in for `hidden_service` (the replaced keys stay in `hidden_service.prev`), and starts `tor` again, also if a step failed. Last, it checks that tor serves the archive's hostname. `backup` and `restore` refuse to run while another one is running. Check that `ONION_HOST` in `.env` matches the printed hostname, and recreate `darkp2p` if you changed it (then restart `tor`, as above).

### 3c. Manual checks on the server

These depend on the host and the provider, and no test in this repository covers them. Run them after the first deploy and after a change to the firewall, the addresses or the images.

1. `docker compose ps`: four containers `Up`, and `darkp2p` `healthy`. A `coturn` that keeps restarting with exit 126 means its capability set no longer matches the image (see **Containers**).
2. `ls -l coturn/turnserver.conf`: a regular file, mode `-rw-------`, owner `65534:65533`. Not a directory.
3. `sudo scripts/check-turn-relay.sh`: both lines `PASS`.
4. From a machine outside the provider's network, TURN through the public name: `turnutils_uclient` against `TURN_HOST`, or a Pro room between two networks with *Hide my IP from peer* ticked on both sides. With a Reserved IP this is the only check that the address reaches coturn and that relayed packets return from it.
5. From outside, with the cloud firewall attached: `80/tcp`, `443/tcp`, `443/udp`, `3478/tcp+udp` and `49160-49200/udp` answer, and `3000`, `3001` and anything else do not.
6. Open the `.onion` address in Tor Browser after any step that recreated `darkp2p`.
7. `docker stats --no-stream`: `tor` and `coturn` stay well under their 256 MB limits under normal load. A container killed at its limit shows `OOMKilled` in `docker inspect`.
8. If an `AAAA` record exists: open the site from two different IPv6 networks and confirm that each can hold its own connections.

### 3d. Upgrading an Existing Install

These changes need action on a server deployed before them:

1. **coturn config:** run `sudo scripts/gen-turnserver-conf.sh` before `docker compose up`. coturn no longer reads flags from `docker-compose.yml`, and the script needs `TURN_PUBLIC_IP` in `.env`.
2. **tor image:** tor now runs as the unprivileged `tor` user from a pinned image (`tor/Dockerfile`). Keys created by the old root-run container are root-owned, so hand the volume over **once** before starting the new image, or tor refuses the keys and the `.onion` address is lost:
   ```bash
   docker compose build tor
   docker compose run --rm --no-deps --user root --cap-add CHOWN --cap-add DAC_OVERRIDE --cap-add FOWNER --entrypoint chown tor -R tor:tor /var/lib/tor
   docker compose up -d
   ```
3. **tor package pin:** `tor/Dockerfile` pins `tor=0.4.9.17-r0` from Alpine 3.23. If `docker compose build tor` reports the version as unavailable, Alpine has moved on: bump the pin to the version listed at https://pkgs.alpinelinux.org/packages?name=tor&branch=v3.23.
4. **Wire format v3:** clients of different page versions cannot talk to each other. After deploying, everyone must reload open tabs; a stale tab shows *"Peer is running an outdated DARKP2P page — both sides reload"*.
5. **`ONION_PORT`:** onion traffic must use the dedicated `3001` listener, which compose sets. Outside compose, `ONION_HOST` without `ONION_PORT` refuses to start.
6. **Capabilities and memory limits:** `tor` and `coturn` now run with `cap_drop: ALL` (coturn keeps `NET_BIND_SERVICE`), `mem_limit: 256m` and `pids_limit: 128`. `docker compose up -d` recreates both. Afterwards run `sudo scripts/check-turn-relay.sh` and open the onion address.
7. **`DOMAIN` is required by compose:** every `docker compose` command stops with `set DOMAIN in .env` if it is missing or empty.
8. **Pro token format v2:** tokens now read `v2.<key ID>.<expiry>.<signature>`. Tokens in the first format (`<expiry>.<signature>`) are **no longer accepted**. If you sold or handed out any, mint replacements with the snippet under **4. Minting a Stateless TURN Relay Token** (one per buyer, with the same expiry) before upgrading. darkp2p.com had sold none.
9. **Onion circuits (`tor/torrc` and `ONION_PROXY_PROTOCOL`):** tor now prefixes each onion connection with a PROXY line, and darkp2p requires it. Recreate both together, or every onion connection fails until they match: `docker compose up -d --force-recreate tor darkp2p`.
10. **`/health` body:** it now reads `ok` followed by two level lines. A monitor that compares the whole body with `ok` must match the first line instead (the container healthcheck already does).
11. **Onion service through Caddy (desktop downloads):** `tor/torrc` now forwards to `caddy:8081` instead of `darkp2p:3001`, and Caddy mounts `/srv/darkp2p-downloads`. After pulling, run `docker compose up -d` and then `docker compose restart tor`; until tor restarts, the onion site works as before but has no `/downloads/`. Create the directory first if you publish desktop releases (see **Desktop downloads**); Docker otherwise creates it empty and owned by root.

### 3e. Desktop downloads (Optional)

Caddy serves the desktop app's releases at `/downloads/` from `/srv/darkp2p-downloads` on the host (`DOWNLOADS_DIR`), on the site and on the onion service. `server.js` never handles an installer. Nothing is listed: `/downloads/` is a plain page of links that the publish script writes, names that start with a dot (the script's lock and staging area) answer 404, and Caddy keeps no access log.

```
/downloads/latest.json                 the updater's manifest (the onion service serves latest.onion.json under this name)
/downloads/keys/release.pub            the release key; updater.pub beside it
/downloads/vX.Y.Z/darkp2p-X.Y.Z-...    the installers, each with an updater .sig
/downloads/vX.Y.Z/SHA256SUMS.txt       and SHA256SUMS.txt.minisig
```

Once, on the server (the user is the one `scripts/publish-desktop.sh` logs in as):

```bash
sudo install -d -o "$USER" -m 755 /srv/darkp2p-downloads
```

**Cutting a release** (`.github/workflows/desktop-release.yml`):

1. Set the new version in `desktop/Cargo.toml` (`[workspace.package]`, the only place it lives), refresh `desktop/Cargo.lock` (`cargo metadata --offline` in `desktop/`) and merge that to `main`.
2. Tag that commit on `main` and push the tag: `git tag desktop-vX.Y.Z origin/main && git push origin desktop-vX.Y.Z`. The workflow refuses a tag that does not match the version, is not on `main`, or is not newer than every earlier `desktop-v*` tag.
3. Approve the run in the `desktop-release` environment. It builds and smoke-tests every installer, signs them with the updater key, and creates a **draft** release for the tag. Do not create the release by hand: the workflow will not touch a published one.
4. `gh release download desktop-vX.Y.Z -D desktop-X.Y.Z`, compare its `SHA256SUMS.txt` with the one in the draft's notes, and sign it on the offline machine: `minisign -Sm desktop-X.Y.Z/SHA256SUMS.txt -s ~/.minisign/darkp2p-release.key`. Attach the `.minisig` to the draft.
5. Publish to the server (below), then publish the draft.

To publish a release, from a checkout on the maintainer's machine, after signing `SHA256SUMS.txt` offline (`desktop/packaging/keys/README.md`):

```bash
ONION_HOST=<address>.onion scripts/publish-desktop.sh desktop-X.Y.Z <user>@<server>
```

The script verifies every signature and checksum against the keys pinned in the repository, uploads into a staging directory, renames it to `vX.Y.Z`, and switches `latest.json` last, so a failed upload is never offered. It keeps the newest two versions. Leave `ONION_HOST` out when there is no onion service.

**Checking a download.** `/download` explains it for users. In short: `sha256sum -c --ignore-missing SHA256SUMS.txt` (or `Get-FileHash` on Windows), then `minisign -Vm SHA256SUMS.txt -p release.pub`. The release key (minisign, key ID 9F7B8A08CD41F75E), also printed on `/download`:

```
RWRe90HNCIp7n9JTcNElPV7u+obhSPsdHPu+JAEiCAZTTo/uj3oNvjsv
```

A test keeps both equal to `desktop/packaging/keys/release.pub`.

**Updates in the app.** The app asks for `/downloads/latest.json` only when the user asks, or at startup if they turned that on. The request carries no version, system or identifier. In Tor mode it goes through the Tor SOCKS proxy by name, to the onion service when the build has its address (`desktop/packaging/keys/onion-host`). The app installs only a newer version whose installer verifies against the updater key compiled into it, with the version inside the signed comment, from this version's own path under `/downloads/` on the host the manifest came from.

**Moving the bytes elsewhere.** If downloads use too much of the server's transfer allowance, set `DOWNLOADS_UPSTREAM` in `.env` and run `docker compose up -d caddy` and `docker compose restart tor`. Installers are then redirected to that host; the manifest, checksums, signatures and keys stay here, so what users verify against does not move.

### 4. Minting a Stateless TURN Relay Token (Optional)

Free rooms use STUN only. If either peer in a room provides a valid signed token, both peers receive ephemeral `coturn` TURN credentials:

```bash
docker compose exec darkp2p node -e '
const crypto = require("crypto");
const secret = process.env.PRO_TOKEN_SECRET;
const keyId = crypto.createHmac("sha256", secret).update("darkp2p/pro-token/key-id").digest("hex").slice(0, 8);
const body = `v2.${keyId}.${Math.floor(Date.now() / 1000) + 30 * 86400}`;
console.log(`${body}.${crypto.createHmac("sha256", secret).update(body).digest("hex")}`);
'
```

To sell tokens automatically with crypto payments, set `NOWPAYMENTS_API_KEY` and `NOWPAYMENTS_IPN_SECRET`. See **Pro payments and claims** above.

Either peer can tick *Hide my IP from peer*. With a Pro token this forces TURN-only ICE (`iceTransportPolicy: "relay"`), so the other side sees coturn's address instead of yours. Without TURN the page uses the WebSocket relay instead, as the Android app does; it never falls back to a direct connection. Changing the box in an open room rejoins it under the new setting (and says so), unless the change makes no difference, such as turning it on while already on the relay. *Force WebSocket relay* skips WebRTC entirely and relays the encrypted frames through the server, within the room's relay budget. Unticking it while on the relay leaves and rejoins the room, so both peers negotiate again and can connect directly (which shows each peer the other's IP).

**Relay limits in practice.** A frame over the room's cap is dropped, not relayed, and both peers get one `relay-limit-exceeded` notice; the socket stays open, and only a sender that goes on for another 8 MB is closed. A room with less than 4 KB of budget left does not start the relay at all and holds no relay slot; the page says the budget is used up instead of attempting a key handshake. The page's reconnect back-off resets only after a signaling connection has stayed up for 10 s.

---

## CI and Releases

Every pull request to `main` runs `.github/workflows/ci.yml` and `codeql.yml`:

* **Node:** `npm audit --omit=dev`, `npm run check`, `npm test`, the compose check, an image build, a Trivy scan of the image (HIGH or CRITICAL findings with a fix fail the build), a smoke test that waits for `/health`, and `scripts/downloads-smoke.mjs`: `caddy validate`, then `/downloads/` through Caddy's public and onion listeners (ranges, signatures, hidden paths, the `DOWNLOADS_UPSTREAM` redirect, each circuit's own limit) and Caddy's memory during 50 parallel downloads.
* **Browser:** `test/browser.test.mjs` in headless Chromium. Playwright is installed by the job only; it is not a dependency of the project.
* **Android:** `./gradlew check` and both APK flavors, with the Chromium interop test switched on, and the on-device tests on emulators (API 29 and 34).
* **CodeQL:** JavaScript and Kotlin, also weekly.

Workflows have read-only tokens by default, and every action and image is pinned by commit or digest. Dependabot (`.github/dependabot.yml`) opens weekly update pull requests for npm, the actions, the Dockerfiles, the compose images and Gradle.

### Cutting a release

1. Set `"version"` in `package.json` (and `package-lock.json`, with `npm version X.Y.Z --no-git-tag-version`), merge to `main`.
2. Tag the merge commit and push the tag:
   ```bash
   git tag -a vX.Y.Z -m vX.Y.Z
   git push origin vX.Y.Z
   ```
3. `.github/workflows/release.yml` checks that the tag matches `package.json` and that the tagged commit is on `main`, runs the tests, pushes the server image to `ghcr.io/<owner>/darkp2p:X.Y.Z` (and `:latest` when it is the highest version tag), and creates a GitHub release whose notes give the image digest and the CSP hash of the page's inline script. After the first release, check the package's visibility under the repository's *Packages*: a new GHCR package can start private, and only a public one can be pulled without logging in.

Releases run in the `release` environment. To require an approval before anything is published, add a reviewer under *Settings → Environments → release*; to stop others from creating `v*` tags, add a tag ruleset under *Settings → Rules*.

The CSP hash lets anyone check that the page a server sends is the released one: compare the `'sha256-…'` in the release notes with the `Content-Security-Policy` header of the live site, or recompute it from a checkout with `node scripts/page-hash.mjs`. A self-hosted install can pin the published image by digest instead of building it.

## License

MIT. See [`LICENSE`](LICENSE).
