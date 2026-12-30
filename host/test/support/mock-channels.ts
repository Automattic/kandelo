/** The part of a mocked kernel that takes requests out of channels. */
import {
  ABI_SYSCALLS, CH_ARG_SIZE, CH_ARGS, CH_ARGS_COUNT, CH_DATA, CH_ERRNO, CH_REQUEST_FLAGS, CH_RETURN, CH_SIG_BASE,
  CH_SIG_SI_CODE, CH_SIG_SIGNUM, CH_STATUS, CH_SYSCALL, CHANNEL_REQUEST, CHANNEL_STATUS_COMPLETE, CHANNEL_STATUS_PENDING, ERRNO,
  HOST_INTERCEPTED_SYSCALLS, KERNEL_SCRATCH_SIGNAL_DELIVERY_BYTES, KERNEL_WAIT_PARKED_ERRNO, SERVE_CALL,
} from "../../src/generated/abi";
import { EXEC_RETIRE_SIGNAL_CODE, EXIT_RETIRE_SIGNAL_CODE } from "../../src/program/worker-protocol";

type Export = (...args: any[]) => any;

/** What a call returns, or what is left for the host (`CHANNEL_REQUEST.left`). */
type MockAnswer = readonly [value: number | bigint, errno: number] | number;

/** A request that a program under test made. */
export interface MockRequest {
  readonly pid: number;
  readonly tid: number;
  readonly nr: number;
  readonly args: readonly number[];
  readonly channel: number;
  /** Room in the kernel's memory for a whole channel. */
  readonly room: number | bigint;
}

/**
 * A kernel that answers in the channels of programs, as
 * crates/kernel/src/wasm_api/channel_request.rs does. `serve` says what a call
 * returns: `[value, errno]`, or what is left for the host if there is no answer
 * yet (`CHANNEL_REQUEST.left`). `answer` gives one later.
 */
export function mockChannels(
  guestMemory: (pid: number) => WebAssembly.Memory,
  serve: (request: MockRequest) => MockAnswer,
) {
  const { left, retire, retired } = CHANNEL_REQUEST;
  // A program that exec replaced waits for nothing any more.
  const waiting = new Map<string, { channel: number; memory: WebAssembly.Memory }>();
  const waits = (pid: number, tid: number) => waiting.get(`${pid}:${tid}`)?.memory === guestMemory(pid);
  const view = (pid: number, channel: number) => new DataView(guestMemory(pid).buffer, channel);
  const publish = (pid: number, channel: number, value: number | bigint, errno: number) => {
    const mailbox = view(pid, channel);
    mailbox.setBigInt64(CH_RETURN, BigInt(value), true);
    mailbox.setUint32(CH_ERRNO, errno, true);
    const words = new Int32Array(guestMemory(pid).buffer), status = (channel + CH_STATUS) / 4;
    Atomics.store(words, status, CHANNEL_STATUS_COMPLETE);
    Atomics.notify(words, status);
  };
  const answer = (pid: number, tid: number, value: number | bigint, errno = 0) => {
    const channel = waiting.get(`${pid}:${tid}`)?.channel;
    if (channel === undefined) throw new Error(`thread ${tid} of ${pid} waits for nothing`);
    waiting.delete(`${pid}:${tid}`);
    publish(pid, channel, value, errno);
  };
  return {
    answer,
    publish,
    waits,
    exports: {
      kernel_channel_request: (
        room: number | bigint, _length: number, pid: number, tid: number, channel: bigint, _generation: bigint,
      ) => {
        if (waits(pid, tid)) return left.waits;
        const mailbox = view(pid, Number(channel));
        const args = Array.from({ length: CH_ARGS_COUNT }, (_, index) =>
          Number(mailbox.getBigInt64(CH_ARGS + index * CH_ARG_SIZE, true)));
        const served = serve({ pid, tid, nr: mailbox.getUint32(CH_SYSCALL, true), args, channel: Number(channel), room });
        if (typeof served === "number") {
          if ((served & (left.waits | left.clone)) !== 0) waiting.set(`${pid}:${tid}`, { channel: Number(channel), memory: guestMemory(pid) });
          return served;
        }
        publish(pid, Number(channel), ...served);
        return left.answered;
      },
      kernel_clone_done: (pid: number, tid: number, made: number, started: number) => {
        if (!waits(pid, tid)) return 0;
        answer(pid, tid, started ? made : -1, started ? 0 : ERRNO.ENOMEM);
        return left.answered;
      },
      kernel_channel_retire: (pid: number, tid: number, channel: bigint, _generation: bigint, reason: number) => {
        const mailbox = view(pid, Number(channel)), nr = mailbox.getUint32(CH_SYSCALL, true);
        if (mailbox.getUint32(CH_STATUS, true) !== CHANNEL_STATUS_PENDING) return 0;
        const exits = nr === ABI_SYSCALLS.Exit || nr === ABI_SYSCALLS.ExitGroup;
        if (reason === retire.host_stops && exits) return retired.listen;
        waiting.delete(`${pid}:${tid}`);
        const listens = nr === ABI_SYSCALLS.Exit ? 0 : retired.listen;
        if (reason === retire.process_ended && exits) {
          publish(pid, Number(channel), 0, 0);
          return retired.told | listens;
        }
        mailbox.setUint32(CH_SIG_SIGNUM, 9, true);
        mailbox.setUint32(CH_SIG_SI_CODE, reason === retire.process_ended ? EXIT_RETIRE_SIGNAL_CODE
          : reason === retire.image_replaced ? EXEC_RETIRE_SIGNAL_CODE : 0, true);
        publish(pid, Number(channel), -1, ERRNO.EINTR);
        return retired.told | listens;
      },
    },
  };
}

