import { createHash } from "node:crypto";
import { createServer, type Server } from "node:http";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createServer as createViteServer, type ViteDevServer } from "vite";
import { expect, test, type Page } from "../playwright-test";
import type { HostDiagnostic } from "../../../host/src/shared/host-diagnostic";
import type { LazyDownloadEvent } from "../../../host/src/vfs/lazy-download-event";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// A real same-origin server is necessary: page.route does not intercept the
// service worker's network fetch, and mocking fetch would miss CacheStorage.
const port = Number(process.env.KANDELO_LAZY_INTEGRITY_PORT ?? 0);
let origin: string;
const appRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repoRoot = resolve(appRoot, "../..");
const assetPath = "/vfs-groups/integrity-regression/assets/font.bin";
const good = Buffer.from("verified synthetic font payload");
const bad = Buffer.from(good);
bad[0] ^= 0xff;
let served = bad;
let requests = 0;
let server: Server;
let vite: ViteDevServer;
let cacheDir: string;
let image: Uint8Array;
let kernelBytes: Buffer;

test.beforeAll(async () => {
  const writer = readFileSync(process.env.KANDELO_LAZY_INTEGRITY_IMAGE_MODULE ??
    join(repoRoot, "local-binaries/kandelo_image_module32.wasm"));
  kernelBytes = readFileSync(process.env.KANDELO_LAZY_INTEGRITY_KERNEL ?? resolveBinary("kernel.wasm"));
  cacheDir = mkdtempSync(join(tmpdir(), "kandelo-lazy-integrity-vite-"));
  vite = await createViteServer({ configFile: false, root: appRoot, cacheDir,
    optimizeDeps: { entries: ["test/lazy-download-summary-browser.ts"] },
    server: { middlewareMode: true, hmr: false, fs: { allow: [repoRoot] } },
  });
  server = createServer((request, response) => {
    response.setHeader("Cross-Origin-Opener-Policy", "same-origin");
    response.setHeader("Cross-Origin-Embedder-Policy", "require-corp");
    response.setHeader("Cache-Control", "no-store");
    const pathname = new URL(request.url ?? "/", origin).pathname;
    if (pathname === assetPath || pathname === "/fixture-kernel.wasm" || pathname === "/fixture-image.vfs") {
      if (pathname === assetPath) requests++;
      const bytes = pathname === assetPath ? served : pathname === "/fixture-kernel.wasm" ? kernelBytes : image;
      response.writeHead(200, { "Content-Type": "application/octet-stream", "Content-Length": bytes.length });
      response.end(bytes);
      return;
    }
    vite.middlewares(request, response);
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(port, "127.0.0.1", () => { server.off("error", reject); resolve(); });
  });
  const address = server.address();
  if (address === null || typeof address === "string") throw new Error("lazy integrity fixture has no TCP address");
  origin = `http://127.0.0.1:${address.port}`;
  const fs = KandeloImageFs.create(writer);
  fs.registerLazyFile("/font", `${origin}${assetPath}`, good.length, 0o644,
    createHash("sha256").update(good).digest("hex"));
  image = await fs.saveImage();
});

test.afterAll(async () => {
  if (server) await new Promise<void>((resolve, reject) => server.close(error => error ? reject(error) : resolve()));
  if (vite) await vite.close();
  if (cacheDir) rmSync(cacheDir, { recursive: true, force: true });
});

/** Register the service worker and seed its lazy cache with the bad body.
 * Leaves the origin serving `origin`, and proves an ordinary fetch is still
 * answered from the cache. */
async function seedStaleBody(page: Page, originBody: Buffer) {
  requests = 0; served = bad;
  await page.goto(`${origin}/terminate-atomics-test.html`);
  await page.evaluate(async () => {
    await navigator.serviceWorker.register("/service-worker.js", { scope: "/" });
    await navigator.serviceWorker.ready;
    if (!navigator.serviceWorker.controller) await new Promise<void>(resolve =>
      navigator.serviceWorker.addEventListener("controllerchange", () => resolve(), { once: true }));
  });
  const seeded = await page.evaluate(async path => Array.from(new Uint8Array(await (await fetch(path)).arrayBuffer())), assetPath);
  expect(seeded).toEqual(Array.from(bad));
  expect(requests).toBe(1);
  served = originBody;
  const cached = await page.evaluate(async path => Array.from(new Uint8Array(await (await fetch(path)).arrayBuffer())), assetPath);
  expect(cached, "the worker really cached the old body").toEqual(Array.from(bad));
  expect(requests).toBe(1);
}

