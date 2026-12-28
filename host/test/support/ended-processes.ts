import { WAIT_COMPLETION_FIELDS, WAIT_COMPLETION_FLAGS, WAKEUP_EVENT_FIELDS, WAKEUP_EVENT_TYPES } from "../../src/generated/abi";

type Export = (...args: any[]) => any;

/**
 * Makes the exports of a mocked kernel report the processes that end, as the
 * kernel does: with a wake event and then a completion. `end` ends one. A
 * failure that the host reports ends its process too, if the mock accepts it,
 * and so does an exit that the mock commits.
 */
export function reportEnds(exports: Record<string, unknown>, memory: WebAssembly.Memory, parentOf: (pid: number) => number = () => 7) {
  const ended: { pid: number; status: number }[] = [];
  let bound = 0;
  const wrap = (name: string, wrapper: (inner: Export | undefined, ...args: any[]) => unknown): void => {
    const inner = exports[name] as Export | undefined;
    exports[name] = (...args: any[]) => wrapper(inner, ...args);
  };
  const end = (pid: number, status: number): void => { ended.push({ pid, status }); };
  wrap("kernel_drain_wakeup_events", (inner, out: number | bigint, ...rest) => {
    const count = inner?.(out, ...rest) ?? 0;
    if (count !== 0 || ended.length === 0) return count;
    const view = new DataView(memory.buffer, Number(out));
    view.setUint32(WAKEUP_EVENT_FIELDS.idx.offset, 0, true);
    view.setUint8(WAKEUP_EVENT_FIELDS.wakeType.offset, WAKEUP_EVENT_TYPES.waitComplete);
    return 1;
  });
  wrap("kernel_drain_wait_completions", (inner, out: number | bigint, ...rest) => {
    const next = ended.shift();
    if (next === undefined) return inner?.(out, ...rest) ?? 0;
    const view = new DataView(memory.buffer, Number(out)), F = WAIT_COMPLETION_FIELDS;
    view.setBigUint64(F.generation.offset, 0n, true);
    view.setUint32(F.pid.offset, next.pid, true);
    view.setUint32(F.tid.offset, parentOf(next.pid), true);
    view.setInt32(F.value.offset, next.status, true);
    view.setUint32(F.flags.offset, WAIT_COMPLETION_FLAGS.ended, true);
    return 1;
  });
  wrap("kernel_set_current_tid", (inner, pid: number, ...rest) => { bound = pid; return inner?.(pid, ...rest) ?? 0; });
  if (exports.kernel_mark_process_failed) {
    wrap("kernel_mark_process_failed", (inner, pid: number, ...rest) => {
      const result = inner!(pid, ...rest);
      if (result === 0) end(pid, 139);
      return result;
    });
  }
  if (exports.kernel_commit_process_exit) {
    wrap("kernel_commit_process_exit", (inner, ...args) => {
      const status = inner!(...args);
      if (typeof status === "number") end(bound, status);
      return status;
    });
  }
  return { end };
}

/**
 * Makes the exports of a mocked kernel report the answers that `give` writes
 * into channels, as the kernel does when a wait is over.
 */
export function reportAnswers(
  exports: Record<string, unknown>, memory: WebAssembly.Memory, give: (pid: number, tid: number, value: number) => void,
) {
  const answered: { pid: number; tid: number }[] = [];
  exports.kernel_drain_wakeup_events = (out: number | bigint) => {
    if (answered.length === 0) return 0;
    const view = new DataView(memory.buffer, Number(out));
    view.setUint32(WAKEUP_EVENT_FIELDS.idx.offset, 0, true);
    view.setUint8(WAKEUP_EVENT_FIELDS.wakeType.offset, WAKEUP_EVENT_TYPES.waitComplete);
    return 1;
  };
  exports.kernel_drain_wait_completions = (out: number | bigint) => {
    const next = answered.shift();
    if (next === undefined) return 0;
    const view = new DataView(memory.buffer, Number(out)), F = WAIT_COMPLETION_FIELDS;
    view.setBigUint64(F.generation.offset, 1n, true);
    view.setUint32(F.pid.offset, next.pid, true);
    view.setUint32(F.tid.offset, next.tid, true);
    view.setInt32(F.value.offset, 0, true);
    view.setUint32(F.flags.offset, 0, true);
    return 1;
  };
  return (pid: number, tid: number, value: number): void => {
    give(pid, tid, value);
    answered.push({ pid, tid });
  };
}
