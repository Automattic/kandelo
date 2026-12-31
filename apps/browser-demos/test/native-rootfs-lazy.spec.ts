import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { zstdCompressSync } from "node:zlib";
import { expect, test, type Page } from "../playwright-test";
import { zipSync } from "fflate";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { parseZipCentralDirectory } from "../../../images/vfs/lib/zip";

test.use({ serviceWorkers: "block" });
const digest = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");

async function readNativeImage(page: Page, baseURL: string, image: Uint8Array, path: string, executable?: string, lazyUrlMap?: Record<string, string>) {
  const kernelUrl = new URL("/__native_lazy_kernel.wasm", baseURL).href;
  const imageUrl = new URL("/__native_lazy_image.vfs", baseURL).href;
  await page.route(kernelUrl, route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route(imageUrl, route => route.fulfill({ body: Buffer.from(image) }));
  await page.goto(new URL("/pages/test-runner/?minimal=1", baseURL).href);
  await page.waitForFunction(() => (window as any).__testRunnerReady === true);
  const modulePath = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
  return page.evaluate(async ({ moduleUrl, kernelUrl, imageUrl, path, executable, lazyUrlMap }) => {
    const { BrowserComputer, internals } = await import(moduleUrl);
    let stdout = "";
    let stderr = "";
    const downloads: Array<{ id: string; url: string; status: string }> = [];
    const diagnostics: Array<{ source: string; message: string }> = [];
    const kernel = new BrowserComputer({
      onHostDiagnostic: (diagnostic: { source: string; message: string }) => diagnostics.push(diagnostic),
      onStdout: (_pid: number, bytes: Uint8Array) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (_pid: number, bytes: Uint8Array) => { stderr += new TextDecoder().decode(bytes); },
    }, {
      onLazyDownload: (event: { id: string; url: string; status: string }) => {
        downloads.push({ id: event.id, url: event.url, status: event.status });
      },
    });
    try {
      await internals(kernel).start({
        from: new Uint8Array(await (await fetch(imageUrl)).arrayBuffer()),
        kernel: await (await fetch(kernelUrl)).arrayBuffer(),
        lazyFiles: { urlMap: lazyUrlMap },
      });
      const before = await internals(kernel).statVfsPath(path);
      const reads: Array<{ text?: string; error?: string }> = [];
      for (let read = 0; read < 2; read++) {
        try { reads.push({ text: new TextDecoder().decode(await kernel.readFileFromVfs(path)) }); }
        catch (error) { reads.push({ error: String(error) }); }
      }
      let exitCode: number | undefined;
      if (executable) {
        const { exit } = await kernel.spawn(executable, [executable],
          { env: ["INITIAL=parent", "REMOVE=before-fork"] });
        exitCode = await exit;
      }
      return { before, after: await internals(kernel).statVfsPath(path), reads, stdout, stderr, exitCode, downloads, diagnostics };
    } finally { await kernel.destroy(); }
  }, { moduleUrl: new URL(`/@fs/${modulePath}`, baseURL).href, kernelUrl, imageUrl, path, executable, lazyUrlMap });
}

for (const format of ["zip", "zst"]) {
  test(`native lazy ${format} resolves progress URLs, retries HTTP 502 and caches verified bytes`, async ({ page, baseURL }) => {
    test.setTimeout(120_000);
    const url = new URL(`/__native_lazy_data.${format}`, baseURL).href;
    const uri = `fixture-native-retry.${format}`;
    const data = new TextEncoder().encode("native archive bytes");
    const archive = format === "zip" ? zipSync({ "etc/data": data }) : zstdCompressSync(data);
    const integrity = { sha256: digest(archive), bytes: archive.byteLength };
    const fs = KandeloImageFs.create();
    if (format === "zip") {
      fs.registerLazyArchive({ url: uri, entries: parseZipCentralDirectory(archive), mountPrefix: "/", integrity });
    } else {
      fs.registerLazyZstdFile({ path: "/etc/data", url: uri, size: data.byteLength, mode: 0o644, integrity });
    }
    let fetches = 0;
    await page.route(url, route => {
      fetches++;
      return route.fulfill(fetches === 1
        ? { status: 502, body: "temporarily unavailable", headers: { "retry-after": "0" } }
        : { body: Buffer.from(archive) });
    });
    const result = await readNativeImage(page, baseURL!, await fs.saveImage(), "/etc/data", undefined, { [uri]: url });
    expect(result.reads).toEqual([{ text: "native archive bytes" }, { text: "native archive bytes" }]);
    expect(fetches).toBe(2);
    expect(result.before).toEqual(result.after);
    expect(result.downloads.filter(event => event.status === "started")).toEqual([
      { id: uri, url, status: "started" },
    ]);
    expect(result.downloads.filter(event => event.status === "complete")).toEqual([
      { id: uri, url, status: "complete" },
    ]);
    expect(result.downloads.every(event => event.url === url)).toBe(true);
  });
}

test("native lazy file rejects an oversized response each time without changing file metadata", async ({ page, baseURL }) => {
  test.setTimeout(120_000);
  const url = new URL("/__native_lazy_oversized.bin", baseURL).href;
  const bytes = new Uint8Array([1, 2, 3]);
  const fs = KandeloImageFs.create();
  fs.registerLazyFile("/data", url, bytes.length, 0o644, digest(bytes));
  let fetches = 0;
  await page.route(url, route => { fetches++; return route.fulfill({ body: Buffer.from([1, 2, 3, 4]) }); });
  const result = await readNativeImage(page, baseURL!, await fs.saveImage(), "/data");
  // Neither read gets any of the bytes, and both fail with ENODATA: the image
  // says where the bytes are, and they did not come.
  expect(result.reads).toEqual([{ error: expect.stringContaining("errno 61") }, result.reads[0]]);
  // 1: the first read. 2: the same read past the host's caches, because one of
  // them may have had an older file. 3: the second read, which opens the file
  // anew and so tries the failed download again.
  expect(fetches).toBe(3);
  expect(result.before).toEqual(result.after);
  expect(result.after?.size).toBe(3);
});

test("native lazy archive launches a guest that forks and re-execs with real environment state", async ({ page, baseURL }) => {
  test.setTimeout(180_000);
  const executable = "/bin/environment-lifecycle";
  const url = new URL("/__native_lazy_program.zip", baseURL).href;
  const program = readFileSync(fileURLToPath(new URL("../../../examples/environment_lifecycle_test.wasm", import.meta.url)));
  const archive = zipSync({
    "bin/": [new Uint8Array(), { os: 3, attrs: (0o040755 << 16) >>> 0 }],
    "bin/environment-lifecycle": [program, { os: 3, attrs: (0o100755 << 16) >>> 0 }],
    "etc/data": new TextEncoder().encode("guest archive bytes"),
  });
  const fs = KandeloImageFs.create();
  fs.registerLazyArchive({ url, entries: parseZipCentralDirectory(archive), mountPrefix: "/",
    integrity: { sha256: digest(archive), bytes: archive.byteLength } });
  let fetches = 0;
  await page.route(url, route => { fetches++; return route.fulfill({ body: Buffer.from(archive) }); });
  const result = await readNativeImage(page, baseURL!, await fs.saveImage(), "/etc/data", executable);
  expect(result.exitCode, result.stderr).toBe(0);
  expect(result.stdout).toContain("EXEC_ENV_PASS");
  expect(result.stdout).toContain("EMPTY_ENV_PASS");
  expect(result.stderr).toBe("");
  expect(fetches).toBe(1);
});

test("native lazy integrity rejection is loud, reloads once, and a deliberate later read reloads verified bytes", async ({ page, baseURL }) => {
  test.setTimeout(120_000);
  const url = new URL("/__native_lazy_rejected_font.bin", baseURL).href;
  const good = new TextEncoder().encode("verified font data"), bad = good.slice();
  bad[0] ^= 0xff;
  const fs = KandeloImageFs.create();
  fs.registerLazyFile("/font", url, good.length, 0o644, digest(good));
  let fetches = 0;
  // The source is corrupt for the first fetch and the kernel's one automatic
  // reload, then repaired.
  await page.route(url, route => route.fulfill({ body: Buffer.from(++fetches <= 2 ? bad : good) }));
  const result = await readNativeImage(page, baseURL!, await fs.saveImage(), "/font");
  expect(result.reads[0].error).toBeDefined();
  expect(result.reads[1]).toEqual({ text: "verified font data" });
  expect(result.before).toEqual(result.after);
  expect(fetches).toBe(3);
  expect(result.diagnostics).toContainEqual({ pid: 0, source: "vfs-integrity",
    message: expect.stringMatching(/size or SHA-256 mismatch.*otherwise the read fails with EIO/) });
  expect(result.downloads.map(event => event.status).filter(status => status !== "progress"))
    .toEqual(["started", "complete", "error", "started", "complete", "error", "started", "complete"]);
});
