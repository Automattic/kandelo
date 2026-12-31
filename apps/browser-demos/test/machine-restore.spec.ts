import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { groupedFixture } from "../../../host/test/support/grouped-fixture";
import { assertFreshGpuExecutor } from "../../../host/test/support/kgpu-executor-fresh";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from "./support/browser-memory-boundary";

// The browser half of host/test/machine-restore.test.ts: `checkpoint` copies
// a frozen machine out of one BrowserKernel, and the `restore` option of
// another runs it again. The last tests draw into a GPU buffer object with
// the WebGL 2 of the browser. The copy reads its pixels, with the same GL
// context when the checkpoint carries it.
let ticker: ReturnType<typeof compileSdkFixture>;
let painter: ReturnType<typeof compileSdkFixture>;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  ticker = compileSdkFixture(new URL("../../../host/test/fixtures/machine-freeze-ticker.c", import.meta.url), ["-pthread"], { forkInstrument: true });
  assertFreshGpuExecutor(fileURLToPath(new URL("../../..", import.meta.url)));
  painter = compileSdkFixture(
    new URL("../../../host/test/fixtures/machine-restore-gl.c", import.meta.url),
    ["libEGL.a", "libGLESv2.a", "libgbm.a", "libdrm.a"]
      .map((archive) => fileURLToPath(new URL(`../../../sysroot/lib/${archive}`, import.meta.url))),
    { forkInstrument: true },
  );
});
test.afterAll(() => {
  ticker?.cleanup();
  painter?.cleanup();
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

// GL_CONTEXT_LOST_KHR (0x507) for a context that holds an EGLImage of a renderbuffer,
// which a checkpoint does not carry: the program makes a new context. Its
// ES3 context, with a multisampled framebuffer object, is not lost.
for (const painted of [
  {
    name: "keep the GL context of a copy, and the pixels that it drew in a GPU buffer object",
    args: ["probe"],
    runs: 43,
    second: "status 0x0\nread 51 102 153 255\ncleared 102 153 204 255\ndrew 204 153 102 255\ntexel 10 20 30 40\nface 55 60 70 80\nrgb 90 91 92 255\npacked 132 130 255 255\nrenderbuffer 102 153 204 255\nfloats 0.400 0.600 0.800 1.000\nfarther 102 153 204 255\nnearer 204 153 102 255\nsurface-farther 102 153 204 255\nsurface-nearer 204 153 102 255\nother 102 153 204 255\nsame 204 153 102 255\nstencil-other 102 153 204 255\nstencil-same 204 153 102 255\nsampled 77 77 77 99\nhalf-float 51 102 153 255\n"
      + "multisample-status 0x0\nmultisample 102 153 204 255\nmultisample-farther 102 153 204 255\nmultisample-nearer 204 153 102 255\nmultisample-other 102 153 204 255\nmultisample-same 204 153 102 255\ndepth-texture-farther 102 153 204 255\ndepth-texture-nearer 204 153 102 255\nintegers 1 20 200 255\nlayer 21 22 23 24\nfloat-texel 0.250 100000.500 -3.000 1.000\ninteger-texel -1 2 -32768 32767\nten-bit-texel 1 1023 512 3\nsrgb-texel 10 128 200 77\n"
      + "kept 204 153 102 255\n",
    stderr: "",
  },
  {
    name: "lose a GL context that holds what the checkpoint does not carry, and keep the GPU buffer object",
    args: ["probe", "image"],
    runs: 20,
    second: "status 0x507\n"
      + "multisample-status 0x0\nmultisample 102 153 204 255\nmultisample-farther 102 153 204 255\nmultisample-nearer 204 153 102 255\nmultisample-other 102 153 204 255\nmultisample-same 204 153 102 255\ndepth-texture-farther 102 153 204 255\ndepth-texture-nearer 204 153 102 255\nintegers 1 20 200 255\nlayer 21 22 23 24\nfloat-texel 0.250 100000.500 -3.000 1.000\ninteger-texel -1 2 -32768 32767\nten-bit-texel 1 1023 512 3\nsrgb-texel 10 128 200 77\n"
      + "kept 51 102 153 255\n",
    stderr: "kandelo-gl: glReadPixels: GPU context lost: EIO (renderer lost or device reset)\n",
  },
]) test(painted.name, async ({ page, baseURL }) => {
  test.setTimeout(120_000);
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.mkdir("/tmp", 0o1777);
  image.writeFile("/bin/probe", groupedFixture(readFileSync(painter.programPath)), 0o755);
  const imageBytes = await image.saveImage();
  for (const [path, bytes] of [
    ["__restore_kernel", readFileSync(resolveBinary("kernel.wasm"))],
    ["__restore_image", Buffer.from(imageBytes)],
    ["__restore_executor", readFileSync(resolveBinary("kandelo_gpu_executor32.wasm"))],
  ] as const) {
    await page.route(`**/${path}`, route => route.fulfill({ body: bytes, contentType: "application/wasm" }));
  }
  const errors: string[] = [];
  page.on("pageerror", error => errors.push(error.message));
  await installBrowserMemoryBoundaryProbe(page);
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/src/browser-kernel-host.ts", import.meta.url));
  try {
    const result = await page.evaluate(async ({ url, args }) => {
      const { BrowserKernel } = await import(/* @vite-ignore */ url);
      const state = {
        first: "", second: "", stderr: "", status: -1, device: [] as number[] | undefined,
        diagnostics: [] as unknown[],
      };
      const probe: { kernels: { destroy(): Promise<void> }[] } = { kernels: [] };
      (globalThis as any).__restoreProbe = probe;
      const kernelWasm = await (await fetch("/__restore_kernel")).arrayBuffer();
      const vfsImage = new Uint8Array(await (await fetch("/__restore_image")).arrayBuffer());
      let pid = 0;
      let exited!: (status: number) => void;
      const exit = new Promise<number>(resolve => { exited = resolve; });
      const start = async (output: "first" | "second", restore?: unknown) => {
        const kernel = new BrowserKernel({ kernelOwnedFs: true, restore, gpuExecutorUrl: "/__restore_executor",
          onStdout: (data: Uint8Array) => { state[output] += new TextDecoder().decode(data); },
          onStderr: (data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
          onHostDiagnostic: (value: unknown) => state.diagnostics.push(value),
          onProcessEvent: (event: { kind: string; pid: number; exitStatus?: number }) => {
            if (output === "second" && event.kind === "exit" && event.pid === pid) exited(event.exitStatus!);
          },
        });
        probe.kernels.push(kernel);
        await kernel.initFromImage({ kernelWasm, vfsImage: vfsImage.slice() });
        return kernel;
      };
      const source = await start("first");
      ({ pid } = await source.spawnFromVfs("/bin/probe", args, {
        memoryGroup: { create: { memoryBytes: 2048 * 65536, maximumProcesses: 8, maximumTasks: 16, gpu: true } },
      }));
      while (!state.first.includes("ready\n")) await new Promise(resolve => setTimeout(resolve, 5));
      await source.freeze(20_000);
      const checkpoint = await source.checkpoint();
      state.device = checkpoint.device?.map((run: Uint8Array) => run.byteLength);
      await source.destroy();
      probe.kernels.length = 0;
      const target = await start("second", { checkpoint, timeoutMs: 20_000 });
      await target.thaw();
      target.appendStdinData(pid, new TextEncoder().encode("\n"));
      state.status = await exit;
      await target.destroy();
      probe.kernels.length = 0;
      return state;
    }, { url: new URL(`/@fs${module}`, baseURL).href, args: painted.args });
    expect(result.stderr).toBe(painted.stderr);
    expect(result.diagnostics).toEqual([]);
    expect(result.first).toBe("drawn 51 102 153 255\nready\n");
    // The index of the executor and the BO. For a context that is carried:
    // the color of its pbuffer, the store of its GL buffer, the two sources
    // and the interface table of its program, the texel of its texture, its
    // stream, and the record that names it. The ES3 context of the program
    // is carried in both cases, with fourteen runs.
    expect(result.device).toHaveLength(painted.runs);
    expect(result.device!.slice(0, 2)).toEqual([16 + 20 + (painted.runs === 43 ? 24 : 12), 64 * 64 * 4]);
    expect(result.second).toBe(painted.second);
    expect(result.status).toBe(0);
  } finally {
    await page.evaluate(async () => {
      for (const kernel of (globalThis as any).__restoreProbe?.kernels ?? []) await kernel.destroy();
    });
  }
  expect(errors).toEqual([]);
  expect(await memoryBoundaryFailures(page)).toEqual([]);
});
