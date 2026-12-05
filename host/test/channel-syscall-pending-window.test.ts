import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import {
  CH_DATA,
  CH_ERRNO,
  CH_RETURN,
  CH_STATUS,
  CH_SYSCALL,
  CHANNEL_STATUS_IDLE,
  CHANNEL_STATUS_PENDING,
  CHANNEL_STATUS_TEARDOWN,
} from "../src/generated/abi";

/*
 * Static guard over the built libc glue (libc/glue/channel_syscall.c).
 *
 * WHY: MEMORY_GROUP_BREAK_COW_V1 (a copy-on-write break) travels on the task's own
 * channel, so __do_syscall_impl must keep two windows free of stores that
 * could need one (docs/shared-memory-groups.md, "Syscall channel
 * invariant"):
 *
 * - Window 1, from the first store of a request header word (syscall
 *   number, arguments, request flags) through the CH_PENDING publication:
 *   only channel words may be stored. Fork never aliases the channel, but a
 *   store elsewhere could, and its break would overwrite the header.
 * - Window 2, between the CH_PENDING publication and the CH_IDLE reset: the
 *   kernel owns the channel, so the process Worker refuses a break ("Copy-on-
 *   write break requested while its channel is busy"). The window must hold
 *   no store at all. The heap-safepoint bound store once sat there; it is
 *   now deferred until after the reset, and this checks it still happens.
 *
 * This reads the instructions the SDK actually links, so a codegen change
 * (for example a spill of a loop local to the shadow stack) fails here
 * instead of in a timing-dependent grouped fork.
 */

const root = join(import.meta.dirname, "../..");
const scratch = mkdtempSync(join(tmpdir(), "pending-window-"));
afterAll(() => rmSync(scratch, { recursive: true, force: true }));

const STORE = /^(?:[if](?:32|64)\.store(?:8|16|32)?|[if](?:32|64)\.atomic\.(?:store(?:8|16|32)?|rmw)|memory\.(?:fill|copy|init)|v128\.store)/;
const CHANNEL_BASE = /^global\.get \d+ <__channel_base>$/;
const CALL = /^call (\d+) <([^>]+)>$/;

function disassemble(arch: "wasm32" | "wasm64"): string {
  const source = join(scratch, `${arch}.c`), program = join(scratch, `${arch}.wasm`);
  // The SDK keeps the name section only for fork callers, whose fork
  // instrumentation needs it; a grouped fork is also the case this guards.
  writeFileSync(source, "#include <unistd.h>\nint main(int argc, char **argv) {\n"
    + "  (void)argv; if (argc > 99) return fork() < 0;\n  return getpid() > 0 ? 0 : 1;\n}\n");
  execFileSync(join(root, `sdk/bin/${arch}posix-cc`), [source, "-O2", "-o", program], { cwd: root, stdio: "pipe" });
  return execFileSync("wasm-objdump", ["-d", program], { encoding: "utf8", maxBuffer: 64 << 20 });
}

function functionBody(text: string, name: string): string[] {
  const lines = text.split("\n");
  const start = lines.findIndex(line => line.endsWith(` <${name}>:`));
  if (start < 0) throw Error(`${name} is not a named function in the linked program`);
  const end = lines.findIndex((line, index) => index > start && /^[0-9a-f]+ func\[\d+\]/.test(line));
  // Keep only the instruction text after the byte column.
  return lines.slice(start + 1, end < 0 ? undefined : end)
    .map(line => line.split("|")[1]?.trim() ?? "").filter(Boolean);
}

/** Operand-stack effect [pops, pushes] of the straight-line instructions
 * that compute addresses here. Anything else stops a backward walk. */
function effect(op: string): [number, number] | undefined {
  if (/^(?:local|global)\.get /.test(op) || /^[if](?:32|64)\.const /.test(op)) return [0, 1];
  if (/^(?:local|global)\.set /.test(op) || op === "drop" || op.startsWith("br_if ")) return [1, 0];
  if (/^local\.tee /.test(op)) return [1, 1];
  if (/^[if](?:32|64)\.(?:add|sub|mul|div_[su]|rem_[su]|and|or|xor|shl|shr_[su]|rotl|rotr|eq|ne|[lg][te](?:_[su])?)$/.test(op)) return [2, 1];
  if (/^i(?:32|64)\.(?:eqz|clz|ctz|popcnt|wrap_i64|extend_i32_[su]|extend(?:8|16|32)_s)$/.test(op)) return [1, 1];
  if (/^[if](?:32|64)\.(?:atomic\.)?load/.test(op)) return [1, 1];
  if (/^[if](?:32|64)\.(?:atomic\.)?store/.test(op)) return [2, 0];
  if (op === "select") return [3, 1];
  return undefined;
}

