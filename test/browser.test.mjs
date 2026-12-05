// The page in a real headless Chromium: keyboard-only use (Phase 3.F).
// Playwright is not a dependency of this repository; without it these tests
// are skipped (CI installs it for them, Phase 6.C).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { randomBytes, createHash } from 'node:crypto';
import { startServer } from './helpers/server.mjs';

const require = createRequire(import.meta.url);
let skip = false;
try {
  require.resolve(process.env.DARKP2P_PLAYWRIGHT || 'playwright');
} catch {
  skip = 'Playwright is not installed';
}

const hash = () => `#${randomBytes(16).toString('hex')}:${randomBytes(32).toString('base64url')}`;

// Runs `body`; if it fails, the error also carries every page's label and log,
// so a failure that starts on the other side (a lost handshake message) shows it.
async function withPageLogs(pages, body) {
  try {
    await body();
  } catch (err) {
    const dumps = [];
    for (const [name, page] of Object.entries(pages)) {
      // Bounded: a page that stopped responding must not hide the original failure.
      let timer;
      const timeout = new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error('no answer in 5 s')), 5_000);
      });
      const state = await Promise.race([page.state(), timeout])
        .catch((e) => ({ label: `(unreadable: ${e.message})`, logs: [] }))
        .finally(() => clearTimeout(timer));
      dumps.push(`page ${name}: label ${state.label}\n    ${state.logs.join('\n    ')}`);
    }
    err.message = `${err.message}\n--- every page at the failure ---\n${dumps.join('\n')}`;
    throw err;
  }
}

test('a file is sent and accepted with the keyboard only', { skip, timeout: 90_000 }, async () => {
  const { loadChromiumPage, closeBrowser } = await import('./interop/chromium.mjs');
  const srv = await startServer();
  try {
    const room = hash();
    const a = await loadChromiumPage({ port: srv.port, hash: room });
    const b = await loadChromiumPage({ port: srv.port, hash: room });
    await withPageLogs({ a, b }, async () => {
      await a.waitForLabel(/^DROP FILE/, 20_000);
      await b.waitForLabel(/^DROP FILE/, 20_000);
      const bytes = randomBytes(200_000);
      await a.keyboardSend({ name: 'keys.bin', bytes, mime: 'application/octet-stream' });
      await b.keyboardAccept();
      const got = await b.download(0, 30_000);
      assert.equal(got.sha256, createHash('sha256').update(bytes).digest('hex'));
      assert.deepEqual([...(await a.state()).errors, ...(await b.state()).errors], []);
    });
    await a.close();
    await b.close();
  } finally {
    await closeBrowser();
    await srv.stop();
  }
});

test('the Pro dialog takes focus, keeps Tab inside, and gives focus back on Escape', { skip, timeout: 60_000 }, async () => {
  const { loadChromiumPage, closeBrowser } = await import('./interop/chromium.mjs');
  const srv = await startServer();
  try {
    const p = await loadChromiumPage({ port: srv.port, hash: hash() });
    await p.focus('#openProModalBtn');
    await p.press('Enter');
    assert.equal(await p.activeId(), 'closeProModalBtn');
    for (let i = 0; i < 12; i++) {
      await p.press(i % 3 ? 'Tab' : 'Shift+Tab');
      assert.ok(await p.isFocusInside('#proModal'), `focus left the dialog after key ${i}`);
    }
    await p.press('Escape');
    assert.equal(await p.activeId(), 'openProModalBtn');
    assert.equal(await p.isFocusInside('#proModal'), false);
    await p.close();
  } finally {
    await closeBrowser();
    await srv.stop();
  }
});
