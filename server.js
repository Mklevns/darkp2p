'use strict';

/*
 * DARKP2P signaling node
 *
 *  - Pairs two peers per room in RAM and forwards WebRTC signaling.
 *  - Relays end-to-end encrypted binary frames over the same WebSocket when
 *    WebRTC is unavailable (Tor Browser), with byte caps, a byte-rate limit
 *    and backpressure. The server never holds the AES key.
 *  - Mints stateless HMAC-signed Pro tokens from NOWPayments IPN callbacks.
 *
 * Nothing is written to disk and raw IP addresses are never stored or logged.
 */

const http = require('http');
const fs = require('fs');
const net = require('net');
const path = require('path');
const crypto = require('crypto');
const { WebSocketServer, WebSocket } = require('ws');

// ---------------------------------------------------------------------------
// Logging (never include IPs, room IDs, invoice IDs or tokens)
// ---------------------------------------------------------------------------

function logInfo(msg) {
  console.log(`[darkp2p] ${msg}`);
}

function logWarn(msg) {
  console.warn(`[darkp2p] WARN ${msg}`);
}

function logError(msg, err) {
  console.error(`[darkp2p] ERROR ${msg}${err ? `: ${err.stack || err}` : ''}`);
}

function fatal(msg) {
  logError(`${msg} — refusing to start`);
  process.exit(1);
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

function envStr(name) {
  return (process.env[name] || '').trim();
}

function envInt(name, fallback, min, max) {
  const raw = envStr(name);
  if (raw === '') return fallback;
  const n = Number(raw);
  if (!Number.isInteger(n) || n < min || n > max) {
    logWarn(`${name} must be an integer in [${min}, ${max}]; using ${fallback}`);
    return fallback;
  }
  return n;
}

const MB = 1024 * 1024;
const HOSTNAME_RE =
  /^(?=.{1,253}$)[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)*$/;
const ONION_V3_RE = /^[a-z2-7]{56}\.onion$/;
// Conservative address shapes, checked only to keep junk out of the page:
// Monero standard/subaddress (95) or integrated (106) base58; Bitcoin
// lowercase bech32/bech32m or legacy base58.
const XMR_ADDRESS_RE = /^[48][1-9A-HJ-NP-Za-km-z]{94}(?:[1-9A-HJ-NP-Za-km-z]{11})?$/;
const BTC_ADDRESS_RE = /^(?:bc1[02-9ac-hj-np-z]{8,87}|[13][1-9A-HJ-NP-Za-km-z]{25,34})$/;

const PORT = envInt('PORT', 3000, 1, 65535);
const DOMAIN = (envStr('DOMAIN') || 'darkp2p.com').toLowerCase();
const ONION_HOST = envStr('ONION_HOST').toLowerCase();
// Dedicated listener for Tor hidden-service traffic. Anything arriving on it
// is onion traffic, whatever its Host header says. 0 disables it.
const ONION_PORT = envInt('ONION_PORT', 0, 0, 65535);
// tor's "HiddenServiceExportCircuitID haproxy" prefixes every onion connection
// with a PROXY protocol v1 line that names its circuit. With this on, the
// onion listener requires that line and limits each circuit like a clearnet
// address (5.I in docs/improvements/PLAN.md).
const ONION_PROXY_PROTOCOL = ['1', 'true'].includes(envStr('ONION_PROXY_PROTOCOL').toLowerCase());
// Aggregate counters in Prometheus text format, on 127.0.0.1 only. 0 = off.
const METRICS_PORT = envInt('METRICS_PORT', 0, 0, 65535);
const TURN_HOST = envStr('TURN_HOST').toLowerCase();
const TURN_SECRET = envStr('TURN_SECRET');
const TURN_TTL = envInt('TURN_TTL', 3600, 60, 86400);
const STUN_URLS = envStr('STUN_URLS'); // optional, comma-separated stun: URLs
const PRO_TOKEN_SECRET = envStr('PRO_TOKEN_SECRET');
// The secret before the last rotation: tokens it signed stay valid until they
// expire. New tokens are always signed with PRO_TOKEN_SECRET.
const PRO_TOKEN_SECRET_PREVIOUS = envStr('PRO_TOKEN_SECRET_PREVIOUS');
const PRO_TOKEN_DAYS = envInt('PRO_TOKEN_DAYS', 30, 1, 3650);
// NOWPayments. Checkout and minting are enabled only with an API key, which
// then also requires the IPN secret.
const NOWPAYMENTS_API_KEY = envStr('NOWPAYMENTS_API_KEY');
const NOWPAYMENTS_IPN_SECRET = envStr('NOWPAYMENTS_IPN_SECRET');
const NOWPAYMENTS_API_URL = (envStr('NOWPAYMENTS_API_URL') || 'https://api.nowpayments.io').replace(/\/+$/, '');
const PRO_1D_PRICE_USD_RAW = envStr('PRO_1D_PRICE_USD') || '2';
const PRO_30D_PRICE_USD_RAW = envStr('PRO_30D_PRICE_USD') || '5';
// auto  = trust X-Forwarded-For only when the direct peer is loopback/private
//         (i.e. a local reverse proxy such as the bundled Caddy container)
// 1 / 0 = always / never trust it
const TRUST_PROXY = envStr('TRUST_PROXY').toLowerCase() || 'auto';
// Public payment details injected into index.html at boot (see pageConfig).
// All optional: the matching tip buttons are hidden when unset.
const TIP_XMR_ADDRESS = envStr('TIP_XMR_ADDRESS');
const TIP_BTC_ADDRESS = envStr('TIP_BTC_ADDRESS');

const MAX_TOTAL_CONNS = envInt('MAX_TOTAL_CONNS', 1000, 2, 100000);
const MAX_CONNS_PER_IP = envInt('MAX_CONNS_PER_IP', 6, 1, 10000);
const MAX_ONION_CONNS = envInt('MAX_ONION_CONNS', 100, 2, 10000);
const CONN_WINDOW_MS = 60_000;
const MAX_CONNS_PER_WINDOW = 20;
const MAX_ONION_CONNS_PER_WINDOW = 120;
const MSG_WINDOW_MS = 10_000;
const MAX_MSGS_PER_WINDOW = 120; // JSON control messages only
const MAX_CANDIDATES_PER_PEER = 200; // ICE candidates per socket, per peer pairing
// Forwarded signaling is small in practice: one offer or answer of a few KB
// per pairing, candidates of a few hundred bytes. These caps bound what one
// pairing can push into its peer's queue.
const MAX_SDP_BYTES = 32 * 1024; // one offer or answer
const MAX_SDP_PER_PEER = 20; // offers and answers per socket, per peer pairing
const MAX_CANDIDATE_BYTES = 2048; // candidate, sdpMid and usernameFragment together
// A receiver with this much queued is not reading: every JSON message to it is
// refused and it is terminated, so its queue cannot pin our RAM. Well above
// the relay's own pause threshold (RELAY_HIGH_WATER), which a working
// receiver stays near.
const SIGNAL_QUEUE_CAP = 2 * 1024 * 1024;
// A socket that has not sent a join by then is closed. Any join counts, even
// one refused as full or invalid: the page keeps its socket after "full".
const JOIN_TIMEOUT_MS = envInt('JOIN_TIMEOUT_MS', 15_000, 1000, 120_000);
const CLAIM_WINDOW_MS = 60_000;
const MAX_CLAIMS_PER_WINDOW = 30;
const MAX_ONION_CLAIMS_PER_WINDOW = 120;
const CHECKOUT_WINDOW_MS = 60_000;
const MAX_CHECKOUTS_PER_WINDOW = 10;
const MAX_ONION_CHECKOUTS_PER_WINDOW = 60; // all onion clients share one bucket
const MAX_CHECKOUT_CLIENTS = 10_000; // tracked client buckets; oldest evicted first
const MAX_CHECKOUT_BYTES = 4 * 1024;
const MAX_CLAIM_CLIENTS = 10_000; // tracked claim buckets; oldest evicted first
// NOWPayments posts every IPN from a few addresses, so this is far above any
// real sales volume; it bounds the HMAC-SHA512 work one client can cause.
const WEBHOOK_WINDOW_MS = 60_000;
const MAX_WEBHOOKS_PER_WINDOW = 120;
const MAX_ONION_WEBHOOKS_PER_WINDOW = 120; // all onion clients share one bucket
const MAX_WEBHOOK_CLIENTS = 10_000;
// Deepest JSON accepted in an IPN (NOWPayments sends 1 level): deeper input
// is refused before the recursive key sort and stringify could overflow.
const MAX_WEBHOOK_JSON_DEPTH = 32;
// Tracked connection buckets. Only idle ones (no open socket) are evicted,
// oldest first; buckets with open sockets are bounded by MAX_TOTAL_CONNS.
const MAX_TRACKED_CLIENTS = 20_000;
// Global budget for our own calls to the NOWPayments API, whoever asks: the
// per-client limits alone would let many addresses spend the merchant
// account's API quota. Claim lookups and checkouts have separate budgets so
// neither can starve the other. Lookups made for a signed IPN are exempt.
const NP_BUDGET_WINDOW_MS = 60_000;

const HEARTBEAT_MS = envInt('HEARTBEAT_MS', 30_000, 1000, 300_000);
// A sender paused this long because its receiver is not draining means the
// receiver has stopped reading: its queued data is pinned in our RAM.
const RELAY_STALL_MS = envInt('RELAY_STALL_MS', 60_000, 1000, 600_000);
const SWEEP_MS = envInt('SWEEP_MS', 5 * 60 * 1000, 1000, 3600_000); // also the stats interval
// On SIGTERM rooms are closed at random times over this long, so clients do
// not all reconnect in the same instant; whatever is left is cut off
// SHUTDOWN_HARD_MS later. Compose's stop_grace_period must cover both.
const DRAIN_MS = envInt('DRAIN_MS', 10_000, 0, 120_000);
const SHUTDOWN_HARD_MS = 5_000;
const PROXY_HEADER_TIMEOUT_MS = 5_000;
const PROXY_HEADER_MAX = 107; // the longest PROXY v1 line, CRLF included
// How long a minted token stays claimable by invoice ID.
const CLAIM_TTL_MS = envInt('CLAIM_TTL_HOURS', 48, 1, 168) * 3600e3;
const INVOICE_DEDUPE_MS = 7 * 24 * 60 * 60 * 1000;
const MAX_INVOICES = 20_000; // evicts the earliest forgetAt first
const SETTLEMENT_GRACE_S = 6 * 3600; // assumed settlement delay when NOWPayments gives no updated_at
// A payment's token lifetime and claim window run from when it settled
// (updated_at of the finished payment), which is clamped to at most this long
// after created_at so a later update cannot keep extending a token.
const MAX_SETTLEMENT_DELAY_S = 7 * 86400;
const CLAIM_MISS_TTL_MS = 30_000; // negative cache for NOWPayments lookups
const MAX_PAYMENT_NOTES = 5_000; // partially paid payments; oldest evicted first
const PAYMENT_NOTE_RECHECK_MS = 5 * 60 * 1000; // a claim by payment ID re-asks NOWPayments after this
const MAX_CLAIM_MISSES = 5_000; // evicts the oldest entry first
const CLAIM_RETRY_AFTER_S = 30;
const MAX_WEBHOOK_BYTES = 64 * 1024;
const MAX_WS_PAYLOAD = 64 * 1024;
const NOWPAYMENTS_API_TIMEOUT_MS = 5_000;

// WebSocket relay. The cap is per room, counts both directions, and lasts
// until the room empties. A room is Pro if either peer holds a valid token.
const RELAY_CAP_FREE = envInt('RELAY_CAP_FREE_MB', 50, 0, 1024 * 1024) * MB;
const RELAY_CAP_PRO = envInt('RELAY_CAP_PRO_MB', 500, 0, 1024 * 1024) * MB;
const RELAY_RATE_FREE = 1 * MB; // bytes per second, per sender
const RELAY_RATE_PRO = 4 * MB;
const RELAY_HIGH_WATER = 512 * 1024; // pause the sender above this much queued for the receiver
const RELAY_LOW_WATER = 128 * 1024;
const MAX_NP_LOOKUPS_PER_WINDOW = envInt('NOWPAYMENTS_MAX_LOOKUPS_PER_MIN', 60, 1, 6000);
const MAX_NP_CHECKOUTS_PER_WINDOW = envInt('NOWPAYMENTS_MAX_CHECKOUTS_PER_MIN', 30, 1, 6000);
const MAX_RELAY_ROOMS = envInt('MAX_RELAY_ROOMS', 50, 1, 10000); // rooms with relayActive
// Relay fairness per client bucket (IPv4 address or IPv6 /64; onion clients
// share one bucket and are exempt from both). A bucket may hold this many
// active relay rooms at once...
const MAX_RELAY_ROOMS_PER_CLIENT = envInt('MAX_RELAY_ROOMS_PER_CLIENT', 3, 1, 10000);
// ...and may send this much through free rooms per rolling window, so a fresh
// room ID does not buy a fresh free cap. 0 turns the byte limit off.
const RELAY_CLIENT_FREE = envInt('RELAY_CLIENT_FREE_MB', 4 * Math.floor(RELAY_CAP_FREE / MB), 0, 1024 * 1024) * MB;
const RELAY_CLIENT_WINDOW_H = envInt('RELAY_CLIENT_WINDOW_HOURS', 24, 1, 168);
const HOUR_MS = 3600_000;
const MIN_THROTTLE_MS = 25;
// A relay room with no relayed frame for this long gives its slot back, so
// idle tabs cannot hold all MAX_RELAY_ROOMS slots. Longer than the client's
// 5-minute waits (for the peer to accept an offer, or to confirm a file).
const RELAY_IDLE_MS = envInt('RELAY_IDLE_MS', 6 * 60 * 1000, 1000, 3600_000);
// Below this much budget a room cannot even complete the clients' key
// handshake, so the relay is not started for it at all.
const RELAY_MIN_REMAINING = 4096;
// Frames over the room's cap are dropped, not relayed. A sender may have a
// window of chunks in flight when the cap is reached; one that keeps sending
// past this many dropped bytes is closed.
const RELAY_OVERCAP_ALLOWANCE = 8 * MB;

const ROOM_ID_RE = /^[a-f0-9]{16,64}$/i;
// NOWPayments payment and invoice IDs are decimal integers.
const NP_ID_RE = /^[1-9][0-9]{0,19}$/;
// Our own order IDs: "<tier>:<32 hex>". The tier prefix decides the token days.
const ORDER_ID_RE = /^(pro-1d|pro-30d):[a-f0-9]{32}$/;

// Ephemeral per-boot salt: client addresses and invoice IDs are only ever
// held as salted HMACs, and the salt dies with the process.
const BOOT_SALT = crypto.randomBytes(32);

// Price in USD: a positive decimal with at most 2 places.
function parsePrice(name, raw) {
  const n = Number(raw);
  if (!/^\d{1,6}(?:\.\d{1,2})?$/.test(raw) || !(n > 0)) {
    fatal(`${name} must be a positive USD amount with at most 2 decimals`);
  }
  return n;
}

// Checkout tier -> token days and price. "pro-30d" lasts PRO_TOKEN_DAYS.
const PRO_TIERS = new Map([
  ['pro-1d', { days: 1, priceUsd: parsePrice('PRO_1D_PRICE_USD', PRO_1D_PRICE_USD_RAW) }],
  ['pro-30d', { days: PRO_TOKEN_DAYS, priceUsd: parsePrice('PRO_30D_PRICE_USD', PRO_30D_PRICE_USD_RAW) }],
]);

function parseOrigins(raw) {
  const origins = new Set();
  for (const item of raw.split(',')) {
    const value = item.trim();
    if (!value) continue;
    let url;
    try {
      url = new URL(value);
    } catch {
      fatal(`ALLOWED_ORIGINS entry "${value}" is not a valid origin`);
    }
    if (url.protocol !== 'https:' && url.protocol !== 'http:') {
      fatal(`ALLOWED_ORIGINS entry "${value}" must be http(s)`);
    }
    origins.add(url.origin.toLowerCase());
  }
  return origins;
}

function validateConfig() {
  if (!HOSTNAME_RE.test(DOMAIN)) fatal('DOMAIN is not a valid hostname');
  if (ONION_HOST && !ONION_V3_RE.test(ONION_HOST)) {
    fatal('ONION_HOST is not a valid v3 .onion hostname');
  }
  if (ONION_HOST && ONION_PORT === 0) {
    fatal('ONION_HOST is set but ONION_PORT is not: onion traffic would share the clearnet listener');
  }
  if (ONION_PORT === PORT) fatal('ONION_PORT must differ from PORT');
  if (ONION_PROXY_PROTOCOL && ONION_PORT === 0) fatal('ONION_PROXY_PROTOCOL is set but ONION_PORT is not');
  if (METRICS_PORT && (METRICS_PORT === PORT || METRICS_PORT === ONION_PORT)) fatal('METRICS_PORT must differ from PORT and ONION_PORT');
  if (ONION_PORT > 0 && !ONION_HOST) {
    logWarn('ONION_PORT is set without ONION_HOST: onion traffic is isolated, but Onion-Location and the onion CSP origin are disabled');
  }
  if (TURN_HOST && !HOSTNAME_RE.test(TURN_HOST)) fatal('TURN_HOST is not a valid hostname');
  if (!['auto', '1', 'true', '0', 'false'].includes(TRUST_PROXY)) {
    fatal('TRUST_PROXY must be auto, 1 or 0');
  }
  if (CLAIM_TTL_MS > INVOICE_DEDUPE_MS) {
    fatal('CLAIM_TTL_HOURS must not exceed the invoice dedupe window');
  }
  if (NOWPAYMENTS_API_KEY && !NOWPAYMENTS_IPN_SECRET) {
    fatal('NOWPAYMENTS_API_KEY is set but NOWPAYMENTS_IPN_SECRET is not');
  }
  if (NOWPAYMENTS_IPN_SECRET && !NOWPAYMENTS_API_KEY) {
    fatal('NOWPAYMENTS_IPN_SECRET is set but NOWPAYMENTS_API_KEY is not');
  }
  if (PRO_TOKEN_SECRET_PREVIOUS && !PRO_TOKEN_SECRET) {
    fatal('PRO_TOKEN_SECRET_PREVIOUS is set but PRO_TOKEN_SECRET is not');
  }
  if (PRO_TOKEN_SECRET_PREVIOUS && PRO_TOKEN_SECRET_PREVIOUS === PRO_TOKEN_SECRET) {
    fatal('PRO_TOKEN_SECRET_PREVIOUS must differ from PRO_TOKEN_SECRET');
  }
  if (NOWPAYMENTS_API_KEY && !PRO_TOKEN_SECRET) {
    fatal('NOWPAYMENTS_API_KEY is set but PRO_TOKEN_SECRET is not: paid checkouts could not mint tokens');
  }
  {
    let url;
    try {
      url = new URL(NOWPAYMENTS_API_URL);
    } catch {
      fatal('NOWPAYMENTS_API_URL is not a valid URL');
    }
    if (url.protocol !== 'https:') fatal('NOWPAYMENTS_API_URL must be https');
    if (url.search || url.hash || url.username || url.password) {
      fatal('NOWPAYMENTS_API_URL must not contain a query, fragment or credentials');
    }
  }
  if (TIP_XMR_ADDRESS && !XMR_ADDRESS_RE.test(TIP_XMR_ADDRESS)) {
    fatal('TIP_XMR_ADDRESS is not a valid Monero address');
  }
  if (TIP_BTC_ADDRESS && !BTC_ADDRESS_RE.test(TIP_BTC_ADDRESS)) {
    fatal('TIP_BTC_ADDRESS is not a valid Bitcoin address');
  }
  for (const url of STUN_URLS.split(',').map((s) => s.trim()).filter(Boolean)) {
    if (!/^stuns?:[a-z0-9.\-[\]:]+$/i.test(url)) fatal(`STUN_URLS entry "${url}" is invalid`);
  }

  if (TURN_HOST && !TURN_SECRET) logWarn('TURN_HOST is set without TURN_SECRET: Pro rooms get STUN only');
  if (TURN_SECRET && !TURN_HOST) logWarn('TURN_SECRET is set without TURN_HOST: TURN is disabled');
  if (!PRO_TOKEN_SECRET) logWarn('PRO_TOKEN_SECRET is not set: Pro tokens are disabled');
  if (!NOWPAYMENTS_API_KEY) logInfo('NOWPAYMENTS_API_KEY is not set: checkout and payment webhook are disabled');
  for (const [name, value] of [
    ['TURN_SECRET', TURN_SECRET],
    ['PRO_TOKEN_SECRET', PRO_TOKEN_SECRET],
    ['PRO_TOKEN_SECRET_PREVIOUS', PRO_TOKEN_SECRET_PREVIOUS],
    ['NOWPAYMENTS_IPN_SECRET', NOWPAYMENTS_IPN_SECRET],
  ]) {
    if (value && value.length < 32) logWarn(`${name} is shorter than 32 characters`);
  }
  if (!STUN_URLS && !TURN_HOST) {
    logWarn('No STUN_URLS or TURN_HOST: falling back to stun.l.google.com, which sees client IPs');
  }
}

validateConfig();

const ALLOWED_ORIGINS = parseOrigins(envStr('ALLOWED_ORIGINS') || `https://${DOMAIN}`);
if (ONION_HOST) ALLOWED_ORIGINS.add(`http://${ONION_HOST}`);

const PAYMENTS_ENABLED = Boolean(NOWPAYMENTS_API_KEY && NOWPAYMENTS_IPN_SECRET && PRO_TOKEN_SECRET);
const TURN_ENABLED = Boolean(TURN_HOST && TURN_SECRET);
const STUN_SERVERS = STUN_URLS
  ? [{ urls: STUN_URLS.split(',').map((s) => s.trim()).filter(Boolean) }]
  : TURN_HOST
    ? [{ urls: `stun:${TURN_HOST}:3478` }]
    : [{ urls: 'stun:stun.l.google.com:19302' }];

// ---------------------------------------------------------------------------
// Static content and response headers
// ---------------------------------------------------------------------------

// Hash every executable inline <script> so the page can run without
// 'unsafe-inline'. JSON-LD and other data blocks are not executed and need no hash.
function inlineScriptHashes(html) {
  const hashes = [];
  const re = /<script\b([^>]*)>([\s\S]*?)<\/script\b[^>]*>/gi;
  let match;
  while ((match = re.exec(html)) !== null) {
    const attrs = match[1];
    if (/\bsrc\s*=/i.test(attrs)) continue;
    const type = /\btype\s*=\s*["']?([^"'\s>]+)/i.exec(attrs);
    if (type && !/^(module|text\/javascript|application\/javascript)$/i.test(type[1])) continue;
    // The HTML parser normalizes newlines before the browser hashes the script.
    const source = match[2].replace(/\r\n?/g, '\n');
    hashes.push(`'sha256-${crypto.createHash('sha256').update(source, 'utf8').digest('base64')}'`);
  }
  return hashes;
}

function buildPageCsp(html) {
  const hashes = inlineScriptHashes(html);
  const connect = new Set(["'self'"]);
  for (const origin of ALLOWED_ORIGINS) connect.add(origin.replace(/^http/, 'ws'));
  return [
    "default-src 'none'",
    `script-src ${hashes.length ? hashes.join(' ') : "'none'"}`,
    "style-src 'unsafe-inline'",
    "img-src 'self'",
    "manifest-src 'self'",
    `connect-src ${[...connect].join(' ')}`,
    "base-uri 'none'",
    "form-action 'none'",
    "frame-ancestors 'none'",
  ].join('; ');
}

// Non-executable data block the page reads its payment details from.
const CONFIG_BLOCK_OPEN = '<script type="application/json" id="darkp2p-config">';
const CONFIG_BLOCK = `${CONFIG_BLOCK_OPEN}{}</script>`;

// Public values only. Every "<" becomes the JSON escape \u003c, so no value
// can close the <script> block or open a comment inside it.
function pageConfigJson() {
  const cfg = {
    checkoutEnabled: PAYMENTS_ENABLED,
    // Shown next to each checkout button, so the page never disagrees with
    // what the checkout charges.
    priceUsd: Object.fromEntries([...PRO_TIERS].map(([tier, t]) => [tier, t.priceUsd])),
    tipXmr: TIP_XMR_ADDRESS || null,
    tipBtc: TIP_BTC_ADDRESS || null,
  };
  return JSON.stringify(cfg).replace(/</g, '\\u003c');
}

// Boot-time substitutions for index.html. The CSP hashes are computed on the
// result, so they always match what is served.
function renderIndex(html) {
  if (html.split(CONFIG_BLOCK).length !== 2) {
    fatal('public/index.html must contain the empty darkp2p-config block exactly once');
  }
  const origin = `https://${DOMAIN}/`;
  const config = `${CONFIG_BLOCK_OPEN}${pageConfigJson()}</script>`;
  // split/join: no "$" replacement patterns in the inserted values.
  return html.split('https://darkp2p.com/').join(origin).split(CONFIG_BLOCK).join(config);
}

function loadPage(file, required, transform) {
  let html;
  try {
    html = fs.readFileSync(path.join(__dirname, 'public', file), 'utf8');
  } catch (err) {
    if (required) fatal(`Cannot read public/${file} (${err.code || err.message})`);
    return null;
  }
  if (transform) html = transform(html);
  return { body: Buffer.from(html, 'utf8'), csp: buildPageCsp(html) };
}

// Boot-time substitutions for the static content pages: the canonical/OG
// origin, and the onion address. A page marks what it shows with an onion
// address as <!--onion:on-->…<!--/onion:on--> (where {{ONION_HOST}} is the
// hostname) and what it shows without one as <!--onion:off-->…<!--/onion:off-->.
function renderStaticPage(html) {
  const drop = ONION_HOST ? 'off' : 'on';
  const dropped = new RegExp(`<!--onion:${drop}-->[\\s\\S]*?<!--/onion:${drop}-->`, 'g');
  return html
    .replace(dropped, '')
    .replace(/<!--\/?onion:(?:on|off)-->\n?/g, '')
    .split('{{ONION_HOST}}').join(ONION_HOST)
    .split('https://darkp2p.com/').join(`https://${DOMAIN}/`);
}

const indexPage = loadPage('index.html', true, renderIndex);
const notFoundPage = loadPage('404.html', false);

// Every indexable page: clean URL -> file in public/. `lastmod` is what
// sitemap.xml reports, so bump it when the page's content changes.
const SITE_PAGES = [
  { path: '/', file: 'index.html', lastmod: '2026-12-04' },
  { path: '/how-it-works', file: 'how-it-works.html', lastmod: '2026-12-04' },
  { path: '/security', file: 'security.html', lastmod: '2026-12-04' },
  { path: '/tor', file: 'tor.html', lastmod: '2026-11-22' },
  { path: '/compare', file: 'compare.html', lastmod: '2026-12-05' },
  { path: '/download', file: 'download.html', lastmod: '2026-12-06' },
  { path: '/abuse', file: 'abuse.html', lastmod: '2026-11-22' },
];

// path -> page, for everything except "/" (which index.html serves). A page
// whose file is missing is left out, and its URL answers 404.
const staticPages = new Map();
for (const { path: pagePath, file } of SITE_PAGES) {
  if (pagePath === '/') continue;
  const page = loadPage(file, false, renderStaticPage);
  if (page) staticPages.set(pagePath, page);
  else logWarn(`public/${file} is missing: ${pagePath} is disabled`);
}

const TYPE_TEXT = 'text/plain; charset=utf-8';
const TYPE_HTML = 'text/html; charset=utf-8';
const TYPE_JSON = 'application/json; charset=utf-8';
const TYPE_XML = 'application/xml; charset=utf-8';
const TYPE_PNG = 'image/png';
const TYPE_SVG = 'image/svg+xml';
const TYPE_MANIFEST = 'application/manifest+json';

// Fixed files served from memory: the social card, the icons, and any
// IndexNow key file (public/<32 hex>.txt, whose content is the key). Link
// previews and search engines fetch these from other origins.
const ASSET_FILES = [
  ['og-image.png', TYPE_PNG],
  ['favicon.svg', TYPE_SVG],
  ['apple-touch-icon.png', TYPE_PNG],
  // Installing the page as an app (no service worker: every start loads the
  // page from the server, as a tab does).
  ['manifest.webmanifest', TYPE_MANIFEST],
  ['icon-192.png', TYPE_PNG],
  ['icon-512.png', TYPE_PNG],
];
const INDEXNOW_KEY_FILE_RE = /^[a-f0-9]{32}\.txt$/;
const ASSET_HEADERS = {
  'Cache-Control': 'public, max-age=86400',
  'Cross-Origin-Resource-Policy': 'cross-origin',
};

function loadAssets() {
  const dir = path.join(__dirname, 'public');
  const files = [...ASSET_FILES];
  try {
    for (const name of fs.readdirSync(dir)) {
      if (INDEXNOW_KEY_FILE_RE.test(name)) files.push([name, TYPE_TEXT]);
    }
  } catch {}
  const assets = new Map(); // "/name" -> { body, type }
  for (const [name, type] of files) {
    try {
      assets.set(`/${name}`, { body: fs.readFileSync(path.join(dir, name)), type });
    } catch {
      logWarn(`public/${name} is missing: /${name} is disabled`);
    }
  }
  return assets;
}

const assets = loadAssets();

// "/" also carries the WebSocket endpoint, which cannot be disallowed without
// hiding the page itself.
const robotsTxt =
  'User-agent: *\n' +
  'Allow: /\n' +
  'Disallow: /api/\n' +
  'Disallow: /webhook/\n' +
  'Disallow: /health\n' +
  `Sitemap: https://${DOMAIN}/sitemap.xml\n`;
const sitemapXml =
  '<?xml version="1.0" encoding="UTF-8"?>\n' +
  '<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n' +
  SITE_PAGES
    .filter((p) => p.path === '/' || staticPages.has(p.path))
    .map((p) => `  <url><loc>https://${DOMAIN}${p.path}</loc><lastmod>${p.lastmod}</lastmod></url>\n`)
    .join('') +
  '</urlset>\n';

const BASE_HEADERS = {
  'Content-Security-Policy': "default-src 'none'; frame-ancestors 'none'",
  'Strict-Transport-Security': 'max-age=63072000; includeSubDomains',
  'X-Content-Type-Options': 'nosniff',
  'X-Frame-Options': 'DENY',
  'Referrer-Policy': 'no-referrer',
  'Cross-Origin-Opener-Policy': 'same-origin',
  'Cross-Origin-Resource-Policy': 'same-origin',
  // Everything the site never uses. Not listed, because the page uses it:
  // screen-wake-lock (held during a transfer). Notifications are not a
  // Permissions-Policy feature, and Chromium logs a warning for "bluetooth"
  // (not a feature it knows), so that one is left out.
  'Permissions-Policy': [
    'camera=()', 'microphone=()', 'geolocation=()', 'payment=()', 'usb=()', 'serial=()', 'hid=()',
    'display-capture=()', 'browsing-topics=()', 'interest-cohort=()',
  ].join(', '),
};

function respond(req, res, status, contentType, body, extraHeaders) {
  const buf = Buffer.isBuffer(body) ? body : Buffer.from(String(body), 'utf8');
  res.writeHead(status, {
    ...BASE_HEADERS,
    'Content-Type': contentType,
    'Content-Length': buf.length,
    ...extraHeaders,
  });
  if (req.method === 'HEAD') res.end();
  else res.end(buf);
}

function respondPage(req, res, status, page, extraHeaders) {
  respond(req, res, status, TYPE_HTML, page.body, {
    'Content-Security-Policy': page.csp,
    'Cache-Control': 'no-cache',
    ...extraHeaders,
  });
}

function respondJson(req, res, status, obj, extraHeaders) {
  respond(req, res, status, TYPE_JSON, JSON.stringify(obj), {
    'Cache-Control': 'no-store',
    ...extraHeaders,
  });
}

function respondNotFound(req, res) {
  if (notFoundPage) respondPage(req, res, 404, notFoundPage);
  else respond(req, res, 404, TYPE_TEXT, 'Not Found');
}

// ---------------------------------------------------------------------------
// Client identity and rate limiting
// ---------------------------------------------------------------------------

const PRIVATE_NETS = new net.BlockList();
PRIVATE_NETS.addSubnet('127.0.0.0', 8, 'ipv4');
PRIVATE_NETS.addSubnet('10.0.0.0', 8, 'ipv4');
PRIVATE_NETS.addSubnet('172.16.0.0', 12, 'ipv4');
PRIVATE_NETS.addSubnet('192.168.0.0', 16, 'ipv4');
PRIVATE_NETS.addSubnet('169.254.0.0', 16, 'ipv4');
PRIVATE_NETS.addAddress('::1', 'ipv6');
PRIVATE_NETS.addSubnet('fc00::', 7, 'ipv6');
PRIVATE_NETS.addSubnet('fe80::', 10, 'ipv6');

function normalizeIp(raw) {
  if (typeof raw !== 'string') return null;
  let ip = raw.trim();
  const bracketed = /^\[([^\]]+)\](?::\d+)?$/.exec(ip);
  if (bracketed) ip = bracketed[1];
  const zone = ip.indexOf('%');
  if (zone !== -1) ip = ip.slice(0, zone);
  const mapped = /^::ffff:(\d{1,3}(?:\.\d{1,3}){3})$/i.exec(ip);
  if (mapped) ip = mapped[1];
  const family = net.isIP(ip);
  if (family === 0) return null;
  return { ip, family: family === 4 ? 'ipv4' : 'ipv6' };
}

// One IPv6 host normally controls a whole /64, so limits apply to the prefix.
function ipv6Prefix64(ip) {
  const [head, tail] = ip.split('::');
  const headGroups = head ? head.split(':') : [];
  let groups = headGroups;
  if (tail !== undefined) {
    const tailGroups = tail ? tail.split(':') : [];
    const hasV4 = tailGroups.length > 0 && tailGroups[tailGroups.length - 1].includes('.');
    const missing = Math.max(0, 8 - headGroups.length - tailGroups.length - (hasV4 ? 1 : 0));
    groups = [...headGroups, ...new Array(missing).fill('0'), ...tailGroups];
  }
  return groups
    .slice(0, 4)
    .map((g) => (parseInt(g, 16) || 0).toString(16))
    .join(':');
}

function shouldTrustProxy(remote) {
  if (TRUST_PROXY === '1' || TRUST_PROXY === 'true') return true;
  if (TRUST_PROXY === '0' || TRUST_PROXY === 'false') return false;
  return remote !== null && PRIVATE_NETS.check(remote.ip, remote.family);
}

// Onion traffic is identified by the listener it arrived on, never by the
// client-controlled Host header.
function isOnionSocket(req) {
  return ONION_PORT > 0 && req.socket.localPort === ONION_PORT;
}

// Returns a salted hash identifying the client's address (or /64), plus whether
// the request arrived via the Tor hidden service. The raw address never leaves
// this function, and X-Forwarded-For is never read on the onion listener because
// Tor forwards raw TCP without appending a trusted proxy hop.
function getClientIdentity(req) {
  if (isOnionSocket(req)) {
    // With a circuit from the PROXY line, each circuit is its own client; all
    // onion clients together still share the 'onion' totals.
    const circuit = req.socket.onionCircuit;
    if (!circuit) return { key: 'onion', isOnion: true };
    const key = `onion:${crypto.createHmac('sha256', BOOT_SALT).update(circuit).digest('hex').slice(0, 16)}`;
    return { key, isOnion: true };
  }

  const remote = normalizeIp(req.socket.remoteAddress);
  let addr = remote;

  if (shouldTrustProxy(remote)) {
    const xff = req.headers['x-forwarded-for'];
    if (typeof xff === 'string' && xff) {
      // The rightmost entry is the one our own proxy appended; anything to
      // its left is client-supplied and cannot be trusted.
      const hops = xff.split(',');
      const forwarded = normalizeIp(hops[hops.length - 1]);
      if (forwarded) addr = forwarded;
    }
  }

  const bucket = !addr ? 'unknown' : addr.family === 'ipv4' ? addr.ip : ipv6Prefix64(addr.ip);
  const key = crypto.createHmac('sha256', BOOT_SALT).update(bucket).digest('hex').slice(0, 16);
  return { key, isOnion: false };
}

const ipState = new Map(); // clientKey -> { active, timestamps[] }; capped at MAX_TRACKED_CLIENTS
const claimHits = new Map(); // clientKey -> { count, resetAt }; capped at MAX_CLAIM_CLIENTS
const checkoutHits = new Map(); // clientKey -> { count, resetAt }; capped at MAX_CHECKOUT_CLIENTS
const webhookHits = new Map(); // clientKey -> { count, resetAt }; capped at MAX_WEBHOOK_CLIENTS
let totalConns = 0;

// Interval counters for the periodic stats line. Aggregates only: nothing
// here identifies a client, room or invoice. Reset by every sweep.
const stats = { relayBytes: 0, rejected429: 0, stalls: 0, proxyRejected: 0 };
// The same counters since start, for /metrics (the interval ones are added in
// when the sweep resets them).
const totals = { relayBytes: 0, rejected429: 0, stalls: 0, proxyRejected: 0 };
const startedAt = Date.now();

// The limits a client is checked against: its own bucket, and for onion
// clients the shared onion totals as well. An onion client without a circuit
// (no PROXY line) is the shared bucket itself.
function connLimits({ key, isOnion }) {
  if (!isOnion) return [[key, MAX_CONNS_PER_IP, MAX_CONNS_PER_WINDOW]];
  const shared = ['onion', MAX_ONION_CONNS, MAX_ONION_CONNS_PER_WINDOW];
  return key === 'onion' ? [shared] : [shared, [key, MAX_CONNS_PER_IP, MAX_CONNS_PER_WINDOW]];
}

function connState(key, now, keep) {
  let state = ipState.get(key);
  if (!state) {
    if (ipState.size >= MAX_TRACKED_CLIENTS) {
      // Drop the oldest bucket with no open socket, preferring one whose window
      // is also empty, so that a live window count is reset only as a last resort.
      let victim = null;
      for (const [k, st] of ipState) {
        if (st.active !== 0 || keep.has(k)) continue;
        if (!st.timestamps.some((t) => now - t < CONN_WINDOW_MS)) { victim = k; break; }
        if (victim === null) victim = k;
      }
      if (victim !== null) ipState.delete(victim);
    }
    state = { active: 0, timestamps: [] };
    ipState.set(key, state);
  }
  state.timestamps = state.timestamps.filter((t) => now - t < CONN_WINDOW_MS);
  return state;
}

function allowConnection(client) {
  if (totalConns >= MAX_TOTAL_CONNS) return false;
  const now = Date.now();
  const limits = connLimits(client);
  const keep = new Set(limits.map(([k]) => k));
  const states = limits.map(([k]) => connState(k, now, keep));
  if (limits.some(([, maxActive, maxWindow], i) => states[i].active >= maxActive || states[i].timestamps.length >= maxWindow)) {
    return false;
  }
  for (const state of states) {
    state.active += 1;
    state.timestamps.push(now);
  }
  totalConns += 1;
  return true;
}

function releaseConnection(client) {
  totalConns = Math.max(0, totalConns - 1);
  for (const [key] of connLimits(client)) {
    const state = ipState.get(key);
    if (state) state.active = Math.max(0, state.active - 1);
  }
}

// ==BEGIN darkp2p-limiter== (test/limiter.test.mjs runs this block on its own)
// Fixed windows, one per client bucket. The map is capped. Every bucket in a
// map has the same window length, so insertion order is expiry order: only
// buckets whose window has ended are evicted, oldest first. When the map is
// full of live windows a new bucket is refused, rather than resetting another
// client's (or the shared onion) count.
//
// [buckets] are [key, max] pairs that must all have room; only then is each
// one charged, so a request refused by one bucket costs nothing in the others.
function allowInWindows(hits, buckets, windowMs, maxClients) {
  const now = Date.now();
  const live = buckets.map(([key]) => {
    const entry = hits.get(key);
    return entry && entry.resetAt > now ? entry : null;
  });
  if (buckets.some(([, max], i) => live[i] && live[i].count >= max)) return false;
  buckets.forEach(([key], i) => { if (!live[i]) hits.delete(key); });
  for (let need = hits.size + live.filter((e) => !e).length - maxClients; need > 0; need--) {
    const [oldKey, oldest] = hits.entries().next().value;
    if (oldest.resetAt > now) return false;
    hits.delete(oldKey);
  }
  buckets.forEach(([key], i) => {
    if (live[i]) live[i].count += 1;
    else hits.set(key, { count: 1, resetAt: now + windowMs });
  });
  return true;
}

// A clearnet client gets the per-client limit. An onion circuit gets the
// same, and also draws on the onion clients' shared limit; an onion client
// with no known circuit is that shared bucket.
function allowClient(hits, { key, isOnion }, max, onionMax, windowMs, maxClients) {
  const buckets = !isOnion ? [[key, max]] : key === 'onion' ? [['onion', onionMax]] : [[key, max], ['onion', onionMax]];
  return allowInWindows(hits, buckets, windowMs, maxClients);
}

// ==END darkp2p-limiter==

function allowClaim(client) {
  return allowClient(claimHits, client, MAX_CLAIMS_PER_WINDOW, MAX_ONION_CLAIMS_PER_WINDOW, CLAIM_WINDOW_MS, MAX_CLAIM_CLIENTS);
}

function allowWebhook(client) {
  return allowClient(webhookHits, client, MAX_WEBHOOKS_PER_WINDOW, MAX_ONION_WEBHOOKS_PER_WINDOW, WEBHOOK_WINDOW_MS, MAX_WEBHOOK_CLIENTS);
}

// ---------------------------------------------------------------------------
// Pro tokens, TURN credentials, NOWPayments
// ---------------------------------------------------------------------------

// Pro tokens: "v2.<key ID>.<expiry>.<signature>".
//   key ID    = first 8 hex of HMAC-SHA256(secret, "darkp2p/pro-token/key-id"),
//               naming the secret that signed it without revealing it;
//   expiry    = Unix seconds;
//   signature = hex HMAC-SHA256(secret, "v2.<key ID>.<expiry>").
// The key ID lets PRO_TOKEN_SECRET be rotated while tokens signed with the
// previous secret (PRO_TOKEN_SECRET_PREVIOUS) run out. The first format,
// "<expiry>.<signature>", is no longer accepted: none were ever sold.
const PRO_TOKEN_RE = /^v2\.([a-f0-9]{8})\.(\d{1,12})\.([a-f0-9]{64})$/;
const proTokenKeyId = (secret) => crypto.createHmac('sha256', secret).update('darkp2p/pro-token/key-id').digest('hex').slice(0, 8);
const PRO_TOKEN_KEYS = new Map(
  [PRO_TOKEN_SECRET, PRO_TOKEN_SECRET_PREVIOUS].filter(Boolean).map((secret) => [proTokenKeyId(secret), secret])
);
// Two different secrets with the same 32-bit key ID (about 1 in 4 billion):
// the previous one would shadow the current one and new tokens would fail.
if (PRO_TOKEN_SECRET_PREVIOUS && PRO_TOKEN_KEYS.size < 2) {
  fatal('PRO_TOKEN_SECRET_PREVIOUS has the same key ID as PRO_TOKEN_SECRET; generate a new PRO_TOKEN_SECRET');
}

function mintProTokenAt(expUnix) {
  const body = `v2.${proTokenKeyId(PRO_TOKEN_SECRET)}.${expUnix}`;
  return `${body}.${crypto.createHmac('sha256', PRO_TOKEN_SECRET).update(body).digest('hex')}`;
}

function mintProToken(days) {
  return mintProTokenAt(Math.floor(Date.now() / 1000) + days * 86400);
}

function verifyProToken(token) {
  if (!PRO_TOKEN_SECRET || typeof token !== 'string' || token.length > 128) return false;
  const m = PRO_TOKEN_RE.exec(token.trim().toLowerCase());
  if (!m) return false;
  const [, keyId, expStr, sigHex] = m;
  const secret = PRO_TOKEN_KEYS.get(keyId);
  if (!secret) return false;
  if (Number(expStr) <= Math.floor(Date.now() / 1000)) return false;
  const expected = crypto.createHmac('sha256', secret).update(`v2.${keyId}.${expStr}`).digest();
  return crypto.timingSafeEqual(Buffer.from(sigHex, 'hex'), expected);
}

function getIceServers(withTurn) {
  if (!withTurn) return STUN_SERVERS;

  const expiry = Math.floor(Date.now() / 1000) + TURN_TTL;
  const username = `${expiry}:${crypto.randomBytes(6).toString('hex')}`;
  const credential = crypto.createHmac('sha1', TURN_SECRET).update(username).digest('base64');

  return [
    ...STUN_SERVERS,
    {
      urls: [
        `turn:${TURN_HOST}:3478?transport=udp`,
        `turn:${TURN_HOST}:3478?transport=tcp`,
      ],
      username,
      credential,
    },
  ];
}

// True if no array or object in [value] is nested deeper than [max] levels.
// Iterative, so it cannot overflow the stack itself.
function jsonDepthWithin(value, max) {
  const stack = [[value, 1]];
  while (stack.length) {
    const [v, depth] = stack.pop();
    if (v === null || typeof v !== 'object') continue;
    if (depth > max) return false;
    for (const child of Array.isArray(v) ? v : Object.values(v)) stack.push([child, depth + 1]);
  }
  return true;
}

// NOWPayments IPN signature: hex HMAC-SHA512 over the JSON body re-serialized
// with every object's keys sorted, recursively (NOWPayments' documented
// scheme). Arrays keep their order; objects inside them are sorted too.
function sortKeysDeep(value) {
  if (Array.isArray(value)) return value.map(sortKeysDeep);
  if (isObject(value)) {
    const out = {};
    for (const key of Object.keys(value).sort()) out[key] = sortKeysDeep(value[key]);
    return out;
  }
  return value;
}

function verifyNowPaymentsSig(payload, sigHeader) {
  if (!NOWPAYMENTS_IPN_SECRET || typeof sigHeader !== 'string') return false;
  const sig = sigHeader.trim().toLowerCase();
  if (!/^[a-f0-9]{128}$/.test(sig)) return false;
  const expected = crypto
    .createHmac('sha512', NOWPAYMENTS_IPN_SECRET)
    .update(JSON.stringify(sortKeysDeep(payload)))
    .digest();
  return crypto.timingSafeEqual(Buffer.from(sig, 'hex'), expected);
}

function readRawBody(req, limitBytes) {
  return new Promise((resolve, reject) => {
    const tooLarge = () => Object.assign(new Error('Payload too large'), { code: 'E_TOO_LARGE' });
    if (Number(req.headers['content-length']) > limitBytes) {
      reject(tooLarge());
      return;
    }

    const chunks = [];
    let total = 0;
    let done = false;
    req.on('data', (chunk) => {
      if (done) return;
      total += chunk.length;
      if (total > limitBytes) {
        done = true;
        reject(tooLarge());
        return;
      }
      chunks.push(chunk);
    });
    req.on('end', () => {
      if (done) return;
      done = true;
      resolve(Buffer.concat(chunks));
    });
    req.on('error', (err) => {
      if (done) return;
      done = true;
      reject(err);
    });
  });
}

// paymentKey -> { token: string|null, orderTag, claimUntil, forgetAt }
// Keyed by salted HMACs of the NOWPayments payment ID and, as an alias, its
// invoice ID. orderTag is the salted HMAC of the order ID, which a claim must
// present. The token can be read until claimUntil. The record itself is
// kept until forgetAt so an IPN redelivery cannot mint a second token.
// Capped at MAX_INVOICES; the entry with the earliest forgetAt is evicted.
const invoices = new Map();

// HMAC(payment ID + order ID) -> expiresAt. Recent NOWPayments lookups that
// minted nothing, so a polling client cannot turn every claim into an API
// call. Keyed on the pair, so a claim with a wrong order ID cannot make the
// buyer's own claim miss. Capped at
// MAX_CLAIM_MISSES; Map order is insertion order, so the oldest goes first.
const claimMisses = new Map();

function paymentKey(kind, id) {
  return crypto.createHmac('sha256', BOOT_SALT).update(`${kind}:${id}`).digest('hex');
}

// Salted HMAC of an order ID: what a record keeps to check a claim against.
function orderTag(orderId) {
  return paymentKey('order', orderId);
}

function sameTag(a, b) {
  return typeof a === 'string' && typeof b === 'string' && a.length === b.length &&
    crypto.timingSafeEqual(Buffer.from(a), Buffer.from(b));
}

// Fixed-window budgets for outbound NOWPayments calls (see NP_BUDGET_WINDOW_MS).
const npBudget = {
  lookup: { max: MAX_NP_LOOKUPS_PER_WINDOW, count: 0, resetAt: 0 },
  checkout: { max: MAX_NP_CHECKOUTS_PER_WINDOW, count: 0, resetAt: 0 },
};

// Takes one call from the budget. Returns 0 when allowed, otherwise the
// number of seconds until the window resets.
function takeNpBudget(kind) {
  const b = npBudget[kind];
  const now = Date.now();
  if (b.resetAt <= now) {
    b.count = 0;
    b.resetAt = now + NP_BUDGET_WINDOW_MS;
  }
  if (b.count >= b.max) return Math.max(1, Math.ceil((b.resetAt - now) / 1000));
  b.count += 1;
  return 0;
}

// paymentKey -> { status, orderTag, expiresAt, recheckAt }
// Payments NOWPayments reports as partially_paid, under the same keys as
// `invoices`, so a claim can say why there is no token. Capped at
// MAX_PAYMENT_NOTES (oldest first), swept, and removed when the payment is
// finished and its token minted.
const paymentNotes = new Map();

function paymentKeys(payment) {
  const keys = [paymentKey('payment', payment.paymentId)];
  if (payment.invoiceId) keys.push(paymentKey('invoice', payment.invoiceId));
  return keys;
}

function rememberPaymentNote(payment, ttlMs) {
  const now = Date.now();
  const note = {
    status: payment.status,
    orderTag: orderTag(payment.orderId),
    expiresAt: now + ttlMs,
    recheckAt: now + PAYMENT_NOTE_RECHECK_MS,
  };
  for (const key of paymentKeys(payment)) {
    // A short-lived note from a lookup must not shorten the one an IPN left.
    const prev = paymentNotes.get(key);
    if (prev && prev.expiresAt > note.expiresAt) note.expiresAt = prev.expiresAt;
    paymentNotes.delete(key);
    while (paymentNotes.size >= MAX_PAYMENT_NOTES) {
      paymentNotes.delete(paymentNotes.keys().next().value);
    }
    paymentNotes.set(key, note);
  }
}

function rememberInvoice(key, token, tag) {
  if (!invoices.has(key) && invoices.size >= MAX_INVOICES) {
    let oldestKey = null;
    let oldestAt = Infinity;
    for (const [k, entry] of invoices) {
      if (entry.forgetAt < oldestAt) {
        oldestAt = entry.forgetAt;
        oldestKey = k;
      }
    }
    if (oldestKey !== null) invoices.delete(oldestKey);
  }
  const now = Date.now();
  invoices.set(key, { token, orderTag: tag, claimUntil: now + CLAIM_TTL_MS, forgetAt: now + INVOICE_DEDUPE_MS });
}

// Records a minted token under the payment ID and, when known, the invoice ID.
function rememberPayment(payment, token) {
  const tag = orderTag(payment.orderId);
  for (const key of paymentKeys(payment)) {
    if (!invoices.has(key)) rememberInvoice(key, token, tag);
    paymentNotes.delete(key);
  }
}

function rememberClaimMiss(key) {
  claimMisses.delete(key);
  while (claimMisses.size >= MAX_CLAIM_MISSES) {
    claimMisses.delete(claimMisses.keys().next().value);
  }
  claimMisses.set(key, Date.now() + CLAIM_MISS_TTL_MS);
}

function isRecentClaimMiss(key) {
  const expiresAt = claimMisses.get(key);
  if (expiresAt === undefined) return false;
  if (expiresAt > Date.now()) return true;
  claimMisses.delete(key);
  return false;
}

function nowPaymentsError(code, status) {
  return Object.assign(new Error('NOWPayments request failed'), { name: 'NowPaymentsError', code, status });
}

// Safe to log: never the message, URL or cause (they can carry payment IDs).
function describeLookupError(err) {
  const parts = [`name=${err && err.name ? err.name : 'Error'}`];
  if (err && typeof err.code === 'string') parts.push(`code=${err.code}`);
  if (err && Number.isInteger(err.status)) parts.push(`status=${err.status}`);
  return parts.join(' ');
}

function npId(value) {
  const str = typeof value === 'number' && Number.isSafeInteger(value) ? String(value) : value;
  return typeof str === 'string' && NP_ID_RE.test(str) ? str : null;
}

// A NOWPayments timestamp as Unix seconds, or null. They are ISO strings in
// the API; a number is taken as milliseconds, or seconds if it is too small
// to be milliseconds.
function parseTimeS(value) {
  let ms = NaN;
  if (typeof value === 'string') ms = Date.parse(value);
  else if (typeof value === 'number') ms = value > 1e11 ? value : value * 1000;
  return Number.isFinite(ms) && ms > 0 ? Math.floor(ms / 1000) : null;
}

// Normalizes a NOWPayments payment object (IPN body or GET /v1/payment/{id}).
// Returns null if a field we rely on is missing or malformed. createdS is
// null when created_at is absent, so the caller can fall back to a lookup.
// settledS (updated_at) is null when absent; see paymentAnchorS.
function parsePayment(obj) {
  if (!isObject(obj)) return null;
  const paymentId = npId(obj.payment_id);
  if (!paymentId || typeof obj.payment_status !== 'string') return null;
  if (obj.invoice_id !== undefined && obj.invoice_id !== null && npId(obj.invoice_id) === null) return null;
  return {
    paymentId,
    invoiceId: npId(obj.invoice_id),
    status: obj.payment_status,
    orderId: typeof obj.order_id === 'string' ? obj.order_id : null,
    priceAmount: typeof obj.price_amount === 'number' ? obj.price_amount : Number(obj.price_amount),
    priceCurrency: typeof obj.price_currency === 'string' ? obj.price_currency.toLowerCase() : null,
    createdS: parseTimeS(obj.created_at),
    settledS: parseTimeS(obj.updated_at),
  };
}

function nowPaymentsFetch(path, init) {
  return fetch(`${NOWPAYMENTS_API_URL}${path}`, {
    ...init,
    headers: { 'x-api-key': NOWPAYMENTS_API_KEY, Accept: 'application/json', ...init?.headers },
    redirect: 'error',
    signal: AbortSignal.timeout(NOWPAYMENTS_API_TIMEOUT_MS),
  });
}

// Canonical payment record from GET /v1/payment/{id}. Returns null when
// NOWPayments says it does not exist; throws when it cannot give an answer.
async function fetchPayment(paymentId) {
  const res = await nowPaymentsFetch(`/v1/payment/${encodeURIComponent(paymentId)}`);
  if (res.status === 404 || res.status === 400) {
    await res.body?.cancel();
    return null;
  }
  if (!res.ok) {
    await res.body?.cancel();
    throw nowPaymentsError('E_NP_STATUS', res.status);
  }
  let body;
  try {
    body = await res.json();
  } catch {
    throw nowPaymentsError('E_NP_BODY');
  }
  const payment = parsePayment(body);
  if (!payment || payment.paymentId !== paymentId || payment.createdS === null) {
    throw nowPaymentsError('E_NP_BODY');
  }
  return payment;
}

// When a finished payment settled, in Unix seconds: the start of its token
// lifetime and of its claim window. That is updated_at, kept within
// [created_at, created_at + MAX_SETTLEMENT_DELAY_S]. Without updated_at it is
// created_at + SETTLEMENT_GRACE_S.
function paymentAnchorS(payment) {
  if (payment.settledS === null) return payment.createdS + SETTLEMENT_GRACE_S;
  return Math.min(Math.max(payment.settledS, payment.createdS), payment.createdS + MAX_SETTLEMENT_DELAY_S);
}

// Deterministic token for a payment: the same payment record always yields
// the same token (exp = settlement time + days), so one re-minted after a
// restart is byte-identical. The buyer gets the full paid duration however
// long the payment took to settle. Returns null when the payment does not
// qualify: not finished, not one of our orders, underpaid or not in USD, or
// past its claim window (settlement time + CLAIM_TTL), so a restart cannot
// let a leaked payment ID re-fetch the token for its whole lifetime.
function tokenForPayment(payment) {
  if (!payment || payment.status !== 'finished' || payment.createdS === null) return null;
  const m = payment.orderId === null ? null : ORDER_ID_RE.exec(payment.orderId);
  if (!m) return null;
  const tier = PRO_TIERS.get(m[1]);
  if (payment.priceCurrency !== 'usd' || !(payment.priceAmount >= tier.priceUsd)) return null;
  const nowS = Math.floor(Date.now() / 1000);
  const anchorS = paymentAnchorS(payment);
  if (nowS > anchorS + CLAIM_TTL_MS / 1000) return null;
  const exp = anchorS + tier.days * 86400;
  if (exp <= nowS) return null;
  return mintProTokenAt(exp);
}

// Only "finished" mints. "partially_paid" is recorded so a claim can report
// it. Every other status is acknowledged and dropped: waiting, confirming,
// confirmed, sending, failed, expired, refunded.
async function handleNowPaymentsWebhook(req, res) {
  if (!PAYMENTS_ENABLED) return respondJson(req, res, 503, { ok: false });
  // Before reading the body: a refused client costs no parse and no HMAC.
  // NOWPayments retries an IPN that did not get a 2xx.
  if (!allowWebhook(getClientIdentity(req))) {
    stats.rejected429 += 1;
    return respondJson(req, res, 429, { ok: false }, { 'Retry-After': '60', Connection: 'close' });
  }

  let rawBody;
  try {
    rawBody = await readRawBody(req, MAX_WEBHOOK_BYTES);
  } catch (err) {
    const status = err.code === 'E_TOO_LARGE' ? 413 : 400;
    return respond(req, res, status, TYPE_TEXT, http.STATUS_CODES[status], { Connection: 'close' });
  }

  let event;
  try {
    event = JSON.parse(rawBody.toString('utf8'));
  } catch {
    return respondJson(req, res, 400, { ok: false });
  }
  if (!isObject(event) || !jsonDepthWithin(event, MAX_WEBHOOK_JSON_DEPTH)) return respondJson(req, res, 400, { ok: false });
  if (!verifyNowPaymentsSig(event, req.headers['x-nowpayments-sig'])) {
    return respondJson(req, res, 401, { ok: false });
  }

  let payment = parsePayment(event);
  if (!payment) return respondJson(req, res, 400, { ok: false });
  if (payment.status === 'partially_paid') {
    // The buyer sent less than the invoice amount. No token, but remember it
    // for the claim window so /api/claim can say so instead of a bare 404.
    const minted = invoices.has(paymentKey('payment', payment.paymentId));
    if (!minted && payment.orderId !== null && ORDER_ID_RE.test(payment.orderId)) {
      rememberPaymentNote(payment, CLAIM_TTL_MS);
      logWarn('Partially paid payment: no token minted');
    }
    return respondJson(req, res, 200, { ok: true, ignored: true });
  }
  if (payment.status !== 'finished') return respondJson(req, res, 200, { ok: true, ignored: true });

  // Deduplicate on the payment itself: a redelivery of an IPN we never
  // processed (we were down) must still mint, a second one must not.
  if (invoices.has(paymentKey('payment', payment.paymentId))) {
    return respondJson(req, res, 200, { ok: true });
  }

  // The signed IPN normally carries created_at. Without it, ask NOWPayments.
  if (payment.createdS === null) {
    try {
      payment = await fetchPayment(payment.paymentId);
    } catch (err) {
      logError(`NOWPayments payment lookup failed (${describeLookupError(err)})`);
      // Non-2xx makes NOWPayments retry the IPN later.
      return respondJson(req, res, 502, { ok: false });
    }
  }

  const token = tokenForPayment(payment);
  if (!token) {
    logWarn('Finished payment does not qualify: no token minted');
    return respondJson(req, res, 200, { ok: true, ignored: true });
  }
  rememberPayment(payment, token);
  logInfo('Pro token minted');
  return respondJson(req, res, 200, { ok: true });
}

function allowCheckout(client) {
  return allowClient(checkoutHits, client, MAX_CHECKOUTS_PER_WINDOW, MAX_ONION_CHECKOUTS_PER_WINDOW, CHECKOUT_WINDOW_MS, MAX_CHECKOUT_CLIENTS);
}

// POST /api/checkout {tier} -> {invoiceUrl, invoiceId, orderId}. Creates a NOWPayments invoice
// whose order_id carries the tier, so the IPN alone decides the token days.
async function handleCheckout(req, res) {
  if (!PAYMENTS_ENABLED) return respondJson(req, res, 404, { error: 'checkout disabled' });
  const client = getClientIdentity(req);
  if (!allowCheckout(client)) {
    stats.rejected429 += 1;
    return respondJson(req, res, 429, { error: 'rate limited' }, { 'Retry-After': '60' });
  }
  // A JSON content type cannot be sent cross-site without a CORS preflight,
  // which this server never grants.
  const ctype = String(req.headers['content-type'] || '').split(';')[0].trim().toLowerCase();
  if (ctype !== 'application/json') {
    return respondJson(req, res, 415, { error: 'expected application/json' }, { Connection: 'close' });
  }

  let rawBody;
  try {
    rawBody = await readRawBody(req, MAX_CHECKOUT_BYTES);
  } catch (err) {
    const status = err.code === 'E_TOO_LARGE' ? 413 : 400;
    return respondJson(req, res, status, { error: http.STATUS_CODES[status] }, { Connection: 'close' });
  }
  let body;
  try {
    body = JSON.parse(rawBody.toString('utf8'));
  } catch {
    return respondJson(req, res, 400, { error: 'invalid JSON' });
  }
  const tierName = isObject(body) && typeof body.tier === 'string' ? body.tier : '';
  const tier = PRO_TIERS.get(tierName);
  if (!tier) return respondJson(req, res, 400, { error: 'unknown tier' });

  const retryS = takeNpBudget('checkout');
  if (retryS > 0) {
    return respondJson(req, res, 503, { error: 'checkout unavailable' }, { 'Retry-After': String(retryS) });
  }

  // The random part is the buyer's claim secret: /api/claim returns the
  // token only to a request that presents this order ID.
  const orderId = `${tierName}:${crypto.randomBytes(16).toString('hex')}`;
  // The buyer returns to the origin they paid from: the pending claim is in
  // that origin's localStorage. The IPN always goes to the clearnet domain,
  // which NOWPayments can reach.
  const returnUrl = client.isOnion && ONION_HOST ? `http://${ONION_HOST}/` : `https://${DOMAIN}/`;
  let invoice;
  try {
    const npRes = await nowPaymentsFetch('/v1/invoice', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        price_amount: tier.priceUsd,
        price_currency: 'usd',
        order_id: orderId,
        order_description: tierName === 'pro-1d' ? 'DARKP2P Pro 24h' : `DARKP2P Pro ${tier.days}d`,
        ipn_callback_url: `https://${DOMAIN}/webhook/nowpayments`,
        success_url: returnUrl,
        cancel_url: returnUrl,
      }),
    });
    if (!npRes.ok) {
      await npRes.body?.cancel();
      throw nowPaymentsError('E_NP_STATUS', npRes.status);
    }
    try {
      invoice = await npRes.json();
    } catch {
      throw nowPaymentsError('E_NP_BODY');
    }
  } catch (err) {
    logWarn(`NOWPayments checkout failed (${describeLookupError(err)})`);
    return respondJson(req, res, 502, { error: 'checkout unavailable' });
  }

  let invoiceUrl = null;
  if (isObject(invoice) && typeof invoice.invoice_url === 'string') {
    try {
      const url = new URL(invoice.invoice_url);
      if (url.protocol === 'https:' && !url.username && !url.password) invoiceUrl = url.href;
    } catch {}
  }
  if (!invoiceUrl) {
    logWarn(`NOWPayments checkout failed (${describeLookupError(nowPaymentsError('E_NP_BODY'))})`);
    return respondJson(req, res, 502, { error: 'checkout unavailable' });
  }
  // invoiceId lets the page keep a pending claim before it leaves for the
  // invoice, so the token is not lost if the buyer never comes back through
  // the success redirect. null if NOWPayments returned no usable ID.
  return respondJson(req, res, 200, { invoiceUrl, invoiceId: npId(invoice.id), orderId });
}