/** The index of the instruction that pushed the operand `depth` places
 * below the top of the stack just before `body[at]` (1 is the top). */
function producer(body: readonly string[], at: number, depth: number): number {
  let need = depth;
  for (let index = at - 1; index >= 0; index--) {
    const stack = effect(body[index]!);
    if (!stack) throw Error(`cannot trace an operand of "${body[at]}" past "${body[index]}"`);
    const [pops, pushes] = stack;
    if (need <= pushes) return index;
    need += pops - pushes;
  }
  throw Error(`no producer for an operand of "${body[at]}"`);
}

/** Whether `local` holds __channel_base at `at`: its latest assignment
 * before `at` stores a direct read of that global. */
function channelLocal(body: readonly string[], at: number, local: string): boolean {
  for (let index = at - 1; index >= 0; index--) {
    if (body[index] === `local.set ${local}` || body[index] === `local.tee ${local}`) {
      return CHANNEL_BASE.test(body[producer(body, index, 1)]!);
    }
  }
  return false;
}

/** The channel offset of the address `body[at]` pushes, or undefined when
 * it is not __channel_base plus a constant. */
function channelOffset(body: readonly string[], at: number): number | undefined {
  const op = body[at]!;
  if (CHANNEL_BASE.test(op)) return 0;
  const local = /^local\.(?:get|tee) (\d+)$/.exec(op);
  if (local) return channelLocal(body, at, local[1]!) ? 0 : undefined;
  if (/^i(?:32|64)\.add$/.test(op)) {
    const [left, right] = [producer(body, at, 2), producer(body, at, 1)];
    for (const [base, constant] of [[left, right], [right, left]] as const) {
      const value = /^i(?:32|64)\.const (\d+)$/.exec(body[constant]!);
      const offset = value ? channelOffset(body, base) : undefined;
      if (value && offset !== undefined) return offset + Number(value[1]);
    }
  }
  return undefined;
}

/** The channel offset a memory access at `body[at]` addresses, including its
 * offset immediate, or undefined when the address is not the channel. */
function accessOffset(body: readonly string[], at: number): number | undefined {
  const op = body[at]!;
  const operands = /^memory\.(?:fill|copy|init)/.test(op) ? 3 : effect(op)?.[0];
  if (operands === undefined) return undefined;
  let base: number | undefined;
  try {
    // A store's address sits below its value; a load's is its only operand.
    base = channelOffset(body, producer(body, at, op.includes("load") ? 1 : operands));
  } catch {
    // An address this cannot trace is not proven to be the channel.
    return undefined;
  }
  const immediate = /^[if](?:32|64)\.(?:atomic\.)?(?:load|store)\S* \d+ (\d+)$/.exec(op);
  return base === undefined ? undefined : base + Number(immediate?.[1] ?? 0);
}

/** The CH_STATUS atomic store of `value` after `from`. */
function statusStore(body: readonly string[], value: number, from: number): number {
  return body.findIndex((op, index) => index > from && op.startsWith("i32.atomic.store ")
    && body[index - 1] === `i32.const ${value}` && accessOffset(body, index) === CH_STATUS);
}

/** Every violation of the two windows in a disassembled __do_syscall_impl.
 * `callee` returns a called function's body. */
