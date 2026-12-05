// The desktop CLI (desktop/cli) against the real server.js and the page in a
// real headless Chromium (chromium.mjs): files both ways with matching hashes
// and safety numbers, over direct WebRTC, the forced WebSocket relay, Hide my
// IP, and Tor mode through a SOCKS5 test double.
//
// Every connection the CLI makes goes through a recording forwarder that
// reads the HTTP request and unmasks the client's WebSocket frames, so the
// tests can say what the CLI sent: never the link's fragment, and in Hide my
// IP mode no host or server-reflexive candidate.
//
//   node --test test/interop/desktop.mjs
//
// Needs cargo (the CLI is built first, or DARKP2P_CLI names a binary) and
// Playwright with its Chromium (DARKP2P_PLAYWRIGHT names the module if it is
// not resolvable from here). Not part of `npm test`.
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { spawn, execFileSync } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { closeSync, createReadStream, createWriteStream, existsSync, mkdirSync, mkdtempSync, openSync, readdirSync, readFileSync, readlinkSync, rmSync, statSync, writeFileSync, writeSync } from 'node:fs';
import { createServer, connect } from 'node:net';
import { once } from 'node:events';
import { tmpdir } from 'node:os';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { startServer, mintTestToken } from '../helpers/server.mjs';
import { loadChromiumPage, closeBrowser } from './chromium.mjs';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const BIN = process.env.DARKP2P_CLI || join(ROOT, 'desktop', 'target', 'debug', process.platform === 'win32' ? 'darkp2p.exe' : 'darkp2p');
const SAFETY_RE = /Safety number: (\d{3} \d{3})/;
const WORK = mkdtempSync(join(tmpdir(), 'darkp2p-desktop-'));

before(() => {
  if (!process.env.DARKP2P_CLI) {
    execFileSync('cargo', ['build', '--quiet', '-p', 'cli'], { cwd: join(ROOT, 'desktop'), stdio: 'inherit' });
  }
});

after(async () => {
  await closeBrowser();
  rmSync(WORK, { recursive: true, force: true });
});

const sha256 = (b) => createHash('sha256').update(b).digest('hex');

// ---------------------------------------------------------------------------
// The recording forwarder: one TCP hop in front of server.js.
// ---------------------------------------------------------------------------

// Client-to-server WebSocket frames, unmasked. Returns [messages, rest].
function parseFrames(buf) {
  const out = [];
  let off = 0;
  while (buf.length - off >= 2) {
    const b0 = buf[off];
    const b1 = buf[off + 1];
    let len = b1 & 0x7f;
    let p = off + 2;
    if (len === 126) {
      if (buf.length < p + 2) break;
      len = buf.readUInt16BE(p);
      p += 2;
    } else if (len === 127) {
      if (buf.length < p + 8) break;
      len = Number(buf.readBigUInt64BE(p));
      p += 8;
    }
    const masked = (b1 & 0x80) !== 0;
    const keyLen = masked ? 4 : 0;
    if (buf.length < p + keyLen + len) break;
    const payload = Buffer.from(buf.subarray(p + keyLen, p + keyLen + len));
    if (masked) for (let i = 0; i < len; i++) payload[i] ^= buf[p + (i % 4)];
    out.push({ opcode: b0 & 0x0f, payload, masked });
    off = p + keyLen + len;
  }
  return [out, buf.subarray(off)];
}

async function recordingForwarder(targetPort) {
  const conns = [];
  const srv = createServer((client) => {
    const rec = { head: null, texts: [], binaryFrames: 0, unmasked: 0 };
    conns.push(rec);
    const upstream = connect(targetPort, '127.0.0.1');
    let pending = Buffer.alloc(0);
    client.on('data', (d) => {
      upstream.write(d);
      pending = Buffer.concat([pending, d]);
      if (rec.head === null) {
        const end = pending.indexOf('\r\n\r\n');
        if (end < 0) return;
        rec.head = pending.subarray(0, end).toString('latin1');
        pending = pending.subarray(end + 4);
      }
      const [frames, rest] = parseFrames(pending);
      pending = Buffer.from(rest);
      for (const f of frames) {
        if (!f.masked) rec.unmasked += 1;
        if (f.opcode === 1) rec.texts.push(f.payload.toString('utf8'));
        else if (f.opcode === 2) rec.binaryFrames += 1;
      }
    });
    upstream.on('data', (d) => client.write(d));
    const close = () => { client.destroy(); upstream.destroy(); };
    client.on('error', close);
    upstream.on('error', close);
    client.on('close', close);
    upstream.on('close', close);
  });
  srv.listen(0, '127.0.0.1');
  await once(srv, 'listening');
  return { port: srv.address().port, conns, close: () => srv.close() };
}

// ---------------------------------------------------------------------------
// The SOCKS5 test double: what a Tor client would be asked, recorded.
// ---------------------------------------------------------------------------

