import { readFileSync } from "node:fs";

import { afterEach, describe, expect, it, vi } from "vitest";

import { createCentralizedKernelWorkerTestDouble } from "../src/kernel-worker";
import {
  ABI_SYSCALLS,
  CHANNEL_STATUS_COMPLETE,
  CHANNEL_STATUS_PENDING,
  CH_ARGS,
  CH_ARG_SIZE,
  CH_ERRNO,
  CH_REQUEST_FLAGS,
  CH_RETURN,
  CH_STATUS,
  CH_SYSCALL,
  CHANNEL_REQUEST_FLAG_CANCELLATION_POINT,
  CHANNEL_REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED,
  KERNEL_WAIT_PARKED_ERRNO,
  WAIT_COMPLETION_FIELDS,
  WAIT_COMPLETION_FLAGS,
  WAKEUP_EVENT_FIELDS,
  WAKEUP_EVENT_TYPES,
} from "../src/generated/abi";
import { installKernelWorkerTestScratch } from "./kernel-worker-test-scratch";

const EAGAIN = 11;
const EINTR = 4;
const ESRCH = 3;
const SIGUSR1 = 10;
const WIDTHS = [
  ["wasm32", 4],
  ["wasm64", 8],
] as const;
const KERNEL_WORKER_SOURCE = readFileSync(
  new URL("../src/kernel-worker.ts", import.meta.url),
  "utf8",
);
const BLOCKED_RETRY_SOURCE = readFileSync(
  new URL("../../crates/runtime-core/src/blocked_retry.rs", import.meta.url),
  "utf8",
);
const SYSCALL_RESTART_SOURCE = readFileSync(
  new URL("../../crates/runtime-core/src/syscall_restart.rs", import.meta.url),
  "utf8",
);
const SYSCALL_SUBMIT_SOURCE = readFileSync(
  new URL("../../crates/syscall-submit/src/main.rs", import.meta.url),
  "utf8",
);
const CHANNEL_SYSCALL_SOURCE = readFileSync(
  new URL("../../libc/glue/channel_syscall.c", import.meta.url),
  "utf8",
);
// The cancellation checks every cancellation point links live in
// syscall_cp.c, apart from pthread_cancel itself (see that file).
const SYSCALL_CP_SOURCE = readFileSync(
  new URL(
    "../../libc/musl-overlay/src/thread/wasm32posix/syscall_cp.c",
    import.meta.url,
  ),
  "utf8",
);
const RUST_TARGETED_RETRY_OPERATIONS = [
  "Accept",
  "Connect",
  "CopyFileRange",
  "Fcntl",
  "FileMetadata",
  "Flock",
  "MqReceive",
  "MqSend",
  "MsgReceive",
  "MsgSend",
  "Pread",
  "Pwrite",
  "Read",
  "Recv",
  "Recvfrom",
  "Recvmsg",
  "Semop",
  "Send",
  "Sendfile",
  "Sendmsg",
  "Sendto",
  "Splice",
  "Write",
] as const;

interface RetryHarness {
  readonly worker: Record<string, any>;
  readonly channel: Record<string, any>;
  readonly channels: readonly Record<string, any>[];
  readonly processMemory: WebAssembly.Memory;
  readonly processBytes: Uint8Array;
  readonly kernelBytes: Uint8Array;
  readonly kernelExports: Record<string, unknown>;
  readonly scratchOffset: number;
  readonly relistenChannel: ReturnType<typeof vi.fn>;
  readonly onKernelFatal: ReturnType<typeof vi.fn>;
}

function sharedMemory(pages = 8, maximumPages = pages): WebAssembly.Memory {
  return new WebAssembly.Memory({
    initial: pages,
    maximum: maximumPages,
    shared: true,
  });
}

