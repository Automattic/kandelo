import { readFileSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import { describe, expect, it } from "vitest";
import { startLinuxService } from "../src/linux/broker";
import { ALPINE, UNKERNEL_VERSION, UNKERNEL_WASM_BYTES, type LinuxEngine, type LinuxInstance } from "../src/linux/engine";
import { AgentAttr, AgentOpen, AgentOp } from "../src/linux/file-agent";
import { LinuxInstances } from "../src/linux/instances";
import * as protocol from "../src/linux/protocol";
import type { HostTcpConnection } from "../src/networking/host-tcp-service";

const { Frame, Option, Stdio, encodeFrame, encodeText, decodeText, ProtocolReader } = protocol;
const HELLO = encodeText("linux-run/5\n");

function openPayload(command: string) {
  const argv = encodeText(command);
  const bytes = new Uint8Array(14 + argv.length);
  bytes.set([Stdio.PIPE, Stdio.PIPE, Stdio.PIPE, Option.ARG], 8);
  new DataView(bytes.buffer).setUint16(12, argv.length, true);
  bytes.set(argv, 14);
  return bytes;
}

class FakeLinuxEngine implements LinuxEngine {
  boots = 0;
  stops = 0;
  users: number[] = [];
  async boot(): Promise<LinuxInstance> {
    this.boots++;
    const exited = Promise.withResolvers<void>();
    return {
      exited: exited.promise,
      stop: async () => { this.stops++; exited.resolve(); },
      mount: async () => {},
      prepareHome: async () => {},
      spawn: async (request, uid) => {
        this.users.push(uid);
        const output = new TransformStream<Uint8Array, Uint8Array>();
        const writer = output.writable.getWriter();
        const ended = Promise.withResolvers<{ type: "exit"; code: number }>();
        return {
          stdout: output.readable,
          ended: ended.promise,
          write: (bytes) => writer.write(bytes),
          eof: async () => {
            await writer.write(encodeText(request.argv[0]));
            await writer.close();
            ended.resolve({ type: "exit", code: 7 });
          },
          resize: () => {},
          kill: () => {},
          close: async () => { await writer.abort().catch(() => {}); },
        };
      },
    };
  }
}

async function harness() {
  const engine = new FakeLinuxEngine();
  let accept!: (connection: HostTcpConnection) => void;
  const closed = Promise.withResolvers<string>();
  const service = await startLinuxService({}, engine, async (address, port, listener) => {
    accept = listener;
    return { address, port, closed: closed.promise, close: () => closed.resolve("closed") };
  });

  async function connect(uid: number, hello = HELLO) {
    const input = new TransformStream<Uint8Array, Uint8Array>();
    const output = new TransformStream<Uint8Array, Uint8Array>();
    const writer = input.writable.getWriter();
    accept({
      remote: { address: "192.0.2.2", port: 123 },
      peer: { pid: 123, uid, gid: 1000 },
      readable: input.readable,
      writable: output.writable,
      abort: () => { void writer.abort().catch(() => {}); },
    });
    // Send the hello in fragments to exercise byte stream framing.
    await writer.write(hello.subarray(0, 4));
    await writer.write(hello.subarray(4));
    return { writer, output: output.readable };
  }

  async function request(uid: number, type: number, payload = encodeText("")) {
    const { writer, output } = await connect(uid);
    const reader = new ProtocolReader(output.getReader());
    expect(await reader.hello()).toBe(true);
    await writer.write(encodeFrame(type, payload));
    return { writer, reader };
  }

  /** Stands for the `linux-run --agent` process, which stays connected. */
  async function registerAgent(uid: number, home: string) {
    const { reader } = await request(uid, Frame.AGENT_REGISTER, encodeText("alpine\n" + home));
    expect((await reader.frame())!.type).toBe(Frame.AGENT_REGISTER);
  }

  async function exchange(uid: number, type: number, payload?: Uint8Array) {
    const { writer, reader } = await request(uid, type, payload);
    const result = [];
    for (let frame = await reader.frame(); frame; frame = await reader.frame()) {
      result.push(frame);
      if (frame.type === Frame.OPENED) await writer.write(encodeFrame(Frame.EOF));
    }
    return result;
  }
  return { connect, engine, exchange, registerAgent, service };
}

describe("linux-run protocol", () => {
  it("reports the pinned kernel's download size at consent time", () => {
    const require = createRequire(import.meta.url);
    const pkg = JSON.parse(readFileSync(require.resolve("unkernel/package.json"), "utf8"));
    expect(pkg.version).toBe(UNKERNEL_VERSION);
    expect(statSync(require.resolve("unkernel/unkernel.wasm")).size).toBe(UNKERNEL_WASM_BYTES);
  });

  it("matches the version, frame types and limits compiled into the guest", () => {
    const header = readFileSync(new URL("../../packages/registry/linux-run/linux-run-protocol.h", import.meta.url), "utf8");
    const constants = {
      VERSION: protocol.VERSION, HEADER_BYTES: protocol.HEADER_BYTES,
      MAX_FRAME_BYTES: protocol.MAX_FRAME_BYTES, MAX_FIELD_BYTES: protocol.MAX_FIELD_BYTES,
      MAX_DATA_BYTES: protocol.MAX_DATA_BYTES, MAX_OPTIONS: protocol.MAX_OPTIONS,
      ...Frame,
      ...Object.fromEntries(Object.entries(Option).map(([key, value]) => ["OPT_" + key, value])),
      ...Object.fromEntries(Object.entries(Stdio).map(([key, value]) => ["STDIO_" + key, value])),
    };
    const c = Object.fromEntries(
      Array.from(header.matchAll(/^#define LR_(\w+) (\d+)$/gm), ([, key, value]) => [key, Number(value)]),
    );
    expect(c).toEqual(constants);
  });

  it("matches the C file-agent operations and flags", () => {
    const header = readFileSync(new URL("../../packages/registry/linux-run/linux-run-agent.h", import.meta.url), "utf8");
    const constants = {
      ...AgentOp,
      ...Object.fromEntries(Object.entries(AgentOpen).map(([key, value]) => ["OPEN_" + key, value])),
      ...Object.fromEntries(Object.entries(AgentAttr).map(([key, value]) => ["ATTR_" + key, value])),
    };
    const c = Object.fromEntries(
      Array.from(header.matchAll(/^#define LRA_(\w+) (\d+)$/gm), ([, key, value]) => [key, Number(value)]),
    );
    expect(c).toEqual(constants);
  });

  it("accepts OPEN frames beyond 16-bit size while limiting each field", async () => {
    const bytes = new Uint8Array(11 + 2 * (3 + 36000));
    const data = new DataView(bytes.buffer);
    for (const offset of [11, 36014]) {
      bytes[offset] = Option.ARG;
      data.setUint16(offset + 1, 36000, true);
      bytes.fill(65, offset + 3, offset + 36003);
    }
    const wire = encodeFrame(Frame.OPEN, bytes);
    const stream = new ReadableStream<Uint8Array>({ start: (controller) => {
      controller.enqueue(wire.subarray(0, 5));
      controller.enqueue(wire.subarray(5));
      controller.close();
    } });
    const reader = new ProtocolReader(stream.getReader());
    const frame = await reader.frame();
    expect(protocol.decodeOpen(frame!.payload).argv.map((arg) => arg.length)).toEqual([36000, 36000]);
    expect(() => protocol.decodeOpen(frame!.payload.subarray(0, -1))).toThrow("incomplete OPEN option");
  });
});

describe("linux-run broker", () => {
  it("refuses a client that speaks only an older protocol", async () => {
    const { connect, service } = await harness();
    try {
      const { output } = await connect(1000, encodeText("linux-run/4\n"));
      const response = new Uint8Array(await new Response(output).arrayBuffer());
      expect(decodeText(response.subarray(0, 6))).toBe("error\n");
      expect(response[6]).toBe(Frame.ERROR);
    } finally { await service.close(); }
  });

  it("answers status and rejects forbidden UIDs and unknown distros before boot", async () => {
    const { engine, exchange, service } = await harness();
    try {
      const [status] = await exchange(1000, Frame.STATUS);
      expect(decodeText(status.payload)).toContain(String(ALPINE.size));
      for (const uid of [999, 65534, 0xffffffff]) {
        const [failure] = await exchange(uid, Frame.OPEN, openPayload("true"));
        expect(failure.type).toBe(Frame.ERROR);
        expect(new DataView(failure.payload.buffer).getUint32(0, true)).toBe(13);
      }
      const [unknown] = await exchange(1000, Frame.STATUS, encodeText("invalid"));
      expect(unknown.type).toBe(Frame.ERROR);
      expect(engine.boots).toBe(0);
      expect(service.memoryUsage()).toEqual({ instances: 0, configuredBytes: 0 });
    } finally { await service.close(); }
  });

  it("reuses a user's instance, isolates UIDs, enforces the cap, and stops the remaining instance on close", async () => {
    const { engine, exchange, registerAgent, service } = await harness();
    try {
      await registerAgent(1000, "/home/maker");
      await registerAgent(0, "/root");
      await registerAgent(1001, "/home/other");
      const [first, second] = await Promise.all([
        exchange(1000, Frame.OPEN, openPayload("one")),
        exchange(1000, Frame.OPEN, openPayload("two")),
      ]);
      expect(first.map(({ type }) => type)).toEqual([Frame.OPENED, Frame.DATA, Frame.EXIT]);
      expect(decodeText(first[1].payload)).toBe("one");
      expect(second[2].payload).toEqual(Uint8Array.of(0, 7));
      expect(engine.boots).toBe(1);
      expect(service.memoryUsage()).toEqual({ instances: 1, configuredBytes: 512 * 1024 * 1024 });

      expect((await exchange(0, Frame.OPEN, openPayload("root")))[0].type).toBe(Frame.OPENED);
      const [overCap] = await exchange(1001, Frame.OPEN, openPayload("third"));
      expect(decodeText(overCap.payload.subarray(4))).toContain("--shutdown");
      expect(engine.users).toEqual([1000, 1000, 0]);
      expect(decodeText((await exchange(1001, Frame.STATUS))[0].payload)).not.toContain("running");
      expect((await exchange(1000, Frame.SHUTDOWN))[0].type).toBe(Frame.SHUTDOWN);
      expect(engine.stops).toBe(1);
    } finally { await service.close(); }
    expect(engine.stops).toBe(2);
    expect(service.memoryUsage()).toEqual({ instances: 0, configuredBytes: 0 });
  });
});

it("cancels boot when a computer closes, including a VM that finishes booting late", async () => {
  const entered = Promise.withResolvers<AbortSignal>();
  const launched = Promise.withResolvers<LinuxInstance>();
  const exited = Promise.withResolvers<void>();
  let stopped = 0;
  const engine: LinuxEngine = {
    boot: async (_distro, signal) => {
      entered.resolve(signal);
      return launched.promise;
    },
  };
  const instances = new LinuxInstances({}, engine);
  const openDisk = async () => { throw new Error("unexpected disk"); };
  const boot = instances.open(1000, ALPINE, () => {}, undefined, openDisk);
  const signal = await entered.promise;
  const closed = instances.close();
  expect(signal.aborted).toBe(true);
  expect(() => instances.open(1000, ALPINE, () => {}, undefined, openDisk)).toThrow("shutting down");
  launched.resolve({
    exited: exited.promise,
    spawn: async () => { throw new Error("unexpected spawn"); },
    mount: async () => {},
    prepareHome: async () => {},
    stop: async () => { stopped++; exited.resolve(); },
  });
  await Promise.all([boot, closed]);
  expect(stopped).toBe(1);
  expect(instances.status(1000)).toEqual([]);
});
