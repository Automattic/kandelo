import { readFileSync } from "node:fs";

import { afterEach, describe, expect, it, vi } from "vitest";

import { createCentralizedKernelWorkerTestDouble } from "../src/kernel-worker";
import {
  ABI_SYSCALLS,
  CHANNEL_STATUS_COMPLETE,
  CHANNEL_STATUS_PENDING,
  CH_ARGS,
  CH_ARG_SIZE,
  CH_DATA,
  CH_ERRNO,
  CH_REQUEST_FLAGS,
  CH_RETURN,
  CH_SIG_SIGNUM,
  CH_STATUS,
  CH_SYSCALL,
  CHANNEL_REQUEST_FLAG_CANCELLATION_POINT,
  CHANNEL_REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED,
  CHANNEL_REQUEST_FLAG_OPAQUE_RECORD,
  RECORD_HEADER_BYTES,
  RECORD_LEN_OFFSET,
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
const SA_RESTART = 0x10000000;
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
  const hostOnlyRetrySyscalls = new Set<number>([
    ABI_SYSCALLS.Open,
    ABI_SYSCALLS.Openat,
    ABI_SYSCALLS.Rename,
    ABI_SYSCALLS.Poll,
    ABI_SYSCALLS.Ppoll,
    ABI_SYSCALLS.Select,
    ABI_SYSCALLS.Pselect6,
    ABI_SYSCALLS.Ioctl,
  ]);
  const kernelExports: Record<string, unknown> = {
    kernel_blocking_retry_release: vi.fn(() => 0),
    kernel_blocking_retry_token: vi.fn(
      (_pid: number, _tid: number, syscall: number) =>
        hostOnlyRetrySyscalls.has(syscall) ? 0n : 1n,
    ),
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
    kernel_owned_mapping_finish: vi.fn(() => 0),
    kernel_is_fd_nonblock: () => 0,
    kernel_pick_signal_target_tid: vi.fn(() => pid),
    kernel_hold_if_stopped: () => 0n,
    kernel_set_current_tid: () => 0,
    kernel_signal_suppress_restart: vi.fn(() => 0),
    kernel_trace_syscall: () => undefined,
    kernel_thread_has_deliverable: vi.fn(() => 1),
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

function writeKernelCaughtSignal(
  harness: RetryHarness,
  rawPointer: number | bigint,
  flags = SA_RESTART,
): number {
  const pointer = Number(rawPointer);
  const view = new DataView(harness.kernelBytes.buffer);
  view.setUint32(pointer, SIGUSR1, true);
  view.setUint32(pointer + 4, 0x1234, true);
  view.setUint32(pointer + 8, flags, true);
  return SIGUSR1;
}

async function retryAfterDefaultDelay(
  harness: RetryHarness,
  channel = harness.channel,
): Promise<void> {
  expect(harness.worker.pendingPollRetries.has(channel)).toBe(true);
  await vi.advanceTimersByTimeAsync(10);
  await Promise.resolve();
}

function expectHostOnlyRetryLifecycle(
  harness: RetryHarness,
  syscall: number,
  channel = harness.channel,
): void {
  const tokenForRetry = harness.kernelExports
    .kernel_blocking_retry_token as ReturnType<typeof vi.fn>;
  const release = harness.kernelExports
    .kernel_blocking_retry_release as ReturnType<typeof vi.fn>;
  const handleChannel = harness.kernelExports
    .kernel_handle_channel as ReturnType<typeof vi.fn>;

  const tid =
    harness.worker.channelTids.get(
      `${channel.pid}:${channel.channelOffset}`,
    ) ?? channel.pid;
  expect(tokenForRetry).toHaveBeenCalledOnce();
  expect(tokenForRetry).toHaveBeenCalledWith(channel.pid, tid, syscall);
  expect(handleChannel.mock.calls.map((call) => call[3])).toEqual([0n, 0n]);
  expect(release).not.toHaveBeenCalled();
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

  it("keeps defensive scalar guards beyond the genuine Wasm value boundary", () => {
    // Genuine i32/i64 exports coerce or reject fractional, unsafe, and
    // non-BigInt JavaScript fixture values before these helpers run. Dynamic
    // tests below cover representable values and export traps; this narrow
    // source contract prevents removal of the remaining defense-in-depth.
    const signalTargetValidator = KERNEL_WORKER_SOURCE.match(
      /#validateKernelSignalTargetTid\(targetTid: number\): number \{([\s\S]*?)\n  \}/,
    )?.[1];
    expect(signalTargetValidator, "signal target validator").toBeDefined();
    expect(signalTargetValidator).toContain(
      "!Number.isSafeInteger(targetTid)",
    );
    expect(signalTargetValidator).toContain("targetTid < 0");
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
    "%s retains a FIFO open pathname and flags while parked",
    async (_name, pointerWidth) => {
      vi.useFakeTimers();
      const harness = createRetryHarness(pointerWidth);
      const originalPath = 0x1000;
      const replacementPath = 0x2000;
      const original = Array.from(new TextEncoder().encode("/fifo/original\0"));
      const replacement = Array.from(
        new TextEncoder().encode("/fifo/replacement\0"),
      );
      harness.processBytes.set(original, originalPath);
      harness.processBytes.set(replacement, replacementPath);
      writeRequest(harness, ABI_SYSCALLS.Open, [
        BigInt(originalPath),
        0n,
        0n,
      ]);

      const attempts: Array<{ path: number[]; flags: number }> = [];
      harness.kernelExports.kernel_handle_channel = vi.fn(
        (rawPointer: number | bigint) => {
          const view = kernelView(harness, rawPointer);
          const pathPointer = Number(kernelArg(view, 0));
          attempts.push({
            path: Array.from(
              harness.kernelBytes.slice(
                pathPointer,
                pathPointer + original.length,
              ),
            ),
            flags: Number(kernelArg(view, 1)),
          });
          publishKernelResult(
            view,
            attempts.length === 1 ? -1 : 14,
            attempts.length === 1 ? EAGAIN : 0,
          );
          return 0;
        },
      );

      harness.worker.handleSyscall(harness.channel);
      harness.processBytes.fill(
        0xee,
        originalPath,
        originalPath + original.length,
      );
      writeRequest(harness, ABI_SYSCALLS.Open, [
        BigInt(replacementPath),
        0x800n,
        0n,
      ]);
      await retryAfterDefaultDelay(harness);

      expect(attempts).toEqual([
        { path: original, flags: 0 },
        { path: original, flags: 0 },
      ]);
      expectHostOnlyRetryLifecycle(harness, ABI_SYSCALLS.Open);
    },
  );

  it.each([
    [
      "missing signal-target selector",
      (harness: RetryHarness) => {
        harness.kernelExports.kernel_pick_signal_target_tid = undefined;
      },
      "kernel export kernel_pick_signal_target_tid failed",
    ],
    [
      "throwing signal-target selector",
      (harness: RetryHarness) => {
        harness.kernelExports.kernel_pick_signal_target_tid = vi.fn(
          () => {
            throw new Error("selector trap");
          },
        );
      },
      "kernel export kernel_pick_signal_target_tid failed",
    ],
    [
      "negative signal-target selector result",
      (harness: RetryHarness) => {
        harness.kernelExports.kernel_pick_signal_target_tid = vi.fn(
          () => -1,
        );
      },
      "kernel returned invalid signal target TID -1",
    ],
    [
      "missing deliverable-signal query",
      (harness: RetryHarness) => {
        harness.kernelExports.kernel_thread_has_deliverable = undefined;
      },
      "kernel export kernel_thread_has_deliverable failed",
    ],
    [
      "throwing deliverable-signal query",
      (harness: RetryHarness) => {
        harness.kernelExports.kernel_thread_has_deliverable = vi.fn(
          () => {
            throw new Error("deliverability trap");
          },
        );
      },
      "kernel export kernel_thread_has_deliverable failed",
    ],
    [
      "invalid deliverable-signal query result",
      (harness: RetryHarness) => {
        harness.kernelExports.kernel_thread_has_deliverable = vi.fn(
          () => 2,
        );
      },
      "kernel returned invalid deliverable-signal state 2",
    ],
    [
      "negative deliverable-signal query result",
      (harness: RetryHarness) => {
        harness.kernelExports.kernel_thread_has_deliverable = vi.fn(
          () => -1,
        );
      },
      "kernel returned invalid deliverable-signal state -1",
    ],
  ] as const)(
    "fails the kernel generation for a %s",
    async (_description, configure, expectedMessage) => {
      const harness = createRetryHarness(4);
      configure(harness);

      expect(() => {
        harness.worker.testAuthority.sendSignalForTest(
          harness.channel.pid,
          SIGUSR1,
        );
      }).toThrow(expectedMessage);
      await Promise.resolve();

      expect(harness.onKernelFatal).toHaveBeenCalledOnce();
    },
  );

  it.each([
    [
      "signal-target selector",
      (harness: RetryHarness) => {
        harness.kernelExports.kernel_pick_signal_target_tid = vi.fn(
          () => -ESRCH,
        );
      },
    ],
    [
      "deliverable-signal query",
      (harness: RetryHarness) => {
        harness.kernelExports.kernel_thread_has_deliverable = vi.fn(
          () => -ESRCH,
        );
      },
    ],
  ] as const)(
    "treats -ESRCH from the %s as a vanished target, not corruption",
    async (_description, configure) => {
      const harness = createRetryHarness(4);
      // A call that the host still retries.
      writeRequest(harness, ABI_SYSCALLS.Close, [7n]);
      harness.kernelExports.kernel_handle_channel = vi.fn(
        (rawPointer: number | bigint) => {
          publishKernelResult(kernelView(harness, rawPointer), -1, EAGAIN);
          return 0;
        },
      );
      harness.worker.handleSyscall(harness.channel);
      expect(requestStatus(harness)).toBe(CHANNEL_STATUS_PENDING);
      // Count only the dequeues the signal route makes.
      harness.kernelExports.kernel_dequeue_signal = vi.fn(() => 0);
      configure(harness);

      harness.worker.testAuthority.sendSignalForTest(
        harness.channel.pid,
        SIGUSR1,
      );
      await Promise.resolve();

      expect(harness.onKernelFatal).not.toHaveBeenCalled();
      expect(
        harness.kernelExports.kernel_dequeue_signal,
      ).not.toHaveBeenCalled();
      expect(requestStatus(harness)).toBe(CHANNEL_STATUS_PENDING);
    },
  );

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

  it.each(WIDTHS)(
    "%s cancels an exact FIFO reservation before terminal retry-preflight EIO",
    async (_name, pointerWidth) => {
      vi.useFakeTimers();
      const harness = createRetryHarness(pointerWidth);
      const pathPointer = 0x1000;
      harness.processBytes.set(
        new TextEncoder().encode("/fifo/preflight\0"),
        pathPointer,
      );
      writeRequest(harness, ABI_SYSCALLS.Open, [BigInt(pathPointer), 0n, 0n]);

      const syscalls: number[] = [];
      harness.kernelExports.kernel_handle_channel = vi.fn(
        (rawPointer: number | bigint) => {
          const view = kernelView(harness, rawPointer);
          const syscall = view.getUint32(CH_SYSCALL, true);
          syscalls.push(syscall);
          publishKernelResult(
            view,
            syscall === ABI_SYSCALLS.Open ? -1 : 0,
            syscall === ABI_SYSCALLS.Open ? EAGAIN : 0,
          );
          return 0;
        },
      );

      harness.worker.handleSyscall(harness.channel);
      const snapshot = harness.worker.blockingRetrySnapshots.get(
        harness.channel,
      );
      const firstWrite = snapshot.dispatch.plannedScratchWrites[0];
      harness.worker.blockingRetrySnapshots.set(harness.channel, {
        ...snapshot,
        dispatch: {
          ...snapshot.dispatch,
          plannedScratchWrites: [{
            ...firstWrite,
            inputBytes: new Uint8Array(0),
          }],
        },
      });
      writeRequest(harness, ABI_SYSCALLS.Getpid, []);
      await vi.advanceTimersByTimeAsync(10);
      await Promise.resolve();

      expect(syscalls).toEqual([
        ABI_SYSCALLS.Open,
        ABI_SYSCALLS.ThreadCancel,
      ]);
      expect(requestResult(harness)).toEqual({
        status: CHANNEL_STATUS_COMPLETE,
        returnValue: -1,
        errno: 5,
      });
      expect(
        harness.worker.blockingRetrySnapshots.has(harness.channel),
      ).toBe(false);
    },
  );

  it.each(WIDTHS)(
    "%s fails the kernel generation when FIFO retry cleanup cannot be proven",
    async (_name, pointerWidth) => {
      vi.useFakeTimers();
      const harness = createRetryHarness(pointerWidth);
      const pathPointer = 0x1000;
      harness.processBytes.set(
        new TextEncoder().encode("/fifo/cleanup-failure\0"),
        pathPointer,
      );
      writeRequest(harness, ABI_SYSCALLS.Open, [BigInt(pathPointer), 0n, 0n]);

      const syscalls: number[] = [];
      harness.kernelExports.kernel_handle_channel = vi.fn(
        (rawPointer: number | bigint) => {
          const view = kernelView(harness, rawPointer);
          const syscall = view.getUint32(CH_SYSCALL, true);
          syscalls.push(syscall);
          publishKernelResult(
            view,
            -1,
            syscall === ABI_SYSCALLS.Open ? EAGAIN : 5,
          );
          return 0;
        },
      );

      harness.worker.handleSyscall(harness.channel);
      const snapshot = harness.worker.blockingRetrySnapshots.get(
        harness.channel,
      );
      const firstWrite = snapshot.dispatch.plannedScratchWrites[0];
      harness.worker.blockingRetrySnapshots.set(harness.channel, {
        ...snapshot,
        dispatch: {
          ...snapshot.dispatch,
          plannedScratchWrites: [{
            ...firstWrite,
            inputBytes: new Uint8Array(0),
          }],
        },
      });
      // A poisoned generation must not publish a synthetic EIO into whatever
      // request now occupies the guest-controlled mailbox.
      writeRequest(harness, ABI_SYSCALLS.Getpid, []);

      await expect(retryAfterDefaultDelay(harness)).rejects.toThrow(
        "kernel wait cleanup failed",
      );
      await Promise.resolve();

      expect(syscalls).toEqual([
        ABI_SYSCALLS.Open,
        ABI_SYSCALLS.ThreadCancel,
      ]);
      expect(harness.onKernelFatal).toHaveBeenCalledOnce();
      expect(requestStatus(harness)).toBe(CHANNEL_STATUS_PENDING);
      expect(
        harness.worker.blockingRetrySnapshots.has(harness.channel),
      ).toBe(false);
    },
  );
});


// The real generated ioctl contract stages the complete fixed envelope. These
// controls exercise the ordinary channel boundary and timer, not a parser mock.
describe("owned graphics retry custody", () => {
  const request = 0xc14064e7;
  const pointer = 0x1000;

  function prepare(harness: RetryHarness, action = 11): void {
    const packet = new DataView(harness.processMemory.buffer, pointer, 320);
    packet.setUint32(0, 1, true);
    packet.setUint32(4, action, true);
    packet.setBigUint64(8, 3n, true);
    packet.setUint32(24, 7, true);
    packet.setUint32(40, action === 11 ? 16 : 4, true);
    packet.setInt32(32, -1, true);
    packet.setUint32(64, 1, true);
    packet.setInt32(72, 25, true);
    writeRequest(harness, ABI_SYSCALLS.Ioctl, [-1n, BigInt(request), BigInt(pointer)],
      harness.channel, action === 11);
  }

  it.each(WIDTHS)("%s preserves request identity and uses each remaining budget", async (_name, width) => {
    vi.useFakeTimers();
    const h = createRetryHarness(width);
    prepare(h);
    const attempts: number[] = [];
    h.kernelExports.kernel_handle_channel = vi.fn((raw: number | bigint) => {
      const channel = kernelView(h, raw);
      expect(channel.getUint32(CH_SYSCALL, true)).toBe(ABI_SYSCALLS.Ioctl);
      expect(Number(kernelArg(channel, 1))).toBe(request);
      const packet = kernelView(h, kernelArg(channel, 2));
      expect(packet.getUint32(4, true)).toBe(11);
      expect(packet.getBigUint64(8, true)).toBe(3n);
      expect(packet.getUint32(24, true)).toBe(7);
      expect(packet.getInt32(72, true)).toBe(25);
      attempts.push(attempts.length + 1);
      packet.setUint32(56, 0x4f574e31, true);
      packet.setInt32(48, attempts.length < 3 ? -EAGAIN : 0, true);
      packet.setUint32(52, attempts.length < 3 ? 3 : 1, true);
      packet.setInt32(76, attempts.length === 1 ? 2 : attempts.length === 2 ? 1 : 0, true);
      publishKernelResult(channel, attempts.length < 3 ? -1 : 0, attempts.length < 3 ? EAGAIN : 0);
      return 0;
    });
    h.worker.handleSyscall(h.channel);
    expect(requestStatus(h)).toBe(CHANNEL_STATUS_PENDING);
    // Neither mailbox replacement nor packet mutation can change the parked
    // operation, its copy-back address, or its original 25ms deadline policy.
    writeRequest(h, ABI_SYSCALLS.Read, [99n, 0x2000n, 1n]);
    h.processBytes.fill(0xee, pointer, pointer + 320);
    await vi.advanceTimersByTimeAsync(1);
    expect(attempts).toEqual([1]);
    await vi.advanceTimersByTimeAsync(1);
    expect(attempts).toEqual([1, 2]);
    await vi.advanceTimersByTimeAsync(1);
    expect(attempts).toEqual([1, 2, 3]);
    expect(requestResult(h)).toMatchObject({status: CHANNEL_STATUS_COMPLETE, returnValue: 0, errno: 0});
    expect(new DataView(h.processMemory.buffer, pointer).getUint32(24, true)).toBe(7);
    expect(h.worker.pendingPollRetries.size).toBe(0);
    expect(h.worker.blockingRetrySnapshots.size).toBe(0);
    expect(h.onKernelFatal).not.toHaveBeenCalled();
  });

  for (const corrupt of ["transaction", "magic", "remaining", "result", "fd", "source", "request", "flags", "reserved", "events", "timeout", "remaining-infinite", "remaining-increase", "zero-timeout"] as const) {
    it.each(WIDTHS)(`%s fails loudly on an invalid pending ${corrupt}`, async (_name, width) => {
      vi.useFakeTimers();
      const h = createRetryHarness(width);
      prepare(h);
      if(corrupt === "zero-timeout")new DataView(h.processMemory.buffer,pointer,320).setInt32(72,0,true);
      h.kernelExports.kernel_handle_channel = vi.fn((raw: number | bigint) => {
        const channel = kernelView(h, raw);
        const packet = kernelView(h, kernelArg(channel, 2));
        packet.setUint32(56,0x4f574e31,true);packet.setInt32(48,-EAGAIN,true);
        packet.setUint32(52, 3, true);
        packet.setInt32(76, 2, true);
        if (corrupt === "transaction") packet.setBigUint64(8, 4n, true);
        if (corrupt === "magic") packet.setUint32(56, 0, true);
        if (corrupt === "remaining") packet.setInt32(76, 0, true);
        if (corrupt === "result") packet.setInt32(48, 0, true);
        if (corrupt === "fd") packet.setInt32(32, 9, true);
        if (corrupt === "source") packet.setUint32(28, 9, true);
        if (corrupt === "request") packet.setUint32(36, 1, true);
        if (corrupt === "flags") packet.setUint32(44, 1, true);
        if (corrupt === "reserved") packet.setUint32(60, 1, true);
        if (corrupt === "events") packet.setUint32(64, 2, true);
        if (corrupt === "timeout") packet.setInt32(72, 999, true);
        if (corrupt === "remaining-infinite") packet.setInt32(76, -1, true);
        if (corrupt === "remaining-increase") packet.setInt32(76, 26, true);
        publishKernelResult(channel, -1, EAGAIN);
        return 0;
      });
      expect(() => h.worker.handleSyscall(h.channel)).toThrow("invalid owned-resource pending receipt");
      await Promise.resolve();
      expect(h.onKernelFatal).toHaveBeenCalledOnce();
      expect(h.worker.pendingPollRetries.size).toBe(0);
    });
  }

  it.each(WIDTHS)("%s cancels a parked owned poll before publishing signal interruption", (_name, width) => {
    vi.useFakeTimers();
    const h = createRetryHarness(width);
    prepare(h);
    const syscalls: number[] = [];
    let caught = false;
    h.kernelExports.kernel_dequeue_signal = (_pid: number, out: number | bigint) => {
      if (caught) return 0;
      caught = true;
      return writeKernelCaughtSignal(h, out);
    };
    h.kernelExports.kernel_handle_channel = vi.fn((raw: number | bigint) => {
      const channel = kernelView(h, raw);
      const syscall = channel.getUint32(CH_SYSCALL, true);
      syscalls.push(syscall);
      if (syscall === ABI_SYSCALLS.Ioctl) {
        const packet = kernelView(h, kernelArg(channel, 2));
        packet.setUint32(56,0x4f574e31,true);packet.setInt32(48,-EAGAIN,true);
        packet.setUint32(52, 3, true);
        packet.setInt32(76, 2, true);
        publishKernelResult(channel, -1, EAGAIN);
      } else {
        expect(syscall).toBe(ABI_SYSCALLS.ThreadCancel);
        expect(Number(kernelArg(channel, 0))).toBe(h.channel.pid);
        publishKernelResult(channel, 0, 0);
      }
      return 0;
    });
    h.worker.handleSyscall(h.channel);
    expect(syscalls).toEqual([ABI_SYSCALLS.Ioctl, ABI_SYSCALLS.ThreadCancel]);
    expect(requestResult(h)).toMatchObject({status: CHANNEL_STATUS_COMPLETE, returnValue: -1, errno: EINTR});
    expect(h.worker.pendingPollRetries.size).toBe(0);
    expect(h.worker.blockingRetrySnapshots.size).toBe(0);
  });
});


describe("owned mapping construction", () => {
  for (const exact of [false, true]) for (const kind of ["command", "backing-failure", "fixed-backing-failure", "identity-zero", "identity-changed"] as const) {
    if (!exact && kind.startsWith("identity-")) continue;
    it.each(WIDTHS)(`%s finishes ${exact ? "exact " : ""}${kind} once before publishing its receipt`, async (_name, width) => {
      const h = createRetryHarness(width);
      const identityFailure=kind.startsWith("identity-");
      const action=exact ? 13 : 4;
      const pointer=0x1000, address=0x30000;
      const length=0x10000;
      const originalBytes=h.processMemory.buffer.byteLength;
      const oldProbe=address;
      h.processBytes.fill(0x5a,oldProbe,oldProbe+length);
      const input=new DataView(h.processMemory.buffer,pointer,320);
      input.setUint32(0,1,true);input.setUint32(4,action,true);
      input.setBigUint64(8,1n,true);input.setUint32(24,7,true);
      input.setUint32(40,exact ? 40 : 32,true);input.setInt32(32,-1,true);
      input.setBigUint64(72,BigInt(length),true);input.setUint32(88,3,true);input.setUint32(92,kind.startsWith("fixed-")?0x11:1,true);
      const request=0xc14064e7;
      let receipt:Uint8Array|undefined;
      let constructors=0,finishes=0;
      h.kernelExports.kernel_owned_mapping_finish=vi.fn((_pid:number,_tid:number,token:number,tx:bigint,errno:number)=>{
        expect(token).toBe(7);expect(tx).toBe(1n);
        expect(h.processBytes[oldProbe]).toBe(0x5a);
        expect(errno).toBe(0);
        finishes++;
        const packet=new DataView(receipt!.buffer);
        packet.setUint32(52,1,true);
        if(kind === "identity-changed")packet.setBigUint64(96,42n,true);
        packet.setInt32(48,kind.includes("backing-failure") ? -12 : -errno,true);
        return 0;
      });
      h.kernelExports.kernel_handle_channel=vi.fn((raw:number|bigint)=>{
        const channel=kernelView(h,raw);
        expect(channel.getUint32(CH_SYSCALL,true)).toBe(ABI_SYSCALLS.Ioctl);
        const offset=Number(kernelArg(channel,2));
        const packet=kernelView(h,offset);
        const action=packet.getUint32(4,true);
        if(action===(exact ? 13 : 4)) {
          constructors++;
          packet.setUint32(56,0x4f574e31,true);
          packet.setUint32(52,3,true);
          packet.setBigUint64(64,BigInt(address),true);
          if(exact)packet.setBigUint64(96,kind === "identity-zero" ? 0n : 41n,true);
          receipt=h.kernelBytes.slice(offset,offset+320);
        } else {
          expect(action).toBe(6);
          expect(receipt).toBeDefined();
          h.kernelBytes.set(receipt!,offset);
        }
        publishKernelResult(channel,0,0);return 0;
      });
      writeRequest(h,ABI_SYSCALLS.Ioctl,[-1n,BigInt(request),BigInt(pointer)]);
      if(identityFailure) {
        expect(() => h.worker.handleSyscall(h.channel)).toThrow();
        await Promise.resolve();
        expect(h.onKernelFatal).toHaveBeenCalledOnce();
        expect(finishes).toBe(kind === "identity-zero" ? 0 : 1);
        expect(h.processBytes[oldProbe]).toBe(0x5a);
        return;
      }
      h.worker.handleSyscall(h.channel);
      expect(constructors).toBe(1);expect(finishes).toBe(1);
      expect(requestResult(h)).toMatchObject({status:CHANNEL_STATUS_COMPLETE,returnValue:0,errno:0});
      const returned=new DataView(h.processMemory.buffer,pointer,320);
      expect(returned.getUint32(52,true)).toBe(1);
      if(exact)expect(returned.getBigUint64(96,true)).toBe(41n);
      const failed=kind.includes("failure");
      expect(returned.getInt32(48,true)).toBe(failed ? -12 : 0);
      if(failed) {
        expect(h.processBytes[oldProbe]).toBe(0x5a);
        expect(h.processMemory.buffer.byteLength).toBe(originalBytes);
      } else {
        // The kernel clears the mapping when it commits it.
        expect(h.processBytes[address]).toBe(0x5a);
        // A recovered sealed receipt cannot initialize the address again,
        // including after the caller has modified this mapping's contents.
        h.processBytes[address]=0xa2;
        returned.setUint32(4,6,true);returned.setUint32(40,0,true);
        writeRequest(h,ABI_SYSCALLS.Ioctl,[-1n,BigInt(request),BigInt(pointer)]);
        h.worker.handleSyscall(h.channel);
        expect(h.processBytes[address]).toBe(0xa2);
        expect(constructors).toBe(1);expect(finishes).toBe(1);
      }
      expect(h.onKernelFatal).not.toHaveBeenCalled();
    });
  }
});
