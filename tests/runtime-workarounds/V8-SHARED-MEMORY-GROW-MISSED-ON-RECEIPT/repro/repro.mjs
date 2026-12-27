// The reproduction of repro.html for Node; nothing here comes from Kandelo.
// Run: `node repro.mjs`. The last line printed is
// `REPRO-VERDICT {"verdict":...,"details":...}`.
//
// This runs the page's own script. It supplies what a page has and Node does
// not: the web Worker API over node:worker_threads, a query string, and a
// place to print.
import { readFileSync } from 'node:fs';

const page = readFileSync(new URL('repro.html', import.meta.url), 'utf8');
const script = page.slice(page.indexOf('<script>') + '<script>'.length, page.lastIndexOf('</script>'));
// In a worker too, which makes workers of its own.
const web = `
globalThis.Blob = class { constructor([source]) { this.source = source; } };
globalThis.URL.createObjectURL = (blob) => blob.source;
globalThis.Worker = class {
  constructor(source) {
    const { Worker } = process.getBuiltinModule('node:worker_threads');
    this.worker = new Worker(globalThis.workerPrelude + source, { eval: true });
    this.worker.on('message', (data) => this.onmessage?.({ data }));
    this.worker.on('error', (error) => this.onerror?.({ message: String(error) }));
  }
  postMessage(data) { this.worker.postMessage(data); }
  terminate() { this.worker.terminate(); }
};`;
const prelude = `${web}
{
  const { parentPort } = process.getBuiltinModule('node:worker_threads');
  globalThis.postMessage = (data) => parentPort.postMessage(data);
  parentPort.on('message', (data) => globalThis.onmessage({ data }));
}
`;
(0, eval)(web);
// Each worker passes the prelude on to those it makes.
globalThis.workerPrelude = `${prelude}globalThis.workerPrelude = ${JSON.stringify(prelude)};
`;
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
