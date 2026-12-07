import { describe, expect, it, vi } from "vitest";
import {
  ABI_SYSCALLS,
  CH_ARGS,
  CH_ARG_SIZE,
  CH_DATA,
  CH_ERRNO,
  CH_REQUEST_FLAGS,
  CH_RETURN,
  CH_SIG_FLAGS,
  CH_SIG_SIGNUM,
  CH_SIG_SI_CODE,
  CH_STATUS,
  CH_SYSCALL,
  CH_TOTAL_SIZE,
  CHANNEL_STATUS_COMPLETE,
  CHANNEL_STATUS_IDLE,
  CHANNEL_STATUS_PENDING,
  CHANNEL_REQUEST_FLAG_CANCELLATION_POINT,
  CHANNEL_REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED,
  CHANNEL_REQUEST_FLAGS_KNOWN_MASK,
  PROCESS_SIGINFO_CODE_OFFSET,
  PROCESS_SIGINFO_SIGNO_OFFSET,
  PROCESS_SIGINFO_WASM32_PID_OFFSET,
  PROCESS_SIGINFO_WASM32_SIZE,
  PROCESS_SIGINFO_WASM32_UID_OFFSET,
  PROCESS_SIGINFO_WASM32_VALUE_OFFSET,
  PROCESS_SIGINFO_WASM64_PID_OFFSET,
  PROCESS_SIGINFO_WASM64_SIZE,
  PROCESS_SIGINFO_WASM64_UID_OFFSET,
  PROCESS_SIGINFO_WASM64_VALUE_OFFSET,
  PROCESS_STATE_EXITED,
  PROCESS_STATE_RUNNING,
  PROCESS_STATE_STOPPED,
  STRUCT_SIZE_WASM_RUSAGE_WIRE,
  WAIT_CLD_EXITED,
  WAIT_CLD_STOPPED,
  WAIT_EVENT_EXITED,
  WAIT_EVENT_STOPPED,
  WAIT_WEXITED,
  WAIT_WNOHANG,
  WAIT_WNOWAIT,
  WAIT_WSTOPPED,
  WAKE_PROCESS_CONTINUED,
  WAKE_PROCESS_STOPPED,
  WAKEUP_EVENT_FIELDS,
  WAKEUP_EVENT_RECORD_BYTES,
  WAKEUP_EVENT_TYPES,
  WAIT_COMPLETION_FIELDS,
  WAIT_COMPLETION_RECORD_BYTES,
} from "../src/generated/abi";
import {
  createCentralizedKernelWorkerTestDouble,
} from "../src/kernel-worker";
import {
  createKernelEntryGatedInstance,
  KernelEntryGate,
} from "../src/kernel-entry-gate";
import { installKernelWorkerTestScratch } from "./kernel-worker-test-scratch";
import { createKernelScratchTestInstance } from "./support/kernel-scratch-instance";
import { EXIT_RETIRE_SIGNAL_CODE } from "../src/worker-protocol";

const SIGCHLD = 17;
const SIGCONT = 18;
const SIGTERM = 15;
const SIGUSR1 = 10;
const SA_RESTART = 0x10000000;

