import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// The browser half of host/test/in-thread-teardown.test.ts: a program whose
// threads are all asleep in calls that run in their own Workers ends at once
// when its computer is destroyed, and when the host ends it alone, as closing a
// terminal does. Ended by force instead, a WebKit Worker never goes away and
// keeps its process's memory.
//
// Every Worker holds a `kandelo-worker-life:` Web Lock until its program has
// returned to JavaScript (host/src/supervisor/life-lock.ts), so a lock still held
// names a Worker that was left asleep.
let probe: ReturnType<typeof compileSdkFixture> | undefined;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  probe = compileSdkFixture(new URL("../../../host/test/fixtures/in-thread-teardown.c", import.meta.url), ["-pthread"]);
});
test.afterAll(() => probe?.cleanup());

for (const ended of ["alone", "with its computer"] as const)
for (const state of ["sleeping", "stopped"] as const)
for (const directSyscalls of [true, false]) {
  test(`a ${state} program ends at once ${ended}, with direct syscalls ${directSyscalls ? "on" : "off"}`, async ({ page, baseURL }) => {
    test.setTimeout(120_000);
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.writeFile("/bin/probe", readFileSync(probe!.programPath), 0o755);
    const imageBytes = await image.saveImage();
    await page.route("**/__end_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
    await page.route("**/__end_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
    const warnings: string[] = [];
    page.on("console", message => { if (message.type() === "warning") warnings.push(message.text()); });
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
    const result = await page.evaluate(async ({ url, directSyscalls, alone, stopped }) => {
      const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
      let stdout = "";
      const exits: (number | undefined)[] = [];
      const kernel = new BrowserComputer({
        onStdout: (_pid: number, data: Uint8Array) => { stdout += new TextDecoder().decode(data); },
      }, {
        directSyscalls,
        onProcessEvent: (event: { kind: string; exitStatus?: number }) => {
          if (event.kind === "exit") exits.push(event.exitStatus);
        },
      });
      const held = async (): Promise<number> => ((await navigator.locks.query()).held ?? [])
        .filter(lock => lock.name?.startsWith("kandelo-worker-life:")).length;
      let destroyed = false;
      try {
        await kernel.start({
          from: new Uint8Array(await (await fetch("/__end_image")).arrayBuffer()),
          kernel: await (await fetch("/__end_kernel")).arrayBuffer(),
        });
        const program = await kernel.spawn("/bin/probe", ["probe", "threads"]);
        void program.exit.catch(() => {});
        while (!stdout.includes("asleep")) await new Promise(done => setTimeout(done, 5));
        await new Promise(done => setTimeout(done, 200));
        const asleep = await held();
        if (stopped) {
          await kernel.signalProcess(program.pid, 19);
          const state = async () => (await internals(kernel).enumProcs()).find((process: { pid: number }) => process.pid === program.pid)?.state;
          while (await state() !== "T") await new Promise(done => setTimeout(done, 5));
        }
        const start = performance.now();
        if (alone) await internals(kernel).terminateProcess(program.pid);
        else { destroyed = true; await kernel.destroy(); }
        const took = performance.now() - start;
        const deadline = performance.now() + 5_000;
        let left = await held();
        while (left > 0 && performance.now() < deadline) {
          await new Promise(done => setTimeout(done, 20));
          left = await held();
        }
        return { asleep, took, left, exits };
      } finally {
        if (!destroyed) await kernel.destroy();
      }
    }, { url: new URL(`/@fs${module}`, baseURL).href, directSyscalls, alone: ended === "alone", stopped: state === "stopped" });
    // The main thread and eight others. Without direct syscalls, a Worker
    // still has a kernel instance of its own, for fork, and so a life lock.
    expect(result.asleep).toBe(9);
    expect(result.left, "Workers left asleep").toBe(0);
    // From the program's own exit. A Worker ended by force reports none.
    if (ended === "with its computer") expect(result.exits).toEqual([137]);
    // Under the time the host waits before it ends Workers by force.
    expect(result.took).toBeLessThan(1400);
    expect(warnings.filter(text => /cooperatively|force-terminating|still reachable/.test(text))).toEqual([]);
  });
}
