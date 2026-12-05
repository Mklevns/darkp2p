// Phase 5 of docs/improvements/PLAN.md: server hardening, second pass.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { connect } from 'node:net';
import WebSocket from 'ws';
import { startServer, mintTestToken, freePort } from './helpers/server.mjs';
import { wsPair } from './helpers/ws.mjs';

const MB = 1024 * 1024;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function withServer(env, fn) {
  const srv = await startServer(env);
  try {
    await fn(srv);
  } finally {
    await srv.stop();
  }
}

// Turns the relay on in a ready pair and sends `bytes` from a to b in 60 KB
// frames. Resolves with what b received once the stream settles.
async function relay(p, bytes) {
  p.a.send({ type: 'ws-fallback' });
  await p.b.waitFor((m) => m.type === 'ws-fallback');
  const frame = Buffer.alloc(60_000, 7);
  for (let sent = 0; sent < bytes; sent += frame.length) await p.a.sendBinary(frame.subarray(0, Math.min(frame.length, bytes - sent)));
  let last = -1;
  while (last !== p.b.received.bytes) {
    last = p.b.received.bytes;
    await sleep(300);
  }
  return p.b.received.bytes;
}

test('5.B a fresh room does not buy a fresh free relay cap: bytes are charged to the client', async () => {
  // Rooms of 2 MB each, 3 MB per client in the window.
  await withServer({ RELAY_CAP_FREE_MB: '2', RELAY_CLIENT_FREE_MB: '3' }, async (srv) => {
    const first = await wsPair(srv.port);
    assert.equal(first.ra.wsRelayRemaining, 2 * MB);
    assert.equal(await relay(first, 1_800_000), 1_800_000);
    first.close();

    // A new room: the room's own cap is fresh, but this client has ~1.2 MB left.
    const second = await wsPair(srv.port);
    assert.equal(second.ra.wsRelayCap, 2 * MB);
    assert.equal(second.ra.wsRelayRemaining, 3 * MB - 1_800_000, 'the ready message tells the real budget');
    const got = await relay(second, 1_800_000);
    assert.ok(got <= 3 * MB - 1_800_000 && got >= 3 * MB - 1_800_000 - 60_000, `relayed ${got}`);
    await second.a.waitFor((m) => m.reason === 'relay-limit-exceeded');
    second.close();

    // Another client (another address) is not affected.
    const other = await wsPair(srv.port, { headers: { 'X-Forwarded-For': '10.50.0.1' } });
    assert.equal(other.ra.wsRelayRemaining, 2 * MB);
    other.close();

    // Nor is a Pro room.
    const pro = await wsPair(srv.port, { token: mintTestToken(Math.floor(Date.now() / 1000) + 3600) });
    assert.equal(pro.ra.wsRelayRemaining, pro.ra.wsRelayCap);
    pro.close();

    // A spent client cannot start the relay at all (less than 4 KB left).
    const spent = await wsPair(srv.port);
    assert.ok(spent.ra.wsRelayRemaining < 60_000);
  });
});

test('5.B one client holds at most MAX_RELAY_ROOMS_PER_CLIENT relay rooms; others still get one', async () => {
  await withServer({ MAX_RELAY_ROOMS_PER_CLIENT: '2' }, async (srv) => {
    const pairs = [];
    for (let i = 0; i < 3; i++) pairs.push(await wsPair(srv.port));
    for (const p of pairs.slice(0, 2)) {
      p.a.send({ type: 'ws-fallback' });
      await p.b.waitFor((m) => m.type === 'ws-fallback');
    }
    pairs[2].a.send({ type: 'ws-fallback' });
    await pairs[2].a.waitFor((m) => m.reason === 'relay-busy');
    assert.ok(!pairs[2].b.msgs.some((m) => m.type === 'ws-fallback'), 'the peer was not told to switch');

    const other = await wsPair(srv.port, { headers: { 'X-Forwarded-For': '10.51.0.1' } });
    other.a.send({ type: 'ws-fallback' });
    await other.b.waitFor((m) => m.type === 'ws-fallback');

    // A room that ends frees the client's slot.
    pairs[0].close();
    await sleep(200);
    pairs[2].a.send({ type: 'ws-fallback' });
    await pairs[2].b.waitFor((m) => m.type === 'ws-fallback');
    for (const p of [...pairs, other]) p.close();
  });
});

test('5.B the room limit counts each peer\'s own rooms, and holds without byte metering', async () => {
  await withServer({ MAX_RELAY_ROOMS_PER_CLIENT: '2', RELAY_CLIENT_FREE_MB: '0' }, async (srv) => {
    const ip = (n) => ({ 'X-Forwarded-For': `10.52.0.${n}` });
    const on = async (p) => {
      p.a.send({ type: 'ws-fallback' });
      await p.b.waitFor((m) => m.type === 'ws-fallback');
    };
    // Clients 1 and 2 hold one relay room each, with other people.
    const r1 = await wsPair(srv.port, { headers: ip(1), headersB: ip(9) });
    const r2 = await wsPair(srv.port, { headers: ip(2), headersB: ip(8) });
    await on(r1);
    await on(r2);
    // Together that is two rooms, but each would hold only two with this one.
    const both = await wsPair(srv.port, { headers: ip(1), headersB: ip(2) });
    await on(both);
    // Client 1 is now at the limit, also with metering off.
    const third = await wsPair(srv.port, { headers: ip(1), headersB: ip(7) });
    third.a.send({ type: 'ws-fallback' });
    await third.a.waitFor((m) => m.reason === 'relay-busy');
    for (const p of [r1, r2, both, third]) p.close();
  });
});