// GET /api/claim?paymentId=…&orderId=… (or ?invoiceId=…&orderId=…).
// The order ID is the secret /api/checkout handed to the buyer: a payment or
// invoice ID alone never returns a token. Only a payment ID can be re-derived
// from NOWPayments after a restart; an invoice ID is answered from what the
// IPN recorded. A wrong, missing or malformed ID is 404, like an unknown one.
async function handleClaim(req, res, url) {
  if (!allowClaim(getClientIdentity(req))) {
    stats.rejected429 += 1;
    return respondJson(req, res, 429, { ready: false }, { 'Retry-After': '60' });
  }

  const paymentId = url.searchParams.get('paymentId');
  const invoiceId = paymentId === null ? url.searchParams.get('invoiceId') : null;
  const kind = paymentId !== null ? 'payment' : 'invoice';
  const id = paymentId !== null ? paymentId : invoiceId || '';
  const orderId = url.searchParams.get('orderId') || '';
  if (!NP_ID_RE.test(id) || !ORDER_ID_RE.test(orderId)) return respondJson(req, res, 404, { ready: false });
  const tag = orderTag(orderId);
  const key = paymentKey(kind, id);
  const entry = invoices.get(key);

  // The token stays readable for the whole claim window, so a response lost
  // in transit does not cost the buyer their token.
  if (entry) {
    if (!sameTag(entry.orderTag, tag) || !entry.token || entry.claimUntil <= Date.now()) {
      return respondJson(req, res, 404, { ready: false });
    }
    return respondJson(req, res, 200, { ready: true, token: entry.token });
  }

  // Known to be partially paid. A claim by payment ID asks NOWPayments again
  // after a while, in case the "finished" IPN never reached us.
  const note = paymentNotes.get(key);
  if (note && note.expiresAt > Date.now() && sameTag(note.orderTag, tag) &&
      (kind !== 'payment' || note.recheckAt > Date.now())) {
    return respondJson(req, res, 200, { ready: false, status: note.status });
  }

  // Cache miss (not finished yet, IPN not delivered, or we restarted): ask
  // NOWPayments for the payment and re-derive the deterministic token.
  const missKey = paymentKey('miss', `${id}:${orderId}`);
  if (kind !== 'payment' || !PAYMENTS_ENABLED || isRecentClaimMiss(missKey)) {
    return respondJson(req, res, 404, { ready: false });
  }
  const retryS = takeNpBudget('lookup');
  if (retryS > 0) {
    return respondJson(req, res, 503, { ready: false }, { 'Retry-After': String(retryS) });
  }

  let payment;
  try {
    payment = await fetchPayment(id);
  } catch (err) {
    logWarn(`NOWPayments payment lookup failed (${describeLookupError(err)})`);
    return respondJson(req, res, 503, { ready: false }, { 'Retry-After': String(CLAIM_RETRY_AFTER_S) });
  }

  // Not this buyer's payment: indistinguishable from one that does not exist.
  if (!payment || payment.orderId === null || !sameTag(orderTag(payment.orderId), tag)) {
    rememberClaimMiss(missKey);
    return respondJson(req, res, 404, { ready: false });
  }
  if (payment.status === 'partially_paid') {
    rememberPaymentNote(payment, PAYMENT_NOTE_RECHECK_MS);
    return respondJson(req, res, 200, { ready: false, status: payment.status });
  }

  const token = tokenForPayment(payment);
  if (!token) {
    rememberClaimMiss(missKey);
    return respondJson(req, res, 404, { ready: false });
  }
  rememberPayment(payment, token);
  return respondJson(req, res, 200, { ready: true, token });
}

