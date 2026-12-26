import { createServer, type ServerResponse } from "node:http";
import { pipeline } from "node:stream/promises";

const fixtureResponseHeaders = new Set([
  "access-control-allow-headers", "access-control-allow-methods", "access-control-allow-origin",
  "cache-control", "connection", "content-encoding", "content-length", "cross-origin-resource-policy",
  "keep-alive", "set-cookie", "te", "trailer", "transfer-encoding", "upgrade",
]);

// DOM and Node declare different BYOB overloads on ReadableStream. Bridge
// their shared chunk protocol instead of casting the entire stream: pipeline
// still pulls incrementally, and early termination cancels the exact reader.
async function* responseChunks(body: ReadableStream<Uint8Array>): AsyncIterable<Uint8Array> {
  const reader = body.getReader();
  let complete = false;
  try {
    while (true) {
      const chunk = await reader.read();
      if (chunk.done) { complete = true; return; }
      yield chunk.value;
    }
  } finally {
    try {
      if (!complete) await reader.cancel();
    } finally {
      reader.releaseLock();
    }
  }
}

export interface PersistentImageSource {
  readonly url: string;
  disableImage(): void;
  enableImage(): void;
  observations(): { imageRequests: number; refusedImageRequests: number };
  close(): Promise<void>;
}

export async function startPersistentImageSource(
  imageUrl: string,
  headers?: Record<string, string>,
): Promise<PersistentImageSource> {
  const source = new URL(imageUrl);
  if (source.protocol !== "http:" && source.protocol !== "https:") {
    throw new Error("persistent image test source must use HTTP or HTTPS");
  }
  let enabled = true;
  let imageRequests = 0;
  let refusedImageRequests = 0;
  const pending = new Set<AbortController>();
  let closing: Promise<void> | undefined;
  const allowImageRequest = (response: ServerResponse): boolean => {
    imageRequests++;
    if (enabled) return true;
    refusedImageRequests++;
    response.writeHead(503).end("The persistent computer's installation image is unavailable");
    return false;
  };
  const server = createServer(async (request, response) => {
    response.setHeader("Access-Control-Allow-Origin", "*");
    response.setHeader("Access-Control-Allow-Methods", "GET, HEAD, OPTIONS");
    response.setHeader("Access-Control-Allow-Headers", request.headers["access-control-request-headers"] ?? "*");
    response.setHeader("Cross-Origin-Resource-Policy", "cross-origin");
    response.setHeader("Cache-Control", "no-store");
    if (request.method === "OPTIONS") { response.writeHead(204).end(); return; }
    if (request.method !== "GET" && request.method !== "HEAD") { response.writeHead(405).end(); return; }
    const requested = new URL(request.url ?? "/", "http://127.0.0.1");
    const isImagePath = requested.pathname === source.pathname;
    // Vite can serve a JavaScript URL module at the same path as the image.
    // A service worker may fetch it with the same destination as a disk read.
    const urlImport = isImagePath && requested.searchParams.get("import") === ""
      && requested.searchParams.get("url") === "";
    if (isImagePath && !urlImport && !allowImageRequest(response)) return;
    const upstream = new URL(source);
    upstream.pathname = requested.pathname;
    upstream.search = requested.search;
    const controller = new AbortController();
    pending.add(controller);
    response.once("close", () => controller.abort());
    try {
      const upstreamHeaders = new Headers(headers);
      // Vite uses Accept to distinguish a stylesheet link from a CSS module import.
      if (request.headers.accept !== undefined) upstreamHeaders.set("Accept", request.headers.accept);
      const result = await fetch(upstream, {
        method: request.method, headers: upstreamHeaders, redirect: "error", signal: controller.signal,
      });
      if (urlImport && !/^(?:application|text)\/javascript(?:;|$)/i.test(result.headers.get("Content-Type") ?? "")
        && !allowImageRequest(response)) {
        await result.body?.cancel();
        return;
      }
      result.headers.forEach((value, name) => {
        if (!fixtureResponseHeaders.has(name)) response.setHeader(name, value);
      });
      const encoding = result.headers.get("Content-Encoding");
      const length = result.headers.get("Content-Length");
      if (length !== null && (encoding === null || encoding === "identity")) response.setHeader("Content-Length", length);
      response.writeHead(result.status);
      if (result.body === null || request.method === "HEAD") {
        await result.body?.cancel();
        response.end();
      } else {
        await pipeline(responseChunks(result.body), response);
      }
    } catch (error) {
      if (!response.headersSent) response.writeHead(502).end(String(error));
      else response.destroy(error instanceof Error ? error : new Error(String(error)));
    } finally {
      pending.delete(controller);
    }
  });
  server.maxConnections = 16;
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => { server.off("error", reject); resolve(); });
  });
  const address = server.address();
  if (address === null || typeof address === "string") throw new Error("persistent image test source has no TCP address");
  const exposed = new URL(`http://127.0.0.1:${address.port}`);
  exposed.pathname = source.pathname;
  exposed.search = source.search;
  return {
    url: exposed.href,
    disableImage: () => { enabled = false; },
    enableImage: () => { enabled = true; },
    observations: () => ({ imageRequests, refusedImageRequests }),
    close: () => {
      if (closing !== undefined) return closing;
      for (const controller of pending) controller.abort();
      closing = new Promise<void>((resolve, reject) => {
        server.close(error => error ? reject(error) : resolve());
        server.closeAllConnections();
      });
      return closing;
    },
  };
}