// --- 5.I onion circuits -----------------------------------------------------


const ONION = 'abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrstuvwx.onion';
const proxyLine = (circuit) => (circuit === 'unknown' ? 'PROXY UNKNOWN\r\n' : `PROXY TCP6 fc00:dead:beef:4dad::${circuit} ::1 4000 80\r\n`);

// A WebSocket to the onion listener as tor delivers it: the PROXY line first.
// Resolves with the HTTP status of the upgrade (101 when it opened).
function onionWs(port, circuit) {
  return new Promise((resolve) => {
    const ws = new WebSocket(`ws://127.0.0.1:${port}/`, {
      origin: 'https://test.local',
      createConnection: () => {
        const sock = connect(port, '127.0.0.1');
        if (circuit !== null) sock.write(proxyLine(circuit));
        return sock;
      },
    });
    ws.on('open', () => resolve({ status: 101, ws }));
    ws.on('unexpected-response', (_req, res) => resolve({ status: res.statusCode, ws }));
    ws.on('error', () => resolve({ status: 0, ws }));
  });
}

// A raw HTTP GET over the onion listener; resolves with the response text.
function onionGet(port, circuit, path = '/health') {
  return new Promise((resolve) => {
    const sock = connect(port, '127.0.0.1');
    let buf = '';
    sock.setEncoding('utf8');
    sock.on('data', (d) => { buf += d; });
    sock.on('close', () => resolve(buf));
    sock.on('error', () => resolve(buf));
    sock.write(`${circuit === null ? '' : proxyLine(circuit)}GET ${path} HTTP/1.1\r\nHost: ${ONION}\r\nConnection: close\r\n\r\n`);
  });
}

async function withOnion(extra, fn) {
  const onionPort = await freePort();
  await withServer({ ONION_HOST: ONION, ONION_PORT: String(onionPort), ONION_PROXY_PROTOCOL: '1', ...extra }, (srv) => fn(srv, onionPort));
}

test('5.I with the PROXY line on, each onion circuit is limited like an address, under a shared onion total', async () => {
  await withOnion({ MAX_CONNS_PER_IP: '2', MAX_ONION_CONNS: '3' }, async (srv, onionPort) => {
    const open = [];
    const take = async (circuit) => {
      const r = await onionWs(onionPort, circuit);
      if (r.status === 101) open.push(r.ws);
      return r.status;
    };
    try {
      assert.equal(await take('1:1'), 101);
      assert.equal(await take('1:1'), 101);
      assert.equal(await take('1:1'), 429, 'one circuit is held to the per-address limit');
      assert.equal(await take('2:2'), 101, 'another circuit is not locked out');
      assert.equal(await take('3:3'), 429, 'all circuits together stay under MAX_ONION_CONNS');
      // Closing one frees a slot for everyone.
      open.shift().close();
      await sleep(200);
      assert.equal(await take('3:3'), 101);
    } finally {
      for (const ws of open) ws.close();
    }
    // Clearnet is separate.
    const clear = await wsPair(srv.port);
    clear.close();
  });
});

test('5.I a connection without a valid PROXY line is dropped; UNKNOWN is the shared bucket; HTTP works', async () => {
  await withOnion({}, async (srv, onionPort) => {
    assert.match(await onionGet(onionPort, '7:7'), /^HTTP\/1\.1 200 [\s\S]*\r\n\r\nok\n/);
    assert.match(await onionGet(onionPort, 'unknown'), /^HTTP\/1\.1 200 /);
    assert.equal(await onionGet(onionPort, null), '', 'no PROXY line: closed without an answer');
    for (const junk of ['PROXY TCP6 not-an-ip ::1 1 2\r\n', 'PROXY\r\n', `PROXY TCP6 ${'f'.repeat(200)}\r\n`]) {
      const got = await new Promise((resolve) => {
        const sock = connect(onionPort, '127.0.0.1');
        let buf = '';
        sock.on('data', (d) => { buf += d; });
        sock.on('close', () => resolve(buf));
        sock.write(`${junk}GET /health HTTP/1.1\r\nHost: x\r\n\r\n`);
      });
      assert.equal(got, '', JSON.stringify(junk));
    }
    // The clearnet listener never reads a PROXY line: it is just a bad request there.
    assert.match(await new Promise((resolve) => {
      const sock = connect(srv.port, '127.0.0.1');
      let buf = '';
      sock.setEncoding('utf8');
      sock.on('data', (d) => { buf += d; });
      sock.on('close', () => resolve(buf));
      sock.write(`${proxyLine('1:1')}GET /health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n`);
    }), /^HTTP\/1\.1 400 /);
    assert.ok(!srv.logs.all.includes('fc00:dead'), 'circuit addresses are never logged');
  });
});

