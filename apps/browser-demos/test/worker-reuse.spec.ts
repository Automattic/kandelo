import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// The browser half of host/test/worker-reuse.test.ts. A Worker whose program
// ended idle runs later programs in Chromium and Firefox; on WebKit every
// program gets its own Worker (host/src/worker-entry-browser.ts).
//
// Each program's Worker holds a `kandelo-worker-life:` Web Lock while the
// program runs (host/src/worker-life-lock.ts). The lock's client names the
// Worker, so the clients count how many Workers ran the programs.
let probe: ReturnType<typeof compileSdkFixture> | undefined;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  probe = compileSdkFixture(new URL("../../../host/test/fixtures/worker-reuse.c", import.meta.url), ["-pthread"],
    { forkInstrument: true });
});
test.afterAll(() => probe?.cleanup());

for (const directSyscalls of [true, false]) {
  test(`nothing carries over between programs, with direct syscalls ${directSyscalls ? "on" : "off"}`, async ({ page, baseURL, browserName }) => {
    test.setTimeout(180_000);
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.mkdir("/tmp", 0o1777);
    image.writeFile("/bin/probe", readFileSync(probe!.programPath), 0o755);
    const imageBytes = await image.saveImage();
    await page.route("**/__reuse_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
    await page.route("**/__reuse_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const module = fileURLToPath(new URL("../../../host/src/browser-kernel-host.ts", import.meta.url));
    const result = await page.evaluate(async ({ url, directSyscalls }) => {
      const { BrowserKernel } = await import(/* @vite-ignore */ url);
      let stdout = "";
      let stderr = "";
      // 256 MiB each, so that the programs fit WebKit's reservation pool.
      const kernel = new BrowserKernel({ kernelOwnedFs: true, directSyscalls, maxMemoryPages: 4096,
        onStdout: (data: Uint8Array) => { stdout += new TextDecoder().decode(data); },
        onStderr: (data: Uint8Array) => { stderr += new TextDecoder().decode(data); },
      });
      try {
        await kernel.initFromImage({
          kernelWasm: await (await fetch("/__reuse_kernel")).arrayBuffer(),
          vfsImage: new Uint8Array(await (await fetch("/__reuse_image")).arrayBuffer()),
        });
        const programs = 12;
        const workers = new Set<string>();
        for (let run = 1; run <= programs; run++) {
          const program = await kernel.spawnFromVfs("/bin/probe", ["probe", "hold"]);
          while (stdout.split("ready\n").length - 1 < run) await new Promise(done => setTimeout(done, 5));
          for (const lock of (await navigator.locks.query()).held ?? []) {
            if (lock.name?.startsWith("kandelo-worker-life:")) workers.add(lock.clientId!);
          }
          kernel.appendStdinData(program.pid, new Uint8Array([10]));
          const held = await program.exit;
          if (held !== 0) throw new Error(`a waiting program ended with status ${held}: ${stderr}`);
        }
        stdout = "";
        const { exit } = await kernel.spawnFromVfs("/bin/probe", ["probe"]);
        return { programs, workers: workers.size, status: await exit, stdout, stderr };
      } finally {
        await kernel.destroy();
      }
    }, { url: `/@fs${module}`, directSyscalls });
    expect({ status: result.status, stdout: result.stdout, stderr: result.stderr })
      .toEqual({ status: 0, stdout: "60 programs ran\n", stderr: "" });
    // Without direct syscalls a Worker takes no life lock, so none is counted.
    if (directSyscalls) {
      if (browserName === "webkit") expect(result.workers).toBe(result.programs);
      else expect(result.workers).toBeLessThanOrEqual(result.programs / 2);
    }
  });
}