// ---------------------------------------------------------------------------
// HTTP server
// ---------------------------------------------------------------------------

// Coarse on purpose: this is public, and exact counts on a quiet server would
// show when one person connects. Exact numbers are on the internal /metrics.
function level(used, max) {
  if (used >= max) return 'full';
  return used >= max * 0.8 ? 'high' : 'low';
}

// First line "ok" (the container healthcheck greps for it), then how full the
// connection and relay slots are. During a drain the listeners are closed, so
// nothing answers at all.
function respondHealth(req, res) {
  const body = [
    'ok',
    `connections: ${level(totalConns, MAX_TOTAL_CONNS)}`,
    `relay: ${level(countRelayRooms(), MAX_RELAY_ROOMS)}`,
  ].join('\n');
  return respond(req, res, 200, TYPE_TEXT, `${body}\n`, { 'Cache-Control': 'no-store' });
}

// Prometheus text format: aggregates only, nothing about any client or room.
function metricsText() {
  const lines = [];
  const metric = (name, type, help, value) => {
    lines.push(`# HELP darkp2p_${name} ${help}`, `# TYPE darkp2p_${name} ${type}`, `darkp2p_${name} ${value}`);
  };
  metric('up_seconds', 'gauge', 'Seconds since the process started.', Math.floor((Date.now() - startedAt) / 1000));
  metric('connections', 'gauge', 'Open WebSocket connections.', totalConns);
  metric('connections_max', 'gauge', 'MAX_TOTAL_CONNS.', MAX_TOTAL_CONNS);
  metric('rooms', 'gauge', 'Rooms with at least one peer.', rooms.size);
  metric('relay_rooms', 'gauge', 'Rooms with the WebSocket relay active.', countRelayRooms());
  metric('relay_rooms_max', 'gauge', 'MAX_RELAY_ROOMS.', MAX_RELAY_ROOMS);
  metric('relay_bytes_total', 'counter', 'Bytes relayed.', totals.relayBytes + stats.relayBytes);
  metric('rejected_429_total', 'counter', 'Requests and upgrades refused by a rate limit.', totals.rejected429 + stats.rejected429);
  metric('relay_stalls_total', 'counter', 'Receivers closed for not reading.', totals.stalls + stats.stalls);
  metric('onion_proxy_rejected_total', 'counter', 'Onion connections without a valid PROXY line.', totals.proxyRejected + stats.proxyRejected);
  metric('tracked_clients', 'gauge', 'Client buckets in the connection limiter.', ipState.size);
  metric('relay_usage_clients', 'gauge', 'Client buckets with relay bytes in the window.', relayUsage.size);
  metric('pending_invoices', 'gauge', 'Invoices and payments remembered for claims.', invoices.size);
  return `${lines.join('\n')}\n`;
}

