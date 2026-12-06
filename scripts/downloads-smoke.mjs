#!/usr/bin/env node
// Gate for the desktop downloads (docs/improvements/PLAN.md, Phase D6): runs
// the Caddyfile in the pinned Caddy image in front of the server and checks
// /downloads/ through the public listener and through the onion listener.
//
//   node scripts/downloads-smoke.mjs [<server image>]     (default darkp2p:ci)
//
// Needs docker, minisign, bash and sha256sum. It makes a release with
// throwaway keys, publishes it with scripts/publish-desktop.sh into a
// temporary directory, and removes its containers and files afterwards.
import { spawnSync, spawn, execFile } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync, rmSync, chmodSync } from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import net from 'node:net';
import { tmpdir } from 'node:os';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const SERVER_IMAGE = process.argv[2] || 'darkp2p:ci';
const ONION = `${'b'.repeat(56)}.onion`;
const OLD = '1.0.0';
const NEW = '1.0.1';
const BIG = 15 * 1024 * 1024;
const PARALLEL = 50;
const TLS_PORT = 18443;
const ONION_PORT = 18081;
const tag = `dlsmoke-${process.pid}`;

function run(cmd, args, opts = {}) {
  const r = spawnSync(cmd, args, { encoding: 'utf8', maxBuffer: 64 << 20, ...opts });
  if (r.status !== 0 && !opts.allowFail) {
    throw new Error(`${cmd} ${args.join(' ')} failed (${r.status}):\n${r.stdout}\n${r.stderr}`);
  }
  return r;
}
const docker = (...args) => run('docker', args);

const caddyImage = /^\s*image:\s*(caddy:\S+)$/m.exec(readFileSync(join(ROOT, 'docker-compose.yml'), 'utf8'))?.[1];
assert.ok(caddyImage, 'no pinned caddy image in docker-compose.yml');

const work = mkdtempSync(join(tmpdir(), 'darkp2p-dlsmoke-'));
const keys = join(work, 'keys');
const downloads = join(work, 'downloads');
mkdirSync(keys);

function cleanup() {
  spawnSync('docker', ['rm', '-f', `${tag}-caddy`, `${tag}-node`], { stdio: 'ignore' });
  spawnSync('docker', ['network', 'rm', tag], { stdio: 'ignore' });
  rmSync(work, { recursive: true, force: true });
}
process.on('exit', cleanup);
for (const sig of ['SIGINT', 'SIGTERM']) process.on(sig, () => process.exit(1));

// --- A release, signed with throwaway keys ---------------------------------
const names = run('bash', ['-c', '. desktop/packaging/names.sh && installer_names "$1"', '_', 'VERSION'], { cwd: ROOT })
  .stdout.trim().split('\n');
assert.equal(names.length, 5);
run('minisign', ['-G', '-W', '-p', join(keys, 'release.pub'), '-s', join(work, 'release.key')]);
run('minisign', ['-G', '-W', '-p', join(keys, 'updater.pub'), '-s', join(work, 'updater.key')]);

function makeRelease(version) {
  const dir = join(work, `release-${version}`);
  mkdirSync(dir);
  const files = names.map((n) => n.replace('VERSION', version));
  const entry = {};
  for (const f of files) {
    // The AppImage is the large one, for the range and memory checks.
    writeFileSync(join(dir, f), randomBytes(f.endsWith('.AppImage') ? BIG : 64 * 1024));
    run('minisign', ['-S', '-s', join(work, 'updater.key'), '-m', join(dir, f), '-x', join(work, 'sig'),
      '-t', `timestamp:1\tfile:${f}\tversion:${version}`]);
    const sig = readFileSync(join(work, 'sig')).toString('base64');
    writeFileSync(join(dir, `${f}.sig`), `${sig}\n`);
    entry[f] = { signature: sig, url: `https://darkp2p.com/downloads/v${version}/${f}` };
  }
  const [nsis, msi, appimage, deb, rpm] = files;
  writeFileSync(join(dir, 'latest.json'), `${JSON.stringify({
    version,
    notes: 'smoke',
    pub_date: '2026-01-01T00:00:00Z',
    platforms: {
      'linux-x86_64': entry[appimage], 'linux-x86_64-appimage': entry[appimage],
      'linux-x86_64-deb': entry[deb], 'linux-x86_64-rpm': entry[rpm],
      'windows-x86_64': entry[nsis], 'windows-x86_64-msi': entry[msi], 'windows-x86_64-nsis': entry[nsis],
    },
  }, null, 2)}\n`);
  writeFileSync(join(dir, `darkp2p-${version}-PKGBUILD`), 'pkgname=darkp2p-bin\n');
  run('bash', ['-c', "find . -maxdepth 1 -type f ! -name SHA256SUMS.txt -printf '%f\\n' | LC_ALL=C sort | xargs -d '\\n' sha256sum > SHA256SUMS.txt"], { cwd: dir });
  run('minisign', ['-S', '-s', join(work, 'release.key'), '-m', join(dir, 'SHA256SUMS.txt')]);
  return { dir, files, appimage };
}

