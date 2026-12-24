import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect } from "../playwright-test";
import { resolveBinary } from "../../../host/src/binary-resolver";
import { ABI_SYSCALLS } from "../../../host/src/generated/abi";
import type { DirectSyscallCount } from "../../../host/src/kernel-protocol-shared";
import { DIRECT_FILE_READS_SOURCE, buildDirectFileReadsStorage } from "../../../host/test/fixtures/direct-file-reads";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { opfsTest as test } from "./support/opfs-page";

// The browser half of host/test/direct-file-reads.test.ts: reads of root
// filesystem files run in the process Worker once the kernel has cached the
// pages, from an image in memory, an image file, a KIFS volume and a journaled
// KIFS computer in OPFS, and return exactly the bytes the files hold.

let directory: string;
let probe: ReturnType<typeof compileSdkFixture>;
let storage: Awaited<ReturnType<typeof buildDirectFileReadsStorage>>;
test.beforeAll(async () => {
  test.setTimeout(600_000);
  directory = mkdtempSync(join(tmpdir(), "kandelo-direct-reads-"));
  probe = compileSdkFixture(DIRECT_FILE_READS_SOURCE, ["-pthread"], { forkInstrument: true });
  storage = await buildDirectFileReadsStorage(directory, readFileSync(probe.programPath));
});
test.afterAll(() => {
  probe?.cleanup();
  if (directory) rmSync(directory, { recursive: true, force: true });
});

type Root = "image" | "image file" | "KIFS volume" | "journaled KIFS computer";
const files: Record<Root, "image" | "volume" | "checked"> = {
  image: "image", "image file": "image", "KIFS volume": "volume", "journaled KIFS computer": "checked",
};
const modes = process.env.KANDELO_DIRECT_READS_BENCH === "1" ? ["bench"] : ["check", "warm", "churn"];

for (const root of Object.keys(files) as Root[])
for (const mode of modes)
for (const directSyscalls of mode === "warm" || mode === "churn" ? [true] : [true, false]) {
  // Only a KIFS volume has anything to compact.
  if (mode === "churn" && files[root] === "image") continue;
  test(`${mode}: files on ${root} with direct syscalls ${directSyscalls ? "on" : "off"}`, async ({ page, baseURL }, testInfo) => {
    test.setTimeout(180_000);
    await page.route("**/__reads_kernel", route => route.fulfill({
      body: readFileSync(process.env.KANDELO_KIFS_BENCH_KERNEL ?? resolveBinary("kernel.wasm")) }));
    await page.route("**/__reads_image", route => route.fulfill({ body: readFileSync(join(directory, files[root])) }));
    const errors: string[] = [];
    page.on("pageerror", error => errors.push(error.message));
    page.on("console", message => { if (message.type() === "error") errors.push(message.text()); });
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const module = fileURLToPath(new URL("../../../host/src/browser-kernel-host.ts", import.meta.url));
    const result = await page.evaluate(async ({ url, root, mode, directSyscalls, volumeIdentity, checkedIdentity }) => {
      const { BrowserKernel } = await import(/* @vite-ignore */ url);
      const state = { stdout: "", stderr: "", diagnostics: [] as unknown[] };
      const kernelWasm = await (await fetch("/__reads_kernel")).arrayBuffer();
      const image = await (await fetch("/__reads_image")).arrayBuffer();
      const opfs = await navigator.storage.getDirectory();
      const name = `direct-reads-${crypto.randomUUID()}`;
      const kernel = new BrowserKernel({ directSyscalls,
        onStdout: (data: Uint8Array) => { state.stdout += new TextDecoder().decode(data); },
        onStderr: (data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
        onHostDiagnostic: (value: { source: string }) => {
          // Making a new computer's first volume reports its steps.
          if (value.source !== "Filesystem upgrade") state.diagnostics.push(value);
        },
      });
      try {
        if (root === "image") {
          await kernel.initFromImage({ kernelWasm, vfsImage: new Uint8Array(image) });
        } else {
          const vfsImageFile = await opfs.getFileHandle(name, { create: true });
          const writer = await vfsImageFile.createWritable();
          await writer.write(image);
          await writer.close();
          await kernel.initFromOpfsImage({ kernelWasm, vfsImageFile,
            ...(root === "KIFS volume" ? { experimentalKifsV3Identity: volumeIdentity } : {}),
            ...(root === "journaled KIFS computer" ? {
              persistentImageBinding: { identitySha256: checkedIdentity, dataCachePages: 1, indexCachePages: 1 },
              experimentalResizablePersistenceName: name, persistentComputerName: name,
              requireExistingRootfsPersistence: false, kifsUpgradeProfile: "development", journalEnabled: true,
            } : {}) });
          if (root === "journaled KIFS computer" && !kernel.getRootfsJournalEnabled()) throw new Error("the journal is absent");
        }
        const child = await kernel.spawnFromVfs("/bin/probe", ["probe", mode], { uid: 0, gid: 0 });
        const status = await child.exit;
        const counts = await kernel.getDirectSyscallCounts();
        await kernel.destroy();
        return { ...state, status, counts, shutdown: kernel.getPersistenceShutdownFailure() };
      } finally {
        await kernel.destroy();
        const overlay = await opfs.getDirectoryHandle("kandelo-persistent-overlay", { create: true });
        for await (const file of (overlay as any).keys()) if (file.startsWith(name)) await overlay.removeEntry(file);
        if (root !== "image") await opfs.removeEntry(name);
      }
    }, { url: new URL(`/@fs${module}`, baseURL).href, root, mode, directSyscalls,
      volumeIdentity: storage.volumeIdentity, checkedIdentity: storage.checkedIdentity });
    expect(result, JSON.stringify(result)).toMatchObject({ status: 0, stderr: "", diagnostics: [], shutdown: null });
    expect(errors).toEqual([]);
    if (mode === "bench") {
      console.info(`direct-file-reads ${JSON.stringify({ browser: testInfo.project.name, root, directSyscalls, result: result.stdout })}`);
      return;
    }
    expect(result.stdout).toBe("ok\n");
    const counts = (result.counts ?? []) as DirectSyscallCount[];
    expect(counts.some(count => count.direct > 0)).toBe(directSyscalls);
    if (mode !== "warm") return;
    // The probe makes 200 of each; only first touches may miss the cache.
    for (const call of ["Read", "Pread", "Fstat", "Llseek", "Open", "Stat", "Access", "Getdents64"] as const) {
      const count = counts.find(count => count.nr === ABI_SYSCALLS[call]);
      expect(count?.direct ?? 0, `${call}: ${JSON.stringify(count)}`).toBeGreaterThanOrEqual(188);
      expect(count!.fallback, `${call}: ${JSON.stringify(count)}`).toBeLessThanOrEqual(12);
    }
  });
}
