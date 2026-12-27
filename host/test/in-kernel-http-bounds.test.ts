import { EventEmitter } from "node:events";
import type { Socket } from "node:net";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createCentralizedKernelWorkerTestDouble } from "../src/kernel-worker";
import { createKernelEntryGatedInstance, KernelEntryGate } from "../src/kernel-entry-gate";
import { allocateKernelScratchRegion } from "../src/kernel-scratch";
import { createKernelScratchTestInstance } from "./support/kernel-scratch-instance";
import { SessionHttpClient } from "../src/networking/session-http";
import type { NetworkIO } from "../src/types";
import { DEVICE_NOTICE_WIRE, ERRNO, WAKEUP_EVENT_FIELDS, WAKEUP_EVENT_RESERVED_INDICES, WAKEUP_EVENT_TYPES } from "../src/generated/abi";

import {
  BoundedHttpResponseChunks,
  parseRawHttpResponse,
} from "../src/networking/in-kernel-http";

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

function tcpPumpHarness() {
  const memory = new WebAssembly.Memory({ initial: 2, maximum: 2 });
  const operations = {
    write: (_bytes: Uint8Array): number => 0,
    read: (_pipeIndex: number): Uint8Array | null => null,
  };
  const worker = createCentralizedKernelWorkerTestDouble();
  const closeRead = vi.fn((_pid: number, _pipeIndex: number) => 0);
  const closeWrite = vi.fn((_pid: number, _pipeIndex: number) => 0);
  const reset = vi.fn((_recv: number, _send: number, _token: number) => 0);
  const reportReset = vi.fn((_recv: number, _send: number, _token: number, _drained: number) => 0);
  const exports = {
    kernel_pick_tcp_listener_target: (_port: number, _exclude: number, pointer: number) => {
      const view = new DataView(memory.buffer);
      view.setUint32(pointer, 1, true);
      view.setInt32(pointer + 4, 3, true);
      return 1;
    },
    kernel_inject_connection: () => 10,
    kernel_tcp_connection_id: () => 1,
    kernel_reset_tcp_connection: reset,
    kernel_report_tcp_peer_reset: reportReset,
    kernel_tcp_connection_owner_reset: () => 0,
    kernel_pipe_write: (_pid: number, _pipe: number, pointer: number, length: number) => operations.write(new Uint8Array(memory.buffer, pointer, length)),
    kernel_pipe_read: (_pid: number, _pipe: number, pointer: number, capacity: number) => {
      const bytes = operations.read(_pipe);
      if (!bytes) return 0;
      expect(bytes.length).toBeLessThanOrEqual(capacity);
      new Uint8Array(memory.buffer, pointer, bytes.length).set(bytes);
      return bytes.length;
    },
    kernel_pipe_is_write_open: () => 1,
    kernel_pipe_is_read_open: () => 1,
    kernel_pipe_has_readers: () => 1,
    kernel_pipe_close_read: closeRead,
    kernel_pipe_close_write: closeWrite,
  };
  const gate = new KernelEntryGate();
  const rawInstance = createKernelScratchTestInstance(4, memory, () => exports, () => 1024, 4, Object.keys(exports));
  const instance = createKernelEntryGatedInstance(rawInstance, gate);
  const scratch = allocateKernelScratchRegion(memory, instance.exports.kernel_alloc_scratch as (capacity: number) => number, 65536, 4, "HTTP pump test scratch", instance);
  worker.testAuthority.initializeKernelForTest({ instance, gate, mainScratch: scratch, tcpScratch: scratch });
  return { worker, operations, closeRead, closeWrite, reset, reportReset };
}

