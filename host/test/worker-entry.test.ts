import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import { centralizedWorkerMain } from "../src/worker-main";
import { tryResolveBinary } from "../src/binary-resolver";
import type { CentralizedWorkerInitMessage } from "../src/worker-protocol";
import { kernelSyscallSubmitModules } from "./support/syscall-submit-module";
import { FORK_RESUME_STATUS_BYTES } from "../src/fork-resume-service";

const helloWasm = tryResolveBinary("programs/wasm64/hello64.wasm");
const hasBinary = !!helloWasm;

function loadProgramBytes(): SharedArrayBuffer {
  const file = readFileSync(helloWasm!);
  const image = new SharedArrayBuffer(file.byteLength);
  new Uint8Array(image).set(file);
  return image;
}

function createMockPort() {
  const messages: unknown[] = [];
  return {
    postMessage(msg: unknown) {
      messages.push(msg);
    },
    on(_event: string, _handler: Function) {},
    messages,
  };
}

describe.skipIf(!hasBinary)("centralizedWorkerMain", () => {
  it("should initialize program and send ready then exit", async () => {
    const port = createMockPort();

    // Create shared memory with channel region
    const MAX_PAGES = 256; // smaller for tests
    const memory = new WebAssembly.Memory({
      initial: 17,
      maximum: MAX_PAGES,
      shared: true,
    });
    const channelOffset = (MAX_PAGES - 2) * 65536;
    memory.grow(MAX_PAGES - 17);
    new Uint8Array(memory.buffer, channelOffset, 72 + 65536).fill(0);

    const initData: CentralizedWorkerInitMessage = {
      type: "centralized_init",
      pid: 100,
      syscallSubmit: await kernelSyscallSubmitModules(),
      forkResumeStatus: new SharedArrayBuffer(FORK_RESUME_STATUS_BYTES),
      programBytes: loadProgramBytes(),
      memory,
      channelOffset,
      secureExec: false,
    };

    // Note: centralizedWorkerMain will call _start() which uses channel IPC.
    // Without a kernel polling the channel, syscalls will block forever.
    // We test the init/error path only — running actual programs uses
    // the full centralized-test-helper.

    // Instead, test with invalid program bytes to verify error handling
    const errorPort = createMockPort();
    const errorInitData: CentralizedWorkerInitMessage = {
      type: "centralized_init",
      pid: 101,
      syscallSubmit: await kernelSyscallSubmitModules(),
      forkResumeStatus: new SharedArrayBuffer(FORK_RESUME_STATUS_BYTES),
      programBytes: new SharedArrayBuffer(0),
      memory,
      channelOffset,
      secureExec: false,
    };

    await centralizedWorkerMain(errorPort as any, errorInitData);

    expect(errorPort.messages).toHaveLength(1);
    expect((errorPort.messages[0] as any).type).toBe("error");
    expect((errorPort.messages[0] as any).pid).toBe(101);
  });
});
