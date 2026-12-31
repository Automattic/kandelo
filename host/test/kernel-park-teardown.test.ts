/**
 * Whom the host tells to leave when it ends programs, and why. That a waiting
 * call ends with it, and is not answered again, is the kernel's part
 * (channel-request-kernel.test.ts).
 */
import { expect, it, vi } from "vitest";
import { createKernelDriverTestDouble } from "../src/kernel/driver";
import {
  ABI_SYSCALLS, CH_ERRNO, CH_RETURN, CH_SIG_SI_CODE, CH_SIG_SIGNUM, CH_STATUS, CH_SYSCALL, CHANNEL_REQUEST,
  CHANNEL_STATUS_COMPLETE, CHANNEL_STATUS_PENDING, HOST_INTERCEPTED_SYSCALLS, PROGRAM_CONTROL,
} from "../src/generated/abi";
import { encodeProgramRecords, type ProgramRecord } from "../src/kernel/program-records";
import { EXEC_RETIRE_SIGNAL_CODE, EXIT_RETIRE_SIGNAL_CODE } from "../src/program/worker-protocol";
import { installKernelWorkerTestScratch } from "./kernel-worker-test-scratch";
import { mockChannels } from "./support/mock-channels";

const { left, retire } = CHANNEL_REQUEST;
const PID = 41, MAIN = 6 * 65_536, THREAD = 3 * 65_536;

const { kernel_programs: LAUNCH, effects, drops } = PROGRAM_CONTROL;
/** What the kernel says to the host about an exec: it is committed, the old
 * program is gone, or the process is. */
const REPLACE = { kind: effects.replace, program: LAUNCH, task: PID };
const START = { kind: effects.start, program: LAUNCH, task: PID, c: 1 };
const DROP = { kind: effects.drop, program: LAUNCH, task: PID, a: drops.ended };

/** A program whose main thread waits in a call. The kernel answers the reports
 * about programs with `answers`, one after the other. */
function waitingProgram(channelOffsets = [MAIN], answers: Partial<ProgramRecord>[][] = [[REPLACE]]) {
  const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 4 });
  const memory = new WebAssembly.Memory({ initial: 8, maximum: 8, shared: true });
  const channels = mockChannels(() => memory, () => left.waits);
  const retired = vi.spyOn(channels.exports, "kernel_channel_retire");
  const requested = vi.spyOn(channels.exports, "kernel_channel_request");
  let exitStatus = -1;
  const worker: any = createKernelDriverTestDouble({});
  installKernelWorkerTestScratch(worker, kernelMemory, 4096, 4, {
    kernelExports: {
      ...channels.exports,
      kernel_get_process_exec_generation: (_pid: number, out: number) => {
        new DataView(kernelMemory.buffer).setBigUint64(out, 3n, true);
        return 8;
      },
      kernel_get_process_exit_status: () => exitStatus,
      kernel_settle: () => 0,
      kernel_program_report: (_facts: number, _length: number, out: number) => {
        const records = encodeProgramRecords(answers.shift() ?? []);
        new Uint8Array(kernelMemory.buffer).set(records, out);
        return records.byteLength;
      },
    },
  });
  const [main] = worker.testAuthority.replaceProcessRegistrationForLifecycleTest({ pid: PID, memory, channelOffsets });
  const ask = (at: number, nr: number) => {
    const mailbox = new DataView(memory.buffer, at);
    mailbox.setUint32(CH_SYSCALL, nr, true);
    mailbox.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
  };
  const answer = (at: number) => {
    const mailbox = new DataView(memory.buffer, at);
    return {
      status: mailbox.getUint32(CH_STATUS, true), value: Number(mailbox.getBigInt64(CH_RETURN, true)),
      errno: mailbox.getUint32(CH_ERRNO, true), signal: mailbox.getUint32(CH_SIG_SIGNUM, true),
      reason: mailbox.getUint32(CH_SIG_SI_CODE, true),
    };
  };
  ask(MAIN, ABI_SYSCALLS.Sigsuspend);
  worker.handleSyscall(main);
  expect(channels.waits(PID, PID)).toBe(true);
  return { worker, memory, channels, retired, requested, ask, answer, setExited: () => { exitStatus = 137; } };
}

const told = (reason: number) => ({ status: CHANNEL_STATUS_COMPLETE, value: -1, errno: 4, signal: 9, reason });

it.each([
  ["the computer", (worker: any) => worker.beginKernelTeardown()],
  ["one program", (worker: any) => worker.killBlockedProcessForTeardown(PID)],
])("ends a waiting call when it stops %s", async (_what, stop) => {
  const h = waitingProgram();
  await stop(h.worker);
  expect(h.retired).toHaveBeenCalledExactlyOnceWith(PID, PID, BigInt(MAIN), 3n, retire.host_stops);
  expect(h.answer(MAIN)).toEqual(told(0));
});

it.each([
  ["starts the next program later", [[REPLACE], [START]]],
  ["starts it at once", [[REPLACE, START]]],
  ["drops it because the process ended", [[REPLACE, DROP]]],
])("tells a program to leave when exec replaces it, once, if the kernel %s", (_what, answers) => {
  const h = waitingProgram([MAIN], answers.map((effects) => [...effects]));
  const heard: [number, boolean][] = [];
  for (const _ of answers) {
    // The launcher asks this for the first effect.
    h.worker.programReport(new Uint8Array(), (effects: ProgramRecord[]) => {
      for (const { kind } of effects) heard.push([kind, h.worker.replacedMainWasTold(PID, h.memory)]);
    });
  }
  expect(heard).toEqual(answers.flat().map(({ kind }) => [kind, true]));
  expect(h.retired).toHaveBeenCalledExactlyOnceWith(PID, PID, BigInt(MAIN), 3n, retire.image_replaced);
  expect(h.answer(MAIN)).toEqual(told(EXEC_RETIRE_SIGNAL_CODE));
});

it("goes on listening to a replaced program until its Workers are gone", async () => {
  const h = waitingProgram([MAIN, THREAD]), { worker, memory } = h;
  const thread = worker.processes.get(PID).channels[1];
  thread.tid = PID + 1;
  expect(() => worker.replacedMainWasTold(PID, memory)).toThrow("replaced no image");

  worker.programReport(new Uint8Array(), () => {});
  expect(worker.isExecHandoffActive(PID)).toBe(true);
  expect(h.answer(MAIN)).toEqual(told(EXEC_RETIRE_SIGNAL_CODE));
  expect(worker.replacedMainWasTold(PID, memory)).toBe(true);
  expect(worker.testAuthority.processQuiescentEpochForTest(PID)).toBe(-1n);

  // The thread computed until now. The kernel knows by the generation that its
  // program is no more.
  h.ask(THREAD, ABI_SYSCALLS.Getpid);
  worker.handleSyscall(thread);
  expect(h.requested.mock.lastCall!.slice(2)).toEqual([PID, PID + 1, BigInt(THREAD), 3n]);

  await worker.retireChannels(PID, memory, THREAD);
  expect(worker.processes.get(PID).channels.map(({ tid }: { tid: number }) => tid)).toEqual([PID]);
  await worker.retireChannels(PID, memory);
  expect(worker.processes.get(PID).channels).toEqual([]);
  expect(worker.isExecHandoffActive(PID)).toBe(true);
});