const metricsServer = METRICS_PORT > 0
  ? http.createServer((req, res) => {
    if ((req.method === 'GET' || req.method === 'HEAD') && req.url === '/metrics') {
      return respond(req, res, 200, 'text/plain; version=0.0.4; charset=utf-8', metricsText(), { 'Cache-Control': 'no-store' });
    }
    return respond(req, res, 404, TYPE_TEXT, 'Not Found');
  })
  : null;

async function handleRequest(req, res) {
  let url;
  try {
    url = new URL(req.url || '/', 'http://localhost');
  } catch {
    return respond(req, res, 400, TYPE_TEXT, 'Bad Request', { Connection: 'close' });
  }

  const { pathname } = url;
  const isRead = req.method === 'GET' || req.method === 'HEAD';

  const page = pathname === '/' ? indexPage : staticPages.get(pathname);
  if (isRead && page) {
    const extra = ONION_HOST && !isOnionSocket(req)
      ? { 'Onion-Location': `http://${ONION_HOST}${pathname}` }
      : undefined;
    return respondPage(req, res, 200, page, extra);
  }
  // One URL per page: "/security/" moves to "/security".
  if (isRead && pathname.length > 1 && pathname.endsWith('/') && staticPages.has(pathname.slice(0, -1))) {
    return respond(req, res, 301, TYPE_TEXT, 'Moved Permanently', {
      Location: `${pathname.slice(0, -1)}${url.search}`,
    });
  }
  const asset = isRead ? assets.get(pathname) : undefined;
  if (asset) return respond(req, res, 200, asset.type, asset.body, ASSET_HEADERS);
  if (isRead && pathname === '/health') return respondHealth(req, res);
  if (isRead && pathname === '/robots.txt') return respond(req, res, 200, TYPE_TEXT, robotsTxt);
  if (isRead && pathname === '/sitemap.xml') return respond(req, res, 200, TYPE_XML, sitemapXml);
  if (isRead && pathname === '/api/claim') return await handleClaim(req, res, url);
  if (req.method === 'POST' && pathname === '/api/checkout') return await handleCheckout(req, res);
  if (req.method === 'POST' && pathname === '/webhook/nowpayments') return await handleNowPaymentsWebhook(req, res);

  return respondNotFound(req, res);
}

