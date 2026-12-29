import { describe, expect, it, } from "vitest";
import { readFileSync } from "node:fs";
import {
  CAPTURED_STDIO,
  CentralizedKernelWorker,
  createCentralizedKernelWorkerTestDouble,
} from "../../src/kernel-worker";
import { resolveBinary } from "../src/binary-resolver";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { installKernelWorkerTestScratch } from "../../test/kernel-worker-test-scratch";

describe("CentralizedKernelWorker", () => {
  it("drains queued PTY output when a listener registers", async () => {
    const encoder = new TextEncoder();
    const decoder = new TextDecoder();
    const queued = [
      encoder.encode("spidermonkey-node$ "),
      encoder.encode("ready\n"),
    ];
    const received: string[] = [];
    const kernelMemory = new WebAssembly.Memory({
      initial: 2,
      maximum: 2,
    });
    const kernelWorker = createCentralizedKernelWorkerTestDouble();
    installKernelWorkerTestScratch(
      kernelWorker,
      kernelMemory,
      128,
      4,
      {
        kernelExports: {
          kernel_pty_master_read: (
            _ptyIdx: number,
            pointer: number,
            capacity: number,
          ) => {
            const data = queued.shift();
            if (data === undefined) return 0;
            expect(data.byteLength).toBeLessThanOrEqual(capacity);
            new Uint8Array(kernelMemory.buffer).set(data, pointer);
            return data.byteLength;
          },
        },
      },
    );

    kernelWorker.onPtyOutput(3, (data) => {
      received.push(decoder.decode(data));
    });

    // Each detached callback queues a fresh entry for the next chunk so no
    // scratch-bearing scope survives the observer boundary.
    for (let index = 0; index < 4; index++) await Promise.resolve();
    expect(received).toEqual(["spidermonkey-node$ ", "ready\n"]);
  });

  it("should initialize the kernel from wasm bytes", async () => {
    const wasmBytes = readFileSync(resolveBinary("kernel.wasm"));

    const kernelWorker = new CentralizedKernelWorker(
      { maxWorkers: 4, dataBufferSize: 65536, useSharedMemory: true },
      new NodePlatformIO(),
    );

    await kernelWorker.init(
      wasmBytes.buffer.slice(
        wasmBytes.byteOffset,
        wasmBytes.byteOffset + wasmBytes.byteLength,
      ),
    );

    // If init doesn't throw, the kernel loaded and initialized successfully
    // Verify we can register a process without error
    const memory = new WebAssembly.Memory({
      initial: 17,
      maximum: 256,
      shared: true,
    });
    const channelOffset = (256 - 2) * 65536;
    memory.grow(256 - 17);

    const pid = kernelWorker.createProcess(CAPTURED_STDIO);
    kernelWorker.registerProcess(pid, memory, [channelOffset]);

    // Unregister to clean up
    kernelWorker.unregisterProcess(pid);
  });

});
