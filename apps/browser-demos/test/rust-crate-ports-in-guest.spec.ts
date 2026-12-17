import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { fileURLToPath } from "node:url";
import { expect } from "@playwright/test";
import { opfsTest as test } from "./support/opfs-page";
import { createRustCargoImage, resolveRustCargoArtifacts } from "../../../host/test/fixtures/rust-cargo";
import { rustCompilerEnv } from "../../../host/test/fixtures/rust-compiler";
import {
  RUST_CRATE_PORT_FIXTURE_FILES,
  RUST_CRATE_PORT_NOTICES,
  RUST_CRATE_PORT_RECORD,
  RUST_CRATE_PORT_TREE,
} from "../../../host/test/fixtures/rust-crate-ports";
import { rustSourceFixtureFiles } from "../../../host/test/fixtures/rust-native-dependency-source";

const paths = resolveRustCargoArtifacts();
// Browser twin of host/test/rust-crate-ports-in-guest.test.ts.
const fixturePath = process.env.KANDELO_GUEST_RUST_CRATE_PORT_FIXTURES;
const available = paths.every(path => path !== null) && fixturePath !== undefined;
if (!available && process.env.KANDELO_REQUIRE_GUEST_CARGO === "1") {
  throw new Error("Build kernel, kandelo-rust-sdk and rust-crate-port-fixtures; set KANDELO_GUEST_RUST_CRATE_PORT_FIXTURES to its ZIP");
}

test("guest Cargo builds registry libc and psm as the SDK's ports", async ({ page, baseURL }) => {
  test.skip(!available, "the standalone Rust SDK and crate-port source fixture are optional");
  test.setTimeout(1_800_000);
  page.on("console", message => console.info(`[Rust crate ports ${message.type()}]`, message.text()));
  page.on("pageerror", error => console.error("[Rust crate ports pageerror]", error.message));
  const [kernel, bundle] = paths.map(path => readFileSync(path!));
  const files = rustSourceFixtureFiles(readFileSync(fixturePath!), "crate-port", RUST_CRATE_PORT_FIXTURE_FILES, 1024);
  const { image, assets } = await createRustCargoImage(bundle!, files);
  const payloads = new Map<string, Uint8Array>([
    ["/kernel.wasm", kernel!], ["/image.vfs", image],
    ...assets.map(asset => [new URL(asset.url).pathname, asset.bytes] as [string, Uint8Array]),
  ]);
  // Toolchain bytes travel over HTTP, never through browser-control messages.
  const server = createServer((request, response) => {
    response.setHeader("Access-Control-Allow-Origin", "*");
    response.setHeader("Access-Control-Allow-Headers", "Range");
    response.setHeader("Access-Control-Allow-Methods", "GET, HEAD, OPTIONS");
    response.setHeader("Cross-Origin-Resource-Policy", "cross-origin");
    if (request.method === "OPTIONS") { response.writeHead(204); response.end(); return; }
    const bytes = payloads.get(new URL(request.url ?? "/", "http://127.0.0.1").pathname);
    if (!bytes) { response.writeHead(404); response.end(); return; }
    response.writeHead(200, { "Content-Type": "application/octet-stream", "Content-Length": bytes.byteLength });
    response.end(request.method === "HEAD" ? undefined : bytes);
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => { server.off("error", reject); resolve(); });
  });
  try {
    const address = server.address();
    if (!address || typeof address === "string") throw new Error("compatibility asset server has no TCP address");
    const origin = `http://127.0.0.1:${address.port}`;
    const lazyUrlMap = Object.fromEntries(assets.map(asset => [asset.url, origin + new URL(asset.url).pathname]));
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const moduleUrl = (path: string) => new URL(`/@fs/${fileURLToPath(new URL(path, import.meta.url))}`, baseURL).href;
    const result = await page.evaluate(async options => {
      const [{ BrowserKernel }, { exerciseRustCratePorts }] = await Promise.all([
        import(options.kernelModule), import(options.fixtureModule),
      ]);
      const host = new BrowserKernel({ kernelOwnedFs: true, maxTotalProcessMemoryBytes: 8 * 1024 ** 3 });
      const name = `rust-crate-ports-${crypto.randomUUID()}`;
      try {
        await host.initFromImage({
          kernelWasm: await (await fetch(options.origin + "/kernel.wasm")).arrayBuffer(),
          vfsImage: new Uint8Array(await (await fetch(options.origin + "/image.vfs")).arrayBuffer()),
          lazyUrlMap: options.lazyUrlMap,
          experimentalResizablePersistenceName: name, persistentComputerName: name,
        });
        return await exerciseRustCratePorts(host, options.env);
      } finally { await host.destroy(); }
    }, {
      origin, lazyUrlMap, env: rustCompilerEnv,
      kernelModule: moduleUrl("../../../host/src/browser-kernel-host.ts"),
      fixtureModule: moduleUrl("../../../host/test/fixtures/rust-crate-ports.ts"),
    });
    await test.info().attach("crate-port-results", {
      body: JSON.stringify(result, null, 2), contentType: "application/json",
    });
    expect(result.result.stdout).toContain("psm stack switches kept 10 marks");
    for (const notice of RUST_CRATE_PORT_NOTICES) expect(result.result.stderr).toContain(notice);
    for (const row of RUST_CRATE_PORT_RECORD) expect(result.record).toContain(row);
    for (const shown of RUST_CRATE_PORT_TREE) expect(result.tree.stdout).toContain(shown);
  } finally {
    await new Promise<void>((resolve, reject) => {
      server.close(error => error ? reject(error) : resolve());
      server.closeAllConnections();
    });
  }
});
