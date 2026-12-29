// A thread and its program may end in any order. The kernel may have forgotten
// a thread when the host reports its end, which must not stop the computer.
import { afterAll, beforeAll, expect, it } from "vitest";
import { KernelReentrantEntryError } from "../src/kernel-entry-gate";
import type { CentralizedKernelWorker } from "../src/kernel-worker";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { giveInput } from "./support/machine-requests";

let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  program = compileSdkFixture(
    new URL("./fixtures/thread-end-order.c", import.meta.url), ["-pthread"], { forkInstrument: true });
}, 600_000);
afterAll(() => program?.cleanup());

const run = (mode: string, onKernelReady: (kernel: CentralizedKernelWorker) => void) =>
  runCentralizedProgram({ programPath: program.programPath, argv: [program.programPath, mode], onKernelReady });

const byte = new TextEncoder().encode("x");

interface Thread { pid: number; tid: number; source: WebAssembly.Memory }

/** Call `then` for each thread before its Worker is made. */
function onThread(kernel: CentralizedKernelWorker, then: (thread: Thread) => void): void {
  const { direct } = kernel, attachment = direct.attachment.bind(direct);
  const { processes } = kernel as unknown as { processes: Map<number, { channels: Thread[] }> };
  direct.attachment = (pid, tid, ...rest) => {
    if (tid !== pid) then(processes.get(pid)!.channels.find((channel) => channel.tid === tid)!);
    return attachment(pid, tid, ...rest);
  };
}

it("goes on when an exec replaces the program while a thread's Worker starts", async () => {
  const answers: unknown[] = [];
  const { stdout, stderr, exitCode } = await run("exec", (kernel) => {
    let threads = 0, asked = false;
    const programState = kernel.programState.bind(kernel);
    onThread(kernel, () => { threads += 1; });
    kernel.programState = (pid, space) => {
      const answer = programState(pid, space);
      if (threads < 2) return answer;
      if (answer === "runs" && !answers.length) {
        // The second thread's Worker waits here until the first thread's exec
        // has replaced the program.
        if (!asked) void giveInput(kernel, pid, byte);
        asked = true;
        throw new KernelReentrantEntryError("held for the exec");
      }
      answers.push(answer);
      return answer;
    };
  });
  expect({ stdout, stderr, exitCode }).toEqual({ stdout: "replaced\n", stderr: "", exitCode: 0 });
  expect(answers[0]).toBe("gone");
});

it("goes on when a thread's Worker fails after its program was reaped", async () => {
  let reported = false;
  const { stdout, stderr, exitCode } = await run("reap", (kernel) => {
    const threads: Thread[] = [];
    onThread(kernel, (thread) => {
      threads.push(thread);
      if (threads.length !== 2) return;
      // The parent makes its own thread once it has reaped the child.
      const [ended, own] = threads;
      setImmediate(() => {
        // What `ThreadWorkers` does for a Worker that fails.
        kernel.workerLeft(ended!.pid, ended!.source, ended!.tid, "workerLost");
        reported = true;
        void giveInput(kernel, own!.pid, byte);
      });
    });
  });
  expect({ stdout, stderr, exitCode, reported }).toEqual({ stdout: "reaped\n", stderr: "", exitCode: 0, reported: true });
});
