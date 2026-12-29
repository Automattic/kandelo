import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// A Worker runs one program and then ends (docs/architecture.md, "Workers are
// never reused"). The client of a program's `kandelo-worker-life:` Web Lock names
// its Worker. Node's `locks.query()` reports no other thread's locks, so
// host/test/node-worker-adapter.test.ts covers Node.
let program: ReturnType<typeof compileSdkFixture> | undefined;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  program = compileSdkFixture(new URL("../../../host/test/fixtures/one-program.c", import.meta.url));
});
test.afterAll(() => program?.cleanup());

test("runs each program in a Worker of its own", async ({ page, baseURL }) => {
  test.setTimeout(120_000);
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.writeFile("/bin/one", readFileSync(program!.programPath), 0o755);
  const imageBytes = await image.saveImage();
  await page.route("**/__one_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route("**/__one_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/src/browser-kernel-host.ts", import.meta.url));
  const result = await page.evaluate(async ({ url }) => {
    const { BrowserKernel } = await import(/* @vite-ignore */ url);
    let stdout = "";
    const kernel = new BrowserKernel({ kernelOwnedFs: true,
      onStdout: (data: Uint8Array) => { stdout += new TextDecoder().decode(data); },
    });
    try {
      await kernel.initFromImage({
        kernelWasm: await (await fetch("/__one_kernel")).arrayBuffer(),
        vfsImage: new Uint8Array(await (await fetch("/__one_image")).arrayBuffer()),
      });
      const statuses: number[] = [];
      const workers = new Set<string>();
      for (let run = 1; run <= 8; run++) {
        const { pid, exit } = await kernel.spawnFromVfs("/bin/one", ["one"], { stdin: "open" });
        while (stdout.split("ready\n").length - 1 < run) await new Promise(done => setTimeout(done, 5));
        for (const lock of (await navigator.locks.query()).held ?? []) {
          if (lock.name?.startsWith("kandelo-worker-life:")) workers.add(lock.clientId!);
        }
        kernel.appendStdinData(pid, new Uint8Array([10]));
        statuses.push(await exit);
      }
      // Nobody will give this one input, so it finds the end of it.
      const alone = await kernel.spawnFromVfs("/bin/one", ["one"]);
      return { statuses, workers: workers.size, withoutInput: await alone.exit };
    } finally {
      await kernel.destroy();
    }
  }, { url: new URL(`/@fs${module}`, baseURL).href });
  expect(result).toEqual({ statuses: Array(8).fill(0), workers: 8, withoutInput: 1 });
});
