/**
 * Ending a program whose threads are all asleep in calls that run in their
 * own Workers, on Node. Such a thread has no request on its channel for the
 * host to answer, so the kernel must end its sleep: otherwise the host waits
 * out its limit and ends each Worker by force. A stopped program ends like
 * any other: nobody continues it any more.
 * apps/browser-demos/test/in-thread-teardown.spec.ts is the browser half.
 */
import { afterAll, beforeAll, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary } from "../src/shared/binary-resolver";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

let probe: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  probe = compileSdkFixture(new URL("./fixtures/in-thread-teardown.c", import.meta.url), ["-pthread"]);
}, 600_000);
afterAll(() => probe?.cleanup());

const SIGSTOP = 19;

it.each(["sleep", "threads"].flatMap((mode) => ["runs", "is stopped"].flatMap((state) =>
  [true, false].map((direct) => [mode, state, direct] as const))))(
  "destroy ends a program asleep in %s at once, which %s, with direct syscalls %s", async (mode, state, directSyscalls) => {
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
    const host = new NodeComputer({
      onStdout: (_pid, data) => { stdout += new TextDecoder().decode(data); },
    }, {
      directSyscalls,
      onProcessEvent: (event) => { if (event.kind === "exit") exits.push(event.exitStatus); },
    });
    let took: number;
    try {
      await host.start({
        from: image,
        kernel: Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer,
      });
      const { pid, exit } = await host.spawn("/bin/probe", ["probe", mode]);
      void exit.catch(() => {});
      while (!stdout.includes("asleep")) await new Promise((done) => setTimeout(done, 5));
      await new Promise((done) => setTimeout(done, 100));
      if (directSyscalls) {
        const counts = await internals(host).getDirectSyscallCounts();
        expect(counts?.some(({ direct }) => direct > 0)).toBe(true);
      }
      if (state === "is stopped") {
        expect(await host.signalProcess(pid, SIGSTOP)).toBe(true);
        await vi.waitFor(async () => {
          expect((await internals(host).enumProcs()).find((process) => process.pid === pid)?.state).toBe("T");
        });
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
