import { readFileSync } from "node:fs";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { NodeKernelHost } from "../src/node-kernel-host";
import type { MachineCheckpoint } from "../src/migration/checkpoint";
import { differingRegions, machineDigest } from "../src/migration/digest";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// A recording machine (crates/runtime-core/src/replication.rs) copied out
// of one host and run again in another with its replication log, through
// the normal SDK, libc glue, Node host and shipped kernel.
let readings: ReturnType<typeof compileSdkFixture>;
let order: ReturnType<typeof compileSdkFixture>;
let timers: ReturnType<typeof compileSdkFixture>;
let network: ReturnType<typeof compileSdkFixture>;
let follow: ReturnType<typeof compileSdkFixture>;

beforeAll(() => {
  readings = compileSdkFixture(new URL("./fixtures/machine-replication-readings.c", import.meta.url), [], { forkInstrument: true });
  order = compileSdkFixture(new URL("./fixtures/machine-replication-order.c", import.meta.url), [], { forkInstrument: true });
  timers = compileSdkFixture(new URL("./fixtures/machine-replication-timers.c", import.meta.url), [], { forkInstrument: true });
  network = compileSdkFixture(new URL("./fixtures/machine-replication-network.c", import.meta.url), [], { forkInstrument: true });
  follow = compileSdkFixture(new URL("./fixtures/machine-replication-follow.c", import.meta.url), [], { forkInstrument: true });
}, 600_000);

afterAll(() => {
  readings?.cleanup();
  order?.cleanup();
  timers?.cleanup();
  network?.cleanup();
  follow?.cleanup();
});

const line = new TextEncoder().encode("foo\n");
const readingsFormat = /^\d+\n\d+\n[0-9a-f]{16}\n[0-9a-f]{16}\n$/;
const notRecording = expect.stringContaining("the machine does not record a replication log");

