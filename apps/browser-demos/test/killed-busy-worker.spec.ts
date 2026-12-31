import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture, createGroupedSdkFixtures } from "../../../host/test/support/compile-sdk-fixture";
import { groupOf } from "../../../host/test/support/grouped-programs";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// Issue #2127: a killed thread that makes no further system call must still
// give its Worker back. WebKit's `terminate()` does not stop a Wasm loop, and
// Kandelo ends a WebKit Worker only after its instances are drained
// (docs/in-thread-kernel.md, "Ending Workers on JavaScriptCore"), so the
// thread itself has to leave Wasm.
//
// Every process and pthread Worker holds a `kandelo-worker-life:` Web Lock
// until its program has returned to JavaScript (host/src/supervisor/life-lock.ts),
// or its Worker has ended. Once every process is gone, one still held names a
// Worker that is still running guest code.
const source = new URL("../../../host/test/fixtures/killed-busy-worker.c", import.meta.url);

type Fixture = ReturnType<typeof compileSdkFixture>;
let built: { threads: Fixture; forks: Fixture; loads: Fixture; linked: Fixture; shared: Fixture; library: Fixture } | undefined;
const grouped = createGroupedSdkFixtures();
const cleanups: (() => void)[] = [() => grouped.cleanup()];
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  const build = (...args: Parameters<typeof compileSdkFixture> extends [URL, ...infer Rest] ? Rest : never) => {
    const fixture = compileSdkFixture(source, ...args);
    cleanups.push(fixture.cleanup);
    return fixture;
  };
  const shared = build([
    "-DLIBRARY", "-shared", "-fkandelo-shared-libraries", "-Wl,-soname,libcompute.so",
  ], { forkInstrument: true, forkInstrumentArgs: ["--entry", "env.fork"] });
  built = {
    threads: build(["-pthread"]),
    forks: build(["-DFORKS"], { forkInstrument: true }),
    loads: build(["-DLOADS", "-ldl", "-Wl,--no-kandelo-fork-for-plugins"], {
      forkInstrument: true,
    }),
    linked: build(["-DLINKED", shared.programPath], { forkInstrument: true }),
    shared,
    library: build(["-DLIBRARY", "-shared", "-fPIC"]),
  };
  // Kept for the test that runs it.
  grouped.build(source, ["-pthread"]);
});
test.afterAll(() => { for (const cleanup of cleanups) cleanup(); });

/** Each mode and how many Workers it has at once, the parent's included. */
const modes = {
  loop: 2, recursion: 2, "thread-loop": 3, wait: 2, fork: 3, "side-module": 2, "shared-library": 2,
  exec: 3, "exec-killed": 3, "thread-exec": 3, "thread-exit": 3,
} as const;

/** The modes in which a signal ends a program that computes and makes no call. */
const computing: readonly string[] = ["loop", "recursion", "thread-loop"];

