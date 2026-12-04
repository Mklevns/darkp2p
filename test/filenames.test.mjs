// FileNames in public/index.html: names and types chosen by the peer are
// cleaned before they are shown or used to save a file. The cases are the
// Android client's (android/service/src/test/.../FilesTest.kt), so both
// clients clean a name the same way.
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
const { FileNames, RxStateMachine } = new Function(`${block[1]}\nreturn { FileNames, RxStateMachine };`)();

const utf8 = (s) => Buffer.byteLength(s, 'utf8');

test('hostile file names become harmless ones (the Android cases)', () => {
  const cases = [
    ['report.pdf', 'report.pdf'],
    ['ünïcødé – 文件.bin', 'ünïcødé – 文件.bin'],
    ['../../etc/passwd', '_.._etc_passwd'],
    ['..\\..\\windows\\system32', '_.._windows_system32'],
    ['.hidden', 'hidden'],
    ['...', FileNames.FALLBACK],
    ['', FileNames.FALLBACK],
    ['   ', FileNames.FALLBACK],
    ['a\u0000b\u0007c\nd\t\te', 'abc d e'],
    ['line break nbsp', 'line break nbsp'],
    // A right-to-left override would display this as "invoice-exe.pdf".
    ['invoice-‮fdp.exe', 'invoice-fdp.exe'],
    ['a​b⁦c﻿d', 'abcd'],
    ['con:1*?"<>|', 'con_1______'],
    ['name. ', 'name'],
    ['\uD800broken', 'broken'],
  ];
  for (const [input, expected] of cases) assert.equal(FileNames.safe(input), expected, JSON.stringify(input));
  assert.equal(FileNames.safe(undefined), FileNames.FALLBACK);
  assert.equal(FileNames.safe(null), FileNames.FALLBACK);
});

test('long names are cut to 200 UTF-8 bytes, keeping the extension and whole characters', () => {
  const long = FileNames.safe('文'.repeat(300) + '.tar.gz');
  assert.ok(utf8(long) <= 200 && long.endsWith('.gz') && long.startsWith('文'), long);
  // 3-byte characters: as many as fit beside ".gz" (3 bytes), none split.
  assert.equal(long, '文'.repeat(65) + '.gz');
  assert.equal(FileNames.safe('x'.repeat(500)).length, 200);
  // Emoji are 4 bytes and 2 UTF-16 units; a cut never leaves half of one.
  const emoji = FileNames.safe('😀'.repeat(100) + '.txt');
  assert.equal(emoji, '😀'.repeat(49) + '.txt');
  // An "extension" longer than 15 characters is not one: the name is cut plainly.
  const noExt = FileNames.safe('a'.repeat(300) + '.' + 'b'.repeat(20));
  assert.equal(noExt, 'a'.repeat(200));
});

test('whatever goes in, the result is never empty, never a path, never hidden', () => {
  // A small seeded generator, so a failure can be replayed.
  let seed = 5;
  const next = (n) => {
    seed = (seed * 1103515245 + 12345) & 0x7fffffff;
    return seed % n;
  };
  const alphabet = Array.from('./\\ ‮\u0000a文😀.\t:');
  for (let i = 0; i < 20_000; i += 1) {
    let name = '';
    const len = next(40);
    for (let k = 0; k < len; k += 1) name += alphabet[next(alphabet.length)];
    const safe = FileNames.safe(name);
    assert.ok(
      safe.length > 0 && !safe.startsWith('.') && !safe.includes('/') && !safe.includes('\\') &&
        !/[\u0000-\u001F\u007F-\u009F‪-‮⁦-⁩]/.test(safe) && utf8(safe) <= 200,
      `${JSON.stringify(name)} -> ${JSON.stringify(safe)}`,
    );
  }
});

test('announced MIME types are kept only if they are plain', () => {
  assert.equal(FileNames.safeMime('application/pdf'), 'application/pdf');
  assert.equal(FileNames.safeMime('image/SVG+xml'), 'image/svg+xml');
  for (const bad of [null, undefined, '', 'text', 'text/html; charset=utf-8', 'a/b/c', 'text/ht ml', '*/*', 'x'.repeat(70) + '/y', 42]) {
    assert.equal(FileNames.safeMime(bad), 'application/octet-stream', String(bad));
  }
});

test('the extension shown on its own', () => {
  assert.equal(FileNames.extension('invoice.pdf.exe'), 'exe');
  assert.equal(FileNames.extension('archive.tar.gz'), 'gz');
  assert.equal(FileNames.extension('README'), '');
  assert.equal(FileNames.extension('download.bin'), 'bin');
});

test('parseMeta, part of the wire contract, keeps its own normalization', () => {
  // The shared vectors pin this; the cleaning above happens after it.
  const meta = RxStateMachine.parseMeta({ type: 'meta', name: '../a‮b', size: 1, mime: 'x', chunks: 1 });
  assert.equal(meta.name, '.._a‮b');
  assert.equal(meta.mime, 'x');
});

test('a hostile name from the peer is shown and saved cleaned, with its extension on its own', async () => {
  const srv = await startServer();
  const rtc = createFakeRtcNet();
  const hash = roomHash();
  const pages = [];
  try {
    const a = loadPage({ port: srv.port, hash, rtc });
    pages.push(a);
    await a.waitForLog(/^Connected to signaling broker/);
    const b = loadPage({ port: srv.port, hash, rtc });
    pages.push(b);
    await Promise.all([a.waitForLabel(/^DROP FILE/), b.waitForLabel(/^DROP FILE/)]);

    // Displayed by a naive viewer as "invoice-exe.pdf".
    const file = { ...fakeFile('../invoice-‮fdp.exe', 1000), type: 'text/html; charset=utf-8' };
    a.chooseFile(file);
    await b.waitFor(() => b.offerButton('Accept'), 'the incoming offer');

    const texts = [];
    const walk = (el) => {
      if (el.textContent) texts.push(el.textContent);
      for (const c of el.children || []) walk(c);
    };
    for (const box of b.inserted) walk(box);
    const offer = texts.find((t) => t.startsWith('INCOMING FILE:'));
    assert.ok(offer, texts.join(' | '));
    assert.match(offer, /^INCOMING FILE: _invoice-fdp\.exe \(type \.EXE, /);
    assert.ok(!offer.includes('‮'));
    assert.ok(b.hasLog(/^Incoming offer: _invoice-fdp\.exe \(/));

    b.offerButton('Accept').onclick();
    await b.waitFor(() => b.downloads.length === 1, 'the saved file');
    assert.ok(b.hasLog(/^Verified & saved: _invoice-fdp\.exe$/), b.logTexts().join('\n'));
    // Not the announced text/html: a download is never handed a renderable type.
    assert.equal(b.downloads[0].type, 'application/octet-stream');
    assert.ok(!b.logTexts().some((t) => t.includes('‮')));
  } finally {
    for (const p of pages) p.close();
    await srv.stop();
  }
});