function publish(release, env = {}) {
  run(join(ROOT, 'scripts', 'publish-desktop.sh'), [release.dir, 'local', downloads],
    { env: { ...process.env, PUBLISH_KEYS_DIR: keys, ...env } });
}

const older = makeRelease(OLD);
const newer = makeRelease(NEW);
publish(older);
publish(newer, { ONION_HOST: ONION });
// What a crashed publish leaves behind must never be served.
mkdirSync(join(downloads, '.incoming-v9.9.9'));
writeFileSync(join(downloads, '.incoming-v9.9.9', 'partial.exe'), 'partial');
run('chmod', ['-R', 'a+rX', downloads]);
chmodSync(work, 0o755);

// --- caddy validate ----------------------------------------------------------
for (const upstream of ['', 'https://example.test/releases/download']) {
  docker('run', '--rm', '-e', 'DOMAIN=localhost', '-e', `DOWNLOADS_UPSTREAM=${upstream}`,
    '-v', `${join(ROOT, 'Caddyfile')}:/etc/caddy/Caddyfile:ro`, caddyImage,
    'caddy', 'validate', '--adapter', 'caddyfile', '--config', '/etc/caddy/Caddyfile');
}
console.log('downloads-smoke: caddy validate OK (with and without DOWNLOADS_UPSTREAM)');

// --- The stack ---------------------------------------------------------------
docker('network', 'create', tag);
docker('run', '-d', '--name', `${tag}-node`, '--network', tag, '--network-alias', 'darkp2p',
  '-e', 'PORT=3000', '-e', 'ONION_PORT=3001', '-e', 'ONION_PROXY_PROTOCOL=1', '-e', `ONION_HOST=${ONION}`,
  '-e', 'DOMAIN=localhost', '-e', 'MAX_CONNS_PER_IP=3', SERVER_IMAGE);

// The running Caddy logs at debug level, so a dropped connection says why
// when the logs are printed on a failure. Validation above uses the file as is.
const debugCaddyfile = join(work, 'Caddyfile');
writeFileSync(debugCaddyfile, readFileSync(join(ROOT, 'Caddyfile'), 'utf8').replace(/^\{\n/, '{\n    debug\n'));
assert.ok(readFileSync(debugCaddyfile, 'utf8').startsWith('{\n    debug\n'), 'Caddyfile starts with its global options');

function startCaddy(upstream) {
  spawnSync('docker', ['rm', '-f', `${tag}-caddy`], { stdio: 'ignore' });
  docker('run', '-d', '--name', `${tag}-caddy`, '--network', tag,
    '-e', 'DOMAIN=localhost', '-e', `DOWNLOADS_UPSTREAM=${upstream}`,
    '-p', `127.0.0.1:${TLS_PORT}:443`, '-p', `127.0.0.1:${ONION_PORT}:8081`,
    '-v', `${debugCaddyfile}:/etc/caddy/Caddyfile:ro`,
    '-v', `${downloads}:/srv/downloads:ro`, caddyImage);
}

// The PROXY line tor writes for a circuit, then the connection as usual.
function circuitSocket(circuit) {
  const socket = net.connect(ONION_PORT, '127.0.0.1');
  if (circuit) socket.write(`PROXY TCP6 ${circuit} ::1 65535 80\r\n`);
  return socket;
}

// GET through the public listener (TLS, Caddy's local CA) or, with
// `circuit` given (a string, or '' for no PROXY line), the onion listener.
function get(path, { circuit, headers = {} } = {}) {
  return new Promise((resolve, reject) => {
    const onion = circuit !== undefined;
    const req = (onion ? http : https).request({
      host: '127.0.0.1',
      port: onion ? ONION_PORT : TLS_PORT,
      path,
      headers: { Host: onion ? ONION : 'localhost', ...headers },
      servername: 'localhost',
      ca: onion ? undefined : caddyRoot,
      // Node uses `createConnection` only when no agent is given: with
      // `agent: false` it makes a fresh agent and opens its own socket,
      // without the PROXY line. A new connection per request either way.
      agent: onion ? undefined : false,
      createConnection: onion ? () => circuitSocket(circuit) : undefined,
    }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks) }));
    });
    req.setTimeout(30_000, () => req.destroy(new Error(`timeout: ${path}`)));
    req.on('error', (err) => reject(new Error(`${onion ? 'onion' : 'public'} listener, ${path}: ${err.message}`, { cause: err })));
    req.end();
  });
}

