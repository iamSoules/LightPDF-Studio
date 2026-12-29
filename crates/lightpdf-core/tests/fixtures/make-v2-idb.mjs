// Re-creates tests/fixtures/v2-profile*.zip: runs LightPDF Studio 2's IndexedDB code in Chromium
// (Playwright). Usage: node make-v2-idb.mjs <profile dir> <small.pdf> <big.pdf (>64 KB)> [fill]
// then zip <profile>/Default/IndexedDB (without LOCK files).
// Creates a LightPDF Studio 2 database exactly like src/lib/db.ts does, with realistic content.
import { createRequire } from 'node:module';
const { chromium } = createRequire(import.meta.url)('playwright');
import http from 'node:http';
import fs from 'node:fs';
const [,, profile, pdfSmall, pdfBig, fill] = process.argv;
const srv = http.createServer((q, r) => { r.setHeader('content-type','text/html'); r.end('<!doctype html><title>x</title>'); }).listen(0);
const port = srv.address().port;
const ctx = await chromium.launchPersistentContext(profile, { headless: true });
const page = await ctx.newPage();
await page.goto(`http://localhost:${port}/`);
const small = [...fs.readFileSync(pdfSmall)], big = [...fs.readFileSync(pdfBig)];
await page.evaluate(async ({ small, big, fill }) => {
  const db = await new Promise((res, rej) => {
    const r = indexedDB.open('lightpdf-studio', 1);
    r.onupgradeneeded = () => { for (const s of ['docs','files','annots','folders','signatures','kv']) r.result.createObjectStore(s); };
    r.onsuccess = () => res(r.result); r.onerror = () => rej(r.error);
  });
  const put = (store, key, v) => new Promise((res, rej) => { const t = db.transaction(store, 'readwrite'); t.objectStore(store).put(v, key); t.oncomplete = res; t.onerror = () => rej(t.error); });
  const del = (store, key) => new Promise((res) => { const t = db.transaction(store, 'readwrite'); t.objectStore(store).delete(key); t.oncomplete = res; });
  const thumb = 'data:image/jpeg;base64,' + btoa('thumb'.repeat(50));
  await put('folders', 'f1', { id: 'f1', name: 'Verträge', color: '#2f6bd6', createdAt: 1731000000000 });
  await put('docs', 'd1', { id: 'd1', name: 'Kleiner Vertrag', format: 'pdf', size: small.length, pages: 1, addedAt: 1731000000001, openedAt: 1731000500000, lastPage: 0, folderId: 'f1', thumb, starred: true });
  await put('docs', 'd2', { id: 'd2', name: 'Großes Handbuch – Ümlaut', format: 'pdf', size: big.length, pages: 3, addedAt: 1731000000002, openedAt: 0, lastPage: 2, folderId: null, path: '/Users/x/Handbuch.pdf' });
  await put('docs', 'd3', { id: 'd3', name: 'Gelöscht', format: 'pdf', size: 3, pages: 1, addedAt: 1, openedAt: 0, lastPage: 0, folderId: null });
  await put('files', 'd1', new Uint8Array(small).buffer);
  await put('files', 'd2', new Uint8Array(big).buffer);
  await put('files', 'd3', new Uint8Array([1,2,3]).buffer);
  await put('annots', 'd1', [
    { id: 'a1', page: 1, color: '#f6c945', opacity: 1, createdAt: 1731000000100, type: 'highlight', rects: [[72, 715.5, 300.25, 745]], text: 'Hello' },
    { id: 'a2', page: 1, color: '#d64545', opacity: 0.8, createdAt: 1731000000200, type: 'ink', paths: [[[10, 20], [30.5, 40], [50, 60]]], width: 2, author: 'Olli', note: 'Wichtig ✓' },
    { id: 'a3', page: 1, color: '#1f1f1f', opacity: 1, createdAt: 1731000000300, type: 'text', rect: [100, 100, 300, 130], text: 'Grüße\nZeile 2', fontSize: 14, bold: false },
  ]);
  await put('annots', 'd2', []);
  await put('signatures', 's1', { id: 's1', src: 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==', kind: 'signature', createdAt: 1731000000400 });
  await put('signatures', 's2', { id: 's2', src: 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==', kind: 'initials', createdAt: 1731000000500 });
  await put('kv', 'settings', { lang: 'de', theme: 'dark', author: 'Olli', reading: 'sepia', scrollMode: 'vertical', spread: 'none', sort: 'name', view: 'list' });
  // a document deleted later (tombstones), and an overwritten record (newest version wins)
  await del('docs', 'd3'); await del('files', 'd3'); await del('annots', 'd3');
  await put('docs', 'd1', { id: 'd1', name: 'Kleiner Vertrag (neu)', format: 'pdf', size: small.length, pages: 1, addedAt: 1731000000001, openedAt: 1731000900000, lastPage: 0, folderId: 'f1', thumb, starred: true });
  if (fill) {
    // enough data to make LevelDB flush and compact into .ldb tables (like a long-used v2)
    const chunk = 'x'.repeat(40000);
    for (let i = 0; i < 400; i++) await put('kv', 'junk' + i, chunk + i);
    for (let i = 0; i < 400; i++) await del('kv', 'junk' + i);
  }
  db.close();
}, { small, big, fill: !!fill });
await ctx.close();
srv.close();
console.log('done');
