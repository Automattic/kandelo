import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import { tmpdir } from "node:os";
import { extname, join, normalize, resolve } from "node:path";
import { build } from "vite";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { expect, test } from "../playwright-test";

// WHY TypeScript: this test installs the npm package and runs it the way its
// JavaScript consumers do, in a browser application built outside the
// repository.

const repoRoot = resolve(import.meta.dirname, "../..");

const page = `<!doctype html>
<script type="module" src="./main.js"></script>
`;

const bootScript = `
import { BrowserKernel } from "@kandelo/web";
import { attachCanvas } from "@kandelo/web/framebuffer";
import { bridgeRemoteSegmentChannels } from "@kandelo/web/networking";
import { OpfsOverlayStorageFile } from "@kandelo/web/vfs";
import kernelUrl from "@kandelo/web/kernel.wasm?url";

const bytes = async (url) => (await fetch(url)).arrayBuffer();
const decoder = new TextDecoder();
let output = "";
try {
  const kernel = new BrowserKernel({
    onStdout: (data) => { output += decoder.decode(data); },
  });
  await kernel.initFromImage({ vfsImage: new Uint8Array(await bytes("./foo.kandelo-disk")) });
  const exit = await kernel.spawn(await bytes("./hello.wasm"), ["hello"]);
  await kernel.destroy();
  const kernelMagic = [...new Uint8Array(await bytes(kernelUrl)).subarray(0, 4)];
  const exported = [attachCanvas, bridgeRemoteSegmentChannels, OpfsOverlayStorageFile].map((value) => typeof value);
  window.result = { exit, output, kernelMagic, exported };
} catch (error) {
  window.result = { error: String(error) };
}
`;

const viteConfig = `
export default {
  // The Kandelo Workers are module Workers.
  worker: { format: "es" },
};
`;

const contentTypes: Record<string, string> = {
  ".html": "text/html",
  ".js": "text/javascript",
  ".wasm": "application/wasm",
};

let root: string;
let server: Server;
let origin: string;

test.beforeAll(async () => {
  test.setTimeout(600_000);
  root = mkdtempSync(join(tmpdir(), "kandelo-web-package-"));
  execFileSync("npm", ["pack", "--pack-destination", root], {
    cwd: join(repoRoot, "host", "web"),
    stdio: "pipe",
  });
  const [tarball] = readdirSync(root).filter((name) => name.endsWith(".tgz"));
  writeFileSync(
    join(root, "package.json"),
    JSON.stringify({ name: "foo", private: true, type: "module" }),
  );
  execFileSync(
    "npm",
    ["install", "--prefer-offline", "--no-audit", "--no-fund", join(root, tarball)],
    { cwd: root, stdio: "pipe" },
  );
  writeFileSync(join(root, "index.html"), page);
  writeFileSync(join(root, "main.js"), bootScript);
  writeFileSync(join(root, "vite.config.js"), viteConfig);
  mkdirSync(join(root, "public"));
  cpSync(join(repoRoot, "examples", "hello.wasm"), join(root, "public", "hello.wasm"));
  writeFileSync(join(root, "public", "foo.kandelo-disk"), await KandeloImageFs.create().saveImage());
  await build({ root, logLevel: "error" });

  const dist = join(root, "dist");
  server = createServer((request, response) => {
    const path = normalize(join(dist, new URL(request.url ?? "/", "http://localhost").pathname));
    const file = path.startsWith(dist) && statSync(path, { throwIfNoEntry: false })?.isFile()
      ? path
      : join(dist, "index.html");
    // SharedArrayBuffer needs a cross-origin isolated page.
    response.setHeader("Cross-Origin-Opener-Policy", "same-origin");
    response.setHeader("Cross-Origin-Embedder-Policy", "require-corp");
    response.setHeader("Content-Type", contentTypes[extname(file)] ?? "application/octet-stream");
    response.end(readFileSync(file));
  });
  await new Promise<void>((listening) => server.listen(0, "127.0.0.1", listening));
  const address = server.address();
  if (!address || typeof address === "string") throw new Error("the server has no address");
  origin = `http://127.0.0.1:${address.port}`;
});

test.afterAll(async () => {
  await new Promise((closed) => server.close(closed));
  rmSync(root, { recursive: true, force: true });
});

test("installed @kandelo/web package runs a guest program with the packaged kernel", async ({ page }) => {
  await page.goto(origin);
  const result = await page.waitForFunction(() => (window as { result?: unknown }).result);

  expect(await result.jsonValue()).toEqual({
    exit: 0,
    output: "Hello from musl on kandelo!\n",
    kernelMagic: [0, 97, 115, 109],
    exported: ["function", "function", "function"],
  });
});
