import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// The browser half of host/test/mapping-memory.test.ts. Where the kernel runs
// a call decides who grows the memory, so both ways are tested.
let program: ReturnType<typeof compileSdkFixture> | undefined;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  program = compileSdkFixture(new URL("../../../host/test/fixtures/mapping-memory.c", import.meta.url));
});
test.afterAll(() => program?.cleanup());

for (const directSyscalls of [true, false]) {
  test(`a mapping is zero when new and kept when it moves, with direct syscalls ${directSyscalls ? "on" : "off"}`, async ({ page, baseURL }) => {
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.writeFile("/bin/program", readFileSync(program!.programPath), 0o755);
    const imageBytes = await image.saveImage();
    await page.route("**/__mapping_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
    await page.route("**/__mapping_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
    const result = await page.evaluate(async ({ url, directSyscalls }) => {
      const { BrowserComputer } = await import(/* @vite-ignore */ url);
      let output = "";
      const add = (data: Uint8Array) => { output += new TextDecoder().decode(data); };
      const kernel = new BrowserComputer({ onStdout: (_pid: number, data: Uint8Array) => add(data), onStderr: (_pid: number, data: Uint8Array) => add(data) }, { directSyscalls });
      try {
        await kernel.start({
          from: new Uint8Array(await (await fetch("/__mapping_image")).arrayBuffer()),
          kernel: await (await fetch("/__mapping_kernel")).arrayBuffer(),
        });
        const { exit } = await kernel.spawn("/bin/program", ["program", "shared"]);
        return { status: await exit, output };
      } finally {
        await kernel.destroy();
      }
    }, { url: new URL(`/@fs${module}`, baseURL).href, directSyscalls });
    expect(result).toEqual({ status: 0, output: "MAPPING_MEMORY_PASS\n" });
  });
}
