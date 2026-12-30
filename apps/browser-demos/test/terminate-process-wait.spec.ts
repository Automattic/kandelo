import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// The browser half of host/test/terminate-process-wait.test.ts: a process that
// the host ends dies by SIGKILL. Its parent reaps it and the caller gets the
// status it asked for, whether the child slept or was busy.
let probe: ReturnType<typeof compileSdkFixture> | undefined;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  probe = compileSdkFixture(new URL("../../../host/test/fixtures/terminate-process-wait.c", import.meta.url), [], { forkInstrument: true });
});
test.afterAll(() => probe?.cleanup());

for (const mode of ["sleep", "loop"])
for (const directSyscalls of [true, false]) {
  test(`a parent reaps a child in ${mode} that the host ended, with direct syscalls ${directSyscalls ? "on" : "off"}`, async ({ page, baseURL }) => {
    test.setTimeout(120_000);
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.writeFile("/bin/probe", readFileSync(probe!.programPath), 0o755);
    const imageBytes = await image.saveImage();
    await page.route("**/__end_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
    await page.route("**/__end_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
    const result = await page.evaluate(async ({ url, directSyscalls, mode }) => {
      const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
      let stdout = "";
      const exits: { pid: number; exitStatus?: number }[] = [];
      const kernel = new BrowserComputer({
        onStdout: (_pid: number, data: Uint8Array) => { stdout += new TextDecoder().decode(data); },
      }, {
        directSyscalls,
        onProcessEvent: (event: { kind: string; pid: number; exitStatus?: number }) => {
          if (event.kind === "exit") exits.push(event);
        },
      });
      try {
        await kernel.start({
          from: new Uint8Array(await (await fetch("/__end_image")).arrayBuffer()),
          kernel: await (await fetch("/__end_kernel")).arrayBuffer(),
        });
        const parent = await kernel.spawn("/bin/probe", ["probe", mode]);
        while (!/child \d+\n/.test(stdout)) await new Promise(done => setTimeout(done, 5));
        const child = Number(/child (\d+)/.exec(stdout)![1]);
        // Let the child get into its sleep or loop.
        await new Promise(done => setTimeout(done, 200));
        await internals(kernel).terminateProcess(child, 143);
        return { parent: await parent.exit, stdout: stdout.replace(String(child), "PID"),
          child: exits.filter(({ pid }) => pid === child).map(({ exitStatus }) => exitStatus) };
      } finally {
        await kernel.destroy();
      }
    }, { url: new URL(`/@fs${module}`, baseURL).href, directSyscalls, mode });
    expect(result).toEqual({ parent: 0, stdout: "child PID\nsignal 9\n", child: [143] });
  });
}
