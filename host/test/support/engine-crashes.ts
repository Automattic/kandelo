/**
 * Every way a program can crash in WebAssembly, as small modules. Tests run
 * them in the engine at hand, so that `program/trap-signals.ts` is held against the
 * words this engine uses today, not against words somebody copied here.
 *
 * WHY TypeScript: the tests need them in a Worker of each JavaScript engine,
 * and assemble them here because the browser smoke job has no assembler.
 */
import { SIGFPE, SIGILL, SIGSEGV } from "../../src/program/trap-signals";

const DROP = 0x1a;
const i32 = (...leb: number[]) => [0x41, ...leb];
const ZERO = i32(0), ONE = i32(1);
const MINUS_ONE = i32(0x7f), SMALLEST = i32(0x80, 0x80, 0x80, 0x80, 0x78);
/** One past the module's only page, and a table index past its four entries. */
const PAST_MEMORY = i32(0x80, 0x80, 0x04), PAST_TABLE = i32(0xe3, 0x00);
const NAN = [0x43, 0, 0, 0xc0, 0x7f], HUGE = [0x43, 0, 0, 0x80, 0x7e];
const CALL_VOID = [0x11, 0, 0];

const CRASHES: Record<string, { signal: number; body: number[] }> = {
  "stack overflow": { signal: SIGSEGV, body: [0x10, 0, 0x10, 0] },
  "load outside memory": { signal: SIGSEGV, body: [...PAST_MEMORY, 0x28, 2, 0, DROP] },
  "store outside memory": { signal: SIGSEGV, body: [...PAST_MEMORY, ...ONE, 0x36, 2, 0] },
  "memory.fill outside memory": { signal: SIGSEGV, body: [...PAST_MEMORY, ...ZERO, ...ONE, 0xfc, 11, 0] },
  "unaligned atomic": { signal: SIGSEGV, body: [...ONE, 0xfe, 0x10, 2, 0, DROP] },
  "division by zero": { signal: SIGFPE, body: [...ONE, ...ZERO, 0x6d, DROP] },
  "remainder by zero": { signal: SIGFPE, body: [...ONE, ...ZERO, 0x6f, DROP] },
  "smallest integer / -1": { signal: SIGFPE, body: [...SMALLEST, ...MINUS_ONE, 0x6d, DROP] },
  "NaN to integer": { signal: SIGFPE, body: [...NAN, 0xa8, DROP] },
  "large float to integer": { signal: SIGFPE, body: [...HUGE, 0xa8, DROP] },
  "unreachable": { signal: SIGILL, body: [0x00] },
  "call through an empty entry": { signal: SIGILL, body: [...ZERO, ...CALL_VOID] },
  "call with a wrong type": { signal: SIGILL, body: [...ONE, ...CALL_VOID] },
  "call outside the table": { signal: SIGSEGV, body: [...PAST_TABLE, ...CALL_VOID] },
  "table.get outside the table": { signal: SIGSEGV, body: [...PAST_TABLE, 0x25, 0, DROP] },
};

/** A name for function 0 that engines show in a stack trace. It reads like
 * other crashes than those of the module. */
const NAME = [..."unrepresentable or unreachable"].map((letter) => letter.charCodeAt(0));

/** Function 0 crashes. Function 1, `(i32) -> i32`, is in table entry 1. */
function crashingModule(body: number[]): number[] {
  const section = (id: number, ...content: number[]) => [id, content.length, ...content];
  const code = (...instructions: number[]) => [instructions.length + 2, 0, ...instructions, 0x0b];
  return [
    0, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
    ...section(1, 2, 0x60, 0, 0, 0x60, 1, 0x7f, 1, 0x7f),
    ...section(3, 2, 0, 1),
    ...section(4, 1, 0x70, 0, 4),
    ...section(5, 1, 3, 1, 1),
    ...section(7, 1, 1, 0x66, 0, 0),
    ...section(9, 1, 0, 0x41, 1, 0x0b, 1, 1),
    ...section(10, 2, ...code(...body), ...code(0x20, 0)),
    ...section(0, 4, 0x6e, 0x61, 0x6d, 0x65, 1, NAME.length + 3, 1, 0, NAME.length, ...NAME),
  ];
}

export const engineCrashes = Object.entries(CRASHES)
  .map(([name, { signal, body }]) => ({ name, signal, module: crashingModule(body) }));

/** For a Worker: `crash(module)` runs one and returns the error. */
export const crashSource = `function crash(module) {
  const { f } = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array(module))).exports;
  try { f(); } catch (error) { return error; }
  throw new Error("did not crash");
}`;
