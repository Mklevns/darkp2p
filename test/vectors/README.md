# darkp2p/v3 test vectors

Two committed JSON files tie the clients to one wire format. A new client (the
desktop client in `desktop/`, or any third implementation) is at parity when it
reproduces every group of `v3.json` and accepts every frame of
`android-v3.json`.

| File | Produced by | Regenerate with | Checked by |
|---|---|---|---|
| `v3.json` | the page's own code: `export.mjs` cuts the `darkp2p-framing` block and the link parser out of `public/index.html` and runs them with a seeded random source | `node test/vectors/export.mjs` | `npm test` (fails while the file is stale), Android `:protocol` tests, `desktop/protocol` tests (Phase D1) |
| `android-v3.json` | Android `:protocol` (`AndroidVectorsTest`) | `./gradlew :protocol:test -PwriteVectors` in `android/` | `npm test`: the page decrypts each frame and its state machines accept the transfer |

Do not edit either file by hand. After a wire change in `public/index.html`,
regenerate `v3.json`; the other clients' tests then show what they must change.

## Conventions

* **Byte strings** are lowercase hex. Base64URL appears only where the wire
  carries it (link keys, nonces inside control JSON).
* **Frame types and roles** are their wire byte values: `HELLO` 0x20 (32),
  `CTRL` 0x21 (33), `DATA` 0x22 (34); initiator 1, responder 2.
* **`json`** fields are the exact control-message text, byte for byte. Field
  order matters: a client must serialize the same keys in the same order.
* **Integers** are JSON numbers. Every value fits in a double; `seq` reaches
  `0xFFFFFFFF` and sizes reach `2^53 - 1`.
* **Groups that the page's state machines produce** record what the page did,
  including how it handles bad input. Matching them means matching those
  decisions, not just the happy path.

## Wire summary

What the groups exercise, for readers without `public/index.html` at hand. The
README of the repository has the full protocol.

* **Frame:** `type (1) ‖ transferId (16) ‖ seq (4, big-endian) ‖ iv (12) ‖ AES-256-GCM ciphertext ‖ tag (16)`.
  The header is 33 bytes; the overhead per frame is 49.
* **AAD:** `"DP3" ‖ type (1) ‖ senderRole (1) ‖ transferId (16) ‖ seq (4, big-endian)`, 25 bytes.
  The sender's role is not on the wire: the receiver supplies the peer's role,
  so a reflected frame fails authentication.
* **Hello key:** `HKDF-SHA256(ikm = roomKey, salt = transferId, info = "darkp2p/v3/hello")`, 32 bytes.
* **Transfer key:** `HKDF-SHA256(ikm = roomKey, salt = transferId ‖ initNonce ‖ respNonce, info = "darkp2p/v3/transfer")`, 32 bytes.
* **Safety number:**
  * `commit = SHA-256("darkp2p/v3/sas-commit" ‖ sasNonce)`.
  * `bits = HKDF-SHA256(ikm = roomKey, salt = initNonce ‖ respNonce ‖ initSasNonce ‖ respSasNonce, info = "darkp2p/v3/sas:" ‖ lowercase(roomId))`, first 4 bytes.
  * The number is the big-endian uint32 of `bits`, mod 1 000 000, as six digits split `"ddd ddd"`.

## `v3.json`

Top level: `format` (`"darkp2p/v3"`), `about`, `encoding`, then one key per group.

### `constants`

An object of the page's protocol constants, by their names in
`public/index.html`. Numbers are bytes, milliseconds or counts as the name says.
The arrays are `LEGACY_FRAME_TYPES` (`[1, 2, 17, 18]`, frame types of the
pre-v3 protocol), `ABORT_REASONS` and `DECLINE_REASONS`. A client should assert
its own constants against these, not copy the file at run time.

### `links`

Array of `{ name, hash, valid }`, plus `roomId`, `key` and `fragment` when
`valid` is true.

* `hash` is the input exactly as `location.hash` would hold it. The page drops
  its first character, whatever it is (see the "no leading #" case).
* `valid: false` means the page ignores the fragment and makes a new room.
* `roomId` is the room ID as parsed, case kept (one case is upper case).
* `key` is the 32-byte key, hex.
* `fragment` is the canonical form the page would write back: room ID, `:`, and
  the key as unpadded Base64URL.

The cases cover room-ID length limits (16 to 64 hex), padding, the standard
Base64 alphabet, non-zero trailing bits (accepted), extra parts, and a query
string inside the fragment.

### `hkdf`

Array of `{ name, ikm, salt, info, okm }`, all hex, `okm` 32 bytes.

* The first three are RFC 5869 test cases 1 to 3, truncated to 32 bytes.
* The rest alternate `kind: "hello"` and `kind: "transfer"`. They also carry
  `roomKey`, `transferId` and, for transfer keys, `initNonce` and `respNonce`,
  so a client can check its key derivation from protocol inputs, not only from
  raw HKDF inputs.

### `aad`

Array of `{ type, role, transferId, seq, aad }`: every frame type and role, each
with `seq` 0, 1, `0x01020304` and `0xFFFFFFFF`.

