// The share link shown on the page: built from the room ID and key, kept out
// of the address bar and history, and kept in the tab's sessionStorage for a
// reload. Also the Copy, Clear clipboard and Share buttons.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { startServer } from './helpers/server.mjs';
import { loadPage, roomHash } from './helpers/page.mjs';

const FRAGMENT_RE = /^[a-f0-9]{32}:[A-Za-z0-9_-]{43}$/;

async function withPage(opts, fn) {
  const srv = await startServer();
  const page = loadPage({ port: srv.port, ...opts });
  try {
    await fn(page, `http://127.0.0.1:${srv.port}`);
  } finally {
    page.close();
    await srv.stop();
  }
}

// What the join message carries is the room the page really uses.
async function joinedRoom(page) {
  await page.waitFor(() => page.sockets[0]?.sentText.some((m) => m.type === 'join'), 'the join message');
  return page.sockets[0].sentText.find((m) => m.type === 'join').room;
}

test('a fresh page shows the full #roomId:key link and keeps it out of the URL', async () => {
  await withPage({}, async (page, origin) => {
    const shown = page.el('shareUrl').value;
    assert.ok(shown.startsWith(`${origin}/#`), `share link lacks the room and key: ${shown}`);
    const fragment = shown.slice(`${origin}/#`.length);
    assert.match(fragment, FRAGMENT_RE);

    // Nothing is written to the address bar or history.
    assert.deepEqual(page.hashAssignments, []);
    assert.deepEqual(page.historyCalls, []);
    assert.equal(page.location.href, `${origin}/`);
    // The tab keeps the room for a reload.
    assert.equal(page.session.get('darkp2p_room'), fragment);
    assert.equal(await joinedRoom(page), fragment.split(':')[0]);
  });
});

test('opening a share link joins it and takes the key out of the address bar', async () => {
  const hash = roomHash();
  await withPage({ hash }, async (page, origin) => {
    assert.equal(page.el('shareUrl').value, `${origin}/${hash}`);
    assert.deepEqual(page.hashAssignments, []);
    assert.deepEqual(page.historyCalls, ['/']);
    assert.equal(page.location.hash, '');
    assert.equal(page.location.href, `${origin}/`);
    assert.equal(page.session.get('darkp2p_room'), hash.slice(1));
    assert.equal(await joinedRoom(page), hash.slice(1).split(':')[0]);
  });
});

test('a reload or a return to the page rejoins the tab\'s room; a new visit gets a fresh one', async () => {
  const hash = roomHash();
  const session = new Map();
  await withPage({ hash, session }, async () => {});

  for (const navigationType of ['reload', 'back_forward']) {
    await withPage({ session, navigationType }, async (page, origin) => {
      assert.equal(page.el('shareUrl').value, `${origin}/${hash}`, navigationType);
      assert.equal(await joinedRoom(page), hash.slice(1).split(':')[0]);
    });
  }

  // Typing the address again in the same tab is a new visit: a new room,
  // which then replaces the old one in the tab.
  await withPage({ session, navigationType: 'navigate' }, async (page, origin) => {
    const fragment = page.el('shareUrl').value.slice(`${origin}/#`.length);
    assert.match(fragment, FRAGMENT_RE);
    assert.notEqual(fragment, hash.slice(1));
    assert.equal(session.get('darkp2p_room'), fragment);
  });
});

test('a link wins over the tab\'s saved room, and a bad saved room is ignored', async () => {
  const first = roomHash();
  const second = roomHash();
  const session = new Map([['darkp2p_room', first.slice(1)]]);
  await withPage({ hash: second, session, navigationType: 'reload' }, async (page, origin) => {
    assert.equal(page.el('shareUrl').value, `${origin}/${second}`);
    assert.equal(session.get('darkp2p_room'), second.slice(1));
  });

  const junk = new Map([['darkp2p_room', 'not-a-room:short']]);
  await withPage({ session: junk, navigationType: 'reload' }, async (page, origin) => {
    assert.match(page.el('shareUrl').value.slice(`${origin}/#`.length), FRAGMENT_RE);
  });
});

test('a malformed fragment is replaced by a fresh room and removed from the URL', async () => {
  await withPage({ hash: '#not-a-room:short' }, async (page, origin) => {
    const shown = page.el('shareUrl').value;
    assert.match(shown.slice(`${origin}/#`.length), FRAGMENT_RE);
    assert.ok(!shown.includes('not-a-room'));
    assert.deepEqual(page.historyCalls, ['/']);
    assert.equal(page.location.hash, '');
  });
});

