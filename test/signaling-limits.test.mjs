// Memory bounds on the signaling path: the queue cap on JSON messages, size
// and count caps on forwarded offers, answers and candidates, and the join
// deadline.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import WebSocket from 'ws';
import { startServer } from './helpers/server.mjs';

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Every socket a test opens, so a failing test cannot leave one open and keep
// the runner alive.
const opened = new Set();

async function client(port, { xff } = {}) {
  const headers = xff ? { 'X-Forwarded-For': xff } : {};
  const ws = new WebSocket(`ws://127.0.0.1:${port}/`, { origin: 'https://test.local', headers });
  opened.add(ws);
  const msgs = [];
  const waiters = [];
  ws.on('message', (data, isBinary) => {
    if (isBinary) return;
    const msg = JSON.parse(data.toString());
    msgs.push(msg);
    for (const w of [...waiters]) {
      if (w.pred(msg)) {
        waiters.splice(waiters.indexOf(w), 1);
        w.resolve(msg);
      }
    }
  });
  // Rejects after 5 s, so a close that never comes fails the test instead of
  // leaving it waiting (and the server running) forever.
  const closed = new Promise((resolve) => ws.on('close', (code, reason) => resolve({ code, reason: reason.toString() })));
  Object.defineProperty(ws, 'closed', {
    get: () => Promise.race([
      closed,
      sleep(5000).then(() => { throw new Error('socket not closed within 5 s'); }),
    ]),
  });
  await new Promise((resolve, reject) => {
    ws.once('open', resolve);
    ws.once('error', reject);
  });
  return {
    ws,
    msgs,
    send: (obj) => ws.send(JSON.stringify(obj)),
    waitFor(pred, timeoutMs = 3000) {
      const found = msgs.find(pred);
      if (found) return Promise.resolve(found);
      return new Promise((resolve, reject) => {
        const w = { pred, resolve: (m) => { clearTimeout(t); resolve(m); } };
        const t = setTimeout(() => {
          waiters.splice(waiters.indexOf(w), 1);
          reject(new Error('timed out waiting for message'));
        }, timeoutMs);
        waiters.push(w);
      });
    },
  };
}

async function pair(port) {
  const room = randomBytes(16).toString('hex');
  const a = await client(port);
  const b = await client(port);
  a.send({ type: 'join', room });
  b.send({ type: 'join', room });
  await Promise.all([a.waitFor((m) => m.type === 'ready'), b.waitFor((m) => m.type === 'ready')]);
  return { a, b, room };
}

async function withServer(env, fn) {
  const srv = await startServer(env);
  try {
    await fn(srv);
  } finally {
    for (const ws of opened) ws.terminate();
    opened.clear();
    await srv.stop();
  }
}

const offer = (sdpBytes) => ({ type: 'offer', offer: { type: 'offer', sdp: 'v=0\r\n' + 'a'.repeat(sdpBytes - 5) } });
// `bytes` is the size the server counts: candidate plus sdpMid ('0').
const candidate = (bytes) => ({
  type: 'candidate',
  candidate: { candidate: 'candidate:' + 'x'.repeat(bytes - 11), sdpMid: '0', sdpMLineIndex: 0 },
});

test('a receiver that stops reading is terminated once its signaling queue passes the cap', { timeout: 120_000 }, async () => {
  // TRUST_PROXY lets each attacker socket use its own address, so the
  // per-address connection rate limit does not end the test early.
  await withServer({ TRUST_PROXY: '1', SWEEP_MS: '1000' }, async (srv) => {
    const room = randomBytes(16).toString('hex');
    const victim = await client(srv.port, { xff: '198.51.100.1' });
    victim.send({ type: 'join', room });
    await sleep(100);
    // The attack: stop reading. Its queue on the server can only grow.
    victim.ws._socket.pause();

    let terminated = false;
    let pushed = 0;
    for (let i = 0; i < 80 && !terminated; i += 1) {
      const a = await client(srv.port, { xff: `203.0.113.${i + 1}` });
      a.send({ type: 'join', room });
      try {
        await a.waitFor((m) => m.type === 'ready', 1000);
      } catch {
        // No pairing: the victim is gone from the room.
        terminated = true;
        a.ws.close();
        break;
      }
      // As much as one pairing may send: 20 offers and 99 candidates
      // (the message budget is 120 per 10 s, the join included).
      for (let k = 0; k < 20; k += 1) a.send(offer(30 * 1024));
      for (let k = 0; k < 99; k += 1) a.send(candidate(2000));
      pushed += 20 * 30 * 1024 + 99 * 2000;
      a.ws.close();
      await a.ws.closed;
    }
    assert.ok(terminated, `victim still paired after ${(pushed / 2 ** 20).toFixed(1)} MB pushed`);

    // Counted as a stall in the next stats line.
    const deadline = Date.now() + 3000;
    while (!/ stats .* stalls=[1-9]\d*$/m.test(srv.logs.stdout) && Date.now() < deadline) await sleep(50);
    assert.match(srv.logs.stdout, / stats .* stalls=[1-9]\d*$/m);
    assert.ok(srv.isAlive());
    victim.ws.terminate();
  });
});

