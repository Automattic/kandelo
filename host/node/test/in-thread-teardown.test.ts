/**
 * Ending a program whose threads are all asleep in calls that run in their
 * own Workers, on Node. Such a thread has no request on its channel for the
 * host to answer, so the kernel must end its sleep: otherwise the host waits
 * out its limit and ends each Worker by force.
 * apps/browser-demos/test/in-thread-teardown.spec.ts is the browser half.
 */
import { afterAll, beforeAll, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary } from "../src/binary-resolver";
import { NodeKernelHost } from "../src/node-kernel-host";
import { compileSdkFixture } from "../../test/support/compile-sdk-fixture";

let probe: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  probe = compileSdkFixture(new URL("../../test/fixtures/in-thread-teardown.c", import.meta.url), ["-pthread"]);
}, 600_000);
afterAll(() => probe?.cleanup());

it.each(["sleep", "threads"].flatMap((mode) => [true, false].map((direct) => [mode, direct] as const)))(
  "destroy ends a program asleep in %s at once, with direct syscalls %s", async (mode, directSyscalls) => {
    const fs = KandeloImageFs.create();
    let image: Uint8Array;
    try {
      fs.mkdir("/bin", 0o755);
      fs.writeFile("/bin/probe", new Uint8Array(readFileSync(probe.programPath)), 0o755);
      image = await fs.saveImage();
    } finally {
      fs.reset();
    }
    let stdout = "";
    const exits: (number | undefined)[] = [];
    const host = new NodeKernelHost({
      rootfsImage: image,
      directSyscalls,
      onStdout: (_pid, data) => { stdout += new TextDecoder().decode(data); },
      onProcessEvent: (event) => { if (event.kind === "exit") exits.push(event.exitStatus); },
    });
    let took: number;
    try {
      await host.init(Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer);
      void (await host.spawnFromVfs("/bin/probe", ["probe", mode])).exit.catch(() => {});
      while (!stdout.includes("asleep")) await new Promise((done) => setTimeout(done, 5));
      await new Promise((done) => setTimeout(done, 100));
      if (directSyscalls) {
        const counts = await host.getDirectSyscallCounts();
        expect(counts?.some(({ direct }) => direct > 0)).toBe(true);
      }
    } finally {
      const start = performance.now();
      await host.destroy();
      took = performance.now() - start;
    }
    // 128 + SIGKILL, from the program's own exit; a Worker ended by force reports none.
    expect(exits).toEqual([137]);
    // Well under the time a destroy waits before it ends Workers by force.
    expect(took).toBeLessThan(1000);
  }, 30_000);