describe("incoming TCP duplex pump", () => {
  it("reports a send reset immediately and drains delivered bytes through receive backpressure", async () => {
    vi.useFakeTimers();
    const { worker, operations, reset, reportReset, closeRead, closeWrite } = tcpPumpHarness();
    const resetError = Object.assign(new Error("connection reset"), { errno: 104 });
    const unavailable = Object.assign(new Error("temporarily unavailable"), { errno: 11 });
    const peer = {
      send: vi.fn(() => { throw resetError; }),
      recv: vi.fn<() => Uint8Array>()
        .mockImplementationOnce(() => { throw unavailable; })
        .mockReturnValueOnce(Uint8Array.of(1, 2, 3))
        .mockImplementation(() => { throw resetError; }),
      shutdown: vi.fn(),
      close: vi.fn(),
      abort: vi.fn(),
    };
    let outbound: Uint8Array | null = Uint8Array.of(4);
    const delivered: number[] = [];
    let capacity = 0;
    operations.read = () => {
      const bytes = outbound;
      outbound = null;
      return bytes;
    };
    operations.write = bytes => {
      const length = Math.min(bytes.length, capacity);
      delivered.push(...bytes.subarray(0, length));
      return length;
    };

    const address = { addr: Uint8Array.of(10, 0, 0, 1), port: 8080 };
    expect(worker["handleIncomingVirtualTcpConnection"](1, 3, peer, address, address)).toBe(0);
    await vi.advanceTimersByTimeAsync(3);
    expect(peer.send).toHaveBeenCalledExactlyOnceWith(Uint8Array.of(4), 0);
    expect(reportReset.mock.calls).toEqual([[10, 11, 1, 0]]);
    expect(delivered).toEqual([]);
    expect(closeRead).not.toHaveBeenCalled();
    expect(closeWrite).not.toHaveBeenCalled();

    capacity = 2;
    await vi.runAllTimersAsync();
    expect(delivered).toEqual([1, 2, 3]);
    expect(reportReset.mock.calls).toEqual([[10, 11, 1, 0], [10, 11, 1, 1]]);
    expect(closeRead).toHaveBeenCalledExactlyOnceWith(0, 11);
    expect(closeWrite).toHaveBeenCalledExactlyOnceWith(0, 10);
    expect(peer.close).toHaveBeenCalledOnce();
    expect(peer.abort).not.toHaveBeenCalled();
    expect(reset).not.toHaveBeenCalled();
  });

  it("drains delivered Node socket bytes after an ECONNRESET event", async () => {
    vi.useFakeTimers();
    const { worker, operations, reportReset, closeRead, closeWrite } = tcpPumpHarness();
    const socket = Object.assign(new EventEmitter(), {
      remoteAddress: "127.0.0.1",
      remotePort: 36000,
      destroyed: false,
      write: vi.fn(),
      destroy() { this.destroyed = true; },
    });
    let capacity = 0;
    const delivered: number[] = [];
    operations.write = bytes => {
      const length = Math.min(bytes.length, capacity);
      delivered.push(...bytes.subarray(0, length));
      return length;
    };
    const connections = new Set<Socket>();
    worker["handleIncomingTcpConnection"](8080, socket as unknown as Socket, connections);
    socket.emit("data", Buffer.from([5, 6, 7]));
    socket.emit("error", Object.assign(new Error("connection reset"), { code: "ECONNRESET" }));

    await vi.advanceTimersByTimeAsync(3);
    expect(reportReset.mock.calls).toEqual([[10, 11, 1, 0]]);
    expect(delivered).toEqual([]);
    expect(closeRead).not.toHaveBeenCalled();
    expect(closeWrite).not.toHaveBeenCalled();

    capacity = 2;
    await vi.runAllTimersAsync();
    expect(delivered).toEqual([5, 6, 7]);
    expect(reportReset.mock.calls).toEqual([[10, 11, 1, 0], [10, 11, 1, 1]]);
    expect(closeRead).toHaveBeenCalledExactlyOnceWith(0, 11);
    expect(closeWrite).toHaveBeenCalledExactlyOnceWith(0, 10);
    expect(connections.size).toBe(0);
    expect(socket.write).not.toHaveBeenCalled();
  });
});