async function socksDouble(resolve) {
  const requests = [];
  const srv = createServer(async (s) => {
    s.on('error', () => {});
    const read = async (n) => {
      while (s.readableLength < n) {
        if (s.readableEnded || s.destroyed) throw new Error('closed');
        await once(s, 'readable');
      }
      return s.read(n);
    };
    try {
      const [ver, nMethods] = await read(2);
      const methods = [...(await read(nMethods))];
      const req = { version: ver, methods, user: null, atyp: null, host: null, port: null };
      requests.push(req);
      if (methods.includes(2)) {
        s.write(Buffer.from([5, 2]));
        const [, ulen] = await read(2);
        req.user = (await read(ulen)).toString();
        const [plen] = await read(1);
        await read(plen);
        s.write(Buffer.from([1, 0]));
      } else {
        s.write(Buffer.from([5, 0]));
      }
      const [, cmd, , atyp] = await read(4);
      req.atyp = atyp;
      if (atyp === 3) {
        const [len] = await read(1);
        req.host = (await read(len)).toString();
      } else {
        req.host = (await read(atyp === 1 ? 4 : 16)).toString('hex');
      }
      req.port = (await read(2)).readUInt16BE(0);
      const target = cmd === 1 && atyp === 3 ? resolve(req.host, req.port) : null;
      if (!target) {
        s.end(Buffer.from([5, 8, 0, 1, 0, 0, 0, 0, 0, 0])); // address type not supported
        return;
      }
      const up = connect(target, '127.0.0.1', () => {
        s.write(Buffer.from([5, 0, 0, 1, 127, 0, 0, 1, 0, 0]));
        const rest = s.read();
        if (rest) up.write(rest);
        s.pipe(up);
        up.pipe(s);
      });
      up.on('error', () => s.destroy());
      s.on('close', () => up.destroy());
    } catch {
      s.destroy();
    }
  });
  srv.listen(0, '127.0.0.1');
  await once(srv, 'listening');
  return { port: srv.address().port, requests, close: () => srv.close() };
}

// ---------------------------------------------------------------------------
// The CLI
// ---------------------------------------------------------------------------

function cli(args, { input } = {}) {
  const proc = spawn(BIN, args, { stdio: ['pipe', 'pipe', 'pipe'] });
  const res = { proc, out: '', err: '' };
  proc.stdout.on('data', (d) => { res.out += d; });
  proc.stderr.on('data', (d) => { res.err += d; });
  if (input === undefined) proc.stdin.end();
  res.exit = new Promise((resolve) => proc.on('exit', (code) => resolve(code)));
  res.waitOut = async (re, timeoutMs = 30_000) => {
    const end = Date.now() + timeoutMs;
    for (;;) {
      const m = re.exec(res.out);
      if (m) return m;
      if (Date.now() > end || proc.exitCode !== null) {
        throw new Error(`CLI: no ${re} in time\nstdout:\n${res.out}\nstderr:\n${res.err}`);
      }
      await new Promise((r) => setTimeout(r, 25));
    }
  };
  res.waitErr = async (re, timeoutMs = 30_000) => {
    for (const end = Date.now() + timeoutMs; !re.test(res.err); ) {
      if (Date.now() > end || proc.exitCode !== null) {
        throw new Error(`CLI: no ${re} on stderr in time\nstdout:\n${res.out}\nstderr:\n${res.err}`);
      }
      await new Promise((r) => setTimeout(r, 25));
    }
  };
  res.done = async () => {
    const code = await res.exit;
    assert.equal(code, 0, `CLI exited ${code}\nstdout:\n${res.out}\nstderr:\n${res.err}`);
  };
  return res;
}

// Linux: the UDP sockets the process holds, polled while it runs. A process
// that opens none in Tor mode has no WebRTC and no local DNS lookup over UDP.
function watchUdp(pid) {
  const seen = new Set();
  if (process.platform !== 'linux') return { seen, stop() {}, supported: false };
  const udpInodes = () => {
    const inodes = new Set();
    for (const f of ['/proc/net/udp', '/proc/net/udp6']) {
      try {
        for (const line of readFileSync(f, 'utf8').split('\n').slice(1)) {
          const cols = line.trim().split(/\s+/);
          if (cols.length > 9) inodes.add(cols[9]);
        }
      } catch {}
    }
    return inodes;
  };
  const poll = () => {
    let fds;
    try {
      fds = readdirSync(`/proc/${pid}/fd`);
    } catch {
      return;
    }
    const udp = udpInodes();
    for (const fd of fds) {
      try {
        const m = /^socket:\[(\d+)\]$/.exec(readlinkSync(`/proc/${pid}/fd/${fd}`));
        if (m && udp.has(m[1])) seen.add(m[1]);
      } catch {}
    }
  };
  poll();
  const timer = setInterval(poll, 20);
  return { seen, stop() { clearInterval(timer); poll(); }, supported: true };
}

// ---------------------------------------------------------------------------
// One room: server, forwarder, a page and the CLI
// ---------------------------------------------------------------------------

async function room({ env = {}, host = '127.0.0.1' } = {}) {
  const server = await startServer(env);
  const fwd = await recordingForwarder(server.port);
  const link = execFileSync(BIN, ['link', '--origin', `http://${host}:${fwd.port}`]).toString().trim();
  const fragment = link.slice(link.indexOf('#') + 1);
  const pages = [];
  return {
    server,
    fwd,
    link,
    fragment,
    async page(opts = {}) {
      const p = await loadChromiumPage({ port: server.port, hash: `#${fragment}`, forceWsRelay: false, ...opts });
      pages.push(p);
      return p;
    },
    // Nothing the CLI sent carries the fragment, the room key or a path.
    assertNoFragmentSent() {
      const key = fragment.split(':')[1];
      assert.ok(fwd.conns.length > 0, 'the CLI connected through the forwarder');
      for (const c of fwd.conns) {
        assert.match(c.head, /^GET \/ HTTP\/1\.1\r\n/, c.head);
        assert.ok(!c.head.includes('#') && !c.head.includes(key), c.head);
        assert.match(c.head, new RegExp(`\\r\\nOrigin: http://${host.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}:${fwd.port}(\\r|$)`, 'i'));
        assert.equal(c.unmasked, 0, 'every client frame is masked');
        for (const t of c.texts) assert.ok(!t.includes(key) && !t.includes('#'), t);
      }
    },
    candidates() {
      return fwd.conns.flatMap((c) => c.texts.map((t) => JSON.parse(t)).filter((m) => m.type === 'candidate').map((m) => m.candidate.candidate));
    },
    async close() {
      for (const p of pages) await p.close().catch(() => {});
      fwd.close();
      await server.stop();
    },
  };
}

