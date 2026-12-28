import { readFileSync } from "node:fs";
import { afterAll, beforeAll, expect, it } from "vitest";
import { NodeKernelHost } from "../src/node-kernel-host";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// A frozen machine (docs/architecture.md, "Machine freeze") copied out of
// one host and run again in another, through the normal SDK, libc glue,
// Node host and shipped kernel.
let timed: ReturnType<typeof compileSdkFixture>;

beforeAll(() => {
  timed = compileSdkFixture(new URL("./fixtures/machine-freeze-timed.c", import.meta.url), [], { forkInstrument: true });
}, 600_000);

afterAll(() => {
  timed?.cleanup();
});

it("runs a frozen program again in a new host, from the call the freeze ended", async () => {
  let first = "";
  const source = new NodeKernelHost({
    maxWorkers: 8, directSyscalls: false,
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
    maxWorkers: 8, directSyscalls: false,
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
