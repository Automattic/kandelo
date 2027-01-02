/**
 * nginx serves static files from a computer, with a master process and two
 * workers that it forks.
 */
import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { createConnection, createServer } from "node:net";
import { resolveBinary, tryResolveBinary } from "../../../../host/src/shared/binary-resolver";
import { NodeComputer } from "../../../../host/src/owner/node/computer";
import { buildImage } from "../../../../host/test/support/shared-library-computer";

const nginxWasmPath = tryResolveBinary("programs/nginx.wasm");
const site = join(import.meta.dirname, "../demo");
const PAGE = "Hello from nginx on WebAssembly!";
const text = (value: string) => new TextEncoder().encode(value);

/** Find a free TCP port by briefly binding to port 0. */
function getFreePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const srv = createServer();
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      const port = typeof addr === "object" && addr ? addr.port : 0;
      srv.close(() => resolve(port));
    });
    srv.on("error", reject);
  });
}

/** Send a raw HTTP request and return the full response. */
function httpGet(
  port: number,
  path: string,
  timeoutMs = 5000,
): Promise<string> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(
      () => reject(new Error("HTTP request timed out")),
      timeoutMs,
    );
    const sock = createConnection({ host: "127.0.0.1", port }, () => {
      sock.write(`GET ${path} HTTP/1.0\r\nHost: localhost\r\n\r\n`);
    });
    let data = "";
    sock.on("data", (chunk) => (data += chunk.toString()));
    sock.on("end", () => {
      clearTimeout(timer);
      resolve(data);
    });
    sock.on("error", (err) => {
      clearTimeout(timer);
      reject(err);
    });
  });
}

/** The first request over the host's network. `whenListening` says that nginx
 * listens; the host opens its own port after that, and tells nobody when. */
async function firstGet(port: number, path: string): Promise<string> {
  for (;;) {
    try {
      return await httpGet(port, path, 15_000);
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ECONNREFUSED") throw error;
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
  }
}

describe.skipIf(!nginxWasmPath)("nginx static file serving", () => {
  it("serves index.html over the network and to the computer's owner", async () => {
    const port = await getFreePort();
    let log = "";
    const workers = Promise.withResolvers<void>();
    const append = (_pid: number, data: Uint8Array) => {
      log += new TextDecoder().decode(data);
      if (log.match(/start worker process \d+/g)?.length === 2) workers.resolve();
    };
    const host = new NodeComputer({
      onStdout: append,
      onStderr: append,
      publishTcpListeners: true,
    });
    try {
      const kernel = Uint8Array.from(readFileSync(resolveBinary("kernel.wasm")));
      await host.start({
        from: await buildImage({
        "/usr/sbin/nginx": nginxWasmPath!,
        "/srv/nginx/nginx.conf": text(readFileSync(join(site, "nginx.conf"), "utf8").replace("listen 8080", `listen ${port}`)),
        "/srv/nginx/html/index.html": join(site, "html/index.html"),
        "/etc/passwd": text("root:x:0:0:root:/:/bin/sh\n"),
        "/etc/group": text("root:x:0:\n"),
        "/run/.keep": text(""),
      }),
        kernel: kernel.buffer,
      });
      const { exit } = await host.spawn(
        "/usr/sbin/nginx", ["nginx", "-p", "/srv/nginx/", "-c", "/srv/nginx/nginx.conf"], { env: ["PATH=/usr/bin"] });
      const ended = exit.then((status) => { throw new Error(`nginx ended with status ${status}:\n${log}`); });
      await Promise.race([host.whenListening(port), ended]);

      const page = await Promise.race([firstGet(port, "/"), ended]);
      expect(page).toContain("HTTP/1.1 200 OK");
      expect(page).toContain("Server: nginx");
      expect(page).toContain(PAGE);
      expect(await httpGet(port, "/nonexistent", 15_000)).toContain("404 Not Found");

      // The way a page's requests take: no socket of the host is involved.
      const get = (url: string) => host.fetchInKernel(port, { method: "GET", url, headers: { Host: "localhost" }, body: null });
      const served = await get("/");
      expect(served.status).toBe(200);
      expect(served.headers.Server).toContain("nginx");
      expect(new TextDecoder().decode(served.body)).toContain(PAGE);
      expect((await get("/nonexistent")).status).toBe(404);

      // The master forked both workers.
      await Promise.race([workers.promise, ended]);
    } finally {
      await host.destroy();
    }
  }, 60_000);
});
