// A signaling client for server tests: a WebSocket with a queue of the JSON
// messages it got, so nothing sent before a waiter attaches is lost.
import { randomBytes } from 'node:crypto';
import WebSocket from 'ws';

export async function wsClient(port, { origin = 'https://test.local', headers } = {}) {
  const ws = new WebSocket(`ws://127.0.0.1:${port}/`, { origin, headers });
  const msgs = [];
  const waiters = [];
  const received = { bytes: 0 };
  ws.on('message', (data, isBinary) => {
    if (isBinary) {
      received.bytes += data.length;
      return;
    }
    const msg = JSON.parse(data.toString());
    msgs.push(msg);
    for (const w of [...waiters]) {
      if (w.pred(msg)) {
        waiters.splice(waiters.indexOf(w), 1);
        w.resolve(msg);
      }
    }
  });
  ws.closed = new Promise((resolve) => ws.on('close', (code, reason) => resolve({ code, reason: reason.toString() })));
  await new Promise((resolve, reject) => {
    ws.once('open', resolve);
    ws.once('error', reject);
  });
  return {
    ws,
    msgs,
    received,
    send: (obj) => ws.send(JSON.stringify(obj)),
    sendBinary: (bytes) => new Promise((resolve, reject) => ws.send(bytes, { binary: true }, (err) => (err ? reject(err) : resolve()))),
    close: () => ws.close(),
    waitFor(pred, timeoutMs = 3000) {
      const found = msgs.find(pred);
      if (found) return Promise.resolve(found);
      return new Promise((resolve, reject) => {
        const w = { pred, resolve: (m) => { clearTimeout(t); resolve(m); } };
        const t = setTimeout(() => {
          waiters.splice(waiters.indexOf(w), 1);
          reject(new Error(`timed out waiting for a message; got ${JSON.stringify(msgs.map((m) => m.type))}`));
        }, timeoutMs);
        waiters.push(w);
      });
    },
  };
}

// Two clients in a fresh room, both past 'ready'. [headersB] gives b its own
// headers (another address with X-Forwarded-For); by default it shares a's.
export async function wsPair(port, { token, room = randomBytes(16).toString('hex'), headers, headersB = headers } = {}) {
  const a = await wsClient(port, { headers });
  const b = await wsClient(port, { headers: headersB });
  a.send({ type: 'join', room, token });
  b.send({ type: 'join', room, token });
  const [ra, rb] = await Promise.all([a.waitFor((m) => m.type === 'ready'), b.waitFor((m) => m.type === 'ready')]);
  return { a, b, ra, rb, room, close() { a.close(); b.close(); } };
}