describe("Rust-owned process wait lifecycle", () => {
  it("keeps the exact exec handoff signal when a parent wait reaps the child", () => {
    const pid = 42;
    const memory = createSharedMemory();
    const onExit = vi.fn();
    const getParentPid = vi.fn(() => 7);
    let exitSignal = SIGTERM;
    const worker = createWorkerHarness({
      kernel_get_process_exit_signal: () => exitSignal,
      kernel_get_parent_pid: getParentPid,
      kernel_drain_wakeup_events: () => {
        exitSignal = -3;
        return 0;
      },
    });
    worker.processes = new Map([[pid, { channels: [], memory, source: memory }]]);
    worker.execHandoffPids = new Set([pid]);
    worker.hostReaped = new Set();
    worker.callbacks = { onExit };

    worker.drainAndProcessWakeupEvents();
    expect(onExit).not.toHaveBeenCalled();

    expect(worker.finalizeExecHandoffTermination(pid)).toBe(SIGTERM);
    expect(worker.finalizeExecHandoffTermination(pid)).toBe(SIGTERM);
    expect(onExit).toHaveBeenCalledExactlyOnceWith(pid, 143);
    expect(getParentPid).not.toHaveBeenCalled();

    worker.finishProcessExecHandoff(pid);
    expect(worker.finalizeExecHandoffTermination(pid)).toBe(-3);
  });





  it.each([
    ["the bounded Rust handoff returns ERANGE", -34],
    ["Rust has reaped the zombie", -3],
  ] as const)("retires exact host timer handles when %s", (_reason, result) => {
    const pid = 42;
    const memory = createSharedMemory();
    const channel = createChannel(pid, memory);
    const takeTimerCleanup = vi.fn(() => result);
    const worker = createWorkerHarness({
      kernel_take_process_timer_cleanup: takeTimerCleanup,
    });
    worker.activeChannels = [channel];
    worker.processes = new Map([[pid, { channels: [channel], memory, source: memory }]]);
    worker.execHandoffPids = new Set();
    worker.hostReaped = new Set([pid]);
    const alarm = setTimeout(() => {}, 60_000);
    const posixTimeout = setTimeout(() => {}, 60_000);
    worker.alarmTimers = new Map([[pid, alarm]]);
    worker.posixTimers = new Map([
      [`${pid}:7`, { timeout: posixTimeout, signo: 10 }],
    ]);

    try {
      expect(worker.deactivateProcess(pid)).toBe(true);

      expect(takeTimerCleanup).toHaveBeenCalledOnce();
      expect(worker.alarmTimers.has(pid)).toBe(false);
      expect(worker.posixTimers.has(`${pid}:7`)).toBe(false);
    } finally {
      clearTimeout(alarm);
      clearTimeout(posixTimeout);
    }
  });

  it.each([
    ["wasm32", 4],
    ["wasm64", 8],
  ] as const)(
    "%s clears and rejects unknown request identity bits",
    (_name, pointerWidth) => {
      const waitChildPoll = vi.fn(() => 0);
      const memory = createSharedMemory();
      const channel = createChannel(7, memory);
      const worker = createWorkerHarness(
        { kernel_wait_child_poll: waitChildPoll },
        pointerWidth,
      );
      registerMainChannel(worker, channel);
      markPending(channel);
      const view = new DataView(memory.buffer, channel.channelOffset);
      view.setUint32(CH_SYSCALL, ABI_SYSCALLS.Wait4, true);
      // The first bit above the known mask. Bit 3 (8) used to be unknown;
      // ABI 48 assigned it to REQUEST_FLAG_OPAQUE_RECORD.
      view.setUint32(
        CH_REQUEST_FLAGS,
        CHANNEL_REQUEST_FLAGS_KNOWN_MASK | (CHANNEL_REQUEST_FLAGS_KNOWN_MASK + 1),
        true,
      );

      worker.testAuthority.dispatchScratchBoundarySyscallForTest(channel);

      expect(view.getUint32(CH_REQUEST_FLAGS, true)).toBe(0);
      expect(waitChildPoll).not.toHaveBeenCalled();
      expect(readCompletion(channel)).toEqual({
        retVal: -1,
        errVal: 22,
        status: CHANNEL_STATUS_COMPLETE,
      });
    },
  );

  it.each([
    ["wasm32", 4],
    ["wasm64", 8],
  ] as const)(
    "%s rejects cancellation-wake authority without cancellation-point identity",
    (_name, pointerWidth) => {
      const waitChildPoll = vi.fn(() => 0);
      const memory = createSharedMemory();
      const channel = createChannel(7, memory);
      const worker = createWorkerHarness(
        { kernel_wait_child_poll: waitChildPoll },
        pointerWidth,
      );
      registerMainChannel(worker, channel);
      markPending(channel);
      const view = new DataView(memory.buffer, channel.channelOffset);
      view.setUint32(CH_SYSCALL, ABI_SYSCALLS.Wait4, true);
      view.setUint32(
        CH_REQUEST_FLAGS,
        CHANNEL_REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED,
        true,
      );

      worker.testAuthority.dispatchScratchBoundarySyscallForTest(channel);

      expect(view.getUint32(CH_REQUEST_FLAGS, true)).toBe(0);
      expect(waitChildPoll).not.toHaveBeenCalled();
      expect(readCompletion(channel)).toEqual({
        retVal: -1,
        errVal: 22,
        status: CHANNEL_STATUS_COMPLETE,
      });
    },
  );


  it("consumes a pre-enqueue cancel only for the exact FIFO open retry", () => {
    const memory = createSharedMemory();
    const channel = createChannel(7, memory);
    const blockingRetryToken = 91n;
    const tokenForRetry = vi.fn(() => blockingRetryToken);
    const releaseRetry = vi.fn(() => 0);
    const kernelSyscalls: number[] = [];
    const handleChannel = vi.fn((channelPtr: number | bigint) => {
      const view = new DataView(memory.buffer, Number(channelPtr));
      const syscallNr = view.getUint32(CH_SYSCALL, true);
      kernelSyscalls.push(syscallNr);
      const isOpen = syscallNr === ABI_SYSCALLS.Open;
      view.setBigInt64(CH_RETURN, BigInt(isOpen ? -1 : 0), true);
      view.setUint32(CH_ERRNO, isOpen ? 11 : 0, true);
      return 0;
    });
    const worker = createWorkerHarness({
      kernel_blocking_retry_release: releaseRetry,
      kernel_blocking_retry_token: tokenForRetry,
      kernel_handle_channel: handleChannel,
    }, 4, memory);
    registerMainChannel(worker, channel);
    worker.pendingCancels = new Set([channel]);
    const relistenChannel = observeRelisten(worker);
    new TextEncoder().encodeInto(
      "/fifo\0",
      new Uint8Array(memory.buffer, 1024, 6),
    );

    expect(worker.pendingCancels.has(channel)).toBe(true);

    dispatchLifecycleSyscall(
      worker,
      channel,
      ABI_SYSCALLS.Open,
      [1024, 0, 0],
      true,
    );

    expect(worker.pendingCancels.has(channel)).toBe(false);
    expect(kernelSyscalls).toEqual([
      ABI_SYSCALLS.Open,
      ABI_SYSCALLS.ThreadCancel,
    ]);
    expect(tokenForRetry).toHaveBeenCalledOnce();
    expect(tokenForRetry).toHaveBeenCalledWith(
      channel.pid,
      channel.pid,
      ABI_SYSCALLS.Open,
    );
    expect(releaseRetry).toHaveBeenCalledOnce();
    expect(releaseRetry).toHaveBeenCalledWith(
      channel.pid,
      channel.pid,
      blockingRetryToken,
    );
    expect(readCompletion(channel)).toEqual({
      retVal: -4,
      errVal: 4,
      status: CHANNEL_STATUS_COMPLETE,
    });
    expect(relistenChannel).toHaveBeenCalledOnce();
    expect(relistenChannel).toHaveBeenCalledWith(channel);
  });









  it("owns a drained wake batch before nested SIGCHLD work reuses scratch", () => {
    const kernelMemory = createSharedMemory();
    const drain = vi.fn((outPtr: number, _outLen: number, _max: number) => {
      writeWakeEvent(kernelMemory, outPtr, 0, 42, WAKE_PROCESS_STOPPED);
      writeWakeEvent(kernelMemory, outPtr, 1, 43, WAKE_PROCESS_CONTINUED);
      return 2;
    });
    const worker = createWorkerHarness(
      {
        kernel_drain_wakeup_events: drain,
        kernel_get_parent_pid: vi.fn(() => 7),
        kernel_has_sa_nocldstop: vi.fn(() => 0),
      },
      4,
      kernelMemory,
    );
    worker.stoppedPids = new Set();
    const sendSignalToProcess = vi.fn(() => {
      new Uint8Array(kernelMemory.buffer).fill(0xff);
    });
    configureBoundaryHooks(worker, { sendSignalToProcess });

    worker.drainAndProcessWakeupEvents();

    expect(worker.stoppedPids.has(42)).toBe(true);
    expect(worker.pendingResumePids.has(43)).toBe(true);
    expect(sendSignalToProcess).toHaveBeenCalledTimes(2);
    expect(sendSignalToProcess).toHaveBeenCalledWith(7, SIGCHLD, true);
  });

  it("keeps SIGCONT release final after retry and kill publications", async () => {
    const kernelMemory = createSharedMemory();
    const parentMemory = createSharedMemory();
    const childMemory = createSharedMemory();
    const parentChannel = createChannel(7, parentMemory);
    const childChannel = createChannel(42, childMemory);
    let continuedPending = false;
    const handleChannel = vi.fn((channelPtr: number | bigint) => {
      const view = new DataView(kernelMemory.buffer, Number(channelPtr));
      const syscallNr = view.getUint32(CH_SYSCALL, true);
      const targetPid = Number(view.getBigInt64(CH_ARGS, true));
      const signum = Number(
        view.getBigInt64(CH_ARGS + CH_ARG_SIZE, true),
      );
      if (
        syscallNr === ABI_SYSCALLS.Kill
        && targetPid === 42
        && signum === SIGCONT
      ) {
        continuedPending = true;
      }
      view.setBigInt64(CH_RETURN, 0n, true);
      view.setUint32(CH_ERRNO, 0, true);
      return 0;
    });
    const drain = vi.fn((outPtr: number) => {
      if (!continuedPending) return 0;
      continuedPending = false;
      writeWakeEvent(
        kernelMemory,
        outPtr,
        0,
        42,
        WAKE_PROCESS_CONTINUED,
      );
      return 1;
    });
    const generateHostSignal = vi.fn(() => 0);
    const worker = createWorkerHarness({
      kernel_drain_wakeup_events: drain,
      kernel_generate_host_signal: generateHostSignal,
      kernel_get_parent_pid: vi.fn((pid: number) => pid === 42 ? 7 : 0),
      kernel_get_process_state: vi.fn(() => PROCESS_STATE_RUNNING),
      kernel_handle_channel: handleChannel,
      kernel_has_sa_nocldstop: vi.fn(() => 0),
      kernel_pick_signal_target_tid: vi.fn(() => 0),
    }, 4, kernelMemory);
    worker.processes = new Map([
      [7, { pid: 7, channels: [parentChannel], memory: parentMemory, source: parentMemory }],
      [42, { pid: 42, channels: [childChannel], memory: childMemory, source: childMemory }],
    ]);
    worker.channelTids = new Map([
      ["7:0", 7],
      ["42:0", 42],
    ]);
    worker.stoppedPids = new Set([42]);
    worker.parkedChannelCompletions = new Map();
    worker.deferredStoppedChannels = new Map();
    worker.deferredProcessWorkerStarts = new Map();
    const relistenChannel = observeRelisten(worker);
    markPending(parentChannel);

    // This is the production ordering that failed in the real worker:
    // resume requests its detached transaction while the enclosing kill still
    // has to queue retry scheduling and mailbox publication.
    dispatchLifecycleSyscall(
      worker,
      parentChannel,
      ABI_SYSCALLS.Kill,
      [42, SIGCONT],
    );
    await drainLifecycleGate();

    expect(readCompletion(parentChannel)).toEqual({
      retVal: 0,
      errVal: 0,
      status: CHANNEL_STATUS_COMPLETE,
    });
    expect(worker.stoppedPids.has(42)).toBe(false);
    expect(relistenChannel).toHaveBeenCalledWith(parentChannel);
    expect(handleChannel).toHaveBeenCalledOnce();
    expect(generateHostSignal).toHaveBeenCalledWith(7, SIGCHLD);
  });

  it("does not report CONTINUED when resume preflight stops the process again", () => {
    const kernelMemory = createSharedMemory();
    let drained = false;
    const drain = vi.fn((outPtr: number) => {
      if (drained) return 0;
      drained = true;
      writeWakeEvent(
        kernelMemory,
        outPtr,
        0,
        43,
        WAKE_PROCESS_CONTINUED,
      );
      return 1;
    });
    const worker = createWorkerHarness(
      {
        kernel_drain_wakeup_events: drain,
        kernel_get_parent_pid: vi.fn(() => 7),
        kernel_get_process_state: vi.fn(() => PROCESS_STATE_STOPPED),
        kernel_has_sa_nocldstop: vi.fn(() => 0),
      },
      4,
      kernelMemory,
    );
    worker.pendingPipeReaders = new Map();
    worker.pendingPipeWriters = new Map();
    const sendSignalToProcess = vi.fn();
    configureBoundaryHooks(worker, { sendSignalToProcess });

    worker.drainAndProcessWakeupEvents();

    expect(worker.stoppedPids.has(43)).toBe(false);
    expect(sendSignalToProcess).not.toHaveBeenCalled();
  });

  it("drains a STOPPED transition generated while CONTINUED preflight fails", () => {
    const kernelMemory = createSharedMemory();
    let batch = 0;
    const drain = vi.fn((outPtr: number) => {
      if (batch++ === 0) {
        writeWakeEvent(
          kernelMemory,
          outPtr,
          0,
          43,
          WAKE_PROCESS_CONTINUED,
        );
        return 1;
      }
      if (batch === 2) {
        writeWakeEvent(
          kernelMemory,
          outPtr,
          0,
          43,
          WAKE_PROCESS_STOPPED,
        );
        return 1;
      }
      return 0;
    });
    const worker = createWorkerHarness(
      {
        kernel_drain_wakeup_events: drain,
        kernel_get_parent_pid: vi.fn(() => 7),
        kernel_get_process_state: vi.fn()
          .mockReturnValueOnce(PROCESS_STATE_RUNNING)
          .mockReturnValue(PROCESS_STATE_STOPPED),
        kernel_has_sa_nocldstop: vi.fn(() => 0),
      },
      4,
      kernelMemory,
    );
    worker.stoppedPids = new Set();
    worker.pendingPipeReaders = new Map();
    worker.pendingPipeWriters = new Map();
    const sendSignalToProcess = vi.fn();
    configureBoundaryHooks(worker, { sendSignalToProcess });

    worker.drainAndProcessWakeupEvents();

    expect(drain).toHaveBeenCalledTimes(2);
    expect(worker.stoppedPids.has(43)).toBe(true);
    expect(sendSignalToProcess).toHaveBeenCalledOnce();
    expect(sendSignalToProcess).toHaveBeenCalledWith(7, SIGCHLD, true);
  });

  it("drains overflow wake batches until a short batch includes lifecycle events", () => {
    const kernelMemory = createSharedMemory();
    let batch = 0;
    const drain = vi.fn((outPtr: number) => {
      if (batch++ === 0) {
        for (let i = 0; i < 256; i++) {
          writeWakeEvent(kernelMemory, outPtr, i, i + 100, 1);
        }
        return 256;
      }
      writeWakeEvent(kernelMemory, outPtr, 0, 42, WAKE_PROCESS_STOPPED);
      return 1;
    });
    const worker = createWorkerHarness(
      {
        kernel_drain_wakeup_events: drain,
        kernel_get_parent_pid: vi.fn(() => 7),
        kernel_has_sa_nocldstop: vi.fn(() => 0),
      },
      4,
      kernelMemory,
    );
    worker.stoppedPids = new Set();
    worker.pendingPipeReaders = new Map();
    worker.pendingPipeWriters = new Map();
    const sendSignalToProcess = vi.fn();
    configureBoundaryHooks(worker, {
      scheduleWakeBlockedRetries: vi.fn(),
      sendSignalToProcess,
    });

    worker.drainAndProcessWakeupEvents();

    expect(drain).toHaveBeenCalledTimes(2);
    expect(worker.stoppedPids.has(42)).toBe(true);
    expect(sendSignalToProcess).toHaveBeenCalledOnce();
  });

  it("finalizes signal death before a stale continue event can notify or reap", () => {
    const kernelMemory = createSharedMemory();
    const processMemory = createSharedMemory();
    const channel = createChannel(42, processMemory);
    let drained = false;
    const drain = vi.fn((outPtr: number) => {
      if (drained) return 0;
      drained = true;
      writeWakeEvent(kernelMemory, outPtr, 0, 42, WAKE_PROCESS_CONTINUED);
      return 1;
    });
    let exitSignal = SIGTERM;
    const onExit = vi.fn();
    const worker = createWorkerHarness({
      kernel_drain_wakeup_events: drain,
      kernel_get_process_state: vi.fn(() => 2),
      kernel_get_process_exit_signal: vi.fn(() => exitSignal),
    }, 4, kernelMemory);
    worker.processes = new Map([[42, {
      channels: [channel],
      memory: processMemory, source: processMemory,
    }]]);
    worker.hostReaped = new Set();
    worker.stoppedPids = new Set([42]);
    worker.parkedChannelCompletions = new Map();
    worker.deferredStoppedChannels = new Map();
    worker.deferredProcessWorkerStarts = new Map();
    worker.callbacks = { onExit };

    worker.drainAndProcessWakeupEvents();

    expect(worker.hostReaped.has(42)).toBe(true);
    expect(onExit).toHaveBeenCalledWith(42, 128 + SIGTERM);
    expect(worker.pendingResumePids.has(42)).toBe(false);
  });










  it("retires cancel state with an exact thread channel", () => {
    const memory = createSharedMemory();
    const channel = createChannel(7, memory, 256);
    const worker = createWorkerHarness({});
    worker.processes = new Map([[7, { channels: [channel], memory, source: memory }]]);
    worker.activeChannels = [channel];
    worker.stoppedPids = new Set();
    worker.parkedChannelCompletions = new Map();
    worker.deferredStoppedChannels = new Map();
    worker.resumePreparedSignals = new WeakSet();
    worker.pendingCancels = new Set([channel]);
    worker.pendingPollRetries = new Map();
    worker.pendingSelectRetries = new Map();
    worker.pendingPipeReaders = new Map();
    worker.pendingPipeWriters = new Map();
    worker.socketTimeoutTimers = new Map();
    worker.channelTids = new Map([["7:256", 99]]);
    worker.threadForkContexts = new Map([["7:256", { fnPtr: 1, argPtr: 2 }]]);

    worker.removeChannel(7, 256);

    expect(worker.pendingCancels.size).toBe(0);
    expect(worker.processes.get(7).channels).toEqual([]);
    expect(worker.activeChannels).toEqual([]);
    expect(worker.channelTids.has("7:256")).toBe(false);
    expect(worker.threadForkContexts.has("7:256")).toBe(false);
  });

  it.each(["channel", "process"] as const)(
    "rejects stale native wait completion after %s retirement and mailbox reuse",
    async retirement => {
      const kernelMemory = createSharedMemory();
      const memory = new WebAssembly.Memory({ initial: 4, maximum: 4, shared: true });
      const oldChannel = createChannel(7, memory);
      const thread = createChannel(7, memory, CH_TOTAL_SIZE + 64);
      const other = createChannel(8, createSharedMemory());
      oldChannel.kernelWaitGeneration = 11;
      thread.kernelWaitGeneration = 22;
      other.kernelWaitGeneration = 33;
      let wakeArmed = false;
      let decisions: Array<{ generation: number; pid: number; tid: number; value: number }> = [];
      const worker = createWorkerHarness({
        kernel_drain_wakeup_events: (outPtr: number | bigint) => {
          if (!wakeArmed) return 0;
          wakeArmed = false;
          const view = new DataView(kernelMemory.buffer, Number(outPtr), WAKEUP_EVENT_RECORD_BYTES);
          new Uint8Array(view.buffer, view.byteOffset, view.byteLength).fill(0);
          view.setUint32(WAKEUP_EVENT_FIELDS.idx.offset, 0, true);
          view.setUint8(WAKEUP_EVENT_FIELDS.wakeType.offset, WAKEUP_EVENT_TYPES.waitComplete);
          return 1;
        },
        kernel_drain_wait_completions: (outPtr: number | bigint, outLen: number, maxRecords: number) => {
          const batch = decisions.splice(0, Math.min(maxRecords, Math.floor(outLen / WAIT_COMPLETION_RECORD_BYTES)));
          for (const [index, decision] of batch.entries()) {
            const view = new DataView(kernelMemory.buffer, Number(outPtr) + index * WAIT_COMPLETION_RECORD_BYTES, WAIT_COMPLETION_RECORD_BYTES);
            view.setBigUint64(WAIT_COMPLETION_FIELDS.generation.offset, BigInt(decision.generation), true);
            view.setUint32(WAIT_COMPLETION_FIELDS.pid.offset, decision.pid, true);
            view.setUint32(WAIT_COMPLETION_FIELDS.tid.offset, decision.tid, true);
            view.setInt32(WAIT_COMPLETION_FIELDS.value.offset, decision.value, true);
            view.setUint32(WAIT_COMPLETION_FIELDS.flags.offset, 0, true);
          }
          return batch.length;
        },
        kernel_wait_next_timeout_ns: () => -1n,
      }, 4, kernelMemory);
      worker.processes = new Map([
        [7, { pid: 7, memory, source: memory, channels: [oldChannel, thread] }],
        [8, { pid: 8, memory: other.memory, source: other.source, channels: [other] }],
      ]);
      worker.activeChannels = [oldChannel, thread, other];
      worker.channelTids.set(`7:${thread.channelOffset}`, 99);
      if (retirement === "channel") worker.removeChannel(7, 0);
      else expect(worker.deactivateProcess(7, memory)).toBe(true);
      const sibling = retirement === "channel" ? thread : other;
      expect(worker.activeChannels).toContain(sibling);
      expect(worker.activeChannels).not.toContain(oldChannel);
      expect(sibling.kernelWaitGeneration).toBe(retirement === "channel" ? 22 : 33);
      const successor = createChannel(7, memory);
      successor.kernelWaitGeneration = 44;
      worker.processes.set(7, {
        pid: 7, memory, source: memory, channels: retirement === "channel" ? [successor, thread] : [successor],
      });
      worker.activeChannels.push(successor);
      markPending(successor);
      markPending(sibling);
      const view = new DataView(memory.buffer, successor.channelOffset);
      view.setBigInt64(CH_RETURN, 12345n, true);
      let releaseSibling!: () => void;
      let releaseSuccessor!: () => void;
      const siblingComplete = new Promise<void>(resolve => { releaseSibling = resolve; });
      const successorComplete = new Promise<void>(resolve => { releaseSuccessor = resolve; });
      const relisten = vi.fn(channel => {
        if (channel === sibling) releaseSibling();
        if (channel === successor) releaseSuccessor();
      });
      configureBoundaryHooks(worker, { relistenChannel: relisten });
      decisions = [
        { generation: 11, pid: 7, tid: 7, value: 777 },
        { generation: sibling.kernelWaitGeneration, pid: sibling.pid, tid: retirement === "channel" ? 99 : 8, value: 21 },
      ];
      wakeArmed = true;
      worker.testAuthority.drainWakeupEventsForTest();
      await siblingComplete;
      expect(readCompletion(successor)).toMatchObject({ retVal: 12345, status: CHANNEL_STATUS_PENDING });
      expect(successor.kernelWaitGeneration).toBe(44);
      expect(readCompletion(sibling)).toEqual({ retVal: 21, errVal: 0, status: CHANNEL_STATUS_COMPLETE });
      expect(sibling.kernelWaitGeneration).toBeUndefined();
      expect(relisten).not.toHaveBeenCalledWith(oldChannel);
      expect(relisten).not.toHaveBeenCalledWith(successor);
      decisions = [{ generation: 44, pid: 7, tid: 7, value: 31 }];
      wakeArmed = true;
      worker.testAuthority.drainWakeupEventsForTest();
      await successorComplete;
      expect(readCompletion(successor)).toEqual({ retVal: 31, errVal: 0, status: CHANNEL_STATUS_COMPLETE });
      expect(successor.kernelWaitGeneration).toBeUndefined();
      expect(decisions).toEqual([]);
    },
  );

  it("parks exact mailbox notifications while materializing completed output", async () => {
    const kernelMemory = createSharedMemory();
    const processMemory = createSharedMemory();
    const first = createChannel(42, processMemory, 0);
    const second = createChannel(42, processMemory, 256);
    markPending(first);
    markPending(second);
    const handleChannel = vi.fn((channelPtr: number | bigint) => {
      const view = new DataView(kernelMemory.buffer, Number(channelPtr));
      const syscallNr = view.getUint32(CH_SYSCALL, true);
      const retVal = syscallNr === ABI_SYSCALLS.Read ? 3 : 8;
      if (syscallNr === ABI_SYSCALLS.Read) {
        new Uint8Array(
          kernelMemory.buffer,
          Number(channelPtr) + CH_DATA,
          3,
        ).set([1, 2, 3]);
      }
      view.setBigInt64(CH_RETURN, BigInt(retVal), true);
      view.setUint32(CH_ERRNO, 0, true);
      return 0;
    });
    const worker = createWorkerHarness({
      kernel_handle_channel: handleChannel,
    }, 4, kernelMemory);
    worker.processes = new Map([[42, {
      channels: [first, second],
      memory: processMemory, source: processMemory,
    }]]);
    worker.channelTids = new Map([["42:256", 43]]);
    worker.stoppedPids = new Set([42]);
    worker.parkedChannelCompletions = new Map();
    worker.deferredStoppedChannels = new Map();
    const synchronizeSharedMemoryForBoundary = vi.fn();
    const relistenChannel = vi.fn();
    configureBoundaryHooks(worker, {
      synchronizeSharedMemoryForBoundary,
      relistenChannel,
    });

    dispatchLifecycleSyscall(
      worker,
      first,
      ABI_SYSCALLS.Read,
      [3, 2048, 3],
    );
    dispatchLifecycleSyscall(
      worker,
      second,
      ABI_SYSCALLS.SchedYield,
      [],
    );

    expect(worker.parkedChannelCompletions.size).toBe(2);
    expect(readStatus(first)).toBe(CHANNEL_STATUS_PENDING);
    expect(readStatus(second)).toBe(CHANNEL_STATUS_PENDING);
    // A peer mapping the same SharedArrayBuffer observes completed syscall
    // output even though this stopped process remains parked at CH_PENDING.
    expect(new Uint8Array(processMemory.buffer, 2048, 3))
      .toEqual(Uint8Array.of(1, 2, 3));
    expect(synchronizeSharedMemoryForBoundary).toHaveBeenCalledTimes(4);

    expect(worker.testAuthority.resumeStoppedProcessForTest(42)).toBe(true);
    await drainLifecycleGate();

    expect(worker.parkedChannelCompletions.size).toBe(0);
    expect(readStatus(first)).toBe(CHANNEL_STATUS_COMPLETE);
    expect(readStatus(second)).toBe(CHANNEL_STATUS_COMPLETE);
    expect(new DataView(
      processMemory.buffer,
      first.channelOffset,
    ).getBigInt64(CH_RETURN, true)).toBe(3n);
    expect(new DataView(
      processMemory.buffer,
      second.channelOffset,
    ).getBigInt64(CH_RETURN, true)).toBe(8n);
    expect(new Uint8Array(processMemory.buffer, 2048, 3))
      .toEqual(Uint8Array.of(1, 2, 3));
    expect(relistenChannel).toHaveBeenCalledWith(first);
    expect(relistenChannel).toHaveBeenCalledWith(second);
  });

  it.each([{ width: 4, bits: 32 }, { width: 8, bits: 64 }] as const)(
    "keeps caught signals queued on an idle task in a wasm$bits kernel",
    async ({ width }) => {
      const memory = createSharedMemory();
      const preflight = vi.fn(() => 0);
      const dequeue = vi.fn(() => 0);
      const worker = createWorkerHarness({
        kernel_signal_resume_preflight: preflight,
        kernel_dequeue_signal: dequeue,
      }, width);
      const channel = registerMainChannel(worker, createChannel(42, memory));
      channel.signalSafepoints = true;
      worker.stoppedPids = new Set([42]);

      expect(worker.testAuthority.resumeStoppedProcessForTest(42)).toBe(true);
      await drainLifecycleGate();

      expect(preflight).toHaveBeenCalledExactlyOnceWith(42, 42);
      expect(dequeue).not.toHaveBeenCalled();
      expect(readStatus(channel)).toBe(CHANNEL_STATUS_IDLE);
      expect(new DataView(memory.buffer).getUint32(CH_SIG_SIGNUM, true)).toBe(0);
    },
  );

  it("delivers a caught SIGCONT before publishing the parked stop boundary", async () => {
    const kernelMemory = new WebAssembly.Memory({
      initial: 2,
      maximum: 2,
      shared: true,
    });
    const processMemory = new WebAssembly.Memory({
      initial: 2,
      maximum: 2,
      shared: true,
    });
    const channel = createChannel(42, processMemory);
    const dequeue = vi.fn((_pid: number, _tid: number, outPtr: number) => {
      new DataView(kernelMemory.buffer).setUint32(outPtr, SIGCONT, true);
      return SIGCONT;
    });
    const worker = createWorkerHarness({
      kernel_dequeue_signal: dequeue,
      kernel_get_process_exit_signal: vi.fn(() => -1),
    }, 4, kernelMemory);
    worker.processes = new Map([[42, {
      channels: [channel],
      memory: processMemory, source: processMemory,
    }]]);
    worker.channelTids = new Map();
    worker.hostReaped = new Set();
    worker.stoppedPids = new Set();
    worker.parkedChannelCompletions = new Map();
    worker.deferredStoppedChannels = new Map();
    worker.deferredProcessWorkerStarts = new Map();
    markPending(channel);
    worker.testAuthority.installParkedCloneCompletionForTest({
      channel,
      tid: 101,
      parentTidPointer: 2048,
    });

    expect(worker.testAuthority.resumeStoppedProcessForTest(42)).toBe(true);
    await drainLifecycleGate();

    expect(dequeue).toHaveBeenCalledOnce();
    expect(new DataView(processMemory.buffer).getUint32(CH_SIG_SIGNUM, true))
      .toBe(SIGCONT);
    expect(readCompletion(channel)).toEqual({
      retVal: 101,
      errVal: 0,
      status: CHANNEL_STATUS_COMPLETE,
    });
  });

  it("preflights every pthread before starting or publishing after SIGCONT", async () => {
    const kernelMemory = createSharedMemory();
    const processMemory = createSharedMemory();
    const first = createChannel(42, processMemory, 0);
    const second = createChannel(42, processMemory, 256);
    markPending(first);
    markPending(second);

    let state = PROCESS_STATE_STOPPED;
    let secondScans = 0;
    const dequeue = vi.fn((_pid: number, tid: number, outPtr: number) => {
      if (tid === 101) {
        new DataView(kernelMemory.buffer).setUint32(outPtr, SIGCONT, true);
        return SIGCONT;
      }
      secondScans++;
      if (secondScans === 1) state = PROCESS_STATE_STOPPED;
      return 0;
    });
    const worker = createWorkerHarness({
      kernel_get_process_state: vi.fn(() => state),
      kernel_set_current_tid: vi.fn(() => 0),
      kernel_dequeue_signal: dequeue,
      kernel_get_process_exit_signal: vi.fn(() => -1),
    }, 4, kernelMemory);
    worker.processes = new Map([[42, {
      channels: [first, second],
      memory: processMemory, source: processMemory,
    }]]);
    worker.channelTids = new Map([
      ["42:0", 101],
      ["42:256", 102],
    ]);
    worker.stoppedPids = new Set();
    worker.parkedChannelCompletions = new Map();
    worker.deferredStoppedChannels = new Map();
    worker.deferredProcessWorkerStarts = new Map();
    worker.pendingPollRetries = new Map();
    worker.pendingSelectRetries = new Map();
    worker.pendingPipeReaders = new Map();
    worker.pendingPipeWriters = new Map();
    const start = vi.fn();
    const cancel = vi.fn();
    worker.testAuthority.installParkedCloneCompletionForTest({
      channel: first,
      tid: 101,
      parentTidPointer: 2048,
    });
    worker.testAuthority.installParkedCloneCompletionForTest({
      channel: second,
      tid: 102,
      parentTidPointer: 2052,
    });

    expect(worker.startProcessWorkerWhenRunnable(
      42,
      processMemory,
      start,
      cancel,
    )).toBe("deferred");

    state = PROCESS_STATE_RUNNING;
    expect(worker.testAuthority.resumeStoppedProcessForTest(42)).toBe(false);
    expect(start).not.toHaveBeenCalled();
    expect(worker.parkedChannelCompletions.size).toBe(2);
    expect(readStatus(first)).toBe(CHANNEL_STATUS_PENDING);
    expect(readStatus(second)).toBe(CHANNEL_STATUS_PENDING);
    expect(new DataView(processMemory.buffer).getUint32(CH_SIG_SIGNUM, true))
      .toBe(SIGCONT);

    state = PROCESS_STATE_RUNNING;
    expect(worker.testAuthority.resumeStoppedProcessForTest(42)).toBe(true);
    await drainLifecycleGate();
    expect(start).toHaveBeenCalledOnce();
    expect(cancel).not.toHaveBeenCalled();
    expect(readStatus(first)).toBe(CHANNEL_STATUS_COMPLETE);
    expect(readStatus(second)).toBe(CHANNEL_STATUS_COMPLETE);
    expect(dequeue).toHaveBeenCalledTimes(3);
    // The first channel's caught signal was not dequeued/cleared again on the
    // second resume attempt.
    expect(new DataView(processMemory.buffer).getUint32(CH_SIG_SIGNUM, true))
      .toBe(SIGCONT);
  });


  it("materializes detached descriptor output before wake scratch is reused", async () => {
    const kernelMemory = createSharedMemory();
    const processMemory = createSharedMemory();
    const channel = createChannel(42, processMemory);
    const outputPtr = 2048;
    markPending(channel);
    // WHY: completeChannel consumes bytes detached while the scratch lease is
    // still active. It must never reconstruct output later from shared scratch,
    // which a lifecycle wake may synchronously reuse.
    const sequence: string[] = [];
    const handleChannel = vi.fn((channelPtr: number | bigint) => {
      const pointer = Number(channelPtr);
      const view = new DataView(kernelMemory.buffer, pointer);
      new Uint8Array(kernelMemory.buffer, pointer + CH_DATA, 4)
        .set([9, 8, 7, 6]);
      view.setBigInt64(CH_RETURN, 4n, true);
      view.setUint32(CH_ERRNO, 0, true);
      return 0;
    });
    const drainWakeups = vi.fn((outPtr: number) => {
      sequence.push("drain");
      expect(new Uint8Array(processMemory.buffer, outputPtr, 4))
        .toEqual(Uint8Array.of(9, 8, 7, 6));
      new Uint8Array(kernelMemory.buffer, outPtr, 4).fill(0xee);
      return 0;
    });
    const worker = createWorkerHarness({
      kernel_handle_channel: handleChannel,
      kernel_drain_wakeup_events: drainWakeups,
    }, 4, kernelMemory);
    worker.processes = new Map([[42, { channels: [channel], memory: processMemory, source: processMemory }]]);
    worker.stoppedPids = new Set([42]);
    worker.parkedChannelCompletions = new Map();
    worker.deferredStoppedChannels = new Map();
    const synchronizeSharedMemoryForBoundary = vi.fn(() => {
      sequence.push("sync");
    });
    configureBoundaryHooks(worker, {
      synchronizeSharedMemoryForBoundary,
    });

    dispatchLifecycleSyscall(
      worker,
      channel,
      ABI_SYSCALLS.Read,
      [0, outputPtr, 4],
    );

    expect(readStatus(channel)).toBe(CHANNEL_STATUS_PENDING);
    expect(new Uint8Array(processMemory.buffer, outputPtr, 4))
      .toEqual(Uint8Array.of(9, 8, 7, 6));
    expect(synchronizeSharedMemoryForBoundary).toHaveBeenCalledTimes(2);
    expect(sequence).toEqual(["sync", "sync", "drain"]);
    expect(worker.testAuthority.resumeStoppedProcessForTest(42)).toBe(true);
    await drainLifecycleGate();
    expect(new Uint8Array(processMemory.buffer, outputPtr, 4))
      .toEqual(Uint8Array.of(9, 8, 7, 6));
  });

  it("synchronizes raw completion before lifecycle wake observers", () => {
    const kernelMemory = createSharedMemory();
    const memory = createSharedMemory();
    const channel = createChannel(42, memory);
    markPending(channel);
    const sequence: string[] = [];
    const worker = createWorkerHarness({
      kernel_handle_channel: successfulKernelHandle(kernelMemory),
      kernel_drain_wakeup_events: vi.fn(() => {
        sequence.push("drain");
        return 0;
      }),
    }, 4, kernelMemory);
    worker.processes = new Map([[42, { channels: [channel], memory, source: memory }]]);
    worker.stoppedPids = new Set([42]);
    worker.parkedChannelCompletions = new Map();
    worker.deferredStoppedChannels = new Map();
    worker.pendingCancels = new Set();
    const synchronizeSharedMemoryForBoundary = vi.fn(() => {
      sequence.push("sync");
    });
    configureBoundaryHooks(worker, {
      synchronizeSharedMemoryForBoundary,
    });

    dispatchLifecycleSyscall(
      worker,
      channel,
      ABI_SYSCALLS.ThreadCancel,
      [99],
    );

    expect(sequence).toEqual(["sync", "sync", "drain"]);
    expect(readStatus(channel)).toBe(CHANNEL_STATUS_PENDING);
    expect(worker.parkedChannelCompletions.has(channel)).toBe(true);
  });

  it.each(["fresh", "host retry", "kernel park"] as const)("resumes a stopped channel through its %s owner", async (owner) => {
    const channel = createChannel(42, createSharedMemory());
    const worker = createWorkerHarness({});
    worker.processes = new Map([[42, { channels: [channel], memory: channel.memory, source: channel.source }]]);
    worker.stoppedPids = new Set([42]);
    worker.deferredStoppedChannels = new Map();
    worker.parkedChannelCompletions = new Map();
    const relistenChannel = vi.fn();
    const retrySyscall = vi.fn();
    configureBoundaryHooks(worker, { relistenChannel, retrySyscall });
    if (owner === "host retry") worker.blockingRetrySnapshots.set(channel, { retryToken: 7n });
    if (owner === "kernel park") channel.kernelWaitGeneration = 9;
    markPending(channel);
    new DataView(channel.memory.buffer).setUint32(
      CH_SYSCALL,
      ABI_SYSCALLS.SchedYield,
      true,
    );

    worker.handleSyscall(channel);

    expect(worker.deferredStoppedChannels.has(channel)).toBe(true);
    expect(worker.testAuthority.resumeStoppedProcessForTest(42)).toBe(true);
    await drainLifecycleGate();
    expect(relistenChannel.mock.calls).toEqual(owner === "fresh" ? [[channel]] : []);
    expect(retrySyscall.mock.calls).toEqual(owner === "host retry" ? [[channel]] : []);
    if (owner === "kernel park") expect(channel.kernelWaitGeneration).toBe(9);
  });

  it("replaces parked and deferred completions with terminal retirement on signal death", () => {
    const memory = createSharedMemory();
    const first = createChannel(42, memory, 0);
    const second = createChannel(42, memory, 256);
    markPending(first);
    markPending(second);
    const onExit = vi.fn();
    const worker = createWorkerHarness({
      kernel_get_process_exit_signal: vi.fn(() => 9),
    });
    worker.processes = new Map([[42, { channels: [first, second], memory, source: memory }]]);
    worker.stoppedPids = new Set([42]);
    worker.parkedChannelCompletions = new Map([
      [first, {
        prepared: {
          kind: "raw",
          outputWrites: [],
          retVal: 1,
          errVal: 0,
          relistenRequested: false,
        },
        relistenRequested: false,
      }],
    ]);
    worker.deferredStoppedChannels = new Map([[second, true]]);
    worker.hostReaped = new Set();
    worker.callbacks = { onExit };

    worker.handleProcessTerminated(first);

    expect(worker.stoppedPids.has(42)).toBe(false);
    expect(worker.parkedChannelCompletions.size).toBe(0);
    expect(worker.deferredStoppedChannels.size).toBe(0);
    for (const retired of [first, second]) {
      expect(readCompletion(retired)).toEqual({ retVal: -1, errVal: 4, status: CHANNEL_STATUS_COMPLETE });
      expect(new DataView(retired.memory.buffer, retired.channelOffset).getUint32(CH_SIG_SIGNUM, true)).toBe(9);
    }
    expect(onExit).toHaveBeenCalledWith(42, 137);
  });

  // Child-wait retirement belongs to Rust; wait_park tests cover actual
  // normal/SIGTERM/SIGKILL transitions for wait4 and waitid, including a
  // surviving unrelated waiter. No host waitingForChild list remains.

  it("cooperatively quiesces a signaled vfork borrower at its pending channel", () => {
    const memory = createSharedMemory();
    const channel = createChannel(42, memory);
    const onExit = vi.fn();
    const worker = createWorkerHarness({
      kernel_get_process_exit_signal: vi.fn(() => 9),
    });
    worker.processes = new Map([[42, {
      channels: [channel],
      memory, source: memory,
      borrowedAddressSpace: true,
    }]]);
    worker.hostReaped = new Set();
    worker.callbacks = { onExit };
    markPending(channel);
    new DataView(memory.buffer, channel.channelOffset).setUint32(
      CH_SYSCALL,
      ABI_SYSCALLS.Kill,
      true,
    );

    worker.handleProcessTerminated(channel);

    expect(worker.hostReaped.has(42)).toBe(true);
    expect(readCompletion(channel)).toEqual({
      retVal: -1,
      errVal: 4,
      status: CHANNEL_STATUS_COMPLETE,
    });
    expect(
      new DataView(memory.buffer, channel.channelOffset).getUint32(
        CH_SIG_SIGNUM,
        true,
      ),
    ).toBe(9);
    expect(
      new DataView(memory.buffer, channel.channelOffset).getUint32(
        CH_SIG_SI_CODE,
        true,
      ),
    ).toBe(EXIT_RETIRE_SIGNAL_CODE);
    // The terminal marker suppresses another guest exit notification. The
    // host must start teardown with Rust's original signal-derived status.
    expect(onExit).toHaveBeenCalledExactlyOnceWith(42, 137);
  });

  it("settles only the exit handshake after Rust has reaped a process", () => {
    const memory = createSharedMemory();
    const channel = createChannel(42, memory);
    const setCurrentTid = vi.fn(() => -3);
    const handleChannel = vi.fn();
    const worker = createWorkerHarness({
      kernel_set_current_tid: setCurrentTid,
      kernel_handle_channel: handleChannel,
    });
    worker.processes = new Map([[42, { channels: [channel], memory, source: memory }]]);
    worker.hostReaped = new Set([42]);
    const relistenChannel = observeRelisten(worker);
    const processView = new DataView(memory.buffer, channel.channelOffset);

    markPending(channel);
    processView.setUint32(CH_SYSCALL, ABI_SYSCALLS.ExitGroup, true);
    worker.handleSyscall(channel);

    expect(readCompletion(channel)).toEqual({
      retVal: 0,
      errVal: 0,
      status: CHANNEL_STATUS_COMPLETE,
    });
    expect(relistenChannel).toHaveBeenCalledOnce();
    expect(relistenChannel).toHaveBeenCalledWith(channel);

    markPending(channel);
    processView.setUint32(CH_SYSCALL, ABI_SYSCALLS.Exit, true);
    worker.handleSyscall(channel);

    expect(readCompletion(channel)).toEqual({
      retVal: 0,
      errVal: 0,
      status: CHANNEL_STATUS_COMPLETE,
    });
    expect(relistenChannel).toHaveBeenCalledOnce();
    expect(setCurrentTid).not.toHaveBeenCalled();
    expect(handleChannel).not.toHaveBeenCalled();
  });

  it("retires non-exit syscalls without re-entering a process Rust has reaped", () => {
    const memory = createSharedMemory();
    const channel = createChannel(42, memory);
    markPending(channel);
    const setCurrentTid = vi.fn(() => -3);
    const handleChannel = vi.fn();
    const worker = createWorkerHarness({
      kernel_set_current_tid: setCurrentTid,
      kernel_handle_channel: handleChannel,
    });
    worker.processes = new Map([[42, { channels: [channel], memory, source: memory }]]);
    worker.hostReaped = new Set([42]);
    const relistenChannel = observeRelisten(worker);
    new DataView(memory.buffer, channel.channelOffset).setUint32(
      CH_SYSCALL,
      ABI_SYSCALLS.SchedYield,
      true,
    );

    worker.handleSyscall(channel);

    expect(readCompletion(channel)).toEqual({
      retVal: -1,
      errVal: 4,
      status: CHANNEL_STATUS_COMPLETE,
    });
    const processView = new DataView(memory.buffer, channel.channelOffset);
    expect(processView.getUint32(CH_SIG_SIGNUM, true)).toBe(9);
    expect(processView.getUint32(CH_SIG_SI_CODE, true))
      .toBe(EXIT_RETIRE_SIGNAL_CODE);
    // An exited worker may make a final deferred-signal request before
    // observing the marker; keep only its retired transport listening.
    expect(relistenChannel).toHaveBeenCalledExactlyOnceWith(channel);
    expect(setCurrentTid).not.toHaveBeenCalled();
    expect(handleChannel).not.toHaveBeenCalled();
  });

  it("terminates a live process whose channel cannot bind to a kernel task", () => {
    const pid = 42;
    const tid = 101;
    const memory = createSharedMemory();
    const channel = createChannel(pid, memory);
    const setCurrentTid = vi.fn(() => -3);
    const markSignaled = vi.fn(() => 0);
    const onExit = vi.fn();
    const worker = createWorkerHarness({
      kernel_mark_process_signaled: markSignaled,
      kernel_set_current_tid: setCurrentTid,
    });
    worker.processes = new Map([[pid, { channels: [channel], memory, source: memory }]]);
    worker.channelTids = new Map([
      [`${pid}:${channel.channelOffset}`, tid],
    ]);
    worker.hostReaped = new Set();
    worker.callbacks = { onExit };
    markPending(channel);
    new DataView(memory.buffer, channel.channelOffset).setUint32(
      CH_SYSCALL,
      ABI_SYSCALLS.SchedYield,
      true,
    );
    const error = vi.spyOn(console, "error").mockImplementation(() => {});

    try {
      worker.handleSyscall(channel);

      expect(setCurrentTid).toHaveBeenCalledWith(pid, tid);
      expect(markSignaled).toHaveBeenCalledWith(pid, 11, 0);
      expect(onExit).toHaveBeenCalledWith(pid, 139);
      expect(readCompletion(channel)).toEqual({ retVal: -1, errVal: 4, status: CHANNEL_STATUS_COMPLETE });
      expect(new DataView(memory.buffer, channel.channelOffset).getUint32(CH_SIG_SIGNUM, true)).toBe(9);
      expect(error).toHaveBeenCalledWith(
        "[handleSyscall] FATAL task binding error: " +
          `Kernel rejected tid ${tid} for process ${pid}: errno 3`,
      );
    } finally {
      error.mockRestore();
    }
  });

  it("terminates instead of substituting the leader for a pthread with no TID mapping", () => {
    const pid = 42;
    const memory = createSharedMemory();
    const mainChannel = createChannel(pid, memory);
    const threadChannel = createChannel(pid, memory, 256);
    const markSignaled = vi.fn(() => 0);
    const onExit = vi.fn();
    const worker = createWorkerHarness({
      kernel_mark_process_signaled: markSignaled,
    });
    worker.processes = new Map([[pid, {
      channels: [mainChannel, threadChannel],
      memory, source: memory,
    }]]);
    worker.channelTids = new Map();
    worker.hostReaped = new Set();
    worker.callbacks = { onExit };
    markPending(threadChannel);
    new DataView(memory.buffer, threadChannel.channelOffset).setUint32(
      CH_SYSCALL,
      ABI_SYSCALLS.SchedYield,
      true,
    );
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    const expected =
      `No kernel-validated TID for non-main channel ${threadChannel.channelOffset} ` +
      `of process ${pid}`;

    try {
      worker.handleSyscall(threadChannel);

      expect(markSignaled).toHaveBeenCalledWith(pid, 11, 0);
      expect(onExit).toHaveBeenCalledWith(pid, 139);
      expect(readCompletion(threadChannel)).toEqual({ retVal: -1, errVal: 4, status: CHANNEL_STATUS_COMPLETE });
      expect(new DataView(memory.buffer, threadChannel.channelOffset).getUint32(CH_SIG_SIGNUM, true)).toBe(9);
      expect(error).toHaveBeenCalledWith(
        `[handleSyscall] FATAL task binding error: ${expected}`,
      );
    } finally {
      error.mockRestore();
    }
  });

  it("still requests Worker teardown when recording a binding crash fails", async () => {
    const pid = 42;
    const tid = 101;
    const memory = createSharedMemory();
    const channel = createChannel(pid, memory);
    const transitionError = new Error("kernel crash transition failed");
    const onExit = vi.fn();
    const onKernelFatal = vi.fn();
    const markSignaled = vi.fn(() => {
      throw transitionError;
    });
    const worker = createWorkerHarness({
      kernel_mark_process_signaled: markSignaled,
      kernel_set_current_tid: vi.fn(() => -3),
    });
    worker.processes = new Map([[pid, { channels: [channel], memory, source: memory }]]);
    worker.channelTids = new Map([
      [`${pid}:${channel.channelOffset}`, tid],
    ]);
    worker.hostReaped = new Set();
    worker.callbacks = { onExit, onKernelFatal };
    markPending(channel);
    new DataView(memory.buffer, channel.channelOffset).setUint32(
      CH_SYSCALL,
      ABI_SYSCALLS.SchedYield,
      true,
    );
    const error = vi.spyOn(console, "error").mockImplementation(() => {});

    try {
      expect(() => worker.handleSyscall(channel))
        .toThrow(/kernel_mark_process_signaled failed/);
      await Promise.resolve();

      expect(markSignaled).toHaveBeenCalledWith(pid, 11, 0);
      expect(onExit).not.toHaveBeenCalled();
      expect(onKernelFatal).toHaveBeenCalledOnce();
      expect(channel.handling).toBe(true);
      expect(error).toHaveBeenCalledWith(
        "[handleSyscall] FATAL task binding error: " +
          `Kernel rejected tid ${tid} for process ${pid}: errno 3`,
      );
    } finally {
      error.mockRestore();
    }
  });

  it("retires stale pthread transport metadata when deactivating a zombie", () => {
    const pid = 42;
    const otherPid = 420;
    const memory = createSharedMemory();
    const otherMemory = createSharedMemory();
    const channel = createChannel(pid, memory);
    const otherChannel = createChannel(otherPid, otherMemory);
    const worker = createWorkerHarness({});
    worker.activeChannels = [channel, otherChannel];
    worker.channelTids = new Map([
      [`${pid}:0`, 1001],
      [`${otherPid}:0`, 2001],
    ]);
    worker.threadForkContexts = new Map([
      [`${pid}:0`, { fnPtr: 1, argPtr: 2 }],
      [`${otherPid}:0`, { fnPtr: 3, argPtr: 4 }],
    ]);
    worker.processes = new Map([
      [pid, { channels: [channel], memory, source: memory }],
      [otherPid, { channels: [otherChannel], memory: otherMemory, source: otherMemory }],
    ]);
    worker.execHandoffPids = new Set([pid]);
    worker.hostReaped = new Set([pid]);

    worker.deactivateProcess(pid);

    expect(Array.from(worker.channelTids.entries())).toEqual([
      [`${otherPid}:0`, 2001],
    ]);
    expect(Array.from(worker.threadForkContexts.entries())).toEqual([
      [`${otherPid}:0`, { fnPtr: 3, argPtr: 4 }],
    ]);
    expect(worker.processes.has(pid)).toBe(false);
    expect(worker.activeChannels).toEqual([otherChannel]);
  });

  it("host-observed crashes are marked in Rust before parent notification", () => {
    const calls: string[] = [];
    const markProcessSignaled = vi.fn(() => {
      calls.push("mark");
      return 0;
    });
    const worker = createWorkerHarness({
      kernel_mark_process_signaled: markProcessSignaled,
      kernel_get_parent_pid: vi.fn(() => 7),
      kernel_has_sa_nocldwait: vi.fn(() => 0),
    });
    worker.hostReaped = new Set();
    worker.sharedMappings = new Map([[42, new Map()]]);
    const sendSignalToProcess = vi.fn(() => calls.push("signal"));
    configureBoundaryHooks(worker, { sendSignalToProcess });

    worker.notifyHostProcessCrashed(42, 11);

    expect(markProcessSignaled).toHaveBeenCalledWith(42, 11, 0);
    // Route only: the kernel generated SIGCHLD when it recorded the death.
    expect(sendSignalToProcess).toHaveBeenCalledWith(7, SIGCHLD, false);
    expect(calls).toEqual(["mark", "signal"]);
    expect(worker.sharedMappings.has(42)).toBe(false);
  });

  it("does not publish a host crash when the kernel transition export is missing", () => {
    const worker = createWorkerHarness(
      {},
      4,
      createSharedMemory(),
      ["kernel_mark_process_signaled"],
    );
    worker.hostReaped = new Set();
    worker.stoppedPids = new Set([42]);
    worker.sharedMappings = new Map([[42, new Map()]]);

    let thrown: unknown;
    try {
      worker.notifyHostProcessCrashed(42, 11);
    } catch (error) {
      thrown = error;
    }
    expect((thrown as Error & { cause?: unknown }).cause).toEqual(
      expect.objectContaining({
        message:
          "Kernel missing required kernel_mark_process_signaled export",
      }),
    );

    expect(worker.hostReaped.has(42)).toBe(false);
    expect(worker.stoppedPids.has(42)).toBe(true);
    expect(worker.sharedMappings.has(42)).toBe(true);
  });

  it("does not publish a host crash rejected by the kernel", () => {
    const markProcessSignaled = vi.fn(() => -3);
    const worker = createWorkerHarness({
      kernel_mark_process_signaled: markProcessSignaled,
    });
    worker.hostReaped = new Set();
    worker.stoppedPids = new Set([42]);
    worker.sharedMappings = new Map([[42, new Map()]]);

    let thrown: unknown;
    try {
      worker.notifyHostProcessCrashed(42, 11);
    } catch (error) {
      thrown = error;
    }
    expect((thrown as Error & { cause?: unknown }).cause).toEqual(
      expect.objectContaining({
        message:
          "Kernel rejected signal-death transition for process 42: errno 3",
      }),
    );

    expect(markProcessSignaled).toHaveBeenCalledWith(42, 11, 0);
    expect(worker.hostReaped.has(42)).toBe(false);
    expect(worker.stoppedPids.has(42)).toBe(true);
    expect(worker.sharedMappings.has(42)).toBe(true);
  });

  it("marks a host crash reaped and releases shared state before parent notification", () => {
    const worker = createWorkerHarness({
      kernel_mark_process_signaled: vi.fn(() => 0),
      kernel_get_parent_pid: vi.fn(() => 7),
      kernel_has_sa_nocldwait: vi.fn(() => 0),
    });
    worker.hostReaped = new Set();
    worker.sharedMappings = new Map([[42, new Map()]]);
    const sendSignalToProcess = vi.fn(() => {
      expect(worker.hostReaped.has(42)).toBe(true);
      expect(worker.sharedMappings.has(42)).toBe(false);
    });
    configureBoundaryHooks(worker, { sendSignalToProcess });

    worker.notifyHostProcessCrashed(42, 11);

    expect(sendSignalToProcess).toHaveBeenCalledWith(7, SIGCHLD, false);
  });

  it("does not commit clean exit when the post-release check reports signal death", () => {
    const commitProcessExit = vi.fn();
    const onExit = vi.fn();
    const worker = createWorkerHarness({
      kernel_commit_process_exit: commitProcessExit,
      kernel_get_process_exit_signal: vi.fn(() => SIGTERM),
    });
    const memory = createSharedMemory();
    const channel = createChannel(42, memory);
    worker.processes = new Map([[42, { channels: [channel], memory, source: memory }]]);
    worker.hostReaped = new Set();
    worker.callbacks = { onExit };
    markPending(channel);

    dispatchLifecycleSyscall(
      worker,
      channel,
      ABI_SYSCALLS.ExitGroup,
      [0],
    );

    expect(worker.hostReaped.has(42)).toBe(true);
    expect(onExit).toHaveBeenCalledWith(42, 128 + SIGTERM);
    expect(commitProcessExit).not.toHaveBeenCalled();
    expect(readCompletion(channel)).toEqual({ retVal: 0, errVal: 0, status: CHANNEL_STATUS_COMPLETE });
  });

  it("fails closed when Rust returns a different committed exit status", () => {
    const pid = 42;
    const memory = createSharedMemory();
    const channel = createChannel(pid, memory);
    const onExit = vi.fn();
    const worker = createWorkerHarness({
      kernel_commit_process_exit: vi.fn(() => 6),
      kernel_get_process_state: vi.fn(() => PROCESS_STATE_EXITED),
    });
    worker.processes = new Map([[pid, { channels: [channel], memory, source: memory }]]);
    worker.hostReaped = new Set();
    worker.callbacks = { onExit };
    markPending(channel);
    let thrown: unknown;
    try {
      dispatchLifecycleSyscall(
        worker,
        channel,
        ABI_SYSCALLS.ExitGroup,
        [7],
      );
    } catch (error) {
      thrown = error;
    }
    expect(thrown).toBeInstanceOf(Error);
    expect((thrown as Error & { cause?: unknown }).cause).toEqual(
      expect.objectContaining({
        message:
          `kernel committed exit status 6 for process ${pid}; expected 7`,
      }),
    );

    expect(worker.hostReaped.has(pid)).toBe(false);
    expect(onExit).not.toHaveBeenCalled();
    expect(readStatus(channel)).toBe(CHANNEL_STATUS_PENDING);
  });

  it("uses the explicit termination signal instead of classifying high exit codes", () => {
    const kernelMemory = createSharedMemory();
    const exitSignals = new Map([[42, 0], [43, 15]]);
    const handleChannel = successfulKernelHandle(kernelMemory);
    const onExit = vi.fn();
    const worker = createWorkerHarness({
      kernel_handle_channel: handleChannel,
      kernel_get_process_exit_signal: vi.fn((pid: number) => exitSignals.get(pid) ?? -1),
    }, 4, kernelMemory);
    const normalMemory = createSharedMemory();
    const signaledMemory = createSharedMemory();
    const normalChannel = createChannel(42, normalMemory);
    const signaledChannel = createChannel(43, signaledMemory);
    worker.processes = new Map([
      [42, { channels: [normalChannel], memory: normalMemory, source: normalMemory }],
      [43, { channels: [signaledChannel], memory: signaledMemory, source: signaledMemory }],
    ]);
    worker.hostReaped = new Set();
    worker.callbacks = { onExit };
    markPending(normalChannel);

    dispatchLifecycleSyscall(
      worker,
      normalChannel,
      ABI_SYSCALLS.Kill,
      [43, SIGTERM],
    );

    expect(worker.hostReaped.has(42)).toBe(false);
    expect(worker.hostReaped.has(43)).toBe(true);
    expect(onExit).toHaveBeenCalledOnce();
    expect(onExit).toHaveBeenCalledWith(43, 128 + SIGTERM);
  });

  // The kernel announces a child's exit itself (SIGCHLD, or the SA_NOCLDWAIT
  // auto-reap) when it records it; the host only drains (which runs that
  // announcement) and then routes the already-pending signal to the parent's
  // host-owned waits, generating nothing.
  it("host exit notification drains and routes without generating SIGCHLD", () => {
    const calls: string[] = [];
    const drainWakeups = vi.fn(() => {
      calls.push("drain");
      return 0;
    });
    const worker = createWorkerHarness({
      kernel_mark_process_signaled: vi.fn(() => 0),
      kernel_get_parent_pid: vi.fn(() => 7),
      kernel_drain_wakeup_events: drainWakeups,
    });
    worker.hostReaped = new Set();
    worker.sharedMappings = new Map();
    const sendSignalToProcess = vi.fn(() => calls.push("route"));
    configureBoundaryHooks(worker, { sendSignalToProcess });

    worker.notifyHostProcessCrashed(42, 11);

    expect(sendSignalToProcess).toHaveBeenCalledWith(7, SIGCHLD, false);
    expect(calls.lastIndexOf("drain")).toBeLessThan(calls.indexOf("route"));
  });

  it("thread exit asks the kernel to perform the clear-tid wakeup", () => {
    const memory = createSharedMemory();
    const ctidPtr = 2048;
    new DataView(memory.buffer).setInt32(ctidPtr, 123, true);

    const mainChannel = createChannel(10, memory, 0);
    const threadChannel = createChannel(10, memory, 1024);
    const kernelThreadExit = vi.fn(() => BigInt(ctidPtr));
    const worker = createWorkerHarness({
      kernel_thread_exit: kernelThreadExit,
    });
    worker.processes = new Map([
      [10, {
        pid: 10,
        memory, source: memory,
        channels: [mainChannel, threadChannel],
        ptrWidth: 4,
      }],
    ]);
    worker.activeChannels = [mainChannel, threadChannel];
    worker.channelTids = new Map([["10:1024", 77]]);
    worker.threadForkContexts = new Map([["10:1024", { fnPtr: 1, argPtr: 2 }]]);
    worker.finalizeThreadExit(10, 77, threadChannel.channelOffset);

    // `1`: this thread really ran, so the kernel stores 0 at the clear-TID
    // word and wakes a joiner parked in its futex queue. The host writes
    // nothing itself; this mocked kernel does not store either.
    expect(kernelThreadExit).toHaveBeenCalledWith(10, 77, 1);
    expect(new DataView(memory.buffer).getInt32(ctidPtr, true)).toBe(123);
    expect(worker.processes.get(10).channels).toEqual([mainChannel]);
    expect(worker.activeChannels).toEqual([mainChannel]);
    expect(worker.channelTids.has("10:1024")).toBe(false);
    expect(worker.threadForkContexts.has("10:1024")).toBe(false);
  });

  it.each([
    ["wasm32", 4],
    ["wasm64", 8],
  ] as const)(
    "%s captures Rust-owned timer cleanup before parent notification",
    (_name, kernelPtrWidth) => {
      const pid = 42;
      const kernelMemory = createSharedMemory();
      const calls: string[] = [];
      const takeTimerCleanup = vi.fn((
        _pid: number,
        outPtr: number | bigint,
        outCapacity: number,
      ) => {
        calls.push("take-timers");
        const view = new DataView(kernelMemory.buffer);
        view.setUint32(Number(outPtr), 1, true);
        view.setUint32(Number(outPtr) + 4, 2, true);
        view.setUint32(Number(outPtr) + 8, 4, true);
        view.setUint32(Number(outPtr) + 12, 9, true);
        return outCapacity >= 16 ? 2 : -22;
      });
      const worker = createWorkerHarness({
        kernel_get_parent_pid: vi.fn(() => 7),
        kernel_has_sa_nocldwait: vi.fn(() => 0),
        kernel_mark_process_signaled: vi.fn(() => 0),
        kernel_take_process_timer_cleanup: takeTimerCleanup,
      }, kernelPtrWidth, kernelMemory);
      worker.hostReaped = new Set();
      worker.sharedMappings = new Map();
      const alarm = setTimeout(() => {}, 60_000);
      const firstTimeout = setTimeout(() => {}, 60_000);
      const secondTimeout = setTimeout(() => {}, 60_000);
      const secondInterval = setInterval(() => {}, 60_000);
      const otherTimeout = setTimeout(() => {}, 60_000);
      worker.alarmTimers = new Map([[pid, alarm]]);
      worker.posixTimers = new Map([
        [`${pid}:4`, { timeout: firstTimeout, signo: 10 }],
        [`${pid}:9`, {
          timeout: secondTimeout,
          interval: secondInterval,
          signo: 12,
        }],
        ["99:4", { timeout: otherTimeout, signo: 10 }],
      ]);
      configureBoundaryHooks(worker, {
        sendSignalToProcess: vi.fn(() => calls.push("notify-parent")),
      });

      try {
        worker.notifyHostProcessCrashed(pid, 11);

        expect(calls).toEqual(["take-timers", "notify-parent"]);
        expect(takeTimerCleanup).toHaveBeenCalledWith(
          pid,
          kernelPtrWidth === 8 ? 128n : 128,
          CH_TOTAL_SIZE,
        );
        expect(worker.alarmTimers.has(pid)).toBe(false);
        expect(worker.posixTimers.has(`${pid}:4`)).toBe(false);
        expect(worker.posixTimers.has(`${pid}:9`)).toBe(false);
        expect(worker.posixTimers.has("99:4")).toBe(true);
      } finally {
        clearTimeout(alarm);
        clearTimeout(firstTimeout);
        clearTimeout(secondTimeout);
        clearInterval(secondInterval);
        clearTimeout(otherTimeout);
      }
    },
  );

  it.each([
    ["wasm32", 4],
    ["wasm64", 8],
  ] as const)(
    "%s TCP listener target selection uses Rust-owned process policy",
    (_name, kernelPtrWidth) => {
      const kernelMemory = createSharedMemory();
      const pickTarget = vi.fn((
        _port: number,
        _excludePid: number,
        outPtr: number | bigint,
        outCapacity: number,
      ) => {
        if (outCapacity !== 8) return -22;
        const view = new DataView(kernelMemory.buffer);
        view.setUint32(Number(outPtr), 44, true);
        view.setInt32(Number(outPtr) + 4, 7, true);
        return 1;
      });
      const worker = createWorkerHarness({
        kernel_pick_tcp_listener_target: pickTarget,
      }, kernelPtrWidth, kernelMemory);
      // The host mirror is deliberately contradictory. Process/fd selection
      // comes from Rust; JS retains this map only for bridge resources.
      worker.tcpListenerTargets = new Map([[8080, [{ pid: 1, fd: 3 }]]]);

      expect(worker.pickListenerTarget(8080)).toEqual({ pid: 44, fd: 7 });
      expect(pickTarget).toHaveBeenCalledWith(
        8080,
        0,
        kernelPtrWidth === 8 ? 128n : 128,
        8,
      );
    },
  );
});

