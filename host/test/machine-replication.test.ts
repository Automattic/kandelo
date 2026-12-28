import { readFileSync } from "node:fs";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { NodeKernelHost } from "../src/node-kernel-host";
import type { MachineCheckpoint } from "../src/migration/checkpoint";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// A recording machine (crates/runtime-core/src/replication.rs) copied out
// of one host and run again in another with its replication log, through
// the normal SDK, libc glue, Node host and shipped kernel.
let readings: ReturnType<typeof compileSdkFixture>;

beforeAll(() => {
  readings = compileSdkFixture(new URL("./fixtures/machine-replication-readings.c", import.meta.url), [], { forkInstrument: true });
}, 600_000);

afterAll(() => {
  readings?.cleanup();
});

const line = new TextEncoder().encode("foo\n");
const readingsFormat = /^\d+\n\d+\n[0-9a-f]{16}\n[0-9a-f]{16}\n$/;
const notRecording = expect.stringContaining("the machine does not record a replication log");

describe.each([
  ["with the in-thread kernel", true],
  ["on the channel alone", false],
])("a machine replication %s", (_label, directSyscalls) => {
  /**
   * Run the readings program in a recording machine: its pid, a checkpoint
   * of the machine frozen before the readings, what it printed after and
   * the log of that time.
   */
  async function record() {
    let first = "";
    let exited!: (status: number) => void;
    const exit = new Promise<number>((resolve) => { exited = resolve; });
    let pid!: number;
    const source = new NodeKernelHost({
      maxWorkers: 8, directSyscalls, replication: "record",
      onStdout: (_pid, data) => { first += new TextDecoder().decode(data); },
      onProcessEvent: (event) => { if (event.kind === "exit" && event.pid === pid) exited(event.exitStatus!); },
    });
    await source.init();
    let checkpoint: MachineCheckpoint;
    let log: Uint8Array;
    try {
      const bytes = readFileSync(readings.programPath);
      void source.spawn(
        bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), [readings.programPath],
        { onStarted: (started) => { pid = started; } },
      ).catch(() => {});
      while (!first.includes("ready")) await new Promise((resolve) => setTimeout(resolve, 5));
      await source.freeze(20_000);
      await source.drainReplicationLog();
      checkpoint = await source.checkpoint();
      await source.thaw();
      source.appendStdinData(pid, line);
      expect(await exit).toBe(0);
      log = await source.drainReplicationLog();
      expect(await source.replicationDivergence()).toBeNull();
    } finally {
      await source.destroy();
    }
    const recorded = first.slice("ready\n".length);
    expect(recorded).toMatch(readingsFormat);
    await new Promise((resolve) => setTimeout(resolve, 1100));
    return { pid, checkpoint, log, recorded };
  }

  /**
   * Run the copy to its exit; returns its output, exit status, divergence
   * and its own log, or why it has none.
   */
  async function restore(
    pid: number, checkpoint: MachineCheckpoint,
    options: { replicationLog?: Uint8Array; replication?: "record" },
  ) {
    let output = "";
    let exited!: (status: number) => void;
    const exit = new Promise<number>((resolve) => { exited = resolve; });
    const target = new NodeKernelHost({
      maxWorkers: 8, directSyscalls, replication: options.replication,
      restore: { checkpoint, timeoutMs: 20_000, replicationLog: options.replicationLog },
      onStdout: (_pid, data) => { output += new TextDecoder().decode(data); },
      onProcessEvent: (event) => { if (event.kind === "exit" && event.pid === pid) exited(event.exitStatus!); },
    });
    await target.init();
    try {
      await target.thaw();
      target.appendStdinData(pid, line);
      const status = await exit;
      const divergence = await target.replicationDivergence();
      const log = await target.drainReplicationLog().catch((error: Error) => error.message);
      return { output, status, divergence, log };
    } finally {
      await target.destroy();
    }
  }

  it("gives the tasks of a copy the clock readings and random bytes the machine recorded", async () => {
    const { pid, checkpoint, log, recorded } = await record();

    expect(await restore(pid, checkpoint, { replicationLog: log }))
      .toEqual({ output: recorded, status: 0, divergence: null, log: notRecording });

    expect(await restore(pid, checkpoint, { replicationLog: new Uint8Array(0) }))
      .toEqual({ output: "", status: 1, divergence: { pid, tid: pid }, log: notRecording });
  }, 120_000);

  it("gives a copy restored without a log the mode of its own host", async () => {
    const { pid, checkpoint, recorded } = await record();

    const off = await restore(pid, checkpoint, {});
    expect(off).toEqual({ output: expect.stringMatching(readingsFormat), status: 0, divergence: null, log: notRecording });
    expect(off.output).not.toBe(recorded);

    const again = await restore(pid, checkpoint, { replication: "record" });
    expect(again).toEqual({ output: expect.stringMatching(readingsFormat), status: 0, divergence: null, log: expect.any(Uint8Array) });
    expect(again.output).not.toBe(recorded);
    await new Promise((resolve) => setTimeout(resolve, 1100));

    expect(await restore(pid, checkpoint, { replicationLog: again.log as Uint8Array }))
      .toEqual({ output: again.output, status: 0, divergence: null, log: notRecording });
  }, 120_000);

  it("refuses to drain the log of a machine that does not record, and to restore with bytes that are not a log", async () => {
    const source = new NodeKernelHost({ maxWorkers: 8, directSyscalls });
    await source.init();
    let checkpoint: MachineCheckpoint;
    try {
      await expect(source.drainReplicationLog()).rejects.toThrow("the machine does not record a replication log");
      await source.freeze(20_000);
      checkpoint = await source.checkpoint();
    } finally {
      await source.destroy();
    }
    const target = new NodeKernelHost({
      maxWorkers: 8, directSyscalls,
      restore: { checkpoint, timeoutMs: 20_000, replicationLog: new Uint8Array([3]) },
    });
    try {
      await expect(target.init()).rejects.toThrow("the replication log of the restore is not a log this kernel reads");
    } finally {
      await target.destroy();
    }
  }, 60_000);
});