test('an offer over 32 KB closes the sender with sdp-too-large and is not forwarded', { timeout: 20_000 }, async () => {
  await withServer({}, async (srv) => {
    const { a, b } = await pair(srv.port);
    a.send(offer(32 * 1024)); // at the cap: forwarded
    await b.waitFor((m) => m.type === 'offer');
    a.send(offer(32 * 1024 + 1));
    const closed = await a.ws.closed;
    assert.deepEqual(closed, { code: 1008, reason: 'sdp-too-large' });
    await sleep(200);
    assert.equal(b.msgs.filter((m) => m.type === 'offer').length, 1);
    b.ws.close();
  });
});

test('the 21st offer or answer in one pairing closes with too-many-sdp; a new peer resets the count', { timeout: 20_000 }, async () => {
  await withServer({}, async (srv) => {
    const { a, b, room } = await pair(srv.port);
    for (let i = 0; i < 20; i += 1) b.send({ type: 'answer', answer: { type: 'answer', sdp: `v=0 ${i}` } });
    await a.waitFor((m) => m.type === 'answer' && m.answer.sdp === 'v=0 19');

    // A new peer: b's count starts again.
    a.ws.close();
    await b.waitFor((m) => m.type === 'peer-left');
    const c = await client(srv.port);
    c.send({ type: 'join', room });
    await c.waitFor((m) => m.type === 'ready');
    for (let i = 0; i < 20; i += 1) b.send({ type: 'answer', answer: { type: 'answer', sdp: `v=1 ${i}` } });
    await c.waitFor((m) => m.type === 'answer' && m.answer.sdp === 'v=1 19');

    b.send({ type: 'answer', answer: { type: 'answer', sdp: 'v=1 20' } });
    assert.deepEqual(await b.ws.closed, { code: 1008, reason: 'too-many-sdp' });
    await sleep(200);
    assert.ok(!c.msgs.some((m) => m.type === 'answer' && m.answer.sdp === 'v=1 20'));
    c.ws.close();
  });
});

test('a candidate over 2 KB closes the sender with candidate-too-large', { timeout: 20_000 }, async () => {
  await withServer({}, async (srv) => {
    const { a, b } = await pair(srv.port);
    a.send(candidate(2048));
    await b.waitFor((m) => m.type === 'candidate');
    a.send(candidate(2049));
    assert.deepEqual(await a.ws.closed, { code: 1008, reason: 'candidate-too-large' });
    await sleep(200);
    assert.equal(b.msgs.filter((m) => m.type === 'candidate').length, 1);
    b.ws.close();
  });
});

test('a socket that never sends join is closed with join-timeout; any join stops the timer', { timeout: 20_000 }, async () => {
  await withServer({ JOIN_TIMEOUT_MS: '1000' }, async (srv) => {
    const silent = await client(srv.port);
    const t0 = Date.now();

    // A third socket refused as full keeps its connection, as the page expects.
    const { a, b, room } = await pair(srv.port);
    const third = await client(srv.port);
    third.send({ type: 'join', room });
    await third.waitFor((m) => m.type === 'full');
    // So does one whose join was invalid.
    const invalid = await client(srv.port);
    invalid.send({ type: 'join', room: 'nope' });
    await invalid.waitFor((m) => m.type === 'error' && m.reason === 'invalid-room');

    assert.deepEqual(await silent.ws.closed, { code: 1008, reason: 'join-timeout' });
    const elapsed = Date.now() - t0;
    assert.ok(elapsed >= 900 && elapsed < 3000, `closed after ${elapsed} ms`);

    await sleep(1500);
    for (const c of [a, b, third, invalid]) assert.equal(c.ws.readyState, WebSocket.OPEN);
    for (const c of [a, b, third, invalid]) c.ws.close();
  });
});
