// The safety number: an optional extension of the v3 handshake ("sas" in the
// hello's caps). Each side commits to a SAS nonce in its hello and reveals it
// in its hello-ack; both then show HKDF(room key, nonces) as six digits.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createHash, hkdfSync, randomBytes } from 'node:crypto';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import WebSocket from 'ws';
import { startServer } from './helpers/server.mjs';
import { loadPage, roomHash, fakeFile, createFakeRtcNet } from './helpers/page.mjs';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const html = readFileSync(join(ROOT, 'public', 'index.html'), 'utf8').replace(/\r\n?/g, '\n');
const block = /\/\/ ==BEGIN darkp2p-framing==\n([\s\S]*?)\/\/ ==END darkp2p-framing==/.exec(html);
const F = new Function(`${block[1]}
return { importRoomKey, deriveHelloKey, createTransferKeyCache, encodeFrame, decodeFrame, sasCommit,
  deriveSafetyNumber, FRAME_TYPE_HELLO, FRAME_TYPE_CTRL, FRAME_TYPE_DATA, ROLE_INITIATOR, ROLE_RESPONDER };`)();

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const enc = (obj) => new TextEncoder().encode(JSON.stringify(obj));
const dec = (bytes) => JSON.parse(new TextDecoder().decode(bytes));
const b64u = (bytes) => Buffer.from(bytes).toString('base64url');
const SAS_BADGE = /^SAFETY NUMBER: (\d{3} \d{3})$/;

// Independent of the page: node:crypto only.
function commitOf(sasNonce) {
  return createHash('sha256').update('darkp2p/v3/sas-commit').update(sasNonce).digest();
}
function safetyNumber(key, roomId, { initNonce, respNonce, initSasNonce, respSasNonce }) {
  const salt = Buffer.concat([initNonce, respNonce, initSasNonce, respSasNonce].map((b) => Buffer.from(b)));
  const out = Buffer.from(hkdfSync('sha256', key, salt, `darkp2p/v3/sas:${roomId.toLowerCase()}`, 4));
  const digits = String(out.readUInt32BE(0) % 1_000_000).padStart(6, '0');
  return `${digits.slice(0, 3)} ${digits.slice(3)}`;
}

test('the commitment is SHA-256("darkp2p/v3/sas-commit" || nonce)', async () => {
  for (let i = 0; i < 20; i += 1) {
    const nonce = new Uint8Array(randomBytes(32));
    assert.deepEqual(Buffer.from(await F.sasCommit(nonce)), commitOf(nonce));
  }
  await assert.rejects(F.sasCommit(new Uint8Array(31)), /SAS nonce must be 32 bytes/);
});

test('the safety number matches an independent HKDF and depends on every input', async () => {
  const key = new Uint8Array(randomBytes(32));
  const roomId = randomBytes(16).toString('hex');
  const s = {
    initNonce: new Uint8Array(randomBytes(32)), respNonce: new Uint8Array(randomBytes(32)),
    initSasNonce: new Uint8Array(randomBytes(32)), respSasNonce: new Uint8Array(randomBytes(32)),
  };
  const number = await F.deriveSafetyNumber(key, roomId, s);
  assert.match(number, /^\d{3} \d{3}$/);
  assert.equal(number, safetyNumber(key, roomId, s));
  // The room ID's case does not matter (the server lowercases it too).
  assert.equal(await F.deriveSafetyNumber(key, roomId.toUpperCase(), s), number);

  // Changing any input changes the number (checked over many draws: a single
  // input could collide with probability 1e-6).
  const variants = [
    () => [new Uint8Array(randomBytes(32)), roomId, s],
    () => [key, randomBytes(16).toString('hex'), s],
    () => [key, roomId, { ...s, initNonce: new Uint8Array(randomBytes(32)) }],
    () => [key, roomId, { ...s, respNonce: new Uint8Array(randomBytes(32)) }],
    () => [key, roomId, { ...s, initSasNonce: new Uint8Array(randomBytes(32)) }],
    () => [key, roomId, { ...s, respSasNonce: new Uint8Array(randomBytes(32)) }],
    // Swapping roles swaps the salt halves.
    () => [key, roomId, { initNonce: s.respNonce, respNonce: s.initNonce, initSasNonce: s.respSasNonce, respSasNonce: s.initSasNonce }],
  ];
  for (const make of variants) {
    let same = 0;
    for (let i = 0; i < 5; i += 1) if ((await F.deriveSafetyNumber(...make())) === number) same += 1;
    assert.ok(same < 2, `an input change kept the number ${same}/5 times`);
  }

  await assert.rejects(F.deriveSafetyNumber(key, 'not-hex', s), /Invalid room ID/);
  await assert.rejects(F.deriveSafetyNumber(key, roomId, { ...s, respSasNonce: new Uint8Array(8) }), /SAS nonce/);
  await assert.rejects(F.deriveSafetyNumber(new Uint8Array(16), roomId, s), /Room key/);
});