function createWorkerHarness(
  exports: Record<string, unknown> = {},
  kernelPtrWidth: 4 | 8 = 4,
  kernelMemory = createSharedMemory(),
  excludedExports: readonly string[] = [],
): any {
  const gate = new KernelEntryGate();
  const implementations = {
    kernel_dequeue_signal: vi.fn(() => 0),
    kernel_drain_wakeup_events: vi.fn(() => 0),
    kernel_get_parent_pid: vi.fn(() => 0),
    kernel_generate_host_signal: vi.fn(() => 0),
    kernel_get_process_exit_signal: vi.fn(() => -1),
    kernel_get_process_state: vi.fn(() => PROCESS_STATE_RUNNING),
    kernel_mark_process_signaled: vi.fn(() => 0),
    // EAGAIN asks whether persistent journal pressure caused it. These
    // lifecycle fixtures model no journal, so no compaction is requested.
    kernel_rootfs_take_compaction_request: vi.fn(() => 0),
    kernel_set_current_tid: vi.fn(() => 0),
    kernel_take_process_timer_cleanup: vi.fn((
      _pid: number,
      outPtr: number | bigint,
      outCapacity: number,
    ) => {
      if (outCapacity < 12) return -22;
      const view = new DataView(kernelMemory.buffer);
      view.setUint32(Number(outPtr), 0, true);
      view.setUint32(Number(outPtr) + 4, 0, true);
      return 0;
    }),
    ...exports,
  };
  const rawInstance = createKernelScratchTestInstance(
    kernelPtrWidth,
    kernelMemory,
    () => implementations,
    () => kernelPtrWidth === 8 ? 128n : 128,
    4,
    undefined,
    excludedExports,
  );
  const kernelInstance = createKernelEntryGatedInstance(rawInstance, gate);
  const worker = Object.assign(createCentralizedKernelWorkerTestDouble(), {
    processes: new Map(),
    channelTids: new Map(),
    pendingCancels: new Set(),
    deferredProcessWorkerStarts: new Map(),
  });
  installKernelWorkerTestScratch(
    worker,
    kernelMemory,
    128,
    kernelPtrWidth,
    {
      boundInstance: kernelInstance,
      gate,
    },
  );
  return worker;
}

