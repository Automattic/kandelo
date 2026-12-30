import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { ABI_SYSCALLS } from "../../../host/src/generated/abi";
import type { DirectSyscallCount } from "../../../host/src/owner/process-answers";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// The browser half of host/test/direct-shared-memory.test.ts: two processes
// learn of each other's stores to anonymous shared memory only through calls
// that run in their own Workers.
let program: ReturnType<typeof compileSdkFixture>;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  program = compileSdkFixture(new URL("../../../host/test/fixtures/direct-shared-memory.c", import.meta.url), [], { forkInstrument: true });
});
test.afterAll(() => program?.cleanup());

for (const directSyscalls of [true, false]) {
  test(`anonymous shared memory stays coherent with direct syscalls ${directSyscalls ? "on" : "off"}`, async ({ page, baseURL }) => {
    test.setTimeout(180_000);
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.mkdir("/tmp", 0o1777);
    image.writeFile("/bin/probe", readFileSync(program.programPath), 0o755);
    const imageBytes = await image.saveImage();
    await page.route("**/__shared_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
    await page.route("**/__shared_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
    const errors: string[] = [];
    page.on("pageerror", error => errors.push(error.message));
    page.on("console", message => { if (message.type() === "error") errors.push(message.text()); });
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
    const result = await page.evaluate(async ({ url, directSyscalls }) => {
      const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
      const state = { stdout: "", stderr: "", diagnostics: [] as unknown[] };
      const kernel = new BrowserComputer({
        onStdout: (_pid: number, data: Uint8Array) => { state.stdout += new TextDecoder().decode(data); },
        onStderr: (_pid: number, data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
        onHostDiagnostic: (value: unknown) => state.diagnostics.push(value),
      }, {
        directSyscalls,
      });
      try {
        await kernel.start({
          from: new Uint8Array(await (await fetch("/__shared_image")).arrayBuffer()),
          kernel: await (await fetch("/__shared_kernel")).arrayBuffer(),
        });
        const child = await kernel.spawn("/bin/probe", ["probe"], { uid: 0, gid: 0 });
        const status = await child.exit;
        return { ...state, status, counts: await internals(kernel).getDirectSyscallCounts() };
      } finally { await kernel.destroy(); }
    }, { url: new URL(`/@fs${module}`, baseURL).href, directSyscalls });
    expect(result, JSON.stringify(result)).toMatchObject({ status: 0, stdout: "ok\n", stderr: "", diagnostics: [] });
    expect(errors).toEqual([]);
    const counts = (result.counts ?? []) as DirectSyscallCount[];
    for (const call of ["Read", "Write", "Flock", "Fcntl"] as const) {
      const direct = counts.find(count => count.nr === ABI_SYSCALLS[call])?.direct ?? 0;
      if (directSyscalls) expect(direct, `${call}: ${JSON.stringify(counts)}`).toBeGreaterThan(500);
      else expect(direct, call).toBe(0);
    }
    const sleeps = counts.filter(count => count.nr === ABI_SYSCALLS.Nanosleep || count.nr === ABI_SYSCALLS.ClockNanosleep)
      .reduce((sum, count) => sum + count.direct, 0);
    if (directSyscalls) expect(sleeps, JSON.stringify(counts)).toBeGreaterThan(0);
    else expect(sleeps).toBe(0);
    for (const call of ["Poll", "EpollPwait", "Recvfrom"] as const) {
      const direct = counts.find(count => count.nr === ABI_SYSCALLS[call])?.direct ?? 0;
      if (directSyscalls) expect(direct, `${call}: ${JSON.stringify(counts)}`).toBeGreaterThan(0);
      else expect(direct, call).toBe(0);
    }
  });
}
