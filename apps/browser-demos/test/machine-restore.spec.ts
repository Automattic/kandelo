import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { groupedFixture } from "../../../host/test/support/grouped-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from "./support/browser-memory-boundary";

// The browser half of host/test/machine-restore.test.ts: `checkpoint` copies
// a frozen machine out of one BrowserKernel, and the `restore` option of
// another runs it again.
let ticker: ReturnType<typeof compileSdkFixture>;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  ticker = compileSdkFixture(new URL("../../../host/test/fixtures/machine-freeze-ticker.c", import.meta.url), ["-pthread"], { forkInstrument: true });
});
test.afterAll(() => {
  ticker?.cleanup();
});

for (const kind of ["with direct syscalls on", "with direct syscalls off", "in a memory group"] as const) {
  test(`run every thread of a frozen program ${kind} again in a new kernel`, async ({ page, baseURL }) => {
    test.setTimeout(120_000);
    const kernelBytes = readFileSync(resolveBinary("kernel.wasm"));
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.mkdir("/tmp", 0o1777);
    const ordinary = readFileSync(ticker.programPath);
    const grouped = kind === "in a memory group";
    image.writeFile("/bin/probe", grouped ? groupedFixture(ordinary) : ordinary, 0o755);
    const imageBytes = await image.saveImage();
    await page.route("**/__restore_kernel", route => route.fulfill({ body: Buffer.from(kernelBytes) }));
    await page.route("**/__restore_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
    const errors: string[] = [];
    page.on("pageerror", error => errors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const module = fileURLToPath(new URL("../../../host/src/browser-kernel-host.ts", import.meta.url));
    try {
      const result = await page.evaluate(async ({ url, directSyscalls, grouped }) => {
        const { BrowserKernel } = await import(/* @vite-ignore */ url);
        const state = { first: "", second: "", stderr: "", running: "", diagnostics: [] as unknown[] };
        const probe: { kernels: { destroy(): Promise<void> }[] } = { kernels: [] };
        (globalThis as any).__restoreProbe = probe;
        const kernelWasm = await (await fetch("/__restore_kernel")).arrayBuffer();
        const vfsImage = new Uint8Array(await (await fetch("/__restore_image")).arrayBuffer());
        const start = async (output: "first" | "second", restore?: unknown) => {
          const kernel = new BrowserKernel({ kernelOwnedFs: true, directSyscalls, restore,
            onStdout: (data: Uint8Array) => { state[output] += new TextDecoder().decode(data); },
            onStderr: (data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
            onHostDiagnostic: (value: unknown) => state.diagnostics.push(value),
          });
          probe.kernels.push(kernel);
          await kernel.initFromImage({ kernelWasm, vfsImage: vfsImage.slice() });
          return kernel;
        };
        const lines = async (output: "first" | "second") => {
          while (state[output].split("\n").length < 40) await new Promise(resolve => setTimeout(resolve, 5));
        };
        const source = await start("first");
        await source.spawnFromVfs("/bin/probe", ["probe"], {
          uid: 1000, gid: 1000,
          ...(grouped ? { memoryGroup: { create: { memoryBytes: 2048 * 65536, maximumProcesses: 8, maximumTasks: 16 } } } : {}),
        });
        await lines("first");
        await source.checkpoint().catch((error: Error) => { state.running = error.message; });
        await source.freeze(20_000);
        const checkpoint = await source.checkpoint();
        await source.destroy();
        probe.kernels.length = 0;
        const target = await start("second", { checkpoint, timeoutMs: 20_000 });
        await target.thaw();
        await lines("second");
        await target.freeze(20_000);
        return state;
      }, { url: new URL(`/@fs${module}`, baseURL).href, directSyscalls: kind !== "with direct syscalls off", grouped });
      expect(result.stderr).toBe("");
      expect(result.running).toContain("the machine is not frozen");
      expect(result.diagnostics).toEqual([]);
      for (const name of ["main", "worker"]) {
        const counts = (output: string) =>
          output.split("\n").filter(line => line.startsWith(`${name} `)).map(line => Number(line.split(" ")[1]));
        expect(counts(result.second).length, name).toBeGreaterThan(5);
        const seen = [...counts(result.first), ...counts(result.second)];
        expect(seen, name).toEqual(seen.map((_, index) => index));
      }
    } finally {
      await page.evaluate(async () => {
        for (const kernel of (globalThis as any).__restoreProbe?.kernels ?? []) await kernel.destroy();
      });
    }
    expect(errors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
  });
}