test('payment return: the query is removed, no key is put back, and the link has no payment ID', async () => {
  await withPage({ search: '?NP_id=4242424242' }, async (page, origin) => {
    const shown = page.el('shareUrl').value;
    assert.match(shown.slice(`${origin}/#`.length), FRAGMENT_RE);
    assert.ok(!shown.includes('NP_id') && !shown.includes('4242424242'), shown);
    assert.deepEqual(page.historyCalls, ['/']);
    assert.equal(page.location.href, `${origin}/`);
  });

  // The same on an existing share link, and for the older ?invoiceId= form:
  // first the fragment goes (the query stays), then the query.
  const hash = roomHash();
  await withPage({ hash, search: '?invoiceId=77' }, async (page, origin) => {
    assert.equal(page.el('shareUrl').value, `${origin}/${hash}`);
    assert.deepEqual(page.historyCalls, ['/?invoiceId=77', '/']);
    assert.equal(page.location.href, `${origin}/`);
  });
});

test('a page opened without a link or payment return does not rewrite the URL', async () => {
  await withPage({}, async (page) => {
    assert.deepEqual(page.historyCalls, []);
  });
});

test('Copy shows Clear clipboard, which empties the clipboard', async () => {
  const writes = [];
  const navigator = { clipboard: { writeText: async (t) => { writes.push(t); } } };
  await withPage({ navigator }, async (page) => {
    assert.equal(page.el('clearClipBtn').hidden, true);
    await page.el('copyBtn').onclick();
    assert.deepEqual(writes, [page.el('shareUrl').value]);
    assert.equal(page.el('clearClipBtn').hidden, false);
    assert.ok(page.hasLog(/Clear the clipboard once you have pasted it/));

    await page.el('clearClipBtn').onclick();
    assert.deepEqual(writes, [page.el('shareUrl').value, '']);
    assert.equal(page.el('clearClipBtn').hidden, true);
    assert.ok(page.hasLog(/^Clipboard cleared\.$/));
  });
});

test('Share appears only where the browser can share, and passes the link', async () => {
  await withPage({}, async (page) => {
    assert.equal(page.el('shareBtn').hidden, true);
  });

  const shared = [];
  const navigator = { share: async (data) => { shared.push(data); } };
  await withPage({ navigator }, async (page) => {
    assert.equal(page.el('shareBtn').hidden, false);
    await page.el('shareBtn').onclick();
    assert.deepEqual(shared, [{ url: page.el('shareUrl').value }]);
  });

  // Closing the share sheet is not an error; a failure is.
  const cancel = { share: async () => { throw Object.assign(new Error('x'), { name: 'AbortError' }); } };
  await withPage({ navigator: cancel }, async (page) => {
    await page.el('shareBtn').onclick();
    assert.ok(!page.hasLog(/Sharing failed/));
  });
  const fail = { share: async () => { throw Object.assign(new Error('x'), { name: 'NotAllowedError' }); } };
  await withPage({ navigator: fail }, async (page) => {
    await page.el('shareBtn').onclick();
    assert.ok(page.hasLog(/Sharing failed/));
  });
});

// The link needs only random bytes. Without Web Crypto or WebSocket the page
// cannot do anything else, and must say so rather than die without a word.
for (const [name, opts, api] of [
  ['crypto.subtle', { noSubtle: true }, /Web Crypto/],
  ['WebSocket', { noWebSocket: true }, /WebSocket/],
]) {
  test(`without ${name} the link is still shown and the page says why it cannot run`, async () => {
    await withPage(opts, async (page, origin) => {
      assert.match(page.el('shareUrl').value.slice(`${origin}/#`.length), FRAGMENT_RE);
      assert.equal(page.countLog(api), 1);
      assert.equal(page.label, 'THIS BROWSER CANNOT RUN DARKP2P');
      assert.equal(page.dropEnabled, false);
      assert.equal(page.sockets.length, 0);
      // Time for a stray rejection to surface: node:test would fail on one.
      await new Promise((r) => setTimeout(r, 50));
    });
  });
}

test('an uncaught error or rejection is reported in the log, once', async () => {
  await withPage({}, async (page) => {
    page.windowListeners.get('unhandledrejection')({ reason: new Error('boom') });
    page.windowListeners.get('error')({ message: 'again' });
    assert.equal(page.countLog(/Something went wrong in the page/), 1);
    assert.ok(page.hasLog(/\(boom\)/));
  });
});