/** Boot a kernel on the fixture image and read /font once. */
async function readFont(page: Page) {
  await page.evaluate(async (moduleUrl) => {
    const [{ BrowserComputer, internals }, { ActiveComputer, mountLazyDownloadToasts }] = await Promise.all([
      import(moduleUrl),
      import("/test/lazy-download-summary-browser.ts"),
    ]);
    const host = new ActiveComputer();
    const diagnostics: unknown[] = [];
    const kernel = new BrowserComputer({
      onHostDiagnostic: (diagnostic: HostDiagnostic) => diagnostics.push(diagnostic),
    }, {
      onLazyDownload: (event: LazyDownloadEvent) => host.emitLazyDownloadEvent(event),
    });
    const fixture = (window as any).__nativeLazy = { host, kernel, diagnostics,
      unmount: mountLazyDownloadToasts(host) };
    await kernel.start({
      from: new Uint8Array(await (await fetch("/fixture-image.vfs")).arrayBuffer()),
      kernel: await (await fetch("/fixture-kernel.wasm")).arrayBuffer(),
    });
    fixture.before = await internals(kernel).statVfsPath("/font");
    try { fixture.read = Array.from(await kernel.readFileFromVfs("/font")); fixture.accepted = true; }
    catch (error) { fixture.failure = String(error); }
    fixture.after = await internals(kernel).statVfsPath("/font");
  }, `/@fs/${join(repoRoot, "host/src/owner/browser/computer.ts")}`);
  return page.evaluate(() => {
    const f = (window as any).__nativeLazy;
    return { accepted: f.accepted ?? false, read: f.read as number[] | undefined, failure: f.failure,
      before: f.before, after: f.after, diagnostics: f.diagnostics, downloads: f.host.lazyDownloadSummaries() };
  });
}

const rejection = { pid: 0, source: "vfs-integrity",
  message: expect.stringMatching(/size or SHA-256 mismatch.*otherwise the read fails with EIO/) };

test("a stale SW-cached lazy body is refused by native VFS and replaced by one reload that bypasses the cache", async ({ page, browser }, testInfo) => {
  test.setTimeout(120_000);
  await seedStaleBody(page, good);
  try {
    const evidence = await readFont(page);
    Object.assign(evidence, { runtime: { engine: testInfo.project.name, version: browser.version() } });
    expect(evidence.accepted, evidence.failure).toBe(true);
    expect(evidence.read).toEqual(Array.from(good));
    expect(evidence.after).toEqual(evidence.before);
    expect(evidence.diagnostics, "the refusal stays visible to the operator").toContainEqual(rejection);
    expect(requests, "one reload reached the origin past the stale cache entry").toBe(2);
    await expect(page.getByRole("alert")).toHaveCount(0);
    const finalBody = await page.evaluate(async path => Array.from(new Uint8Array(await (await fetch(path)).arrayBuffer())), assetPath);
    expect(finalBody).toEqual(Array.from(good));
    expect(requests, "the exact scoped cache entry now holds the verified replacement").toBe(2);
    await testInfo.attach("native-lazy-stale-cache.json", { body: JSON.stringify(evidence, null, 2), contentType: "application/json" });
  } finally {
    await page.evaluate(async () => { const f = (window as any).__nativeLazy; f.unmount(); await f.kernel.destroy(); });
  }
});

test("a corrupt lazy origin stays visibly failed after its one reload until a deliberate later read", async ({ page, browser }, testInfo) => {
  test.setTimeout(120_000);
  await seedStaleBody(page, bad);
  try {
    const evidence = await readFont(page);
    await expect(page.getByRole("alert")).toContainText("Native VFS rejected");
    Object.assign(evidence, { runtime: { engine: testInfo.project.name, version: browser.version() } });
    expect(evidence.accepted).toBe(false);
    expect(evidence.failure).toBeTruthy();
    expect(evidence.after).toEqual(evidence.before);
    expect(evidence.diagnostics).toContainEqual(rejection);
    expect(evidence.downloads).toContainEqual(expect.objectContaining({ status: "error", url: `${origin}${assetPath}` }));
    expect(requests, "native rejection reloads once and no more").toBe(2);
    await page.evaluate(async () => {
      const { mountLazyDownloadToasts } = await import("/test/lazy-download-summary-browser.ts");
      const f = (window as any).__nativeLazy;
      f.unmount(); f.unmount = mountLazyDownloadToasts(f.host);
    });
    await expect(page.getByRole("alert")).toBeVisible();
    await page.clock.install();
    await page.clock.fastForward(6_000);
    await expect(page.getByRole("alert")).toBeVisible();
    await expect(page.getByRole("alert")).toHaveCSS("animation-name", "none");
    await expect(page.getByRole("alert")).toHaveCSS("opacity", "1");
    await testInfo.attach("unresolved-native-asset.png", { body: await page.screenshot(), contentType: "image/png" });
    served = good;
    const recovered = await page.evaluate(async () => Array.from(await (window as any).__nativeLazy.kernel.readFileFromVfs("/font")));
    expect(recovered).toEqual(Array.from(good));
    expect(requests).toBe(3);
    await expect(page.getByRole("alert")).toHaveCount(0);
    const finalBody = await page.evaluate(async path => Array.from(new Uint8Array(await (await fetch(path)).arrayBuffer())), assetPath);
    expect(finalBody).toEqual(Array.from(good));
    expect(requests, "the exact scoped cache entry must now contain the verified replacement").toBe(3);
    await testInfo.attach("native-lazy-integrity.json", { body: JSON.stringify(evidence, null, 2), contentType: "application/json" });
  } finally {
    await page.evaluate(async () => { const f = (window as any).__nativeLazy; f.unmount(); await f.kernel.destroy(); });
  }
});
