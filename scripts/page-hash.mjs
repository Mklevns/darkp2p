#!/usr/bin/env node
// Prints the CSP hash of the page's inline script, as server.js computes it
// and as the release notes publish it: 'sha256-<base64>'. Anyone can compare
// it with the Content-Security-Policy header the live site sends.
//
//   node scripts/page-hash.mjs [path/to/index.html]
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

export function pageScriptHash(html) {
  const m = /<script>([\s\S]*?)<\/script\b[^>]*>/i.exec(html);
  if (!m) throw new Error('no plain inline <script> in the page');
  const digest = createHash('sha256').update(m[1].replace(/\r\n?/g, '\n'), 'utf8').digest('base64');
  return `sha256-${digest}`;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const file = process.argv[2] || fileURLToPath(new URL('../public/index.html', import.meta.url));
  console.log(pageScriptHash(readFileSync(file, 'utf8')));
}
