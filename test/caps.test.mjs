// The Android client offers optional features in its hello: {"type":"hello",
// "v":3,"nonce":...,"caps":["chat"]}. The page must go on treating such a peer
// as an ordinary v3 peer. Here a scripted peer speaks the Android client's
// side of the wire to the real page over a real server.js.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { randomBytes } from 'node:crypto';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import WebSocket from 'ws';
import { startServer } from './helpers/server.mjs';
import { loadPage, roomHash, fakeFile } from './helpers/page.mjs';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const html = readFileSync(join(ROOT, 'public', 'index.html'), 'utf8').replace(/\r\n?/g, '\n');
const block = /\/\/ ==BEGIN darkp2p-framing==\n([\s\S]*?)\/\/ ==END darkp2p-framing==/.exec(html);
const F = new Function(`${block[1]}
return { importRoomKey, deriveHelloKey, createTransferKeyCache, encodeFrame, decodeFrame,
  FRAME_TYPE_HELLO, FRAME_TYPE_CTRL, FRAME_TYPE_DATA, ROLE_INITIATOR, ROLE_RESPONDER };`)();

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const enc = (obj) => new TextEncoder().encode(JSON.stringify(obj));
const dec = (bytes) => JSON.parse(new TextDecoder().decode(bytes));

// A peer on the relay that sends what the Android client sends.
async function appPeer(port, keyBytes, room, helloExtra) {
  const ws = new WebSocket(`ws://127.0.0.1:${port}/`, { origin: 'https://test.local' });
  const peer = { ws, signals: [], frames: [], pageHello: null };
  const roomKey = await F.importRoomKey(new Uint8Array(keyBytes));
  let keys = null;
  let role = null;
  let chain = Promise.resolve();
  const myNonce = new Uint8Array(randomBytes(32));

  const lookup = (transferId, { type }) => {
    if (type === F.FRAME_TYPE_HELLO) return F.deriveHelloKey(roomKey, transferId);
    if (!keys) throw new Error('no session yet');
    return keys(transferId);
  };
  peer.sendFrame = async (type, transferId, seq, payload) => {
    const key = await lookup(transferId, { type });
    ws.send(await F.encodeFrame({ type, role, transferId, seq, payload, key }));
  };
  peer.sendCtrl = (transferId, seq, obj) => peer.sendFrame(F.FRAME_TYPE_CTRL, transferId, seq, enc(obj));

  ws.on('message', (data, isBinary) => {
    chain = chain.then(async () => {
      if (!isBinary) {
        const msg = JSON.parse(data.toString());
        peer.signals.push(msg);
        if (msg.type === 'ready') role = msg.initiator ? F.ROLE_INITIATOR : F.ROLE_RESPONDER;
        return;
      }
      const pageRole = role === F.ROLE_INITIATOR ? F.ROLE_RESPONDER : F.ROLE_INITIATOR;
      let frame;
      try {
        frame = await F.decodeFrame(new Uint8Array(data), pageRole, lookup);
      } catch {
        return; // the page's hello-ack can arrive before we know its nonce
      }
      const ctrl = frame.type === F.FRAME_TYPE_DATA ? null : dec(frame.payload);
      peer.frames.push({ ...frame, ctrl });
      if (frame.type === F.FRAME_TYPE_HELLO) {
        peer.pageHello = ctrl;
        const theirs = new Uint8Array(Buffer.from(ctrl.nonce, 'base64url'));
        const session = role === F.ROLE_INITIATOR
          ? { initNonce: myNonce, respNonce: theirs } : { initNonce: theirs, respNonce: myNonce };
        keys = F.createTransferKeyCache(roomKey, session, 8);
        // Our hello, with the extra fields, then the confirmation of the session key.
        await peer.sendFrame(F.FRAME_TYPE_HELLO, new Uint8Array(randomBytes(16)), 0,
          enc({ type: 'hello', v: 3, nonce: Buffer.from(myNonce).toString('base64url'), ...helloExtra }));
        await peer.sendCtrl(new Uint8Array(randomBytes(16)), 0, { type: 'hello-ack', v: 3 });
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
      if (Date.now() > end) throw new Error(`app peer: timed out waiting for ${what}`);
      await sleep(10);
    }
  };
  return peer;
}

async function withPageAndPeer(helloExtra, fn) {
  const srv = await startServer();
  const keyBytes = randomBytes(32);
  const hash = roomHash(keyBytes);
  const page = loadPage({ port: srv.port, hash, forceWsRelay: true });
  let peer;
  try {
    await page.waitForLog(/^Connected to signaling broker/);
    peer = await appPeer(srv.port, keyBytes, hash.slice(1).split(':')[0], helloExtra);
    await fn({ page, peer });
  } finally {
    page.close();
    if (peer) peer.ws.terminate();
    await srv.stop();
  }
}

const errors = (page) => page.logs.filter((l) => l.cls === 'err').map((l) => l.text);

for (const [name, extra] of [
  ['caps: ["chat"]', { caps: ['chat'] }],
  ['unknown and odd extra fields', { caps: ['chat', 'future-thing', 7, null], client: 'android', nested: { a: [1, 2] } }],
  ['no extra fields (as the page itself sends)', {}],
]) {
  test(`the page verifies a peer whose hello carries ${name}`, async () => {
    await withPageAndPeer(extra, async ({ page, peer }) => {
      await page.waitForLog(/^Peer key verified, session key confirmed/);
      await page.waitForLabel(/^DROP FILE HERE OR CLICK TO SELECT/);
      assert.deepEqual(errors(page), []);
      // The page's own hello offers chat and the safety number (with its
      // commitment), in the Android app's order; a peer that knows neither ignores them.
      assert.deepEqual(Object.keys(peer.pageHello), ['type', 'v', 'nonce', 'caps', 'sasCommit']);
      assert.deepEqual(peer.pageHello.caps, ['chat', 'sas']);
      assert.match(peer.pageHello.sasCommit, /^[A-Za-z0-9_-]{43}$/);
      // And it confirmed the session derived with our nonce.
      await peer.waitFor(() => peer.frames.some((f) => f.ctrl && f.ctrl.type === 'hello-ack'), 'the page\'s hello-ack');
    });
  });
}

test('a file from the page reaches a peer that offered chat', async () => {
  await withPageAndPeer({ caps: ['chat'] }, async ({ page, peer }) => {
    await page.waitForLabel(/^DROP FILE HERE OR CLICK TO SELECT/);
    const file = fakeFile('note.bin', 40_001);
    page.chooseFile(file);
    await peer.waitFor(() => peer.frames.some((f) => f.ctrl && f.ctrl.type === 'meta'), 'the offer');
    const meta = peer.frames.find((f) => f.ctrl && f.ctrl.type === 'meta');
    await peer.sendCtrl(meta.transferId, 1, { type: 'accept' });
    await peer.waitFor(() => peer.frames.some((f) => f.ctrl && f.ctrl.type === 'done'), 'done');
    const data = peer.frames.filter((f) => f.type === F.FRAME_TYPE_DATA);
    assert.ok(Buffer.concat(data.map((f) => Buffer.from(f.payload))).equals(file.bytes));
    await peer.sendCtrl(meta.transferId, 2, { type: 'ack', seq: data.length, done: true });
    await peer.sendCtrl(meta.transferId, 3, { type: 'complete' });
    await page.waitForLog(/^Delivered: note\.bin$/);
    assert.deepEqual(errors(page), []);
  });
});

// Chat (TECHNICAL_DESIGN §1.10): the page speaks it with a peer whose hello
// offers it, exactly as the Android app does.
const chatTexts = (page) => page.el('chatLog').children.map((l) => l.children[0].textContent);
const chatStates = (page) => page.el('chatLog').children.filter((l) => l.chatState).map((l) => l.chatState.textContent);
const typeChat = (page, text) => {
  page.el('chatInput').value = text;
  page.el('chatSendBtn').onclick();
};

test('chat with a peer that offers it: in order, both ways, with receipts, never in the log', async () => {
  await withPageAndPeer({ caps: ['chat', 'sas'] }, async ({ page, peer }) => {
    await page.waitForLabel(/^DROP FILE HERE OR CLICK TO SELECT/);
    assert.equal(page.el('chatBox').hidden, false);
    const stream = new Uint8Array(randomBytes(16));
    await peer.sendCtrl(stream, 0, { type: 'chat', text: 'hi from the app' });
    await peer.sendCtrl(stream, 1, { type: 'chat', text: 'ünïcødé 文件 😀 <b>not html</b>' });
    await page.waitFor(() => chatTexts(page).length === 2, 'two messages');
    assert.deepEqual(chatTexts(page), ['Peer: hi from the app', 'Peer: ünïcødé 文件 😀 <b>not html</b>']);
    // Each message gets a receipt on the page's own stream, numbered from 0.
    await peer.waitFor(() => peer.frames.filter((f) => f.ctrl?.type === 'chat-ack').length === 2, 'two receipts');
    const acks = peer.frames.filter((f) => f.ctrl?.type === 'chat-ack');
    assert.deepEqual(acks.map((f) => [f.seq, f.ctrl.seq]), [[0, 0], [1, 1]]);
    assert.ok(Buffer.from(acks[0].transferId).equals(Buffer.from(acks[1].transferId)));
    assert.ok(!Buffer.from(acks[0].transferId).equals(Buffer.from(stream)), 'its own stream ID');

    typeChat(page, 'hello app');
    assert.equal(page.el('chatInput').value, '');
    await peer.waitFor(() => peer.frames.some((f) => f.ctrl?.type === 'chat'), 'the page\'s message');
    const msg = peer.frames.find((f) => f.ctrl?.type === 'chat');
    assert.equal(msg.ctrl.text, 'hello app');
    assert.equal(msg.seq, 2, 'after the two receipts on the same stream');
    assert.deepEqual(chatStates(page), ['sending']);
    await peer.sendCtrl(stream, 2, { type: 'chat-ack', seq: 2 });
    await page.waitFor(() => chatStates(page)[0] === 'delivered', 'the receipt');

    assert.ok(!page.logs.some((l) => /hi from the app|hello app|not html/.test(l.text)), 'chat text stays out of the log');
    assert.deepEqual(errors(page), []);
  });
});

test('chat frames that are replayed, reordered, forged or too long are refused, and a transfer carries on', async () => {
  await withPageAndPeer({ caps: ['chat'] }, async ({ page, peer }) => {
    await page.waitForLabel(/^DROP FILE HERE OR CLICK TO SELECT/);
    const stream = new Uint8Array(randomBytes(16));
    // The page sends a file meanwhile.
    page.chooseFile(fakeFile('during-chat.bin', 40_000));
    await peer.waitFor(() => peer.frames.some((f) => f.ctrl?.type === 'meta'), 'the offer');
    const meta = peer.frames.find((f) => f.ctrl?.type === 'meta');

    await peer.sendCtrl(stream, 1, { type: 'chat', text: 'skips 0' });            // not frame 0
    await peer.sendCtrl(stream, 0, { type: 'chat', text: 'first' });
    await peer.sendCtrl(stream, 0, { type: 'chat', text: 'replay' });             // seen already
    await peer.sendCtrl(stream, 2, { type: 'chat', text: 'gap' });                // 1 is missing
    await peer.sendCtrl(new Uint8Array(randomBytes(16)), 1, { type: 'chat', text: 'other stream' });
    await peer.sendCtrl(stream, 1, { type: 'chat', text: 'x'.repeat(8 * 1024 + 1) });
    await peer.sendCtrl(stream, 1, { type: 'chat-ack', seq: 99 });               // nothing was sent
    await peer.sendCtrl(stream, 1, { type: 'chat', text: 'second' });
    await page.waitFor(() => chatTexts(page).length === 2, 'the valid messages');
    assert.deepEqual(chatTexts(page), ['Peer: first', 'Peer: second']);

    await peer.sendCtrl(meta.transferId, 1, { type: 'accept' });
    await peer.waitFor(() => peer.frames.some((f) => f.ctrl?.type === 'done'), 'done');
    const data = peer.frames.filter((f) => f.type === F.FRAME_TYPE_DATA);
    await peer.sendCtrl(meta.transferId, 2, { type: 'ack', seq: data.length, done: true });
    await peer.sendCtrl(meta.transferId, 3, { type: 'complete' });
    await page.waitForLog(/^Delivered: during-chat\.bin$/);
  });
});

test('a malformed frame on the chat stream is refused and an incoming file still arrives', async () => {
  await withPageAndPeer({ caps: ['chat'] }, async ({ page, peer }) => {
    await page.waitForLabel(/^DROP FILE HERE OR CLICK TO SELECT/);
    const stream = new Uint8Array(randomBytes(16));
    await peer.sendCtrl(stream, 0, { type: 'chat', text: 'first' });
    await page.waitFor(() => chatTexts(page).length === 1, 'the first message');

    // The peer sends the page a file of two chunks, and stops after the first.
    const bytes = randomBytes(16_000 + 500);
    const id = new Uint8Array(randomBytes(16));
    await peer.sendCtrl(id, 0, { type: 'meta', name: 'in.bin', size: bytes.length, mime: 'application/octet-stream', chunks: 2 });
    await page.waitFor(() => page.offerButton('Accept'), 'the incoming offer');
    page.offerButton('Accept').onclick();
    await peer.waitFor(() => peer.frames.some((f) => f.ctrl?.type === 'accept'), 'the accept');
    await peer.sendFrame(F.FRAME_TYPE_DATA, id, 1, new Uint8Array(bytes.subarray(0, 16_000)));

    // Authenticated frames on the chat stream whose payload is not a control message.
    const refusals = () => page.logs.filter((l) => /^A chat frame was refused/.test(l.text)).length;
    const malformed = ['7', '{"type":"chat"', 'null', '"chat"', ''];
    for (const text of malformed) await peer.sendFrame(F.FRAME_TYPE_CTRL, stream, 1, new TextEncoder().encode(text));
    await page.waitFor(() => refusals() === malformed.length, 'the refusals');

    // The stream goes on from the same frame number, and so does the file.
    await peer.sendCtrl(stream, 1, { type: 'chat', text: 'second' });
    await peer.sendFrame(F.FRAME_TYPE_DATA, id, 2, new Uint8Array(bytes.subarray(16_000)));
    await peer.sendCtrl(id, 3, { type: 'done', chunks: 2, size: bytes.length });
    await page.waitFor(() => page.downloads.length === 1, 'the saved file');
    assert.ok(page.hasLog(/^Verified & saved: in\.bin$/), page.logTexts().join('\n'));
    assert.deepEqual(chatTexts(page), ['Peer: first', 'Peer: second']);
    assert.equal(errors(page).length, malformed.length, errors(page).join('\n'));
  });
});

test('the page never sends chat to a peer that did not offer it, and refuses chat from one', async () => {
  await withPageAndPeer({ caps: ['sas'] }, async ({ page, peer }) => {
    await page.waitForLabel(/^DROP FILE HERE OR CLICK TO SELECT/);
    assert.equal(page.el('chatBox').hidden, true);
    typeChat(page, 'anyone?');
    assert.ok(page.hasLog(/^Chat is not available right now\.$/));
    await peer.sendCtrl(new Uint8Array(randomBytes(16)), 0, { type: 'chat', text: 'hello?' });
    await page.waitForLog(/^A chat frame was refused/);
    await sleep(50);
    assert.ok(!peer.frames.some((f) => f.ctrl && /^chat/.test(f.ctrl.type)));
    assert.equal(page.dropEnabled, true);
    assert.deepEqual(chatTexts(page), []);
  });
});

test('chat limits: 8 messages may await a receipt, and the text is at most 8 KiB', async () => {
  await withPageAndPeer({ caps: ['chat'] }, async ({ page, peer }) => {
    await page.waitForLabel(/^DROP FILE HERE OR CLICK TO SELECT/);
    typeChat(page, 'y'.repeat(8 * 1024 + 1));
    assert.ok(page.hasLog(/^Too long/));
    typeChat(page, '');
    assert.ok(page.hasLog(/^Type a message first/));
    for (let i = 0; i < 8; i++) typeChat(page, `m${i}`);
    typeChat(page, 'ninth');
    assert.ok(page.hasLog(/^Wait for the peer to receive the earlier messages/));
    await peer.waitFor(() => peer.frames.filter((f) => f.ctrl?.type === 'chat').length === 8, 'eight messages');
    await peer.sendCtrl(new Uint8Array(randomBytes(16)), 0, { type: 'chat-ack', seq: 7 });
    await page.waitFor(() => chatStates(page).every((t) => t === 'delivered'), 'all delivered');
    typeChat(page, 'ninth');
    await peer.waitFor(() => peer.frames.filter((f) => f.ctrl?.type === 'chat').length === 9, 'the ninth');
  });
});
