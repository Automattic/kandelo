/**
 * Ending a process from outside: its parent reaps a child that was killed,
 * and the caller gets the status it asked for, whether the program could
 * leave by itself or had to be ended by force.
 * apps/browser-demos/test/terminate-process-wait.spec.ts is the browser half.
 */
import { afterAll, beforeAll, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary } from "../src/shared/binary-resolver";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

let probe: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  probe = compileSdkFixture(new URL("./fixtures/terminate-process-wait.c", import.meta.url), [], { forkInstrument: true });
}, 600_000);
afterAll(() => probe?.cleanup());

it.each(["sleep", "loop"].flatMap((mode) => [true, false].map((direct) => [mode, direct] as const)))(
  "a parent reaps a child in %s that the host ended, with direct syscalls %s", async (mode, directSyscalls) => {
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
    const exits: { pid: number; exitStatus?: number }[] = [];
    const host = new NodeComputer({
      onStdout: (_pid, data) => { stdout += new TextDecoder().decode(data); },
    }, {
      directSyscalls,
      onProcessEvent: (event) => { if (event.kind === "exit") exits.push(event); },
    });
    try {
      await host.start({
        from: image,
        kernel: Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer,
      });
      const parent = await host.spawn("/bin/probe", ["probe", mode]);
      await expect.poll(() => stdout, { timeout: 10_000, interval: 5 }).toMatch(/child \d+\n/);
      const child = Number(/child (\d+)/.exec(stdout)![1]);
      // Let the child get into its sleep or loop.
      await new Promise((done) => setTimeout(done, 100));
      await internals(host).terminateProcess(child, 143);
      expect(await parent.exit).toBe(0);
      expect(stdout).toBe(`child ${child}\nsignal 9\n`);
      expect(exits.filter(({ pid }) => pid === child).map(({ exitStatus }) => exitStatus)).toEqual([143]);
    } finally {
      await host.destroy();
    }
  }, 30_000);