describe("the host's side of a request to a server in the machine", () => {
  /** A kernel with one request, whose server takes `room` bytes and sends `answer`. */
  function requestHarness() {
    const memory = new WebAssembly.Memory({ initial: 2, maximum: 2 });
    const kernel = {
      room: 0, taken: [] as number[], answer: new Uint8Array(0), ended: false, error: 0, noticed: false,
      close: vi.fn(() => 0),
    };
    const { record_size: size, offsets, kinds } = DEVICE_NOTICE_WIRE;
    const exports = {
      kernel_host_request_start: () => 1,
      kernel_host_request_write: (_id: number, pointer: number, length: number) => {
        const count = Math.min(kernel.room, length);
        kernel.taken.push(...new Uint8Array(memory.buffer, pointer, count));
        kernel.room -= count;
        return count;
      },
      kernel_host_request_read: (_id: number, pointer: number, capacity: number) => {
        if (kernel.error) return -kernel.error;
        const count = Math.min(kernel.answer.byteLength, capacity);
        if (count === 0) return kernel.ended ? 0 : -ERRNO.EAGAIN;
        new Uint8Array(memory.buffer, pointer, count).set(kernel.answer.subarray(0, count));
        kernel.answer = kernel.answer.subarray(count);
        return count;
      },
      kernel_host_request_close: kernel.close,
      kernel_drain_wakeup_events: (pointer: number) => {
        if (!kernel.noticed) return 0;
        const view = new DataView(memory.buffer, pointer);
        view.setUint32(WAKEUP_EVENT_FIELDS.idx.offset, WAKEUP_EVENT_RESERVED_INDICES.deviceNotice, true);
        view.setUint8(WAKEUP_EVENT_FIELDS.wakeType.offset, WAKEUP_EVENT_TYPES.readable);
        return 1;
      },
      kernel_take_device_notices: (pointer: number) => {
        kernel.noticed = false;
        const view = new DataView(memory.buffer, pointer, size);
        view.setUint32(offsets.kind, kinds.hostRequest, true);
        view.setUint32(offsets.id, 1, true);
        view.setInt32(offsets.status, 0, true);
        return 1;
      },
    };
    const worker = createCentralizedKernelWorkerTestDouble();
    const gate = new KernelEntryGate();
    const rawInstance = createKernelScratchTestInstance(4, memory, () => exports, () => 1024, 4, Object.keys(exports));
    const instance = createKernelEntryGatedInstance(rawInstance, gate);
    const scratch = allocateKernelScratchRegion(memory, instance.exports.kernel_alloc_scratch as (capacity: number) => number, 65536, 4, "HTTP request test scratch", instance);
    worker.testAuthority.initializeKernelForTest({ instance, gate, mainScratch: scratch, tcpScratch: scratch });
    const notice = async () => {
      kernel.noticed = true;
      worker.testAuthority.drainWakeupEventsForTest();
      await Promise.resolve();
    };
    const send = (options = {}) => worker.sendHttpRequest(80,
      { method: "POST", url: "/", headers: { A: "b" }, body: Uint8Array.of(1, 2, 3) }, options);
    return { worker, kernel, notice, send };
  }

  const described = (body: string) => new Uint8Array([
    201, 0, 0, 0, 4, 0, 0, 0, ...new TextEncoder().encode(`C\0d\0${body}`),
  ]);

  it("goes on when the kernel says so, and loses no bytes", async () => {
    const { kernel, notice, send } = requestHarness();
    kernel.room = 5;
    const response = send();
    kernel.answer = described("hel");
    kernel.room = 100;
    await notice();
    expect(new Uint8Array(kernel.taken)).toEqual(
      new Uint8Array([...new TextEncoder().encode("POST\0/\0A\0b\0"), 1, 2, 3]));
    expect(kernel.close).not.toHaveBeenCalled();
    kernel.answer = new TextEncoder().encode("lo");
    kernel.ended = true;
    await notice();
    expect(await response).toEqual({
      status: 201, headers: { C: "d" }, body: new TextEncoder().encode("hello"),
    });
    expect(kernel.close).toHaveBeenCalledExactlyOnceWith(1);
  });

  it("answers 504 when the time is over", async () => {
    vi.useFakeTimers();
    const { kernel, send } = requestHarness();
    const response = send({ timeoutMs: 10 });
    await vi.runAllTimersAsync();
    expect((await response).status).toBe(504);
    expect(kernel.close).toHaveBeenCalledExactlyOnceWith(1);
  });

  it("says why a request failed", async () => {
    for (const [error, text] of [
      [ERRNO.ECONNREFUSED, "No in-kernel listener for port 80"],
      [ERRNO.EPROTO, "no valid HTTP response"],
      [ERRNO.ECONNRESET, "errno 104"],
    ] as const) {
      const { kernel, send } = requestHarness();
      kernel.error = error;
      await expect(send()).rejects.toThrow(text);
      expect(kernel.close).toHaveBeenCalledExactlyOnceWith(1);
    }
  });

  it("fails with the kernel, whose request it leaves alone", async () => {
    const { worker, kernel, send } = requestHarness();
    const failure = new Error("unrelated kernel failure");
    const refused = expect(send()).rejects.toBe(failure);
    worker.failPersistenceWriter(failure);
    await refused;
    await expect(send()).rejects.toBe(failure);
    expect(kernel.close).not.toHaveBeenCalled();
  });
});

