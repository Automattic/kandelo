import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from "./support/browser-memory-boundary";

// The browser half of host/test/machine-replication.test.ts: a BrowserKernel
// records its replication log, and the `restore` option of another gives
// the tasks of the copy the recorded readings and serves them in the
// recorded order. Each program also runs in a copy with an empty log, and
// in a copy that abandons an order whose next task does not exist.
let readings: ReturnType<typeof compileSdkFixture>;
let order: ReturnType<typeof compileSdkFixture>;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  readings = compileSdkFixture(new URL("../../../host/test/fixtures/machine-replication-readings.c", import.meta.url), [], { forkInstrument: true });
  order = compileSdkFixture(new URL("../../../host/test/fixtures/machine-replication-order.c", import.meta.url), [], { forkInstrument: true });
});
test.afterAll(() => {
  readings?.cleanup();
  order?.cleanup();
});

const programs = [
  {
    name: "give the tasks of a copy the clock readings and random bytes the machine recorded",
    fixture: () => readings,
    recorded: /^\d+\n\d+\n[0-9a-f]{16}\n[0-9a-f]{16}\n$/,
    withEmptyLog: { output: /^$/, status: 1, diverges: true },
    abandoned: { output: /^$/, status: 1 },
  },
  {
    name: "serve the tasks of a copy in the order the machine recorded",
    fixture: () => order,
    recorded: /^(?=.*ab)(?=.*ba)[ab]{4000}\n$/,
    withEmptyLog: { output: /^[ab]{4000}\n$/, status: 0, diverges: false },
    abandoned: { output: /^[ab]{4000}\n$/, status: 0 },
  },
];

for (const program of programs) for (const kind of ["with direct syscalls on", "with direct syscalls off"] as const) {
  test(`${program.name} ${kind}`, async ({ page, baseURL }) => {
    test.setTimeout(120_000);
    const kernelBytes = readFileSync(resolveBinary("kernel.wasm"));
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.mkdir("/tmp", 0o1777);
    image.writeFile("/bin/probe", readFileSync(program.fixture().programPath), 0o755);
    const imageBytes = await image.saveImage();
    await page.route("**/__replication_kernel", route => route.fulfill({ body: Buffer.from(kernelBytes) }));
    await page.route("**/__replication_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
    const errors: string[] = [];
    page.on("pageerror", error => errors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const module = fileURLToPath(new URL("../../../host/src/browser-kernel-host.ts", import.meta.url));
    try {
      const result = await page.evaluate(async ({ url, directSyscalls }) => {
        const { BrowserKernel } = await import(/* @vite-ignore */ url);
        const state = {
          first: "", second: "", third: "", fourth: "", stderr: "", notRecording: "", pid: 0,
          statuses: [] as number[], divergences: [] as unknown[], diagnostics: [] as unknown[],
        };
        const probe: { kernels: { destroy(): Promise<void> }[] } = { kernels: [] };
        (globalThis as any).__replicationProbe = probe;
        const kernelWasm = await (await fetch("/__replication_kernel")).arrayBuffer();
        const vfsImage = new Uint8Array(await (await fetch("/__replication_image")).arrayBuffer());
        const line = new TextEncoder().encode("foo\n");
        let exited!: (status: number) => void;
        const start = async (output: "first" | "second" | "third" | "fourth", options: object) => {
          const kernel = new BrowserKernel({ kernelOwnedFs: true, directSyscalls, ...options,
            onStdout: (data: Uint8Array) => { state[output] += new TextDecoder().decode(data); },
            onStderr: (data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
            onHostDiagnostic: (value: unknown) => state.diagnostics.push(value),
            onProcessEvent: (event: { kind: string; pid: number; exitStatus?: number }) => {
              if (event.kind === "exit" && event.pid === state.pid) exited(event.exitStatus!);
            },
          });
          probe.kernels.push(kernel);
          await kernel.initFromImage({ kernelWasm, vfsImage: vfsImage.slice() });
          return kernel;
        };
        const source = await start("first", { replication: "record" });
        let exit = new Promise<number>(resolve => { exited = resolve; });
        const { pid } = await source.spawnFromVfs("/bin/probe", ["probe"], { uid: 1000, gid: 1000 });
        state.pid = pid;
        while (!state.first.includes("ready")) await new Promise(resolve => setTimeout(resolve, 5));
        await source.freeze(20_000);
        await source.drainReplicationLog();
        const checkpoint = await source.checkpoint();
        await source.thaw();
        source.appendStdinData(pid, line);
        state.statuses.push(await exit);
        const log = await source.drainReplicationLog();
        await source.destroy();
        await new Promise(resolve => setTimeout(resolve, 1100));
        const dispatchOfNoTask = new Uint8Array([3, 0xe7, 3, 0, 0, 0xe7, 3, 0, 0]);
        for (const [output, replicationLog] of [["second", log], ["third", new Uint8Array(0)], ["fourth", dispatchOfNoTask]] as const) {
          exit = new Promise<number>(resolve => { exited = resolve; });
          const target = await start(output, { restore: { checkpoint, timeoutMs: 20_000, replicationLog } });
          await target.drainReplicationLog().catch((error: Error) => { state.notRecording = error.message; });
          await target.thaw();
          if (output === "fourth") await target.abandonReplicationOrder();
          target.appendStdinData(pid, line);
          state.statuses.push(await exit);
          state.divergences.push(await target.replicationDivergence());
          await target.destroy();
        }
        probe.kernels.length = 0;
        return state;
      }, { url: new URL(`/@fs${module}`, baseURL).href, directSyscalls: kind === "with direct syscalls on" });
      expect(result.stderr).toBe("");
      expect(result.diagnostics).toEqual([]);
      expect(result.notRecording).toContain("the machine does not record a replication log");
      const recorded = result.first.slice("ready\n".length);
      expect(recorded).toMatch(program.recorded);
      expect(result.second).toBe(recorded);
      expect(result.third).toMatch(program.withEmptyLog.output);
      expect(result.fourth).toMatch(program.abandoned.output);
      expect(result.statuses).toEqual([0, 0, program.withEmptyLog.status, program.abandoned.status]);
      expect(result.divergences).toEqual([
        null, program.withEmptyLog.diverges ? { pid: result.pid, tid: result.pid } : null, { pid: 999, tid: 999 },
      ]);
    } finally {
      await page.evaluate(async () => {
        for (const kernel of (globalThis as any).__replicationProbe?.kernels ?? []) await kernel.destroy();
      });
    }
    expect(errors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
  });
}