### `frames`

Object `{ roomKey, initNonce, respNonce, frames }` for one session.

`frames` is an array of
`{ name, type, role, transferId, seq, key, iv, json?, payload, frame }`:

* `key` is the raw AES key the frame was sealed with: the hello key for type
  32, the transfer key for the others.
* `iv` is the 12-byte IV inside `frame`.
* `json` is present for control frames; `payload` is its UTF-8 bytes.
* `frame` is the whole frame.

Encoding with the given `key` and `iv` must give `frame` exactly, and decoding
`frame` must give `payload`.

The control frames are one of each message the page sends: hello, hello-ack,
meta (one with non-ASCII text), done, accept, the three decline reasons, ack,
final ack, complete and the four abort reasons. The data frames are 1, 255, 0
and 16 000 bytes, one at `seq` `0xFFFFFFFF`, and one sent by the responder.

### `framesBad`

Frames that must be refused, and the error class the page reports. The session
is `{ roomKey, initNonce, respNonce }`.

* `base` is a valid data frame from role `peerRole`.
* Decoding means: `decodeFrame(frame, peerRole, lookup)`, where `lookup`
  returns the session's transfer key for the transfer ID in the frame, whatever
  the frame type.
* `code` is one of:
  * `"ok"`: it decodes;
  * `"malformed"`: refused before decryption (length, type);
  * `"auth"`: AES-GCM authentication failed;
  * `"legacy"`: a pre-v3 frame type, which the page reports as an outdated peer.

The fields:

* `bitFlips`: `[byteIndex, bit, code]` for every bit of `base`. A flip in the
  type byte gives `"malformed"`, `"legacy"` or `"auth"`, depending on the type
  it lands on; a flip anywhere else gives `"auth"`.
* `truncations`: `[length, code]` for every prefix of `base`.
* `others`: `{ name, frame, peerRole, code }`. The cases are:
  * a reflected frame (wrong `peerRole`);
  * each legacy type, at full length and one byte long;
  * unknown types;
  * a trailing byte;
  * another room key;
  * swapped session nonces.

### `meta`

Array of `{ json, meta }` or `{ json, error }`: the page's `parseMeta` applied
to `JSON.parse(json)`.

* `meta` is `{ name, size, mime, chunks }` as accepted. The name is already
  sanitized: path separators become `_`, and a missing, empty, `null`, `0` or
  `false` name becomes `download.bin`. A missing or non-string `mime`
  becomes `application/octet-stream`.
* `error` is the abort reason sent back (always `"integrity"`).

The cases include:

* chunk counts that do not match `ceil(size / 16000)`, with `chunks` 0 only for
  an empty file;
* sizes up to `2^53 - 1`, and `chunks` up to `MAX_FILE_CHUNKS`;
* `3.0` and `3e0`, which JSON parsers read as the integer 3 (accepted);
* strings, nulls and booleans where numbers belong;
* unsafe names (`../../etc/passwd`, a Windows path), which are accepted and
  sanitized, and names that are numbers or booleans;
* missing fields, extra fields, the wrong `type`, and a duplicate `type` key
  (the last one wins, as in `JSON.parse`).

### `rxTraces` and `txTraces`

Scripted calls on the page's receive state machine (`RxStateMachine`) and send
window (`TxWindow`), with the result of each call and the state after it.

Each trace is `{ name, steps }`. Each step is `{ op, args, ret?, error?, state? }`:

* `op: "new"` constructs the object from `args[0]`; a trace may construct
  several in turn, and each later step applies to the latest.
* `ret` is the return value, omitted when the method returns nothing.
* `error` is the abort reason the call threw (a protocol error). Calls that throw
  leave the state as shown.
* `state` is the snapshot after the call. It is omitted only when a `new` failed
  and there is no object yet.
* Times (`now`, `since`) are plain milliseconds: the traces inject the clock.

**Receive** (`new` takes the parsed meta):

| op | args | ret |
|---|---|---|
| `accept`, `decline`, `complete` | none | none |
| `nextReplySeq` | none | the `seq` for the next reply frame |
| `onData` | `seq`, `byteLength` | `{ ack }`: the chunk count to acknowledge now, or `null` |
| `onDone` | `seq`, the done message | `{ ack }`: the final ack |
| `abort` | none | whether an abort frame should be sent |
| `onAbort` | `seq` | none |

The receive snapshot is `{ phase, active, expectedSeq, chunks, bytes, replySeq }`.
`phase` is one of `offered`, `receiving`, `verifying`, `complete`, `declined`
or `aborted`.

**Send** (`new` takes `{ chunks, now, window?, acceptTimeoutMs?, ackStallMs?, completeTimeoutMs? }`):

| op | args | ret |
|---|---|---|
| `canSendData` | none | whether a data frame may go now |
| `nextDataSeq` | `now` | the `seq` of the data frame to send |
| `doneSeq` | `now` | the `seq` of the done frame |
| `onReply` | `seq`, the reply message (any JSON value), `now` | the reply's type as handled |
| `timedOut` | `now` | `null`, or what was being waited for: `accept`, `ack`, `complete` or `unconfirmed` |
| `abortSeq` | reason | the `seq` for an abort frame, or `null` if none is due |
| `endUnconfirmed` | none | whether the transfer ends as sent but unconfirmed |