function createSharedMemory(): WebAssembly.Memory {
  return new WebAssembly.Memory({
    initial: 2,
    maximum: 2,
    shared: true,
  });
}

function createChannel(pid: number, memory: WebAssembly.Memory, channelOffset = 0): any {
  return {
    source: memory,
    pid,
    memory,
    channelOffset,
    i32View: new Int32Array(memory.buffer, channelOffset),
    consecutiveSyscalls: 0,
  };
}

function registerMainChannel(worker: any, channel: any): any {
  worker.processes.set(channel.pid, {
    pid: channel.pid,
    memory: channel.memory, source: channel.source,
    channels: [channel],
  });
  return channel;
}

function configureBoundaryHooks(
  worker: any,
  hooks: Record<string, unknown>,
): void {
  worker.testAuthority.configureScratchBoundaryHooksForTest(hooks);
}

function observeMarshalledCompletions(worker: any): ReturnType<typeof vi.fn> {
  const completion = vi.fn();
  configureBoundaryHooks(worker, {
    completeChannel: (
      channel: unknown,
      syscallNr: number,
      origArgs: number[],
      argDescs: unknown,
      retVal: number,
      errVal: number,
    ) => {
      completion(
        channel,
        syscallNr,
        origArgs,
        argDescs,
        retVal,
        errVal,
      );
    },
  });
  return completion;
}