// ---- Two pages ----

async function twoPages({ relay }, fn) {
  const srv = await startServer();
  const hash = roomHash();
  const rtc = relay ? null : createFakeRtcNet();
  const pages = [];
  try {
    const a = loadPage({ port: srv.port, hash, rtc, forceWsRelay: relay });
    pages.push(a);
    await a.waitForLog(/^Connected to signaling broker/);
    const b = loadPage({ port: srv.port, hash, rtc, forceWsRelay: relay });
    pages.push(b);
    await fn(a, b, hash);
  } finally {
    for (const p of pages) p.close();
    await srv.stop();
  }
}

for (const relay of [true, false]) {
  test(`two pages show the same safety number (${relay ? 'WebSocket relay' : 'direct'})`, async () => {
    await twoPages({ relay }, async (a, b) => {
      for (const p of [a, b]) await p.waitFor(() => SAS_BADGE.test(p.el('sasBadge').textContent), 'the safety number');
      const na = SAS_BADGE.exec(a.el('sasBadge').textContent)[1];
      const nb = SAS_BADGE.exec(b.el('sasBadge').textContent)[1];
      assert.equal(na, nb);
      for (const p of [a, b]) {
        assert.equal(p.el('sasBadge').hidden, false);
        assert.ok(p.hasLog(new RegExp(`^Safety number: ${na}\\. Compare it with your peer`)));
        assert.deepEqual(p.logs.filter((l) => l.cls === 'err').map((l) => l.text), []);
      }
    });
  });
}

// ---- A scripted peer on the relay ----

// opts.offerSas: send caps ["sas"] and a commitment. opts.reveal: 'correct' |
// 'wrong' (a nonce that does not match the commitment) | 'none'.
// opts.nonce / opts.sasNonce fix our nonces (default: random).
async function scriptedPeer(port, keyBytes, room, { offerSas = true, reveal = 'correct', nonce, sasNonce } = {}) {
  const ws = new WebSocket(`ws://127.0.0.1:${port}/`, { origin: 'https://test.local' });
  const peer = { ws, frames: [], pageHellos: [], pageAcks: [], role: null };
  const roomKey = await F.importRoomKey(new Uint8Array(keyBytes));
  let keys = null;
  let chain = Promise.resolve();
  peer.nonce = nonce ?? new Uint8Array(randomBytes(32));
  peer.sasNonce = sasNonce ?? new Uint8Array(randomBytes(32));

  const lookup = (transferId, { type }) => {
    if (type === F.FRAME_TYPE_HELLO) return F.deriveHelloKey(roomKey, transferId);
    if (!keys) throw new Error('no session yet');
    return keys(transferId);
  };
  const sendFrame = async (type, seq, payload) => {
    const transferId = new Uint8Array(randomBytes(16));
    const key = await lookup(transferId, { type });
    ws.send(await F.encodeFrame({ type, role: peer.role, transferId, seq, payload, key }));
  };
  peer.sessionNonces = () => {
    const theirs = new Uint8Array(Buffer.from(peer.pageHellos.at(-1).nonce, 'base64url'));
    return peer.role === F.ROLE_INITIATOR
      ? { initNonce: peer.nonce, respNonce: theirs } : { initNonce: theirs, respNonce: peer.nonce };
  };
  // Our hello for the page's latest hello, then our hello-ack.
  peer.hello = async () => {
    keys = F.createTransferKeyCache(roomKey, peer.sessionNonces(), 8);
    const hello = { type: 'hello', v: 3, nonce: b64u(peer.nonce) };
    if (offerSas) Object.assign(hello, { caps: ['sas'], sasCommit: b64u(commitOf(peer.sasNonce)) });
    await sendFrame(F.FRAME_TYPE_HELLO, 0, enc(hello));
    const ack = { type: 'hello-ack', v: 3 };
    if (offerSas && reveal === 'correct') ack.sasNonce = b64u(peer.sasNonce);
    if (offerSas && reveal === 'wrong') ack.sasNonce = b64u(randomBytes(32));
    await sendFrame(F.FRAME_TYPE_CTRL, 0, enc(ack));
  };
  // A new hello of ours (new nonces) while the page keeps its own: the page's
  // session is renewed without a new hello from the page.
  peer.rehello = async () => {
    peer.nonce = new Uint8Array(randomBytes(32));
    peer.sasNonce = new Uint8Array(randomBytes(32));
    await peer.hello();
  };
  peer.sendCtrl = async (transferId, seq, obj) => {
    const key = await lookup(transferId, { type: F.FRAME_TYPE_CTRL });
    ws.send(await F.encodeFrame({ type: F.FRAME_TYPE_CTRL, role: peer.role, transferId, seq, payload: enc(obj), key }));
  };

  ws.on('message', (data, isBinary) => {
    chain = chain.then(async () => {
      if (!isBinary) {
        const msg = JSON.parse(data.toString());
        if (msg.type === 'ready') peer.role = msg.initiator ? F.ROLE_INITIATOR : F.ROLE_RESPONDER;
        return;
      }
      const pageRole = peer.role === F.ROLE_INITIATOR ? F.ROLE_RESPONDER : F.ROLE_INITIATOR;
      let frame;
      try {
        frame = await F.decodeFrame(new Uint8Array(data), pageRole, lookup);
      } catch {
        return;
      }
      const ctrl = frame.type === F.FRAME_TYPE_DATA ? null : dec(frame.payload);
      peer.frames.push({ ...frame, ctrl });
      if (frame.type === F.FRAME_TYPE_HELLO) {
        peer.pageHellos.push(ctrl);
        // The page must not reveal before it has our commitment.
        assert.equal(peer.pageAcks.length, 0);
        await peer.hello();
      } else if (ctrl && ctrl.type === 'hello-ack') {
        peer.pageAcks.push(ctrl);
      }
    }).catch((err) => { peer.error = err; });
  });
  ws.on('error', () => {});
  await new Promise((resolve, reject) => { ws.once('open', resolve); ws.once('error', reject); });
  ws.send(JSON.stringify({ type: 'join', room }));
  peer.waitFor = async (pred, what) => {
    const end = Date.now() + 5000;
    while (!pred()) {
      if (peer.error) throw peer.error;
      if (Date.now() > end) throw new Error(`scripted peer: timed out waiting for ${what}`);
      await sleep(10);
    }
  };
  return peer;
}

