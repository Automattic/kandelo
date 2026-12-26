// The reproduction of repro.html for Bun; nothing here comes from Kandelo.
// Run: `bun repro.mjs`. The last line printed is
// `REPRO-VERDICT {"verdict":...,"details":...}`.
//
// Bun has the web Worker, Blob and WebAssembly APIs the page uses, so this
// runs the page's own script. It supplies only what a page has and Bun does
// not: a query string, a place to print, and cross-origin isolation, which
// Bun does not need for shared memory.
import { readFileSync } from 'node:fs';

const page = readFileSync(new URL('repro.html', import.meta.url), 'utf8');
const script = page.slice(page.indexOf('<script>') + '<script>'.length, page.lastIndexOf('</script>'));

globalThis.window = globalThis;
globalThis.crossOriginIsolated = true;
globalThis.location = { search: process.argv[2] ?? '' };
globalThis.document = { getElementById: () => ({ textContent: '' }) };
Object.defineProperty(globalThis, '__reproVerdict', {
  set(verdict) {
    console.log(`REPRO-VERDICT ${JSON.stringify(verdict)}`);
    setTimeout(() => process.exit(0), 0);
  },
});
(0, eval)(script);
