// Phase 3 of docs/improvements/PLAN.md: drops outside the box, leaving
// mid-transfer, pasted links, OPFS downloads and disk space, feedback on
// settings and tokens, and the accessibility hooks the harness can see.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { startServer } from './helpers/server.mjs';
import { loadPage, roomHash, fakeFile, createFakeRtcNet } from './helpers/page.mjs';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const html = readFileSync(join(ROOT, 'public', 'index.html'), 'utf8').replace(/\r\n?/g, '\n');
const block = /\/\/ ==BEGIN darkp2p-framing==\n([\s\S]*?)\/\/ ==END darkp2p-framing==/.exec(html);
const P = new Function(`${block[1]}\nreturn { planFinishedTemps, storageHasRoom, OPFS_DONE_GRACE_MS, OPFS_DONE_MAX, OPFS_HEADROOM_BYTES };`)();

// The Origin Private File System as the page uses it, in memory.
function fakeOpfs({ quota = 1e12, usage = 0, files = new Map() } = {}) {
  const root = {
    async getFileHandle(name, { create = false } = {}) {
      if (!files.has(name)) {
        if (!create) throw new Error('NotFoundError');
        files.set(name, []);
      }
      return {
        name,
        async createWritable() {
          const parts = [];
          return {
            write: async (d) => { parts.push(Buffer.from(d instanceof ArrayBuffer ? new Uint8Array(d) : d)); },
            close: async () => { files.set(name, parts); },
            abort: async () => {},
          };
        },
        async getFile() { return new Blob(files.get(name)); },
      };
    },
    async removeEntry(name) { files.delete(name); },
    async *keys() { for (const k of [...files.keys()]) yield k; },
  };
  return { files, navigator: { storage: { getDirectory: async () => root, estimate: async () => ({ quota, usage }) } } };
}

// Two pages paired in one room, both ready to send.
async function pair(srv, { a: aOpts = {}, b: bOpts = {}, rtc = createFakeRtcNet() } = {}) {
  const hash = roomHash();
  const a = loadPage({ port: srv.port, hash, rtc, ...aOpts });
  await a.waitForLog(/^Connected to signaling broker/);
  const b = loadPage({ port: srv.port, hash, rtc, ...bOpts });
  await Promise.all([a.waitForLabel(/^DROP FILE/), b.waitForLabel(/^DROP FILE/)]);
  return { a, b, hash };
}

async function withServer(fn) {
  const srv = await startServer();
  const pages = [];
  try {
    await fn(srv, pages);
  } finally {
    for (const p of pages) p.close();
    await srv.stop();
  }
}

test('finished downloads: removed on a later load once the grace time has passed, and only our own names', () => {
  const now = 10 * P.OPFS_DONE_GRACE_MS;
  const fresh = { name: `darkp2p-${now}-abc`, at: now - 1000 };
  const old = { name: `darkp2p-${now - 5}-def`, at: now - P.OPFS_DONE_GRACE_MS };
  const plan = P.planFinishedTemps([fresh, old, { name: 'notes.txt', at: 0 }, { name: 'darkp2p-1-x' }, null, 7], now);
  assert.deepEqual(plan.remove, [old.name]);
  assert.deepEqual(plan.keep, [fresh]);
  assert.deepEqual(P.planFinishedTemps('junk', now), { remove: [], keep: [] });
  // The list is capped.
  const many = Array.from({ length: 200 }, (_, i) => ({ name: `darkp2p-${i}-a`, at: 0 }));
  assert.equal(P.planFinishedTemps(many, now).remove.length, P.OPFS_DONE_MAX);
});

test('the storage estimate must leave room for the file plus headroom; no estimate means room', () => {
  assert.equal(P.storageHasRoom({ quota: 100 + P.OPFS_HEADROOM_BYTES, usage: 0 }, 100), true);
  assert.equal(P.storageHasRoom({ quota: 100 + P.OPFS_HEADROOM_BYTES, usage: 1 }, 100), false);
  assert.equal(P.storageHasRoom(undefined, 1e15), true);
  assert.equal(P.storageHasRoom({ quota: NaN, usage: 0 }, 1e15), true);
});