function onRequest(req, res) {
  handleRequest(req, res).catch((err) => {
    logError('Request handler failed', err);
    if (res.headersSent) res.destroy();
    else respond(req, res, 500, TYPE_TEXT, 'Internal Server Error', { Connection: 'close' });
  });
}

function createListener() {
  // Header and request timeouts are enforced by a check every
  // connectionsCheckingInterval (Node's default 30 s would let a 15 s header
  // limit run to 45 s).
  const srv = http.createServer({ connectionsCheckingInterval: 5_000 }, onRequest);
  srv.headersTimeout = 15_000;
  srv.requestTimeout = 30_000;
  srv.keepAliveTimeout = 5_000;
  return srv;
}

const server = createListener();
const onionServer = ONION_PORT > 0 ? createListener() : null;
const listeners = onionServer ? [server, onionServer] : [server];

// Reads the PROXY protocol v1 line tor puts before each onion connection:
// "PROXY TCP6 <circuit address> <dst> <sport> <dport>\r\n". Only the source
// address matters: it encodes the circuit. Calls back with (circuit, rest), or
// with null when the line is missing or malformed (the caller drops the
// connection: with the option on, every connection must carry it).
function readProxyHeader(socket, done) {
  let buf = Buffer.alloc(0);
  let finished = false;
  const finish = (circuit, rest) => {
    if (finished) return;
    finished = true;
    clearTimeout(timer);
    socket.removeListener('data', onData);
    socket.removeListener('end', onFail);
    done(circuit, rest);
  };
  const onFail = () => finish(null, null);
  const timer = setTimeout(onFail, PROXY_HEADER_TIMEOUT_MS);
  function onData(chunk) {
    buf = Buffer.concat([buf, chunk]);
    const end = buf.indexOf('\r\n');
    if (end === -1) {
      if (buf.length >= PROXY_HEADER_MAX) onFail();
      return;
    }
    if (end + 2 > PROXY_HEADER_MAX) return onFail();
    const parts = buf.subarray(0, end).toString('latin1').split(' ');
    const rest = buf.subarray(end + 2);
    if (parts[0] !== 'PROXY') return onFail();
    // UNKNOWN: a valid line with no addresses. The client is then the shared onion bucket.
    if (parts[1] === 'UNKNOWN') return finish('', rest);
    if (parts.length !== 6 || !['TCP4', 'TCP6'].includes(parts[1]) || net.isIP(parts[2]) === 0) return onFail();
    finish(parts[2].toLowerCase(), rest);
  }
  socket.on('data', onData);
  socket.once('end', onFail);
}