function file(size, seed) {
  const bytes = Buffer.alloc(size);
  for (let off = 0, i = 0; off < size; off += 32, i++) {
    createHash('sha256').update(`${seed}|${i}`).digest().copy(bytes, off, 0, Math.min(32, size - off));
  }
  return bytes;
}

const safetyLines = async (page) => (await page.state()).logs.filter((l) => SAFETY_RE.test(l));

// The page's safety number for the pairing after the first `seen` ones.
async function nextSafety(page, seen) {
  for (const end = Date.now() + 60_000; ; ) {
    const lines = await safetyLines(page);
    if (lines.length > seen) return SAFETY_RE.exec(lines.at(-1))[1];
    assert.ok(Date.now() < end, 'the page showed no new safety number');
    await new Promise((r) => setTimeout(r, 50));
  }
}

// The page sends `bytes` to `receive`; the CLI saves it with the same hash.
async function pageToCli(r, page, bytes, args = []) {
  const dir = mkdtempSync(join(WORK, 'in-'));
  const seen = (await safetyLines(page)).length;
  const rx = cli(['receive', r.link, '--dir', dir, '--timeout', '90', ...args]);
  const pageSas = await nextSafety(page, seen);
  const cliSas = (await rx.waitOut(/safety-number (\d{3} \d{3})/))[1];
  assert.equal(cliSas, pageSas, 'both sides show the same safety number');
  await page.send({ name: 'from-page.bin', bytes, mime: 'application/octet-stream' });
  await rx.done();
  const names = readdirSync(dir);
  assert.deepEqual(names, ['from-page.bin']);
  assert.equal(sha256(readFileSync(join(dir, names[0]))), sha256(bytes));
  return { out: rx.out, err: rx.err, sas: cliSas };
}

