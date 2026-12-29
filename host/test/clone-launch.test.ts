/**
 * What the host does with a thread that a `clone` made: it listens to it, has
 * its Worker started, and tells the kernel how that went. That the kernel then
 * answers the caller, or takes the thread back, is in
 * channel-request-kernel.test.ts.
 */
import { afterEach, expect, it, vi } from "vitest";
import { createCentralizedKernelWorkerTestDouble, type ThreadLaunch } from "../src/kernel-worker";
import {
  ABI_SYSCALLS, CH_ERRNO, CH_RETURN, CH_STATUS, CH_SYSCALL, CHANNEL_STATUS_COMPLETE, CHANNEL_STATUS_PENDING, ERRNO,
} from "../src/generated/abi";
import { installKernelWorkerTestScratch, threadExports } from "./kernel-worker-test-scratch";
import { modeledSlotChannel } from "./support/mock-channels";

const PID = 47, TID = 318, CHANNEL = 65_536, THREAD_CHANNEL = modeledSlotChannel(1);

function cloning(start: (thread: ThreadLaunch) => Promise<void> = () => new Promise(() => {})) {
  const memory = new WebAssembly.Memory({ initial: 80, maximum: 80, shared: true });
  const kernelMemory = new WebAssembly.Memory({ initial: 2, maximum: 2 });
  const onKernelFatal = vi.fn();
  const onClone = vi.fn(start);
  const worker: any = createCentralizedKernelWorkerTestDouble({ callbacks: { onClone, onKernelFatal } });
  const threadExit = vi.fn(() => 0);
  installKernelWorkerTestScratch(worker, kernelMemory, 128, 4, {
    kernelExports: {
      ...threadExports(kernelMemory, () => TID),
      kernel_settle: () => 0,
      kernel_get_process_exit_signal: () => -1,
      kernel_thread_exit: threadExit,
      kernel_wait_next_timeout_ns: () => -1n,
    },
  });
  const [caller] = worker.testAuthority.replaceProcessRegistrationForLifecycleTest({
    pid: PID, memory, channelOffsets: [CHANNEL],
  });
  const ask = (at: number, nr: number) => {
    const mailbox = new DataView(memory.buffer, at);
    mailbox.setUint32(CH_SYSCALL, nr, true);
    mailbox.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
  };
  const answer = (at: number) => {
    const mailbox = new DataView(memory.buffer, at);
    return mailbox.getUint32(CH_STATUS, true) === CHANNEL_STATUS_COMPLETE
      ? [Number(mailbox.getBigInt64(CH_RETURN, true)), mailbox.getUint32(CH_ERRNO, true)] : "waits";
  };
  const channels = () => worker.processes.get(PID).channels.map(
    ({ tid, channelOffset }: { tid: number; channelOffset: number }) => [tid, channelOffset]);
  ask(CHANNEL, ABI_SYSCALLS.Clone);
  worker.handleSyscall(caller);
  return { worker, memory, onClone, onKernelFatal, threadExit, ask, answer, channels };
}

const OLD = [[PID, CHANNEL]], BOTH = [[PID, CHANNEL], [TID, THREAD_CHANNEL]];

afterEach(() => { vi.restoreAllMocks(); });

it("listens to the thread before its Worker starts, and lets the caller wait for that", async () => {
  let heard: unknown;
  const h = cloning(async () => { heard = h.channels(); return new Promise(() => {}); });
  await vi.waitFor(() => expect(h.onClone).toHaveBeenCalledOnce());
  expect(heard).toEqual(BOTH);
  const thread = h.onClone.mock.lastCall![0];
  expect(thread).toMatchObject({ pid: PID, caller: PID, tid: TID, memory: h.memory, space: h.memory });
  expect(thread.slot.channelOffset).toBe(THREAD_CHANNEL);
  expect(h.answer(CHANNEL)).toBe("waits");
  h.worker.cloneDone(thread, true);
  expect(h.answer(CHANNEL)).toEqual([TID, 0]);
  expect(h.channels()).toEqual(BOTH);
});

it("forgets a thread that got no Worker", async () => {
  const h = cloning();
  await vi.waitFor(() => expect(h.onClone).toHaveBeenCalledOnce());
  h.worker.cloneDone(h.onClone.mock.lastCall![0], false);
  expect(h.answer(CHANNEL)).toEqual([-1, ERRNO.ENOMEM]);
  expect(h.channels()).toEqual(OLD);
});

it("serves the thread also if its caller had to leave meanwhile", async () => {
  const h = cloning();
  await vi.waitFor(() => expect(h.onClone).toHaveBeenCalledOnce());
  await h.worker.killBlockedProcessForTeardown(PID);
  const told = h.answer(CHANNEL);
  expect(told).toEqual([-1, ERRNO.EINTR]);
  h.worker.cloneDone(h.onClone.mock.lastCall![0], true);
  expect(h.answer(CHANNEL)).toEqual(told);
  h.ask(THREAD_CHANNEL, ABI_SYSCALLS.Exit);
  h.worker.handleSyscall(h.worker.processes.get(PID).channels[1]);
  expect(h.threadExit).toHaveBeenCalledExactlyOnceWith(PID, TID, 1);
  expect(h.answer(THREAD_CHANNEL)).toEqual([0, 0]);
  expect(h.channels()).toEqual(OLD);
});

it("leaves the program alone that replaced the thread's", async () => {
  const h = cloning();
  await vi.waitFor(() => expect(h.onClone).toHaveBeenCalledOnce());
  const memory = new WebAssembly.Memory({ initial: 80, maximum: 80, shared: true });
  // Its threads can have their channels at the same addresses.
  h.worker.testAuthority.replaceProcessRegistrationForLifecycleTest({ pid: PID, memory, channelOffsets: [CHANNEL, THREAD_CHANNEL] });
  h.worker.cloneDone(h.onClone.mock.lastCall![0], false);
  expect(h.channels().map(([, at]: number[]) => at)).toEqual([CHANNEL, THREAD_CHANNEL]);
  expect(new DataView(memory.buffer).getUint32(CHANNEL + CH_STATUS, true)).toBe(0);
});

it("stops the kernel if nobody knows who has the thread's memory", async () => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  const h = cloning(() => Promise.reject(new Error("the slot is lost")));
  await vi.waitFor(() => expect(h.onKernelFatal).toHaveBeenCalledOnce());
});
