#!/usr/bin/env node
// Firefox build of the extension: dist/firefox/, same files, Firefox manifest.
// extension/manifest.json is the Chrome one (service worker, fixed `key`);
// Firefox MV3 runs the background as an event page (background.scripts) and
// identifies the extension by browser_specific_settings.gecko.id.
//
//   node tools/build-firefox.mjs        then load dist/firefox/manifest.json in about:debugging
import { cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const src = join(root, 'extension');
const out = join(root, 'dist', 'firefox');

rmSync(out, { recursive: true, force: true });
mkdirSync(out, { recursive: true });
cpSync(src, out, { recursive: true });

const m = JSON.parse(readFileSync(join(src, 'manifest.json'), 'utf8'));
delete m.key; // Chrome only: fixes the Chrome extension ID
delete m.minimum_chrome_version;
// a service worker imports native.js / sync.js itself; an event page lists them
m.background = { scripts: ['src/native.js', 'src/sync.js', m.background.service_worker] };
m.browser_specific_settings = { gecko: { id: 'zalo-web-call@local', strict_min_version: '130.0' } };
writeFileSync(join(out, 'manifest.json'), JSON.stringify(m, null, 2) + '\n');
console.log(`Firefox build: ${out}`);
