import { describe, it, expect } from "vitest";
import { centralizedWorkerMain, type MessagePort } from "../../src/worker-main";
import type { WorkerToHostMessage } from "../../src/worker-protocol";
import { kernelSyscallSubmitModules } from "../../test/support/syscall-submit-module";
import { plainProgramFacts } from "../../test/support/program-facts";
import { FORK_RESUME_STATUS_BYTES } from "../../src/fork-resume-service";

// Running programs uses the full centralized-test-helper: without a kernel
// that polls the channel, a system call blocks for ever.
describe("centralizedWorkerMain", () => {
  it("reports a program that does not compile", async () => {
    const messages: WorkerToHostMessage[] = [];
    const channelOffset = 2 * 65536;
    await centralizedWorkerMain(
      { postMessage: (message: WorkerToHostMessage) => { messages.push(message); }, on() {} } as MessagePort,
      {
        type: "centralized_init",
        pid: 101,
        syscallSubmit: await kernelSyscallSubmitModules(),
        forkResumeStatus: new SharedArrayBuffer(FORK_RESUME_STATUS_BYTES),
        programBytes: new SharedArrayBuffer(0),
        programFacts: plainProgramFacts(new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]))),
        memory: new WebAssembly.Memory({ initial: 4, maximum: 4, shared: true }),
        channelOffset,
        secureExec: false,
      },
    );
    expect(messages).toEqual([expect.objectContaining({ type: "error", pid: 101 })]);
  });
});
