import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";

export function createReproServer() {
  const openTransfers = new Set();
  const abandonedTransfers = new Set();
  return createServer(async (request, response) => {
    const url = new URL(request.url, "http://127.0.0.1");
    const id = url.searchParams.get("id");
    if (url.pathname === "/status") {
      response.writeHead(200, { "Content-Type": "application/json", "Cache-Control": "no-store" });
      response.end(JSON.stringify({
        open: openTransfers.has(id),
        abandoned: abandonedTransfers.has(id),
      }));
      return;
    }
    if (url.pathname === "/stream" && id && request.headers.range === "bytes=0-") {
      openTransfers.add(id);
      // Supply one chunk and wait. Only an early browser disconnect counts.
      const expiry = setTimeout(() => response.destroy(), 20_000);
      expiry.unref();
      const started = Date.now();
      response.once("close", () => {
        clearTimeout(expiry);
        openTransfers.delete(id);
        if (Date.now() - started < 19_000) abandonedTransfers.add(id);
      });
      response.writeHead(206, {
        "Content-Type": "application/octet-stream",
        "Content-Range": "bytes 0-8191/8192",
        "Cache-Control": "no-store",
      });
      response.write(Buffer.alloc(1024, 42));
      return;
    }
    const files = {
      "/": ["./repro.html", "text/html"],
      "/repro.html": ["./repro.html", "text/html"],
      "/worker.js": ["./worker.js", "text/javascript"],
    };
    const entry = Object.hasOwn(files, url.pathname) ? files[url.pathname] : null;
    if (!entry) {
      response.writeHead(404).end();
      return;
    }
    const [file, contentType] = entry;
    response.writeHead(200, {
      "Content-Type": contentType,
      "Cross-Origin-Opener-Policy": "same-origin",
      "Cross-Origin-Embedder-Policy": "require-corp",
      "Cache-Control": "no-store",
    });
    response.end(await readFile(new URL(file, import.meta.url)));
  });
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const server = createReproServer();
  server.listen(0, "127.0.0.1", () => {
    process.stdout.write(`http://127.0.0.1:${server.address().port}/repro.html\n`);
  });
}