The send snapshot is `{ phase, active, inFlight, dataSent, acked, forwardSeq,
expectedReplySeq, since, declineReason, abortReason, doneAcked }`. `phase` is
one of `offered`, `sending`, `awaiting-complete`, `delivered`, `declined`,
`aborted` or `unconfirmed`.

The named traces cover the main paths. The `random walk` traces are seeded
sequences of mostly valid calls with some wrong ones; they pin down every
decision, including the order in which checks fail.

### `relayBudget`

Object `{ wireBytes, runs }`, for the WebSocket relay's byte budget.

* `wireBytes` is an array of `{ size, chunkSize, wireBytes }`: the relay bytes a
  file of `size` bytes costs. The formula is
  `size + chunks·49 + (ceil(chunks/64) + 1)·(49 + 32) + 1024`, with
  `chunks = ceil(size / chunkSize)`.
* `runs` is an array of `{ name, init, steps }` or `{ name, init, error: "range" }`.
  * `init` is the server's `{ cap, remaining }`. It is refused (`"range"`) when
    either value is missing, negative, fractional, or when `remaining > cap`.
  * Each step is `{ op, args, remaining, ret? }`, where `op` is
    `fits(size, chunkSize)` (returns a boolean) or `charge(bytes)`.
  * `charge` ignores anything but a positive integer and stops at 0.

### `reconnectDelay`

Array of `{ attempt, rand, delayMs }`.

* The delay is `round(min(30000, 1000·2^n) · (0.8 + 0.4·r))`.
* `n` is `attempt` clamped to 0..16, and 0 when it is not a positive integer.
* `r` is `rand` when it is in `[0, 1)`, else 0.5.

### `candidates`

Array of `{ candidate, exposesIp }`.

* `candidate` is what the browser gives for an ICE candidate: an object with a
  `candidate` line, and sometimes the parsed `type`, `address` and
  `relatedAddress`, which take precedence over the line. A few entries are
  deliberately malformed, `null` among them.
* `exposesIp` says whether signalling the candidate would reveal one of this
  device's addresses:
  * a `host` candidate does, unless its address is an mDNS `.local` name;
  * a `relay` candidate does only when its related address is present and not
    `0.0.0.0` or `::`;
  * anything else does, unreadable lines included.
* The page uses this to tell the user whether their IP address was signalled
  (the IP status badge). The desktop client's candidate filter (Phase D2) also
  refuses to signal such a candidate in relay mode.

### `transferKeyCache`

Array of `{ max, order, hits }` for the transfer-key LRU.

* `order` lists indices of transfer IDs requested in turn from a cache of size
  `max`.
* `hits[i]` says whether request `i` was served from the cache (true) or
  derived again.
* A hit refreshes the entry; when the cache is full, the least recently used
  entry is evicted.

### `sas`

Array of `{ name, roomKey, roomId, initNonce, respNonce, initSasNonce,
respSasNonce, initCommit, respCommit, number, initHello, initHelloAck }`. The
safety number is computed as in the wire summary.

* One `roomId` is upper case; the number uses its lower-case form.
* One `roomId` is 64 hex characters.
* `initHello` and `initHelloAck` are the initiator's hello and hello-ack exactly
  as serialized when both sides offer `"sas"`:
  * the hello carries `caps: ["sas"]` and `sasCommit` (Base64URL of the commit);
  * the hello-ack carries `sasNonce` (Base64URL).

### `qr`

Array of `{ name, text, version, mask, rows }`. This is the share-link QR code
as the page draws it: error-correction level M, byte mode, UTF-8.

* `rows` holds one string of `0` and `1` per module row, `1` being dark.
* The sizes sit on version boundaries: 14 bytes is the most version 1 holds, and
  181 is the first size that needs version 10, with its 16-bit length field.

## `android-v3.json`

Frames sealed by Android's `:protocol`, for the page and other clients to read.

* Top level: `format`, `about`, `roomKey`, `initNonce` and `respNonce` (the
  session), `transfer`, and `frames`.
* `transfer` is `{ transferId, chunks, size }`: the one complete transfer in the
  file, 70 chunks so that one mid-transfer ack occurs.
* `frames` is an array of `{ type, role, transferId, seq, json?, payload, frame }`,
  in sending order:
  1. the handshake both ways: hellos offering `caps: ["chat"]`, then hello-acks;
  2. the transfer: meta (a name with quotes, a backslash, non-ASCII text and a
     control character), accept, the data frames, ack 64, done, the final ack
     and complete;
  3. further transfers that end in each decline and abort reason.
* Keys are not included: a reader derives them from `roomKey` and the session
  nonces as in the wire summary, which is what this file tests.

A client passes when it decrypts every frame, reads each control message, and
its own receive state machine accepts the transfer with the expected acks.