// With ONION_PROXY_PROTOCOL the onion port is a plain TCP listener that
// strips the PROXY line and hands the socket to the onion HTTP server.
const onionTcp = onionServer && ONION_PROXY_PROTOCOL
  ? net.createServer((socket) => {
    socket.on('error', () => {});
    readProxyHeader(socket, (circuit, rest) => {
      if (circuit === null) {
        stats.proxyRejected += 1;
        socket.destroy();
        return;
      }
      socket.onionCircuit = circuit || null;
      if (rest.length) socket.unshift(rest);
      onionServer.emit('connection', socket);
    });
  })
  : null;
// The onion HTTP server never listens itself: onionTcp listens for it. Node
// starts the checks behind headersTimeout and requestTimeout on 'listening',
// so pass that on, or slow and unfinished onion requests would never time out.
if (onionTcp) onionTcp.on('listening', () => onionServer.emit('listening'));

// ---------------------------------------------------------------------------
// WebSocket signaling and relay
// ---------------------------------------------------------------------------

const rooms = new Map(); // roomId -> { peers: Set<WebSocket>, isPro, relayActive, relayBytes }

const wss = new WebSocketServer({ noServer: true, maxPayload: MAX_WS_PAYLOAD });

function isOriginAllowed(req) {
  const origin = req.headers.origin;
  if (typeof origin !== 'string') return false;
  const normalized = origin.toLowerCase();
  if (ALLOWED_ORIGINS.has(normalized)) return true;
  // Same-origin page (onion mirror, localhost during development): a browser
  // cannot forge Origin or Host, so a cross-site page never matches.
  const host = req.headers.host;
  if (typeof host !== 'string' || !host) return false;
  try {
    return new URL(normalized).host === host.toLowerCase();
  } catch {
    return false;
  }
}

