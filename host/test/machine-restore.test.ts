import { readFileSync } from "node:fs";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { NodeKernelHost } from "../src/node-kernel-host";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// A frozen machine (docs/architecture.md, "Machine freeze") copied out of
// one host and run again in another, through the normal SDK, libc glue,
// Node host and shipped kernel.
let timed: ReturnType<typeof compileSdkFixture>;
let ticker: ReturnType<typeof compileSdkFixture>;

beforeAll(() => {
  ticker = compileSdkFixture(new URL("./fixtures/machine-freeze-ticker.c", import.meta.url), ["-pthread"], { forkInstrument: true });
  timed = compileSdkFixture(new URL("./fixtures/machine-freeze-timed.c", import.meta.url), [], { forkInstrument: true });
}, 600_000);

afterAll(() => {
  timed?.cleanup();
  ticker?.cleanup();
});

/** Each thread's counts, in the order printed. */
function counts(output: string, name: string): number[] {
  return output.split("\n").filter((line) => line.startsWith(`${name} `)).map((line) => Number(line.split(" ")[1]));
}

describe.each([
  ["with the in-thread kernel", true],
  ["on the channel alone", false],
])("a machine restore %s", (_label, directSyscalls) => {
  it("runs every thread of a frozen program again in a new host, with no lost step", async () => {
    let first = "";
    const source = new NodeKernelHost({
      maxWorkers: 8, directSyscalls,
      onStdout: (_pid, data) => { first += new TextDecoder().decode(data); },
    });
    await source.init();
    let checkpoint;
    try {
      // The host numbers the programs it runs, and a template ID holds that
      // number: the frozen program must not be the first of its host.
      const earlier = readFileSync(timed.programPath);
      await source.spawn(
        earlier.buffer.slice(earlier.byteOffset, earlier.byteOffset + earlier.byteLength), [timed.programPath],
      );
      const bytes = readFileSync(ticker.programPath);
      void source.spawn(
        bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), [ticker.programPath],
        { onStarted: () => {} },
      ).catch(() => {});
      while (first.split("\n").length < 40) await new Promise((resolve) => setTimeout(resolve, 5));
      await source.freeze(20_000);
      checkpoint = await source.checkpoint();
    } finally {
      await source.destroy();
    }

    let second = "";
    const target = new NodeKernelHost({
      maxWorkers: 8, directSyscalls,
      restore: { checkpoint, timeoutMs: 20_000 },
      onStdout: (_pid, data) => { second += new TextDecoder().decode(data); },
    });
    await target.init();
    try {
      await target.thaw();
      while (second.split("\n").length < 40) await new Promise((resolve) => setTimeout(resolve, 5));
      await target.freeze(20_000);
    } finally {
      await target.destroy();
    }
    for (const name of ["main", "worker"]) {
      expect(counts(second, name).length, name).toBeGreaterThan(5);
      const seen = [...counts(first, name), ...counts(second, name)];
      expect(seen, name).toEqual(seen.map((_, index) => index));
    }
  }, 120_000);

  it("runs a frozen program again in a new host, from the call the freeze ended", async () => {
    let first = "";
    const source = new NodeKernelHost({
      maxWorkers: 8, directSyscalls,
      onStdout: (_pid, data) => { first += new TextDecoder().decode(data); },
    });
    await source.init();
    let checkpoint;
    let pid!: number;
    try {
      const bytes = readFileSync(timed.programPath);
      void source.spawn(
        bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), [timed.programPath],
        { onStarted: (started) => { pid = started; } },
      ).catch(() => {});
      while (!first.includes("\n")) await new Promise((resolve) => setTimeout(resolve, 5));
      await expect(source.checkpoint()).rejects.toThrow("the machine is not frozen");
      await source.freeze(20_000);
      checkpoint = await source.checkpoint();
    } finally {
      await source.destroy();
    }
    expect(first).toBe("polling\n");

    let second = "";
    let exited!: (status: number) => void;
    const exit = new Promise<number>((resolve) => { exited = resolve; });
    const target = new NodeKernelHost({
      maxWorkers: 8, directSyscalls,
      restore: { checkpoint, timeoutMs: 20_000 },
      onStdout: (_pid, data) => { second += new TextDecoder().decode(data); },
      onProcessEvent: (event) => { if (event.kind === "exit" && event.pid === pid) exited(event.exitStatus!); },
    });
    await target.init();
    try {
      await new Promise((resolve) => setTimeout(resolve, 150));
      expect(second).toBe("");
      await target.thaw();
      expect(await exit).toBe(0);
      expect(second).toMatch(/^poll 0 after \d+\n$/);
    } finally {
      await target.destroy();
    }
  }, 120_000);
});

it("refuses a kernel memory that is not a whole number of pages", async () => {
  const target = new NodeKernelHost({
    maxWorkers: 8, directSyscalls: false,
    restore: { checkpoint: { kernelMemory: new Uint8Array(1), processes: [] }, timeoutMs: 20_000 },
  });
  try {
    await expect(target.init()).rejects.toThrow("cannot restore a 1-byte kernel memory");
  } finally {
    await target.destroy();
  }
}, 120_000);
