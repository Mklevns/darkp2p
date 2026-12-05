// The fixed-window limiter of server.js (allowInWindows, allowClient), run on
// its own: the block between the darkp2p-limiter markers, with a fake clock.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const src = readFileSync(new URL('../server.js', import.meta.url), 'utf8');
const block = /\/\/ ==BEGIN darkp2p-limiter==[^\n]*\n([\s\S]*?)\/\/ ==END darkp2p-limiter==/.exec(src)[1];

function load() {
  const clock = { now: 1_000_000 };
  const fakeDate = { now: () => clock.now };
  const fns = new Function('Date', `${block}\nreturn { allowInWindows, allowClient };`)(fakeDate);
  return { clock, ...fns };
}

const clear = (key) => ({ key, isOnion: false });
const circuit = (key) => ({ key: `onion:${key}`, isOnion: true });

test('a full map refuses a new client instead of resetting a live window', () => {
  const { clock, allowClient } = load();
  const hits = new Map();
  const allow = (c) => allowClient(hits, c, 2, 5, 60_000, 3);
  assert.ok(allow(clear('a')));
  assert.ok(allow(clear('a')));
  assert.equal(allow(clear('a')), false, 'a is at its limit');
  assert.ok(allow(clear('b')));
  assert.ok(allow(clear('c')));
  assert.equal(allow(clear('d')), false, 'map full of live windows: d is refused');
  assert.equal(allow(clear('a')), false, 'and a was not evicted to make room');
  assert.equal(hits.size, 3);
  clock.now += 60_000;
  assert.ok(allow(clear('d')), 'once windows end, their buckets make room');
  assert.ok(allow(clear('a')), 'and a starts a new window');
});

test('the shared onion bucket is never evicted by a flood of circuits', () => {
  const { allowClient } = load();
  const hits = new Map();
  const allow = (c) => allowClient(hits, c, 10, 3, 60_000, 4);
  assert.ok(allow(circuit(1)));
  assert.ok(allow(circuit(2)));
  assert.ok(allow(circuit(3)));
  for (let i = 4; i < 50; i++) assert.equal(allow(circuit(i)), false, `circuit ${i}`);
  assert.equal(hits.get('onion').count, 3, 'the shared total is intact');
});

test('a request refused by one bucket is not charged to the other', () => {
  const { clock, allowClient } = load();
  const hits = new Map();
  const allow = (c) => allowClient(hits, c, 2, 3, 60_000, 100);
  // The shared onion total runs out first: circuit 1 is not charged for refusals.
  assert.ok(allow(circuit(1)));
  assert.ok(allow(circuit(2)));
  assert.ok(allow(circuit(3)));
  for (let i = 0; i < 5; i++) assert.equal(allow(circuit(1)), false);
  assert.equal(hits.get('onion:1').count, 1);
  // A circuit at its own limit does not use up the shared total.
  clock.now += 60_000;
  assert.ok(allow(circuit(1)));
  assert.ok(allow(circuit(1)));
  for (let i = 0; i < 5; i++) assert.equal(allow(circuit(1)), false);
  assert.equal(hits.get('onion').count, 2);
  assert.ok(allow(circuit(2)), 'other circuits still get the rest of the shared total');
});

test('clearnet clients and the shared onion client have one bucket each', () => {
  const { allowClient } = load();
  const hits = new Map();
  assert.ok(allowClient(hits, clear('1.2.3.4'), 1, 9, 60_000, 10));
  assert.equal(allowClient(hits, clear('1.2.3.4'), 1, 9, 60_000, 10), false);
  assert.ok(allowClient(hits, { key: 'onion', isOnion: true }, 1, 2, 60_000, 10));
  assert.ok(allowClient(hits, { key: 'onion', isOnion: true }, 1, 2, 60_000, 10), 'the shared bucket uses the onion limit');
  assert.deepEqual([...hits.keys()].sort(), ['1.2.3.4', 'onion']);
});
