import { describe, expect, it, vi } from "vitest";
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
      enumProcs: () => [{ pid: 1 }],
      whenListening: async () => { throw new Error("no such port", { cause: new Error("really") }); },
      getForkCount: () => { throw new TypeError("at once"); },
    });
    expect(serve({ type: "enum_procs", requestId: 1 } as never)).toBe(true);
    expect(serve({ type: "when_listening", requestId: 2, port: 9 } as never)).toBe(true);
    expect(serve({ type: "get_fork_count", requestId: 3, pid: 9 } as never)).toBe(true);
    await vi.waitFor(() => expect(post).toHaveBeenCalledTimes(3));
    const answers = Object.fromEntries(post.mock.calls.map(([answer]) => [answer.requestId, answer]));
    expect(answers[1]).toEqual({ type: "response", requestId: 1, result: [{ pid: 1 }] });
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