function observeRelisten(worker: any): ReturnType<typeof vi.fn> {
  const relisten = vi.fn();
  configureBoundaryHooks(worker, { relistenChannel: relisten });
  return relisten;
}

function dispatchLifecycleSyscall(
  worker: any,
  channel: any,
  syscallNr: number,
  args: readonly (number | bigint)[],
  cancellationPoint = false,
  cancellationWakeAllowed = cancellationPoint,
): void {
  const view = new DataView(
    channel.memory.buffer,
    channel.channelOffset,
  );
  view.setUint32(CH_SYSCALL, syscallNr, true);
  view.setUint32(
    CH_REQUEST_FLAGS,
    (cancellationPoint
      ? CHANNEL_REQUEST_FLAG_CANCELLATION_POINT
      : 0)
      | (cancellationWakeAllowed
        ? CHANNEL_REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED
        : 0),
    true,
  );
  for (let index = 0; index < 6; index++) {
    view.setBigInt64(
      CH_ARGS + index * CH_ARG_SIZE,
      BigInt(args[index] ?? 0),
      true,
    );
  }
  worker.testAuthority.dispatchScratchBoundarySyscallForTest(channel);
}

function syscallArgs(...args: number[]): number[] {
  return Array.from({ length: 6 }, (_, index) => args[index] ?? 0);
}

