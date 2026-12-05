// scripts/page-hash.mjs and scripts/backup-onion-keys.sh. The backup script
// runs against a stand-in `docker` on PATH that serves a key directory from a
// temporary folder, so no container runtime is needed.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { createHash, generateKeyPairSync } from 'node:crypto';
import { chmodSync, existsSync, readdirSync, mkdtempSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { pageScriptHash } from '../scripts/page-hash.mjs';

const ROOT = fileURLToPath(new URL('..', import.meta.url));
const SCRIPT = join(ROOT, 'scripts', 'backup-onion-keys.sh');
// A v3 onion service as tor stores it: hostname = base32(key || checksum || 3).
function onionKeys() {
  const { publicKey } = generateKeyPairSync('ed25519');
  const key = publicKey.export({ format: 'der', type: 'spki' }).subarray(-32);
  const sum = createHash('sha3-256').update(Buffer.concat([Buffer.from('.onion checksum'), key, Buffer.from([3])])).digest().subarray(0, 2);
  const raw = Buffer.concat([key, sum, Buffer.from([3])]);
  const A = 'abcdefghijklmnopqrstuvwxyz234567';
  let bits = '';
  for (const b of raw) bits += b.toString(2).padStart(8, '0');
  const host = `${bits.match(/.{5}/g).map((c) => A[parseInt(c, 2)]).join('')}.onion`;
  const header = (kind) => Buffer.concat([Buffer.from(`== ed25519v1-${kind}: type0 ==`), Buffer.alloc(3)]);
  return {
    host,
    hostname: `${host}\n`,
    pub: Buffer.concat([header('public'), key]),
    sec: Buffer.concat([header('secret'), Buffer.alloc(64, 7)]),
  };
}
const KEYS = onionKeys();
const HOST = KEYS.host;
const haveTar = spawnSync('tar', ['--version']).status === 0;

test('page-hash prints the hash of the first plain inline script', () => {
  const out = execFileSync(process.execPath, [join(ROOT, 'scripts', 'page-hash.mjs')], { encoding: 'utf8' }).trim();
  assert.match(out, /^sha256-[A-Za-z0-9+/]{43}=$/);
  assert.equal(out, pageScriptHash(readFileSync(join(ROOT, 'public', 'index.html'), 'utf8')));
  // CRLF checkouts hash the same as LF ones, as the server serves them.
  assert.equal(pageScriptHash('<script>a\r\nb</script>'), pageScriptHash('<script>a\nb</script>'));
  assert.throws(() => pageScriptHash('<script src="x.js"></script>'), /no plain inline/);
});

function sandbox() {
  const dir = mkdtempSync(join(tmpdir(), 'darkp2p-onion-'));
  const keys = join(dir, 'keys');
  const bin = join(dir, 'bin');
  mkdirSync(keys);
  mkdirSync(bin);
  writeFileSync(join(keys, 'hostname'), KEYS.hostname);
  writeFileSync(join(keys, 'hs_ed25519_public_key'), KEYS.pub);
  writeFileSync(join(keys, 'hs_ed25519_secret_key'), KEYS.sec);
  // `compose run ... --entrypoint tar tor -C DIR -cf - FILES` streams the keys;
  // `compose run ... --entrypoint sh tor -c ...` receives the restore archive.
  writeFileSync(join(bin, 'docker'), `#!/bin/sh
echo "$*" >> "${dir}/calls"
case "$*" in
  *"--entrypoint tar"*) exec tar -C "${keys}" -cf - hostname hs_ed25519_public_key hs_ed25519_secret_key ;;
  *"--entrypoint sh"*) cat > "${dir}/restored.tar" ;;
  *" exec "*) cat "${keys}/hostname" ;;
esac
`);
  chmodSync(join(bin, 'docker'), 0o755);
  const run = (...args) => spawnSync('bash', [SCRIPT, ...args], {
    cwd: dir, encoding: 'utf8', env: { ...process.env, PATH: `${bin}:${process.env.PATH}`, TMPDIR: dir }, // own lock file per test
  });
  const calls = () => (existsSync(join(dir, 'calls')) ? readFileSync(join(dir, 'calls'), 'utf8') : '');
  return { dir, run, calls, done: () => rmSync(dir, { recursive: true, force: true }) };
}

test('backup writes a 0600 archive in the caller\'s directory and restore sends it back', { skip: !haveTar && 'no tar' }, () => {
  const s = sandbox();
  try {
    const b = s.run('backup', 'keys.tar');
    assert.equal(b.status, 0, b.stderr);
    assert.match(b.stdout, new RegExp(HOST));
    assert.equal(statSync(join(s.dir, 'keys.tar')).mode & 0o777, 0o600);
    assert.deepEqual(readdirSync(s.dir).filter((f) => f.startsWith('keys.tar.')), [], 'no temporary file left');
    assert.match(s.calls(), new RegExp(`--project-directory ${ROOT.replace(/\/$/, '')} `));

    assert.equal(s.run('backup', 'keys.tar').status, 1, 'never overwrites a backup');

    const r = s.run('restore', 'keys.tar');
    assert.equal(r.status, 0, r.stderr);
    assert.deepEqual(readFileSync(join(s.dir, 'restored.tar')), readFileSync(join(s.dir, 'keys.tar')));
    // Stop tor, write the keys as root, start tor: in that order.
    const calls = s.calls();
    const at = (re) => calls.search(re);
    assert.ok(at(/ stop tor\n/) > 0);
    assert.ok(at(/--entrypoint sh tor/) > at(/ stop tor\n/));
    assert.ok(at(/ up -d tor\n/) > at(/--entrypoint sh tor/));
    assert.ok(at(/ exec -T tor cat /) > at(/ up -d tor\n/), 'then checks the hostname tor serves');
    assert.doesNotMatch(calls, /--user root/, 'no root: the service has no capabilities to use it');
  } finally {
    s.done();
  }
});

test('restore refuses an archive that is not exactly the three key files', { skip: !haveTar && 'no tar' }, () => {
  const s = sandbox();
  try {
    writeFileSync(join(s.dir, 'extra'), 'x');
    execFileSync('tar', ['-C', join(s.dir, 'keys'), '-cf', join(s.dir, 'short.tar'), 'hostname']);
    execFileSync('tar', ['-cf', join(s.dir, 'bad.tar'), '-C', s.dir, 'extra']);
    writeFileSync(join(s.dir, 'junk.tar'), 'not a tar');
    // Hostname and public key of two different services.
    const other = onionKeys();
    const mixed = join(s.dir, 'mixed');
    mkdirSync(mixed);
    writeFileSync(join(mixed, 'hostname'), other.hostname);
    writeFileSync(join(mixed, 'hs_ed25519_public_key'), KEYS.pub);
    writeFileSync(join(mixed, 'hs_ed25519_secret_key'), KEYS.sec);
    execFileSync('tar', ['-C', mixed, '-cf', join(s.dir, 'mixed.tar'), 'hostname', 'hs_ed25519_public_key', 'hs_ed25519_secret_key']);
    const r = s.run('restore', 'mixed.tar');
    assert.match(r.stderr, /different services/);
    for (const f of ['short.tar', 'bad.tar', 'junk.tar', 'missing.tar', 'mixed.tar']) {
      const r = s.run('restore', f);
      assert.equal(r.status, 1, f);
    }
    assert.equal(s.calls(), '', 'nothing reached docker');
  } finally {
    s.done();
  }
});