// The CLI sends `bytes`; the page accepts and downloads it with the same hash.
async function cliToPage(r, page, bytes, args = []) {
  const path = join(mkdtempSync(join(WORK, 'out-')), 'from-cli.bin');
  writeFileSync(path, bytes);
  const seen = (await safetyLines(page)).length;
  const downloads = (await page.state()).downloads;
  const tx = cli(['send', r.link, path, '--timeout', '90', ...args]);
  const pageSas = await nextSafety(page, seen);
  const cliSas = (await tx.waitOut(/safety-number (\d{3} \d{3})/))[1];
  assert.equal(cliSas, pageSas, 'both sides show the same safety number');
  await page.click('Accept', 30_000);
  const got = await page.download(downloads, 60_000);
  assert.equal(got.size, bytes.length);
  assert.equal(got.sha256, sha256(bytes));
  await tx.done();
  assert.match(tx.out, /^sent 1\/1$/m);
  return { out: tx.out, err: tx.err, sas: cliSas };
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

test('direct WebRTC: the page sends to the CLI and the CLI to the page', { timeout: 180_000 }, async () => {
  const r = await room();
  try {
    const page = await r.page();
    const a = await pageToCli(r, page, file(700_000, 'direct-a'));
    assert.match(a.out, /^transport direct$/m);
    assert.ok((await page.state()).logs.some((l) => /Direct STUN mode/.test(l)));
    // A new pairing in the same room: the page stays, a second CLI joins.
    const b = await cliToPage(r, page, file(1_300_000, 'direct-b'));
    assert.match(b.out, /^transport direct$/m);
    assert.notEqual(a.sas, b.sas, 'each pairing has its own safety number');
    assert.ok(r.candidates().length > 0, 'direct mode signals candidates');
    r.assertNoFragmentSent();
  } finally {
    await r.close();
  }
});

test('forced WebSocket relay both ways', { timeout: 180_000 }, async () => {
  const r = await room();
  try {
    const page = await r.page({ forceWsRelay: true });
    const a = await pageToCli(r, page, file(900_000, 'relay-a'), ['--relay']);
    assert.match(a.out, /^transport relay$/m);
    const b = await cliToPage(r, page, file(2_100_000, 'relay-b'), ['--relay']);
    assert.match(b.out, /^transport relay$/m);
    assert.ok(r.fwd.conns.some((c) => c.binaryFrames > 0), 'frames went over the signaling socket');
    r.assertNoFragmentSent();
  } finally {
    await r.close();
  }
});

test('Hide my IP without Pro: the WebSocket relay, and no candidate is ever signalled', { timeout: 180_000 }, async () => {
  const r = await room();
  try {
    const page = await r.page();
    const a = await pageToCli(r, page, file(500_000, 'hide-a'), ['--hide-ip']);
    assert.match(a.out, /^transport relay$/m);
    const b = await cliToPage(r, page, file(500_000, 'hide-b'), ['--hide-ip']);
    assert.match(b.out, /^transport relay$/m);
    assert.deepEqual(r.candidates(), []);
    r.assertNoFragmentSent();
  } finally {
    await r.close();
  }
});

test('Hide my IP with Pro (TURN only): no host or srflx candidate leaves, and the transfer completes', { timeout: 240_000 }, async () => {
  // TURN is configured but unreachable: relay-only ICE gathers nothing, so
  // the room falls back to the WebSocket relay. Whatever the CLI signals is a
  // relay candidate or nothing.
  const r = await room({ env: { TURN_HOST: '127.0.0.1', TURN_SECRET: 'test-turn-secret-0123456789' } });
  try {
    const tokenPath = join(mkdtempSync(join(WORK, 'tok-')), 'token');
    writeFileSync(tokenPath, mintTestToken(Math.floor(Date.now() / 1000) + 86400));
    const page = await r.page();
    const a = await pageToCli(r, page, file(300_000, 'turn-a'), ['--hide-ip', '--token-file', tokenPath]);
    assert.match(a.err, /WebRtcTimeout|WebRtcFailed/, 'a relay-only WebRTC attempt was made');
    assert.match(a.out, /^transport relay$/m);
    for (const c of r.candidates()) {
      assert.match(c, / typ relay /, c);
      assert.match(c, / raddr 0\.0\.0\.0 rport 0/, c);
    }
    r.assertNoFragmentSent();
  } finally {
    await r.close();
  }
});

test('Tor mode: SOCKS5h only, the host named and never resolved here, files both ways', { timeout: 240_000 }, async () => {
  // localhost, not 127.0.0.1: a name the CLI could resolve, and must not.
  const r = await room({ host: 'localhost' });
  const socks = await socksDouble((host, port) => (host === 'localhost' && port === r.fwd.port ? r.fwd.port : null));
  try {
    const page = await r.page();
    const args = ['--socks', `127.0.0.1:${socks.port}`];
    const a = await pageToCli(r, page, file(600_000, 'tor-a'), args);
    assert.match(a.out, /^transport relay$/m);
    const b = await cliToPage(r, page, file(800_000, 'tor-b'), args);
    assert.match(b.out, /^transport relay$/m);
    assert.ok(socks.requests.length >= 2);
    for (const q of socks.requests) {
      assert.equal(q.version, 5);
      assert.equal(q.atyp, 3, 'the destination is named, never an address');
      assert.equal(q.host, 'localhost');
      assert.match(q.user, /^[0-9a-f]{32}$/, 'each room has its own circuit');
    }
    assert.notEqual(socks.requests[0].user, socks.requests.at(-1).user);
    assert.deepEqual(r.candidates(), []);
    r.assertNoFragmentSent();
  } finally {
    socks.close();
    await r.close();
  }
});

test('Tor mode opens no UDP socket at all', { timeout: 120_000, skip: process.platform !== 'linux' && 'reads /proc' }, async () => {
  const r = await room({ host: 'localhost' });
  const socks = await socksDouble((host, port) => (host === 'localhost' && port === r.fwd.port ? r.fwd.port : null));
  try {
    const page = await r.page();
    const dir = mkdtempSync(join(WORK, 'udp-'));
    const rx = cli(['receive', r.link, '--dir', dir, '--timeout', '90', '--socks', `127.0.0.1:${socks.port}`]);
    const udp = watchUdp(rx.proc.pid);
    await page.waitForLog(SAFETY_RE, 60_000);
    const bytes = file(400_000, 'udp');
    await page.send({ name: 'u.bin', bytes, mime: 'application/octet-stream' });
    await rx.done();
    udp.stop();
    assert.deepEqual([...udp.seen], [], 'no UDP socket in Tor mode');
    assert.equal(sha256(readFileSync(join(dir, 'u.bin'))), sha256(bytes));
    // The same check sees the UDP sockets of WebRTC, so it is not vacuous.
    const dir2 = mkdtempSync(join(WORK, 'udp2-'));
    const direct = cli(['receive', r.link, '--dir', dir2, '--timeout', '90']);
    const udp2 = watchUdp(direct.proc.pid);
    const page2 = await r.page();
    await direct.waitOut(/^transport direct$/m, 60_000);
    udp2.stop();
    assert.ok(udp2.seen.size > 0, 'WebRTC mode does open UDP sockets');
    direct.proc.kill();
    await page2.close();
  } finally {
    socks.close();
    await r.close();
  }
});

test('an onion link is refused outside Tor mode, before any connection', async () => {
  const onion = 'http://abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrstuvwx.onion';
  const link = execFileSync(BIN, ['link', '--origin', onion]).toString().trim();
  const run = cli(['receive', link, '--dir', WORK]);
  assert.equal(await run.exit, 1);
  assert.match(run.err, /onion server is reached through Tor only/);
});

test('the relay budget running out mid-file ends the transfer on both sides', { timeout: 180_000 }, async () => {
  // Every client here is 127.0.0.1: one free-relay bucket of 1 MB for all rooms.
  const env = { RELAY_CAP_FREE_MB: '50', RELAY_CLIENT_FREE_MB: '1' };
  const b = await room({ env });
  try {
    // Room B: the CLI is told 1 MB remains and offers 900 KB; the page waits.
    const page = await b.page({ forceWsRelay: true });
    const path = join(mkdtempSync(join(WORK, 'cap-')), 'big.bin');
    writeFileSync(path, file(900_000, 'cap-b'));
    const tx = cli(['send', b.link, path, '--relay', '--timeout', '90']);
    await page.waitForLog(SAFETY_RE, 60_000);
    // Room A, same server, same bucket: 900 KB through the relay first.
    const aLink = execFileSync(BIN, ['link', '--origin', `http://127.0.0.1:${b.server.port}`]).toString().trim();
    const aDir = mkdtempSync(join(WORK, 'cap-a-'));
    const aPath = join(aDir, 'a.bin');
    writeFileSync(aPath, file(900_000, 'cap-a'));
    const aRx = cli(['receive', aLink, '--dir', mkdtempSync(join(WORK, 'cap-a-in-')), '--relay', '--timeout', '60']);
    const aTx = cli(['send', aLink, aPath, '--relay', '--timeout', '60']);
    await aTx.done();
    await aRx.done();
    // Now B's transfer starts with the bucket nearly spent.
    await page.click('Accept', 30_000);
    assert.equal(await tx.exit, 1, `${tx.out}\n${tx.err}`);
    assert.match(tx.err, /Sending/, 'the transfer had started');
    assert.match(tx.err, /RelayExhausted|not sent|the room ended/);
    await page.waitForLog(/relay/i, 30_000);
    assert.equal((await page.state()).downloads, 0, 'nothing partial is handed over');
  } finally {
    await b.close();
  }
});

test('a third participant is told the room is full', { timeout: 120_000 }, async () => {
  const r = await room();
  try {
    const page = await r.page({ forceWsRelay: true });
    const dir = mkdtempSync(join(WORK, 'full-'));
    const second = cli(['receive', r.link, '--dir', dir, '--relay', '--timeout', '60']);
    await second.waitOut(/safety-number/, 60_000);
    const third = cli(['receive', r.link, '--dir', dir, '--relay', '--timeout', '8']);
    assert.equal(await third.exit, 1);
    assert.match(third.err, /RoomFull/);
    second.proc.kill();
    await page.close();
  } finally {
    await r.close();
  }
});

test('relay-busy: the server has no relay slot left, and the CLI waits instead of failing', { timeout: 120_000 }, async () => {
  const r = await room({ env: { MAX_RELAY_ROOMS: '1' } });
  try {
    // Room A takes the only relay slot: two CLIs waiting on the relay.
    const aLink = execFileSync(BIN, ['link', '--origin', `http://127.0.0.1:${r.server.port}`]).toString().trim();
    const holders = [0, 1].map(() => cli(['receive', aLink, '--dir', mkdtempSync(join(WORK, 'busy-a-')), '--relay', '--timeout', '60']));
    await Promise.all(holders.map((h) => h.waitOut(/^transport relay$/m, 60_000)));
    // Room B wants the relay too.
    const page = await r.page({ forceWsRelay: true });
    const b = cli(['receive', r.link, '--dir', mkdtempSync(join(WORK, 'busy-b-')), '--relay', '--timeout', '10']);
    assert.equal(await b.exit, 1);
    assert.match(b.err, /RelayBusy/);
    assert.match(b.err, /timed out/, 'it waited for a slot rather than giving up');
    for (const h of holders) h.proc.kill();
    await page.close();
  } finally {
    await r.close();
  }
});

test('a peer that leaves during the handshake: the CLI waits and pairs with the next one', { timeout: 180_000 }, async () => {
  const r = await room();
  try {
    const dir = mkdtempSync(join(WORK, 'leave-'));
    const rx = cli(['receive', r.link, '--dir', dir, '--timeout', '120']);
    const first = await r.page();
    // Gone as soon as it sees the CLI, before the session is verified.
    await first.waitForLog(/Peer detected/, 60_000);
    await first.close();
    await new Promise((res) => setTimeout(res, 500));
    assert.equal(rx.proc.exitCode, null, 'still waiting');
    const second = await r.page();
    await second.waitForLog(SAFETY_RE, 60_000);
    const bytes = file(250_000, 'leave');
    await second.send({ name: 'late.bin', bytes, mime: 'application/octet-stream' });
    await rx.done();
    assert.equal(sha256(readFileSync(join(dir, 'late.bin'))), sha256(bytes));
    assert.match(rx.err, /PeerLeft|PeerDetected/);
  } finally {
    await r.close();
  }
});

test('Hide my IP and Tor changed mid-room: a clean rejoin each time, then the file arrives', { timeout: 240_000 }, async () => {
  const r = await room({ host: 'localhost' });
  const socks = await socksDouble((host, port) => (host === 'localhost' && port === r.fwd.port ? r.fwd.port : null));
  try {
    const page = await r.page();
    const dir = mkdtempSync(join(WORK, 'mid-'));
    const rx = cli(['receive', r.link, '--dir', dir, '--timeout', '180', '--control', '--socks', `127.0.0.1:${socks.port}`], { input: true });
    // Starts in Tor mode (--socks implies it): the relay.
    await rx.waitOut(/^transport relay$/m, 60_000);
    const viaTor = socks.requests.length;
    assert.ok(viaTor >= 1);
    // Tor off: a new connection, not through the proxy, and WebRTC.
    rx.proc.stdin.write('tor off\n');
    await rx.waitOut(/^transport direct$/m, 90_000);
    assert.equal(socks.requests.length, viaTor, 'no new SOCKS connection without Tor');
    assert.match(rx.err, /rejoining without Tor/);
    // Hide my IP on: the machine rejoins on the relay.
    const before = rx.out.length;
    rx.proc.stdin.write('hide-ip on\n');
    for (const end = Date.now() + 90_000; !/transport relay/.test(rx.out.slice(before)); ) {
      assert.ok(Date.now() < end, `no relay after hide-ip on\n${rx.out}\n${rx.err}`);
      await new Promise((res) => setTimeout(res, 50));
    }
    // Tor on again: through the proxy, and the relay (no WebRTC).
    const beforeTor = rx.out.length;
    rx.proc.stdin.write('tor on\n');
    for (const end = Date.now() + 90_000; !/transport relay/.test(rx.out.slice(beforeTor)); ) {
      assert.ok(Date.now() < end, `no relay after tor on\n${rx.out}\n${rx.err}`);
      await new Promise((res) => setTimeout(res, 50));
    }
    assert.ok(socks.requests.length > viaTor, 'the new connection went through the proxy');
    const bytes = file(350_000, 'mid');
    for (const end = Date.now() + 60_000; !(await page.state()).dropEnabled; ) {
      assert.ok(Date.now() < end, 'the page never re-enabled sending');
      await new Promise((res) => setTimeout(res, 100));
    }
    await page.send({ name: 'after.bin', bytes, mime: 'application/octet-stream' });
    rx.proc.stdin.end();
    await rx.done();
    assert.equal(sha256(readFileSync(join(dir, 'after.bin'))), sha256(bytes));
    r.assertNoFragmentSent();
  } finally {
    socks.close();
    await r.close();
  }
});

// The recorder's own parser, on a frame built here.
// ---------------------------------------------------------------------------
// Storage (D3): large files, folders, free space
// ---------------------------------------------------------------------------

// Writes `size` pseudo-random bytes to `path` without holding them; returns their SHA-256.
async function bigFile(path, size) {
  const hash = createHash('sha256');
  const out = createWriteStream(path);
  const chunk = 4 * 1024 * 1024;
  for (let done = 0; done < size; ) {
    const n = Math.min(chunk, size - done);
    const b = randomBytes(n);
    hash.update(b);
    if (!out.write(b)) await once(out, 'drain');
    done += n;
  }
  out.end();
  await once(out, 'close');
  return hash.digest('hex');
}

async function hashFile(path) {
  const hash = createHash('sha256');
  for await (const b of createReadStream(path, { highWaterMark: 4 * 1024 * 1024 })) hash.update(b);
  return hash.digest('hex');
}

// Linux: the process's peak resident memory (VmHWM), read until it exits.
function watchRss(pid) {
  let peakKb = 0;
  const read = () => {
    try {
      const m = /VmHWM:\s+(\d+) kB/.exec(readFileSync(`/proc/${pid}/status`, 'utf8'));
      if (m) peakKb = Math.max(peakKb, Number(m[1]));
    } catch { /* exited */ }
  };
  const timer = setInterval(read, 100);
  timer.unref();
  return { stop() { read(); clearInterval(timer); return peakKb; } };
}

const RSS_LIMIT_KB = 150 * 1024;

function assertRss(t, peakKb, what) {
  if (process.platform !== 'linux') return;
  t.diagnostic(`${what}: peak resident memory ${Math.round(peakKb / 1024)} MB`);
  assert.ok(peakKb > 0, `${what}: no memory reading`);
  assert.ok(peakKb < RSS_LIMIT_KB, `${what}: peak resident memory ${Math.round(peakKb / 1024)} MB`);
}

// A tmpfs of `mb` MB, as root or through passwordless sudo; null if neither works.
function tmpfs(mb) {
  if (process.platform !== 'linux') return null;
  const dir = mkdtempSync(join(WORK, 'tmpfs-'));
  const root = process.getuid?.() === 0;
  const run = (args) => execFileSync(root ? args[0] : 'sudo', root ? args.slice(1) : ['-n', ...args], { stdio: 'ignore' });
  try {
    run(['mount', '-t', 'tmpfs', '-o', `size=${mb}m,mode=1777`, 'tmpfs', dir]);
  } catch {
    return null;
  }
  return { dir, unmount: () => { try { run(['umount', dir]); } catch { /* already gone */ } } };
}

// Writes into `dir` until the file system is full.
function fillDisk(dir) {
  const fd = openSync(join(dir, 'filler'), 'w');
  const block = Buffer.alloc(1024 * 1024, 1);
  try {
    for (;;) writeSync(fd, block);
  } catch (e) {
    assert.equal(e.code, 'ENOSPC');
  } finally {
    closeSync(fd);
  }
}

// Relative path -> SHA-256 (null for a folder) of everything under `dir`.
function treeOf(dir) {
  const out = {};
  const walk = (d, prefix) => {
    for (const e of readdirSync(d, { withFileTypes: true })) {
      const rel = `${prefix}${e.name}`;
      if (e.isDirectory()) {
        out[`${rel}/`] = null;
        walk(join(d, e.name), `${rel}/`);
      } else {
        out[rel] = sha256(readFileSync(join(d, e.name)));
      }
    }
  };
  walk(dir, '');
  return out;
}

const BIG_MB = Number(process.env.DARKP2P_BIG_MB || 256);
const BIG_TIMEOUT_S = Math.max(300, Math.ceil(BIG_MB / 4));

test(`a ${BIG_MB} MB file both ways: the CLI stays under 150 MB resident and both sides print the same SHA-256`, { timeout: 4 * BIG_TIMEOUT_S * 1000 }, async (t) => {
  const r = await room();
  try {
    const page = await r.page({ persistent: true });
    const dir = mkdtempSync(join(WORK, 'big-'));
    const src = join(dir, 'big.bin');
    const hash = await bigFile(src, BIG_MB * 1024 * 1024);

    // CLI -> page (the page streams it to its private storage).
    let seen = (await safetyLines(page)).length;
    const downloads = (await page.state()).downloads;
    const tx = cli(['send', r.link, src, '--timeout', String(BIG_TIMEOUT_S)]);
    const txRss = watchRss(tx.proc.pid);
    const txStart = Date.now();
    assert.equal((await tx.waitOut(/safety-number (\d{3} \d{3})/))[1], await nextSafety(page, seen));
    await page.click('Accept', 30_000);
    const got = await page.downloadPath(downloads, BIG_TIMEOUT_S * 1000);
    await tx.done();
    assertRss(t, txRss.stop(), 'sending');
    t.diagnostic(`CLI -> page: ${Math.round((Date.now() - txStart) / 1000)} s`);
    assert.match(tx.out, new RegExp(`^sha256 ${hash}$`, 'm'));
    assert.equal(statSync(got).size, BIG_MB * 1024 * 1024);
    assert.equal(await hashFile(got), hash);
    rmSync(got, { force: true });

    // page -> CLI
    const inDir = mkdtempSync(join(WORK, 'big-in-'));
    seen = (await safetyLines(page)).length;
    const rx = cli(['receive', r.link, '--dir', inDir, '--timeout', String(BIG_TIMEOUT_S)]);
    const rxRss = watchRss(rx.proc.pid);
    const rxStart = Date.now();
    assert.equal((await rx.waitOut(/safety-number (\d{3} \d{3})/))[1], await nextSafety(page, seen));
    await page.sendPath(src);
    await rx.done();
    assertRss(t, rxRss.stop(), 'receiving');
    t.diagnostic(`page -> CLI: ${Math.round((Date.now() - rxStart) / 1000)} s`);
    assert.match(rx.out, new RegExp(`^sha256 ${hash}$`, 'm'));
    assert.deepEqual(readdirSync(inDir), ['big.bin']);
    assert.equal(await hashFile(join(inDir, 'big.bin')), hash);
    rmSync(dir, { recursive: true, force: true });
    rmSync(inDir, { recursive: true, force: true });
  } finally {
    await r.close();
  }
});

test('a 10 000-file folder goes as one tar: the page gets <folder>.tar, a CLI receiver unpacks it', { timeout: 600_000 }, async () => {
  const base = mkdtempSync(join(WORK, 'folder-'));
  const root = join(base, 'album');
  for (let d = 0; d < 100; d++) mkdirSync(join(root, `d${d}`, 'inner'), { recursive: true });
  for (let i = 0; i < 10_000; i++) {
    writeFileSync(join(root, `d${i % 100}`, i % 7 ? `f${i}.txt` : `inner/é ${i}.bin`), `content ${i}\n`.repeat(i % 50));
  }
  writeFileSync(join(root, 'n'.repeat(140)), 'a long name');
  const want = treeOf(root);
  const r = await room();
  try {
    // CLI -> page: the browser saves one archive that any tar reads.
    const page = await r.page();
    const seen = (await safetyLines(page)).length;
    const downloads = (await page.state()).downloads;
    const tx = cli(['send', r.link, root, '--timeout', '300']);
    await nextSafety(page, seen);
    await page.waitForLog(/album\.tar/, 120_000);
    await page.click('Accept', 30_000);
    const tarPath = await page.downloadPath(downloads, 300_000);
    await tx.done();
    const listed = execFileSync('tar', ['-tf', tarPath], { maxBuffer: 64 * 1024 * 1024 }).toString().trim().split('\n');
    assert.equal(listed.filter((l) => !l.endsWith('/')).length, 10_001);
    const unpacked = mkdtempSync(join(WORK, 'systar-'));
    execFileSync('tar', ['-xf', tarPath, '-C', unpacked]);
    assert.deepEqual(treeOf(join(unpacked, 'album')), want);
    const sentHash = /^sha256 ([0-9a-f]{64})$/m.exec(tx.out)[1];
    assert.equal(await hashFile(tarPath), sentHash);
    await page.close();
  } finally {
    await r.close();
  }

  // CLI -> CLI with --extract: the folder itself appears, and no archive is left.
  const r2 = await room();
  try {
    const inDir = mkdtempSync(join(WORK, 'folder-in-'));
    const rx = cli(['receive', r2.link, '--dir', inDir, '--extract', '--timeout', '300']);
    const tx = cli(['send', r2.link, root, '--timeout', '300']);
    await tx.done();
    await rx.done();
    assert.match(rx.out, /^extracted 10001 files$/m);
    assert.equal(/^sha256 (\w+)$/m.exec(rx.out)[1], /^sha256 (\w+)$/m.exec(tx.out)[1]);
    assert.deepEqual(readdirSync(inDir), ['album']);
    assert.deepEqual(treeOf(join(inDir, 'album')), want);
  } finally {
    await r2.close();
  }
});

test('free space: a file that cannot fit is declined with size; a disk that fills mid-file aborts with disk and leaves nothing', { timeout: 300_000 }, async (t) => {
  const fs = tmpfs(640);
  if (!fs) {
    assert.ok(!process.env.DARKP2P_REQUIRE_TMPFS, 'DARKP2P_REQUIRE_TMPFS is set but no tmpfs could be mounted');
    t.skip('needs a tmpfs: root, or passwordless sudo');
    return;
  }
  const r = await room();
  try {
    const src = join(mkdtempSync(join(WORK, 'disk-')), 'big.bin');
    await bigFile(src, 512 * 1024 * 1024);
    // 640 MB less 100 MB is under 512 MB plus the 64 MB kept free.
    writeFileSync(join(fs.dir, 'filler'), Buffer.alloc(100 * 1024 * 1024));
    const page = await r.page();
    const seen = (await safetyLines(page)).length;
    const rx = cli(['receive', r.link, '--dir', fs.dir, '--timeout', '240']);
    assert.equal((await rx.waitOut(/safety-number (\d{3} \d{3})/))[1], await nextSafety(page, seen));
    await page.sendPath(src);
    await page.waitForLog(/too large for the peer/, 60_000);
    await rx.waitErr(/declined a file: not enough free space/);
    assert.deepEqual(readdirSync(fs.dir), ['filler']);

    // Now it fits; once the part file exists, the disk fills up.
    rmSync(join(fs.dir, 'filler'));
    await page.sendPath(src);
    for (const end = Date.now() + 60_000; !readdirSync(fs.dir).some((n) => n.endsWith('.part')); ) {
      assert.ok(Date.now() < end, 'no part file appeared');
      await new Promise((res) => setTimeout(res, 10));
    }
    fillDisk(fs.dir);
    const code = await rx.exit;
    assert.notEqual(code, 0);
    assert.match(rx.err, /not received: ReceiveAborted/);
    await page.waitForLog(/Receiver aborted .*\(disk\)/, 60_000);
    assert.deepEqual(readdirSync(fs.dir), ['filler']);
  } finally {
    await r.close();
    fs.unmount();
  }
});

test('Hide my IP turned on during a transfer: the file goes again over the relay and arrives, both ways', { timeout: 420_000 }, async () => {
  const src = join(mkdtempSync(join(WORK, 'hide-')), 'moving.bin');
  const hash = await bigFile(src, 40 * 1024 * 1024);
  const relayAfter = async (proc, before) => {
    for (const end = Date.now() + 90_000; !/^transport relay$/m.test(proc.out.slice(before)); ) {
      assert.ok(Date.now() < end, `no relay after hide-ip on\n${proc.out}\n${proc.err}`);
      await new Promise((res) => setTimeout(res, 50));
    }
  };

  // CLI -> page: the CLI offers the file again on the new connection.
  const r = await room();
  try {
    const page = await r.page();
    const seen = (await safetyLines(page)).length;
    const downloads = (await page.state()).downloads;
    const tx = cli(['send', r.link, src, '--timeout', '300', '--control'], { input: true });
    await tx.waitOut(/^transport direct$/m, 60_000);
    await nextSafety(page, seen);
    await page.click('Accept', 30_000);
    await page.waitForLog(/Receiving: moving\.bin/, 30_000);
    const before = tx.out.length;
    tx.proc.stdin.write('hide-ip on\n');
    await relayAfter(tx, before);
    await page.click('Accept', 60_000);
    const got = await page.downloadPath(downloads, 240_000);
    tx.proc.stdin.end();
    await tx.done();
    assert.match(tx.err, /SendInterrupted/, 'the first attempt was cut by the change');
    assert.match(tx.out, /^sent 1\/1$/m);
    assert.equal(await hashFile(got), hash);
  } finally {
    await r.close();
  }

  // page -> CLI: the CLI keeps waiting, and the page's second offer arrives.
  const r2 = await room();
  try {
    const page = await r2.page();
    const inDir = mkdtempSync(join(WORK, 'hide-in-'));
    const seen = (await safetyLines(page)).length;
    const rx = cli(['receive', r2.link, '--dir', inDir, '--timeout', '300', '--control'], { input: true });
    await rx.waitOut(/^transport direct$/m, 60_000);
    await nextSafety(page, seen);
    await page.sendPath(src);
    for (const end = Date.now() + 30_000; !readdirSync(inDir).some((n) => n.endsWith('.part')); ) {
      assert.ok(Date.now() < end, 'no part file appeared');
      await new Promise((res) => setTimeout(res, 10));
    }
    const before = rx.out.length;
    rx.proc.stdin.write('hide-ip on\n');
    await relayAfter(rx, before);
    for (const end = Date.now() + 60_000; !(await page.state()).dropEnabled; ) {
      assert.ok(Date.now() < end, 'the page never re-enabled sending');
      await new Promise((res) => setTimeout(res, 100));
    }
    await page.sendPath(src);
    rx.proc.stdin.end();
    await rx.done();
    assert.match(rx.err, /ReceiveInterrupted/, 'the first attempt was cut by the change');
    assert.deepEqual(readdirSync(inDir), ['moving.bin']);
    assert.equal(await hashFile(join(inDir, 'moving.bin')), hash);
  } finally {
    await r2.close();
  }
});

test('the frame parser reads masked client frames', () => {
  const payload = Buffer.from('{"type":"join"}');
  const key = randomBytes(4);
  const masked = Buffer.from(payload.map((b, i) => b ^ key[i % 4]));
  const frame = Buffer.concat([Buffer.from([0x81, 0x80 | payload.length]), key, masked, Buffer.from([0x82])]);
  const [frames, rest] = parseFrames(frame);
  assert.equal(frames.length, 1);
  assert.equal(frames[0].payload.toString(), payload.toString());
  assert.equal(rest.length, 1);
});
