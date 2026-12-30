import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// The browser half of host/test/stack-exhaustion-in-syscall.test.ts. How much
// stack a Worker has, and how much of it the kernel uses, is the engine's.
const PROGRAMS = ["stack-exhaustion-in-syscall", "fork-from-deep-stack"];
const CASES = [
  ["stack-exhaustion-in-syscall", "a program that runs out of stack in a system call dies alone", true],
  ["fork-from-deep-stack", "a fork child can use as much stack as its parent", true],
  // An in-thread call asks for room that hides what fork itself needs.
  ["fork-from-deep-stack", "a fork child can use as much stack as its parent, without in-thread calls", false],
] as const;
const fixtures: Partial<Record<string, ReturnType<typeof compileSdkFixture>>> = {};
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  for (const name of PROGRAMS) {
    const source = new URL(`../../../host/test/fixtures/${name}.c`, import.meta.url);
    fixtures[name] = compileSdkFixture(source, ["-pthread"], { forkInstrument: true });
  }
});
test.afterAll(() => { for (const fixture of Object.values(fixtures)) fixture?.cleanup(); });

for (const [name, title, directSyscalls] of CASES) test(title, async ({ page, baseURL, browserName }) => {
  test.setTimeout(300_000);
  // WebKit starts a program in an interpreter whose frames are ten times as
  // large as those of the code it compiles later. A child can get the large
  // ones where its parent had the small ones, and then has less room than its
  // parent through no fault of Kandelo. So it forks once, from a stack that
  // is not deep even with large frames.
  const args = name === "fork-from-deep-stack" && browserName === "webkit" ? ["300"] : [];
  const kernelBytes = readFileSync(resolveBinary("kernel.wasm"));
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.mkdir("/tmp", 0o1777);
  image.writeFile("/bin/probe", readFileSync(fixtures[name]!.programPath), 0o755);
  const imageBytes = await image.saveImage();
  await page.route("**/__stack_kernel", route => route.fulfill({ body: Buffer.from(kernelBytes) }));
  await page.route("**/__stack_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
  const result = await page.evaluate(async ({ url, args, directSyscalls }) => {
    const { BrowserComputer } = await import(/* @vite-ignore */ url);
    let stdout = "";
    const kernel = new BrowserComputer({
      onStdout: (_pid: number, data: Uint8Array) => { stdout += new TextDecoder().decode(data); },
    }, {
      directSyscalls,
    });
    await kernel.start({
      from: new Uint8Array(await (await fetch("/__stack_image")).arrayBuffer()),
      kernel: await (await fetch("/__stack_kernel")).arrayBuffer(),
    });
    try {
      const child = await kernel.spawn("/bin/probe", ["probe", ...args], { uid: 1000, gid: 1000 });
      const status = await child.exit;
      return { stdout, status };
    } catch (error) {
      return { stdout, status: String(error) };
    } finally {
      await kernel.destroy();
    }
  }, { url: new URL(`/@fs${module}`, baseURL).href, args, directSyscalls });
  expect(result, JSON.stringify(result)).toEqual({ stdout: "ok\n", status: 0 });
});
