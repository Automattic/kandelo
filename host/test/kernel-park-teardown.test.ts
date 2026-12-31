/**
 * Whom the host tells to leave when it ends programs, and why. That a waiting
 * call ends with it, and is not answered again, is the kernel's part
 * (channel-request-kernel.test.ts).
 */
import { expect, it, vi } from "vitest";
import { createCentralizedKernelWorkerTestDouble } from "../src/kernel-worker";
import {
  ABI_SYSCALLS, CH_ERRNO, CH_RETURN, CH_SIG_SI_CODE, CH_SIG_SIGNUM, CH_STATUS, CH_SYSCALL, CHANNEL_REQUEST,
  CHANNEL_STATUS_COMPLETE, CHANNEL_STATUS_PENDING, HOST_INTERCEPTED_SYSCALLS,
} from "../src/generated/abi";
import { EXEC_RETIRE_SIGNAL_CODE, EXIT_RETIRE_SIGNAL_CODE } from "../src/worker-protocol";
import { installKernelWorkerTestScratch } from "./kernel-worker-test-scratch";
import { mockChannels } from "./support/mock-channels";

const { left, retire } = CHANNEL_REQUEST;
const PID = 41, MAIN = 6 * 65_536, THREAD = 3 * 65_536;

/** A program whose main thread waits in a call. */
function waitingProgram(channelOffsets = [MAIN]) {
  const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 4 });
  const memory = new WebAssembly.Memory({ initial: 8, maximum: 8, shared: true });
  const channels = mockChannels(() => memory, () => left.waits);
  const retired = vi.spyOn(channels.exports, "kernel_channel_retire");
  let exitStatus = -1;
  const worker: any = createCentralizedKernelWorkerTestDouble({});
  installKernelWorkerTestScratch(worker, kernelMemory, 4096, 4, {
    kernelExports: {
      ...channels.exports,
      kernel_get_process_exec_generation: (_pid: number, out: number) => {
        new DataView(kernelMemory.buffer).setBigUint64(out, 3n, true);
        return 8;
      },
      kernel_get_process_exit_status: () => exitStatus,
      kernel_settle: () => 0,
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
  return { worker, memory, channels, retired, ask, answer, setExited: () => { exitStatus = 137; } };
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
