import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// A saved computer's limits are on its disk, so they reach the kernel when its
// files can be read and before its first process.
let program: ReturnType<typeof compileSdkFixture> | undefined;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  program = compileSdkFixture(new URL("../../../programs/exec-child.c", import.meta.url));
});
test.afterAll(() => program?.cleanup());

test("limits that the files ask for decide how large a program may be", async ({ page, baseURL }) => {
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.writeFile("/bin/program", readFileSync(program!.programPath), 0o755);
  const imageBytes = await image.saveImage();
  await page.route("**/__limits_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route("**/__limits_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
  const result = await page.evaluate(async ({ url }) => {
    const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
    const run = async (maxProgramMemoryBytes: number): Promise<string> => {
      const kernel = new BrowserComputer({ maxProgramMemoryBytes: 64 * 1024 * 1024 });
      try {
        await internals(kernel).start({
          kernel: await (await fetch("/__limits_kernel")).arrayBuffer(),
          from: new Uint8Array(await (await fetch("/__limits_image")).arrayBuffer()),
          limits: async () => {
            if (await internals(kernel).statVfsPath("/bin/program") === null) throw new Error("the files cannot be read yet");
            return { maxProgramMemoryBytes, maxWorkers: 4 };
          },
        });
        const { exit } = await kernel.spawn("/bin/program", ["program"]);
        return `exit ${await exit}`;
      } catch (error) {
        return /errno \d+/.exec(String(error))?.[0] ?? String(error);
      } finally {
        await kernel.destroy();
      }
    };
    return { small: await run(2 * 1024 * 1024), large: await run(64 * 1024 * 1024) };
  }, { url: new URL(`/@fs${module}`, baseURL).href });
  // The program ends with 42.
  expect(result).toEqual({ small: "errno 12", large: "exit 42" });
});
