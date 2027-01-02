import { beforeEach, describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { resolveBinary } from "../src/shared/binary-resolver";
import { encodeComputerStart } from "../src/kernel/computer-start";
import { readImportedMemoryLimits } from "../src/shared/constants";
import { decodeProgramRecords, encodeProgramRecords, type ProgramRecord } from "../src/kernel/program-records";
import { decodeThreadLaunch } from "../src/kernel/thread-slots";
import type { KernelConfig } from "../src/shared/types";
import { EXEC_RETIRE_SIGNAL_CODE, EXIT_RETIRE_SIGNAL_CODE } from "../src/program/worker-protocol";
import {
  ABI_SYSCALLS, CH_ARGS, CH_ERRNO, CH_REQUEST_FLAGS, CH_RETURN, CH_SIG_FLAGS, CH_SIG_SI_CODE, CH_SIG_SIGNUM, CH_STATUS, CH_SYSCALL,
  CH_TOTAL_SIZE, CHANNEL_REQUEST, CHANNEL_REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED,
  CHANNEL_REQUEST_FLAGS_KNOWN_MASK, CHANNEL_STATUS_COMPLETE, CHANNEL_STATUS_IDLE,
  CHANNEL_STATUS_PENDING, CHANNEL_STATUS_TEARDOWN, ERRNO, HOST_PROCESS_FAILURES, PROGRAM_CONTROL, WAIT_COMPLETION_FIELDS, WAIT_COMPLETION_FLAGS,
  PROCESS_LAYOUT_RECORD_BYTES, RETIREMENT_WORD_OFFSET, THREAD_SLOT_LAUNCH_RECORD_BYTES, WAIT_COMPLETION_RECORD_BYTES,
} from "../src/generated/abi";

const { left, retire, retired } = CHANNEL_REQUEST;
const SIGKILL = 9, SIGCONT = 18, SIGSTOP = 19, SIGTSTP = 20, SIGURG = 23, SA_RESTART = 0x1000_0000;
const CHANNEL = 65_536;

type Exports = Record<string, (...args: any[]) => any>;

/** A program that only says what memory it needs. */
const PROGRAM = (() => {
  const text = (value: string) => [value.length, ...new TextEncoder().encode(value)];
  const section = (id: number, ...bytes: number[]) => [id, bytes.length, ...bytes];
  return Uint8Array.from([
    0, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
    // (import "env" "memory" (memory 4 128 shared))
    ...section(2, 1, ...text("env"), ...text("memory"), 2, 3, 4, 0x80, 1),
    // (global (export "__heap_base") i32 (i32.const 0x30000))
    ...section(6, 1, 0x7f, 0, 0x41, 0x80, 0x80, 0x0c, 0x0b),
    ...section(7, 1, ...text("__heap_base"), 3, 0),
  ]);
})();
const PROGRAM_HANDLE = 1_000n;

/** The kernel alone, with one program whose memory and channel this test plays. */
class Computer {
  readonly program = new WebAssembly.Memory({ initial: 4, maximum: 128, shared: true });
  get mailbox(): DataView { return new DataView(this.program.buffer, CHANNEL); }
  readonly published: number[] = [];
  readonly log: string[] = [];
  /** How often an idle channel was closed. */
  closed = 0;
  pid = 0;
  /** How long the computer runs. */
  seconds = 0;
  #exports!: Exports;
  room = 0;

  /** With `config`, start it as a host does. */
  static async start(config?: KernelConfig): Promise<Computer> {
    const computer = new Computer();
    const bytes = readFileSync(resolveBinary("kernel.wasm"));
    const initial = readImportedMemoryLimits(new Uint8Array(bytes).buffer)!.minimum;
    const memory = new WebAssembly.Memory({ initial, maximum: 16_384, shared: true });
    const kernel = (at: number, length: number) => new Uint8Array(memory.buffer, at, length);
    const guest = (at: bigint, length: number) => new Uint8Array(computer.program.buffer, Number(at), length);
    const imports: Record<string, unknown> = {
      memory,
      host_proc_read_bytes: (_pid: number, at: bigint, out: number, length: number) => {
        kernel(out, length).set(guest(at, length));
        return 0;
      },
      host_proc_write_bytes: (_pid: number, at: bigint, from: number, length: number) => {
        guest(at, length).set(kernel(from, length));
        return 0;
      },
      host_publish_wait_completion: (_pid: number, channel: bigint, value: bigint, errno: number) => {
        expect(channel).toBe(BigInt(CHANNEL));
        computer.mailbox.setBigInt64(CH_RETURN, value, true);
        computer.mailbox.setUint32(CH_ERRNO, errno, true);
        computer.mailbox.setUint32(CH_STATUS, CHANNEL_STATUS_COMPLETE, true);
        computer.published.push(Number(value));
        return 0;
      },
      host_monotonic_ns: () => computer.seconds * 1e9,
      host_clock_gettime: (_clock: number, seconds: number, nanoseconds: number) => {
        new DataView(memory.buffer).setBigInt64(Number(seconds), BigInt(computer.seconds), true);
        new DataView(memory.buffer).setBigInt64(Number(nanoseconds), 0n, true);
        return 0;
      },
      host_close_channel: () => {
        computer.closed += 1;
        computer.mailbox.setUint32(CH_STATUS, CHANNEL_STATUS_TEARDOWN, true);
      },
      host_proc_grow_memory: (_pid: number, end: bigint) => {
        const before = computer.program.buffer.byteLength;
        const missing = Math.ceil((Number(end) - before) / 65_536);
        if (missing > 0) computer.program.grow(missing);
        return BigInt(before);
      },
      host_proc_clear_memory: (_pid: number, at: bigint, length: bigint) => {
        guest(at, Number(length)).fill(0);
        return 0;
      },
      host_fstat: (handle: bigint, out: number) => {
        expect(handle).toBe(PROGRAM_HANDLE);
        // Its mode and size (`WasmStat`).
        const stat = new DataView(memory.buffer, out);
        stat.setUint32(16, 0o100555, true);
        stat.setBigUint64(32, BigInt(PROGRAM.length), true);
        return 0;
      },
      host_pread: (_handle: bigint, out: number, length: number, offset: number) => {
        const bytes = PROGRAM.subarray(offset, offset + length);
        kernel(out, bytes.length).set(bytes);
        return bytes.length;
      },
      host_debug_log: (at: number, length: number) => {
        computer.log.push(new TextDecoder().decode(kernel(at, length).slice()));
      },
    };
    const module = await WebAssembly.compile(bytes);
    for (const { module: from, name, kind } of WebAssembly.Module.imports(module)) {
      if (from === "env" && kind === "function") imports[name] ??= () => 0;
    }
    const instance = await WebAssembly.instantiate(module, { env: imports } as WebAssembly.Imports);
    computer.#exports = instance.exports as Exports;
    computer.room = computer.call("kernel_alloc_scratch", CH_TOTAL_SIZE);
    computer.memory = memory;
    if (config !== undefined) {
      const record = encodeComputerStart({ config, contract: null, nosuid: false });
      kernel(computer.room, record.byteLength).set(record);
      expect(computer.call("kernel_start", record.byteLength, computer.room, CH_TOTAL_SIZE)).toBe(0);
    }
    computer.pid = computer.call("kernel_create_process");
    return computer;
  }
  memory!: WebAssembly.Memory;

  call(name: string, ...args: unknown[]): any {
    return this.#exports[name]!(...args);
  }

  /** Give the process a program that may have `threads` threads. */
  runProgram(threads: number): void {
    const name = new TextEncoder().encode("program");
    new Uint8Array(this.memory.buffer, this.room, name.length).set(name);
    expect(this.call("kernel_process_attach_exe_handle", this.pid, PROGRAM_HANDLE, this.room, name.length)).toBe(0);
    expect(this.call("kernel_host_program_layout", this.pid, 128, threads, this.room, PROCESS_LAYOUT_RECORD_BYTES)).toBe(0);
  }

  retire(reason: number): number {
    return this.call("kernel_channel_retire", this.pid, this.pid, BigInt(CHANNEL), 0n, reason);
  }

  /** What the kernel has the host do after it hears of `facts`. */
  report(...facts: Partial<ProgramRecord>[]): ProgramRecord[] {
    const report = encodeProgramRecords(facts), out = this.room + CH_TOTAL_SIZE / 2;
    new Uint8Array(this.memory.buffer, this.room, report.length).set(report);
    const written = this.call("kernel_program_report", this.room, report.length, out, 32 * PROGRAM_CONTROL.record_bytes);
    expect(written).toBeGreaterThanOrEqual(0);
    return decodeProgramRecords(new Uint8Array(this.memory.buffer, out, written).slice());
  }

  signal(signum: number): void {
    expect(this.call("kernel_set_current_tid", this.pid, this.pid)).toBe(0);
    expect(this.call("kernel_kill", this.pid, signum)).toBe(0);
  }

  ask(nr: number, flags = 0): number {
    this.mailbox.setUint32(CH_SYSCALL, nr, true);
    this.mailbox.setUint32(CH_REQUEST_FLAGS, flags, true);
    this.mailbox.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
    return this.look();
  }

  /** What the host does when it finds a request in the channel. */
  look(): number {
    return this.call("kernel_channel_request", this.room, CH_TOTAL_SIZE, this.pid, this.pid, BigInt(CHANNEL), 0n);
  }

  /** The records that the kernel leaves to the host. */
  records(): { pid: number; flags: number }[] {
    const count = this.call("kernel_drain_wait_completions", this.room, 8 * WAIT_COMPLETION_RECORD_BYTES, 8);
    return Array.from({ length: count }, (_, index) => {
      const record = new DataView(this.memory.buffer, this.room + index * WAIT_COMPLETION_RECORD_BYTES);
      return {
        pid: record.getUint32(WAIT_COMPLETION_FIELDS.pid.offset, true),
        flags: record.getUint32(WAIT_COMPLETION_FIELDS.flags.offset, true),
      };
    });
  }

  get answer() {
    const { mailbox } = this;
    return {
      status: mailbox.getUint32(CH_STATUS, true), value: Number(mailbox.getBigInt64(CH_RETURN, true)),
      errno: mailbox.getUint32(CH_ERRNO, true), signal: mailbox.getUint32(CH_SIG_SIGNUM, true),
      reason: mailbox.getUint32(CH_SIG_SI_CODE, true),
    };
  }
}

describe("a request in a channel", () => {
  let computer: Computer;
  beforeEach(async () => { computer = await Computer.start(); });

  it("is answered where it was made", () => {
    computer.mailbox.setUint32(CH_SIG_SIGNUM, 10, true);
    expect(computer.ask(ABI_SYSCALLS.Getpid) & left.answered).toBe(left.answered);
    expect(computer.answer).toEqual({ status: CHANNEL_STATUS_COMPLETE, value: computer.pid, errno: 0, signal: 0, reason: 0 });
    expect(computer.published).toHaveLength(1);
  });

  it.each([
    ["contradict each other", CHANNEL_REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED],
    ["are unknown", CHANNEL_REQUEST_FLAGS_KNOWN_MASK + 1],
  ])("is refused if its flags %s, which hurts no other request", (_why, flags) => {
    computer.ask(ABI_SYSCALLS.Getpid, flags);
    expect(computer.answer).toMatchObject({ value: -1, errno: ERRNO.EINVAL });
    expect(computer.mailbox.getUint32(CH_REQUEST_FLAGS, true)).toBe(0);
    computer.ask(ABI_SYSCALLS.Getpid);
    expect(computer.answer).toMatchObject({ value: computer.pid, errno: 0 });
  });

  it("that waits is answered by the kernel, which then tells the host once", () => {
    const TIME = 1_024;
    new DataView(computer.program.buffer).setBigInt64(TIME, 5n, true);
    computer.mailbox.setBigInt64(CH_ARGS, BigInt(TIME), true);
    expect(computer.ask(ABI_SYSCALLS.Nanosleep)).toBe(left.waits | left.timer);
    expect(computer.look(), "the host may look twice").toBe(left.waits);
    expect(computer.records()).toEqual([]);
    expect(computer.answer.status).toBe(CHANNEL_STATUS_PENDING);
    computer.seconds = 6;
    expect(computer.records().map(({ pid }) => pid)).toEqual([computer.pid]);
    expect(computer.answer).toMatchObject({ status: CHANNEL_STATUS_COMPLETE, value: 0, errno: 0 });
    expect(computer.records()).toEqual([]);
    expect(computer.published).toEqual([0]);
  });

  // The host goes on until nothing is left, and only then asks for the next
  // deadline. A kernel that waits for that question would keep it busy for ever.
  it("leaves the host no work that never ends", () => {
    const settle = () => {
      const says: number[] = [];
      do {
        says.push(computer.call("kernel_settle", 0));
        computer.records();
      } while (says.at(-1) !== 0 && says.length < 10);
      return says.at(-1);
    };
    expect(settle(), "at the start").toBe(0);
    new DataView(computer.program.buffer).setBigInt64(1_024, 5n, true);
    computer.mailbox.setBigInt64(CH_ARGS, 1_024n, true);
    computer.ask(ABI_SYSCALLS.Nanosleep);
    expect(settle(), "while a call waits for a time").toBe(0);
    computer.seconds = 6;
    expect(settle(), "when the time has passed").toBe(0);
    expect(computer.published).toEqual([0]);
    computer.signal(SIGURG);
    expect(settle(), "after a signal").toBe(0);
  });

  it("is not made again after a signal that ended its wait just as another stopped the process", () => {
    const TIME = 1_024, ACTION = 2_048, HANDLER = 7, memory = new DataView(computer.program.buffer);
    memory.setUint32(ACTION, HANDLER, true);
    memory.setUint32(ACTION + 4, SA_RESTART, true);
    [SIGURG, ACTION, 0, 8].forEach((word, index) => computer.mailbox.setBigInt64(CH_ARGS + index * 8, BigInt(word), true));
    computer.ask(ABI_SYSCALLS.Sigaction);
    expect(computer.answer).toMatchObject({ value: 0, errno: 0 });

    memory.setBigInt64(TIME, 5n, true);
    computer.mailbox.setBigInt64(CH_ARGS, BigInt(TIME), true);
    computer.mailbox.setBigInt64(CH_ARGS + 8, 0n, true);
    computer.published.length = 0;
    expect(computer.ask(ABI_SYSCALLS.Nanosleep) & left.waits).toBe(left.waits);
    computer.signal(SIGURG);
    computer.signal(SIGTSTP);
    expect(computer.records()).toEqual([]);
    expect(computer.published, "the process is stopped").toEqual([]);
    computer.signal(SIGCONT);
    expect(computer.records().map(({ pid }) => pid)).toEqual([computer.pid]);
    expect(computer.answer).toMatchObject({ errno: ERRNO.EINTR, signal: SIGURG });
    expect(computer.mailbox.getUint32(CH_SIG_FLAGS, true) & SA_RESTART).toBe(0);
  });

  it("waits while the process is stopped", () => {
    computer.signal(SIGSTOP);
    expect(computer.ask(ABI_SYSCALLS.Getpid)).toBe(left.waits);
    expect(computer.look(), "the host may look twice").toBe(left.waits);
    expect(computer.answer.status).toBe(CHANNEL_STATUS_PENDING);
    computer.signal(SIGCONT);
    // Nobody has served it, so the host asks again.
    const again = computer.records().filter(({ flags }) => (flags & WAIT_COMPLETION_FLAGS.continued) !== 0);
    expect(again.map(({ pid }) => pid)).toEqual([computer.pid]);
    computer.look();
    expect(computer.answer).toMatchObject({ status: CHANNEL_STATUS_COMPLETE, value: computer.pid });
    expect(computer.published).toHaveLength(1);
  });

  it("of a thread that the kernel does not know is refused, for the host to end the program", () => {
    computer.ask(ABI_SYSCALLS.Getpid);
    const stranger = computer.pid + 7;
    expect(computer.call(
      "kernel_channel_request", computer.room, CH_TOTAL_SIZE, computer.pid, stranger, BigInt(CHANNEL), 0n,
    )).toBe(-ERRNO.ESRCH);
    expect(computer.published).toHaveLength(1);
  });

  it.each([false, true])("of a program that ended tells the thread to leave, once per request (reaped: %s)", (reaped) => {
    expect(computer.call("kernel_mark_process_failed", computer.pid, HOST_PROCESS_FAILURES.hostTeardown.cause, 0)).toBe(0);
    if (reaped) expect(computer.call("kernel_remove_process", computer.pid)).toBe(0);
    computer.ask(ABI_SYSCALLS.Getpid);
    expect(computer.answer).toEqual({
      status: CHANNEL_STATUS_COMPLETE, value: -1, errno: ERRNO.EINTR, signal: SIGKILL, reason: EXIT_RETIRE_SIGNAL_CODE,
    });
    computer.mailbox.setUint32(CH_SIG_SIGNUM, 0, true);
    computer.ask(ABI_SYSCALLS.Exit);
    expect(computer.answer, "it is on its way out").toMatchObject({ value: 0, errno: 0, signal: 0 });
    expect(computer.published).toEqual([-1, 0]);
  });

  it("that waits ends when its thread has to leave, and for the reason given", () => {
    for (const [reason, code] of [[retire.image_replaced, EXEC_RETIRE_SIGNAL_CODE], [retire.host_stops, 0]] as const) {
      computer.signal(SIGSTOP);
      expect(computer.ask(ABI_SYSCALLS.Getpid)).toBe(left.waits);
      computer.published.length = 0;
      computer.call("kernel_channel_retire", computer.pid, computer.pid, BigInt(CHANNEL), 0n, reason);
      expect(computer.answer).toEqual({
        status: CHANNEL_STATUS_COMPLETE, value: -1, errno: ERRNO.EINTR, signal: SIGKILL, reason: code,
      });
      computer.signal(SIGCONT);
      computer.records();
      expect(computer.published, "nothing answers it a second time").toHaveLength(1);
      computer.look();
    }
  });

  it.each([
    [{}, false],
    [{ enableSyscallLog: true }, true],
    [{ syscallLogPtrWidth: 4 }, true],
    [{ syscallLogPtrWidth: 8 }, false],
  ] as const)("is logged with its answer if the host wants a log: %o", async (wanted, logged) => {
    const computer = await Computer.start({ maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true, ...wanted });
    computer.ask(ABI_SYSCALLS.Getpid);
    expect(computer.log).toEqual(logged
      ? [expect.stringMatching(new RegExp(`getpid.* = ${computer.pid}$`))] : []);
  });

  it("is refused once the host ends its program, but for the last one", () => {
    const word = new DataView(computer.program.buffer);
    word.setBigUint64(CHANNEL + RETIREMENT_WORD_OFFSET, 1n, true);
    computer.ask(ABI_SYSCALLS.Getpid);
    // The thread computes now. It leaves at its next look at that word.
    expect(computer.retire(retire.host_stops)).toBe(0);
    expect(word.getBigUint64(CHANNEL + RETIREMENT_WORD_OFFSET, true)).toBe(0n);
    expect(computer.closed).toBe(0);
    computer.ask(ABI_SYSCALLS.Getpid);
    expect(computer.answer).toMatchObject({ value: -1, errno: ERRNO.EINTR, signal: SIGKILL });

    computer.published.length = 0;
    computer.mailbox.setBigInt64(CH_ARGS, 7n, true);
    computer.mailbox.setUint32(CH_SYSCALL, ABI_SYSCALLS.ExitGroup, true);
    computer.mailbox.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
    expect(computer.retire(retire.host_stops), "it leaves by itself").toBe(retired.listen);
    expect(computer.published).toEqual([]);
    computer.look();
    expect(computer.call("kernel_get_process_exit_status", computer.pid)).toBe(7);
  });

  it("is not made any more by an idle thread whose channel is closed", () => {
    computer.mailbox.setUint32(CH_STATUS, CHANNEL_STATUS_IDLE, true);
    expect(computer.retire(retire.process_ended), "there is nothing to answer").toBe(0);
    expect(computer.closed).toBe(0);
    expect(computer.retire(retire.host_stops)).toBe(0);
    expect(computer.closed).toBe(1);
    expect(computer.published).toEqual([]);
  });

  it.each([
    ["makes no more calls", "noMoreCalls"],
    ["makes one and hangs in it", "forced"],
    ["waited for an answer", "forced"],
  ] as const)("tells whether a thread had to be ended because it computed: it %s", (what, outcome) => {
    const { effects, facts, fences, outcomes, reasons } = PROGRAM_CONTROL;
    const program = 1, task = computer.pid;
    const kinds = (records: ProgramRecord[]) => records.map(({ kind }) => kind);
    computer.mailbox.setUint32(CH_STATUS, CHANNEL_STATUS_IDLE, true);
    if (what === "waited for an answer") {
      computer.signal(SIGSTOP);
      computer.ask(ABI_SYSCALLS.Getpid);
    }
    computer.call("kernel_mark_process_failed", computer.pid, HOST_PROCESS_FAILURES.hostTeardown.cause, 0);
    const wake = computer.report(
      { kind: facts.ended, program, task, a: reasons.exited, b: 137 },
      { kind: facts.worker, program, task, a: fences.noneYet },
    ).find(({ kind }) => kind === effects.wake)!;
    computer.retire(retire.host_stops);
    const timer = computer.report({ kind: facts.woken, program, task, a: wake.a })
      .find(({ kind }) => kind === effects.setTimer)!;
    if (what === "makes one and hangs in it") computer.mailbox.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
    expect(kinds(computer.report({ kind: facts.timer, program, task, a: timer.a }))).toContain(effects.endWorker);
    expect(kinds(computer.report({ kind: facts.workerGone, program, task }))).toContain(effects.detach);
    computer.report({ kind: facts.detached, program, task });
    expect(computer.report({ kind: facts.viewsReleased, program, a: 1 }).find(({ kind }) => kind === effects.finished))
      .toMatchObject({ a: outcomes[outcome] });
  });

  it("of a program that ended is answered with that, whoever wants the thread to leave", () => {
    computer.signal(SIGSTOP);
    expect(computer.ask(ABI_SYSCALLS.Getpid)).toBe(left.waits);
    expect(computer.call("kernel_mark_process_failed", computer.pid, HOST_PROCESS_FAILURES.hostTeardown.cause, 0)).toBe(0);
    expect(computer.retire(retire.host_stops)).toBe(retired.told | retired.listen);
    expect(computer.answer).toMatchObject({ errno: ERRNO.EINTR, signal: SIGKILL, reason: EXIT_RETIRE_SIGNAL_CODE });
  });

});

describe("a `clone`", () => {
  // CLONE_VM, CLONE_THREAD and CLONE_PARENT_SETTID.
  const PARENT_WORD = 1_024, FLAGS = 0x0011_0100;
  let computer: Computer;
  beforeEach(async () => {
    computer = await Computer.start();
    computer.runProgram(2);
    computer.mailbox.setBigInt64(CH_ARGS, BigInt(FLAGS), true);
    computer.mailbox.setBigInt64(CH_ARGS + 16, BigInt(PARENT_WORD), true);
  });

  const word = () => new DataView(computer.program.buffer).getUint32(PARENT_WORD, true);
  /** Make a thread. Returns its id, as the record for the host has it. */
  const make = (): number => {
    expect(computer.ask(ABI_SYSCALLS.Clone) & (left.clone | left.answered)).toBe(left.clone);
    return Number(decodeThreadLaunch(new Uint8Array(computer.memory.buffer, computer.room, THREAD_SLOT_LAUNCH_RECORD_BYTES).slice()).tid);
  };
  const done = (tid: number, started: boolean) => computer.call("kernel_clone_done", computer.pid, computer.pid, tid, started ? 1 : 0);
  const lives = (tid: number) => computer.call("kernel_set_current_tid", computer.pid, tid) === 0;

  it("returns when the host has started its thread", () => {
    const tid = make();
    expect(word()).toBe(tid);
    expect(computer.look(), "the host may look twice").toBe(left.waits);
    expect(computer.answer.status).toBe(CHANNEL_STATUS_PENDING);
    expect(done(tid, true) & left.answered).toBe(left.answered);
    expect(computer.answer).toMatchObject({ status: CHANNEL_STATUS_COMPLETE, value: tid, errno: 0 });
    expect(lives(tid)).toBe(true);
    expect(done(tid, true) & left.answered, "only one answer").toBe(0);
    expect(computer.published).toEqual([tid]);
  });

  it("fails without a trace of the thread if the host could not start it", () => {
    const tid = make();
    expect(done(tid, false) & left.answered).toBe(left.answered);
    expect(computer.answer).toMatchObject({ value: -1, errno: ERRNO.ENOMEM });
    expect(word()).toBe(0);
    expect(lives(tid)).toBe(false);
  });

  it("is not answered again if its thread had to leave meanwhile, nor is a later one", () => {
    const first = make();
    computer.retire(retire.process_ended);
    expect(computer.published).toEqual([-1]);
    const second = make();
    expect(done(first, false) & left.answered).toBe(0);
    expect(word(), "the word is the later one's").toBe(second);
    expect(computer.answer.status).toBe(CHANNEL_STATUS_PENDING);
    expect(done(second, true) & left.answered).toBe(left.answered);
    expect(computer.published).toEqual([-1, second]);
  });

  it("returns only when its stopped process goes on", () => {
    const tid = make();
    computer.signal(SIGSTOP);
    expect(done(tid, true) & left.answered).toBe(0);
    expect(computer.published).toEqual([]);
    computer.signal(SIGCONT);
    computer.records();
    expect(computer.published).toEqual([tid]);
  });

  it("says once why there are no more threads", () => {
    for (const _thread of [1, 2]) done(make(), true);
    expect(computer.ask(ABI_SYSCALLS.Clone) & (left.clone | left.answered)).toBe(left.answered);
    expect(computer.answer).toMatchObject({ value: -1, errno: ERRNO.EAGAIN });
    computer.ask(ABI_SYSCALLS.Clone);
    expect(computer.log).toEqual([expect.stringContaining(`pid=${computer.pid} has as many threads as it may`)]);
  });
});

it("sets the flags with which a program interrupts itself", async () => {
  const computer = await Computer.start(), WHY = 1_025, INTERRUPT = 1_027;
  computer.runProgram(0);
  [WHY, INTERRUPT, 3].forEach((argument, index) =>
    computer.mailbox.setBigInt64(CH_ARGS + index * 8, BigInt(argument), true));
  const flags = () => [...new Uint8Array(computer.program.buffer, WHY - 1, 4)];
  computer.ask(ABI_SYSCALLS.InterruptAfter);
  expect(computer.answer).toMatchObject({ value: 0, errno: 0 });
  expect(computer.call("kernel_wait_next_timeout_ns")).toBe(3_000_000_000n);
  computer.seconds = 2;
  computer.records();
  expect(flags()).toEqual([0, 0, 0, 0]);
  computer.seconds = 3;
  computer.records();
  expect(flags()).toEqual([0, 1, 0, 1]);
  while (computer.call("kernel_settle", 0) !== 0) computer.records();
  expect(computer.call("kernel_wait_next_timeout_ns")).toBe(-1n);
});
