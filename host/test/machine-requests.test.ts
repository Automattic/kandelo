import { describe, expect, it, vi } from "vitest";
import { readProcesses, readSyscallCounts, readSyscallTrace } from "../src/process-answers";
import { machineRequests } from "../src/machine-requests";

/** A kernel Worker without a kernel, which answers with what `kernel` has. */
function worker(kernel: Record<string, unknown>, ready = true) {
  const post = vi.fn();
  const serve = machineRequests({
    kernel: () => kernel, services: () => ({}), ready: () => ready, post, openTemporary: vi.fn(),
    runtime: { terminals: new Map([[100, 3]]), jobs: {}, snapshotGate: { beginMutation: () => () => {} } },
  } as unknown as Parameters<typeof machineRequests>[0]);
  return { post, serve };
}

describe("the requests that both hosts serve alike", () => {
  it("answers a question with what the kernel gives, or with why it failed", async () => {
    const { post, serve } = worker({
      kgpuStatus: () => ({ state: 1 }),
      whenListening: async () => { throw new Error("no such port", { cause: new Error("really") }); },
      sessionLinks: { snapshot: () => { throw new TypeError("at once"); } },
    });
    expect(serve({ type: "get_gpu_status", requestId: 1 } as never)).toBe(true);
    expect(serve({ type: "when_listening", requestId: 2, port: 9 } as never)).toBe(true);
    expect(serve({ type: "remote_network_snapshot", requestId: 3 } as never)).toBe(true);
    await vi.waitFor(() => expect(post).toHaveBeenCalledTimes(3));
    const answers = Object.fromEntries(post.mock.calls.map(([answer]) => [answer.requestId, answer]));
    expect(answers[1]).toEqual({ type: "response", requestId: 1, result: { state: 1 } });
    expect(answers[2].error).toBe("no such port; caused by: really");
    expect(answers[3].error).toBe("TypeError: at once");
  });

  it("hands over large answers and copies small ones", async () => {
    for (const [size, transferred] of [[100, 0], [100_000, 1]] as const) {
      const image = new Uint8Array(size);
      const { post, serve } = worker({ netGatewayModule: () => image });
      serve({ type: "net_gateway_module", requestId: 1 } as never);
      await vi.waitFor(() => expect(post).toHaveBeenCalled());
      expect(post.mock.calls[0]![1]).toHaveLength(transferred);
    }
  });

  it("refuses questions before the start and closes the port that came with one", async () => {
    const { post, serve } = worker({}, false);
    const close = vi.fn();
    serve({ type: "remote_network_join", requestId: 1, peer: { port: { close } } } as never);
    await vi.waitFor(() => expect(post).toHaveBeenCalled());
    expect(post.mock.calls[0]![0].error).toBe("the kernel is not initialized");
    expect(close).toHaveBeenCalledOnce();
  });

  it("sends typed text to the terminal of a process that has one", () => {
    const ptyMasterWrite = vi.fn();
    const { serve } = worker({ ptyMasterWrite });
    const data = new Uint8Array([1]);
    expect(serve({ type: "pty_write", pid: 100, data } as never)).toBe(true);
    expect(serve({ type: "pty_write", pid: 101, data } as never)).toBe(true);
    expect(ptyMasterWrite.mock.calls).toEqual([[3, data]]);
  });

  it("leaves what it does not know to the host", () => {
    const { serve } = worker({});
    for (const type of ["init", "destroy", "set_bridge_port", "toString", "constructor"]) expect(serve({ type })).toBe(false);
  });
});

describe("answers about processes", () => {
  const words = (...values: number[]) => values.flatMap((value) => [...new Uint8Array(new Uint32Array([value]).buffer)]);
  const longs = (...values: bigint[]) => values.flatMap((value) => [...new Uint8Array(new BigInt64Array([value]).buffer)]);
  const text = (value: string) => [...words(value.length), ...new TextEncoder().encode(value)];

  it("have one record behind the other", () => {
    const shell = [...words(100, 1, 1000, 20, 82), ...longs(8192n, 65536n), ...text("sh"), ...text("/bin/sh\0-c\0x y\0")];
    const init = [...words(1, 0, 0, 0, 84), ...longs(0n, 0n), ...text("[kernel]"), ...text("")];
    expect(readProcesses([new Uint8Array(shell), new Uint8Array(init)])).toEqual([
      { pid: 100, ppid: 1, uid: 1000, gid: 20, state: "R", vsizeBytes: 8192, memoryBytes: 65536, comm: "sh", cmdline: "/bin/sh -c x y" },
      { pid: 1, ppid: 0, uid: 0, gid: 0, state: "T", vsizeBytes: 0, comm: "[kernel]", cmdline: "[[kernel]]" },
    ]);
    const call = [...longs(1_500_000n), ...words(7, 24), ...longs(-2n, 1n << 60n, 0n, 0n, 0n, 0n), ...text("close(3)")];
    expect(readSyscallTrace([new Uint8Array(call)])).toEqual([
      { t: 1.5, pid: 7, nr: 24, args: [-2, 1n << 60n, 0, 0, 0, 0], decoded: "close(3)" },
    ]);
    expect(readSyscallCounts([new Uint8Array(words(24, 5, 1, 25, 0, 2))])).toEqual([
      { nr: 24, direct: 5, fallback: 1 }, { nr: 25, direct: 0, fallback: 2 },
    ]);
    for (const [read, bytes] of [[readProcesses, shell], [readSyscallTrace, call]] as const) {
      expect(() => read([new Uint8Array(bytes.slice(0, -1))])).toThrow("too short");
    }
  });
});