// Caddy signs `localhost` with its own local authority; its root
// certificate is read from the container, so TLS is verified here too.
let caddyRoot;
function readCaddyRoot() {
  const r = run('docker', ['exec', `${tag}-caddy`, 'cat', '/data/caddy/pki/authorities/local/root.crt'], { allowFail: true });
  return r.status === 0 && r.stdout.includes('BEGIN CERTIFICATE') ? r.stdout : undefined;
}

async function waitUp() {
  caddyRoot = undefined;
  for (let i = 0; i < 60; i += 1) {
    try {
      caddyRoot ??= readCaddyRoot();
      if (!caddyRoot) throw new Error('no root certificate yet');
      const res = await get('/health');
      if (res.status === 200) return;
    } catch { /* not up yet */ }
    await new Promise((r) => setTimeout(r, 1000));
  }
  throw new Error(`the stack did not come up:\n${run('docker', ['logs', `${tag}-caddy`], { allowFail: true }).stderr}`);
}

const sha256 = (buf) => createHash('sha256').update(buf).digest('hex');
const CIRCUIT_A = 'fc00:dead:beef:4dad::1';
const CIRCUIT_B = 'fc00:dead:beef:4dad::2';
const CIRCUIT_C = 'fc00:dead:beef:4dad::3';
const CIRCUIT_D = 'fc00:dead:beef:4dad::4';
const bigFile = readFileSync(join(newer.dir, newer.appimage));
const bigPath = `/downloads/v${NEW}/${newer.appimage}`;

function verifySums(sums, minisig) {
  const dir = mkdtempSync(join(work, 'fetched-'));
  writeFileSync(join(dir, 'SHA256SUMS.txt'), sums);
  writeFileSync(join(dir, 'SHA256SUMS.txt.minisig'), minisig);
  run('minisign', ['-Vq', '-m', join(dir, 'SHA256SUMS.txt'), '-p', join(keys, 'release.pub')]);
}

async function checkListener(name, opts) {
  const manifest = await get('/downloads/latest.json', opts);
  assert.equal(manifest.status, 200, `${name}: latest.json`);
  assert.match(manifest.headers['content-type'], /^application\/json/);
  assert.equal(manifest.headers['cache-control'], 'no-cache');
  assert.equal(manifest.headers.server, undefined, `${name}: Server header`);
  const m = JSON.parse(manifest.body);
  assert.equal(m.version, NEW);
  const want = opts.circuit !== undefined ? `http://${ONION}/downloads/v${NEW}/` : `https://darkp2p.com/downloads/v${NEW}/`;
  for (const p of Object.values(m.platforms)) assert.ok(p.url.startsWith(want), `${name}: ${p.url}`);

  const file = await get(bigPath, opts);
  assert.equal(file.status, 200, `${name}: artifact`);
  assert.equal(file.headers['content-type'], 'application/octet-stream');
  assert.equal(file.headers['x-content-type-options'], 'nosniff');
  assert.equal(file.headers['content-length'], String(BIG));
  assert.equal(file.headers['accept-ranges'], 'bytes');
  assert.equal(file.headers['cache-control'], 'public, max-age=86400');
  assert.equal(sha256(file.body), sha256(bigFile), `${name}: artifact bytes`);

  // A resumed download: the second half, then a range past the end.
  const half = BIG / 2;
  const tail = await get(bigPath, { ...opts, headers: { Range: `bytes=${half}-` } });
  assert.equal(tail.status, 206, `${name}: range`);
  assert.equal(tail.headers['content-range'], `bytes ${half}-${BIG - 1}/${BIG}`);
  assert.ok(tail.body.equals(bigFile.subarray(half)), `${name}: range bytes`);
  assert.equal((await get(bigPath, { ...opts, headers: { Range: `bytes=${BIG}-` } })).status, 416);

  const sums = await get(`/downloads/v${NEW}/SHA256SUMS.txt`, opts);
  const minisig = await get(`/downloads/v${NEW}/SHA256SUMS.txt.minisig`, opts);
  assert.equal(sums.status, 200);
  assert.equal(minisig.status, 200);
  assert.match(minisig.headers['content-type'], /^text\/plain/);
  verifySums(sums.body, minisig.body);
  assert.ok(sums.body.toString().includes(`${sha256(bigFile)}  ${newer.appimage}`));

  const key = await get('/downloads/keys/release.pub', opts);
  assert.equal(key.status, 200);
  assert.ok(key.body.equals(readFileSync(join(keys, 'release.pub'))));

  const index = await get('/downloads/', opts);
  assert.equal(index.status, 200, `${name}: /downloads/`);
  assert.ok(index.body.toString().includes(`href="v${NEW}/${newer.appimage}"`));
  assert.match(index.headers['content-security-policy'], /default-src 'none'/);

  for (const path of [`/downloads/v${NEW}/`, '/downloads/keys/', '/downloads/.incoming-v9.9.9/partial.exe',
    '/downloads/.publish.lock', '/downloads/v9.9.9/x.exe']) {
    assert.equal((await get(path, opts)).status, 404, `${name}: ${path}`);
  }
  // The rest still reaches the server.
  const page = await get('/download', opts);
  assert.equal(page.status, 200, `${name}: /download`);
  assert.ok(page.body.toString().includes('Download the DarkP2P desktop app'));
  console.log(`downloads-smoke: ${name} OK (manifest, artifact, ranges, signature, index, hidden paths)`);
}

