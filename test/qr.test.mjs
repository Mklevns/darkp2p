// Phase 4.D of docs/improvements/PLAN.md: the share link as a QR code. The
// encoder is the page's own; test/vectors/v3.json ("qr") holds its output,
// which the Android :protocol tests decode with ZXing.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { startServer } from './helpers/server.mjs';
import { loadPage, roomHash } from './helpers/page.mjs';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const html = readFileSync(join(ROOT, 'public', 'index.html'), 'utf8').replace(/\r\n?/g, '\n');
const block = /\/\/ ==BEGIN darkp2p-framing==\n([\s\S]*?)\/\/ ==END darkp2p-framing==/.exec(html);
const { encodeQr } = new Function(`${block[1]}\nreturn { encodeQr };`)();

// Most bytes each version holds at level M in byte mode.
const CAPACITY = [0, 14, 26, 42, 62, 84, 106, 122, 152, 180, 213, 251, 287, 331, 362, 412];

// The 15 format bits around the top-left finder: level and mask.
function readFormat(m) {
  const at = (x, y) => (m[y][x] ? 1 : 0);
  const bits = [];
  for (let i = 0; i <= 5; i++) bits.push(at(8, i));
  bits.push(at(8, 7), at(8, 8), at(7, 8));
  for (let i = 9; i < 15; i++) bits.push(at(14 - i, 8));
  let v = 0;
  bits.forEach((b, i) => { v |= b << i; });
  v ^= 0x5412;
  return { level: v >>> 13, mask: (v >>> 10) & 7 };
}

test('the smallest version that fits is used, up to 412 bytes', () => {
  for (let ver = 1; ver <= 15; ver++) {
    assert.equal(encodeQr('x'.repeat(CAPACITY[ver])).version, ver, `${CAPACITY[ver]} bytes`);
    if (ver < 15) assert.equal(encodeQr('x'.repeat(CAPACITY[ver] + 1)).version, ver + 1);
  }
  assert.throws(() => encodeQr('x'.repeat(413)), /Too long/);
  // UTF-8 counts in bytes: 5 characters of 3 bytes are 15 bytes, past version 1.
  assert.equal(encodeQr('✓✓✓✓✓').version, 2);
});

test('finders, timing and format bits are where a scanner looks for them', () => {
  for (const text of ['', 'https://darkp2p.com/#0123456789abcdef0123456789abcdef:' + 'Q'.repeat(43), 'y'.repeat(400)]) {
    const q = encodeQr(text);
    assert.equal(q.size, q.version * 4 + 17);
    assert.equal(q.modules.length, q.size);
    const finder = (ox, oy) => {
      for (let dy = 0; dy < 7; dy++) {
        for (let dx = 0; dx < 7; dx++) {
          const d = Math.max(Math.abs(dx - 3), Math.abs(dy - 3));
          assert.equal(q.modules[oy + dy][ox + dx], d !== 2, `finder at ${ox},${oy}`);
        }
      }
    };
    finder(0, 0);
    finder(q.size - 7, 0);
    finder(0, q.size - 7);
    for (let i = 8; i < q.size - 8; i++) {
      assert.equal(q.modules[6][i], i % 2 === 0);
      assert.equal(q.modules[i][6], i % 2 === 0);
    }
    assert.equal(q.modules[q.size - 8][8], true, 'the dark module');
    assert.deepEqual(readFormat(q.modules), { level: 0, mask: q.mask }, 'level M, and the mask used');
  }
});

test('the vectors are the encoder\'s output, and cover the version edges', () => {
  const vectors = JSON.parse(readFileSync(join(ROOT, 'test', 'vectors', 'v3.json'), 'utf8')).qr;
  assert.ok(vectors.length >= 10);
  for (const v of vectors) {
    const q = encodeQr(v.text);
    assert.equal(q.version, v.version, v.name);
    assert.equal(q.mask, v.mask, v.name);
    assert.deepEqual(q.modules.map((r) => r.map((m) => (m ? '1' : '0')).join('')), v.rows, v.name);
  }
  const versions = new Set(vectors.map((v) => v.version));
  assert.ok(versions.has(1) && versions.has(7) && versions.has(10) && versions.has(15));
});

test('the QR button draws the share link on a canvas, and hides it again', async () => {
  const srv = await startServer();
  const page = loadPage({ port: srv.port, hash: roomHash() });
  try {
    await page.waitForLog(/^Connected to signaling broker/);
    const box = page.el('qrBox');
    const btn = page.el('qrBtn');
    box.hidden = true; // as in the markup
    btn.onclick();
    assert.equal(box.hidden, false);
    assert.equal(btn.getAttribute('aria-expanded'), 'true');

    const link = page.el('shareUrl').value;
    assert.match(link, /#[0-9a-f]{32}:/);
    const q = encodeQr(link);
    const canvas = page.el('qrCanvas');
    const scale = 5;
    const side = (q.size + 8) * scale;
    assert.equal(canvas.width, side);
    assert.equal(canvas.height, side);
    // A white square with the 4-module quiet zone, then one black square per dark module.
    const [bg, ...dots] = canvas.painted;
    assert.deepEqual(bg, { x: 0, y: 0, w: side, h: side, color: '#ffffff' });
    const expected = [];
    q.modules.forEach((row, y) => row.forEach((dark, x) => {
      if (dark) expected.push({ x: (x + 4) * scale, y: (y + 4) * scale, w: scale, h: scale, color: '#000000' });
    }));
    assert.deepEqual(dots, expected);

    btn.onclick();
    assert.equal(box.hidden, true);
    assert.equal(btn.getAttribute('aria-expanded'), 'false');
    // The link (the room key) is never logged.
    assert.ok(!page.events.some((e) => e.type === 'log' && e.text.includes(link.split('#')[1])));
  } finally {
    page.close();
    await srv.stop();
  }
});
