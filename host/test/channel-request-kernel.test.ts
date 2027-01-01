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
class Machine {
  readonly program = new WebAssembly.Memory({ initial: 4, maximum: 128, shared: true });
  get mailbox(): DataView { return new DataView(this.program.buffer, CHANNEL); }
  readonly published: number[] = [];
  readonly log: string[] = [];
  /** How often an idle channel was closed. */
  closed = 0;
  pid = 0;
  /** How long the machine runs. */
  seconds = 0;
  #exports!: Exports;
  room = 0;

  /** With `config`, start it as a host does. */
  static async start(config?: KernelConfig): Promise<Machine> {
    const machine = new Machine();
    const bytes = readFileSync(resolveBinary("kernel.wasm"));
    const initial = readImportedMemoryLimits(new Uint8Array(bytes).buffer)!.minimum;
    const memory = new WebAssembly.Memory({ initial, maximum: 16_384, shared: true });
    const kernel = (at: number, length: number) => new Uint8Array(memory.buffer, at, length);
    const guest = (at: bigint, length: number) => new Uint8Array(machine.program.buffer, Number(at), length);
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
        machine.mailbox.setBigInt64(CH_RETURN, value, true);
        machine.mailbox.setUint32(CH_ERRNO, errno, true);
        machine.mailbox.setUint32(CH_STATUS, CHANNEL_STATUS_COMPLETE, true);
        machine.published.push(Number(value));
        return 0;
      },
      host_monotonic_ns: () => machine.seconds * 1e9,
      host_clock_gettime: (_clock: number, seconds: number, nanoseconds: number) => {
        new DataView(memory.buffer).setBigInt64(Number(seconds), BigInt(machine.seconds), true);
        new DataView(memory.buffer).setBigInt64(Number(nanoseconds), 0n, true);
        return 0;
      },
      host_close_channel: () => {
        machine.closed += 1;
        machine.mailbox.setUint32(CH_STATUS, CHANNEL_STATUS_TEARDOWN, true);
      },
      host_proc_grow_memory: (_pid: number, end: bigint) => {
        const before = machine.program.buffer.byteLength;
        const missing = Math.ceil((Number(end) - before) / 65_536);
        if (missing > 0) machine.program.grow(missing);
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
        machine.log.push(new TextDecoder().decode(kernel(at, length).slice()));
      },
    };
    const module = await WebAssembly.compile(bytes);
    for (const { module: from, name, kind } of WebAssembly.Module.imports(module)) {
      if (from === "env" && kind === "function") imports[name] ??= () => 0;
    }
    const instance = await WebAssembly.instantiate(module, { env: imports } as WebAssembly.Imports);
    machine.#exports = instance.exports as Exports;
    machine.room = machine.call("kernel_alloc_scratch", CH_TOTAL_SIZE);
    machine.memory = memory;
    if (config !== undefined) {
      const record = encodeComputerStart({ config, contract: null, nosuid: false });
      kernel(machine.room, record.byteLength).set(record);
      expect(machine.call("kernel_start", record.byteLength, machine.room, CH_TOTAL_SIZE)).toBe(0);
    }
    machine.pid = machine.call("kernel_create_process");
    return machine;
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
  let machine: Machine;
  beforeEach(async () => { machine = await Machine.start(); });

  it("is answered where it was made", () => {
    machine.mailbox.setUint32(CH_SIG_SIGNUM, 10, true);
    expect(machine.ask(ABI_SYSCALLS.Getpid) & left.answered).toBe(left.answered);
    expect(machine.answer).toEqual({ status: CHANNEL_STATUS_COMPLETE, value: machine.pid, errno: 0, signal: 0, reason: 0 });
    expect(machine.published).toHaveLength(1);
  });

  it.each([
    ["contradict each other", CHANNEL_REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED],
    ["are unknown", CHANNEL_REQUEST_FLAGS_KNOWN_MASK + 1],
  ])("is refused if its flags %s, which hurts no other request", (_why, flags) => {
    machine.ask(ABI_SYSCALLS.Getpid, flags);
    expect(machine.answer).toMatchObject({ value: -1, errno: ERRNO.EINVAL });
    expect(machine.mailbox.getUint32(CH_REQUEST_FLAGS, true)).toBe(0);
    machine.ask(ABI_SYSCALLS.Getpid);
    expect(machine.answer).toMatchObject({ value: machine.pid, errno: 0 });
  });

  it("that waits is answered by the kernel, which then tells the host once", () => {
    const TIME = 1_024;
    new DataView(machine.program.buffer).setBigInt64(TIME, 5n, true);
    machine.mailbox.setBigInt64(CH_ARGS, BigInt(TIME), true);
    expect(machine.ask(ABI_SYSCALLS.Nanosleep)).toBe(left.waits | left.timer);
    expect(machine.look(), "the host may look twice").toBe(left.waits);
    expect(machine.records()).toEqual([]);
    expect(machine.answer.status).toBe(CHANNEL_STATUS_PENDING);
    machine.seconds = 6;
    expect(machine.records().map(({ pid }) => pid)).toEqual([machine.pid]);
    expect(machine.answer).toMatchObject({ status: CHANNEL_STATUS_COMPLETE, value: 0, errno: 0 });
    expect(machine.records()).toEqual([]);
    expect(machine.published).toEqual([0]);
  });

  // The host goes on until nothing is left, and only then asks for the next
  // deadline. A kernel that waits for that question would keep it busy for ever.
  it("leaves the host no work that never ends", () => {
    const settle = () => {
      const says: number[] = [];
      do {
        says.push(machine.call("kernel_settle", 0));
        machine.records();
      } while (says.at(-1) !== 0 && says.length < 10);
      return says.at(-1);
    };
    expect(settle(), "at the start").toBe(0);
    new DataView(machine.program.buffer).setBigInt64(1_024, 5n, true);
    machine.mailbox.setBigInt64(CH_ARGS, 1_024n, true);
    machine.ask(ABI_SYSCALLS.Nanosleep);
    expect(settle(), "while a call waits for a time").toBe(0);
    machine.seconds = 6;
    expect(settle(), "when the time has passed").toBe(0);
    expect(machine.published).toEqual([0]);
    machine.signal(SIGURG);
    expect(settle(), "after a signal").toBe(0);
  });

  it("is not made again after a signal that ended its wait just as another stopped the process", () => {
    const TIME = 1_024, ACTION = 2_048, HANDLER = 7, memory = new DataView(machine.program.buffer);
    memory.setUint32(ACTION, HANDLER, true);
    memory.setUint32(ACTION + 4, SA_RESTART, true);
    [SIGURG, ACTION, 0, 8].forEach((word, index) => machine.mailbox.setBigInt64(CH_ARGS + index * 8, BigInt(word), true));
    machine.ask(ABI_SYSCALLS.Sigaction);
    expect(machine.answer).toMatchObject({ value: 0, errno: 0 });

    memory.setBigInt64(TIME, 5n, true);
    machine.mailbox.setBigInt64(CH_ARGS, BigInt(TIME), true);
    machine.mailbox.setBigInt64(CH_ARGS + 8, 0n, true);
    machine.published.length = 0;
    expect(machine.ask(ABI_SYSCALLS.Nanosleep) & left.waits).toBe(left.waits);
    machine.signal(SIGURG);
    machine.signal(SIGTSTP);
    expect(machine.records()).toEqual([]);
    expect(machine.published, "the process is stopped").toEqual([]);
    machine.signal(SIGCONT);
    expect(machine.records().map(({ pid }) => pid)).toEqual([machine.pid]);
    expect(machine.answer).toMatchObject({ errno: ERRNO.EINTR, signal: SIGURG });
    expect(machine.mailbox.getUint32(CH_SIG_FLAGS, true) & SA_RESTART).toBe(0);
  });

  it("waits while the process is stopped", () => {
    machine.signal(SIGSTOP);
    expect(machine.ask(ABI_SYSCALLS.Getpid)).toBe(left.waits);
    expect(machine.look(), "the host may look twice").toBe(left.waits);
    expect(machine.answer.status).toBe(CHANNEL_STATUS_PENDING);
    machine.signal(SIGCONT);
    // Nobody has served it, so the host asks again.
    const again = machine.records().filter(({ flags }) => (flags & WAIT_COMPLETION_FLAGS.continued) !== 0);
    expect(again.map(({ pid }) => pid)).toEqual([machine.pid]);
    machine.look();
    expect(machine.answer).toMatchObject({ status: CHANNEL_STATUS_COMPLETE, value: machine.pid });
    expect(machine.published).toHaveLength(1);
  });

  it("of the last thread that computed stops the process, which the parent is to hear", () => {
    machine.ask(ABI_SYSCALLS.Getpid);
    machine.signal(SIGSTOP);
    machine.call("kernel_settle", 0);
    expect(machine.ask(ABI_SYSCALLS.Getpid), "the host settles").toBe(left.waits | left.events);
    expect(machine.look(), "once").toBe(left.waits);
  });

  it("of a thread that the kernel does not know is refused, for the host to end the program", () => {
    machine.ask(ABI_SYSCALLS.Getpid);
    const stranger = machine.pid + 7;
    expect(machine.call(
      "kernel_channel_request", machine.room, CH_TOTAL_SIZE, machine.pid, stranger, BigInt(CHANNEL), 0n,
    )).toBe(-ERRNO.ESRCH);
    expect(machine.published).toHaveLength(1);
  });

  it.each([false, true])("of a program that ended tells the thread to leave, once per request (reaped: %s)", (reaped) => {
    expect(machine.call("kernel_mark_process_failed", machine.pid, HOST_PROCESS_FAILURES.hostTeardown.cause, 0)).toBe(0);
    if (reaped) expect(machine.call("kernel_remove_process", machine.pid)).toBe(0);
    machine.ask(ABI_SYSCALLS.Getpid);
    expect(machine.answer).toEqual({
      status: CHANNEL_STATUS_COMPLETE, value: -1, errno: ERRNO.EINTR, signal: SIGKILL, reason: EXIT_RETIRE_SIGNAL_CODE,
    });
    machine.mailbox.setUint32(CH_SIG_SIGNUM, 0, true);
    machine.ask(ABI_SYSCALLS.Exit);
    expect(machine.answer, "it is on its way out").toMatchObject({ value: 0, errno: 0, signal: 0 });
    expect(machine.published).toEqual([-1, 0]);
  });

  it("that waits ends when its thread has to leave, and for the reason given", () => {
    for (const [reason, code] of [[retire.image_replaced, EXEC_RETIRE_SIGNAL_CODE], [retire.host_stops, 0]] as const) {
      machine.signal(SIGSTOP);
      expect(machine.ask(ABI_SYSCALLS.Getpid) & left.waits).toBe(left.waits);
      machine.published.length = 0;
      machine.call("kernel_channel_retire", machine.pid, machine.pid, BigInt(CHANNEL), 0n, reason);
      expect(machine.answer).toEqual({
        status: CHANNEL_STATUS_COMPLETE, value: -1, errno: ERRNO.EINTR, signal: SIGKILL, reason: code,
      });
      machine.signal(SIGCONT);
      machine.records();
      expect(machine.published, "nothing answers it a second time").toHaveLength(1);
      machine.look();
    }
  });

  it.each([
    [{}, false],
    [{ enableSyscallLog: true }, true],
    [{ syscallLogPtrWidth: 4 }, true],
    [{ syscallLogPtrWidth: 8 }, false],
  ] as const)("is logged with its answer if the host wants a log: %o", async (wanted, logged) => {
    const machine = await Machine.start({ maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true, ...wanted });
    machine.ask(ABI_SYSCALLS.Getpid);
    expect(machine.log).toEqual(logged
      ? [expect.stringMatching(new RegExp(`getpid.* = ${machine.pid}$`))] : []);
  });

  it("is refused once the host ends its program, but for the last one", () => {
    const word = new DataView(machine.program.buffer);
    word.setBigUint64(CHANNEL + RETIREMENT_WORD_OFFSET, 1n, true);
    machine.ask(ABI_SYSCALLS.Getpid);
    // The thread computes now. It leaves at its next look at that word.
    expect(machine.retire(retire.host_stops)).toBe(0);
    expect(word.getBigUint64(CHANNEL + RETIREMENT_WORD_OFFSET, true)).toBe(0n);
    expect(machine.closed).toBe(0);
    machine.ask(ABI_SYSCALLS.Getpid);
    expect(machine.answer).toMatchObject({ value: -1, errno: ERRNO.EINTR, signal: SIGKILL });

    machine.published.length = 0;
    machine.mailbox.setBigInt64(CH_ARGS, 7n, true);
    machine.mailbox.setUint32(CH_SYSCALL, ABI_SYSCALLS.ExitGroup, true);
    machine.mailbox.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
    expect(machine.retire(retire.host_stops), "it leaves by itself").toBe(retired.listen);
    expect(machine.published).toEqual([]);
    machine.look();
    expect(machine.call("kernel_get_process_exit_status", machine.pid)).toBe(7);
  });

  it("is not made any more by an idle thread whose channel is closed", () => {
    machine.mailbox.setUint32(CH_STATUS, CHANNEL_STATUS_IDLE, true);
    expect(machine.retire(retire.process_ended), "there is nothing to answer").toBe(0);
    expect(machine.closed).toBe(0);
    expect(machine.retire(retire.host_stops)).toBe(0);
    expect(machine.closed).toBe(1);
    expect(machine.published).toEqual([]);
  });

  it.each([
    ["makes no more calls", "noMoreCalls"],
    ["makes one and hangs in it", "forced"],
    ["waited for an answer", "forced"],
  ] as const)("tells whether a thread had to be ended because it computed: it %s", (what, outcome) => {
    const { effects, facts, fences, outcomes, reasons } = PROGRAM_CONTROL;
    const program = 1, task = machine.pid;
    const kinds = (records: ProgramRecord[]) => records.map(({ kind }) => kind);
    machine.mailbox.setUint32(CH_STATUS, CHANNEL_STATUS_IDLE, true);
    if (what === "waited for an answer") {
      machine.signal(SIGSTOP);
      machine.ask(ABI_SYSCALLS.Getpid);
    }
    machine.call("kernel_mark_process_failed", machine.pid, HOST_PROCESS_FAILURES.hostTeardown.cause, 0);
    const wake = machine.report(
      { kind: facts.ended, program, task, a: reasons.exited, b: 137 },
      { kind: facts.worker, program, task, a: fences.noneYet },
    ).find(({ kind }) => kind === effects.wake)!;
    machine.retire(retire.host_stops);
    const timer = machine.report({ kind: facts.woken, program, task, a: wake.a })
      .find(({ kind }) => kind === effects.setTimer)!;
    if (what === "makes one and hangs in it") machine.mailbox.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
    expect(kinds(machine.report({ kind: facts.timer, program, task, a: timer.a }))).toContain(effects.endWorker);
    expect(kinds(machine.report({ kind: facts.workerGone, program, task }))).toContain(effects.detach);
    machine.report({ kind: facts.detached, program, task });
    expect(machine.report({ kind: facts.viewsReleased, program, a: 1 }).find(({ kind }) => kind === effects.finished))
      .toMatchObject({ a: outcomes[outcome] });
  });

  it("of a program that ended is answered with that, whoever wants the thread to leave", () => {
    machine.signal(SIGSTOP);
    expect(machine.ask(ABI_SYSCALLS.Getpid)).toBe(left.waits);
    expect(machine.call("kernel_mark_process_failed", machine.pid, HOST_PROCESS_FAILURES.hostTeardown.cause, 0)).toBe(0);
    expect(machine.retire(retire.host_stops)).toBe(retired.told | retired.listen);
    expect(machine.answer).toMatchObject({ errno: ERRNO.EINTR, signal: SIGKILL, reason: EXIT_RETIRE_SIGNAL_CODE });
  });

});