async function withPageAndPeer(opts, fn) {
  const srv = await startServer();
  const keyBytes = randomBytes(32);
  const hash = roomHash(keyBytes);
  const roomId = hash.slice(1).split(':')[0];
  const page = loadPage({ port: srv.port, hash, forceWsRelay: true });
  let peer;
  try {
    await page.waitForLog(/^Connected to signaling broker/);
    peer = await scriptedPeer(srv.port, keyBytes, roomId, opts);
    await fn({ page, peer, keyBytes, roomId });
    if (peer.error) throw peer.error;
  } finally {
    page.close();
    if (peer) peer.ws.terminate();
    await srv.stop();
  }
}

const badge = (page) => page.el('sasBadge').textContent;
const errors = (page) => page.logs.filter((l) => l.cls === 'err').map((l) => l.text);

test('a peer that keeps to the commitment gets the number the page shows', async () => {
  await withPageAndPeer({}, async ({ page, peer, keyBytes, roomId }) => {
    await page.waitFor(() => SAS_BADGE.test(badge(page)), 'the safety number');
    await peer.waitFor(() => peer.pageAcks.length === 1, 'the page\'s hello-ack');

    const pageSas = new Uint8Array(Buffer.from(peer.pageAcks[0].sasNonce, 'base64url'));
    // The page's reveal matches the commitment in its hello.
    assert.equal(peer.pageHellos[0].sasCommit, b64u(commitOf(pageSas)));
    const sas = peer.role === F.ROLE_INITIATOR
      ? { initSasNonce: peer.sasNonce, respSasNonce: pageSas } : { initSasNonce: pageSas, respSasNonce: peer.sasNonce };
    assert.equal(SAS_BADGE.exec(badge(page))[1], safetyNumber(keyBytes, roomId, { ...peer.sessionNonces(), ...sas }));
    assert.deepEqual(errors(page), []);
  });
});