for (const mode of Object.keys(modes) as (keyof typeof modes)[]) {
  test(`a retired busy thread gives its Worker back: ${mode}`, async ({ page, baseURL, browserName }) => {
    test.setTimeout(120_000);
    const kernelBytes = readFileSync(resolveBinary("kernel.wasm"));
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.mkdir("/tmp", 0o1777);
    const { threads, forks, loads, linked, shared, library } = built!;
    const program = mode === "fork" ? forks : mode === "side-module" ? loads
      : mode === "shared-library" ? linked : threads;
    image.writeFile("/bin/probe", readFileSync(program.programPath), 0o755);
    image.mkdir("/lib", 0o755);
    image.writeFile("/lib/libcompute.so", readFileSync((mode === "shared-library" ? shared : library).programPath), 0o755);
    const imageBytes = await image.saveImage();
    await page.route("**/__kill_kernel", route => route.fulfill({ body: Buffer.from(kernelBytes) }));
    await page.route("**/__kill_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
    const warnings: string[] = [];
    page.on("console", message => { if (message.type() === "warning") warnings.push(message.text()); });
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
    const { diagnostics, ...result } = await page.evaluate(async ({ url, mode }) => {
      const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
      const state = { stdout: "", stderr: "", diagnostics: [] as string[], retired: [] as string[] };
      const kernel = new BrowserComputer({
        onHostDiagnostic: ({ message }: { message: string }) => { state.diagnostics.push(message); },
        onStdout: (_pid: number, data: Uint8Array) => { state.stdout += new TextDecoder().decode(data); },
        onStderr: (_pid: number, data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
      }, {
        onProcessGenerationEvent: (event: { kind: string; leaseDisposition?: string }) => {
          if (event.kind === "retired") state.retired.push(event.leaseDisposition!);
        },
      });
      const running = async (): Promise<number> => ((await navigator.locks.query()).held ?? [])
        .filter(lock => lock.name?.startsWith("kandelo-worker-life:")).length;
      try {
        await kernel.start({
          from: new Uint8Array(await (await fetch("/__kill_image")).arrayBuffer()),
          kernel: await (await fetch("/__kill_kernel")).arrayBuffer(),
        });
        // The first of these programs compiles the library, and the second
        // runs that module.
        if (mode === "side-module") {
          await (await kernel.spawn("/bin/probe", ["probe", mode])).exit;
          state.stdout = "";
        }
        const parent = await kernel.spawn("/bin/probe", ["probe", mode]);
        let most = 0;
        let exited = false;
        const exit = parent.exit.then((status: number) => { exited = true; return status; });
        while (!exited) {
          most = Math.max(most, await running());
          await new Promise(resolve => setTimeout(resolve, 20));
        }
        const status = await exit;
        // Bounds the failure only: a Worker that leaves Wasm does so within
        // milliseconds, and one that does not never will.
        // A killed program must not get the 5 seconds that exec gives the old
        // program's threads.
        const deadline = performance.now() + (mode === "exec-killed" ? 4_000 : 10_000);
        let left = await running();
        while (left > 0 && performance.now() < deadline) {
          await new Promise(resolve => setTimeout(resolve, 20));
          left = await running();
        }
        const { libraries } = await internals(kernel).getWasmModuleCacheStats();
        return Object.assign(state, { status, most, left, compiledLibraries: libraries?.compiles });
      } finally {
        await kernel.destroy();
      }
    }, { url: new URL(`/@fs${module}`, baseURL).href, mode });
    expect(result, warnings.join("\n")).toMatchObject({ status: 0, stdout: "gone\n", stderr: "" });
    // Also that nothing was in use any more when the computer was destroyed.
    expect(diagnostics).toEqual([]);
    expect(result.compiledLibraries)
      .toBe(mode === "side-module" || mode === "shared-library" ? 1 : 0);
    expect(result.most).toBeGreaterThanOrEqual(modes[mode]);
    expect(result.left, "Workers still running guest code after every process ended").toBe(0);
    expect(warnings.filter(text => text.includes("still reachable"))).toEqual([]);
    if (computing.includes(mode)) {
      // The host can say why it had to end the Worker. On WebKit the program
      // leaves by itself (JSC-TERMINATE-WASM-LOOP), so nothing is ended.
      expect(result.retired).toContain(browserName === "webkit" ? "quiescent" : "no-more-calls");
      expect(result.retired).not.toContain("forced");
    }
  });
}

// Nobody is left to retire a program when its page goes: the browser ends the
// kernel's Worker and the supervisor too. Then the engine alone has to end the
// Workers, and WebKit does so only where the program's own checks let it.
for (const mode of ["loop", "recursion", "thread-loop", "wait", "side-module", "group"] as const) {
  test(`a page that is reloaded leaves no busy thread behind: ${mode}`, async ({ page, context, baseURL }) => {
    test.setTimeout(120_000);
    const image = KandeloImageFs.create();
    for (const path of ["/bin", "/lib"]) image.mkdir(path, 0o755);
    image.mkdir("/tmp", 0o1777);
    image.writeFile("/bin/probe", mode === "group" ? grouped.build(source, ["-pthread"]).groupedBytes
      : readFileSync((mode === "side-module" ? built!.loads : built!.threads).programPath), 0o755);
    image.writeFile("/lib/libcompute.so", readFileSync(built!.library.programPath), 0o755);
    const imageBytes = Buffer.from(await image.saveImage());
    await page.route("**/__reload_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
    await page.route("**/__reload_image", route => route.fulfill({ body: imageBytes }));
    const url = new URL("/trap-signal-test.html", baseURL).href;
    // Another page of the site sees the locks of the Workers that are left.
    const witness = await context.newPage();
    await witness.goto(url);
    const running = () => witness.evaluate(async () => ((await navigator.locks.query()).held ?? [])
      .filter(lock => lock.name?.startsWith("kandelo-worker-life:")).length);
    await page.goto(url);
    const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
    await page.evaluate(async ({ url, argv, memoryGroup }) => {
      const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
      const ready = Promise.withResolvers<void>();
      const computer = new BrowserComputer({ onStdout: () => ready.resolve() });
      await computer.start({
        from: new Uint8Array(await (await fetch("/__reload_image")).arrayBuffer()),
        kernel: await (await fetch("/__reload_kernel")).arrayBuffer(),
      });
      await internals(computer).spawn("/bin/probe", argv, { memoryGroup });
      // It prints just before it stops making calls.
      await ready.promise;
    }, {
      url: new URL(`/@fs${module}`, baseURL).href,
      argv: ["probe", "child", mode === "group" ? "loop" : mode],
      memoryGroup: mode === "group" ? groupOf({ name: "probe", prints: [] }) : undefined,
    });
    expect(await running()).toBeGreaterThan(0);
    await page.reload();
    // Bounds the failure only, as above.
    await expect.poll(running, { timeout: 10_000 }).toBe(0);
  });
}
