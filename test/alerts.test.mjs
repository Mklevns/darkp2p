// Phase 4.E of docs/improvements/PLAN.md: alerts for a tab in the background
// (title count, opt-in notification without names or text) and a screen wake
// lock while a transfer runs.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { startServer } from './helpers/server.mjs';
import { loadPage, roomHash, fakeFile, createFakeRtcNet } from './helpers/page.mjs';

// window.Notification as a browser has it, with the permission the test sets.
function fakeNotification(permission = 'default', answer = 'granted') {
  const shown = [];
  class N {
    static permission = permission;
    static asked = 0;
    static async requestPermission() {
      N.asked += 1;
      N.permission = answer;
      return answer;
    }
    constructor(title, opts) {
      this.title = title;
      this.body = opts.body;
      this.closed = false;
      shown.push(this);
    }
    close() { this.closed = true; }
  }
  N.shown = shown;
  return N;
}

// navigator.wakeLock: records requests and releases.
function fakeWakeLock() {
  const log = [];
  let held = 0;
  return {
    log,
    get held() { return held; },
    wakeLock: {
      async request(type) {
        log.push(`request ${type}`);
        held += 1;
        return { release: async () => { held -= 1; log.push('release'); } };
      },
    },
  };
}

async function withPair(aOpts, bOpts, fn) {
  const srv = await startServer();
  const pages = [];
  try {
    const hash = roomHash();
    const rtc = createFakeRtcNet();
    const a = loadPage({ port: srv.port, hash, rtc, ...aOpts });
    pages.push(a);
    await a.waitForLog(/^Connected to signaling broker/);
    const b = loadPage({ port: srv.port, hash, rtc, ...bOpts });
    pages.push(b);
    await Promise.all([a.waitForLabel(/^DROP FILE/), b.waitForLabel(/^DROP FILE/)]);
    await fn({ a, b });
  } finally {
    for (const p of pages) p.close();
    await srv.stop();
  }
}

test('turning notifications on asks the browser once; a refusal unticks the box', async () => {
  for (const answer of ['granted', 'denied']) {
    const N = fakeNotification('default', answer);
    const srv = await startServer();
    const page = loadPage({ port: srv.port, hash: roomHash(), Notification: N });
    try {
      await page.waitForLog(/^Connected to signaling broker/);
      assert.equal(page.el('notifyRow').hidden, false);
      const toggle = page.el('notifyToggle');
      assert.equal(toggle.checked, false, 'off until the user turns it on');
      toggle.checked = true;
      await toggle.onchange();
      assert.equal(N.asked, 1);
      assert.equal(toggle.checked, answer === 'granted');
      assert.equal(page.localStore.get('darkp2p_notify'), answer === 'granted' ? '1' : undefined);
      assert.ok(page.hasLog(answer === 'granted' ? /^Notifications on/ : /does not allow notifications/));
      if (answer === 'granted') {
        toggle.checked = false;
        await toggle.onchange();
        assert.equal(page.localStore.has('darkp2p_notify'), false);
      }
    } finally {
      page.close();
      await srv.stop();
    }
  }
  // Without the API (or with it remembered but no longer granted) there is nothing to tick.
  const srv = await startServer();
  const plain = loadPage({ port: srv.port, hash: roomHash() });
  plain.el('notifyRow').hidden = true; // as in the markup
  const revoked = loadPage({ port: srv.port, hash: roomHash(), Notification: fakeNotification('denied'), storage: { darkp2p_notify: '1' } });
  try {
    await plain.waitForLog(/^Connected to signaling broker/);
    await revoked.waitForLog(/^Connected to signaling broker/);
    assert.equal(plain.el('notifyRow').hidden, true);
    assert.equal(revoked.el('notifyToggle').checked, false);
  } finally {
    plain.close();
    revoked.close();
    await srv.stop();
  }
});