// --- 5.F health and metrics ---------------------------------------------------

test('5.I an onion request that never finishes its headers gets 408 and is closed, as on clearnet', { timeout: 60_000 }, async () => {
  await withOnion({}, async (srv, onionPort) => {
    const unfinished = (port, prefix) => new Promise((resolve) => {
      const t0 = Date.now();
      const sock = connect(port, '127.0.0.1');
      let got = '';
      sock.setEncoding('utf8');
      sock.on('data', (d) => { got += d; });
      sock.on('error', () => {});
      sock.on('close', () => resolve({ secs: (Date.now() - t0) / 1000, status: got.split('\r\n')[0] }));
      sock.write(`${prefix}GET / HTTP/1.1\r\nHost: ${ONION}\r\n`); // no blank line: headers never end
      setTimeout(() => sock.destroy(), 40_000).unref();
    });
    // headersTimeout is 15 s, checked every 5 s.
    const [onion, clear] = await Promise.all([unfinished(onionPort, proxyLine('9:9')), unfinished(srv.port, '')]);
    for (const [name, r] of [['onion', onion], ['clearnet', clear]]) {
      assert.equal(r.status, 'HTTP/1.1 408 Request Timeout', `${name}: ${JSON.stringify(r)}`);
      assert.ok(r.secs >= 14 && r.secs < 25, `${name} closed after ${r.secs} s`);
    }
  });
});

test('5.F /health shows coarse levels; exact counters are on 127.0.0.1 /metrics only', async () => {
  const metricsPort = await freePort();
  await withServer({ MAX_TOTAL_CONNS: '4', MAX_CONNS_PER_IP: '10', METRICS_PORT: String(metricsPort) }, async (srv) => {
    const health = async () => (await fetch(`http://127.0.0.1:${srv.port}/health`)).text();
    assert.equal(await health(), 'ok\nconnections: low\nrelay: low\n');
    const a = await wsPair(srv.port);
    const b = await wsPair(srv.port);
    assert.equal(await health(), 'ok\nconnections: full\nrelay: low\n');

    const res = await fetch(`http://127.0.0.1:${metricsPort}/metrics`);
    assert.equal(res.status, 200);
    assert.match(res.headers.get('content-type'), /^text\/plain; version=0\.0\.4/);
    const text = await res.text();
    assert.match(text, /^darkp2p_connections 4$/m);
    assert.match(text, /^darkp2p_rooms 2$/m);
    assert.match(text, /^darkp2p_relay_rooms 0$/m);
    assert.match(text, /^# TYPE darkp2p_relay_bytes_total counter$/m);
    // Every sample line is a name and a number: nothing that identifies anyone.
    for (const line of text.split('\n').filter((l) => l && !l.startsWith('#'))) assert.match(line, /^darkp2p_[a-z0-9_]+ \d+$/);
    assert.equal((await fetch(`http://127.0.0.1:${metricsPort}/`)).status, 404);
    // Not on the public listener.
    assert.equal((await fetch(`http://127.0.0.1:${srv.port}/metrics`)).status, 404);
    a.close();
    b.close();
  });
});

// --- 5.E drain ------------------------------------------------------------------

test('5.E on SIGTERM: no new connections, rooms close with 1012 at spread-out times, then the process exits', async () => {
  const srv = await startServer({ DRAIN_MS: '2000', MAX_CONNS_PER_IP: '20' });
  const pairs = [];
  try {
    for (let i = 0; i < 6; i++) pairs.push(await wsPair(srv.port));
    const closes = pairs.map((p) => Promise.all([p.a.ws.closed, p.b.ws.closed].map((c) => c.then((r) => ({ ...r, at: Date.now() })))));
    const t0 = Date.now();
    srv.child.kill('SIGTERM');
    await sleep(100);
    // New connections are refused while the old ones drain.
    await assert.rejects(fetch(`http://127.0.0.1:${srv.port}/health`));
    const results = await Promise.all(closes);
    const times = [];
    for (const [ca, cb] of results) {
      assert.equal(ca.code, 1012);
      assert.equal(cb.code, 1012);
      assert.ok(Math.abs(ca.at - cb.at) < 100, 'both peers of a room together');
      times.push(ca.at - t0);
    }
    assert.ok(Math.max(...times) - Math.min(...times) > 200, `closes spread out: ${times}`);
    assert.ok(Math.max(...times) < 2600, `within DRAIN_MS: ${times}`);
    const exit = await srv.stop();
    assert.equal(exit.code, 0);
  } finally {
    for (const p of pairs) p.close();
    if (srv.isAlive()) await srv.stop();
  }
});
