// Phase 4 of docs/improvements/PLAN.md: several files at once (4.A), speed and
// ETA (4.B), and block-wise reading with encryption ahead (4.C).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { startServer } from './helpers/server.mjs';
import { loadPage, roomHash, fakeFile, createFakeRtcNet } from './helpers/page.mjs';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const html = readFileSync(join(ROOT, 'public', 'index.html'), 'utf8').replace(/\r\n?/g, '\n');
const block = /\/\/ ==BEGIN darkp2p-framing==\n([\s\S]*?)\/\/ ==END darkp2p-framing==/.exec(html);
const P = new Function(`${block[1]}\nreturn { RateMeter, formatBytes, formatDuration, transferStatsText };`)();

const sha = (bytes) => createHash('sha256').update(bytes).digest('hex');
const blobSha = async (blob) => sha(Buffer.from(await blob.arrayBuffer()));

test('speed is measured over the last seconds, and the line reads naturally', () => {
  const m = new P.RateMeter(3000);
  assert.equal(m.rate(), null);
  m.add(0, 0);
  m.add(100, 100_000);
  assert.equal(m.rate(), null, 'too short a span to say');
  for (let t = 1000; t <= 10_000; t += 1000) m.add(t, t * 1000); // 1 MB/s... after a burst
  assert.equal(Math.round(m.rate()), 1_000_000);
  assert.ok(m.samples.length <= 5, 'old samples are dropped');

  assert.equal(P.formatBytes(0), '0 B');
  assert.equal(P.formatBytes(1023), '1023 B');
  assert.equal(P.formatBytes(1536), '1.5 KB');
  assert.equal(P.formatBytes(5 * 1048576), '5.0 MB');
  assert.equal(P.formatBytes(150 * 1048576), '150 MB');
  assert.equal(P.formatBytes(3 * 1024 ** 4), '3.0 TB');
  assert.equal(P.formatBytes(-1), '?');
  assert.equal(P.formatDuration(400), '1 s');
  assert.equal(P.formatDuration(125_000), '2 min 5 s');
  assert.equal(P.formatDuration(3_725_000), '1 h 2 min');

  assert.equal(P.transferStatsText(0, 1048576, null), '0 B of 1.0 MB');
  assert.equal(P.transferStatsText(524288, 1048576, 262144), '512 KB of 1.0 MB • 256 KB/s • 2 s left');
  assert.equal(P.transferStatsText(1048576, 1048576, 262144), '1.0 MB of 1.0 MB • 256 KB/s');
});

async function pair(srv, { relay = false } = {}) {
  const hash = roomHash();
  const rtc = createFakeRtcNet();
  const a = loadPage({ port: srv.port, hash, rtc, forceWsRelay: relay });
  await a.waitForLog(/^Connected to signaling broker/);
  const b = loadPage({ port: srv.port, hash, rtc, forceWsRelay: relay });
  await Promise.all([a.waitForLabel(/^DROP FILE/), b.waitForLabel(/^DROP FILE/)]);
  return { a, b };
}

async function withPair(opts, fn) {
  const srv = await startServer();
  let pages = null;
  try {
    pages = await pair(srv, opts);
    await fn(pages);
  } finally {
    if (pages) for (const p of Object.values(pages)) p.close();
    await srv.stop();
  }
}

const chooseFiles = (page, files) => page.el('fileInput').onchange({ target: { files } });

// Accepts (or declines) each offer as it comes; returns when `count` offers were answered.
async function answerOffers(page, answers) {
  for (const answer of answers) {
    await page.waitFor(() => page.offerButton('Accept'), 'an offer');
    page.offerButton(answer === 'accept' ? 'Accept' : 'Decline').onclick();
    await page.waitFor(() => !page.offerButton('Accept') || page.offerButton('Accept').disabled, 'the answer');
  }
}

test('several files are offered one after another; a declined one does not stop the rest', async () => {
  await withPair({}, async ({ a, b }) => {
    const files = [fakeFile('one.bin', 30_000), fakeFile('two.bin', 20_000), fakeFile('three.bin', 1)];
    chooseFiles(a, files);
    assert.ok(a.hasLog(/^3 files queued/));
    assert.match(a.label, /^OFFERING: one\.bin \(2 more queued\)$/);
    await answerOffers(b, ['accept', 'decline', 'accept']);
    await a.waitForLog(/^Delivered: three\.bin$/);
    assert.ok(a.hasLog(/^Delivered: one\.bin$/));
    assert.ok(a.hasLog(/^Not sent: two\.bin \(declined by the peer\)/));
    assert.equal(b.downloads.length, 2);
    assert.equal(await blobSha(b.downloads[0]), sha(files[0].bytes));
    assert.equal(await blobSha(b.downloads[1]), sha(files[2].bytes));
    await a.waitForLabel(/^DROP FILE/);
  });
});