describe.each([
  ["with the in-thread kernel", true],
  ["on the channel alone", false],
])("a machine replication %s", (_label, directSyscalls) => {
  /**
   * Run `program` in a recording machine: its pid, a checkpoint of the
   * machine frozen after "ready", what it printed after and the log of that
   * time. `drive` is what the host does to the machine in that time: it
   * calls `go` to give the program its input.
   */
  async function record(program = readings, drive = async (_source: NodeKernelHost, go: () => void) => go()) {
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
      const bytes = readFileSync(program.programPath);
      void source.spawn(
        bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), [program.programPath],
        { onStarted: (started) => { pid = started; } },
      ).catch(() => {});
      while (!first.includes("ready")) await new Promise((resolve) => setTimeout(resolve, 5));
      await source.freeze(20_000);
      await source.drainReplicationLog();
      checkpoint = await source.checkpoint();
      await source.thaw();
      await drive(source, () => source.appendStdinData(pid, line));
      expect(await exit).toBe(0);
      log = await source.drainReplicationLog();
      expect(await source.replicationDivergence()).toBeNull();
    } finally {
      await source.destroy();
    }
    const recorded = first.slice("ready\n".length);
    await new Promise((resolve) => setTimeout(resolve, 1100));
    return { pid, checkpoint, log, recorded };
  }

  /**
   * Run the copy to its exit; returns its output, exit status, divergence
   * and its own log, or why it has none. With `abandon`, the copy stops
   * following the order of its log before its program reads its input. With
   * `freeze`, the copy is frozen and thawed before that. With `ask`, its
   * owner asks for its processes before that, and the answer is `asked`.
   */
  async function restore(
    pid: number, checkpoint: MachineCheckpoint,
    options: { replicationLog?: Uint8Array; replication?: "record"; abandon?: true; freeze?: true; ask?: true },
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
      if (options.freeze) {
        await target.freeze(20_000);
        await target.thaw();
      }
      const asked = options.ask ? await target.enumProcs().then(() => "answered", (error: Error) => error.message) : undefined;
      if (options.abandon) await target.abandonReplicationOrder();
      // A copy that follows a log gets the input of the recording machine.
      if (!options.replicationLog?.byteLength || options.abandon) target.appendStdinData(pid, line);
      const status = await exit;
      const divergence = await target.replicationDivergence();
      const log = await target.drainReplicationLog().catch((error: Error) => error.message);
      return { output, status, divergence, log, ...(asked === undefined ? {} : { asked }) };
    } finally {
      await target.destroy();
    }
  }

  it("gives the tasks of a copy the clock readings and random bytes the machine recorded", async () => {
    const { pid, checkpoint, log, recorded } = await record();
    expect(recorded).toMatch(readingsFormat);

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

  it("serves the tasks of a copy in the order the machine recorded", async () => {
    const { pid, checkpoint, log, recorded } = await record(order);
    expect(recorded).toMatch(/^(?=.*ab)(?=.*ba)[ab]{4000}\n$/);

    for (let run = 0; run < 3; run++) {
      expect(await restore(pid, checkpoint, { replicationLog: log }))
        .toEqual({ output: recorded, status: 0, divergence: null, log: notRecording });
    }
  }, 120_000);

  it("ends the waits of a copy in the order in which the timers of the machine ended them", async () => {
    const { pid, checkpoint, log, recorded } = await record(timers);
    expect(recorded).toMatch(/^(?=.*a)(?=.*b)(?=.*c)(?=.*d)[abcd]{160}\n$/);

    for (let run = 0; run < 3; run++) {
      expect(await restore(pid, checkpoint, { replicationLog: log }))
        .toEqual({ output: recorded, status: 0, divergence: null, log: notRecording });
    }
  }, 120_000);

  it("gives a copy the bytes and the requests that the network of the machine gave", async () => {
    const [answer, ...paths] = Array.from({ length: 5 }, () => Math.random().toString(36).slice(2));
    const encoder = new TextEncoder();
    const read = async (readable: ReadableStream<Uint8Array>) => {
      let text = "";
      for await (const piece of readable as unknown as AsyncIterable<Uint8Array>) text += new TextDecoder().decode(piece);
      return text;
    };
    const send = async (writable: WritableStream<Uint8Array>, text: string) => {
      const writer = writable.getWriter();
      await writer.write(encoder.encode(text));
      await writer.close();
    };
    const { pid, checkpoint, log, recorded } = await record(network, async (source, go) => {
      let asked: Promise<string> | undefined;
      const service = await source.serveHostTcp("192.0.2.1", 7031, (connection) => {
        asked = read(connection.readable).then(async (text) => { await send(connection.writable, answer!); return text; });
      });
      const listening = source.whenListening(7032);
      go();
      await listening;
      expect(await asked).toBe("foo");
      for (const [turn, path] of paths.entries()) {
        if (turn % 2 === 1) {
          const response = await source.fetchInKernel(7032, { method: "GET", url: `/${path}`, headers: {} });
          expect(new TextDecoder().decode(response.body)).toBe(`/${path}`);
          continue;
        }
        const connection = await source.connectToGuest(7032);
        await send(connection.writable, `GET /${path} HTTP/1.1\r\n\r\n`);
        expect(await read(connection.readable)).toContain(`\r\n\r\n/${path}`);
      }
      service.close();
      await service.closed;
    });
    expect(recorded).toBe(`${answer}\n${paths.map((path) => `/${path}\n`).join("")}`);

    for (let run = 0; run < 2; run++) {
      expect(await restore(pid, checkpoint, { replicationLog: log }))
        .toEqual({ output: recorded, status: 0, divergence: null, log: notRecording });
    }
  }, 120_000);

  /** What a machine printed, and a promise of the moment it has printed `count` lines. */
  function printed() {
    let text = "";
    let told = () => {};
    return {
      text: () => text,
      add(data: Uint8Array) {
        text += new TextDecoder().decode(data);
        told();
      },
      async lines(count: number) {
        while (text.split("\n").length <= count) await new Promise<void>((resolve) => { told = resolve; });
      },
    };
  }

  it("lets a second host follow the machine while it runs", async () => {
    const [first, second] = [printed(), printed()];
    let exited!: (status: number) => void;
    const exit = new Promise<number>((resolve) => { exited = resolve; });
    let ended!: (status: number) => void;
    const end = new Promise<number>((resolve) => { ended = resolve; });
    let pid!: number;
    const source = new NodeKernelHost({
      maxWorkers: 8, directSyscalls, replication: "record",
      onStdout: (_pid, data) => first.add(data),
      onProcessEvent: (event) => { if (event.kind === "exit" && event.pid === pid) exited(event.exitStatus!); },
    });
    await source.init();
    let target: NodeKernelHost | undefined;
    try {
      const bytes = readFileSync(follow.programPath);
      void source.spawn(
        bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), [follow.programPath],
        { onStarted: (started) => { pid = started; } },
      ).catch(() => {});
      await first.lines(1);
      await source.freeze(20_000);
      await source.drainReplicationLog();
      const checkpoint = await source.checkpoint();
      const kept: Uint8Array<ArrayBuffer>[] = [];
      let give = (log: Uint8Array<ArrayBuffer>) => { kept.push(log); };
      let failure: Error | undefined;
      await source.streamReplicationLog((log) => give(log), (error) => { failure = error; });
      await source.thaw();

      target = new NodeKernelHost({
        maxWorkers: 8, directSyscalls,
        restore: { checkpoint, timeoutMs: 20_000, replicationFollows: true },
        onStdout: (_pid, data) => second.add(data),
        onProcessEvent: (event) => { if (event.kind === "exit" && event.pid === pid) ended(event.exitStatus!); },
      });
      const copy = target;
      await copy.init();
      await copy.thaw();
      // The copy follows a log that names nothing yet.
      await expect(copy.enumProcs()).rejects.toThrow("process list failed (errno 16)");

      let fed = Promise.resolve();
      give = (log) => { fed = fed.then(() => copy.feedReplicationLog(log)); };
      kept.forEach(give);
      for (let round = 1; round <= 4; round++) {
        source.appendStdinData(pid, line);
        await first.lines(round + 1);
        await second.lines(round);
        expect(second.text()).toBe(first.text().slice("ready\n".length));
      }
      expect(await exit).toBe(0);
      expect(await end).toBe(0);
      await fed;
      expect(second.text()).toMatch(/^(\d+\.\d{9} [0-9a-f]{16} \d+\.\d{9}\n){4}$/);
      expect(failure).toBeUndefined();
      expect(await copy.replicationDivergence()).toBeNull();

      await source.streamReplicationLog();
      await copy.abandonReplicationOrder();
      await expect(copy.enumProcs()).resolves.toBeDefined();
      await expect(copy.feedReplicationLog(new Uint8Array([0]))).rejects.toThrow("the bytes are not a replication log");
    } finally {
      await target?.destroy();
      await source.destroy();
    }
  }, 120_000);

  it("lets the copy take the place of the machine at the seal of its log", async () => {
    const [first, second] = [printed(), printed()];
    let ended!: (status: number) => void;
    const end = new Promise<number>((resolve) => { ended = resolve; });
    let pid!: number;
    const source = new NodeKernelHost({
      maxWorkers: 8, directSyscalls, replication: "record",
      onStdout: (_pid, data) => first.add(data),
    });
    await source.init();
    let target: NodeKernelHost | undefined;
    try {
      const bytes = readFileSync(follow.programPath);
      void source.spawn(
        bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), [follow.programPath],
        { onStarted: (started) => { pid = started; } },
      ).catch(() => {});
      await first.lines(1);
      await expect(source.sealReplicationLog()).rejects.toThrow("the machine is not frozen");
      await source.freeze(20_000);
      await source.drainReplicationLog();
      const checkpoint = await source.checkpoint();
      const kept: Uint8Array[] = [];
      let give = (log: Uint8Array) => { kept.push(log); };
      await source.streamReplicationLog((log) => give(log));
      await source.thaw();

      target = new NodeKernelHost({
        maxWorkers: 8, directSyscalls,
        restore: { checkpoint, timeoutMs: 20_000, replicationFollows: true },
        onStdout: (_pid, data) => second.add(data),
        onProcessEvent: (event) => { if (event.kind === "exit" && event.pid === pid) ended(event.exitStatus!); },
      });
      const copy = target;
      await copy.init();
      await copy.thaw();
      let fed = Promise.resolve();
      give = (log) => { fed = fed.then(() => copy.feedReplicationLog(log)); };
      kept.forEach(give);
      for (let round = 1; round <= 2; round++) {
        source.appendStdinData(pid, line);
        await first.lines(round + 1);
        await second.lines(round);
        // The copy freezes and thaws where the machine does.
        await source.freeze(20_000);
        await source.thaw();
      }
      await expect(copy.takeOverReplication(50))
        .rejects.toThrow("the copy did not reach the seal of its replication log in time");

      // The machine stops and ends its log. The copy reaches that state.
      await source.freeze(20_000);
      give(await source.sealReplicationLog());
      await expect(source.sealReplicationLog()).rejects.toThrow("its log has ended");
      const sealed = await machineDigest(await source.checkpoint());
      await fed;
      await copy.takeOverReplication(20_000, { record: directSyscalls });
      expect(await copy.replicationDivergence()).toBeNull();
      expect(differingRegions(sealed, await machineDigest(await copy.checkpoint()))).toEqual([]);
      expect(sealed.map(({ region }) => region)).toEqual([`process:${pid}`]);
      await expect(copy.takeOverReplication(20_000)).rejects.toThrow("the machine does not replay a replication log");

      // The copy is the machine: its program reads the input and the clock
      // of this host.
      await copy.thaw();
      for (let round = 3; round <= 4; round++) {
        copy.appendStdinData(pid, line);
        await second.lines(round);
      }
      expect(await end).toBe(0);
      expect(second.text()).toMatch(/^(\d+\.\d{9} [0-9a-f]{16} \d+\.\d{9}\n){4}$/);
      const lines = second.text().trimEnd().split("\n");
      expect(lines.slice(0, 2).join("\n")).toBe(first.text().slice("ready\n".length).trimEnd());
      const monotonic = lines.map((printed) => Number(printed.split(" ")[2]));
      expect(monotonic[2]).toBeGreaterThan(monotonic[1]!);
      expect(monotonic[3]).toBeGreaterThan(monotonic[2]!);
      const own = copy.drainReplicationLog();
      if (directSyscalls) expect((await own).byteLength).toBeGreaterThan(0);
      else await expect(own).rejects.toThrow("the machine does not record a replication log");
    } finally {
      await target?.destroy();
      await source.destroy();
    }
  }, 120_000);

  /** The log entry of a dispatch of the main thread of `pid`. */
  function dispatchOf(pid: number): Uint8Array {
    const entry = new Uint8Array(9);
    const view = new DataView(entry.buffer);
    view.setUint8(0, 3);
    view.setUint32(1, pid, true);
    view.setUint32(5, pid, true);
    return entry;
  }

  it("stops following an order that its embedder abandons, and names the task that did not come", async () => {
    const { pid, checkpoint } = await record(order);

    expect(await restore(pid, checkpoint, { replicationLog: dispatchOf(999), abandon: true })).toEqual({
      output: expect.stringMatching(/^[ab]{4000}\n$/), status: 0, divergence: { pid: 999, tid: 999 }, log: notRecording,
    });
  }, 120_000);

  it("freezes a copy whose calls wait for the turn of a task that does not come", async () => {
    const { pid, checkpoint } = await record(order);

    expect(await restore(pid, checkpoint, { replicationLog: dispatchOf(999), freeze: true, abandon: true })).toEqual({
      output: expect.stringMatching(/^[ab]{4000}\n$/), status: 0, divergence: { pid: 999, tid: 999 }, log: notRecording,
    });
  }, 120_000);

  it("refuses a request of the owner of a copy that follows a log", async () => {
    const { pid, checkpoint } = await record(order);

    expect(await restore(pid, checkpoint, { replicationLog: dispatchOf(999), ask: true, abandon: true })).toEqual({
      output: expect.stringMatching(/^[ab]{4000}\n$/), status: 0, divergence: { pid: 999, tid: 999 }, log: notRecording,
      asked: "process list failed (errno 16)",
    });
  }, 120_000);

  it("stops following an order whose next task ended with its process, and names that task", async () => {
    const { pid, checkpoint, log, recorded } = await record(order);
    const oneMoreDispatch = new Uint8Array([...log, ...dispatchOf(pid)]);

    expect(await restore(pid, checkpoint, { replicationLog: oneMoreDispatch }))
      .toEqual({ output: recorded, status: 0, divergence: { pid, tid: pid }, log: notRecording });
  }, 120_000);

  it("refuses to drain the log of a machine that does not record, and to restore with bytes that are not a log", async () => {
    const source = new NodeKernelHost({ maxWorkers: 8, directSyscalls });
    await source.init();
    let checkpoint: MachineCheckpoint;
    try {
      await expect(source.drainReplicationLog()).rejects.toThrow("the machine does not record a replication log");
      await expect(source.streamReplicationLog(() => {})).rejects.toThrow("the machine does not record a replication log");
      await expect(source.feedReplicationLog(new Uint8Array([0]))).rejects.toThrow("the machine does not replay");
      await source.freeze(20_000);
      checkpoint = await source.checkpoint();
    } finally {
      await source.destroy();
    }
    const target = new NodeKernelHost({
      maxWorkers: 8, directSyscalls,
      restore: { checkpoint, timeoutMs: 20_000, replicationLog: new Uint8Array([0]) },
    });
    try {
      await expect(target.init()).rejects.toThrow("the replication log of the restore is not a log this kernel reads");
    } finally {
      await target.destroy();
    }
  }, 60_000);
});
