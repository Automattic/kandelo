import { readFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { totalmem } from "node:os";
import { extname, resolve } from "node:path";
import { build, type Plugin } from "vite";
import { expect, test } from "../playwright-test";
import { browserRepositoryAliases } from "../browser-module-contract.mjs";
import { resolveBinary } from "../../../host/src/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// A shell script starts hundreds of programs, two or three alive at a time.
// JavaScriptCore charges each process memory's whole 1 GiB maximum against a
// pool about as large as the machine's physical memory, and gives it back
// only when every Worker that held the memory has ended. If ended processes'
// Workers stay alive, fork fails with "Out of memory" after a few dozen
// programs (host/src/keep-reachable.ts describes how that happened).
//
// WHY a production build and not the suite's development server: that failure
// was made by the bundler, which removed an object the Workers needed. Code
// served unbundled never showed it.
const repository = resolve(import.meta.dirname, "../../..");
const page = resolve(import.meta.dirname, "fixtures/bundled-kernel.html");

/** Each round uses two process memories, the fork child's and exec's: at
 * least four times what a pool of this machine's size holds. */
const ROUNDS = Math.max(100, Math.ceil((2 * totalmem()) / 2 ** 30));

/** The page passes the kernel and image itself, so the defaults are absent. */
const withoutDefaultArtifacts: Plugin = {
  name: "without-default-artifacts",
  enforce: "pre",
  resolveId: (id) => /^@(kernel-wasm|rootfs-vfs)/.test(id) ? "\0absent-artifact" : null,
  load: (id) => id === "\0absent-artifact" ? "export default ''" : null,
};

const contentTypes: Record<string, string> = {
  ".html": "text/html", ".js": "text/javascript", ".wasm": "application/wasm",
};

let fixture: ReturnType<typeof compileSdkFixture>;
let server: Server;
test.use({ serviceWorkers: "block" });
test.beforeAll(async () => {
  test.setTimeout(600_000);
  fixture = compileSdkFixture(new URL("../../../host/test/fixtures/process-churn.c", import.meta.url),
    [], { forkInstrument: true });
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.mkdir("/tmp", 0o1777);
  image.writeFile("/bin/churn", readFileSync(fixture.programPath), 0o755);
  const files = new Map<string, Uint8Array>([
    ["/kernel.wasm", readFileSync(resolveBinary("kernel.wasm"))],
    ["/image", await image.saveImage()],
  ]);
  // The app's own output settings (vite.config.ts): terser, and each Worker
  // in one file.
  const built = await build({
    configFile: false,
    logLevel: "error",
    root: resolve(import.meta.dirname, "fixtures"),
    plugins: [withoutDefaultArtifacts],
    resolve: { alias: browserRepositoryAliases(repository) },
    build: { write: false, target: "esnext", minify: "terser", rollupOptions: { input: page } },
    worker: {
      format: "es",
      plugins: () => [withoutDefaultArtifacts],
      rollupOptions: { output: { inlineDynamicImports: true } },
    },
  });
  if (Array.isArray(built) || !("output" in built)) throw new Error("expected one build output");
  for (const file of built.output) {
    files.set(`/${file.fileName}`, Buffer.from(file.type === "chunk" ? file.code : file.source));
  }
  server = createServer((request, response) => {
    const path = new URL(request.url ?? "/", "http://127.0.0.1").pathname;
    const body = files.get(path);
    if (body === undefined) { response.writeHead(404).end(); return; }
    response.writeHead(200, {
      "Content-Type": contentTypes[extname(path)] ?? "application/octet-stream",
      "Cross-Origin-Opener-Policy": "same-origin",
      "Cross-Origin-Embedder-Policy": "require-corp",
    }).end(body);
  });
  await new Promise<void>((listening) => server.listen(0, "127.0.0.1", listening));
});
test.afterAll(async () => {
  fixture?.cleanup();
  server?.closeAllConnections();
  await new Promise<void>((closed) => server ? server.close(() => closed()) : closed());
});

for (const directSyscalls of [true, false]) {
  test(`a bundled page starts programs one after another without limit, direct syscalls ${directSyscalls ? "on" : "off"}`, async ({ page }) => {
    test.setTimeout(300_000);
    await page.goto(`http://127.0.0.1:${(server.address() as AddressInfo).port}/bundled-kernel.html`);
    const result = await page.evaluate(async ({ rounds, directSyscalls }) => {
      const bytes = async (path: string) => (await fetch(path)).arrayBuffer();
      return await window.runBundledKernel({
        kernelWasm: await bytes("/kernel.wasm"),
        vfsImage: new Uint8Array(await bytes("/image")),
        directSyscalls,
        argv: ["churn", String(rounds)],
      });
    }, { rounds: ROUNDS, directSyscalls });
    expect(result, JSON.stringify(result)).toEqual({ status: 0, stdout: `launched ${ROUNDS}\n`, stderr: "" });
  });
}