// Peak memory of the Caddy container while `PARALLEL` clients download the
// 15 MB file at once.
async function memoryUnderLoad() {
  let peak = 0;
  let sampling = true;
  // `docker stats` runs as a child process the loop waits on, so the
  // downloads keep flowing while it samples.
  const sample = async () => {
    while (sampling) {
      const out = await new Promise((resolve) => {
        execFile('docker', ['stats', '--no-stream', '--format', '{{.MemUsage}}', `${tag}-caddy`],
          { encoding: 'utf8', timeout: 30_000 }, (_err, stdout) => resolve(stdout || ''));
      });
      const m = /^([\d.]+)(KiB|MiB|GiB)/.exec(out.trim());
      if (m) peak = Math.max(peak, parseFloat(m[1]) * { KiB: 1 / 1024, MiB: 1, GiB: 1024 }[m[2]]);
      await new Promise((r) => setTimeout(r, 100));
    }
  };
  const sampler = sample();
  const digest = sha256(bigFile);
  for (let round = 0; round < 3; round += 1) {
    const results = await Promise.all(Array.from({ length: PARALLEL }, () => get(bigPath)));
    for (const r of results) assert.equal(sha256(r.body), digest);
  }
  sampling = false;
  await sampler;
  return peak;
}

// Opens a WebSocket-style upgrade on the onion listener and reports the status.
function upgrade(circuit) {
  return new Promise((resolve, reject) => {
    const socket = circuitSocket(circuit);
    let buf = '';
    socket.setTimeout(15_000, () => socket.destroy(new Error('upgrade timeout')));
    socket.on('error', reject);
    socket.on('data', (d) => {
      buf += d.toString('latin1');
      const m = /^HTTP\/1\.1 (\d{3})/.exec(buf);
      if (m && buf.includes('\r\n\r\n')) resolve({ status: Number(m[1]), socket });
    });
    socket.write(`GET / HTTP/1.1\r\nHost: ${ONION}\r\nOrigin: http://${ONION}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n`
      + `Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: ${randomBytes(16).toString('base64')}\r\n\r\n`);
  });
}