describe("a `clone`", () => {
  // CLONE_VM, CLONE_THREAD and CLONE_PARENT_SETTID.
  const PARENT_WORD = 1_024, FLAGS = 0x0011_0100;
  let machine: Machine;
  beforeEach(async () => {
    machine = await Machine.start();
    machine.runProgram(2);
    machine.mailbox.setBigInt64(CH_ARGS, BigInt(FLAGS), true);
    machine.mailbox.setBigInt64(CH_ARGS + 16, BigInt(PARENT_WORD), true);
  });

  const word = () => new DataView(machine.program.buffer).getUint32(PARENT_WORD, true);
  /** Make a thread. Returns its id, as the record for the host has it. */
  const make = (): number => {
    expect(machine.ask(ABI_SYSCALLS.Clone) & (left.clone | left.answered)).toBe(left.clone);
    return Number(decodeThreadLaunch(new Uint8Array(machine.memory.buffer, machine.room, THREAD_SLOT_LAUNCH_RECORD_BYTES).slice()).tid);
  };
  const done = (tid: number, started: boolean) => machine.call("kernel_clone_done", machine.pid, machine.pid, tid, started ? 1 : 0);
  const lives = (tid: number) => machine.call("kernel_set_current_tid", machine.pid, tid) === 0;

  it("returns when the host has started its thread", () => {
    const tid = make();
    expect(word()).toBe(tid);
    expect(machine.look(), "the host may look twice").toBe(left.waits);
    expect(machine.answer.status).toBe(CHANNEL_STATUS_PENDING);
    expect(done(tid, true) & left.answered).toBe(left.answered);
    expect(machine.answer).toMatchObject({ status: CHANNEL_STATUS_COMPLETE, value: tid, errno: 0 });
    expect(lives(tid)).toBe(true);
    expect(done(tid, true) & left.answered, "only one answer").toBe(0);
    expect(machine.published).toEqual([tid]);
  });

  it("fails without a trace of the thread if the host could not start it", () => {
    const tid = make();
    expect(done(tid, false) & left.answered).toBe(left.answered);
    expect(machine.answer).toMatchObject({ value: -1, errno: ERRNO.ENOMEM });
    expect(word()).toBe(0);
    expect(lives(tid)).toBe(false);
  });

  it("is not answered again if its thread had to leave meanwhile, nor is a later one", () => {
    const first = make();
    machine.retire(retire.process_ended);
    expect(machine.published).toEqual([-1]);
    const second = make();
    expect(done(first, false) & left.answered).toBe(0);
    expect(word(), "the word is the later one's").toBe(second);
    expect(machine.answer.status).toBe(CHANNEL_STATUS_PENDING);
    expect(done(second, true) & left.answered).toBe(left.answered);
    expect(machine.published).toEqual([-1, second]);
  });

  it("returns only when its stopped process goes on", () => {
    const tid = make();
    machine.signal(SIGSTOP);
    expect(done(tid, true) & left.answered).toBe(0);
    expect(machine.published).toEqual([]);
    machine.signal(SIGCONT);
    machine.records();
    expect(machine.published).toEqual([tid]);
  });

  it("says once why there are no more threads", () => {
    for (const _thread of [1, 2]) done(make(), true);
    expect(machine.ask(ABI_SYSCALLS.Clone) & (left.clone | left.answered)).toBe(left.answered);
    expect(machine.answer).toMatchObject({ value: -1, errno: ERRNO.EAGAIN });
    machine.ask(ABI_SYSCALLS.Clone);
    expect(machine.log).toEqual([expect.stringContaining(`pid=${machine.pid} has as many threads as it may`)]);
  });
});

it("sets the flags with which a program interrupts itself", async () => {
  const machine = await Machine.start(), WHY = 1_025, INTERRUPT = 1_027;
  machine.runProgram(0);
  const start = (seconds: number) =>
    machine.call("kernel_set_interrupt_timer", machine.pid, BigInt(WHY), BigInt(INTERRUPT), seconds);
  const flags = () => [...new Uint8Array(machine.program.buffer, WHY - 1, 4)];
  expect(start(3)).toBe(0);
  expect(machine.call("kernel_wait_next_timeout_ns")).toBe(3_000_000_000n);
  machine.seconds = 2;
  machine.records();
  expect(flags()).toEqual([0, 0, 0, 0]);
  machine.seconds = 3;
  machine.records();
  expect(flags()).toEqual([0, 1, 0, 1]);
  while (machine.call("kernel_settle", 0) !== 0) machine.records();
  expect(machine.call("kernel_wait_next_timeout_ns")).toBe(-1n);
});
