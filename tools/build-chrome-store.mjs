#!/usr/bin/env node
// Chrome Web Store build: dist/chrome-store/, same files without the manifest `key`.
// The store refuses `key` and assigns its own ID; zcall-web --install allows both
// that ID and the one fixed by `key` (unpacked installs).
//
//   node tools/build-chrome-store.mjs   then zip dist/chrome-store/ and upload it
import { cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const src = join(root, 'extension');
const out = join(root, 'dist', 'chrome-store');

rmSync(out, { recursive: true, force: true });
mkdirSync(out, { recursive: true });
cpSync(src, out, { recursive: true });

const m = JSON.parse(readFileSync(join(src, 'manifest.json'), 'utf8'));
delete m.key;
writeFileSync(join(out, 'manifest.json'), JSON.stringify(m, null, 2) + '\n');
console.log(`Chrome Web Store build: ${out}`);
