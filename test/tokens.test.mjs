// Phase 5.G of docs/improvements/PLAN.md: Pro tokens carry a version and a key
// ID ("v2.<key ID>.<expiry>.<signature>"), so the secret can be rotated.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHmac } from 'node:crypto';
import { startServer, mintTestToken, TEST_PRO_TOKEN_SECRET } from './helpers/server.mjs';
import { wsPair } from './helpers/ws.mjs';

const MB = 1024 * 1024;
const later = () => Math.floor(Date.now() / 1000) + 3600;

// The relay cap the server grants a room joined with this token.
async function capWith(srv, token) {
  const p = await wsPair(srv.port, { token });
  p.close();
  return p.ra.wsRelayCap === 500 * MB ? 'pro' : p.ra.wsRelayCap === 50 * MB ? 'free' : p.ra.wsRelayCap;
}

test('v2 tokens are accepted; the old format, other keys, tampering and expiry are not', async () => {
  const srv = await startServer();
  try {
    const good = mintTestToken(later());
    assert.match(good, /^v2\.[a-f0-9]{8}\.\d+\.[a-f0-9]{64}$/);
    assert.equal(await capWith(srv, good), 'pro');
    assert.equal(await capWith(srv, `  ${good.toUpperCase()}\n`), 'pro', 'case and spaces do not matter');

    const exp = String(later());
    const v1 = `${exp}.${createHmac('sha256', TEST_PRO_TOKEN_SECRET).update(exp).digest('hex')}`;
    const [, keyId, , sig] = good.split('.');
    for (const [what, token] of [
      ['the first format', v1],
      ['another secret', mintTestToken(later(), 'some-other-secret-0123456789abcdef')],
      ['a later expiry under the same signature', `v2.${keyId}.${Number(exp) + 99999}.${sig}`],
      ['a changed key ID', `v2.00000000.${good.split('.')[2]}.${sig}`],
      ['expired', mintTestToken(Math.floor(Date.now() / 1000) - 1)],
      ['v3', good.replace(/^v2/, 'v3')],
      ['too long', `${good}${'0'.repeat(64)}`],
    ]) {
      assert.equal(await capWith(srv, token), 'free', what);
    }
  } finally {
    await srv.stop();
  }
});

test('after a rotation, tokens of the previous secret run out while new ones use the new secret', async () => {
  const OLD = TEST_PRO_TOKEN_SECRET;
  const NEW = 'rotated-pro-token-secret-0123456789abcdef';
  const srv = await startServer({ PRO_TOKEN_SECRET: NEW, PRO_TOKEN_SECRET_PREVIOUS: OLD });
  const without = await startServer({ PRO_TOKEN_SECRET: NEW });
  try {
    assert.equal(await capWith(srv, mintTestToken(later(), OLD)), 'pro');
    assert.equal(await capWith(srv, mintTestToken(later(), NEW)), 'pro');
    // Once the previous secret is dropped, its tokens stop working.
    assert.equal(await capWith(without, mintTestToken(later(), OLD)), 'free');
  } finally {
    await srv.stop();
    await without.stop();
  }
});

test('a previous secret without a current one, or the same one twice, stops the server', async () => {
  for (const [env, re] of [
    [{ PRO_TOKEN_SECRET: '', NOWPAYMENTS_API_KEY: '', NOWPAYMENTS_IPN_SECRET: '', PRO_TOKEN_SECRET_PREVIOUS: 'x'.repeat(40) }, /PRO_TOKEN_SECRET_PREVIOUS is set but PRO_TOKEN_SECRET is not/],
    [{ PRO_TOKEN_SECRET_PREVIOUS: TEST_PRO_TOKEN_SECRET }, /must differ/],
  ]) {
    await assert.rejects(startServer(env), re);
  }
});