test('a file dropped anywhere on the page is sent; before the handshake it is refused, never opened', async () => {
  await withServer(async (srv, pages) => {
    const early = loadPage({ port: srv.port, hash: roomHash() });
    pages.push(early);
    await early.waitForLog(/^Connected to signaling broker/);
    const refused = early.windowEvent('drop', { files: [fakeFile('early.bin', 10)] });
    assert.ok(refused.prevented, 'the browser must not open the file in the tab');
    assert.ok(early.hasLog(/^Not sent: files can be sent once the peer's key is verified/));
    // Something other than files (a dragged link or text) is left to the browser.
    assert.equal(early.windowEvent('dragover', { types: ['text/plain'] }).prevented, false);
    assert.equal(early.windowEvent('drop', { types: ['text/uri-list'] }).prevented, false);

    const { a, b } = await pair(srv);
    pages.push(a, b);
    const over = a.windowEvent('dragover', { files: [fakeFile('x', 1)] });
    assert.ok(over.prevented);
    assert.equal(over.dataTransfer.dropEffect, 'copy');
    assert.ok(a.el('dropzone').classList.contains('active'));
    a.windowEvent('dragleave', { relatedTarget: null });
    assert.ok(!a.el('dropzone').classList.contains('active'));

    assert.ok(a.windowEvent('drop', { files: [fakeFile('beside.bin', 3000)] }).prevented);
    await b.waitFor(() => b.offerButton('Accept'), 'the offer');
    assert.ok(b.hasLog(/^Incoming offer: beside\.bin /));
  });
});

test('leaving the tab warns only while a transfer runs', async () => {
  await withServer(async (srv, pages) => {
    const { a, b } = await pair(srv);
    pages.push(a, b);
    const leave = (p) => p.windowEvent('beforeunload');
    assert.equal(leave(a).prevented, false);
    a.chooseFile(fakeFile('big.bin', 5000));
    await b.waitFor(() => b.offerButton('Accept'), 'the offer');
    // Both the sender (waiting for an answer) and the receiver (offered) are mid-transfer.
    assert.ok(leave(a).prevented);
    assert.ok(leave(b).prevented);
    b.offerButton('Accept').onclick();
    await b.waitFor(() => b.downloads.length === 1, 'the file');
    await a.waitForLog(/^Delivered/);
    assert.equal(leave(a).prevented, false);
    assert.equal(leave(b).prevented, false);
  });
});

test('a link pasted into an open tab joins its room; the same room, junk, or a refused confirm do not', async () => {
  await withServer(async (srv, pages) => {
    const hash = roomHash();
    const a = loadPage({ port: srv.port, hash });
    pages.push(a);
    await a.waitForLog(/^Connected to signaling broker/);

    // The same link again (any case): nothing to do, and the key leaves the address bar.
    const [rid, key] = hash.slice(1).split(':');
    a.pasteHash(`#${rid.toUpperCase()}:${key}`);
    assert.equal(a.reloads, 0);
    assert.equal(a.location.hash, '');

    a.pasteHash('#not-a-room');
    assert.equal(a.reloads, 0);
    assert.equal(a.location.hash, '');
    assert.ok(a.hasLog(/^That is not a DarkP2P room link/));

    const other = roomHash();
    a.pasteHash(other);
    assert.equal(a.reloads, 1, 'reloads to join the new room');
    assert.equal(a.location.hash, other, 'the reload reads the new link');
    assert.equal(a.confirms.length, 0, 'no question when nothing is running');
  });
  await withServer(async (srv, pages) => {
    const { a, b } = await pair(srv);
    pages.push(a, b);
    a.chooseFile(fakeFile('mid.bin', 5000));
    await b.waitFor(() => b.offerButton('Accept'), 'the offer');
    a.confirmAnswer = false;
    a.pasteHash(roomHash());
    assert.equal(a.confirms.length, 1);
    assert.equal(a.reloads, 0);
    assert.equal(a.location.hash, '');
    assert.ok(a.hasLog(/^Stayed in this room/));
    a.confirmAnswer = true;
    a.pasteHash(roomHash());
    assert.equal(a.reloads, 1);
    // A confirmed leave is not asked about a second time.
    assert.equal(a.windowEvent('beforeunload').prevented, false);
  });
});

test('an OPFS download is not removed on a timer; a later load removes it after the grace time', async () => {
  await withServer(async (srv, pages) => {
    const opfs = fakeOpfs();
    const { a, b } = await pair(srv, { b: { navigator: opfs.navigator } });
    pages.push(a, b);
    a.chooseFile(fakeFile('stream.bin', 40_000));
    await b.waitFor(() => b.offerButton('Accept'), 'the offer');
    b.offerButton('Accept').onclick();
    await b.waitFor(() => b.downloads.length === 1, 'the file');
    assert.ok(b.hasLog(/disk-stream/));
    const names = [...opfs.files.keys()];
    assert.equal(names.length, 1, 'the temp file stays while the browser may still read it');
    assert.equal(b.pendingTimers(60_000), 1, 'only the object URL is released after a minute');
    b.runTimers(60_000);
    assert.equal(opfs.files.size, 1);
    const listed = JSON.parse(b.localStore.get('darkp2p_opfs_done'));
    assert.deepEqual(listed.map((e) => e.name), names);

    // A later page load before the grace time keeps it; after, removes it.
    const soon = loadPage({ port: srv.port, hash: roomHash(), navigator: opfs.navigator,
      storage: { darkp2p_opfs_done: JSON.stringify(listed) } });
    pages.push(soon);
    await soon.waitForLog(/^Connected to signaling broker/);
    assert.equal(opfs.files.size, 1);
    const later = loadPage({ port: srv.port, hash: roomHash(), navigator: opfs.navigator,
      storage: { darkp2p_opfs_done: JSON.stringify([{ name: names[0], at: Date.now() - P.OPFS_DONE_GRACE_MS }]) } });
    pages.push(later);
    await later.waitFor(() => opfs.files.size === 0, 'the sweep');
    assert.equal(later.localStore.has('darkp2p_opfs_done'), false);
  });
});

test('a file that does not fit in the browser storage is declined with "size" before any byte arrives', async () => {
  await withServer(async (srv, pages) => {
    const opfs = fakeOpfs({ quota: 50_000 + P.OPFS_HEADROOM_BYTES, usage: 0 });
    const { a, b } = await pair(srv, { b: { navigator: opfs.navigator } });
    pages.push(a, b);
    a.chooseFile(fakeFile('fits.bin', 50_000));
    await b.waitFor(() => b.offerButton('Accept'), 'the offer that fits');
    b.offerButton('Decline').onclick();
    await a.waitForLog(/declined/i);

    a.chooseFile(fakeFile('too-big.bin', 50_001));
    await b.waitForLog(/^Declined too-big\.bin .*not enough free space/);
    await a.waitForLog(/too-big\.bin/);
    assert.equal(b.offerButton('Accept'), null);
    assert.equal(opfs.files.size, 0, 'the prepared temp file is released');
    assert.ok(b.dropEnabled);
  });
});

test('Hide my IP without Pro uses the WebSocket relay; switching it mid-room rejoins as Android does', async () => {
  await withServer(async (srv, pages) => {
    const { a, b } = await pair(srv, { a: { hideIp: true } });
    pages.push(a, b);
    assert.ok(a.hasLog(/^Hide my IP without a Pro token: using the encrypted WebSocket relay/));
    assert.match(a.modeBadge, /WS RELAY/);
    assert.match(b.modeBadge, /WS RELAY/);
    assert.ok(!a.hasLog(/IP masking blocked/));
  });
  await withServer(async (srv, pages) => {
    const { a, b } = await pair(srv);
    pages.push(a, b);
    assert.match(a.modeBadge, /DIRECT/);
    const sockets = a.sockets.length;
    a.setHideIp(true);
    assert.ok(a.hasLog(/already shared with this peer/), 'a direct tunnel showed the address');
    assert.ok(a.hasLog(/^Reconnecting through the encrypted WebSocket relay to hide your IP/));
    await a.waitFor(() => a.sockets.length > sockets && /WS RELAY/.test(a.modeBadge) && a.dropEnabled, 'the relay');
    await b.waitFor(() => /WS RELAY/.test(b.modeBadge) && b.dropEnabled, 'the peer on the relay');

    // Off again: back to direct, with the warning that the address will show.
    a.setHideIp(false);
    assert.ok(a.hasLog(/^Hide my IP is off: reconnecting to try direct P2P/));
    await a.waitFor(() => /DIRECT/.test(a.modeBadge) && a.dropEnabled, 'direct again');
    // Without a peer there is nothing to change: the next pairing reads the box.
    const lone = loadPage({ port: srv.port, hash: roomHash() });
    pages.push(lone);
    await lone.waitForLog(/^Connected to signaling broker/);
    const before = lone.logs.length;
    lone.setHideIp(true);
    assert.equal(lone.logs.length, before);
  });
});

test('saving a Pro token rejoins the same way whether or not the browser stores it', async () => {
  for (const blockStorage of [false, true]) {
    await withServer(async (srv, pages) => {
      const { a, b } = await pair(srv, { a: { blockStorage } });
      pages.push(a, b);
      const sockets = a.sockets.length;
      a.el('proToken').value = ' 1999999999.abc ';
      a.el('saveTokenBtn').onclick();
      assert.ok(a.hasLog(blockStorage ? /^This browser blocks site storage/ : /^Pro token saved\.$/));
      assert.ok(a.hasLog(/^Rejoining the room to apply the Pro token/), String(blockStorage));
      await a.waitFor(() => a.sockets.length > sockets, 'the rejoin');
      await a.waitFor(() => a.sockets.at(-1).sentText.some((m) => m.type === 'join'), 'the join');
      assert.equal(a.sockets.at(-1).sentText.find((m) => m.type === 'join').token, '1999999999.abc');
      await a.waitForLabel(/^DROP FILE/);
    });
  }
  // Mid-transfer it waits instead of cutting the transfer off.
  await withServer(async (srv, pages) => {
    const { a, b } = await pair(srv);
    pages.push(a, b);
    a.chooseFile(fakeFile('busy.bin', 5000));
    await b.waitFor(() => b.offerButton('Accept'), 'the offer');
    const sockets = a.sockets.length;
    a.el('proToken').value = '1999999999.abc';
    a.el('saveTokenBtn').onclick();
    assert.ok(a.hasLog(/^The token applies when the transfer ends/));
    assert.equal(a.sockets.length, sockets);
  });
});

test('accessibility hooks: the drop zone works from the keyboard, says when it is off, and offers take focus', async () => {
  await withServer(async (srv, pages) => {
    const { a, b } = await pair(srv);
    pages.push(a, b);
    const zone = a.el('dropzone');
    assert.equal(zone.getAttribute('aria-disabled'), 'false');
    let opened = 0;
    a.el('fileInput').click = () => { opened += 1; };
    const key = (k) => {
      const e = { key: k, prevented: false, preventDefault() { this.prevented = true; } };
      zone.onkeydown(e);
      return e;
    };
    assert.ok(key('Enter').prevented);
    assert.ok(key(' ').prevented);
    assert.equal(key('a').prevented, false);
    assert.equal(opened, 2);

    a.chooseFile(fakeFile('focus.bin', 1000));
    await b.waitFor(() => b.offerButton('Accept'), 'the offer');
    const offer = b.inserted.find((el) => el.getAttribute('role') === 'group');
    assert.ok(offer, 'the offer is one labelled group');
    assert.equal(offer.getAttribute('aria-label'), 'Incoming file offer');
    assert.equal(b.activeElement, offer);
    assert.equal(b.el('dropzone').getAttribute('aria-disabled'), 'false');
  });
  // The markup a screen reader relies on.
  for (const needle of [
    'id="dropzone" role="button" tabindex="0"', 'id="log" role="log" aria-live="polite"', 'id="shareUrl" readonly aria-label=',
    'id="proToken" aria-label=', 'id="progress" value="0" max="100" aria-label=', 'id="rxProgress" value="0" max="100" aria-label=',
    'id="closeProModalBtn" aria-label="Close"', ':focus-visible',
  ]) {
    assert.ok(html.includes(needle), needle);
  }
});