test('an offer and a message in a background tab count in the title and notify, without names or text', async () => {
  const N = fakeNotification('granted');
  await withPair({}, { Notification: N, storage: { darkp2p_notify: '1' } }, async ({ a, b }) => {
    assert.equal(b.el('notifyToggle').checked, true, 'remembered, and still allowed');
    // In the foreground nothing changes.
    a.chooseFile(fakeFile('visible.bin', 10));
    await b.waitFor(() => b.offerButton('Accept'), 'the offer');
    assert.equal(b.document.title, 'DarkP2P');
    assert.equal(N.shown.length, 0);
    b.offerButton('Decline').onclick();
    await a.waitForLabel(/^DROP FILE/);

    b.setHidden(true);
    a.chooseFile(fakeFile('secret-plans.pdf', 10));
    await b.waitFor(() => b.offerButton('Accept'), 'the second offer');
    assert.equal(b.document.title, '(1) A file is being offered — DarkP2P');
    assert.equal(N.shown.length, 1);
    assert.equal(N.shown[0].body, 'A file is being offered');
    b.offerButton('Decline').onclick();
    await a.waitForLabel(/^DROP FILE/);

    a.el('chatInput').value = 'the password is hunter2';
    a.el('chatSendBtn').onclick();
    await b.waitFor(() => N.shown.length === 2, 'the message notification');
    assert.equal(b.document.title, '(2) New chat message — DarkP2P');
    for (const n of N.shown) assert.ok(!/secret|hunter2/.test(`${n.title} ${n.body}`));
    N.shown[1].onclick();
    assert.equal(N.shown[1].closed, true);
    assert.equal(b.windowFocused, 1);

    // Looking at the tab clears the count.
    b.setHidden(false);
    assert.equal(b.document.title, 'DarkP2P');
  });
});

test('the title still counts when notifications are off', async () => {
  const N = fakeNotification('granted');
  await withPair({}, { Notification: N }, async ({ a, b }) => {
    b.setHidden(true);
    a.chooseFile(fakeFile('x.bin', 10));
    await b.waitFor(() => b.offerButton('Accept'), 'the offer');
    assert.equal(b.document.title, '(1) A file is being offered — DarkP2P');
    assert.equal(N.shown.length, 0, 'not without the user turning it on');
  });
});

test('both sides hold a screen wake lock while a file moves, and let it go after', async () => {
  const wa = fakeWakeLock();
  const wb = fakeWakeLock();
  await withPair({ navigator: { wakeLock: wa.wakeLock } }, { navigator: { wakeLock: wb.wakeLock } }, async ({ a, b }) => {
    assert.deepEqual([wa.log, wb.log], [[], []], 'nothing while idle');
    a.chooseFile(fakeFile('big.bin', 16_000 * 40));
    await b.waitFor(() => b.offerButton('Accept'), 'the offer');
    assert.deepEqual(wb.log, [], 'not for an offer that is only waiting');
    b.offerButton('Accept').onclick();
    await b.waitFor(() => b.downloads.length === 1, 'the file', 20_000);
    await a.waitForLog(/^Delivered: big\.bin$/);
    await a.waitFor(() => wa.held === 0 && wb.held === 0, 'the locks released');
    assert.deepEqual(wa.log, ['request screen', 'release']);
    assert.deepEqual(wb.log, ['request screen', 'release']);

    // A declined offer takes the sender's lock and gives it back.
    a.chooseFile(fakeFile('no.bin', 10));
    await b.waitFor(() => b.offerButton('Accept'), 'the offer');
    b.offerButton('Decline').onclick();
    await a.waitForLabel(/^DROP FILE/);
    await a.waitFor(() => wa.held === 0, 'the lock released');
    assert.equal(wb.log.length, 2, 'the receiver never took one for it');
  });
});

test('a lock the browser dropped while hidden is taken again on return; a refusal is harmless', async () => {
  const w = fakeWakeLock();
  let refuse = true;
  const flaky = {
    async request(type) {
      if (refuse) { refuse = false; throw new Error('NotAllowedError'); }
      return w.wakeLock.request(type);
    },
  };
  await withPair({ navigator: { wakeLock: flaky } }, {}, async ({ a, b }) => {
    a.chooseFile(fakeFile('slow.bin', 16_000 * 4));
    await b.waitFor(() => b.offerButton('Accept'), 'the offer');
    assert.deepEqual(w.log, [], 'the first request was refused');
    // Hidden then visible again: the page asks once more.
    a.setHidden(true);
    a.setHidden(false);
    await a.waitFor(() => w.log.length === 1, 'a second request');
    b.offerButton('Accept').onclick();
    await a.waitForLog(/^Delivered: slow\.bin$/);
    await a.waitFor(() => w.held === 0, 'the lock released');
  });
});