function createRetryHarness(
  pointerWidth: 4 | 8,
  options: {
    readonly channelOffsets?: readonly number[];
    readonly maximumProcessPages?: number;
    readonly combinedRecordCompletion?: boolean;
  } = {},
): RetryHarness {
  const pid = 41;
  const scratchOffset = 4096;
  const channelOffsets = options.channelOffsets ?? [6 * 65_536];
  const kernelMemory = new WebAssembly.Memory({
    initial: 4,
    maximum: 4,
  });
  const processMemory = sharedMemory(
    8,
    options.maximumProcessPages ?? 8,
  );
  const kernelBytes = new Uint8Array(kernelMemory.buffer);
  const processBytes = new Uint8Array(processMemory.buffer);
  const kernelExports: Record<string, unknown> = {
    kernel_dequeue_signal: () => 0,
    kernel_get_fd_accept_wake_idx: vi.fn(() => -1),
    kernel_get_fd_pipe_idx: vi.fn(() => -1),
    // Process registration binds to the Rust image generation (b746c31c64).
    kernel_get_process_exec_generation: (_pid: number, pointer: number | bigint) => {
      new DataView(kernelMemory.buffer).setBigUint64(Number(pointer), 1n, true);
      return 8;
    },
    kernel_get_process_exit_signal: () => -1,
    kernel_get_process_state: () => 0,
    kernel_get_socket_timeout_ms: vi.fn(() => 0n),
    kernel_generate_host_signal: () => 0,
    kernel_handle_channel: () => 0,
    kernel_handle_channel_record: () => 0,
    kernel_is_fd_nonblock: () => 0,
    kernel_hold_if_stopped: () => 0n,
    kernel_set_current_tid: () => 0,
    kernel_signal_suppress_restart: vi.fn(() => 0),
    kernel_trace_syscall: () => undefined,
    // Kernel-owned waits (wait_park): no park decides anything unless a test
    // says so.
    kernel_drain_wait_completions: vi.fn(() => 0),
    kernel_drain_wakeup_events: vi.fn(() => 0),
    kernel_wait_next_timeout_ns: vi.fn(() => -1n),
  };
  if (options.combinedRecordCompletion) kernelExports.kernel_handle_channel_record_complete = () => 0;
  const onKernelFatal = vi.fn();
  const worker = createCentralizedKernelWorkerTestDouble({
    callbacks: { onKernelFatal },
  }) as unknown as Record<string, any>;
  installKernelWorkerTestScratch(
    worker,
    kernelMemory,
    scratchOffset,
    pointerWidth,
    {
      kernelExports,
      kernelExportNames: Object.keys(kernelExports),
    },
  );
  const relistenChannel = vi.fn();
  worker.testAuthority.configureScratchBoundaryHooksForTest({
    relistenChannel,
  });
  const channels =
    worker.testAuthority.replaceProcessRegistrationForLifecycleTest({
      pid,
      memory: processMemory,
      channelOffsets,
      pointerWidth,
    });
  const channel = channels[0]!;

  return {
    worker,
    channel,
    channels,
    processMemory,
    processBytes,
    kernelBytes,
    kernelExports,
    scratchOffset,
    relistenChannel,
    onKernelFatal,
  };
}

function writeRequest(
  harness: RetryHarness,
  syscall: number,
  args: readonly bigint[],
  channel = harness.channel,
  cancellationPoint = false,
  cancellationWakeAllowed = cancellationPoint,
): void {
  const view = new DataView(
    harness.processMemory.buffer,
    channel.channelOffset,
  );
  view.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
  view.setUint32(CH_SYSCALL, syscall, true);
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
  view.setBigInt64(CH_RETURN, 0n, true);
  view.setUint32(CH_ERRNO, 0, true);
  for (let index = 0; index < 6; index++) {
    view.setBigInt64(CH_ARGS + index * CH_ARG_SIZE, args[index] ?? 0n, true);
  }
}

function requestStatus(
  harness: RetryHarness,
  channel = harness.channel,
): number {
  return new DataView(
    harness.processMemory.buffer,
    channel.channelOffset,
  ).getUint32(CH_STATUS, true);
}

function requestResult(
  harness: RetryHarness,
  channel = harness.channel,
): {
  readonly status: number;
  readonly returnValue: number;
  readonly errno: number;
} {
  const view = new DataView(
    harness.processMemory.buffer,
    channel.channelOffset,
  );
  return {
    status: view.getUint32(CH_STATUS, true),
    returnValue: Number(view.getBigInt64(CH_RETURN, true)),
    errno: view.getUint32(CH_ERRNO, true),
  };
}

function kernelView(
  harness: RetryHarness,
  rawPointer: number | bigint,
): DataView {
  return new DataView(harness.kernelBytes.buffer, Number(rawPointer));
}

function kernelArg(view: DataView, index: number): bigint {
  return view.getBigInt64(CH_ARGS + index * CH_ARG_SIZE, true);
}