try {
  startCaddy('');
  await waitUp();
  await checkListener('public listener', {});
  await checkListener('onion listener', { circuit: CIRCUIT_A });

  // The onion listener refuses a connection with no PROXY line.
  await assert.rejects(get('/downloads/latest.json', { circuit: '' }), 'a connection without a PROXY line was served');

  // The circuit reaches the server: with MAX_CONNS_PER_IP=3, a fourth
  // connection of one circuit is refused while another circuit still gets in.
  const open = [];
  for (let i = 0; i < 3; i += 1) {
    const u = await upgrade(CIRCUIT_C);
    assert.equal(u.status, 101, `circuit A, connection ${i + 1}`);
    open.push(u.socket);
  }
  const fourth = await upgrade(CIRCUIT_C);
  assert.equal(fourth.status, 429, 'a fourth connection of one circuit');
  const other = await upgrade(CIRCUIT_D);
  assert.equal(other.status, 101, 'another circuit while the first is full');
  for (const s of [...open, fourth.socket, other.socket]) s.destroy();
  console.log('downloads-smoke: the PROXY line is required, and each circuit keeps its own limit through Caddy');

  const peak = await memoryUnderLoad();
  console.log(`downloads-smoke: Caddy peak memory during ${PARALLEL} parallel ${BIG >> 20} MB downloads (3 rounds): ${peak.toFixed(1)} MiB`);
  assert.ok(peak > 0 && peak < 256, `Caddy used ${peak} MiB`);

  // DOWNLOADS_UPSTREAM: installers are redirected on the public listener
  // only; the manifest, checksums and keys stay.
  startCaddy('https://example.test/releases/download');
  await waitUp();
  const redirected = await get(bigPath);
  assert.equal(redirected.status, 302);
  assert.equal(redirected.headers.location, `https://example.test/releases/download/desktop-v${NEW}/${newer.appimage}`);
  for (const path of ['/downloads/latest.json', `/downloads/v${NEW}/SHA256SUMS.txt`,
    `/downloads/v${NEW}/SHA256SUMS.txt.minisig`, `/downloads/v${NEW}/${newer.appimage}.sig`,
    `/downloads/v${NEW}/darkp2p-${NEW}-PKGBUILD`, '/downloads/keys/release.pub', '/downloads/']) {
    assert.equal((await get(path)).status, 200, `with DOWNLOADS_UPSTREAM: ${path}`);
  }
  const viaOnion = await get(bigPath, { circuit: CIRCUIT_B });
  assert.equal(viaOnion.status, 200, 'the onion listener must not redirect');
  assert.equal(sha256(viaOnion.body), sha256(bigFile));
  console.log('downloads-smoke: DOWNLOADS_UPSTREAM redirects installers on the public listener only');
  console.log('downloads-smoke: OK');
} catch (err) {
  // What the onion listener answers to a raw connection, to tell a refused
  // PROXY line from a failed request behind it.
  for (const [what, parts] of [
    ['PROXY line and request in one write', [`PROXY TCP6 ${CIRCUIT_A} ::1 65535 80\r\nGET /health HTTP/1.1\r\nHost: ${ONION}\r\nConnection: close\r\n\r\n`]],
    ['PROXY line, then the request', [`PROXY TCP6 ${CIRCUIT_A} ::1 65535 80\r\n`, `GET /health HTTP/1.1\r\nHost: ${ONION}\r\nConnection: close\r\n\r\n`]],
    ['TCP4 PROXY line and request', [`PROXY TCP4 192.0.2.1 192.0.2.2 65535 80\r\nGET /health HTTP/1.1\r\nHost: ${ONION}\r\nConnection: close\r\n\r\n`]],
    ['manifest, one write', [`PROXY TCP6 ${CIRCUIT_A} ::1 65535 80\r\nGET /downloads/latest.json HTTP/1.1\r\nHost: ${ONION}\r\nConnection: close\r\n\r\n`]],
    ['request for a file, one write', [`PROXY TCP6 ${CIRCUIT_A} ::1 65535 80\r\nGET /downloads/keys/release.pub HTTP/1.1\r\nHost: ${ONION}\r\nConnection: close\r\n\r\n`]],
  ]) {
    const answer = await new Promise((resolve) => {
      const socket = net.connect(ONION_PORT, '127.0.0.1');
      let got = '';
      socket.setTimeout(8000, () => socket.destroy());
      socket.on('data', (d) => { got += d.toString('latin1'); });
      socket.on('error', (e) => resolve(`error ${e.code}`));
      socket.on('close', () => resolve(got ? got.split('\r\n')[0] : 'closed with no answer'));
      socket.on('connect', async () => {
        for (const part of parts) {
          socket.write(part);
          await new Promise((r) => setTimeout(r, 300));
        }
      });
    });
    console.error(`probe (${what}): ${answer}`);
  }
  // The same requests through the client the checks use.
  for (const path of ['/health', '/downloads/latest.json']) {
    const r = await get(path, { circuit: CIRCUIT_A }).then((x) => `HTTP ${x.status}`, (e) => e.message);
    console.error(`client (${path}): ${r}`);
  }
  for (const c of ['caddy', 'node']) {
    const logs = run('docker', ['logs', '--tail', '120', `${tag}-${c}`], { allowFail: true });
    console.error(`--- ${c} ---\n${logs.stdout}${logs.stderr}`);
  }
  throw err;
}