function rejectUpgrade(socket, status) {
  const reason = http.STATUS_CODES[status];
  socket.once('finish', () => socket.destroy());
  socket.end(
    `HTTP/1.1 ${status} ${reason}\r\n` +
      'Connection: close\r\n' +
      'Content-Type: text/plain\r\n' +
      `Content-Length: ${Buffer.byteLength(reason)}\r\n\r\n${reason}`
  );
}

function onUpgrade(req, socket, head) {
  // Present from the first moment so a reset during rejection cannot crash us.
  socket.on('error', () => {});

  let pathname;
  try {
    pathname = new URL(req.url || '/', 'http://localhost').pathname;
  } catch {
    return rejectUpgrade(socket, 400);
  }
  if (pathname !== '/') return rejectUpgrade(socket, 404);
  if (!isOriginAllowed(req)) return rejectUpgrade(socket, 403);

  const client = getClientIdentity(req);
  if (!allowConnection(client)) {
    stats.rejected429 += 1;
    return rejectUpgrade(socket, 429);
  }

  // Tied to the TCP socket, so the slot is returned exactly once however the
  // connection ends (failed handshake, clean close, terminate, reset).
  socket.once('close', () => releaseConnection(client));

  wss.handleUpgrade(req, socket, head, (ws) => {
    ws.client = client;
    wss.emit('connection', ws, req);
  });
}

for (const srv of listeners) srv.on('upgrade', onUpgrade);

function sendJson(ws, obj) {
  if (ws.readyState !== WebSocket.OPEN) return;
  if (ws.bufferedAmount > SIGNAL_QUEUE_CAP) {
    // Not reading: a graceful close could not complete either, so terminate
    // and free the queue now. 'close' then runs cleanupSocket as usual.
    stats.stalls += 1;
    ws.terminate();
    return;
  }
  ws.send(JSON.stringify(obj));
}

function otherPeer(room, ws) {
  for (const peer of room.peers) {
    if (peer !== ws) return peer;
  }
  return null;
}

// A sender is paused while it is over its byte rate or while the receiver's
// outbound queue is full. Pausing stops reading its TCP socket, which pushes
// the backpressure all the way to the sending browser.
function updatePause(ws) {
  if (ws.readyState !== WebSocket.OPEN) return;
  const shouldPause = ws.throttleTimer !== null || ws.backpressured;
  if (shouldPause && !ws.isPaused) ws.pause();
  else if (!shouldPause && ws.isPaused) ws.resume();
}

function setBackpressured(ws, value) {
  if (ws.backpressured === value) return;
  ws.backpressured = value;
  ws.backpressuredSince = value ? Date.now() : 0;
}

function chargeRelayBudget(ws, bytes, rate) {
  const now = Date.now();
  if (ws.bucketAt === 0) ws.bucket = rate; // first relayed frame: start with a full bucket
  else ws.bucket = Math.min(rate, ws.bucket + ((now - ws.bucketAt) / 1000) * rate);
  ws.bucketAt = now;
  ws.bucket -= bytes;

  if (ws.bucket < 0 && ws.throttleTimer === null) {
    const waitMs = Math.max(MIN_THROTTLE_MS, Math.ceil((-ws.bucket / rate) * 1000));
    ws.throttleTimer = setTimeout(() => {
      ws.throttleTimer = null;
      updatePause(ws);
    }, waitMs);
    updatePause(ws);
  }
}

function countControlMessage(ws) {
  const now = Date.now();
  if (now - ws.msgWindowStart >= MSG_WINDOW_MS) {
    ws.msgWindowStart = now;
    ws.msgCount = 0;
  }
  ws.msgCount += 1;
  if (ws.msgCount > MAX_MSGS_PER_WINDOW) {
    ws.close(1008, 'Message rate limit exceeded');
    return false;
  }
  return true;
}

// Tells both peers, once per pairing, that the room's relay budget is spent.
function notifyRelayLimit(room) {
  if (room.limitNotified) return;
  room.limitNotified = true;
  for (const peer of room.peers) sendJson(peer, { type: 'error', reason: 'relay-limit-exceeded' });
}

function handleRelayFrame(ws, data) {
  const room = ws.room;
  if (!room || room.peers.size !== 2 || !room.relayActive) {
    // Not relayable: treat it as a control message so junk cannot be flooded.
    countControlMessage(ws);
    return;
  }

  const peer = otherPeer(room, ws);
  if (!peer || peer.readyState !== WebSocket.OPEN) return;

  const rate = room.isPro ? RELAY_RATE_PRO : RELAY_RATE_FREE;
  const cap = room.isPro ? RELAY_CAP_PRO : RELAY_CAP_FREE;
  const now = Date.now();
  const metered = !room.isPro && meteredClient(ws);
  if (room.relayBytes + data.length > cap || (metered && relayUsed(ws.client.key, now) + data.length > RELAY_CLIENT_FREE)) {
    // Over the room's cap: drop the frame and tell both peers once per
    // pairing. The socket stays open (closing it only makes the client
    // reconnect and try again), but dropped frames are still paced at the
    // relay rate, and a sender that ignores the notice is closed.
    notifyRelayLimit(room);
    ws.overCapBytes += data.length;
    if (ws.overCapBytes > RELAY_OVERCAP_ALLOWANCE) {
      ws.close(1008, 'relay-limit-exceeded');
      return;
    }
    chargeRelayBudget(ws, data.length, rate);
    return;
  }
  room.relayBytes += data.length;
  room.relayLastAt = now;
  stats.relayBytes += data.length;
  if (metered) chargeRelayUsage(ws, data.length, now);

  peer.send(data, { binary: true }, (err) => {
    if (err) return;
    // Bytes reaching the receiver prove it is alive even when its pongs are
    // stuck behind queued data on a slow link.
    peer.isAlive = true;
    if (ws.backpressured && peer.bufferedAmount <= RELAY_LOW_WATER) {
      setBackpressured(ws, false);
      updatePause(ws);
    }
  });

  if (!ws.backpressured && peer.bufferedAmount > RELAY_HIGH_WATER) {
    setBackpressured(ws, true);
    updatePause(ws);
  }
  chargeRelayBudget(ws, data.length, rate);
}

function isObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function optional(value, type) {
  return value === null || value === undefined || typeof value === type;
}

// Rebuild signaling messages from known fields only; anything else a peer
// attaches is dropped rather than forwarded.
function sanitizeSignal(msg) {
  if (msg.type === 'offer' || msg.type === 'answer') {
    const desc = msg[msg.type];
    if (!isObject(desc) || typeof desc.sdp !== 'string') return null;
    return { type: msg.type, [msg.type]: { type: msg.type, sdp: desc.sdp } };
  }

  if (msg.type === 'candidate') {
    const c = msg.candidate;
    if (
      !isObject(c) ||
      typeof c.candidate !== 'string' ||
      !optional(c.sdpMid, 'string') ||
      !optional(c.sdpMLineIndex, 'number') ||
      !optional(c.usernameFragment, 'string')
    ) {
      return null;
    }
    return {
      type: 'candidate',
      candidate: {
        candidate: c.candidate,
        sdpMid: c.sdpMid ?? null,
        sdpMLineIndex: c.sdpMLineIndex ?? null,
        usernameFragment: c.usernameFragment ?? null,
      },
    };
  }

  if (msg.type === 'ws-fallback') return { type: 'ws-fallback' };
  return null;
}

function handleJoin(ws, msg) {
  clearJoinTimer(ws);
  if (ws.room) return;
  if (typeof msg.room !== 'string' || !ROOM_ID_RE.test(msg.room)) {
    sendJson(ws, { type: 'error', reason: 'invalid-room' });
    return;
  }

  const roomId = msg.room.toLowerCase();
  let room = rooms.get(roomId);
  if (room && room.peers.size >= 2) {
    sendJson(ws, { type: 'full' });
    return;
  }
  if (!room) {
    room = { peers: new Set(), isPro: false, relayActive: false, relayBytes: 0, relayLastAt: 0, limitNotified: false };
    rooms.set(roomId, room);
  }

  ws.isPro = verifyProToken(msg.token);
  room.peers.add(ws);
  ws.room = room;
  ws.roomId = roomId;

  ws.candidateCount = 0;
  ws.sdpCount = 0;
  if (room.peers.size !== 2) return;

  // New pairing: both peers start a fresh ICE candidate and SDP budget.
  for (const peer of room.peers) {
    peer.candidateCount = 0;
    peer.sdpCount = 0;
    peer.overCapBytes = 0;
  }
  room.isPro = [...room.peers].some((p) => p.isPro);
  room.relayActive = false;
  room.limitNotified = false;
  const turnEnabled = room.isPro && TURN_ENABLED;
  const iceServers = getIceServers(turnEnabled);
  const wsRelayCap = room.isPro ? RELAY_CAP_PRO : RELAY_CAP_FREE;

  for (const peer of room.peers) {
    sendJson(peer, {
      type: 'ready',
      initiator: peer === ws,
      iceServers,
      turnEnabled,
      relayEnabled: turnEnabled, // deprecated alias of turnEnabled for older clients
      wsRelayCap,
      wsRelayRemaining: relayRemaining(room),
    });
  }
}

function handleControlMessage(ws, data) {
  if (!countControlMessage(ws)) return;

  let msg;
  try {
    msg = JSON.parse(data.toString('utf8'));
  } catch {
    return;
  }
  if (!isObject(msg) || typeof msg.type !== 'string') return;

  if (msg.type === 'join') {
    handleJoin(ws, msg);
    return;
  }

  const room = ws.room;
  if (!room || room.peers.size !== 2) return;

  const clean = sanitizeSignal(msg);
  if (!clean) return;

  if (clean.type === 'candidate') {
    const c = clean.candidate;
    const size =
      Buffer.byteLength(c.candidate) +
      Buffer.byteLength(c.sdpMid ?? '') +
      Buffer.byteLength(c.usernameFragment ?? '');
    if (size > MAX_CANDIDATE_BYTES) {
      ws.close(1008, 'candidate-too-large');
      return;
    }
    ws.candidateCount += 1;
    if (ws.candidateCount > MAX_CANDIDATES_PER_PEER) {
      ws.close(1008, 'too-many-candidates');
      return;
    }
  }

  if (clean.type === 'offer' || clean.type === 'answer') {
    if (Buffer.byteLength(clean[clean.type].sdp) > MAX_SDP_BYTES) {
      ws.close(1008, 'sdp-too-large');
      return;
    }
    ws.sdpCount += 1;
    if (ws.sdpCount > MAX_SDP_PER_PEER) {
      ws.close(1008, 'too-many-sdp');
      return;
    }
  }

  if (clean.type === 'ws-fallback' && !room.relayActive) {
    if (relayRemaining(room) < RELAY_MIN_REMAINING) {
      // Budget spent: no relay and no slot. The peer still learns that this
      // side wanted the relay, and both are told why there is none.
      sendJson(otherPeer(room, ws), clean);
      notifyRelayLimit(room);
      return;
    }
    // The same answer as a full server: clients retry it later.
    if (countRelayRooms() >= MAX_RELAY_ROOMS || relayRoomsOfClients(room) >= MAX_RELAY_ROOMS_PER_CLIENT) {
      sendJson(ws, { type: 'error', reason: 'relay-busy' });
      return;
    }
    room.relayActive = true;
    room.relayLastAt = Date.now();
  }
  sendJson(otherPeer(room, ws), clean);
}

function countRelayRooms() {
  let n = 0;
  for (const room of rooms.values()) if (room.relayActive) n += 1;
  return n;
}

// Bytes each client bucket sent through free relay rooms, in hourly slots of a
// rolling window. Capped at MAX_TRACKED_CLIENTS buckets, oldest first.
const relayUsage = new Map(); // clientKey -> { slots: Float64Array, lastHour }

const meteredClient = (ws) => RELAY_CLIENT_FREE > 0 && ws.client && !ws.client.isOnion;