describe("in-kernel HTTP response bounds", () => {
  it("rejects a response before retaining bytes beyond the caller ceiling", () => {
    const chunks = new BoundedHttpResponseChunks(5);
    chunks.push(new Uint8Array([1, 2, 3]));
    expect(() => chunks.push(new Uint8Array([4, 5, 6]))).toThrow(
      /response exceeds its 5-byte bound/,
    );
    expect([...chunks.concat()]).toEqual([1, 2, 3]);
  });

  it("rejects unframed and malformed HTTP responses", () => {
    expect(() => parseRawHttpResponse(
      new TextEncoder().encode("expected body without HTTP framing"),
    )).toThrow(/header terminator/);
    expect(() => parseRawHttpResponse(
      new TextEncoder().encode("not-http 200 maybe\r\nContent-Length: 0\r\n\r\n"),
    )).toThrow(/status line/);
  });

  it("rejects incomplete content-length and chunked response framing", () => {
    expect(() => parseRawHttpResponse(new TextEncoder().encode(
      "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nabc",
    ))).toThrow(/Content-Length/);
    expect(() => parseRawHttpResponse(new TextEncoder().encode(
      "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n" +
        "5\r\nabc\r\n0\r\n\r\n",
    ))).toThrow(/chunk/i);
    expect(() => parseRawHttpResponse(new TextEncoder().encode(
      "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n" +
        "3\r\nabc\r\n",
    ))).toThrow(/chunk.*truncated/i);
  });

  it("accepts exactly framed content-length and chunked bodies", () => {
    const fixed = parseRawHttpResponse(new TextEncoder().encode(
      "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc",
    ));
    expect(new TextDecoder().decode(fixed.body)).toBe("abc");

    const chunked = parseRawHttpResponse(new TextEncoder().encode(
      "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n" +
        "3\r\nabc\r\n0\r\nX-Trace: ok\r\n\r\n",
    ));
    expect(new TextDecoder().decode(chunked.body)).toBe("abc");
  });

  it("accepts optional header whitespace and bodyless response metadata", () => {
    const head = parseRawHttpResponse(new TextEncoder().encode(
      "HTTP/1.1 200 OK\r\nContent-Length:9\r\nX-Shape:value\r\n\r\n",
    ), "HEAD");
    expect(head.headers["X-Shape"]).toBe("value");
    expect(head.body).toHaveLength(0);

    const notModified = parseRawHttpResponse(new TextEncoder().encode(
      "HTTP/1.1 304 Not Modified\r\nContent-Length: 9\r\n\r\n",
    ));
    expect(notModified.body).toHaveLength(0);

    expect(() => parseRawHttpResponse(new TextEncoder().encode(
      "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n",
    ))).toThrow(/Content-Length/);
    expect(() => parseRawHttpResponse(new TextEncoder().encode(
      "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc",
    ), "HEAD")).toThrow(/must not contain a body/);
  });
});

describe("session HTTP ownership and backpressure", () => {
  function network(response: string) {
    let position = 0;
    const writes: number[] = [], closed: number[] = [];
    let received = "";
    const io: NetworkIO = {
      connect: () => {}, connectStatus: () => 0,
      send: (_handle, bytes) => { writes.push(Math.min(3, bytes.length)); received += new TextDecoder().decode(bytes.subarray(0, 3)); return Math.min(3, bytes.length); },
      recv: () => { if (!received.includes("\r\n\r\n")) throw Object.assign(new Error("EAGAIN"), { errno: 11 });
        if (position++) return new Uint8Array(0); return new TextEncoder().encode(response); },
      close: handle => { closed.push(handle); }, getaddrinfo: () => new Uint8Array([10, 89, 0, 1]),
    };
    return { io, writes, closed };
  }
  it("closes the exact connection after short writes and a decoded response", async () => {
    const { io, writes, closed } = network("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
    const response = await new SessionHttpClient().fetch(io, new Uint8Array([10, 89, 0, 1]), 8080,
      { method: "GET", url: "/", headers: { Host: "host" }, body: null });
    expect(new TextDecoder().decode(response.body)).toBe("ok");
    expect(writes.length).toBeGreaterThan(1);
    expect(closed).toHaveLength(1);
    expect(closed[0]).toBeGreaterThan(0xffffffff);
  });
  it("closes the connection when a response exceeds its byte ceiling", async () => {
    const { io, closed } = network("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
    await expect(new SessionHttpClient().fetch(io, new Uint8Array([10, 89, 0, 1]), 8080,
      { method: "GET", url: "/", headers: { Host: "host" }, body: null }, { maxResponseBytes: 10 })).rejects.toThrow(/bound/);
    expect(closed).toHaveLength(1);
  });
  it("cancels a stalled request and releases its timer and handle on leave", async () => {
    const { io, closed } = network("");
    io.connectStatus = () => -11;
    const client = new SessionHttpClient();
    const result = client.fetch(io, new Uint8Array([10, 89, 0, 1]), 8080,
      { method: "GET", url: "/", headers: {}, body: null });
    const rejected = expect(result).rejects.toThrow(/session ended/);
    client.close(); await rejected;
    expect(closed).toHaveLength(1);
  });
});