function publishKernelResult(
  view: DataView,
  returnValue: number,
  errno: number,
): void {
  view.setBigInt64(CH_RETURN, BigInt(returnValue), true);
  view.setUint32(CH_ERRNO, errno, true);
}

describe("blocking retry snapshot contract", () => {
  it("publishes call-site cancellation identity before PENDING and consumes it once", () => {
    // libc writes the request header, then hands the channel to the syscall
    // submit module, whose PENDING store publishes it (crates/syscall-submit).
    const requestPublish = CHANNEL_SYSCALL_SOURCE.match(
      /restart_wait_syscall:[\s\S]*?__kandelo_syscall_submit_v2\(/,
    )?.[0];
    expect(requestPublish, "libc request publication").toBeDefined();
    expect(SYSCALL_SUBMIT_SOURCE).toContain(
      "word.store(PENDING, Ordering::SeqCst);",
    );
    const flagWrite = requestPublish!.indexOf(
      "*(uint32_t *)(uintptr_t)(base + CH_REQUEST_FLAGS) = request_flags",
    );
    const wakeAuthority = requestPublish!.indexOf(
      "__syscall_cp_cancel_wake_allowed()",
    );
    const pendingWrite = requestPublish!.indexOf("__kandelo_syscall_submit_v2(");
    expect(wakeAuthority).toBeGreaterThanOrEqual(0);
    expect(flagWrite).toBeGreaterThanOrEqual(0);
    expect(flagWrite).toBeGreaterThan(wakeAuthority);
    expect(pendingWrite).toBeGreaterThan(flagWrite);
    expect(CHANNEL_SYSCALL_SOURCE).toContain(
      "return __do_syscall_impl(n, a1, a2, a3, a4, a5, a6, 0, 0u);",
    );
    expect(CHANNEL_SYSCALL_SOURCE).toContain(
      "long r = __do_syscall_impl(n, a1, a2, a3, a4, a5, a6, 1, 0u);",
    );
    expect(CHANNEL_SYSCALL_SOURCE).toContain(
      "CH_REQUEST_FLAG_DEFER_SIGNAL_DELIVERY",
    );
    expect(CHANNEL_SYSCALL_SOURCE).toContain(
      "request_flags |= CH_REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED",
    );
    expect(CHANNEL_SYSCALL_SOURCE).not.toContain(
      "__syscall_cp_cancel_pending_disabled",
    );
    expect(CHANNEL_SYSCALL_SOURCE).not.toMatch(
      /n == SYS_OPEN\s*\|\|\s*n == SYS_OPENAT/,
    );
    expect(SYSCALL_CP_SOURCE).toContain(
      "hidden int __syscall_cp_cancel_wake_allowed(void)",
    );
    expect(SYSCALL_CP_SOURCE).toContain(
      "self->canceldisable != PTHREAD_CANCEL_DISABLE",
    );

    const hostCaptureStart = KERNEL_WORKER_SOURCE.indexOf(
      "  #captureChannelRequest(\n    channel: ChannelInfo,",
    );
    const hostCaptureEnd = KERNEL_WORKER_SOURCE.indexOf(
      "\n  /** Fail closed",
      hostCaptureStart,
    );
    expect(hostCaptureStart, "host request-identity capture start")
      .toBeGreaterThanOrEqual(0);
    expect(hostCaptureEnd, "host request-identity capture end")
      .toBeGreaterThan(hostCaptureStart);
    const hostCapture = KERNEL_WORKER_SOURCE.slice(
      hostCaptureStart,
      hostCaptureEnd,
    );
    const read = hostCapture.indexOf(
      "processView.getUint32(CH_REQUEST_FLAGS, true)",
    );
    const clear = hostCapture.indexOf(
      "processView.setUint32(CH_REQUEST_FLAGS, 0, true)",
    );
    const freeze = hostCapture.indexOf(
      "const request = Object.freeze",
    );
    expect(read).toBeGreaterThanOrEqual(0);
    expect(clear).toBeGreaterThan(read);
    expect(freeze).toBeGreaterThan(clear);
    expect(hostCapture).toMatch(
      /requestFlags\s*& CHANNEL_REQUEST_FLAG_CANCELLATION_POINT/,
    );
    expect(hostCapture).toMatch(
      /requestFlags\s*& CHANNEL_REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED/,
    );
    expect(hostCapture).toContain(
      "requestFlags & ~CHANNEL_REQUEST_FLAGS_KNOWN_MASK",
    );
    expect(hostCapture).toContain(
      "cancellationWakeAllowed && !cancellationPoint",
    );
  });

  it("keeps Rust retry-operation families on the reviewed host snapshot allowlist", () => {
    const operationEnum = BLOCKED_RETRY_SOURCE.match(
      /enum BlockingRetryOperation\s*\{([\s\S]*?)\n\}/,
    )?.[1];
    expect(operationEnum, "BlockingRetryOperation enum").toBeDefined();
    const operations = Array.from(
      operationEnum!.matchAll(/^\s{4}([A-Z][A-Za-z0-9]*),\s*$/gm),
      (match) => match[1],
    ).sort();
    expect(operations).toEqual(RUST_TARGETED_RETRY_OPERATIONS);
  });

  it("keeps token zero exclusive to reviewed namespace and readiness snapshots", () => {
    const hostOnlyClassifier = BLOCKED_RETRY_SOURCE.match(
      /fn is_explicit_host_only_snapshot_syscall\(syscall: u32\) -> bool \{([\s\S]*?)\n\}/,
    )?.[1];
    expect(
      hostOnlyClassifier,
      "explicit host-only snapshot classifier",
    ).toBeDefined();
    const hostOnlyFamilies = Array.from(
      hostOnlyClassifier!.matchAll(
        /syscall == ((?:Syscall::[A-Za-z0-9_]+ as u32)|(?:extended_syscalls::SYS_[A-Z0-9_]+))/g,
      ),
      (match) => match[1],
    ).sort();
    expect(hostOnlyFamilies).toEqual([
      "Syscall::Chmod as u32",
      "Syscall::Chown as u32",
      "Syscall::Fchmodat as u32",
      "Syscall::Fchownat as u32",
      "Syscall::Link as u32",
      "Syscall::Linkat as u32",
      "Syscall::Mkdir as u32",
      "Syscall::Mkdirat as u32",
      "Syscall::Open as u32",
      "Syscall::Openat as u32",
      "Syscall::Poll as u32",
      "Syscall::Rename as u32",
      "Syscall::Renameat as u32",
      "Syscall::Rmdir as u32",
      "Syscall::Select as u32",
      "Syscall::Symlink as u32",
      "Syscall::Symlinkat as u32",
      "Syscall::Truncate as u32",
      "Syscall::Unlink as u32",
      "Syscall::Unlinkat as u32",
      "Syscall::Utimensat as u32",
      "extended_syscalls::SYS_FCHMODAT2",
      "extended_syscalls::SYS_MKNOD",
      "extended_syscalls::SYS_MKNODAT",
      "extended_syscalls::SYS_PPOLL",
      "extended_syscalls::SYS_PSELECT6",
      "extended_syscalls::SYS_RENAMEAT2",
    ]);

    const fromSyscall = BLOCKED_RETRY_SOURCE.match(
      /pub fn from_syscall\(syscall: u32\) -> Result<Self, Errno> \{([\s\S]*?)\n    \}/,
    )?.[1];
    expect(fromSyscall, "BlockingRetryOperation::from_syscall").toBeDefined();
    const targetedFamilies = Array.from(
      fromSyscall!.matchAll(/Ok\(Self::([A-Z][A-Za-z0-9]*)\)/g),
      (match) => match[1],
    ).sort();
    expect(Array.from(new Set(targetedFamilies))).toEqual(
      RUST_TARGETED_RETRY_OPERATIONS,
    );
    expect(fromSyscall).toContain("_ => Err(Errno::EINVAL)");
  });

  it("keeps caught-handler restart policy on the reviewed syscall allowlist", () => {
    // The kernel decides SA_RESTART for every program; libc carries no
    // restart table of its own. psync's semaphore waits restart too, by
    // extension request rather than syscall number.
    const kernelTable = SYSCALL_RESTART_SOURCE.match(
      /pub fn restartable_after_handler\([\s\S]*?\n\}\n/,
    )?.[0];
    expect(kernelTable, "restartable_after_handler table").toBeDefined();
    expect(CHANNEL_SYSCALL_SOURCE).not.toContain(
      "kandelo_should_restart_after_handler",
    );

    const kernelCases = Array.from(
      kernelTable!.matchAll(/\b(?:Syscall::([A-Z][A-Za-z0-9]*)|ext::SYS_([A-Z0-9_]+))\b/g),
      (match) => (match[1] ?? match[2]!).toLowerCase(),
    ).sort();
    expect(kernelCases).toEqual([
      "accept",
      "accept4",
      "fcntl",
      "flock",
      "futex",
      "ioctl",
      "mq_timedreceive",
      "mq_timedsend",
      "open",
      "openat",
      "ppoll",
      "pread",
      "preadv",
      "preadv2",
      "pwrite",
      "pwritev",
      "pwritev2",
      "read",
      "readv",
      "recv",
      "recvfrom",
      "recvmsg",
      "send",
      "sendmsg",
      "sendto",
      "wait4",
      "waitid",
      "write",
      "writev",
    ]);
    expect(kernelTable).toContain("extension_requests::PSYNC_V1");

    // WHY: these operations expose EINTR after a caught handler even when the
    // action has SA_RESTART. An accidental broad case would reset a deadline,
    // hide an interrupted readiness wait, hide the EINTR POSIX requires from a
    // connect whose handshake continues, or repeat an operation whose partial
    // progress cannot be reconstructed by the host. The argument-dependent
    // cases (fcntl, flock, futex, ioctl, psync) are checked by the unit tests
    // beside the table.
    for (const syscall of [
      "connect",
      "poll",
      "select",
      "pselect6",
      "epoll_wait",
      "epoll_pwait",
      "rt_sigtimedwait",
      "sigsuspend",
      "pause",
      "nanosleep",
      "clock_nanosleep",
      "msgrcv",
      "msgsnd",
      "semop",
      "sendfile",
      "copy_file_range",
      "splice",
    ]) {
      expect(kernelCases).not.toContain(syscall);
    }
  });
});

afterEach(() => {
  vi.clearAllTimers();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe("remaining pointer-bearing blocking retry snapshots", () => {
  it.each(WIDTHS)(
    "%s publishes a kernel wait decision only into the park it names",
    async (_name, pointerWidth) => {
      // Invariant 1 of wait_queue.rs: a completion carries the park
      // generation, and a record for any other generation -- a park this
      // channel no longer holds -- must never complete the request.
      const harness = createRetryHarness(pointerWidth);
      writeRequest(harness, ABI_SYSCALLS.Futex, [0x1000n, 0n, 0n, 0n, 0n, 0n]);
      harness.kernelExports.kernel_handle_channel = vi.fn(
        (rawPointer: number | bigint) => {
          publishKernelResult(
            kernelView(harness, rawPointer),
            9,
            KERNEL_WAIT_PARKED_ERRNO,
          );
          return 0;
        },
      );
      let recordGeneration = 8;
      const decide = (): void => {
        harness.kernelExports.kernel_drain_wait_completions = vi.fn(
          (rawPointer: number | bigint) => {
            harness.kernelExports.kernel_drain_wait_completions = vi.fn(() => 0);
            const view = kernelView(harness, rawPointer);
            const F = WAIT_COMPLETION_FIELDS;
            view.setBigUint64(F.generation.offset, BigInt(recordGeneration), true);
            view.setUint32(F.pid.offset, harness.channel.pid, true);
            view.setUint32(F.tid.offset, harness.channel.pid, true);
            view.setInt32(F.value.offset, 0, true);
            view.setUint32(F.flags.offset, 0, true);
            return 1;
          },
        );
      };

      decide();
      harness.worker.handleSyscall(harness.channel);
      expect(requestStatus(harness), "a stale generation").toBe(
        CHANNEL_STATUS_PENDING,
      );

      // The kernel announces the real decision on the wake-event stream.
      recordGeneration = 9;
      decide();
      harness.kernelExports.kernel_drain_wakeup_events = vi.fn(
        (rawPointer: number | bigint) => {
          harness.kernelExports.kernel_drain_wakeup_events = vi.fn(() => 0);
          const view = kernelView(harness, rawPointer);
          view.setUint32(WAKEUP_EVENT_FIELDS.idx.offset, 0, true);
          view.setUint16(
            WAKEUP_EVENT_FIELDS.wakeType.offset,
            WAKEUP_EVENT_TYPES.waitComplete,
            true,
          );
          return 1;
        },
      );
      harness.worker.drainAndProcessWakeupEvents();
      await Promise.resolve();
      expect(requestResult(harness), "the parked generation").toEqual({
        status: CHANNEL_STATUS_COMPLETE,
        returnValue: 0,
        errno: 0,
      });
    },
  );

  it.each(WIDTHS)(
    "%s cancellation ends an exact kernel sleep and leaves rem alone",
    (_name, pointerWidth) => {
      const harness = createRetryHarness(pointerWidth, {
        channelOffsets: [4 * 65_536, 6 * 65_536],
      });
      const [callerChannel, targetChannel] = harness.channels;
      const targetTid = 77;
      harness.worker.channelTids.set(
        `${targetChannel.pid}:${targetChannel.channelOffset}`,
        targetTid,
      );
      const remainderPointer = 0x1100;
      harness.processBytes.fill(
        0x5a,
        remainderPointer,
        remainderPointer + 16,
      );
      writeRequest(
        harness,
        ABI_SYSCALLS.Nanosleep,
        [0x1000n, BigInt(remainderPointer)],
        targetChannel,
        true,
      );
      const generation = 12;
      let decided = false;
      const syscalls: number[] = [];
      harness.kernelExports.kernel_handle_channel = vi.fn(
        (rawPointer: number | bigint) => {
          const view = kernelView(harness, rawPointer);
          const syscall = view.getUint32(CH_SYSCALL, true);
          syscalls.push(syscall);
          if (syscall === ABI_SYSCALLS.Nanosleep) {
            publishKernelResult(view, generation, KERNEL_WAIT_PARKED_ERRNO);
          } else {
            // The exact-task cleanup: the kernel ends the park with EINTR.
            decided = true;
            publishKernelResult(view, 0, 0);
          }
          return 0;
        },
      );
      harness.kernelExports.kernel_drain_wait_completions = vi.fn(
        (rawPointer: number | bigint) => {
          if (!decided) return 0;
          decided = false;
          const view = kernelView(harness, rawPointer);
          const F = WAIT_COMPLETION_FIELDS;
          view.setBigUint64(F.generation.offset, BigInt(generation), true);
          view.setUint32(F.pid.offset, targetChannel.pid, true);
          view.setUint32(F.tid.offset, targetTid, true);
          view.setInt32(F.value.offset, -EINTR, true);
          view.setUint32(F.flags.offset, WAIT_COMPLETION_FLAGS.cancelled, true);
          return 1;
        },
      );
      harness.kernelExports.kernel_drain_wakeup_events = vi.fn(
        (rawPointer: number | bigint) => {
          if (!decided) return 0;
          const view = kernelView(harness, rawPointer);
          view.setUint32(WAKEUP_EVENT_FIELDS.idx.offset, 0, true);
          view.setUint16(
            WAKEUP_EVENT_FIELDS.wakeType.offset,
            WAKEUP_EVENT_TYPES.waitComplete,
            true,
          );
          return 1;
        },
      );
      harness.kernelExports.kernel_wait_next_timeout_ns = vi.fn(() => -1n);

      harness.worker.handleSyscall(targetChannel);
      expect(targetChannel.kernelWaitGeneration).toBe(generation);

      writeRequest(
        harness,
        ABI_SYSCALLS.ThreadCancel,
        [BigInt(targetTid)],
        callerChannel,
      );
      harness.worker.handleSyscall(callerChannel);

      expect(requestResult(harness, callerChannel)).toEqual({
        status: CHANNEL_STATUS_COMPLETE,
        returnValue: 0,
        errno: 0,
      });
      expect(requestResult(harness, targetChannel)).toEqual({
        status: CHANNEL_STATUS_COMPLETE,
        returnValue: -EINTR,
        errno: EINTR,
      });
      expect(targetChannel.kernelWaitGeneration).toBeUndefined();
      expect(harness.worker.pendingCancels.has(targetChannel)).toBe(false);
      // POSIX leaves rem unspecified for cancellation; the kernel writes it
      // only for a signal interruption, and the host never writes it.
      expect(
        Array.from(
          harness.processBytes.slice(
            remainderPointer,
            remainderPointer + 16,
          ),
        ),
      ).toEqual(new Array(16).fill(0x5a));
      expect(syscalls).toEqual([
        ABI_SYSCALLS.Nanosleep,
        ABI_SYSCALLS.ThreadCancel,
      ]);
    },
  );
});