test('cancelling the current file drops the rest of the queue; the queue is capped', async () => {
  await withPair({}, async ({ a, b }) => {
    chooseFiles(a, [fakeFile('c1.bin', 5000), fakeFile('c2.bin', 5000), fakeFile('c3.bin', 5000)]);
    await b.waitFor(() => b.offerButton('Accept'), 'the first offer');
    a.el('cancelBtn').onclick();
    assert.ok(a.hasLog(/^2 queued file\(s\) not sent: sending was cancelled\.$/));
    await a.waitForLabel(/^DROP FILE/);
    assert.ok(!a.hasLog(/^Offered: c[23]\.bin/));

    const many = Array.from({ length: 105 }, (_, i) => fakeFile(`m${i}.bin`, 1));
    chooseFiles(a, many);
    assert.ok(a.hasLog(/^Only 100 files can wait to be sent; 5 were not added\.$/));
    a.el('cancelBtn').onclick();
  });
});

for (const relay of [false, true]) {
  test(`a multi-megabyte file read in 1 MB blocks arrives intact (${relay ? 'relay' : 'direct'}), with speed shown`, async () => {
    await withPair({ relay }, async ({ a, b }) => {
      // 3 blocks of 64 chunks and a partial fourth; the last chunk is short.
      const file = fakeFile('blocks.bin', 64 * 16_000 * 3 + 16_000 * 5 + 123);
      a.chooseFile(file);
      await answerOffers(b, ['accept']);
      await b.waitFor(() => b.downloads.length === 1, 'the file', 30_000);
      assert.equal(await blobSha(b.downloads[0]), sha(file.bytes));
      await a.waitForLog(/^Delivered: blocks\.bin$/, 10_000);
      const size = '3.0 MB';
      assert.match(a.el('txStats').textContent, new RegExp(`^${size} of ${size}`));
      assert.match(b.el('rxStats').textContent, new RegExp(`^${size} of ${size}`));
    });
  });
}

test('the file is read a block at a time, not a chunk at a time', async () => {
  await withPair({}, async ({ a, b }) => {
    const file = fakeFile('count.bin', 64 * 16_000 * 2 + 10);
    const reads = [];
    const counted = { ...file, slice: (s, e) => { reads.push([s, e]); return file.slice(s, e); } };
    a.chooseFile(counted);
    await answerOffers(b, ['accept']);
    await b.waitFor(() => b.downloads.length === 1, 'the file', 20_000);
    assert.deepEqual(reads, [[0, 1_024_000], [1_024_000, 2_048_000], [2_048_000, 2_048_010]]);
  });
});

test('a file that shrinks or cannot be read while sending aborts with "disk"', async () => {
  for (const [what, mutate, re] of [
    ['shrinks', (f) => ({ ...f, slice: (s, e) => (s > 0 ? f.slice(s, e - 1) : f.slice(s, e)) }), /changed while it was being sent/],
    ['unreadable', (f) => ({ ...f, slice: (s, e) => (s > 0 ? { arrayBuffer: async () => { throw new Error('gone'); } } : f.slice(s, e)) }), /reading flaky\.bin failed/],
  ]) {
    await withPair({}, async ({ a, b }) => {
      const file = mutate(fakeFile('flaky.bin', 64 * 16_000 + 5000));
      a.chooseFile(file);
      await answerOffers(b, ['accept']);
      await a.waitForLog(re);
      await b.waitForLog(/aborted|disk/i);
      assert.equal(b.downloads.length, 0, what);
    });
  }
});

test('random sizes around the block and chunk edges all arrive intact', async () => {
  await withPair({ relay: true }, async ({ a, b }) => {
    const sizes = [0, 1, 15_999, 16_000, 16_001, 1_023_999, 1_024_000, 1_024_001];
    for (let i = 0; i < sizes.length; i++) {
      const file = fakeFile(`edge${i}.bin`, sizes[i]);
      a.chooseFile(file);
      await answerOffers(b, ['accept']);
      await b.waitFor(() => b.downloads.length === i + 1, `file ${i}`, 20_000);
      assert.equal(await blobSha(b.downloads[i]), sha(file.bytes), String(sizes[i]));
      await a.waitForLabel(/^DROP FILE/);
    }
  });
});