function windowViolations(body: readonly string[], callee: (name: string) => string[]): string[] {
  const violations: string[] = [];
  const pending = statusStore(body, CHANNEL_STATUS_PENDING, -1);
  const idle = statusStore(body, CHANNEL_STATUS_IDLE, pending);
  if (pending < 0) return ["no CH_PENDING store to the channel status"];
  if (idle < pending) return ["no CH_IDLE store to the channel status after CH_PENDING"];

  // Window 1 opens at the first request header store.
  const header = (index: number) => {
    const offset = STORE.test(body[index]!) ? accessOffset(body, index) : undefined;
    return offset !== undefined && offset >= CH_SYSCALL && offset < CH_DATA ? offset : undefined;
  };
  const first = body.findIndex((_, index) => index < pending && header(index) !== undefined);
  if (first < 0) return ["no request header store before CH_PENDING"];
  if (!body.slice(first, pending).some((_, index) => header(first + index) === CH_SYSCALL)) {
    violations.push("window 1 stores no CH_SYSCALL");
  }
  for (let index = first; index < pending; index++) {
    const op = body[index]!;
    if (STORE.test(op) && accessOffset(body, index) === undefined) {
      violations.push(`window 1 stores outside the channel: ${op} at ${index}`);
    }
    if (op.startsWith("call_indirect")) violations.push(`window 1 makes an indirect call at ${index}`);
    const call = CALL.exec(op);
    // A defined function called here must be a leaf that stores nothing.
    if (call && callee(call[2]!).some(inner => STORE.test(inner) || inner.startsWith("call"))) {
      violations.push(`window 1 calls ${call[2]}, which stores or calls`);
    }
  }

  // Window 2 is the completion wait. Prove it, then that nothing stores.
  const window = body.slice(pending + 1, idle);
  const within = (test: (index: number) => boolean) =>
    window.some((_, offset) => test(pending + 1 + offset));
  if (!window.some(op => op.startsWith("memory.atomic.wait32"))) violations.push("window 2 has no completion wait");
  if (!window.some(op => /^call \d+ <kernel_heap_safepoint>$/.test(op))) violations.push("window 2 has no heap safepoint");
  if (!within(index => body[index]!.startsWith("i32.atomic.load ") && accessOffset(body, index) === CH_STATUS
      && body[index + 1] === `i32.const ${CHANNEL_STATUS_TEARDOWN}`)) {
    violations.push("window 2 does not check CH_STATUS for TEARDOWN");
  }
  for (const [name, offset] of [["CH_RETURN", CH_RETURN], ["CH_ERRNO", CH_ERRNO]] as const) {
    if (!within(index => /^[if](?:32|64)\.load/.test(body[index]!) && accessOffset(body, index) === offset)) {
      violations.push(`window 2 does not read ${name}`);
    }
  }
  for (const [offset, op] of window.entries()) {
    if (STORE.test(op)) violations.push(`window 2 stores: ${op} at ${pending + 1 + offset}`);
    // A call to a defined function could store; only host imports may run.
    if (/^call(?:_indirect)? /.test(op) && !/^call \d+ <kernel_heap_safepoint>$/.test(op)) {
      violations.push(`window 2 calls: ${op} at ${pending + 1 + offset}`);
    }
  }

  // The safepoint bound read before the wait is stored only after CH_IDLE.
  const bound = window.find(op => op.startsWith("i64.atomic.load "));
  const address = bound && /^i64\.atomic\.load \d+ (\d+)$/.exec(bound)?.[1];
  if (!address) violations.push("window 2 reads no heap-safepoint bound");
  else if (!body.slice(idle + 1).some(op => op === `i64.atomic.store 3 ${address}`)) {
    violations.push(`the heap-safepoint bound at ${address} is not stored after CH_IDLE`);
  }
  return violations;
}

describe("libc channel syscall request windows", () => {
  for (const arch of ["wasm32", "wasm64"] as const) {
    it(`stores only channel words in window 1 and nothing in window 2 (${arch})`, () => {
      const text = disassemble(arch);
      const body = functionBody(text, "__do_syscall_impl");
      const callee = (name: string) => functionBody(text, name);
      expect(windowViolations(body, callee)).toEqual([]);

      // The checker is not vacuous: a shadow-stack store between the header
      // and CH_PENDING, a store in the wait, and a bound store moved back
      // into the wait are each reported.
      const pending = statusStore(body, CHANNEL_STATUS_PENDING, -1);
      const flags = body.findLastIndex((op, index) => index < pending && STORE.test(op));
      // Local 9 is the shadow-stack frame pointer in both builds.
      const frame = ["local.get 9", "i32.const 0", "i32.store 2 0"];
      const spilled = [...body.slice(0, flags + 1), ...frame, ...body.slice(flags + 1)];
      expect(windowViolations(spilled, callee)).toEqual([
        `window 1 stores outside the channel: i32.store 2 0 at ${flags + 3}`,
      ]);
      const wait = body.findIndex(op => op.startsWith("memory.atomic.wait32"));
      const parked = [...body.slice(0, wait + 1), "local.get 9", "i32.const 0", "i32.store 2 0",
        ...body.slice(wait + 1)];
      expect(windowViolations(parked, callee)).toContain(`window 2 stores: i32.store 2 0 at ${wait + 3}`);
      const idle = statusStore(body, CHANNEL_STATUS_IDLE, pending);
      const store = body.findIndex((op, index) => index > idle && op.startsWith("i64.atomic.store "));
      const early = [...body.slice(0, wait + 1), ...body.slice(store - 2, store + 1),
        ...body.slice(wait + 1, store - 2), ...body.slice(store + 1)];
      expect(windowViolations(early, callee).some(v => v.startsWith("window 2 stores: i64.atomic.store"))).toBe(true);
      expect(windowViolations(early, callee).some(v => v.startsWith("the heap-safepoint bound"))).toBe(true);
    }, 120_000);
  }
});