function readCompletion(channel: any): {
  retVal: number;
  errVal: number;
  status: number;
} {
  const view = new DataView(
    channel.memory.buffer,
    channel.channelOffset,
  );
  return {
    retVal: Number(view.getBigInt64(CH_RETURN, true)),
    errVal: view.getUint32(CH_ERRNO, true),
    status: view.getUint32(CH_STATUS, true),
  };
}

async function drainLifecycleGate(): Promise<void> {
  // Resume publication is a protocol transaction that starts only after the
  // exact kernel-entry scope is revoked.
  for (let turn = 0; turn < 24; turn++) {
    await Promise.resolve();
  }
}

function successfulKernelHandle(
  memory: WebAssembly.Memory,
  observeRequest?: (view: DataView) => void,
): ReturnType<typeof vi.fn> {
  return vi.fn((channelPtr: number | bigint) => {
    const view = new DataView(memory.buffer, Number(channelPtr));
    observeRequest?.(view);
    view.setBigInt64(CH_RETURN, 0n, true);
    view.setUint32(CH_ERRNO, 0, true);
    return 0;
  });
}


function writeWakeEvent(
  memory: WebAssembly.Memory,
  ptr: number,
  index: number,
  wakeIdx: number,
  wakeType: number,
): void {
  const offset = ptr + index * WAKEUP_EVENT_RECORD_BYTES;
  const view = new DataView(memory.buffer);
  view.setUint32(offset + WAKEUP_EVENT_FIELDS.idx.offset, wakeIdx, true);
  view.setUint16(offset + WAKEUP_EVENT_FIELDS.wakeType.offset, wakeType, true);
}

function markPending(channel: any): void {
  Atomics.store(
    new Int32Array(channel.memory.buffer, channel.channelOffset),
    CH_STATUS / 4,
    CHANNEL_STATUS_PENDING,
  );
}

function readStatus(channel: any): number {
  return Atomics.load(
    new Int32Array(channel.memory.buffer, channel.channelOffset),
    CH_STATUS / 4,
  );
}
