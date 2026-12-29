import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { groupedFixture } from "../../../host/test/support/grouped-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from "./support/browser-memory-boundary";

// The browser half of host/test/machine-freeze.test.ts: BrowserKernel's
// `freeze` parks every guest thread and `thaw` runs each one on in place.
let ticker: ReturnType<typeof compileSdkFixture>;
let blocked: ReturnType<typeof compileSdkFixture>;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  ticker = compileSdkFixture(new URL("../../../host/test/fixtures/machine-freeze-ticker.c", import.meta.url), ["-pthread"], { forkInstrument: true });
  blocked = compileSdkFixture(new URL("../../../host/test/fixtures/machine-freeze-blocked.c", import.meta.url), ["-pthread"], { forkInstrument: true });
});
test.afterAll(() => {
  ticker?.cleanup();
  blocked?.cleanup();
});

for (const program of ["ticker", "blocked", "spin"] as const)
for (const kind of ["with direct syscalls on", "with direct syscalls off", "in a memory group"] as const) {
  test(`freeze and thaw a ${program} program ${kind}`, async ({ page, baseURL }) => {
    test.setTimeout(120_000);
    const kernelBytes = readFileSync(resolveBinary("kernel.wasm"));
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.mkdir("/tmp", 0o1777);
    const ordinary = readFileSync((program === "blocked" ? blocked : ticker).programPath);
    const grouped = kind === "in a memory group";
    image.writeFile("/bin/probe", grouped ? groupedFixture(ordinary) : ordinary, 0o755);
    const imageBytes = await image.saveImage();
    await page.route("**/__freeze_kernel", route => route.fulfill({ body: Buffer.from(kernelBytes) }));
    await page.route("**/__freeze_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
    const errors: string[] = [];
    page.on("pageerror", error => errors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const module = fileURLToPath(new URL("../../../host/src/browser-kernel-host.ts", import.meta.url));
    try {
      const result = await page.evaluate(async ({ url, program, directSyscalls, grouped }) => {
        const { BrowserKernel } = await import(/* @vite-ignore */ url);
        const state = { stdout: "", stderr: "", diagnostics: [] as unknown[] };
        const kernel = new BrowserKernel({ kernelOwnedFs: true, directSyscalls,
          onStdout: (data: Uint8Array) => { state.stdout += new TextDecoder().decode(data); },
          onStderr: (data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
          onHostDiagnostic: (value: unknown) => state.diagnostics.push(value),
        });
        (globalThis as any).__freezeProbe = { kernel };
        await kernel.initFromImage({
          kernelWasm: await (await fetch("/__freeze_kernel")).arrayBuffer(),
          vfsImage: new Uint8Array(await (await fetch("/__freeze_image")).arrayBuffer()),
        });
        const pause = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));
        const lines = async (more: number) => {
          const count = () => state.stdout.split("\n").length - 1;
          const target = count() + more;
          while (count() < target) await pause(5);
        };
        const child = await kernel.spawnFromVfs(
          "/bin/probe", program === "spin" ? ["probe", "spin"] : ["probe"], {
            uid: 1000, gid: 1000,
            ...(grouped ? { memoryGroup: { create: { memoryBytes: 2048 * 65536, maximumProcesses: 8, maximumTasks: 16 } } } : {}),
          },
        );
        let moved = false;
        let refusal = "";
        let status: number | null = null;
        if (program === "blocked") {
          await lines(1);
          await pause(200);
          for (let round = 0; round < 2; round++) {
            await kernel.freeze(20_000);
            await kernel.thaw();
          }
          kernel.appendStdinData(child.pid, new TextEncoder().encode("go\n"));
          status = await child.exit;
        } else if (program === "spin") {
          await lines(20);
          refusal = await kernel.freeze(1_000).then(() => "", (error: Error) => error.message);
          await lines(20);
        } else {
          await lines(20);
          for (let round = 0; round < 3; round++) {
            await kernel.freeze(20_000);
            const frozen = state.stdout;
            await pause(150);
            moved ||= state.stdout !== frozen;
            await kernel.thaw();
            await lines(20);
          }
        }
        if (status === null) await kernel.terminateProcess(child.pid, 0);
        return { ...state, status, moved, refusal };
      }, { url: new URL(`/@fs${module}`, baseURL).href, program, directSyscalls: kind !== "with direct syscalls off", grouped });
      expect(result.stderr).toBe("");
      expect(result.diagnostics).toEqual([]);
      if (program === "blocked") {
        expect(result.status, JSON.stringify(result)).toBe(0);
        expect(result.stdout).toBe("blocked\nreleased\n");
      } else {
        expect(result.moved, "nothing runs while frozen").toBe(false);
        expect(result.refusal).toMatch(program === "spin"
          // The browser appends the kernel Worker's stack to the message.
          ? /^machine freeze timed out; threads that did not park: pid=\d+ tid=\d+ \(running\)$/m
          : /^$/);
        for (const name of ["main", "worker"]) {
          const seen = result.stdout.split("\n").filter(line => line.startsWith(`${name} `)).map(line => Number(line.split(" ")[1]));
          expect(seen.length).toBeGreaterThan(0);
          expect(seen, name).toEqual(seen.map((_, index) => index));
        }
      }
    } finally {
      await page.evaluate(async () => { await (globalThis as any).__freezeProbe?.kernel.destroy(); });
    }
    expect(errors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
  });
}