/** Where a thread has its channel whose slot is the `slot`th that `threadExports` gives. */
export const modeledSlotChannel = (slot: number) => (60 + 4 * slot + 2) * 65_536;

interface Guest { memory: WebAssembly.Memory; ended?: number }
let guest: (pid: number) => Guest = (pid) => { throw new Error(`the mock knows no program ${pid}`); };

/** The programs that `worker` has registered are those of the mocked kernel. */
export function playGuestsOf(worker: object): void {
  guest = (pid) => {
    const registration = (worker as { processes: Map<number, Guest> }).processes.get(pid);
    if (!registration) throw new Error(`no process ${pid} is registered`);
    return registration;
  };
}

/**
 * Serve requests with the exports that a test models, as
 * crates/kernel/src/wasm_api/channel_request.rs does with its functions.
 */
export function modeledChannels(memory: WebAssembly.Memory, modeled: () => Record<string, Export | undefined>) {
  const { left } = CHANNEL_REQUEST, calls = HOST_INTERCEPTED_SYSCALLS;
  const exited = new Set<WebAssembly.Memory>();
  const channels = mockChannels((pid) => guest(pid).memory, ({ pid, tid, nr, args, channel, room }) => {
    const kernel = modeled(), { memory: program, ended } = guest(pid);
    const mailbox = new DataView(program.buffer, channel);
    const flags = mailbox.getUint32(CH_REQUEST_FLAGS, true);
    mailbox.setUint32(CH_REQUEST_FLAGS, 0, true);
    if (ended !== undefined || exited.has(program) || Number(kernel.kernel_get_process_exit_status?.(pid) ?? -1) !== -1) {
      channels.exports.kernel_channel_retire(pid, tid, BigInt(channel), 0n, CHANNEL_REQUEST.retire.process_ended);
      return left.answered;
    }
    const launched = (result: number | bigint): MockAnswer =>
      result < 0 ? [-1, -Number(result)] : left.waits | left.programs | left.events;
    const wide = (index: number) => BigInt(args[index]!);
    switch (nr) {
      case ABI_SYSCALLS.Clone:
        kernel.clone!(pid, room);
        return left.clone;
      case calls.SYS_FORK: return launched(kernel.kernel_launch_fork!(pid, tid, 0, wide(0), wide(1)));
      case calls.SYS_VFORK: return launched(kernel.kernel_launch_fork!(pid, tid, 1, wide(0), wide(1)));
      case calls.SYS_SPAWN:
        return launched(kernel.kernel_launch_spawn!(pid, tid, wide(0), wide(1), wide(2), wide(3), wide(4)));
      case calls.SYS_EXECVE:
        return launched(kernel.kernel_launch_exec!(pid, tid, -100, wide(0), wide(1), wide(2), 0));
      case calls.SYS_EXECVEAT:
        return launched(kernel.kernel_launch_exec!(pid, tid, args[0], wide(1), wide(2), wide(3), args[4]));
    }
    if (nr === ABI_SYSCALLS.Exit && tid !== pid) {
      const word = Number(kernel.kernel_thread_exit!(pid, tid, 1));
      if (word < 0) return word;
      publishTo(pid, channel, 0, 0);
      return left.thread_ended;
    }
    const bound = Number(kernel.kernel_set_current_tid?.(pid, tid) ?? 0);
    if (nr === ABI_SYSCALLS.Exit || nr === ABI_SYSCALLS.ExitGroup) {
      if (Number(kernel.kernel_get_process_exit_signal?.(pid) ?? 0) > 0) return left.events;
      if (bound < 0) return bound;
      kernel.kernel_commit_process_exit!(args[0]);
      exited.add(program);
      return left.events;
    }
    if (bound < 0) return bound;
    const scratch = new DataView(memory.buffer, Number(room));
    new Uint8Array(memory.buffer, Number(room), CH_DATA).set(new Uint8Array(program.buffer, channel, CH_DATA));
    if (kernel.serve_call) {
      const served = Number(kernel.serve_call(room, CH_DATA, pid, tid, 0));
      if (served < 0) return served;
      if (served >= SERVE_CALL.ended) return left.events;
    } else {
      kernel.kernel_handle_channel?.(room, CH_DATA, pid);
      if (Number(kernel.kernel_get_process_exit_signal?.(pid) ?? 0) > 0) return left.events;
    }
    const errno = scratch.getUint32(CH_ERRNO, true);
    if (errno === KERNEL_WAIT_PARKED_ERRNO) return left.waits | left.events;
    if ((flags & 1) === 0 && kernel.kernel_dequeue_signal) {
      const record = Number(room) + CH_SIG_BASE;
      kernel.kernel_dequeue_signal(pid, tid, typeof room === "bigint" ? BigInt(record) : record, KERNEL_SCRATCH_SIGNAL_DELIVERY_BYTES);
    }
    // The host then looks for what the call did to others.
    publishTo(pid, channel, scratch.getBigInt64(CH_RETURN, true), errno);
    return left.answered | left.events;
  });
  const publishTo = channels.publish;
  return channels;
}