test('a peer without the extension: no number, no reveal, and files still flow', async () => {
  await withPageAndPeer({ offerSas: false }, async ({ page, peer }) => {
    await page.waitForLabel(/^DROP FILE HERE OR CLICK TO SELECT/);
    await page.waitFor(() => badge(page) === 'SAFETY NUMBER: PEER\'S APP TOO OLD', 'the no-number badge');
    await peer.waitFor(() => peer.pageAcks.length === 1, 'the page\'s hello-ack');
    // Never revealed to a peer that did not commit.
    assert.deepEqual(Object.keys(peer.pageAcks[0]), ['type', 'v']);

    const file = fakeFile('plain.bin', 20_000);
    page.chooseFile(file);
    await peer.waitFor(() => peer.frames.some((f) => f.ctrl && f.ctrl.type === 'meta'), 'the offer');
    const meta = peer.frames.find((f) => f.ctrl && f.ctrl.type === 'meta');
    await peer.sendCtrl(meta.transferId, 1, { type: 'accept' });
    await peer.waitFor(() => peer.frames.some((f) => f.ctrl && f.ctrl.type === 'done'), 'done');
    const data = peer.frames.filter((f) => f.type === F.FRAME_TYPE_DATA);
    await peer.sendCtrl(meta.transferId, 2, { type: 'ack', seq: data.length, done: true });
    await peer.sendCtrl(meta.transferId, 3, { type: 'complete' });
    await page.waitForLog(/^Delivered: plain\.bin$/);
    assert.deepEqual(errors(page), []);
  });
});

test('a reveal that does not match the commitment fails the session for good', async () => {
  await withPageAndPeer({ reveal: 'wrong' }, async ({ page }) => {
    await page.waitForLog(/^Safety check failed — the peer broke its commitment/);
    assert.equal(badge(page), 'SAFETY NUMBER: FAILED');
    assert.equal(page.dropEnabled, false);
    assert.match(page.label, /^Safety check failed/);
    assert.ok(!SAS_BADGE.test(badge(page)));
  });
});

test('a peer that commits but does not reveal: no number, the session still works', async () => {
  await withPageAndPeer({ reveal: 'none' }, async ({ page }) => {
    await page.waitForLabel(/^DROP FILE HERE OR CLICK TO SELECT/);
    await page.waitFor(() => badge(page) === 'SAFETY NUMBER: RELOAD BOTH SIDES', 'the no-number badge');
    assert.deepEqual(errors(page), []);
  });
});

test('the page reveals its SAS nonce once: a session renewed by the peer alone gets no number', async () => {
  await withPageAndPeer({}, async ({ page, peer }) => {
    await page.waitFor(() => SAS_BADGE.test(badge(page)), 'the first safety number');
    await peer.waitFor(() => peer.pageAcks.length === 1, 'the first hello-ack');

    // The attack this prevents: having seen the page's SAS nonce, choose a new
    // commitment and renew the session to get a second number to search.
    await peer.rehello();
    await peer.waitFor(() => peer.pageAcks.length === 2, 'the second hello-ack');
    assert.equal(peer.pageHellos.length, 1, 'the page sent a new hello');
    assert.deepEqual(Object.keys(peer.pageAcks[1]), ['type', 'v']);
    await page.waitFor(() => badge(page) === 'SAFETY NUMBER: RELOAD BOTH SIDES', 'the no-number badge');
    assert.ok(page.hasLog(/^No safety number for this session \(it was renewed\)/));
  });
});

test('a link altered in transit: the two people see different numbers', async () => {
  // Alice made room r1. The attacker sent Bob the same key with another room
  // ID, and sits in both rooms as the peer, with the same nonces in each: its
  // best try at making the two sessions look alike.
  const srv = await startServer();
  const keyBytes = randomBytes(32);
  const key = b64u(keyBytes);
  const r1 = randomBytes(16).toString('hex');
  const r2 = randomBytes(16).toString('hex');
  const nonce = new Uint8Array(randomBytes(32));
  const sasNonce = new Uint8Array(randomBytes(32));
  const alice = loadPage({ port: srv.port, hash: `#${r1}:${key}`, forceWsRelay: true });
  const bob = loadPage({ port: srv.port, hash: `#${r2}:${key}`, forceWsRelay: true });
  const peers = [];
  try {
    await alice.waitForLog(/^Connected to signaling broker/);
    await bob.waitForLog(/^Connected to signaling broker/);
    peers.push(await scriptedPeer(srv.port, keyBytes, r1, { nonce, sasNonce }));
    peers.push(await scriptedPeer(srv.port, keyBytes, r2, { nonce, sasNonce }));
    for (const p of [alice, bob]) await p.waitFor(() => SAS_BADGE.test(badge(p)), 'a safety number');
    // Both sessions verify: the key is right. Only the numbers tell.
    assert.notEqual(SAS_BADGE.exec(badge(alice))[1], SAS_BADGE.exec(badge(bob))[1]);
  } finally {
    alice.close();
    bob.close();
    for (const p of peers) p.ws.terminate();
    await srv.stop();
  }
});