function usageOf(key, now, create) {
  let u = relayUsage.get(key);
  if (!u) {
    if (!create) return null;
    if (relayUsage.size >= MAX_TRACKED_CLIENTS) {
      // Drop a bucket whose window has emptied if there is one, else the oldest.
      // Refusing instead would let one holder of many addresses (an IPv6 /48
      // has 65,536 /64s) deny free relay to everyone for a whole window; the
      // per-room cap and the relay-room limits still apply to an evicted bucket.
      const hour = Math.floor(now / HOUR_MS);
      let victim = relayUsage.keys().next().value;
      for (const [k, old] of relayUsage) {
        if (hour - old.lastHour >= RELAY_CLIENT_WINDOW_H) { victim = k; break; }
      }
      relayUsage.delete(victim);
    }
    u = { slots: new Float64Array(RELAY_CLIENT_WINDOW_H), lastHour: Math.floor(now / HOUR_MS) };
    relayUsage.set(key, u);
  }
  // Clear the slots of the hours that passed since the last update.
  const hour = Math.floor(now / HOUR_MS);
  for (let h = u.lastHour + 1; h <= hour && h <= u.lastHour + RELAY_CLIENT_WINDOW_H; h++) u.slots[h % RELAY_CLIENT_WINDOW_H] = 0;
  u.lastHour = Math.max(u.lastHour, hour);
  return u;
}

function relayUsed(key, now) {
  const u = usageOf(key, now, false);
  if (!u) return 0;
  let sum = 0;
  for (const v of u.slots) sum += v;
  return sum;
}

function chargeRelayUsage(ws, bytes, now) {
  const u = usageOf(ws.client.key, now, true);
  u.slots[Math.floor(now / HOUR_MS) % RELAY_CLIENT_WINDOW_H] += bytes;
}

// What the room may still relay: its own cap, and in a free room also what
// each metered peer's bucket has left in the window.
function relayRemaining(room, now = Date.now()) {
  let left = (room.isPro ? RELAY_CAP_PRO : RELAY_CAP_FREE) - room.relayBytes;
  if (!room.isPro) {
    for (const peer of room.peers) {
      if (meteredClient(peer)) left = Math.min(left, RELAY_CLIENT_FREE - relayUsed(peer.client.key, now));
    }
  }
  return Math.max(0, left);
}

// The most active relay rooms that any one clearnet client of [room] already
// holds: each peer's bucket is counted on its own, so two peers are not
// refused for rooms that only one of them is in. Onion clients are exempt.
// This limit applies whether or not relay bytes are metered.
function relayRoomsOfClients(room) {
  const keyOf = (p) => (p.client && !p.client.isOnion ? p.client.key : null);
  let most = 0;
  for (const key of new Set([...room.peers].map(keyOf).filter(Boolean))) {
    let n = 0;
    for (const other of rooms.values()) {
      if (other !== room && other.relayActive && [...other.peers].some((p) => keyOf(p) === key)) n += 1;
    }
    most = Math.max(most, n);
  }
  return most;
}

function leaveRoom(ws) {
  const room = ws.room;
  if (!room) return;

  room.peers.delete(ws);
  room.relayActive = false;
  ws.room = null;

  for (const peer of room.peers) {
    // The peer may have been paused waiting on this socket's queue.
    setBackpressured(peer, false);
    peer.candidateCount = 0;
    peer.sdpCount = 0;
    peer.overCapBytes = 0;
    updatePause(peer);
    sendJson(peer, { type: 'peer-left' });
  }

  if (room.peers.size === 0 && rooms.get(ws.roomId) === room) rooms.delete(ws.roomId);
  ws.roomId = null;
}

function clearJoinTimer(ws) {
  if (ws.joinTimer === null) return;
  clearTimeout(ws.joinTimer);
  ws.joinTimer = null;
}

function cleanupSocket(ws) {
  if (ws.cleanedUp) return;
  ws.cleanedUp = true;
  clearJoinTimer(ws);
  if (ws.throttleTimer !== null) {
    clearTimeout(ws.throttleTimer);
    ws.throttleTimer = null;
  }
  leaveRoom(ws);
}

wss.on('connection', (ws) => {
  ws.isAlive = true;
  ws.room = null;
  ws.roomId = null;
  ws.isPro = false;
  ws.msgCount = 0;
  ws.msgWindowStart = Date.now();
  ws.cleanedUp = false;
  ws.backpressured = false;
  ws.backpressuredSince = 0;
  ws.candidateCount = 0;
  ws.sdpCount = 0;
  ws.overCapBytes = 0;
  ws.throttleTimer = null;
  ws.bucket = 0;
  ws.bucketAt = 0;
  // Until the first join message, whatever it asks for.
  ws.joinTimer = setTimeout(() => {
    ws.joinTimer = null;
    ws.close(1008, 'join-timeout');
  }, JOIN_TIMEOUT_MS);

  ws.on('pong', () => {
    ws.isAlive = true;
  });

  ws.on('message', (data, isBinary) => {
    if (ws.readyState !== WebSocket.OPEN) return;
    ws.isAlive = true;
    try {
      if (isBinary) handleRelayFrame(ws, data);
      else handleControlMessage(ws, data);
    } catch (err) {
      logError('Message handler failed', err);
      ws.close(1011, 'Internal error');
    }
  });

  ws.on('close', () => cleanupSocket(ws));
  ws.on('error', () => cleanupSocket(ws));
});

wss.on('error', (err) => logError('WebSocket server error', err));

// ---------------------------------------------------------------------------
// Timers
// ---------------------------------------------------------------------------

// The sender is paused on a receiver that has not drained for RELAY_STALL_MS:
// the receiver is alive but not reading, so close it and free its queue.
function checkRelayStall(ws, now) {
  if (!ws.backpressured || now - ws.backpressuredSince <= RELAY_STALL_MS) return;
  const peer = ws.room ? otherPeer(ws.room, ws) : null;
  if (!peer || peer.readyState !== WebSocket.OPEN) return;
  const notice = { type: 'error', reason: 'relay-stalled' };
  stats.stalls += 1;
  sendJson(ws, notice);
  sendJson(peer, notice);
  peer.close(1008, 'relay-stalled');
}

// Frees the relay slot of a room that has relayed nothing for RELAY_IDLE_MS.
// Both peers are told, and either can ask for the relay again (ws-fallback).
function expireIdleRelays(now) {
  for (const room of rooms.values()) {
    if (!room.relayActive || now - room.relayLastAt <= RELAY_IDLE_MS) continue;
    room.relayActive = false;
    for (const peer of room.peers) {
      // A sender paused on the relay has nothing left to wait for.
      setBackpressured(peer, false);
      updatePause(peer);
      sendJson(peer, { type: 'error', reason: 'relay-idle' });
    }
  }
}

const heartbeat = setInterval(() => {
  const now = Date.now();
  expireIdleRelays(now);
  for (const ws of wss.clients) {
    // A paused socket is one we chose not to read; its pongs cannot arrive.
    // It resumes as soon as its peer drains or leaves, then is checked again.
    if (ws.isPaused) {
      checkRelayStall(ws, now);
      continue;
    }

    if (!ws.isAlive) {
      cleanupSocket(ws);
      ws.terminate();
      continue;
    }
    ws.isAlive = false;
    if (ws.readyState === WebSocket.OPEN) ws.ping(() => {});
  }
}, HEARTBEAT_MS);

const sweep = setInterval(() => {
  const now = Date.now();

  for (const [key, state] of ipState) {
    state.timestamps = state.timestamps.filter((t) => now - t < CONN_WINDOW_MS);
    if (state.active === 0 && state.timestamps.length === 0) ipState.delete(key);
  }
  for (const [key, entry] of claimHits) {
    if (entry.resetAt <= now) claimHits.delete(key);
  }
  for (const [key, entry] of checkoutHits) {
    if (entry.resetAt <= now) checkoutHits.delete(key);
  }
  for (const [key, entry] of webhookHits) {
    if (entry.resetAt <= now) webhookHits.delete(key);
  }
  for (const [key] of relayUsage) {
    if (relayUsed(key, now) === 0) relayUsage.delete(key);
  }
  for (const [key, expiresAt] of claimMisses) {
    if (expiresAt <= now) claimMisses.delete(key);
  }
  for (const [key, note] of paymentNotes) {
    if (note.expiresAt <= now) paymentNotes.delete(key);
  }
  for (const [key, entry] of invoices) {
    if (entry.forgetAt <= now) invoices.delete(key);
    else if (entry.token && entry.claimUntil <= now) entry.token = null;
  }

  // Counters only, no IDs or per-client data. relayMB/rejected429/stalls
  // cover the interval since the previous line; conns/rooms are current.
  logInfo(
    `stats conns=${totalConns} rooms=${rooms.size} relayRooms=${countRelayRooms()} ` +
      `relayMB=${(stats.relayBytes / MB).toFixed(1)} rejected429=${stats.rejected429} stalls=${stats.stalls}`
  );
  for (const k of Object.keys(stats)) {
    totals[k] += stats[k];
    stats[k] = 0;
  }
}, SWEEP_MS);

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

let shuttingDown = false;

function shutdown(signal) {
  if (shuttingDown) return;
  shuttingDown = true;
  logInfo(`${signal} received, draining`);

  clearInterval(heartbeat);
  clearInterval(sweep);

  // Stop accepting: new connections are refused while the open ones drain.
  // ws v8 does not close WebSockets for us, and server.close() waits for
  // every socket, upgraded ones included.
  const servers = [...listeners, ...(onionTcp ? [onionTcp] : []), ...(metricsServer ? [metricsServer] : [])];
  let open = servers.length;
  const closed = () => {
    open -= 1;
    if (open === 0) process.exit(0);
  };
  for (const srv of servers) {
    if (srv.listening) srv.close(closed);
    else closed();
  }
  for (const srv of listeners) srv.closeIdleConnections();

  // Each room is closed at its own random moment within DRAIN_MS, both peers
  // together, with 1012 (service restart): clients reconnect spread out
  // instead of all at once. A socket not in a room goes at once.
  const byRoom = new Map();
  for (const ws of wss.clients) {
    const group = ws.room || ws;
    if (!byRoom.has(group)) byRoom.set(group, []);
    byRoom.get(group).push(ws);
  }
  for (const [group, sockets] of byRoom) {
    const delay = group.peers && DRAIN_MS > 0 ? Math.floor(Math.random() * DRAIN_MS) : 0;
    setTimeout(() => {
      for (const ws of sockets) {
        if (ws.isPaused) ws.resume();
        ws.close(1012, 'Server restarting');
      }
    }, delay).unref();
  }
  wss.close();

  setTimeout(() => {
    for (const ws of wss.clients) ws.terminate();
    for (const srv of listeners) srv.closeAllConnections();
  }, DRAIN_MS + SHUTDOWN_HARD_MS / 2).unref();
  setTimeout(() => process.exit(0), DRAIN_MS + SHUTDOWN_HARD_MS).unref();
}

process.on('SIGTERM', () => shutdown('SIGTERM'));
process.on('SIGINT', () => shutdown('SIGINT'));

process.on('uncaughtException', (err) => {
  logError('Uncaught exception', err);
  process.exit(1);
});
process.on('unhandledRejection', (reason) => {
  logError('Unhandled rejection', reason);
  process.exit(1);
});

server.on('error', (err) => {
  logError('HTTP server error', err);
  process.exit(1);
});
if (onionServer) {
  onionServer.on('error', (err) => {
    logError('Onion HTTP server error', err);
    process.exit(1);
  });
}
if (onionTcp) {
  onionTcp.on('error', (err) => {
    logError('Onion listener error', err);
    process.exit(1);
  });
}

let pendingListeners = listeners.length;
function onListening() {
  pendingListeners -= 1;
  if (pendingListeners > 0) return;
  logInfo(
    `Signaling node listening on :${PORT}` +
      `${onionServer ? ` and onion :${ONION_PORT}` : ''} ` +
      `(turn=${TURN_ENABLED ? 'on' : 'off'}, pro=${PRO_TOKEN_SECRET ? 'on' : 'off'}, ` +
      `onion=${ONION_HOST ? 'on' : 'off'}, payments=${PAYMENTS_ENABLED ? 'on' : 'off'}, ` +
      `relay cap=${RELAY_CAP_FREE / MB}/${RELAY_CAP_PRO / MB} MB` +
      `${onionTcp ? ', onion circuits=on' : ''}${metricsServer ? `, metrics=127.0.0.1:${METRICS_PORT}` : ''})`
  );
}
server.listen(PORT, onListening);
if (onionTcp) onionTcp.listen(ONION_PORT, onListening);
else if (onionServer) onionServer.listen(ONION_PORT, onListening);
if (metricsServer) {
  pendingListeners += 1;
  metricsServer.on('error', (err) => {
    logError('Metrics server error', err);
    process.exit(1);
  });
  metricsServer.listen(METRICS_PORT, '127.0.0.1', onListening);
}
