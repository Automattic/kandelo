import { readFileSync } from "node:fs";

import { afterEach, describe, expect, it, vi } from "vitest";

import {
  CH_ARGS,
  CH_ARG_SIZE,
} from "../src/generated/abi";

const EAGAIN = 11;
const ESRCH = 3;
const SIGUSR1 = 10;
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

function kernelArg(view: DataView, index: number): bigint {
  return view.getBigInt64(CH_ARGS + index * CH_ARG_SIZE, true);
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
      "\n  #finishChannelRequest(",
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
